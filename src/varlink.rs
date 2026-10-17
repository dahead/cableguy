//! A minimal Varlink client: one Unix socket, JSON messages terminated by a
//! NUL byte, and a JSON reader just large enough for the replies.
//! systemd-networkd offers taking links up and down only here, not on D-Bus.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const MAX_MESSAGE: usize = 16 << 20;

pub struct Varlink {
    stream: UnixStream,
}

impl Varlink {
    pub fn connect(path: &str, timeout: Duration) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self { stream })
    }

    /// Calls `method` with `parameters`, an already encoded JSON object, and
    /// returns the reply's parameters. An error reply becomes an `io::Error`
    /// carrying the Varlink error name.
    pub fn call(&mut self, method: &str, parameters: &str) -> io::Result<Json> {
        let msg = format!(
            "{{\"method\":{},\"parameters\":{parameters}}}\0",
            quote(method)
        );
        self.stream.write_all(msg.as_bytes())?;

        let mut reply = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(end) = reply.iter().position(|&b| b == 0) {
                break end;
            }
            let n = self.stream.read(&mut chunk)?;
            if n == 0 {
                return Err(io::Error::other("Varlink peer closed the connection"));
            }
            reply.extend_from_slice(&chunk[..n]);
            if reply.len() > MAX_MESSAGE {
                return Err(io::Error::other("Varlink reply too large"));
            }
        };
        let reply = parse(&String::from_utf8_lossy(&reply[..end]))?;
        if let Some(error) = reply.get("error").and_then(Json::str) {
            return Err(io::Error::other(error.to_owned()));
        }
        Ok(reply.get("parameters").cloned().unwrap_or(Json::Null))
    }
}

/// `s` as a JSON string literal.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
}

fn bad(what: &str) -> io::Error {
    io::Error::other(format!("malformed Varlink JSON: {what}"))
}

pub fn parse(text: &str) -> io::Result<Json> {
    let mut p = Parser {
        s: text.as_bytes(),
        pos: 0,
    };
    let value = p.value(0)?;
    p.skip_ws();
    if p.pos != p.s.len() {
        return Err(bad("trailing data"));
    }
    Ok(value)
}

struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.s.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.pos).copied()
    }

    fn expect(&mut self, c: u8) -> io::Result<()> {
        if self.peek() == Some(c) {
            self.pos += 1;
            Ok(())
        } else {
            Err(bad(&format!("expected {:?}", c as char)))
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> io::Result<Json> {
        if self.s[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(bad("unknown literal"))
        }
    }

    fn value(&mut self, depth: usize) -> io::Result<Json> {
        if depth > 64 {
            return Err(bad("nested too deep"));
        }
        match self.peek().ok_or_else(|| bad("unexpected end"))? {
            b'{' => {
                self.pos += 1;
                let mut fields = Vec::new();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Object(fields));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    self.expect(b':')?;
                    fields.push((key, self.value(depth + 1)?));
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Object(fields));
                        }
                        _ => return Err(bad("object")),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err(bad("array")),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            _ => {
                let start = self.pos;
                while self
                    .s
                    .get(self.pos)
                    .is_some_and(|c| c.is_ascii_digit() || b"+-.eE".contains(c))
                {
                    self.pos += 1;
                }
                std::str::from_utf8(&self.s[start..self.pos])
                    .ok()
                    .and_then(|n| n.parse().ok())
                    .map(Json::Number)
                    .ok_or_else(|| bad("number"))
            }
        }
    }

    fn string(&mut self) -> io::Result<String> {
        if self.s.get(self.pos) != Some(&b'"') {
            return Err(bad("expected string"));
        }
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let c = *self.s.get(self.pos).ok_or_else(|| bad("unterminated string"))?;
            self.pos += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| bad("invalid UTF-8")),
                b'\\' => {
                    let e = *self.s.get(self.pos).ok_or_else(|| bad("escape"))?;
                    self.pos += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode_escape()?,
                        _ => return Err(bad("escape")),
                    };
                    out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                }
                c => out.push(c),
            }
        }
    }

    /// The code point after `\u`, joining a UTF-16 surrogate pair.
    fn unicode_escape(&mut self) -> io::Result<char> {
        let high = self.hex4()?;
        if !(0xd800..0xdc00).contains(&high) {
            return Ok(char::from_u32(high).unwrap_or('\u{fffd}'));
        }
        if !self.s[self.pos..].starts_with(b"\\u") {
            return Ok('\u{fffd}');
        }
        self.pos += 2;
        let low = self.hex4()?;
        let code = 0x10000 + ((high - 0xd800) << 10) + (low.wrapping_sub(0xdc00) & 0x3ff);
        Ok(char::from_u32(code).unwrap_or('\u{fffd}'))
    }

    fn hex4(&mut self) -> io::Result<u32> {
        let digits = self.s.get(self.pos..self.pos + 4).ok_or_else(|| bad("\\u"))?;
        self.pos += 4;
        std::str::from_utf8(digits)
            .ok()
            .and_then(|d| u32::from_str_radix(d, 16).ok())
            .ok_or_else(|| bad("\\u"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_reply() {
        let reply = parse(
            r#"{"error":"io.systemd.Network.Link.InterfaceUnmanaged","parameters":{}}"#,
        )
        .unwrap();
        assert_eq!(
            reply.get("error").and_then(Json::str),
            Some("io.systemd.Network.Link.InterfaceUnmanaged")
        );
        assert_eq!(reply.get("parameters"), Some(&Json::Object(vec![])));
    }

    #[test]
    fn nested_values() {
        let v = parse(r#" { "a" : [1, -2.5e1, true, false, null], "b": {"c": "d"} } "#).unwrap();
        assert_eq!(
            v.get("a"),
            Some(&Json::Array(vec![
                Json::Number(1.0),
                Json::Number(-25.0),
                Json::Bool(true),
                Json::Bool(false),
                Json::Null
            ]))
        );
        assert_eq!(v.get("b").and_then(|b| b.get("c")).and_then(Json::str), Some("d"));
    }

    #[test]
    fn string_escapes() {
        let v = parse(r#""a\"b\\c\ndé😀""#).unwrap();
        assert_eq!(v.str(), Some("a\"b\\c\nd\u{e9}\u{1f600}"));
    }

    #[test]
    fn quote_round_trips() {
        let s = "tab\there \"quoted\" back\\slash \u{1}";
        assert_eq!(parse(&quote(s)).unwrap().str(), Some(s));
    }

    #[test]
    fn malformed_is_an_error() {
        for text in [r#"{"a":}"#, r#"{"a":1"#, r#""open"#, "[1,]", "tru", "{} x"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
