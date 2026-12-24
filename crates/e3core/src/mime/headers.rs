// SPDX-License-Identifier: MPL-2.0
use std::collections::HashSet;
use std::fmt;

use jiff::Timestamp;
use jiff::civil;
use jiff::tz::Offset;

use super::encoding::{decode_header, encode_header};
use super::simplified;

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub struct Address {
    pub name: String,
    pub addr: String,
}

impl Address {
    pub fn new(name: impl Into<String>, addr: impl Into<String>) -> Self {
        Self { name: name.into(), addr: addr.into() }
    }

    /// As a header writes it.
    pub fn format(&self) -> String {
        let addr: String = self.addr.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>')).collect();
        if self.name.is_empty() {
            return addr;
        }
        let encoded = encode_header(&self.name);
        let name = if encoded == self.name && self.name.contains(|c| "()<>[]:;@\\,.\"".contains(c)) {
            format!("\"{}\"", self.name.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            encoded
        };
        format!("{name} <{addr}>")
    }
}

/// "Name <addr>" for display, or just the address.
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.name.is_empty() || self.name == self.addr {
            f.write_str(&self.addr)
        } else {
            write!(f, "{} <{}>", self.name, self.addr)
        }
    }
}

/// Lower-cases the whole address. Local parts are case-sensitive in theory
/// and never in practice; treating them so is what makes one person one
/// contact.
pub fn normalize_addr(addr: &str) -> String {
    addr.trim().to_lowercase()
}

/// Separates what is outside (comments), honouring nesting and quoting, from
/// what is inside them.
fn split_comments(input: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut out, mut comment) = (Vec::with_capacity(input.len()), Vec::new());
    let (mut depth, mut quoted) = (0u32, false);
    let mut it = input.iter().copied();
    while let Some(c) = it.next() {
        match c {
            b'\\' => {
                if let Some(next) = it.next() {
                    if depth == 0 {
                        out.extend([c, next]);
                    } else {
                        comment.push(next);
                    }
                }
                continue;
            }
            b'"' if depth == 0 => quoted = !quoted,
            b'(' if !quoted => {
                depth += 1;
                continue;
            }
            b')' if !quoted && depth > 0 => {
                depth -= 1;
                continue;
            }
            _ => {}
        }
        if depth == 0 { &mut out } else { &mut comment }.push(c);
    }
    (out, comment)
}

fn unquote_name(name: &[u8]) -> String {
    let mut out = Vec::with_capacity(name.len());
    let mut it = name.trim_ascii().iter().copied();
    while let Some(c) = it.next() {
        match c {
            b'\\' => out.extend(it.next()),
            b'"' => {}
            _ => out.push(c),
        }
    }
    simplified(&decode_header(&out))
}

fn parse_mailbox(raw: &[u8]) -> Address {
    let lt = memchr::memrchr(b'<', raw);
    let gt = memchr::memrchr(b'>', raw);
    let (name, addr) = match (lt, gt) {
        (Some(lt), Some(gt)) if gt > lt => {
            let mut name = unquote_name(&split_comments(&raw[..lt]).0);
            if name.is_empty() {
                name = simplified(&decode_header(&split_comments(&raw[gt + 1..]).1));
            }
            (name, split_comments(&raw[lt + 1..gt]).0)
        }
        _ => {
            let (addr, comment) = split_comments(raw);
            (simplified(&decode_header(&comment)), addr)
        }
    };
    let mut addr = String::from_utf8_lossy(&addr).trim().to_owned();
    if addr.starts_with('"') || addr.contains(char::is_whitespace) {
        addr.retain(|c| !c.is_whitespace() && c != '"');
    }
    Address { name, addr }
}

/// RFC 5322 address-list, tolerant of what real mail contains: quoted and
/// encoded display names, comments, groups, bare addresses.
pub fn parse_address_list(raw: &[u8]) -> Vec<Address> {
    let mut out = Vec::new();
    let mut flush = |piece: &[u8]| {
        let a = parse_mailbox(piece.trim_ascii());
        if a.addr.contains('@') {
            out.push(a);
        }
    };
    let (mut quoted, mut angle, mut paren) = (false, 0u32, 0u32);
    let (mut start, mut i) = (0, 0);
    while i < raw.len() {
        match raw[i] {
            b'\\' => i += 1,
            b'"' if paren == 0 => quoted = !quoted,
            _ if quoted => {}
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            _ if paren > 0 => {}
            b'<' => angle += 1,
            b'>' => angle = angle.saturating_sub(1),
            _ if angle > 0 => {}
            b',' | b';' => {
                flush(&raw[start..i]);
                start = i + 1;
            }
            b':' => start = i + 1, // group name: "Friends: a@b, c@d;"
            _ => {}
        }
        i += 1;
    }
    flush(raw.get(start..).unwrap_or_default());
    out
}

