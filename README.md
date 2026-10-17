# cableguy

A small, fast command-line tool that shows every network adapter on a Linux
machine, its state, and what is wrong with it — then exits, like `ls` or `ip`.

It is meant for the moment you change how a machine is connected: unplugging
the LAN cable at the desk, moving a laptop from its USB-C dock to Wi-Fi, or
wondering why a link is up but nothing loads.

> **Status:** read-only. Switching between adapters (connect, reconnect,
> repair) is planned as subcommands.

## Usage

```
$ cableguy
LAN:   down    (enp7s0, no cable)
WLAN:  online  (wlan0, dhwlan, -49 dBm)
DNS:   ok      (4 of 4 servers)
```

One line per adapter: type (`LAN`, `USB-LAN`, `WLAN`), state, and in
parentheses the interface plus what matters about it. States:

| State     | Meaning                                              |
|-----------|------------------------------------------------------|
| `online`  | carries the default route in use                     |
| `standby` | usable, but not carrying traffic right now           |
| `down`    | no cable, switched off, or Wi-Fi not connected       |
| `broken`  | a link is there but does not work (no address, no gateway, unmanaged, configuration failed) |

A `ROUTE: ambiguous` line appears only when several adapters hold a default
route with the same lowest metric, so which one carries traffic depends on
the order the routes were added.

The `DNS` line sends a real query to every nameserver in `/etc/resolv.conf`:
`ok`, `degraded` (some answer) or `fail`.

The format is stable and easy to pick apart:

```sh
cableguy | awk '$1=="WLAN:" {print $2}'
```

Options:

```
-a, --all         also list virtual interfaces (bridges, veth, tunnels, lo)
-d, --details     full view: link, addresses, routes, managers, problems
--dns-name NAME   name the DNS check asks for (default: example.com)
```

`--details` shows, per adapter, carrier, MAC, Wi-Fi network/signal/frequency,
every address (static or dynamic, with remaining lifetime), default routes
with metric and which one is in use, which network manager is in charge, and
the problems found:

- cable plugged in but no carrier, or a link but no address
- an address but no default route
- several default routes with equal metric
- DNS not answering
- an adapter no network manager has claimed (e.g. a fresh USB-C adapter)
- a manager that failed to configure an adapter

Exit status, as with grep: `0` no problems, `1` problems found, `2` cableguy
itself failed. Colors are used only on a terminal and never with `NO_COLOR`
set.

From Waybar, run it in a terminal that stays open, for example:

```json
"on-click": "kitty --hold cableguy --details"
```

## How it works

cableguy reads the network state straight from the Linux kernel, so it works
on any Linux system, whatever manages the network:

- adapters, cable state, addresses and routes via **rtnetlink**
- Wi-Fi network and signal via **nl80211**
- which manager owns an adapter (systemd-networkd, iwd, NetworkManager) via
  the **system D-Bus**, read-only

Reading needs no privileges. Future switching will go through the network
manager that owns the adapter, subject to polkit like `networkctl` and
`iwctl`.

It has no dependencies: netlink, D-Bus and DNS are implemented in the
repository itself, and the binary links only against libc.

## Building

```sh
cargo build --release
```

## License

Not chosen yet.
