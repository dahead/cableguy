//! Reading the network state. [`StateSource`] is the seam: [`KernelSource`]
//! asks the kernel over rtnetlink and nl80211 (plus sysfs for the adapter
//! type and the system bus for ownership); tests can substitute fixed data.

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use futures::TryStreamExt;
use rtnetlink::RouteMessageBuilder;
use rtnetlink::packet_route::address::{AddressAttribute, AddressMessage};
use rtnetlink::packet_route::link::{
    InfoKind, LinkAttribute, LinkFlags, LinkInfo, LinkLayerType, LinkMessage, State,
};
use rtnetlink::packet_route::route::{
    RouteAddress, RouteAttribute, RouteMessage, RouteProtocol, RouteType,
};
use wl_nl80211::{Nl80211Attr, Nl80211InterfaceType, Nl80211StationInfo};

use crate::dns;
use crate::managers;
use crate::model::{
    Adapter, AdapterKind, AddrScope, Address, DefaultRoute, Family, NetState, WifiLink,
};

const MAIN_TABLE: u32 = 254;

pub trait StateSource {
    /// A complete snapshot.
    fn read(&mut self) -> impl Future<Output = Result<NetState>>;

    /// Wi-Fi association and signal only, keyed by interface index; cheap
    /// enough to poll.
    fn read_wifi(&mut self) -> impl Future<Output = Result<HashMap<u32, WifiLink>>>;
}

pub struct KernelSource {
    route: rtnetlink::Handle,
    wifi: wl_nl80211::Nl80211Handle,
    bus: Option<zbus::Connection>,
}

impl KernelSource {
    /// Must be called inside a tokio runtime: the netlink connections are
    /// spawned onto it.
    pub async fn new() -> Result<Self> {
        let (conn, route, _) = rtnetlink::new_connection().context("opening rtnetlink")?;
        tokio::spawn(conn);
        let (conn, wifi, _) = wl_nl80211::new_connection().context("opening nl80211")?;
        tokio::spawn(conn);
        let bus = match zbus::Connection::system().await {
            Ok(bus) => Some(bus),
            Err(e) => {
                log::warn!("system bus unavailable, adapter ownership unknown: {e}");
                None
            }
        };
        Ok(Self { route, wifi, bus })
    }

    async fn links(&self) -> Result<Vec<LinkMessage>> {
        Ok(self.route.link().get().execute().try_collect().await?)
    }

    async fn addresses(&self) -> Result<Vec<AddressMessage>> {
        Ok(self.route.address().get().execute().try_collect().await?)
    }

    async fn routes(&self) -> Result<Vec<RouteMessage>> {
        let v4 = RouteMessageBuilder::<std::net::Ipv4Addr>::new().build();
        let v6 = RouteMessageBuilder::<std::net::Ipv6Addr>::new().build();
        let mut all: Vec<RouteMessage> = self.route.route().get(v4).execute().try_collect().await?;
        all.extend(
            self.route
                .route()
                .get(v6)
                .execute()
                .try_collect::<Vec<_>>()
                .await?,
        );
        Ok(all)
    }
}

