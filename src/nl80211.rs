//! nl80211 over generic netlink: which Wi-Fi interfaces are associated, with
//! which SSID, on which frequency, at what signal.

use std::collections::HashMap;
use std::io;

use crate::model::WifiLink;
use crate::netlink::{self, Socket, attr_u32, attrs, push_attr};

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const NL80211_CMD_GET_INTERFACE: u8 = 5;
const NL80211_CMD_GET_STATION: u8 = 17;
const NL80211_ATTR_IFINDEX: u16 = 3;
const NL80211_ATTR_IFTYPE: u16 = 5;
const NL80211_ATTR_STA_INFO: u16 = 21;
const NL80211_ATTR_WIPHY_FREQ: u16 = 38;
const NL80211_ATTR_SSID: u16 = 52;
const NL80211_IFTYPE_STATION: u32 = 2;
const NL80211_STA_INFO_SIGNAL: u16 = 7;
const NL80211_STA_INFO_SIGNAL_AVG: u16 = 13;

pub struct Nl80211 {
    socket: Socket,
    family: u16,
}

impl Nl80211 {
    /// `Ok(None)` when the kernel has no nl80211 (no Wi-Fi drivers loaded).
    pub fn open() -> io::Result<Option<Self>> {
        let mut socket = Socket::open(netlink::NETLINK_GENERIC)?;
        let mut req = genl_header(CTRL_CMD_GETFAMILY);
        push_attr(&mut req, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        let reply = match socket.request(GENL_ID_CTRL, &req) {
            Ok(reply) => reply,
            Err(e) if e.raw_os_error() == Some(2) => return Ok(None), // ENOENT
            Err(e) => return Err(e),
        };
        let family = reply
            .iter()
            .flat_map(|m| attrs(m.payload.get(4..).unwrap_or_default()))
            .find(|(k, _)| *k == CTRL_ATTR_FAMILY_ID)
            .and_then(|(_, v)| Some(u16::from_ne_bytes(v.get(..2)?.try_into().ok()?)));
        Ok(family.map(|family| Self { socket, family }))
    }

    /// Client-mode Wi-Fi interfaces by index; non-associated ones have no SSID.
    pub fn links(&mut self) -> io::Result<HashMap<u32, WifiLink>> {
        let msgs = self
            .socket
            .dump(self.family, &genl_header(NL80211_CMD_GET_INTERFACE))?;
        let mut out = HashMap::new();
        for m in msgs {
            if let Some((index, mut link)) = parse_interface(&m.payload) {
                if link.ssid.is_some() {
                    link.signal_dbm = self.signal(index)?;
                }
                out.insert(index, link);
            }
        }
        Ok(out)
    }

    /// Signal of the access point: the average if the driver reports one.
    fn signal(&mut self, index: u32) -> io::Result<Option<i8>> {
        let mut req = genl_header(NL80211_CMD_GET_STATION);
        push_attr(&mut req, NL80211_ATTR_IFINDEX, &index.to_ne_bytes());
        let msgs = self.socket.dump(self.family, &req)?;
        Ok(msgs.iter().find_map(|m| parse_station_signal(&m.payload)))
    }
}

fn genl_header(cmd: u8) -> Vec<u8> {
    vec![cmd, 1, 0, 0]
}

pub fn parse_interface(p: &[u8]) -> Option<(u32, WifiLink)> {
    let (mut index, mut iftype) = (None, None);
    let mut link = WifiLink::default();
    for (kind, value) in attrs(p.get(4..)?) {
        match kind {
            NL80211_ATTR_IFINDEX => index = attr_u32(value),
            NL80211_ATTR_IFTYPE => iftype = attr_u32(value),
            NL80211_ATTR_WIPHY_FREQ => link.freq_mhz = attr_u32(value),
            // Raw bytes, not NUL-terminated; usually UTF-8.
            NL80211_ATTR_SSID => link.ssid = Some(String::from_utf8_lossy(value).into_owned()),
            _ => {}
        }
    }
    // P2P devices have no index; AP or monitor mode is no client connection.
    if iftype != Some(NL80211_IFTYPE_STATION) {
        return None;
    }
    index.map(|i| (i, link))
}

pub fn parse_station_signal(p: &[u8]) -> Option<i8> {
    let info = attrs(p.get(4..)?)
        .find(|(k, _)| *k == NL80211_ATTR_STA_INFO)?
        .1;
    let get = |want| {
        attrs(info)
            .find(|(k, _)| *k == want)
            .and_then(|(_, v)| v.first().map(|&b| b as i8))
    };
    get(NL80211_STA_INFO_SIGNAL_AVG).or_else(|| get(NL80211_STA_INFO_SIGNAL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associated_station_interface() {
        let mut p = genl_header(7);
        push_attr(&mut p, NL80211_ATTR_IFINDEX, &4u32.to_ne_bytes());
        push_attr(
            &mut p,
            NL80211_ATTR_IFTYPE,
            &NL80211_IFTYPE_STATION.to_ne_bytes(),
        );
        push_attr(&mut p, NL80211_ATTR_WIPHY_FREQ, &5180u32.to_ne_bytes());
        push_attr(&mut p, NL80211_ATTR_SSID, b"dhwlan");
        let (index, link) = parse_interface(&p).unwrap();
        assert_eq!(index, 4);
        assert_eq!(link.ssid.as_deref(), Some("dhwlan"));
        assert_eq!(link.freq_mhz, Some(5180));
    }

    #[test]
    fn p2p_device_and_ap_mode_are_skipped() {
        let mut p2p = genl_header(7);
        push_attr(&mut p2p, NL80211_ATTR_IFTYPE, &10u32.to_ne_bytes());
        assert!(parse_interface(&p2p).is_none());
        let mut ap = genl_header(7);
        push_attr(&mut ap, NL80211_ATTR_IFINDEX, &5u32.to_ne_bytes());
        push_attr(&mut ap, NL80211_ATTR_IFTYPE, &3u32.to_ne_bytes());
        assert!(parse_interface(&ap).is_none());
    }

    #[test]
    fn station_signal_prefers_average() {
        let mut info = Vec::new();
        push_attr(&mut info, NL80211_STA_INFO_SIGNAL, &[(-56i8) as u8]);
        push_attr(&mut info, NL80211_STA_INFO_SIGNAL_AVG, &[(-55i8) as u8]);
        let mut p = genl_header(19);
        push_attr(&mut p, 0x8000 | NL80211_ATTR_STA_INFO, &info);
        assert_eq!(parse_station_signal(&p), Some(-55));

        let mut only_last = Vec::new();
        push_attr(&mut only_last, NL80211_STA_INFO_SIGNAL, &[(-70i8) as u8]);
        let mut p = genl_header(19);
        push_attr(&mut p, NL80211_ATTR_STA_INFO, &only_last);
        assert_eq!(parse_station_signal(&p), Some(-70));
    }
}
