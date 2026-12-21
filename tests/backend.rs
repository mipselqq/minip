use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    process::{Child, ChildStdin, ChildStdout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn block_quic_applies_to_the_current_session_only_after_acknowledgement() {
    let cores = std::fs::canonicalize(std::env::var_os("MINIP_TEST_CORE_DIR").unwrap()).unwrap();
    for core in ["xray", "sing_box", "mihomo"] {
        let temp = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let dir = if core == "xray" {
            delayed_xray_cli(&cores, temp.path())
        } else {
            let dir = temp.path().join("cores");
            std::os::unix::fs::symlink(&cores, &dir).unwrap();
            dir
        };
        #[cfg(windows)]
        let dir = &cores;
        let mut wire = Wire::open(temp.path(), dir.as_os_str()).await;
        let group = wire
            .command(json!({"command":"create_group","name":"QUIC"}))
            .await["group"]
            .clone();
        wire.command(json!({"command":"paste","group":group,"text":"socks5://127.0.0.1:1"}))
            .await;
        let initial = wire.command(json!({"command":"snapshot"})).await;
        let mut settings = initial["settings"].clone();
        assert_eq!(settings["block_quic"], false);
        settings["preferred_core"] = json!(core);
        settings["block_quic"] = json!(true);
        let idle = wire
            .command(json!({"command":"apply_settings","settings":settings}))
            .await;
        assert!(idle.is_null());
        let connect = wire
            .command(
                json!({"command":"connect","mode":"proxy","profile":initial["profiles"][0]["id"]}),
            )
            .await;
        let connected = wire.operation(connect["operation"].as_u64().unwrap()).await;
        assert_eq!(connected["phase"], "completed", "{connected}");
        let mut session = connected["data"]["session"].clone();
        settings["block_quic"] = json!(false);
        #[cfg(unix)]
        if core == "xray" {
            std::fs::write(temp.path().join("pause"), []).unwrap();
            let request = wire
                .command(json!({"command":"apply_settings","settings":settings}))
                .await;
            let operation = request["operation"].as_u64().unwrap();
            wait_for_xray_submission(temp.path()).await;
            wire.command(json!({"command":"cancel","operation":operation}))
                .await;
            assert_eq!(wire.operation(operation).await["phase"], "cancelled");
            let current = wire.command(json!({"command":"snapshot"})).await;
            assert_eq!(current["settings"]["block_quic"], true);
            std::fs::write(temp.path().join("release"), []).unwrap();
        } else if core == "sing_box" {
            std::fs::remove_file(&dir).unwrap();
            let request = wire
                .command(json!({"command":"apply_settings","settings":settings}))
                .await;
            let failed = wire.operation(request["operation"].as_u64().unwrap()).await;
            assert_eq!(failed["failure"]["cause"], "missing_core", "{failed}");
            let current = wire.command(json!({"command":"snapshot"})).await;
            assert_eq!(current["settings"]["block_quic"], true);
            assert_eq!(current["connection"]["active"]["session"], session);
            std::os::unix::fs::symlink(&cores, &dir).unwrap();
        }
        for enabled in [false, true] {
            settings["block_quic"] = json!(enabled);
            let request = wire
                .command(json!({"command":"apply_settings","settings":settings}))
                .await;
            let applied = wire.operation(request["operation"].as_u64().unwrap()).await;
            assert_eq!(applied["phase"], "completed", "{core}: {applied}");
            let current = wire.command(json!({"command":"snapshot"})).await;
            assert_eq!(current["settings"]["block_quic"], enabled);
            let active = &current["connection"]["active"];
            assert_eq!(active["core"], core);
            assert_eq!(active["routing"], initial["routing"]);
            assert_eq!(active["session"] == session, core != "sing_box");
            session = active["session"].clone();
        }
    }
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn routing_changes_keep_open_streams_when_the_core_supports_live_reload() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let cores = std::fs::canonicalize(cores).unwrap();
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = target.local_addr().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let profile = format!("socks5://{}", upstream.local_addr().unwrap());
    tokio::spawn(routing_echo(target, None, b'd'));
    tokio::spawn(routing_echo(upstream, Some(destination), b'p'));

    for core in ["xray", "mihomo", "sing_box"] {
        let temp = tempfile::tempdir().unwrap();
        // Keep controller socket access working with long state paths.
        let state = temp.path().join("long-name-".repeat(12));
        #[cfg(unix)]
        let core_dir = if core == "xray" {
            delayed_xray_cli(&cores, temp.path())
        } else {
            cores.clone()
        };
        #[cfg(windows)]
        let core_dir = &cores;
        let mut wire = Wire::open(&state, core_dir.as_os_str()).await;
        let group = wire
            .command(json!({"command":"create_group","name":"Routing"}))
            .await["group"]
            .clone();
        wire.command(json!({"command":"paste","group":group,"text":profile}))
            .await;
        let initial = wire.command(json!({"command":"snapshot"})).await;
        let profile_id = &initial["profiles"][0]["id"];
        let mut settings = initial["settings"].clone();
        settings["preferred_core"] = json!(core);
        settings["probes"] = json!([{"url":"https://127.0.0.1:1/probe","expect":{"type":"ip"}}]);
        wire.command(json!({"command":"apply_settings","settings":settings}))
            .await;
        wire.command(json!({"command":"apply_routing","route":"direct_all"}))
            .await;
        let connect = wire
            .command(json!({"command":"connect","mode":"proxy","profile":profile_id}))
            .await;
        let started = wire.operation(connect["operation"].as_u64().unwrap()).await;
        assert_eq!(started["phase"], "completed", "{core}: {started}");
        let session = &started["data"]["session"];
        let connected = wire.command(json!({"command":"snapshot"})).await;
        let active = &connected["connection"]["active"];
        assert_eq!(active["core"], core);
        let proxy = active["proxy"].as_str().unwrap().parse().unwrap();
        let intent = &connected["connection"]["intent"];
        wire.command(json!({"command":"session_traffic","enabled":true}))
            .await;
        let mut original = open_echo(proxy, destination).await;
        assert_eq!(echo_reply(&mut original).await, b'd');

        let result = apply_route(&mut wire, json!("proxy_all")).await;
        assert_eq!(result["phase"], "completed", "{core}: {result}");
        assert_eq!(
            echo_reply(&mut open_echo(proxy, destination).await).await,
            b'p'
        );
        let mut proxied = open_echo(proxy, destination).await;
        if core == "sing_box" {
            assert_ne!(result["data"]["session"], *session);
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(2), original.read_u8()).await.unwrap(),
                Err(error) if matches!(error.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset)
            ));
        } else {
            assert_eq!(result["data"]["session"], *session);
            assert_eq!(echo_reply(&mut original).await, b'd');
            let diagnostics = wire.command(json!({"command":"session_traffic"})).await;
            let rows = diagnostics["connections"].as_array().unwrap();
            assert!(rows.len() >= 2, "expected the original and new streams");
            assert!(
                rows.iter()
                    .all(|row| row.get("route") == Some(&Value::Null))
            );
            assert_eq!(diagnostics["proxy"].get("rx"), Some(&Value::Null));
        }

        let route = wire
            .command(json!({
                "command":"save_routing","name":"First match",
                "text":"default proxy\n[direct]\nip:127.0.0.1\n[proxy]\nip:127.0.0.0/8"
            }))
            .await["route"]
            .clone();
        let result = apply_route(&mut wire, route.clone()).await;
        assert_eq!(result["phase"], "completed", "{core}: {result}");
        assert_eq!(
            echo_reply(&mut open_echo(proxy, destination).await).await,
            b'd'
        );
        if core != "sing_box" {
            assert_eq!(echo_reply(&mut proxied).await, b'p');
        }
        let current = wire.command(json!({"command":"snapshot"})).await;
        assert_eq!(current["connection"]["intent"], *intent);
        assert_eq!(current["connection"]["active"]["routing"], route);

        let invalid = wire
            .command(json!({
                "command":"save_routing","name":"Rejected by the core",
                "text":"default proxy\n[direct]\nregex:("
            }))
            .await["route"]
            .clone();
        let result = apply_route(&mut wire, invalid.clone()).await;
        assert_eq!(result["phase"], "failed", "{core}: {result}");
        assert_eq!(
            wire.command(json!({"command":"snapshot"})).await["routing"],
            route
        );
        assert_eq!(
            echo_reply(&mut open_echo(proxy, destination).await).await,
            b'd'
        );

        if core == "xray" {
            let state_file = state.join("state/state.json");
            let backup = state_file.with_extension("bak");
            std::fs::rename(&state_file, &backup).unwrap();
            std::fs::create_dir(&state_file).unwrap();
            let request = wire
                .command(json!({"command":"remove_routing","route":route}))
                .await;
            let failed = wire.operation(request["operation"].as_u64().unwrap()).await;
            assert_eq!(failed["failure"]["stage"], "publication", "{failed}");
            std::fs::remove_dir(&state_file).unwrap();
            std::fs::rename(backup, &state_file).unwrap();
            wire.wait(|event| {
                event["event"] == "connection"
                    && event["connection"]["pending"].is_null()
                    && event["connection"]["cleanup"] == 0
                    && event["connection"]["failure"]["stage"] == "publication"
                    && event["connection"]["active"]["routing"] == route
            })
            .await;
            assert_eq!(
                echo_reply(&mut open_echo(proxy, destination).await).await,
                b'd'
            );
        }
        #[cfg(unix)]
        if core == "xray" {
            std::fs::write(temp.path().join("pause"), []).unwrap();
            let id = wire
                .command(json!({"command":"remove_routing","route":route}))
                .await["operation"]
                .as_u64()
                .unwrap();
            wait_for_xray_submission(temp.path()).await;
            wire.command(json!({"command":"cancel","operation":id}))
                .await;
            assert_eq!(wire.operation(id).await["phase"], "cancelled");
            let current = wire.command(json!({"command":"snapshot"})).await;
            assert_eq!(current["routing"], route);
            assert!(
                current["rules"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|rule| rule["id"] == route)
            );
            assert!(current["connection"]["cleanup"].as_u64().unwrap() > 0);
            let latest = wire
                .command(json!({"command":"apply_routing","route":"direct_all"}))
                .await["operation"]
                .as_u64()
                .unwrap();
            std::fs::write(temp.path().join("release"), []).unwrap();
            let finished = wire.operation(latest).await;
            assert_eq!(finished["phase"], "completed", "{finished}");
            assert_eq!(finished["data"]["session"], *session);
            assert_eq!(
                echo_reply(&mut open_echo(proxy, destination).await).await,
                b'd'
            );
            assert_eq!(echo_reply(&mut original).await, b'd');
            assert_eq!(echo_reply(&mut proxied).await, b'p');
            assert_eq!(
                apply_route(&mut wire, route.clone()).await["phase"],
                "completed"
            );
        }
        let request = wire
            .command(json!({"command":"remove_routing","route":route}))
            .await;
        let finished = wire.operation(request["operation"].as_u64().unwrap()).await;
        assert_eq!(finished["phase"], "completed", "{core}: {finished}");
        let current = wire.command(json!({"command":"snapshot"})).await;
        assert_eq!(current["routing"], "proxy_all");
        assert_eq!(current["connection"]["active"]["routing"], "proxy_all");
        assert_eq!(current["connection"]["intent"], *intent);
        let rules = current["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["id"], invalid);
        assert_eq!(
            echo_reply(&mut open_echo(proxy, destination).await).await,
            b'p'
        );
    }
}

