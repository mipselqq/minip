use crate::{
    adapter::{Core, Listeners, render, render_probes},
    connections::{Connections, Direction, Ingress, Observer, RELAY_LIMIT},
    core_log::{self, LogHub, Origin},
    failure::{Cause, Failure, Scope, Stage},
    profile::Profile,
    redaction::Redactor,
    routing::{Matcher, Policy},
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
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore, watch},
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

pub(crate) const LISTENER_READINESS_LIMIT: Duration = Duration::from_secs(8);
pub(crate) const LISTENER_CHECK_LIMIT: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub struct Runner {
    dir: PathBuf,
    slots: Arc<Semaphore>,
    test_traffic: Arc<AsyncMutex<()>>,
    runtime: Option<PathBuf>,
    logs: LogHub,
    proxy_port: u16,
    background_balancing: bool,
}

impl Runner {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            slots: Arc::new(Semaphore::new(12)),
            test_traffic: Arc::new(AsyncMutex::new(())),
            runtime: None,
            logs: LogHub::default(),
            proxy_port: 0,
            background_balancing: false,
        }
    }

    pub fn with_runtime(mut self, runtime: PathBuf) -> Self {
        self.runtime = Some(runtime);
        self
    }

    pub fn with_proxy_port(mut self, port: u16) -> Self {
        self.proxy_port = port;
        self
    }

    pub(crate) fn with_background_balancing(mut self, enabled: bool) -> Self {
        self.background_balancing = enabled;
        self
    }

    pub(crate) fn background_balancing(&self) -> bool {
        self.background_balancing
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
        let reserved = reserve_ports(self.proxy_port)?;
        let [traffic, gateway] = [local_port(&reserved[0])?, local_port(&reserved[1])?];
        let mut config = render(
            profile,
            core,
            policy,
            Listeners { traffic, gateway },
            self.background_balancing,
        )
        .map_err(|message| {
            Failure::new(Scope::Profile, Stage::Setup, Cause::InvalidInput, message)
        })?;
        if let Some(interface) = interface {
            bind_outbounds(&mut config, core, interface);
        }
        if interface.is_some()
            && policy
                .rules
                .iter()
                .any(|(matcher, _)| matches!(matcher, Matcher::Keyword(_)))
        {
            sniff_captured_traffic(&mut config, core);
        }
        self.launch_core(
            core,
            config,
            [traffic, gateway],
            log_context,
            (),
            Vec::from(reserved),
        )
        .await
    }

    pub(crate) async fn test_lease(&self) -> Arc<OwnedMutexGuard<()>> {
        Arc::new(self.test_traffic.clone().lock_owned().await)
    }

    pub(crate) async fn start_probes(
        &self,
        core: Core,
        profiles: &[&Profile],
        interface: Option<&str>,
        log_context: core_log::Context,
        lease: Arc<OwnedMutexGuard<()>>,
    ) -> Result<ProbeSession, Failure> {
        let reserved = (0..profiles.len())
            .map(|_| loopback_listener(self.proxy_port))
            .collect::<io::Result<Vec<_>>>()
            .map_err(|_| startup("could not reserve probe listeners"))?;
        let ports = reserved
            .iter()
            .map(|listener| listener.local_addr().map(|addr| addr.port()))
            .collect::<io::Result<Vec<_>>>()
            .map_err(|_| startup("could not read probe ports"))?;
        let ends = [
            *ports.first().ok_or_else(|| startup("empty probe group"))?,
            *ports.last().expect("nonempty ports"),
        ];
        let bindings: Vec<_> = profiles
            .iter()
            .copied()
            .zip(ports.iter().copied())
            .collect();
        let mut config =
            render_probes(core, &bindings, self.background_balancing).map_err(|message| {
                Failure::new(Scope::Client, Stage::Setup, Cause::InvalidInput, message)
            })?;
        if let Some(interface) = interface {
            bind_outbounds(&mut config, core, interface);
        }
        let session = self
            .launch_core(core, config, ends, log_context, lease, reserved)
            .await?;
        Ok(ProbeSession {
            session,
            gateways: ports.into_iter().map(addr).collect(),
        })
    }

    async fn launch_core(
        &self,
        core: Core,
        mut config: serde_json::Value,
        [traffic, gateway]: [u16; 2],
        log_context: core_log::Context,
        guard: impl Send + 'static,
        reserved: Vec<StdListener>,
    ) -> Result<Session, Failure> {
        let binary = self.require(core)?;
        let _slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| startup("core runner is unavailable"))?;
        core_log::enable(core, &mut config);
        let redactor = Arc::new(Redactor::config(&config));
        let directory = self
            .runtime
            .as_ref()
            .map_or_else(tempfile::tempdir, tempfile::tempdir_in)
            .map_err(|_| startup("could not create a private core directory"))?;
        write_config(directory.path(), &config)
            .map_err(|_| startup("could not write core configuration"))?;
        drop(reserved);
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
            // A replacement scan can start immediately, but its traffic must
            // wait for the cancelled test process to stop using the link.
            drop(guard);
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
                ready = timeout(LISTENER_CHECK_LIMIT, ready) => {
                    if ready == Ok(true) { return Ok(session); }
                }
            }
            if start.elapsed() >= LISTENER_READINESS_LIMIT {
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
                if let Some(tls) = outbound["streamSettings"].get_mut("tlsSettings")
                    && tls["echConfigList"]
                        .as_str()
                        .is_some_and(|ech| ech.contains("://"))
                {
                    tls["echSockopt"]["interface"] = json!(interface);
                }
            }
        }
        Core::SingBox => config["route"]["default_interface"] = json!(interface),
        Core::Mihomo => config["interface-name"] = json!(interface),
    }
}

