use crate::{
    adapter::Core,
    core_log::{self, Batch, LogHub, Origin, Source, Subscriber},
    failure::{Cause, Failure, Scope, Stage},
    redaction::Redactor,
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
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{Semaphore, watch},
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
const BRIDGE_CAPTURE: &str = "10805";
const OWNER: &str = "/run/minip-tun-owner.json";

// pkexec forwards the helper's exit status. Keep these separate from its
// own 126 and 127 and send only fixed diagnostic messages across the boundary.
#[derive(Clone, Copy, Debug)]
#[repr(i32)]
enum HelperFailure {
    CaptureBinary = 20,
    NetworkPath = 21,
    RouteOwnership = 22,
    CaptureStartup = 23,
    Routes = 24,
    AuthorizationRule = 25,
}

impl HelperFailure {
    const ALL: [Self; 6] = [
        Self::CaptureBinary,
        Self::NetworkPath,
        Self::RouteOwnership,
        Self::CaptureStartup,
        Self::Routes,
        Self::AuthorizationRule,
    ];
}

impl std::fmt::Display for HelperFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::CaptureBinary => "the trusted sing-box capture binary is unavailable",
            Self::NetworkPath => "the physical network interface is unavailable or invalid",
            Self::RouteOwnership => "could not claim ownership of the Linux TUN routes",
            Self::CaptureStartup => "sing-box could not bring up the Linux TUN interface",
            Self::Routes => "Linux refused to install the TUN routes",
            Self::AuthorizationRule => "could not save authorization for unattended TUN recovery",
        })
    }
}

fn helper_start_failure(code: Option<i32>) -> Failure {
    let authorization = |message| {
        Failure::new(
            Scope::Client,
            Stage::TunSetup,
            Cause::AuthorizationRequired,
            message,
        )
    };
    match code {
        Some(126) => authorization("TUN authorization was dismissed"),
        Some(127) => {
            authorization("PolicyKit did not authorize or could not launch the TUN helper")
        }
        _ => {
            let failure = HelperFailure::ALL
                .into_iter()
                .find(|failure| Some(*failure as i32) == code);
            match failure {
                Some(HelperFailure::CaptureBinary) => Failure::new(
                    Scope::Client,
                    Stage::TunSetup,
                    Cause::MissingCore,
                    HelperFailure::CaptureBinary.to_string(),
                ),
                Some(failure) => tun_failure(&failure.to_string()),
                None => tun_failure("the TUN helper exited before the interface was ready"),
            }
        }
    }
}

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

#[derive(Clone)]
pub struct Launcher {
    slot: Arc<Semaphore>,
    #[cfg(test)]
    pub helper: Option<std::path::PathBuf>,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            slot: Arc::new(Semaphore::new(1)),
            #[cfg(test)]
            helper: None,
        }
    }
}

impl Launcher {
    fn command(&self) -> Result<Command, Failure> {
        #[cfg(test)]
        if let Some(helper) = &self.helper {
            return Ok(Command::new(helper));
        }
        if !Path::new(HELPER).is_file() {
            return Err(tun_failure(
                "the installed TUN authorization helper is unavailable",
            ));
        }
        let mut command = Command::new("/usr/bin/pkexec");
        command.arg(HELPER);
        Ok(command)
    }