#[tokio::test]
async fn embedded_rules_keep_their_source_comment_without_a_live_reference() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let text = "default direct\n[proxy]\n\n  # srs:https://example.invalid/original.srs\n  suffix:example.org\n\nkeyword:foo#bar\n";
    let saved = wire
        .command(json!({"command":"save_routing", "name":"Embedded", "text":text}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(snapshot["rules"][0]["id"], saved["route"]);
    assert_eq!(snapshot["rules"][0]["text"], text);
    let inspect = |draft: String| json!({"command":"inspect_rulesets", "text":draft});
    let inspected = wire.command(inspect(text.to_owned())).await;
    assert_eq!(inspected["rulesets"], json!([]));
    let mixed = format!("{text}srs:https://example.invalid/live.srs");
    let inspected = wire.command(inspect(mixed)).await;
    assert_eq!(inspected["rulesets"], json!([{"line":8,"rules":null}]));
    let invalid = wire.request(inspect(format!("{text}invalid"))).await;
    assert_eq!(invalid["failure"]["line"], 8);
}

#[tokio::test]
async fn routing_profiles_require_unique_names_and_can_be_deleted() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let save = |route: Value, name: &str| {
        json!({
            "command":"save_routing", "route":route, "name":name, "text":"default direct"
        })
    };
    let first = wire.command(save(Value::Null, " Work ")).await["route"].clone();
    let second = wire.command(save(Value::Null, "Home")).await["route"].clone();
    for (route, name) in [
        (Value::Null, " work "),
        (second.clone(), "WORK"),
        (Value::Null, "Proxy All"),
    ] {
        let reply = wire.request(save(route, name)).await;
        assert_eq!(reply["ok"], false);
        assert!(
            reply["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("already exists")
        );
    }
    assert_eq!(
        wire.command(save(first.clone(), "Work")).await["route"],
        first
    );
    assert_eq!(
        wire.request(json!({"command":"remove_routing","route":"direct_all"}))
            .await["ok"],
        false
    );
    wire.command(json!({"command":"apply_routing","route":first}))
        .await;
    wire.command(json!({"command":"remove_routing","route":second}))
        .await;
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["routing"],
        first
    );
    wire.command(json!({"command":"remove_routing","route":first}))
        .await;
    assert_eq!(wire.request(save(first, "Work")).await["ok"], false);
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());

    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(snapshot["routing"], "proxy_all");
    assert_eq!(snapshot["rules"], json!([]));
    wire.command(save(Value::Null, "work")).await;
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn switch_profiles_and_preferred_core_with_the_applied_routing_policy() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let cores = std::fs::canonicalize(cores).unwrap();
    let temp = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    let core_dir = cores;
    #[cfg(unix)]
    let core_dir = delayed_xray_cli(&cores, temp.path());
    #[cfg(unix)]
    for name in ["mihomo", "sing-box"] {
        std::os::unix::fs::symlink(cores.join(name), core_dir.join(name)).unwrap();
    }
    let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = destination.local_addr().unwrap();
    tokio::spawn(routing_echo(destination, None, b'd'));
    let mut links = Vec::new();
    for reply in *b"ab" {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        links.push(format!("socks5://{}", upstream.local_addr().unwrap()));
        tokio::spawn(routing_echo(upstream, Some(address), reply));
    }

    let mut wire = Wire::open(temp.path(), core_dir.as_os_str()).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Profiles"}))
        .await["group"]
        .clone();
    wire.command(json!({"command":"paste","group":group,"text":links.join("\n")}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    let [a, b] = [
        snapshot["profiles"][0]["id"].clone(),
        snapshot["profiles"][1]["id"].clone(),
    ];
    let mut settings = snapshot["settings"].clone();
    settings["probes"] = json!([{"url":"https://127.0.0.1:1/probe","expect":{"type":"ip"}}]);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let connect = wire
        .command(json!({"command":"connect","mode":"proxy","profile":a}))
        .await;
    let started = wire.operation(connect["operation"].as_u64().unwrap()).await;
    assert_eq!(started["phase"], "completed", "{started}");
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    let proxy = snapshot["connection"]["active"]["proxy"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut original = open_echo(proxy, address).await;
    assert_eq!(echo_reply(&mut original).await, b'a');
    let process = core_directory(temp.path()).await;

    let before = started["data"]["session"].clone();
    #[cfg(unix)]
    {
        // Pause the command after Xray accepted the routing table that names B.
        std::fs::write(temp.path().join("pause"), []).unwrap();
        let pending = wire.command(json!({"command":"connect","profile":b})).await["operation"]
            .as_u64()
            .unwrap();
        wait_for_xray_submission(temp.path()).await;
        wire.command(json!({"command":"cancel","operation":pending}))
            .await;
        assert_eq!(wire.operation(pending).await["phase"], "cancelled");
        assert_eq!(
            wire.command(json!({"command":"snapshot"})).await["connection"]["active"]["profile"],
            a
        );
        std::fs::write(temp.path().join("release"), []).unwrap();
    }
    let latest = wire.command(json!({"command":"connect","profile":b})).await["operation"]
        .as_u64()
        .unwrap();
    let switched = wire.operation(latest).await;
    assert_eq!(switched["phase"], "completed", "{switched}");
    assert_ne!(switched["data"]["session"], before);
    assert_eq!(core_directory(temp.path()).await, process);
    assert_eq!(echo_reply(&mut original).await, b'a');
    assert_eq!(echo_reply(&mut open_echo(proxy, address).await).await, b'b');

    let routed = apply_route(&mut wire, json!("direct_all")).await;
    assert_eq!(routed["phase"], "completed", "{routed}");
    assert_eq!(routed["data"]["session"], switched["data"]["session"]);
    assert_eq!(echo_reply(&mut open_echo(proxy, address).await).await, b'd');

    #[cfg(unix)]
    let pending_route = {
        std::fs::remove_file(temp.path().join("submitted")).unwrap();
        std::fs::remove_file(temp.path().join("release")).unwrap();
        std::fs::write(temp.path().join("pause"), []).unwrap();
        let pending_route = wire
            .command(json!({"command":"apply_routing","route":"proxy_all"}))
            .await["operation"]
            .as_u64()
            .unwrap();
        wait_for_xray_submission(temp.path()).await;
        pending_route
    };
    #[cfg(windows)]
    assert_eq!(
        apply_route(&mut wire, json!("proxy_all")).await["phase"],
        "completed"
    );

    for (core, profile) in [("mihomo", &a), ("sing_box", &b)] {
        settings["preferred_core"] = json!(core);
        let change = wire
            .command(json!({"command":"apply_settings","settings":settings}))
            .await;
        #[cfg(unix)]
        if core == "mihomo" {
            std::fs::write(temp.path().join("release"), []).unwrap();
            assert_eq!(wire.operation(pending_route).await["phase"], "cancelled");
        }
        let switched_core = wire.operation(change["operation"].as_u64().unwrap()).await;
        assert_eq!(switched_core["phase"], "completed", "{switched_core}");
        let snapshot = wire.command(json!({"command":"snapshot"})).await;
        let active = &snapshot["connection"]["active"];
        assert_eq!(active["core"], core);
        assert_eq!(active["routing"], "proxy_all");
        assert_eq!(&active["profile"], if core == "mihomo" { &b } else { &a });
        wire.wait(|event| {
            event["event"] == "connection"
                && event["connection"]["cleanup"] == 0
                && event["connection"]["active"]["session"] == switched_core["data"]["session"]
        })
        .await;
        let mut established = open_echo(proxy, address).await;
        assert_eq!(
            echo_reply(&mut established).await,
            if core == "mihomo" { b'b' } else { b'a' }
        );
        let process = core_directory(temp.path()).await;
        let next = wire
            .command(json!({"command":"connect","profile":profile}))
            .await;
        let next = wire.operation(next["operation"].as_u64().unwrap()).await;
        assert_eq!(next["phase"], "completed", "{next}");
        assert_eq!(
            echo_reply(&mut open_echo(proxy, address).await).await,
            if core == "mihomo" { b'a' } else { b'b' }
        );
        if core == "mihomo" {
            assert_eq!(core_directory(temp.path()).await, process);
            assert_eq!(echo_reply(&mut established).await, b'b');
        } else {
            wire.wait(|event| {
                event["event"] == "connection"
                    && event["connection"]["cleanup"] == 0
                    && event["connection"]["active"]["session"] == next["data"]["session"]
            })
            .await;
            assert_ne!(core_directory(temp.path()).await, process);
        }
    }
}

#[cfg(unix)]
async fn wait_for_xray_submission(temp: &Path) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !temp.join("submitted").is_file() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn core_directories(temp: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(temp.join("state/runtime"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

async fn core_directory(temp: &Path) -> PathBuf {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let directories = core_directories(temp);
            if let [directory] = directories.as_slice() {
                return directory.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

async fn apply_route(wire: &mut Wire, route: Value) -> Value {
    let result = wire
        .command(json!({"command":"apply_routing","route":route}))
        .await;
    wire.operation(result["operation"].as_u64().unwrap()).await
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "changes system routing; requires an isolated Windows VM with the installed TUN service"]
async fn windows_tun_routes_through_each_adapter_and_releases_the_lease() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").unwrap();
    let target: SocketAddr = "192.0.2.1:19090".parse().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = format!("socks5://{}", upstream.local_addr().unwrap());
    tokio::spawn(routing_echo(upstream, Some(target), b'p'));
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), &cores).await;
    wire.deadline = Duration::from_secs(120);
    wire.command(json!({"command":"subscribe_core_logs","enabled":true}))
        .await;
    let group = wire
        .command(json!({"command":"create_group","name":"Local"}))
        .await;
    wire.command(json!({"command":"paste","group":group["group"],"text":link}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    let profile = &snapshot["profiles"][0]["id"];
    let mut settings = snapshot["settings"].clone();
    settings["probes"] = json!([{"url":"https://127.0.0.1:1/probe","expect":{"type":"ip"}}]);
    for core in ["xray", "sing_box", "mihomo"] {
        eprintln!("Testing {core}");
        settings["preferred_core"] = json!(core);
        wire.command(json!({"command":"apply_settings","settings":settings}))
            .await;
        let request = json!({"command":"connect","mode":"tun","profile":profile});
        if core == "sing_box" {
            let pending = wire.command(request.clone()).await["operation"]
                .as_u64()
                .unwrap();
            wire.wait(|event| event["operation"] == pending && event["phase"] == "setting_up_tun")
                .await;
            wire.command(json!({"command":"cancel","operation":pending}))
                .await;
            assert_eq!(wire.operation(pending).await["phase"], "cancelled");
        }
        let connect = wire.command(request).await;
        let result = wire.operation(connect["operation"].as_u64().unwrap()).await;
        assert_eq!(result["phase"], "completed", "{core}: {result}");
        let snapshot = wire.command(json!({"command":"snapshot"})).await;
        let active = &snapshot["connection"]["active"];
        assert_eq!(active["core"], core);
        assert!(active["proxy"].is_null());
        let mut connection =
            match tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(target)).await {
                Ok(Ok(stream)) => stream,
                result => {
                    wire.command(json!({"command":"snapshot"})).await;
                    for event in &wire.pending {
                        if event["event"] == "core_logs" {
                            eprintln!("{event}");
                        }
                    }
                    panic!("{core}: {result:?}");
                }
            };
        assert_eq!(echo_reply(&mut connection).await, b'p');
        drop(connection);
        if core == "mihomo" {
            wire.child.kill().await.unwrap();
            wire = Wire::open(temp.path(), &cores).await;
            wire.wait(|event| {
                event["event"] == "connection" && event["connection"]["active"]["core"] == core
            })
            .await;
            let mut restored =
                tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(target))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(echo_reply(&mut restored).await, b'p');
        }
        wire.pending.clear();
        wire.command(json!({"command":"disconnect"})).await;
        wire.wait(|event| {
            event["event"] == "connection"
                && event["connection"]["cleanup"] == 0
                && !event["connection"]["intent"]["requested"]
                    .as_bool()
                    .unwrap_or(true)
        })
        .await;
    }
    wire.command(json!({"command":"quit"})).await;
}

async fn routing_echo(listener: TcpListener, destination: Option<SocketAddr>, reply: u8) {
    while let Ok((mut stream, _)) = listener.accept().await {
        tokio::spawn(async move {
            if let Some(destination) = destination {
                let mut greeting = [0; 3];
                stream.read_exact(&mut greeting).await?;
                stream.write_all(&[5, 0]).await?;
                let mut request = [0; 10];
                stream.read_exact(&mut request).await?;
                if request[..4] != [5, 1, 0, 1]
                    || request[4..8]
                        != match destination.ip() {
                            std::net::IpAddr::V4(ip) => ip.octets(),
                            _ => unreachable!(),
                        }
                    || request[8..] != destination.port().to_be_bytes()
                {
                    return stream.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await;
                }
                stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
            }
            while stream.read_u8().await.is_ok() {
                stream.write_u8(reply).await?;
            }
            Ok(())
        });
    }
}

async fn open_echo(proxy: SocketAddr, destination: SocketAddr) -> TcpStream {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut stream = TcpStream::connect(proxy).await.unwrap();
        stream.write_all(&[5, 1, 0]).await.unwrap();
        let mut greeting = [0; 2];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 0]);
        let [high, low] = destination.port().to_be_bytes();
        stream
            .write_all(&[5, 1, 0, 1, 127, 0, 0, 1, high, low])
            .await
            .unwrap();
        let mut response = [0; 10];
        stream.read_exact(&mut response).await.unwrap();
        assert_eq!(response[..4], [5, 0, 0, 1]);
        stream
    })
    .await
    .unwrap()
}

