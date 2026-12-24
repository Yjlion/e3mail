// SPDX-License-Identifier: MPL-2.0
//! What the composer puts under a message: any number, by name, one of them
//! the default. Each is a setting of its own.

use rusqlite::Connection;
use serde_json::{Value, json};

use super::mailbox::{Query, Result, Write};
use super::preferences;
use crate::store::{Config, config};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Signature {
    /// Empty: a new one.
    pub id: String,
    /// May be empty; the app then calls it something.
    pub name: String,
    pub html: String,
    pub text: String,
}

fn key(id: &str) -> String {
    format!("{}{id}", config::SIGNATURE_PREFIX)
}

/// None for one that was removed, or says nothing.
fn decode(id: &str, value: &str) -> Option<Signature> {
    let v: Value = serde_json::from_str(value).ok()?;
    let field = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let s = Signature { id: id.to_owned(), name: field("name"), html: field("html"), text: field("text") };
    (!s.text.trim().is_empty() || !s.html.is_empty()).then_some(s)
}

/// By name.
pub fn list(conn: &Connection) -> Result<Vec<Signature>> {
    let prefix = config::SIGNATURE_PREFIX;
    let mut st = conn.prepare_cached("SELECT key, value FROM config WHERE substr(key, 1, ?1) = ?2")?;
    let mut rows = st.query((prefix.len() as i64, prefix))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let (key, value): (String, Option<String>) = (r.get(0)?, r.get(1)?);
        out.extend(decode(&key[prefix.len()..], &value.unwrap_or_default()));
    }
    out.sort_by_cached_key(|s| (s.name.to_lowercase(), s.id.clone()));
    Ok(out)
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<Signature>> {
    let value: Option<String> = conn.one("SELECT value FROM config WHERE key=?1", [key(id)])?;
    Ok(value.and_then(|v| decode(id, &v)))
}

/// Returns its id. The first one becomes the default.
pub fn save(w: &Write<'_>, s: &Signature) -> Result<String> {
    let id = if s.id.is_empty() { uuid::Uuid::new_v4().to_string() } else { s.id.clone() };
    let value = json!({"name": s.name.trim(), "html": s.html, "text": s.text}).to_string();
    preferences::set(w, &key(&id), &value)?;
    if !w.config().is_set(config::SIGNATURE_DEFAULT)? {
        set_default(w, &id)?;
    }
    Ok(id)
}

pub fn remove(w: &Write<'_>, id: &str) -> Result<()> {
    if id.is_empty() {
        return Ok(());
    }
    let was_default = Config::new(w).get(config::SIGNATURE_DEFAULT)? == id;
    preferences::set(w, &key(id), "")?;
    if was_default {
        set_default(w, "")?;
    }
    Ok(())
}

/// None if there is none, or it was removed on another device.
pub fn default(conn: &Connection) -> Result<Option<Signature>> {
    get(conn, &Config::new(conn).get(config::SIGNATURE_DEFAULT)?)
}

/// Empty: none.
pub fn set_default(w: &Write<'_>, id: &str) -> Result<()> {
    preferences::set(w, config::SIGNATURE_DEFAULT, id)
}
