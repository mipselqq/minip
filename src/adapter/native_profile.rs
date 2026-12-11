use super::{Core, validate_native};
use crate::profile::Share;
use serde_json::Value;
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn decode(core: Core, value: &Value) -> Result<Share> {
    validate_native(core, value)?;
    match core {
        Core::Xray => xray(value),
        Core::SingBox | Core::Mihomo => flat(core, value),
    }
}

fn fields(value: &Value, keys: &[&str], reason: &'static str) -> Result<()> {
    if value.is_null()
        || value
            .as_object()
            .is_some_and(|obj| obj.keys().all(|key| keys.contains(&key.as_str())))
    {
        Ok(())
    } else {
        Err(reason)
    }
}

fn string(value: &Value) -> Result<Option<&str>> {
    if value.is_null() {
        Ok(None)
    } else {
        value
            .as_str()
            .map(|text| (!text.is_empty()).then_some(text))
            .ok_or("expected a text parameter in the server configuration")
    }
}

fn required(value: &Value) -> Result<&str> {
    string(value)?.ok_or("missing server address or credentials")
}

fn flag(value: &Value, default: bool) -> Result<bool> {
    if value.is_null() {
        Ok(default)
    } else {
        value
            .as_bool()
            .ok_or("expected a boolean parameter in the server configuration")
    }
}

fn single(value: &Value) -> Result<&Value> {
    match value.as_array().map(Vec::as_slice) {
        Some([one]) => Ok(one),
        _ => Err("multiple or missing servers or users cannot be translated"),
    }
}

fn profile(protocol: &str, host: &Value, port: &Value) -> Result<Share> {
    let host = required(host)?;
    let port = port
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|&port| port != 0)
        .ok_or("missing or invalid server port")?;
    Ok(Share {
        protocol: protocol.to_owned(),
        host: host.to_owned(),
        port,
        username: String::new(),
        password: String::new(),
        options: BTreeMap::new(),
    })
}

fn option(share: &mut Share, key: &str, value: &str) {
    if !value.is_empty() {
        share.options.insert(key.to_owned(), value.to_owned());
    }
}

fn copy(share: &mut Share, src: &Value, pairs: &[(&str, &str)]) -> Result<()> {
    for (from, to) in pairs {
        if let Some(text) = string(&src[*from])? {
            option(share, to, text);
        }
    }
    Ok(())
}

fn number(share: &mut Share, src: &Value, key: &str) -> Result<()> {
    if !src.is_null() {
        let n = src.as_u64().ok_or("invalid numeric server parameter")?;
        option(share, key, &n.to_string());
    }
    Ok(())
}

fn alpn(share: &mut Share, value: &Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let list = value.as_array().ok_or("invalid TLS ALPN list")?;
    let names = list
        .iter()
        .map(|name| {
            required(name).and_then(|name| {
                if name.contains(',') {
                    Err("invalid TLS ALPN name")
                } else {
                    Ok(name)
                }
            })
        })
        .collect::<Result<Vec<_>>>()?;
    option(share, "alpn", &names.join(","));
    Ok(())
}

