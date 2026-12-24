// SPDX-License-Identifier: MPL-2.0
use std::borrow::Cow;
use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use encoding_rs::{Encoding, WINDOWS_1252};
use memchr::memmem;

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn hex_value(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

fn hex_pair(b: &[u8]) -> Option<u8> {
    Some(hex_value(*b.first()?)? * 16 + hex_value(*b.get(1)?)?)
}

pub fn decode_quoted_printable(input: &[u8]) -> Vec<u8> {
    decode_qp(input, false)
}

fn decode_qp(input: &[u8], header: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while let Some(&c) = input.get(i) {
        i += 1;
        if header && c == b'_' {
            out.push(b' ');
        } else if c == b'=' {
            // Soft line break: "=" then optional whitespace then a newline.
            let blank = input[i..].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
            match &input[i + blank..] {
                [] => i = input.len(),
                [b'\r', b'\n', ..] => i += blank + 2,
                [b'\r' | b'\n', ..] => i += blank + 1,
                _ => match hex_pair(&input[i..]) {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'='), // malformed: keep literally
                },
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Encodes for a body part: CRLF line endings, soft breaks at 76 columns.
pub fn encode_quoted_printable(input: &[u8]) -> String {
    fn emit(out: &mut String, col: &mut usize, c: u8, encoded: bool) {
        let len = if encoded { 3 } else { 1 };
        if *col + len > 75 {
            out.push_str("=\r\n");
            *col = 0;
        }
        if encoded {
            out.push('=');
            out.push(HEX[usize::from(c >> 4)] as char);
            out.push(HEX[usize::from(c & 15)] as char);
        } else {
            out.push(c as char);
        }
        *col += len;
    }
    let mut out = String::with_capacity(input.len() + input.len() / 8);
    let mut col = 0;
    for (i, &c) in input.iter().enumerate() {
        let next = input.get(i + 1);
        match c {
            b'\r' if next == Some(&b'\n') => {} // handled with the '\n'
            b'\n' => {
                out.push_str("\r\n");
                col = 0;
            }
            // Whitespace at the end of a line must be encoded.
            b' ' | b'\t' => {
                let last = matches!(input[i + 1..], [] | [b'\n', ..] | [b'\r', b'\n', ..]);
                emit(&mut out, &mut col, c, last);
            }
            // A leading "." or "From " is encoded to survive naive transports.
            b'.' if col == 0 => emit(&mut out, &mut col, c, true),
            b'F' if col == 0 && input[i..].starts_with(b"From ") => emit(&mut out, &mut col, c, true),
            33..=126 if c != b'=' => emit(&mut out, &mut col, c, false),
            _ => emit(&mut out, &mut col, c, true),
        }
    }
    out
}

pub fn encode_base64(input: &[u8]) -> String {
    BASE64.encode(input)
}

/// Base64 wrapped at 76 columns with CRLF.
pub fn encode_base64_lines(input: &[u8]) -> String {
    let b64 = BASE64.encode(input);
    let mut out = String::with_capacity(b64.len() + b64.len() / 38 + 2);
    let mut rest = b64.as_str();
    while !rest.is_empty() {
        let (line, tail) = rest.split_at(rest.len().min(76));
        out.push_str(line);
        out.push_str("\r\n");
        rest = tail;
    }
    out
}

/// Skips whatever is not base64, as mail needs: line breaks, stray bytes,
/// and padding in the middle where someone joined two encoded pieces.
pub fn decode_base64(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in input {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                bits = 0;
                continue;
            }
            _ => continue,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

pub fn decode_transfer<'a>(body: &'a [u8], encoding: &[u8]) -> Cow<'a, [u8]> {
    match encoding.trim_ascii().to_ascii_lowercase().as_slice() {
        b"base64" => decode_base64(body).into(),
        b"quoted-printable" => decode_quoted_printable(body).into(),
        _ => body.into(),
    }
}

/// Names senders use that the WHATWG registry, which `encoding_rs` follows,
/// does not list.
fn encoding_for(label: &str) -> Option<&'static Encoding> {
    let label = match label {
        "cp932" | "ms932" | "x-ms-cp932" => "shift_jis",
        "cp936" | "ms936" => "gbk",
        "cp949" | "ms949" | "uhc" => "euc-kr",
        "cp950" | "ms950" => "big5",
        "cp50220" | "cp50221" | "iso-2022-jp-1" | "iso-2022-jp-ms" => "iso-2022-jp",
        l => l,
    };
    // "replacement" stands for encodings too dangerous for a browser; it
    // would turn the whole text into one U+FFFD.
    Encoding::for_label(label.as_bytes()).filter(|e| *e != encoding_rs::REPLACEMENT)
}

/// Decodes bytes in a named charset. Unknown or missing charsets fall back to
/// UTF-8 if the bytes are valid UTF-8, and Windows-1252 otherwise, which is
/// what mislabelled mail in the wild nearly always is.
pub fn decode_charset(bytes: &[u8], charset: &str) -> String {
    let label = charset.trim().trim_matches('"').to_ascii_lowercase();
    let declared = match label.as_str() {
        // Senders that say these may mean anything.
        "" | "us-ascii" | "ascii" | "utf8" | "utf-8" | "unknown-8bit" | "x-unknown" => None,
        l => encoding_for(l),
    };
    if let Some(enc) = declared
        && let Some(s) = enc.decode_without_bom_handling_and_without_replacement(bytes)
    {
        return s.into_owned();
    }
    // Mislabelled: often UTF-8 in truth. Otherwise the declared charset with
    // replacement characters beats guessing a Western one.
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => declared.unwrap_or(WINDOWS_1252).decode_without_bom_handling(bytes).0.into_owned(),
    }
}

struct EncodedWord<'a> {
    charset: String,
    bytes: Vec<u8>,
    rest: &'a [u8],
}

