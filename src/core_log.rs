use crate::{adapter::Core, state::Id};
use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeSet, VecDeque},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::{Notify, watch},
    task::JoinHandle,
    time::Instant,
};
use uuid::Uuid;

const HISTORY: usize = 512;
const BATCH: usize = 32;
const MAX_LINE: usize = 4096;
const LINES_PER_SECOND: usize = 128;
const SECRET_INPUT_BUDGET: usize = 8192;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Active,
    Test,
    Tun,
}

#[derive(Clone, Debug)]
pub struct Context {
    pub source: Source,
    pub session: Option<u64>,
    pub operation: Option<u64>,
    pub profile: Option<Id>,
}

#[derive(Clone, Debug)]
pub struct Origin {
    core: Core,
    instance: Uuid,
    context: Context,
}

impl Origin {
    pub fn new(core: Core, mut context: Context) -> Self {
        if context.profile.as_ref().is_some_and(|id| {
            id.len() > 128
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        }) {
            context.profile = None;
        }
        Self {
            core,
            instance: Uuid::new_v4(),
            context,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
    Unknown,
}

impl Severity {
    fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" | "information" => Self::Info,
            "warn" | "warning" => Self::Warn,
            "error" => Self::Error,
            "fatal" | "panic" => Self::Fatal,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub sequence: u64,
    pub timestamp: String,
    pub core: Core,
    pub source: Source,
    pub instance: Uuid,
    pub session: Option<u64>,
    pub operation: Option<u64>,
    pub profile: Option<Id>,
    pub stream: Stream,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Batch {
    pub entries: Vec<Arc<Entry>>,
    pub cursor: u64,
    pub missed: u64,
    pub dropped_total: u64,
}

impl Batch {
    pub fn event(&self) -> impl Serialize + '_ {
        #[derive(Serialize)]
        struct CoreLogs<'a> {
            event: &'static str,
            data: &'a Batch,
        }
        CoreLogs {
            event: "core_logs",
            data: self,
        }
    }
}

struct History {
    last: u64,
    entries: VecDeque<Arc<Entry>>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            last: 0,
            entries: VecDeque::with_capacity(HISTORY),
        }
    }
}

#[derive(Default)]
struct Inner {
    history: Mutex<History>,
    dropped: AtomicU64,
    changed: Notify,
}

#[derive(Clone, Default)]
pub struct LogHub(Arc<Inner>);

impl LogHub {
    pub(crate) fn record(
        &self,
        origin: &Origin,
        stream: Stream,
        severity: Severity,
        message: String,
    ) {
        let entry = prepared_entry(origin, stream, severity, message);
        self.append(std::iter::once(entry), 0);
    }

