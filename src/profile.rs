use crate::{
    adapter::{Core, native_profile, select},
    redaction,
    xray_pool::Pool,
};
use base64::{Engine, engine::general_purpose};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::BTreeMap};
use url::Url;

const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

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
    XrayPool(Pool),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
// Core-neutral connection settings, also populated by the share-link parsers.
pub struct Share {
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub options: BTreeMap<String, String>,
}

impl Profile {
    pub(crate) fn portable(&self) -> Result<Cow<'_, Share>, &'static str> {
        match &self.config {
            Configuration::Share(settings) => Ok(Cow::Borrowed(settings)),
            Configuration::Native { core, outbound } => {
                native_profile::decode(*core, outbound).map(Cow::Owned)
            }
            Configuration::XrayPool(_) => Err("provider server pool requires Xray"),
        }
    }

    pub fn connection_url(&self) -> Option<Cow<'_, str>> {
        if let Some(link) = &self.original_link {
            return Some(Cow::Borrowed(link));
        }
        self.portable().ok()?.url(&self.name).map(Cow::Owned)
    }

    pub(crate) fn has_connection_url(&self, portable: Result<&Share, &'static str>) -> bool {
        self.original_link.is_some()
            || portable.is_ok_and(|settings| settings.url_scheme().is_some())
    }

    pub fn revision(&self) -> String {
        digest(&serde_json::to_vec(&self.config).expect("configuration is serializable"))
    }

    pub(crate) fn measurement_revision(&self, background_balancing: bool) -> String {
        let revision = self.revision();
        if self.is_xray_pool() {
            digest(format!("xray-pool/{background_balancing}/{revision}").as_bytes())
        } else {
            revision
        }
    }

    pub(crate) fn is_xray_pool(&self) -> bool {
        matches!(&self.config, Configuration::XrayPool(_))
    }

    // Used only as a refresh hint after exact matches, and only if unique in both snapshots.
    pub fn source_identity(&self) -> Option<String> {
        let endpoint = match &self.config {
            Configuration::Share(share) => (&share.host[..], u64::from(share.port)),
            Configuration::Native {
                core: Core::Xray,
                outbound,
            } => xray_endpoint(outbound)?,
            Configuration::Native { core, outbound } => (
                outbound["server"].as_str()?,
                outbound[if *core == Core::Mihomo {
                    "port"
                } else {
                    "server_port"
                }]
                .as_u64()?,
            ),
            Configuration::XrayPool(pool) => xray_endpoint(pool.fallback_outbound()?)?,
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
            Configuration::XrayPool(_) => "xray-pool",
        }
    }
}

impl Share {
    fn url_scheme(&self) -> Option<&'static str> {
        if self.port == 0
            || url::Host::parse(&self.host).is_err()
                && self.host.parse::<std::net::Ipv6Addr>().is_err()
        {
            return None;
        }
        match self.protocol.as_str() {
            "vmess"
                if uuid::Uuid::try_parse(&self.username).is_ok()
                    && self.options.keys().all(|key| vmess_url_key(key).is_some()) =>
            {
                Some("vmess")
            }
            "vless" if uuid::Uuid::try_parse(&self.username).is_ok() => Some("vless"),
            "hysteria2" if !self.username.is_empty() => Some("hysteria2"),
            "trojan" if !self.username.is_empty() => Some("trojan"),
            "anytls" if !self.username.is_empty() => Some("anytls"),
            "shadowsocks" if !self.username.is_empty() && !self.password.is_empty() => Some("ss"),
            "http" => Some("http-proxy"),
            "https" => Some("https-proxy"),
            "socks" => Some("socks5"),
            _ => None,
        }
    }

    fn url(&self, name: &str) -> Option<String> {
        let scheme = self.url_scheme()?;
        if scheme == "vmess" {
            let mut fields = json!({
                "v":"2", "ps":name, "add":self.host, "port":self.port,
                "id":self.username, "net":"tcp", "aid":"0", "scy":"auto"
            });
            for (key, value) in &self.options {
                fields[vmess_url_key(key)?] = json!(value);
            }
            return Some(format!(
                "vmess://{}",
                general_purpose::STANDARD.encode(fields.to_string())
            ));
        }
        let host = match self.host.parse::<std::net::Ipv6Addr>() {
            Ok(ip) => format!("[{ip}]"),
            Err(_) => url::Host::parse(&self.host).ok()?.to_string(),
        };
        let auth = if scheme == "ss" {
            general_purpose::URL_SAFE_NO_PAD.encode(format!("{}:{}", self.username, self.password))
        } else if self.password.is_empty() {
            utf8_percent_encode(&self.username, URI_COMPONENT).to_string()
        } else {
            format!(
                "{}:{}",
                utf8_percent_encode(&self.username, URI_COMPONENT),
                utf8_percent_encode(&self.password, URI_COMPONENT)
            )
        };
        let separator = if auth.is_empty() { "" } else { "@" };
        let mut url =
            Url::parse(&format!("{scheme}://{auth}{separator}{host}:{}", self.port)).ok()?;
        if !self.options.is_empty() {
            url.query_pairs_mut().extend_pairs(&self.options);
        }
        url.set_fragment(Some(&utf8_percent_encode(name, URI_COMPONENT).to_string()));
        Some(url.into())
    }
}

