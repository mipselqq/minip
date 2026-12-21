pub(crate) mod live_routing;
pub(crate) mod native_profile;
pub(crate) mod provider;

use crate::{
    profile::{Configuration, Profile, Share},
    routing::{Action, Matcher, Policy},
    state::https_url,
    xray_pool::{Pool, observatory},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Core {
    #[default]
    Xray,
    SingBox,
    Mihomo,
}

impl Core {
    pub const ALL: [Self; 3] = [Self::Xray, Self::SingBox, Self::Mihomo];

    pub(crate) fn description(self) -> CoreDescription {
        let (name, description) = match self {
            Self::Xray => (
                "Xray",
                "Choose for XHTTP or Xray server pools.\nLive reload for compatible profiles. Lowest RAM use in local benchmarks.",
            ),
            Self::SingBox => (
                "sing-box",
                "Choose for Hysteria 2 or TUIC.\nLowest CPU use per GiB in local Hysteria 2 tests.",
            ),
            Self::Mihomo => (
                "Mihomo",
                "Choose for Snell, Mieru, or live reload with SOCKS5.\nUsed less CPU per GiB than Xray in local VLESS + TLS and SOCKS5 tests.",
            ),
        };
        CoreDescription {
            value: self,
            name,
            description,
        }
    }

    fn tag_field(self) -> &'static str {
        match self {
            Self::Xray | Self::SingBox => "tag",
            Self::Mihomo => "name",
        }
    }

    pub fn binary(self) -> &'static str {
        match self {
            Self::Xray => "xray",
            Self::SingBox => "sing-box",
            Self::Mihomo => "mihomo",
        }
    }

    pub fn executable(self, directory: &std::path::Path) -> std::path::PathBuf {
        directory
            .join(self.binary())
            .with_extension(std::env::consts::EXE_EXTENSION)
    }

    pub(crate) fn enable_logs(self, config: &mut Value) {
        match self {
            Self::Xray => config["log"] = json!({"loglevel":"info","access":"none"}),
            Self::SingBox => config["log"] = json!({"level":"info","timestamp":true}),
            Self::Mihomo => config["log-level"] = json!("info"),
        }
    }

    pub fn arguments(self, check: bool) -> &'static [&'static str] {
        match (self, check) {
            (Self::Xray, false) => &["run", "-c", "config.json"],
            (Self::Xray, true) => &["run", "-test", "-c", "config.json"],
            (Self::SingBox, false) => &["run", "-c", "config.json"],
            (Self::SingBox, true) => &["check", "-c", "config.json"],
            (Self::Mihomo, false) => &["-d", ".", "-f", "config.json"],
            (Self::Mihomo, true) => &["-t", "-d", ".", "-f", "config.json"],
        }
    }
}

#[derive(Serialize)]
pub(crate) struct CoreDescription {
    value: Core,
    name: &'static str,
    description: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Choice {
    pub core: Core,
    pub reason: String,
}

fn explain_rejections(rejections: &[(Core, &'static str)]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for &(core, reason) in rejections {
        if let Some((_, cores)) = groups.iter_mut().find(|(message, _)| *message == reason) {
            cores.push(core.binary());
        } else {
            groups.push((reason, vec![core.binary()]));
        }
    }
    groups
        .into_iter()
        .map(|(reason, cores)| format!("{}: {reason}", cores.join(", ")))
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn select(profile: &Profile, preferred: Core) -> Result<Choice, String> {
    let portable = profile.portable();
    select_with_profile(
        profile,
        portable.as_deref().map_err(|&error| error),
        preferred,
    )
}

pub(crate) fn select_with_profile(
    profile: &Profile,
    portable: Result<&Share, &'static str>,
    preferred: Core,
) -> Result<Choice, String> {
    let ranking = if portable.is_ok_and(|settings| settings.protocol == "hysteria2")
        || profile.protocol() == "hysteria2"
    {
        [Core::SingBox, Core::Mihomo, Core::Xray]
    } else {
        Core::ALL
    };
    let mut why = Vec::new();
    for core in [preferred]
        .into_iter()
        .chain(ranking.into_iter().filter(|core| *core != preferred))
    {
        let capability = match &profile.config {
            Configuration::XrayPool(pool) if core == Core::Xray => pool.validate(),
            _ => outbound_with_profile(profile, portable, core).map(|_| ()),
        };
        match capability {
            Ok(_) => {
                let reason = if core == preferred {
                    "preferred adapter supports this configuration".to_owned()
                } else {
                    format!(
                        "selected by capability ranking; {}",
                        explain_rejections(&why)
                    )
                };
                return Ok(Choice { core, reason });
            }
            Err(error) => why.push((core, error)),
        }
    }
    Err(explain_rejections(&why))
}

fn outbound(profile: &Profile, core: Core) -> Result<Value, &'static str> {
    let portable = profile.portable();
    outbound_with_profile(profile, portable.as_deref().map_err(|&error| error), core)
}

fn outbound_with_profile(
    profile: &Profile,
    portable: Result<&Share, &'static str>,
    core: Core,
) -> Result<Value, &'static str> {
    match &profile.config {
        Configuration::Native {
            core: owner,
            outbound,
        } if *owner == core => {
            let mut outbound = outbound.clone();
            validate_native(core, &outbound)?;
            outbound[core.tag_field()] = json!("proxy");
            Ok(outbound)
        }
        Configuration::Share(_) | Configuration::Native { .. } => share_outbound(portable?, core),
        Configuration::XrayPool(pool) if core == Core::Xray => {
            pool.validate()?;
            let mut outbound = pool
                .fallback_outbound()
                .expect("validated pool fallback")
                .clone();
            outbound["tag"] = json!("proxy");
            Ok(outbound)
        }
        Configuration::XrayPool(_) => Err("server pool requires Xray"),
    }
}

pub(crate) fn validate_native(core: Core, value: &Value) -> Result<(), &'static str> {
    let protocol = value[if core == Core::Xray {
        "protocol"
    } else {
        "type"
    }]
    .as_str()
    .ok_or("missing native protocol")?;
    let allowed: &[&str] = match core {
        Core::Xray => &[
            "vless",
            "vmess",
            "trojan",
            "shadowsocks",
            "socks",
            "http",
            "wireguard",
            "hysteria",
        ],
        Core::SingBox => &[
            "anytls",
            "http",
            "hysteria",
            "hysteria2",
            "naive",
            "shadowtls",
            "shadowsocks",
            "socks",
            "ssh",
            "tor",
            "trojan",
            "tuic",
            "vless",
            "vmess",
        ],
        Core::Mihomo => &[
            "anytls",
            "http",
            "hysteria",
            "hysteria2",
            "mieru",
            "masque",
            "snell",
            "ss",
            "ssr",
            "ssh",
            "socks5",
            "trojan",
            "tuic",
            "vless",
            "vmess",
            "wireguard",
        ],
    };
    if !allowed.contains(&protocol) {
        return Err("unsupported native protocol");
    }
    if contains_unsafe_native_field(value) {
        return Err(
            "native configuration requires an external file, process or outbound dependency",
        );
    }
    Ok(())
}

