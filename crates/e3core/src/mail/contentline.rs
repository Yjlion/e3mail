// SPDX-License-Identifier: MPL-2.0
//! The line format vCard and iCalendar share: `NAME;PARAM=value:content`,
//! folded and backslash-escaped (RFC 5545 section 3.1, RFC 6350 section 3.2).

pub struct Line {
    /// Upper case.
    pub name: String,
    /// Upper-case names, unquoted values. vCard 2.1's bare parameters
    /// (`TEL;CELL:`) have an empty name.
    pub params: Vec<(String, String)>,
    /// As written: still escaped, in the file's own charset.
    pub value: Vec<u8>,
}

impl Line {
    /// The first parameter of that name, or "".
    pub fn param(&self, name: &str) -> &str {
        self.params.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.value).trim().to_owned()
    }
}

/// Joins folded lines. In vCard 2.1 a quoted-printable value ending in `=`
/// also goes on in the next line.
pub fn unfold(data: &[u8], quoted_printable: bool) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for line in data.split(|&c| c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(last) = out.last_mut() {
            if let [b' ' | b'\t', rest @ ..] = line {
                last.extend_from_slice(rest);
                continue;
            }
            if quoted_printable
                && last.ends_with(b"=")
                && String::from_utf8_lossy(last).to_ascii_uppercase().contains("QUOTED-PRINTABLE")
            {
                last.pop();
                last.extend_from_slice(line);
                continue;
            }
        }
        out.push(line.to_vec());
    }
    out
}

pub fn parse(raw: &[u8]) -> Option<Line> {
    // The first ':' outside quotes ends the name and its parameters.
    let mut quoted = false;
    let mut cuts = Vec::new();
    let mut colon = None;
    for (i, &c) in raw.iter().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            b';' if !quoted => cuts.push(i),
            b':' if !quoted => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon.filter(|&c| c > 0)?;
    cuts.push(colon);
    let piece = |from: usize, to: usize| String::from_utf8_lossy(&raw[from..to]).trim().to_owned();
    let name = piece(0, cuts[0]).to_ascii_uppercase();
    let params = cuts
        .windows(2)
        .map(|w| {
            let p = piece(w[0] + 1, w[1]);
            match p.split_once('=') {
                Some((k, v)) => {
                    let v = v.trim();
                    let v = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v);
                    (k.trim().to_ascii_uppercase(), v.to_owned())
                }
                None => (String::new(), p),
            }
        })
        .collect();
    Some(Line { name, params, value: raw[colon + 1..].to_vec() })
}

/// Splits at each unescaped `sep`, and unescapes the pieces.
pub fn components(value: &str, sep: char) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        let last = out.last_mut().expect("never empty");
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => last.push('\n'),
                Some(other) => last.push(other),
                None => last.push(c),
            }
        } else if c == sep {
            out.push(String::new());
        } else {
            last.push(c);
        }
    }
    out
}

pub fn unescape(value: &str) -> String {
    components(value, '\0').concat()
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\\' | ';' | ',' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
    out
}

/// One content line, CRLF ended, folded at 75 octets but never inside a
/// character.
pub fn fold(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + line.len() / 25 + 2);
    let mut rest = line;
    let mut limit = 75;
    while rest.len() > limit {
        let cut = rest.floor_char_boundary(limit);
        out.push_str(&rest[..cut]);
        out.push_str("\r\n ");
        rest = &rest[cut..];
        limit = 74; // the leading space counts
    }
    out + rest + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_and_folding() {
        assert_eq!(escape("a;b,c\\d\ne"), "a\\;b\\,c\\\\d\\ne");
        assert_eq!(unescape(&escape("a;b,c\\d\ne")), "a;b,c\\d\ne");
        let folded = fold(&format!("SUMMARY:{}", "x".repeat(100)));
        assert_eq!(folded.find("\r\n "), Some(75));
        assert!(folded.ends_with("\r\n"));
        let umlauts = fold(&format!("SUMMARY:{}", "ü".repeat(60)));
        assert!(umlauts.lines().all(|l| l.len() <= 75));
        assert_eq!(unfold(umlauts.as_bytes(), false)[0], format!("SUMMARY:{}", "ü".repeat(60)).into_bytes());
    }

    #[test]
    fn a_separator_in_quotes_is_text() {
        let l = parse(b"attendee;CN=\"Dorn; Mira: PhD\";rsvp=TRUE;CELL:mailto:m@x.test").unwrap();
        assert_eq!((l.name.as_str(), l.param("CN"), l.param("RSVP")), ("ATTENDEE", "Dorn; Mira: PhD", "TRUE"));
        assert_eq!(l.param(""), "CELL");
        assert_eq!(l.value, b"mailto:m@x.test");
        assert!(parse(b"no colon").is_none() && parse(b":x").is_none());
    }
}
