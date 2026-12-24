// SPDX-License-Identifier: MPL-2.0
use std::borrow::Cow;
use std::collections::BTreeMap;

use memchr::memmem;

use super::HeaderList;
use super::encoding::{decode_charset, decode_transfer, parse_params};
use super::headers::parse_message_ids;

const MAX_DEPTH: usize = 32;

/// One MIME entity: headers plus either a decoded body or child parts.
#[derive(Debug, Clone)]
pub struct Part<'a> {
    pub headers: HeaderList,
    /// Lower case; "text/plain" when absent.
    pub mime_type: String,
    pub type_params: BTreeMap<String, String>,
    /// Lower case: "inline", "attachment" or empty.
    pub disposition: String,
    pub filename: String,
    /// Without <>.
    pub content_id: String,
    /// Transfer-decoded bytes, for leaves.
    pub body: Cow<'a, [u8]>,
    /// The entity exactly as received, headers included.
    pub raw: &'a [u8],
    pub children: Vec<Part<'a>>,
}

impl Part<'_> {
    pub fn is_multipart(&self) -> bool {
        self.mime_type.starts_with("multipart/")
    }

    pub fn type_param(&self, name: &str) -> &str {
        self.type_params.get(name).map_or("", String::as_str)
    }

    /// The body decoded in its charset.
    pub fn text(&self) -> String {
        decode_charset(&self.body, self.type_param("charset"))
    }
}

/// Parses a message or entity.
pub fn parse(raw: &[u8]) -> Part<'_> {
    parse_entity(raw, 0, "text/plain")
}

/// Splits raw bytes into header block and body at the first empty line.
pub fn split_header_body(raw: &[u8]) -> (&[u8], &[u8]) {
    // An entity may begin with its body when it has no headers at all.
    if let Some(body) = raw.strip_prefix(b"\r\n").or_else(|| raw.strip_prefix(b"\n")) {
        return (&[], body);
    }
    let crlf = memmem::find(raw, b"\r\n\r\n").map(|i| (i, 4));
    let lf = memmem::find(&raw[..crlf.map_or(raw.len(), |(i, _)| i)], b"\n\n").map(|i| (i, 2));
    match lf.or(crlf) {
        Some((at, len)) => (&raw[..at], &raw[at + len..]),
        None => (raw, &[]),
    }
}

/// RFC 2046: a delimiter is CRLF "--" boundary at the start of a line. The
/// CRLF before it belongs to the delimiter, not to the preceding part.
fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delimiter = format!("--{boundary}");
    let mut parts = Vec::new();
    let mut part_start = None;
    let mut pos = 0;
    while pos < body.len() {
        let next = memchr::memchr(b'\n', &body[pos..]).map_or(body.len(), |i| pos + i + 1);
        let rest = body[pos..next].strip_prefix(delimiter.as_bytes()).map(<[u8]>::trim_ascii);
        if let Some(rest @ (b"" | b"--")) = rest {
            if let Some(start) = part_start {
                let part = &body[start..pos];
                let part = part.strip_suffix(b"\n").unwrap_or(part);
                parts.push(part.strip_suffix(b"\r").unwrap_or(part));
            }
            if rest == b"--" {
                return parts;
            }
            part_start = Some(next);
        }
        pos = next;
    }
    // Missing close delimiter: keep what we have.
    if let Some(start) = part_start.filter(|s| *s < body.len()) {
        parts.push(&body[start..]);
    }
    parts
}