fn contains_unsafe_native_field(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(contains_unsafe_native_field),
        Value::Object(object) => object.iter().any(|(key, value)| {
            let key = key.to_ascii_lowercase();
            key.ends_with("file")
                || key.ends_with("_path")
                || key.ends_with("-path")
                || matches!(
                    key.as_str(),
                    "detour"
                        | "proxysettings"
                        | "dialer-proxy"
                        | "dialerproxy"
                        | "download_detour"
                        | "command"
                        | "executable"
                        | "exec"
                        | "torrc"
                        | "domain_resolver"
                        | "sendthrough"
                        | "interface"
                        | "bind_interface"
                        | "interface-name"
                        | "routing-mark"
                        | "routing_mark"
                        | "inet4_bind_address"
                        | "inet6_bind_address"
                        | "network_namespace"
                )
                || contains_unsafe_native_field(value)
        }),
        _ => false,
    }
}

struct Options(BTreeMap<String, String>);

impl Options {
    fn take(&mut self, key: &str) -> Option<String> {
        self.0.remove(key).filter(|value| !value.is_empty())
    }

    fn default(&mut self, key: &str, default: &str) -> String {
        self.take(key).unwrap_or_else(|| default.to_owned())
    }
}

fn share_outbound(share: &Share, core: Core) -> Result<Value, &'static str> {
    let mut options = Options(share.options.clone());
    if share.host.is_empty() || share.port == 0 {
        return Err("invalid server address or port");
    }
    let kind = share.protocol.as_str();
    let mut outbound = match core {
        Core::Xray => json!({"tag":"proxy", "protocol":kind}),
        Core::SingBox => {
            json!({"tag":"proxy", "type":kind, "server":share.host, "server_port":share.port})
        }
        Core::Mihomo => {
            json!({"name":"proxy", "type":kind, "server":share.host, "port":share.port, "udp":true})
        }
    };
    match kind {
        "vmess" | "vless" => {
            if uuid::Uuid::try_parse(&share.username).is_err() {
                return Err("invalid VMess or VLESS UUID");
            }
            let is_xray = core == Core::Xray;
            let mut user = if is_xray {
                json!({"id":share.username})
            } else {
                Value::Null
            };
            let fields = if is_xray { &mut user } else { &mut outbound };
            if kind == "vless" {
                // Some subscription generators append a publisher attribution.
                options.take("Telegram");
                let encryption = options.default("encryption", "none");
                if is_xray {
                    fields["encryption"] = json!(encryption);
                } else if encryption != "none" {
                    return Err("VLESS encryption extension requires Xray");
                }
                if let Some(flow) = options.take("flow") {
                    if flow != "xtls-rprx-vision" {
                        return Err("unsupported VLESS flow");
                    }
                    fields["flow"] = json!(flow);
                }
            } else {
                let alter_id: u16 = options
                    .default("alterId", "0")
                    .parse()
                    .map_err(|_| "invalid VMess alter ID")?;
                let cipher = options.default("cipher", "auto");
                if !matches!(
                    cipher.as_str(),
                    "auto" | "none" | "zero" | "aes-128-gcm" | "chacha20-poly1305"
                ) {
                    return Err("unsupported VMess cipher");
                }
                fields[if core == Core::SingBox {
                    "alter_id"
                } else {
                    "alterId"
                }] = json!(alter_id);
                fields[if core == Core::Mihomo {
                    "cipher"
                } else {
                    "security"
                }] = json!(cipher);
            }
            if is_xray {
                outbound["settings"] =
                    json!({"vnext":[{"address":share.host,"port":share.port,"users":[user]}]});
            } else {
                outbound["uuid"] = json!(share.username);
            }
            if let Some(packet) = options.take("packetEncoding") {
                match (core, packet.as_str()) {
                    (Core::SingBox, "none" | "xudp" | "packetaddr") => {
                        outbound["packet_encoding"] =
                            json!(if packet == "none" { "" } else { &packet });
                    }
                    (Core::Mihomo, "xudp" | "packetaddr") => {
                        outbound["packet-encoding"] = json!(packet)
                    }
                    (Core::Mihomo, "none") if kind == "vless" => {
                        return Err("Mihomo VLESS requires XUDP or packet address encoding");
                    }
                    (Core::Mihomo | Core::Xray, "none") => {}
                    (Core::Xray, "xudp") if kind == "vless" => {
                        // Enable XUDP for UDP only. Keep TCP streams separate.
                        outbound["mux"] = json!({
                            "enabled":true, "concurrency":-1, "xudpConcurrency":1,
                            "xudpProxyUDP443":"allow"
                        });
                    }
                    _ => return Err("packet encoding is unavailable in this adapter"),
                }
            }
        }
        "shadowsocks" => {
            if share.password.is_empty()
                || !matches!(
                    share.username.as_str(),
                    "aes-128-gcm"
                        | "aes-256-gcm"
                        | "chacha20-ietf-poly1305"
                        | "xchacha20-ietf-poly1305"
                        | "2022-blake3-aes-128-gcm"
                        | "2022-blake3-aes-256-gcm"
                        | "2022-blake3-chacha20-poly1305"
                        | "aes-128-cfb"
                        | "aes-256-cfb"
                        | "chacha20-ietf"
                )
            {
                return Err("unsupported Shadowsocks cipher or empty password");
            }
            if core == Core::Xray {
                if matches!(
                    share.username.as_str(),
                    "aes-128-cfb" | "aes-256-cfb" | "chacha20-ietf" | "xchacha20-ietf-poly1305"
                ) {
                    return Err("Shadowsocks cipher unavailable in Xray");
                }
                outbound["settings"] = json!({"servers":[{"address":share.host,"port":share.port,"method":share.username,"password":share.password}]});
            } else {
                if core == Core::Mihomo {
                    outbound["type"] = json!("ss");
                }
                outbound[if core == Core::Mihomo {
                    "cipher"
                } else {
                    "method"
                }] = json!(share.username);
                outbound["password"] = json!(share.password);
            }
        }
        "hysteria2" => {
            hysteria2_options(&mut outbound, core, share, &mut options)?;
        }
        "trojan" | "anytls" => {
            if share.username.is_empty() || !share.password.is_empty() {
                return Err("expected a single server password");
            }
            match (core, kind) {
                (Core::Xray, "trojan") => {
                    outbound["settings"] = json!({"servers":[{"address":share.host,"port":share.port,"password":share.username}]})
                }
                (Core::Xray, _) => return Err("share-link protocol requires a different adapter"),
                _ => outbound["password"] = json!(share.username),
            }
        }
        "socks" | "http" | "https" => {
            let protocol = if kind == "socks" { "socks" } else { "http" };
            match core {
                Core::Xray => {
                    let mut server = json!({"address":share.host,"port":share.port});
                    if !share.username.is_empty() {
                        server["users"] = json!([{"user":share.username,"pass":share.password}]);
                    }
                    outbound["protocol"] = json!(protocol);
                    outbound["settings"] = json!({"servers":[server]});
                }
                _ => {
                    outbound["type"] = json!(if core == Core::Mihomo && kind == "socks" {
                        "socks5"
                    } else {
                        protocol
                    });
                    if !share.username.is_empty() {
                        outbound["username"] = json!(share.username);
                        outbound["password"] = json!(share.password);
                    }
                }
            }
        }
        _ => return Err("unsupported share-link protocol"),
    }
    transport_and_tls(&mut outbound, core, kind, &mut options)?;
    if !options.0.is_empty() {
        return Err("unrecognized or incompatible share-link extension");
    }
    Ok(outbound)
}

