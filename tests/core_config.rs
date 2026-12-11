use minip_backend::{
    adapter::{Core, Listeners, render},
    profile::parse_link,
    routing::Policy,
};
use std::process::{Command, Stdio};

#[test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
fn real_core_config_checks() {
    let dir = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let dir = std::fs::canonicalize(dir).unwrap();
    let data = tempfile::tempdir().unwrap();
    let policy =
        Policy::parse("default direct\n[direct]\nkeyword:sub.example\nip:192.0.2.1\n[proxy]\nkeyword:example\nip:192.0.2.0/24\nip:2001:db8::/32")
            .unwrap();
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
