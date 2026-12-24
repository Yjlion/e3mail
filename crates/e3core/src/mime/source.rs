// SPDX-License-Identifier: MPL-2.0
//! Reading and exporting a message's source: its structure, a shortened view
//! for people, and a decrypted copy other mail programs can open.

use std::collections::HashSet;

use super::{Part, parse, split_header_body};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub depth: usize,
    pub mime_type: String,
    /// Content-Transfer-Encoding, lower case; empty when absent.
    pub encoding: String,
    pub filename: String,
    /// Decoded bytes, for leaves; the entity's bytes for multiparts.
    pub size: usize,
}

/// The MIME tree, depth first.
pub fn outline(raw: &[u8]) -> Vec<Node> {
    fn walk(p: &Part<'_>, depth: usize, out: &mut Vec<Node>) {
        out.push(Node {
            depth,
            mime_type: p.mime_type.clone(),
            encoding: String::from_utf8_lossy(p.headers.raw("Content-Transfer-Encoding")).to_ascii_lowercase(),
            filename: p.filename.clone(),
            size: if p.is_multipart() { p.raw.len() } else { p.body.len() },
        });
        for c in &p.children {
            walk(c, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(&parse(raw), 0, &mut out);
    out
}

/// A line of base64, as its indentation and length. Indented too: a folded
/// header such as Autocrypt's keydata.
fn base64_line(line: &str) -> Option<(&str, usize)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let data = line.trim_start_matches([' ', '\t']);
    let body = data.strip_suffix('=').map_or(data, |d| d.strip_suffix('=').unwrap_or(d));
    let is_base64 = body.len() >= 40 && body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/');
    is_base64.then(|| (&line[..line.len() - data.len()], data.len()))
}

/// Collapses each run of more than four lines of base64 (attachments,
/// armour, encrypted data) into one line, so the headers and text around it
/// can be read. `marker` words that line, given how many bytes it stands for.
/// It keeps the indentation, so a folded header stays one header, and is
/// wrapped in a bidi isolate, so a right-to-left translation keeps its
/// brackets in order inside the left-to-right source.
pub fn shorten(source: &str, marker: impl Fn(usize) -> String) -> String {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut out: Vec<std::borrow::Cow<'_, str>> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let indent = base64_line(lines[i]).map(|(indent, _)| indent);
        let run = lines[i..].iter().map_while(|l| base64_line(l).filter(|(ind, _)| Some(*ind) == indent));
        let (count, chars) = run.fold((0, 0), |(n, chars), (_, len)| (n + 1, chars + len));
        if count > 4 {
            // Four characters of base64 carry three bytes.
            let text = marker(chars / 4 * 3);
            out.push(format!("{}\u{2068}{text}\u{2069}", indent.unwrap_or_default()).into());
            i += count;
        } else {
            let end = i + count.max(1);
            out.extend(lines[i..end].iter().map(|l| (*l).into()));
            i = end;
        }
    }
    out.join("\n")
}

/// Header fields as they appear: name in lower case, and the field's lines,
/// folded ones included, each ending in CRLF.
fn raw_fields(block: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for line in block.split(|c| *c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let with_crlf = [line, b"\r\n"].concat();
        match out.last_mut() {
            Some((_, text)) if matches!(line[0], b' ' | b'\t') => text.extend(with_crlf),
            _ => {
                let colon = memchr::memchr(b':', line).unwrap_or(0);
                out.push((line[..colon].trim_ascii().to_ascii_lowercase(), with_crlf));
            }
        }
    }
    out
}

/// A cleartext message from an encrypted one: the outer headers, minus the
/// MIME ones and those the inner part protects (RFC 9788: inner copies win,
/// as when receiving), followed by the decrypted entity whole.
pub fn decrypted_eml(outer: &[u8], inner: &[u8]) -> Vec<u8> {
    const VERSION: &[u8] = b"mime-version";
    let (inner_headers, inner_body) = split_header_body(inner);
    let inner_fields = raw_fields(inner_headers);
    let inner_names: HashSet<&[u8]> = inner_fields.iter().map(|(n, _)| n.as_slice()).collect();

    let mut out = Vec::with_capacity(outer.len().min(4096) + inner.len());
    for (name, text) in raw_fields(split_header_body(outer).0) {
        if !name.starts_with(b"content-") && name != VERSION && !inner_names.contains(name.as_slice()) {
            out.extend(text);
        }
    }
    out.extend(b"MIME-Version: 1.0\r\n");
    for (_, text) in inner_fields.iter().filter(|(n, _)| n != VERSION) {
        out.extend(text);
    }
    out.extend(b"\r\n");
    out.extend(inner_body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlines() {
        let raw = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n\
                    --b\r\nContent-Type: text/plain\r\n\r\nhello\r\n\
                    --b\r\nContent-Type: image/png\r\nContent-Transfer-Encoding: Base64\r\n\
                    Content-Disposition: attachment; filename=\"a.png\"\r\n\r\nAAECAw==\r\n--b--\r\n";
        let o = outline(raw);
        let short: Vec<_> = o.iter().map(|n| (n.depth, n.mime_type.as_str(), n.filename.as_str())).collect();
        assert_eq!(short, [(0, "multipart/mixed", ""), (1, "text/plain", ""), (1, "image/png", "a.png")]);
        assert_eq!((o[2].encoding.as_str(), o[2].size), ("base64", 4));
        assert_eq!(o[0].size, raw.len());
    }

    #[test]
    fn shortens_long_runs_only() {
        let marker = |n| format!("[{n}]");
        let b64 = "A".repeat(76);
        let mut lines = vec!["Subject: x".to_owned(), String::new()];
        lines.extend(vec![format!("{b64}\r"); 10]);
        // A short run, such as a key fingerprint line or two, stays.
        lines.extend(["--b--".to_owned(), b64.clone(), b64.clone()]);
        let out = shorten(&lines.join("\n"), marker);
        assert_eq!(out, format!("Subject: x\n\n\u{2068}[570]\u{2069}\n--b--\n{b64}\n{b64}"));
        // A folded header's run keeps its indentation.
        let folded = format!("Autocrypt: keydata=\n{}Subject: y", format!(" {b64}\n").repeat(6));
        assert_eq!(shorten(&folded, marker), "Autocrypt: keydata=\n \u{2068}[342]\u{2069}\nSubject: y");
        // Text is never touched, nor the empty input.
        assert_eq!(shorten("a\n\nb", marker), "a\n\nb");
        assert_eq!(shorten("", marker), "");
    }

    #[test]
    fn a_decrypted_copy_is_one_message() {
        let outer = b"Return-Path: <a@x.test>\r\nFrom: a@x.test\r\nTo: b@x.test\r\n\
            Subject: ...\r\nMessage-ID: <m@x.test>\r\nAutocrypt: addr=a@x.test;\r\n keydata=AAAA\r\n\
            MIME-Version: 1.0\r\nContent-Type: multipart/encrypted; boundary=e;\r\n\
            \x20protocol=\"application/pgp-encrypted\"\r\n\r\n--e\r\n...\r\n--e--\r\n";
        let inner = b"Content-Type: multipart/mixed; boundary=i; protected-headers=v1\r\n\
            Subject: The real subject\r\n\r\n--i\r\nContent-Type: text/plain\r\n\r\nsecret\r\n--i--\r\n";
        let eml = decrypted_eml(outer, inner);
        let p = parse(&eml);
        assert_eq!(p.mime_type, "multipart/mixed");
        assert_eq!(p.headers.text("Subject"), "The real subject");
        for name in ["Subject", "Content-Type", "MIME-Version"] {
            assert_eq!(p.headers.all(name).count(), 1, "{name}");
        }
        assert_eq!(p.headers.raw("From"), b"a@x.test");
        assert_eq!(p.headers.raw("Message-ID"), b"<m@x.test>");
        assert!(p.headers.text("Autocrypt").contains("keydata=AAAA"), "a folded line stays with its field");
        assert_eq!(p.children[0].text().trim(), "secret");
        assert!(!String::from_utf8_lossy(&eml).contains("pgp-encrypted"));
    }
}
