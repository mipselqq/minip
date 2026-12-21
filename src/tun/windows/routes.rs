use super::{HelperFailure, platform};
use anyhow::{Context, Result, ensure};
use std::{ffi::c_void, net::SocketAddr, ptr, time::Duration};
use tokio::sync::Notify;
use windows::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_NOT_FOUND, ERROR_NOT_SUPPORTED,
            ERROR_OBJECT_ALREADY_EXISTS, HANDLE,
        },
        NetworkManagement::{
            IpHelper::*,
            Ndis::{IfOperStatusDown, IfOperStatusUp, NET_LUID_LH},
        },
        Networking::WinSock::{
            AF_INET, AF_INET6, AF_UNSPEC, MIB_IPPROTO_LOCAL, NlroRouterAdvertisement, SOCKADDR_INET,
        },
    },
    core::{GUID, HSTRING},
};
use windows_registry::LOCAL_MACHINE;

const ADAPTER: &str = r"SOFTWARE\minip\Capture";
const SING_TUN_MINIPTUN_GUID: GUID = GUID::from_u128(0x27716b76_fb49_610a_97ba_ec0328396425);

fn is_capture(row: &MIB_IF_ROW2) -> bool {
    row.InterfaceGuid == SING_TUN_MINIPTUN_GUID && row.Type == IF_TYPE_PROP_VIRTUAL
}

fn index(name: &str) -> Result<Option<u32>> {
    let mut luid = NET_LUID_LH::default();
    let mut index = 0;
    unsafe {
        match ConvertInterfaceAliasToLuid(&HSTRING::from(name), &mut luid) {
            ERROR_INVALID_PARAMETER | ERROR_FILE_NOT_FOUND | ERROR_NOT_FOUND => return Ok(None),
            result => result.ok()?,
        }
        ConvertInterfaceLuidToIndex(&luid, &mut index).ok()?;
    }
    Ok(Some(index))
}

pub(super) fn capture_index() -> Option<u32> {
    index(platform::CAPTURE_INTERFACE).ok().flatten()
}

fn link(index: u32) -> Result<MIB_IF_ROW2> {
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    unsafe { GetIfEntry2(&mut row) }
        .ok()
        .context(HelperFailure::RouteOwnership)?;
    Ok(row)
}

fn identity(row: &MIB_IF_ROW2) -> String {
    format!("{:?}:{}", row.InterfaceGuid, unsafe {
        row.InterfaceLuid.Value
    })
}

pub(super) fn check_ownership() -> Result<Option<String>> {
    if let Some(index) =
        index(platform::CAPTURE_INTERFACE).context(HelperFailure::RouteOwnership)?
    {
        let row = link(index)?;
        ensure!(
            row.OperStatus == IfOperStatusDown && is_capture(&row),
            HelperFailure::RouteOwnership
        );
        match LOCAL_MACHINE
            .open(ADAPTER)
            .and_then(|key| key.get_string("Identity"))
        {
            Ok(stored) => return Ok((stored == identity(&row)).then_some(stored)),
            Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => (),
            Err(error) => return Err(error).context(HelperFailure::RouteOwnership),
        }
    }
    Ok(None)
}

pub(super) fn check_uplink(name: &str) -> Result<()> {
    let index = index(name)
        .context(HelperFailure::NetworkPath)?
        .context(HelperFailure::NetworkPath)?;
    let mut usable = false;
    for family in [AF_INET, AF_INET6] {
        let mut row = MIB_IPINTERFACE_ROW {
            Family: family,
            InterfaceIndex: index,
            ..Default::default()
        };
        match unsafe { GetIpInterfaceEntry(&mut row) } {
            ERROR_NOT_FOUND | ERROR_NOT_SUPPORTED => continue,
            result => result.ok().context(HelperFailure::NetworkPath)?,
        }
        ensure!(
            !row.ForwardingEnabled && !row.WeakHostSend,
            HelperFailure::IncompatibleUplink
        );
        usable |= row.Connected && !row.DisableDefaultRoutes;
    }
    ensure!(usable, HelperFailure::NetworkPath);
    Ok(())
}

