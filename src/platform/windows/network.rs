use crate::{platform::Network, profile::digest};
use std::{ffi::c_void, net::IpAddr, ptr, time::Duration};
use tokio::sync::watch;
use windows::{
    Networking::Connectivity::{
        NetworkCostType, NetworkInformation, NetworkStatusChangedEventHandler,
    },
    Win32::{
        Foundation::HANDLE,
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_INET},
        System::Power::*,
        UI::WindowsAndMessaging::{
            DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
        },
    },
};

pub const LOOPBACK_INTERFACE: &str = "Loopback Pseudo-Interface 1";
pub(crate) const CAPTURE_INTERFACE: &str = "miniptun";

pub(crate) fn address(socket: SOCKADDR_INET) -> IpAddr {
    unsafe {
        if socket.si_family == AF_INET {
            socket.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes().into()
        } else {
            socket.Ipv6.sin6_addr.u.Byte.into()
        }
    }
}

pub(crate) fn routes() -> windows::core::Result<Vec<MIB_IPFORWARD_ROW2>> {
    unsafe {
        let mut table = ptr::null_mut();
        GetIpForwardTable2(AF_UNSPEC, &mut table).ok()?;
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
                .to_vec();
        FreeMibTable(table.cast());
        Ok(rows)
    }
}

fn adapter(index: u32) -> Option<(String, MIB_IF_ROW2)> {
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    unsafe { GetIfEntry2(&mut row).ok().ok()? };
    if row.OperStatus != IfOperStatusUp || row.Type == IF_TYPE_SOFTWARE_LOOPBACK {
        return None;
    }
    let end = row.Alias.iter().position(|unit| *unit == 0)?;
    Some((String::from_utf16(&row.Alias[..end]).ok()?, row))
}

fn probe() -> Network {
    let selected = routes()
        .unwrap_or_default()
        .into_iter()
        .filter(|route| route.DestinationPrefix.PrefixLength == 0 && route.ValidLifetime != 0)
        .filter_map(|route| {
            let (name, link) = adapter(route.InterfaceIndex)?;
            if name == CAPTURE_INTERFACE {
                return None;
            }
            let mut interface = MIB_IPINTERFACE_ROW {
                Family: unsafe { route.DestinationPrefix.Prefix.si_family },
                InterfaceIndex: route.InterfaceIndex,
                ..Default::default()
            };
            unsafe { GetIpInterfaceEntry(&mut interface).ok().ok()? };
            let metric = route.Metric.saturating_add(interface.Metric);
            (interface.Connected && !interface.DisableDefaultRoutes).then_some((
                (interface.Family != AF_INET, metric),
                name,
                link.InterfaceGuid,
                address(route.NextHop),
            ))
        })
        .min_by_key(|item| item.0);
    let Some((_, name, guid, gateway)) = selected else {
        return Network::default();
    };
    let mut identity = vec![format!("{guid:?}"), gateway.to_string()];
    let mut metered = false;
    if let Ok(profiles) = NetworkInformation::GetConnectionProfiles() {
        for profile in profiles {
            if profile
                .NetworkAdapter()
                .and_then(|nic| nic.NetworkAdapterId())
                == Ok(guid)
            {
                if let Ok(label) = profile.ProfileName() {
                    identity.push(label.to_string());
                }
                metered |= matches!(
                    profile
                        .GetConnectionCost()
                        .and_then(|cost| cost.NetworkCostType()),
                    Ok(NetworkCostType::Fixed | NetworkCostType::Variable)
                );
            }
        }
    }
    if let Ok(hosts) = NetworkInformation::GetHostNames() {
        for host in hosts {
            if host
                .IPInformation()
                .and_then(|info| info.NetworkAdapter())
                .and_then(|nic| nic.NetworkAdapterId())
                == Ok(guid)
                && let Ok(ip) = host.CanonicalName()
            {
                identity.push(ip.to_string());
            }
        }
    }
    identity.sort();
    Network {
        key: digest(identity.join("\0").as_bytes()),
        interface: Some(name),
        metered,
        ..Network::default()
    }
}

pub async fn snapshot() -> Network {
    tokio::task::spawn_blocking(probe).await.unwrap_or_default()
}

#[derive(Clone, Copy, Default)]
struct PowerState {
    suspended: bool,
    resumes: u64,
}

struct Notifications {
    network: Option<i64>,
    power: HPOWERNOTIFY,
    sender: Box<watch::Sender<PowerState>>,
}

impl Notifications {
    fn register(sender: watch::Sender<PowerState>) -> Self {
        unsafe extern "system" fn power(
            context: *const c_void,
            event: u32,
            _: *const c_void,
        ) -> u32 {
            let sender = unsafe { &*context.cast::<watch::Sender<PowerState>>() };
            match event {
                PBT_APMSUSPEND => {
                    sender.send_modify(|state| state.suspended = true);
                }
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    sender.send_modify(|state| {
                        if state.suspended || event == PBT_APMRESUMEAUTOMATIC {
                            state.resumes += 1;
                        }
                        state.suspended = false;
                    });
                }
                _ => {}
            }
            0
        }
        let changes = sender.clone();
        let network = NetworkInformation::NetworkStatusChanged(
            &NetworkStatusChangedEventHandler::new(move |_| {
                changes.send_modify(|_| {});
                Ok(())
            }),
        )
        .ok();
        let mut sender = Box::new(sender);
        let mut registration = ptr::null_mut();
        let mut parameters = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(power),
            Context: (&raw mut *sender).cast(),
        };
        unsafe {
            let _ = PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                HANDLE((&raw mut parameters).cast()),
                &mut registration,
            );
        }
        Self {
            network,
            power: HPOWERNOTIFY(registration as isize),
            sender,
        }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        if let Some(token) = self.network {
            let _ = NetworkInformation::RemoveNetworkStatusChanged(token);
        }
        if self.power.0 != 0
            && unsafe { PowerUnregisterSuspendResumeNotification(self.power) }.is_err()
        {
            std::mem::forget(std::mem::replace(
                &mut self.sender,
                Box::new(watch::channel(PowerState::default()).0),
            ));
        }
    }
}

pub async fn monitor() -> (watch::Receiver<Network>, tokio::task::JoinHandle<()>) {
    let (events, mut updates) = watch::channel(PowerState::default());
    let notifications = Notifications::register(events);
    let (sender, receiver) = watch::channel(snapshot().await);
    let task = tokio::spawn(async move {
        let _notifications = notifications;
        let mut resumes = 0;
        loop {
            tokio::select! {
                _ = updates.changed() => (),
                _ = tokio::time::sleep(Duration::from_secs(30)) => (),
                _ = sender.closed() => break,
            }
            let current = sender.borrow().clone();
            let PowerState {
                suspended,
                resumes: count,
            } = *updates.borrow_and_update();
            let mut next = if suspended {
                current.clone()
            } else {
                snapshot().await
            };
            next.suspended = suspended;
            next.generation = current.generation;
            if next != current || count != resumes {
                resumes = count;
                next.generation += 1;
                sender.send_replace(next);
            }
        }
    });
    (receiver, task)
}