fn xray(value: &Value) -> Result<Share> {
    fields(
        value,
        &["protocol", "tag", "settings", "streamSettings", "mux"],
        "Xray outbound uses an option without a portable equivalent",
    )?;
    let mux = &value["mux"];
    if flag(&mux["enabled"], false)? {
        return Err("Xray outbound multiplexing cannot be translated");
    }
    let protocol = required(&value["protocol"])?;
    let settings = &value["settings"];
    let stream = &value["streamSettings"];
    if protocol == "hysteria" {
        return xray_hysteria(settings, stream);
    }
    let mut share = match protocol {
        "vless" | "vmess" => {
            let (endpoint, user) = if settings["vnext"].is_null() {
                (settings, settings)
            } else {
                fields(
                    settings,
                    &["vnext"],
                    "Xray VMess or VLESS uses additional settings",
                )?;
                let server = single(&settings["vnext"])?;
                fields(
                    server,
                    &["address", "port", "users"],
                    "Xray VMess or VLESS server uses additional settings",
                )?;
                (server, single(&server["users"])?)
            };
            fields(
                user,
                &[
                    "address",
                    "port",
                    "id",
                    "level",
                    "email",
                    "encryption",
                    "flow",
                    "security",
                    "alterId",
                ],
                "Xray VMess or VLESS user uses additional settings",
            )?;
            let mut share = profile(protocol, &endpoint["address"], &endpoint["port"])?;
            share.username = required(&user["id"])?.to_owned();
            if protocol == "vless" {
                copy(
                    &mut share,
                    user,
                    &[("encryption", "encryption"), ("flow", "flow")],
                )?;
            } else {
                copy(&mut share, user, &[("security", "cipher")])?;
                number(&mut share, &user["alterId"], "alterId")?;
            }
            share
        }
        "trojan" | "shadowsocks" | "http" | "socks" => {
            let server = if settings["servers"].is_null() {
                settings
            } else {
                fields(
                    settings,
                    &["servers"],
                    "Xray outbound has extra server settings",
                )?;
                single(&settings["servers"])?
            };
            let mut share = profile(protocol, &server["address"], &server["port"])?;
            match protocol {
                "trojan" => {
                    fields(
                        server,
                        &["address", "port", "password", "level", "email"],
                        "Xray Trojan uses additional settings",
                    )?;
                    share.username = required(&server["password"])?.to_owned();
                }
                "shadowsocks" => {
                    fields(
                        server,
                        &["address", "port", "method", "password", "level", "email"],
                        "Xray Shadowsocks uses additional settings",
                    )?;
                    share.username = required(&server["method"])?.to_owned();
                    share.password = required(&server["password"])?.to_owned();
                }
                _ => {
                    fields(
                        server,
                        &["address", "port", "users"],
                        "Xray proxy uses additional settings",
                    )?;
                    if !server["users"].is_null()
                        && server["users"]
                            .as_array()
                            .is_none_or(|users| !users.is_empty())
                    {
                        let user = single(&server["users"])?;
                        fields(
                            user,
                            &["user", "pass", "level"],
                            "Xray proxy uses additional user settings",
                        )?;
                        share.username = required(&user["user"])?.to_owned();
                        share.password = string(&user["pass"])?.unwrap_or_default().to_owned();
                    }
                }
            }
            share
        }
        _ => return Err("no portable settings for this outbound protocol"),
    };
    fields(
        stream,
        &[
            "network",
            "security",
            "tlsSettings",
            "realitySettings",
            "tcpSettings",
            "rawSettings",
            "wsSettings",
            "grpcSettings",
            "httpupgradeSettings",
            "xhttpSettings",
            "splithttpSettings",
        ],
        "Xray stream uses an option without a portable equivalent",
    )?;
    let kind = string(&stream["network"])?.unwrap_or("tcp");
    match kind {
        "tcp" | "raw" => {
            for key in ["tcpSettings", "rawSettings"] {
                let cfg = &stream[key];
                fields(
                    cfg,
                    &["header", "acceptProxyProtocol"],
                    "Xray TCP options cannot be translated",
                )?;
                fields(
                    &cfg["header"],
                    &["type"],
                    "Xray TCP header disguise cannot be translated",
                )?;
                if flag(&cfg["acceptProxyProtocol"], false)?
                    || !matches!(string(&cfg["header"]["type"])?, None | Some("none"))
                {
                    return Err("Xray TCP header disguise or PROXY protocol cannot be translated");
                }
            }
        }
        "ws" | "httpupgrade" => {
            let cfg = &stream[if kind == "ws" {
                "wsSettings"
            } else {
                "httpupgradeSettings"
            }];
            websocket(&mut share, kind, cfg, "headers")?;
        }
        "grpc" => {
            let cfg = &stream["grpcSettings"];
            fields(
                cfg,
                &["serviceName", "authority", "mode", "multiMode"],
                "Xray gRPC uses additional settings",
            )?;
            option(&mut share, "type", "grpc");
            copy(
                &mut share,
                cfg,
                &[("serviceName", "serviceName"), ("authority", "authority")],
            )?;
            if flag(&cfg["multiMode"], false)? {
                option(&mut share, "mode", "multi");
            } else if !matches!(string(&cfg["mode"])?, None | Some("gun")) {
                return Err("Xray gRPC mode cannot be translated");
            }
        }
        "xhttp" | "splithttp" => {
            let cfg = &stream[if kind == "xhttp" {
                "xhttpSettings"
            } else {
                "splithttpSettings"
            }];
            fields(
                cfg,
                &["path", "host", "mode", "extra"],
                "Xray XHTTP uses additional settings",
            )?;
            option(&mut share, "type", "xhttp");
            copy(
                &mut share,
                cfg,
                &[("path", "path"), ("host", "host"), ("mode", "mode")],
            )?;
            if !cfg["extra"].is_null() {
                if !cfg["extra"].is_object() {
                    return Err("invalid Xray XHTTP extra configuration");
                }
                option(&mut share, "extra", &cfg["extra"].to_string());
            }
        }
        _ => return Err("Xray stream transport has no portable equivalent"),
    }
    xray_tls(&mut share, stream)?;
    if protocol == "http" && stream["security"].as_str() == Some("tls") {
        share.protocol = "https".into();
    }
    Ok(share)
}

