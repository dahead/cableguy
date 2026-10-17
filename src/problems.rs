//! Problem detection. Each kind of problem is one [`Check`]; [`detect`] runs
//! them all over a snapshot. Checks only look at plain data from
//! [`crate::model`], so they are tested with hand-built states.

use std::collections::BTreeMap;

use crate::model::{Adapter, AdapterKind, DnsReport, Family, Manager, NetState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub severity: Severity,
    /// Adapter the problem belongs to; `None` for system-wide problems.
    pub adapter: Option<String>,
    pub title: String,
    pub detail: String,
}

/// Everything a check may look at. `dns` is `None` while no check has
/// finished yet.
pub struct Input<'a> {
    pub net: &'a NetState,
    pub dns: Option<&'a DnsReport>,
}

impl Input<'_> {
    fn has_default_route(&self) -> bool {
        !self.net.default_routes.is_empty()
    }

    /// Losing this adapter only matters when nothing else provides a way out.
    fn severity_unless_routed(&self, otherwise: Severity) -> Severity {
        if self.has_default_route() {
            Severity::Info
        } else {
            otherwise
        }
    }
}

pub trait Check {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>);
}

pub fn all_checks() -> Vec<Box<dyn Check>> {
    vec![
        Box::new(LinkDown),
        Box::new(NoAddress),
        Box::new(NoDefaultRoute),
        Box::new(DuplicateDefaultRoute),
        Box::new(Dns),
        Box::new(Unmanaged),
        Box::new(ManagerFailed),
    ]
}

/// Runs every check; the result is ordered most severe first.
pub fn detect(checks: &[Box<dyn Check>], input: &Input<'_>) -> Vec<Problem> {
    let mut out = Vec::new();
    for check in checks {
        check.check(input, &mut out);
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.severity));
    out
}

fn physical(net: &NetState) -> impl Iterator<Item = &Adapter> {
    net.adapters.iter().filter(|a| a.is_physical())
}

fn problem(severity: Severity, adapter: &Adapter, title: &str, detail: String) -> Problem {
    Problem {
        severity,
        adapter: Some(adapter.name.clone()),
        title: title.to_owned(),
        detail,
    }
}

/// Adapter down, no cable, or Wi-Fi not associated.
pub struct LinkDown;

impl Check for LinkDown {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        for a in physical(input.net) {
            if !a.admin_up {
                out.push(problem(
                    input.severity_unless_routed(Severity::Warning),
                    a,
                    "Adapter is switched off",
                    format!("{} is administratively down.", a.name),
                ));
            } else if !a.carrier {
                let (title, detail) = if a.kind == AdapterKind::Wifi {
                    (
                        "Wi-Fi not connected",
                        format!("{} is on but not associated with any network.", a.name),
                    )
                } else {
                    (
                        "No cable",
                        format!(
                            "{} is up but sees no carrier: cable unplugged, or the other end is off.",
                            a.name
                        ),
                    )
                };
                out.push(problem(
                    input.severity_unless_routed(Severity::Warning),
                    a,
                    title,
                    detail,
                ));
            }
        }
    }
}

/// Link is there but the adapter has no address beyond link-local.
pub struct NoAddress;

impl Check for NoAddress {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        for a in physical(input.net) {
            if a.admin_up && a.carrier && !a.has_usable_address() {
                let what = if a.kind == AdapterKind::Wifi {
                    "associated"
                } else {
                    "connected"
                };
                out.push(problem(
                    input.severity_unless_routed(Severity::Error),
                    a,
                    "Link but no address",
                    format!(
                        "{} is {what} but has no IPv4 or global IPv6 address; DHCP or \
                         router advertisements did not complete.",
                        a.name
                    ),
                ));
            }
        }
    }
}

/// No default route at all: nothing beyond the local networks is reachable.
pub struct NoDefaultRoute;

impl Check for NoDefaultRoute {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        if input.has_default_route() {
            return;
        }
        let addressed: Vec<&str> = physical(input.net)
            .filter(|a| a.carrier && a.has_usable_address())
            .map(|a| a.name.as_str())
            .collect();
        let detail = if addressed.is_empty() {
            "No adapter has a usable connection, so there is no way to the internet.".to_owned()
        } else {
            format!(
                "{} has an address but no gateway; only the local network is reachable.",
                addressed.join(", ")
            )
        };
        out.push(Problem {
            severity: Severity::Error,
            adapter: None,
            title: "No default route".to_owned(),
            detail,
        });
    }
}

/// Default routes of one family on more than one adapter.
pub struct DuplicateDefaultRoute;

