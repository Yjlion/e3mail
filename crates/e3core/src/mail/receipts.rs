// SPDX-License-Identifier: MPL-2.0
//! Read receipts (RFC 8098, ADR 0022): sent only to people who are trusted,
//! and only if the person allows it.

use rusqlite::OptionalExtension;

use super::mailbox::{Query, Result, Write};
use super::{Direction, compose, contacts};
use crate::mime::headers::{normalize_addr, parse_address_list, parse_message_ids};
use crate::mime::{HeaderList, Part, parse};
use crate::payload;
use crate::store::config;
use crate::store::oplog::{kind, merge_key};

/// The report itself, or the one under the wrapper an encrypted one has.
fn find<'p, 'a>(p: &'p Part<'a>, depth: usize) -> Option<&'p Part<'a>> {
    if p.mime_type == "multipart/report" && p.type_param("report-type").eq_ignore_ascii_case("disposition-notification")
    {
        return Some(p);
    }
    p.children.iter().filter(|_| depth < 3).find_map(|c| find(c, depth + 1))
}

/// Where the sender asked a receipt to go, or empty.
pub(super) fn requested_by(headers: &HeaderList) -> String {
    let names = ["Disposition-Notification-To", "Chat-Disposition-Notification-To"];
    let value = names.map(|n| headers.raw(n)).into_iter().find(|v| !v.is_empty());
    let list = parse_address_list(value.unwrap_or_default());
    list.into_iter().next().map(|a| a.addr).unwrap_or_default()
}

/// Queues a receipt for a message just read, if its sender asked for one and
/// gets one. Returns whether it did.
pub(super) fn send_if_due(w: &mut Write<'_>, id: i64) -> Result<bool> {
    let asked = w
        .prepare_cached(
            "SELECT message_id, from_addr, mdn_to, encrypted FROM messages
             WHERE id=?1 AND direction=?2 AND hidden=0 AND mdn_to IS NOT NULL
             AND id NOT IN (SELECT msg_id FROM held) AND id NOT IN (SELECT msg_id FROM trashed)",
        )?
        .query_row((id, Direction::Incoming), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?))
        })
        .optional()?;
    let Some((mid, from, to, encrypted)) = asked else { return Ok(false) };
    let from = normalize_addr(&from);
    // Only to the sender themselves: a receipt sent elsewhere would tell a
    // third party that this mail was read (RFC 8098, section 2.1).
    if from.is_empty() || normalize_addr(&to) != from {
        return Ok(false);
    }
    if w.config().get(config::MDN_SEND)? != "trusted" || !contacts::is_trusted(w, &from)? {
        return Ok(false);
    }
    // Once, whichever device read it first.
    let sent = payload! {"mid": mid};
    if w.has("SELECT 1 FROM ops WHERE mkey=?1", [merge_key(kind::RECEIPT_SENT, &sent)])? {
        return Ok(false);
    }

    let mut mail = compose::machine_mail(w, &from, "Receipt Notification", "This is a receipt notification.")?;
    mail.in_reply_to.clone_from(&mid);
    mail.references = vec![mid.clone()];
    let entity = mail.receipt_entity(&mid, &mail.from.addr);
    let raw = if encrypted {
        // Encrypted when what it answers was, so that it tells the server no
        // more than the message did; and never in cleartext instead.
        let fpr = contacts::get(w, &from)?.map(|c| c.fingerprint).unwrap_or_default();
        if !w.ensure_key(&fpr)? || !w.pgp.can_encrypt_to(&fpr) {
            return Ok(false);
        }
        compose::seal(w, &mail, &entity, &[fpr])?
    } else {
        (mail.header_block(None) + &entity).into_bytes()
    };
    compose::queue_machine_mail(w, &mail, &raw, encrypted)?;
    w.record(kind::RECEIPT_SENT, &sent)?;
    Ok(true)
}

pub(super) fn is_report(content: &Part<'_>) -> bool {
    find(content, 0).is_some()
}

/// Notes who read a message of ours. Only someone it went to can say so.
pub(super) fn receive(w: &Write<'_>, content: &Part<'_>, from: &str, date: i64) -> Result<()> {
    let notification = |p: &&Part<'_>| p.mime_type == "message/disposition-notification";
    let Some(part) = find(content, 0).and_then(|r| r.children.iter().find(notification)) else { return Ok(()) };
    // The body is a header block, with or without the empty line after it.
    let fields = parse(&part.body).headers;
    if !fields.text("Disposition").to_ascii_lowercase().contains("displayed") {
        return Ok(());
    }
    let original = parse_message_ids(fields.raw("Original-Message-ID")).into_iter().next().unwrap_or_default();
    w.run(
        "INSERT OR IGNORE INTO receipts(msg_id, addr, at)
         SELECT m.id, ?1, ?2 FROM messages m WHERE m.message_id=?3 AND m.direction=?4
         AND EXISTS(SELECT 1 FROM recipients r WHERE r.msg_id = m.id AND lower(r.addr) = ?1)",
        (normalize_addr(from), date, original, Direction::Outgoing),
    )?;
    Ok(())
}
