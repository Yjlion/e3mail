// SPDX-License-Identifier: MPL-2.0
//! Reading the mailbox: lists, counts, conversations and whole messages.

use rusqlite::types::ToSql;
use rusqlite::{Connection, OptionalExtension, Row};

use super::mailbox::{Query, Result, Write};
use super::{AttachmentInfo, Detail, Label, Receipt, RecipientKind, SendEncryption, Summary, Tag, Trashed};
use crate::mime::Address;
use crate::mime::html::sanitize_html;

/// What a list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub tag: Tag,
    /// A label of the person's, in place of the tag.
    pub label: Option<i64>,
    /// Words that must all be there, each at least in part.
    pub text: String,
    pub limit: usize,
}

impl Default for Filter {
    fn default() -> Self {
        Self { tag: Tag::Inbox, label: None, text: String::new(), limit: 500 }
    }
}

impl From<Tag> for Filter {
    fn from(tag: Tag) -> Self {
        Self { tag, ..Self::default() }
    }
}

const NOT_TRASHED: &str = "m.id NOT IN (SELECT msg_id FROM trashed)";
const NOT_HELD: &str = "m.id NOT IN (SELECT msg_id FROM held)";
const ARCHIVED: &str = "m.id IN (SELECT ml.msg_id FROM msg_labels ml JOIN labels l ON l.id = ml.label_id
    WHERE l.system = 1 AND l.name_norm = 'archive')";
/// Sent mail with our own address among its recipients: it was delivered to
/// us too, so it belongs in the Inbox as well (ADR 0007 amendment).
const SENT_TO_SELF: &str = "(m.direction = 1 AND m.state = 12 AND m.id IN (SELECT r.msg_id FROM recipients r
    WHERE lower(r.addr) = (SELECT lower(trim(value)) FROM config WHERE key = 'addr')))";

fn tag_clause(tag: Tag) -> String {
    match tag {
        Tag::Inbox => {
            format!("(m.direction = 0 OR {SENT_TO_SELF}) AND {NOT_TRASHED} AND {NOT_HELD} AND NOT {ARCHIVED}")
        }
        Tag::Unverified => format!("m.id IN (SELECT msg_id FROM held) AND {NOT_TRASHED}"),
        Tag::Sent => format!("m.direction = 1 AND m.state IN (11, 12, 13) AND {NOT_TRASHED}"),
        Tag::Drafts => format!("m.direction = 1 AND m.state = 10 AND {NOT_TRASHED}"),
        Tag::Archive => format!("{ARCHIVED} AND {NOT_TRASHED}"),
        Tag::Trash => "m.id IN (SELECT msg_id FROM trashed)".into(),
        // Everything not thrown away and not waiting on a stranger.
        Tag::All => format!("{NOT_TRASHED} AND {NOT_HELD} AND NOT (m.direction = 1 AND m.state = 10)"),
    }
}

/// Whether a message shows under `tag`.
pub(super) fn is_in(conn: &Connection, id: i64, tag: Tag) -> Result<bool> {
    Ok(conn.has(&format!("SELECT 1 FROM messages m WHERE m.id=?1 AND {}", tag_clause(tag)), [id])?)
}

/// Each word as a quoted prefix, so nothing typed is ever FTS syntax. A word
/// without a letter or digit is not in the index and would match nothing.
fn fts_query(text: &str) -> Option<String> {
    let words = text.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric));
    let terms: Vec<String> = words.map(|w| format!("\"{}\"*", w.replace('"', "\"\""))).collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

const SUMMARY: &str =
    "SELECT m.id, coalesce(m.thread_id, 0), m.direction, m.state, m.from_name, m.from_addr, m.subject,
    m.preview, m.date, m.unread, m.encrypted, coalesce(m.signed_fpr, '') != '', m.verified, m.importance,
    m.has_attachments, m.decrypt_error IS NOT NULL";

