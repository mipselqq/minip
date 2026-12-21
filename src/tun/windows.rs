use super::*;
use ::windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, ERROR_PIPE_BUSY, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0},
        Security::{Authorization::*, *},
        Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::{Pipes::*, Threading::*},
        UI::{Shell::*, WindowsAndMessaging::SW_HIDE},
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};
use std::{
    ffi::OsString,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows_registry::LOCAL_MACHINE;
use windows_service::{
    define_windows_service,
    service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
        ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

mod routes;

const SERVICE: &str = "minip-tun";
const PIPE: &str = r"\\.\pipe\minip-tun";
const GRANTS: &str = r"SOFTWARE\minip\TunUsers";
pub(super) const AUTHORIZATION_ERROR: &str = "Windows did not authorize TUN for this user";

fn token_sid(token: HANDLE) -> Result<String> {
    unsafe {
        let _owner = OwnedHandle::from_raw_handle(token.0);
        let mut buffer = [0usize; 64];
        let mut length = 0;
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut length,
        )?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let result = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(result?)
    }
}

fn current_sid() -> Result<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    token_sid(token)
}

fn client_sid(pipe: &NamedPipeServer) -> Result<String> {
    let mut token = HANDLE::default();
    unsafe {
        ImpersonateNamedPipeClient(HANDLE(pipe.as_raw_handle()))?;
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
        if RevertToSelf().is_err() {
            std::process::abort();
        }
        opened?;
    }
    token_sid(token)
}

fn authorized(sid: &str) -> bool {
    LOCAL_MACHINE.open(GRANTS).and_then(|key| key.get_u32(sid)) == Ok(1)
}

fn authorize(path: String, sid: String, ticket: uuid::Uuid) -> Result<(), Failure> {
    let path = HSTRING::from(path.trim_matches('"'));
    let args = HSTRING::from(format!("--authorize {sid} {ticket}"));
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut request).map_err(|error| {
            helper_start_failure(Some(if error.code() == ERROR_CANCELLED.to_hresult() {
                126
            } else {
                127
            }))
        })?;
        let _owner = OwnedHandle::from_raw_handle(request.hProcess.0);
        if WaitForSingleObject(request.hProcess, 120_000) != WAIT_OBJECT_0 || !authorized(&sid) {
            return Err(helper_start_failure(Some(127)));
        }
    }
    Ok(())
}

fn unavailable() -> Failure {
    tun_failure("Install or repair the minip Windows TUN service with the Windows installer")
}

fn service() -> Result<windows_service::service::Service, Failure> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .and_then(|manager| {
            manager.open_service(
                SERVICE,
                ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
            )
        })
        .map_err(|_| unavailable())
}

struct ApprovalTicket(OwnedHandle);

impl Drop for ApprovalTicket {
    fn drop(&mut self) {
        unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), 0) };
    }
}