fn hysteria2_options(
    outbound: &mut Value,
    core: Core,
    share: &Share,
    options: &mut Options,
) -> Result<(), &'static str> {
    if options.take("pinSHA256").is_some() {
        return Err("required Hysteria 2 leaf certificate pin is unavailable in this adapter");
    }
    let password = if share.password.is_empty() {
        share.username.clone()
    } else if !share.username.is_empty() {
        format!("{}:{}", share.username, share.password)
    } else {
        return Err("missing Hysteria 2 username");
    };
    if let Some(auth) = options.take("auth")
        && auth != password
    {
        return Err("conflicting Hysteria 2 credentials");
    }
    if password.is_empty() {
        return Err("missing Hysteria 2 password");
    }
    if core == Core::Xray {
        outbound["protocol"] = json!("hysteria");
        outbound["settings"] = json!({"version":2,"address":share.host,"port":share.port});
        outbound["streamSettings"] = json!({
            "network":"hysteria", "hysteriaSettings":{"version":2,"auth":password},
            "finalmask":{"quicParams":{"congestion":"bbr"}}
        });
    } else {
        outbound["password"] = json!(password);
    }

    if let Some(ports) = options.take("mport") {
        let ranges = ports
            .split(',')
            .map(|range| {
                let (start, end) = range.split_once('-').unwrap_or((range, range));
                match (start.parse::<u16>(), end.parse::<u16>()) {
                    (Ok(start), Ok(end)) if start != 0 && start <= end => Ok((start, end)),
                    _ => Err("invalid Hysteria 2 port range"),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        if core == Core::SingBox {
            let ranges: Vec<_> = ranges
                .iter()
                .map(|(start, end)| format!("{start}:{end}"))
                .collect();
            outbound.as_object_mut().unwrap().remove("server_port");
            outbound["server_ports"] = json!(ranges);
        } else if core == Core::Mihomo {
            outbound["ports"] = json!(ports);
        } else {
            outbound["streamSettings"]["finalmask"]["quicParams"]["udpHop"] =
                json!({"ports":ports,"interval":30});
        }
    }
    if let Some(obfs) = options.take("obfs") {
        if obfs != "salamander" {
            return Err("unsupported Hysteria 2 obfuscation");
        }
        let password = options
            .take("obfs-password")
            .ok_or("missing Hysteria 2 obfuscation password")?;
        if core == Core::Xray {
            outbound["streamSettings"]["finalmask"]["udp"] =
                json!([{"type":obfs,"settings":{"password":password}}]);
        } else if core == Core::SingBox {
            outbound["obfs"] = json!({"type":obfs,"password":password});
        } else {
            outbound["obfs"] = json!(obfs);
            outbound["obfs-password"] = json!(password);
        }
    }
    Ok(())
}

fn xray_ech_config(input: &str) -> Result<&str, &'static str> {
    if input.contains("://") {
        let resolver = if input.starts_with("https://") {
            input
        } else {
            let (domain, resolver) = input.split_once('+').ok_or("invalid ECH resolver")?;
            if !matches!(url::Host::parse(domain), Ok(url::Host::Domain(host)) if host == domain.to_ascii_lowercase())
            {
                return Err("invalid ECH lookup name");
            }
            resolver
        };
        // Xray splits on the first '+' even when it occurs inside the resolver URL.
        if resolver.contains('+') || https_url(resolver).is_err() {
            return Err("ECH requires an HTTPS resolver without userinfo or fragments");
        }
    } else {
        let bytes = STANDARD
            .decode(input)
            .map_err(|_| "invalid ECH config list")?;
        if !matches!(bytes.as_slice(), [hi, lo, configs @ ..] if !configs.is_empty()
            && usize::from(u16::from_be_bytes([*hi, *lo])) == configs.len())
        {
            return Err("invalid ECH config list");
        }
    }
    Ok(input)
}

fn transport_and_tls(
    outbound: &mut Value,
    core: Core,
    kind: &str,
    options: &mut Options,
) -> Result<(), &'static str> {
    let network = options.default("type", "tcp");
    let network = match network.as_str() {
        "raw" => "tcp",
        "splithttp" => "xhttp",
        other => other,
    };
    let mut stream = outbound
        .as_object_mut()
        .unwrap()
        .remove("streamSettings")
        .unwrap_or_else(|| json!({}));
    let header = options.take("headerType");
    let legacy_header = options.take("headertype");
    if header.is_some() && legacy_header.is_some() && header != legacy_header {
        return Err("conflicting transport header options");
    }
    if !matches!(header.or(legacy_header).as_deref(), None | Some("none")) {
        return Err("unsupported transport header disguise");
    }
    if network == "tcp" && matches!(kind, "vless" | "vmess" | "trojan") {
        // A raw stream without header disguise has no HTTP host or path.
        options.take("host");
        options.take("path");
    }
    if network != "tcp" {
        if !matches!(kind, "vless" | "vmess" | "trojan") {
            return Err("transport is unavailable for this protocol");
        }
        let (key, mut settings) = match network {
            "ws" | "httpupgrade" => {
                let mut settings = json!({"path":options.default("path", "/")});
                if let Some(host) = options.take("host") {
                    if core != Core::Mihomo && network == "httpupgrade" {
                        settings["host"] = json!(host);
                    } else {
                        settings["headers"] = json!({"Host":host});
                    }
                }
                if network == "httpupgrade" && core == Core::Mihomo {
                    return Err("HTTP Upgrade transport requires Xray or sing-box");
                }
                (
                    if network == "ws" {
                        "wsSettings"
                    } else {
                        "httpupgradeSettings"
                    },
                    settings,
                )
            }
            "grpc" => {
                let service = options.default("serviceName", "");
                if let Some(path) = options.take("path")
                    && path != service
                {
                    return Err("gRPC path differs from service name");
                }
                let mode = options.default("mode", "gun");
                if mode != "gun" && !(mode == "multi" && core == Core::Xray) {
                    return Err("gRPC mode unavailable in this adapter");
                }
                if service.starts_with('/') && core != Core::Xray {
                    return Err("custom gRPC path requires Xray");
                }
                let mut settings = match core {
                    Core::Xray => json!({"serviceName":service,"multiMode":mode == "multi"}),
                    Core::SingBox => json!({"service_name":service}),
                    Core::Mihomo => json!({"grpc-service-name":service}),
                };
                let authority = options.take("authority");
                if let Some(host) = options.take("host")
                    && authority.as_ref().or_else(|| options.0.get("sni")) != Some(&host)
                {
                    return Err("gRPC host differs from authority or TLS server name");
                }
                if let Some(authority) = authority {
                    if core != Core::Xray {
                        return Err("gRPC authority requires Xray");
                    }
                    settings["authority"] = json!(authority);
                }
                ("grpcSettings", settings)
            }
            "xhttp" => {
                if core == Core::SingBox || (core == Core::Mihomo && kind != "vless") {
                    return Err("XHTTP is unavailable for this protocol in this adapter");
                }
                let mode = options.default("mode", "auto");
                if !matches!(
                    mode.as_str(),
                    "auto" | "packet-up" | "stream-up" | "stream-one"
                ) {
                    return Err("invalid XHTTP mode");
                }
                let mut settings = json!({"path":options.default("path", "/"),"mode":mode});
                if let Some(host) = options.take("host") {
                    settings["host"] = json!(host);
                }
                if let Some(extra) = options.take("extra") {
                    let extra: Value =
                        serde_json::from_str(&extra).map_err(|_| "invalid XHTTP extra JSON")?;
                    if !extra.is_object() || contains_unsafe_native_field(&extra) {
                        return Err("unsupported XHTTP extra configuration");
                    }
                    if core != Core::Xray
                        && extra.as_object().is_some_and(|fields| !fields.is_empty())
                    {
                        return Err("XHTTP extra options require the Xray adapter");
                    }
                    if core == Core::Xray {
                        settings["extra"] = extra;
                    }
                }
                ("xhttpSettings", settings)
            }
            _ => return Err("unsupported share-link transport"),
        };
        match core {
            Core::Xray => {
                stream["network"] = json!(network);
                stream[key] = settings;
            }
            Core::SingBox => {
                settings["type"] = json!(network);
                outbound["transport"] = settings;
            }
            Core::Mihomo => {
                outbound["network"] = json!(network);
                outbound[format!("{network}-opts")] = settings;
            }
        }
    }
    let security = options.default(
        "security",
        if matches!(kind, "trojan" | "hysteria2" | "https" | "anytls") {
            "tls"
        } else {
            "none"
        },
    );
    if security == "none" {
        if matches!(kind, "hysteria2" | "anytls" | "https") {
            return Err("protocol requires TLS");
        }
        for key in ["insecure", "allowInsecure"] {
            if matches!(options.0.get(key).map(String::as_str), Some("0" | "false")) {
                options.take(key);
            }
        }
    } else if matches!(security.as_str(), "tls" | "reality") {
        let insecure = options.take("insecure");
        let allow_insecure = options.take("allowInsecure");
        if insecure.is_some() && allow_insecure.is_some() && insecure != allow_insecure {
            return Err("conflicting TLS verification options");
        }
        let insecure = match insecure.or(allow_insecure).as_deref() {
            None | Some("0" | "false") => false,
            Some("1" | "true") => true,
            _ => return Err("invalid TLS verification option"),
        };
        if insecure && security == "tls" && core == Core::Xray {
            return Err("Xray no longer supports disabling TLS certificate verification");
        }
        let sni = options.take("sni");
        let fp = options.take("fp");
        let mut alpn = options
            .take("alpn")
            .map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>());
        let ech = options.take("ech");
        if ech.is_some() && (security != "tls" || core != Core::Xray) {
            return Err("TLS ECH extension requires Xray with TLS transport");
        }
        let reality = if security == "reality" {
            let xray_chrome = core == Core::Xray && matches!(fp.as_deref(), None | Some("chrome"));
            if let Some(hybrid) = options.take("support-x25519mlkem768")
                && !(hybrid == "true" && xray_chrome)
            {
                return Err("REALITY hybrid key exchange requires a compatible fingerprint");
            }
            // The bundled Xray's Chrome preset already advertises this exact ALPN list.
            if xray_chrome
                && alpn
                    .as_deref()
                    .is_some_and(|list| list == ["h2", "http/1.1"])
            {
                alpn = None;
            }
            if insecure || alpn.is_some() {
                return Err("unsupported TLS option with REALITY");
            }
            let key = options.take("pbk").ok_or("missing REALITY public key")?;
            let sid = options.default("sid", "");
            let path = options.take("spx");
            if core != Core::Xray && path.as_deref().is_some_and(|path| path != "/") {
                return Err("REALITY spider path requires Xray");
            }
            Some((key, sid, path))
        } else {
            None
        };
        match core {
            Core::Xray => {
                let mut settings = json!({});
                if let Some(ech) = ech {
                    settings["echConfigList"] = json!(xray_ech_config(&ech)?);
                }
                if let Some(sni) = sni {
                    settings["serverName"] = json!(sni);
                }
                if let Some(fp) = fp {
                    settings["fingerprint"] = json!(fp);
                }
                if let Some(alpn) = alpn {
                    settings["alpn"] = json!(alpn);
                }
                stream["security"] = json!(security);
                if let Some((key, sid, path)) = reality {
                    settings["password"] = json!(key);
                    settings["shortId"] = json!(sid);
                    if let Some(path) = path {
                        settings["spiderX"] = json!(path);
                    }
                    stream["realitySettings"] = settings;
                } else {
                    stream["tlsSettings"] = settings;
                }
            }
            Core::SingBox => {
                let mut tls = json!({"enabled":true, "insecure":insecure});
                if let Some(sni) = sni {
                    tls["server_name"] = json!(sni);
                }
                if let Some(fp) = fp {
                    tls["utls"] = json!({"enabled":true,"fingerprint":fp});
                }
                if let Some(alpn) = alpn {
                    tls["alpn"] = json!(alpn);
                }
                if let Some((key, sid, _)) = reality {
                    tls["reality"] = json!({"enabled":true,"public_key":key,"short_id":sid});
                }
                outbound["tls"] = tls;
            }
            Core::Mihomo => {
                if matches!(kind, "vless" | "vmess" | "http" | "https" | "socks") {
                    outbound["tls"] = json!(true);
                }
                outbound["skip-cert-verify"] = json!(insecure);
                if let Some(sni) = sni {
                    outbound[if kind == "vmess" || kind == "vless" {
                        "servername"
                    } else {
                        "sni"
                    }] = json!(sni);
                }
                if let Some(fp) = fp {
                    outbound["client-fingerprint"] = json!(fp);
                }
                if let Some(alpn) = alpn {
                    outbound["alpn"] = json!(alpn);
                }
                if let Some((key, sid, _)) = reality {
                    outbound["reality-opts"] = json!({"public-key":key,"short-id":sid});
                }
            }
        }
    } else {
        return Err("unsupported transport security");
    }
    if stream != json!({}) {
        outbound["streamSettings"] = stream;
    }
    Ok(())
}