/// Reads "=?charset?enc?text?=" at the start of `s`.
fn encoded_word(s: &[u8]) -> Option<EncodedWord<'_>> {
    let s = s.strip_prefix(b"=?")?;
    let q = memchr::memchr(b'?', s)?;
    let (charset, s) = (&s[..q], &s[q + 1..]);
    let (&enc, s) = s.split_first()?;
    let s = s.strip_prefix(b"?")?;
    let end = memmem::find(s, b"?=")?;
    let bytes = match enc.to_ascii_lowercase() {
        b'b' => decode_base64(&s[..end]),
        _ => decode_qp(&s[..end], true),
    };
    // "*" starts an RFC 2231 language suffix.
    let charset = charset.split(|c| *c == b'*').next().unwrap_or_default();
    Some(EncodedWord { charset: String::from_utf8_lossy(charset).to_ascii_lowercase(), bytes, rest: &s[end + 2..] })
}

/// RFC 2047: "=?utf-8?q?...?=" words, with whitespace between adjacent
/// encoded words removed. Adjacent words in one charset are joined before
/// decoding, since many senders split a character across two. Raw 8-bit
/// header bytes are read as UTF-8.
pub fn decode_header(raw: &[u8]) -> String {
    let mut out = String::new();
    let mut words: Option<(String, Vec<u8>)> = None;
    let mut plain = 0; // where the text not yet emitted starts
    let mut i = 0;
    let flush = |out: &mut String, words: &mut Option<(String, Vec<u8>)>| {
        if let Some((charset, bytes)) = words.take() {
            out.push_str(&decode_charset(&bytes, &charset));
        }
    };
    while let Some(at) = memmem::find(&raw[i..], b"=?").map(|p| p + i) {
        let Some(word) = encoded_word(&raw[at..]) else {
            i = at + 2;
            continue;
        };
        let between = &raw[plain..at];
        let adjacent = words.is_some() && between.trim_ascii().is_empty();
        if !adjacent {
            flush(&mut out, &mut words);
            out.push_str(&decode_charset(between, ""));
        }
        match &mut words {
            Some((charset, bytes)) if *charset == word.charset => bytes.extend_from_slice(&word.bytes),
            _ => {
                flush(&mut out, &mut words);
                words = Some((word.charset, word.bytes));
            }
        }
        i = raw.len() - word.rest.len();
        plain = i;
    }
    flush(&mut out, &mut words);
    out.push_str(&decode_charset(&raw[plain..], ""));
    out
}

/// The value unchanged when it is printable ASCII, otherwise UTF-8 base64
/// encoded words of a length that fold cleanly.
pub fn encode_header(value: &str) -> String {
    if value.bytes().all(|c| matches!(c, b'\t' | 0x20..=0x7e)) && !value.contains("=?") {
        return value.to_owned();
    }
    // Chunks of whole characters, so no word splits a UTF-8 sequence, and
    // short enough that the first fits on the line after "Subject: ".
    let mut words = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let (chunk, tail) = rest.split_at(rest.floor_char_boundary(39));
        words.push(format!("=?UTF-8?B?{}?=", BASE64.encode(chunk)));
        rest = tail;
    }
    words.join(" ")
}

