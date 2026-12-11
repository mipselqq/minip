use minip_backend::{
    adapter::{Core, Listeners, render, select},
    profile::{Profile, parse, parse_link},
    routing::{PROXY, Policy},
};
use serde_json::{Value, json};

fn xray_vless() -> Value {
    json!({
        "protocol":"vless", "tag":"provider",
        "settings":{"vnext":[{"address":"example.test","port":443,"users":[{
            "id":"c0b4e970-1e48-48f5-993a-4a46aa5c3258","encryption":"none","flow":"xtls-rprx-vision"
        }]}]},
        "streamSettings":{"network":"tcp","security":"reality","tcpSettings":{},"realitySettings":{
            "serverName":"cover.example.test","fingerprint":"chrome",
            "publicKey":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","shortId":"aabb","show":false
        }}
    })
}

fn xray_hysteria() -> Value {
    json!({
        "protocol":"hysteria","tag":"provider",
        "settings":{"version":2,"address":"2001:db8::1","port":443},
        "streamSettings":{"network":"hysteria","security":"tls",
            "tlsSettings":{"serverName":"cover.example.test","alpn":["h3"],"fingerprint":"edge"},
            "hysteriaSettings":{"version":2,"auth":"user:@ /+% secret"},
            "finalmask":{"quicParams":{"congestion":"bbr","debug":false},
                "udp":[{"type":"salamander","settings":{"password":"other@?& password"}}]}}
    })
}

fn import(body: Value) -> Profile {
    let mut report = parse(body.to_string().as_bytes());
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    assert_eq!(report.profiles.len(), 1);
    report.profiles.pop().unwrap()
}

fn from_xray(outbound: Value) -> Profile {
    import(json!({"remarks":"ФРГ #2 50%","outbounds":[outbound]}))
}

fn configuration(profile: &Profile, core: Core) -> Value {
    render(
        profile,
        core,
        &Policy::parse(PROXY).unwrap(),
        Listeners {
            traffic: 1080,
            gateway: 1081,
        },
        false,
    )
    .unwrap()
}

fn outbound(profile: &Profile, core: Core) -> Value {
    let config = configuration(profile, core);
    config[if core == Core::Mihomo {
        "proxies"
    } else {
        "outbounds"
    }][0]
        .clone()
}

#[test]
fn xray_vless_uses_the_preferred_core_and_exports_a_connection_url() {
    let original = xray_vless();
    let profile = from_xray(original.clone());
    assert!(profile.original_link.is_none());
    for core in Core::ALL {
        assert_eq!(select(&profile, core).unwrap().core, core);
    }
    let xray = outbound(&profile, Core::Xray);
    assert_eq!(xray["streamSettings"], original["streamSettings"]);
    let sing_box = outbound(&profile, Core::SingBox);
    let mihomo = outbound(&profile, Core::Mihomo);
    assert_eq!(sing_box["tls"]["reality"]["short_id"], "aabb");
    assert_eq!(mihomo["reality-opts"]["short-id"], "aabb");
    assert_eq!(mihomo["client-fingerprint"], "chrome");
    assert_eq!(mihomo["servername"], "cover.example.test");
    assert_eq!(mihomo["flow"], "xtls-rprx-vision");

    let url = profile.connection_url().unwrap();
    assert!(url.starts_with("vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?"));
    let copied = parse_link(&url).unwrap();
    assert_eq!(copied.name, profile.name);
    assert_eq!(outbound(&copied, Core::Mihomo), mihomo);
}

#[test]
fn xray_hysteria_normalizes_salamander_and_auth_and_urls_round_trip_on_all_cores() {
    let profile = from_xray(xray_hysteria());
    for core in Core::ALL {
        assert_eq!(select(&profile, core).unwrap().core, core);
    }
    let mihomo = outbound(&profile, Core::Mihomo);
    assert_eq!(mihomo["server"], "2001:db8::1");
    assert_eq!(mihomo["password"], "user:@ /+% secret");
    assert_eq!(mihomo["obfs"], "salamander");
    assert_eq!(mihomo["obfs-password"], "other@?& password");
    assert_eq!(mihomo["alpn"], json!(["h3"]));
    assert!(mihomo.get("client-fingerprint").is_none());
    let url = profile.connection_url().unwrap();
    assert!(url.starts_with("hysteria2://"));
    assert!(url.contains("@[2001:db8::1]:443?"));
    let copied = parse_link(&url).unwrap();
    for core in [Core::SingBox, Core::Mihomo] {
        assert_eq!(outbound(&copied, core), outbound(&profile, core));
    }
    let xray = outbound(&copied, Core::Xray);
    assert_eq!(xray["settings"], xray_hysteria()["settings"]);
    assert_eq!(
        xray["streamSettings"]["finalmask"]["udp"],
        xray_hysteria()["streamSettings"]["finalmask"]["udp"]
    );
    assert_eq!(
        xray["streamSettings"]["hysteriaSettings"]["auth"],
        "user:@ /+% secret"
    );
}

