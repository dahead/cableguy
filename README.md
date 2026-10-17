# cableguy

A small desktop window for Hyprland that shows every network adapter on the
machine, its state, and the problems worth knowing about — and lets you switch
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

cableguy talks to the network stack these machines already run. It does not
replace or manage that stack.

- Linux with **iwd** (Wi-Fi) and **systemd-networkd** (all links), both reached
  over D-Bus; DNS state comes from **systemd-resolved**
- a Wayland compositor; built and tested for Hyprland
- actions that change links are subject to polkit, like `networkctl` and
  `iwctl`

Machines using NetworkManager are not supported.

## Usage

Open it from a Waybar module click, for example in the `network` module:

```json
"on-click": "cableguy"
```

## Building

```sh
cargo build --release
```

Written in Rust with egui/eframe for the window and zbus for D-Bus.

## License

Not chosen yet.
