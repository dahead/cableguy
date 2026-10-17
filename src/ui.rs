//! The window: a summary line (internet path, DNS), system-wide problems, and
//! one card per adapter with its own problems inline.

use std::time::{Duration, SystemTime};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Key, Layout, Margin, RichText, ScrollArea, Ui,
    ViewportCommand,
};

use crate::model::{
    Adapter, AdapterKind, AddrScope, DefaultRoute, DnsOutcome, DnsReport, Family, NetState,
};
use crate::problems::{Problem, Severity};
use crate::worker::{self, Command};

const RED: Color32 = Color32::from_rgb(0xe0, 0x55, 0x55);
const AMBER: Color32 = Color32::from_rgb(0xd9, 0x9a, 0x2b);
const GREEN: Color32 = Color32::from_rgb(0x4c, 0xb0, 0x5a);

pub struct App {
    worker: worker::Handle,
    show_virtual: bool,
}

impl App {
    pub fn new(worker: worker::Handle) -> Self {
        Self {
            worker,
            show_virtual: false,
        }
    }
}

/// What one frame draws, copied out so the worker is never blocked on paint.
struct View {
    net: Option<NetState>,
    dns: Option<DnsReport>,
    dns_running: bool,
    problems: Vec<Problem>,
    error: Option<String>,
    updated: Option<SystemTime>,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
        let view = {
            let s = self.worker.shared.lock().unwrap_or_else(|e| e.into_inner());
            View {
                net: s.net.clone(),
                dns: s.dns.clone(),
                dns_running: s.dns_running,
                problems: s.problems.clone(),
                error: s.error.clone(),
                updated: s.updated,
            }
        };

        egui::Panel::bottom("footer").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.show_virtual, "Show virtual interfaces");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(t) = view.updated {
                        let age = t.elapsed().unwrap_or_default().as_secs();
                        ui.weak(format!("Updated {age} s ago"));
                        ui.ctx().request_repaint_after(Duration::from_secs(1));
                    }
                });
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if let Some(e) = &view.error {
                    ui.colored_label(RED, format!("Reading network state failed: {e}"));
                }
                let Some(net) = &view.net else {
                    ui.spinner();
                    return;
                };
                self.summary(ui, net, &view);
                ui.add_space(6.0);
                for p in view.problems.iter().filter(|p| p.adapter.is_none()) {
                    problem_line(ui, p);
                }
                ui.add_space(6.0);
                for a in self.visible(net) {
                    let own: Vec<&Problem> = view
                        .problems
                        .iter()
                        .filter(|p| p.adapter.as_deref() == Some(a.name.as_str()))
                        .collect();
                    adapter_card(ui, net, a, &own);
                    ui.add_space(6.0);
                }
            });
        });
    }
}

impl App {
    fn visible<'a>(&self, net: &'a NetState) -> Vec<&'a Adapter> {
        let mut list: Vec<&Adapter> = net
            .adapters
            .iter()
            .filter(|a| self.show_virtual || a.is_physical())
            .collect();
        list.sort_by_key(|a| (!a.is_physical(), a.index));
        list
    }

    fn summary(&self, ui: &mut Ui, net: &NetState, view: &View) {
        ui.horizontal(|ui| match preferred_route(net) {
            Some(r) => {
                let name = adapter_name(net, r.ifindex);
                ui.label(RichText::new("●").color(GREEN).size(18.0));
                ui.label(
                    RichText::new(format!("Internet via {name}"))
                        .strong()
                        .size(16.0),
                );
                if let Some(gw) = r.gateway {
                    ui.weak(format!("gateway {gw}"));
                }
            }
            None => {
                ui.label(RichText::new("●").color(RED).size(18.0));
                ui.label(RichText::new("No internet path").strong().size(16.0));
            }
        });

        ui.horizontal(|ui| {
            match (&view.dns, view.dns_running) {
                (_, true) => {
                    ui.spinner();
                    ui.label("Checking DNS…");
                }
                (Some(report), false) => {
                    let ok = report.servers.iter().filter(|s| s.outcome.is_ok()).count();
                    let total = report.servers.len();
                    let color = if total > 0 && ok == total {
                        GREEN
                    } else if ok > 0 {
                        AMBER
                    } else {
                        RED
                    };
                    ui.label(RichText::new("●").color(color));
                    ui.label(format!(
                        "DNS: {ok} of {total} servers answer for {}",
                        report.name
                    ));
                }
                (None, false) => {
                    ui.weak("DNS not checked yet");
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = ui.add_enabled(!view.dns_running, egui::Button::new("Check again"));
                if button.clicked() {
                    let _ = self.worker.commands.send(Command::CheckDns);
                }
            });
        });
        if let Some(report) = &view.dns {
            ui.indent("dns-servers", |ui| {
                for s in &report.servers {
                    let (text, color) = match &s.outcome {
                        DnsOutcome::Answered { rtt, nxdomain, .. } => {
                            let suffix = if *nxdomain { ", name not found" } else { "" };
                            (format!("{} ms{suffix}", rtt.as_millis()), None)
                        }
                        DnsOutcome::Refused(code) => (code.clone(), Some(RED)),
                        DnsOutcome::Timeout => ("no answer".to_owned(), Some(RED)),
                        DnsOutcome::Error(e) => (e.clone(), Some(RED)),
                    };
                    ui.horizontal(|ui| {
                        ui.weak(s.server.to_string());
                        match color {
                            Some(c) => ui.colored_label(c, text),
                            None => ui.weak(text),
                        };
                    });
                }
            });
        }
    }
}