#[test]
fn native_sing_box_and_mihomo_use_the_same_translation_as_links() {
    let sing_box = import(json!({"outbounds":[{
        "type":"trojan","tag":"Trojan","server":"example.test","server_port":443,"password":"hello@world",
        "transport":{"type":"ws","path":"/ws","headers":{"Host":["cover.example.test"]}},
        "tls":{"enabled":true,"server_name":"cover.example.test"}
    }]}));
    let copied = parse_link(&sing_box.connection_url().unwrap()).unwrap();
    for core in Core::ALL {
        assert_eq!(select(&sing_box, core).unwrap().core, core);
    }
    assert_eq!(
        outbound(&sing_box, Core::Mihomo),
        outbound(&copied, Core::Mihomo)
    );
    assert_eq!(
        outbound(&copied, Core::Xray)["streamSettings"]["wsSettings"]["headers"]["Host"],
        "cover.example.test"
    );

    let mihomo = import(json!({"proxies":[{
        "type":"ss","name":"Shadowsocks","server":"example.test","port":8388,"udp":true,
        "cipher":"chacha20-ietf-poly1305","password":"with:punctuation@?"
    }]}));
    let copied = parse_link(&mihomo.connection_url().unwrap()).unwrap();
    for core in Core::ALL {
        assert_eq!(select(&mihomo, core).unwrap().core, core);
    }
    assert_eq!(
        outbound(&mihomo, Core::SingBox),
        outbound(&copied, Core::SingBox)
    );
    assert_eq!(
        outbound(&copied, Core::SingBox)["password"],
        "with:punctuation@?"
    );
}

#[test]
fn unsupported_required_options_keep_native_behavior() {
    let mut custom = xray_hysteria();
    custom["streamSettings"]["finalmask"]["quicParams"]["congestion"] = json!("reno");
    let profile = from_xray(custom.clone());
    let choice = select(&profile, Core::Mihomo).unwrap();
    assert_eq!(choice.core, Core::Xray);
    assert!(choice.reason.contains("congestion control"));
    assert!(profile.connection_url().is_none());
    assert_eq!(
        outbound(&profile, Core::Xray)["streamSettings"],
        custom["streamSettings"]
    );

    let mut custom = xray_vless();
    custom["streamSettings"]["realitySettings"]["mldsa65Verify"] =
        json!("synthetic-required-field");
    let profile = from_xray(custom);
    assert_eq!(select(&profile, Core::Mihomo).unwrap().core, Core::Xray);
    assert!(profile.connection_url().is_none());
}

#[test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
fn installed_cores_validate_translated_configs_offline() {
    let dir = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let dir = std::fs::canonicalize(dir).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let vless = from_xray(xray_vless());
    let hysteria = from_xray(xray_hysteria());
    let hysteria_link = parse_link(&hysteria.connection_url().unwrap()).unwrap();
    for profile in [&vless, &hysteria_link] {
        for core in Core::ALL {
            let config = configuration(profile, core);
            std::fs::write(temp.path().join("config.json"), config.to_string()).unwrap();
            let output = std::process::Command::new(dir.join(core.binary()))
                .args(core.arguments(true))
                .current_dir(&temp)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{} {}\n{}\n{}",
                core.binary(),
                profile.protocol(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn refresh_identity_keeps_native_endpoint_and_name_across_adapters() {
    let link = parse_link("socks5://example.test:1080#Local").unwrap();
    let identity = link.source_identity().unwrap();
    for body in [
        json!({"remarks":"Local", "outbounds":[{"protocol":"freedom"}, {"protocol":"socks",
            "settings":{"servers":[{"address":"EXAMPLE.test","port":1080}]}}]}),
        json!({"name":"Local", "outbounds":[{"type":"socks","server":"example.test","server_port":1080}]}),
    ] {
        let profile = import(body);
        assert_eq!(profile.source_identity().unwrap(), identity);
        assert_eq!(profile.protocol(), "socks");
    }
    let mihomo = |port| {
        import(json!({"proxies":[{"type":"socks5","name":"Local",
        "server":"example.test","port":port}]}))
    };
    assert_eq!(mihomo(1080).protocol(), "socks5");
    assert_ne!(
        mihomo(1080).source_identity().unwrap(),
        mihomo(1081).source_identity().unwrap()
    );
}