pub(super) async fn open<Progress: Future<Output = ()>>(
    progress: impl Fn(Phase) -> Progress,
) -> Result<Channel, Failure> {
    static PROMPT: Semaphore = Semaphore::const_new(1);
    let sid = current_sid().map_err(|_| helper_start_failure(Some(127)))?;
    let status = service()?.query_status().map_err(|_| unavailable())?;
    if !matches!(
        status.current_state,
        ServiceState::Running | ServiceState::StartPending
    ) {
        return Err(unavailable());
    }
    if !authorized(&sid) {
        let permit = PROMPT.try_acquire().map_err(|_| {
            Failure::new(
                Scope::Client,
                Stage::TunSetup,
                Cause::AuthorizationRequired,
                "Dismiss the previous Windows authorization prompt, then retry TUN",
            )
        })?;
        progress(Phase::AuthorizingTun).await;
        let path = service()?
            .query_config()
            .map_err(|_| unavailable())?
            .executable_path;
        let ticket = uuid::Uuid::new_v4();
        let name = HSTRING::from(format!(r"Local\minip-{sid}-{ticket}"));
        let _request = security(w!("D:P(A;;GA;;;OW)(A;;GA;;;BA)"), |attributes| unsafe {
            let event = CreateEventW(Some(attributes), false, true, &name)?;
            Ok(ApprovalTicket(OwnedHandle::from_raw_handle(event.0)))
        })
        .map_err(|_| unavailable())?;
        let (sender, approval) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let _permit = permit;
                let _ = sender.send(authorize(path.to_string_lossy().into_owned(), sid, ticket));
            })
            .map_err(|_| unavailable())?;
        approval.await.map_err(|_| unavailable())??;
    }
    progress(Phase::SettingUpTun).await;
    let mut busy = false;
    let pipe = timeout(Duration::from_secs(5), async {
        loop {
            match ClientOptions::new()
                .security_qos_flags(SECURITY_IDENTIFICATION.0)
                .open(PIPE)
            {
                Ok(pipe) => return Ok(pipe),
                Err(error)
                    if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                        || error.kind() == std::io::ErrorKind::NotFound =>
                {
                    busy = error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32);
                    sleep(Duration::from_millis(100)).await
                }
                Err(_) => return Err(unavailable()),
            }
        }
    })
    .await
    .map_err(|_| {
        if busy {
            helper_start_failure(Some(HelperFailure::RouteOwnership as i32))
        } else {
            unavailable()
        }
    })??;
    let mut pid = 0;
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }
        .map_err(|_| unavailable())?;
    if service()?
        .query_status()
        .map_err(|_| unavailable())?
        .process_id
        != Some(pid)
    {
        return Err(unavailable());
    }
    let (output, input) = tokio::io::split(pipe);
    Ok(Channel {
        child: None,
        input: Box::new(input),
        output: Box::new(output),
    })
}

pub(super) async fn helper() -> Result<()> {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [command, sid, ticket] if command == "--authorize" => {
            ensure!(
                sid.starts_with("S-1-")
                    && sid[4..]
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || byte == b'-'),
                HelperFailure::AuthorizationRule
            );
            let ticket = uuid::Uuid::parse_str(ticket)?;
            let name = HSTRING::from(format!(r"Local\minip-{sid}-{ticket}"));
            let grants = LOCAL_MACHINE.create(GRANTS)?;
            let request = unsafe {
                let event = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name)?;
                OwnedHandle::from_raw_handle(event.0)
            };
            ensure!(
                unsafe { WaitForSingleObject(HANDLE(request.as_raw_handle()), 0) } == WAIT_OBJECT_0,
                HelperFailure::AuthorizationRule
            );
            grants.set_u32(sid, 1)?;
        }
        [] => service_dispatcher::start(SERVICE, service_entry)?,
        _ => anyhow::bail!("invalid Windows service invocation"),
    }
    Ok(())
}

define_windows_service!(service_entry, service_main);

fn service_main(_: Vec<OsString>) {
    if run_service().is_err() {
        std::process::exit(1);
    }
}

fn run_service() -> Result<()> {
    let stop = CancellationToken::new();
    let shutdown = stop.clone();
    let handle = service_control_handler::register(SERVICE, move |control| {
        match control {
            ServiceControl::Stop | ServiceControl::Shutdown => shutdown.cancel(),
            ServiceControl::Interrogate => (),
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    })?;
    platform::own_children()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut status = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::ZERO,
        process_id: None,
    };
    runtime.block_on(async {
        let mut pipe = server()?;
        handle.set_service_status(status.clone())?;
        while !stop.is_cancelled() {
            tokio::select! {
                _ = stop.cancelled() => break,
                result = pipe.connect() => result?,
            }
            serve(&mut pipe, &stop).await;
            pipe.disconnect()?;
        }
        Ok::<(), anyhow::Error>(())
    })?;
    status.current_state = ServiceState::Stopped;
    status.controls_accepted = ServiceControlAccept::empty();
    handle.set_service_status(status)?;
    Ok(())
}

