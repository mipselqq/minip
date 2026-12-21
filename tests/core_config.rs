use minip_backend::{
    adapter::{Core, Listeners, render},
    profile::parse_link,
    routing::Policy,
};
use std::process::{Command, Stdio};

#[test]
fn block_quic_respects_direct_exceptions_and_proxy_matchers() {
    let profile = parse_link("socks5://127.0.0.1:1080").unwrap();
    let config = |core, text: &str, enabled| {
        let mut policy = Policy::parse(text).unwrap();
        policy.block_quic = enabled;
        render(
            &profile,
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
    for core in Core::ALL {
        assert_eq!(
            config(core, "default direct", true),
            config(core, "default direct", false)
        );
    }
    let text = "default direct\n[direct]\ndomain:safe.example.test\n[proxy]\nsuffix:example.test";
    let xray = config(Core::Xray, text, true);
    let rules = &xray["routing"]["rules"];
    assert_eq!(rules[1]["outboundTag"], "direct");
    assert_eq!(
        rules[2],
        serde_json::json!({
            "type":"field", "inboundTag":["traffic"], "domain":["domain:example.test"],
            "network":"udp", "port":443, "outboundTag":"reject"
        })
    );
    assert_eq!(rules[3]["outboundTag"], "proxy");
    assert_eq!(rules[4]["outboundTag"], "direct");
    let sing = config(Core::SingBox, text, true);
    let rules = &sing["route"]["rules"];
    assert_eq!(rules[1]["outbound"], "direct");
    assert_eq!(
        rules[2],
        serde_json::json!({
            "inbound":["traffic"], "domain_suffix":["example.test"],
            "network":"udp", "port":443, "action":"reject"
        })
    );
    assert_eq!(rules[3]["outbound"], "proxy");
    assert_eq!(sing["route"]["final"], "direct");
    let mihomo = config(Core::Mihomo, text, true);
    assert_eq!(mihomo["rules"][0], "IN-NAME,gateway,proxy");
    assert_eq!(
        mihomo["rules"][1],
        "SUB-RULE,(AND,((IN-NAME,traffic),(NETWORK,UDP),(DST-PORT,443))),quic"
    );
    assert_eq!(
        mihomo["sub-rules"]["quic"],
        serde_json::json!([
            "DOMAIN,safe.example.test,DIRECT",
            "DOMAIN-SUFFIX,example.test,REJECT",
            "MATCH,DIRECT"
        ])
    );
}

#[test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
fn real_core_config_checks() {
    let dir = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let dir = std::fs::canonicalize(dir).unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut policy =
        Policy::parse("default direct\n[direct]\nkeyword:sub.example\nip:192.0.2.1\n[proxy]\nkeyword:example\nip:192.0.2.0/24\nip:2001:db8::/32")
            .unwrap();
    policy.block_quic = true;
    for core in Core::ALL {
        let mut links = vec![
            "socks5://127.0.0.1:1080",
            "vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?security=tls&type=ws&path=%2Fa&sni=example.test",
            "vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?security=tls&type=grpc&serviceName=tunnel&path=tunnel&host=example.test&sni=example.test",
            "trojan://synthetic@example.test:443?security=tls",
            "ss://aes-128-gcm:synthetic@example.test:1080",
            "hysteria2://user:example@example.test:443?auth=user%3Aexample&mport=20000,21000-21003&obfs=salamander&obfs-password=synthetic",
        ];
        match core {
            Core::Xray | Core::Mihomo => links.push("vless://c0b4e970-1e48-48f5-993a-4a46aa5c3258@example.test:443?security=tls&type=xhttp&packetEncoding=xudp"),
            Core::SingBox => {},
        }
        for link in links {
            let profile = parse_link(link).unwrap();
            let config = render(
                &profile,
                core,
                &policy,
                Listeners {
                    traffic: 1080,
                    gateway: 1081,
                },
                false,
            )
            .unwrap();
            std::fs::write(
                data.path().join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let output = Command::new(dir.join(core.binary()))
                .args(core.arguments(true))
                .current_dir(data.path())
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}: {}{}",
                core.binary(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
