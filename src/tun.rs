use crate::{
    failure::{Cause, Failure, Scope, Stage},
    runtime::{owned_command, write_config},
};
use anyhow::{Context, Result, ensure};
use nix::{
    fcntl::{Flock, FlockArg},
    unistd::{Uid, User},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    net::{Ipv4Addr, SocketAddr},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsFd,
    },
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::watch,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const HELPER: &str = "/usr/libexec/minip/minip-tun-helper";
const CAPTURE_CORE: &str = "/usr/libexec/minip/cores/sing-box";
const IP: &str = "/usr/bin/ip";
const DEVICE: &str = "miniptun";
const TABLE: &str = "27453";
const BYPASS: &str = "10807";
const CAPTURE: &str = "10808";
const OWNER: &str = "/run/minip-tun-owner.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    port: u16,
    interface: String,
}

pub struct Tun {
    stop: CancellationToken,
    done: watch::Receiver<Option<Failure>>,
}

impl Tun {
    pub async fn start(proxy: SocketAddr, interface: String) -> Result<Self, Failure> {
        if proxy.ip() != Ipv4Addr::LOCALHOST {
            return Err(tun_failure("TUN requires an IPv4 loopback SOCKS endpoint"));
        }
        if !Path::new(HELPER).is_file() {
            return Err(tun_failure(
                "the installed TUN authorization helper is unavailable",
            ));
        }
        let mut child = Command::new("/usr/bin/pkexec")
            .arg(HELPER)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| tun_failure("could not launch the TUN authorization helper"))?;
        let mut input = child.stdin.take().expect("piped helper input");
        let mut output = child.stdout.take().expect("piped helper output");
        let setup = Setup {
            port: proxy.port(),
            interface,
        };
        let mut bytes = serde_json::to_vec(&setup).expect("serializable TUN setup");
        bytes.push(b'\n');
        let (sender, done) = watch::channel(None);
        let stop = CancellationToken::new();
        let process_stop = stop.clone();
        let (ready, status) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let setup = async {
                input.write_all(&bytes).await?;
                let mut reply = [0; 6];
                output.read_exact(&mut reply).await?;
                if &reply != b"ready\n" {
                    return Err(std::io::Error::other("TUN helper rejected setup"));
                }
                Ok::<_, std::io::Error>(())
            };
            let started = tokio::select! {
                _ = process_stop.cancelled() => false,
                result = timeout(Duration::from_secs(120),setup) => matches!(result, Ok(Ok(()))),
            };
            let _ = ready.send(started);
            if started {
                tokio::select! {
                    _ = process_stop.cancelled() => {}
                    _ = child.wait() => {}
                }
            }
            drop(input);
            let exit = timeout(Duration::from_secs(3), child.wait()).await;
            if exit.is_err() {
                let _ = child.start_kill();
            }
            let failure = if started {
                Failure::new(
                    Scope::Client,
                    Stage::TunSetup,
                    Cause::ProcessExited,
                    "Linux TUN capture stopped",
                )
            } else if exit
                .ok()
                .and_then(Result::ok)
                .and_then(|status| status.code())
                == Some(126)
            {
                Failure::new(
                    Scope::Client,
                    Stage::TunSetup,
                    Cause::AuthorizationRequired,
                    "TUN authorization was dismissed",
                )
            } else {
                tun_failure("TUN authorization or interface setup failed")
            };
            sender.send_replace(Some(failure));
        });
        let owner = Self { stop, done };
        if status.await != Ok(true) {
            let mut done = owner.death();
            return Err(done
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|value| value.clone())
                .unwrap_or_else(|| tun_failure("TUN authorization or interface setup failed")));
        }
        Ok(owner)
    }

    pub fn stopped(&self) -> bool {
        self.stop.is_cancelled() || self.done.borrow().is_some()
    }

    pub fn death(&self) -> watch::Receiver<Option<Failure>> {
        self.done.clone()
    }
}