/// The default route the kernel will use: IPv4 first, then lowest metric.
fn preferred_route(net: &NetState) -> Option<&DefaultRoute> {
    net.default_routes
        .iter()
        .min_by_key(|r| (r.family != Family::V4, r.metric))
}

fn adapter_name(net: &NetState, index: Option<u32>) -> String {
    index
        .and_then(|i| net.adapter(i))
        .map_or_else(|| "unknown interface".to_owned(), |a| a.name.clone())
}

fn severity_color(s: Severity, ui: &Ui) -> Color32 {
    match s {
        Severity::Error => RED,
        Severity::Warning => AMBER,
        Severity::Info => ui.visuals().weak_text_color(),
    }
}

fn problem_line(ui: &mut Ui, p: &Problem) {
    let color = severity_color(p.severity, ui);
    let icon = match p.severity {
        Severity::Error => "⛔",
        Severity::Warning => "⚠",
        Severity::Info => "ℹ",
    };
    ui.horizontal_top(|ui| {
        ui.label(RichText::new(icon).color(color));
        ui.vertical(|ui| {
            ui.label(RichText::new(&p.title).color(color).strong());
            ui.label(&p.detail);
        });
    });
}

/// Short state word for the card header, with its color.
fn status(net: &NetState, a: &Adapter) -> (&'static str, Color32) {
    if !a.admin_up {
        ("off", AMBER)
    } else if !a.carrier {
        if a.kind == AdapterKind::Wifi {
            ("not connected", AMBER)
        } else {
            ("no cable", AMBER)
        }
    } else if !a.has_usable_address() {
        ("no address", RED)
    } else if net.default_routes_of(a.index).next().is_some() {
        ("online", GREEN)
    } else {
        ("local only", AMBER)
    }
}

fn adapter_card(ui: &mut Ui, net: &NetState, a: &Adapter, problems: &[&Problem]) {
    let (word, color) = status(net, a);
    Frame::group(ui.style())
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(&a.name).strong().size(15.0));
                ui.weak(a.kind.label());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(word).color(color).strong());
                });
            });
            ui.add_space(4.0);
            egui::Grid::new(("adapter", a.index))
                .num_columns(2)
                .spacing([12.0, 3.0])
                .show(ui, |ui| {
                    rows(ui, net, a);
                });
            if !problems.is_empty() {
                ui.add_space(4.0);
                for p in problems {
                    problem_line(ui, p);
                }
            }
        });
}

fn rows(ui: &mut Ui, net: &NetState, a: &Adapter) {
    ui.weak("Link");
    let carrier = match (a.kind == AdapterKind::Wifi, a.carrier) {
        (true, true) => "associated",
        (true, false) => "not associated",
        (false, true) => "carrier",
        (false, false) => "no carrier",
    };
    let admin = if a.admin_up { "up" } else { "down" };
    ui.label(format!("{carrier} · admin {admin} · {}", a.oper_state));
    ui.end_row();

    if let Some(mac) = &a.mac {
        ui.weak("MAC");
        ui.label(mac);
        ui.end_row();
    }

    if let Some(w) = &a.wifi {
        ui.weak("Wi-Fi");
        match &w.ssid {
            Some(ssid) => {
                let mut parts = vec![ssid.clone()];
                if let Some(dbm) = w.signal_dbm {
                    parts.push(format!("{dbm} dBm ({})", signal_word(dbm)));
                }
                if let Some(f) = w.freq_mhz {
                    parts.push(format!("{f} MHz"));
                }
                ui.label(parts.join(" · "));
            }
            None => {
                ui.label("—");
            }
        }
        ui.end_row();
    }

    ui.weak("Addresses");
    if a.addresses.is_empty() {
        ui.label("—");
    } else {
        ui.vertical(|ui| {
            for addr in &a.addresses {
                let mut notes = Vec::new();
                match addr.scope {
                    AddrScope::LinkLocal => notes.push("link-local".to_owned()),
                    AddrScope::UniqueLocal => notes.push("ULA".to_owned()),
                    AddrScope::Host => notes.push("host".to_owned()),
                    AddrScope::Global => {}
                }
                notes.push(match addr.valid_for {
                    Some(d) => format!("dynamic, valid {}", short_duration(d)),
                    None => "static".to_owned(),
                });
                ui.horizontal(|ui| {
                    ui.label(format!("{}/{}", addr.ip, addr.prefix_len));
                    ui.weak(notes.join(", "));
                });
            }
        });
    }
    ui.end_row();

    ui.weak("Default route");
    let routes: Vec<&DefaultRoute> = net.default_routes_of(a.index).collect();
    if routes.is_empty() {
        ui.label("—");
    } else {
        let preferred = preferred_route(net);
        ui.vertical(|ui| {
            for r in routes {
                let via = r.gateway.map(|g| format!(" via {g}")).unwrap_or_default();
                let text = format!(
                    "{}{via} · metric {} · {}",
                    r.family.label(),
                    r.metric,
                    r.protocol
                );
                if preferred == Some(r) {
                    ui.label(RichText::new(format!("{text} · in use")).color(GREEN));
                } else {
                    ui.label(text);
                }
            }
        });
    }
    ui.end_row();

    ui.weak("Managed by");
    if !net.managers_known {
        ui.weak("unknown (system bus not reachable)");
    } else if a.managers.is_empty() {
        ui.label("none");
    } else {
        let list: Vec<String> = a
            .managers
            .iter()
            .map(|m| format!("{} ({})", m.manager.label(), m.state))
            .collect();
        ui.label(list.join(" · "));
    }
    ui.end_row();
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
