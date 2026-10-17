//! Text output: the compact default (one line per adapter plus DNS) and the
//! `--details` view. ASCII only; ANSI colors only when asked for.

use std::fmt::Write;
use std::time::Duration;

use crate::model::{Adapter, AdapterKind, AddrScope, DnsOutcome, DnsReport, Family, NetState};
use crate::problems::{Problem, Severity};
use crate::status::{self, DnsState, State};

#[derive(Clone, Copy)]
pub struct Style {
    pub color: bool,
}

#[derive(Clone, Copy)]
enum Tone {
    Good,
    Bad,
    Warn,
    Dim,
    Plain,
}

impl Style {
    fn paint(self, text: &str, tone: Tone) -> String {
        let code = match tone {
            Tone::Good => "32",
            Tone::Bad => "31",
            Tone::Warn => "33",
            Tone::Dim => "2",
            Tone::Plain => return text.to_owned(),
        };
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

fn state_tone(s: State) -> Tone {
    match s {
        State::Online => Tone::Good,
        State::Standby => Tone::Plain,
        State::Down => Tone::Warn,
        State::Broken => Tone::Bad,
    }
}

fn dns_tone(s: DnsState) -> Tone {
    match s {
        DnsState::Ok => Tone::Good,
        DnsState::Degraded => Tone::Warn,
        DnsState::Fail => Tone::Bad,
    }
}

/// Text after the state word, without the parentheses.
fn compact_info(net: &NetState, a: &Adapter, reason: Option<&str>) -> String {
    let mut parts = vec![a.name.clone()];
    match &a.wifi {
        Some(w) if w.ssid.is_some() => {
            parts.extend(w.ssid.clone());
            parts.extend(w.signal_dbm.map(|s| format!("{s} dBm")));
        }
        _ => {
            if net.default_routes_of(a.index).next().is_some() || reason.is_none() {
                let v4 = a.usable_addresses().find(|x| x.ip.is_ipv4());
                parts.extend(v4.map(|x| x.ip.to_string()));
            }
        }
    }
    parts.extend(reason.map(str::to_owned));
    parts.join(", ")
}

fn dns_info(net: &NetState, report: &DnsReport) -> (DnsState, String) {
    if net.nameservers.is_empty() {
        return (DnsState::Fail, "no servers".to_owned());
    }
    let (state, ok, total) = status::dns(report);
    (state, format!("{ok} of {total} servers"))
}

pub fn compact(net: &NetState, adapters: &[&Adapter], dns: &DnsReport, style: Style) -> String {
    let mut rows: Vec<(String, &str, Tone, String)> = adapters
        .iter()
        .map(|a| {
            let s = status::adapter(net, a);
            (
                format!("{}:", a.kind.tag()),
                s.state.word(),
                state_tone(s.state),
                compact_info(net, a, s.reason),
            )
        })
        .collect();
    for amb in status::route_ambiguities(net) {
        let mut parts: Vec<String> = Vec::new();
        if amb.family == Family::V6 {
            parts.push("IPv6".to_owned());
        }
        parts.extend(amb.ifindexes.iter().map(|&i| {
            net.adapter(i)
                .map_or_else(|| format!("if{i}"), |a| a.name.clone())
        }));
        parts.push(format!("same metric {}", amb.metric));
        rows.push((
            "ROUTE:".to_owned(),
            "ambiguous",
            Tone::Warn,
            parts.join(", "),
        ));
    }
    let (dns_state, dns_text) = dns_info(net, dns);
    rows.push((
        "DNS:".to_owned(),
        dns_state.word(),
        dns_tone(dns_state),
        dns_text,
    ));

    let tag_w = rows.iter().map(|r| r.0.len()).max().unwrap_or(0) + 2;
    let state_w = rows.iter().map(|r| r.1.len()).max().unwrap_or(0) + 2;
    let mut out = String::new();
    for (tag, word, tone, info) in rows {
        let pad = " ".repeat(state_w - word.len());
        let _ = writeln!(out, "{tag:tag_w$}{}{pad}({info})", style.paint(word, tone));
    }
    out
}

fn severity_word(s: Severity, style: Style) -> String {
    match s {
        Severity::Error => style.paint("error", Tone::Bad),
        Severity::Warning => style.paint("warning", Tone::Warn),
        Severity::Info => style.paint("info", Tone::Dim),
    }
}

fn problem_line(out: &mut String, indent: &str, p: &Problem, style: Style) {
    let _ = writeln!(
        out,
        "{indent}{}: {} - {}",
        severity_word(p.severity, style),
        p.title,
        p.detail
    );
}

pub fn details(
    net: &NetState,
    adapters: &[&Adapter],
    dns: &DnsReport,
    problems: &[Problem],
    style: Style,
) -> String {
    let mut out = String::new();
    // Padding is computed on the plain key so escapes do not shift columns.
    let field = |out: &mut String, key: &str, value: &str| {
        let pad = " ".repeat(8usize.saturating_sub(key.len()));
        let _ = writeln!(out, "  {}{pad} {value}", style.paint(key, Tone::Dim));
    };

    match net.route_in_use() {
        Some(r) => {
            let name = r
                .ifindex
                .and_then(|i| net.adapter(i))
                .map_or("unknown interface", |a| a.name.as_str());
            let gw = r
                .gateway
                .map(|g| format!(", gateway {g}"))
                .unwrap_or_default();
            let _ = writeln!(out, "internet  via {name}{gw}");
        }
        None => {
            let _ = writeln!(out, "internet  {}", style.paint("none", Tone::Bad));
        }
    }
    let (dns_state, dns_text) = dns_info(net, dns);
    let _ = writeln!(
        out,
        "dns       {}, {dns_text} answer for {}",
        style.paint(dns_state.word(), dns_tone(dns_state)),
        dns.name
    );
    if !dns.servers.is_empty() {
        let list: Vec<String> = dns
            .servers
            .iter()
            .map(|s| match &s.outcome {
                DnsOutcome::Answered { rtt, nxdomain, .. } => {
                    let nx = if *nxdomain { " (no such name)" } else { "" };
                    format!("{} {} ms{nx}", s.server, rtt.as_millis())
                }
                DnsOutcome::Refused(code) => {
                    format!("{} {}", s.server, style.paint(code, Tone::Bad))
                }
                DnsOutcome::Timeout => {
                    format!("{} {}", s.server, style.paint("no answer", Tone::Bad))
                }
                DnsOutcome::Error(e) => format!("{} {}", s.server, style.paint(e, Tone::Bad)),
            })
            .collect();
        let _ = writeln!(out, "          {}", list.join(", "));
    }
    for p in problems.iter().filter(|p| p.adapter.is_none()) {
        problem_line(&mut out, "", p, style);
    }

    for a in adapters {
        out.push('\n');
        let s = status::adapter(net, a);
        let verdict = match s.reason {
            Some(r) => format!("{}, {r}", s.state.word()),
            None => s.state.word().to_owned(),
        };
        let _ = writeln!(
            out,
            "{}  {}  {}",
            a.name,
            a.kind.tag(),
            style.paint(&verdict, state_tone(s.state))
        );

        let carrier = match (a.kind == AdapterKind::Wifi, a.carrier) {
            (true, true) => "associated",
            (true, false) => "not associated",
            (false, true) => "carrier",
            (false, false) => "no carrier",
        };
        let admin = if a.admin_up { "up" } else { "down" };
        field(
            &mut out,
            "link",
            &format!("{carrier}, admin {admin}, {}", a.oper_state),
        );
        if let Some(mac) = &a.mac {
            field(&mut out, "mac", mac);
        }
        if let Some(w) = &a.wifi {
            let text = match &w.ssid {
                Some(ssid) => {
                    let mut parts = vec![ssid.clone()];
                    parts.extend(
                        w.signal_dbm
                            .map(|d| format!("{d} dBm ({})", signal_word(d))),
                    );
                    parts.extend(w.freq_mhz.map(|f| format!("{f} MHz")));
                    parts.join(", ")
                }
                None => "-".to_owned(),
            };
            field(&mut out, "wifi", &text);
        }
        if a.addresses.is_empty() {
            field(&mut out, "addr", "-");
        }
        for (i, addr) in a.addresses.iter().enumerate() {
            let mut notes = Vec::new();
            match addr.scope {
                AddrScope::LinkLocal => notes.push("link-local".to_owned()),
                AddrScope::UniqueLocal => notes.push("ULA".to_owned()),
                AddrScope::Host => notes.push("host".to_owned()),
                AddrScope::Global => {}
            }
            notes.push(match addr.valid_for {
                Some(d) => format!("dynamic {}", short_duration(d)),
                None => "static".to_owned(),
            });
            let text = format!("{}/{} {}", addr.ip, addr.prefix_len, notes.join(", "));
            field(&mut out, if i == 0 { "addr" } else { "" }, &text);
        }
        let in_use = net.route_in_use();
        let routes: Vec<_> = net.default_routes_of(a.index).collect();
        if routes.is_empty() {
            field(&mut out, "route", "-");
        }
        for (i, r) in routes.into_iter().enumerate() {
            let via = r.gateway.map(|g| format!(" via {g}")).unwrap_or_default();
            let used = if in_use == Some(r) { " (in use)" } else { "" };
            let text = format!(
                "{} default{via}, metric {}, {}{used}",
                r.family.label(),
                r.metric,
                r.protocol
            );
            field(&mut out, if i == 0 { "route" } else { "" }, &text);
        }
        let managed = if !net.managers_known {
            "unknown (system bus not reachable)".to_owned()
        } else if a.managers.is_empty() {
            "none".to_owned()
        } else {
            a.managers
                .iter()
                .map(|m| format!("{} ({})", m.manager.label(), m.state))
                .collect::<Vec<_>>()
                .join(", ")
        };
        field(&mut out, "managed", &managed);
        for p in problems
            .iter()
            .filter(|p| p.adapter.as_deref() == Some(a.name.as_str()))
        {
            problem_line(&mut out, "  ", p, style);
        }
    }
    out
}

fn signal_word(dbm: i8) -> &'static str {
    match dbm {
        -55.. => "excellent",
        -67..=-56 => "good",
        -75..=-68 => "fair",
        _ => "weak",
    }
}

fn short_duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..120 => format!("{s} s"),
        120..7200 => format!("{} min", s / 60),
        7200..172_800 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::time::Duration;