    fn append(&self, entries: impl ExactSizeIterator<Item = Arc<Entry>>, dropped: u64) {
        if entries.len() == 0 {
            self.drop_lines(dropped);
            return;
        }

        // Entries and ring storage are allocated before locking. Evicted messages are
        // released after unlocking, and readers retain only references to the entries.
        let mut evicted = [const { None }; BATCH];
        {
            let mut history = self.0.history.lock().expect("core log history");
            for (index, mut entry) in entries.enumerate() {
                history.last += 1;
                Arc::get_mut(&mut entry)
                    .expect("prepared entry is unique")
                    .sequence = history.last;
                if history.entries.len() == HISTORY {
                    evicted[index] = history.entries.pop_front();
                }
                history.entries.push_back(entry);
            }
            self.0.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
        self.0.changed.notify_one();
    }

    pub fn drop_lines(&self, count: u64) {
        if count != 0 {
            self.0.dropped.fetch_add(count, Ordering::Relaxed);
            self.0.changed.notify_one();
        }
    }

    pub fn batch(&self, after: u64) -> Batch {
        let mut entries = Vec::with_capacity(BATCH);
        let history = self.0.history.lock().expect("core log history");
        let after = after.min(history.last);
        let first = history.entries.front().map_or(0, |entry| entry.sequence);
        let missed = first.saturating_sub(after.saturating_add(1));
        let offset =
            usize::try_from(after.saturating_add(1).saturating_sub(first)).unwrap_or(usize::MAX);
        entries.extend(history.entries.iter().skip(offset).take(BATCH).cloned());
        Batch {
            cursor: entries.last().map_or(after, |entry| entry.sequence),
            entries,
            missed,
            dropped_total: self.0.dropped.load(Ordering::Relaxed),
        }
    }

    pub async fn wait(&self) {
        self.0.changed.notified().await;
    }

    pub fn capture(
        &self,
        input: impl AsyncRead + Unpin + Send + 'static,
        origin: Origin,
        stream: Stream,
        redactor: Arc<Redactor>,
    ) -> JoinHandle<()> {
        let hub = self.clone();
        tokio::spawn(async move { drain(input, hub, origin, stream, redactor).await })
    }
}

fn prepared_entry(
    origin: &Origin,
    stream: Stream,
    severity: Severity,
    message: String,
) -> Arc<Entry> {
    let context = &origin.context;
    Arc::new(Entry {
        sequence: 0,
        timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        core: origin.core,
        source: context.source,
        instance: origin.instance,
        session: context.session,
        operation: context.operation,
        profile: context.profile.clone(),
        stream,
        severity,
        message,
    })
}

pub struct Subscriber {
    hub: LogHub,
    setting: watch::Receiver<Option<u64>>,
    after: Option<u64>,
    dropped_total: u64,
}

impl Subscriber {
    pub fn new(hub: LogHub, setting: watch::Receiver<Option<u64>>) -> Self {
        let after = *setting.borrow();
        Self {
            hub,
            setting,
            after,
            dropped_total: 0,
        }
    }