fn summary(r: &Row<'_>) -> rusqlite::Result<Summary> {
    Ok(Summary {
        id: r.get(0)?,
        thread_id: r.get(1)?,
        direction: r.get(2)?,
        state: r.get(3)?,
        from: Address { name: r.get(4)?, addr: r.get(5)? },
        to: Vec::new(),
        subject: r.get(6)?,
        preview: r.get(7)?,
        date: r.get(8)?,
        unread: r.get(9)?,
        encrypted: r.get(10)?,
        signed_by_sender: r.get(11)?,
        verified: r.get(12)?,
        importance: r.get(13)?,
        has_attachments: r.get(14)?,
        undecryptable: r.get(15)?,
        labels: Vec::new(),
    })
}

fn recipients(conn: &Connection, msg: i64, kind: RecipientKind) -> Result<Vec<Address>> {
    let mut st = conn.prepare_cached("SELECT name, addr FROM recipients WHERE msg_id=?1 AND kind=?2 ORDER BY idx")?;
    let rows = st.query_map((msg, kind), |r| Ok(Address { name: r.get(0)?, addr: r.get(1)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn complete(conn: &Connection, s: &mut Summary) -> Result<()> {
    s.to = recipients(conn, s.id, RecipientKind::To)?;
    let mut st = conn.prepare_cached(
        "SELECT l.id, l.name, l.color FROM msg_labels ml JOIN labels l ON l.id = ml.label_id
         WHERE ml.msg_id=?1 AND l.system=0 ORDER BY l.name_norm",
    )?;
    let rows = st.query_map([s.id], |r| Ok(Label { id: r.get(0)?, name: r.get(1)?, color: r.get(2)?, count: 0 }))?;
    s.labels = rows.collect::<Result<_, _>>()?;
    Ok(())
}

/// Newest first.
pub fn list(conn: &Connection, filter: &Filter) -> Result<Vec<Summary>> {
    let limit = filter.limit as i64;
    let mut params: Vec<&dyn ToSql> = vec![&limit];
    let mut clause = match &filter.label {
        Some(label) => {
            params.push(label);
            format!("m.id IN (SELECT msg_id FROM msg_labels WHERE label_id = ?2) AND {NOT_TRASHED}")
        }
        None => tag_clause(filter.tag),
    };
    let fts = fts_query(&filter.text);
    if let Some(fts) = &fts {
        params.push(fts);
        clause += &format!(" AND m.id IN (SELECT rowid FROM msg_fts WHERE msg_fts MATCH ?{})", params.len());
    } else if !filter.text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let sql =
        format!("{SUMMARY} FROM messages m WHERE m.hidden = 0 AND {clause} ORDER BY m.date DESC, m.id DESC LIMIT ?1");
    let mut out: Vec<Summary> = conn.prepare_cached(&sql)?.query_map(&*params, summary)?.collect::<Result<_, _>>()?;
    for s in &mut out {
        complete(conn, s)?;
    }
    Ok(out)
}

pub fn count(conn: &Connection, tag: Tag, unread_only: bool) -> Result<usize> {
    let unread = if unread_only { " AND m.unread = 1" } else { "" };
    let sql = format!("SELECT count(*) FROM messages m WHERE m.hidden = 0 AND {}{unread}", tag_clause(tag));
    Ok(conn.one::<i64>(&sql, [])?.unwrap_or(0) as usize)
}

pub fn detail(conn: &Connection, id: i64) -> Result<Option<Detail>> {
    let sql = format!(
        "{SUMMARY}, m.message_id, coalesce(m.in_reply_to, ''), coalesce(m.reply_to, ''), m.body_text, m.body_html,
         m.raw_blob IS NOT NULL, m.raw_expires_at, m.send_encryption, coalesce(m.mdn_to, ''),
         coalesce(m.ephemeral_seconds, 0), m.expires_at, coalesce(m.structured, ''), coalesce(m.calendar, ''),
         coalesce(m.cal_uid, ''), coalesce(m.cal_method, ''), m.decrypt_error,
         (SELECT held_at FROM held WHERE msg_id = m.id), {ARCHIVED}
         FROM messages m WHERE m.id=?1"
    );
    let read = |r: &Row<'_>| {
        let html = r.get::<_, Option<String>>(20)?.map(|h| sanitize_html(&h)).unwrap_or_default();
        Ok(Detail {
            summary: summary(r)?,
            message_id: r.get(16)?,
            in_reply_to: r.get(17)?,
            reply_to: r.get(18)?,
            body_text: r.get(19)?,
            body_html: html.html,
            remote_blocked: html.remote_blocked,
            raw_available: r.get(21)?,
            raw_expires_at: r.get(22)?,
            send_encryption: r.get::<_, Option<SendEncryption>>(23)?.unwrap_or_default(),
            receipt_to: r.get(24)?,
            ephemeral_seconds: r.get(25)?,
            expires_at: r.get(26)?,
            structured: r.get(27)?,
            calendar: r.get(28)?,
            cal_uid: r.get(29)?,
            cal_method: r.get(30)?,
            decrypt_error: r.get(31)?,
            held_at: r.get(32)?,
            archived: r.get(33)?,
            ..Default::default()
        })
    };
    let Some(mut d) = conn.prepare_cached(&sql)?.query_row([id], read).optional()? else { return Ok(None) };
    complete(conn, &mut d.summary)?;
    d.cc = recipients(conn, id, RecipientKind::Cc)?;
    d.bcc = recipients(conn, id, RecipientKind::Bcc)?;
    d.references = references(conn, id)?;
    d.undelivered = conn.column("SELECT addr FROM undelivered WHERE msg_id=?1 ORDER BY addr", [id])?;
    d.read_by = conn
        .prepare_cached("SELECT addr, at FROM receipts WHERE msg_id=?1 ORDER BY at")?
        .query_map([id], |r| Ok(Receipt { addr: r.get(0)?, at: r.get(1)? }))?
        .collect::<Result<_, _>>()?;
    d.attachments = conn
        .prepare_cached(
            "SELECT id, filename, mime_type, size, blob, coalesce(content_id, '') FROM attachments
             WHERE msg_id=?1 ORDER BY idx",
        )?
        .query_map([id], |r| {
            Ok(AttachmentInfo {
                id: r.get(0)?,
                filename: r.get(1)?,
                mime_type: r.get(2)?,
                size: r.get(3)?,
                blob: r.get(4)?,
                content_id: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    d.trashed = conn
        .prepare_cached("SELECT reason, purge_at FROM trashed WHERE msg_id=?1")?
        .query_row([id], |r| Ok(Trashed { reason: r.get(0)?, purge_at: r.get(1)? }))
        .optional()?;
    Ok(Some(d))
}

pub(super) fn references(conn: &Connection, id: i64) -> Result<Vec<String>> {
    Ok(conn.column("SELECT ref FROM msg_refs WHERE msg_id=?1 ORDER BY idx", [id])?)
}

/// The conversation a message is in, oldest first. Trashed messages show only
/// in the conversation of one that is in Trash itself.
pub fn thread(conn: &Connection, id: i64) -> Result<Vec<i64>> {
    let ids = conn.column(
        "SELECT m.id FROM messages m WHERE m.thread_id = (SELECT thread_id FROM messages WHERE id=?1)
         AND m.hidden = 0
         AND (EXISTS(SELECT 1 FROM trashed WHERE msg_id=?1) OR m.id NOT IN (SELECT msg_id FROM trashed))
         AND (m.id = ?1 OR NOT (m.direction = 1 AND m.state = 10))
         ORDER BY m.date, m.id",
        [id],
    )?;
    Ok(if ids.is_empty() { vec![id] } else { ids })
}

/// Makes a message findable, or up to date after a change.
pub(super) fn index(w: &Write<'_>, id: i64) -> Result<()> {
    w.run("DELETE FROM msg_fts WHERE rowid=?1", [id])?;
    w.run(
        "INSERT INTO msg_fts(rowid, subject, body, people)
         SELECT id, subject, body_text, from_name || ' ' || from_addr || ' ' ||
         coalesce((SELECT group_concat(name || ' ' || addr, ' ') FROM recipients WHERE msg_id=?1), '')
         FROM messages WHERE id=?1",
        [id],
    )?;
    Ok(())
}
