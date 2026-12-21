//! Platform integration used by the shared backend. Each target provides the
//! network monitor, install paths, process ownership and controller sockets.
//! Privileged capture is selected separately in `tun`.

use serde::Serialize;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Network {
    pub key: String,
    pub interface: Option<String>,
    pub generation: u64,
    pub suspended: bool,
    pub metered: bool,
}

impl Network {
    pub fn online(&self) -> bool {
        !self.suspended && self.interface.is_some()
    }
}

/// Hold a supervisor's stdin open across wait(). Tokio closes a child's
/// stdin on wait, which would otherwise revoke the lease immediately.
pub(crate) struct CoreChild {
    child: tokio::process::Child,
    lease: Option<tokio::process::ChildStdin>,
}

impl CoreChild {
    pub(crate) fn new(mut child: tokio::process::Child) -> Self {
        Self {
            lease: child.stdin.take(),
            child,
        }
    }

    pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if self.lease.is_some() {
            self.wait_supervisor().await
        } else {
            self.child.wait().await
        }
    }

    async fn wait_supervisor(&mut self) -> std::io::Result<std::process::ExitStatus> {
        #[cfg(target_os = "macos")]
        macos::cleanup_before_reap(&self.child).await?;
        self.child.wait().await
    }

    pub(crate) async fn stop(&mut self) {
        if let Some(lease) = self.lease.take() {
            drop(lease);
            let _ = self.wait_supervisor().await;
        } else {
            let _ = self.child.kill().await;
        }
    }
}
