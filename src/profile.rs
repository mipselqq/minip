use crate::adapter::{Core, select};
use base64::{Engine, engine::general_purpose};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use url::Url;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub original_link: Option<String>,
    pub config: Configuration,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum Configuration {
    Share(Share),
    Native { core: Core, outbound: Value },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Share {
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub options: BTreeMap<String, String>,
}

impl Profile {
    pub fn revision(&self) -> String {
        digest(&serde_json::to_vec(&self.config).expect("configuration is serializable"))
    }

    // Used only as a refresh hint after exact matches, and only if unique in both snapshots.
    pub fn source_identity(&self) -> Option<String> {
        let endpoint = match &self.config {
            Configuration::Share(share) => (&share.host[..], u64::from(share.port)),
            Configuration::Native {
                core: Core::Xray,
                outbound,
            } => {
                let settings = &outbound["settings"];
                let server = [&settings["vnext"][0], &settings["servers"][0], settings]
                    .into_iter()
                    .find(|value| value["address"].is_string() && value["port"].is_u64())?;
                (server["address"].as_str()?, server["port"].as_u64()?)
            }
            Configuration::Native { core, outbound } => (
                outbound["server"].as_str()?,
                outbound[if *core == Core::Mihomo {
                    "port"
                } else {
                    "server_port"
                }]
                .as_u64()?,
            ),
        };
        let key = (
            &self.name,
            self.protocol(),
            endpoint.0.to_ascii_lowercase(),
            endpoint.1,
        );
        Some(digest(
            &serde_json::to_vec(&key).expect("source identity is serializable"),
        ))
    }

    pub fn protocol(&self) -> &str {
        match &self.config {
            Configuration::Share(share) => &share.protocol,
            Configuration::Native { outbound, .. } => outbound["protocol"]
                .as_str()
                .or(outbound["type"].as_str())
                .unwrap_or("native"),
        }
    }
}

pub fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

#[derive(Debug, Serialize)]
pub struct Rejection {
    pub entry: usize,
    pub reason: String,
}

#[derive(Default, Debug, Serialize)]
pub struct Import {
    pub profiles: Vec<Profile>,
    pub rejected: Vec<Rejection>,
    pub recognized: bool,
}

impl Import {
    fn push(&mut self, entry: usize, profile: Result<Profile, &'static str>) {
        match profile
            .map_err(str::to_owned)
            .and_then(|profile| select(&profile, Core::Xray).map(|_| profile))
        {
            Ok(profile) => self.profiles.push(profile),
            Err(reason) => self.rejected.push(Rejection { entry, reason }),
        }
    }
}

pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let compact: String = input
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    [
        &general_purpose::STANDARD,
        &general_purpose::STANDARD_NO_PAD,
        &general_purpose::URL_SAFE,
        &general_purpose::URL_SAFE_NO_PAD,
    ]
    .iter()
    .find_map(|engine| engine.decode(&compact).ok())
}

pub fn parse(input: &[u8]) -> Import {
    let Ok(input) = std::str::from_utf8(input) else {
        return Import::default();
    };
    let input = input.trim().trim_start_matches('\u{feff}');
    let decoded = (!input.contains("://") && !input.starts_with(['[', '{']))
        .then(|| decode_base64(input))
        .flatten()
        .and_then(|input| String::from_utf8(input).ok());
    let input = decoded.as_deref().unwrap_or(input).trim();
    let mut result = Import::default();
    let structured = if input.starts_with(['[', '{']) {
        serde_json::from_str(input).ok()
    } else if input
        .lines()
        .any(|line| line.trim_start().starts_with("proxies:"))
    {
        serde_yaml::from_str(input).ok()
    } else {
        None
    };
    if let Some(value) = structured {
        parse_structured(value, &mut result);
    } else if input.contains("://") && !input.starts_with('<') {
        result.recognized = true;
        for (index, entry) in input
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
        {
            result.push(index + 1, parse_link(entry.trim()));
        }
    }
    result
}

fn parse_structured(value: Value, result: &mut Import) {
    if let Some(entries) = value["proxies"].as_array() {
        result.recognized = true;
        for (index, outbound) in entries.iter().enumerate() {
            result.push(
                index + 1,
                native(Core::Mihomo, outbound.clone(), outbound["name"].as_str()),
            );
        }
        return;
    }
    let entries = match value {
        Value::Array(entries) => entries,
        value if value["outbounds"].is_array() => vec![value],
        _ => return,
    };
    result.recognized = true;
    for (index, row) in entries.into_iter().enumerate() {
        result.push(index + 1, native_row(row));
    }
}

fn native_row(row: Value) -> Result<Profile, &'static str> {
    if let Some(link) = row.as_str() {
        return parse_link(link);
    }
    let outbounds = row["outbounds"]
        .as_array()
        .ok_or("expected an outbound configuration")?;
    let core = if outbounds.iter().any(|o| o["protocol"].is_string()) {
        Core::Xray
    } else {
        Core::SingBox
    };
    let mut candidates = outbounds.iter().filter(|outbound| {
        let kind = outbound["protocol"].as_str().or(outbound["type"].as_str());
        !matches!(
            kind,
            Some("freedom" | "direct" | "blackhole" | "block" | "dns")
        )
    });
    let outbound = candidates.next().ok_or("no server outbound")?;
    if candidates.next().is_some() || !row["routing"]["balancers"].is_null() {
        return Err(
            "multiple dependent outbounds or routing balancers require a provider configuration graph",
        );
    }
    native(
        core,
        outbound.clone(),
        row["remarks"].as_str().or(row["name"].as_str()),
    )
}

