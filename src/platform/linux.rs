use super::Network;
use crate::profile::digest;
use serde_json::Value;
use std::{
    fs::File,
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::watch,
};

pub const LOOPBACK_INTERFACE: &str = "lo";

pub(crate) fn reopenable_stdout() -> io::Result<(Stdio, tokio::net::unix::pipe::Receiver)> {
    let (writer, reader) = tokio::net::unix::pipe::pipe()?;
    Ok((writer.into_blocking_fd()?.into(), reader))
}

pub fn auxiliary_process() -> Option<i32> {
    None
}

pub fn core_dir(executable: &Path) -> PathBuf {
    executable.with_file_name("cores")
}

pub(crate) fn happ_os_version() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|os| os.trim().to_owned())
        .unwrap_or_else(|_| "Linux".into())
}

#[derive(Clone, Default)]
pub struct CoreLauncher;

impl CoreLauncher {
    pub fn for_backend(_backend: PathBuf) -> Self {
        Self
    }

    pub(crate) fn command(&self, binary: &Path) -> Command {
        let mut command = owned_command(binary);
        command.stdin(Stdio::null());
        command
    }
}

pub(crate) fn owned_command(path: &Path) -> Command {
    use nix::{
        sys::{prctl, signal::Signal},
        unistd::{getpid, getppid},
    };
    let mut command = Command::new(path);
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
    command.kill_on_drop(true);
    command
}

// Keep the directory descriptor alive while the client uses its short alias.
pub(crate) struct ControllerSocket(File);

impl ControllerSocket {
    pub(crate) fn open(directory: &Path) -> io::Result<Self> {
        File::open(directory).map(Self)
    }

    pub(crate) fn listen_path(&self) -> &Path {
        Path::new("/proc/self/cwd/routing.sock")
    }

    pub(crate) fn client_path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}/routing.sock", self.0.as_raw_fd()))
    }
}

pub async fn snapshot() -> Network {
    let v4 = ip_json(&["-j", "route", "show", "table", "main", "default"]);
    let v6 = ip_json(&["-j", "-6", "route", "show", "table", "main", "default"]);
    let addr = ip_json(&["-j", "address", "show", "scope", "global"]);
    let (v4, v6, addr) = tokio::join!(v4, v6, addr);
    let interface = preferred_interface(&v4, &addr, allows_asymmetric_ipv4)
        .or_else(|| preferred_interface(&v6, &addr, |_| true))
        .map(str::to_owned);
    let path: Vec<_> = v4
        .iter()
        .chain(&v6)
        .filter(|route| route["dev"].as_str() == interface.as_deref())
        .map(|route| (&route["gateway"], &route["prefsrc"], &route["metric"]))
        .collect();
    let addresses: Vec<_> = addr
        .iter()
        .filter(|item| item["ifname"].as_str() == interface.as_deref())
        .flat_map(|item| item["addr_info"].as_array().into_iter().flatten())
        .filter(|item| item["temporary"] != true)
        .map(|item| (&item["local"], &item["prefixlen"]))
        .collect();
    let (connection, access_point, metered) = if let Some(interface) = &interface {
        network_details(interface).await
    } else {
        (String::new(), String::new(), false)
    };
    let machine = std::fs::read_to_string("/etc/machine-id").unwrap_or_default();
    let key = digest(
        &serde_json::to_vec(&(
            machine,
            &interface,
            path,
            addresses,
            connection,
            access_point,
        ))
        .expect("network identity"),
    );
    Network {
        key,
        interface,
        metered,
        ..Network::default()
    }
}