pub struct Listeners {
    pub traffic: u16,
    pub gateway: u16,
}

pub(crate) fn render_active(
    profile: &Profile,
    core: Core,
    policy: &Policy,
    ports: Listeners,
    background_balancing: bool,
    interface: Option<&str>,
) -> Result<Value, &'static str> {
    let mut config = render(profile, core, policy, ports, background_balancing)?;
    if let Some(interface) = interface {
        bind_to_interface(&mut config, core, interface, Some(policy));
    }
    Ok(config)
}

pub fn render(
    profile: &Profile,
    core: Core,
    policy: &Policy,
    ports: Listeners,
    background_balancing: bool,
) -> Result<Value, &'static str> {
    if let Configuration::XrayPool(pool) = &profile.config
        && core == Core::Xray
        && background_balancing
    {
        return xray_pool_config(pool, policy, ports);
    }
    let proxy = outbound(profile, core)?;
    let fallback = policy.fallback.tag();
    let config = match core {
        Core::Xray => {
            let direct = json!({"protocol":"freedom","tag":"direct"});
            let reject = json!({"protocol":"blackhole","tag":"reject"});
            let outbounds = if policy.fallback == Action::Direct {
                [direct, proxy, reject]
            } else {
                [proxy, direct, reject]
            };
            json!({
                "log":{"loglevel":"none"},
                "inbounds":[xray_inbound(ports.traffic,"traffic"),xray_inbound(ports.gateway,"gateway")],
                "outbounds":outbounds,
                "routing":{"domainStrategy":"AsIs","rules":xray_rules(policy, "proxy", false)}
            })
        }
        Core::SingBox => {
            let mut route =
                vec![json!({"inbound":["gateway"],"action":"route","outbound":"proxy"})];
            for (matcher, action) in policy.destinations() {
                let mut rule = match matcher {
                    Some(Matcher::Keyword(keyword)) => json!({"domain_keyword":[keyword]}),
                    Some(Matcher::Domain(domain)) => json!({"domain":[domain]}),
                    Some(Matcher::Suffix(suffix)) => json!({"domain_suffix":[suffix]}),
                    Some(Matcher::Regex(pattern)) => json!({"domain_regex":[pattern]}),
                    Some(Matcher::Ip(network)) => json!({"ip_cidr":[network.to_string()]}),
                    None => json!({}),
                };
                if policy.blocks_quic(action) {
                    let mut reject = rule.clone();
                    reject["inbound"] = json!(["traffic"]);
                    reject["network"] = json!("udp");
                    reject["port"] = json!(443);
                    reject["action"] = json!("reject");
                    route.push(reject);
                }
                if matcher.is_some() {
                    rule["action"] = json!("route");
                    rule["outbound"] = json!(action.tag());
                    route.push(rule);
                }
            }
            json!({
                "log":{"disabled":true},
                "inbounds":[sing_inbound(ports.traffic,"traffic"),sing_inbound(ports.gateway,"gateway")],
                "outbounds":[proxy,{"type":"direct","tag":"direct"}],
                "dns":{"servers":[{"type":"local","tag":"host"}],"final":"host"},
                "route":{"rules":route,"final":fallback,"default_domain_resolver":"host"}
            })
        }
        Core::Mihomo => {
            let mut config = json!({
                "allow-lan":false,"mode":"rule","log-level":"silent","ipv6":true,
                "listeners":[mihomo_inbound(ports.traffic,"traffic"),mihomo_inbound(ports.gateway,"gateway")],
                "proxies":[proxy]
            });
            set_mihomo_rules(&mut config, policy);
            config
        }
    };
    Ok(config)
}