    pub async fn start(
        &self,
        proxy: SocketAddr,
        interface: String,
        logs: LogHub,
        context: core_log::Context,
        sender: watch::Sender<Option<Failure>>,
        authorizing: impl AsyncFnOnce(),
    ) -> Result<Tun, Failure> {
        if proxy.ip() != Ipv4Addr::LOCALHOST {
            return Err(tun_failure("TUN requires an IPv4 loopback SOCKS endpoint"));
        }
        let lease = self
            .slot
            .clone()
            .acquire_owned()
            .await
            .expect("open TUN slot");
        let mut command = self.command()?;
        authorizing().await;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| tun_failure("could not launch the TUN authorization helper"))?;
        let mut input = child.stdin.take().expect("piped helper input");
        let output = child.stdout.take().expect("piped helper output");
        let setup = Setup {
            port: proxy.port(),
            interface,
        };
        let mut bytes = serde_json::to_vec(&setup).expect("serializable TUN setup");
        bytes.push(b'\n');
        let done = sender.subscribe();
        let stop = CancellationToken::new();
        let process_stop = stop.clone();
        let (ready, status) = tokio::sync::oneshot::channel();
        let (capture_ready, capture_status) = tokio::sync::oneshot::channel();
        let origin = Origin::new(Core::SingBox, context);
        let mut reader = tokio::spawn(read_capture_logs(output, capture_ready, logs, origin));
        tokio::spawn(async move {
            let setup = async {
                input.write_all(&bytes).await?;
                capture_status.await.map_err(std::io::Error::other)?;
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
                let _ = child.wait().await;
            }
            let failure = if started {
                Failure::new(
                    Scope::Client,
                    Stage::TunSetup,
                    Cause::ProcessExited,
                    "Linux TUN capture stopped",
                )
            } else {
                helper_start_failure(
                    exit.ok()
                        .and_then(Result::ok)
                        .and_then(|status| status.code()),
                )
            };
            drop(lease);
            sender.send_replace(Some(failure));
            if timeout(Duration::from_millis(250), &mut reader)
                .await
                .is_err()
            {
                reader.abort();
            }
        });
        let owner = Tun { stop, done };
        if status.await != Ok(true) {
            let mut done = owner.death();
            return Err(done
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|value| value.clone())
                .unwrap_or_else(|| helper_start_failure(None)));
        }
        Ok(owner)
    }
}

impl Tun {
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

async fn read_capture_logs(
    input: impl tokio::io::AsyncRead + Unpin,
    ready: tokio::sync::oneshot::Sender<()>,
    logs: LogHub,
    origin: Origin,
) -> std::io::Result<()> {
    // The helper pipe carries only frames written by the helper, never raw core text.
    const MAX_FRAME: u64 = 512 * 1024;
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    let mut ready = Some(ready);
    let mut dropped = 0;
    loop {
        line.clear();
        let size = (&mut input)
            .take(MAX_FRAME)
            .read_until(b'\n', &mut line)
            .await?;
        if size == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            return Err(std::io::Error::other("invalid TUN helper frame"));
        }
        if line == b"ready\n" {
            if let Some(ready) = ready.take() {
                let _ = ready.send(());
            }
            continue;
        }
        let batch: Batch = serde_json::from_slice(&line).map_err(std::io::Error::other)?;
        logs.drop_lines(
            batch
                .missed
                .saturating_add(batch.dropped_total.saturating_sub(dropped)),
        );
        dropped = batch.dropped_total;
        for entry in batch.entries {
            let entry = Arc::unwrap_or_clone(entry);
            logs.record(&origin, entry.stream, entry.severity, entry.message);
        }
    }
}

fn tun_failure(message: &str) -> Failure {
    Failure::new(Scope::Client, Stage::TunSetup, Cause::StartFailed, message)
}