fn socket(address: &str) -> SOCKADDR_INET {
    SocketAddr::new(address.parse().expect("fixed TUN address"), 0).into()
}

pub(super) fn configured(index: u32) -> bool {
    if !link(index).is_ok_and(|row| row.OperStatus == IfOperStatusUp) {
        return false;
    }
    ["198.19.255.1", "fd8a:734d:a178::1"]
        .into_iter()
        .all(|address| {
            let mut row = MIB_UNICASTIPADDRESS_ROW {
                InterfaceIndex: index,
                Address: socket(address),
                ..Default::default()
            };
            unsafe { GetUnicastIpAddressEntry(&mut row) }.is_ok()
        })
}

static CHANGED: Notify = Notify::const_new();

fn bypasses_capture(row: &MIB_IPFORWARD_ROW2, capture: u32) -> bool {
    row.InterfaceIndex != capture
        && row.ValidLifetime != 0
        && row.DestinationPrefix.PrefixLength > 1
        && !row.Loopback
        && row.Protocol != MIB_IPPROTO_LOCAL
        && !(row.Origin == NlroRouterAdvertisement
            && platform::address(row.NextHop).is_unspecified())
}

pub(super) struct Lease {
    index: u32,
    routes: Vec<MIB_IPFORWARD_ROW2>,
    notifications: [HANDLE; 2],
    recorded: bool,
}

impl Lease {
    pub(super) fn new(index: u32) -> Self {
        Self {
            index,
            routes: Vec::with_capacity(4),
            notifications: [HANDLE::default(); 2],
            recorded: false,
        }
    }

    pub(super) fn install(&mut self, previous: Option<String>) -> Result<()> {
        unsafe extern "system" fn route_changed(
            _: *const c_void,
            _: *const MIB_IPFORWARD_ROW2,
            _: MIB_NOTIFICATION_TYPE,
        ) {
            CHANGED.notify_one();
        }
        unsafe extern "system" fn interface_changed(
            _: *const c_void,
            _: *const MIB_IPINTERFACE_ROW,
            _: MIB_NOTIFICATION_TYPE,
        ) {
            CHANGED.notify_one();
        }
        let adapter = link(self.index)?;
        ensure!(is_capture(&adapter), HelperFailure::RouteOwnership);
        unsafe {
            NotifyRouteChange2(
                AF_UNSPEC,
                Some(route_changed),
                ptr::null(),
                false,
                &mut self.notifications[0],
            )
            .ok()
            .context(HelperFailure::Routes)?;
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(interface_changed),
                None,
                false,
                &mut self.notifications[1],
            )
            .ok()
            .context(HelperFailure::Routes)?;
        }
        let id = identity(&adapter);
        let recovering = previous.as_ref() == Some(&id);
        for (prefix, gateway) in [
            ("0.0.0.0", "198.19.255.2"),
            ("128.0.0.0", "198.19.255.2"),
            ("::", "fd8a:734d:a178::2"),
            ("8000::", "fd8a:734d:a178::2"),
        ] {
            let mut row = MIB_IPFORWARD_ROW2::default();
            unsafe { InitializeIpForwardEntry(&mut row) };
            row.InterfaceLuid = adapter.InterfaceLuid;
            row.DestinationPrefix.Prefix = socket(prefix);
            row.DestinationPrefix.PrefixLength = 1;
            row.NextHop = socket(gateway);
            row.Metric = 0;
            match unsafe { CreateIpForwardEntry2(&row) } {
                ERROR_OBJECT_ALREADY_EXISTS if recovering => {
                    unsafe { GetIpForwardEntry2(&mut row) }
                        .ok()
                        .context(HelperFailure::Routes)?;
                    ensure!(
                        row.Metric == 0 && row.ValidLifetime != 0,
                        HelperFailure::Routes
                    );
                }
                ERROR_OBJECT_ALREADY_EXISTS => anyhow::bail!(HelperFailure::RouteOwnership),
                result => result.ok().context(HelperFailure::Routes)?,
            }
            self.routes.push(row);
        }
        LOCAL_MACHINE
            .create(ADAPTER)
            .and_then(|key| key.set_string("Identity", id))
            .context(HelperFailure::RouteOwnership)?;
        self.recorded = true;
        Ok(())
    }

    fn remove_routes(&mut self) {
        self.routes.retain(|row| {
            let result = unsafe { DeleteIpForwardEntry2(row) };
            result.is_err() && result != ERROR_NOT_FOUND
        });
    }

    pub(super) async fn release(mut self) -> Result<()> {
        self.remove_routes();
        for delay in [50, 100, 200] {
            if self.routes.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            self.remove_routes();
        }
        ensure!(self.routes.is_empty(), HelperFailure::RouteOwnership);
        if self.recorded {
            LOCAL_MACHINE
                .create(ADAPTER)
                .and_then(|key| key.remove_value("Identity"))
                .context(HelperFailure::RouteOwnership)?;
        }
        Ok(())
    }

    pub(super) fn verify(&self) -> Result<()> {
        ensure!(
            capture_index() == Some(self.index) && configured(self.index),
            HelperFailure::Routes
        );
        for mut row in self.routes.iter().copied() {
            unsafe { GetIpForwardEntry2(&mut row) }
                .ok()
                .context(HelperFailure::Routes)?;
            ensure!(row.ValidLifetime != 0, HelperFailure::Routes);
        }
        check_selection(self.index)
    }

    pub(super) async fn monitor(&self, uplink: &str) -> Result<()> {
        loop {
            tokio::select! {
                _ = CHANGED.notified() => (),
                _ = tokio::time::sleep(Duration::from_secs(30)) => (),
            }
            self.verify()?;
            check_uplink(uplink)?;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        for handle in self.notifications {
            if !handle.is_invalid() {
                let _ = unsafe { CancelMibChangeNotify2(handle) };
            }
        }
        self.remove_routes();
    }
}