    pub async fn next(&mut self) -> Option<Batch> {
        loop {
            if self.setting.has_changed().ok()? {
                self.after = *self.setting.borrow_and_update();
                self.dropped_total = 0;
            }
            if let Some(after) = self.after {
                let batch = self.hub.batch(after);
                if !batch.entries.is_empty()
                    || batch.missed != 0
                    || batch.dropped_total != self.dropped_total
                {
                    self.after = Some(batch.cursor);
                    self.dropped_total = batch.dropped_total;
                    return Some(batch);
                }
                tokio::select! {
                    _ = self.setting.changed() => { self.after = *self.setting.borrow_and_update(); self.dropped_total = 0; }
                    _ = self.hub.wait() => {}
                }
            } else {
                self.setting.changed().await.ok()?;
                self.after = *self.setting.borrow_and_update();
                self.dropped_total = 0;
            }
        }
    }
}

// Read fixed-size chunks so an unterminated or oversize line cannot grow memory. Oversize lines
// are suppressed in full to avoid exposing a truncated credential or configuration fragment.
async fn drain(
    mut input: impl AsyncRead + Unpin,
    hub: LogHub,
    origin: Origin,
    stream: Stream,
    redactor: Arc<Redactor>,
) {
    let mut buffer = [0; 8192];
    let mut line = Vec::new();
    let mut oversize = false;
    let mut window = Instant::now();
    let mut reader = LineFilter {
        budget: LINES_PER_SECOND,
        private_block: false,
    };
    let mut pending = Vec::with_capacity(BATCH);
    loop {
        let size = input.read(&mut buffer).await.unwrap_or_default();
        let data = &buffer[..size];
        if window.elapsed() >= Duration::from_secs(1) {
            window = Instant::now();
            reader.budget = LINES_PER_SECOND;
        }
        let mut dropped = 0;
        let mut stage = |line: &[u8], oversize| match reader.line(&redactor, line, oversize) {
            Ok(Some((severity, message))) => {
                pending.push(prepared_entry(&origin, stream, severity, message));
                if pending.len() == BATCH {
                    hub.append(pending.drain(..), std::mem::take(&mut dropped));
                }
            }
            Ok(None) => {}
            Err(()) => dropped += 1,
        };
        for chunk in data.split_inclusive(|byte| *byte == b'\n') {
            let complete = chunk.last() == Some(&b'\n');
            let chunk = if complete {
                &chunk[..chunk.len() - 1]
            } else {
                chunk
            };
            if !oversize && line.len() + chunk.len() <= MAX_LINE {
                line.extend_from_slice(chunk);
            } else {
                oversize = true;
            }
            if complete {
                stage(&line, oversize);
                oversize = false;
                line.clear();
            }
        }
        if size == 0 {
            if !line.is_empty() || oversize {
                stage(&line, oversize);
            }
            hub.append(pending.drain(..), dropped);
            return;
        }
        hub.append(pending.drain(..), dropped);
        tokio::task::yield_now().await;
    }
}

struct LineFilter {
    budget: usize,
    private_block: bool,
}

impl LineFilter {
    fn line(
        &mut self,
        redactor: &Redactor,
        line: &[u8],
        oversize: bool,
    ) -> Result<Option<(Severity, String)>, ()> {
        // Check for block markers even on an oversized line with an otherwise discarded suffix.
        if line.windows(11).any(|window| window == b"-----BEGIN ") {
            self.private_block = true;
        }
        let Ok(line) = std::str::from_utf8(line) else {
            return Err(());
        };
        if self.budget == 0 || oversize {
            if line.contains("-----END ") {
                self.private_block = false;
            }
            return Err(());
        }
        if line.trim().is_empty() {
            return Ok(None);
        }
        self.budget -= 1;
        let clean = clean_text(line);
        if clean.contains("-----BEGIN ") {
            self.private_block = true;
        }
        if self.private_block {
            if clean.contains("-----END ") {
                self.private_block = false;
            }
            return Err(());
        }
        Ok(redactor.message(&clean))
    }
}

pub fn enable(core: Core, config: &mut Value) {
    match core {
        Core::Xray => config["log"] = serde_json::json!({"loglevel":"info","access":"none"}),
        Core::SingBox => config["log"] = serde_json::json!({"level":"info","timestamp":true}),
        Core::Mihomo => config["log-level"] = serde_json::json!("info"),
    }
}

pub struct Output {
    tasks: Vec<JoinHandle<()>>,
}

impl Output {
    pub fn capture(
        child: &mut tokio::process::Child,
        hub: &LogHub,
        origin: Origin,
        redactor: Arc<Redactor>,
    ) -> Self {
        let mut tasks = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            tasks.push(hub.capture(stdout, origin.clone(), Stream::Stdout, redactor.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            tasks.push(hub.capture(stderr, origin, Stream::Stderr, redactor));
        }
        Self { tasks }
    }

    pub async fn finish(mut self) {
        let _ = tokio::time::timeout(Duration::from_millis(250), async {
            for task in &mut self.tasks {
                let _ = task.await;
            }
        })
        .await;
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn regex(expression: &str) -> Regex {
    Regex::new(expression).expect("valid core log pattern")
}

static ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])"));
static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?:(?:[+-]\d{4} )?\d{4}[-/]\d{2}[-/]\d{2} \d{2}:\d{2}:\d{2}(?:\.\d+)? +)?(?:\[?(trace|debug|info|information|warn|warning|error|fatal|panic)\]?)(?:\[\d+\])?(?:[: ]+|$)",
    )
});
static LOGRUS: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"^(?:time="[^"]+" )?level=(\w+) msg=("(?:[^"\\]|\\.)*"|\S+)(?: |$)"#));
static URL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s<>"']+|\b(?:[a-z0-9-]+\.)+[a-z]{2,}(?::[0-9]+)?/[^\s<>"']+"#,
    )
});
static SENSITIVE_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?ix)
    \b(?:pass(?:word|phrase|wd)?|user(?:[_. -]?(?:name|id))?|auth(?:orization)?|proxy[_. -]?authorization|bearer|
      (?:access[_. -]?|refresh[_. -]?|subscription[_. -]?|api[_. -]?)token|credentials?|secrets?|
      (?:private|public|pre[_. -]?shared|api|access|client|server|wireguard|preshared)[_. -]?key|
      uuid|short[_. -]?id|pbk|sid|psk|hwid|x-hwid|cookie|set-cookie|cert(?:ificate)?|client[_. -]?id)
      ["']?\s*(?:[:=]|\s+(?:is|was)\b) |
    \b(?:authorization\s+|bearer\s+|basic\s+)[a-z0-9._~+/-]{4,}
    "#,
    )
});
static CONFIG: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?ix)[{] | ^\s*[}\[\]]\s*[,]?\s*$ |
    ^\s*["'][\w-]+["']\s*: | ^\s*-\s*[\w-]+\s*: |
    (?:^|\s)(?:outbounds?|inbounds?|proxies|proxy-groups|server_port|serverPort|streamSettings|realitySettings|settings|routing)\s*:
    "#,
    )
});
static OPAQUE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?ix)\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b |
    [\w+/.-]{24,}={0,2} | [^\s"'<>]+[?&\x23][a-z_][\w.-]*=[^\s"'<>]* |
    \b[^\s:@]+:[^\s@]+@[^\s"'<>]+
    "#,
    )
});