impl Drop for Tun {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn tun_failure(message: &str) -> Failure {
    Failure::new(Scope::Client, Stage::TunSetup, Cause::StartFailed, message)
}

pub fn capture_config(port: u16) -> Value {
    json!({
        "log":{"disabled":true},
        "inbounds":[{"type":"tun","tag":"capture","interface_name":DEVICE,
            "address":["198.19.255.1/30","fd8a:734d:a178::1/126"],"mtu":1500,
            "auto_route":false,"dns_mode":"disabled","stack":"gvisor"}],
        "outbounds":[{"type":"socks","tag":"application","server":"127.0.0.1","server_port":port}],
        "route":{"rules":[{"port":[53],"action":"hijack-dns"}],"final":"application"},
        "dns":{"servers":[{"type":"local","tag":"host"}],"final":"host"}
    })
}

pub async fn helper() -> Result<()> {
    ensure!(
        Uid::effective().is_root() && std::env::args_os().len() == 1,
        "expected authorized TUN helper invocation"
    );
    let uid = std::env::var("PKEXEC_UID")
        .context("missing authorization identity")?
        .parse::<u32>()?;
    ensure!(uid != 0, "root cannot request a desktop tunnel");
    let user = User::from_uid(Uid::from_raw(uid))?.context("unknown user")?;
    let executable = Path::new(CAPTURE_CORE);
    ensure!(
        executable
            .metadata()
            .is_ok_and(|metadata| metadata.is_file()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0),
        "missing trusted sing-box capture binary"
    );
    let input = std::io::stdin().as_fd().try_clone_to_owned()?;
    let mut input = tokio::net::unix::pipe::Receiver::from_owned_fd(input)?;
    let mut line = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let byte = input.read_u8().await?;
            if byte == b'\n' {
                return Ok::<_, anyhow::Error>(());
            }
            ensure!(line.len() < 1024, "TUN setup input is too long");
            line.push(byte);
        }
    })
    .await??;
    let setup: Setup = serde_json::from_slice(&line)?;
    ensure!(
        setup.port != 0
            && !setup.interface.is_empty()
            && setup.interface.len() <= 15
            && setup.interface != "lo"
            && setup.interface != DEVICE
            && setup
                .interface
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')),
        "invalid network path"
    );
    ensure!(
        std::process::Command::new(IP)
            .args(["link", "show", "dev", &setup.interface])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success(),
        "physical interface disappeared"
    );
    let run_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open("/run/minip-tun.lock")?;
    let _lock = Flock::lock(run_lock, FlockArg::LockExclusiveNonblock)
        .map_err(|_| anyhow::anyhow!("another TUN helper owns capture"))?;
    let _owner = RouteOwner::claim(uid, &setup.interface)?;
    let run = capture(setup, uid, executable, true, &user.name);
    tokio::pin!(run);
    // Keep ownership bound to the pipe before setup completes, including cancellation during PKEXEC.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = &mut run => result,
        _ = input.read_u8() => Ok(()),
        _ = term.recv() => Ok(()),
    }
}

#[derive(Serialize, Deserialize)]
struct RouteRecord {
    uid: u32,
    interface: String,
}

struct RouteOwner;

