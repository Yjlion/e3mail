// SPDX-License-Identifier: MPL-2.0
//! Autocrypt Level 1 headers. An incoming header is unauthenticated: anyone
//! who can write the From line can write it. It earns a key, never
//! verification.

use base64::Engine;

use crate::mime::encoding::decode_base64;
use crate::mime::headers::normalize_addr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub addr: String,
    /// prefer-encrypt=mutual
    pub prefer_encrypt: bool,
    /// A binary OpenPGP key.
    pub keydata: Vec<u8>,
}

/// Parses one header value. None when it must be ignored: no addr or keydata,
/// or an unknown attribute without a leading underscore.
pub fn parse(value: &[u8]) -> Option<Header> {
    let (mut addr, mut prefer_encrypt, mut keydata) = (String::new(), false, Vec::new());
    for attr in value.split(|&c| c == b';').map(<[u8]>::trim_ascii).filter(|a| !a.is_empty()) {
        let eq = memchr::memchr(b'=', attr)?;
        let (name, value) = (attr[..eq].trim_ascii().to_ascii_lowercase(), attr[eq + 1..].trim_ascii());
        match name.as_slice() {
            b"addr" => addr = normalize_addr(&String::from_utf8_lossy(value)),
            b"prefer-encrypt" => prefer_encrypt = value.eq_ignore_ascii_case(b"mutual"),
            b"keydata" => keydata = decode_base64(value),
            [b'_', ..] => {}
            _ => return None, // an unknown critical attribute
        }
    }
    (!addr.is_empty() && !keydata.is_empty()).then_some(Header { addr, prefer_encrypt, keydata })
}

/// Picks the header for `from` out of all Autocrypt headers on a message;
/// more than one valid header for the address means none.
pub fn select<'a>(values: impl IntoIterator<Item = &'a [u8]>, from: &str) -> Option<Header> {
    let from = normalize_addr(from);
    let mut matching = values.into_iter().filter_map(parse).filter(|h| h.addr == from);
    let found = matching.next()?;
    matching.next().is_none().then_some(found)
}

/// For the Autocrypt (or Autocrypt-Gossip) header, base64 keydata broken by
/// spaces so the header folds within line limits.
pub fn format(addr: &str, keydata: &[u8], prefer_encrypt: bool) -> String {
    let mut out = format!("addr={addr};");
    if prefer_encrypt {
        out.push_str(" prefer-encrypt=mutual;");
    }
    out.push_str(" keydata=");
    // 51 bytes make 68 characters, without padding inside; with " keydata="
    // that is 77 columns.
    let lines: Vec<String> = keydata.chunks(51).map(|c| base64::engine::general_purpose::STANDARD.encode(c)).collect();
    out + &lines.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_unknowns_and_duplicates_are_rejected() {
        assert!(parse(b"addr=a@x; keydata=AAAA; unknown=1").is_none());
        assert!(parse(b"addr=a@x; _ignored=1; keydata=AAAA").is_some());
        assert!(parse(b"addr=a@x").is_none());
        assert!(parse(b"addr=a@x; keydata").is_none());
        let (a, b): (&[u8], &[u8]) = (b"addr=a@x; keydata=AAAA", b"addr=a@x; keydata=BBBB");
        assert!(select([a], " A@X ").is_some());
        assert!(select([a, b], "a@x").is_none());
        assert!(select([a, b"nonsense"], "a@x").is_some());
        assert!(select([b"addr=b@x; keydata=AAAA".as_slice()], "a@x").is_none());
    }

    #[test]
    fn round_trip_through_a_folded_header() {
        for size in [1, 51, 52, 400] {
            let key: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let folded = crate::mime::encoding::fold_header("Autocrypt", &format("a@x.test", &key, true));
            assert!(folded.lines().all(|l| l.len() <= 78), "{folded}");
            let value = folded.strip_prefix("Autocrypt: ").unwrap();
            let expected = Header { addr: "a@x.test".into(), prefer_encrypt: true, keydata: key };
            assert_eq!(parse(value.as_bytes()), Some(expected));
        }
        assert!(!parse(format("a@x", b"k", false).as_bytes()).unwrap().prefer_encrypt);
    }
}