fn has_flag(item: &Value, flag: &str) -> bool {
    item["flags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|value| value == flag))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkKind {
    Ethernet,
    Wifi,
    Other,
}

fn link_kind(dev: &str, link: Option<&Value>) -> LinkKind {
    // Wi-Fi also reports link_type "ether". Check Linux wireless markers
    // before treating a physical device (including a USB adapter) as wired.
    let path = Path::new("/sys/class/net").join(dev);
    if path.join("phy80211").exists() || path.join("wireless").exists() || dev.starts_with("wl") {
        LinkKind::Wifi
    } else if link.is_some_and(|link| link["link_type"] == "ether")
        && (path.join("device").exists() || dev.starts_with("en") || dev.starts_with("eth"))
    {
        LinkKind::Ethernet
    } else {
        LinkKind::Other
    }
}

fn allows_asymmetric_ipv4(dev: &str) -> bool {
    // Strict reverse-path filtering drops replies on Ethernet when Linux
    // would route back to the sender over Wi-Fi. Respect the host setting.
    let mode = |name| {
        std::fs::read_to_string(format!("/proc/sys/net/ipv4/conf/{name}/rp_filter"))
            .ok()?
            .trim()
            .parse::<u8>()
            .ok()
    };
    mode("all").max(mode(dev)) != Some(1)
}

fn preferred_interface<'a>(
    routes: &'a [Value],
    links: &[Value],
    can_override: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    let candidates = routes.iter().filter_map(|route| {
        let dev = route["dev"].as_str()?;
        if dev == LOOPBACK_INTERFACE
            || dev.starts_with("miniptun")
            || has_flag(route, "linkdown")
            || has_flag(route, "dead")
        {
            return None;
        }
        let link = links.iter().find(|link| link["ifname"] == dev);
        if link.is_some_and(|link| link["operstate"] == "DOWN" || has_flag(link, "NO-CARRIER")) {
            return None;
        }
        Some((route["metric"].as_u64().unwrap_or(0), dev, link))
    });
    let (_, default, link) = candidates.clone().min_by_key(|&(metric, ..)| metric)?;
    // Only override a Wi-Fi default. Leave other host routing choices intact.
    if link_kind(default, link) == LinkKind::Wifi
        && let Some((_, wired, _)) = candidates
            .filter(|&(_, dev, link)| {
                link_kind(dev, link) == LinkKind::Ethernet && can_override(dev)
            })
            .min_by_key(|&(metric, ..)| metric)
    {
        return Some(wired);
    }
    Some(default)
}

async fn network_details(interface: &str) -> (String, String, bool) {
    let args = [
        "-g",
        "GENERAL.CON-UUID,GENERAL.METERED",
        "device",
        "show",
        interface,
    ];
    let wifi_args = ["dev", interface, "link"];
    let details = platform_output("/usr/bin/nmcli", &args);
    let wifi = platform_output("/usr/bin/iw", &wifi_args);
    let (details, wifi) = tokio::join!(details, wifi);
    let mut fields = details.lines();
    let connection = fields.next().unwrap_or_default().into();
    let metered = fields.next().is_some_and(|field| field.starts_with("yes"));
    let access_point = wifi
        .lines()
        .find_map(|line| line.strip_prefix("Connected to "))
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or_default()
        .to_owned();
    (connection, access_point, metered)
}

async fn platform_output(program: &str, args: &[&str]) -> String {
    let mut command = owned_command(Path::new(program));
    let stdout = command_stdout(command.args(args).env("LC_ALL", "C")).await;
    String::from_utf8(stdout).unwrap_or_default()
}

async fn ip_json(args: &[&str]) -> Vec<Value> {
    let stdout = command_stdout(owned_command(Path::new("/usr/bin/ip")).args(args)).await;
    serde_json::from_slice(&stdout).unwrap_or_default()
}

async fn command_stdout(command: &mut Command) -> Vec<u8> {
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        command.stderr(Stdio::null()).output(),
    )
    .await;
    result
        .ok()
        .and_then(Result::ok)
        .filter(|output| output.status.success())
        .map(|output| output.stdout)
        .unwrap_or_default()
}

