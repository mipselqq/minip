use super::*;
use tokio::net::TcpListener;

#[tokio::test]
#[cfg_attr(
    not(test_tun_namespace),
    ignore = "requires isolated network namespace and installed cores"
)]
async fn namespace_capture_routes_and_cleans_up() {
    assert_eq!(
        std::env::var("MINIP_TEST_TUN_NETWORK").as_deref(),
        Ok("isolated")
    );
    assert!(Uid::effective().is_root());
    let links = std::process::Command::new(IP)
        .args(["-j", "link", "show"])
        .output()
        .unwrap();
    let links: Vec<Value> = serde_json::from_slice(&links.stdout).unwrap();
    assert_eq!(links.len(), 1, "run in a fresh network namespace");
    let binary = Path::new(&std::env::var_os("MINIP_TEST_CORE_DIR").unwrap()).join("sing-box");
    let command = |arguments: &[&str]| {
        assert!(
            std::process::Command::new(IP)
                .args(arguments)
                .status()
                .unwrap()
                .success()
        );
    };
    command(&["link", "set", "lo", "up"]);
    let default_route = |action: &str, dev: &str, metric: &str| {
        command(&[
            "route",
            action,
            "default",
            "via",
            "192.0.2.1",
            "dev",
            dev,
            "metric",
            metric,
        ]);
    };
    let uplink = |dev: &str, address: &str, metric: &str| {
        command(&["link", "add", dev, "type", "dummy"]);
        command(&["link", "set", dev, "up"]);
        command(&["addr", "add", address, "dev", dev]);
        default_route("add", dev, metric);
    };
    uplink("enp99s0", "192.0.2.2/24", "100");
    let wired = crate::platform::snapshot().await;
    assert_eq!(wired.interface.as_deref(), Some("enp99s0"));

    let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socks.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut socket, _) = socks.accept().await.unwrap();
            let version = socket.read_u8().await.unwrap();
            assert_eq!(version, 5);
            let size = socket.read_u8().await.unwrap();
            let mut methods = vec![0; usize::from(size)];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();
            let mut connect = [0; 10];
            socket.read_exact(&mut connect).await.unwrap();
            assert_eq!(&connect[..8], &[5, 1, 0, 1, 203, 0, 113, 42]);
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            assert!(request.starts_with(b"GET "));
            let reply =
                b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nvia-tun\n";
            socket.write_all(reply).await.unwrap();
        }
    });
    let (ready, started) = tokio::sync::oneshot::channel();
    let capture = tokio::spawn(async move {
        capture_for_user(
            Setup {
                port,
                interface: wired.interface.unwrap(),
            },
            0,
            &binary,
            false,
            "",
            CaptureOutput {
                logs: LogHub::default(),
                ready,
            },
        )
        .await
        .unwrap();
    });
    timeout(Duration::from_secs(8), started)
        .await
        .unwrap()
        .unwrap();
    let ipv6_rules = std::process::Command::new(IP)
        .args(["-6", "rule", "show"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ipv6_rules.stdout).contains(TABLE),
        capture_ipv6_available().unwrap()
    );
    uplink("wlp99s0", "192.0.2.3/24", "600");
    let both = crate::platform::snapshot().await;
    assert_eq!(both.interface.as_deref(), Some("enp99s0"));
    assert_eq!(both.key, wired.key);
    default_route("add", "enp99s0", "20100");
    default_route("del", "enp99s0", "100");
    let wireless = crate::platform::snapshot().await;
    assert_eq!(wireless.interface.as_deref(), Some("wlp99s0"));
    assert_ne!(wireless.key, wired.key);
    default_route("add", "enp99s0", "100");
    default_route("del", "enp99s0", "20100");
    assert_eq!(crate::platform::snapshot().await, both);
    let route = std::process::Command::new(IP)
        .args(["-j", "route", "get", "203.0.113.42", "oif", "enp99s0"])
        .output()
        .unwrap();
    assert!(route.status.success());
    let reply: Value = serde_json::from_slice(&route.stdout).unwrap();
    assert_eq!(reply[0]["dev"], "enp99s0");
    assert_eq!(reply[0]["prefsrc"], "192.0.2.2");
    let client = crate::http::client(None, None).unwrap();
    let response = tokio::time::timeout(
        Duration::from_secs(4),
        client.get("http://203.0.113.42:8080/").send(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.text().await.unwrap(), "via-tun\n");
    check_container_egress(command).await;
    server.await.unwrap();
    capture.abort();
    let _ = capture.await;
    command(&["link", "set", "enp99s0", "down"]);
    assert_eq!(crate::platform::snapshot().await, wireless);
    let tables = std::process::Command::new("nft")
        .args(["list", "tables"])
        .output()
        .unwrap();
    assert!(tables.status.success());
    let tables = String::from_utf8(tables.stdout).unwrap();
    assert!(tables.contains("table ip fixture"));
    assert!(!tables.contains("minip_tun_"));
    for version in ["-4", "-6"] {
        let output = std::process::Command::new(IP)
            .args([version, "rule", "show"])
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&output.stdout).contains(TABLE));
    }
}

async fn check_container_egress(command: impl Fn(&[&str])) {
    // A Docker-style bridge can appear after the TUN is already running.
    // Forward a real request from another network namespace through the relay.
    std::fs::write("/proc/sys/net/ipv4/ip_forward", "1").unwrap();
    let bridge = "br-0123456789ab";
    // In unshare -Urn UID 0 also matches forwarded packets. Force traffic
    // missed by the bridge rule onto the uplink before the UID lookup.
    command(&["rule", "add", "priority", "10806", "lookup", "main"]);
    command(&["link", "add", bridge, "type", "bridge"]);
    command(&["addr", "add", "172.19.0.1/16", "dev", bridge]);
    command(&["link", "set", bridge, "up"]);
    nft("add table ip fixture
             add chain ip fixture nat { type nat hook postrouting priority srcnat; }
             add rule ip fixture nat ip saddr 172.19.0.0/16 masquerade")
    .unwrap();
    let mut container = Command::new("unshare")
        .args([
            "-n",
            "sh",
            "-ec",
            r#"
                echo ready
                read start
                ip link set eth0 up
                ip addr add 172.19.0.2/16 dev eth0
                ip route add default via 172.19.0.1
                exec curl -fsS --noproxy '*' --max-time 4 http://203.0.113.42:8080/
            "#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut ready = [0; 6];
    container
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .await
        .unwrap();
    assert_eq!(&ready, b"ready\n");
    let pid = container.id().unwrap().to_string();
    command(&[
        "link", "add", "veth0", "type", "veth", "peer", "name", "eth0", "netns", &pid,
    ]);
    command(&["link", "set", "veth0", "master", bridge, "up"]);
    container
        .stdin
        .take()
        .unwrap()
        .write_all(b"go\n")
        .await
        .unwrap();
    let response = container.wait_with_output().await.unwrap();
    assert!(
        response.status.success(),
        "container failed to reach the TUN relay"
    );
    assert_eq!(response.stdout, b"via-tun\n");
}
