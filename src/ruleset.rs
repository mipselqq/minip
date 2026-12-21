use crate::{
    adapter::Core,
    failure::{Cause, Failure, Scope, Stage},
    http,
    refresh::ChunkedLoader,
    routing::{Matcher, Ruleset, RulesetRef, Rulesets},
    runtime::Runner,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    collections::HashSet, net::SocketAddr, path::Path, process::Stdio, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use url::Url;

const MAX_BINARY: usize = 16 * 1024 * 1024;
const MAX_SOURCE: usize = 32 * 1024 * 1024;

pub enum LoadMode<'a> {
    Atomic,
    Scheduled(&'a mut Vec<Failure>),
}

pub async fn load(
    runner: &Runner,
    sources: &[RulesetRef],
    gateway: Option<SocketAddr>,
    loader: &ChunkedLoader,
    mut mode: LoadMode<'_>,
) -> Result<Rulesets, Failure> {
    let decoder = runner.require(Core::SingBox)?;
    let client = http::client(gateway, None)?;
    let mut loaded = Rulesets::new();
    let mut seen = HashSet::new();
    let unique: Vec<_> = sources
        .iter()
        .filter(|source| seen.insert(source.key()))
        .collect();
    for chunk in unique.chunks(loader.limit()) {
        let requests = chunk
            .iter()
            .map(|source| load_one(&client, &decoder, source, loader));
        // Inspect results in source order so diagnostics retain the first line.
        let results = futures_util::future::join_all(requests).await;
        for (source, result) in chunk.iter().zip(results) {
            match result {
                Ok(entry) => {
                    loaded.insert(source.key().to_owned(), entry);
                }
                Err(mut failure) => {
                    failure.line = Some(source.line);
                    failure.message = format!(
                        "Could not load ruleset from {}: {}",
                        source.url.host_str().unwrap_or_default(),
                        failure.message
                    );
                    match &mut mode {
                        LoadMode::Atomic => return Err(failure),
                        LoadMode::Scheduled(errors) => errors.push(failure),
                    }
                }
            }
        }
    }
    if loaded.is_empty()
        && let LoadMode::Scheduled(errors) = mode
        && !errors.is_empty()
    {
        return Err(errors.remove(0));
    }
    Ok(loaded)
}

async fn load_one(
    client: &reqwest::Client,
    decoder: &Path,
    source: &RulesetRef,
    loader: &ChunkedLoader,
) -> Result<Arc<Ruleset>, Failure> {
    let _slot = loader.acquire().await;
    let body = http::download(client, raw_url(&source.url), MAX_BINARY).await?;
    if !body.starts_with(b"SRS") {
        return Err(invalid("expected a binary sing-box ruleset"));
    }
    let json = run_decoder(decoder, &["decompile", "stdin"], &body).await?;
    let rules = tokio::task::spawn_blocking(move || translate(&json))
        .await
        .map_err(|_| invalid("could not translate the sing-box ruleset"))??;
    let patterns: Vec<_> = rules
        .iter()
        .filter_map(|rule| match rule {
            Matcher::Regex(pattern) => Some(pattern),
            _ => None,
        })
        .collect();
    if !patterns.is_empty() {
        let check =
            serde_json::json!({"version":3,"rules":[{"domain_regex":patterns}]}).to_string();
        run_decoder(
            decoder,
            &["match", "stdin", "example.invalid"],
            check.as_bytes(),
        )
        .await?;
    }
    Ok(Arc::new(Ruleset {
        checked_at: chrono::Utc::now().timestamp(),
        rules,
    }))
}

async fn run_decoder(decoder: &Path, args: &[&str], body: &[u8]) -> Result<Vec<u8>, Failure> {
    let mut command = crate::platform::owned_command(decoder);
    command.arg("rule-set").args(args);
    #[cfg(unix)]
    let (stdout, reader) = crate::platform::reopenable_stdout()
        .map_err(|_| invalid("could not open the sing-box ruleset output"))?;
    #[cfg(unix)]
    if args[0] == "decompile" {
        command.args(["--output", "/dev/stdout"]);
    }
    #[cfg(windows)]
    let directory =
        tempfile::tempdir().map_err(|_| invalid("could not create ruleset directory"))?;
    #[cfg(windows)]
    let stdout = {
        command.current_dir(directory.path());
        Stdio::piped()
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| invalid("could not start the sing-box ruleset decoder"))?;
    drop(command);
    let mut input = child.stdin.take().expect("piped decoder input");
    #[cfg(windows)]
    let reader = child.stdout.take().expect("piped decoder output");
    let mut output = reader.take(MAX_SOURCE as u64 + 1);
    let mut result = Vec::new();
    timeout(Duration::from_secs(12), async {
        let write = async move { input.write_all(body).await };
        tokio::try_join!(write, output.read_to_end(&mut result))
            .map_err(|_| invalid("could not run the sing-box ruleset decoder"))?;
        if result.len() > MAX_SOURCE {
            return Err(invalid("decoded ruleset exceeds the size limit"));
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            return Err(invalid("invalid or unsupported sing-box ruleset"));
        }
        #[cfg(windows)]
        if args[0] == "decompile" {
            let file = std::fs::File::open(directory.path().join("stdin.json"))
                .map_err(|_| invalid("missing decoded ruleset"))?;
            result.clear();
            std::io::Read::read_to_end(
                &mut std::io::Read::take(file, MAX_SOURCE as u64 + 1),
                &mut result,
            )
            .map_err(|_| invalid("could not read decoded ruleset"))?;
            if result.len() > MAX_SOURCE {
                return Err(invalid("decoded ruleset exceeds the size limit"));
            }
        }
        Ok(result)
    })
    .await
    .map_err(|_| invalid("sing-box ruleset decoding timed out"))?
}

fn raw_url(url: &Url) -> Url {
    let mut parts = url.path().trim_start_matches('/').splitn(4, '/');
    if url.host_str() == Some("github.com")
        && url.port().is_none()
        && let (Some(owner), Some(repo), Some("blob"), Some(file)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
    {
        let mut raw = url.clone();
        raw.set_host(Some("raw.githubusercontent.com"))
            .expect("valid host");
        raw.set_path(&format!("/{owner}/{repo}/{file}"));
        return raw;
    }
    url.clone()
}

fn invalid(message: impl Into<String>) -> Failure {
    Failure::new(
        Scope::Operation,
        Stage::Validation,
        Cause::InvalidResponse,
        message,
    )
}

fn translate(json: &[u8]) -> Result<Vec<Matcher>, Failure> {
    #[derive(Deserialize)]
    struct Source {
        rules: Vec<Map<String, Value>>,
    }
    let source: Source =
        serde_json::from_slice(json).map_err(|_| invalid("invalid decoded ruleset"))?;
    let mut translated = Vec::new();
    for rule in source.rules {
        translate_rule(rule, &mut translated)?;
    }
    Ok(translated)
}

fn translate_rule(
    mut rule: Map<String, Value>,
    translated: &mut Vec<Matcher>,
) -> Result<(), Failure> {
    if rule.remove("invert").is_some_and(|value| value != false) {
        return Err(invalid(
            "inverted rules have no portable routing equivalent",
        ));
    }
    if let Some(kind) = rule.remove("type") {
        if kind == "logical" && rule.remove("mode").is_some_and(|mode| mode == "or") {
            let Some(Value::Array(children)) = rule.remove("rules") else {
                return Err(invalid("invalid logical ruleset entry"));
            };
            if rule.is_empty() && !children.is_empty() {
                for child in children {
                    let Value::Object(child) = child else {
                        return Err(invalid("invalid logical ruleset entry"));
                    };
                    translate_rule(child, translated)?;
                }
                return Ok(());
            }
            return Err(invalid("invalid logical ruleset entry"));
        }
        if kind != "default" {
            return Err(invalid(
                "this logical rule has no portable routing equivalent",
            ));
        }
    }
    let initial = translated.len();
    for (field, values) in rule {
        let kind = match field.as_str() {
            "domain" => "domain",
            "domain_suffix" => "suffix",
            "domain_keyword" => "keyword",
            "domain_regex" => "regex",
            "ip_cidr" => "ip",
            _ => return Err(invalid(format!("unsupported ruleset field {field}"))),
        };
        let values = match values {
            Value::Array(values) => values,
            value => vec![value],
        };
        for value in values {
            let text = value
                .as_str()
                .ok_or_else(|| invalid("invalid ruleset match value"))?;
            if text.trim() != text {
                return Err(invalid(
                    "ruleset match values with outer whitespace are unsupported",
                ));
            }
            translated.push(Matcher::parse(kind, text).map_err(invalid)?);
        }
    }
    if translated.len() == initial {
        return Err(invalid(
            "empty ruleset entry has no portable routing equivalent",
        ));
    }
    Ok(())
}