#[derive(Default)]
pub struct Redactor {
    values: Option<Regex>,
}

impl Redactor {
    pub fn config(config: &Value) -> Self {
        fn sensitive(key: &str) -> bool {
            let key = key.to_ascii_lowercase();
            [
                "password",
                "passwd",
                "username",
                "secret",
                "key",
                "token",
                "auth",
                "credential",
                "uuid",
                "reality",
                "obfs",
                "cookie",
                "cert",
                "header",
                "path",
                "servername",
                "server_name",
                "fingerprint",
                "encryption",
            ]
            .iter()
            .any(|fragment| key.contains(fragment))
                || matches!(
                    key.as_str(),
                    "user"
                        | "pass"
                        | "id"
                        | "sid"
                        | "pbk"
                        | "psk"
                        | "shortid"
                        | "short-id"
                        | "short_id"
                        | "hwid"
                        | "server"
                        | "address"
                        | "host"
                        | "domain"
                        | "domain_keyword"
                )
        }
        fn collect(
            value: &Value,
            redact: bool,
            candidates: &mut BTreeSet<String>,
            left: &mut usize,
        ) -> Option<()> {
            match value {
                Value::Object(object) => {
                    for (key, value) in object {
                        collect(value, redact || sensitive(key), candidates, left)?;
                    }
                }
                Value::Array(values) => {
                    for value in values {
                        collect(value, redact, candidates, left)?;
                    }
                }
                Value::String(value) if redact && !value.is_empty() => {
                    *left = left.checked_sub(value.len())?;
                    candidates.insert(value.clone());
                    let escaped = serde_json::to_string(value).expect("string serializable");
                    candidates.insert(escaped[1..escaped.len() - 1].to_owned());
                    let encoded = percent_encoding::utf8_percent_encode(
                        value,
                        percent_encoding::NON_ALPHANUMERIC,
                    )
                    .to_string();
                    if encoded.contains('%') {
                        let mut lower = encoded.clone().into_bytes();
                        for i in 0..lower.len() {
                            if lower[i] == b'%' {
                                lower[i + 1..i + 3].make_ascii_lowercase();
                            }
                        }
                        candidates.insert(String::from_utf8(lower).expect("percent-encoded ASCII"));
                    }
                    candidates.insert(encoded);
                }
                _ => {}
            }
            Some(())
        }
        let mut candidates = BTreeSet::new();
        let mut left = SECRET_INPUT_BUDGET;
        if collect(config, false, &mut candidates, &mut left).is_none() {
            return Self {
                values: Some(regex(r".+")),
            };
        }
        Self::from_values(candidates)
    }

