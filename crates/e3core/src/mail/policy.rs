// SPDX-License-Identifier: MPL-2.0
//! Decides whether a message is encrypted.
//!
//! Opportunistic means: encrypt when *every* recipient has a key, otherwise
//! send cleartext to everyone. Autocrypt recommends exactly this, and it
//! removes the failure where some recipients silently do not get an encrypted
//! message because their key was missing. Under strict mode a missing key
//! refuses the send; under lenient, mail is encrypted only when every
//! recipient also asked for it (prefer-encrypt=mutual).
//!
//! Per-contact overrides and the global mode compose toward the strictest.
//! The composer's padlock can demand encryption, or ask for cleartext where
//! no applicable setting says end-to-end only.

use rusqlite::Connection;

use super::mailbox::Result;
use super::{EncryptionMode, SendEncryption, contacts, keyring};
use crate::crypto::pgp::Pgp;
use crate::mime::headers::normalize_addr;
use crate::store::{Config, config};

/// Why a message cannot be sent as asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NoRecipient,
    /// The padlock is closed and these have no key.
    NoKey(Vec<String>),
    /// The settings require encryption and these have no key.
    RequiredNoKey(Vec<String>),
    /// The padlock is open, but the settings require encryption.
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Readiness {
    pub mode: EncryptionMode,
    pub will_encrypt: bool,
    /// Why it cannot be sent.
    pub refusal: Option<Refusal>,
    /// Recipients without a usable key.
    pub missing_keys: Vec<String>,
    /// The recipients' keys, when encrypting; our own is not among them.
    pub fingerprints: Vec<String>,
}

impl Readiness {
    pub fn can_send(&self) -> bool {
        self.refusal.is_none()
    }

    /// The settings forbid cleartext, whatever the padlock says.
    pub fn padlock_locked(&self) -> bool {
        self.mode == EncryptionMode::Strict
    }
}

pub fn account_mode(conn: &Connection) -> Result<EncryptionMode> {
    let n = Config::new(conn).get_int(config::ENCRYPTION_MODE)?;
    Ok(EncryptionMode::from_repr(n.clamp(0, 2)).unwrap_or_default())
}

pub fn evaluate<'r>(
    conn: &Connection,
    pgp: &mut Pgp,
    recipients: impl IntoIterator<Item = &'r str>,
    padlock: SendEncryption,
) -> Result<Readiness> {
    let me = normalize_addr(&Config::new(conn).get(config::ADDR)?);
    let mut r = Readiness { mode: account_mode(conn)?, ..Default::default() };
    let mut all_prefer = true;
    let mut seen: Vec<String> = Vec::new();
    for addr in recipients.into_iter().map(normalize_addr) {
        if addr.is_empty() || seen.contains(&addr) {
            continue;
        }
        seen.push(addr.clone());
        // Every message is encrypted to our own key anyway: mail to ourselves
        // never lacks one, and never makes a message cleartext for everyone
        // else (a Bcc to self, say).
        if addr == me {
            continue;
        }
        let c = contacts::get(conn, &addr)?.unwrap_or_default();
        r.mode = r.mode.max(c.encryption_override.unwrap_or(EncryptionMode::Lenient));
        if keyring::ensure(conn, pgp, &c.fingerprint)? && pgp.can_encrypt_to(&c.fingerprint) {
            r.fingerprints.push(c.fingerprint);
            all_prefer &= c.prefer_encrypt;
        } else {
            r.missing_keys.push(addr);
        }
    }
    let all_keys = !seen.is_empty() && r.missing_keys.is_empty();
    let strict = r.mode == EncryptionMode::Strict;
    r.will_encrypt = match padlock {
        SendEncryption::Required => true,
        _ if strict => true,
        SendEncryption::Plaintext => false,
        SendEncryption::Auto => all_keys && (r.mode == EncryptionMode::Opportunistic || all_prefer),
    };
    if strict && padlock == SendEncryption::Plaintext {
        r.refusal = Some(Refusal::Required);
    } else if r.will_encrypt && !all_keys {
        r.refusal = Some(match padlock {
            _ if seen.is_empty() => Refusal::NoRecipient,
            SendEncryption::Required => Refusal::NoKey(r.missing_keys.clone()),
            _ => Refusal::RequiredNoKey(r.missing_keys.clone()),
        });
    }
    if !r.will_encrypt {
        r.fingerprints.clear();
    }
    Ok(r)
}