async fn echo_reply(stream: &mut TcpStream) -> u8 {
    tokio::time::timeout(Duration::from_secs(3), async {
        stream.write_u8(b'x').await.unwrap();
        stream.read_u8().await.unwrap()
    })
    .await
    .unwrap()
}

#[cfg(unix)]
fn delayed_xray_cli(cores: &Path, temp: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp.join("cores");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("xray");
    let binary = json!(cores.join("xray"));
    let control = json!(temp);
    std::fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env python3
import os
from pathlib import Path
import subprocess
import sys
import time

binary = {binary}
control = Path({control})
args = [binary, *sys.argv[1:]]
pause = control / "pause"
if sys.argv[1:3] == ["api", "adrules"] and pause.is_file():
    pause.unlink()
    subprocess.run(args, check=True)
    (control / "submitted").touch()
    while not (control / "release").is_file():
        time.sleep(0.005)
else:
    os.execv(binary, args)
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn rulesets_block_startup_and_refresh_atomically() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let temp = tempfile::tempdir().unwrap();
    let compile = |suffix: &str, pattern: &str| {
        let input = temp.path().join("rules.json");
        let output = temp.path().join("rules.srs");
        std::fs::write(
            &input,
            json!({
                "version":3,"rules":[{
                    "domain_regex":pattern,"domain_suffix":suffix,"ip_cidr":"192.0.2.0/24"
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(
            Command::new(Path::new(&cores).join("sing-box"))
                .args(["rule-set", "compile"])
                .arg(input)
                .arg("--output")
                .arg(&output)
                .status()
                .unwrap()
                .success()
        );
        std::fs::read(output).unwrap()
    };
    let pattern = r"^r[0-9]{1,3}\.invalid$";
    let translated = |suffix| format!("regex:{pattern}\nsuffix:{suffix}\nip:192.0.2.0/24");
    let response = Arc::new(Mutex::new(compile("first.invalid", pattern)));
    let paused = Arc::new(AtomicBool::new(true));
    let hits = Arc::new(AtomicUsize::new(0));
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let profile = format!("socks5://{}", socks.local_addr().unwrap());
    let (bodies, pause, requests) = (response.clone(), paused.clone(), hits.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = server.accept().await {
            let (bodies, pause, requests) = (bodies.clone(), pause.clone(), requests.clone());
            tokio::spawn(async move {
                let mut prefix = [0; 4];
                if socket.read_exact(&mut prefix).await.is_err() || &prefix != b"GET " {
                    return;
                }
                let mut io = BufReader::new(socket);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                let broken = line.starts_with("/broken.srs ");
                loop {
                    line.clear();
                    match io.read_line(&mut line).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) if line == "\r\n" => break,
                        _ => {}
                    }
                }
                requests.fetch_add(1, Ordering::SeqCst);
                if pause.load(Ordering::SeqCst) {
                    let _ = io.read_u8().await;
                    return;
                }
                let body = if broken {
                    b"invalid".to_vec()
                } else {
                    bodies.lock().unwrap().clone()
                };
                let socket = io.get_mut();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if socket.write_all(header.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(&body).await;
                }
            });
        }
    });
    tokio::spawn(async move {
        while let Ok((socket, _)) = socks.accept().await {
            tokio::spawn(forward(socket, address));
        }
    });

    let mut wire = Wire::open(temp.path(), &cores).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Rulesets"}))
        .await["group"]
        .clone();
    wire.command(json!({"command":"paste","group":group,"text":profile}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    let profile = snapshot["profiles"][0]["id"].clone();
    let mut settings = snapshot["settings"].clone();
    settings["probes"] = json!([{"url":format!("https://{address}/probe"),"expect":{"type":"ip"}}]);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let text = format!("default direct\n[proxy]\nsrs:http://{address}/rules.srs");
    let routing = wire
        .command(json!({"command":"save_routing","name":"Remote rules","text":text}))
        .await["route"]
        .clone();
    wire.command(json!({"command":"apply_routing","route":routing}))
        .await;
    let inspect = json!({"command":"inspect_rulesets","route":routing,"text":text});
    assert_eq!(
        wire.command(inspect.clone()).await["rulesets"],
        json!([{"line":3,"rules":null}])
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let connect = json!({"command":"connect","mode":"proxy","profile":profile});
    let pending = wire.command(connect.clone()).await["operation"]
        .as_u64()
        .unwrap();
    wire.wait(|event| event["operation"] == pending && event["phase"] == "resolving_rulesets")
        .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(wire.command(json!({"command":"snapshot"})).await["connection"]["active"].is_null());
    wire.command(json!({"command":"cancel","operation":pending}))
        .await;
    assert_eq!(wire.operation(pending).await["phase"], "cancelled");
    assert!(wire.command(inspect.clone()).await["rulesets"][0]["rules"].is_null());

    paused.store(false, Ordering::SeqCst);
    let pending = wire.command(connect).await["operation"].as_u64().unwrap();
    let connected = wire.operation(pending).await;
    assert_eq!(connected["phase"], "completed", "{connected}");
    let session = connected["data"]["session"].clone();
    let installed = wire.command(inspect.clone()).await["rulesets"].clone();
    assert_eq!(
        installed,
        json!([{"line":3,"rules":translated("first.invalid")}])
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let refresh = json!({"command":"refresh_rulesets","text":text});
    *response.lock().unwrap() = compile("broken.invalid", "(");
    let operation = wire.command(refresh.clone()).await["operation"]
        .as_u64()
        .unwrap();
    let failed = wire.operation(operation).await;
    assert_eq!(failed["phase"], "failed");
    assert_eq!(failed["failure"]["line"], 3);
    assert_eq!(wire.command(inspect.clone()).await["rulesets"], installed);
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["connection"]["active"]["session"],
        session
    );

    *response.lock().unwrap() = compile("second.invalid", pattern);
    let operation = wire.command(refresh).await["operation"].as_u64().unwrap();
    let updated = wire.operation(operation).await;
    assert_eq!(updated["phase"], "completed", "{updated}");
    assert_eq!(updated["data"]["session"], session);
    assert_eq!(
        wire.command(inspect).await["rulesets"][0]["rules"],
        translated("second.invalid")
    );

    let automatic = format!(
        "{text}?automatic\nsrs:http://{address}/other.srs\nsrs:http://{address}/other.srs\nsrs:http://{address}/broken.srs"
    );
    // A bad draft link prevents publication of every change in that manual request.
    let manual = wire
        .command(json!({"command":"refresh_rulesets","text":automatic}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let failed = wire.operation(manual).await;
    assert_eq!(failed["phase"], "failed");
    assert_eq!(failed["failure"]["line"], 6);
    let links = wire
        .command(json!({"command":"inspect_rulesets","text":automatic}))
        .await;
    assert!(
        links["rulesets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|link| link["rules"].is_null())
    );
    assert_eq!(hits.load(Ordering::SeqCst), 7);

    // Independent scheduled sources still refresh when one of their peers fails.
    wire.command(json!({"command":"save_routing","name":"Automatic","text":automatic}))
        .await;
    settings["auto_refresh_rulesets"] = json!(true);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let event = wire
        .wait(|event| {
            event["phase"] == "refreshing_rulesets"
                && event["operation"].as_u64().is_some_and(|id| id > manual)
        })
        .await;
    let automatic_operation = event["operation"].as_u64().unwrap();
    assert_eq!(
        wire.operation(automatic_operation).await["phase"],
        "completed"
    );
    let inspected = wire
        .command(json!({"command":"inspect_rulesets","text":automatic}))
        .await;
    let resolved = inspected["rulesets"].as_array().unwrap();
    assert_eq!(resolved.len(), 4);
    assert!(resolved[3]["rules"].is_null());
    let diagnostic = wire
        .wait(|event| event["event"] == "diagnostic" && event["failure"]["line"] == 6)
        .await;
    assert_eq!(diagnostic["failure"]["cause"], "invalid_response");
    for link in &resolved[..3] {
        assert_eq!(link["rules"], translated("second.invalid"));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 10);

    settings["auto_refresh_rulesets"] = json!(false);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let archive = temp.path().join("rulesets.minip");
    let operation = wire
        .command(json!({"command":"export","path":archive}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(operation).await["phase"], "completed");
    let destination = tempfile::tempdir().unwrap();
    let mut restored = Wire::open(destination.path(), &cores).await;
    paused.store(true, Ordering::SeqCst);
    let operation = restored
        .command(json!({"command":"preview_import","path":archive}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let preview = restored.operation(operation).await;
    assert_eq!(preview["phase"], "completed", "{preview}");
    restored
        .command(json!({"command":"import","token":preview["data"]["token"]}))
        .await;
    restored
        .wait(|event| event["connection"]["active"]["routing"] == routing)
        .await;
    assert_eq!(
        restored
            .command(json!({"command":"inspect_rulesets","text":text}))
            .await["rulesets"][0]["rules"],
        translated("second.invalid")
    );
    assert_eq!(hits.load(Ordering::SeqCst), 10);
}

#[cfg(unix)]
#[tokio::test]
async fn autostart_reconciles_legacy_entry_to_the_installed_gui() {
    let temp = tempfile::tempdir().unwrap();
    #[cfg(target_os = "linux")]
    let entry = temp.path().join("config/autostart/minip.desktop");
    #[cfg(target_os = "macos")]
    let entry = temp
        .path()
        .join("Library/LaunchAgents/org.minip.login.plist");
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    assert!(!entry.exists());

    settings["autostart"] = json!(true);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let gui = std::fs::canonicalize(env!("CARGO_BIN_EXE_minip-backend"))
        .unwrap()
        .with_file_name("minip");
    #[cfg(target_os = "linux")]
    let expected = format!("Exec=\"{}\" --tray", gui.display());
    #[cfg(target_os = "macos")]
    let expected = format!(
        "<key>ProgramArguments</key><array><string>{}</string><string>--tray</string></array>",
        gui.display()
    );
    let check_entry = || {
        let contents = std::fs::read_to_string(&entry).unwrap();
        assert!(contents.lines().any(|line| line == expected), "{contents}");
    };
    check_entry();
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());

    std::fs::write(
        &entry,
        "[Desktop Entry]\nType=Application\nName=minip\nExec=minip --tray\nIcon=minip\n",
    )
    .unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    assert_eq!(settings["autostart"], true);
    check_entry();

    settings["autostart"] = json!(false);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    assert!(!entry.exists());
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());
}

#[tokio::test]
async fn native_profile_url_is_available_without_leaking_credentials_in_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Manual"}))
        .await["group"]
        .clone();
    let password = "synthetic-password-for-copy";
    let text = json!([
        {"remarks":"Shareable","outbounds":[{
            "protocol":"trojan","settings":{"servers":[{"address":"example.test","port":443,"password":password}]},
            "streamSettings":{"network":"tcp","security":"tls","tlsSettings":{"serverName":"cover.example.test"}}
        }]},
        {"remarks":"Native settings","outbounds":[{
            "protocol":"trojan","settings":{"servers":[{"address":"example.test","port":443,"password":password}]},
            "streamSettings":{"network":"tcp","security":"tls","tlsSettings":{"serverName":"cover.example.test","minVersion":"1.3"}}
        }]},
        {"outbounds":[{"protocol":"unsupported"}]}
    ]).to_string();
    let imported = wire
        .command(json!({"command":"paste","group":group,"text":text}))
        .await;
    assert_eq!(imported["rejected"].as_array().unwrap().len(), 1);
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    settings["preferred_core"] = json!("mihomo");
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    assert!(!snapshot.to_string().contains(password));
    let profiles = snapshot["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["adapter"]["core"], "mihomo");
    assert_eq!(profiles[0]["has_profile_url"], true);
    assert_eq!(profiles[1]["adapter"]["core"], "xray");
    assert_eq!(profiles[1]["has_profile_url"], false);

    let url = wire
        .command(json!({"command":"profile_url","profile":profiles[0]["id"]}))
        .await["url"]
        .clone();
    let copied = minip_backend::profile::parse_link(url.as_str().unwrap()).unwrap();
    assert_eq!(copied.name, "Shareable");
    assert!(
        url.as_str()
            .unwrap()
            .starts_with(&format!("trojan://{password}@example.test:443?"))
    );
    let unavailable = wire
        .request(json!({"command":"profile_url","profile":profiles[1]["id"]}))
        .await;
    assert_eq!(unavailable["ok"], false);
    let shared = wire.command(json!({"command":"share","group":group})).await;
    assert_eq!(shared["profile_links"], json!([url]));
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());
}

#[tokio::test]
async fn oversized_request_does_not_close_the_command_stream() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let chunk = [b'x'; 65536];
    for _ in 0..minip_backend::control::MAX_REQUEST_BYTES / chunk.len() {
        wire.input.write_all(&chunk).await.unwrap();
    }
    wire.input.write_all(b"more\n").await.unwrap();
    let failure = wire
        .wait(|event| {
            event["event"] == "diagnostic" && event["failure"]["cause"] == "invalid_input"
        })
        .await;
    assert_eq!(failure["failure"]["message"], "request exceeds size limit");
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["profiles"],
        json!([])
    );
}

#[tokio::test]
async fn folded_yaml_urls_are_configuration_and_never_fetch_targets() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/fixture", listener.local_addr().unwrap());
    for (index, key) in [
        "proxies:",
        "\"proxies\":",
        "proxies :",
        "'proxies':",
        r#""\x70roxies":"#,
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!(
            "{key}
  - name: Local
    type: vmess
    server: 127.0.0.1
    port: 1080
    uuid: 11111111-2222-4333-8444-555555555555
    alterId: 0
    cipher: auto
    network: ws
    ws-opts:
      headers:
        Origin: >-
          {url}"
        );
        let result = wire
            .command(json!({"command":"import_text","name":"Group","text":text}))
            .await;
        assert_eq!(result["rejected"], json!([]));
        assert_eq!(result["operations"], json!([]));
        let state: Value =
            serde_json::from_slice(&std::fs::read(temp.path().join("state/state.json")).unwrap())
                .unwrap();
        assert_eq!(
            state["profiles"].as_array().unwrap().len(),
            index + 1,
            "{key}"
        );
        assert_eq!(
            state["profiles"][index]["profile"]["config"]["outbound"]["ws-opts"]["headers"]["Origin"],
            url
        );
    }
}

#[tokio::test]
async fn clipboard_preserves_multiline_yaml_in_new_and_existing_groups() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let text = "proxies:\n  - name: Local\n    type: socks5\n    server: 127.0.0.1\n    port: 1080";
    let import = wire
        .command(json!({"command":"import_text","name":"Group","text":text}))
        .await;
    assert_eq!(import["rejected"], json!([]));
    let state = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(state["profiles"][0]["name"], "Local");
    let group = &state["groups"][0]["id"];
    let result = wire
        .command(json!({"command":"paste","group":group,"text":text.replace("Local","Second")}))
        .await;
    assert_eq!(result["rejected"], json!([]));
    let state = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(state["profiles"][1]["name"], "Second");
    assert_eq!(state["profiles"][1]["group"], *group);
}

#[tokio::test]
async fn clipboard_preview_is_read_only_and_manual_import_commits_once() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let before = wire.command(json!({"command":"snapshot"})).await;
    // A standalone HTTP URL still belongs in the editable subscription
    // dialog when a fragment makes it invalid for downloading.
    for (text, count) in [
        (" HTTPS://example.invalid/a#name\n", 1),
        ("https://example.invalid/a b", 0),
        ("http-proxy://example.invalid:8000", 0),
    ] {
        assert_eq!(
            wire.command(json!({"command":"inspect_paste","text":text}))
                .await,
            json!({"subscriptions":count})
        );
    }
    let urls = " https://example.invalid/a?token=private\n\nhttps://example.invalid/b  ";
    assert_eq!(
        wire.command(json!({"command":"inspect_paste","text":urls}))
            .await,
        json!({"subscriptions":2})
    );
    let text =
        "socks5://127.0.0.1:1010#one\nvless://invalid@localhost:443\nsocks5://127.0.0.1:1020#two";
    assert_eq!(
        wire.command(json!({"command":"inspect_paste","text":format!("{urls}\n{text}")}))
            .await,
        json!({"subscriptions":0})
    );
    for name in [Value::Null, json!("   ")] {
        assert_eq!(
            wire.request(json!({"command":"import_text","text":text,"name":name}))
                .await["ok"],
            false
        );
    }
    let unchanged = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(unchanged["revision"], before["revision"]);
    assert_eq!(unchanged["groups"], json!([]));
    let result = wire
        .command(json!({"command":"import_text","text":text,"name":"My group"}))
        .await;
    assert_eq!(result["rejected"][0]["entry"], 2);
    let after = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(after["revision"], before["revision"].as_u64().unwrap() + 1);
    assert_eq!(after["groups"][0]["profile_count"], 2);
    assert_eq!(after["profiles"][0]["name"], "one");
    assert_eq!(after["profiles"][1]["name"], "two");
    assert_eq!(after["profiles"][1]["group"], after["groups"][0]["id"]);
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn subscriptions_and_rulesets_share_one_batch_limit() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").unwrap();
    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut wire = Wire::open(temp.path(), &cores).await;
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    settings["refresh_parallelism"] = json!(3);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;

    // Hold one subscription and two distinct rulesets open at the same time.
    let accept = async || {
        tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap()
            .0
    };
    let subscription = wire
        .command(json!({"command":"add_subscription","url":format!("{url}/list")}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let _list = accept().await;
    let text =
        format!("default direct\n[proxy]\nsrs:{url}/a\nsrs:{url}/a\nsrs:{url}/b\nsrs:{url}/c");
    let refresh = wire
        .command(json!({"command":"refresh_rulesets","text":text}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let (_first, _second) = (accept().await, accept().await);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
    for operation in [refresh, subscription] {
        wire.command(json!({"command":"cancel", "operation":operation}))
            .await;
        assert_eq!(wire.operation(operation).await["phase"], "cancelled");
    }
    let inspected = wire
        .command(json!({"command":"inspect_rulesets","text":text}))
        .await;
    assert!(
        inspected["rulesets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|link| link["rules"].is_null())
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn scheduled_subscriptions_use_twenty_slots_by_default() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut store = minip_backend::state::Store::open(&temp.path().join("state")).unwrap();
    let mut state = store.state.clone();
    state.settings.auto_refresh = true;
    for _ in 0..22 {
        state.add_source(fixture.url("/list"), None).unwrap();
    }
    state.sources[0].automatic = false;
    store.commit(state).unwrap();
    drop(store);
    fixture.delay_list.store(true, Ordering::Relaxed);
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    fixture.wait_for_lists(20).await;
    let mut batch = Vec::new();
    for _ in 0..20 {
        let started = wire.wait(|event| event["phase"] == "fetching").await;
        batch.push(started["operation"].as_u64().unwrap());
    }
    for (i, id) in batch.into_iter().enumerate() {
        wire.command(json!({"command":"cancel","operation":id}))
            .await;
        assert_eq!(wire.operation(id).await["phase"], "cancelled");
        if i == 0 {
            assert_eq!(fixture.lists.load(Ordering::Relaxed), 20);
            fixture.delay_list.store(false, Ordering::Relaxed);
        }
    }
    let next = wire.wait(|event| event["phase"] == "fetching").await;
    assert_eq!(
        wire.operation(next["operation"].as_u64().unwrap()).await["phase"],
        "completed"
    );
    assert_eq!(fixture.lists.load(Ordering::Relaxed), 21);
}

#[tokio::test]
async fn selected_sources_share_in_order_and_remove_in_one_commit() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut store = minip_backend::state::Store::open(&temp.path().join("state")).unwrap();
    let mut state = store.state.clone();
    let manual = state.group("Manual".into());
    let first = state.add_source(fixture.url("/list"), None).unwrap();
    let keep = state.add_source(fixture.url("/keep"), None).unwrap();
    let last = state
        .add_source(fixture.url("/manual"), Some(manual.clone()))
        .unwrap();
    store.commit(state).unwrap();
    drop(store);
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let before = wire.command(json!({"command":"snapshot"})).await;
    let urls = wire
        .command(json!({"command":"source_urls","sources":[last,first]}))
        .await;
    assert_eq!(
        urls["subscription_urls"],
        json!([fixture.url("/manual"), fixture.url("/list")])
    );
    for command in ["source_urls", "remove_sources"] {
        let failed = wire
            .request(json!({"command":command,"sources":[first,"missing"]}))
            .await;
        assert_eq!(failed["ok"], false);
    }
    fixture.delay_list.store(true, Ordering::Relaxed);
    let refresh = wire
        .command(json!({"command":"refresh","source":first}))
        .await;
    fixture.wait_for_lists(1).await;
    wire.command(json!({"command":"remove_sources","sources":[last,first]}))
        .await;
    assert_eq!(
        wire.operation(refresh["operation"].as_u64().unwrap()).await["phase"],
        "cancelled"
    );
    let after = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(after["revision"], before["revision"].as_u64().unwrap() + 1);
    assert_eq!(after["sources"].as_array().unwrap().len(), 1);
    assert_eq!(after["sources"][0]["id"], keep);
    assert_eq!(after["groups"].as_array().unwrap().len(), 2);
    assert_eq!(after["groups"][0]["id"], manual);
    wire.command(json!({"command":"set_ui","value":{"test":true}}))
        .await;
    assert_eq!(
        wire.command(json!({"command":"undo"})).await["undone"],
        true
    );
    let restored = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(restored["sources"], before["sources"]);
    assert_eq!(restored["groups"], before["groups"]);
    assert_eq!(restored["ui"]["test"], true);
    assert_eq!(
        wire.command(json!({"command":"undo"})).await["undone"],
        false
    );
}

#[tokio::test]
async fn undo_groups_additions_and_cancels_pending_downloads() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let url = fixture.url("/list");
    let group = wire
        .command(json!({"command":"create_group","name":"Keep"}))
        .await;
    let added = wire
        .command(json!({"command":"import_text","name":"Mixed",
        "text":format!("socks5://127.0.0.1:1010#manual\n{url}\n{url}")}))
        .await;
    for op in added["operations"].as_array().unwrap() {
        assert_eq!(
            wire.operation(op.as_u64().unwrap()).await["phase"],
            "completed"
        );
    }
    let before = wire.command(json!({"command":"snapshot"})).await;
    let sources: Vec<_> = before["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["id"])
        .collect();
    assert_eq!(sources.len(), 2);
    wire.command(json!({"command":"remove_sources","sources":sources}))
        .await;
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["profiles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    wire.command(json!({"command":"undo"})).await;
    let restored = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(before["profiles"], restored["profiles"]);
    assert_eq!(before["sources"], restored["sources"]);
    wire.command(
        json!({"command":"reorder_groups","groups":[before["groups"][1]["id"],group["group"]]}),
    )
    .await;
    wire.command(json!({"command":"undo"})).await;
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["groups"],
        before["groups"]
    );
    wire.command(json!({"command":"undo"})).await;
    let undone = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(undone["sources"], json!([]));
    assert_eq!(undone["profiles"], json!([]));
    assert_eq!(undone["groups"][0]["id"], group["group"]);
    assert_eq!(undone["groups"].as_array().unwrap().len(), 1);

    fixture.delay_list.store(true, Ordering::Relaxed);
    let pending = wire
        .command(json!({"command":"paste","group":group["group"],
        "text":format!("socks5://127.0.0.1:1010#manual\n{url}")}))
        .await;
    fixture.wait_for_lists(3).await;
    wire.command(json!({"command":"undo"})).await;
    assert_eq!(
        wire.operation(pending["operations"][0].as_u64().unwrap())
            .await["phase"],
        "cancelled"
    );
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["profiles"],
        json!([])
    );
    wire.command(json!({"command":"undo"})).await;
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["groups"],
        json!([])
    );
}

#[tokio::test]
async fn undo_keeps_history_on_write_failure_and_can_cancel_without_writing() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let url = fixture.url("/list");
    let started = wire
        .command(json!({"command":"add_subscription","url":url}))
        .await;
    assert_eq!(
        wire.operation(started["operation"].as_u64().unwrap()).await["phase"],
        "completed"
    );
    fixture.delay_list.store(true, Ordering::Relaxed);
    let pending = wire
        .command(json!({"command":"add_subscription","url":url}))
        .await;
    fixture.wait_for_lists(2).await;
    let file = temp.path().join("state/state.json");
    let backup = file.with_extension("bak");
    std::fs::rename(&file, &backup).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert_eq!(
        wire.command(json!({"command":"undo"})).await["undone"],
        true
    );
    assert_eq!(
        wire.operation(pending["operation"].as_u64().unwrap()).await["phase"],
        "cancelled"
    );
    assert_eq!(wire.request(json!({"command":"undo"})).await["ok"], false);
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["sources"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(backup, &file).unwrap();
    assert_eq!(
        wire.command(json!({"command":"undo"})).await["undone"],
        true
    );
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["groups"],
        json!([])
    );
}

#[tokio::test]
async fn subscriptions_refresh_in_chunks_and_queued_work_is_cancellable() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let url = fixture.url("/list");
    let added = wire
        .command(json!({"command":"import_text","text":format!("{url}\n").repeat(5)}))
        .await;
    let ids = added["operations"].as_array().unwrap();
    assert_eq!(ids.len(), 5);
    let mut sources = Vec::new();
    for id in ids {
        let added = wire.operation(id.as_u64().unwrap()).await;
        assert_eq!(added["phase"], "completed");
        sources.push(added["data"]["source"].clone());
    }
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    assert_eq!(settings["refresh_parallelism"], 20);
    settings["refresh_parallelism"] = json!(2);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    fixture.delay_list.store(true, Ordering::Relaxed);
    let mut operations = Vec::new();
    for source in sources {
        let started = wire
            .command(json!({"command":"refresh","source":source}))
            .await;
        operations.push(started["operation"].as_u64().unwrap());
        if operations.len() <= 2 {
            fixture.wait_for_lists(5 + operations.len()).await;
        }
    }
    for index in [4, 0, 1] {
        let id = operations[index];
        wire.command(json!({"command":"cancel","operation":id}))
            .await;
        assert_eq!(wire.operation(id).await["phase"], "cancelled");
        if index == 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(fixture.lists.load(Ordering::Relaxed), 7);
            fixture.delay_list.store(false, Ordering::Relaxed);
        }
    }
    for id in &operations[2..4] {
        assert_eq!(wire.operation(*id).await["phase"], "completed");
    }
    assert_eq!(fixture.lists.load(Ordering::Relaxed), 9);
}

#[tokio::test]
async fn clipboard_fetches_are_independent_and_cancellable() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let url = fixture.url("/list");
    fixture.delay_list.store(true, Ordering::Relaxed);
    let added = wire
        .command(json!({"command":"import_text", "name":"Mixed",
        "text":format!("socks5://127.0.0.1:1010#manual\n{url}")}))
        .await;
    let id = added["operations"][0].as_u64().unwrap();
    fixture.wait_for_lists(1).await;
    wire.command(json!({"command":"cancel", "operation":id}))
        .await;
    assert_eq!(wire.operation(id).await["phase"], "cancelled");
    let manual = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(manual["groups"][0]["profile_count"], 1);
    assert_eq!(manual["profiles"][0]["name"], "manual");
    assert_eq!(manual["sources"], json!([]));

    fixture.delay_list.store(false, Ordering::Relaxed);
    let standalone = wire
        .command(json!({"command":"import_text", "text":format!("{url}#invalid\n{url}")}))
        .await;
    assert_eq!(standalone["rejected"][0]["entry"], 1);
    let id = standalone["operations"][0].as_u64().unwrap();
    assert_eq!(wire.operation(id).await["phase"], "completed");
    let after = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(after["groups"][0], manual["groups"][0]);
    assert_eq!(after["groups"][1]["managed_by"], after["sources"][0]["id"]);
    assert_eq!(after["groups"][1]["profile_count"], 1);
}

#[tokio::test]
async fn settings_context_previews_the_preset_even_with_a_custom_identity() {
    let temp = tempfile::tempdir().unwrap();
    let mut wire = Wire::open(temp.path(), temp.path().as_os_str()).await;
    let mut settings = wire.command(json!({"command":"snapshot"})).await["settings"].clone();
    settings["identity"]["preset"] = json!("custom");
    settings["identity"]["custom_user_agent"] = json!("Example/1");
    settings["identity"]["hwid"] = json!("persistent-device");
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let context = wire.command(json!({"command":"settings_context"})).await;
    assert_eq!(
        context["defaults"],
        wire.command(json!({"command":"defaults"})).await
    );
    assert_eq!(context["defaults"]["identity"]["hwid"], "persistent-device");
    assert!(
        context["happ_user_agent"]
            .as_str()
            .unwrap()
            .starts_with("Happ/4.8.3/Linux/")
    );
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["user_agent"],
        "Example/1"
    );
}

#[tokio::test]
async fn disconnected_modes_are_gated_persisted_and_restored_from_archive() {
    let temp = tempfile::tempdir().unwrap();
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = occupied.local_addr().unwrap();
    let mut wire = Wire::open_at(temp.path(), temp.path().as_os_str(), address).await;
    drop(occupied);
    let group = wire
        .command(json!({"command":"create_group","name":"Manual"}))
        .await["group"]
        .clone();
    wire.command(json!({"command":"paste","group":group,"text":"socks5://127.0.0.1:3000"}))
        .await;
    let initial = wire.command(json!({"command":"snapshot"})).await;
    let profile = initial["profiles"][0]["id"].clone();
    assert_eq!(initial["connection"]["can_connect"], false);
    assert_eq!(initial["connection"]["can_disconnect"], false);
    assert!(initial["connection"]["indicator"].is_null());
    assert_eq!(initial["profiles"][0]["has_profile_url"], true);
    assert_eq!(
        wire.command(json!({"command":"profile_url","profile":profile}))
            .await,
        json!({"url":"socks5://127.0.0.1:3000"})
    );
    assert!(!initial.to_string().contains("socks5://127.0.0.1:3000"));

    assert_eq!(
        initial["connection"]["intent"]["modes"],
        json!({"proxy":false,"tun":false})
    );
    let response = wire
        .request(json!({"command":"connect","profile":profile}))
        .await;
    assert_eq!(response["ok"], false);
    assert!(
        response["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Proxy or TUN")
    );

    wire.command(json!({"command":"select","profile":profile}))
        .await;
    wire.command(json!({"command":"set_modes","proxy":true}))
        .await;
    wire.command(json!({"command":"set_modes","tun":true}))
        .await;
    let connection = wire.command(json!({"command":"snapshot"})).await["connection"].clone();
    assert_eq!(connection["phase"], "disconnected");
    assert_eq!(connection["can_connect"], true);
    assert_eq!(connection["can_disconnect"], false);
    assert_eq!(connection["intent"]["selected"], profile);
    assert_eq!(
        connection["intent"]["modes"],
        json!({"proxy":true,"tun":true})
    );
    assert!(connection["active"].is_null());
    assert!(TcpStream::connect(address).await.is_err());

    let path = temp.path().join("archive.json");
    let save = wire.command(json!({"command":"export","path":path})).await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(save).await["phase"], "completed");
    wire.command(json!({"command":"quit"})).await;
    wire.child.wait().await.unwrap();

    let mut wire = Wire::open_at(temp.path(), temp.path().as_os_str(), address).await;
    let restored = wire.command(json!({"command":"snapshot"})).await["connection"].clone();
    assert_eq!(restored["intent"], connection["intent"]);
    wire.command(json!({"command":"set_modes","proxy":false,"tun":false}))
        .await;
    let load = wire
        .command(json!({"command":"preview_import","path":path}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let preview = wire.operation(load).await;
    assert_eq!(preview["data"]["intent"], connection["intent"]);
    wire.command(json!({"command":"import","token":preview["data"]["token"]}))
        .await;
    let restored = wire.command(json!({"command":"snapshot"})).await["connection"].clone();
    assert_eq!(restored["phase"], "disconnected");
    assert_eq!(restored["intent"], connection["intent"]);
    assert!(TcpStream::connect(address).await.is_err());
}

#[cfg(windows)]
struct MillisecondTimer;

#[cfg(windows)]
impl Drop for MillisecondTimer {
    fn drop(&mut self) {
        unsafe { windows::Win32::Media::timeEndPeriod(1) };
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn speedtest_confirms_on_slow_and_fast_links_and_keeps_results_on_cancel() {
    #[cfg(windows)]
    let _timer = {
        assert_eq!(unsafe { windows::Win32::Media::timeBeginPeriod(1) }, 0);
        MillisecondTimer
    };
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = format!("socks5://{}#slow-start", stalled.local_addr().unwrap());
    let (release, released) = tokio::sync::watch::channel(false);
    let target = fixture.address;
    tokio::spawn(async move {
        while let Ok((socket, _)) = stalled.accept().await {
            let mut released = released.clone();
            tokio::spawn(async move {
                if released.wait_for(|ready| *ready).await.is_ok() {
                    let _ = forward(socket, target).await;
                }
            });
        }
    });

    let mut wire = Wire::open(temp.path(), &cores).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Local"}))
        .await["group"]
        .clone();
    wire.command(
        json!({"command":"paste","group":group,"text":format!("{}\n{second}", fixture.profile)}),
    )
    .await;
    let initial = wire.command(json!({"command":"snapshot"})).await;
    let ids: Vec<_> = initial["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(ids.len(), 2);
    let mut settings = initial["settings"].clone();
    settings["speed_endpoint"] = json!(fixture.url("/download"));
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    fixture.download_rate.store(125_000, Ordering::Relaxed);

    let scan = json!({"command":"speedtest","profiles":ids,"with_deadlines":false});
    let old = wire.command(scan.clone()).await["operation"]
        .as_u64()
        .unwrap();
    let first = tokio::time::timeout(
        Duration::from_secs(5),
        wire.wait(|event| event["operation"] == old && event["result"]["outcome"] == "confirmed"),
    )
    .await
    .expect("a pending probe delayed the first confirmation");
    assert_eq!(first["result"]["profile"], ids[0]);
    let live = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(live["scan"], old);
    assert_eq!(live["ranks"], json!([]));
    assert_eq!(live["scan_ranks"][0]["place"], 1.0);
    wire.command(json!({"command":"cancel","operation":old}))
        .await;
    let cancelled = wire.operation(old).await;
    assert_eq!(cancelled["phase"], "cancelled");
    let saved = wire.command(json!({"command":"snapshot"})).await;
    assert!(saved["scan"].is_null());
    assert_eq!(saved["ranks"], live["scan_ranks"]);
    assert_eq!(
        saved["scan_outcomes"][ids[0].as_str().unwrap()]["outcome"],
        "confirmed"
    );
    assert_eq!(cancelled["data"]["coverage"]["stop"], "cancelled");
    assert_eq!(cancelled["data"]["coverage"]["confirmed"], 1);
    assert_eq!(saved["scan_coverage"], cancelled["data"]["coverage"]);
    release.send_replace(true);

    let interrupted = wire.command(scan.clone()).await["operation"]
        .as_u64()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.active_downloads.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    wire.command(json!({"command":"cancel","operation":interrupted}))
        .await;

    assert_eq!(wire.operation(interrupted).await["phase"], "cancelled");
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["ranks"],
        saved["ranks"]
    );

    for (mbps, tolerance) in [
        (1.0, 0.15),
        (10.0, 0.15),
        (30.0, 0.15),
        (100.0, 0.15),
        (300.0, 0.25),
    ] {
        let rate = (mbps * 125_000.0) as usize;
        let (lower, upper) = (mbps * (1.0 - tolerance), mbps * (1.0 + tolerance));
        fixture.download_rate.store(rate, Ordering::Relaxed);
        let run = wire.command(scan.clone()).await["operation"]
            .as_u64()
            .unwrap();
        let completed = wire.operation(run).await;
        assert_eq!(completed["phase"], "completed", "{completed}");
        assert_eq!(completed["data"]["coverage"]["attempted"], 2);
        assert_eq!(completed["data"]["coverage"]["confirmed"], 2);
        let committed = wire.command(json!({"command":"snapshot"})).await;
        let rank = committed["ranks"].as_array().unwrap();
        assert_eq!(rank.len(), 2);
        for row in rank {
            let mbps = row["mbps"].as_f64().unwrap();
            assert!(
                (lower..=upper).contains(&mbps),
                "{mbps} outside {lower}–{upper} Mbps"
            );
        }
    }

    let ranks = wire.command(json!({"command":"snapshot"})).await["ranks"].clone();
    for (with_deadlines, http_status) in [(false, 200), (true, 200), (true, 404)] {
        fixture
            .download_status
            .store(http_status, Ordering::Relaxed);
        let run = wire.command(json!({
            "command":"speedtest", "profiles":ids, "with_deadlines":with_deadlines, "probe_only":true,
        })).await["operation"].as_u64().unwrap();
        let completed = wire.operation(run).await;
        assert_eq!(completed["phase"], "completed", "{completed}");
        let confirmed = if http_status == 200 { 2 } else { 0 };
        assert_eq!(completed["data"]["coverage"]["confirmed"], confirmed);
        let metrics = &wire
            .pending
            .iter()
            .rev()
            .find(|frame| frame["event"] == "scan_metrics" && frame["operation"] == run)
            .unwrap()["metrics"];
        assert_eq!(metrics["probe_finished"], 2);
        assert_eq!(metrics["probe_peak"], 2);
        assert_eq!(metrics["probe_valid"], confirmed);
        assert_eq!(metrics["payload_bytes"], confirmed);
        assert_eq!(metrics["download_requests"], 0);
        let snapshot = wire.command(json!({"command":"snapshot"})).await;
        assert_eq!(snapshot["ranks"], ranks);
        for id in &ids {
            let outcome = &snapshot["scan_outcomes"][id.as_str().unwrap()];
            if http_status == 200 {
                assert_eq!(outcome["outcome"], "probed");
                assert!(outcome["headers_us"].is_u64());
            } else {
                assert_eq!(outcome["outcome"], "probe_failed");
                assert_eq!(outcome["failure"]["cause"], "invalid_response");
            }
        }
    }

    fixture.download_status.store(503, Ordering::Relaxed);
    let run = wire.command(scan.clone()).await["operation"]
        .as_u64()
        .unwrap();
    let failed = wire.operation(run).await;
    assert_eq!(failed["failure"]["scope"], "service");
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["ranks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    fixture.download_status.store(404, Ordering::Relaxed);
    let run = wire.command(scan).await["operation"].as_u64().unwrap();
    assert_eq!(
        wire.operation(run).await["data"]["coverage"]["confirmed"],
        0
    );
    assert_eq!(
        wire.command(json!({"command":"snapshot"})).await["ranks"],
        json!([])
    );

    fixture.download_status.store(200, Ordering::Relaxed);
    fixture.download_rate.store(30 * 125_000, Ordering::Relaxed);
    let mut additional = Vec::new();
    for index in 0..5 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        additional.push(format!(
            "socks5://{}#profile-{index}",
            listener.local_addr().unwrap()
        ));
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(forward(socket, target));
            }
        });
    }
    wire.command(json!({"command":"paste","group":group,"text":additional.join("\n")}))
        .await;
    settings["deadline_multipliers"] = json!({"headers":10.0, "body":10.0});
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let state = wire.command(json!({"command":"snapshot"})).await;
    let profiles: Vec<_> = state["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    let fast = wire
        .command(json!({"command":"speedtest","profiles":profiles,"with_deadlines":true}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(
        wire.operation(fast).await["data"]["coverage"],
        json!({"attempted":7,"confirmed":7,"stop":"exhausted","total":7})
    );
    let metrics = wire
        .pending
        .iter()
        .rev()
        .find(|event| event["event"] == "scan_metrics" && event["operation"] == fast)
        .unwrap();
    assert_eq!(metrics["metrics"]["confirmed"], 7);
    assert_eq!(metrics["metrics"]["attempted"], 7);
    assert!(metrics["metrics"]["download_requests"].as_u64().unwrap() >= 7);
    assert!(metrics["metrics"]["payload_bytes"].as_u64().unwrap() > 0);
    assert_eq!(fixture.peak_downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn subscription_refresh_retains_only_the_active_profile() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let both = format!("{}\nsocks5://127.0.0.1:1#inactive", fixture.profile);
    fixture.set_list_body(both.clone());
    let mut wire = Wire::open(temp.path(), &cores).await;
    let added = wire
        .command(json!({"command":"add_subscription","url":fixture.url("/list")}))
        .await;
    let added = wire.operation(added["operation"].as_u64().unwrap()).await;
    assert_eq!(added["phase"], "completed", "{added}");
    let source = &added["data"]["source"];
    let initial = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(initial["profiles"].as_array().unwrap().len(), 2);
    let selected = &initial["profiles"][1]["id"];
    wire.command(json!({"command":"select","profile":selected}))
        .await;
    fixture.set_list_body(fixture.profile.clone());
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await;
    assert_eq!(
        wire.operation(refresh["operation"].as_u64().unwrap()).await["phase"],
        "completed"
    );
    let disconnected = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(disconnected["profiles"].as_array().unwrap().len(), 1);
    assert!(disconnected["connection"]["intent"]["selected"].is_null());

    fixture.set_list_body(both);
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await;
    assert_eq!(
        wire.operation(refresh["operation"].as_u64().unwrap()).await["phase"],
        "completed"
    );
    let ready = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(ready["profiles"].as_array().unwrap().len(), 2);
    let profile = &ready["profiles"][0]["id"];
    let mut settings = ready["settings"].clone();
    settings["probes"] = json!([{"url":fixture.url("/probe"),"expect":{"type":"ip"}}]);
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    let connect = wire
        .command(json!({"command":"connect","profile":profile,"mode":"proxy"}))
        .await;
    assert_eq!(
        wire.operation(connect["operation"].as_u64().unwrap()).await["phase"],
        "completed"
    );
    fixture.set_list_body("[]".into());
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await;
    assert_eq!(
        wire.operation(refresh["operation"].as_u64().unwrap()).await["phase"],
        "completed"
    );
    let missing = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(missing["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(missing["profiles"][0]["id"], *profile);
    assert_eq!(missing["profiles"][0]["missing"], true);
    assert_eq!(missing["connection"]["active"]["profile"], *profile);

    wire.command(json!({"command":"disconnect"})).await;
    let stopped = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(stopped["profiles"], json!([]));
    assert!(stopped["connection"]["intent"]["selected"].is_null());
    assert_eq!(stopped["groups"][0]["profile_count"], 0);
    wire.command(json!({"command":"quit"})).await;
    assert!(wire.child.wait().await.unwrap().success());
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn frontend_protocol_with_real_core_and_local_https() {
    let cores = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path()).await;
    let mut wire = Wire::open(temp.path(), &cores).await;
    let group = wire
        .command(json!({"command":"create_group","name":"Manual"}))
        .await["group"]
        .clone();
    wire.command(json!({"command":"paste","group":group,"text":fixture.profile}))
        .await;
    let snapshot = wire.command(json!({"command":"snapshot"})).await;
    let profile = snapshot["profiles"][0]["id"].clone();
    let mut settings = snapshot["settings"].clone();
    settings["probes"] = json!([{"url":fixture.url("/probe"),"expect":{"type":"ip"}}]);
    settings["speed_endpoint"] = json!(fixture.url("/download"));
    wire.command(json!({"command":"apply_settings","settings":settings}))
        .await;
    wire.command(json!({"command":"connect","profile":profile,"mode":"proxy"}))
        .await;
    let connected = wire
        .wait(|event| {
            event["event"] == "connection"
                && event["connection"]["active"]["health"]["state"] == "connected"
        })
        .await;
    assert_eq!(
        connected["connection"]["active"]["health"]["result"]["ip"],
        "192.0.2.17"
    );
    let proxy: SocketAddr = connected["connection"]["active"]["proxy"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut public = TcpStream::connect(proxy).await.unwrap();
    public.write_all(&[5, 1, 0]).await.unwrap();
    let mut reply = [0; 2];
    public.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, [5, 0]);

    assert!(
        !wire
            .pending
            .iter()
            .any(|event| event["event"] == "core_logs")
    );
    wire.command(json!({"command":"subscribe_core_logs","enabled":true}))
        .await;
    let replay = wire
        .wait(|event| {
            event["event"] == "core_logs"
                && event["data"]["entries"].as_array().is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry["severity"] == "info" && entry["source"] == "active")
                })
        })
        .await;
    let entry = replay["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["source"] == "active")
        .unwrap();
    assert_eq!(entry["core"], "xray");
    assert_eq!(entry["profile"], profile);
    assert_eq!(
        entry["session"],
        connected["connection"]["active"]["session"]
    );

    let added = wire
        .command(json!({"command":"add_subscription","url":fixture.url("/list")}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let finished = wire.operation(added).await;
    assert_eq!(finished["phase"], "completed", "{finished}");
    let source = finished["data"]["source"].clone();
    let good = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(good["profiles"].as_array().unwrap().len(), 2);

    let scan = wire
        .command(json!({"command":"speedtest","profiles":[profile],"with_deadlines":false}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let finished = wire.operation(scan).await;
    assert_eq!(finished["phase"], "completed", "{finished}");
    assert_eq!(finished["data"]["coverage"]["confirmed"], 1);
    wire.wait(|event| {
        event["event"] == "core_logs"
            && event["data"]["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["source"] == "test"
                        && entry["operation"] == scan
                        && entry["session"].is_null()
                })
            })
    })
    .await;
    wire.command(json!({"command":"subscribe_core_logs","enabled":false}))
        .await;
    let after = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(after["ranks"][0]["place"], 1.0);
    assert_eq!(
        after["connection"]["active"]["session"],
        connected["connection"]["active"]["session"]
    );

    fixture.delay_list.store(true, Ordering::Relaxed);
    let fetch = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    fixture.wait_for_lists(2).await;
    wire.command(json!({"command":"cancel","operation":fetch}))
        .await;
    assert_eq!(wire.operation(fetch).await["phase"], "cancelled");

    wire.command(json!({"command":"refresh","source":source}))
        .await;
    fixture.wait_for_lists(3).await;
    wire.child.kill().await.unwrap();

    let mut wire = Wire::open(temp.path(), &cores).await;
    let resumed = wire.command(json!({"command":"snapshot"})).await;
    assert!(
        resumed["connection"]["intent"]["requested"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(resumed["profiles"].as_array().unwrap().len(), 2);
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;
    assert!(fixture.probes.load(Ordering::Relaxed) >= 2);

    fixture.delay_list.store(false, Ordering::Relaxed);
    let managed = resumed["profiles"][1]["id"].clone();
    let switched = wire
        .command(json!({"command":"connect","profile":managed,"mode":"proxy"}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(switched).await["phase"], "completed");
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["profile"] == managed
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;
    fixture.set_list_body("[]".into());
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(refresh).await["phase"], "completed");
    let missing = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(missing["profiles"][1]["missing"], true);
    assert_eq!(missing["connection"]["active"]["profile"], managed);
    assert_eq!(
        missing["connection"]["active"]["health"]["state"],
        "connected"
    );

    fixture.probe_status.store(503, Ordering::Relaxed);
    let check = wire.command(json!({"command":"verify"})).await["operation"]
        .as_u64()
        .unwrap();
    let check = wire.operation(check).await;
    assert_eq!(check["failure"]["scope"], "service");
    let shared = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(shared["connection"]["active"]["profile"], managed);
    assert_eq!(
        shared["connection"]["indicator"],
        json!({"profile":managed,"state":"unavailable"})
    );
    assert_eq!(shared["connection"]["can_disconnect"], true);

    fixture.probe_status.store(403, Ordering::Relaxed);
    let check = wire.command(json!({"command":"verify"})).await["operation"]
        .as_u64()
        .unwrap();
    let check = wire.operation(check).await;
    assert_eq!(check["failure"]["scope"], "profile");
    let note = wire.wait(|event| event["event"] == "notification").await;
    assert_eq!(note["profile"], managed);
    assert_eq!(note["replacement"]["id"], profile);
    fixture.probe_status.store(200, Ordering::Relaxed);
    let missing_session = missing["connection"]["active"]["session"].as_u64().unwrap();
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["profile"] == profile
            && event["connection"]["active"]["session"]
                .as_u64()
                .is_some_and(|session| session > missing_session)
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;

    let replaced = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(replaced["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(replaced["groups"][1]["profile_count"], 0);

    fixture.set_list_body(fixture.profile.clone());
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    assert_eq!(wire.operation(refresh).await["phase"], "completed");
    let restored = wire.command(json!({"command":"snapshot"})).await;
    let returned = restored["profiles"][1]["id"].clone();
    assert_ne!(returned, managed);
    assert_eq!(restored["profiles"][1]["missing"], false);
    let switched = wire
        .command(json!({"command":"connect","profile":returned}))
        .await["operation"]
        .as_u64()
        .unwrap();
    let finished = wire.operation(switched).await;
    assert_eq!(finished["phase"], "completed");
    wire.wait(|event| {
        event["event"] == "connection"
            && event["connection"]["active"]["session"] == finished["data"]["session"]
            && event["connection"]["active"]["health"]["state"] == "connected"
    })
    .await;
    fixture.delay_list.store(true, Ordering::Relaxed);
    let next_list = fixture.lists.load(Ordering::Relaxed) + 1;
    let refresh = wire
        .command(json!({"command":"refresh","source":source}))
        .await["operation"]
        .as_u64()
        .unwrap();
    fixture.wait_for_lists(next_list).await;

    wire.command(json!({"command":"remove_source","source":source}))
        .await;
    assert_eq!(wire.operation(refresh).await["phase"], "cancelled");
    let removed = wire.command(json!({"command":"snapshot"})).await;
    assert_eq!(removed["sources"], json!([]));
    assert_eq!(removed["groups"].as_array().unwrap().len(), 1);
    assert_eq!(removed["groups"][0]["id"], group);
    assert_eq!(removed["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(removed["profiles"][0]["id"], profile);
    assert_eq!(removed["connection"]["phase"], "disconnected");
    assert_eq!(removed["connection"]["intent"]["requested"], false);
    assert!(removed["connection"]["intent"]["selected"].is_null());
    assert!(removed["connection"]["active"].is_null());
    assert_eq!(removed["ranks"][0]["profile"], profile);

    wire.command(json!({"command":"quit"})).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(3), wire.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

struct Wire {
    deadline: Duration,
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    pending: VecDeque<Value>,
    id: u64,
}

impl Wire {
    async fn open(temp: &Path, cores: &std::ffi::OsStr) -> Self {
        Self::open_at(temp, cores, "127.0.0.1:0".parse().unwrap()).await
    }

    async fn open_at(temp: &Path, cores: &std::ffi::OsStr, proxy: SocketAddr) -> Self {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_minip-backend"))
            .arg("--state-dir")
            .arg(temp.join("state"))
            .arg("--core-dir")
            .arg(cores)
            .args(["--proxy", &proxy.to_string()])
            .env("XDG_CONFIG_HOME", temp.join("config"))
            .env("HOME", temp)
            .env("SSL_CERT_FILE", temp.join("cert.pem"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut wire = Self {
            deadline: Duration::from_secs(15),
            child,
            input,
            output,
            pending: VecDeque::new(),
            id: 0,
        };
        let hello = wire.wait(|event| event["event"] == "hello").await;
        assert!(hello["proxy"].is_null());
        assert_eq!(
            hello["max_request_bytes"],
            minip_backend::control::MAX_REQUEST_BYTES
        );
        let catalog = &hello["catalog"];
        let cores = minip_backend::adapter::Core::ALL;
        assert_eq!(catalog["cores"].as_array().unwrap().len(), cores.len());
        for (index, core) in cores.iter().enumerate() {
            assert_eq!(catalog["cores"][index]["value"], json!(core));
            assert!(catalog["cores"][index]["name"].is_string());
        }
        assert_eq!(catalog["routes"][0]["text"], "default direct");
        assert_eq!(catalog["routes"][1]["text"], "default proxy");
        assert!(
            catalog["routing_help"]
                .as_str()
                .unwrap()
                .ends_with("\nCurrent configuration:\n")
        );
        wire
    }

    async fn command(&mut self, value: Value) -> Value {
        let response = self.request(value).await;
        assert_eq!(response["ok"], true, "{response}");
        response["data"].clone()
    }

    async fn request(&mut self, mut value: Value) -> Value {
        self.id += 1;
        let id = self.id;
        value["id"] = json!(id);
        self.input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        self.wait(|event| event["reply"] == id).await
    }

    async fn operation(&mut self, id: u64) -> Value {
        self.wait(|event| {
            event["operation"] == id
                && matches!(
                    event["phase"].as_str(),
                    Some("completed" | "failed" | "cancelled")
                )
        })
        .await
    }

    async fn wait(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        if let Some(position) = self.pending.iter().position(&predicate) {
            return self.pending.remove(position).unwrap();
        }
        tokio::time::timeout(self.deadline, async {
            loop {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("backend output closed");
                let event: Value = serde_json::from_str(&line).unwrap();
                if predicate(&event) {
                    return event;
                }
                self.pending.push_back(event);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("backend event timed out, pending: {:?}", self.pending))
    }
}

struct Fixture {
    address: SocketAddr,
    profile: String,
    probes: Arc<AtomicUsize>,
    lists: Arc<AtomicUsize>,
    delay_list: Arc<AtomicBool>,
    list_body: Arc<Mutex<String>>,
    probe_status: Arc<AtomicUsize>,
    download_rate: Arc<AtomicUsize>,
    download_status: Arc<AtomicUsize>,
    active_downloads: Arc<AtomicUsize>,
    peak_downloads: Arc<AtomicUsize>,
}

impl Fixture {
    async fn new(temp: &Path) -> Self {
        let accept = certificate(temp);
        let https = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = https.local_addr().unwrap();
        let profile = format!("socks5://{}#test", socks.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((socket, _)) = socks.accept().await {
                tokio::spawn(forward(socket, address));
            }
        });
        let fixture = Self {
            address,
            profile: profile.clone(),
            probes: Arc::default(),
            lists: Arc::default(),
            delay_list: Arc::default(),
            list_body: Arc::new(Mutex::new(profile)),
            probe_status: Arc::new(AtomicUsize::new(200)),
            download_rate: Arc::default(),
            download_status: Arc::new(AtomicUsize::new(200)),
            active_downloads: Arc::default(),
            peak_downloads: Arc::default(),
        };
        let (probes, lists, delay_list) = (
            fixture.probes.clone(),
            fixture.lists.clone(),
            fixture.delay_list.clone(),
        );
        let list_body = fixture.list_body.clone();
        let probe_status = fixture.probe_status.clone();
        let download_rate = fixture.download_rate.clone();
        let download_status = fixture.download_status.clone();
        let peak_downloads = fixture.peak_downloads.clone();
        let in_flight = fixture.active_downloads.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = https.accept().await {
                socket.set_nodelay(true).unwrap();
                let (accept, probes, lists, delay_list) = (
                    accept.clone(),
                    probes.clone(),
                    lists.clone(),
                    delay_list.clone(),
                );
                let list_body = list_body.clone();
                let probe_status = probe_status.clone();
                let download_rate = download_rate.clone();
                let download_status = download_status.clone();
                let peak_downloads = peak_downloads.clone();
                let in_flight = in_flight.clone();
                tokio::spawn(async move {
                    let Ok(mut socket) = accept.accept(socket).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let Ok(byte) = socket.read_u8().await else {
                            return;
                        };
                        request.push(byte);
                    }
                    let request = String::from_utf8(request).unwrap();
                    let mut parts = request.split_whitespace();
                    assert_eq!(parts.next(), Some("GET"));
                    let target = parts.next().unwrap();
                    let mut status = 200;
                    let bytes = if target == "/probe" {
                        status = probe_status.load(Ordering::Relaxed);
                        probes.fetch_add(1, Ordering::Relaxed);
                        b"192.0.2.17".to_vec()
                    } else if target == "/list" {
                        assert!(request.contains("x-hwid:"));
                        lists.fetch_add(1, Ordering::Relaxed);
                        if delay_list.load(Ordering::Relaxed) {
                            let mut eof = [0];
                            let _ = socket.read(&mut eof).await;
                            return;
                        }
                        list_body.lock().unwrap().as_bytes().to_vec()
                    } else {
                        let count = target
                            .strip_prefix("/download?bytes=")
                            .unwrap()
                            .parse::<usize>()
                            .unwrap();
                        assert!(count <= 8_000_000);
                        // Give every candidate the same simulated network latency. On bare
                        // loopback a single scheduler tick can exceed twice the best GET.
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        status = download_status.load(Ordering::Relaxed);
                        vec![b'x'; count]
                    };
                    let _ = socket.write_all(format!("HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).as_bytes()).await;
                    let rate = download_rate.load(Ordering::Relaxed);
                    if rate > 0
                        && target.starts_with("/download")
                        && bytes.len() > 1024
                        && status == 200
                    {
                        let active = in_flight.fetch_add(1, Ordering::Relaxed) + 1;
                        peak_downloads.fetch_max(active, Ordering::Relaxed);
                        let start = tokio::time::Instant::now();
                        let mut sent = 0;
                        for chunk in bytes.chunks(32_000) {
                            sent += chunk.len();
                            let wait = Duration::from_secs_f64(sent as f64 / rate as f64);
                            let deadline = start + wait;
                            if deadline > tokio::time::Instant::now() {
                                tokio::select! {
                                    _ = socket.read_u8() => break,
                                    _ = tokio::time::sleep_until(deadline) => {}
                                }
                            }
                            if socket.write_all(chunk).await.is_err() {
                                break;
                            }
                        }
                        in_flight.fetch_sub(1, Ordering::Relaxed);
                    } else {
                        let _ = socket.write_all(&bytes).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        fixture
    }

    fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.address)
    }

    fn set_list_body(&self, body: String) {
        *self.list_body.lock().unwrap() = body;
    }

    async fn wait_for_lists(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.lists.load(Ordering::Relaxed) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

async fn forward(mut socket: TcpStream, target: SocketAddr) -> std::io::Result<()> {
    socket.set_nodelay(true)?;
    assert_eq!(socket.read_u8().await?, 5);
    let methods = socket.read_u8().await?;
    socket
        .read_exact(&mut vec![0; usize::from(methods)])
        .await?;
    socket.write_all(&[5, 0]).await?;
    let mut connect = [0; 10];
    socket.read_exact(&mut connect).await?;
    assert_eq!(connect[..8], [5, 1, 0, 1, 127, 0, 0, 1]);
    assert_eq!(u16::from_be_bytes([connect[8], connect[9]]), target.port());
    let mut server = TcpStream::connect(target).await?;
    server.set_nodelay(true)?;
    socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
    tokio::io::copy_bidirectional_with_sizes(&mut socket, &mut server, 65536, 65536).await?;
    Ok(())
}

fn certificate(temp: &Path) -> TlsAcceptor {
    let openssl = |args: &[&str]| {
        let output = Command::new("openssl")
            .current_dir(temp)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    openssl(&[
        "req",
        "-new",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=Minip test CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-days",
        "1",
        "-keyout",
        "ca.key",
        "-out",
        "cert.pem",
    ]);
    openssl(&[
        "req",
        "-new",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=Minip test endpoint",
        "-keyout",
        "key.pem",
        "-out",
        "request.csr",
    ]);
    std::fs::write(temp.join("extensions"),"subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n").unwrap();
    openssl(&[
        "x509",
        "-req",
        "-in",
        "request.csr",
        "-CA",
        "cert.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "extensions",
        "-outform",
        "DER",
        "-out",
        "server.der",
    ]);
    openssl(&[
        "pkcs8", "-topk8", "-nocrypt", "-in", "key.pem", "-outform", "DER", "-out", "key.der",
    ]);
    let read = |file: &str| std::fs::read(PathBuf::from(temp).join(file)).unwrap();
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(read("server.der"))],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(read("key.der"))),
        )
        .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn closing_the_supervisor_lease_reaps_only_its_core() {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};

    async fn start() -> (tokio::process::Child, Pid) {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_minip-backend"))
            .args([
                "--supervise-core",
                "/bin/sh",
                "-c",
                "echo $$; exec /bin/sleep 15",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(
            Duration::from_secs(5),
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        let pid = Pid::from_raw(line.trim().parse().unwrap());
        let supervisor = Pid::from_raw(child.id().unwrap().try_into().unwrap());
        assert_eq!(nix::unistd::getsid(Some(pid)).unwrap(), supervisor);
        assert_eq!(nix::unistd::getpgid(Some(pid)).unwrap(), supervisor);
        (child, pid)
    }
    async fn stop((mut child, pid): (tokio::process::Child, Pid)) {
        drop(child.stdin.take());
        let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        assert_eq!(kill(pid, None), Err(Errno::ESRCH));
    }
    let first = start().await;
    let second = start().await;
    stop(first).await;
    assert_eq!(kill(second.1, None), Ok(()));
    stop(second).await;
}