fn check_selection(index: u32) -> Result<()> {
    ensure!(
        !platform::routes()
            .context(HelperFailure::Routes)?
            .iter()
            .any(|row| bypasses_capture(row, index)),
        HelperFailure::RouteConflict
    );
    for address in ["64.0.0.1", "192.0.2.1", "2001:db8::1", "fd00::1"] {
        let destination = socket(address);
        let mut best = 0;
        let status = unsafe { GetBestInterfaceEx(ptr::from_ref(&destination).cast(), &mut best) };
        ensure!(status == 0 && best == index, HelperFailure::Routes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_alias_allows_first_capture() {
        assert!(index(&uuid::Uuid::new_v4().to_string()).unwrap().is_none());
    }

    #[test]
    fn capture_requires_the_sing_tun_device_not_just_its_alias() {
        let mut row = MIB_IF_ROW2 {
            Type: IF_TYPE_PROP_VIRTUAL,
            ..Default::default()
        };
        assert!(!is_capture(&row));
        row.InterfaceGuid = SING_TUN_MINIPTUN_GUID;
        assert!(is_capture(&row));
        row.Type = IF_TYPE_ETHERNET_CSMACD;
        assert!(!is_capture(&row));
    }

    #[test]
    fn route_conflicts_exclude_local_and_expired_entries() {
        let mut row = MIB_IPFORWARD_ROW2 {
            InterfaceIndex: 2,
            ValidLifetime: 60,
            ..Default::default()
        };
        assert!(!bypasses_capture(&row, 1));
        row.DestinationPrefix.PrefixLength = 8;
        assert!(bypasses_capture(&row, 1));
        assert!(!bypasses_capture(&row, 2));
        row.ValidLifetime = 0;
        assert!(!bypasses_capture(&row, 1));
        row.ValidLifetime = 60;
        row.Protocol = MIB_IPPROTO_LOCAL;
        assert!(!bypasses_capture(&row, 1));
    }

    #[tokio::test]
    #[ignore = "requires an active minip Windows TUN session; reads routing only"]
    async fn active_capture_owns_split_routes() {
        let index = capture_index().unwrap();
        assert!(configured(index));
        check_uplink(&platform::snapshot().await.interface.unwrap()).unwrap();
        check_selection(index).unwrap();
    }
}