async fn serve(pipe: &mut NamedPipeServer, stop: &CancellationToken) {
    let setup = tokio::select! {
        _ = stop.cancelled() => return,
        setup = read_setup(pipe) => setup,
    };
    let sid = client_sid(pipe);
    let (mut input, mut output) = tokio::io::split(pipe);
    let result = async {
        let setup = setup?;
        ensure!(authorized(&sid?), HelperFailure::AuthorizationRule);
        ensure!(
            platform::snapshot().await.interface.as_ref() == Some(&setup.interface),
            HelperFailure::NetworkPath
        );
        routes::check_uplink(&setup.interface)?;
        let previous = routes::check_ownership()?;
        let binary = Core::SingBox.executable(&platform::core_dir(&std::env::current_exe()?));
        ensure!(binary.is_file(), HelperFailure::CaptureBinary);
        let mut capture_process = None;
        let mut routes = None;
        let result = supervise(
            &mut input,
            &mut output,
            |logs| {
                capture(
                    &binary,
                    setup,
                    logs,
                    &mut capture_process,
                    &mut routes,
                    previous,
                )
            },
            stop.cancelled(),
        )
        .await;
        let cleanup = match routes {
            Some(lease) => lease.release().await,
            None => Ok(()),
        };
        if let Some((_directory, mut core, logs, _)) = capture_process {
            core.kill().await?;
            logs.finish().await;
            timeout(Duration::from_secs(3), async {
                while routes::capture_index().is_some_and(routes::configured) {
                    sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .context(HelperFailure::RouteOwnership)?;
        }
        cleanup.and(result)
    }
    .await;
    if result.is_err() {
        let frame = format!("failed {}\n", exit_code(&result));
        let _ = timeout(Duration::from_millis(250), async {
            output.write_all(frame.as_bytes()).await?;
            input.read_u8().await
        })
        .await;
    }
}

fn security<Item>(
    sddl: PCWSTR,
    create: impl FnOnce(&mut SECURITY_ATTRIBUTES) -> Result<Item>,
) -> Result<Item> {
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let result = create(&mut attributes);
        LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}

fn server() -> Result<NamedPipeServer> {
    security(w!("D:P(A;;GA;;;SY)(A;;GRGW;;;IU)"), |attributes| unsafe {
        Ok(ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(PIPE, std::ptr::from_mut(attributes).cast())?)
    })
}

fn config(port: u16, interface: &str) -> Value {
    capture_config(port, true, platform::CAPTURE_INTERFACE, Some(interface))
}

async fn capture(
    binary: &Path,
    setup: Setup,
    output: CaptureOutput,
    process: &mut Option<CaptureProcess>,
    routes: &mut Option<routes::Lease>,
    previous: Option<String>,
) -> Result<()> {
    let (_, core, _, _) = process.insert(start_core(
        binary,
        config(setup.port, &setup.interface),
        &output.logs,
    )?);
    let index = timeout(Duration::from_secs(15), async {
        loop {
            ensure!(core.try_wait()?.is_none(), HelperFailure::CaptureStartup);
            if let Some(index) = routes::capture_index().filter(|index| routes::configured(*index))
            {
                return Ok::<_, anyhow::Error>(index);
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context(HelperFailure::Routes)??;
    let lease = routes.insert(routes::Lease::new(index));
    lease.install(previous)?;
    lease.verify()?;
    routes::check_uplink(&setup.interface)?;
    ensure!(core.try_wait()?.is_none(), HelperFailure::CaptureStartup);
    let _ = output.ready.send(());
    tokio::select! {
        _ = core.wait() => anyhow::bail!(HelperFailure::CaptureStartup),
        result = lease.monitor(&setup.interface) => result,
    }
}

#[cfg(test)]
pub(super) fn test_configs() -> [Value; 1] {
    [config(10808, platform::LOOPBACK_INTERFACE)]
}
