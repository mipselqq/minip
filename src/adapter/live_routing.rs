use super::{
    Core, bind_outbound, needs_sniffing, outbound, set_mihomo_rules, sniff_captured_traffic,
    xray_rules,
};
use crate::{
    failure::{Cause, Failure, Scope, Stage},
    platform::ControllerSocket,
    profile::Profile,
    routing::Policy,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, time::timeout};
use uuid::Uuid;

const APPLY_LIMIT: Duration = Duration::from_secs(5);

pub(crate) struct LiveReload {
    driver: Driver,
    socket: ControllerSocket,
    interface: Option<String>,
    can_replace_outbound: bool,
}

enum Driver {
    Xray {
        binary: PathBuf,
        directory: PathBuf,
        sniffing: bool,
    },
    Mihomo,
}

pub(crate) struct Update {
    pub policy: Policy,
    pub outbound: Option<Value>,
}

pub(crate) enum ApplyError {
    Rejected(Failure),
    Unconfirmed(Failure),
}

pub(crate) struct NativeConfig {
    config: Value,
    proxy_tag: String,
}

pub(crate) struct NativeUpdate {
    config: NativeConfig,
    xray_outbound: Option<Value>,
}

impl LiveReload {
    pub(crate) fn configure(
        core: Core,
        binary: &Path,
        directory: &Path,
        config: &mut Value,
        interface: Option<&str>,
    ) -> Option<(Self, NativeConfig)> {
        if core == Core::SingBox {
            return None;
        }
        let socket = match core {
            #[cfg(windows)]
            Core::Mihomo => ControllerSocket::named_pipe(),
            _ => ControllerSocket::open(directory).ok()?,
        };
        let listen = socket.listen_path();
        let (driver, can_replace_outbound) = match core {
            Core::Xray => {
                config["api"] = json!({
                    "tag":"minip-api",
                    "listen":listen,
                    "services":["RoutingService","HandlerService"]
                });
                let can_replace = config.get("observatory").is_none()
                    && config["outbounds"]
                        .as_array()?
                        .iter()
                        .all(|out| out["protocol"] != "wireguard");
                (
                    Driver::Xray {
                        binary: binary.to_owned(),
                        directory: directory.to_owned(),
                        sniffing: config["inbounds"][0].get("sniffing").is_some(),
                    },
                    can_replace,
                )
            }
            // Reloading a WireGuard outbound can leave two devices competing for its peer.
            Core::Mihomo if config["proxies"][0]["type"] != "wireguard" => {
                #[cfg(unix)]
                {
                    config["external-controller-unix"] = json!(listen);
                }
                #[cfg(windows)]
                {
                    config["external-controller-pipe"] = json!(socket.client_path());
                }
                (Driver::Mihomo, true)
            }
            Core::Mihomo | Core::SingBox => return None,
        };
        Some((
            Self {
                driver,
                socket,
                interface: interface.map(str::to_owned),
                can_replace_outbound,
            },
            NativeConfig {
                config: config.clone(),
                proxy_tag: "proxy".to_owned(),
            },
        ))
    }

    pub(crate) fn prepare(
        &self,
        policy: &Policy,
        replacement: Option<&Profile>,
        background_balancing: bool,
    ) -> Option<Update> {
        let core = match &self.driver {
            Driver::Xray { sniffing, .. } => {
                if self.interface.is_some() && !sniffing && needs_sniffing(policy) {
                    return None;
                }
                Core::Xray
            }
            Driver::Mihomo => Core::Mihomo,
        };
        let outbound = if let Some(profile) = replacement {
            if !self.can_replace_outbound
                || (profile.supports_background_balancing() && background_balancing)
            {
                return None;
            }
            let mut outbound = outbound(profile, core).ok()?;
            if outbound["type"] == "wireguard" || outbound["protocol"] == "wireguard" {
                return None;
            }
            if let Some(interface) = &self.interface {
                bind_outbound(core, &mut outbound, interface);
            }
            Some(outbound)
        } else {
            None
        };
        Some(Update {
            policy: policy.clone(),
            outbound,
        })
    }

