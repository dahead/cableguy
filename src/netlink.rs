//! Netlink framing: request/response over a raw socket, message headers and
//! attribute (TLV) parsing. Shared by rtnetlink and generic netlink.

use std::fs::File;
use std::io::{self, Read, Write};

use crate::sys;

pub const NETLINK_ROUTE: i32 = 0;
pub const NETLINK_GENERIC: i32 = 16;

const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const HEADER_LEN: usize = 16;

/// One message's type and the payload after the netlink header.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub kind: u16,
    pub payload: Vec<u8>,
}

pub struct Socket {
    file: File,
    seq: u32,
}

impl Socket {
    pub fn open(protocol: i32) -> io::Result<Self> {
        Ok(Self {
            file: sys::netlink_socket(protocol)?,
            seq: 0,
        })
    }

    /// Sends a dump request and collects every reply message.
    pub fn dump(&mut self, kind: u16, payload: &[u8]) -> io::Result<Vec<Message>> {
        self.transact(kind, NLM_F_REQUEST | NLM_F_DUMP, payload)
    }

    /// Sends a single request; the reply is whatever precedes the ack.
    pub fn request(&mut self, kind: u16, payload: &[u8]) -> io::Result<Vec<Message>> {
        self.transact(kind, NLM_F_REQUEST | NLM_F_ACK, payload)
    }

    fn transact(&mut self, kind: u16, flags: u16, payload: &[u8]) -> io::Result<Vec<Message>> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        self.file.write_all(&encode(kind, flags, seq, payload))?;

        let mut out = Vec::new();
        // Large dumps arrive as several datagrams; 64 KiB never truncates one.
        let mut buf = vec![0u8; 65536];
        loop {
            let n = self.file.read(&mut buf)?;
            for msg in split(&buf[..n]) {
                if msg.seq != seq {
                    continue;
                }
                match msg.kind {
                    NLMSG_DONE => return Ok(out),
                    NLMSG_ERROR => {
                        let errno = msg
                            .payload
                            .get(..4)
                            .map_or(0, |b| i32::from_ne_bytes(b.try_into().unwrap()));
                        return if errno == 0 {
                            Ok(out)
                        } else {
                            Err(io::Error::from_raw_os_error(-errno))
                        };
                    }
                    kind => out.push(Message {
                        kind,
                        payload: msg.payload.to_vec(),
                    }),
                }
            }
        }
    }
}

pub fn encode(kind: u16, flags: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
    let len = HEADER_LEN + payload.len();
    let mut msg = Vec::with_capacity(align(len));
    msg.extend_from_slice(&(len as u32).to_ne_bytes());
    msg.extend_from_slice(&kind.to_ne_bytes());
    msg.extend_from_slice(&flags.to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes()); // port id: the kernel fills it
    msg.extend_from_slice(payload);
    msg.resize(align(len), 0);
    msg
}

pub struct Raw<'a> {
    pub kind: u16,
    pub seq: u32,
    pub payload: &'a [u8],
}

/// The messages packed into one datagram. Stops at the first malformed
/// header instead of reading past it.
pub fn split(mut data: &[u8]) -> Vec<Raw<'_>> {
    let mut out = Vec::new();
    while data.len() >= HEADER_LEN {
        let len = u32_at(data, 0) as usize;
        if len < HEADER_LEN || len > data.len() {
            break;
        }
        out.push(Raw {
            kind: u16::from_ne_bytes([data[4], data[5]]),
            seq: u32_at(data, 8),
            payload: &data[HEADER_LEN..len],
        });
        data = &data[align(len).min(data.len())..];
    }
    out
}

pub fn align(len: usize) -> usize {
    (len + 3) & !3
}

pub fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(data[at..at + 4].try_into().unwrap())
}

/// Iterates `(type, value)` over attributes. The nested and byte-order flag
/// bits are stripped from the type.
pub fn attrs(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        if data.len() < 4 {
            return None;
        }
        let len = u16::from_ne_bytes([data[0], data[1]]) as usize;
        if len < 4 || len > data.len() {
            return None;
        }
        let kind = u16::from_ne_bytes([data[2], data[3]]) & 0x3fff;
        let value = &data[4..len];
        data = &data[align(len).min(data.len())..];
        Some((kind, value))
    })
}

pub fn push_attr(buf: &mut Vec<u8>, kind: u16, value: &[u8]) {
    let len = 4 + value.len();
    buf.extend_from_slice(&(len as u16).to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(value);
    buf.resize(buf.len() + align(len) - len, 0);
}

pub fn attr_u32(value: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(value.get(..4)?.try_into().ok()?))
}

/// A NUL-terminated string attribute.
pub fn attr_str(value: &[u8]) -> String {
    let end = value.iter().position(|&b| b == 0).unwrap_or(value.len());
    String::from_utf8_lossy(&value[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_then_split_round_trips() {
        let a = encode(18, NLM_F_REQUEST, 7, &[1, 2, 3]);
        assert_eq!(a.len(), 20, "padded to 4 bytes");
        assert_eq!(u32_at(&a, 0), 19, "length excludes padding");
        let b = encode(3, 0, 7, &[]);
        let both = [a, b].concat();
        let msgs = split(&both);
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            (msgs[0].kind, msgs[0].seq, msgs[0].payload),
            (18, 7, &[1u8, 2, 3][..])
        );
        assert_eq!(msgs[1].kind, NLMSG_DONE);
    }

    #[test]
    fn split_stops_at_garbage() {
        let mut data = encode(16, 0, 1, &[0; 8]);
        data.extend_from_slice(&[0xff; 16]);
        assert_eq!(split(&data).len(), 1);
        assert!(split(&[0; 10]).is_empty());
    }

    #[test]
    fn attributes_round_trip_and_strip_flags() {
        let mut buf = Vec::new();
        push_attr(&mut buf, 3, b"wlan0\0");
        push_attr(&mut buf, 0x8000 | 18, &[9, 9, 9, 9]);
        push_attr(&mut buf, 4, &42u32.to_ne_bytes());
        let parsed: Vec<_> = attrs(&buf).collect();
        assert_eq!(parsed.len(), 3);
        assert_eq!(attr_str(parsed[0].1), "wlan0");
        assert_eq!(parsed[1].0, 18);
        assert_eq!(attr_u32(parsed[2].1), Some(42));
    }

    #[test]
    fn truncated_attribute_ends_iteration() {
        let mut buf = Vec::new();
        push_attr(&mut buf, 1, &[1, 2, 3, 4]);
        buf.extend_from_slice(&[50, 0, 2, 0]); // claims 50 bytes, has 4
        assert_eq!(attrs(&buf).count(), 1);
    }
}
