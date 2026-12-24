// SPDX-License-Identifier: MPL-2.0
//! The address book as a spreadsheet: RFC 4180, CRLF, UTF-8 with a byte order
//! mark (without it, Excel reads UTF-8 as the system's code page). One row
//! per contact; several numbers of one kind share a cell, " ; " apart.

use super::types::Contact;

pub fn emit(contacts: &[Contact]) -> String {
    let mut out = String::from("\u{feff}");
    // English on purpose: spreadsheets and address books that import CSV
    // match these names.
    row(
        &mut out,
        ["Name", "Email", "Organization", "Title", "Mobile Phone", "Work Phone", "Home Phone", "Other Phone"]
            .into_iter()
            .chain(["Birthday", "Notes"]),
    );
    for c in contacts {
        let d = &c.details;
        let phones = |label: Option<&str>| {
            let known = ["mobile", "work", "home"];
            let of_kind = d.phones.iter().filter(|p| match label {
                Some(l) => p.label == l,
                None => !known.contains(&p.label.as_str()),
            });
            of_kind.map(|p| p.number.as_str()).collect::<Vec<_>>().join(" ; ")
        };
        let (mobile, work, home, other) =
            (phones(Some("mobile")), phones(Some("work")), phones(Some("home")), phones(None));
        row(
            &mut out,
            [&c.name, &c.addr, &d.organization, &d.title, &mobile, &work, &home, &other, &d.birthday, &d.notes]
                .map(String::as_str),
        );
    }
    out
}

fn row<'a>(out: &mut String, cells: impl IntoIterator<Item = &'a str>) {
    for (i, v) in cells.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // Names come from strangers' mail: what a spreadsheet would run as a
        // formula is marked as text. "+44 20" cannot be one.
        let phone = v.chars().all(|c| c.is_ascii_digit() || "+ ()./;-".contains(c));
        let v = if v.starts_with(['=', '+', '-', '@', '\t', '\r']) && !phone { format!("'{v}") } else { v.to_owned() };
        if v.contains([',', '"', '\n', '\r']) {
            out.extend(["\"", &v.replace('"', "\"\""), "\""]);
        } else {
            out.push_str(&v);
        }
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::types::{ContactDetails, Phone};

    #[test]
    fn quoted_and_never_a_formula() {
        let ada = Contact {
            addr: "ada@example.org".into(),
            name: "Lovelace, Ada \"The Countess\"".into(),
            details: ContactDetails {
                notes: "two\nlines".into(),
                birthday: "1815-12-10".into(),
                phones: [("mobile", 1), ("mobile", 2), ("work", 3), ("voice", 4)]
                    .map(|(l, n)| Phone::new(l, format!("+44 {n}")))
                    .to_vec(),
                ..Default::default()
            },
            ..Default::default()
        };
        let evil = Contact {
            addr: "evil@x.test".into(),
            name: "=HYPERLINK(\"http://x.test\")".into(),
            details: ContactDetails {
                organization: "Zürich AG".into(),
                title: "@SUM(A1)".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            emit(&[ada, evil]),
            "\u{feff}Name,Email,Organization,Title,Mobile Phone,Work Phone,Home Phone,Other Phone,Birthday,Notes\r\n\
            \"Lovelace, Ada \"\"The Countess\"\"\",ada@example.org,,,+44 1 ; +44 2,+44 3,,+44 4,1815-12-10,\"two\nlines\"\r\n\
            \"'=HYPERLINK(\"\"http://x.test\"\")\",evil@x.test,Zürich AG,'@SUM(A1),,,,,,\r\n"
        );
        assert_eq!(emit(&[]).matches("\r\n").count(), 1);
    }
}
