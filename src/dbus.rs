//! A minimal D-Bus client: system bus over its Unix socket, SASL EXTERNAL
//! authentication, method calls with string arguments (plus setting a boolean
//! property), and a decoder for any reply signature. Enough for reading
//! manager state and for the iwd calls that change it.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::sys;

const DEFAULT_SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
pub const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_MESSAGE: usize = 64 << 20;

const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;

const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SIGNATURE: u8 = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Double(f64),
    /// Strings, object paths and signatures.
    Str(String),
    Array(Vec<Value>),
    /// Structs, and dict entries as two-element structs.
    Struct(Vec<Value>),
    Variant(Box<Value>),
    UnixFd(u32),
}

impl Value {
    /// Looks through any number of variant wrappers.
    pub fn inner(&self) -> &Value {
        match self {
            Value::Variant(v) => v.inner(),
            other => other,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self.inner() {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn bool(&self) -> Option<bool> {
        match self.inner() {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn u32(&self) -> Option<u32> {
        match self.inner() {
            Value::U32(v) => Some(*v),
            Value::I32(v) => u32::try_from(*v).ok(),
            _ => None,
        }
    }

    /// Elements of an array or fields of a struct; empty for anything else.
    pub fn items(&self) -> &[Value] {
        match self.inner() {
            Value::Array(v) | Value::Struct(v) => v,
            _ => &[],
        }
    }

    /// Value for `key` in a dict (an array of two-element structs).
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.items().iter().find_map(|entry| match entry.items() {
            [k, v] if k.str() == Some(key) => Some(v),
            _ => None,
        })
    }
}

pub struct Bus {
    stream: UnixStream,
    serial: u32,
}

impl Bus {
    pub fn system() -> io::Result<Self> {
        let path = std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
            .ok()
            .and_then(|a| unix_path(&a))
            .unwrap_or_else(|| DEFAULT_SYSTEM_BUS.to_owned());
        let mut stream = UnixStream::connect(&path)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;

        let uid_hex: String = sys::uid()
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        stream.write_all(format!("\0AUTH EXTERNAL {uid_hex}\r\n").as_bytes())?;
        let line = read_line(&mut stream)?;
        if !line.starts_with("OK ") {
            return Err(io::Error::other(format!(
                "D-Bus authentication refused: {line}"
            )));
        }
        stream.write_all(b"BEGIN\r\n")?;

        let mut bus = Self { stream, serial: 0 };
        bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            &[],
        )?;
        Ok(bus)
    }

    /// Calls a method with string arguments and returns the reply's values.
    /// An error reply becomes an `io::Error` carrying the D-Bus error name.
    pub fn call(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[&str],
    ) -> io::Result<Vec<Value>> {
        let mut body = Writer::default();
        for a in args {
            body.string(a);
        }
        let signature = "s".repeat(args.len());
        self.call_raw(destination, path, interface, member, &signature, &body.buf)
    }

    /// Calls a method whose body is already marshalled.
    fn call_raw(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> io::Result<Vec<Value>> {
        self.serial += 1;
        let serial = self.serial;
        let msg = method_call(serial, destination, path, interface, member, signature, body);
        self.stream.write_all(&msg)?;
        loop {
            let reply = read_message(&mut self.stream)?;
            // Signals such as NameAcquired arrive unasked; skip them.
            if reply.reply_serial != Some(serial) {
                continue;
            }
            return match reply.kind {
                METHOD_RETURN => Ok(reply.body),
                ERROR => {
                    let text = reply.body.first().and_then(Value::str).unwrap_or("");
                    let name = reply.error_name.unwrap_or_default();
                    Err(io::Error::other(format!("{name}: {text}")))
                }
                other => Err(io::Error::other(format!(
                    "unexpected D-Bus message type {other}"
                ))),
            };
        }
    }

    pub fn property(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        name: &str,
    ) -> io::Result<Value> {
        let mut reply = self.call(
            destination,
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            &[interface, name],
        )?;
        match reply.pop() {
            Some(Value::Variant(v)) => Ok(*v),
            _ => Err(io::Error::other(format!(
                "property {interface}.{name}: malformed reply"
            ))),
        }
    }

    pub fn set_bool_property(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        name: &str,
        value: bool,
    ) -> io::Result<()> {
        let mut body = Writer::default();
        body.string(interface);
        body.string(name);
        body.signature("b");
        body.u32(value.into());
        self.call_raw(
            destination,
            path,
            "org.freedesktop.DBus.Properties",
            "Set",
            "ssv",
            &body.buf,
        )
        .map(drop)
    }

    /// How long a reply may take. Some calls, like iwd's `Network.Connect`,
    /// only return once the operation is over.
    pub fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(timeout))
    }

    pub fn name_has_owner(&mut self, name: &str) -> io::Result<bool> {
        let reply = self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            &[name],
        )?;
        Ok(reply.first().and_then(Value::bool).unwrap_or(false))
    }
}

/// The socket path from a bus address such as `unix:path=/run/dbus/x;...`.
fn unix_path(address: &str) -> Option<String> {
    address.split(';').find_map(|entry| {
        let params = entry.strip_prefix("unix:")?;
        params
            .split(',')
            .find_map(|kv| kv.strip_prefix("path="))
            .map(str::to_owned)
    })
}

fn read_line(stream: &mut impl Read) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8];
    while !line.ends_with(b"\r\n") {
        stream.read_exact(&mut byte)?;
        line.push(byte[0]);
        if line.len() > 4096 {
            return Err(io::Error::other("D-Bus authentication line too long"));
        }
    }
    line.truncate(line.len() - 2);
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// Little-endian marshalling, enough to build method calls.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn align(&mut self, n: usize) {
        while !self.buf.len().is_multiple_of(n) {
            self.buf.push(0);
        }
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn u32(&mut self, v: u32) {
        self.align(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Also used for object paths, which marshal identically.
    pub fn string(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }

    pub fn signature(&mut self, s: &str) {
        self.u8(s.len() as u8);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }

    fn patch_u32(&mut self, at: usize, v: u32) {
        self.buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Builds a message. `fields` are header fields as (code, type, value), all
/// string-typed except `REPLY_SERIAL`; `body` is already marshalled.
pub fn message(
    kind: u8,
    serial: u32,
    fields: &[(u8, char, &str)],
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut m = Writer::default();
    m.u8(b'l');
    m.u8(kind);
    m.u8(0);
    m.u8(1);
    m.u32(body.len() as u32);
    m.u32(serial);
    let len_at = m.buf.len();
    m.u32(0);
    m.align(8);
    let start = m.buf.len();
    let field = |m: &mut Writer, code: u8, ty: char, value: &str| {
        m.align(8);
        m.u8(code);
        m.signature(&ty.to_string());
        match ty {
            'g' => m.signature(value),
            'u' => m.u32(value.parse().unwrap_or(0)),
            _ => m.string(value),
        }
    };
    for &(code, ty, value) in fields {
        field(&mut m, code, ty, value);
    }
    if !signature.is_empty() {
        field(&mut m, FIELD_SIGNATURE, 'g', signature);
    }
    let fields_len = (m.buf.len() - start) as u32;
    m.patch_u32(len_at, fields_len);
    m.align(8);
    m.buf.extend_from_slice(body);
    m.buf
}

fn method_call(
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    message(
        METHOD_CALL,
        serial,
        &[
            (FIELD_PATH, 'o', path),
            (FIELD_DESTINATION, 's', destination),
            (FIELD_INTERFACE, 's', interface),
            (FIELD_MEMBER, 's', member),
        ],
        signature,
        body,
    )
}

#[derive(Debug)]
pub struct Incoming {
    pub kind: u8,
    pub reply_serial: Option<u32>,
    pub error_name: Option<String>,
    pub body: Vec<Value>,
}

pub fn read_message(stream: &mut impl Read) -> io::Result<Incoming> {
    let mut fixed = [0u8; 16];
    stream.read_exact(&mut fixed)?;
    let big_endian = match fixed[0] {
        b'l' => false,
        b'B' => true,
        _ => return Err(io::Error::other("not a D-Bus message")),
    };
    let word = |at: usize| {
        let b: [u8; 4] = fixed[at..at + 4].try_into().unwrap();
        if big_endian {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let body_len = word(4) as usize;
    let fields_len = word(12) as usize;
    let header_len = (16 + fields_len).next_multiple_of(8);
    if header_len + body_len > MAX_MESSAGE {
        return Err(io::Error::other("D-Bus message too large"));
    }
    let mut data = fixed.to_vec();
    data.resize(header_len + body_len, 0);
    stream.read_exact(&mut data[16..])?;

    let mut r = Reader {
        data: &data[..header_len],
        pos: 12,
        big_endian,
    };
    let fields = r.value(b"a(yv)")?;
    let (mut reply_serial, mut error_name, mut signature) = (None, None, String::new());
    for f in fields.items() {
        if let [Value::Byte(code), value] = f.items() {
            match *code {
                FIELD_REPLY_SERIAL => reply_serial = value.u32(),
                FIELD_ERROR_NAME => error_name = value.str().map(str::to_owned),
                FIELD_SIGNATURE => signature = value.str().unwrap_or("").to_owned(),
                _ => {}
            }
        }
    }

    let mut r = Reader {
        data: &data[header_len..],
        pos: 0,
        big_endian,
    };
    let mut body = Vec::new();
    let mut sig = signature.as_bytes();
    while !sig.is_empty() {
        let n = single_type_len(sig)?;
        body.push(r.value(&sig[..n])?);
        sig = &sig[n..];
    }
    Ok(Incoming {
        kind: fixed[1],
        reply_serial,
        error_name,
        body,
    })
}

fn bad(what: &str) -> io::Error {
    io::Error::other(format!("malformed D-Bus data: {what}"))
}

/// Length of the first complete type in a signature.
fn single_type_len(sig: &[u8]) -> io::Result<usize> {
    match sig.first() {
        None => Err(bad("empty signature")),
        Some(b'a') => Ok(1 + single_type_len(&sig[1..])?),
        Some(&open @ (b'(' | b'{')) => {
            let close = if open == b'(' { b')' } else { b'}' };
            let mut depth = 0;
            for (i, &c) in sig.iter().enumerate() {
                if c == b'(' || c == b'{' {
                    depth += 1;
                } else if c == b')' || c == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        return if c == close {
                            Ok(i + 1)
                        } else {
                            Err(bad("brackets"))
                        };
                    }
                }
            }
            Err(bad("unclosed container"))
        }
        Some(_) => Ok(1),
    }
}

fn alignment(code: u8) -> usize {
    match code {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 4,
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl Reader<'_> {
    fn align(&mut self, n: usize) -> io::Result<()> {
        self.pos = self.pos.next_multiple_of(n);
        if self.pos > self.data.len() {
            return Err(bad("alignment past end"));
        }
        Ok(())
    }

    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.align(N.min(8))?;
        let end = self.pos + N;
        let bytes = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| bad("truncated"))?;
        self.pos = end;
        let mut b: [u8; N] = bytes.try_into().unwrap();
        if self.big_endian {
            b.reverse();
        }
        Ok(b)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn bytes(&mut self, len: usize) -> io::Result<String> {
        let end = self.pos + len;
        let b = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| bad("truncated string"))?;
        self.pos = end + 1; // trailing NUL
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    fn value(&mut self, sig: &[u8]) -> io::Result<Value> {
        Ok(match sig[0] {
            b'y' => Value::Byte(self.take::<1>()?[0]),
            b'b' => Value::Bool(self.u32()? != 0),
            b'n' => Value::I16(i16::from_le_bytes(self.take()?)),
            b'q' => Value::U16(u16::from_le_bytes(self.take()?)),
            b'i' => Value::I32(i32::from_le_bytes(self.take()?)),
            b'u' => Value::U32(self.u32()?),
            b'h' => Value::UnixFd(self.u32()?),
            b'x' => Value::I64(i64::from_le_bytes(self.take()?)),
            b't' => Value::U64(u64::from_le_bytes(self.take()?)),
            b'd' => Value::Double(f64::from_le_bytes(self.take()?)),
            b's' | b'o' => {
                let len = self.u32()? as usize;
                Value::Str(self.bytes(len)?)
            }
            b'g' => {
                let len = self.take::<1>()?[0] as usize;
                Value::Str(self.bytes(len)?)
            }
            b'v' => {
                let len = self.take::<1>()?[0] as usize;
                let inner = self.bytes(len)?;
                let inner = inner.as_bytes();
                if inner.is_empty() || single_type_len(inner)? != inner.len() {
                    return Err(bad("variant signature"));
                }
                Value::Variant(Box::new(self.value(inner)?))
            }
            b'a' => {
                let len = self.u32()? as usize;
                let elem = &sig[1..1 + single_type_len(&sig[1..])?];
                self.align(alignment(elem[0]))?;
                let end = self.pos + len;
                if end > self.data.len() {
                    return Err(bad("array past end"));
                }
                let mut items = Vec::new();
                while self.pos < end {
                    items.push(self.value(elem)?);
                }
                Value::Array(items)
            }
            b'(' | b'{' => {
                self.align(8)?;
                let mut inner = &sig[1..sig.len() - 1];
                let mut fields = Vec::new();
                while !inner.is_empty() {
                    let n = single_type_len(inner)?;
                    fields.push(self.value(&inner[..n])?);
                    inner = &inner[n..];
                }
                Value::Struct(fields)
            }
            other => return Err(bad(&format!("type code {:?}", other as char))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bytes: &[u8]) -> Incoming {
        read_message(&mut &bytes[..]).unwrap()
    }

    #[test]
    fn method_call_parses_back() {
        let mut body = Writer::default();
        body.string("a");
        body.string("bc");
        let msg = method_call(
            7,
            "org.example",
            "/org/example",
            "org.example.I",
            "Get",
            "ss",
            &body.buf,
        );
        let m = parse(&msg);
        assert_eq!(m.kind, METHOD_CALL);
        assert_eq!(m.body, [Value::Str("a".into()), Value::Str("bc".into())]);
    }

    /// `Properties.Set` body as `set_bool_property` builds it.
    #[test]
    fn set_property_body_parses_back() {
        let mut body = Writer::default();
        body.string("net.connman.iwd.Device");
        body.string("Powered");
        body.signature("b");
        body.u32(0);
        let msg = method_call(1, "a.b", "/a", "a.b", "Set", "ssv", &body.buf);
        let m = parse(&msg);
        assert_eq!(m.body[1].str(), Some("Powered"));
        assert_eq!(m.body[2].bool(), Some(false));
    }

    #[test]
    fn reply_with_serial_and_bool() {
        let mut body = Writer::default();
        body.u32(1);
        let msg = message(
            METHOD_RETURN,
            2,
            &[(FIELD_REPLY_SERIAL, 'u', "7")],
            "b",
            &body.buf,
        );
        let m = parse(&msg);
        assert_eq!(m.reply_serial, Some(7));
        assert_eq!(m.body, [Value::Bool(true)]);
    }

    #[test]
    fn error_reply_carries_name() {
        let mut body = Writer::default();
        body.string("not running");
        let msg = message(
            ERROR,
            3,
            &[
                (FIELD_REPLY_SERIAL, 'u', "1"),
                (
                    FIELD_ERROR_NAME,
                    's',
                    "org.freedesktop.DBus.Error.ServiceUnknown",
                ),
            ],
            "s",
            &body.buf,
        );
        let m = parse(&msg);
        assert_eq!(m.kind, ERROR);
        assert_eq!(
            m.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.ServiceUnknown")
        );
    }

    /// `a(iso)`, as networkd's ListLinks returns it.
    #[test]
    fn array_of_structs() {
        let mut b = Writer::default();
        let len_at = b.buf.len();
        b.u32(0);
        b.align(8);
        let start = b.buf.len();
        for (i, name) in [(2u32, "enp7s0"), (4, "wlan0")] {
            b.align(8);
            b.u32(i);
            b.string(name);
            b.string(&format!("/org/freedesktop/network1/link/_3{i}"));
        }
        let len = (b.buf.len() - start) as u32;
        b.patch_u32(len_at, len);
        let msg = message(
            METHOD_RETURN,
            1,
            &[(FIELD_REPLY_SERIAL, 'u', "1")],
            "a(iso)",
            &b.buf,
        );
        let m = parse(&msg);
        let links = m.body[0].items();
        assert_eq!(links.len(), 2);
        assert_eq!(links[1].items()[0], Value::I32(4));
        assert_eq!(links[1].items()[1].str(), Some("wlan0"));
    }

    /// `a{sv}` with a nested variant, and the `get` helper.
    #[test]
    fn dict_of_variants() {
        let mut b = Writer::default();
        let len_at = b.buf.len();
        b.u32(0);
        b.align(8);
        let start = b.buf.len();
        b.align(8);
        b.string("Name");
        b.signature("s");
        b.string("wlan0");
        b.align(8);
        b.string("Powered");
        b.signature("b");
        b.u32(1);
        let len = (b.buf.len() - start) as u32;
        b.patch_u32(len_at, len);
        let msg = message(
            METHOD_RETURN,
            1,
            &[(FIELD_REPLY_SERIAL, 'u', "1")],
            "a{sv}",
            &b.buf,
        );
        let dict = &parse(&msg).body[0];
        assert_eq!(dict.get("Name").and_then(Value::str), Some("wlan0"));
        assert_eq!(dict.get("Powered").and_then(Value::bool), Some(true));
        assert_eq!(dict.get("Missing"), None);
    }

    #[test]
    fn empty_array_still_aligns() {
        let mut b = Writer::default();
        b.u32(0); // a(iso) with no elements: length, then pad to 8
        b.align(8);
        b.u32(5);
        let msg = message(
            METHOD_RETURN,
            1,
            &[(FIELD_REPLY_SERIAL, 'u', "1")],
            "a(iso)u",
            &b.buf,
        );
        let m = parse(&msg);
        assert_eq!(m.body, [Value::Array(vec![]), Value::U32(5)]);
    }

    #[test]
    fn truncated_message_is_an_error() {
        let mut body = Writer::default();
        body.string("x");
        let msg = method_call(1, "a.b", "/a", "a.b", "C", "s", &body.buf);
        assert!(read_message(&mut &msg[..msg.len() - 3]).is_err());
    }

    #[test]
    fn signature_lengths() {
        assert_eq!(single_type_len(b"a{sa{sv}}u").unwrap(), 9);
        assert_eq!(single_type_len(b"(iso)").unwrap(), 5);
        assert!(single_type_len(b"(is").is_err());
    }

    #[test]
    fn bus_address_parsing() {
        assert_eq!(
            unix_path("unix:path=/run/dbus/system_bus_socket").as_deref(),
            Some("/run/dbus/system_bus_socket")
        );
        assert_eq!(
            unix_path("tcp:host=x;unix:guid=1,path=/tmp/b").as_deref(),
            Some("/tmp/b")
        );
        assert_eq!(unix_path("unix:abstract=/tmp/x"), None);
    }
}
