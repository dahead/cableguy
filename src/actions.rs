//! The action subcommands. Each one changes state through [`Control`], then
//! waits until the kernel shows the result settling; printing the new
//! overview is left to the caller. Which step `fix` takes next is decided by
//! [`next_fix_step`] on plain data, so the ladder is testable without a
//! live kernel.

use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::control::{Control, LinkOp};
use crate::model::{Adapter, AdapterKind, Manager, NetState};
use crate::status::{self, DnsState, State};
use crate::{dns, kernel};

/// Longest wait for a change to show, per step.
const SETTLE: Duration = Duration::from_secs(10);
/// A wired link that comes up without carrier has no cable; waiting longer
/// for an address would be pointless.
const NO_CARRIER_GRACE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(250);
/// Upper bound on `fix` steps, in case an adapter keeps flapping.
const MAX_FIX_STEPS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Up(String),
    Down(String),
    Connect(String, Option<String>),
    Disconnect(String),
    Reconnect(String),
    Repair(String),
    Prefer(String),
    Fix,
}

impl Action {
    /// The subcommand `verb` with its arguments; `None` if `verb` is not one.
    pub fn parse(verb: &str, args: &[String]) -> Option<Result<Self, String>> {
        let adapter = |make: fn(String) -> Action| match args {
            [a] => Ok(make(a.clone())),
            _ => Err(format!("{verb} needs exactly one adapter")),
        };
        Some(match verb {
            "up" => adapter(Action::Up),
            "down" => adapter(Action::Down),
            "disconnect" => adapter(Action::Disconnect),
            "reconnect" => adapter(Action::Reconnect),
            "repair" => adapter(Action::Repair),
            "prefer" => adapter(Action::Prefer),
            "connect" => match args {
                [a] => Ok(Action::Connect(a.clone(), None)),
                [a, ssid] => Ok(Action::Connect(a.clone(), Some(ssid.clone()))),
                _ => Err("connect needs an adapter and optionally a network name".to_owned()),
            },
            "fix" if args.is_empty() => Ok(Action::Fix),
            "fix" => Err("fix takes no arguments".to_owned()),
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    Connect,
    Disconnect,
    Reconnect,
    Repair,
    Prefer,
}

impl Step {
    fn word(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Connect => "connect",
            Self::Disconnect => "disconnect",
            Self::Reconnect => "reconnect",
            Self::Repair => "repair",
            Self::Prefer => "prefer",
        }
    }
}

pub fn run(ctl: &mut Control, action: &Action, dns_name: &str) -> Result<(), String> {
    let (step, spec, ssid) = match action {
        Action::Fix => return fix(ctl, dns_name),
        Action::Up(a) => (Step::Up, a, None),
        Action::Down(a) => (Step::Down, a, None),
        Action::Connect(a, ssid) => (Step::Connect, a, ssid.as_deref()),
        Action::Disconnect(a) => (Step::Disconnect, a, None),
        Action::Reconnect(a) => (Step::Reconnect, a, None),
        Action::Repair(a) => (Step::Repair, a, None),
        Action::Prefer(a) => (Step::Prefer, a, None),
    };
    let net = read()?;
    let adapter = resolve(&net, spec)?;
    perform(ctl, &net, adapter, step, ssid)
}

fn read() -> Result<NetState, String> {
    kernel::read().map_err(|e| format!("reading network state: {e}"))
}

/// An adapter by interface name, or by label (`LAN`, `USB-LAN`, `WLAN`, any
/// case) if exactly one physical adapter carries it.
pub fn resolve<'a>(net: &'a NetState, spec: &str) -> Result<&'a Adapter, String> {
    if let Some(a) = net.adapters.iter().find(|a| a.name == spec) {
        return Ok(a);
    }
    let matches: Vec<&Adapter> = net
        .adapters
        .iter()
        .filter(|a| a.is_physical() && a.kind.tag().eq_ignore_ascii_case(spec))
        .collect();
    match matches[..] {
        [a] => Ok(a),
        [] => Err(format!("no adapter {spec:?}")),
        _ => {
            let names: Vec<&str> = matches.iter().map(|a| a.name.as_str()).collect();
            Err(format!(
                "{spec} matches several adapters ({}); name one",
                names.join(", ")
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Networkd,
    /// iwd, and whether networkd also manages the link (addresses, DHCP).
    Iwd { networkd: bool },
}

/// The manager cableguy talks to for `a`, or why there is none.
fn backend(net: &NetState, a: &Adapter) -> Result<Backend, String> {
    let claimed = |m: Manager| a.managers.iter().any(|c| c.manager == m);
    let backend = match a.kind {
        AdapterKind::Wifi if claimed(Manager::Iwd) => Some(Backend::Iwd {
            networkd: claimed(Manager::Networkd),
        }),
        AdapterKind::Ethernet | AdapterKind::UsbEthernet if claimed(Manager::Networkd) => {
            Some(Backend::Networkd)
        }
        _ => None,
    };
    backend.ok_or_else(|| {
        if !net.managers_known {
            format!("could not ask the system bus who manages {}", a.name)
        } else if claimed(Manager::NetworkManager) {
            format!("{} is managed by NetworkManager, which cableguy cannot drive yet", a.name)
        } else if a.kind == AdapterKind::Wifi {
            format!("{} is not managed by iwd", a.name)
        } else {
            format!("{} is not managed by systemd-networkd", a.name)
        }
    })
}

fn perform(
    ctl: &mut Control,
    net: &NetState,
    a: &Adapter,
    step: Step,
    ssid: Option<&str>,
) -> Result<(), String> {
    let backend = backend(net, a)?;
    let wifi = matches!(backend, Backend::Iwd { .. });
    let fail = |e: std::io::Error| format!("{} {}: {e}", step.word(), a.name);
    match step {
        Step::Up => {
            up(ctl, a, wifi).map_err(fail)?;
            settle(a.index, Goal::Usable);
        }
        Step::Down => {
            down(ctl, a, wifi).map_err(fail)?;
            settle(a.index, Goal::Down);
        }
        Step::Connect => {
            if !wifi {
                return Err(format!("connect is for Wi-Fi; use `up {}`", a.name));
            }
            ctl.wifi_connect(&a.name, ssid).map_err(fail)?;
            settle(a.index, Goal::Usable);
        }
        Step::Disconnect => {
            if !wifi {
                return Err(format!("disconnect is for Wi-Fi; use `down {}`", a.name));
            }
            ctl.wifi_disconnect(&a.name).map_err(fail)?;
            settle(a.index, Goal::Down);
        }
        Step::Reconnect => {
            down(ctl, a, wifi).map_err(fail)?;
            settle(a.index, Goal::Down);
            up(ctl, a, wifi).map_err(fail)?;
            settle(a.index, Goal::Usable);
        }
        Step::Repair => {
            match backend {
                Backend::Networkd => ctl.link(LinkOp::Reconfigure, a.index).map_err(fail)?,
                Backend::Iwd { networkd } => {
                    ctl.wifi_power(&a.name, false).map_err(fail)?;
                    ctl.wifi_power(&a.name, true).map_err(fail)?;
                    settle(a.index, Goal::Carrier);
                    if networkd {
                        ctl.link(LinkOp::Reconfigure, a.index).map_err(fail)?;
                    }
                }
            }
            settle(a.index, Goal::Usable);
        }
        Step::Prefer => prefer(ctl, net, a)?,
    }
    Ok(())
}

fn up(ctl: &mut Control, a: &Adapter, wifi: bool) -> std::io::Result<()> {
    if wifi {
        ctl.wifi_power(&a.name, true)
    } else {
        ctl.link(LinkOp::Up, a.index)
    }
}

fn down(ctl: &mut Control, a: &Adapter, wifi: bool) -> std::io::Result<()> {
    if wifi {
        ctl.wifi_power(&a.name, false)
    } else {
        ctl.link(LinkOp::Down, a.index)
    }
}

/// Makes `target` carry the default route by taking every other physical
/// adapter with a default route out: Wi-Fi is disconnected, wired links are
/// taken down. Route metrics are left alone.
fn prefer(ctl: &mut Control, net: &NetState, target: &Adapter) -> Result<(), String> {
    if net.default_routes_of(target.index).next().is_none() {
        return Err(format!(
            "{} has no default route; taking the others out would leave no way out",
            target.name
        ));
    }
    let others = net.adapters.iter().filter(|a| {
        a.index != target.index
            && a.is_physical()
            && net.default_routes_of(a.index).next().is_some()
    });
    for other in others {
        let step = if other.kind == AdapterKind::Wifi {
            Step::Disconnect
        } else {
            Step::Down
        };
        perform(ctl, net, other, step, None)?;
    }
    settle(target.index, Goal::Online);
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Goal {
    /// `online` or `standby`.
    Usable,
    Online,
    Down,
    Carrier,
}

/// Polls the kernel until adapter `index` reaches `goal`, it vanishes, or
/// [`SETTLE`] has passed.
fn settle(index: u32, goal: Goal) {
    let start = Instant::now();
    while start.elapsed() < SETTLE {
        sleep(POLL);
        let Ok(net) = kernel::read() else { continue };
        let Some(a) = net.adapter(index) else { return };
        let state = status::adapter(&net, a).state;
        let reached = match goal {
            Goal::Usable => {
                matches!(state, State::Online | State::Standby)
                    || (a.kind != AdapterKind::Wifi
                        && a.admin_up
                        && !a.carrier
                        && start.elapsed() > NO_CARRIER_GRACE)
            }
            Goal::Online => state == State::Online,
            Goal::Down => state == State::Down,
            Goal::Carrier => a.carrier,
        };
        if reached {
            return;
        }
    }
}

/// Auto repair: one step at a time, re-measuring after each, until an
/// adapter is `online` and DNS is `ok` or nothing is left to try. A failing
/// step is reported and the ladder goes on.
fn fix(ctl: &mut Control, dns_name: &str) -> Result<(), String> {
    let mut tried = Vec::new();
    for _ in 0..MAX_FIX_STEPS {
        let net = read()?;
        let dns_ok = status::dns(&dns::check(dns_name, &net.nameservers)).0 == DnsState::Ok;
        let Some((index, step)) = next_fix_step(&net, dns_ok, &tried) else {
            return Ok(());
        };
        tried.push((index, step));
        let a = net.adapter(index).expect("chosen from this snapshot");
        eprintln!("cableguy: fix: {} {}", step.word(), a.name);
        if let Err(e) = perform(ctl, &net, a, step, None) {
            eprintln!("cableguy: fix: {e}");
        }
    }
    Ok(())
}

/// The next step `fix` takes, or `None` when done. An ambiguous default
/// route is settled first by preferring a wired adapter. Then, unless some
/// adapter is `online` and DNS is `ok`, adapters that are neither `online`
/// nor `standby` are worked on, LAN before USB-LAN before Wi-Fi, each
/// climbing gently to hard: switched off → `up`, Wi-Fi not associated →
/// `connect`, broken → `repair`, still broken → `reconnect`. A step already
/// in `tried` is not repeated.
pub fn next_fix_step(net: &NetState, dns_ok: bool, tried: &[(u32, Step)]) -> Option<(u32, Step)> {
    let untried = |index: u32, step: Step| !tried.contains(&(index, step));
    let drivable = |a: &&Adapter| backend(net, a).is_ok();
    let rank = |a: &Adapter| match a.kind {
        AdapterKind::Ethernet => 0,
        AdapterKind::UsbEthernet => 1,
        _ => 2,
    };

    for ambiguity in status::route_ambiguities(net) {
        let wired = ambiguity
            .ifindexes
            .iter()
            .filter_map(|&i| net.adapter(i))
            .filter(|a| matches!(a.kind, AdapterKind::Ethernet | AdapterKind::UsbEthernet))
            .filter(drivable)
            .min_by_key(|a| (rank(a), a.index));
        if let Some(a) = wired
            && untried(a.index, Step::Prefer)
        {
            return Some((a.index, Step::Prefer));
        }
    }

    let physical = || net.adapters.iter().filter(|a| a.is_physical());
    let online = physical().any(|a| status::adapter(net, a).state == State::Online);
    if online && dns_ok {
        return None;
    }

    let mut candidates: Vec<&Adapter> = physical().filter(drivable).collect();
    candidates.sort_by_key(|a| (rank(a), a.index));
    for a in candidates {
        let state = status::adapter(net, a).state;
        if matches!(state, State::Online | State::Standby) {
            continue;
        }
        let broken = state == State::Broken;
        let ladder = [
            (!a.admin_up).then_some(Step::Up),
            (a.admin_up && a.kind == AdapterKind::Wifi && !a.carrier).then_some(Step::Connect),
            broken.then_some(Step::Repair),
            broken.then_some(Step::Reconnect),
        ];
        if let Some(step) = ladder
            .into_iter()
            .flatten()
            .find(|&step| untried(a.index, step))
        {
            return Some((a.index, step));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::model::{AddrScope, Address, DefaultRoute, Family, ManagerClaim};

    fn adapter(index: u32, kind: AdapterKind) -> Adapter {
        let ip: IpAddr = "192.168.1.10".parse().unwrap();
        let managers = match kind {
            AdapterKind::Wifi => vec![Manager::Iwd, Manager::Networkd],
            _ => vec![Manager::Networkd],
        };
        Adapter {
            index,
            name: format!("if{index}"),
            kind,
            mac: None,
            admin_up: true,
            carrier: true,
            oper_state: "UP".into(),
            addresses: vec![Address {
                scope: AddrScope::of(&ip),
                ip,
                prefix_len: 24,
                valid_for: None,
            }],
            wifi: None,
            managers: managers
                .into_iter()
                .map(|manager| ManagerClaim {
                    manager,
                    state: "configured".into(),
                })
                .collect(),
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

    /// Unplugged from the dock: the USB-LAN adapter is gone, Wi-Fi is
    /// associated but has no address and no route.
    fn undocked() -> NetState {
        let mut wifi = adapter(3, AdapterKind::Wifi);
        wifi.addresses.clear();
        net(vec![wifi], vec![])
    }

    #[test]
    fn undocked_wifi_climbs_repair_then_reconnect() {
        let n = undocked();
        assert_eq!(next_fix_step(&n, false, &[]), Some((3, Step::Repair)));
        let tried = [(3, Step::Repair)];
        assert_eq!(next_fix_step(&n, false, &tried), Some((3, Step::Reconnect)));
        let tried = [(3, Step::Repair), (3, Step::Reconnect)];
        assert_eq!(next_fix_step(&n, false, &tried), None);
    }

    #[test]
    fn switched_off_wifi_is_switched_on_then_connected() {
        let mut wifi = adapter(3, AdapterKind::Wifi);
        wifi.admin_up = false;
        wifi.carrier = false;
        let n = net(vec![wifi.clone()], vec![]);
        assert_eq!(next_fix_step(&n, false, &[]), Some((3, Step::Up)));
        wifi.admin_up = true;
        let n = net(vec![wifi], vec![]);
        assert_eq!(next_fix_step(&n, false, &[(3, Step::Up)]), Some((3, Step::Connect)));
    }

    #[test]
    fn lan_before_wifi_and_unplugged_lan_is_skipped() {
        let mut lan = adapter(2, AdapterKind::Ethernet);
        lan.addresses.clear();
        let mut wifi = adapter(3, AdapterKind::Wifi);
        wifi.addresses.clear();
        let n = net(vec![wifi.clone(), lan.clone()], vec![]);
        assert_eq!(next_fix_step(&n, false, &[]), Some((2, Step::Repair)));
        lan.carrier = false;
        let n = net(vec![wifi, lan], vec![]);
        assert_eq!(next_fix_step(&n, false, &[]), Some((3, Step::Repair)));
    }

    #[test]
    fn online_with_working_dns_is_done() {
        let mut wifi = adapter(3, AdapterKind::Wifi);
        wifi.admin_up = false;
        let n = net(vec![adapter(2, AdapterKind::Ethernet), wifi], vec![route(2, 100)]);
        assert_eq!(next_fix_step(&n, true, &[]), None);
        // DNS failing: keep going with the adapters that have problems.
        assert_eq!(next_fix_step(&n, false, &[]), Some((3, Step::Up)));
    }

    #[test]
    fn ambiguous_route_prefers_the_lan_once() {
        let n = net(
            vec![adapter(2, AdapterKind::Ethernet), adapter(3, AdapterKind::Wifi)],
            vec![route(2, 1024), route(3, 1024)],
        );
        assert_eq!(next_fix_step(&n, true, &[]), Some((2, Step::Prefer)));
        assert_eq!(next_fix_step(&n, true, &[(2, Step::Prefer)]), None);
    }

    #[test]
    fn adapters_without_a_supported_manager_are_left_alone() {
        let mut usb = adapter(4, AdapterKind::UsbEthernet);
        usb.addresses.clear();
        usb.managers.clear();
        let n = net(vec![usb], vec![]);
        assert_eq!(next_fix_step(&n, false, &[]), None);
        assert!(backend(&n, &n.adapters[0]).unwrap_err().contains("not managed"));
    }

    #[test]
    fn resolve_by_name_or_unique_label() {
        let n = net(
            vec![
                adapter(2, AdapterKind::Ethernet),
                adapter(3, AdapterKind::Wifi),
                adapter(4, AdapterKind::UsbEthernet),
                adapter(5, AdapterKind::UsbEthernet),
            ],
            vec![],
        );
        assert_eq!(resolve(&n, "if3").unwrap().index, 3);
        assert_eq!(resolve(&n, "wlan").unwrap().index, 3);
        assert_eq!(resolve(&n, "LAN").unwrap().index, 2);
        assert!(resolve(&n, "USB-LAN").unwrap_err().contains("if4, if5"));
        assert!(resolve(&n, "eth9").is_err());
    }

    #[test]
    fn parse_subcommands() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            Action::parse("connect", &args(&["WLAN", "home"])),
            Some(Ok(Action::Connect("WLAN".into(), Some("home".into()))))
        );
        assert_eq!(Action::parse("fix", &[]), Some(Ok(Action::Fix)));
        assert!(Action::parse("down", &[]).unwrap().is_err());
        assert!(Action::parse("fix", &args(&["x"])).unwrap().is_err());
        assert_eq!(Action::parse("frobnicate", &[]), None);
    }
}
