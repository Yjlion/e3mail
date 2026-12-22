// SPDX-License-Identifier: MPL-2.0
//! vCard files, for the address book's import and export. Reads 2.1, 3.0 and
//! 4.0; writes 4.0. Keys (KEY) are neither read nor written: e3mail learns
//! keys from Autocrypt and verification only, never from a file someone hands
//! over (ADR 0013 amendment).

use jiff::civil::Date;

use super::contentline::{self, Line, components, escape, fold, unescape};
use super::types::{Contact, ContactDetails, Phone};
use crate::mime::{encoding, headers::normalize_addr};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Card {
    pub name: String,
    /// Normalised, in file order.
    pub emails: Vec<String>,
    pub details: ContactDetails,
}

/// Every card in the file, including those without an email address; the
/// importer decides what to do with them.
pub fn parse(data: &[u8]) -> Vec<Card> {
    let mut out = Vec::new();
    let mut card = Card::default();
    let mut structured = String::new();
    let mut depth = 0;
    for line in contentline::unfold(data, true).iter().filter_map(|l| contentline::parse(l)) {
        let value = decoded(&line);
        // "item1.EMAIL" is an EMAIL.
        let name = line.name.rsplit('.').next().unwrap_or_default();
        let is_card = value.trim().eq_ignore_ascii_case("VCARD");
        match name {
            "BEGIN" if is_card => {
                depth += 1;
                if depth == 1 {
                    card = Card::default();
                    structured.clear();
                }
                continue;
            }
            "END" if is_card => {
                if depth == 1 {
                    if card.name.is_empty() {
                        card.name = std::mem::take(&mut structured);
                    }
                    out.push(std::mem::take(&mut card));
                }
                depth = (depth - 1).max(0);
                continue;
            }
            _ => {}
        }
        if depth != 1 {
            continue; // outside a card, or inside an embedded one (2.1 AGENT)
        }
        let text = || unescape(&value).trim().to_owned();
        match name {
            "FN" => card.name = text(),
            "N" => {
                // Family; Given; Additional; Prefix; Suffix
                let n = components(&value, ';');
                let parts = [3, 1, 2, 0, 4].iter().filter_map(|&i| n.get(i)).map(|p| p.trim());
                structured = parts.filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
            }
            "EMAIL" => {
                let addr = normalize_addr(without_scheme(&text(), "mailto:"));
                if addr.contains('@') && !card.emails.contains(&addr) {
                    card.emails.push(addr);
                }
            }
            "ORG" => {
                let org: Vec<_> = components(&value, ';').into_iter().filter(|p| !p.is_empty()).collect();
                card.details.organization = org.join(", ").trim().to_owned();
            }
            "TITLE" => card.details.title = text(),
            "NOTE" => {
                let notes = &mut card.details.notes;
                if !notes.is_empty() {
                    notes.push('\n');
                }
                notes.push_str(&text());
            }
            "BDAY" => card.details.birthday = normalize_birthday(&text()),
            "TEL" => {
                let number = without_scheme(&text(), "tel:").to_owned();
                if !number.is_empty() {
                    card.details.phones.push(Phone::new(phone_label(&line), number));
                }
            }
            _ => {}
        }
    }
    out
}

pub fn emit(contacts: &[Contact]) -> String {
    let mut out = String::new();
    for c in contacts {
        let mut line = |name: &str, value: &str| {
            if !value.is_empty() {
                out.push_str(&fold(&format!("{name}:{}", escape(value))));
            }
        };
        let d = &c.details;
        line("BEGIN", "VCARD");
        line("VERSION", "4.0");
        line("FN", if c.name.is_empty() { &c.addr } else { &c.name });
        line("EMAIL", &c.addr);
        line("ORG", &d.organization);
        line("TITLE", &d.title);
        for p in &d.phones {
            let kind = match p.label.as_str() {
                "mobile" => "cell",
                "work" => "work",
                "home" => "home",
                _ => "voice",
            };
            line(&format!("TEL;TYPE={kind}"), &p.number);
        }
        // 1815-12-10 is written 18151210, and --12-10 is --1210.
        let (dashes, digits) = d.birthday.strip_prefix("--").map_or(("", d.birthday.as_str()), |r| ("--", r));
        line("BDAY", &format!("{dashes}{}", digits.replace('-', "")));
        line("NOTE", &d.notes);
        line("END", "VCARD");
    }
    out
}

