# cableguy

A small, fast command-line tool that shows every network adapter on a Linux
machine, its state, and what is wrong with it — then exits, like `ls` or `ip`.

It is meant for the moment you change how a machine is connected: unplugging
the LAN cable at the desk, moving a laptop from its USB-C dock to Wi-Fi, or
wondering why a link is up but nothing loads.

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

## Commands

```
cableguy up|down ADAPTER        switch an adapter on or off
cableguy connect ADAPTER [SSID] connect Wi-Fi to SSID or the best known network
cableguy disconnect ADAPTER     disconnect Wi-Fi
cableguy reconnect ADAPTER      down, then up
cableguy repair ADAPTER         restart an adapter and its configuration
cableguy prefer ADAPTER         route traffic through ADAPTER
cableguy fix                    find where the connection breaks and repair it
```

`ADAPTER` is an interface name (`wlan0`) or a label (`LAN`, `USB-LAN`,
`WLAN`) as long as only one adapter carries it. After a command cableguy
waits up to about ten seconds for the change to settle and prints the
overview again; the exit status is the overview's, or `2` if the command
itself failed.

- `connect` uses networks iwd already knows, and open ones. For a new secured
  network, connect once with `iwctl station <device> connect <ssid>`.
- `repair` reapplies systemd-networkd's configuration (which restarts DHCP);
  for Wi-Fi it first switches the device off and on in iwd.
- `prefer` does not touch route metrics: it disconnects Wi-Fi or takes wired
  adapters down until only the preferred adapter has a default route. A
  disconnected Wi-Fi stays disconnected until the next `connect`.
- `fix` asks nothing. It works on adapters that are down or broken, LAN
  first, one step at a time from gentle to hard (switch on, connect, repair,
  reconnect), and stops as soon as an adapter is online and DNS answers. A
  tie between default routes is resolved by preferring the LAN. Each step is
  reported on stderr.

Commands go through the manager that owns the adapter: iwd for Wi-Fi,
systemd-networkd for wired links. Adapters managed by neither (or by
NetworkManager) are refused. systemd-networkd checks with polkit; run from a
terminal, cableguy starts `pkttyagent` so polkit can ask for your password
there, unless a graphical polkit agent is already running.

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
  the **system D-Bus**

Reading needs no privileges. Commands talk to iwd over D-Bus and to
systemd-networkd over **Varlink**, the same way `iwctl` and `networkctl` do.

It has no dependencies: netlink, D-Bus, Varlink and DNS are implemented in the
repository itself, and the binary links only against libc.

## Building

```sh
make build      # cargo build --release
make test       # clippy and the test suite
make deploy     # build, then install to /usr/local/bin (asks for sudo)
make uninstall  # remove it again (sudo make uninstall for /usr/local)
```

`make install` copies an existing build without running cargo, for
`sudo make install` or packaging. `PREFIX` (default `/usr/local`), `BINDIR`
and `DESTDIR` work as usual, e.g. `make deploy PREFIX=~/.local` needs no
sudo.

## License

Not chosen yet.
