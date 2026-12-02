use crate::{
    adapter::{Core, Listeners, render},
    core_log::{self, LogHub, Origin, Redactor},
    failure::{Cause, Failure, Scope, Stage},
    profile::Profile,
    routing::Policy,
};
use nix::{
    sys::{prctl, signal::Signal},
    unistd::{getpid, getppid},
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, TcpListener as StdListener},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{Semaphore, watch},
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Runner {
    dir: PathBuf,
    slots: Arc<Semaphore>,
    runtime: Option<PathBuf>,
    logs: LogHub,
}

impl Runner {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            slots: Arc::new(Semaphore::new(12)),
            runtime: None,
            logs: LogHub::default(),
        }
    }

    pub fn with_runtime(mut self, runtime: PathBuf) -> Self {
        self.runtime = Some(runtime);
        self
    }

    pub fn logs(&self) -> LogHub {
        self.logs.clone()
    }

    pub fn require(&self, core: Core) -> Result<PathBuf, Failure> {
        let path = self.dir.join(core.binary());
        if !path.is_file() {
            return Err(Failure::new(
                Scope::Client,
                Stage::CoreStartup,
                Cause::MissingCore,
                format!("{} executable is unavailable", core.binary()),
            ));
        }
        Ok(path)
    }

    pub async fn start(
        &self,
        profile: &Profile,
        core: Core,
        policy: &Policy,
        interface: Option<&str>,
        log_context: core_log::Context,
    ) -> Result<Session, Failure> {
        let binary = self.require(core)?;
        let _slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| startup("core runner is unavailable"))?;
        let (traffic, gateway) = reserve_ports()?;
        let mut config =
            render(profile, core, policy, Listeners { traffic, gateway }).map_err(|message| {
                Failure::new(Scope::Profile, Stage::Setup, Cause::InvalidInput, message)
            })?;
        core_log::enable(core, &mut config);
        let redactor = Arc::new(Redactor::config(&config));
        if let Some(interface) = interface {
            bind_outbounds(&mut config, core, interface);
        }
        if interface.is_some() && !policy.rules.is_empty() {
            sniff_captured_traffic(&mut config, core);
        }
        let directory = self
            .runtime
            .as_ref()
            .map_or_else(tempfile::tempdir, tempfile::tempdir_in)
            .map_err(|_| startup("could not create a private core directory"))?;
        write_config(directory.path(), &config)
            .map_err(|_| startup("could not write core configuration"))?;
        let mut child = owned_command(&binary)
            .current_dir(directory.path())
            .args(core.arguments(false))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| startup(format!("could not launch {}", core.binary())))?;
        let output = core_log::Output::capture(
            &mut child,
            &self.logs,
            Origin::new(core, log_context),
            redactor,
        );
        let (done_sender, done_receiver) = watch::channel(None);
        let stop = CancellationToken::new();
        let process_stop = stop.clone();
        let pid = child.id();
        tokio::spawn(async move {
            let failure = tokio::select! {
                biased;
                _ = process_stop.cancelled() => {
                    let _ = child.kill().await;
                    Failure::interrupted()
                }
                status = child.wait() => {
                    let message = status.map(|status| format!("{} exited ({status})", core.binary()))
                        .unwrap_or_else(|_| format!("could not wait for {}", core.binary()));
                    Failure::new(Scope::Client, Stage::CoreProcess, Cause::ProcessExited, message)
                }
            };
            done_sender.send_replace(Some(failure));
            process_stop.cancel();
            drop(directory);
            drop(_slot);
            output.finish().await;
        });
        let session = Session {
            core,
            pid,
            traffic: addr(traffic),
            gateway: addr(gateway),
            done: done_receiver,
            stop,
        };
        let start = Instant::now();
        loop {
            let ready =
                async { socks_ready(session.gateway).await && socks_ready(session.traffic).await };
            tokio::select! {
                biased;
                error = session.ended() => return Err(startup(error.message)),
                ready = timeout(Duration::from_millis(300), ready) => {
                    if ready == Ok(true) { return Ok(session); }
                }
            }
            if start.elapsed() >= Duration::from_secs(8) {
                return Err(startup(format!(
                    "{} did not open its local SOCKS listeners",
                    core.binary()
                )));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
}

fn sniff_captured_traffic(config: &mut serde_json::Value, core: Core) {
    use serde_json::json;
    match core {
        Core::Xray => {
            config["inbounds"][0]["sniffing"] =
                json!({"enabled":true,"routeOnly":true,"destOverride":["http","tls","quic"]})
        }
        Core::SingBox => config["route"]["rules"]
            .as_array_mut()
            .expect("sing-box rules")
            .insert(
                0,
                json!({"inbound":["traffic"],"action":"sniff","sniffer":["http","tls","quic"]}),
            ),
        Core::Mihomo => {
            config["sniffer"] = json!({
                "enable":true,"parse-pure-ip":true,"override-destination":false,
                "sniff":{"HTTP":{"ports":["1-65535"]},"TLS":{"ports":["1-65535"]},"QUIC":{"ports":["1-65535"]}}
            })
        }
    }
}

fn bind_outbounds(config: &mut serde_json::Value, core: Core, interface: &str) {
    use serde_json::json;
    match core {
        Core::Xray => {
            for outbound in config["outbounds"].as_array_mut().expect("Xray outbounds") {
                if outbound["streamSettings"].is_null() {
                    outbound["streamSettings"] = json!({});
                }
                if outbound["streamSettings"]["sockopt"].is_null() {
                    outbound["streamSettings"]["sockopt"] = json!({});
                }
                outbound["streamSettings"]["sockopt"]["interface"] = json!(interface);
            }
        }
        Core::SingBox => config["route"]["default_interface"] = json!(interface),
        Core::Mihomo => config["interface-name"] = json!(interface),
    }
}

fn reserve_ports() -> Result<(u16, u16), Failure> {
    let bind =
        || StdListener::bind(addr(0)).map_err(|_| startup("could not allocate local SOCKS ports"));
    let first = bind()?;
    let second = bind()?;
    let port = |listener: &StdListener| {
        listener
            .local_addr()
            .map(|addr| addr.port())
            .map_err(|_| startup("could not read local SOCKS port"))
    };
    Ok((port(&first)?, port(&second)?))
}

fn addr(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

fn startup(message: impl Into<String>) -> Failure {
    Failure::new(
        Scope::Client,
        Stage::CoreStartup,
        Cause::StartFailed,
        message,
    )
}

pub fn write_config(dir: &Path, config: &serde_json::Value) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("config.json"))?;
    serde_json::to_writer(file, config).map_err(io::Error::other)
}

