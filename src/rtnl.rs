//! rtnetlink dumps: links, addresses and default routes, decoded from the
//! kernel's `ifinfomsg` / `ifaddrmsg` / `rtmsg` structures.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use crate::model::{AddrScope, Address, DefaultRoute, Family};
use crate::netlink::{self, Socket, attr_str, attr_u32, attrs};

const RTM_GETLINK: u16 = 18;
const RTM_GETADDR: u16 = 22;
const RTM_GETROUTE: u16 = 26;
const RTM_NEWLINK: u16 = 16;
const RTM_NEWADDR: u16 = 20;
const RTM_NEWROUTE: u16 = 24;

const AF_UNSPEC: u8 = 0;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;

const IFF_UP: u32 = 0x1;
const IFF_LOWER_UP: u32 = 0x1_0000;
const ARPHRD_LOOPBACK: u16 = 772;

const IFLA_ADDRESS: u16 = 1;
const IFLA_IFNAME: u16 = 3;
const IFLA_OPERSTATE: u16 = 16;
const IFLA_LINKINFO: u16 = 18;
const IFLA_INFO_KIND: u16 = 1;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_CACHEINFO: u16 = 6;

const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RTA_PRIORITY: u16 = 6;
const RTA_MULTIPATH: u16 = 9;
const RTA_TABLE: u16 = 15;
const RT_TABLE_MAIN: u32 = 254;
const RTN_UNICAST: u8 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub index: u32,
    pub name: String,
    pub mac: Option<String>,
    pub admin_up: bool,
    pub carrier: bool,
    pub loopback: bool,
    pub oper_state: &'static str,
    /// `IFLA_INFO_KIND` for virtual links: `bridge`, `veth`, `wireguard`, ...
    pub info_kind: Option<String>,
}

pub struct Rtnl {
    socket: Socket,
}

impl Rtnl {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            socket: Socket::open(netlink::NETLINK_ROUTE)?,
        })
    }

    pub fn links(&mut self) -> io::Result<Vec<Link>> {
        let msgs = self.socket.dump(RTM_GETLINK, &[0; 16])?;
        Ok(msgs
            .iter()
            .filter(|m| m.kind == RTM_NEWLINK)
            .filter_map(|m| parse_link(&m.payload))
            .collect())
    }

    /// Every address with the interface index it belongs to.
    pub fn addresses(&mut self) -> io::Result<Vec<(u32, Address)>> {
        let mut req = [0u8; 8];
        req[0] = AF_UNSPEC;
        let msgs = self.socket.dump(RTM_GETADDR, &req)?;
        Ok(msgs
            .iter()
            .filter(|m| m.kind == RTM_NEWADDR)
            .filter_map(|m| parse_address(&m.payload))
            .collect())
    }

    /// Default routes of the main table, both families.
    pub fn default_routes(&mut self) -> io::Result<Vec<DefaultRoute>> {
        let mut out = Vec::new();
        for family in [AF_INET, AF_INET6] {
            let mut req = [0u8; 12];
            req[0] = family;
            for m in self.socket.dump(RTM_GETROUTE, &req)? {
                if m.kind == RTM_NEWROUTE {
                    out.extend(parse_default_route(&m.payload));
                }
            }
        }
        Ok(out)
    }
}

pub fn parse_link(p: &[u8]) -> Option<Link> {
    if p.len() < 16 {
        return None;
    }
    let link_type = u16::from_ne_bytes([p[2], p[3]]);
    let index = netlink::u32_at(p, 4);
    let flags = netlink::u32_at(p, 8);
    let mut link = Link {
        index,
        name: String::new(),
        mac: None,
        admin_up: flags & IFF_UP != 0,
        carrier: flags & IFF_LOWER_UP != 0,
        loopback: link_type == ARPHRD_LOOPBACK,
        oper_state: "UNKNOWN",
        info_kind: None,
    };
    for (kind, value) in attrs(&p[16..]) {
        match kind {
            IFLA_IFNAME => link.name = attr_str(value),
            IFLA_ADDRESS if value.len() == 6 => link.mac = Some(format_mac(value)),
            IFLA_OPERSTATE => link.oper_state = oper_state(value.first().copied().unwrap_or(0)),
            IFLA_LINKINFO => {
                link.info_kind = attrs(value)
                    .find(|(k, _)| *k == IFLA_INFO_KIND)
                    .map(|(_, v)| attr_str(v));
            }
            _ => {}
        }
    }
    Some(link)
}

