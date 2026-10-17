# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What cableguy is

A small egui window for Hyprland that lists every network adapter (built-in
Ethernet, Wi-Fi, USB-C/USB Ethernet adapters), shows its state, points out
common problems and lets the user switch between adapters. It is opened from a
Waybar click and closed again; there is no background daemon and no
notifications. User-facing description: `README.md`.

Status: planned, no code yet. Everything below is a decision already made
unless it is listed under "Open questions".

## Decisions

- **Language/UI:** Rust, `eframe`/`egui` (wgpu backend). Chosen over iced for
  less code in a small tool window. The user's `~/RustroverProjects/sc` uses
  egui on wgpu and can serve as a reference.
- **Backends:** `zbus` against the stack both target machines (desktop PC and
  laptop) actually run:
  - iwd — `net.connman.iwd` (Wi-Fi state, scanning, connecting)
  - systemd-networkd — `org.freedesktop.network1` (all links, carrier,
    addresses, up/down)
  - systemd-resolved — `org.freedesktop.resolve1` (DNS state)

  NetworkManager is out of scope. Keep the backend behind a trait anyway so
  reading state is testable without a live bus.
- **Scope:** window only. No `--watch` mode, no tray icon, no mako
  notifications. Do not add them without asking.
- **Privileges:** state-changing calls go through polkit like `networkctl` /
  `iwctl` do. Never ask for or store a sudo password, never shell out to
  `sudo`.

## Open questions

Ask the user before implementing any of these:

- What "switch from LAN to Wi-Fi" means: take the other link down, change route
  metrics, or only connect/disconnect Wi-Fi.
- How DNS is checked (resolved's own state, or an active test query).
- Whether to refresh by polling or by D-Bus property-change signals.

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