/// A birthday in any form vCards use, as YYYY-MM-DD or --MM-DD; empty if it is
/// not a date.
pub fn normalize_birthday(value: &str) -> String {
    let v = value.trim();
    let v = v.split_once('T').map_or(v, |(date, _)| date);
    let (yearless, rest) = v.strip_prefix("--").map_or((false, v), |r| (true, r));
    let well_dashed = match rest.matches('-').count() {
        0 => true,
        1 => rest.len() == if yearless { 5 } else { 9 },
        2 => !yearless && rest.len() == 10,
        _ => false,
    };
    let digits = rest.replace('-', "");
    if !well_dashed || digits.len() != if yearless { 4 } else { 8 } || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return String::new();
    }
    // 2000 was a leap year, so 29 February is accepted.
    let full = if yearless { format!("2000{digits}") } else { digits };
    let number = |r: std::ops::Range<usize>| full[r].parse::<i16>().unwrap_or(0);
    match Date::new(number(0..4), number(4..6) as i8, number(6..8) as i8) {
        Ok(d) if yearless => format!("--{:02}-{:02}", d.month(), d.day()),
        Ok(d) => d.to_string(),
        Err(_) => String::new(),
    }
}

fn types(line: &Line) -> impl Iterator<Item = String> {
    let of_type = line.params.iter().filter(|(k, _)| k.is_empty() || k == "TYPE");
    of_type.flat_map(|(_, v)| v.split(',').map(|t| t.trim().to_ascii_lowercase()))
}

fn phone_label(line: &Line) -> &'static str {
    let types: Vec<_> = types(line).collect();
    let has = |t: &str| types.iter().any(|x| x == t);
    match () {
        () if has("cell") || has("mobile") => "mobile",
        () if has("work") => "work",
        () if has("home") => "home",
        () => "other",
    }
}

/// The value with 2.1's transfer encoding and charset undone.
fn decoded(line: &Line) -> String {
    let encoding = line.param("ENCODING").to_ascii_uppercase();
    let bytes = if encoding == "QUOTED-PRINTABLE" || types(line).any(|t| t == "quoted-printable") {
        encoding::decode_quoted_printable(&line.value)
    } else if encoding == "B" || encoding == "BASE64" {
        encoding::decode_base64(&line.value)
    } else {
        line.value.clone()
    };
    match line.param("CHARSET") {
        "" => String::from_utf8_lossy(&bytes).into_owned(),
        charset => encoding::decode_charset(&bytes, charset),
    }
}