fn reserve_ports(proxy_port: u16) -> Result<[StdListener; 2], Failure> {
    let bind = || {
        loopback_listener(proxy_port).map_err(|_| startup("could not allocate local SOCKS ports"))
    };
    Ok([bind()?, bind()?])
}

fn local_port(listener: &StdListener) -> Result<u16, Failure> {
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|_| startup("could not read local SOCKS port"))
}

fn loopback_listener(exclude_port: u16) -> io::Result<StdListener> {
    let listener = StdListener::bind(addr(0))?;
    if listener.local_addr()?.port() == exclude_port {
        return StdListener::bind(addr(0));
    }
    Ok(listener)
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

pub(crate) struct ProbeSession {
    pub session: Session,
    pub gateways: Vec<SocketAddr>,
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
    next_connection: AtomicU64,
}

pub struct Proxy {
    pub endpoint: SocketAddr,
    listener: TcpListener,
    ingress: Ingress,
    stop: CancellationToken,
    limit: Arc<Semaphore>,
}

impl Proxy {
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        if !addr.ip().is_loopback() {
            return Err(io::Error::other("proxy must listen on loopback"));
        }
        Self::new(TcpListener::bind(addr).await?, Ingress::Proxy)
    }

    pub fn relay(proxy_port: u16) -> io::Result<Self> {
        let listener = loopback_listener(proxy_port)?;
        listener.set_nonblocking(true)?;
        Self::new(TcpListener::from_std(listener)?, Ingress::Tun)
    }

    fn new(listener: TcpListener, ingress: Ingress) -> io::Result<Self> {
        let endpoint = listener.local_addr()?;
        Ok(Self {
            endpoint,
            listener,
            ingress,
            stop: CancellationToken::new(),
            limit: Arc::new(Semaphore::new(RELAY_LIMIT)),
        })
    }

    pub async fn accept(&self) -> io::Result<TcpStream> {
        self.listener.accept().await.map(|(stream, _)| stream)
    }

    pub(crate) fn forward(
        &self,
        mut stream: TcpStream,
        session: &Session,
        traffic: Arc<Traffic>,
        observation: Option<Arc<Connections>>,
    ) {
        let Ok(slot) = self.limit.clone().try_acquire_owned() else {
            return;
        };
        let address = session.traffic;
        let lifetime = session.lifetime();
        let stop = self.stop.clone();
        let ingress = self.ingress;
        tokio::spawn(async move {
            let _slot = slot;
            tokio::select! {
                biased;
                _ = stop.cancelled() => {}
                _ = lifetime.cancelled() => {}
                _ = async {
                    let mut core = TcpStream::connect(address).await?;
                    let (mut client_read, mut client_write) = stream.split();
                    let (mut core_read, mut core_write) = core.split();
                    let observer = Mutex::new(observation.as_deref()
                        .filter(|registry| !registry.paused())
                        .map(|registry| Observer::new(registry, ingress, &stop, &traffic.next_connection)));
                    let forwarded = |direction, total: &AtomicU64, bytes: &[u8]| {
                        total.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        if let Some(registry) = &observation {
                            let mut observer = observer.lock().expect("SOCKS observer");
                            if registry.paused() {
                                observer.take();
                            } else if let Some(observer) = observer.as_mut() {
                                observer.forwarded(direction, bytes);
                            }
                        }
                    };
                    tokio::try_join!(
                        counted(&mut client_read, &mut core_write, |bytes| forwarded(Direction::Tx, &traffic.tx, bytes)),
                        counted(&mut core_read, &mut client_write, |bytes| forwarded(Direction::Rx, &traffic.rx, bytes))
                    )
                } => {}
            }
        });
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn counted(
    read: &mut (impl tokio::io::AsyncRead + Unpin),
    write: &mut (impl tokio::io::AsyncWrite + Unpin),
    forwarded: impl Fn(&[u8]),
) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let size = read.read(&mut buffer).await?;
        if size == 0 {
            return write.shutdown().await;
        }
        let mut remaining = &buffer[..size];
        while !remaining.is_empty() {
            let sent = write.write(remaining).await?;
            if sent == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            forwarded(&remaining[..sent]);
            remaining = &remaining[sent..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core_log::Source, http, profile::parse_link};

    async fn probe_upstream(reply: u8) -> (SocketAddr, tokio::task::JoinHandle<io::Result<()>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            assert_eq!(socket.read_u8().await?, 5);
            let methods = socket.read_u8().await? as usize;
            socket.read_exact(&mut vec![0; methods]).await?;
            socket.write_all(&[5, 0]).await?;
            let mut request = [0; 10];
            socket.read_exact(&mut request).await?;
            assert_eq!(request[..4], [5, 1, 0, 1]);
            assert_eq!(request[4..8], [192, 0, 2, 1]);
            socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                headers.push(socket.read_u8().await?);
            }
            assert!(headers.starts_with(b"GET "));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n")
                .await?;
            socket.write_u8(reply).await
        });
        (address, task)
    }

    #[tokio::test]
    async fn shared_test_cores_route_concurrent_gets_to_the_selected_outbounds() {
        let Some(dir) = std::env::var_os("MINIP_TEST_CORE_DIR") else {
            return;
        };
        let runner = Runner::new(std::fs::canonicalize(dir).unwrap());
        for core in Core::ALL {
            let (left, left_upstream) = probe_upstream(b'a').await;
            let (right, right_upstream) = probe_upstream(b'b').await;
            let left = parse_link(&format!("socks5://{left}")).unwrap();
            let right = parse_link(&format!("socks5://{right}")).unwrap();
            let lease = runner.test_lease().await;
            let pool = runner
                .start_probes(
                    core,
                    &[&left, &right],
                    None,
                    core_log::Context {
                        source: Source::Test,
                        session: None,
                        operation: Some(1),
                        profile: None,
                    },
                    lease,
                )
                .await
                .unwrap();
            let get = |gateway| async move {
                let client = http::client(Some(gateway), None).unwrap();
                client
                    .get("http://192.0.2.1/")
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap()
            };
            let (first, second) = timeout(Duration::from_secs(3), async {
                tokio::join!(get(pool.gateways[0]), get(pool.gateways[1]))
            })
            .await
            .unwrap();
            assert_eq!((first.as_str(), second.as_str()), ("a", "b"), "{core:?}");
            left_upstream.await.unwrap().unwrap();
            right_upstream.await.unwrap().unwrap();
        }
    }
}