    use super::*;
    use crate::model::{
        Address, DefaultRoute, DnsServerResult, Family, Manager, ManagerClaim, WifiLink,
    };

    const PLAIN: Style = Style { color: false };

    fn addr(s: &str) -> Address {
        let ip: IpAddr = s.parse().unwrap();
        Address {
            scope: AddrScope::of(&ip),
            ip,
            prefix_len: 24,
            valid_for: None,
        }
    }

    /// The desktop as it was measured: cable out, Wi-Fi carrying traffic.
    fn desktop() -> (NetState, DnsReport) {
        let networkd = |state: &str| ManagerClaim {
            manager: Manager::Networkd,
            state: state.into(),
        };
        let lan = Adapter {
            index: 2,
            name: "enp7s0".into(),
            kind: AdapterKind::Ethernet,
            mac: Some("58:11:22:8f:7d:18".into()),
            admin_up: true,
            carrier: false,
            oper_state: "DOWN".into(),
            addresses: vec![],
            wifi: None,
            managers: vec![networkd("configuring")],
        };
        let wlan = Adapter {
            index: 4,
            name: "wlan0".into(),
            kind: AdapterKind::Wifi,
            mac: None,
            admin_up: true,
            carrier: true,
            oper_state: "UP".into(),
            addresses: vec![addr("192.168.178.88")],
            wifi: Some(WifiLink {
                ssid: Some("dhwlan".into()),
                signal_dbm: Some(-49),
                freq_mhz: Some(5180),
            }),
            managers: vec![
                ManagerClaim {
                    manager: Manager::Iwd,
                    state: "connected".into(),
                },
                networkd("configured"),
            ],
        };
        let servers = ["192.168.178.1", "8.8.8.8"];
        let net = NetState {
            adapters: vec![lan, wlan],
            default_routes: vec![DefaultRoute {
                family: Family::V4,
                ifindex: Some(4),
                gateway: Some("192.168.178.1".parse().unwrap()),
                metric: 0,
                protocol: "static".into(),
            }],
            nameservers: servers.iter().map(|s| s.parse().unwrap()).collect(),
            managers_known: true,
        };
        let dns = DnsReport {
            name: "example.com".into(),
            servers: servers
                .iter()
                .map(|s| DnsServerResult {
                    server: s.parse().unwrap(),
                    outcome: DnsOutcome::Answered {
                        rtt: Duration::from_millis(20),
                        answers: 1,
                        nxdomain: false,
                    },
                })
                .collect(),
        };
        (net, dns)
    }