    fn from_values(values: BTreeSet<String>) -> Self {
        let mut values: Vec<_> = values.into_iter().collect();
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        // In unusually large native configs, suppress output if the expression cannot be
        // compiled. There must never be a fallback which drops only the known-secret check.
        let values = if values.iter().map(String::len).sum::<usize>() > 16_384 {
            Some(regex(r".+"))
        } else if values.is_empty() {
            None
        } else {
            let pattern = values
                .iter()
                .map(|value| regex::escape(value))
                .collect::<Vec<_>>()
                .join("|");
            Some(Regex::new(&pattern).unwrap_or_else(|_| regex(r".+")))
        };
        Self { values }
    }

    fn message(&self, line: &str) -> Option<(Severity, String)> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let (severity, message) = classify(line);
        let message = if SENSITIVE_FIELD.is_match(message)
            || CONFIG.is_match(message)
            || message.contains("-----BEGIN ")
            || message.contains("-----END ")
        {
            Cow::Borrowed("[redacted sensitive core output]")
        } else {
            redact_fragments(message, self.values.as_ref())
        };
        let mut message = message.into_owned();
        if message.len() > MAX_LINE {
            let end = (0..=MAX_LINE - 3)
                .rev()
                .find(|&index| message.is_char_boundary(index))
                .unwrap_or(0);
            message.truncate(end);
            message.push('…');
        }
        Some((severity, message))
    }
}

fn redact_fragments<'a>(message: &'a str, values: Option<&Regex>) -> Cow<'a, str> {
    let patterns = [&*URL, &*OPAQUE].into_iter().chain(values);
    let mut spans: Vec<_> = patterns
        .flat_map(|pattern| pattern.find_iter(message).map(|piece| piece.range()))
        .collect();
    if spans.is_empty() {
        return Cow::Borrowed(message);
    }
    spans.sort_unstable_by_key(|span| span.start);
    let mut result = String::new();
    let mut end = 0;
    for span in spans {
        if span.start >= end {
            result.push_str(&message[end..span.start]);
            result.push_str("[redacted]");
        }
        end = end.max(span.end);
    }
    result.push_str(&message[end..]);
    Cow::Owned(result)
}