fn vmess_url_key(option: &str) -> Option<&str> {
    Some(match option {
        "type" => "net",
        "security" => "tls",
        "cipher" => "scy",
        "alterId" => "aid",
        "host" | "path" | "sni" | "fp" | "alpn" | "insecure" => option,
        _ => return None,
    })
}

fn xray_endpoint(outbound: &Value) -> Option<(&str, u64)> {
    let settings = &outbound["settings"];
    [&settings["vnext"][0], &settings["servers"][0], settings]
        .into_iter()
        .find_map(|server| Some((server["address"].as_str()?, server["port"].as_u64()?)))
}

pub fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

#[derive(Debug, Serialize)]
pub struct Rejection {
    pub entry: usize,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Default, Debug, Serialize)]
pub struct Import {
    pub profiles: Vec<Profile>,
    pub rejected: Vec<Rejection>,
    pub recognized: bool,
}

impl Import {
    fn push(&mut self, entry: usize, input: Option<&str>, profile: Result<Profile, &'static str>) {
        let reason = match &profile {
            Ok(profile) => select(profile, Core::Xray).err(),
            Err(reason) => Some((*reason).to_owned()),
        };
        if let Some(reason) = reason {
            let resolved = profile
                .as_ref()
                .ok()
                .and_then(|profile| match &profile.config {
                    Configuration::Share(share) => Some((share.host.as_str(), share.port)),
                    Configuration::Native { .. } | Configuration::XrayPool(_) => None,
                });
            let link = input.and_then(|input| redaction::link_endpoint(input, resolved));
            self.rejected.push(Rejection {
                entry,
                reason,
                link,
            });
        } else if let Ok(profile) = profile {
            self.profiles.push(profile);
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
            let link = entry.trim();
            result.push(index + 1, Some(link), parse_link(link));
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
                None,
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
        match row {
            Value::String(link) => result.push(index + 1, Some(&link), parse_link(&link)),
            row => result.push(index + 1, None, native_row(row)),
        }
    }
}

fn native_row(row: Value) -> Result<Profile, &'static str> {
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
        if core == Core::Xray {
            let pool = Pool::from_provider(&row, outbounds)?;
            return Ok(Profile {
                name: row["remarks"]
                    .as_str()
                    .or(row["name"].as_str())
                    .unwrap_or("Xray server pool")
                    .to_owned(),
                original_link: None,
                config: Configuration::XrayPool(pool),
            });
        }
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
    let plaintext = matches!(value.get("tls"), None | Some(Value::Null))
        || matches!(value.get("tls").and_then(Value::as_str), Some("" | "none"));
    let mut options = BTreeMap::new();
    for (key, field) in value {
        let target = match key.as_str() {
            "v" | "ps" | "name" | "test_name" | "add" | "port" | "id" => continue,
            "scy" | "type" | "tls" | "sni" | "fp" | "alpn" if field.is_null() => continue,
            "type"
                if field.as_str() == Some("---")
                    && value.get("net").and_then(Value::as_str) == Some("ws") =>
            {
                continue;
            }
            "aid" => "alterId",
            "scy" => "cipher",
            "net" => "type",
            "type" => "headerType",
            "tls" => "security",
            "sni" | "fp" | "alpn" if plaintext && field.is_string() => continue,
            "skip-cert-verify" | "allowInsecure" | "allowinsecure" | "insecure"
                if plaintext
                    && (field.is_boolean()
                        || matches!(field.as_str(), Some("" | "0" | "1" | "true" | "false"))) =>
            {
                continue;
            }
            "host" | "path" | "sni" | "fp" | "alpn" | "insecure" => key,
            "skip-cert-verify" | "allowInsecure" | "allowinsecure" => "allowInsecure",
            // Some QR exporters include these fields even when no extension is enabled.
            "batch" | "cp" | "cs" | "dialMode" | "ech" | "echConfigList" | "echServerKeys"
            | "esr" | "fakehost_domain" | "interval" | "length" | "mux" | "muxConcurrency"
            | "packets" | "pcs" | "pqv" | "serviceName" | "tut" | "vcn" | "xhttp_extra"
            | "nation"
                if field.as_str() == Some("") =>
            {
                continue;
            }
            "serverPort" if field.as_u64() == Some(0) || field.as_str() == Some("0") => continue,
            "security" if field.is_string() && value.get("scy") == Some(field) => continue,
            _ => return Err("unsupported VMess JSON parameter"),
        };
        let field = field
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| field.to_string());
        if field.is_empty() {
            continue;
        }
        if options
            .get(target)
            .is_some_and(|previous| previous != &field)
        {
            return Err("conflicting TLS verification options");
        }
        options.insert(target.to_owned(), field);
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
    let name = ["ps", "name"]
        .into_iter()
        .filter_map(|key| value.get(key).and_then(Value::as_str))
        .find(|value| !value.is_empty())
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