fn set_mihomo_rules(config: &mut Value, policy: &Policy) {
    let mut rules = vec!["IN-NAME,gateway,proxy".to_owned()];
    if policy
        .destinations()
        .any(|(_, action)| policy.blocks_quic(action))
    {
        rules.push(
            "SUB-RULE,(AND,((IN-NAME,traffic),(NETWORK,UDP),(DST-PORT,443))),quic".to_owned(),
        );
        config["sub-rules"] = json!({"quic":mihomo_rules(policy, "REJECT")});
    } else {
        config
            .as_object_mut()
            .expect("Mihomo config")
            .remove("sub-rules");
    }
    rules.extend(mihomo_rules(policy, "proxy"));
    config["rules"] = json!(rules);
}

fn mihomo_rules(policy: &Policy, proxy: &str) -> Vec<String> {
    let target = |action| match action {
        Action::Direct => "DIRECT",
        Action::Proxy => proxy,
    };
    let mut rules = Vec::with_capacity(policy.rules.len() + 1);
    for (matcher, action) in &policy.rules {
        let target = target(*action);
        let rule = match matcher {
            Matcher::Keyword(keyword) if keyword.contains(',') => {
                let escaped = keyword
                    .chars()
                    .map(|ch| format!("\\x{{{:x}}}", ch as u32))
                    .collect::<String>();
                format!("DOMAIN-REGEX,{escaped},{target}")
            }
            Matcher::Keyword(keyword) => format!("DOMAIN-KEYWORD,{keyword},{target}"),
            Matcher::Domain(domain) => format!("DOMAIN,{domain},{target}"),
            Matcher::Suffix(suffix) if suffix.starts_with('.') => {
                format!("DOMAIN-REGEX,{},{target}", Matcher::subdomain_regex(suffix))
            }
            Matcher::Suffix(suffix) => format!("DOMAIN-SUFFIX,{suffix},{target}"),
            Matcher::Regex(pattern) => format!("DOMAIN-REGEX,{pattern},{target}"),
            Matcher::Ip(network) => format!("IP-CIDR,{network},{target},no-resolve"),
        };
        rules.push(rule);
    }
    rules.push(format!("MATCH,{}", target(policy.fallback)));
    rules
}

