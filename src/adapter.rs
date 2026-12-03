use crate::{
    profile::{Configuration, Profile, Share},
    routing::{Action, Policy},
};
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

    pub fn binary(self) -> &'static str {
        match self {
            Self::Xray => "xray",
            Self::SingBox => "sing-box",
            Self::Mihomo => "mihomo",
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

#[derive(Debug, Serialize)]
pub struct Choice {
    pub core: Core,
    pub reason: String,
}

pub fn select(profile: &Profile, preferred: Core) -> Result<Choice, String> {
    let ranking = if profile.protocol() == "hysteria2" {
        [Core::SingBox, Core::Mihomo, Core::Xray]
    } else {
        Core::ALL
    };
    let mut why = Vec::new();
    for core in [preferred]
        .into_iter()
        .chain(ranking.into_iter().filter(|core| *core != preferred))
    {
        match outbound(profile, core) {
            Ok(_) => {
                let reason = if core == preferred {
                    "preferred adapter supports this configuration".to_owned()
                } else {
                    format!("selected by capability ranking; {}", why.join("; "))
                };
                return Ok(Choice { core, reason });
            }
            Err(error) => why.push(format!("{}: {error}", core.binary())),
        }
    }
    Err(why.join("; "))
}

fn outbound(profile: &Profile, core: Core) -> Result<Value, &'static str> {
    match &profile.config {
        Configuration::Native {
            core: owner,
            outbound,
        } => {
            if *owner != core {
                return Err("native outbound requires its own core");
            }
            let mut outbound = outbound.clone();
            validate_native(core, &outbound)?;
            outbound[if core == Core::Mihomo { "name" } else { "tag" }] = json!("proxy");
            Ok(outbound)
        }
        Configuration::Share(share) => share_outbound(share, core),
    }
}

