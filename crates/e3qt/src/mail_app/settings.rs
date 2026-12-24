// SPDX-License-Identifier: MPL-2.0
use std::pin::Pin;

use cxx_qt::CxxQtType;
use cxx_qt_lib::{QMetaTypeType, QString, QVariant};
use e3core::engine::{Guard, Incoming, at_rest};
use e3core::mail::preferences;
use e3core::mail::signatures::{self, Signature};
use e3core::net::tls::format_fingerprint;
use e3core::store::config;

use crate::qobjects::MailApp;
use crate::shim::{self, ffi::QQuickTextDocument};
use crate::value::{Map, list};
use crate::{session, words};

/// What the UI may write. Servers go through setup.
const WRITABLE: &[(&str, &str)] = &[
    ("displayName", config::DISPLAY_NAME),
    ("encryptionMode", config::ENCRYPTION_MODE),
    ("serverRetention", config::SERVER_RETENTION),
    ("serverKeepDays", config::SERVER_KEEP_DAYS),
    ("rawMimeDays", config::RAW_MIME_DAYS),
    ("trashPurgeDays", config::TRASH_PURGE_DAYS),
    ("unverifiedTrashDays", config::UNVERIFIED_TRASH_DAYS),
    ("gating", config::GATING),
    ("mdnSend", config::MDN_SEND),
    ("calendarReminder", config::CALENDAR_REMINDER),
    ("pollSeconds", config::POLL_SECONDS),
];

