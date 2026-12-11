use base64::{Engine as _, engine::general_purpose::STANDARD};
use minip_backend::{
    adapter::{Core, Listeners, render, select},
    profile::{Configuration, decode_base64, parse},
    routing::{PROXY, Policy},
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Record {
    status: serde_json::Value,
    encoding: String,
    body: String,
}

#[test]
fn parses_each_successful_response_offline() {
    let policy = Policy::parse(PROXY).unwrap();
    let configuration = |server: &minip_backend::profile::Profile, core| {
        render(
            server,
            core,
            &policy,
            Listeners {
                traffic: 1080,
                gateway: 1081,
            },
            true,
        )
        .unwrap()
    };
    let mut bodies = 0;
    let mut accepted = 0;
    let mut rejected = 0;
    let mut replies = Vec::new();
    let mut generated_links = 0;
    let mut translated = std::collections::BTreeMap::new();
    let mut reasons = std::collections::BTreeMap::new();
    for line in include_str!("../test_subs.txt").lines() {
        let Record {
            status,
            encoding,
            body,
        } = serde_json::from_str(line).expect("valid fixture record");
        if !matches!(status.as_u64(), Some(200..=299)) {
            continue;
        }
        let bytes = match encoding.as_str() {
            "utf-8" => body.into_bytes(),
            "base64" => decode_base64(&body).expect("valid fixture encoding"),
            _ => panic!("unsupported fixture encoding"),
        };
        let report = parse(&bytes);
        bodies += 1;
        accepted += report.profiles.len();
        rejected += report.rejected.len();
        replies.push((report.profiles.len(), report.rejected.len()));
        assert!(report.recognized);
        assert!(!report.profiles.is_empty());
        for entry in report.rejected {
            *reasons.entry(entry.reason).or_insert(0) += 1;
        }
        for profile in report.profiles {
            let choice = select(&profile, Core::SingBox).expect("select a capable adapter");
            configuration(&profile, choice.core);
            if let Configuration::Native { core, .. } = profile.config {
                if select(&profile, Core::Mihomo).unwrap().core != core {
                    *translated.entry(profile.protocol().to_owned()).or_insert(0) += 1;
                }
                if let Some(link) = profile.connection_url() {
                    let imported = parse(link.as_bytes());
                    assert_eq!(
                        imported.profiles.len(),
                        1,
                        "{}: {:?}",
                        profile.protocol(),
                        imported
                            .rejected
                            .iter()
                            .map(|entry| &entry.reason)
                            .collect::<Vec<_>>()
                    );
                    let copied = &imported.profiles[0];
                    assert_eq!(copied.name, profile.name);
                    // Compare the two representations through an independent
                    // adapter so the native fast path cannot bypass translation.
                    let other = Core::ALL.into_iter().find(|&target| {
                        target != core && select(&profile, target).unwrap().core == target
                    });
                    if let Some(other) = other {
                        assert!(
                            configuration(&profile, other) == configuration(copied, other),
                            "configuration changed on link round trip at response {bodies}, link {generated_links}"
                        );
                    } else {
                        assert_eq!(
                            copied.source_identity().unwrap(),
                            profile.source_identity().unwrap()
                        );
                        assert_eq!(select(copied, core).unwrap().core, core);
                    }
                    generated_links += 1;
                }
            }
        }
    }
    assert_eq!(bodies, 7);
    assert_eq!(
        replies,
        [
            (622, 0),
            (7, 2),
            (18, 29),
            (8, 0),
            (102, 0),
            (529, 26),
            (949, 15)
        ]
    );
    assert_eq!(translated.get("hysteria"), Some(&401));
    assert!(translated.get("vless").copied().unwrap_or_default() >= 143);
    assert_eq!(generated_links, 546);
    eprintln!("offline corpus: {accepted} accepted, {rejected} rejected ({reasons:?})");
    eprintln!(
        "per response: {replies:?}; generated links: {generated_links}; translated: {translated:?}"
    );
}

#[test]
fn link_names_ending_in_a_colon_are_not_yaml_mappings() {
    let report = parse(b"socks5://example.invalid:1080#Office:");
    assert_eq!(report.profiles.len(), 1);
    assert_eq!(report.profiles[0].name, "Office:");
}

#[test]
fn independently_preserves_valid_neighbors() {
    let report = parse(b"socks5://alice:secret@localhost:1080#first\nvless://invalid@localhost:443\nsocks5://bob:other@localhost:1081#last");
    assert_eq!(report.profiles.len(), 2);
    assert_eq!(report.rejected[0].entry, 2);
    assert_eq!(
        report.rejected[0].reason,
        "xray, sing-box, mihomo: invalid VMess or VLESS UUID"
    );
    let rendered = render(
        &report.profiles[1],
        Core::SingBox,
        &Policy::parse(PROXY).unwrap(),
        Listeners {
            traffic: 1080,
            gateway: 1082,
        },
        false,
    )
    .unwrap();
    assert_eq!(rendered["outbounds"][0]["password"], "other");
}

#[test]
fn imports_share_link_variants_without_dropping_required_options() {
    let vmess = json!({
        "id": "c0b4e970-1e48-48f5-993a-4a46aa5c3258", "add": "example.test", "port": "443",
        "net": "tcp", "path": "/", "tls": "tls", "sni": "example.test", "insecure": "0",
        "scy": "auto", "security": "auto", "name": "VMess example", "pcs": "", "vcn": ""
    });
    let vmess = format!("vmess://{}", STANDARD.encode(vmess.to_string()));
    let input = format!(
        "{vmess}\n\
         hysteria2://user:synthetic@example.test:443?auth=user%3Asynthetic&mport=20000,21000-21003\n\
         vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?type=xhttp&packetEncoding=xudp\n\
         hysteria2://synthetic@example.test:443?auth=conflict\n\
         hysteria2://synthetic@example.test:443?mport=0-21003\n\
         vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?type=grpc&serviceName=tunnel&path=other\n\
         vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?type=xhttp&packetEncoding=packetaddr"
    );
    let report = parse(input.as_bytes());
    assert_eq!(report.profiles.len(), 4);
    assert_eq!(report.rejected.len(), 3);
    assert_eq!(report.profiles[0].name, "VMess example");
    let policy = Policy::parse(PROXY).unwrap();
    let config = |index, core| {
        render(
            &report.profiles[index],
            core,
            &policy,
            Listeners {
                traffic: 1080,
                gateway: 1081,
            },
            false,
        )
        .unwrap()
    };
    let hysteria = config(1, Core::SingBox);
    assert_eq!(hysteria["outbounds"][0]["password"], "user:synthetic");
    assert_eq!(
        hysteria["outbounds"][0]["server_ports"],
        json!(["20000:20000", "21000:21003"])
    );
    assert_eq!(
        config(1, Core::Mihomo)["proxies"][0]["ports"],
        "20000,21000-21003"
    );
    assert_eq!(
        select(&report.profiles[2], Core::SingBox).unwrap().core,
        Core::Xray
    );
    let xhttp = config(2, Core::Xray);
    assert_eq!(xhttp["outbounds"][0]["mux"]["concurrency"], -1);
    assert_eq!(xhttp["outbounds"][0]["mux"]["xudpConcurrency"], 1);
    assert_eq!(
        select(&report.profiles[3], Core::Xray).unwrap().core,
        Core::Mihomo
    );
    assert_eq!(
        config(3, Core::Mihomo)["proxies"][0]["packet-encoding"],
        "packetaddr"
    );
}

#[test]
fn imports_vmess_exporter_placeholders_without_ignoring_nonempty_extensions() {
    let mut entry = json!({
        "id":"c0b4e970-1e48-48f5-993a-4a46aa5c3258", "add":"example.test", "port":443,
        "net":"ws", "type":"---", "tls":"", "scy":null, "sni":"example.test", "alpn":null,
        "skip-cert-verify":true,
        "test_name":"provider label", "mux":""
    });
    let import = |entry: &serde_json::Value| {
        parse(format!("vmess://{}", STANDARD.encode(entry.to_string())).as_bytes())
    };
    assert_eq!(import(&entry).profiles.len(), 1);
    entry["mux"] = json!(true);
    assert!(import(&entry).profiles.is_empty());
}

#[test]
fn preserves_required_tls_extensions_on_import() {
    let vless = "vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443";
    let source = format!(
        "{vless}?type=ws&security=tls&ech=example.test%2Bhttps%3A%2F%2Fresolver.example%2Fdns-query\n\
         {vless}?type=ws&security=tls&ech=example.test%2Bhttp%3A%2F%2Fresolver.example%2Fdns-query\n\
         hysteria2://synthetic@example.test:443?pinSHA256=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    );
    let report = parse(source.as_bytes());
    assert_eq!(report.profiles.len(), 1);
    assert_eq!(report.rejected.len(), 2);
    assert_eq!(
        report.rejected[1].reason,
        "xray, sing-box, mihomo: required Hysteria 2 leaf certificate pin is unavailable in this adapter"
    );
    let profile = &report.profiles[0];
    assert_eq!(select(profile, Core::SingBox).unwrap().core, Core::Xray);
    let config = render(
        profile,
        Core::Xray,
        &Policy::parse(PROXY).unwrap(),
        Listeners {
            traffic: 1080,
            gateway: 1081,
        },
        false,
    )
    .unwrap();
    assert_eq!(
        config["outbounds"][0]["streamSettings"]["tlsSettings"]["echConfigList"],
        "example.test+https://resolver.example/dns-query"
    );
}
