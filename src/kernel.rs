//! Assembles a [`NetState`] from rtnetlink, nl80211, sysfs, the system bus
//! and `/etc/resolv.conf`. Only rtnetlink is essential; the other sources
//! degrade to "unknown" with a note on stderr.

use std::io;
use std::path::Path;

use crate::dbus::Bus;
use crate::model::{Adapter, AdapterKind, NetState};
use crate::nl80211::Nl80211;
use crate::rtnl::{Link, Rtnl};
use crate::{dns, managers};

pub fn read() -> io::Result<NetState> {
    let mut rtnl = Rtnl::open()?;
    let links = rtnl.links()?;
    let addresses = rtnl.addresses()?;
    let default_routes = rtnl.default_routes()?;

    let wifi = match Nl80211::open().and_then(|nl| nl.map(|mut nl| nl.links()).transpose()) {
        Ok(wifi) => wifi.unwrap_or_default(),
        Err(e) => {
            eprintln!("cableguy: nl80211: {e}");
            Default::default()
        }
    };

    let mut adapters: Vec<Adapter> = links.into_iter().map(adapter).collect();
    for a in &mut adapters {
        a.addresses = addresses
            .iter()
            .filter(|(index, _)| *index == a.index)
            .map(|(_, addr)| addr.clone())
            .collect();
        if a.kind == AdapterKind::Wifi {
            a.wifi = Some(wifi.get(&a.index).cloned().unwrap_or_default());
        }
    }

    let names: Vec<(u32, String)> = adapters.iter().map(|a| (a.index, a.name.clone())).collect();
    let claims = Bus::system().and_then(|mut bus| managers::scan(&mut bus, &names));
    let managers_known = match claims {
        Ok(mut claims) => {
            for a in &mut adapters {
                a.managers = claims.remove(&a.index).unwrap_or_default();
            }
            true
        }
        Err(e) => {
            eprintln!("cableguy: system bus: {e}");
            false
        }
    };

    let nameservers = std::fs::read_to_string(dns::RESOLV_CONF)
        .map(|text| dns::parse_resolv_conf(&text))
        .unwrap_or_default();

    Ok(NetState {
        adapters,
        default_routes,
        nameservers,
        managers_known,
    })
}

fn adapter(link: Link) -> Adapter {
    Adapter {
        index: link.index,
        kind: classify(&link),
        name: link.name,
        mac: link.mac,
        admin_up: link.admin_up,
        carrier: link.carrier,
        oper_state: link.oper_state.to_owned(),
        addresses: Vec::new(),
        wifi: None,
        managers: Vec::new(),
    }
}

/// Physical adapters have a backing device in sysfs; Wi-Fi ones also a
/// `phy80211` link, USB ones a device on the usb bus.
fn classify(link: &Link) -> AdapterKind {
    if link.loopback {
        return AdapterKind::Loopback;
    }
    let sys = Path::new("/sys/class/net").join(&link.name);
    if !sys.join("device").exists() {
        return AdapterKind::Virtual(link.info_kind.clone().unwrap_or_default());
    }
    if sys.join("phy80211").exists() || sys.join("wireless").exists() {
        return AdapterKind::Wifi;
    }
    let usb = std::fs::canonicalize(sys.join("device/subsystem"))
        .ok()
        .is_some_and(|p| p.file_name().is_some_and(|n| n == "usb"));
    if usb {
        AdapterKind::UsbEthernet
    } else {
        AdapterKind::Ethernet
    }
}
