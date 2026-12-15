use super::*;
use crate::platform::trusted_system_file;
use ipnet::IpNet;
use nix::unistd::Uid;
use std::{
    net::IpAddr,
    os::unix::{fs::MetadataExt, io::AsFd, net::UnixStream as StdStream},
};
use tokio::net::UnixStream;

const DIRECTORY: &str = "/Library/PrivilegedHelperTools/org.minip.tun";
const HELPER: &str = "/Library/PrivilegedHelperTools/org.minip.tun/minip-tun-helper";
const SOCKET: &str = "/var/run/org.minip.tun.sock";
pub(super) const CAPTURE_CORE: &str = "/Library/PrivilegedHelperTools/org.minip.tun/sing-box";
pub(super) const LOCK: &str = "/var/run/org.minip.tun.lock";
pub(super) const AUTHORIZATION_ERROR: &str =
    "macOS did not authorize TUN for the current console user";

fn authorized(uid: u32) -> std::path::PathBuf {
    Path::new(DIRECTORY).join(format!("authorized-{uid}"))
}

fn unavailable() -> Failure {
    tun_failure("The macOS TUN service is unavailable; check the system installation")
}

async fn connect_helper(path: &Path) -> Result<Channel, Failure> {
    let socket = timeout(Duration::from_secs(5), UnixStream::connect(path))
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    if socket.peer_cred().map_err(|_| unavailable())?.uid() != 0 {
        return Err(tun_failure("The macOS TUN service is not running as root"));
    }
    let (output, input) = socket.into_split();
    Ok(Channel {
        child: None,
        input: Box::new(input),
        output: Box::new(output),
    })
}

pub(super) async fn open() -> Result<Channel, Failure> {
    if !trusted_system_file(HELPER) || !trusted_system_file(CAPTURE_CORE) {
        return Err(tun_failure(
            "Install the macOS TUN helper with ./install-macos.sh --system",
        ));
    }
    if !Path::new(SOCKET).exists() {
        return Err(unavailable());
    }
    let uid = Uid::current().as_raw();
    if !console(uid) {
        return Err(helper_start_failure(Some(127)));
    }
    if !trusted_system_file(authorized(uid)) {
        // Only a fixed, system-installed command and a numeric UID cross the
        // administrator dialog. The helper independently checks the console.
        let script = format!(
            r#"do shell script "{HELPER} --authorize {uid}" with administrator privileges"#
        );
        let mut command = Command::new("/usr/bin/osascript");
        let prompt = command
            .arg("-e")
            .arg(script)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let reply = timeout(Duration::from_secs(120), prompt)
            .await
            .map_err(|_| helper_start_failure(Some(126)))?
            .map_err(|_| tun_failure("Could not launch the macOS authorization dialog"))?;
        if !reply.status.success() {
            let code = if String::from_utf8_lossy(&reply.stderr).contains("(-128)") {
                126
            } else {
                127
            };
            return Err(helper_start_failure(Some(code)));
        }
    }
    connect_helper(Path::new(SOCKET)).await
}

fn console(uid: u32) -> bool {
    uid != 0 && std::fs::metadata("/dev/console").is_ok_and(|info| info.uid() == uid)
}

pub(super) async fn helper() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [action, uid] if action == "--authorize" => {
            let uid = uid.parse::<u32>()?;
            ensure!(console(uid), HelperFailure::AuthorizationRule);
            let path = authorized(uid);
            if !trusted_system_file(&path) {
                platform::create_private_file(path)
                    .context(HelperFailure::AuthorizationRule)?
                    .sync_all()?;
            }
            Ok(())
        }
        [action] if action == "--serve" => {
            // launchd gives us one connected Unix socket, never a pathname
            // supplied by the app. EOF releases this client's capture lease.
            let socket = StdStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
            socket.set_nonblocking(true)?;
            let socket = UnixStream::from_std(socket)?;
            let uid = socket.peer_cred()?.uid();
            let (input, mut output) = socket.into_split();
            if !console(uid) || !trusted_system_file(authorized(uid)) {
                output.write_all(b"failed 127\n").await?;
                return Ok(());
            }
            let result = serve(uid, input, &mut output).await;
            if result.is_err() {
                let frame = format!("failed {}\n", exit_code(&result));
                let _ = timeout(
                    Duration::from_millis(100),
                    output.write_all(frame.as_bytes()),
                )
                .await;
            }
            result
        }
        _ => anyhow::bail!("invalid TUN helper invocation"),
    }
}