impl StateSource for KernelSource {
    async fn read(&mut self) -> Result<NetState> {
        let links = self.links().await?;
        let addresses = self.addresses().await?;
        let routes = self.routes().await?;
        let wifi = self.read_wifi().await.unwrap_or_else(|e| {
            log::warn!("nl80211: {e:#}");
            HashMap::new()
        });

        let mut adapters: Vec<Adapter> = links.iter().map(adapter_from_link).collect();
        for a in &mut adapters {
            a.addresses = addresses
                .iter()
                .filter(|m| m.header.index == a.index)
                .filter_map(address_from_msg)
                .collect();
            if a.kind == AdapterKind::Wifi {
                a.wifi = Some(wifi.get(&a.index).cloned().unwrap_or_default());
            }
        }

        let managers_known = match &self.bus {
            Some(bus) => {
                let names: Vec<(u32, String)> =
                    adapters.iter().map(|a| (a.index, a.name.clone())).collect();
                match managers::scan(bus, &names).await {
                    Ok(mut claims) => {
                        for a in &mut adapters {
                            a.managers = claims.remove(&a.index).unwrap_or_default();
                        }
                        true
                    }
                    Err(e) => {
                        log::warn!("reading adapter ownership: {e:#}");
                        false
                    }
                }
            }
            None => false,
        };

        let nameservers = std::fs::read_to_string(dns::RESOLV_CONF)
            .map(|text| dns::parse_resolv_conf(&text))
            .unwrap_or_default();

        Ok(NetState {
            adapters,
            default_routes: routes.iter().filter_map(default_route_from_msg).collect(),
            nameservers,
            managers_known,
        })
    }

    async fn read_wifi(&mut self) -> Result<HashMap<u32, WifiLink>> {
        let ifaces: Vec<_> = self
            .wifi
            .interface()
            .get(Vec::new())
            .execute()
            .await
            .try_collect()
            .await?;
        let mut out = HashMap::new();
        for msg in ifaces {
            let attrs = &msg.payload.attributes;
            let mut index = None;
            let mut station = false;
            let mut link = WifiLink::default();
            for attr in attrs {
                match attr {
                    Nl80211Attr::IfIndex(i) => index = Some(*i),
                    Nl80211Attr::IfType(t) => station = *t == Nl80211InterfaceType::Station,
                    Nl80211Attr::Ssid(s) => link.ssid = Some(s.clone()),
                    Nl80211Attr::WiphyFreq(f) => link.freq_mhz = Some(*f),
                    _ => {}
                }
            }
            // P2P devices have no interface index; AP or monitor mode is not
            // a client connection.
            let Some(index) = index.filter(|_| station) else {
                continue;
            };
            if link.ssid.is_some() {
                link.signal_dbm = self.signal(index).await;
            }
            out.insert(index, link);
        }
        Ok(out)
    }
}

impl KernelSource {
    /// Averaged signal of the access point the interface is associated with.
    async fn signal(&self, index: u32) -> Option<i8> {
        let stations: Vec<_> = self
            .wifi
            .station()
            .dump(index)
            .execute()
            .await
            .try_collect()
            .await
            .ok()?;
        let info = stations
            .iter()
            .flat_map(|m| &m.payload.attributes)
            .find_map(|a| match a {
                Nl80211Attr::StationInfo(info) => Some(info),
                _ => None,
            })?;
        let avg = info.iter().find_map(|i| match i {
            Nl80211StationInfo::SignalAvg(s) => Some(*s),
            _ => None,
        });
        avg.or_else(|| {
            info.iter().find_map(|i| match i {
                Nl80211StationInfo::Signal(s) => Some(*s),
                _ => None,
            })
        })
    }
}

fn adapter_from_link(msg: &LinkMessage) -> Adapter {
    let flags = msg.header.flags;
    let mut name = String::new();
    let mut mac = None;
    let mut oper = State::Unknown;
    let mut info_kind = None;
    for attr in &msg.attributes {
        match attr {
            LinkAttribute::IfName(n) => name = n.clone(),
            LinkAttribute::Address(bytes) if bytes.len() == 6 => mac = Some(format_mac(bytes)),
            LinkAttribute::OperState(s) => oper = *s,
            LinkAttribute::LinkInfo(infos) => {
                info_kind = infos.iter().find_map(|i| match i {
                    LinkInfo::Kind(k) => Some(k.clone()),
                    _ => None,
                });
            }
            _ => {}
        }
    }
    let loopback = msg.header.link_layer_type == LinkLayerType::Loopback;
    Adapter {
        index: msg.header.index,
        kind: classify(&name, loopback, info_kind.as_ref()),
        name,
        mac,
        admin_up: flags.contains(LinkFlags::Up),
        carrier: flags.contains(LinkFlags::LowerUp),
        oper_state: oper_state_label(oper).to_owned(),
        addresses: Vec::new(),
        wifi: None,
        managers: Vec::new(),
    }
}

