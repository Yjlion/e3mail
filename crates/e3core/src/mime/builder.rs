// SPDX-License-Identifier: MPL-2.0
use super::encoding::{encode_base64_lines, encode_header, encode_quoted_printable, fold_header, format_param};
use super::headers::{Address, format_address_list, format_date};
use crate::crypto::seal::random;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Attachment {
    pub filename: String,
    /// Empty: guessed from the file name.
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// Everything that goes into composing one message. Bcc is deliberately
/// absent: it reaches the SMTP envelope and the key set, never a header.
#[derive(Debug, Clone, Default)]
pub struct OutgoingMail {
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    /// ms since the epoch
    pub date: i64,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
    /// Always sent.
    pub text: String,
    /// An optional alternative, already whitelisted.
    pub html: String,
    pub attachments: Vec<Attachment>,
    /// -1 low, 0 normal (no header), 1 high
    pub importance: i32,
    /// Such as Autocrypt.
    pub extra_headers: Vec<(String, String)>,
    /// Only inside the encrypted part, with the protected headers; never on
    /// the outside and never in cleartext mail (SecureJoin's tokens).
    pub inner_headers: Vec<(String, String)>,
    /// An invitation (ADR 0025): a text/calendar alternative with its iTIP
    /// method, and the structured data (JSON-LD, ADR 0024) sent beside it.
    pub calendar: String,
    /// REQUEST, REPLY, CANCEL
    pub calendar_method: String,
    pub structured: String,
}

const GOSSIP: &str = "Autocrypt-Gossip";

impl OutgoingMail {
    /// A complete cleartext message.
    pub fn build(&self) -> Vec<u8> {
        (self.header_block(None) + &self.content_entity()).into_bytes()
    }

    /// RFC 5322 header block, CRLF terminated, without the blank line.
    /// `outer_subject` replaces the subject on the outside of encrypted mail,
    /// which then does not show its importance either.
    pub fn header_block(&self, outer_subject: Option<&str>) -> String {
        let mut out = self.common_headers(outer_subject.unwrap_or(&self.subject));
        if outer_subject.is_none() {
            out += importance_headers(self.importance);
        }
        for (name, value) in self.extra_headers.iter().filter(|(n, _)| n != GOSSIP) {
            out += &fold_header(name, value);
        }
        out + "MIME-Version: 1.0\r\n"
    }

    /// The content entity: text, optional alternatives, attachments, with its
    /// own Content-Type headers. The alternatives read: the JSON-LD (first,
    /// so clients that show the last part they understand never show it), the
    /// text, the HTML, then text/calendar last, which is the part the common
    /// clients read.
    pub fn content_entity(&self) -> String {
        let mut alternatives = Vec::new();
        if !self.structured.is_empty() {
            alternatives.push(data_part(
                "application/ld+json; charset=utf-8",
                "Content-Purpose: Machine-readable\r\nContent-Disposition: inline\r\n",
                &self.structured,
            ));
        }
        alternatives.push(text_part(&self.text, "plain"));
        if !self.html.is_empty() {
            alternatives.push(text_part(&self.html, "html"));
        }
        if !self.calendar.is_empty() {
            let mut content_type = "text/calendar; charset=utf-8".to_owned();
            if !self.calendar_method.is_empty() {
                content_type += &format!("; method={}", self.calendar_method);
            }
            alternatives.push(data_part(&content_type, "", &self.calendar));
        }
        let body = match alternatives.len() {
            1 => alternatives.remove(0),
            _ => multipart("alternative", &alternatives, ""),
        };
        if self.attachments.is_empty() {
            return body;
        }
        let mut parts = vec![body];
        parts.extend(self.attachments.iter().map(attachment_part));
        multipart("mixed", &parts, "")
    }

    /// A read receipt (RFC 8098) for `original_message_id`, as the content
    /// entity: `text` is its human-readable part. It is not translated: it
    /// would tell the sender this reader's language.
    pub fn receipt_entity(&self, original_message_id: &str, final_recipient: &str) -> String {
        let report = "Content-Type: message/disposition-notification\r\n\r\nReporting-UA: e3mail\r\n".to_owned()
            + &fold_header("Final-Recipient", &format!("rfc822;{final_recipient}"))
            + &fold_header("Original-Message-ID", &format!("<{original_message_id}>"))
            + "Disposition: manual-action/MDN-sent-automatically; displayed\r\n";
        multipart("report", &[text_part(&self.text, "plain"), report], "; report-type=disposition-notification")
    }

    /// `body` wrapped in a multipart/mixed carrying copies of the real
    /// headers (RFC 9788), for encryption, so the outer ones can be minimised.
    pub fn with_protected_headers(&self, body: &str) -> String {
        let mut headers = self.common_headers(&self.subject) + importance_headers(self.importance);
        let gossip = self.extra_headers.iter().filter(|(n, _)| n == GOSSIP);
        for (name, value) in gossip.chain(&self.inner_headers) {
            headers += &fold_header(name, value);
        }
        let b = new_boundary();
        format!(
            "Content-Type: multipart/mixed; boundary=\"{b}\"; protected-headers=\"v1\"\r\n{headers}\r\n\
             --{b}\r\n{body}\r\n--{b}--\r\n"
        )
    }

    fn common_headers(&self, subject: &str) -> String {
        let mut out = fold_header("From", &self.from.format());
        for (name, list) in [("To", &self.to), ("Cc", &self.cc)] {
            if !list.is_empty() {
                out += &fold_header(name, &format_address_list(list));
            }
        }
        out += &fold_header("Subject", &encode_header(subject));
        out += &fold_header("Date", &format_date(self.date));
        out += &fold_header("Message-ID", &format!("<{}>", self.message_id));
        if !self.in_reply_to.is_empty() {
            out += &fold_header("In-Reply-To", &format!("<{}>", self.in_reply_to));
        }
        if !self.references.is_empty() {
            out += &fold_header("References", &format!("<{}>", self.references.join("> <")));
        }
        out
    }
}

/// The Content-Type and body of a PGP/MIME encrypted message (RFC 3156)
/// around an armoured OpenPGP message; follows a header block.
pub fn encrypted_body(armored: &str) -> String {
    let b = new_boundary();
    format!(
        "Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=\"{b}\"\r\n\r\n\
         This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156).\r\n\
         --{b}\r\nContent-Type: application/pgp-encrypted\r\n\
         Content-Description: PGP/MIME version identification\r\n\r\nVersion: 1\r\n\r\n\
         --{b}\r\nContent-Type: application/octet-stream; name=\"encrypted.asc\"\r\n\
         Content-Description: OpenPGP encrypted message\r\n\
         Content-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n\
         {armored}\r\n--{b}--\r\n"
    )
}

fn new_boundary() -> String {
    format!("e3-{}", hex::encode(random::<16>()))
}

/// Absent when normal; written both ways because clients read different ones.
fn importance_headers(importance: i32) -> &'static str {
    match importance {
        1.. => "Importance: high\r\nX-Priority: 1 (Highest)\r\n",
        0 => "",
        _ => "Importance: low\r\nX-Priority: 5 (Lowest)\r\n",
    }
}

