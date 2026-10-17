//! Which network manager claims which adapter, read from the system bus.
//! Read-only; every service is checked with `NameHasOwner` first so the query
//! never D-Bus-activates a manager that is not running.

use std::collections::HashMap;

use anyhow::Result;
use zbus::Connection;
use zbus::fdo::ObjectManagerProxy;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use crate::model::{Manager, ManagerClaim};

const NETWORKD: &str = "org.freedesktop.network1";
const IWD: &str = "net.connman.iwd";
const NM: &str = "org.freedesktop.NetworkManager";

/// Claims per interface index. `names` maps index to interface name, which
/// iwd and NetworkManager identify adapters by.
pub async fn scan(
    bus: &Connection,
    names: &[(u32, String)],
) -> Result<HashMap<u32, Vec<ManagerClaim>>> {
    let mut claims: HashMap<u32, Vec<ManagerClaim>> = HashMap::new();
    let mut add = |index: u32, manager, state: String| {
        claims
            .entry(index)
            .or_default()
            .push(ManagerClaim { manager, state });
    };
    let index_of = |name: &str| names.iter().find(|(_, n)| n == name).map(|(i, _)| *i);

    if has_owner(bus, IWD).await? {
        for (name, state) in iwd(bus).await? {
            if let Some(i) = index_of(&name) {
                add(i, Manager::Iwd, state);
            }
        }
    }
    if has_owner(bus, NETWORKD).await? {
        for (index, state) in networkd(bus).await? {
            add(index, Manager::Networkd, state);
        }
    }
    if has_owner(bus, NM).await? {
        for (name, state) in network_manager(bus).await? {
            if let Some(i) = index_of(&name) {
                add(i, Manager::NetworkManager, state);
            }
        }
    }
    Ok(claims)
}

async fn has_owner(bus: &Connection, name: &str) -> Result<bool> {
    let reply = bus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(name,),
        )
        .await?;
    Ok(reply.body().deserialize()?)
}

async fn property<T>(bus: &Connection, dest: &str, path: &str, iface: &str, name: &str) -> Result<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    let reply = bus
        .call_method(
            Some(dest),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, name),
        )
        .await?;
    let value: OwnedValue = reply.body().deserialize()?;
    T::try_from(value).map_err(|e| e.into().into())
}

/// Links networkd manages, with their administrative state. `unmanaged`
/// links are left out: networkd lists every link but has not claimed those.
async fn networkd(bus: &Connection) -> Result<Vec<(u32, String)>> {
    let reply = bus
        .call_method(
            Some(NETWORKD),
            "/org/freedesktop/network1",
            Some("org.freedesktop.network1.Manager"),
            "ListLinks",
            &(),
        )
        .await?;
    let links: Vec<(i32, String, OwnedObjectPath)> = reply.body().deserialize()?;
    let mut out = Vec::new();
    for (index, _name, path) in links {
        let state: String = property(
            bus,
            NETWORKD,
            path.as_str(),
            "org.freedesktop.network1.Link",
            "AdministrativeState",
        )
        .await?;
        if state != "unmanaged" {
            out.push((index as u32, state));
        }
    }
    Ok(out)
}

/// Wi-Fi devices iwd knows, by interface name, with the station state
/// (`connected`, `disconnected`, ...) or why there is none.
async fn iwd(bus: &Connection) -> Result<Vec<(String, String)>> {
    let objects = ObjectManagerProxy::builder(bus)
        .destination(IWD)?
        .path("/")?
        .build()
        .await?
        .get_managed_objects()
        .await?;
    let mut out = Vec::new();
    for ifaces in objects.values() {
        let Some(device) = ifaces.get("net.connman.iwd.Device") else {
            continue;
        };
        let Some(name) = device
            .get("Name")
            .and_then(|v| String::try_from(v.clone()).ok())
        else {
            continue;
        };
        let powered = device
            .get("Powered")
            .and_then(|v| bool::try_from(v.clone()).ok())
            .unwrap_or(true);
        let station = ifaces
            .get("net.connman.iwd.Station")
            .and_then(|s| s.get("State"))
            .and_then(|v| String::try_from(v.clone()).ok());
        let state = match (powered, station) {
            (false, _) => "powered off".to_owned(),
            (true, Some(state)) => state,
            (true, None) => device
                .get("Mode")
                .and_then(|v| String::try_from(v.clone()).ok())
                .map_or_else(|| "no station".to_owned(), |m| format!("{m} mode")),
        };
        out.push((name, state));
    }
    Ok(out)
}

/// Devices NetworkManager manages, by interface name.
async fn network_manager(bus: &Connection) -> Result<Vec<(String, String)>> {
    let reply = bus
        .call_method(
            Some(NM),
            "/org/freedesktop/NetworkManager",
            Some("org.freedesktop.NetworkManager"),
            "GetDevices",
            &(),
        )
        .await?;
    let devices: Vec<OwnedObjectPath> = reply.body().deserialize()?;
    let iface = "org.freedesktop.NetworkManager.Device";
    let mut out = Vec::new();
    for path in devices {
        let path = path.as_str();
        let managed: bool = property(bus, NM, path, iface, "Managed").await?;
        if !managed {
            continue;
        }
        let name: String = property(bus, NM, path, iface, "Interface").await?;
        let state: u32 = property(bus, NM, path, iface, "State").await?;
        out.push((name, nm_state_label(state).to_owned()));
    }
    Ok(out)
}

/// `NMDeviceState` values.
fn nm_state_label(state: u32) -> &'static str {
    match state {
        10 => "unmanaged",
        20 => "unavailable",
        30 => "disconnected",
        40..=90 => "connecting",
        100 => "activated",
        110 => "deactivating",
        120 => "failed",
        _ => "unknown",
    }
}