/// Folds a full "Name: value" header to lines of at most 78 columns where
/// whitespace allows, with a trailing CRLF. Line breaks in the value become
/// spaces: no value, wherever it came from, can add a header of its own.
pub fn fold_header(name: &str, value: &str) -> String {
    let mut out = format!("{name}: ");
    let mut col = out.len();
    for (i, word) in value.split([' ', '\r', '\n']).enumerate() {
        if i > 0 {
            if col + 1 + word.len() > 78 && !word.is_empty() {
                out.push_str("\r\n ");
                col = 1;
            } else {
                out.push(' ');
                col += 1;
            }
        }
        out.push_str(word);
        col += word.len();
    }
    out.push_str("\r\n");
    out
}

/// A structured header such as Content-Type: its leading token (lower case)
/// and parameters (names lower case).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HeaderParams {
    pub value: String,
    pub params: BTreeMap<String, String>,
}

impl HeaderParams {
    pub fn param(&self, name: &str) -> &str {
        self.params.get(name).map_or("", String::as_str)
    }
}

/// Splits on ';' outside quotes.
fn split_params(raw: &[u8]) -> Vec<&[u8]> {
    let (mut out, mut start, mut quoted, mut i) = (Vec::new(), 0, false, 0);
    while i < raw.len() {
        match raw[i] {
            b'\\' if quoted => i += 1,
            b'"' => quoted = !quoted,
            b';' if !quoted => {
                out.push(&raw[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&raw[start..]);
    out
}

fn unquote(value: &[u8]) -> Vec<u8> {
    let Some(quoted) = value.strip_prefix(b"\"") else {
        return value.to_vec();
    };
    let mut out = Vec::with_capacity(quoted.len());
    let mut it = quoted.iter();
    while let Some(&c) = it.next() {
        match c {
            b'\\' => out.extend(it.next()),
            b'"' => break,
            _ => out.push(c),
        }
    }
    out
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while let Some(&c) = input.get(i) {
        match hex_pair(&input[i + 1..]) {
            Some(b) if c == b'%' => {
                out.push(b);
                i += 3;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Parses a structured header, decoding RFC 2231 continuations and
/// charset-tagged values.
pub fn parse_params(raw: &[u8]) -> HeaderParams {
    let mut pieces = split_params(raw).into_iter();
    let value = String::from_utf8_lossy(pieces.next().unwrap_or_default()).trim().to_ascii_lowercase();
    let mut params = BTreeMap::new();
    let mut continued: BTreeMap<String, BTreeMap<u32, (Vec<u8>, bool)>> = BTreeMap::new();
    for piece in pieces {
        let Some(eq) = memchr::memchr(b'=', piece) else { continue };
        let name = String::from_utf8_lossy(&piece[..eq]).trim().to_ascii_lowercase();
        let value = unquote(piece[eq + 1..].trim_ascii());
        let (name, extended) = name.strip_suffix('*').map_or((name.as_str(), false), |n| (n, true));
        match name.split_once('*') {
            None if !extended => {
                // Tolerates RFC 2047 in parameters, which many senders use.
                params.insert(name.to_owned(), decode_header(&value));
            }
            None => {
                continued.entry(name.to_owned()).or_default().insert(0, (value, true));
            }
            Some((name, index)) => {
                if let Ok(index) = index.parse() {
                    continued.entry(name.to_owned()).or_default().insert(index, (value, extended));
                }
            }
        }
    }
    for (name, pieces) in continued {
        let mut charset = String::new();
        let mut bytes = Vec::new();
        for (i, (piece, extended)) in pieces.into_values().enumerate() {
            if !extended {
                bytes.extend(piece);
                continue;
            }
            let mut text = piece.as_slice();
            if i == 0 {
                // charset'language'percent-encoded
                let mut fields = piece.splitn(3, |c| *c == b'\'');
                if let (Some(cs), Some(_), Some(t)) = (fields.next(), fields.next(), fields.next()) {
                    charset = String::from_utf8_lossy(cs).into_owned();
                    text = t;
                }
            }
            bytes.extend(percent_decode(text));
        }
        params.insert(name, decode_charset(&bytes, &charset));
    }
    HeaderParams { value, params }
}

/// "name=value", quoted when needed; non-ASCII values use RFC 2231. Control
/// characters become "_": a file name may come from someone else's message.
pub fn format_param(name: &str, value: &str) -> String {
    let value = value.replace(|c: char| c.is_control(), "_");
    if !value.is_ascii() {
        let mut out = format!("{name}*=UTF-8''");
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        return out;
    }
    if !value.is_empty() && !value.contains(|c| "()<>@,;:\\\"/[]?= ".contains(c)) {
        return format!("{name}={value}");
    }
    format!("{name}=\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_words() {
        for (raw, text) in [
            ("=?utf-8?q?Gr=C3=BC=C3=9Fe?= aus =?ISO-8859-1?Q?M=FCnchen?=", "Grüße aus München"),
            // whitespace between adjacent encoded words disappears
            ("=?UTF-8?B?SGVs?= =?UTF-8?B?bG8=?=", "Hello"),
            ("plain subject", "plain subject"),
            ("=?utf-8?q?a_b?=", "a b"),
            ("Café", "Café"),
            // one character split across two words
            ("=?UTF-8?B?w7w=?= =?utf-8?q?=C3?=\t=?UTF-8?Q?=BC?= end", "üü end"),
            // adjacent words in two charsets
            ("=?utf-8?q?=C3=BC?= =?iso-8859-1?q?=FC?=", "üü"),
            ("=?utf-8?q?lang?= a =?utf-8*en?q?b?=", "lang a b"),
            // not encoded words after all
            ("a =? b", "a =? b"),
            ("=?utf-8?q?open", "=?utf-8?q?open"),
            ("", ""),
        ] {
            assert_eq!(decode_header(raw.as_bytes()), text, "{raw}");
        }
        // A stateful encoding in an encoded word.
        assert_eq!(decode_header(b"=?ISO-2022-JP?B?GyRCRnxLXDhsJE43b0w+GyhC?="), "日本語の件名");
    }

    #[test]
    fn charsets() {
        let table: &[(&str, &[u8], &str)] = &[
            (
                "iso-2022-jp",
                b"\x1b\x24\x42\x46\x7c\x4b\x5c\x38\x6c\x24\x4e\x25\x61\x21\x3c\x25\x6b\x1b\x28\x42",
                "日本語のメール",
            ),
            ("shift_jis", b"\x93\xfa\x96\x7b\x8c\xea\x82\xcc\x83\x81\x81\x5b\x83\x8b", "日本語のメール"),
            ("cp932", b"\x93\xfa\x96\x7b\x8c\xea", "日本語"),
            ("euc-jp", b"\xc6\xfc\xcb\xdc\xb8\xec", "日本語"),
            ("gb2312", b"\xbc\xf2\xcc\xe5\xd6\xd0\xce\xc4\xd3\xca\xbc\xfe", "简体中文邮件"),
            ("gbk", b"\xbc\xf2\xcc\xe5\xd6\xd0\xce\xc4\xd3\xca\xbc\xfe", "简体中文邮件"),
            ("gb18030", b"\xbc\xf2\xcc\xe5\xd6\xd0\xce\xc4\xd3\xca\xbc\xfe", "简体中文邮件"),
            ("big5", b"\xc1\x63\xc5\xe9\xa4\xa4\xa4\xe5", "繁體中文"),
            ("euc-kr", b"\xc7\xd1\xb1\xb9\xbe\xee", "한국어"),
            ("koi8-r", b"\xf2\xd5\xd3\xd3\xcb\xcf\xc5\x20\xd0\xc9\xd3\xd8\xcd\xcf", "Русское письмо"),
            ("windows-1251", b"\xd0\xf3\xf1\xf1\xea\xee\xe5\x20\xef\xe8\xf1\xfc\xec\xee", "Русское письмо"),
            (
                "iso-8859-2",
                b"\x5a\x61\xbf\xf3\xb3\xe6\x20\x67\xea\xb6\x6c\xb1\x20\x6a\x61\xbc\xf1",
                "Zażółć gęślą jaźń",
            ),
            (
                "windows-1250",
                b"\x5a\x61\xbf\xf3\xb3\xe6\x20\x67\xea\x9c\x6c\xb9\x20\x6a\x61\x9f\xf1",
                "Zażółć gęślą jaźń",
            ),
            ("iso-8859-8", b"\xf9\xec\xe5\xed", "שלום"),
            ("windows-1255", b"\xf9\xec\xe5\xed", "שלום"),
            ("windows-1256", b"\xe3\xd1\xcd\xc8\xc7", "مرحبا"),
            ("iso-8859-6", b"\xe5\xd1\xcd\xc8\xc7", "مرحبا"),
            ("iso-8859-15", b"\x50\x72\x69\x78\x20\x3a\x20\x35\x20\xa4", "Prix : 5 €"),
            // Senders that say latin1 mean cp1252.
            ("iso-8859-1", b"\x93quoted\x94", "“quoted”"),
        ];
        for (charset, bytes, text) in table {
            assert_eq!(decode_charset(bytes, charset), *text, "{charset}");
            assert_eq!(decode_charset(bytes, &format!("\"{}\"", charset.to_uppercase())), *text, "{charset}");
        }
    }

    #[test]
    fn mislabelled_charsets() {
        for charset in ["shift_jis", "x-no-such-charset", "iso-2022-kr", "us-ascii", ""] {
            assert_eq!(decode_charset("日本語".as_bytes(), charset), "日本語", "{charset}");
        }
        assert_eq!(decode_charset(b"caf\xe9", "utf-8"), "café");
        // Neither: the declared charset, with what does not decode replaced.
        assert_eq!(decode_charset(b"\x93\xfa\xff", "shift_jis"), "日\u{fffd}");
    }

    #[test]
    fn header_round_trip() {
        let s = "Ünïcödé — a fairly long subject line with emoji 🎉 in it";
        let enc = encode_header(s);
        assert!(enc.is_ascii());
        assert_eq!(decode_header(enc.as_bytes()), s);
        assert_eq!(encode_header("ascii"), "ascii");
        assert_eq!(decode_header(encode_header("=?utf-8?q?literal?=").as_bytes()), "=?utf-8?q?literal?=");
        let folded = fold_header("Subject", &encode_header(&s.repeat(4)));
        assert!(folded.lines().all(|l| l.len() <= 78), "{folded}");
    }

    #[test]
    fn a_value_cannot_add_a_header() {
        let folded = fold_header("In-Reply-To", "<a@b>\r\nBcc: x@y\nX: z");
        assert_eq!(folded, "In-Reply-To: <a@b>  Bcc: x@y X: z\r\n");
        assert!(!format_param("name", "a\r\nX: y").contains(['\r', '\n']));
    }

    #[test]
    fn quoted_printable() {
        assert_eq!(decode_quoted_printable(b"caf=C3=A9 =\r\nsoft"), b"caf\xc3\xa9 soft");
        assert_eq!(decode_quoted_printable(b"a=  \nb=zz=4"), b"ab=zz=4");
        assert_eq!(decode_quoted_printable(b"end="), b"end");
        let text = "Línea con acentos y una línea muy muy muy muy muy muy muy muy muy muy muy larga que debe \
                    partirse.\nTrailing space \n.dot\nFrom me\ntab\t";
        let enc = encode_quoted_printable(text.as_bytes());
        for line in enc.split("\r\n") {
            assert!(line.len() <= 76 && !line.ends_with([' ', '\t']), "{line:?}");
            assert!(!line.starts_with('.') && !line.starts_with("From "), "{line:?}");
        }
        assert_eq!(decode_quoted_printable(enc.as_bytes()), text.replace('\n', "\r\n").as_bytes());
    }

    #[test]
    fn base64() {
        let data: Vec<u8> = (0..=255).collect();
        let lines = encode_base64_lines(&data);
        assert!(lines.ends_with("\r\n") && lines.split("\r\n").all(|l| l.len() <= 76));
        assert_eq!(decode_base64(lines.as_bytes()), data);
        assert_eq!(decode_base64(b"SGVs!bG8=\r\nIQ=="), b"Hello!");
        assert_eq!(decode_base64(b"SGVsbG8"), b"Hello");
    }

    #[test]
    fn params() {
        let p = parse_params(b"attachment; filename*0*=UTF-8''%E2%82%AC%20rates; filename*1*=%20.pdf; size=12");
        assert_eq!(p.value, "attachment");
        assert_eq!(p.param("filename"), "€ rates .pdf");
        assert_eq!(p.param("size"), "12");
        let q = parse_params(b"Text/Plain; charset=\"iso-8859-1\"; format=flowed; name=\"a;\\\"b\"; junk");
        assert_eq!(q.value, "text/plain");
        assert_eq!(q.param("charset"), "iso-8859-1");
        assert_eq!(q.param("name"), "a;\"b");
        for name in ["naïve.txt", "plain.txt", "two words.txt", "q\"uo\\te", "", "日本 'x' 100%.pdf"] {
            let header = format!("attachment; {}", format_param("filename", name));
            assert_eq!(parse_params(header.as_bytes()).param("filename"), name, "{header}");
        }
    }
}