pub fn owned_command(path: &Path) -> Command {
    let mut command = std::process::Command::new(path);
    let parent = getpid();
    // Only async-signal-safe syscalls run here between fork and exec.
    unsafe {
        command.pre_exec(move || {
            prctl::set_pdeathsig(Signal::SIGKILL)?;
            if getppid() != parent {
                return Err(io::Error::from_raw_os_error(nix::libc::ESRCH));
            }
            Ok(())
        });
    }
    let mut command = Command::from(command);
    command.kill_on_drop(true);
    command
}

async fn socks_ready(address: SocketAddr) -> bool {
    async {
        let mut stream = TcpStream::connect(address).await.ok()?;
        stream.write_all(&[5, 1, 0]).await.ok()?;
        let mut response = [0; 2];
        stream.read_exact(&mut response).await.ok()?;
        Some(response == [5, 0])
    }
    .await
    .unwrap_or(false)
}

pub struct Session {
    pub core: Core,
    pub pid: Option<u32>,
    pub traffic: SocketAddr,
    pub gateway: SocketAddr,
    done: watch::Receiver<Option<Failure>>,
    stop: CancellationToken,
}

impl Session {
    pub fn lifetime(&self) -> CancellationToken {
        self.stop.clone()
    }

    pub fn stopped(&self) -> bool {
        self.stop.is_cancelled() || self.done.borrow().is_some()
    }

    pub async fn ended(&self) -> Failure {
        let mut done = self.done.clone();
        if done.wait_for(Option::is_some).await.is_err() {
            return Failure::interrupted();
        }
        done.borrow().clone().unwrap_or_else(Failure::interrupted)
    }

    pub fn death(&self) -> watch::Receiver<Option<Failure>> {
        self.done.clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[derive(Default)]
pub struct Traffic {
    pub rx: AtomicU64,
    pub tx: AtomicU64,
}

#[derive(Clone)]
pub struct Forward {
    pub addr: SocketAddr,
    pub lifetime: CancellationToken,
    pub traffic: Arc<Traffic>,
}

pub struct Proxy {
    pub endpoint: SocketAddr,
    pub target: watch::Sender<Option<Forward>>,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        if !addr.ip().is_loopback() {
            return Err(io::Error::other("proxy must listen on loopback"));
        }
        let listener = TcpListener::bind(addr).await?;
        let endpoint = listener.local_addr()?;
        let (target, receiver) = watch::channel(None::<Forward>);
        let task = tokio::spawn(async move {
            let limit = Arc::new(Semaphore::new(512));
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let forward = receiver.borrow().clone();
                if let Some(forward) = forward
                    && let Ok(slot) = limit.clone().try_acquire_owned()
                {
                    tokio::spawn(async move {
                        let _slot = slot;
                        tokio::select! {
                            _ = forward.lifetime.cancelled() => {}
                            _ = async {
                                let mut core = TcpStream::connect(forward.addr).await?;
                                let (mut user_read, mut user_write) = stream.split();
                                let (mut core_read, mut core_write) = core.split();
                                tokio::try_join!(
                                    counted(&mut user_read, &mut core_write, &forward.traffic.tx),
                                    counted(&mut core_read, &mut user_write, &forward.traffic.rx)
                                )
                            } => {}
                        }
                    });
                }
            }
        });
        Ok(Self {
            endpoint,
            target,
            task,
        })
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn counted(
    read: &mut (impl tokio::io::AsyncRead + Unpin),
    write: &mut (impl tokio::io::AsyncWrite + Unpin),
    total: &AtomicU64,
) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let size = read.read(&mut buffer).await?;
        if size == 0 {
            return write.shutdown().await;
        }
        write.write_all(&buffer[..size]).await?;
        total.fetch_add(size as u64, Ordering::Relaxed);
    }
}