    pub(crate) fn target(&self, current: &NativeConfig, update: &Update) -> NativeUpdate {
        let mut config = current.config.clone();
        let mut proxy_tag = current.proxy_tag.clone();
        let mut xray_outbound = None;
        match &self.driver {
            Driver::Xray { .. } => {
                if let Some(mut outbound) = update.outbound.clone() {
                    let index = config["outbounds"]
                        .as_array()
                        .expect("Xray outbounds")
                        .iter()
                        .position(|out| out["tag"] == current.proxy_tag)
                        .expect("current outbound");
                    proxy_tag = format!("minip-proxy-{}", Uuid::new_v4());
                    outbound["tag"] = json!(proxy_tag);
                    config["outbounds"][index] = outbound.clone();
                    xray_outbound = Some(outbound);
                }
                let balanced = config["routing"].get("balancers").is_some();
                config["routing"]["rules"] =
                    json!(xray_rules(&update.policy, &proxy_tag, balanced));
            }
            Driver::Mihomo => {
                if let Some(outbound) = &update.outbound {
                    config["proxies"][0] = outbound.clone();
                }
                set_mihomo_rules(&mut config, &update.policy);
                if self.interface.is_some() && needs_sniffing(&update.policy) {
                    sniff_captured_traffic(&mut config, Core::Mihomo);
                } else {
                    config
                        .as_object_mut()
                        .expect("Mihomo config")
                        .remove("sniffer");
                }
            }
        }
        NativeUpdate {
            config: NativeConfig { config, proxy_tag },
            xray_outbound,
        }
    }

    pub(crate) async fn apply(
        &self,
        current: &NativeConfig,
        target: &NativeUpdate,
    ) -> Result<(), ApplyError> {
        if let Driver::Xray {
            binary, directory, ..
        } = &self.driver
            && let Some(outbound) = &target.xray_outbound
        {
            // The new handler has a unique tag. Until the routing update is
            // acknowledged, all traffic can still use the previous handler.
            let result = xray_command(
                binary,
                directory,
                self.socket.listen_path(),
                "ado",
                Some(json!({"outbounds":[outbound]})),
                None,
            )
            .await;
            if let Err(error) = result {
                if matches!(&error, ApplyError::Rejected(failure) if failure.cause != Cause::RequestFailed)
                {
                    self.release_unused(&target.config, current).await?;
                }
                return Err(error);
            }
        }
        match self.apply_config(&target.config).await {
            Err(ApplyError::Rejected(error)) => {
                self.release_unused(&target.config, current).await?;
                Err(ApplyError::Rejected(error))
            }
            result => result,
        }
    }

    pub(crate) async fn commit(
        &self,
        current: &mut NativeConfig,
        target: NativeUpdate,
    ) -> Result<(), ApplyError> {
        let previous = std::mem::replace(current, target.config);
        self.release_unused(&previous, current).await
    }

    pub(crate) async fn rollback(
        &self,
        current: &NativeConfig,
        target: NativeUpdate,
    ) -> Result<(), ApplyError> {
        self.apply_config(current).await?;
        self.release_unused(&target.config, current).await
    }

    async fn release_unused(
        &self,
        removed: &NativeConfig,
        kept: &NativeConfig,
    ) -> Result<(), ApplyError> {
        if let Driver::Xray {
            binary, directory, ..
        } = &self.driver
            && removed.proxy_tag != kept.proxy_tag
        {
            xray_command(
                binary,
                directory,
                self.socket.listen_path(),
                "rmo",
                None,
                Some(&removed.proxy_tag),
            )
            .await
            .map_err(|_| unconfirmed(Core::Xray))?;
        }
        Ok(())
    }

