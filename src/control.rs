//! The calls that change state, each through the manager that owns the
//! adapter: networkd over Varlink, iwd over D-Bus. networkd checks its calls
//! with polkit; when stdin is a terminal, `pkttyagent` is started so polkit
//! can ask for a password there, as `networkctl` does. cableguy itself never
//! sees a password. iwd allows its D-Bus callers by group, without polkit.

use std::io::{self, IsTerminal, Read};
use std::process::{Child, Command};
use std::time::Duration;

use crate::dbus::{Bus, Value};
use crate::varlink::Varlink;

const NETWORKD_VARLINK: &str = "/run/systemd/netif/io.systemd.Network";
const IWD: &str = "net.connman.iwd";
const IWD_DEVICE: &str = "net.connman.iwd.Device";
const IWD_STATION: &str = "net.connman.iwd.Station";
const IWD_NETWORK: &str = "net.connman.iwd.Network";
/// Long enough to type a polkit password.
const AUTH_TIMEOUT: Duration = Duration::from_secs(120);
/// iwd's `Network.Connect` returns once the connection is up or has failed.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub enum LinkOp {
    Up,
    Down,
    Reconfigure,
}

/// One session of state changes. The bus connection and the polkit agent are
/// set up on first use and torn down on drop.
#[derive(Default)]
pub struct Control {
    bus: Option<Bus>,
    agent: Option<Child>,
    agent_tried: bool,
}

impl Drop for Control {
    fn drop(&mut self) {
        if let Some(mut agent) = self.agent.take() {
            let _ = agent.kill();
            let _ = agent.wait();
        }
    }
}

impl Control {
    /// networkd: take a link up or down, or apply its configuration again
    /// (which also restarts DHCP).
    pub fn link(&mut self, op: LinkOp, index: u32) -> io::Result<()> {
        self.start_agent();
        let method = match op {
            LinkOp::Up => "io.systemd.Network.Link.Up",
            LinkOp::Down => "io.systemd.Network.Link.Down",
            LinkOp::Reconfigure => "io.systemd.Network.Link.Reconfigure",
        };
        let mut v = Varlink::connect(NETWORKD_VARLINK, AUTH_TIMEOUT)
            .map_err(|e| io::Error::new(e.kind(), format!("systemd-networkd: {e}")))?;
        v.call(
            method,
            &format!("{{\"InterfaceIndex\":{index},\"allowInteractiveAuthentication\":true}}"),
        )
        .map(drop)
        .map_err(|e| match e.to_string().as_str() {
            "io.systemd.InteractiveAuthenticationRequired" => io::Error::other(
                "polkit needs a password, but there is no terminal or polkit agent to ask",
            ),
            "org.varlink.service.PermissionDenied" => io::Error::other("polkit refused"),
            "io.systemd.Network.Link.InterfaceUnmanaged" => {
                io::Error::other("systemd-networkd does not manage this link")
            }
            _ => e,
        })
    }

    /// iwd: switch a Wi-Fi device on or off.
    pub fn wifi_power(&mut self, name: &str, on: bool) -> io::Result<()> {
        let path = self.iwd_device(name)?.path;
        self.bus()?
            .set_bool_property(IWD, &path, IWD_DEVICE, "Powered", on)
    }

    /// iwd: leave the current network. iwd then also stops autoconnecting
    /// until the next explicit connect.
    pub fn wifi_disconnect(&mut self, name: &str) -> io::Result<()> {
        let path = self.iwd_device(name)?.path;
        self.bus()?
            .call(IWD, &path, IWD_STATION, "Disconnect", &[])
            .map(drop)
    }

    /// iwd: connect to `ssid`, or to the best known network in range. Only
    /// networks iwd already has a profile for, and open ones, are accepted:
    /// without an iwd agent there is no way to ask for a passphrase. Returns
    /// the network's name.
    pub fn wifi_connect(&mut self, name: &str, ssid: Option<&str>) -> io::Result<String> {
        let device = self.iwd_device(name)?;
        if !device.powered {
            return Err(io::Error::other(format!("{name} is switched off")));
        }
        let bus = self.bus()?;
        let ordered = bus.call(IWD, &device.path, IWD_STATION, "GetOrderedNetworks", &[])?;
        // a(on): network path and signal, best first.
        let mut networks = Vec::new();
        for entry in ordered.first().map(Value::items).unwrap_or_default() {
            let Some(path) = entry.items().first().and_then(Value::str) else {
                continue;
            };
            let props = bus.call(
                IWD,
                path,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                &[IWD_NETWORK],
            )?;
            let Some(props) = props.first() else { continue };
            networks.push(Network {
                path: path.to_owned(),
                name: props.get("Name").and_then(Value::str).unwrap_or("").to_owned(),
                open: props.get("Type").and_then(Value::str) == Some("open"),
                known: props.get("KnownNetwork").is_some(),
                connected: props.get("Connected").and_then(Value::bool) == Some(true),
            });
        }
        let network = pick_network(&networks, ssid).map_err(io::Error::other)?;
        if !network.connected {
            bus.set_timeout(CONNECT_TIMEOUT)?;
            let result = bus.call(IWD, &network.path, IWD_NETWORK, "Connect", &[]);
            bus.set_timeout(crate::dbus::TIMEOUT)?;
            result?;
        }
        Ok(network.name.clone())
    }