    #[test]
    fn compact_matches_the_agreed_format() {
        let (net, dns) = desktop();
        let adapters: Vec<&Adapter> = net.adapters.iter().collect();
        assert_eq!(
            compact(&net, &adapters, &dns, PLAIN),
            "LAN:   down    (enp7s0, no cable)\n\
             WLAN:  online  (wlan0, dhwlan, -49 dBm)\n\
             DNS:   ok      (2 of 2 servers)\n"
        );
    }

    #[test]
    fn compact_adds_route_line_only_on_ambiguity() {
        let (mut net, dns) = desktop();
        net.adapters[0].carrier = true;
        net.adapters[0].addresses = vec![addr("192.168.178.20")];
        let mut lan_route = net.default_routes[0].clone();
        lan_route.ifindex = Some(2);
        net.default_routes.push(lan_route);
        let adapters: Vec<&Adapter> = net.adapters.iter().collect();
        assert_eq!(
            compact(&net, &adapters, &dns, PLAIN),
            // On a tie, the route listed first counts as in use (wlan0 here); the
            // IPv4 FIB lookup takes the first match, not measured on IPv6.
            "LAN:    standby    (enp7s0, 192.168.178.20)\n\
             WLAN:   online     (wlan0, dhwlan, -49 dBm)\n\
             ROUTE:  ambiguous  (enp7s0, wlan0, same metric 0)\n\
             DNS:    ok         (2 of 2 servers)\n"
        );
    }