fn ifconfig(argument: &str) -> Option<String> {
    let output = std::process::Command::new("/sbin/ifconfig")
        .arg(argument)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn interface_valid(interface: &str) -> bool {
    !interface.starts_with("utun")
        && ifconfig("-l")
            .is_some_and(|list| list.split_ascii_whitespace().any(|name| name == interface))
}

fn free_device(list: &str) -> Option<String> {
    (0..256)
        .map(|index| format!("utun{index}"))
        .find(|candidate| !list.split_ascii_whitespace().any(|name| name == candidate))
}

fn device_ready(device: &str) -> bool {
    ifconfig(device).is_some_and(|addresses| {
        addresses.contains("inet 198.19.255.1 ") && addresses.contains("inet6 fd8a:734d:a178::1 ")
    })
}

fn owns_route(text: &str, device: &str, prefix: IpNet) -> bool {
    let field = |key| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(str::trim)
    };
    let destination = match field("destination:") {
        Some("default") if prefix.network().is_unspecified() => Some(prefix.network()),
        other => other.and_then(|address| address.parse::<IpAddr>().ok()),
    };
    destination == Some(prefix.network())
        && field("mask:").and_then(|mask| mask.parse().ok()) == Some(prefix.netmask())
        && field("interface:") == Some(device)
}

async fn route(args: &[&str]) -> Result<String> {
    let mut command = Command::new("/sbin/route");
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(2), command.output()).await??;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        HelperFailure::Routes
    );
    Ok(String::from_utf8(output.stdout)?)
}

async fn verify_routes(device: &str, routes: &[(&str, &str)]) -> Result<()> {
    for &(family, prefix) in routes {
        let text = route(&["-n", "get", family, prefix]).await?;
        ensure!(
            owns_route(&text, device, prefix.parse()?),
            HelperFailure::Routes
        );
    }
    Ok(())
}

// A duplicate route must fail staging, never replace a route owned by
// another VPN. Point-to-point interface routes go away with the utun
// descriptor, including on helper death. Leave the host defaults in place
// for core sockets scoped to the physical interface.
async fn install_routes(device: &str, routes: &[(&str, &str)]) -> Result<()> {
    for &(family, prefix) in routes {
        route(&["-n", "add", family, prefix, "-interface", device]).await?;
    }
    verify_routes(device, routes).await
}

pub(super) async fn capture(
    setup: Setup,
    uid: u32,
    executable: &Path,
    output: CaptureOutput,
) -> Result<()> {
    let routes = [
        ("-inet", "0.0.0.0/1"),
        ("-inet", "128.0.0.0/1"),
        ("-inet6", "::/1"),
        ("-inet6", "8000::/1"),
    ];
    capture_routes(setup, uid, executable, output, &routes).await
}