fn websocket(share: &mut Share, kind: &str, cfg: &Value, header_key: &str) -> Result<()> {
    fields(
        cfg,
        &["type", "path", "host", header_key],
        "WebSocket or HTTP Upgrade uses additional settings",
    )?;
    let headers = &cfg[header_key];
    fields(
        headers,
        &["Host", "host"],
        "WebSocket or HTTP Upgrade uses custom headers",
    )?;
    let mut host = None;
    for value in [&cfg["host"], &headers["Host"], &headers["host"]] {
        let value = if value.is_array() {
            single(value)?
        } else {
            value
        };
        if let Some(text) = string(value)? {
            if host.is_some_and(|old| old != text) {
                return Err("conflicting transport Host values");
            }
            host = Some(text);
        }
    }
    if let Some(host) = host {
        option(share, "host", host);
    }
    option(share, "type", kind);
    copy(share, cfg, &[("path", "path")])
}

fn xray_tls(share: &mut Share, stream: &Value) -> Result<()> {
    let security = string(&stream["security"])?.unwrap_or("none");
    match security {
        "none" => {
            if matches!(share.protocol.as_str(), "trojan" | "hysteria2") {
                option(share, "security", "none");
            }
        }
        "tls" => {
            let cfg = &stream["tlsSettings"];
            fields(
                cfg,
                &[
                    "serverName",
                    "fingerprint",
                    "alpn",
                    "echConfigList",
                    "allowInsecure",
                ],
                "Xray TLS uses additional security settings",
            )?;
            option(share, "security", "tls");
            copy(
                share,
                cfg,
                &[("serverName", "sni"), ("echConfigList", "ech")],
            )?;
            // Hysteria uses Go's QUIC TLS config, which does not read the uTLS fingerprint.
            if share.protocol != "hysteria2" {
                copy(share, cfg, &[("fingerprint", "fp")])?;
            }
            if flag(&cfg["allowInsecure"], false)? {
                return Err("Xray TLS certificate verification settings cannot be translated");
            }
            alpn(share, &cfg["alpn"])?;
        }
        "reality" => {
            let cfg = &stream["realitySettings"];
            fields(
                cfg,
                &[
                    "serverName",
                    "fingerprint",
                    "publicKey",
                    "password",
                    "shortId",
                    "spiderX",
                    "show",
                ],
                "Xray REALITY uses additional security settings",
            )?;
            option(share, "security", "reality");
            copy(
                share,
                cfg,
                &[
                    ("serverName", "sni"),
                    ("fingerprint", "fp"),
                    ("shortId", "sid"),
                    ("spiderX", "spx"),
                ],
            )?;
            let key = string(&cfg["password"])?
                .or(string(&cfg["publicKey"])?)
                .ok_or("missing REALITY public key")?;
            option(share, "pbk", key);
        }
        _ => return Err("Xray stream security has no portable equivalent"),
    }
    Ok(())
}

