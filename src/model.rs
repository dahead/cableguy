//! Plain data describing the network state. Everything the UI and the problem
//! checks look at lives here, so both can be fed hand-built values in tests.

use std::net::IpAddr;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetState {
    pub adapters: Vec<Adapter>,
    pub default_routes: Vec<DefaultRoute>,
    /// Nameservers from `/etc/resolv.conf`, in file order.
    pub nameservers: Vec<IpAddr>,
    /// `false` when the system bus could not be asked who manages what; the
    /// per-adapter `managers` lists are then empty without meaning "unmanaged".
    pub managers_known: bool,
}

impl NetState {
    pub fn adapter(&self, index: u32) -> Option<&Adapter> {
        self.adapters.iter().find(|a| a.index == index)
    }

    /// The default route the kernel uses for the internet: IPv4 first, then
    /// lowest metric.
    pub fn route_in_use(&self) -> Option<&DefaultRoute> {
        self.default_routes
            .iter()
            .min_by_key(|r| (r.family != Family::V4, r.metric))
    }

    pub fn default_routes_of(&self, index: u32) -> impl Iterator<Item = &DefaultRoute> {
        self.default_routes
            .iter()
            .filter(move |r| r.ifindex == Some(index))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Adapter {
    pub index: u32,
    pub name: String,
    pub kind: AdapterKind,
    pub mac: Option<String>,
    /// Administratively up (`ip link set up`).
    pub admin_up: bool,
    /// The kernel sees a lower-layer link: cable plugged in, or Wi-Fi associated.
    pub carrier: bool,
    /// Kernel operational state as `ip link` prints it, e.g. `UP`, `DOWN`, `DORMANT`.
    pub oper_state: String,
    pub addresses: Vec<Address>,
    pub wifi: Option<WifiLink>,
    pub managers: Vec<ManagerClaim>,
}

impl Adapter {
    pub fn is_physical(&self) -> bool {
        matches!(
            self.kind,
            AdapterKind::Ethernet | AdapterKind::UsbEthernet | AdapterKind::Wifi
        )
    }

    /// An address that can reach beyond the local link: global IPv4 or IPv6,
    /// IPv6 ULA included. IPv4 link-local (169.254/16) does not count.
    pub fn usable_addresses(&self) -> impl Iterator<Item = &Address> {
        self.addresses
            .iter()
            .filter(|a| matches!(a.scope, AddrScope::Global | AddrScope::UniqueLocal))
    }

    pub fn has_usable_address(&self) -> bool {
        self.usable_addresses().next().is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterKind {
    Ethernet,
    UsbEthernet,
    Wifi,
    Loopback,
    /// Bridges, veth, tun, WireGuard and the like; the string is the kernel's
    /// link kind when it reports one.
    Virtual(String),
}

impl AdapterKind {
    /// Short tag for the compact output.
    pub fn tag(&self) -> String {
        match self {
            Self::Ethernet => "LAN".to_owned(),
            Self::UsbEthernet => "USB-LAN".to_owned(),
            Self::Wifi => "WLAN".to_owned(),
            Self::Loopback => "LO".to_owned(),
            Self::Virtual(kind) if kind.is_empty() => "VIRTUAL".to_owned(),
            Self::Virtual(kind) => kind.to_uppercase(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Address {
    pub ip: IpAddr,
    pub prefix_len: u8,
    pub scope: AddrScope,
    /// Remaining valid lifetime for addresses that expire (DHCP, SLAAC);
    /// `None` for addresses without a lifetime (static configuration).
    pub valid_for: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrScope {
    Global,
    /// IPv6 fc00::/7.
    UniqueLocal,
    LinkLocal,
    Host,
}

impl AddrScope {
    pub fn of(ip: &IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) if v4.is_loopback() => Self::Host,
            IpAddr::V4(v4) if v4.is_link_local() => Self::LinkLocal,
            IpAddr::V4(_) => Self::Global,
            IpAddr::V6(v6) if v6.is_loopback() => Self::Host,
            IpAddr::V6(v6) if v6.is_unicast_link_local() => Self::LinkLocal,
            IpAddr::V6(v6) if v6.is_unique_local() => Self::UniqueLocal,
            IpAddr::V6(_) => Self::Global,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn label(self) -> &'static str {
        match self {
            Self::V4 => "IPv4",
            Self::V6 => "IPv6",
        }
    }
}

/// A default route in the main routing table.
#[derive(Debug, Clone, PartialEq)]
pub struct DefaultRoute {
    pub family: Family,
    /// Outgoing interface; `None` if the kernel did not report one.
    pub ifindex: Option<u32>,
    pub gateway: Option<IpAddr>,
    pub metric: u32,
    /// Who installed it, e.g. `dhcp`, `ra`, `static`.
    pub protocol: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WifiLink {
    /// Network the adapter is associated with; `None` when not associated.
    pub ssid: Option<String>,
    pub signal_dbm: Option<i8>,
    pub freq_mhz: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::enum_variant_names,
    reason = "NetworkManager is the product's name"
)]
pub enum Manager {
    Networkd,
    Iwd,
    NetworkManager,
}

impl Manager {
    pub fn label(self) -> &'static str {
        match self {
            Self::Networkd => "systemd-networkd",
            Self::Iwd => "iwd",
            Self::NetworkManager => "NetworkManager",
        }
    }
}

/// A network manager that has taken responsibility for an adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagerClaim {
    pub manager: Manager,
    /// The manager's own state word for the adapter, e.g. networkd's
    /// `configured` or iwd's `connected`.
    pub state: String,
}

/// Result of one DNS check round.
#[derive(Debug, Clone, PartialEq)]
pub struct DnsReport {
    pub name: String,
    pub servers: Vec<DnsServerResult>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DnsServerResult {
    pub server: IpAddr,
    pub outcome: DnsOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DnsOutcome {
    /// The server answered: `rcode` 0 (with `answers` records) or NXDOMAIN.
    Answered {
        rtt: Duration,
        answers: u16,
        nxdomain: bool,
    },
    /// The server replied with an error code such as SERVFAIL or REFUSED.
    Refused(String),
    Timeout,
    Error(String),
}

impl DnsOutcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Answered { .. })
    }
}
