// SPDX-License-Identifier: MPL-2.0
//! The keys in the database, and the ones loaded from it.

use rusqlite::{Connection, OptionalExtension};

use super::mailbox::{Query, Result, Write};
use crate::crypto::pgp::{self, Pgp};
use crate::store::{Config, config};
use crate::util::now_ms;

pub(super) fn load_all(conn: &Connection, pgp: &mut Pgp) -> Result<()> {
    let mut st = conn.prepare("SELECT data, secret FROM keys ORDER BY secret DESC")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        load(pgp, r.get_ref(0)?.as_blob().unwrap_or_default(), r.get(1)?);
    }
    Ok(())
}

fn load(pgp: &mut Pgp, data: &[u8], secret: bool) {
    if let Err(e) = if secret { pgp.import_secret(data) } else { pgp.import(data) } {
        tracing::warn!("skipping an unreadable stored key: {e}");
    }
}

/// Loads a key another connection may have stored. False if there is none
/// that can be read.
pub fn ensure(conn: &Connection, pgp: &mut Pgp, fpr: &str) -> Result<bool> {
    if fpr.is_empty() || pgp.has_key(fpr) {
        return Ok(!fpr.is_empty());
    }
    let key: Option<(Vec<u8>, bool)> = conn
        .prepare_cached("SELECT data, secret FROM keys WHERE fingerprint=?1")?
        .query_row([fpr], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((data, secret)) = key {
        load(pgp, &data, secret);
    }
    Ok(pgp.has_key(fpr))
}

/// Stores the keys in a message's header, merged with what is known of them,
/// and returns their fingerprints. A secret in `keydata` is ignored, and one
/// of ours is kept: anyone can send us our own public key.
pub fn store(w: &mut Write<'_>, keydata: &[u8]) -> Result<Vec<String>> {
    let known = w.pgp.import(keydata)?;
    for fpr in &known {
        // What is stored may be more than what was loaded.
        let stored: Option<(Vec<u8>, bool)> = w
            .prepare_cached("SELECT data, secret FROM keys WHERE fingerprint=?1")?
            .query_row([fpr], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((data, secret)) = stored {
            load(w.pgp, &data, secret);
        }
        write(w, fpr)?;
    }
    Ok(known)
}

fn write(w: &Write<'_>, fpr: &str) -> Result<()> {
    let secret = w.pgp.has_secret(fpr);
    let data = if secret { w.pgp.export_secret(fpr)? } else { w.pgp.export_public(fpr)? };
    w.run(
        "INSERT INTO keys(fingerprint, data, secret, created_at) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(fingerprint) DO UPDATE SET data=excluded.data, secret=excluded.secret
         WHERE excluded.secret >= secret",
        (fpr, data, secret, now_ms()),
    )?;
    Ok(())
}

/// Empty until the account has a key.
pub fn self_fingerprint(conn: &Connection) -> Result<String> {
    Ok(Config::new(conn).get(config::SELF_FINGERPRINT)?)
}

/// The account's own key, made now if there is none.
pub fn ensure_self(w: &mut Write<'_>) -> Result<String> {
    let fpr = self_fingerprint(w)?;
    if w.ensure_key(&fpr)? {
        return Ok(fpr);
    }
    if !fpr.is_empty() {
        // A new key in its place would lock the person out of their mail.
        return Err(pgp::Error::NoKey(fpr).into());
    }
    let addr = w.config().get(config::ADDR)?;
    let fpr = w.pgp.generate(&format!("<{addr}>"))?;
    write(w, &fpr)?;
    w.config().set(config::SELF_FINGERPRINT, &fpr)?;
    tracing::info!(fpr, "generated the account's key");
    Ok(fpr)
}

/// The Autocrypt header our mail carries.
pub fn own_autocrypt(w: &mut Write<'_>) -> Result<(String, String)> {
    let fpr = ensure_self(w)?;
    let addr = w.config().get(config::ADDR)?;
    let key = w.pgp.export_autocrypt(&fpr, &addr)?;
    Ok(("Autocrypt".into(), crate::crypto::autocrypt::format(&addr, &key, true)))
}