fn xray_rules(policy: &Policy, proxy: &str, balanced: bool) -> Vec<Value> {
    let target = |mut rule: Value, action: Action| {
        match action {
            Action::Proxy if balanced => rule["balancerTag"] = json!("pool"),
            Action::Proxy => rule["outboundTag"] = json!(proxy),
            Action::Direct => rule["outboundTag"] = json!("direct"),
        }
        rule
    };
    let mut rules = vec![target(
        json!({"type":"field","inboundTag":["gateway"]}),
        Action::Proxy,
    )];
    for (matcher, action) in policy.destinations() {
        let mut rule = matcher.map_or_else(|| json!({"type":"field"}), xray_matcher);
        rule["inboundTag"] = json!(["traffic"]);
        if policy.blocks_quic(action) {
            let mut reject = rule.clone();
            reject["network"] = json!("udp");
            reject["port"] = json!(443);
            reject["outboundTag"] = json!("reject");
            rules.push(reject);
        }
        rules.push(target(rule, action));
    }
    rules
}

fn xray_matcher(matcher: &Matcher) -> Value {
    match matcher {
        Matcher::Keyword(keyword) => {
            json!({"type":"field","domain":[format!("keyword:{keyword}")]})
        }
        Matcher::Domain(domain) => json!({"type":"field","domain":[format!("full:{domain}")]}),
        Matcher::Suffix(suffix) if suffix.starts_with('.') => {
            json!({"type":"field","domain":[format!("regexp:{}", Matcher::subdomain_regex(suffix))]})
        }
        Matcher::Suffix(suffix) => json!({"type":"field","domain":[format!("domain:{suffix}")]}),
        Matcher::Regex(pattern) => json!({"type":"field","domain":[format!("regexp:{pattern}")]}),
        Matcher::Ip(network) => json!({"type":"field","ip":[network.to_string()]}),
    }
}

fn xray_pool_config(pool: &Pool, policy: &Policy, ports: Listeners) -> Result<Value, &'static str> {
    let compiled = pool.compile("pool")?;
    let mut outbounds = vec![
        json!({"protocol":"blackhole","tag":"reject"}),
        json!({"protocol":"freedom","tag":"direct"}),
    ];
    outbounds.extend(compiled.outbounds);
    Ok(json!({
        "log":{"loglevel":"none"},
        "inbounds":[xray_inbound(ports.traffic,"traffic"),xray_inbound(ports.gateway,"gateway")],
        "outbounds":outbounds,
        "routing":{"domainStrategy":"AsIs","rules":xray_rules(policy, "proxy", true),"balancers":[compiled.balancer]},
        "observatory":observatory(compiled.subjects)
    }))
}