fn xray_hysteria(settings: &Value, stream: &Value) -> Result<Share> {
    fields(
        settings,
        &["version", "address", "port"],
        "Xray Hysteria uses additional outbound settings",
    )?;
    fields(
        stream,
        &[
            "network",
            "security",
            "tlsSettings",
            "hysteriaSettings",
            "finalmask",
        ],
        "Xray Hysteria uses additional stream settings",
    )?;
    let transport = &stream["hysteriaSettings"];
    fields(
        transport,
        &["version", "auth"],
        "Xray Hysteria transport uses additional settings",
    )?;
    if settings["version"].as_u64() != Some(2)
        || transport["version"].as_u64() != Some(2)
        || stream["network"].as_str() != Some("hysteria")
        || stream["security"].as_str() != Some("tls")
    {
        return Err("only Hysteria 2 with TLS can be translated");
    }
    let mut share = profile("hysteria2", &settings["address"], &settings["port"])?;
    share.username = required(&transport["auth"])?.to_owned();
    let mask = &stream["finalmask"];
    fields(
        mask,
        &["udp", "quicParams"],
        "Xray FinalMask uses additional packet masks",
    )?;
    let quic = &mask["quicParams"];
    fields(
        quic,
        &["congestion", "debug", "bbrProfile"],
        "Xray Hysteria uses custom QUIC parameters",
    )?;
    if !matches!(string(&quic["congestion"])?, None | Some("bbr" | "brutal"))
        || !matches!(string(&quic["bbrProfile"])?, None | Some("standard"))
    {
        return Err("Xray Hysteria uses a congestion control mode without a portable equivalent");
    }
    if !mask["udp"].is_null() && mask["udp"].as_array().is_none_or(|masks| !masks.is_empty()) {
        let mask = single(&mask["udp"])?;
        fields(
            mask,
            &["type", "settings"],
            "Xray Hysteria uses additional UDP masking settings",
        )?;
        obfs(&mut share, &mask["type"], &mask["settings"], "password")?;
    }
    xray_tls(&mut share, stream)?;
    Ok(share)
}

fn obfs(share: &mut Share, kind: &Value, settings: &Value, key: &str) -> Result<()> {
    if kind.as_str() != Some("salamander") {
        return Err("Hysteria 2 obfuscation has no portable equivalent");
    }
    fields(
        settings,
        &[key, "type"],
        "Hysteria 2 obfuscation uses additional settings",
    )?;
    option(share, "obfs", "salamander");
    option(share, "obfs-password", required(&settings[key])?);
    Ok(())
}

