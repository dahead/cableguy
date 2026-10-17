//! The one-word verdicts of the compact output: per adapter `online`,
//! `standby`, `down` or `broken` with a short reason, and `ok`, `degraded` or
//! `fail` for DNS.

use crate::model::{Adapter, AdapterKind, DnsReport, Family, Manager, NetState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Carries the default route in use.
    Online,
    /// Usable, but not carrying traffic right now.
    Standby,
    /// No cable, switched off, or not associated.
    Down,
    /// A link is present but does not work.
    Broken,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Standby => "standby",
            Self::Down => "down",
            Self::Broken => "broken",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    pub reason: Option<&'static str>,
}

fn status(state: State, reason: Option<&'static str>) -> Status {
    Status { state, reason }
}

pub fn adapter(net: &NetState, a: &Adapter) -> Status {
    if !a.admin_up {
        return status(State::Down, Some("switched off"));
    }
    if !a.carrier {
        let reason = if a.kind == AdapterKind::Wifi {
            "not connected"
        } else {
            "no cable"
        };
        return status(State::Down, Some(reason));
    }
    let failed = a
        .managers
        .iter()
        .any(|m| m.manager == Manager::Networkd && m.state == "failed");
    if failed {
        return status(State::Broken, Some("config failed"));
    }
    // Loopback and virtual links are fine with host-scope or link-local
    // addresses; only physical adapters need one that reaches further.
    let addressed = if a.is_physical() {
        a.has_usable_address()
    } else {
        !a.addresses.is_empty()
    };
    if !addressed {
        let unmanaged = net.managers_known && a.managers.is_empty() && a.is_physical();
        return status(
            State::Broken,
            Some(if unmanaged { "unmanaged" } else { "no address" }),
        );
    }
    let in_use = net.route_in_use();
    if in_use.is_some_and(|r| r.ifindex == Some(a.index)) {
        return status(State::Online, None);
    }
    if net.default_routes_of(a.index).next().is_some() {
        return status(State::Standby, None);
    }
    if in_use.is_some() {
        status(State::Standby, Some("local only"))
    } else {
        status(State::Broken, Some("no gateway"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsState {
    Ok,
    Degraded,
    Fail,
}

impl DnsState {
    pub fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::Fail => "fail",
        }
    }
}

/// Verdict and how many servers answered, e.g. `(Degraded, 3, 4)`.
pub fn dns(report: &DnsReport) -> (DnsState, usize, usize) {
    let total = report.servers.len();
    let ok = report.servers.iter().filter(|s| s.outcome.is_ok()).count();
    let state = match ok {
        0 => DnsState::Fail,
        n if n == total => DnsState::Ok,
        _ => DnsState::Degraded,
    };
    (state, ok, total)
}

/// A family whose lowest-metric default route exists on several adapters:
/// which one carries traffic is then up to the kernel's tie-breaking.
#[derive(Debug, PartialEq, Eq)]
pub struct Ambiguity {
    pub family: Family,
    pub ifindexes: Vec<u32>,
    pub metric: u32,
}

pub fn route_ambiguities(net: &NetState) -> Vec<Ambiguity> {
    let mut out = Vec::new();
    for family in [Family::V4, Family::V6] {
        let routes = net.default_routes.iter().filter(|r| r.family == family);
        let Some(metric) = routes.clone().map(|r| r.metric).min() else {
            continue;
        };
        let mut ifindexes: Vec<u32> = routes
            .filter(|r| r.metric == metric)
            .filter_map(|r| r.ifindex)
            .collect();
        ifindexes.sort_unstable();
        ifindexes.dedup();
        if ifindexes.len() > 1 {
            out.push(Ambiguity {
                family,
                ifindexes,
                metric,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::model::{AddrScope, Address, DefaultRoute, Family, ManagerClaim, WifiLink};

    fn addr(s: &str) -> Address {
        let ip: IpAddr = s.parse().unwrap();
        Address {
            scope: AddrScope::of(&ip),
            ip,
            prefix_len: 24,
            valid_for: None,
        }
    }

    fn adapter_named(index: u32, kind: AdapterKind) -> Adapter {
        Adapter {
            index,
            name: format!("if{index}"),
            kind,
            mac: None,
            admin_up: true,
            carrier: true,
            oper_state: "UP".into(),
            addresses: vec![addr("192.168.1.10")],
            wifi: None,
            managers: vec![ManagerClaim {
                manager: Manager::Networkd,
                state: "configured".into(),
            }],
        }
    }

    fn route(ifindex: u32, metric: u32) -> DefaultRoute {
        DefaultRoute {
            family: Family::V4,
            ifindex: Some(ifindex),
            gateway: None,
            metric,
            protocol: "dhcp".into(),
        }
    }

    fn net(adapters: Vec<Adapter>, default_routes: Vec<DefaultRoute>) -> NetState {
        NetState {
            adapters,
            default_routes,
            nameservers: vec![],
            managers_known: true,
        }
    }

    fn of(n: &NetState, index: u32) -> Status {
        adapter(n, n.adapter(index).unwrap())
    }

    #[test]
    fn docked_laptop_lan_online_wifi_standby() {
        let mut wifi = adapter_named(3, AdapterKind::Wifi);
        wifi.wifi = Some(WifiLink {
            ssid: Some("office".into()),
            ..Default::default()
        });
        let n = net(
            vec![adapter_named(2, AdapterKind::UsbEthernet), wifi],
            vec![route(2, 100), route(3, 600)],
        );
        assert_eq!(of(&n, 2), status(State::Online, None));
        assert_eq!(of(&n, 3), status(State::Standby, None));
    }

    #[test]
    fn down_reasons() {
        let mut off = adapter_named(2, AdapterKind::Ethernet);
        off.admin_up = false;
        let mut unplugged = adapter_named(3, AdapterKind::Ethernet);
        unplugged.carrier = false;
        let mut wifi = adapter_named(4, AdapterKind::Wifi);
        wifi.carrier = false;
        let n = net(vec![off, unplugged, wifi], vec![]);
        assert_eq!(of(&n, 2).reason, Some("switched off"));
        assert_eq!(of(&n, 3).reason, Some("no cable"));
        assert_eq!(of(&n, 4), status(State::Down, Some("not connected")));
    }

    #[test]
    fn broken_reasons() {
        let mut no_addr = adapter_named(2, AdapterKind::Wifi);
        no_addr.addresses = vec![addr("fe80::1")];
        let mut unmanaged = adapter_named(3, AdapterKind::UsbEthernet);
        unmanaged.addresses.clear();
        unmanaged.managers.clear();
        let mut failed = adapter_named(4, AdapterKind::Ethernet);
        failed.managers[0].state = "failed".into();
        let gatewayless = adapter_named(5, AdapterKind::Ethernet);
        let n = net(vec![no_addr, unmanaged, failed, gatewayless], vec![]);
        assert_eq!(of(&n, 2), status(State::Broken, Some("no address")));
        assert_eq!(of(&n, 3).reason, Some("unmanaged"));
        assert_eq!(of(&n, 4).reason, Some("config failed"));
        assert_eq!(of(&n, 5).reason, Some("no gateway"));
    }

    #[test]
    fn address_without_route_while_other_adapter_routes_is_local_only() {
        let n = net(
            vec![
                adapter_named(2, AdapterKind::Ethernet),
                adapter_named(3, AdapterKind::Ethernet),
            ],
            vec![route(2, 100)],
        );
        assert_eq!(of(&n, 3), status(State::Standby, Some("local only")));
    }

    #[test]
    fn loopback_with_host_address_is_not_broken() {
        let mut lo = adapter_named(1, AdapterKind::Loopback);
        lo.addresses = vec![addr("127.0.0.1"), addr("::1")];
        lo.managers.clear();
        let n = net(
            vec![lo, adapter_named(2, AdapterKind::Ethernet)],
            vec![route(2, 100)],
        );
        assert_eq!(of(&n, 1), status(State::Standby, Some("local only")));
    }

    #[test]
    fn equal_lowest_metric_is_ambiguous() {
        let adapters = vec![
            adapter_named(2, AdapterKind::Ethernet),
            adapter_named(3, AdapterKind::Wifi),
        ];
        let tie = net(adapters.clone(), vec![route(3, 1024), route(2, 1024)]);
        assert_eq!(
            route_ambiguities(&tie),
            [Ambiguity {
                family: Family::V4,
                ifindexes: vec![2, 3],
                metric: 1024
            }]
        );
        let failover = net(adapters.clone(), vec![route(2, 100), route(3, 600)]);
        assert!(route_ambiguities(&failover).is_empty());
        // A tie behind a clear winner does not matter.
        let behind = net(adapters, vec![route(2, 100), route(2, 600), route(3, 600)]);
        assert!(route_ambiguities(&behind).is_empty());
    }

    #[test]
    fn dns_verdicts() {
        use crate::model::{DnsOutcome, DnsServerResult};
        use std::time::Duration;
        let report = |outcomes: Vec<DnsOutcome>| DnsReport {
            name: "example.com".into(),
            servers: outcomes
                .into_iter()
                .map(|outcome| DnsServerResult {
                    server: "10.0.0.1".parse().unwrap(),
                    outcome,
                })
                .collect(),
        };
        let ok = || DnsOutcome::Answered {
            rtt: Duration::ZERO,
            answers: 1,
            nxdomain: false,
        };
        assert_eq!(dns(&report(vec![ok(), ok()])), (DnsState::Ok, 2, 2));
        assert_eq!(
            dns(&report(vec![ok(), DnsOutcome::Timeout])),
            (DnsState::Degraded, 1, 2)
        );
        assert_eq!(
            dns(&report(vec![DnsOutcome::Timeout])),
            (DnsState::Fail, 0, 1)
        );
        assert_eq!(dns(&report(vec![])), (DnsState::Fail, 0, 0));
    }
}
