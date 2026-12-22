// SPDX-License-Identifier: MPL-2.0
//! Everything that moves mail between tags, the person's labels, and the
//! housekeeping that enforces deadlines. Trash is the only place that
//! destroys mail on a timer; every other route out of view goes through it.

use rusqlite::Connection;

use super::mailbox::{Mailbox, Query, Result, Write};
use super::{ContactOrigin, Label, TrashReason, contacts, receipts, securejoin};
use crate::mime::headers::normalize_addr;
use crate::payload;
use crate::store::oplog::kind;
use crate::store::{BlobStore, config};
use crate::util::now_ms;
use crate::util::time::DAY_MS;

pub(super) fn message_id(conn: &Connection, id: i64) -> Result<String> {
    Ok(conn.one("SELECT message_id FROM messages WHERE id=?1", [id])?.unwrap_or_default())
}

/// Reading starts a disappearing message's timer and sends a read receipt if
/// one is due (ADR 0022).
pub fn mark_read(w: &mut Write<'_>, id: i64, read: bool) -> Result<()> {
    if w.run("UPDATE messages SET unread=?1 WHERE id=?2 AND unread!=?1", (!read, id))? == 0 {
        return Ok(());
    }
    w.record(kind::READ_STATE, &payload! {"mid": message_id(w, id)?, "read": read})?;
    if read {
        start_timer(w, id, now_ms())?;
        // A receipt that cannot be made must not keep the message unread.
        w.attempt("read receipt", |w| receipts::send_if_due(w, id))?;
    }
    Ok(())
}

/// Disappearing mail goes a while after it was first read, on whichever
/// device; marking it unread again does not stop that.
pub fn start_timer(w: &Write<'_>, id: i64, read_at: i64) -> Result<()> {
    w.run(
        "UPDATE messages SET expires_at = ?2 + ephemeral_seconds * 1000
         WHERE id=?1 AND ephemeral_seconds > 0 AND expires_at IS NULL",
        [id, read_at],
    )?;
    Ok(())
}

/// Moves disappearing mail whose time has come to Trash. Returns how many.
pub fn expire_due(w: &Write<'_>, now: i64) -> Result<usize> {
    let due: Vec<i64> = w.column(
        "SELECT id FROM messages WHERE expires_at IS NOT NULL AND expires_at <= ?1
         AND id NOT IN (SELECT msg_id FROM trashed)",
        [now],
    )?;
    for id in &due {
        trash(w, *id, TrashReason::Expired)?;
    }
    Ok(due.len())
}

/// When the next one goes.
pub fn next_expiry(conn: &Connection) -> Result<Option<i64>> {
    let next = conn.one::<Option<i64>>(
        "SELECT min(expires_at) FROM messages WHERE expires_at IS NOT NULL AND id NOT IN (SELECT msg_id FROM trashed)",
        [],
    )?;
    Ok(next.flatten())
}

pub fn trash(w: &Write<'_>, id: i64, reason: TrashReason) -> Result<()> {
    let (now, days) = (now_ms(), w.config().get_int(config::TRASH_PURGE_DAYS)?.max(0));
    let new = w.run(
        "INSERT OR IGNORE INTO trashed(msg_id, trashed_at, purge_at, reason) VALUES(?1, ?2, ?3, ?4)",
        (id, now, now.saturating_add(days.saturating_mul(DAY_MS)), reason),
    )?;
    if new > 0 && !reason.is_derived() {
        w.record(kind::TRASH, &payload! {"mid": message_id(w, id)?, "reason": reason as i64})?;
    }
    Ok(())
}

/// Out of Trash or Unverified.
pub fn restore(w: &Write<'_>, id: i64) -> Result<()> {
    let reason = w.one("SELECT reason FROM trashed WHERE msg_id=?1", [id])?;
    w.run("DELETE FROM trashed WHERE msg_id=?1", [id])?;
    // Restoring mail that was swept out of Unverified accepts its sender;
    // otherwise it would be swept straight back.
    if reason == Some(TrashReason::Unaccepted)
        && let Some(from) = w.one::<String>("SELECT from_addr FROM messages WHERE id=?1", [id])?
    {
        accept(w, &from)?;
    }
    w.run("DELETE FROM held WHERE msg_id=?1", [id])?;
    w.record(kind::RESTORE, &payload! {"mid": message_id(w, id)?})
}

