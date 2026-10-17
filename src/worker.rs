//! Background thread that keeps the shared state current: re-reads on
//! rtnetlink and nl80211 events, polls Wi-Fi signal, re-runs the DNS check
//! when addresses or routes change, and asks egui to repaint after each
//! update.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use futures::StreamExt;
use rtnetlink::MulticastGroup;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use wl_nl80211::Nl80211MulticastGroup;

use crate::dns;
use crate::model::{DefaultRoute, DnsReport, NetState};
use crate::problems::{self, Input, Problem};
use crate::source::{KernelSource, StateSource};

/// Events arrive in bursts (a plugged-in adapter produces a dozen); one
/// re-read after the burst is enough.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// Addresses and routes settle over a second or so after a link change.
const DNS_DEBOUNCE: Duration = Duration::from_secs(1);
const SIGNAL_POLL: Duration = Duration::from_secs(2);
const FULL_REFRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Shared {
    pub net: Option<NetState>,
    pub dns: Option<DnsReport>,
    pub dns_running: bool,
    pub problems: Vec<Problem>,
    /// Last read failure; cleared by the next successful read.
    pub error: Option<String>,
    pub updated: Option<SystemTime>,
}

impl Shared {
    fn recompute(&mut self) {
        self.problems = match &self.net {
            Some(net) => problems::detect(
                &problems::all_checks(),
                &Input {
                    net,
                    dns: self.dns.as_ref(),
                },
            ),
            None => Vec::new(),
        };
    }
}

pub enum Command {
    CheckDns,
}

pub struct Handle {
    pub shared: Arc<Mutex<Shared>>,
    pub commands: mpsc::UnboundedSender<Command>,
}

pub fn spawn(ctx: eframe::egui::Context, dns_name: String) -> Handle {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (tx, rx) = mpsc::unbounded_channel();
    let worker = Worker {
        shared: shared.clone(),
        ctx,
        dns_name,
    };
    std::thread::Builder::new()
        .name("cableguy-worker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("building tokio runtime");
            if let Err(e) = rt.block_on(worker.run(rx)) {
                log::error!("worker stopped: {e:#}");
                worker.update(|s| s.error = Some(format!("{e:#}")));
            }
        })
        .expect("spawning worker thread");
    Handle {
        shared,
        commands: tx,
    }
}

struct Worker {
    shared: Arc<Mutex<Shared>>,
    ctx: eframe::egui::Context,
    dns_name: String,
}

impl Worker {
    fn update(&self, f: impl FnOnce(&mut Shared)) {
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut shared);
        shared.recompute();
        drop(shared);
        self.ctx.request_repaint();
    }

    async fn run(&self, mut commands: mpsc::UnboundedReceiver<Command>) -> Result<()> {
        let mut source = KernelSource::new().await?;

        let (conn, _, mut route_events) = rtnetlink::new_multicast_connection(&[
            MulticastGroup::Link,
            MulticastGroup::Ipv4Ifaddr,
            MulticastGroup::Ipv6Ifaddr,
            MulticastGroup::Ipv4Route,
            MulticastGroup::Ipv6Route,
        ])?;
        tokio::spawn(conn);
        // Association and disconnection; also covers an SSID change without
        // a carrier flap.
        let (conn, _, mut wifi_events) =
            wl_nl80211::new_multicast_connection(&[Nl80211MulticastGroup::Mlme])?;
        tokio::spawn(conn);

        let (dns_tx, mut dns_rx) = mpsc::unbounded_channel::<(u64, DnsReport)>();
        let mut dns_generation = 0u64;

        let mut reread_at = Some(Instant::now());
        let mut dns_at = None;
        let mut dns_key = None;

        let mut signal_tick = tokio::time::interval(SIGNAL_POLL);
        signal_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut full_tick = tokio::time::interval_at(Instant::now() + FULL_REFRESH, FULL_REFRESH);
        full_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                Some(_) = route_events.next() => {
                    reread_at.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                }
                Some(_) = wifi_events.next() => {
                    reread_at.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                }
                _ = at(reread_at) => {
                    reread_at = None;
                    match source.read().await {
                        Ok(net) => {
                            let key = dns_relevant(&net);
                            if dns_key.as_ref() != Some(&key) {
                                dns_key = Some(key);
                                dns_at = Some(Instant::now() + DNS_DEBOUNCE);
                            }
                            self.update(|s| {
                                s.net = Some(net);
                                s.error = None;
                                s.updated = Some(SystemTime::now());
                            });
                        }
                        Err(e) => {
                            log::warn!("reading network state: {e:#}");
                            self.update(|s| s.error = Some(format!("{e:#}")));
                        }
                    }
                }
                _ = at(dns_at) => {
                    dns_at = None;
                    dns_generation += 1;
                    let generation = dns_generation;
                    let servers = self.nameservers();
                    let name = self.dns_name.clone();
                    let tx = dns_tx.clone();
                    tokio::spawn(async move {
                        let report = dns::check(&name, &servers).await;
                        let _ = tx.send((generation, report));
                    });
                    self.update(|s| s.dns_running = true);
                }
                Some((generation, report)) = dns_rx.recv() => {
                    // A newer check was started meanwhile; its result counts.
                    if generation == dns_generation {
                        self.update(|s| {
                            s.dns = Some(report);
                            s.dns_running = false;
                        });
                    }
                }
                _ = signal_tick.tick() => self.poll_signal(&mut source).await,
                _ = full_tick.tick() => {
                    reread_at.get_or_insert_with(Instant::now);
                }
                command = commands.recv() => match command {
                    Some(Command::CheckDns) => dns_at = Some(Instant::now()),
                    // The window is gone.
                    None => return Ok(()),
                },
            }
        }
    }

    fn nameservers(&self) -> Vec<IpAddr> {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared
            .net
            .as_ref()
            .map(|n| n.nameservers.clone())
            .unwrap_or_default()
    }

    /// Refreshes Wi-Fi details, but only when some adapter is associated.
    async fn poll_signal(&self, source: &mut impl StateSource) {
        let associated = {
            let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            shared
                .net
                .as_ref()
                .is_some_and(|n| n.adapters.iter().any(|a| a.wifi_associated()))
        };
        if !associated {
            return;
        }
        let wifi = match source.read_wifi().await {
            Ok(wifi) => wifi,
            Err(e) => {
                log::warn!("polling Wi-Fi: {e:#}");
                return;
            }
        };
        let changed = {
            let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.net.as_ref().is_some_and(|n| {
                n.adapters
                    .iter()
                    .any(|a| a.wifi.is_some() && wifi.get(&a.index) != a.wifi.as_ref())
            })
        };
        if changed {
            self.update(|s| {
                if let Some(net) = &mut s.net {
                    for a in &mut net.adapters {
                        if let (Some(slot), Some(new)) = (&mut a.wifi, wifi.get(&a.index)) {
                            *slot = new.clone();
                        }
                    }
                }
            });
        }
    }
}

async fn at(deadline: Option<Instant>) {
    match deadline {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// What a DNS answer can depend on: carrier, addresses, routes, servers.
type DnsKey = (
    Vec<(u32, bool, Vec<IpAddr>)>,
    Vec<DefaultRoute>,
    Vec<IpAddr>,
);

fn dns_relevant(net: &NetState) -> DnsKey {
    let links = net
        .adapters
        .iter()
        .map(|a| {
            (
                a.index,
                a.carrier,
                a.addresses.iter().map(|x| x.ip).collect(),
            )
        })
        .collect();
    (links, net.default_routes.clone(), net.nameservers.clone())
}