    async fn apply_config(&self, config: &NativeConfig) -> Result<(), ApplyError> {
        match &self.driver {
            Driver::Xray {
                binary, directory, ..
            } => {
                xray_command(
                    binary,
                    directory,
                    self.socket.listen_path(),
                    "adrules",
                    Some(json!({"routing":config.config["routing"]})),
                    None,
                )
                .await
            }
            Driver::Mihomo => timeout(APPLY_LIMIT, mihomo_reload(&self.socket, &config.config))
                .await
                .map_err(|_| unconfirmed(Core::Mihomo))?,
        }
    }
}

async fn mihomo_reload(socket: &ControllerSocket, config: &Value) -> Result<(), ApplyError> {
    use hyper::{Request, StatusCode, body::Bytes, client::conn::http1};
    #[cfg(unix)]
    let stream = tokio::net::UnixStream::connect(socket.client_path()).await;
    #[cfg(windows)]
    let stream = tokio::net::windows::named_pipe::ClientOptions::new().open(socket.client_path());
    let stream = stream.map_err(|_| unavailable(Core::Mihomo))?;
    let (mut client, connection) = http1::handshake(hyper_util::rt::TokioIo::new(stream))
        .await
        .map_err(|_| unavailable(Core::Mihomo))?;
    let body = json!({"payload":config.to_string()}).to_string();
    let request = Request::put("/configs")
        .header("Host", "localhost")
        .header("Content-Type", "application/json")
        .body(http_body_util::Full::new(Bytes::from(body)))
        .expect("fixed controller request");
    let response = tokio::select! {
        biased;
        reply = client.send_request(request) => reply,
        _ = connection => return Err(unconfirmed(Core::Mihomo)),
    }
    .map_err(|_| unconfirmed(Core::Mihomo))?;
    match response.status() {
        StatusCode::NO_CONTENT => Ok(()),
        StatusCode::BAD_REQUEST => Err(rejected(Core::Mihomo)),
        _ => Err(unconfirmed(Core::Mihomo)),
    }
}

async fn xray_command(
    binary: &Path,
    directory: &Path,
    socket: &Path,
    command: &str,
    config: Option<Value>,
    tag: Option<&str>,
) -> Result<(), ApplyError> {
    let core = Core::Xray;
    let mut child = crate::platform::owned_command(binary)
        .current_dir(directory)
        .args([
            "api",
            command,
            &format!("--server=unix:{}", socket.display()),
            "--timeout=3",
        ])
        .args(tag)
        .stdin(if config.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| unavailable(core))?;
    let stdin = child.stdin.take();
    let result = timeout(APPLY_LIMIT, async {
        let (_, output) = tokio::try_join!(
            async move {
                if let (Some(mut stdin), Some(config)) = (stdin, config) {
                    stdin.write_all(config.to_string().as_bytes()).await?;
                }
                Ok(())
            },
            child.wait_with_output()
        )?;
        Ok::<_, std::io::Error>(output)
    })
    .await
    .map_err(|_| unconfirmed(core))?
    .map_err(|_| unconfirmed(core))?;
    if result.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&result.stderr);
    if stderr.contains("failed to dial") {
        Err(unavailable(core))
    } else if stderr.contains("failed to build conf")
        || stderr.contains("failed to perform AddRule: rpc error: code = Unknown desc =")
        || stderr.contains("failed to add outbound: rpc error: code = Unknown desc =")
    {
        Err(rejected(core))
    } else {
        Err(unconfirmed(core))
    }
}

fn rejected(core: Core) -> ApplyError {
    ApplyError::Rejected(failure(
        core,
        Cause::InvalidInput,
        "rejected the configuration update",
    ))
}

fn unavailable(core: Core) -> ApplyError {
    ApplyError::Rejected(failure(
        core,
        Cause::RequestFailed,
        "configuration controller is unavailable",
    ))
}

fn unconfirmed(core: Core) -> ApplyError {
    ApplyError::Unconfirmed(failure(
        core,
        Cause::RequestFailed,
        "did not confirm the configuration update",
    ))
}

fn failure(core: Core, cause: Cause, message: &str) -> Failure {
    Failure::new(
        Scope::Operation,
        Stage::Setup,
        cause,
        format!("{} {message}", core.binary()),
    )
}
