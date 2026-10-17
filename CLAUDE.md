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
  a supplicant anyway:
  - first backend: iwd (`net.connman.iwd`, over the same D-Bus client) +
    systemd-networkd — what both target machines (desktop PC and laptop) run
  - networkd is driven over **Varlink** (decided 2026-10-17): link up/down
    exists only there (`io.systemd.Network.Link.Up`/`Down` on
    `/run/systemd/netif/io.systemd.Network`), and `Reconfigure` uses the same
    path. Own minimal client in `varlink.rs`, no crate.
  - NetworkManager: possible later backend, not now
  - no supported manager: the overview still works, actions are refused
- **Privileges:** state-changing calls go through polkit like `networkctl` /
  `iwctl` do. Never ask for or store a sudo password, never shell out to
  `sudo`. When stdin is a terminal, cableguy starts `pkttyagent --fallback`
  for its own process before a networkd call, as `networkctl` does
  (decided 2026-10-17); a running graphical agent takes precedence. iwd
  needs no polkit: its D-Bus policy admits the `wheel` group.
- **Switching (decided 2026-10-17):** all three — taking a link down/up,
  connecting/disconnecting Wi-Fi, and steering the default route — driven by
  the real scenario: a work laptop is unplugged from its USB-C dock, LAN
  disappears, Wi-Fi is still enabled in iwd but not usable (no address, no
  default route), so there is no internet. cableguy must show where the chain
  breaks and offer per-adapter actions: Connect/Disconnect, Reconnect, Repair
  (restart the adapter) and Auto Repair — now as subcommands, since the tool
  is a CLI.
- **Action subcommands (decided 2026-10-17):**

  ```
  cableguy up|down <adapter>
  cableguy connect <adapter> [ssid]
  cableguy disconnect <adapter>
  cableguy reconnect <adapter>
  cableguy repair <adapter>
  cableguy prefer <adapter>
  cableguy fix
  ```

  - `<adapter>` is an interface name (`wlan0`) or a label (`LAN`, `USB-LAN`,
    `WLAN`); a label matching several adapters is refused with an error.
  - `up`/`down`: Ethernet via networkd `SetLinkUp`/`SetLinkDown`; Wi-Fi via
    iwd `Device.Powered` (never via networkd, which would fight iwd).
  - `connect`: known networks (stored iwd profiles) and open networks only;
    an unknown secured network is refused with a pointer to
    `iwctl station <dev> connect`. No iwd agent.
  - `reconnect`: `down` followed by `up`, for every adapter type.
  - `repair`: staged by type. Ethernet: networkd `Link.Reconfigure`. Wi-Fi:
    iwd `Powered` false→true, then `Link.Reconfigure`.
  - `prefer`: steers the default route indirectly by taking the other
    adapters that carry a default route out (`down`/`disconnect`). No
    metric changes: networkd has no runtime API for that, drop-ins need root,
    and netlink would go around the manager.
  - `fix`: no confirmation. Only adapters with problems, LAN before Wi-Fi,
    escalating gently to hard, re-measuring after each step and stopping as
    soon as an adapter is `online` and DNS is `ok`: switched off → `up`;
    Wi-Fi not associated → `connect` (known networks); link present but
    broken → `repair`; still broken → `down` + `up`. Ambiguous ROUTE →
    `prefer` the LAN. At most ~10 s wait per step.
  - After every action: wait until the state settles (at most ~10 s), then
    print the normal compact overview. Exit code as for the overview: 0 no
    problems, 1 problems remain, 2 the action itself failed (polkit refused,
    no supported manager, ...).
- **DNS check (decided 2026-10-17):** a real query for a fixed, configurable
  name (`--dns-name`, default `example.com`) sent to each nameserver in
  `/etc/resolv.conf` (with resolved that is `127.0.0.53`), once per run, in
  parallel, 2 s timeout. Per-adapter DNS servers are a possible later extra.

## Open questions

None at the moment.

## Conventions

- Everything in the repo is English: code, comments, CLI output, commit
  messages, docs.
- The user hosts on codeberg.org/dahead, never GitHub. Remote:
  `ssh://git@codeberg.org/dahead/cableguy.git`.
- Commit and push after every change.

## Commands

```sh
make build    # cargo build --release
make test     # cargo clippy --all-targets && cargo test
make deploy   # build, then install to /usr/local/bin (sudo only for the copy)
```
