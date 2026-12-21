use minip_backend::{
    adapter::Core,
    core_log::{Severity, Source, Stream},
    profile::parse_link,
    routing::Policy,
    runtime::Runner,
};
#[cfg(unix)]
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::net::SocketAddr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn real_cores_route_traffic_and_report_process_exit() {
    let dir = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let context = || minip_backend::core_log::Context {
        source: minip_backend::core_log::Source::Active,
        session: Some(1),
        operation: Some(1),
        profile: Some("test-profile".into()),
    };
    let runner = Runner::new(std::fs::canonicalize(dir).unwrap());
    let direct = hello_server(false).await;
    let proxy = hello_server(true).await;
    let profile = parse_link(&format!("socks5://{proxy}")).unwrap();
    // The test HTTP proxy authenticates the path with its body and does not resolve or contact any requested host.
    for core in Core::ALL {
        let config = Policy::parse(concat!(
            "default direct\n[proxy]\nkeyword:youtube.com\n",
            "domain:exact.invalid\nsuffix:tree.invalid\nsuffix:.children.invalid\n",
            "regex:^r[0-9]{1,3}\\.invalid$\n",
        ))
        .unwrap();
        let session = runner
            .start(&profile, core, &config, None, context())
            .await
            .unwrap();
        let user = minip_backend::http::client(Some(session.traffic), None).unwrap();
        assert_eq!(get(&user, &format!("http://{direct}/")).await, "direct");
        assert_eq!(get(&user, "http://notyoutube.com:8080/").await, "proxy");
        for name in [
            "exact.invalid",
            "tree.invalid",
            "a.tree.invalid",
            "a.children.invalid",
            "r42.invalid",
        ] {
            assert_eq!(get(&user, &format!("http://{name}:8080/")).await, "proxy");
        }
        let gateway = minip_backend::http::client(Some(session.gateway), None).unwrap();
        assert_eq!(get(&gateway, &format!("http://{direct}/")).await, "proxy");

        let other = runner
            .start(&profile, core, &config, None, context())
            .await
            .unwrap();
        #[cfg(unix)]
        kill(
            Pid::from_raw(session.pid.unwrap().try_into().unwrap()),
            Signal::SIGKILL,
        )
        .unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("taskkill.exe")
                .args(["/F", "/PID", &session.pid.unwrap().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let failure = session.ended().await;
        assert_eq!(failure.cause, minip_backend::failure::Cause::ProcessExited);
        let other_gateway = minip_backend::http::client(Some(other.gateway), None).unwrap();
        assert_eq!(
            get(&other_gateway, &format!("http://{direct}/")).await,
            "proxy"
        );
    }
    let logs = runner.logs();
    let mut cursor = 0;
    let mut entries = Vec::new();
    loop {
        let batch = logs.batch(cursor);
        if batch.entries.is_empty() {
            break;
        }
        cursor = batch.cursor;
        entries.extend(batch.entries);
    }
    for (core, stream) in [
        (Core::Xray, Stream::Stdout),
        (Core::SingBox, Stream::Stderr),
        (Core::Mihomo, Stream::Stdout),
    ] {
        let matched: Vec<_> = entries
            .iter()
            .filter(|entry| {
                entry.core == core && entry.stream == stream && entry.source == Source::Active
            })
            .collect();
        assert!(
            matched
                .iter()
                .any(|entry| entry.severity == Severity::Info && entry.session == Some(1))
        );
        assert!(
            matched
                .iter()
                .map(|entry| entry.instance)
                .collect::<std::collections::HashSet<_>>()
                .len()
                >= 2
        );
    }
}

#[tokio::test]
#[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
async fn real_cores_apply_destination_ip_rules_in_order() {
    let dir = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
    let runner = Runner::new(std::fs::canonicalize(dir).unwrap());
    let direct = hello_server(false).await;
    let proxy = hello_server(true).await;
    let profile = parse_link(&format!("socks5://{proxy}")).unwrap();
    let policy = Policy::parse(
        "default direct\n[direct]\nip:127.0.0.1\n[proxy]\nip:127.0.0.0/8\nip:2001:db8::/32\nkeyword:route.example",
    )
    .unwrap();
    for core in Core::ALL {
        let session = runner
            .start(
                &profile,
                core,
                &policy,
                Some(minip_backend::platform::LOOPBACK_INTERFACE),
                minip_backend::core_log::Context {
                    source: Source::Active,
                    session: None,
                    operation: None,
                    profile: None,
                },
            )
            .await
            .unwrap();
        let user = minip_backend::http::client(Some(session.traffic), None).unwrap();
        assert_eq!(
            get(&user, &format!("http://{direct}/")).await,
            "direct",
            "{core:?}"
        );
        assert_eq!(
            get(&user, "http://127.0.0.2:8080/").await,
            "proxy",
            "{core:?}"
        );
        assert_eq!(
            get(&user, "http://[2001:db8::1234]:8080/").await,
            "proxy",
            "{core:?}"
        );
        let sniffed = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            user.get("http://127.0.0.2:8080/")
                .header("Host", "unmatched.example")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        })
        .await
        .unwrap();
        assert_eq!(sniffed, "proxy", "{core:?}");
        let gateway = minip_backend::http::client(Some(session.gateway), None).unwrap();
        assert_eq!(
            get(&gateway, &format!("http://{direct}/")).await,
            "proxy",
            "{core:?}"
        );
    }
}

