// SPDX-License-Identifier: MPL-2.0
//! Replays other devices' ops, by the rules of ADR 0013: the log decides
//! which op of a merge key wins, a purge is a tombstone, and an op about a
//! message not stored yet waits in the log until it is.

use std::collections::{BTreeMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::Value;

use crate::mail::mailbox::{Query, non_empty};
use crate::mail::{
    ContactOrigin, EncryptionMode, Result, TrashReason, Write, calendar, contacts, organize, preferences, securejoin,
};
use crate::mime::headers::normalize_addr;
use crate::store::oplog::{kind, merge_key};
use crate::store::{Op, config};
use crate::util::hlc::Hlc;
use crate::util::now_ms;
use crate::util::time::DAY_MS;

/// The highest sequence number held of each device's ops, one's own included.
pub type Versions = BTreeMap<String, i64>;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// New to the log.
    pub accepted: usize,
    /// Some were out of sequence, and dropped.
    pub gap: bool,
    /// Something a person can see has changed.
    pub changed: bool,
    /// Messages not stored here yet: the blobs their originals are in.
    pub wanted: Vec<String>,
}

/// Takes ops into the log and does what they say. They must be in sequence
/// per device: one that is held already is skipped, and a gap stops that
/// device's ops until the next exchange.
pub fn apply(w: &Write<'_>, ops: &[Op]) -> Result<Applied> {
    let mut out = Applied::default();
    let mut have = versions(w)?;
    let mut stalled = HashSet::new();
    for o in ops {
        if o.device.is_empty() || o.kind.is_empty() || stalled.contains(&o.device) {
            continue;
        }
        let last = have.get(&o.device).copied().unwrap_or(0);
        if o.seq <= last {
            continue;
        }
        if o.seq != last + 1 {
            stalled.insert(&o.device);
            out.gap = true;
            continue;
        }
        let key = merge_key(&o.kind, &o.payload);
        w.run(
            "INSERT INTO ops(device, seq, hlc, kind, payload, mkey) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            (&o.device, o.seq, o.hlc, &o.kind, Value::Object(o.payload.clone()).to_string(), &key),
        )?;
        have.insert(o.device.clone(), o.seq);
        out.accepted += 1;
        // Nothing, if an op already here outranks it.
        let first = match &key {
            Some(key) => winner(w, key)?.is_some_and(|w| w.device == o.device && w.seq == o.seq),
            None => true,
        };
        if first {
            out.changed |= apply_one(w, o, &mut out.wanted)?;
        }
    }
    Ok(out)
}

/// For a message just stored: does what was already decided about it.
pub(crate) fn replay_for(w: &Write<'_>, message_id: &str) -> Result<()> {
    let mut keys = vec![format!("read:{message_id}"), format!("trash:{message_id}")];
    // Everything from "label:<id>:" up to "label:<id>;", as ';' is next after ':'.
    keys.extend(w.column::<String>(
        "SELECT DISTINCT mkey FROM ops WHERE mkey >= ?1 AND mkey < ?2",
        [format!("label:{message_id}:"), format!("label:{message_id};")],
    )?);
    for key in keys {
        if let Some(o) = winner(w, &key)? {
            apply_one(w, &o, &mut Vec::new())?;
        }
    }
    Ok(())
}