fn without_scheme<'a>(value: &'a str, scheme: &str) -> &'a str {
    match value.get(..scheme.len()) {
        Some(s) if s.eq_ignore_ascii_case(scheme) => &value[scheme.len()..],
        _ => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_version_3() {
        let cards = parse(
            b"BEGIN:VCARD\r\nVERSION:3.0\r\nN:Lovelace;Ada;King;Countess;\r\nFN:Ada Lovelace\r\n\
            ORG:Analytical Engines\\, Ltd;Research\r\nTITLE:Programmer\r\n\
            EMAIL;TYPE=INTERNET,WORK:Ada@Example.ORG\r\nitem1.EMAIL;type=INTERNET:ada.home@example.org\r\n\
            TEL;TYPE=CELL:+44 20 7946 0000\r\nTEL;TYPE=WORK,VOICE:+44 20 7946 0001\r\nTEL:+44 20 7946 0002\r\n\
            BDAY:1815-12-10\r\nNOTE:First line\\nsecond\\; with semicolon\r\nKEY;TYPE=PGP:aGVsbG8=\r\nEND:VCARD\r\n",
        );
        let phones = ["mobile", "work", "other"].iter().enumerate();
        let expected = Card {
            name: "Ada Lovelace".into(),
            emails: vec!["ada@example.org".into(), "ada.home@example.org".into()],
            details: ContactDetails {
                organization: "Analytical Engines, Ltd, Research".into(),
                title: "Programmer".into(),
                notes: "First line\nsecond; with semicolon".into(),
                birthday: "1815-12-10".into(),
                phones: phones.map(|(i, l)| Phone::new(*l, format!("+44 20 7946 000{i}"))).collect(),
            },
        };
        assert_eq!(cards, [expected]);
    }

    /// Folded lines, bare parameters, quoted-printable in a charset, and a
    /// name only in N.
    #[test]
    fn reads_version_2_1() {
        let cards = parse(
            b"BEGIN:VCARD\nVERSION:2.1\nN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:M=FCller;J=FCrgen\n\
            EMAIL;INTERNET;PREF:juergen@example.de\nTEL;CELL;VOICE:0170 1234\n\
            NOTE;ENCODING=QUOTED-PRINTABLE;CHARSET=UTF-8:Gr=C3=BC=C3=9Fe aus =\nBerlin\n\
            ADR;HOME:;;Street 1;Berlin;;10115;\n  Germany\nEND:VCARD\n",
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].name, "Jürgen Müller");
        assert_eq!(cards[0].emails, ["juergen@example.de"]);
        assert_eq!(cards[0].details.phones[0].label, "mobile");
        assert_eq!(cards[0].details.notes, "Grüße aus Berlin");
    }

    #[test]
    fn reads_version_4() {
        let cards = parse(
            b"BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Grace\r\nEMAIL;PREF=1:mailto:grace@navy.example\r\n\
            TEL;VALUE=uri;TYPE=\"voice,home\":tel:+1-555-0100\r\nBDAY:--1209\r\nEND:VCARD\r\n\
            BEGIN:VCARD\r\nVERSION:4.0\r\nFN:No Mail\r\nEND:VCARD\r\nthis is not a property\r\nEND:VCARD\r\n",
        );
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].emails, ["grace@navy.example"]);
        assert_eq!(cards[0].details.phones, [Phone::new("home", "+1-555-0100")]);
        assert_eq!(cards[0].details.birthday, "--12-09");
        assert!(cards[1].emails.is_empty());
    }

    #[test]
    fn birthdays() {
        assert_eq!(normalize_birthday("19900131"), "1990-01-31");
        assert_eq!(normalize_birthday("1990-01-31T00:00:00Z"), "1990-01-31");
        assert_eq!(normalize_birthday("--02-29"), "--02-29");
        for bad in ["1990-02-30", "next tuesday", "", "--", "1-9-9-0-0131", "é990-01-31"] {
            assert_eq!(normalize_birthday(bad), "", "{bad}");
        }
    }

    #[test]
    fn round_trip() {
        let c = Contact {
            addr: "ada@example.org".into(),
            name: "Ada, Countess of Lovelace; née Byron".into(),
            details: ContactDetails {
                organization: "Analytical Engines".into(),
                title: "Programmer".into(),
                notes: "Line one\nLine two with a long tail that goes well past seventy-five octets: \
                    ünïcödé çhäräctërs included so the fold must not split one."
                    .into(),
                birthday: "--12-10".into(),
                phones: vec![Phone::new("mobile", "+44 1"), Phone::new("other", "+44 2")],
            },
            ..Default::default()
        };
        let vcf = emit(std::slice::from_ref(&c));
        assert!(vcf.lines().all(|l| l.len() <= 75));
        assert!(vcf.contains("VERSION:4.0\r\n") && vcf.contains("BDAY:--1210\r\n") && !vcf.contains("KEY"));
        assert_eq!(parse(vcf.as_bytes()), [Card { name: c.name, emails: vec![c.addr], details: c.details }]);
    }
}