async fn capture_routes(
    setup: Setup,
    uid: u32,
    executable: &Path,
    output: CaptureOutput,
    routes: &[(&str, &str)],
) -> Result<()> {
    let device = ifconfig("-l")
        .and_then(|list| free_device(&list))
        .context(HelperFailure::RouteOwnership)?;
    let config = capture_config(setup.port, true, &device, Some(&setup.interface));
    let (_directory, mut core, core_output, _) = start_core(executable, config, &output.logs)?;
    timeout(Duration::from_secs(6), async {
        while !device_ready(&device) {
            ensure!(core.try_wait()?.is_none(), HelperFailure::CaptureStartup);
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context(HelperFailure::CaptureStartup)??;
    ensure!(console(uid), HelperFailure::AuthorizationRule);
    install_routes(&device, routes)
        .await
        .context(HelperFailure::Routes)?;
    ensure!(console(uid), HelperFailure::AuthorizationRule);
    ensure!(core.try_wait()?.is_none(), HelperFailure::CaptureStartup);
    let _ = output.ready.send(());
    let status = core.wait().await?;
    core_output.finish().await;
    ensure!(status.success(), "TUN capture process stopped");
    Ok(())
}

#[cfg(test)]
pub(super) fn test_configs() -> [Value; 1] {
    [capture_config(
        10808,
        true,
        "utun4",
        Some(crate::platform::LOOPBACK_INTERFACE),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_or_stale_socket_does_not_suspend_recovery() {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let path = directory.path().join("helper.sock");
        for stale in [false, true] {
            if stale {
                drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
            }
            let failure = connect_helper(&path).await.err().unwrap();
            assert_eq!(failure.cause, Cause::StartFailed);
            assert_eq!(failure.stage, Stage::TunSetup);
        }
        for code in [126, 127] {
            assert_eq!(
                helper_start_failure(Some(code)).cause,
                Cause::AuthorizationRequired
            );
        }
    }

    #[test]
    fn route_lookup_requires_exact_prefix_and_owner() {
        for (prefix, destination, mask) in [
            ("0.0.0.0/1", "default", "128.0.0.0"),
            ("128.0.0.0/1", "128.0.0.0", "128.0.0.0"),
            ("::/1", "::", "8000::"),
            ("8000::/1", "8000::", "8000::"),
            ("192.0.2.0/24", "192.0.2.0", "255.255.255.0"),
            ("2001:db8::/32", "2001:db8::", "ffff:ffff::"),
        ] {
            let prefix = prefix.parse().unwrap();
            let text =
                format!("destination: {destination}\n       mask: {mask}\n  interface: utun10\n");
            assert!(owns_route(&text, "utun10", prefix));
            assert!(!owns_route(&text, "utun1", prefix));
            assert!(!owns_route(
                &text.replace("mask:", "absent:"),
                "utun10",
                prefix
            ));
        }
        let prefix = "192.0.2.0/24".parse().unwrap();
        for other in [
            "destination: 192.0.2.0\nmask: 255.255.255.128",
            "destination: 192.0.3.0\nmask: 255.255.255.0",
            "destination: default\nmask: default",
        ] {
            assert!(!owns_route(
                &format!("{other}\ninterface: utun4"),
                "utun4",
                prefix
            ));
        }
    }

    #[test]
    fn device_selection_respects_existing_vpns() {
        assert_eq!(
            free_device("lo0 en0 utun1 utun0 utun3").as_deref(),
            Some("utun2")
        );
        assert!(!interface_valid("utun1"));
    }

    // Do not change the default path on a CI machine. Only the documentation
    // prefixes should reach the test SOCKS listener through the real utun.
    #[tokio::test]
    #[ignore = "requires a disposable Mac, root and the installed capture binary"]
    async fn utun_forwards_and_releases_test_routes() {
        use tokio::net::{TcpListener, TcpStream};
        const ROUTES: &[(&str, &str)] = &[("-inet", "192.0.2.0/24"), ("-inet6", "2001:db8::/32")];
        let uid = std::fs::metadata("/dev/console").unwrap().uid();
        assert!(Uid::effective().is_root() && console(uid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let setup = Setup {
            port: listener.local_addr().unwrap().port(),
            interface: crate::platform::snapshot().await.interface.unwrap(),
        };
        let device = free_device(&ifconfig("-l").unwrap()).unwrap();
        let (ready, status) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(capture_routes(
            setup,
            uid,
            Path::new(CAPTURE_CORE),
            CaptureOutput {
                ready,
                logs: LogHub::default(),
            },
            ROUTES,
        ));
        if status.await.is_err() {
            panic!("utun failed to start: {:?}", task.await);
        }
        assert!(device_ready(&device));
        assert!(verify_routes("lo0", ROUTES).await.is_err());
        for route in ROUTES {
            assert!(
                install_routes(&device, std::slice::from_ref(route))
                    .await
                    .is_err()
            );
        }
        verify_routes(&device, ROUTES).await.unwrap();
        timeout(Duration::from_secs(8), async {
            let client = tokio::spawn(TcpStream::connect("192.0.2.8:8080"));
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut hello = [0; 3];
            stream.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 1, 0]);
            stream.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 10];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [5, 1, 0, 1, 192, 0, 2, 8, 31, 144]);
            stream
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 1])
                .await
                .unwrap();
            stream.write_all(b"ok").await.unwrap();
            let mut received = [0; 2];
            client
                .await
                .unwrap()
                .unwrap()
                .read_exact(&mut received)
                .await
                .unwrap();
            assert_eq!(&received, b"ok");
        })
        .await
        .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        timeout(Duration::from_secs(5), async {
            while device_ready(&device) {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
    }
}
