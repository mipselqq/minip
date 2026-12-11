use crate::{
    adapter::Core,
    failure::{Cause, Failure, Scope, Stage},
    http,
    routing::{Matcher, Ruleset, RulesetRef, Rulesets},
    runtime::Runner,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{net::SocketAddr, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
use url::Url;

const MAX_BINARY: usize = 16 * 1024 * 1024;
const MAX_SOURCE: usize = 32 * 1024 * 1024;

pub async fn load(
    runner: &Runner,
    sources: &[RulesetRef],
    gateway: Option<SocketAddr>,
) -> Result<Rulesets, Failure> {
    let decoder = runner.require(Core::SingBox)?;
    let client = http::client(gateway, None)?;
    let mut loaded = Rulesets::new();
    for source in sources {
        if loaded.contains_key(source.key()) {
            continue;
        }
        let result = async {
            let body = http::download(&client, raw_url(&source.url), MAX_BINARY).await?;
            if !body.starts_with(b"SRS") {
                return Err(invalid("expected a binary sing-box ruleset"));
            }
            let json = run_decoder(
                &decoder,
                &["decompile", "stdin", "--output", "/dev/stdout"],
                &body,
            )
            .await?;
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
                let check = serde_json::json!({"version":3,"rules":[{"domain_regex":patterns}]})
                    .to_string();
                run_decoder(
                    &decoder,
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
        .await;
        loaded.insert(
            source.key().to_owned(),
            result.map_err(|mut failure| {
                failure.line = Some(source.line);
                failure.message = format!(
                    "Could not load ruleset from {}: {}",
                    source.url.host_str().unwrap_or_default(),
                    failure.message
                );
                failure
            })?,
        );
    }
    Ok(loaded)
}

async fn run_decoder(decoder: &Path, args: &[&str], body: &[u8]) -> Result<Vec<u8>, Failure> {
    let mut child = Command::new(decoder)
        .arg("rule-set")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| invalid("could not start the sing-box ruleset decoder"))?;
    let mut input = child.stdin.take().expect("piped decoder input");
    let mut output = child
        .stdout
        .take()
        .expect("piped decoder output")
        .take(MAX_SOURCE as u64 + 1);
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
