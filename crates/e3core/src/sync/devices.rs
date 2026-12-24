// SPDX-License-Identifier: MPL-2.0
//! The other devices of this account. None is the ordinary case.

use rusqlite::{Connection, OptionalExtension};

use super::Versions;
use crate::mail::mailbox::Query;
use crate::mail::{Result, Write};
use crate::payload;
use crate::store::config;
use crate::store::oplog::kind;
use crate::util::now_ms;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub paired_at: i64,
    pub last_seen: Option<i64>,
    /// Its Iroh endpoint, which is its public key.
    pub node: Option<String>,
    /// Where it was last reached.
    pub addr: Option<String>,
}

/// Just after pairing the other side may not know this device yet, so only a
/// refusal by a device paired longer ago means that it was removed.
const SETTLED_MS: i64 = 10 * 60 * 1000;

pub fn list(conn: &Connection) -> Result<Vec<Device>> {
    let mut st = conn
        .prepare_cached("SELECT id, name, paired_at, last_seen, node_id, addr FROM devices ORDER BY paired_at, id")?;
    let rows = st.query_map([], |r| {
        Ok(Device {
            id: r.get(0)?,
            name: r.get(1)?,
            paired_at: r.get(2)?,
            last_seen: r.get(3)?,
            node: r.get(4)?,
            addr: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn is_paired(conn: &Connection, device: &str) -> Result<bool> {
    Ok(conn.has("SELECT 1 FROM devices WHERE id=?1", [device])?)
}

/// Which device an endpoint belongs to, if it is one of ours.
pub fn by_node(conn: &Connection, node: &str) -> Result<Option<String>> {
    Ok(conn.one("SELECT id FROM devices WHERE node_id=?1", [node])?)
}

/// Pairs a device, and tells the others.
pub fn pair(w: &Write<'_>, device: &str, name: &str, node: Option<&str>) -> Result<()> {
    remember(w, device, name, node)?;
    w.record(kind::DEVICE_PAIR, &payload! {"device": device, "name": name, "node": node.unwrap_or_default()})
}

/// Removes a device from the account, on every device.
pub fn unpair(w: &Write<'_>, device: &str) -> Result<()> {
    forget(w, device)?;
    w.record(kind::DEVICE_UNPAIR, &payload! {"device": device})
}

/// Without telling the others.
pub(crate) fn remember(w: &Write<'_>, device: &str, name: &str, node: Option<&str>) -> Result<()> {
    // An endpoint is one device: whoever had it before was set up anew.
    w.run("DELETE FROM devices WHERE node_id=?1 AND id!=?2", (node, device))?;
    w.run(
        "INSERT INTO devices(id, name, paired_at, node_id) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name, node_id=excluded.node_id",
        (device, name, now_ms(), node),
    )?;
    Ok(())
}

pub(crate) fn forget(w: &Write<'_>, device: &str) -> Result<()> {
    w.run("DELETE FROM devices WHERE id=?1", [device])?;
    Ok(())
}

/// A device refused this one: it was removed from the account while it was
/// away. From then on it waits for nobody's acknowledgement and mails nobody
/// its changes. Not an op: the other devices still have each other. Returns
/// whether it was so, and keeps the name of who said it for the person.
pub fn refused_by(w: &Write<'_>, device: &str) -> Result<bool> {
    let known: Option<(i64, String)> = w
        .prepare_cached("SELECT paired_at, name FROM devices WHERE id=?1")?
        .query_row([device], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((_, name)) = known.filter(|(at, _)| now_ms() - at >= SETTLED_MS) else { return Ok(false) };
    forget(w, device)?;
    w.config().set(config::P2PREMOVED_BY, &name)?;
    Ok(true)
}

/// What a device last said it holds.
pub fn holds(conn: &Connection, device: &str) -> Result<Versions> {
    let json: Option<Option<String>> = conn.one("SELECT have_json FROM devices WHERE id=?1", [device])?;
    Ok(json.flatten().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
}

pub(super) fn set_holds(w: &Write<'_>, device: &str, have: &Versions) -> Result<()> {
    let json = serde_json::to_string(have).map_err(crate::store::Error::from)?;
    w.run("UPDATE devices SET have_json=?1 WHERE id=?2", [&json, device])?;
    Ok(())
}