/// Destroys now. A tombstone keeps other devices and the server from
/// bringing it back.
pub fn purge(w: &Write<'_>, id: i64) -> Result<()> {
    let mid = message_id(w, id)?;
    if mid.is_empty() {
        return Ok(());
    }
    w.record(kind::PURGE, &payload! {"mid": mid})?;
    w.run("INSERT OR IGNORE INTO tombstones(message_id, purged_at) VALUES(?1, ?2)", (mid, now_ms()))?;
    destroy(w, id)
}

pub(crate) fn destroy(w: &Write<'_>, id: i64) -> Result<()> {
    w.run("DELETE FROM msg_fts WHERE rowid=?1", [id])?;
    w.run("DELETE FROM messages WHERE id=?1", [id])?;
    Ok(())
}

pub fn empty_trash(w: &Write<'_>) -> Result<usize> {
    let ids: Vec<i64> = w.column("SELECT msg_id FROM trashed", [])?;
    for id in &ids {
        purge(w, *id)?;
    }
    Ok(ids.len())
}

/// Into Unverified.
pub(super) fn hold(w: &Write<'_>, id: i64) -> Result<()> {
    w.run("INSERT OR IGNORE INTO held(msg_id, held_at) VALUES(?1, ?2)", (id, now_ms()))?;
    Ok(())
}

/// Accepts a sender: they join the address book and their held mail is
/// released. Returns how much there was.
pub fn accept(w: &Write<'_>, addr: &str) -> Result<usize> {
    contacts::touch(w, addr, "", ContactOrigin::Manual)?;
    w.record(kind::ACCEPT, &payload! {"addr": normalize_addr(addr)})?;
    release_held(w, addr)
}

pub(crate) fn release_held(w: &Write<'_>, addr: &str) -> Result<usize> {
    Ok(w.run(
        "DELETE FROM held WHERE msg_id IN (SELECT id FROM messages WHERE lower(from_addr)=?1)",
        [normalize_addr(addr)],
    )?)
}