pub fn format_address_list(list: &[Address]) -> String {
    list.iter().map(Address::format).collect::<Vec<_>>().join(", ")
}

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// RFC 5322 date, including obsolete zone names, in ms since the epoch.
pub fn parse_date(raw: &[u8]) -> Option<i64> {
    let text = String::from_utf8_lossy(&split_comments(raw).0).into_owned();
    // Drop a leading day name.
    let text = text.split_once(',').filter(|(day, _)| day.trim().len() < 5).map_or(text.as_str(), |(_, rest)| rest);
    let mut tokens = text.split_whitespace();
    let day: i8 = tokens.next()?.parse().ok()?;
    let month = tokens.next()?.get(..3)?;
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? as i8 + 1;
    let year = tokens.next()?;
    let mut y: i16 = year.parse().ok()?;
    if year.len() <= 2 {
        y += if y < 50 { 2000 } else { 1900 };
    }
    let mut hms = tokens.next()?.split(':');
    let h: i8 = hms.next()?.parse().ok()?;
    let m: i8 = hms.next()?.parse().ok()?;
    let s: i8 = hms.next().map_or(Some(0), |s| s.parse().ok())?;
    let offset = tokens.next().map_or(0, zone_offset);
    // A leap second counts as the second before it.
    let local = civil::Date::new(y, month, day).ok()?.to_datetime(civil::Time::new(h, m, s.min(59), 0).ok()?);
    Some(Offset::from_seconds(offset).ok()?.to_timestamp(local).ok()?.as_millisecond())
}

/// Seconds east of UTC. An unknown zone counts as UTC (RFC 5322, 4.3).
fn zone_offset(zone: &str) -> i32 {
    if let Some(sign) = zone.chars().next().and_then(|c| match c {
        '+' => Some(1),
        '-' => Some(-1),
        _ => None,
    }) {
        let part = |r| zone.get(r).and_then(|s: &str| s.parse::<i32>().ok()).unwrap_or(0);
        return sign * (part(1..3) * 3600 + part(3..5) * 60);
    }
    let hours = match zone.to_ascii_uppercase().as_str() {
        "EDT" => -4,
        "EST" | "CDT" => -5,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" => -8,
        _ => 0,
    };
    hours * 3600
}