fn validate_native(core: Core, value: &Value) -> Result<(), &'static str> {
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
            let mut user = json!({"id":share.username});
            if kind == "vless" {
                let encryption = options.default("encryption", "none");
                if encryption != "none" && core != Core::Xray {
                    return Err("VLESS encryption extension requires Xray");
                }
                user["encryption"] = json!(encryption);
                if let Some(flow) = options.take("flow") {
                    if flow != "xtls-rprx-vision" {
                        return Err("unsupported VLESS flow");
                    }
                    user["flow"] = json!(flow);
                    outbound["flow"] = user["flow"].clone();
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
                user["alterId"] = json!(alter_id);
                user["security"] = json!(cipher);
                outbound[if core == Core::Mihomo {
                    "alterId"
                } else {
                    "alter_id"
                }] = json!(alter_id);
                outbound[if core == Core::Mihomo {
                    "cipher"
                } else {
                    "security"
                }] = json!(cipher);
            }
            if core == Core::Xray {
                for key in ["flow", "alter_id", "security"] {
                    outbound.as_object_mut().unwrap().remove(key);
                }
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
                    (Core::Mihomo, "none") => {}
                    (Core::Xray, "none") => {}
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
        "trojan" | "hysteria2" | "anytls" => {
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
            if kind == "hysteria2"
                && let Some(obfs) = options.take("obfs")
            {
                if obfs != "salamander" {
                    return Err("unsupported Hysteria 2 obfuscation");
                }
                let password = options
                    .take("obfs-password")
                    .ok_or("missing Hysteria 2 obfuscation password")?;
                if core == Core::SingBox {
                    outbound["obfs"] = json!({"type":obfs,"password":password});
                } else {
                    outbound["obfs"] = json!(obfs);
                    outbound["obfs-password"] = json!(password);
                }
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
    let mut stream = json!({});
    if options.default("headerType", "none") != "none" {
        return Err("unsupported transport header disguise");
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
                let mode = options.default("mode", "gun");
                if mode != "gun" && !(mode == "multi" && core == Core::Xray) {
                    return Err("gRPC mode unavailable in this adapter");
                }
                let mut settings = match core {
                    Core::Xray => json!({"serviceName":service,"multiMode":mode == "multi"}),
                    Core::SingBox => json!({"service_name":service}),
                    Core::Mihomo => json!({"grpc-service-name":service}),
                };
                if let Some(authority) = options.take("authority") {
                    if core != Core::Xray {
                        return Err("gRPC authority requires Xray");
                    }
                    settings["authority"] = json!(authority);
                }
                ("grpcSettings", settings)
            }
            "xhttp" => {
                if core != Core::Xray {
                    return Err("XHTTP requires Xray");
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
                    settings["extra"] = extra;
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
        let sni = options.take("sni");
        let fp = options.take("fp");
        let alpn = options
            .take("alpn")
            .map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>());
        let reality = if security == "reality" {
            if insecure || alpn.is_some() {
                return Err("unsupported TLS option with REALITY");
            }
            let key = options.take("pbk").ok_or("missing REALITY public key")?;
            let sid = options.default("sid", "");
            let path = options.take("spx");
            Some((key, sid, path))
        } else {
            None
        };
        match core {
            Core::Xray => {
                let mut settings = json!({});
                if let Some(sni) = sni {
                    settings["serverName"] = json!(sni);
                }
                if let Some(fp) = fp {
                    settings["fingerprint"] = json!(fp);
                }
                if let Some(alpn) = alpn {
                    settings["alpn"] = json!(alpn);
                }
                if insecure {
                    settings["allowInsecure"] = json!(true);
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
                if let Some((key, sid, path)) = reality {
                    if path.is_some_and(|path| !path.is_empty() && path != "/") {
                        return Err("REALITY spider path requires Xray");
                    }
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
                if let Some((key, sid, path)) = reality {
                    if path.is_some_and(|path| !path.is_empty() && path != "/") {
                        return Err("REALITY spider path requires Xray");
                    }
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

pub fn render(
    profile: &Profile,
    core: Core,
    policy: &Policy,
    ports: Listeners,
) -> Result<Value, &'static str> {
    let proxy = outbound(profile, core)?;
    let rules = &policy.rules;
    let fallback = policy.fallback.tag();
    let config = match core {
        Core::Xray => {
            let direct = json!({"protocol":"freedom","tag":"direct"});
            let outbounds = if policy.fallback == Action::Direct {
                [direct, proxy]
            } else {
                [proxy, direct]
            };
            let mut route =
                vec![json!({"type":"field","inboundTag":["gateway"],"outboundTag":"proxy"})];
            route.extend(rules.iter().map(|(keyword, action)| json!({"type":"field","domain":[format!("keyword:{keyword}")],"outboundTag":action.tag()})));
            json!({
                "log":{"loglevel":"none"},
                "inbounds":[xray_inbound(ports.traffic,"traffic"),xray_inbound(ports.gateway,"gateway")],
                "outbounds":outbounds,
                "routing":{"domainStrategy":"AsIs","rules":route}
            })
        }
        Core::SingBox => {
            let mut route =
                vec![json!({"inbound":["gateway"],"action":"route","outbound":"proxy"})];
            route.extend(rules.iter().map(|(keyword, action)| json!({"domain_keyword":[keyword],"action":"route","outbound":action.tag()})));
            json!({
                "log":{"disabled":true},
                "inbounds":[sing_inbound(ports.traffic,"traffic"),sing_inbound(ports.gateway,"gateway")],
                "outbounds":[proxy,{"type":"direct","tag":"direct"}],
                "dns":{"servers":[{"type":"local","tag":"host"}],"final":"host"},
                "route":{"rules":route,"final":fallback,"default_domain_resolver":"host"}
            })
        }
        Core::Mihomo => {
            let target = |action| {
                if action == Action::Direct {
                    "DIRECT"
                } else {
                    "proxy"
                }
            };
            let mut route = vec!["IN-NAME,gateway,proxy".to_owned()];
            for (keyword, action) in rules {
                let rule = if keyword.contains(',') {
                    let escaped = keyword
                        .chars()
                        .map(|ch| format!("\\x{{{:x}}}", ch as u32))
                        .collect::<String>();
                    format!("DOMAIN-REGEX,{escaped},{}", target(*action))
                } else {
                    format!("DOMAIN-KEYWORD,{keyword},{}", target(*action))
                };
                route.push(rule);
            }
            route.push(format!("MATCH,{}", target(policy.fallback)));
            json!({
                "allow-lan":false,"mode":"rule","log-level":"silent","ipv6":true,
                "listeners":[mihomo_inbound(ports.traffic,"traffic"),mihomo_inbound(ports.gateway,"gateway")],
                "proxies":[proxy],"rules":route
            })
        }
    };
    Ok(config)
}

pub(crate) fn render_probes(
    core: Core,
    profiles: &[(&Profile, u16)],
) -> Result<Value, &'static str> {
    let mut listeners = Vec::new();
    let mut outbounds = Vec::new();
    let mut rules = Vec::new();
    for (index, &(profile, port)) in profiles.iter().enumerate() {
        let inbound = format!("probe-in-{index}");
        let target = format!("probe-out-{index}");
        let mut proxy = outbound(profile, core)?;
        let key = if core == Core::Mihomo { "name" } else { "tag" };
        proxy[key] = json!(target);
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
    Ok(match core {
        Core::Xray => {
            outbounds.insert(0, json!({"protocol":"blackhole","tag":"reject"}));
            json!({"inbounds":listeners,"outbounds":outbounds,"routing":{"domainStrategy":"AsIs","rules":rules}})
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
    })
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