/// The person's own, with how many messages each has.
pub fn labels(conn: &Connection) -> Result<Vec<Label>> {
    let mut st = conn.prepare_cached(
        "SELECT l.id, l.name, l.color, (SELECT count(*) FROM msg_labels ml WHERE ml.label_id = l.id
         AND ml.msg_id NOT IN (SELECT msg_id FROM trashed)) FROM labels l WHERE l.system = 0 ORDER BY l.name_norm",
    )?;
    let rows =
        st.query_map([], |r| Ok(Label { id: r.get(0)?, name: r.get(1)?, color: r.get(2)?, count: r.get(3)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Returns the one of that name if there is one. None without a name.
pub fn create_label(w: &Write<'_>, name: &str, color: &str) -> Result<Option<i64>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    let norm = name.to_lowercase();
    if let Some(id) = w.one("SELECT id FROM labels WHERE name_norm=?1", [&norm])? {
        return Ok(Some(id));
    }
    w.run("INSERT INTO labels(name, name_norm, color) VALUES(?1, ?2, ?3)", [name, &norm, color])?;
    let id = w.last_insert_rowid();
    w.record(kind::LABEL_DEFINE, &payload! {"name": name, "color": color})?;
    Ok(Some(id))
}

/// False if there is no such label, or another has that name.
pub fn rename_label(w: &Write<'_>, id: i64, name: &str, color: &str) -> Result<bool> {
    let (name, norm) = (name.trim(), name.trim().to_lowercase());
    let old: Option<String> = w.one("SELECT name FROM labels WHERE id=?1 AND system=0", [id])?;
    let Some(old) = old.filter(|_| !name.is_empty()) else { return Ok(false) };
    if w.has("SELECT 1 FROM labels WHERE name_norm=?1 AND id!=?2", (&norm, id))? {
        return Ok(false);
    }
    w.run("UPDATE labels SET name=?1, name_norm=?2, color=?3 WHERE id=?4", (name, norm, color, id))?;
    w.record(kind::LABEL_RENAME, &payload! {"name": old, "to": name, "color": color})?;
    Ok(true)
}

pub fn delete_label(w: &Write<'_>, id: i64) -> Result<bool> {
    let name: Option<String> = w.one("SELECT name FROM labels WHERE id=?1 AND system=0", [id])?;
    let Some(name) = name else { return Ok(false) };
    w.run("DELETE FROM labels WHERE id=?1", [id])?;
    w.record(kind::LABEL_DELETE, &payload! {"name": name})?;
    Ok(true)
}

pub fn set_label(w: &Write<'_>, id: i64, label: i64, on: bool) -> Result<()> {
    let Some(name) = w.one::<String>("SELECT name FROM labels WHERE id=?1", [label])? else { return Ok(()) };
    let sql = if on {
        "INSERT OR IGNORE INTO msg_labels(msg_id, label_id) VALUES(?1, ?2)"
    } else {
        "DELETE FROM msg_labels WHERE msg_id=?1 AND label_id=?2"
    };
    if w.run(sql, [id, label])? > 0 {
        let kind = if on { kind::LABEL_ADD } else { kind::LABEL_REMOVE };
        w.record(kind, &payload! {"mid": message_id(w, id)?, "label": name})?;
    }
    Ok(())
}

pub fn archive(w: &Write<'_>, id: i64, archived: bool) -> Result<()> {
    let label = w.one("SELECT id FROM labels WHERE name_norm='archive' AND system=1", [])?;
    label.map_or(Ok(()), |label| set_label(w, id, label, archived))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Housekeeping {
    pub purged: usize,
    /// Out of Unverified, into Trash.
    pub swept: usize,
    /// Originals no longer kept.
    pub raw_expired: usize,
    pub blobs_removed: usize,
    /// SecureJoin handshakes given up.
    pub joins_expired: usize,
    /// Disappearing messages moved to Trash.
    pub expired: usize,
}

/// Enforces every deadline that has passed.
pub fn housekeeping(m: &mut Mailbox) -> Result<Housekeeping> {
    let now = now_ms();
    let mut r = m.write(|w| {
        let mut r = Housekeeping { expired: expire_due(w, now)?, ..Default::default() };
        // The deadline is worked out from the setting now, not stored, so
        // changing the setting applies to mail already waiting. 0 never sweeps.
        let days = w.config().get_int(config::UNVERIFIED_TRASH_DAYS)?;
        if days > 0 {
            let due: Vec<i64> = w.column(
                "SELECT msg_id FROM held WHERE held_at <= ?1 AND msg_id NOT IN (SELECT msg_id FROM trashed)",
                [now.saturating_sub(days.saturating_mul(DAY_MS))],
            )?;
            for id in &due {
                trash(w, *id, TrashReason::Unaccepted)?;
            }
            r.swept = due.len();
        }
        let purgeable: Vec<i64> = w.column("SELECT msg_id FROM trashed WHERE purge_at <= ?1", [now])?;
        for id in &purgeable {
            purge(w, *id)?;
        }
        r.purged = purgeable.len();
        r.raw_expired = w.run(
            "UPDATE messages SET raw_blob=NULL, raw_expires_at=NULL WHERE raw_blob IS NOT NULL AND raw_expires_at <= ?1",
            [now],
        )?;
        r.joins_expired = securejoin::expire(w, now)?;
        w.run("DELETE FROM threads WHERE id NOT IN (SELECT thread_id FROM messages WHERE thread_id IS NOT NULL)", [])?;
        Ok(r)
    })?;
    r.blobs_removed = m.blobs.collect_garbage(&BlobStore::referenced(&m.db)?)?;
    if r != Housekeeping::default() {
        tracing::info!(?r, "housekeeping");
    }
    Ok(r)
}
