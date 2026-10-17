# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What cableguy is

A small, fast command-line tool in the spirit of `ls`, `ip` or `grep`: it
starts, prints the state of every network adapter (built-in Ethernet, Wi-Fi,
USB-C/USB Ethernet adapters) and the problems worth knowing about, and exits.
It should run on any Linux system. Later it will also switch between adapters
via subcommands. There is no daemon, no live view and no notifications.
User-facing description: `README.md`.

Everything below is a decision already made unless it is listed under "Open
questions".

## Decisions

- **Self-contained (decided 2026-10-17):** as little external as possible —
  no crates, no fonts, no graphics, nothing fetched at runtime. Everything is
  written in this repo. The few libc calls std does not wrap (netlink sockets,
  `isatty`, `getuid`) are declared with our own `extern "C"` blocks; Rust links
  libc anyway. Do not add a dependency without asking.
- **CLI, one-shot (decided 2026-10-17):** replaces the earlier egui window
  (kept in git history, commit "Add display-only egui MVP"). No TUI, no
  `--watch`, no btop-style screen. KISS.
- **Output (decided 2026-10-17):** default is one compact line per adapter
  plus one for DNS, ASCII only:

  ```
  LAN:   down    (enp7s0, no cable)
  WLAN:  online  (wlan0, dhwlan, -49 dBm)
  DNS:   ok      (4 of 4 servers)
  ```

  Labels: `LAN`, `USB-LAN`, `WLAN`, `DNS`, and `ROUTE: ambiguous (...)`
  only when several adapters share the lowest default-route metric — the one
  system-wide problem no other line shows, so exit code and output agree.
  States: `online` (carries the default route in use), `standby` (usable,
  not in use), `down` (no cable, switched off, not associated), `broken`
  (link present but not working);
  DNS: `ok`, `degraded`, `fail`. `--details` prints the full per-adapter view
  (link, MAC, Wi-Fi, addresses, default routes, owning manager, problems).
  Colors only when stdout is a terminal and `NO_COLOR` is unset. `-a` also
  lists virtual interfaces. Exit code like grep: 0 no problems, 1 problems
  found, 2 cableguy itself failed.
- **Reading state comes from the kernel, not from a network manager**, so the
  overview works on every Linux system:
  - rtnetlink over a raw `AF_NETLINK` socket, own parser — links, carrier,
    addresses, routes
  - nl80211 over generic netlink, own parser — Wi-Fi SSID and signal
  - DNS — a real test query, not resolved's state

  Reading needs no privileges. The problem checks work on plain data
  (`model.rs`) so they are testable without a live kernel.
- **Ownership per adapter** via our own minimal D-Bus client (system bus,
  SASL EXTERNAL): networkd's `AdministrativeState`, iwd's devices and station
  state, NetworkManager's `Managed`. Check `NameHasOwner` before talking to a
  service so a stopped manager is never D-Bus-activated. An unmanaged adapter
  (e.g. a fresh USB-C adapter networkd has no `.network` file for) is one of
  the problems to surface.
- **Changing state goes through the manager that owns the adapter**, never
  around it via netlink: setting links or addresses directly fights the
  manager, needs `CAP_NET_ADMIN`, and Wi-Fi association is impossible without
  a supplicant anyway. Actions use the same D-Bus client:
  - first backend: iwd (`net.connman.iwd`) + systemd-networkd
    (`org.freedesktop.network1`) — what both target machines (desktop PC and
    laptop) run
  - NetworkManager: possible later backend, not now
  - no supported manager: the overview still works, actions are refused
- **Privileges:** state-changing calls go through polkit like `networkctl` /
  `iwctl` do. Never ask for or store a sudo password, never shell out to
  `sudo`.
- **Switching (decided 2026-10-17):** all three — taking a link down/up,
  connecting/disconnecting Wi-Fi, and steering the default route — driven by
  the real scenario: a work laptop is unplugged from its USB-C dock, LAN
  disappears, Wi-Fi is still enabled in iwd but not usable (no address, no
  default route), so there is no internet. cableguy must show where the chain
  breaks and offer per-adapter actions: Connect/Disconnect, Reconnect, Repair
  (restart the adapter) and Auto Repair — now as subcommands, since the tool
  is a CLI. The exact mechanics (especially how route preference is changed
  without fighting networkd) are decided with the user when actions are
  implemented.
- **DNS check (decided 2026-10-17):** a real query for a fixed, configurable
  name (`--dns-name`, default `example.com`) sent to each nameserver in
  `/etc/resolv.conf` (with resolved that is `127.0.0.53`), once per run, in
  parallel, 2 s timeout. Per-adapter DNS servers are a possible later extra.

## Open questions

- Action mechanics and subcommand names (see Switching).

## Machine facts

The desktop PC this was started on: `enp7s0` (Ethernet, networkd), `wlan0`
(Wi-Fi, iwd). The laptop runs the same iwd + networkd stack and switches
between Wi-Fi and a USB-C Ethernet adapter, so adapters that appear and vanish
are the normal case, not an edge case.

## Conventions

- Everything in the repo is English: code, comments, CLI output, commit
  messages, docs.
- The user hosts on codeberg.org/dahead, never GitHub. Remote:
  `ssh://git@codeberg.org/dahead/cableguy.git`.
- Commit and push after every change.

## Commands

```sh
cargo build --release
cargo clippy --all-targets
cargo test
```