fn native(core: Core, outbound: Value, name: Option<&str>) -> Result<Profile, &'static str> {
    if !outbound.is_object() {
        return Err("expected a server object");
    }
    Ok(Profile {
        original_link: None,
        name: name
            .or(outbound["tag"].as_str())
            .unwrap_or("Imported server")
            .to_owned(),
        config: Configuration::Native { core, outbound },
    })
}

fn decoded(input: &str) -> Result<String, &'static str> {
    percent_decode_str(input)
        .decode_utf8()
        .map(|value| value.into_owned())
        .map_err(|_| "invalid URL encoding")
}

pub fn parse_link(input: &str) -> Result<Profile, &'static str> {
    let (scheme, payload) = input.split_once("://").ok_or("expected a server link")?;
    if scheme == "vmess" && !payload.contains('@') {
        let mut profile = vmess(payload)?;
        profile.original_link = Some(input.to_owned());
        return Ok(profile);
    }
    let original_link = Some(input.to_owned());
    let normalized;
    let input = if scheme == "ss" {
        normalized = normalize_ss(payload)?;
        normalized.as_str()
    } else {
        input
    };
    let url = Url::parse(input).map_err(|_| "invalid server URL")?;
    let protocol = match scheme {
        "ss" => "shadowsocks",
        "hy2" => "hysteria2",
        "socks5" => "socks",
        "http-proxy" => "http",
        "https-proxy" => "https",
        other => other,
    };
    let host = match url.host().ok_or("missing server address")? {
        url::Host::Ipv6(address) => address.to_string(),
        host => host.to_string(),
    };
    let port = url
        .port()
        .or(match protocol {
            "hysteria2" | "trojan" | "https" | "anytls" => Some(443),
            "http" => Some(80),
            _ => None,
        })
        .filter(|port| *port != 0)
        .ok_or("missing server port")?;
    let mut options = BTreeMap::new();
    for (key, value) in url.query_pairs() {
        if options
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err("duplicate server parameter");
        }
    }
    let mut username = decoded(url.username())?;
    let mut password = decoded(url.password().unwrap_or_default())?;
    if scheme == "ss" && password.is_empty() {
        let value = decode_base64(&username)
            .and_then(|data| String::from_utf8(data).ok())
            .ok_or("invalid Shadowsocks credentials")?;
        let (method, secret) = value
            .split_once(':')
            .ok_or("invalid Shadowsocks credentials")?;
        username = method.to_owned();
        password = secret.to_owned();
    }
    Ok(Profile {
        original_link,
        name: url
            .fragment()
            .map(decoded)
            .transpose()?
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| host.clone()),
        config: Configuration::Share(Share {
            protocol: protocol.to_owned(),
            host,
            port,
            username,
            password,
            options,
        }),
    })
}

fn normalize_ss(payload: &str) -> Result<String, &'static str> {
    let (authority, suffix) = payload
        .find(['#', '?'])
        .map(|i| payload.split_at(i))
        .unwrap_or((payload, ""));
    if authority.contains('@') {
        return Ok(format!("ss://{payload}"));
    }
    let decoded = decode_base64(authority)
        .and_then(|data| String::from_utf8(data).ok())
        .ok_or("invalid Shadowsocks authority")?;
    let (credentials, endpoint) = decoded
        .rsplit_once('@')
        .ok_or("invalid Shadowsocks authority")?;
    let credentials = general_purpose::URL_SAFE_NO_PAD.encode(credentials);
    Ok(format!("ss://{credentials}@{endpoint}{suffix}"))
}

fn vmess(payload: &str) -> Result<Profile, &'static str> {
    let payload = payload.split('#').next().unwrap_or_default();
    let bytes = decode_base64(payload).ok_or("invalid VMess encoding")?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid VMess JSON")?;
    let value = value.as_object().ok_or("expected VMess object")?;
    let mut options = BTreeMap::new();
    let mut reserved = HashSet::new();
    for (key, target) in [
        ("v", ""),
        ("ps", ""),
        ("add", ""),
        ("port", ""),
        ("id", ""),
        ("aid", "alterId"),
        ("scy", "cipher"),
        ("net", "type"),
        ("type", "headerType"),
        ("tls", "security"),
        ("host", "host"),
        ("path", "path"),
        ("sni", "sni"),
        ("fp", "fp"),
        ("alpn", "alpn"),
    ] {
        reserved.insert(key);
        if !target.is_empty()
            && let Some(field) = value.get(key)
        {
            let field = field
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| field.to_string());
            if !field.is_empty() {
                options.insert(target.to_owned(), field);
            }
        }
    }
    if value.keys().any(|key| !reserved.contains(key.as_str())) {
        return Err("unsupported VMess JSON parameter");
    }
    let host = value
        .get("add")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("missing server address")?
        .to_owned();
    let port = value
        .get("port")
        .and_then(|value| {
            value
                .as_str()
                .and_then(|port| port.parse().ok())
                .or_else(|| value.as_u64().and_then(|port| port.try_into().ok()))
        })
        .filter(|port| *port != 0)
        .ok_or("invalid server port")?;
    let username = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing VMess UUID")?
        .to_owned();
    let name = value
        .get("ps")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(&host)
        .to_owned();
    Ok(Profile {
        original_link: None,
        name,
        config: Configuration::Share(Share {
            protocol: "vmess".into(),
            host,
            port,
            username,
            password: String::new(),
            options,
        }),
    })
}