    #[test]
    fn compact_is_awk_friendly() {
        let (net, dns) = desktop();
        let adapters: Vec<&Adapter> = net.adapters.iter().collect();
        let text = compact(&net, &adapters, &dns, PLAIN);
        let wlan_state = text
            .lines()
            .find(|l| l.starts_with("WLAN:"))
            .and_then(|l| l.split_whitespace().nth(1));
        assert_eq!(wlan_state, Some("online"));
    }

    #[test]
    fn color_does_not_shift_columns() {
        let (net, dns) = desktop();
        let adapters: Vec<&Adapter> = net.adapters.iter().collect();
        let colored = compact(&net, &adapters, &dns, Style { color: true });
        let stripped = colored
            .replace("\x1b[32m", "")
            .replace("\x1b[33m", "")
            .replace("\x1b[0m", "");
        assert_eq!(stripped, compact(&net, &adapters, &dns, PLAIN));
    }

    #[test]
    fn details_show_route_in_use_and_managers() {
        let (net, dns) = desktop();
        let adapters: Vec<&Adapter> = net.adapters.iter().collect();
        let text = details(&net, &adapters, &dns, &[], PLAIN);
        assert!(
            text.starts_with("internet  via wlan0, gateway 192.168.178.1\n"),
            "{text}"
        );
        assert!(
            text.contains("  route    IPv4 default via 192.168.178.1, metric 0, static (in use)\n"),
            "{text}"
        );
        assert!(
            text.contains("  managed  iwd (connected), systemd-networkd (configured)\n"),
            "{text}"
        );
        assert!(
            text.contains("  wifi     dhwlan, -49 dBm (excellent), 5180 MHz\n"),
            "{text}"
        );
    }
}