fn flat(core: Core, value: &Value) -> Result<Share> {
    let mihomo = core == Core::Mihomo;
    let kind = required(&value["type"])?;
    let protocol = match kind {
        "ss" => "shadowsocks",
        "socks5" => "socks",
        "http" if mihomo && flag(&value["tls"], false)? => "https",
        "http" if !mihomo && flag(&value["tls"]["enabled"], false)? => "https",
        _ => kind,
    };
    let port_key = if mihomo { "port" } else { "server_port" };
    let mut share = profile(protocol, &value["server"], &value[port_key])?;
    let transport_keys = if mihomo {
        &[
            "name",
            "network",
            "ws-opts",
            "grpc-opts",
            "xhttp-opts",
            "sni",
            "servername",
            "tls",
            "reality-opts",
            "client-fingerprint",
            "alpn",
            "skip-cert-verify",
            "udp",
        ][..]
    } else {
        &["tag", "transport", "tls"][..]
    };
    let mut keys = vec!["type", "server", port_key];
    keys.extend(transport_keys);
    match protocol {
        "vmess" | "vless" => {
            keys.push("uuid");
            share.username = required(&value["uuid"])?.to_owned();
            if protocol == "vmess" {
                let (alter_id, cipher) = if mihomo {
                    ("alterId", "cipher")
                } else {
                    ("alter_id", "security")
                };
                keys.extend([alter_id, cipher]);
                number(&mut share, &value[alter_id], "alterId")?;
                copy(&mut share, value, &[(cipher, "cipher")])?;
            } else {
                keys.push("flow");
                copy(&mut share, value, &[("flow", "flow")])?;
                if mihomo {
                    keys.push("encryption");
                    copy(&mut share, value, &[("encryption", "encryption")])?;
                }
            }
            let packet = if mihomo {
                "packet-encoding"
            } else {
                "packet_encoding"
            };
            keys.push(packet);
            let encoding = string(&value[packet])?;
            if mihomo && protocol == "vless" {
                let encoding = match encoding {
                    None | Some("xudp") => "xudp",
                    Some("packet" | "packetaddr") => "packetaddr",
                    _ => return Err("Mihomo VLESS packet encoding has no portable equivalent"),
                };
                option(&mut share, "packetEncoding", encoding);
            } else if !mihomo && value[packet].as_str() == Some("") {
                option(&mut share, "packetEncoding", "none");
            } else if let Some(packet) = encoding {
                option(&mut share, "packetEncoding", packet);
            } else if protocol == "vless" {
                option(&mut share, "packetEncoding", "xudp");
            }
        }
        "shadowsocks" => {
            let method = if mihomo { "cipher" } else { "method" };
            keys.extend([method, "password"]);
            share.username = required(&value[method])?.to_owned();
            share.password = required(&value["password"])?.to_owned();
        }
        "trojan" | "anytls" | "hysteria2" => {
            keys.push("password");
            share.username = required(&value["password"])?.to_owned();
            if protocol == "hysteria2" {
                keys.push("obfs");
                if mihomo {
                    keys.extend(["obfs-password", "ports"]);
                    if string(&value["obfs"])?.is_some() {
                        if value["obfs"].as_str() != Some("salamander") {
                            return Err("Hysteria 2 obfuscation has no portable equivalent");
                        }
                        option(&mut share, "obfs", "salamander");
                        option(
                            &mut share,
                            "obfs-password",
                            required(&value["obfs-password"])?,
                        );
                    } else if string(&value["obfs-password"])?.is_some() {
                        return Err("Hysteria 2 obfuscation password has no matching mask");
                    }
                    copy(&mut share, value, &[("ports", "mport")])?;
                } else if !value["obfs"].is_null() {
                    obfs(
                        &mut share,
                        &value["obfs"]["type"],
                        &value["obfs"],
                        "password",
                    )?;
                }
            }
        }
        "socks" | "http" | "https" => {
            keys.extend(["username", "password"]);
            share.username = string(&value["username"])?.unwrap_or_default().to_owned();
            share.password = string(&value["password"])?.unwrap_or_default().to_owned();
        }
        _ => return Err("no portable settings for this outbound protocol"),
    }
    fields(
        value,
        &keys,
        "outbound uses native options without a portable equivalent",
    )?;
    if mihomo
        && matches!(
            protocol,
            "vmess" | "vless" | "shadowsocks" | "trojan" | "socks"
        )
        && !flag(&value["udp"], false)?
    {
        return Err("outbound disables UDP using a native adapter setting");
    }
    if mihomo {
        let network = string(&value["network"])?.unwrap_or("tcp");
        transport(
            &mut share,
            network,
            &value[format!("{network}-opts")],
            "grpc-service-name",
        )?;
        mihomo_tls(&mut share, value)?;
    } else {
        let cfg = &value["transport"];
        let network = string(&cfg["type"])?.unwrap_or("tcp");
        transport(&mut share, network, cfg, "service_name")?;
        sing_box_tls(&mut share, &value["tls"])?;
    }
    Ok(share)
}