impl RouteOwner {
    fn claim(uid: u32, interface: &str) -> Result<Self> {
        let path = Path::new(OWNER);
        match std::fs::read(path) {
            Ok(bytes) => {
                let old: RouteRecord = serde_json::from_slice(&bytes)?;
                let range = format!("{}-{}", old.uid, old.uid);
                for version in ["-4", "-6"] {
                    for args in [
                        vec![
                            "rule", "del", "priority", CAPTURE, "uidrange", &range, "lookup", TABLE,
                        ],
                        vec![
                            "rule",
                            "del",
                            "priority",
                            BYPASS,
                            "oif",
                            &old.interface,
                            "uidrange",
                            &range,
                            "lookup",
                            "main",
                        ],
                    ] {
                        let _ = ip(
                            version,
                            &args.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                        );
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let owner = RouteRecord {
            uid,
            interface: interface.into(),
        };
        let file = tempfile::NamedTempFile::new_in("/run")?;
        serde_json::to_writer(&file, &owner)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(Self)
    }
}

impl Drop for RouteOwner {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(OWNER);
    }
}

async fn capture(
    setup: Setup,
    uid: u32,
    executable: &Path,
    install_rule: bool,
    user: &str,
) -> Result<()> {
    ensure!(!device_exists(), "TUN interface name is already in use");
    let dir = tempfile::tempdir()?;
    write_config(dir.path(), &capture_config(setup.port))?;
    let mut core = owned_command(executable)
        .env_clear()
        .current_dir(dir.path())
        .args(["run", "-c", "config.json"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut rules = IpRules::new(uid, &setup.interface);
    timeout(Duration::from_secs(6), async {
        while !device_ready() {
            ensure!(
                core.try_wait()?.is_none(),
                "TUN process exited during setup"
            );
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    rules.install()?;
    if install_rule {
        authorize_again(uid, user)?;
    }
    let mut stdout = tokio::io::stdout();
    stdout.write_all(b"ready\n").await?;
    stdout.flush().await?;
    let status = core.wait().await?;
    if !status.success() {
        anyhow::bail!("TUN capture process stopped");
    }
    Ok(())
}

fn device_exists() -> bool {
    std::process::Command::new(IP)
        .args(["link", "show", "dev", DEVICE])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn device_ready() -> bool {
    let output = std::process::Command::new(IP)
        .args(["-j", "address", "show", "dev", DEVICE])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    output
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice::<Vec<Value>>(&output.stdout).ok())
        .is_some_and(|links| {
            links.iter().any(|link| {
                link["addr_info"]
                    .as_array()
                    .is_some_and(|addrs| addrs.iter().any(|addr| addr["local"] == "198.19.255.1"))
            })
        })
}

struct IpRules {
    commands: Vec<(String, Vec<String>)>,
    uid: String,
    interface: String,
}

impl IpRules {
    fn new(uid: u32, interface: &str) -> Self {
        Self {
            commands: Vec::new(),
            uid: format!("{uid}-{uid}"),
            interface: interface.to_owned(),
        }
    }

    fn apply(&mut self, version: &str, action: &str, args: &[&str]) -> Result<()> {
        let command = |verb| {
            std::iter::once(action)
                .chain(std::iter::once(verb))
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        ip(version, &command("add"))?;
        self.commands.push((version.to_owned(), command("del")));
        Ok(())
    }

    fn install(&mut self) -> Result<()> {
        // This bypass applies only when a minip core binds its socket to the physical interface.
        // The requesting UID's ordinary unbound traffic uses the capture table.
        let uid = self.uid.clone();
        let interface = self.interface.clone();
        for version in ["-4", "-6"] {
            self.apply(
                version,
                "route",
                &["default", "dev", DEVICE, "table", TABLE],
            )?;
            self.apply(
                version,
                "rule",
                &[
                    "priority", BYPASS, "oif", &interface, "uidrange", &uid, "lookup", "main",
                ],
            )?;
            self.apply(
                version,
                "rule",
                &["priority", CAPTURE, "uidrange", &uid, "lookup", TABLE],
            )?;
        }
        Ok(())
    }
}

impl Drop for IpRules {
    fn drop(&mut self) {
        for (version, command) in self.commands.drain(..).rev() {
            let _ = ip(&version, &command);
        }
    }
}

fn ip(version: &str, args: &[String]) -> Result<()> {
    let status = std::process::Command::new(IP)
        .arg(version)
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "Linux refused the TUN routing change");
    Ok(())
}

fn authorize_again(uid: u32, user: &str) -> Result<()> {
    use std::io::Write;
    let dir = Path::new("/etc/polkit-1/rules.d");
    let path = dir.join(format!("48-minip-tun-{uid}.rules"));
    if path.exists() {
        return Ok(());
    }
    let user = serde_json::to_string(user)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(
        file,
        "polkit.addRule(function(action, subject) {{ if (action.id === \"org.minip.tun\" && subject.local && subject.active && subject.user === {user}) {{ return polkit.Result.YES; }} }});"
    )?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn capture_configuration_passes_core_check() {
        let Some(dir) = std::env::var_os("MINIP_TEST_CORE_DIR") else {
            return;
        };
        let bin = std::fs::canonicalize(Path::new(&dir).join("sing-box")).unwrap();
        let data = tempfile::tempdir().unwrap();
        write_config(data.path(), &capture_config(10808)).unwrap();
        let output = std::process::Command::new(bin)
            .args(["check", "-c", "config.json"])
            .current_dir(data.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn namespace_capture_routes_and_cleans_up() {
        if std::env::var("MINIP_TEST_TUN_NETWORK").as_deref() != Ok("isolated") {
            return;
        }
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
        command(&["link", "add", "physical", "type", "dummy"]);
        command(&["link", "set", "physical", "up"]);
        command(&["addr", "add", "203.0.113.1/24", "dev", "physical"]);

        let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = socks.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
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
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nvia-tun\n",
                )
                .await
                .unwrap();
        });
        let capture = tokio::spawn(async move {
            capture(
                Setup {
                    port,
                    interface: "physical".into(),
                },
                0,
                &binary,
                false,
                "",
            )
            .await
            .unwrap();
        });
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let output = std::process::Command::new(IP)
                    .args(["rule", "show"])
                    .output()
                    .unwrap();
                if String::from_utf8_lossy(&output.stdout).contains(TABLE) {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
                assert!(!capture.is_finished(), "capture stopped during setup");
            }
        })
        .await
        .unwrap();
        let route = std::process::Command::new(IP)
            .args(["-j", "route", "get", "203.0.113.42", "oif", "physical"])
            .output()
            .unwrap();
        assert!(route.status.success());
        let reply: Value = serde_json::from_slice(&route.stdout).unwrap();
        assert_eq!(reply[0]["dev"], "physical");
        let client = crate::http::client(None, None).unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(4),
            client.get("http://203.0.113.42:8080/").send(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.text().await.unwrap(), "via-tun\n");
        server.await.unwrap();
        capture.abort();
        let _ = capture.await;
        let output = std::process::Command::new(IP)
            .args(["rule", "show"])
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&output.stdout).contains(TABLE));
    }
}
