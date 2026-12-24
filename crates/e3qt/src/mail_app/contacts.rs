// SPDX-License-Identifier: MPL-2.0
use std::pin::Pin;

use cxx_qt_lib::{QByteArray, QString, QStringList, QUrl};
use e3core::mail::contacts;
use e3core::mail::securejoin::{self, Invite, JoinState};
use e3core::mail::{ContactDetails, EncryptionMode, Phone, contacts_csv, export, vcard};
use e3core::mime::Address;

use super::settings::grouped;
use crate::qobjects::MailApp;
use crate::shim::ffi;
use crate::value::{Fields, List, Map, list, strings};
use crate::{session, words};

/// As many as the list pane shows.
const SHOWN: usize = 2000;

fn join_state(conn: &e3core::store::Database, addr: &str) -> e3core::mail::Result<&'static str> {
    Ok(match securejoin::join_for(conn, addr)?.map(|j| j.state) {
        None => "none",
        Some(JoinState::Requested | JoinState::AuthSent) => "waiting",
        Some(JoinState::Done) => "done",
        Some(JoinState::Failed) => "failed",
    })
}

impl MailApp {
    pub fn contacts(&self, filter: &QString) -> List {
        let found = session::read(|a| contacts::list(&a.mailbox.db, &filter.to_string(), SHOWN));
        list(found.iter().map(|c| {
            map! {
                "id": c.id,
                "addr": &c.addr,
                "name": &c.name,
                "known": c.is_known(),
                "hasKey": !c.fingerprint.is_empty(),
                "verified": c.verified,
                "blocked": c.blocked,
            }
        }))
    }

    pub fn contact(&self, id: i64) -> Map {
        session::read(|a| {
            let db = &a.mailbox.db;
            let Some(c) = contacts::by_id(db, id)? else { return Ok(Map::default()) };
            let trust = match c.trust {
                Some(true) => "on",
                Some(false) => "off",
                None => "auto",
            };
            Ok(map! {
                "id": c.id,
                "addr": &c.addr,
                "name": &c.name,
                "known": c.is_known(),
                "trusted": contacts::is_trusted(db, &c.addr)?,
                "trustSet": trust,
                "fingerprint": grouped(&c.fingerprint),
                "verified": c.verified,
                "joining": join_state(db, &c.addr)?,
                "preferEncrypt": c.prefer_encrypt,
                "blocked": c.blocked,
                "encryption": c.encryption_override.map_or(-1, |m| m as i32),
                "organization": &c.details.organization,
                "title": &c.details.title,
                "notes": &c.details.notes,
                "birthday": &c.details.birthday,
                "phones": list(c.details.phones.iter().map(|p| map! { "label": &p.label, "number": &p.number })),
            })
        })
    }

    pub fn complete_address(&self, prefix: &QString) -> QStringList {
        let prefix = prefix.to_string();
        let prefix = prefix.trim();
        if prefix.chars().count() < 2 {
            return QStringList::default();
        }
        let found = session::read(|a| contacts::list(&a.mailbox.db, prefix, 8));
        strings(found.into_iter().map(|c| Address::new(c.name, c.addr).to_string()))
    }

    pub fn create_contact(mut self: Pin<&mut Self>, addr: &QString, name: &QString) -> i64 {
        let addr = addr.to_string();
        let Some(created) = self.as_mut().write(|w| contacts::create(w, &addr, &name.to_string())) else { return 0 };
        created.unwrap_or_else(|| {
            let addr = addr.trim();
            self.say(&tr!("MailApp", "%1 is not an email address, or is in your contacts already.", addr));
            0
        })
    }

    pub fn set_contact_details(self: Pin<&mut Self>, id: i64, details: &Map) {
        let phones = details.items("phones");
        let new = ContactDetails {
            organization: details.text("organization"),
            title: details.text("title"),
            notes: details.text("notes"),
            birthday: details.text("birthday"),
            phones: phones
                .iter()
                .map(|p| p.value_or_default::<Map>())
                .map(|p| Phone::new(p.text("label"), p.text("number")))
                .collect(),
        };
        self.write(|w| contacts::edit(w, id, &details.text("name"), &new));
    }