fn capture_ipv6_available() -> std::io::Result<bool> {
    // New Linux interfaces inherit the default IPv6 setting.
    match std::fs::read_to_string("/proc/sys/net/ipv6/conf/default/disable_ipv6") {
        Ok(value) => Ok(value.trim() == "0"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn capture_config(port: u16, ipv6: bool) -> Value {
    let mut addresses = vec!["198.19.255.1/30"];
    if ipv6 {
        addresses.push("fd8a:734d:a178::1/126");
    }
    json!({
        "log":{"disabled":true},
        "inbounds":[{"type":"tun","tag":"capture","interface_name":DEVICE,
            "address":addresses,"mtu":1500,
            "auto_route":false,"dns_mode":"disabled","stack":"gvisor"}],
        "outbounds":[{"type":"socks","tag":"application","server":"127.0.0.1","server_port":port}],
        "route":{"rules":[{"port":[53],"action":"hijack-dns"}],"final":"application"},
        "dns":{"servers":[{"type":"local","tag":"host"}],"final":"host"}
    })
}

pub async fn helper_exit_code() -> i32 {
    match helper().await {
        Ok(()) => 0,
        Err(error) => error
            .downcast_ref::<HelperFailure>()
            .map_or(1, |failure| *failure as i32),
    }
}

async fn helper() -> Result<()> {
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
    if !executable.metadata().is_ok_and(|metadata| {
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0
    }) {
        anyhow::bail!(HelperFailure::CaptureBinary);
    }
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
        HelperFailure::NetworkPath
    );
    ensure!(
        std::process::Command::new(IP)
            .args(["link", "show", "dev", &setup.interface])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context(HelperFailure::NetworkPath)?
            .success(),
        HelperFailure::NetworkPath
    );
    let run_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open("/run/minip-tun.lock")
        .context(HelperFailure::RouteOwnership)?;
    let _lock = Flock::lock(run_lock, FlockArg::LockExclusiveNonblock)
        .map_err(|_| anyhow::anyhow!(HelperFailure::RouteOwnership))?;
    let logs = LogHub::default();
    let (ready, status) = tokio::sync::oneshot::channel();
    let run = capture(
        setup,
        uid,
        executable,
        true,
        &user.name,
        CaptureOutput {
            logs: logs.clone(),
            ready,
        },
    );
    tokio::pin!(run);
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // The capture engine and routing never wait for the backend to consume helper stdout.
    let output = write_capture_logs(logs, status);
    tokio::pin!(output);
    tokio::select! {
        result = &mut run => {
            // Collect the last startup or exit diagnostic without delaying routing cleanup.
            let _ = timeout(Duration::from_millis(100),&mut output).await;
            result
        }
        _ = input.read_u8() => Ok(()),
        _ = term.recv() => Ok(()),
        result = &mut output => result,
    }
}

async fn write_capture_logs(
    logs: LogHub,
    mut ready: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    let (_setting, rx) = watch::channel(Some(0));
    let mut subscriber = Subscriber::new(logs, rx);
    let mut stdout = tokio::io::stdout();
    let mut announced = false;
    loop {
        let line = tokio::select! {
            biased;
            result = &mut ready, if !announced => {
                announced = true;
                if result.is_err() { continue; }
                b"ready\n".to_vec()
            }
            Some(batch) = subscriber.next() => {
                let mut line = serde_json::to_vec(&batch)?;
                line.push(b'\n');
                line
            }
        };
        stdout.write_all(&line).await?;
        stdout.flush().await?;
    }
}

#[derive(Serialize, Deserialize)]
struct RouteRecord {
    uid: u32,
    interface: String,
    // Older leases predate container capture.
    bridge_mark: Option<u32>,
}

struct RouteOwner;

impl RouteOwner {
    fn claim(owner: &RouteRecord) -> Result<Self> {
        let path = Path::new(OWNER);
        match std::fs::read(path) {
            Ok(bytes) => {
                let old: RouteRecord = serde_json::from_slice(&bytes)?;
                if let Some(mark) = old.bridge_mark {
                    remove_bridge_rules(mark);
                }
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
                        let _ = ip(version, &args);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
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

struct CaptureOutput {
    logs: LogHub,
    ready: tokio::sync::oneshot::Sender<()>,
}

async fn capture(
    setup: Setup,
    uid: u32,
    executable: &Path,
    install_rule: bool,
    user: &str,
    output: CaptureOutput,
) -> Result<()> {
    // Give each lease its own table and mark, including across helper crashes.
    let mark = rand::random_range(0x1000_0000..=u32::MAX);
    let _owner = if install_rule {
        Some(
            RouteOwner::claim(&RouteRecord {
                uid,
                interface: setup.interface.clone(),
                bridge_mark: Some(mark),
            })
            .context(HelperFailure::RouteOwnership)?,
        )
    } else {
        None
    };
    ensure!(!device_exists(), HelperFailure::RouteOwnership);
    let ipv6 = capture_ipv6_available().context(HelperFailure::CaptureStartup)?;
    let dir = tempfile::tempdir().context(HelperFailure::CaptureStartup)?;
    let mut config = capture_config(setup.port, ipv6);
    Core::SingBox.enable_logs(&mut config);
    write_config(dir.path(), &config).context(HelperFailure::CaptureStartup)?;
    let mut core = owned_command(executable)
        .env_clear()
        .current_dir(dir.path())
        .args(["run", "-c", "config.json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(HelperFailure::CaptureStartup)?;
    let origin = Origin::new(
        Core::SingBox,
        core_log::Context {
            source: Source::Tun,
            session: None,
            operation: None,
            profile: None,
        },
    );
    let core_output = core_log::Output::capture(
        &mut core,
        &output.logs,
        origin.clone(),
        Arc::new(std::sync::RwLock::new(Redactor::config(&config))),
    );
    let result = async {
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
        .await
        .context(HelperFailure::CaptureStartup)?
        .context(HelperFailure::CaptureStartup)?;
        rules.install(ipv6).context(HelperFailure::Routes)?;
        if install_bridge_rules(mark, ipv6).is_ok() {
            rules.bridge_mark = Some(mark);
        } else {
            output.logs.record(
                &origin, core_log::Stream::Stderr, core_log::Severity::Warn,
                "Container traffic is outside TUN. Check nftables and bridge connection tracking support.".into(),
            );
        }
        if install_rule {
            authorize_again(uid, user).context(HelperFailure::AuthorizationRule)?;
        }
        let _ = output.ready.send(());
        ensure!(core.wait().await?.success(), "TUN capture process stopped");
        Ok(())
    }
    .await;
    drop(core);
    core_output.finish().await;
    result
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
    bridge_mark: Option<u32>,
    commands: Vec<(String, Vec<String>)>,
    uid: String,
    interface: String,
}

impl IpRules {
    fn new(uid: u32, interface: &str) -> Self {
        Self {
            bridge_mark: None,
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

    fn install(&mut self, ipv6: bool) -> Result<()> {
        // This bypass applies only when a minip core binds its socket to the physical interface.
        // The requesting UID's ordinary unbound traffic uses the capture table.
        let uid = self.uid.clone();
        let interface = self.interface.clone();
        for &version in ip_versions(ipv6) {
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
        if let Some(mark) = self.bridge_mark {
            remove_bridge_rules(mark);
        }
        for (version, command) in self.commands.drain(..).rev() {
            let _ = ip(&version, &command);
        }
    }
}

fn ip_versions(ipv6: bool) -> &'static [&'static str] {
    if ipv6 { &["-4", "-6"] } else { &["-4"] }
}

// Forwarded packets have no desktop UID. Only mark connections initiated by
// veth peers entering the host on Docker bridges. Keep peer-to-peer frames,
// replies to published ports, existing marks and the kernel local table intact.
fn install_bridge_rules(mark: u32, ipv6: bool) -> Result<()> {
    let families = if ipv6 { "{ ip, ip6 }" } else { "ip" };
    let table = format!("bridge minip_tun_{mark}");
    nft(&format!(
        r#"
        create table {table}
        add chain {table} capture {{ type filter hook input priority 0; policy accept; }}
        add rule {table} capture meta iifkind "veth" meta ibrname {{ "docker0", "br-*" }} \
            meta pkttype host ether type {families} ct direction original meta mark 0 meta mark set {mark}
    "#
    ))?;
    for &version in ip_versions(ipv6) {
        if let Err(error) = bridge_rule(version, "add", mark) {
            remove_bridge_rules(mark);
            return Err(error);
        }
    }
    Ok(())
}

fn bridge_rule(version: &str, action: &str, mark: u32) -> Result<()> {
    ip(
        version,
        &[
            "rule",
            action,
            "priority",
            BRIDGE_CAPTURE,
            "fwmark",
            &mark.to_string(),
            "lookup",
            TABLE,
        ],
    )
}

fn remove_bridge_rules(mark: u32) {
    let _ = nft(&format!("delete table bridge minip_tun_{mark}"));
    for version in ["-4", "-6"] {
        let _ = bridge_rule(version, "del", mark);
    }
}

fn nft(script: &str) -> Result<()> {
    let binary = if Path::new("/usr/sbin/nft").exists() {
        "/usr/sbin/nft"
    } else {
        "/usr/bin/nft"
    };
    let status = std::process::Command::new(binary)
        .arg(script)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "Linux refused the TUN bridge rules");
    Ok(())
}

fn ip(version: &str, args: &[impl AsRef<std::ffi::OsStr>]) -> Result<()> {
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

    #[tokio::test]
    async fn launcher_distinguishes_authorization_from_helper_setup_failures() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("helper");
        let proxy = SocketAddr::from((Ipv4Addr::LOCALHOST, 10808));
        for (code, cause, message) in [
            (
                126,
                Cause::AuthorizationRequired,
                "TUN authorization was dismissed",
            ),
            (
                127,
                Cause::AuthorizationRequired,
                "PolicyKit did not authorize or could not launch the TUN helper",
            ),
            (
                24,
                Cause::StartFailed,
                "Linux refused to install the TUN routes",
            ),
            (
                1,
                Cause::StartFailed,
                "the TUN helper exited before the interface was ready",
            ),
        ] {
            std::fs::write(&script, format!("#!/bin/sh\nexit {code}\n")).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            let launcher = Launcher {
                helper: Some(script.clone()),
                ..Launcher::default()
            };
            let (sender, _) = watch::channel(None);
            let result = launcher
                .start(
                    proxy,
                    "eth0".into(),
                    LogHub::default(),
                    core_log::Context {
                        source: Source::Tun,
                        session: None,
                        operation: None,
                        profile: None,
                    },
                    sender,
                    async || {},
                )
                .await;
            let Err(failure) = result else {
                panic!("failed helper reported ready");
            };
            assert_eq!(failure.stage, Stage::TunSetup);
            assert_eq!(failure.cause, cause);
            assert_eq!(failure.message, message);
        }
    }

    #[tokio::test]
    async fn helper_frames_keep_streams_and_parent_lifecycle() {
        use crate::core_log::{Severity, Stream};
        let hub = LogHub::default();
        let origin = Origin::new(
            Core::SingBox,
            core_log::Context {
                source: Source::Tun,
                session: Some(27),
                operation: Some(14),
                profile: Some("example".into()),
            },
        );
        let helper = LogHub::default();
        helper.record(
            &origin,
            Stream::Stderr,
            Severity::Error,
            "listener failed".into(),
        );
        helper.drop_lines(2);
        let (mut output, input) = tokio::io::duplex(4096);
        let (ready, status) = tokio::sync::oneshot::channel();
        let reader = tokio::spawn(read_capture_logs(input, ready, hub.clone(), origin));
        let mut line = serde_json::to_vec(&helper.batch(0)).unwrap();
        line.extend_from_slice(b"\nready\n");
        output.write_all(&line).await.unwrap();
        output.shutdown().await.unwrap();
        status.await.unwrap();
        reader.await.unwrap().unwrap();
        let batch = hub.batch(0);
        assert_eq!(batch.dropped_total, 2);
        let entry = &batch.entries[0];
        assert_eq!(entry.source, Source::Tun);
        assert_eq!(entry.session, Some(27));
        assert_eq!(entry.operation, Some(14));
        assert_eq!(entry.stream, Stream::Stderr);
        assert_eq!(entry.severity, Severity::Error);
    }

    #[test]
    #[cfg_attr(not(test_cores), ignore = "requires MINIP_TEST_CORE_DIR")]
    fn capture_configuration_passes_core_check() {
        let dir = std::env::var_os("MINIP_TEST_CORE_DIR").expect("set MINIP_TEST_CORE_DIR");
        let bin = std::fs::canonicalize(Path::new(&dir).join("sing-box")).unwrap();
        for ipv6 in [false, true] {
            let data = tempfile::tempdir().unwrap();
            write_config(data.path(), &capture_config(10808, ipv6)).unwrap();
            let output = std::process::Command::new(&bin)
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
    }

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
        let uplink = |dev: &str, address: &str, metric: &str| {
            command(&["link", "add", dev, "type", "dummy"]);
            command(&["link", "set", dev, "up"]);
            command(&["addr", "add", address, "dev", dev]);
            command(&[
                "route",
                "add",
                "default",
                "via",
                "192.0.2.1",
                "dev",
                dev,
                "metric",
                metric,
            ]);
        };
        uplink("enp99s0", "192.0.2.2/24", "100");
        // Match NetworkManager's loose reverse-path filtering on this test link.
        std::fs::write("/proc/sys/net/ipv4/conf/enp99s0/rp_filter", "2").unwrap();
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
            capture(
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
        // Wi-Fi joins the same LAN after capture starts, with a better kernel metric.
        uplink("wlp99s0", "192.0.2.3/24", "10");
        let both = crate::platform::snapshot().await;
        assert_eq!(both.interface.as_deref(), Some("enp99s0"));
        assert_eq!(both.key, wired.key);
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
        let wireless = crate::platform::snapshot().await;
        assert_eq!(wireless.interface.as_deref(), Some("wlp99s0"));
        assert_ne!(wireless.key, wired.key);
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
}
