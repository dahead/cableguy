//! The DNS check: one real A query per nameserver from `/etc/resolv.conf`,
//! over UDP, with a hand-built packet so every server gets its own verdict.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::model::{DnsOutcome, DnsReport, DnsServerResult};

pub const DEFAULT_NAME: &str = "example.com";
pub const TIMEOUT: Duration = Duration::from_secs(2);

pub const RESOLV_CONF: &str = "/etc/resolv.conf";

/// `nameserver` entries in file order. Scoped IPv6 entries (`fe80::1%eth0`)
/// are skipped: they cannot be expressed as a plain `IpAddr`.
pub fn parse_resolv_conf(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter_map(|line| {
            let line = line.split(['#', ';']).next()?;
            let mut words = line.split_whitespace();
            (words.next()? == "nameserver").then_some(())?;
            words.next()?.parse().ok()
        })
        .collect()
}

/// Queries all servers in parallel; the report keeps the servers' order.
pub fn check(name: &str, servers: &[IpAddr]) -> DnsReport {
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = servers
            .iter()
            .map(|&server| scope.spawn(move || query(name, (server, 53).into())))
            .collect();
        handles
            .into_iter()
            .zip(servers)
            .map(|(h, &server)| DnsServerResult {
                server,
                outcome: h
                    .join()
                    .unwrap_or_else(|_| DnsOutcome::Error("query thread panicked".into())),
            })
            .collect()
    });
    DnsReport {
        name: name.to_owned(),
        servers: results,
    }
}

fn query(name: &str, server: SocketAddr) -> DnsOutcome {
    let id = query_id();
    let Some(packet) = build_query(id, name) else {
        return DnsOutcome::Error(format!("{name:?} is not a valid DNS name"));
    };
    let local: SocketAddr = match server.ip() {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let start = Instant::now();
    let exchange = || -> io::Result<Option<Reply>> {
        let socket = UdpSocket::bind(local)?;
        socket.connect(server)?;
        socket.send(&packet)?;
        let mut buf = [0u8; 1500];
        loop {
            let Some(left) = TIMEOUT
                .checked_sub(start.elapsed())
                .filter(|d| !d.is_zero())
            else {
                return Ok(None);
            };
            socket.set_read_timeout(Some(left))?;
            match socket.recv(&mut buf) {
                // Stray datagrams with another id are ignored, as a resolver would.
                Ok(n) => {
                    if let Some(reply) = parse_reply(id, &buf[..n]) {
                        return Ok(Some(reply));
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
    };
    match exchange() {
        Ok(None) => DnsOutcome::Timeout,
        Err(e) => DnsOutcome::Error(e.to_string()),
        Ok(Some(reply)) => match reply.rcode {
            0 | 3 => DnsOutcome::Answered {
                rtt: start.elapsed(),
                answers: reply.answers,
                nxdomain: reply.rcode == 3,
            },
            code => DnsOutcome::Refused(rcode_name(code)),
        },
    }
}

fn query_id() -> u16 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(Instant::now()) as u16
}

/// A recursive query for the A record of `name`.
pub fn build_query(id: u16, name: &str) -> Option<Vec<u8>> {
    let name = name.trim_end_matches('.');
    if name.is_empty() || name.len() > 253 {
        return None;
    }
    let mut p = Vec::with_capacity(18 + name.len());
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&0x0100u16.to_be_bytes()); // RD
    p.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // QDCOUNT=1
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        p.push(label.len() as u8);
        p.extend_from_slice(label.as_bytes());
    }
    p.push(0);
    p.extend_from_slice(&[0, 1, 0, 1]); // QTYPE=A, QCLASS=IN
    Some(p)
}

#[derive(Debug, PartialEq)]
pub struct Reply {
    pub rcode: u8,
    pub answers: u16,
}

/// Header of a response to query `id`; `None` for anything else.
pub fn parse_reply(id: u16, data: &[u8]) -> Option<Reply> {
    if data.len() < 12 || u16::from_be_bytes([data[0], data[1]]) != id {
        return None;
    }
    let is_response = data[2] & 0x80 != 0;
    is_response.then(|| Reply {
        rcode: data[3] & 0x0f,
        answers: u16::from_be_bytes([data[6], data[7]]),
    })
}

fn rcode_name(code: u8) -> String {
    match code {
        1 => "FORMERR".to_owned(),
        2 => "SERVFAIL".to_owned(),
        4 => "NOTIMP".to_owned(),
        5 => "REFUSED".to_owned(),
        other => format!("RCODE {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolv_conf_parsing() {
        let text = "# generated\n\
                    nameserver 192.168.178.1\n\
                    nameserver   2001:db8::53 # comment\n\
                    nameserver fe80::1%wlan0\n\
                    ; nameserver 10.0.0.1\n\
                    search lan\n\
                    options edns0\n\
                    nameserver 127.0.0.53\n";
        let servers: Vec<IpAddr> = ["192.168.178.1", "2001:db8::53", "127.0.0.53"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(parse_resolv_conf(text), servers);
    }

    #[test]
    fn query_packet_layout() {
        let p = build_query(0xabcd, "example.com.").unwrap();
        let expected: &[u8] = &[
            0xab, 0xcd, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, //
            7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0, //
            0, 1, 0, 1,
        ];
        assert_eq!(p, expected);
    }

    #[test]
    fn invalid_names_are_rejected() {
        assert!(build_query(1, "").is_none());
        assert!(build_query(1, "a..b").is_none());
        assert!(build_query(1, &"x".repeat(64)).is_none());
    }

    #[test]
    fn reply_parsing() {
        let mut reply = build_query(7, "example.com").unwrap();
        assert_eq!(parse_reply(7, &reply), None, "a query is not a reply");
        reply[2] |= 0x80;
        reply[7] = 2;
        assert_eq!(
            parse_reply(7, &reply),
            Some(Reply {
                rcode: 0,
                answers: 2
            })
        );
        assert_eq!(parse_reply(8, &reply), None, "other id");
        reply[3] |= 3;
        assert_eq!(parse_reply(7, &reply).unwrap().rcode, 3);
        assert_eq!(parse_reply(7, &reply[..11]), None, "truncated");
    }

    /// Validates the whole exchange against a local fake server, so a broken
    /// query path cannot masquerade as "DNS not answering".
    #[test]
    fn round_trip_against_local_server() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let task = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, peer) = server.recv_from(&mut buf).unwrap();
            // A stray datagram with the wrong id first, then the real reply.
            let mut stray = buf[..n].to_vec();
            stray[0] ^= 0xff;
            stray[2] |= 0x80;
            server.send_to(&stray, peer).unwrap();
            let mut reply = buf[..n].to_vec();
            reply[2] |= 0x80;
            reply[7] = 1;
            server.send_to(&reply, peer).unwrap();
        });
        let outcome = query("example.com", addr);
        assert!(
            matches!(
                outcome,
                DnsOutcome::Answered {
                    answers: 1,
                    nxdomain: false,
                    ..
                }
            ),
            "{outcome:?}"
        );
        task.join().unwrap();
    }

    #[test]
    fn silent_server_times_out() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let outcome = query("example.com", server.local_addr().unwrap());
        assert_eq!(outcome, DnsOutcome::Timeout);
    }
}
