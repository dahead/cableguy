//! Which network manager claims which adapter, read from the system bus.
//! Read-only; every service is checked with `NameHasOwner` first so the query
//! never D-Bus-activates a manager that is not running.

use std::collections::HashMap;
use std::io;

use crate::dbus::{Bus, Value};
use crate::model::{Manager, ManagerClaim};

const NETWORKD: &str = "org.freedesktop.network1";
const IWD: &str = "net.connman.iwd";
const NM: &str = "org.freedesktop.NetworkManager";

/// Claims per interface index. `names` maps index to interface name, which
/// iwd and NetworkManager identify adapters by.
pub fn scan(bus: &mut Bus, names: &[(u32, String)]) -> io::Result<HashMap<u32, Vec<ManagerClaim>>> {
    let index_of = |name: &str| names.iter().find(|(_, n)| n == name).map(|(i, _)| *i);
    let mut claims: HashMap<u32, Vec<ManagerClaim>> = HashMap::new();
    let mut add = |index: Option<u32>, manager, state: String| {
        if let Some(index) = index {
            claims
                .entry(index)
                .or_default()
                .push(ManagerClaim { manager, state });
        }
    };

    if bus.name_has_owner(IWD)? {
        for (name, state) in iwd(bus)? {
            add(index_of(&name), Manager::Iwd, state);
        }
    }
    if bus.name_has_owner(NETWORKD)? {
        for (index, state) in networkd(bus)? {
            add(Some(index), Manager::Networkd, state);
        }
    }
    if bus.name_has_owner(NM)? {
        for (name, state) in network_manager(bus)? {
            add(index_of(&name), Manager::NetworkManager, state);
        }
    }
    Ok(claims)
}

/// Links networkd manages, with their administrative state. `unmanaged`
/// links are left out: networkd lists every link but has not claimed those.
fn networkd(bus: &mut Bus) -> io::Result<Vec<(u32, String)>> {
    let reply = bus.call(
        NETWORKD,
        "/org/freedesktop/network1",
        "org.freedesktop.network1.Manager",
        "ListLinks",
        &[],
    )?;
    let mut out = Vec::new();
    for link in reply.first().map(Value::items).unwrap_or_default() {
        let (Some(index), Some(path)) = (
            link.items().first().and_then(Value::u32),
            link.items().get(2).and_then(Value::str),
        ) else {
            continue;
        };
        let state = bus.property(
            NETWORKD,
            path,
            "org.freedesktop.network1.Link",
            "AdministrativeState",
        )?;
        let state = state.str().unwrap_or("unknown");
        if state != "unmanaged" {
            out.push((index, state.to_owned()));
        }
    }
    Ok(out)
}

/// Wi-Fi devices iwd knows, by interface name, with the station state
/// (`connected`, `disconnected`, ...) or why there is none.
fn iwd(bus: &mut Bus) -> io::Result<Vec<(String, String)>> {
    let reply = bus.call(
        IWD,
        "/",
        "org.freedesktop.DBus.ObjectManager",
        "GetManagedObjects",
        &[],
    )?;
    let mut out = Vec::new();
    // a{oa{sa{sv}}}: object path -> interface -> properties
    for object in reply.first().map(Value::items).unwrap_or_default() {
        let Some(ifaces) = object.items().get(1) else {
            continue;
        };
        let Some(device) = ifaces.get("net.connman.iwd.Device") else {
            continue;
        };
        let Some(name) = device.get("Name").and_then(Value::str) else {
            continue;
        };
        let powered = device.get("Powered").and_then(Value::bool).unwrap_or(true);
        let station = ifaces
            .get("net.connman.iwd.Station")
            .and_then(|s| s.get("State"))
            .and_then(Value::str);
        let state = match (powered, station) {
            (false, _) => "powered off".to_owned(),
            (true, Some(state)) => state.to_owned(),
            (true, None) => device
                .get("Mode")
                .and_then(Value::str)
                .map_or_else(|| "no station".to_owned(), |m| format!("{m} mode")),
        };
        out.push((name.to_owned(), state));
    }
    Ok(out)
}

/// Devices NetworkManager manages, by interface name.
fn network_manager(bus: &mut Bus) -> io::Result<Vec<(String, String)>> {
    let reply = bus.call(
        NM,
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
        "GetDevices",
        &[],
    )?;
    let iface = "org.freedesktop.NetworkManager.Device";
    let mut out = Vec::new();
    for path in reply.first().map(Value::items).unwrap_or_default() {
        let Some(path) = path.str() else { continue };
        if bus.property(NM, path, iface, "Managed")?.bool() != Some(true) {
            continue;
        }
        let name = bus.property(NM, path, iface, "Interface")?;
        let state = bus.property(NM, path, iface, "State")?;
        if let Some(name) = name.str() {
            out.push((
                name.to_owned(),
                nm_state_label(state.u32().unwrap_or(0)).to_owned(),
            ));
        }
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