pub(crate) fn render_probes(
    core: Core,
    profiles: &[(&Profile, u16)],
    background_balancing: bool,
    interface: Option<&str>,
) -> Result<Value, &'static str> {
    let mut listeners = Vec::new();
    let mut outbounds = Vec::new();
    let mut rules = Vec::new();
    let mut balancers = Vec::new();
    let mut subjects = Vec::new();
    for (index, &(profile, port)) in profiles.iter().enumerate() {
        let inbound = format!("probe-in-{index}");
        let target = format!("probe-out-{index}");
        if let Configuration::XrayPool(pool) = &profile.config
            && core == Core::Xray
            && background_balancing
        {
            let compiled = pool.compile(&target)?;
            outbounds.extend(compiled.outbounds);
            balancers.push(compiled.balancer);
            subjects.extend(compiled.subjects);
            listeners.push(xray_inbound(port, &inbound));
            rules.push(json!({"type":"field","inboundTag":[inbound],"balancerTag":target}));
            continue;
        }
        let mut proxy = outbound(profile, core)?;
        proxy[core.tag_field()] = json!(target);
        outbounds.push(proxy);
        match core {
            Core::Xray => {
                listeners.push(xray_inbound(port, &inbound));
                rules.push(json!({"type":"field","inboundTag":[inbound],"outboundTag":target}));
            }
            Core::SingBox => {
                listeners.push(sing_inbound(port, &inbound));
                rules.push(json!({"inbound":[inbound],"action":"route","outbound":target}));
            }
            Core::Mihomo => {
                listeners.push(mihomo_inbound(port, &inbound));
                rules.push(json!(format!("IN-NAME,{inbound},{target}")));
            }
        }
    }
    let mut config = match core {
        Core::Xray => {
            outbounds.insert(0, json!({"protocol":"blackhole","tag":"reject"}));
            let mut config = json!({"inbounds":listeners,"outbounds":outbounds,
                "routing":{"domainStrategy":"AsIs","rules":rules}});
            if !balancers.is_empty() {
                config["routing"]["balancers"] = json!(balancers);
                config["observatory"] = observatory(subjects);
            }
            config
        }
        Core::SingBox => {
            rules.push(json!({"action":"reject"}));
            json!({"inbounds":listeners,"outbounds":outbounds,"dns":{"servers":[{"type":"local","tag":"host"}],"final":"host"},
                "route":{"rules":rules,"default_domain_resolver":"host"}})
        }
        Core::Mihomo => {
            rules.push(json!("MATCH,REJECT"));
            json!({"allow-lan":false,"mode":"rule","ipv6":true,"listeners":listeners,"proxies":outbounds,"rules":rules})
        }
    };
    if let Some(interface) = interface {
        bind_to_interface(&mut config, core, interface, None);
    }
    Ok(config)
}

fn needs_sniffing(policy: &Policy) -> bool {
    policy
        .rules
        .iter()
        .any(|(matcher, _)| !matches!(matcher, Matcher::Ip(_)))
}

fn sniff_captured_traffic(config: &mut Value, core: Core) {
    match core {
        Core::Xray => {
            config["inbounds"][0]["sniffing"] =
                json!({"enabled":true,"routeOnly":true,"destOverride":["http","tls","quic"]})
        }
        Core::SingBox => config["route"]["rules"]
            .as_array_mut()
            .expect("sing-box rules")
            .insert(
                0,
                json!({"inbound":["traffic"],"action":"sniff","sniffer":["http","tls","quic"]}),
            ),
        Core::Mihomo => {
            config["sniffer"] = json!({
                "enable":true,"parse-pure-ip":true,"override-destination":false,
                "sniff":{"HTTP":{"ports":["1-65535"]},"TLS":{"ports":["1-65535"]},"QUIC":{"ports":["1-65535"]}}
            })
        }
    }
}

fn bind_to_interface(config: &mut Value, core: Core, interface: &str, policy: Option<&Policy>) {
    let targets = match core {
        Core::Xray => "outbounds",
        Core::SingBox => {
            config["route"]["default_interface"] = json!(interface);
            "outbounds"
        }
        Core::Mihomo => {
            config["interface-name"] = json!(interface);
            "proxies"
        }
    };
    for outbound in config[targets].as_array_mut().expect("generated outbounds") {
        bind_outbound(core, outbound, interface);
    }
    if policy.is_some_and(needs_sniffing) {
        sniff_captured_traffic(config, core);
    }
}

fn bind_outbound(core: Core, outbound: &mut Value, interface: &str) {
    // Binding a loopback proxy to the physical NIC makes it unreachable.
    // Override only its own dialer, even in a mixed test process.
    let local = provider::is_loopback(core, outbound);
    let device = if local {
        crate::platform::LOOPBACK_INTERFACE
    } else {
        interface
    };
    match core {
        Core::Xray => bind_xray_outbound(outbound, device, interface),
        Core::SingBox if local => outbound["bind_interface"] = json!(device),
        Core::Mihomo if local => outbound["interface-name"] = json!(device),
        _ => {}
    }
}

fn bind_xray_outbound(outbound: &mut Value, device: &str, interface: &str) {
    if outbound["streamSettings"].is_null() {
        outbound["streamSettings"] = json!({});
    }
    if outbound["streamSettings"]["sockopt"].is_null() {
        outbound["streamSettings"]["sockopt"] = json!({});
    }
    outbound["streamSettings"]["sockopt"]["interface"] = json!(device);
    if let Some(tls) = outbound["streamSettings"].get_mut("tlsSettings")
        && tls["echConfigList"]
            .as_str()
            .is_some_and(|ech| ech.contains("://"))
    {
        tls["echSockopt"]["interface"] = json!(interface);
    }
}

fn xray_inbound(port: u16, tag: &str) -> Value {
    json!({"listen":"127.0.0.1","port":port,"protocol":"socks","tag":tag,"settings":{"udp":tag == "traffic"}})
}

fn sing_inbound(port: u16, tag: &str) -> Value {
    json!({"listen":"127.0.0.1","listen_port":port,"type":"socks","tag":tag})
}

