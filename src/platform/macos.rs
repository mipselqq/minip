use super::Network;
use crate::profile::digest;
use serde::Deserialize;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::watch,
    time::{sleep, timeout},
};

pub const LOOPBACK_INTERFACE: &str = "lo0";

pub(crate) fn reopenable_stdout() -> io::Result<(Stdio, tokio::net::UnixStream)> {
    let (reader, writer) = std::os::unix::net::UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let stdout = std::os::fd::OwnedFd::from(writer);
    Ok((stdout.into(), tokio::net::UnixStream::from_std(reader)?))
}

pub fn auxiliary_process() -> Option<i32> {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--supervise-core")
        .then(|| supervise_core().unwrap_or(1))
}

pub fn core_dir(executable: &Path) -> PathBuf {
    let bin = executable.parent().expect("backend executable directory");
    if bin.ends_with("Contents/MacOS") {
        bin.with_file_name("Helpers")
    } else {
        bin.join("cores")
    }
}

pub(crate) fn happ_os_version() -> String {
    // Preserve the subscription compatibility preset on non-Linux hosts.
    "Linux".into()
}

#[derive(Clone, Default)]
pub struct CoreLauncher(Option<PathBuf>);

impl CoreLauncher {
    pub fn for_backend(backend: PathBuf) -> Self {
        Self(Some(backend))
    }

    pub(crate) fn command(&self, binary: &Path) -> Command {
        if let Some(backend) = &self.0 {
            let mut command = Command::new(backend);
            command
                .arg("--supervise-core")
                .arg(binary)
                .stdin(Stdio::piped());
            return command;
        }
        let mut command = owned_command(binary);
        command.stdin(Stdio::null());
        command
    }
}

pub(crate) fn owned_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.kill_on_drop(true);
    command
}

fn exit_code_without_reaping(pid: nix::unistd::Pid) -> io::Result<Option<i32>> {
    use nix::libc;
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid.as_raw() as libc::id_t,
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok((info.si_pid == pid.as_raw()).then_some(info.si_code))
}

