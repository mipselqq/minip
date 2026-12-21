use crate::{
    adapter::Core,
    core_log::{self, Batch, LogHub, Origin, Source, Subscriber},
    failure::{Cause, Failure, Scope, Stage},
    platform,
    redaction::Redactor,
    runtime::write_config,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
#[cfg(any(unix, test))]
use tokio::process::Command;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{Semaphore, watch},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as driver;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as driver;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as driver;

// Linux forwards exit status through pkexec, macOS sends the same code
// over the leased socket. Only fixed diagnostics cross this boundary.
#[derive(Clone, Copy, Debug)]
#[repr(i32)]
enum HelperFailure {
    CaptureBinary = 20,
    NetworkPath = 21,
    RouteOwnership = 22,
    CaptureStartup = 23,
    Routes = 24,
    AuthorizationRule = 25,
    #[cfg(windows)]
    IncompatibleUplink = 26,
    #[cfg(windows)]
    RouteConflict = 27,
}

impl HelperFailure {
    const ALL: &[Self] = &[
        Self::CaptureBinary,
        Self::NetworkPath,
        Self::RouteOwnership,
        Self::CaptureStartup,
        Self::Routes,
        Self::AuthorizationRule,
        #[cfg(windows)]
        Self::IncompatibleUplink,
        #[cfg(windows)]
        Self::RouteConflict,
    ];
}

impl std::fmt::Display for HelperFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::CaptureBinary => "the trusted sing-box capture binary is unavailable",
            Self::NetworkPath => "the physical network interface is unavailable or invalid",
            Self::RouteOwnership => "could not claim ownership of the TUN routes",
            Self::CaptureStartup => "sing-box could not bring up the TUN interface",
            Self::Routes => "the system refused to install the TUN routes",
            Self::AuthorizationRule => "could not save authorization for unattended TUN recovery",
            #[cfg(windows)]
            Self::IncompatibleUplink => "TUN cannot bypass an uplink with IP forwarding or WeakHostSend enabled. Check Mobile Hotspot and Internet Connection Sharing.",
            #[cfg(windows)]
            Self::RouteConflict => "A more specific network route bypasses TUN. Check other VPNs and static routes.",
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
        Some(127) => authorization(driver::AUTHORIZATION_ERROR),
        _ => {
            let failure = HelperFailure::ALL
                .iter()
                .copied()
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

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    AuthorizingTun,
    #[cfg(windows)]
    SettingUpTun,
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

struct Channel {
    input: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    output: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    child: Option<tokio::process::Child>,
}

#[cfg(any(target_os = "linux", test))]
impl Channel {
    fn spawn(mut command: Command) -> Result<Self, Failure> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| tun_failure("could not launch the TUN authorization helper"))?;
        Ok(Self {
            input: Box::new(child.stdin.take().expect("piped helper input")),
            output: Box::new(child.stdout.take().expect("piped helper output")),
            child: Some(child),
        })
    }
}

impl Launcher {
    async fn open<Progress: Future<Output = ()>>(
        &self,
        progress: impl Fn(Phase) -> Progress,
    ) -> Result<Channel, Failure> {
        #[cfg(test)]
        if let Some(helper) = &self.helper {
            return Channel::spawn(Command::new(helper));
        }
        #[cfg(windows)]
        return driver::open(progress).await;
        #[cfg(unix)]
        {
            progress(Phase::AuthorizingTun).await;
            driver::open().await
        }
    }

    pub async fn start<Progress: Future<Output = ()>>(
        &self,
        proxy: SocketAddr,
        interface: String,
        logs: LogHub,
        context: core_log::Context,
        sender: watch::Sender<Option<Failure>>,
        progress: impl Fn(Phase) -> Progress,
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
        let Channel {
            mut input,
            output,
            child,
        } = self.open(progress).await?;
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
            let mut code = None;
            let finished = if started {
                tokio::select! {
                    _ = process_stop.cancelled() => false,
                    result = &mut reader => {
                        code = result.ok().and_then(Result::ok).flatten();
                        true
                    },
                }
            } else {
                false
            };
            #[cfg(windows)]
            let _ = timeout(Duration::from_secs(1), input.write_u8(0)).await;
            drop(input);
            if let Some(mut child) = child {
                match timeout(Duration::from_secs(3), child.wait()).await {
                    Ok(Ok(status)) => code = status.code(),
                    Ok(Err(_)) => (),
                    Err(_) => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                    }
                }
            }
            if !finished {
                let drain = Duration::from_secs(if cfg!(windows) { 6 } else { 3 });
                match timeout(drain, &mut reader).await {
                    Ok(Ok(Ok(Some(status)))) => code = Some(status),
                    Err(_) => reader.abort(),
                    _ => (),
                }
            }
            let failure = if started
                && !HelperFailure::ALL
                    .iter()
                    .any(|failure| Some(*failure as i32) == code)
            {
                Failure::new(
                    Scope::Client,
                    Stage::TunSetup,
                    Cause::ProcessExited,
                    "TUN capture stopped",
                )
            } else {
                helper_start_failure(code)
            };
            drop(lease);
            sender.send_replace(Some(failure));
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
) -> std::io::Result<Option<i32>> {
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
            return Ok(None);
        }
        if let Some(code) = line.strip_prefix(b"failed ") {
            let code = std::str::from_utf8(code)
                .ok()
                .and_then(|code| code.trim().parse().ok());
            return Ok(code);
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

fn capture_config(port: u16, ipv6: bool, device: &str, dns_interface: Option<&str>) -> Value {
    let mut addresses = vec!["198.19.255.1/30"];
    if ipv6 {
        addresses.push("fd8a:734d:a178::1/126");
    }
    let mut resolver = json!({"type":"local","tag":"host"});
    if let Some(interface) = dns_interface {
        // Keep host DNS lookups from recursing into our DNS rule on macOS.
        resolver["prefer_go"] = json!(true);
        resolver["bind_interface"] = json!(interface);
    }
    json!({
        "log":{"disabled":true},
        "inbounds":[{"type":"tun","tag":"capture","interface_name":device,
            "address":addresses,"mtu":1500,
            "auto_route":false,"dns_mode":"disabled","stack":"gvisor"}],
        "outbounds":[{"type":"socks","tag":"application","server":"127.0.0.1","server_port":port}],
        "route":{"rules":[{"port":[53],"action":"hijack-dns"}],"final":"application"},
        "dns":{"servers":[resolver],"final":"host"}
    })
}

fn exit_code(result: &Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(error) => error
            .downcast_ref::<HelperFailure>()
            .map_or(1, |failure| *failure as i32),
    }
}

