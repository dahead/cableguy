# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What cableguy is

A small egui window that lists every network adapter (built-in Ethernet,
Wi-Fi, USB-C/USB Ethernet adapters), shows its state, points out common
problems and lets the user switch between adapters. It should run on any Linux
desktop; the user opens it from a Waybar click under Hyprland and closes it
again. There is no background daemon and no notifications. User-facing
description: `README.md`.

Status: planned, no code yet. Everything below is a decision already made
unless it is listed under "Open questions".

## Decisions

- **Language/UI:** Rust, `eframe`/`egui` (wgpu backend). Chosen over iced for
  less code in a small tool window. The user's `~/RustroverProjects/sc` uses
  egui on wgpu and can serve as a reference.
- **Reading state comes from the kernel, not from a network manager**, so the
  overview works on every Linux system:
  - rtnetlink (`rtnetlink` crate) — links, carrier, addresses, routes, and
    link add/remove events (USB adapters plugged in or out)
  - nl80211 (`wl-nl80211` crate) — Wi-Fi SSID and signal
  - DNS — a real test query, not resolved's state

  Reading needs no privileges. Keep the state source behind a trait so the
  problem detection is testable without a live kernel.
- **Changing state goes through the manager that owns the adapter**, never
  around it via netlink: setting links or addresses directly fights the
  manager, needs `CAP_NET_ADMIN`, and Wi-Fi association is impossible without
  a supplicant anyway. Actions live behind a per-manager backend trait:
  - first backend: iwd (`net.connman.iwd`) + systemd-networkd
    (`org.freedesktop.network1`) via `zbus` — what both target machines
    (desktop PC and laptop) run
  - NetworkManager: possible later backend, not now
  - no supported manager: the window still shows everything, actions are
    disabled
- **Ownership per adapter:** show which manager manages each adapter, or that
  none does. An unmanaged adapter (e.g. a fresh USB-C adapter networkd has no
  `.network` file for) is one of the problems the tool should surface.
- **Scope:** window only. No `--watch` mode, no tray icon, no mako
  notifications. Do not add them without asking.
- **Privileges:** state-changing calls go through polkit like `networkctl` /
  `iwctl` do. Never ask for or store a sudo password, never shell out to
  `sudo`.

- **Switching (decided 2026-10-17):** all three — taking a link down/up,
  connecting/disconnecting Wi-Fi, and steering the default route — driven by
  the real scenario: a work laptop is unplugged from its USB-C dock, LAN
  disappears, Wi-Fi is still enabled in iwd but not usable (no address, no
  default route), so there is no internet. The window must show where the
  chain breaks and offer one-click per-adapter actions: Connect/Disconnect,
  Reconnect, Repair (restart the adapter) and Auto Repair. The exact mechanics
  (especially how route preference is changed without fighting networkd) are
  decided with the user when actions are implemented.
- **DNS check (decided 2026-10-17):** a real query for a fixed, configurable
  name (default `example.com`) sent to each nameserver in `/etc/resolv.conf`
  (with resolved that is `127.0.0.53`). Runs when the window opens, after
  netlink events that change addresses or routes (debounced), and on a
  "Check again" button. 2 s timeout, no continuous polling. Per-adapter DNS
  servers are a possible later extra.
- **Refresh (decided 2026-10-17):** rtnetlink multicast events for links,
  addresses and routes; Wi-Fi signal is polled every 2 s while the window is
  open, only for associated Wi-Fi adapters; a full re-read every 30 s as a
  safety net against lost events.

## Open questions

None at the moment. Action mechanics are still to be decided (see Switching).

## Machine facts

The desktop PC this was started on: `enp7s0` (Ethernet, networkd), `wlan0`
(Wi-Fi, iwd). The laptop runs the same iwd + networkd stack and switches
between Wi-Fi and a USB-C Ethernet adapter, so adapters that appear and vanish
at runtime are the normal case, not an edge case.

## Conventions

- Everything in the repo is English: code, comments, UI strings, commit
  messages, docs.
- The user hosts on codeberg.org/dahead, never GitHub. The repo has no remote
  yet; do not invent `repository`/`homepage` fields in `Cargo.toml` until one
  exists.
- Commit and push after every change.

## Commands

```sh
cargo build --release
cargo clippy --all-targets
cargo test
```