async fn get(client: &reqwest::Client, url: &str) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        client.get(url).send().await.unwrap().text().await.unwrap()
    })
    .await
    .unwrap()
}

async fn hello_server(proxy: bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                if proxy {
                    let version = socket.read_u8().await?;
                    assert_eq!(version, 5);
                    let count = socket.read_u8().await? as usize;
                    socket.read_exact(&mut vec![0; count]).await?;
                    socket.write_all(&[5, 0]).await?;
                    let mut request = [0; 4];
                    socket.read_exact(&mut request).await?;
                    assert_eq!(request[..3], [5, 1, 0]);
                    let bytes = match request[3] {
                        1 => 4,
                        3 => socket.read_u8().await? as usize,
                        4 => 16,
                        _ => 0,
                    };
                    socket.read_exact(&mut vec![0; bytes + 2]).await?;
                    socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
                }
                let mut input = Vec::new();
                while !input.ends_with(b"\r\n\r\n") {
                    input.push(socket.read_u8().await?);
                }
                assert!(input.starts_with(b"GET "));
                let body = if proxy { "proxy" } else { "direct" };
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await
            });
        }
    });
    address
}

#[cfg(unix)]
#[tokio::test]
async fn noisy_failed_startup_drains_both_pipes_without_a_log_subscriber() {
    use minip_backend::{
        core_log::{Context, Severity, Source, Stream},
        failure::Cause,
    };
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("xray");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
printf '%s\n' '[Info] opening listeners'
printf '%s\n' '[Error] configured value is fixture-secret' >&2
i=0
while [ "$i" -lt 6000 ]; do
  printf '%s\n' '[Warning] synthetic burst line with enough content to fill the pipe' >&2
  i=$((i + 1))
done
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runner = Runner::new(dir.path().into());
    let profile = parse_link("socks5://fixture:fixture-secret@127.0.0.1:12345").unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        runner.start(
            &profile,
            Core::Xray,
            &Policy::parse("default proxy").unwrap(),
            None,
            Context {
                source: Source::Active,
                session: Some(14),
                operation: Some(14),
                profile: None,
            },
        ),
    )
    .await
    .expect("child must drain both pipes before exiting");
    assert!(matches!(result,Err(error) if error.cause == Cause::StartFailed));

    let logs = runner.logs();
    let mut cursor = 0;
    let mut stdout = false;
    let mut stderr = false;
    let dropped = loop {
        let batch = logs.batch(cursor);
        if batch.entries.is_empty() {
            break batch.dropped_total;
        }
        for entry in batch.entries {
            assert_eq!(entry.session, Some(14));
            assert!(!entry.message.contains("fixture-secret"));
            stdout |= entry.stream == Stream::Stdout && entry.severity == Severity::Info;
            stderr |= entry.stream == Stream::Stderr && entry.severity == Severity::Warn;
        }
        cursor = batch.cursor;
    };
    assert!(stdout && stderr);
    assert!(dropped > 0);
}
