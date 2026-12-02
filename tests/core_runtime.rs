use minip_backend::{adapter::Core, profile::parse_link, routing::Policy, runtime::Runner};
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
async fn real_cores_route_traffic_and_report_process_exit() {
    let Some(dir) = std::env::var_os("MINIP_TEST_CORE_DIR") else {
        return;
    };
    let runner = Runner::new(std::fs::canonicalize(dir).unwrap());
    let direct = hello_server(false).await;
    let proxy = hello_server(true).await;
    let profile = parse_link(&format!("socks5://{proxy}")).unwrap();
    // The test HTTP proxy authenticates the path with its body and does not resolve or contact any requested host.
    for core in Core::ALL {
        let config = Policy::parse("default direct\n[proxy]\nkeyword:youtube.com").unwrap();
        let session = runner.start(&profile, core, &config, None).await.unwrap();
        let user = minip_backend::http::client(Some(session.traffic), None).unwrap();
        assert_eq!(get(&user, &format!("http://{direct}/")).await, "direct");
        assert_eq!(get(&user, "http://notyoutube.com:8080/").await, "proxy");
        let gateway = minip_backend::http::client(Some(session.gateway), None).unwrap();
        assert_eq!(get(&gateway, &format!("http://{direct}/")).await, "proxy");

        let other = runner.start(&profile, core, &config, None).await.unwrap();
        kill(
            Pid::from_raw(session.pid.unwrap().try_into().unwrap()),
            Signal::SIGKILL,
        )
        .unwrap();
        let failure = session.ended().await;
        assert_eq!(failure.cause, minip_backend::failure::Cause::ProcessExited);
        let other_gateway = minip_backend::http::client(Some(other.gateway), None).unwrap();
        assert_eq!(
            get(&other_gateway, &format!("http://{direct}/")).await,
            "proxy"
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
