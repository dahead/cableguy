# cableguy

A small Linux desktop window that shows every network adapter on the machine, its state, and the problems worth knowing about — and lets you switch
between them.

It is meant for the moment you change how a machine is connected: unplugging
the LAN cable at the desk, moving a laptop from Wi-Fi to a USB-C Ethernet
adapter and back, or wondering why a link is up but nothing loads.

> **Status:** planned. There is no code yet; this README describes the intended
> tool.

## What it shows

One row per adapter — built-in Ethernet, Wi-Fi, USB-C/USB Ethernet adapters —
with:

- link state: cable plugged in or not, Wi-Fi associated or not, and to which
  network
- addresses (IPv4/IPv6) and whether they came from DHCP
- which adapter currently carries the default route
- signal strength for Wi-Fi

## Problems it points out

- cable plugged in but no carrier, or carrier but no address
- an address but no default route
- two adapters both claiming the default route
- DNS not answering
- a USB adapter that appeared but is not managed

## Switching

From the window you can bring an adapter up or down and pick a Wi-Fi network.
How "switch from LAN to Wi-Fi" behaves exactly is still an open design point.

## Requirements

cableguy reads network state straight from the Linux kernel, so the overview
works on any Linux system, whatever manages the network:

- adapters, cable state, addresses and routes via **rtnetlink**
- Wi-Fi network and signal via **nl80211**
- DNS checked with a real test query

Changing things — bringing an adapter up or down, joining a Wi-Fi network —
goes through the network manager that owns the adapter, so cableguy never
fights it. The first supported backend is **iwd + systemd-networkd** (over
D-Bus); NetworkManager may follow. On a system without a supported backend
cableguy still shows everything, it just cannot switch. For each adapter it
shows which manager, if any, is in charge of it.

Actions that change links are subject to polkit, like `networkctl` and
`iwctl`. The window runs on any Wayland or X11 desktop; it was built for
Hyprland.

## Usage

Open it from a Waybar module click, for example in the `network` module:

```json
"on-click": "cableguy"
```

## Building

```sh
cargo build --release
```

Written in Rust: egui/eframe for the window, netlink for reading state, zbus
for the manager backends.

## License

Not chosen yet.
