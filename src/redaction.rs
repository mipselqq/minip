use regex::Regex;
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeSet, sync::LazyLock};
use url::Url;

const SECRET_INPUT_BUDGET: usize = 8192;
const MASKED: &str = "[redacted]";

fn regex(expression: &str) -> Regex {
    Regex::new(expression).expect("valid redaction pattern")
}

static ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])"));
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
pub(crate) struct Redactor {
    values: Option<Regex>,
    known: BTreeSet<String>,
    suppress: bool,
}

impl Redactor {
    pub(crate) fn config(config: &Value) -> Self {
        let mut redactor = Self::default();
        redactor.add_config(config);
        redactor
    }

    pub(crate) fn add_config(&mut self, config: &Value) {
        if self.suppress {
            return;
        }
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
                        | "echconfiglist"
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
        let mut left = SECRET_INPUT_BUDGET;
        let known = &mut self.known;
        if collect(config, false, known, &mut left).is_none()
            || known.iter().map(String::len).sum::<usize>() > 16_384
        {
            self.suppress = true;
        } else if !known.is_empty() {
            let mut values: Vec<_> = known.iter().collect();
            values.sort_by_key(|value| std::cmp::Reverse(value.len()));
            let pattern = values
                .iter()
                .map(|value| regex::escape(value))
                .collect::<Vec<_>>()
                .join("|");
            match Regex::new(&pattern) {
                Ok(regex) => self.values = Some(regex),
                Err(_) => self.suppress = true,
            }
        }
        if self.suppress {
            self.known.clear();
            self.values = None;
        }
    }

    pub(crate) fn text<'a>(&self, message: &'a str) -> Cow<'a, str> {
        if self.suppress
            || SENSITIVE_FIELD.is_match(message)
            || CONFIG.is_match(message)
            || message.contains("-----BEGIN ")
            || message.contains("-----END ")
        {
            Cow::Borrowed("[redacted sensitive core output]")
        } else {
            redact_fragments(message, self.values.as_ref())
        }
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
            result.push_str(MASKED);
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

pub(crate) fn clean_text(line: &str) -> Cow<'_, str> {
    let stripped = ESCAPE.replace_all(line, "");
    if stripped.chars().all(safe_character) {
        stripped
    } else {
        Cow::Owned(stripped.chars().filter(|&ch| safe_character(ch)).collect())
    }
}

pub(crate) fn link_endpoint(input: &str, resolved: Option<(&str, u16)>) -> Option<String> {
    let (scheme, payload) = input.split_once("://")?;
    if scheme.is_empty()
        || scheme.len() > 16
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return None;
    }

    // Derive a display link from the endpoint only, including for encoded links.
    // The original authority, path, query and fragment can contain credentials.
    let has_user_info = payload.split(['/', '?', '#']).next()?.contains('@');
    let endpoint = match resolved {
        Some((host, port)) => Some((host.to_owned(), Some(port))),
        _ if !has_user_info
            && (scheme.eq_ignore_ascii_case("vmess") || scheme.eq_ignore_ascii_case("ss")) =>
        {
            None
        }
        _ => Url::parse(input)
            .ok()
            .filter(|url| has_user_info || url.port().is_some())
            .and_then(|url| url.host_str().map(|host| (host.to_owned(), url.port()))),
    };
    let host_port = endpoint.and_then(|(host, port)| {
        let host = match host.parse::<std::net::Ipv6Addr>() {
            Ok(address) => format!("[{address}]"),
            Err(_) => host,
        };
        let host = url::Host::parse(&host).ok()?;
        Some(match port {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        })
    });
    Some(format!(
        "{scheme}://{}",
        host_port.as_deref().unwrap_or(MASKED)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_link_contains_only_scheme_and_endpoint() {
        assert_eq!(
            link_endpoint(
                "vless://private-id:private-password@example.test:8443/path-secret?pbk=key#private-label",
                None,
            ).as_deref(),
            Some("vless://example.test:8443")
        );
        assert_eq!(
            link_endpoint("vmess://opaque-credentials", Some(("2001:db8::1", 443))).as_deref(),
            Some("vmess://[2001:db8::1]:443")
        );
        assert_eq!(
            link_endpoint("SS://opaque-credentials:12345", None).as_deref(),
            Some("SS://[redacted]")
        );
        assert_eq!(
            link_endpoint("vless://bare-token", None).as_deref(),
            Some("vless://[redacted]")
        );
    }
}