/// Physical adapters have a backing device in sysfs; Wi-Fi ones also a
/// `phy80211` link, USB ones a device on the usb bus.
fn classify(name: &str, loopback: bool, info_kind: Option<&InfoKind>) -> AdapterKind {
    if loopback {
        return AdapterKind::Loopback;
    }
    let sys = Path::new("/sys/class/net").join(name);
    if !sys.join("device").exists() {
        return AdapterKind::Virtual(info_kind.map(|k| k.to_string()).unwrap_or_default());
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

fn oper_state_label(state: State) -> &'static str {
    match state {
        State::Up => "UP",
        State::Down => "DOWN",
        State::Dormant => "DORMANT",
        State::LowerLayerDown => "LOWERLAYERDOWN",
        State::NotPresent => "NOTPRESENT",
        State::Testing => "TESTING",
        _ => "UNKNOWN",
    }
}

fn format_mac(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn address_from_msg(msg: &AddressMessage) -> Option<Address> {
    let mut address = None;
    let mut local = None;
    let mut valid = None;
    for attr in &msg.attributes {
        match attr {
            AddressAttribute::Address(ip) => address = Some(*ip),
            // On point-to-point links IFA_ADDRESS is the peer; IFA_LOCAL is ours.
            AddressAttribute::Local(ip) => local = Some(*ip),
            AddressAttribute::CacheInfo(c) => valid = Some(c.ifa_valid),
            _ => {}
        }
    }
    let ip: IpAddr = local.or(address)?;
    Some(Address {
        scope: AddrScope::of(&ip),
        ip,
        prefix_len: msg.header.prefix_len,
        valid_for: valid
            .filter(|&v| v != u32::MAX)
            .map(|v| Duration::from_secs(v.into())),
    })
}

fn default_route_from_msg(msg: &RouteMessage) -> Option<DefaultRoute> {
    let h = &msg.header;
    if h.destination_prefix_length != 0 || h.kind != RouteType::Unicast {
        return None;
    }
    let mut table = u32::from(h.table);
    let mut ifindex = None;
    let mut gateway = None;
    let mut metric = 0;
    for attr in &msg.attributes {
        match attr {
            RouteAttribute::Table(t) => table = *t,
            RouteAttribute::Oif(i) => ifindex = Some(*i),
            RouteAttribute::Gateway(g) => gateway = route_ip(g),
            RouteAttribute::Priority(p) => metric = *p,
            RouteAttribute::MultiPath(hops) => {
                if let Some(hop) = hops.first() {
                    ifindex = ifindex.or(Some(hop.interface_index));
                }
            }
            _ => {}
        }
    }
    if table != MAIN_TABLE {
        return None;
    }
    let family = match h.address_family {
        rtnetlink::packet_route::AddressFamily::Inet6 => Family::V6,
        _ => Family::V4,
    };
    Some(DefaultRoute {
        family,
        ifindex,
        gateway,
        metric,
        protocol: protocol_label(h.protocol),
    })
}

fn route_ip(addr: &RouteAddress) -> Option<IpAddr> {
    match addr {
        RouteAddress::Inet(v4) => Some((*v4).into()),
        RouteAddress::Inet6(v6) => Some((*v6).into()),
        _ => None,
    }
}

fn protocol_label(p: RouteProtocol) -> String {
    match p {
        RouteProtocol::Dhcp => "dhcp".to_owned(),
        RouteProtocol::Ra => "ra".to_owned(),
        RouteProtocol::Static => "static".to_owned(),
        RouteProtocol::Boot => "boot".to_owned(),
        RouteProtocol::Kernel => "kernel".to_owned(),
        other => format!("{other:?}").to_lowercase(),
    }
}