/// RFC 2863 operational states, as `ip link` prints them.
fn oper_state(code: u8) -> &'static str {
    match code {
        1 => "NOTPRESENT",
        2 => "DOWN",
        3 => "LOWERLAYERDOWN",
        4 => "TESTING",
        5 => "DORMANT",
        6 => "UP",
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

fn ip_from(family: u8, value: &[u8]) -> Option<IpAddr> {
    match family {
        AF_INET => Some(Ipv4Addr::from(<[u8; 4]>::try_from(value.get(..4)?).ok()?).into()),
        AF_INET6 => Some(Ipv6Addr::from(<[u8; 16]>::try_from(value.get(..16)?).ok()?).into()),
        _ => None,
    }
}

pub fn parse_address(p: &[u8]) -> Option<(u32, Address)> {
    if p.len() < 8 {
        return None;
    }
    let family = p[0];
    let prefix_len = p[1];
    let index = netlink::u32_at(p, 4);
    let (mut address, mut local, mut valid) = (None, None, None);
    for (kind, value) in attrs(&p[8..]) {
        match kind {
            IFA_ADDRESS => address = ip_from(family, value),
            // On point-to-point links IFA_ADDRESS is the peer; IFA_LOCAL is ours.
            IFA_LOCAL => local = ip_from(family, value),
            // struct ifa_cacheinfo { ifa_prefered, ifa_valid, cstamp, tstamp }
            IFA_CACHEINFO if value.len() >= 8 => valid = Some(netlink::u32_at(value, 4)),
            _ => {}
        }
    }
    let ip = local.or(address)?;
    Some((
        index,
        Address {
            scope: AddrScope::of(&ip),
            ip,
            prefix_len,
            valid_for: valid
                .filter(|&v| v != u32::MAX)
                .map(|v| Duration::from_secs(v.into())),
        },
    ))
}

pub fn parse_default_route(p: &[u8]) -> Option<DefaultRoute> {
    if p.len() < 12 {
        return None;
    }
    let (family, dst_len, table, protocol, kind) = (p[0], p[1], p[4], p[5], p[7]);
    if dst_len != 0 || kind != RTN_UNICAST {
        return None;
    }
    let mut table = u32::from(table);
    let (mut ifindex, mut gateway, mut metric) = (None, None, 0);
    for (attr, value) in attrs(&p[12..]) {
        match attr {
            RTA_TABLE => table = attr_u32(value).unwrap_or(table),
            RTA_OIF => ifindex = attr_u32(value),
            RTA_GATEWAY => gateway = ip_from(family, value),
            RTA_PRIORITY => metric = attr_u32(value).unwrap_or(0),
            // struct rtnexthop { len u16, flags u8, hops u8, ifindex i32 }
            RTA_MULTIPATH if value.len() >= 8 => {
                ifindex = ifindex.or(Some(netlink::u32_at(value, 4)));
            }
            _ => {}
        }
    }
    if table != RT_TABLE_MAIN {
        return None;
    }
    Some(DefaultRoute {
        family: if family == AF_INET6 {
            Family::V6
        } else {
            Family::V4
        },
        ifindex,
        gateway,
        metric,
        protocol: protocol_label(protocol),
    })
}

fn protocol_label(code: u8) -> String {
    match code {
        1 => "redirect".to_owned(),
        2 => "kernel".to_owned(),
        3 => "boot".to_owned(),
        4 => "static".to_owned(),
        9 => "ra".to_owned(),
        16 => "dhcp".to_owned(),
        other => format!("proto {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netlink::push_attr;

    #[test]
    fn link_message() {
        let mut p = vec![0u8; 16];
        p[2..4].copy_from_slice(&1u16.to_ne_bytes()); // ARPHRD_ETHER
        p[4..8].copy_from_slice(&4u32.to_ne_bytes());
        p[8..12].copy_from_slice(&(IFF_UP | IFF_LOWER_UP).to_ne_bytes());
        push_attr(&mut p, IFLA_IFNAME, b"wlan0\0");
        push_attr(&mut p, IFLA_ADDRESS, &[0x10, 0x6f, 0xd9, 0xdd, 0x07, 0x09]);
        push_attr(&mut p, IFLA_OPERSTATE, &[6]);
        let link = parse_link(&p).unwrap();
        assert_eq!(link.index, 4);
        assert_eq!(link.name, "wlan0");
        assert_eq!(link.mac.as_deref(), Some("10:6f:d9:dd:07:09"));
        assert!(link.admin_up && link.carrier && !link.loopback);
        assert_eq!(link.oper_state, "UP");
        assert_eq!(link.info_kind, None);
    }

    #[test]
    fn link_kind_from_nested_linkinfo() {
        let mut p = vec![0u8; 16];
        p[8..12].copy_from_slice(&IFF_UP.to_ne_bytes());
        let mut info = Vec::new();
        push_attr(&mut info, IFLA_INFO_KIND, b"wireguard\0");
        push_attr(&mut p, 0x8000 | IFLA_LINKINFO, &info);
        let link = parse_link(&p).unwrap();
        assert_eq!(link.info_kind.as_deref(), Some("wireguard"));
        assert!(!link.carrier);
    }

    #[test]
    fn ipv4_address_prefers_local() {
        let mut p = vec![AF_INET, 24, 0x80, 0, 4, 0, 0, 0];
        p[4..8].copy_from_slice(&4u32.to_ne_bytes());
        push_attr(&mut p, IFA_ADDRESS, &[10, 0, 0, 2]);
        push_attr(&mut p, IFA_LOCAL, &[10, 0, 0, 1]);
        let mut cache = Vec::new();
        for v in [u32::MAX, u32::MAX, 1, 1] {
            cache.extend_from_slice(&v.to_ne_bytes());
        }
        push_attr(&mut p, IFA_CACHEINFO, &cache);
        let (index, a) = parse_address(&p).unwrap();
        assert_eq!(index, 4);
        assert_eq!(a.ip.to_string(), "10.0.0.1");
        assert_eq!(a.prefix_len, 24);
        assert_eq!(a.valid_for, None, "infinite lifetime is static");
    }

    #[test]
    fn ipv6_address_with_lifetime() {
        let mut p = vec![AF_INET6, 64, 0, 0, 0, 0, 0, 0];
        p[4..8].copy_from_slice(&3u32.to_ne_bytes());
        let ip: Ipv6Addr = "fd8e::1".parse().unwrap();
        push_attr(&mut p, IFA_ADDRESS, &ip.octets());
        let mut cache = Vec::new();
        for v in [1714u32, 1714, 1, 1] {
            cache.extend_from_slice(&v.to_ne_bytes());
        }
        push_attr(&mut p, IFA_CACHEINFO, &cache);
        let (_, a) = parse_address(&p).unwrap();
        assert_eq!(a.scope, AddrScope::UniqueLocal);
        assert_eq!(a.valid_for, Some(Duration::from_secs(1714)));
    }

    fn rtmsg(family: u8, dst_len: u8, table: u8, protocol: u8) -> Vec<u8> {
        vec![
            family,
            dst_len,
            0,
            0,
            table,
            protocol,
            0,
            RTN_UNICAST,
            0,
            0,
            0,
            0,
        ]
    }

    #[test]
    fn default_route() {
        let mut p = rtmsg(AF_INET, 0, 254, 16);
        push_attr(&mut p, RTA_TABLE, &254u32.to_ne_bytes());
        push_attr(&mut p, RTA_GATEWAY, &[192, 168, 178, 1]);
        push_attr(&mut p, RTA_OIF, &4u32.to_ne_bytes());
        push_attr(&mut p, RTA_PRIORITY, &600u32.to_ne_bytes());
        let r = parse_default_route(&p).unwrap();
        assert_eq!(r.family, Family::V4);
        assert_eq!(r.ifindex, Some(4));
        assert_eq!(r.gateway.unwrap().to_string(), "192.168.178.1");
        assert_eq!(r.metric, 600);
        assert_eq!(r.protocol, "dhcp");
    }

    #[test]
    fn non_default_and_other_tables_are_skipped() {
        assert!(parse_default_route(&rtmsg(AF_INET, 24, 254, 2)).is_none());
        assert!(parse_default_route(&rtmsg(AF_INET, 0, 255, 2)).is_none());
        let mut vrf = rtmsg(AF_INET, 0, 252, 4);
        push_attr(&mut vrf, RTA_TABLE, &1000u32.to_ne_bytes());
        assert!(parse_default_route(&vrf).is_none());
    }

    #[test]
    fn multipath_route_takes_first_hop_interface() {
        let mut p = rtmsg(AF_INET6, 0, 254, 9);
        let mut hop = vec![8, 0, 0, 0];
        hop.extend_from_slice(&7u32.to_ne_bytes());
        push_attr(&mut p, RTA_MULTIPATH, &hop);
        let r = parse_default_route(&p).unwrap();
        assert_eq!(
            (r.family, r.ifindex, r.protocol.as_str()),
            (Family::V6, Some(7), "ra")
        );
    }
}