/// A part whose bytes must arrive exactly as given (iCalendar's folding and
/// CRLF), so it travels in base64.
fn data_part(content_type: &str, headers: &str, data: &str) -> String {
    let data = encode_base64_lines(data.as_bytes());
    format!("Content-Type: {content_type}\r\n{headers}Content-Transfer-Encoding: base64\r\n\r\n{data}")
}

fn text_part(text: &str, subtype: &str) -> String {
    let text = text.replace("\r\n", "\n");
    // 7bit when possible keeps mail readable in a raw view; QP otherwise.
    let plain = text.is_ascii()
        && !text.contains('\r')
        && text
            .split('\n')
            .all(|l| l.len() <= 76 && !l.starts_with("From ") && !l.starts_with('.') && !l.ends_with(' '));
    let (encoding, body) = if plain {
        ("7bit", text.replace('\n', "\r\n"))
    } else {
        ("quoted-printable", encode_quoted_printable(text.as_bytes()))
    };
    format!("Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n{body}")
}

fn attachment_part(a: &Attachment) -> String {
    // The type may come from someone else's message, when forwarding.
    let is_token = |c: char| c.is_ascii_alphanumeric() || "!#$&^_.+-".contains(c);
    let valid = |t: &&str| {
        t.split_once('/').is_some_and(|(a, b)| [a, b].iter().all(|s| !s.is_empty() && s.chars().all(is_token)))
    };
    let guess = mime_guess::from_path(&a.filename).first_raw().unwrap_or("application/octet-stream");
    let mime_type = Some(a.mime_type.as_str()).filter(valid).unwrap_or(guess);
    format!(
        "Content-Type: {mime_type}; {}\r\nContent-Disposition: attachment; {}\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n{}",
        format_param("name", &a.filename),
        format_param("filename", &a.filename),
        encode_base64_lines(&a.data)
    )
}