pub fn format_date(ms: i64) -> String {
    let t = Offset::UTC.to_datetime(Timestamp::from_millisecond(ms).unwrap_or_default());
    format!(
        "{}, {} {} {} {:02}:{:02}:{:02} +0000",
        DAYS[t.weekday().to_monday_zero_offset() as usize],
        t.day(),
        MONTHS[t.month() as usize - 1],
        t.year(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// `"<a@b> <c@d>"` gives `["a@b", "c@d"]`. Tolerates missing brackets.
pub fn parse_message_ids(raw: &[u8]) -> Vec<String> {
    let text = split_comments(raw).0;
    let text = String::from_utf8_lossy(&text);
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    let mut add = |id: &str| {
        if !id.is_empty() && seen.insert(id.to_owned()) {
            ids.push(id.to_owned());
        }
    };
    let mut rest = &*text;
    let mut bracketed = false;
    while let Some((id, tail)) = rest.split_once('<').and_then(|(_, r)| r.split_once('>')) {
        bracketed = true;
        add(id.trim());
        rest = tail;
    }
    if !bracketed {
        text.split_whitespace().filter(|t| t.contains('@')).for_each(add);
    }
    ids
}

pub fn generate_message_id(from_addr: &str) -> String {
    let domain = from_addr.split_once('@').map_or("", |(_, d)| d);
    format!("{}@{}", uuid::Uuid::new_v4(), if domain.is_empty() { "localhost" } else { domain })
}

/// Headers in the order they appeared, with folding undone.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HeaderList {
    fields: Vec<(String, Vec<u8>)>,
}

impl HeaderList {
    pub fn parse(block: &[u8]) -> Self {
        let mut fields: Vec<(String, Vec<u8>)> = Vec::new();
        for line in block.split(|c| *c == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let (Some(b' ' | b'\t'), Some((_, value))) = (line.first(), fields.last_mut()) {
                // RFC 5322 unfolding: the CRLF goes, the whitespace stays.
                value.extend_from_slice(line);
                continue;
            }
            if let Some(colon) = memchr::memchr(b':', line).filter(|c| *c > 0) {
                let name = String::from_utf8_lossy(&line[..colon]).trim().to_owned();
                fields.push((name, line[colon + 1..].trim_ascii_start().to_vec()));
            }
        }
        for (_, value) in &mut fields {
            *value = value.trim_ascii().to_vec();
        }
        Self { fields }
    }

    /// Every value of `name`, as raw bytes.
    pub fn all<'a, 'n>(&'a self, name: &'n str) -> impl Iterator<Item = &'a [u8]> + use<'a, 'n> {
        self.fields.iter().filter(move |(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_slice())
    }

    /// The first value of `name`, or nothing.
    pub fn raw(&self, name: &str) -> &[u8] {
        self.all(name).next().unwrap_or_default()
    }

    /// The first value of `name`, decoded (RFC 2047), on one line.
    pub fn text(&self, name: &str) -> String {
        simplified(&decode_header(self.raw(name)))
    }

    pub fn has(&self, name: &str) -> bool {
        self.all(name).next().is_some()
    }

    pub fn remove(&mut self, name: &str) {
        self.fields.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    }

    /// Takes every `name` from `other` in place of ours, if it has any.
    /// Returns whether it does.
    pub fn take_from(&mut self, other: &HeaderList, name: &str) -> bool {
        let found = other.has(name);
        if found {
            self.remove(name);
            self.fields.extend(other.all(name).map(|v| (name.to_owned(), v.to_vec())));
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let list = parse_address_list(
            b"\"Doe, Jane\" <Jane@Example.com>, bob@example.org (Bob B), \
              =?utf-8?q?J=C3=B6rg?= <jorg@example.de>, Friends: a@x.io, b@y.io;, undisclosed, <c@z.io> (Cy)",
        );
        let expected = [
            ("Doe, Jane", "Jane@Example.com"),
            ("Bob B", "bob@example.org"),
            ("Jörg", "jorg@example.de"),
            ("", "a@x.io"),
            ("", "b@y.io"),
            ("Cy", "c@z.io"),
        ];
        assert_eq!(list, expected.map(|(n, a)| Address::new(n, a)));
        assert_eq!(parse_address_list(format_address_list(&list).as_bytes()), list);
        assert!(parse_address_list(b"").is_empty());
        assert!(parse_address_list(b"\\").is_empty());
    }

    #[test]
    fn a_name_cannot_add_a_header() {
        let evil = Address::new("a\r\nBcc: x@y", "a@b\r\nBcc: x@y");
        assert!(!evil.format().contains(['\r', '\n']));
    }

    #[test]
    fn dates() {
        let utc = |s: &str| Some(s.parse::<Timestamp>().unwrap().as_millisecond());
        assert_eq!(parse_date(b"Tue, 1 Jul 2003 10:52:37 +0200"), utc("2003-07-01T08:52:37Z"));
        assert_eq!(parse_date(b"1 Jul 03 10:52 EST (comment)"), utc("2003-07-01T15:52:00Z"));
        assert_eq!(parse_date(b"Sat, 31 Dec 2016 23:59:60 GMT"), utc("2016-12-31T23:59:59Z"));
        for bad in [&b"garbage"[..], b"", b"32 Jul 2003 10:52 +0000", b"1 Jul 2003 25:00", b"1 J\xc3\xbcl 2003 10:00"] {
            assert_eq!(parse_date(bad), None);
        }
        assert_eq!(format_date(0), "Thu, 1 Jan 1970 00:00:00 +0000");
        assert_eq!(parse_date(format_date(1_791_000_123_000).as_bytes()), Some(1_791_000_123_000));
    }

    #[test]
    fn message_ids() {
        assert_eq!(parse_message_ids(b"<a@b> (c) <c@d>\r\n <a@b>"), ["a@b", "c@d"]);
        assert_eq!(parse_message_ids(b"bare@id"), ["bare@id"]);
        assert!(parse_message_ids(b"<unclosed").is_empty());
        assert!(generate_message_id("me@example.org").ends_with("@example.org"));
        assert!(generate_message_id("me").ends_with("@localhost"));
    }

    #[test]
    fn header_list() {
        let h = HeaderList::parse(b" stray\r\nSubject: one\r\n  two\nX-A: 1\nx-a: 2\r\nno colon\r\n: no name");
        assert_eq!(h.text("subject"), "one two");
        assert_eq!(h.all("X-A").collect::<Vec<_>>(), [b"1", b"2"]);
        assert_eq!(h.raw("X-A"), b"1");
        assert!(!h.has("Bcc") && h.raw("Bcc").is_empty());
    }
}