fn mihomo_inbound(port: u16, name: &str) -> Value {
    json!({"listen":"127.0.0.1","port":port,"type":"socks","name":name,"udp":name == "traffic"})
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "11111111-2222-4333-8444-555555555555";

    #[test]
    fn sing_box_port_hopping_preserves_loopback_binding() {
        let local =
            crate::profile::parse_link("hysteria2://secret@127.0.0.1:443?mport=20000,21000-21003")
                .unwrap();
        let other = crate::profile::parse_link("socks5://example.invalid:1080").unwrap();
        let config = render_probes(
            Core::SingBox,
            &[(&local, 1081), (&other, 1082)],
            false,
            Some("eth0"),
        )
        .unwrap();
        let local = &config["outbounds"][0];
        assert_eq!(local["server_ports"], json!(["20000:20000", "21000:21003"]));
        assert_eq!(local["bind_interface"], crate::platform::LOOPBACK_INTERFACE);
        assert_eq!(config["route"]["default_interface"], "eth0");
        assert!(config["outbounds"][1]["bind_interface"].is_null());
    }

    #[test]
    fn loopback_probes_do_not_change_the_interface_of_other_candidates() {
        let local = crate::profile::parse_link("socks5://127.0.0.1:1080").unwrap();
        let other = crate::profile::parse_link("socks5://example.invalid:1080").unwrap();
        for core in Core::ALL {
            let config =
                render_probes(core, &[(&local, 1081), (&other, 1082)], false, Some("eth0"))
                    .unwrap();
            match core {
                Core::Xray => {
                    let targets = &config["outbounds"];
                    assert_eq!(
                        targets[1]["streamSettings"]["sockopt"]["interface"],
                        crate::platform::LOOPBACK_INTERFACE
                    );
                    assert_eq!(targets[2]["streamSettings"]["sockopt"]["interface"], "eth0");
                }
                Core::SingBox => {
                    assert_eq!(config["route"]["default_interface"], "eth0");
                    assert_eq!(
                        config["outbounds"][0]["bind_interface"],
                        crate::platform::LOOPBACK_INTERFACE
                    );
                    assert!(config["outbounds"][1]["bind_interface"].is_null());
                }
                Core::Mihomo => {
                    assert_eq!(config["interface-name"], "eth0");
                    assert_eq!(
                        config["proxies"][0]["interface-name"],
                        crate::platform::LOOPBACK_INTERFACE
                    );
                    assert!(config["proxies"][1]["interface-name"].is_null());
                }
            }
        }
    }

    fn share(protocol: &str, options: &[(&str, &str)]) -> Share {
        Share {
            protocol: protocol.into(),
            host: "example.invalid".into(),
            port: 443,
            username: UUID.into(),
            password: String::new(),
            options: options
                .iter()
                .map(|&(key, value)| (key.into(), value.into()))
                .collect(),
        }
    }

    #[test]
    fn reality_spider_path_is_preserved_by_xray_and_must_be_default_elsewhere() {
        for path in [None, Some(""), Some("/"), Some("/search")] {
            let mut options = vec![
                ("security", "reality"),
                ("pbk", "public-key"),
                ("sid", "0123"),
            ];
            if let Some(path) = path {
                options.push(("spx", path));
            }
            let share = share("vless", &options);
            let spider = json!(path.filter(|path| !path.is_empty()));
            let xray = share_outbound(&share, Core::Xray).unwrap();
            assert_eq!(xray["streamSettings"]["realitySettings"]["spiderX"], spider);
            let sing_box = share_outbound(&share, Core::SingBox);
            let mihomo = share_outbound(&share, Core::Mihomo);
            if path == Some("/search") {
                assert_eq!(sing_box.unwrap_err(), "REALITY spider path requires Xray");
                assert_eq!(mihomo.unwrap_err(), "REALITY spider path requires Xray");
            } else {
                assert_eq!(
                    sing_box.unwrap()["tls"]["reality"],
                    json!({"enabled":true,"public_key":"public-key","short_id":"0123"})
                );
                assert_eq!(
                    mihomo.unwrap()["reality-opts"],
                    json!({"public-key":"public-key","short-id":"0123"})
                );
            }
        }
    }

    #[test]
    fn vmess_and_vless_user_fields_follow_each_core_schema() {
        let vmess = share("vmess", &[("alterId", "7"), ("cipher", "aes-128-gcm")]);
        let vless = share("vless", &[("flow", "xtls-rprx-vision")]);
        assert_eq!(
            share_outbound(&vmess, Core::Xray).unwrap(),
            json!({"tag":"proxy","protocol":"vmess","settings":{"vnext":[{
                "address":"example.invalid","port":443,
                "users":[{"id":UUID,"alterId":7,"security":"aes-128-gcm"}]
            }]}})
        );
        assert_eq!(
            share_outbound(&vless, Core::Xray).unwrap(),
            json!({"tag":"proxy","protocol":"vless","settings":{"vnext":[{
                "address":"example.invalid","port":443,
                "users":[{"id":UUID,"encryption":"none","flow":"xtls-rprx-vision"}]
            }]}})
        );
        assert_eq!(
            share_outbound(&vmess, Core::SingBox).unwrap(),
            json!({"tag":"proxy","type":"vmess","server":"example.invalid","server_port":443,
                   "uuid":UUID,"alter_id":7,"security":"aes-128-gcm"})
        );
        assert_eq!(
            share_outbound(&vmess, Core::Mihomo).unwrap(),
            json!({"name":"proxy","type":"vmess","server":"example.invalid","port":443,"udp":true,
                   "uuid":UUID,"alterId":7,"cipher":"aes-128-gcm"})
        );
        for core in [Core::SingBox, Core::Mihomo] {
            let output = share_outbound(&vless, core).unwrap();
            assert_eq!(output["flow"], "xtls-rprx-vision");
            assert_eq!(output["uuid"], UUID);
            assert!(output.get("encryption").is_none());
            assert!(output.get("settings").is_none());
        }
    }
}