pub fn versions(conn: &Connection) -> Result<Versions> {
    let mut st = conn.prepare_cached("SELECT device, max(seq) FROM ops GROUP BY device")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// What the holder of `have` lacks, oldest first for each device.
pub fn missing(conn: &Connection, have: &Versions, limit: usize) -> Result<Vec<Op>> {
    let mut out = Vec::new();
    for (device, last) in versions(conn)? {
        let from = have.get(&device).copied().unwrap_or(0);
        if last > from && out.len() < limit {
            out.extend(ops_after(conn, &device, from, limit - out.len())?);
        }
    }
    Ok(out)
}

pub(super) fn ops_after(conn: &Connection, device: &str, seq: i64, limit: usize) -> Result<Vec<Op>> {
    let mut st = conn.prepare_cached(
        "SELECT device, seq, hlc, kind, payload FROM ops WHERE device=?1 AND seq>?2 ORDER BY seq LIMIT ?3",
    )?;
    let rows = st.query_map((device, seq, limit as i64), read_op)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The originals of messages other devices stored and this one never got: a
/// device can go away between saying so and handing them over. Ones it no
/// longer keeps are not asked for.
pub(super) fn wanted(conn: &Connection) -> Result<Vec<String>> {
    let days = crate::store::Config::new(conn).get_int(config::RAW_MIME_DAYS)?;
    let since = if days < 0 { 0 } else { now_ms() - days.max(1).saturating_mul(DAY_MS) };
    Ok(conn.column(
        "SELECT DISTINCT o.payload ->> '$.raw' FROM ops o WHERE o.kind='msg.add' AND o.hlc >= ?1
         AND coalesce(o.payload ->> '$.raw', '') != ''
         AND NOT EXISTS (SELECT 1 FROM messages WHERE message_id = o.payload ->> '$.mid')
         AND NOT EXISTS (SELECT 1 FROM tombstones WHERE message_id = o.payload ->> '$.mid')",
        [since.max(0) << 16],
    )?)
}

fn read_op(r: &Row<'_>) -> rusqlite::Result<Op> {
    let payload: String = r.get(4)?;
    Ok(Op {
        device: r.get(0)?,
        seq: r.get(1)?,
        hlc: r.get(2)?,
        kind: r.get(3)?,
        payload: serde_json::from_str(&payload).unwrap_or_default(),
    })
}

fn winner(conn: &Connection, key: &str) -> Result<Option<Op>> {
    let mut st = conn.prepare_cached(
        "SELECT device, seq, hlc, kind, payload FROM ops WHERE mkey=?1 ORDER BY hlc DESC, device DESC LIMIT 1",
    )?;
    Ok(st.query_row([key], read_op).optional()?)
}

/// Whether a newer op of one of these kinds has the same payload key. Taking
/// something out competes with every change to it, not only with its own
/// kind (ADR 0013, amendments of 2026-10-07 and 2026-11-04).
fn outranked(conn: &Connection, o: &Op, kinds: &[&str]) -> Result<bool> {
    for kind in kinds {
        let Some(key) = merge_key(kind, &o.payload) else { continue };
        if winner(conn, &key)?.is_some_and(|w| (w.hlc, &w.device) > (o.hlc, &o.device)) {
            return Ok(true);
        }
    }
    Ok(false)
}

const CONTACT_CHANGES: &[&str] = &[
    kind::ACCEPT,
    kind::CONTACT_EDIT,
    kind::CONTACT_POLICY,
    kind::CONTACT_VERIFY,
    kind::CONTACT_DETAILS,
    kind::CONTACT_TRUST,
];

/// Does what an op says that has won its merge key. Never records it: it is
/// in the log. True if something visible may have changed.
fn apply_one(w: &Write<'_>, o: &Op, wanted: &mut Vec<String>) -> Result<bool> {
    let s = |field: &str| o.payload.get(field).and_then(Value::as_str).unwrap_or_default();
    let at = Hlc::physical_ms(o.hlc);
    let mid = s("mid");
    let local = || w.one::<i64>("SELECT id FROM messages WHERE message_id=?1", [mid]);

    match o.kind.as_str() {
        kind::MESSAGE_ADDED => {
            let gone = w.has("SELECT 1 FROM tombstones WHERE message_id=?1", [mid])?;
            if !gone && !s("raw").is_empty() && local()?.is_none() {
                wanted.push(s("raw").to_owned());
            }
            return Ok(false);
        }
        kind::PURGE => {
            w.run("INSERT OR IGNORE INTO tombstones(message_id, purged_at) VALUES(?1, ?2)", (mid, at))?;
            let Some(id) = local()? else { return Ok(false) };
            organize::destroy(w, id)?;
        }
        kind::READ_STATE | kind::TRASH | kind::RESTORE | kind::LABEL_ADD | kind::LABEL_REMOVE => {
            let Some(id) = local()? else { return Ok(false) }; // until it is here
            apply_to_message(w, o, id, s("label"), at)?;
        }
        kind::LABEL_DEFINE => {
            label_named(w, s("name"))?;
            w.run("UPDATE labels SET color=?1 WHERE name_norm=?2 AND system=0", [s("color"), &norm(s("name"))])?;
        }
        kind::LABEL_RENAME => return rename_label(w, s("name"), s("to"), s("color")),
        kind::LABEL_DELETE => {
            w.run("DELETE FROM labels WHERE name_norm=?1 AND system=0", [norm(s("name"))])?;
        }
        k if CONTACT_CHANGES.contains(&k) => {
            if outranked(w, o, &[kind::CONTACT_REMOVE])? {
                return Ok(false); // taken out of the book since
            }
            apply_to_contact(w, o, s("addr"))?;
        }
        kind::CONTACT_REMOVE => {
            if outranked(w, o, CONTACT_CHANGES)? {
                return Ok(false); // changed since: still in the book
            }
            w.run("DELETE FROM contacts WHERE addr=?1", [normalize_addr(s("addr"))])?;
        }
        kind::BLOCK => {
            let p = s("pattern");
            w.run("INSERT OR IGNORE INTO blocklist(pattern_norm, pattern, created_at) VALUES(?1, ?1, ?2)", (p, at))?;
        }
        kind::UNBLOCK => {
            w.run("DELETE FROM blocklist WHERE pattern_norm=?1", [s("pattern")])?;
        }
        kind::SECURE_JOIN_INVITE => securejoin::apply_invite(w, &o.payload)?,
        kind::SECURE_JOIN_JOIN => securejoin::apply_join(w, &o.payload)?,
        kind::DEVICE_PAIR | kind::DEVICE_UNPAIR => {
            // A device is never told about itself: it knows it is paired, and
            // learns that it was removed by being refused.
            let device = s("device");
            if device.is_empty() || device == w.ops.device_id() {
                return Ok(false);
            }
            if o.kind == kind::DEVICE_UNPAIR {
                super::devices::forget(w, device)?;
            } else {
                super::devices::remember(w, device, s("name"), non_empty(s("node")))?;
            }
        }
        kind::CALENDAR_EVENT => {
            return Ok(!outranked(w, o, &[kind::CALENDAR_REMOVE])? && calendar::apply_event(w, &o.payload)?);
        }
        kind::CALENDAR_REMOVE => {
            if outranked(w, o, &[kind::CALENDAR_EVENT])? {
                return Ok(false);
            }
            calendar::apply_remove(w, s("uid"))?;
        }
        kind::SERVER_ACK => {
            w.run("INSERT OR IGNORE INTO server_acks(remote_key, device) VALUES(?1, ?2)", [s("key"), &o.device])?;
            return Ok(false);
        }
        kind::SETTING => {
            if !preferences::is_synced(s("key")) {
                tracing::warn!("ignoring a setting from another device that is not shared: {}", s("key"));
                return Ok(false);
            }
            preferences::apply(w, s("key"), s("value"))?;
        }
        // A learned key arrives with the message that taught it, and is
        // learned here the same way.
        _ => return Ok(false),
    }
    Ok(true)
}

fn apply_to_message(w: &Write<'_>, o: &Op, id: i64, label: &str, at: i64) -> Result<()> {
    match o.kind.as_str() {
        kind::READ_STATE => {
            let read = o.payload.get("read").and_then(Value::as_bool).unwrap_or(false);
            w.run("UPDATE messages SET unread=?1 WHERE id=?2", (!read, id))?;
            // A disappearing message's time runs from when it was read,
            // whichever device it was read on.
            if read {
                organize::start_timer(w, id, at)?;
            }
        }
        kind::TRASH => {
            let days = w.config().get_int(config::TRASH_PURGE_DAYS)?.max(0);
            let reason = o.payload.get("reason").and_then(Value::as_i64);
            w.run(
                "INSERT OR IGNORE INTO trashed(msg_id, trashed_at, purge_at, reason) VALUES(?1, ?2, ?3, ?4)",
                (id, at, at.saturating_add(days.saturating_mul(DAY_MS)), reason.unwrap_or(TrashReason::User as i64)),
            )?;
        }
        kind::RESTORE => {
            w.run("DELETE FROM trashed WHERE msg_id=?1", [id])?;
            w.run("DELETE FROM held WHERE msg_id=?1", [id])?;
        }
        kind::LABEL_ADD => {
            if let Some(label) = label_named(w, label)? {
                w.run("INSERT OR IGNORE INTO msg_labels(msg_id, label_id) VALUES(?1, ?2)", [id, label])?;
            }
        }
        _ => {
            w.run(
                "DELETE FROM msg_labels WHERE msg_id=?1 AND label_id=(SELECT id FROM labels WHERE name_norm=?2)",
                (id, norm(label)),
            )?;
        }
    }
    Ok(())
}

fn apply_to_contact(w: &Write<'_>, o: &Op, addr: &str) -> Result<()> {
    let s = |field: &str| o.payload.get(field).and_then(Value::as_str).unwrap_or_default();
    match o.kind.as_str() {
        kind::CONTACT_DETAILS => return contacts::apply_details(w, addr, &o.payload),
        kind::CONTACT_TRUST => {
            return contacts::apply_trust(w, addr, o.payload.get("trust").and_then(Value::as_bool));
        }
        _ => {}
    }
    let Some(id) = contacts::touch(w, addr, "", ContactOrigin::Manual)? else { return Ok(()) };
    match o.kind.as_str() {
        kind::CONTACT_EDIT => {
            w.run("UPDATE contacts SET name=?1 WHERE id=?2", (s("name").trim(), id))?;
        }
        kind::CONTACT_POLICY => {
            let mode = o.payload.get("mode").and_then(Value::as_i64);
            if let Some(mode) = mode.and_then(EncryptionMode::from_repr) {
                w.run("INSERT OR REPLACE INTO contact_policy(contact_id, encryption_mode) VALUES(?1, ?2)", (id, mode))?;
            } else {
                w.run("DELETE FROM contact_policy WHERE contact_id=?1", [id])?;
            }
        }
        kind::CONTACT_VERIFY => {
            w.run("UPDATE contacts SET fingerprint=?1, verified=1 WHERE id=?2", (s("fpr"), id))?;
            organize::release_held(w, addr)?;
        }
        _ => {
            organize::release_held(w, addr)?;
        }
    }
    Ok(())
}

fn norm(label: &str) -> String {
    label.trim().to_lowercase()
}

/// The label of that name, made if there is none. None without a name.
fn label_named(w: &Write<'_>, name: &str) -> Result<Option<i64>> {
    if name.trim().is_empty() {
        return Ok(None);
    }
    w.run("INSERT OR IGNORE INTO labels(name, name_norm) VALUES(?1, ?2)", [name.trim(), &norm(name)])?;
    Ok(w.one("SELECT id FROM labels WHERE name_norm=?1", [norm(name)])?)
}

fn rename_label(w: &Write<'_>, from: &str, to: &str, color: &str) -> Result<bool> {
    let (from, to, to_norm) = (norm(from), to.trim(), norm(to));
    if to.is_empty() {
        return Ok(false);
    }
    if from != to_norm && w.has("SELECT 1 FROM labels WHERE name_norm=?1", [&to_norm])? {
        // The new name was given to another label here: they become one.
        w.run(
            "INSERT OR IGNORE INTO msg_labels(msg_id, label_id)
             SELECT ml.msg_id, (SELECT id FROM labels WHERE name_norm=?2) FROM msg_labels ml
             JOIN labels l ON l.id = ml.label_id WHERE l.name_norm=?1 AND l.system=0",
            [&from, &to_norm],
        )?;
        w.run("DELETE FROM labels WHERE name_norm=?1 AND system=0", [&from])?;
    } else {
        w.run(
            "UPDATE labels SET name=?1, name_norm=?2, color=?3 WHERE name_norm=?4 AND system=0",
            [to, &to_norm, color, &from],
        )?;
    }
    Ok(true)
}