pub(super) async fn cleanup_before_reap(child: &tokio::process::Child) -> io::Result<()> {
    use nix::{
        errno::Errno,
        sys::signal::{Signal, killpg},
        unistd::Pid,
    };
    use tokio::signal::unix::{SignalKind, signal};

    let Some(id) = child.id() else {
        return Ok(());
    };
    let leader = Pid::from_raw(id as i32);
    let mut exits = signal(SignalKind::child())?;
    loop {
        match exit_code_without_reaping(leader) {
            Ok(Some(nix::libc::CLD_EXITED)) => return Ok(()),
            Ok(Some(_)) => break,
            Ok(None) => {
                exits
                    .recv()
                    .await
                    .ok_or_else(|| io::Error::other("SIGCHLD stream closed"))?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    match killpg(leader, Signal::SIGKILL) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

// Darwin has no PR_SET_PDEATHSIG. The backend holds an exclusive pipe
// lease while a core is active. EOF handles cancellation and SIGKILL alike.
// Waiting on our own child avoids looking up or killing a recycled PID.
#[tokio::main(flavor = "current_thread")]
async fn supervise_core() -> anyhow::Result<i32> {
    use anyhow::Context;
    use std::os::fd::AsFd;
    use tokio::{io::AsyncReadExt, net::unix::pipe::Receiver};
    nix::unistd::setsid()?;
    let mut args = std::env::args_os().skip(2);
    let mut lease = Receiver::from_owned_fd(io::stdin().as_fd().try_clone_to_owned()?)?;
    let mut child = Command::new(args.next().context("missing core")?)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    tokio::select! {
        _ = lease.read_u8() => {
            child.kill().await?;
            Ok(0)
        }
        status = child.wait() => Ok(status?.code().unwrap_or(1)),
    }
}

// Long state paths can exceed Darwin's Unix socket path limit.
pub(crate) struct ControllerSocket {
    _directory: tempfile::TempDir,
    path: PathBuf,
}

impl ControllerSocket {
    pub(crate) fn open(_directory: &Path) -> io::Result<Self> {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};
        let directory = tempfile::Builder::new()
            .prefix("minip-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        Ok(Self {
            path: directory.path().join("routing.sock"),
            _directory: directory,
        })
    }

    pub(crate) fn listen_path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn client_path(&self) -> PathBuf {
        self.path.clone()
    }
}

fn library() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is unset"))?;
    Ok(PathBuf::from(home).join("Library"))
}

pub fn state_dir() -> io::Result<PathBuf> {
    Ok(library()?.join("Application Support/minip"))
}

pub fn autostart(enabled: bool) -> io::Result<()> {
    let dir = library()?.join("LaunchAgents");
    let path = dir.join("org.minip.login.plist");
    if !enabled {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let gui = std::env::current_exe()?.with_file_name("minip");
    let gui = gui
        .to_str()
        .ok_or_else(|| io::Error::other("invalid GUI path"))?
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    std::fs::create_dir_all(&dir)?;
    let mut entry = tempfile::NamedTempFile::new_in(&dir)?;
    writeln!(
        entry,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>org.minip.login</string>
<key>ProgramArguments</key><array><string>{gui}</string><string>--tray</string></array>
<key>LimitLoadToSessionType</key><string>Aqua</string>
<key>RunAtLoad</key><true/>
</dict></plist>"#
    )?;
    entry.as_file().sync_all()?;
    entry.persist(path)?;
    Ok(())
}

#[derive(Default, Deserialize)]
struct PathUpdate {
    interface: Option<String>,
    identity: Vec<String>,
    #[serde(default)]
    routes: Vec<String>,
    suspended: bool,
    metered: bool,
}

impl From<&PathUpdate> for Network {
    fn from(path: &PathUpdate) -> Self {
        Self {
            key: digest(&serde_json::to_vec(&path.identity).expect("network identity")),
            interface: path.interface.clone(),
            suspended: path.suspended,
            metered: path.metered,
            generation: 0,
        }
    }
}

// Plain cargo builds and a temporarily unavailable native monitor still need
// an initial path. Look up the default, never a destination inside our split routes.
async fn default_route(family: &str) -> io::Result<Option<(String, String)>> {
    let mut command = Command::new("/sbin/route");
    let output = command
        .args(["-n", "get", family, "default"])
        .kill_on_drop(true)
        .output();
    let output = timeout(Duration::from_secs(2), output).await??;
    if !output.status.success() {
        return Err(io::Error::other("default route lookup failed"));
    }
    parse_default_route(
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

fn parse_default_route(text: &str, error: &str) -> io::Result<Option<(String, String)>> {
    if error.trim_end().ends_with(": not in table") {
        return Ok(None);
    }
    if !error.is_empty() {
        return Err(io::Error::other("could not read the routing table"));
    }
    let field = |key| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(str::trim)
    };
    let device = field("interface:")
        .filter(|name| !name.is_empty())
        .ok_or_else(|| io::Error::other("missing default interface"))?;
    if device == LOOPBACK_INTERFACE || device.starts_with("utun") {
        return Ok(None);
    }
    let gateway = field("gateway:")
        .unwrap_or_default()
        .split('%')
        .next()
        .unwrap_or_default();
    Ok(Some((device.into(), gateway.into())))
}

fn fallback(
    native: Option<&PathUpdate>,
    ipv4: Option<(String, String)>,
    ipv6: Option<(String, String)>,
) -> Network {
    let mut update = PathUpdate {
        suspended: native.is_some_and(|path| path.suspended),
        metered: true,
        ..PathUpdate::default()
    };
    for (family, route) in [("IPv4", ipv4), ("IPv6", ipv6)] {
        if let Some((device, gateway)) = route {
            update.interface.get_or_insert_with(|| device.clone());
            update.identity.extend([family.into(), device, gateway]);
        }
    }
    if let Some(path) = native
        && path.interface == update.interface
        && (path.routes.is_empty() || path.routes == update.identity)
    {
        return path.into();
    }
    Network::from(&update)
}

async fn probe(native: Option<&PathUpdate>) -> io::Result<Network> {
    let (ipv4, ipv6) = tokio::try_join!(default_route("-inet"), default_route("-inet6"))?;
    Ok(fallback(native, ipv4, ipv6))
}

pub async fn snapshot() -> Network {
    probe(None).await.unwrap_or_default()
}

fn publish(sender: &watch::Sender<Network>, mut next: Network) {
    sender.send_if_modified(|previous| {
        next.generation = previous.generation;
        // Deliver the first observation even when the network is down.
        if previous.generation > 0 && *previous == next {
            return false;
        }
        next.generation += 1;
        *previous = next;
        true
    });
}

async fn observe(
    sender: &watch::Sender<Network>,
    native: &mut Option<PathUpdate>,
) -> io::Result<()> {
    let program = std::env::current_exe()?.with_file_name("minip-network");
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().expect("network stdout")).lines();
    let mut line = timeout(Duration::from_secs(5), lines.next_line()).await??;
    while let Some(text) = line {
        let update: PathUpdate = serde_json::from_str(&text)?;
        publish(sender, Network::from(&update));
        *native = Some(update);
        line = lines.next_line().await?;
    }
    Ok(())
}

pub async fn monitor() -> (watch::Receiver<Network>, tokio::task::JoinHandle<()>) {
    let (sender, mut receiver) = watch::channel(Network::default());
    let task = tokio::spawn(async move {
        let mut native = None;
        loop {
            let _ = observe(&sender, &mut native).await;
            match probe(native.as_ref()).await {
                Ok(path) => publish(&sender, path),
                Err(_) if sender.borrow().generation == 0 => publish(&sender, Network::default()),
                Err(_) => (),
            }
            sleep(Duration::from_secs(30)).await;
        }
    });
    let _ = receiver.changed().await;
    (receiver, task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn supervisor_crash_closes_only_its_groups_pipes() {
        use crate::platform::CoreChild;
        use std::os::unix::process::ExitStatusExt;
        use tokio::io::AsyncReadExt;

        let mut unrelated = Command::new("/bin/sleep")
            .arg("20")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut supervisor = Command::new("/bin/sh")
            .args(["-c", "/bin/sleep 20 & echo started; kill -KILL $$"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = supervisor.stdout.take().unwrap();
        let mut owner = CoreChild::new(supervisor);
        timeout(Duration::from_secs(5), async {
            let status = owner.wait().await.unwrap();
            assert_eq!(status.signal(), Some(nix::libc::SIGKILL));
            let mut text = String::new();
            output.read_to_string(&mut text).await.unwrap();
            assert_eq!(text, "started\n");
            assert!(unrelated.try_wait().unwrap().is_none());
        })
        .await
        .unwrap();
        unrelated.kill().await.unwrap();
    }

    #[test]
    fn cores_follow_the_installation_and_keep_the_development_layout() {
        let bundle = Path::new("/Applications/minip.app/Contents");
        assert_eq!(
            core_dir(&bundle.join("MacOS/minip-backend")),
            bundle.join("Helpers")
        );
        assert_eq!(
            core_dir(Path::new("/tmp/debug/minip-backend")),
            Path::new("/tmp/debug/cores")
        );
    }

    #[test]
    fn controller_socket_owner_releases_only_its_short_directory() {
        let long = PathBuf::from("a".repeat(150));
        let one = ControllerSocket::open(&long).unwrap();
        let other = ControllerSocket::open(&long).unwrap();
        let path = one.client_path();
        assert_eq!(path, one.listen_path());
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        drop(one);
        assert!(!path.exists());
        assert!(other.listen_path().parent().unwrap().is_dir());
    }

    #[test]
    fn route_lookup_errors_are_not_network_changes() {
        assert!(parse_default_route("", "route: routing table overflow").is_err());
        assert!(parse_default_route("", "").is_err());
        assert_eq!(
            parse_default_route("", "route: writing to routing socket: not in table\n").unwrap(),
            None
        );
        assert_eq!(
            parse_default_route("gateway: fe80::1%en0\n  interface: en0\n", "").unwrap(),
            Some(("en0".into(), "fe80::1".into()))
        );
    }

    #[test]
    fn degraded_observation_keeps_native_scope_and_limits() {
        let (sender, _) = watch::channel(Network::default());
        let native = PathUpdate {
            interface: Some("en0".into()),
            identity: vec!["native".into()],
            routes: vec!["IPv4".into(), "en0".into(), "192.0.2.1".into()],
            metered: true,
            suspended: true,
        };
        let route = Some(("en0".into(), "192.0.2.1".into()));
        let original = Network::from(&native);
        publish(&sender, original.clone());
        publish(&sender, fallback(Some(&native), route.clone(), None));
        assert_eq!(sender.borrow().generation, 1);
        assert_eq!(sender.borrow().key, original.key);
        assert!(sender.borrow().metered && sender.borrow().suspended);
        let changed = fallback(
            Some(&native),
            Some(("en0".into(), "192.0.2.2".into())),
            None,
        );
        assert_ne!(changed.key, original.key);
        assert!(changed.suspended && changed.metered);
        let initial = fallback(None, route.clone(), None);
        assert!(initial.online() && initial.metered);
        let dual = fallback(Some(&native), route, Some(("en1".into(), "fe80::1".into())));
        assert_eq!(dual.interface, initial.interface);
        assert_ne!(dual.key, initial.key);
        assert_ne!(dual.key, original.key);
    }

    #[test]
    fn wake_invalidates_an_unchanged_network_once() {
        let (sender, _) = watch::channel(Network::default());
        let path = Network::from(&PathUpdate {
            interface: Some("en0".into()),
            identity: vec!["en0".into(), "service".into()],
            routes: Vec::new(),
            suspended: false,
            metered: true,
        });
        publish(&sender, path.clone());
        publish(&sender, path.clone());
        assert_eq!(sender.borrow().generation, 1);
        publish(
            &sender,
            Network {
                suspended: true,
                ..path.clone()
            },
        );
        assert!(!sender.borrow().online());
        publish(&sender, path.clone());
        assert_eq!(sender.borrow().generation, 3);
        assert!(sender.borrow().online());
        assert_eq!(sender.borrow().key, path.key);
    }
}