pub async fn monitor() -> (watch::Receiver<Network>, tokio::task::JoinHandle<()>) {
    let (sender, receiver) = watch::channel(snapshot().await);
    let task = tokio::spawn(async move {
        let changes = |program: &str, args: &[&str]| {
            owned_command(Path::new(program))
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        };
        let mut ip = changes("/usr/bin/ip", &["monitor", "link", "address", "route"]);
        let mut sleep = changes(
            "/usr/bin/busctl",
            &[
                "--system",
                "--match=type='signal',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
                "monitor",
            ],
        );
        let mut ip_lines = ip
            .as_mut()
            .and_then(|child| child.stdout.take())
            .map(|out| BufReader::new(out).lines());
        let mut sleep_lines = sleep
            .as_mut()
            .and_then(|child| child.stdout.take())
            .map(|out| BufReader::new(out).lines());
        loop {
            let change = tokio::select! {
                line = async { match ip_lines.as_mut() { Some(lines) => lines.next_line().await.ok().flatten(), None => std::future::pending().await } } => {
                    if line.is_none() { ip_lines = None; }
                    None
                }
                line = async { match sleep_lines.as_mut() { Some(lines) => lines.next_line().await.ok().flatten(), None => std::future::pending().await } } => {
                    match line.as_deref().map(str::trim) {
                        Some("BOOLEAN true;") => Some(true),
                        Some("BOOLEAN false;") => Some(false),
                        None => { sleep_lines = None; None }
                        _ => continue,
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(30)) => None,
            };
            let current = sender.borrow().clone();
            let suspended = change.unwrap_or(current.suspended);
            if suspended && change.is_none() {
                continue;
            }
            let mut network = if suspended {
                current.clone()
            } else {
                snapshot().await
            };
            network.suspended = suspended;
            if current.suspended != suspended
                || current.key != network.key
                || current.metered != network.metered
            {
                network.generation = current.generation + 1;
                sender.send_replace(network);
            }
        }
    });
    (receiver, task)
}

pub fn state_dir() -> io::Result<PathBuf> {
    if let Some(path) =
        std::env::var_os("XDG_STATE_HOME").filter(|path| Path::new(path).is_absolute())
    {
        return Ok(PathBuf::from(path).join("minip"));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is unset"))?;
    Ok(PathBuf::from(home).join(".local/state/minip"))
}

pub fn autostart(enabled: bool) -> io::Result<()> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| io::Error::other("configuration directory is unavailable"))?;
    let dir = config.join("autostart");
    let path = dir.join("minip.desktop");
    if enabled {
        use std::io::Write;
        // The installer keeps the GUI and backend together. A PATH lookup at
        // login can pick the launcher from a different installation.
        let gui = std::env::current_exe()?.with_file_name("minip");
        let exec = desktop_exec(&gui)?;
        std::fs::create_dir_all(&dir)?;
        let mut entry = tempfile::NamedTempFile::new_in(&dir)?;
        writeln!(
            entry,
            "[Desktop Entry]\nType=Application\nName=minip\nExec={exec} --tray\nIcon=minip",
        )?;
        entry.as_file().sync_all()?;
        entry.persist(path)?;
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn desktop_exec(path: &Path) -> io::Result<String> {
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::other("desktop executable path is not UTF-8"))?;
    let mut quoted = String::from("\"");
    for ch in path.chars() {
        match ch {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                quoted.push_str(r"\\");
                quoted.push(ch);
            }
            '%' => quoted.push_str("%%"),
            '\n' => quoted.push_str(r"\n"),
            '\r' => quoted.push_str(r"\r"),
            '\t' => quoted.push_str(r"\t"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ethernet_beats_wifi_but_respects_metrics_between_wired_routes() {
        let links =
            ["wlp1s0", "enp2s0", "enx123"].map(|dev| json!({"ifname":dev,"link_type":"ether"}));
        let mut routes = [
            json!({"dev":"wlp1s0","metric":10}),
            json!({"dev":"enp2s0","metric":200}),
            json!({"dev":"enx123","metric":100}),
        ];
        assert_eq!(
            preferred_interface(&routes, &links, |_| true),
            Some("enx123")
        );
        assert_eq!(
            preferred_interface(&routes, &links, |_| false),
            Some("wlp1s0")
        );
        routes.reverse();
        assert_eq!(
            preferred_interface(&routes, &links, |_| true),
            Some("enx123")
        );
        routes[2] = json!({"dev":"wg0"});
        assert_eq!(preferred_interface(&routes, &links, |_| true), Some("wg0"));
    }

    #[test]
    fn disconnected_ethernet_does_not_block_wifi_recovery() {
        let links = [
            json!({"ifname":"eth0","link_type":"ether","flags":["NO-CARRIER"]}),
            json!({"ifname":"eth1","link_type":"ether","operstate":"DOWN"}),
            json!({"ifname":"eth2","link_type":"ether"}),
        ];
        let routes = [
            json!({"dev":"lo"}),
            json!({"dev":"miniptun"}),
            json!({"dev":"eth0"}),
            json!({"dev":"eth1"}),
            json!({"dev":"eth2","flags":["linkdown"]}),
            json!({"dev":"wlan0","metric":600}),
        ];
        assert_eq!(
            preferred_interface(&routes, &links, |_| true),
            Some("wlan0")
        );
        assert_eq!(preferred_interface(&routes[..5], &links, |_| true), None);
    }

    #[tokio::test]
    async fn platform_commands_require_success_and_utf8() {
        let run = |script| async move { platform_output("/bin/sh", &["-c", script]).await };
        assert_eq!(
            run("printf '%s' \"$LC_ALL\"; printf ignored >&2").await,
            "C"
        );
        assert_eq!(run("printf partial; exit 1").await, "");
        assert_eq!(run("printf '\\377'").await, "");
        assert_eq!(platform_output("/dev/null", &[]).await, "");
    }
}
