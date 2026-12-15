use anyhow::{Result, ensure};
use nix::fcntl::{Flock, FlockArg};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) type StateLock = Flock<File>;

pub(crate) fn lock_state(dir: &Path) -> Result<StateLock> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    ensure!(
        dir.symlink_metadata()?.file_type().is_dir(),
        "expected a state directory"
    );
    ensure!(
        dir.metadata()?.permissions().mode() & 0o077 == 0,
        "state directory must be private"
    );
    match lock_file(dir.join("backend.lock")) {
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            anyhow::bail!("application state is already in use")
        }
        result => Ok(result?),
    }
}

pub(crate) fn lock_file(path: impl AsRef<Path>) -> io::Result<Flock<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| error.into())
}

pub(crate) fn is_privileged() -> bool {
    nix::unistd::Uid::effective().is_root()
}

pub(crate) fn trusted_system_file(path: impl AsRef<Path>) -> bool {
    path.as_ref().symlink_metadata().is_ok_and(|metadata| {
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0
    })
}

pub(crate) fn termination_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    Ok(async move {
        term.recv().await;
    })
}

pub(crate) fn create_private_file(path: impl AsRef<Path>) -> io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

pub(crate) fn descriptor_limit() -> Option<u64> {
    use nix::sys::resource::{Resource, getrlimit};
    getrlimit(Resource::RLIMIT_NOFILE)
        .ok()
        .map(|(soft, _)| soft)
}