/// In groups of four, from the end, as people compare them.
pub(super) fn grouped(fingerprint: &str) -> String {
    let mut out = String::new();
    for (i, c) in fingerprint.chars().enumerate() {
        if i > 0 && (fingerprint.len() - i).is_multiple_of(4) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

impl MailApp {
    pub fn settings(&self) -> Map {
        session::read(|a| {
            let s = a.settings()?;
            let c = a.mailbox.config();
            let guard = match at_rest::guard(a.dir()) {
                Ok(Some(Guard::Keyring)) => "keyring",
                Ok(Some(Guard::Passphrase)) => "passphrase",
                _ => "none",
            };
            Ok(map! {
                "addr": &s.addr,
                "displayName": &s.display_name,
                "protocol": if s.protocol == Incoming::Pop3 { "pop3" } else { "imap" },
                "inHost": &s.incoming.host,
                "inPort": i32::from(s.incoming.port),
                "inSecurity": s.incoming.security.as_str(),
                "smtpHost": &s.smtp.host,
                "smtpPort": i32::from(s.smtp.port),
                "smtpSecurity": s.smtp.security.as_str(),
                "secretLocation": if a.secrets_in_keyring()? { "keyring" } else { "database" },
                "atRest": guard,
                "inCert": format_fingerprint(&c.get(config::IN_CERT_SHA256)?),
                "smtpCert": format_fingerprint(&c.get(config::SMTP_CERT_SHA256)?),
                "encryptionMode": c.get_int(config::ENCRYPTION_MODE)?,
                "serverRetention": c.get(config::SERVER_RETENTION)?,
                "serverKeepDays": c.get_int(config::SERVER_KEEP_DAYS)?,
                "rawMimeDays": c.get_int(config::RAW_MIME_DAYS)?,
                "trashPurgeDays": c.get_int(config::TRASH_PURGE_DAYS)?,
                "unverifiedTrashDays": c.get_int(config::UNVERIFIED_TRASH_DAYS)?,
                "gating": c.get_bool(config::GATING)?,
                "mdnSend": c.get(config::MDN_SEND)?,
                "calendarReminder": c.get_int(config::CALENDAR_REMINDER)?,
                "pollSeconds": c.get_int(config::POLL_SECONDS)?,
                "fingerprint": grouped(&c.get(config::SELF_FINGERPRINT)?),
                "dataDir": session::data_dir().to_string_lossy().into_owned(),
            })
        })
    }

    pub fn set_setting(mut self: Pin<&mut Self>, key: &QString, value: &QVariant) {
        let key = key.to_string();
        let Some((_, stored)) = WRITABLE.iter().find(|(name, _)| *name == key) else { return };
        let value = if value.type_id() == QMetaTypeType::Bool {
            i32::from(value.value_or_default::<bool>()).to_string()
        } else {
            value.value_or_default::<QString>().to_string()
        };
        self.as_mut().write(|w| preferences::set(w, stored, &value));
        if key == "displayName" {
            self.as_mut().account_changed();
            self.accounts_changed();
        }
    }

    pub fn has_passphrase(&self) -> bool {
        session::engine(|e| e.at_rest().has_passphrase()).unwrap_or(false)
    }

    pub fn set_passphrase(self: Pin<&mut Self>, current: &QString, next: &QString) -> QString {
        let current = current.to_string();
        let error = session::engine(|e| {
            let opens = |a: &e3core::engine::Account| e.at_rest().opens(a.dir(), &current);
            if e.at_rest().has_passphrase() && !e.accounts().iter().any(opens) {
                return tr!("MailApp", "The current passphrase is not right.");
            }
            match e.set_passphrase(&next.to_string()) {
                Ok(()) => String::new(),
                Err(e) => words::engine_error(&e),
            }
        });
        self.account_changed();
        QString::from(&error.unwrap_or_default())
    }

    pub(super) fn reload_signatures(mut self: Pin<&mut Self>) {
        let (all, default) =
            session::read(|a| Ok((signatures::list(&a.mailbox.db)?, signatures::default(&a.mailbox.db)?)));
        let default = default.map(|s| s.id).unwrap_or_default();
        let signatures = list(all.iter().map(|s| {
            map! {
                "id": &s.id,
                "name": &s.name,
                "preview": s.text.trim().lines().next().unwrap_or_default().trim(),
                "isDefault": s.id == default,
            }
        }));
        if signatures != self.signatures {
            let mut this = self.as_mut().rust_mut();
            this.signatures = signatures;
            this.default_signature = QString::from(&default);
            self.signatures_changed();
        }
    }

    pub fn choose_signature(mut self: Pin<&mut Self>, id: QString) {
        if id != self.default_signature {
            self.as_mut().write(|w| signatures::set_default(w, &id.to_string()));
            self.reload_signatures();
        }
    }

    pub fn load_signature(&self, id: &QString, doc: *mut QQuickTextDocument) {
        let s = session::read(|a| signatures::get(&a.mailbox.db, &id.to_string()));
        let (html, text) = s.map(|s| (s.html, s.text)).unwrap_or_default();
        shim::fill_document(doc, &html, &text);
    }

    /// The composer's whitelist decides what a signature may hold, so it is
    /// exactly what can be sent.
    pub fn save_signature(
        mut self: Pin<&mut Self>,
        id: &QString,
        name: &QString,
        doc: *mut QQuickTextDocument,
    ) -> QString {
        if doc.is_null() {
            return QString::default();
        }
        let (html, text) = shim::read_document(doc);
        if text.trim().is_empty() && html.is_empty() {
            self.remove_signature(id);
            return QString::default();
        }
        let mut name = name.to_string().trim().to_owned();
        if name.is_empty() {
            name = tr!("Signatures", "Signature");
        }
        let s = Signature { id: id.to_string(), name, html, text };
        let saved = self.as_mut().write(|w| signatures::save(w, &s));
        self.reload_signatures();
        QString::from(&saved.unwrap_or_default())
    }

    pub fn remove_signature(mut self: Pin<&mut Self>, id: &QString) {
        if !id.is_empty() {
            self.as_mut().write(|w| signatures::remove(w, &id.to_string()));
            self.reload_signatures();
        }
    }

    pub fn signature_name(&self, id: &QString) -> QString {
        let s = session::read(|a| signatures::get(&a.mailbox.db, &id.to_string()));
        QString::from(&s.map(|s| s.name).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::grouped;

    #[test]
    fn fingerprints_in_groups() {
        assert_eq!(grouped("ABCDEF012"), "A BCDE F012");
        assert_eq!(grouped("ABCD"), "ABCD");
        assert_eq!(grouped(""), "");
    }
}
