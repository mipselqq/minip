//! Provider document formats and refresh identity hints. Native options are
//! preserved even when they have no portable share-link equivalent.
use super::Core;
use crate::{
    profile::{Configuration, Import, Profile, parse_link},
    xray_pool::Pool,
};
use serde_json::Value;

pub(super) fn is_loopback(core: Core, outbound: &Value) -> bool {
    let host = if core == Core::Xray {
        // A multi-server outbound cannot be bound based on its first server.
        let settings = &outbound["settings"];
        if ["vnext", "servers"].iter().any(|key| {
            settings[key]
                .as_array()
                .is_some_and(|servers| servers.len() > 1)
        }) {
            return false;
        }
        xray_endpoint(outbound).map(|(address, _)| address)
    } else {
        // Port hopping uses server_ports instead of a single server_port.
        outbound["server"].as_str()
    };
    host.is_some_and(|host| {
        host.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    })
}

pub(crate) fn endpoint(core: Core, outbound: &Value) -> Option<(&str, u64)> {
    let port = match core {
        Core::Xray => return xray_endpoint(outbound),
        Core::SingBox => "server_port",
        Core::Mihomo => "port",
    };
    Some((outbound["server"].as_str()?, outbound[port].as_u64()?))
}

fn xray_endpoint(outbound: &Value) -> Option<(&str, u64)> {
    let settings = &outbound["settings"];
    [&settings["vnext"][0], &settings["servers"][0], settings]
        .into_iter()
        .find_map(|server| Some((server["address"].as_str()?, server["port"].as_u64()?)))
}

pub(crate) fn parse_structured(value: Value, result: &mut Import) {
    if let Some(entries) = value["proxies"].as_array() {
        result.recognized = true;
        for (index, outbound) in entries.iter().enumerate() {
            result.push(
                index + 1,
                None,
                native(Core::Mihomo, outbound.clone(), outbound["name"].as_str()),
            );
        }
        return;
    }
    let entries = match value {
        Value::Array(entries) => entries,
        value if value["outbounds"].is_array() => vec![value],
        _ => return,
    };
    result.recognized = true;
    for (index, row) in entries.into_iter().enumerate() {
        match row {
            Value::String(link) => result.push(index + 1, Some(&link), parse_link(&link)),
            row => result.push(index + 1, None, native_row(&row)),
        }
    }
}

fn native_row(row: &Value) -> Result<Profile, &'static str> {
    let outbounds = row["outbounds"]
        .as_array()
        .ok_or("expected an outbound configuration")?;
    let core = if outbounds.iter().any(|o| o["protocol"].is_string()) {
        Core::Xray
    } else {
        Core::SingBox
    };
    let mut candidates = outbounds.iter().filter(|outbound| {
        let kind = outbound["protocol"].as_str().or(outbound["type"].as_str());
        !matches!(
            kind,
            Some("freedom" | "direct" | "blackhole" | "block" | "dns")
        )
    });
    let outbound = candidates.next().ok_or("no server outbound")?;
    if candidates.next().is_some() || !row["routing"]["balancers"].is_null() {
        if core == Core::Xray {
            let pool = Pool::from_provider(row, outbounds)?;
            return Ok(Profile {
                name: row["remarks"]
                    .as_str()
                    .or(row["name"].as_str())
                    .unwrap_or("Xray server pool")
                    .to_owned(),
                original_link: None,
                config: Configuration::XrayPool(pool),
            });
        }
        return Err(
            "multiple dependent outbounds or routing balancers require a provider configuration graph",
        );
    }
    native(
        core,
        outbound.clone(),
        row["remarks"].as_str().or(row["name"].as_str()),
    )
}

fn native(core: Core, outbound: Value, name: Option<&str>) -> Result<Profile, &'static str> {
    if !outbound.is_object() {
        return Err("expected a server object");
    }
    Ok(Profile {
        original_link: None,
        name: name
            .or(outbound["tag"].as_str())
            .unwrap_or("Imported server")
            .to_owned(),
        config: Configuration::Native { core, outbound },
    })
}