    fn bus(&mut self) -> io::Result<&mut Bus> {
        if self.bus.is_none() {
            self.bus = Some(Bus::system()?);
        }
        Ok(self.bus.as_mut().expect("just set"))
    }

    fn iwd_device(&mut self, name: &str) -> io::Result<IwdDevice> {
        let bus = self.bus()?;
        let reply = bus.call(
            IWD,
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            &[],
        )?;
        for object in reply.first().map(Value::items).unwrap_or_default() {
            let [path, ifaces] = object.items() else {
                continue;
            };
            let Some(device) = ifaces.get(IWD_DEVICE) else {
                continue;
            };
            if device.get("Name").and_then(Value::str) == Some(name) {
                return Ok(IwdDevice {
                    path: path.str().unwrap_or("").to_owned(),
                    powered: device.get("Powered").and_then(Value::bool).unwrap_or(true),
                });
            }
        }
        Err(io::Error::other(format!("iwd does not know {name}")))
    }

    /// Starts `pkttyagent` for this process once, if stdin is a terminal, and
    /// waits until it has registered with polkit. A graphical agent that is
    /// already running takes precedence (`--fallback`). Without either,
    /// polkit refuses and the call's error says so.
    fn start_agent(&mut self) {
        if self.agent_tried || !io::stdin().is_terminal() {
            return;
        }
        self.agent_tried = true;
        let Ok((mut ready, notify)) = io::pipe() else {
            return;
        };
        // The agent prompts on the controlling terminal, so its stdout is
        // free to carry the readiness notification.
        let pid = std::process::id().to_string();
        let child = Command::new("pkttyagent")
            .args(["--process", &pid, "--fallback", "--notify-fd", "1"])
            .stdout(notify)
            .spawn();
        if let Ok(child) = child {
            // Returns on the notification, or at EOF if the agent exits.
            let _ = ready.read(&mut [0u8]);
            self.agent = Some(child);
        }
    }
}

struct IwdDevice {
    path: String,
    powered: bool,
}

#[derive(Debug, Clone)]
struct Network {
    path: String,
    name: String,
    open: bool,
    known: bool,
    connected: bool,
}

/// The network `ssid` names, or else the connected one, or else the best
/// known one; `networks` is in iwd's order, best first.
fn pick_network<'a>(networks: &'a [Network], ssid: Option<&str>) -> Result<&'a Network, String> {
    let Some(ssid) = ssid else {
        return networks
            .iter()
            .find(|n| n.connected)
            .or_else(|| networks.iter().find(|n| n.known))
            .ok_or_else(|| "no known Wi-Fi network in range".to_owned());
    };
    let network = networks
        .iter()
        .find(|n| n.name == ssid)
        .ok_or_else(|| format!("{ssid:?} is not in range (as of iwd's last scan)"))?;
    if network.known || network.open {
        Ok(network)
    } else {
        Err(format!(
            "iwd has no passphrase for {ssid:?}; connect once with `iwctl station <device> connect {ssid}`"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(name: &str, known: bool, open: bool) -> Network {
        Network {
            path: format!("/net/{name}"),
            name: name.to_owned(),
            open,
            known,
            connected: false,
        }
    }

    #[test]
    fn without_ssid_the_best_known_network_wins() {
        let nets = [net("cafe", false, true), net("home", true, false), net("work", true, false)];
        assert_eq!(pick_network(&nets, None).unwrap().name, "home");
        assert!(pick_network(&nets[..1], None).is_err());
        let mut connected = nets.clone();
        connected[2].connected = true;
        assert_eq!(pick_network(&connected, None).unwrap().name, "work");
    }

    #[test]
    fn named_network_must_be_known_or_open() {
        let nets = [net("cafe", false, true), net("neighbour", false, false)];
        assert_eq!(pick_network(&nets, Some("cafe")).unwrap().name, "cafe");
        assert!(pick_network(&nets, Some("neighbour")).unwrap_err().contains("iwctl"));
        assert!(pick_network(&nets, Some("absent")).unwrap_err().contains("not in range"));
    }
}