fn safe_character(ch: char) -> bool {
    !ch.is_control()
        && !matches!(ch,
        '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn clean_text(line: &str) -> Cow<'_, str> {
    let stripped = ESCAPE.replace_all(line, "");
    if stripped.chars().all(safe_character) {
        stripped
    } else {
        Cow::Owned(stripped.chars().filter(|&ch| safe_character(ch)).collect())
    }
}

fn classify(line: &str) -> (Severity, &str) {
    if let Some(frame) = LOGRUS.captures(line) {
        let severity = Severity::parse(&frame[1]).unwrap_or(Severity::Unknown);
        let msg = frame.get(2).expect("message matched").as_str();
        // Keep escaped content escaped. Decoding it would introduce new control characters.
        return (
            severity,
            msg.strip_prefix('"')
                .and_then(|msg| msg.strip_suffix('"'))
                .unwrap_or(msg),
        );
    }
    if line.starts_with("Failed to start:") {
        return (Severity::Error, line);
    }
    if line.starts_with("fatal error:") || line.starts_with("panic:") {
        return (Severity::Fatal, line);
    }
    if let Some(frame) = PREFIX.captures(line) {
        return (
            Severity::parse(&frame[1]).unwrap_or(Severity::Unknown),
            &line[frame.get(0).expect("prefix match").end()..],
        );
    }
    (Severity::Unknown, line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn origin(source: Source) -> Origin {
        Origin::new(
            Core::SingBox,
            Context {
                source,
                session: Some(12),
                operation: Some(8),
                profile: Some("synthetic-profile".into()),
            },
        )
    }

    #[test]
    fn classifies_realistic_core_formats_without_guessing_from_message_words() {
        let cases = [
            (
                "2026/12/03 00:55:26.444789 [Warning] core: Xray 26.11.9 started",
                Severity::Warn,
                "core: Xray 26.11.9 started",
            ),
            (
                "+0300 2026-12-03 00:55:26 \u{1b}[36mINFO\u{1b}[0m sing-box started (0.00s)",
                Severity::Info,
                "sing-box started (0.00s)",
            ),
            (
                "ERROR[0001] [1898701140 30ms] connection refused",
                Severity::Error,
                "[1898701140 30ms] connection refused",
            ),
            (
                r#"time="2026-12-03T00:55:26.804879125+03:00" level=warning msg="Mihomo shutting down""#,
                Severity::Warn,
                "Mihomo shutting down",
            ),
            (
                r#"time="2026-12-03T00:55:26.804879125+03:00" level=fatal msg="Cannot parse configuration" caller="ignored""#,
                Severity::Fatal,
                "Cannot parse configuration",
            ),
            ("[Trace] device ready", Severity::Trace, "device ready"),
            ("DEBUG test message", Severity::Debug, "test message"),
            (
                "unstructured warning\u{202e}\u{007f}\u{1b}]2;injected title\u{0007}",
                Severity::Unknown,
                "unstructured warning",
            ),
            (
                "Failed to start: bad input",
                Severity::Error,
                "Failed to start: bad input",
            ),
            (
                "fatal error: all goroutines are asleep",
                Severity::Fatal,
                "fatal error: all goroutines are asleep",
            ),
        ];
        for (line, severity, message) in cases {
            assert_eq!(
                Redactor::default().message(&clean_text(line)),
                Some((severity, message.into()))
            );
        }
    }

    #[test]
    fn strips_url_secrets_known_values_credentials_and_config_dumps() {
        let redactor = Redactor::config(&serde_json::json!({
            "password":"!x",
            "auth":{"opaque":"my short credential"},
            "privateKey":"sample/012",
            "server":"office.example.test"
        }));
        let tests = [
            (
                "[Info] Dial at https://office.example.test/012?token=short",
                "Dial at [redacted]",
            ),
            (
                "[Info] resolved office.example.test:443",
                "resolved [redacted]:443",
            ),
            (
                "[Info] credential was !x",
                "[redacted sensitive core output]",
            ),
            (
                "[Info] echoed prefix!xsuffix",
                "echoed prefix[redacted]suffix",
            ),
            (
                "[Info] known values: my short credential and sample%2F012",
                "known values: [redacted] and [redacted]",
            ),
            (
                "[Info] Authorization: Bearer abc",
                "[redacted sensitive core output]",
            ),
            (
                r#"time="2026-12-03T00:00:00Z" level=error msg="missing key" password="should-be-ignored""#,
                "missing key",
            ),
            (
                "[Info] invalid input: user:short@example.test",
                "[redacted sensitive core output]",
            ),
            (
                "[Info] open invalid.example.test/sub/a1b2c3",
                "open [redacted]",
            ),
            (
                "[Info] missing fields: {\u{202e}\"password\": \"do not emit\"}",
                "[redacted sensitive core output]",
            ),
            (
                "[Info] payload=ab34e479fdd199ab2468fed0",
                "payload=[redacted]",
            ),
        ];
        for (line, expected) in tests {
            let (_, message) = redactor.message(&clean_text(line)).unwrap();
            assert_eq!(message, expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_lines_and_counts_rate_and_private_material_drops() {
        let (mut output, input) = tokio::io::duplex(32 * 1024);
        let hub = LogHub::default();
        let origin = origin(Source::Test);
        let reader = hub.capture(input, origin.clone(), Stream::Stderr, Arc::default());
        let mut lines = vec![b'a'; MAX_LINE + 30];
        lines.extend_from_slice(b"\n-----BEGIN PRIVATE KEY-----\nnever emit the body\n-----END PRIVATE KEY-----\n\xff\n");
        lines.extend_from_slice(&b"INFO hello\n".repeat(LINES_PER_SECOND + 7));
        lines.extend_from_slice(b"INFO EOF");
        output.write_all(&lines).await.unwrap();
        output.shutdown().await.unwrap();
        reader.await.unwrap();
        let mut cursor = 0;
        let mut received = 0;
        loop {
            let batch = hub.batch(cursor);
            assert!(batch.dropped_total >= 13);
            assert_eq!(batch.missed, 0);
            if batch.entries.is_empty() {
                break;
            }
            for entry in batch.entries {
                assert_eq!(entry.source, Source::Test);
                assert_eq!(entry.instance, origin.instance);
                assert_eq!(entry.stream, Stream::Stderr);
                assert_eq!(entry.message, "hello");
                assert!(chrono::DateTime::parse_from_rfc3339(&entry.timestamp).is_ok());
                received += 1;
            }
            cursor = batch.cursor;
        }
        assert_eq!(
            received + hub.batch(cursor).dropped_total as usize,
            LINES_PER_SECOND + 13
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_capture_admits_every_valid_line_with_or_without_a_subscriber() {
        const PIPES: usize = 16;
        let total = (PIPES * LINES_PER_SECOND) as u64;
        for subscribed in [false, true] {
            let hub = LogHub::default();
            let (setting, rx) = watch::channel(Some(0));
            let display = subscribed.then(|| {
                let mut subscriber = Subscriber::new(hub.clone(), rx);
                tokio::spawn(async move {
                    while let Some(batch) = subscriber.next().await {
                        tokio::task::yield_now().await;
                        assert!(batch.entries.len() <= BATCH);
                        assert_eq!(batch.dropped_total, 0);
                    }
                })
            });
            let fixture = "[Info] outbound proxy handshake completed for example.invalid\n"
                .repeat(LINES_PER_SECOND)
                .into_bytes();
            let tasks: Vec<_> = (0..PIPES)
                .map(|_| {
                    hub.capture(
                        std::io::Cursor::new(fixture.clone()),
                        origin(Source::Test),
                        Stream::Stdout,
                        Arc::default(),
                    )
                })
                .collect();
            for task in tasks {
                task.await.unwrap();
            }

            let mut first = true;
            let mut cursor = 0;
            let mut count = 0;
            loop {
                let batch = hub.batch(cursor);
                assert_eq!(batch.dropped_total, 0, "subscriber enabled: {subscribed}");
                assert_eq!(batch.missed, if first { total - HISTORY as u64 } else { 0 });
                if batch.entries.is_empty() {
                    break;
                }
                first = false;
                for entry in batch.entries {
                    count += 1;
                    assert_eq!(entry.sequence, total - HISTORY as u64 + count as u64);
                }
                cursor = batch.cursor;
            }
            assert_eq!(count, HISTORY);
            assert_eq!(cursor, total);
            drop(setting);
            if let Some(display) = display {
                display.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn replay_ring_reports_gaps_and_resumes_after_cursor() {
        let hub = LogHub::default();
        let origin = origin(Source::Active);
        for sequence in 1..=HISTORY + 3 {
            hub.record(
                &origin,
                Stream::Stdout,
                Severity::Info,
                sequence.to_string(),
            );
        }
        let (tx, rx) = watch::channel(None);
        let mut subscriber = Subscriber::new(hub.clone(), rx);
        assert!(
            tokio::time::timeout(Duration::from_millis(5), subscriber.next())
                .await
                .is_err()
        );
        tx.send_replace(Some(0));
        let replay = subscriber.next().await.unwrap();
        assert_eq!(replay.missed, 3);
        assert_eq!(replay.entries[0].sequence, 4);
        assert_eq!(replay.cursor, 3 + BATCH as u64);
        tx.send_replace(Some((HISTORY + 3) as u64));
        hub.drop_lines(5);
        let dropped = subscriber.next().await.unwrap();
        assert!(dropped.entries.is_empty());
        assert_eq!(dropped.dropped_total, 5);
        hub.record(&origin, Stream::Stdout, Severity::Error, "live".into());
        let live = subscriber.next().await.unwrap();
        assert_eq!(live.entries.len(), 1);
        assert_eq!(live.entries[0].message, "live");
        assert_eq!(live.missed, 0);
    }
}