fn multipart(subtype: &str, parts: &[String], type_params: &str) -> String {
    let b = new_boundary();
    let mut out = format!("Content-Type: multipart/{subtype}; boundary=\"{b}\"{type_params}\r\n\r\n");
    for part in parts {
        out += &format!("--{b}\r\n{part}\r\n");
    }
    out + &format!("--{b}--\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime::headers::{generate_message_id, parse_address_list, parse_message_ids};
    use crate::mime::parse;

    fn mail() -> OutgoingMail {
        OutgoingMail {
            from: Address::new("Zoë", "zoe@example.com"),
            to: vec![Address::new("", "a@example.org")],
            cc: vec![Address::new("Bé", "b@example.org")],
            subject: "Résumé attached".into(),
            date: crate::util::now_ms(),
            message_id: generate_message_id("zoe@example.com"),
            in_reply_to: "parent@example.org".into(),
            references: vec!["root@example.org".into(), "parent@example.org".into()],
            text: "Hello,\n\nsee attached.\n.\nFrom here on\n".into(),
            html: "<p>Hello,</p><p>see <b>attached</b>.</p>".into(),
            importance: 1,
            attachments: vec![Attachment {
                filename: "cv.txt".into(),
                mime_type: "text/plain".into(),
                data: b"plain bytes \x01\x02".to_vec(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn build_and_reparse() {
        let m = OutgoingMail { inner_headers: vec![("Secure-Join-Auth".into(), "token".into())], ..mail() };
        let raw = m.build();
        let p = parse(&raw);
        assert_eq!(p.headers.text("Subject"), m.subject);
        assert_eq!(parse_address_list(p.headers.raw("Cc")), m.cc);
        assert_eq!(parse_message_ids(p.headers.raw("Message-ID")), std::slice::from_ref(&m.message_id));
        assert_eq!(parse_message_ids(p.headers.raw("References")), m.references);
        assert_eq!(p.headers.raw("Importance"), b"high");
        assert_eq!(p.mime_type, "multipart/mixed");
        assert_eq!(p.children[0].children[0].text().replace("\r\n", "\n"), m.text);
        assert_eq!(*p.children[1].body, m.attachments[0].data);
        assert!(!p.headers.has("Bcc"));
        assert!(!raw.windows(5).any(|w| w == b"token"), "inner headers never go out in the clear");
    }

    #[test]
    fn protected_headers_carry_what_the_outside_hides() {
        let mut m = mail();
        m.extra_headers = vec![("Autocrypt".into(), "addr=a".into()), (GOSSIP.into(), "addr=b".into())];
        m.inner_headers = vec![("Secure-Join-Auth".into(), "token".into())];
        let outer = m.header_block(Some("..."));
        assert!(outer.contains("Subject: ...\r\n") && outer.contains("Autocrypt: "));
        assert!(!outer.contains("Importance") && !outer.contains(GOSSIP) && !outer.contains("token"));
        let inner = m.with_protected_headers(&m.content_entity());
        let p = parse(inner.as_bytes());
        assert_eq!(p.type_param("protected-headers"), "v1");
        assert_eq!(p.headers.text("Subject"), m.subject);
        assert_eq!(p.headers.raw("Secure-Join-Auth"), b"token");
        assert!(p.headers.has(GOSSIP) && !p.headers.has("Autocrypt") && p.headers.has("Importance"));
        assert_eq!(p.children[0].mime_type, "multipart/mixed");
    }

    #[test]
    fn invitation_parts_are_in_order_and_exact() {
        let ics = "BEGIN:VCALENDAR\r\nSUMMARY:a very long line\r\n  folded\r\nEND:VCALENDAR\r\n";
        let m = OutgoingMail {
            attachments: vec![],
            calendar: ics.into(),
            calendar_method: "REQUEST".into(),
            structured: "{}".into(),
            ..mail()
        };
        let raw = m.build();
        let p = parse(&raw);
        let types: Vec<_> = p.children.iter().map(|c| c.mime_type.as_str()).collect();
        assert_eq!(types, ["application/ld+json", "text/plain", "text/html", "text/calendar"]);
        assert_eq!(*p.children[3].body, *ics.as_bytes());
        assert_eq!(p.children[3].type_param("method"), "REQUEST");
    }

    #[test]
    fn attachment_types_are_checked_and_guessed() {
        let part = |filename: &str, mime_type: &str| {
            attachment_part(&Attachment { filename: filename.into(), mime_type: mime_type.into(), data: vec![] })
        };
        assert!(part("a.pdf", "").starts_with("Content-Type: application/pdf;"));
        assert!(part("a", "").starts_with("Content-Type: application/octet-stream;"));
        assert!(part("a", "text/x\r\nBcc: y").starts_with("Content-Type: application/octet-stream;"));
    }

    #[test]
    fn a_receipt_reads_back() {
        let m = OutgoingMail { text: "Read.".into(), ..mail() };
        let raw = m.header_block(None) + &m.receipt_entity("orig@x", "me@y");
        let p = parse(raw.as_bytes());
        assert_eq!(
            (p.mime_type.as_str(), p.type_param("report-type")),
            ("multipart/report", "disposition-notification")
        );
        let report = parse(&p.children[1].body);
        assert_eq!(report.headers.raw("Original-Message-ID"), b"<orig@x>");
        assert_eq!(report.headers.raw("Final-Recipient"), b"rfc822;me@y");
    }
}
