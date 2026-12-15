use super::*;
use nix::unistd::Uid;
use std::os::unix::{fs::PermissionsExt, io::AsFd};

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) fn test_configs() -> [Value; 2] {
    [false, true].map(|ipv6| capture_config(10808, ipv6, DEVICE, None))
}

pub(super) const LOCK: &str = "/run/minip-tun.lock";
pub(super) const AUTHORIZATION_ERROR: &str =
    "PolicyKit did not authorize or could not launch the TUN helper";
const HELPER: &str = "/usr/libexec/minip/minip-tun-helper";
pub(super) const CAPTURE_CORE: &str = "/usr/libexec/minip/cores/sing-box";
pub(super) const IP: &str = "/usr/bin/ip";
pub(super) const DEVICE: &str = "miniptun";
pub(super) const TABLE: &str = "27453";
const BYPASS: &str = "10807";
const CAPTURE: &str = "10808";
const BRIDGE_CAPTURE: &str = "10805";
const OWNER: &str = "/run/minip-tun-owner.json";

pub(super) async fn open() -> Result<Channel, Failure> {
    if !Path::new(HELPER).is_file() {
        return Err(tun_failure(
            "the installed TUN authorization helper is unavailable",
        ));
    }
    let mut command = Command::new("/usr/bin/pkexec");
    command.arg(HELPER);
    Channel::spawn(command)
}

pub(super) fn capture_ipv6_available() -> std::io::Result<bool> {
    // New Linux interfaces inherit the default IPv6 setting.
    match std::fs::read_to_string("/proc/sys/net/ipv6/conf/default/disable_ipv6") {
        Ok(value) => Ok(value.trim() == "0"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) async fn helper() -> Result<()> {
    ensure!(
        std::env::args_os().len() == 1,
        "expected authorized TUN helper invocation"
    );
    let uid = std::env::var("PKEXEC_UID")
        .context("missing authorization identity")?
        .parse::<u32>()?;
    let input = std::io::stdin().as_fd().try_clone_to_owned()?;
    let input = tokio::net::unix::pipe::Receiver::from_owned_fd(input)?;
    serve(uid, input, &mut tokio::io::stdout()).await
}

pub(super) fn interface_valid(interface: &str) -> bool {
    interface != DEVICE
        && std::process::Command::new(IP)
            .args(["link", "show", "dev", interface])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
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

pub(super) async fn capture(
    setup: Setup,
    uid: u32,
    executable: &Path,
    output: CaptureOutput,
) -> Result<()> {
    let user = nix::unistd::User::from_uid(Uid::from_raw(uid))?.context("unknown user")?;
    capture_for_user(setup, uid, executable, true, &user.name, output).await
}

pub(super) async fn capture_for_user(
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
    let (_directory, mut core, core_output, origin) = start_core(
        executable,
        capture_config(setup.port, ipv6, DEVICE, None),
        &output.logs,
    )?;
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

pub(super) fn nft(script: &str) -> Result<()> {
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