fn transport(share: &mut Share, network: &str, cfg: &Value, service: &str) -> Result<()> {
    match network {
        "tcp" => fields(cfg, &[], "unknown TCP transport settings"),
        "ws" | "httpupgrade" => websocket(share, network, cfg, "headers"),
        "grpc" => {
            fields(
                cfg,
                &["type", service],
                "gRPC uses additional transport settings",
            )?;
            option(share, "type", "grpc");
            copy(share, cfg, &[(service, "serviceName")])
        }
        "xhttp" if service == "grpc-service-name" => {
            fields(
                cfg,
                &["path", "host", "mode"],
                "Mihomo XHTTP uses additional settings",
            )?;
            option(share, "type", "xhttp");
            copy(
                share,
                cfg,
                &[("path", "path"), ("host", "host"), ("mode", "mode")],
            )
        }
        _ => Err("outbound transport has no portable equivalent"),
    }
}

fn mihomo_tls(share: &mut Share, value: &Value) -> Result<()> {
    let reality = &value["reality-opts"];
    if !reality.is_null() && reality.as_object().is_none_or(|obj| !obj.is_empty()) {
        if !flag(&value["tls"], false)? {
            return Err("Mihomo REALITY requires TLS to be enabled");
        }
        fields(
            reality,
            &["public-key", "short-id"],
            "Mihomo REALITY uses additional security settings",
        )?;
        option(share, "security", "reality");
        option(share, "pbk", required(&reality["public-key"])?);
        copy(share, reality, &[("short-id", "sid")])?;
    } else if flag(&value["tls"], false)?
        || matches!(share.protocol.as_str(), "hysteria2" | "trojan" | "anytls")
    {
        option(share, "security", "tls");
    } else {
        return Ok(());
    }
    copy(share, value, &[("client-fingerprint", "fp")])?;
    let key = if matches!(share.protocol.as_str(), "vless" | "vmess") {
        "servername"
    } else {
        "sni"
    };
    copy(share, value, &[(key, "sni")])?;
    if flag(&value["skip-cert-verify"], false)? {
        option(share, "insecure", "1");
    }
    alpn(share, &value["alpn"])
}

fn sing_box_tls(share: &mut Share, tls: &Value) -> Result<()> {
    if !flag(&tls["enabled"], false)? {
        if matches!(share.protocol.as_str(), "hysteria2" | "trojan" | "anytls") {
            option(share, "security", "none");
        }
        return Ok(());
    }
    fields(
        tls,
        &[
            "enabled",
            "server_name",
            "insecure",
            "alpn",
            "utls",
            "reality",
        ],
        "sing-box TLS uses additional security settings",
    )?;
    let reality = &tls["reality"];
    if flag(&reality["enabled"], false)? {
        fields(
            reality,
            &["enabled", "public_key", "short_id"],
            "sing-box REALITY uses additional security settings",
        )?;
        option(share, "security", "reality");
        option(share, "pbk", required(&reality["public_key"])?);
        copy(share, reality, &[("short_id", "sid")])?;
    } else {
        option(share, "security", "tls");
    }
    copy(share, tls, &[("server_name", "sni")])?;
    let utls = &tls["utls"];
    if flag(&utls["enabled"], false)? {
        fields(
            utls,
            &["enabled", "fingerprint"],
            "sing-box uTLS uses additional security settings",
        )?;
        option(
            share,
            "fp",
            string(&utls["fingerprint"])?.unwrap_or("chrome"),
        );
    }
    if flag(&tls["insecure"], false)? {
        option(share, "insecure", "1");
    }
    alpn(share, &tls["alpn"])
}