    pub fn remove_contact(self: Pin<&mut Self>, id: i64) {
        self.write(|w| contacts::remove(w, id));
    }

    pub fn set_contact_encryption(self: Pin<&mut Self>, id: i64, mode: i32) {
        let mode = EncryptionMode::from_repr(i64::from(mode));
        self.write(|w| contacts::set_encryption_override(w, id, mode));
    }

    pub fn set_contact_trust(self: Pin<&mut Self>, id: i64, trust: &QString) {
        let trust = match trust.to_string().as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        self.write(|w| match contacts::by_id(w, id)? {
            Some(c) => contacts::set_trust(w, &c.addr, trust),
            None => Ok(()),
        });
    }

    pub fn import_contacts(mut self: Pin<&mut Self>, file: &QUrl) {
        let mut data = QByteArray::default();
        if !ffi::read_file(file, &mut data) {
            return self.say(&tr!("MailApp", "Could not read %1.", ffi::file_name(file)));
        }
        let cards = vcard::parse(data.as_slice());
        let Some(done) = self.as_mut().write(|w| contacts::import(w, &cards)) else { return };
        let mut parts =
            vec![trn!("MailApp", "%n contact(s) added", done.added), trn!("MailApp", "%n updated", done.updated)];
        if done.skipped > 0 {
            parts.push(trn!("MailApp", "%n without an email address skipped", done.skipped));
        }
        self.say(&(parts.join(", ") + "."));
    }

    pub fn export_contacts(self: Pin<&mut Self>, file: &QUrl, format: &QString) {
        let book = session::read(|a| contacts::address_book(&a.mailbox.db));
        let data = if format.to_string() == "csv" { contacts_csv::emit(&book) } else { vcard::emit(&book) };
        let ok = ffi::write_file(file, &QByteArray::from(data.as_str()));
        self.say(&if ok {
            trn!("MailApp", "%n contact(s) exported.", book.len())
        } else {
            tr!("MailApp", "Could not write %1.", ffi::file_name(file))
        });
    }

    pub fn export_contact(self: Pin<&mut Self>, id: i64, file: &QUrl) {
        if let Some(c) = session::read(|a| contacts::by_id(&a.mailbox.db, id)) {
            self.save_file(file, vcard::emit(&[c]).as_bytes());
        }
    }

    pub fn suggested_contact_file_name(&self, id: i64) -> QString {
        let Some(c) = session::read(|a| contacts::by_id(&a.mailbox.db, id)) else { return QString::default() };
        let name = if c.name.is_empty() { &c.addr } else { &c.name };
        QString::from(&export::safe_file_name(name, "contact", "vcf"))
    }

    pub fn secure_join_invite(self: Pin<&mut Self>) -> QString {
        let invite = self.write(securejoin::invite);
        QString::from(&invite.map(|i| i.format()).unwrap_or_default())
    }

    pub fn renew_secure_join_invite(self: Pin<&mut Self>) -> QString {
        let invite = self.write(securejoin::renew_invite);
        QString::from(&invite.map(|i| i.format()).unwrap_or_default())
    }

    pub fn is_secure_join_invite(&self, text: &QString) -> bool {
        Invite::parse(&text.to_string()).is_some()
    }

    pub fn secure_join_address(&self, text: &QString) -> QString {
        QString::from(&Invite::parse(&text.to_string()).map(|i| i.addr).unwrap_or_default())
    }

    pub fn secure_join(self: Pin<&mut Self>, text: &QString) -> QString {
        let Some(invite) = Invite::parse(&text.to_string()) else {
            return QString::from(&tr!(
                "MailApp",
                "This is not a contact's code. A code to verify someone starts with OPENPGP4FPR: or https://i.delta.chat/."
            ));
        };
        let done = session::account(|a| {
            a.mailbox.write(|w| securejoin::join(w, &invite))?;
            a.changed();
            session::sync(a)
        });
        match done {
            Some(Err(e)) => QString::from(&words::mail_error(&e)),
            _ => QString::default(),
        }
    }

    pub fn secure_join_state(&self, addr: &QString) -> QString {
        let state = session::read(|a| join_state(&a.mailbox.db, &addr.to_string()));
        QString::from(if state.is_empty() { "none" } else { state })
    }
}