impl Check for DuplicateDefaultRoute {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        let mut by_family: BTreeMap<Family, Vec<_>> = BTreeMap::new();
        for r in &input.net.default_routes {
            by_family.entry(r.family).or_default().push(r);
        }
        for routes in by_family.values() {
            let mut ifaces: Vec<Option<u32>> = routes.iter().map(|r| r.ifindex).collect();
            ifaces.sort();
            ifaces.dedup();
            if ifaces.len() < 2 {
                continue;
            }
            let name = |idx: Option<u32>| {
                idx.and_then(|i| input.net.adapter(i))
                    .map_or_else(|| "?".to_owned(), |a| a.name.clone())
            };
            let mut sorted = routes.clone();
            sorted.sort_by_key(|r| r.metric);
            let list = sorted
                .iter()
                .map(|r| format!("{} (metric {})", name(r.ifindex), r.metric))
                .collect::<Vec<_>>()
                .join(", ");
            let tie =
                sorted[0].metric == sorted[1].metric && sorted[0].ifindex != sorted[1].ifindex;
            // Different metrics are a normal failover setup (docked laptop
            // with Wi-Fi still up); only a tie is a real ambiguity.
            let (severity, verdict) = if tie {
                (
                    Severity::Warning,
                    "Equal metrics: which adapter carries traffic is not predictable.".to_owned(),
                )
            } else {
                (
                    Severity::Info,
                    format!("Traffic uses {}.", name(sorted[0].ifindex)),
                )
            };
            out.push(Problem {
                severity,
                adapter: None,
                title: format!("Several {} default routes", sorted[0].family.label()),
                detail: format!("{list}. {verdict}"),
            });
        }
    }
}

/// Nameservers missing or not answering.
pub struct Dns;

impl Check for Dns {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        if input.net.nameservers.is_empty() {
            out.push(Problem {
                severity: Severity::Error,
                adapter: None,
                title: "No DNS servers".to_owned(),
                detail: "/etc/resolv.conf lists no nameserver.".to_owned(),
            });
            return;
        }
        let Some(report) = input.dns else { return };
        let failed: Vec<String> = report
            .servers
            .iter()
            .filter(|s| !s.outcome.is_ok())
            .map(|s| s.server.to_string())
            .collect();
        if failed.is_empty() {
            return;
        }
        let (severity, title) = if failed.len() == report.servers.len() {
            (Severity::Error, "DNS not answering")
        } else {
            (Severity::Warning, "Some DNS servers not answering")
        };
        out.push(Problem {
            severity,
            adapter: None,
            title: title.to_owned(),
            detail: format!("No answer for {} from {}.", report.name, failed.join(", ")),
        });
    }
}

/// A physical adapter no supported network manager has claimed.
pub struct Unmanaged;

impl Check for Unmanaged {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        if !input.net.managers_known {
            return;
        }
        for a in physical(input.net) {
            if a.managers.is_empty() {
                out.push(problem(
                    Severity::Warning,
                    a,
                    "Not managed",
                    format!(
                        "No network manager is configuring {}; it will not get an address \
                         on its own. For systemd-networkd this usually means no .network \
                         file matches it.",
                        a.name
                    ),
                ));
            }
        }
    }
}

/// networkd gave up configuring an adapter.
pub struct ManagerFailed;