fn parse_entity<'a>(raw: &'a [u8], depth: usize, default_type: &str) -> Part<'a> {
    let (header_block, body) = split_header_body(raw);
    let headers = HeaderList::parse(header_block);

    let ct = parse_params(headers.raw("Content-Type"));
    let cd = parse_params(headers.raw("Content-Disposition"));
    let mut mime_type = if ct.value.contains('/') { ct.value } else { default_type.to_owned() };
    let filename = [cd.params.get("filename"), ct.params.get("name")].into_iter().flatten().find(|s| !s.is_empty());
    let filename = filename.cloned().unwrap_or_default();
    let content_id = parse_message_ids(headers.raw("Content-ID")).into_iter().next().unwrap_or_default();

    let mut children = Vec::new();
    let mut decoded = Cow::Borrowed(&[][..]);
    let boundary = ct.params.get("boundary").filter(|b| !b.is_empty() && depth < MAX_DEPTH);
    if let Some(boundary) = boundary.filter(|_| mime_type.starts_with("multipart/")) {
        let child_default = if mime_type == "multipart/digest" { "message/rfc822" } else { "text/plain" };
        children = split_multipart(body, boundary)
            .into_iter()
            .map(|chunk| parse_entity(chunk, depth + 1, child_default))
            .collect();
    } else {
        if mime_type.starts_with("multipart/") {
            mime_type = "text/plain".to_owned(); // no usable boundary: show it as text
        }
        decoded = decode_transfer(body, headers.raw("Content-Transfer-Encoding"));
    }
    Part {
        headers,
        mime_type,
        type_params: ct.params,
        disposition: cd.value,
        filename,
        content_id,
        body: decoded,
        raw,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTIPART: &[u8] = b"From: Ana <ana@example.com>\r\n\
        Subject: =?utf-8?q?Hi_=F0=9F=91=8B?=\r\n\
        Content-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
        preamble\r\n\
        --outer\r\n\
        Content-Type: multipart/alternative; boundary=inner\r\n\r\n\
        --inner\r\n\
        Content-Type: text/plain; charset=iso-8859-1\r\n\
        Content-Transfer-Encoding: quoted-printable\r\n\r\n\
        Ol=E1\r\n\
        --inner\r\n\
        Content-Type: text/html\r\n\r\n\
        <p>Ol&aacute;</p>\r\n\
        --inner--\r\n\
        --outer\r\n\
        Content-Type: application/pdf; name=\"doc.pdf\"\r\n\
        Content-Disposition: attachment\r\n\
        Content-Transfer-Encoding: base64\r\n\r\n\
        JVBERi0=\r\n\
        --outer--\r\n\
        epilogue\r\n";

    fn check(raw: &[u8]) {
        let p = parse(raw);
        assert_eq!(p.headers.text("Subject"), "Hi 👋");
        assert_eq!(p.mime_type, "multipart/mixed");
        assert_eq!(p.children.len(), 2);
        let alt = &p.children[0];
        assert_eq!(alt.children.len(), 2);
        assert_eq!(alt.children[0].text(), "Olá");
        assert_eq!(alt.children[1].mime_type, "text/html");
        assert_eq!(p.children[1].filename, "doc.pdf");
        assert_eq!(&*p.children[1].body, b"%PDF-");
    }

    #[test]
    fn multipart() {
        check(MULTIPART);
        check(String::from_utf8_lossy(MULTIPART).replace("\r\n", "\n").as_bytes());
        let cut = memmem::find(MULTIPART, b"\r\n--outer--").unwrap();
        check(&MULTIPART[..cut]);
    }

    #[test]
    fn malformed_input_still_yields_something() {
        assert_eq!(parse(b"\r\njust text").text(), "just text");
        assert_eq!(parse(b"Subject: only").headers.text("Subject"), "only");
        assert_eq!(parse(b"").mime_type, "text/plain");
        let p = parse(b"Content-Type: multipart/mixed\r\n\r\nno boundary");
        assert_eq!((p.mime_type.as_str(), p.text().as_str()), ("text/plain", "no boundary"));
        // Every prefix of a real message parses.
        for i in 0..MULTIPART.len() {
            parse(&MULTIPART[..i]);
        }
    }

    #[test]
    fn nesting_is_bounded() {
        let mut raw = String::new();
        for i in 0..5000 {
            raw += &format!("Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n");
        }
        let root = parse(raw.as_bytes());
        let (mut depth, mut p) = (0, &root);
        while let Some(c) = p.children.first() {
            (depth, p) = (depth + 1, c);
        }
        assert_eq!(depth, MAX_DEPTH);
    }
}