pub async fn helper_exit_code() -> i32 {
    #[cfg(unix)]
    if !platform::is_privileged() {
        return 1;
    }
    exit_code(&driver::helper().await)
}

async fn read_setup(input: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<Setup> {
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
        setup.port != 0 && !setup.interface.is_empty(),
        HelperFailure::NetworkPath
    );
    Ok(setup)
}

#[cfg(unix)]
async fn serve(
    uid: u32,
    mut input: impl tokio::io::AsyncRead + Unpin,
    output: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> Result<()> {
    ensure!(uid != 0, "root cannot request a desktop tunnel");
    let executable = Path::new(driver::CAPTURE_CORE);
    if !platform::trusted_system_file(executable) {
        anyhow::bail!(HelperFailure::CaptureBinary);
    }
    let setup = read_setup(&mut input).await?;
    ensure!(
        setup.interface.len() <= 15
            && setup.interface != platform::LOOPBACK_INTERFACE
            && !setup.interface.starts_with('-')
            && setup
                .interface
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')),
        HelperFailure::NetworkPath
    );
    ensure!(
        driver::interface_valid(&setup.interface),
        HelperFailure::NetworkPath
    );
    let _lock = platform::lock_file(driver::LOCK).context(HelperFailure::RouteOwnership)?;
    supervise(
        input,
        output,
        |capture| driver::capture(setup, uid, executable, capture),
        platform::termination_signal()?,
    )
    .await
}

async fn supervise<Run: Future<Output = Result<()>>>(
    mut input: impl tokio::io::AsyncRead + Unpin,
    output: &mut (impl tokio::io::AsyncWrite + Unpin),
    capture: impl FnOnce(CaptureOutput) -> Run,
    term: impl Future<Output = ()>,
) -> Result<()> {
    let logs = LogHub::default();
    let (ready, status) = tokio::sync::oneshot::channel();
    let run = capture(CaptureOutput {
        logs: logs.clone(),
        ready,
    });
    tokio::pin!(run);
    // The capture engine and routing never wait for the backend to consume helper stdout.
    let output = write_capture_logs(logs, status, output);
    tokio::pin!(output);
    tokio::select! {
        result = &mut run => {
            // Collect the last startup or exit diagnostic without delaying routing cleanup.
            let _ = timeout(Duration::from_millis(100),&mut output).await;
            result
        }
        _ = input.read_u8() => Ok(()),
        _ = term => Ok(()),
        result = &mut output => result,
    }
}

async fn write_capture_logs(
    logs: LogHub,
    mut ready: tokio::sync::oneshot::Receiver<()>,
    stdout: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> Result<()> {
    let (_setting, rx) = watch::channel(Some(0));
    let mut subscriber = Subscriber::new(logs, rx);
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

struct CaptureOutput {
    logs: LogHub,
    ready: tokio::sync::oneshot::Sender<()>,
}

type CaptureProcess = (
    tempfile::TempDir,
    tokio::process::Child,
    core_log::Output,
    Origin,
);

fn start_core(executable: &Path, mut config: Value, logs: &LogHub) -> Result<CaptureProcess> {
    let dir = tempfile::tempdir().context(HelperFailure::CaptureStartup)?;
    Core::SingBox.enable_logs(&mut config);
    write_config(dir.path(), &config).context(HelperFailure::CaptureStartup)?;
    let mut command = platform::owned_command(executable);
    #[cfg(unix)]
    command.env_clear();
    let mut core = command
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
        logs,
        origin.clone(),
        Arc::new(std::sync::RwLock::new(Redactor::config(&config))),
    );
    Ok((dir, core, core_output, origin))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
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
                driver::AUTHORIZATION_ERROR,
            ),
            (
                24,
                Cause::StartFailed,
                "the system refused to install the TUN routes",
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
                    |_| async {},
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
        let bin = std::fs::canonicalize(Core::SingBox.executable(Path::new(&dir))).unwrap();
        for config in driver::test_configs() {
            let data = tempfile::tempdir().unwrap();
            write_config(data.path(), &config).unwrap();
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
}
