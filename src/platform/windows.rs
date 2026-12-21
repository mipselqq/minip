use anyhow::{Result, ensure};
use std::{
    fs::{self, File},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION},
        System::{
            JobObjects::*,
            Threading::{CREATE_NO_WINDOW, GetCurrentProcess},
        },
    },
    core::PCWSTR,
};
use windows_registry::CURRENT_USER;

mod network;
pub use network::*;

pub fn state_dir() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("minip"))
        .ok_or_else(|| io::Error::other("Local AppData is unavailable"))
}

pub(crate) type StateLock = File;

pub(crate) fn lock_state(directory: &Path) -> Result<StateLock> {
    fs::create_dir_all(directory)?;
    ensure!(
        directory.symlink_metadata()?.is_dir(),
        "expected a state directory"
    );
    match File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(directory.join("backend.lock"))
    {
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => {
            anyhow::bail!("application state is already in use")
        }
        result => Ok(result?),
    }
}

pub(crate) fn create_private_file(path: impl AsRef<Path>) -> io::Result<File> {
    File::create_new(path)
}

pub fn autostart(enabled: bool) -> io::Result<()> {
    let run = CURRENT_USER.create(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        let gui = std::env::current_exe()?.with_file_name("minip.exe");
        run.set_string("minip", format!(r#""{}" --tray"#, gui.display()))?;
    } else if let Err(error) = run.remove_value("minip")
        && error.code() != ERROR_FILE_NOT_FOUND.to_hresult()
    {
        return Err(error.into());
    }
    Ok(())
}

pub fn core_dir(executable: &Path) -> PathBuf {
    executable.with_file_name("cores")
}

pub(crate) fn happ_os_version() -> String {
    "Linux".into()
}

pub(crate) fn descriptor_limit() -> Option<u64> {
    Some(u64::MAX)
}

pub fn auxiliary_process() -> Option<i32> {
    None
}

pub fn own_children() -> windows::core::Result<()> {
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null())?;
        let owner = OwnedHandle::from_raw_handle(job.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(job, GetCurrentProcess())?;
        std::mem::forget(owner);
    }
    Ok(())
}

pub(crate) fn owned_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command
        .creation_flags(CREATE_NO_WINDOW.0)
        .kill_on_drop(true);
    command
}

#[derive(Clone, Default)]
pub struct CoreLauncher;

impl CoreLauncher {
    pub fn for_backend(_backend: PathBuf) -> Self {
        Self
    }

    pub(crate) fn command(&self, binary: &Path) -> Command {
        let mut command = owned_command(binary);
        command
            .stdin(Stdio::null())
            .env("LISTEN_NAMEDPIPE_SDDL", "D:P(A;;GA;;;OW)(A;;GA;;;SY)");
        command
    }
}

pub(crate) struct ControllerSocket {
    _directory: Option<tempfile::TempDir>,
    socket: PathBuf,
}

impl ControllerSocket {
    pub(crate) fn named_pipe() -> Self {
        Self {
            _directory: None,
            socket: format!(r"\\.\pipe\minip-{}", uuid::Uuid::new_v4()).into(),
        }
    }

    pub(crate) fn open(directory: &Path) -> io::Result<Self> {
        use std::path::{Component, Prefix};
        let drive = |path: &Path| match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
                _ => None,
            },
            _ => None,
        };
        let temporary = tempfile::tempdir()?;
        let path = temporary.path();
        if drive(directory).is_none() || drive(directory) != drive(path) {
            return Err(io::Error::other("controller must be on the core's drive"));
        }
        let mut components = path.components();
        components.next();
        let path = components.as_path().join("routing.sock");
        let socket = path.to_string_lossy().replace('\\', "/");
        if socket.len() >= 108 || socket.contains([',', '#', '?', '%']) {
            return Err(io::Error::other("invalid Windows controller path"));
        }
        Ok(Self {
            _directory: Some(temporary),
            socket: socket.into(),
        })
    }

    pub(crate) fn listen_path(&self) -> &Path {
        &self.socket
    }

    pub(crate) fn client_path(&self) -> &Path {
        &self.socket
    }
}
