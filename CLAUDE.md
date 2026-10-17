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

## Open questions

Ask the user before implementing any of these:

- What "switch from LAN to Wi-Fi" means: take the other link down, change route
  metrics, or only connect/disconnect Wi-Fi.
- DNS test query: which name, which server(s) (system resolver vs. each
  adapter's own DNS), how often.
- Refresh: netlink multicast events for links/addresses/routes are the obvious
  choice; Wi-Fi signal has no event and needs polling — at what interval.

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