impl Check for ManagerFailed {
    fn check(&self, input: &Input<'_>, out: &mut Vec<Problem>) {
        for a in physical(input.net) {
            let failed = a
                .managers
                .iter()
                .any(|m| m.manager == Manager::Networkd && m.state == "failed");
            if failed {
                out.push(problem(
                    Severity::Error,
                    a,
                    "Configuration failed",
                    format!("systemd-networkd reports configuring {} failed.", a.name),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use super::*;
    use crate::model::{
        AddrScope, Address, DefaultRoute, DnsOutcome, DnsServerResult, ManagerClaim, WifiLink,
    };

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn addr(s: &str, prefix_len: u8) -> Address {
        let ip = ip(s);
        Address {
            scope: AddrScope::of(&ip),
            ip,
            prefix_len,
            valid_for: None,
        }
    }

    fn networkd(state: &str) -> ManagerClaim {
        ManagerClaim {
            manager: Manager::Networkd,
            state: state.to_owned(),
        }
    }

    fn ethernet(index: u32, name: &str) -> Adapter {
        Adapter {
            index,
            name: name.to_owned(),
            kind: AdapterKind::Ethernet,
            mac: None,
            admin_up: true,
            carrier: true,
            oper_state: "UP".to_owned(),
            addresses: vec![addr("192.168.1.10", 24), addr("fe80::1", 64)],
            wifi: None,
            managers: vec![networkd("configured")],
        }
    }

    fn wifi(index: u32, name: &str) -> Adapter {
        Adapter {
            kind: AdapterKind::Wifi,
            wifi: Some(WifiLink {
                ssid: Some("office".to_owned()),
                signal_dbm: Some(-60),
                freq_mhz: Some(5180),
            }),
            managers: vec![
                ManagerClaim {
                    manager: Manager::Iwd,
                    state: "connected".to_owned(),
                },
                networkd("configured"),
            ],
            ..ethernet(index, name)
        }
    }

    fn route(ifindex: u32, metric: u32) -> DefaultRoute {
        DefaultRoute {
            family: Family::V4,
            ifindex: Some(ifindex),
            gateway: Some(ip("192.168.1.1")),
            metric,
            protocol: "dhcp".to_owned(),
        }
    }

    fn state(adapters: Vec<Adapter>, default_routes: Vec<DefaultRoute>) -> NetState {
        NetState {
            adapters,
            default_routes,
            nameservers: vec![ip("192.168.1.1")],
            managers_known: true,
        }
    }

    fn run(net: &NetState, dns: Option<&DnsReport>) -> Vec<Problem> {
        detect(&all_checks(), &Input { net, dns })
    }

    fn titles(problems: &[Problem]) -> Vec<&str> {
        problems.iter().map(|p| p.title.as_str()).collect()
    }

    fn dns_report(outcomes: Vec<DnsOutcome>) -> DnsReport {
        DnsReport {
            name: "example.com".to_owned(),
            servers: outcomes
                .into_iter()
                .enumerate()
                .map(|(i, outcome)| DnsServerResult {
                    server: IpAddr::V4(Ipv4Addr::new(10, 0, 0, i as u8 + 1)),
                    outcome,
                })
                .collect(),
        }
    }

    fn answered() -> DnsOutcome {
        DnsOutcome::Answered {
            rtt: Duration::from_millis(5),
            answers: 1,
            nxdomain: false,
        }
    }

    #[test]
    fn healthy_system_has_no_problems() {
        let net = state(vec![ethernet(2, "enp7s0")], vec![route(2, 100)]);
        let dns = dns_report(vec![answered()]);
        assert!(run(&net, Some(&dns)).is_empty());
    }

    /// The dock scenario: LAN gone, Wi-Fi associated but without address.
    #[test]
    fn undocked_laptop_with_unconfigured_wifi() {
        let mut w = wifi(3, "wlan0");
        w.addresses = vec![addr("fe80::2", 64)];
        let net = state(vec![w], vec![]);
        let problems = run(&net, None);
        assert_eq!(
            titles(&problems),
            ["Link but no address", "No default route"]
        );
        assert!(problems.iter().all(|p| p.severity == Severity::Error));
        assert!(problems[0].detail.contains("associated"));
    }

    #[test]
    fn unplugged_cable_is_info_while_wifi_routes() {
        let mut e = ethernet(2, "enp7s0");
        e.carrier = false;
        e.addresses.clear();
        let net = state(vec![e, wifi(3, "wlan0")], vec![route(3, 600)]);
        let problems = run(&net, None);
        assert_eq!(titles(&problems), ["No cable"]);
        assert_eq!(problems[0].severity, Severity::Info);
        assert_eq!(problems[0].adapter.as_deref(), Some("enp7s0"));
    }

    #[test]
    fn unplugged_cable_is_warning_without_any_route() {
        let mut e = ethernet(2, "enp7s0");
        e.carrier = false;
        e.addresses.clear();
        let problems = run(&state(vec![e], vec![]), None);
        let no_cable = problems.iter().find(|p| p.title == "No cable").unwrap();
        assert_eq!(no_cable.severity, Severity::Warning);
    }

    #[test]
    fn wifi_without_association() {
        let mut w = wifi(3, "wlan0");
        w.carrier = false;
        w.wifi = Some(WifiLink::default());
        w.addresses.clear();
        let net = state(vec![ethernet(2, "enp7s0"), w], vec![route(2, 100)]);
        assert_eq!(titles(&run(&net, None)), ["Wi-Fi not connected"]);
    }

    #[test]
    fn admin_down_adapter() {
        let mut e = ethernet(2, "enp7s0");
        e.admin_up = false;
        e.carrier = false;
        let problems = run(&state(vec![e, wifi(3, "wlan0")], vec![route(3, 600)]), None);
        assert_eq!(titles(&problems), ["Adapter is switched off"]);
    }

    #[test]
    fn ipv4_link_local_only_counts_as_no_address() {
        let mut e = ethernet(2, "enp7s0");
        e.addresses = vec![addr("169.254.3.4", 16)];
        let problems = run(&state(vec![e], vec![]), None);
        assert!(titles(&problems).contains(&"Link but no address"));
        let no_route = problems
            .iter()
            .find(|p| p.title == "No default route")
            .unwrap();
        assert!(
            no_route
                .detail
                .contains("No adapter has a usable connection")
        );
    }

    #[test]
    fn address_without_gateway() {
        let net = state(vec![ethernet(2, "enp7s0")], vec![]);
        let problems = run(&net, None);
        assert_eq!(titles(&problems), ["No default route"]);
        assert!(problems[0].detail.starts_with("enp7s0 has an address"));
    }

    #[test]
    fn duplicate_default_routes_name_the_winner() {
        let net = state(
            vec![ethernet(2, "enp7s0"), wifi(3, "wlan0")],
            vec![route(3, 600), route(2, 100)],
        );
        let problems = run(&net, None);
        assert_eq!(titles(&problems), ["Several IPv4 default routes"]);
        assert_eq!(problems[0].severity, Severity::Info);
        assert_eq!(
            problems[0].detail,
            "enp7s0 (metric 100), wlan0 (metric 600). Traffic uses enp7s0."
        );
    }

    #[test]
    fn duplicate_default_routes_with_equal_metric() {
        let net = state(
            vec![ethernet(2, "enp7s0"), wifi(3, "wlan0")],
            vec![route(2, 1024), route(3, 1024)],
        );
        let problems = run(&net, None);
        assert_eq!(problems[0].severity, Severity::Warning);
        assert!(problems[0].detail.contains("not predictable"));
    }

    #[test]
    fn two_default_routes_on_one_adapter_are_fine() {
        let net = state(
            vec![ethernet(2, "enp7s0")],
            vec![route(2, 100), route(2, 200)],
        );
        assert!(run(&net, None).is_empty());
    }

    #[test]
    fn ipv4_and_ipv6_defaults_on_different_adapters_are_fine() {
        let mut v6 = route(3, 600);
        v6.family = Family::V6;
        let net = state(
            vec![ethernet(2, "enp7s0"), wifi(3, "wlan0")],
            vec![route(2, 100), v6],
        );
        assert!(run(&net, None).is_empty());
    }

    #[test]
    fn dns_all_failing_is_error_some_failing_is_warning() {
        let net = state(vec![ethernet(2, "enp7s0")], vec![route(2, 100)]);

        let all = dns_report(vec![
            DnsOutcome::Timeout,
            DnsOutcome::Refused("SERVFAIL".into()),
        ]);
        let problems = run(&net, Some(&all));
        assert_eq!(titles(&problems), ["DNS not answering"]);
        assert_eq!(problems[0].severity, Severity::Error);
        assert_eq!(
            problems[0].detail,
            "No answer for example.com from 10.0.0.1, 10.0.0.2."
        );

        let some = dns_report(vec![answered(), DnsOutcome::Timeout]);
        let problems = run(&net, Some(&some));
        assert_eq!(titles(&problems), ["Some DNS servers not answering"]);
        assert_eq!(problems[0].severity, Severity::Warning);
    }

    #[test]
    fn nxdomain_counts_as_answering() {
        let net = state(vec![ethernet(2, "enp7s0")], vec![route(2, 100)]);
        let dns = dns_report(vec![DnsOutcome::Answered {
            rtt: Duration::from_millis(3),
            answers: 0,
            nxdomain: true,
        }]);
        assert!(run(&net, Some(&dns)).is_empty());
    }

    #[test]
    fn missing_nameservers() {
        let mut net = state(vec![ethernet(2, "enp7s0")], vec![route(2, 100)]);
        net.nameservers.clear();
        assert_eq!(titles(&run(&net, None)), ["No DNS servers"]);
    }

    #[test]
    fn fresh_usb_adapter_without_manager() {
        let mut usb = ethernet(5, "enp0s20f0u1");
        usb.kind = AdapterKind::UsbEthernet;
        usb.managers.clear();
        usb.addresses = vec![addr("fe80::5", 64)];
        let net = state(vec![wifi(3, "wlan0"), usb], vec![route(3, 600)]);
        let problems = run(&net, None);
        assert_eq!(titles(&problems), ["Not managed", "Link but no address"]);
        assert_eq!(problems[0].adapter.as_deref(), Some("enp0s20f0u1"));
    }

    #[test]
    fn unknown_ownership_is_not_reported_as_unmanaged() {
        let mut e = ethernet(2, "enp7s0");
        e.managers.clear();
        let mut net = state(vec![e], vec![route(2, 100)]);
        net.managers_known = false;
        assert!(run(&net, None).is_empty());
    }

    #[test]
    fn virtual_adapters_are_ignored() {
        let mut veth = ethernet(9, "veth0");
        veth.kind = AdapterKind::Virtual("veth".into());
        veth.carrier = false;
        veth.managers.clear();
        let net = state(vec![ethernet(2, "enp7s0"), veth], vec![route(2, 100)]);
        assert!(run(&net, None).is_empty());
    }

    #[test]
    fn networkd_failure_is_reported() {
        let mut e = ethernet(2, "enp7s0");
        e.managers = vec![networkd("failed")];
        let problems = run(&state(vec![e], vec![route(2, 100)]), None);
        assert_eq!(titles(&problems), ["Configuration failed"]);
    }
}
