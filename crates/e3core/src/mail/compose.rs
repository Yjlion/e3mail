// SPDX-License-Identifier: MPL-2.0
//! Writing mail: drafts, replies, and the way into the outbox.

use rusqlite::{Connection, named_params};

use super::mailbox::{Error, Mailbox, Query, Result, Write, non_empty};
use super::policy::Refusal;
use super::{
    ContactOrigin, Detail, Direction, Draft, MessageState, RecipientKind, SendEncryption, Words, contacts, ical,
    ingest, keyring, organize, search, structured, threading,
};
use crate::crypto::autocrypt;
use crate::mime::builder::encrypted_body;
use crate::mime::headers::{generate_message_id, normalize_addr};
use crate::mime::html::{escape_html, text_to_html};
use crate::mime::{Address, Attachment, OutgoingMail, simplified};
use crate::payload;
use crate::store::config;
use crate::store::oplog::kind;
use crate::util::now_ms;
use crate::util::time::DAY_MS;

const MAX_ATTEMPTS: i64 = 10;
const MAX_REFERENCES: usize = 20;

struct Parent {
    message_id: String,
    references: Vec<String>,
}

fn parent_of(conn: &Connection, id: Option<i64>) -> Result<Option<Parent>> {
    let Some(id) = id else { return Ok(None) };
    let message_id = organize::message_id(conn, id)?;
    if message_id.is_empty() {
        return Ok(None);
    }
    let mut references = search::references(conn, id)?;
    if references.is_empty() {
        let before: Option<Option<String>> = conn.one("SELECT in_reply_to FROM messages WHERE id=?1", [id])?;
        references.extend(before.flatten().filter(|r| !r.is_empty()));
    }
    references.push(message_id.clone());
    // Bounded the way other clients do it: the first and the newest.
    let extra = references.len().saturating_sub(MAX_REFERENCES);
    references.drain(1..1 + extra);
    Ok(Some(Parent { message_id, references }))
}

fn preview(text: &str) -> String {
    simplified(text).chars().take(200).collect()
}

/// Stores a draft, or its new version, and returns its id.
pub fn save_draft(w: &Write<'_>, d: &Draft) -> Result<i64> {
    let now = now_ms();
    let is_draft = "SELECT id FROM messages WHERE id=?1 AND state=?2";
    let stored: Option<i64> = w.one(is_draft, (d.id, MessageState::Draft))?;
    let me = w.config().get(config::ADDR)?;
    let id = match stored {
        Some(id) => id,
        None => {
            let parent = parent_of(w, d.in_reply_to)?;
            let (reply_to, references) = parent.map(|p| (p.message_id, p.references)).unwrap_or_default();
            let mid = generate_message_id(&me);
            w.run(
                "INSERT INTO messages(message_id, direction, state, from_addr, from_name, date, received_at, in_reply_to)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
                (&mid, Direction::Outgoing, MessageState::Draft, &me, w.config().get(config::DISPLAY_NAME)?, now, &reply_to),
            )?;
            let id = w.last_insert_rowid();
            write_references(w, id, &references)?;
            threading::assign(w, id, &mid, &reply_to, &references, now)?;
            id
        }
    };
    w.prepare_cached(
        "UPDATE messages SET subject=:subject, date=:date, body_text=:text, body_html=:html, preview=:preview,
         importance=:importance, has_attachments=:attachments, send_encryption=:encryption, mdn_to=:receipt,
         ephemeral_seconds=:ephemeral WHERE id=:id",
    )?
    .execute(named_params! {
        ":subject": d.subject,
        ":date": now,
        ":text": d.text,
        ":html": non_empty(&d.html),
        ":preview": preview(&d.text),
        ":importance": d.importance,
        ":attachments": !d.attachments.is_empty(),
        ":encryption": Some(d.encryption).filter(|e| *e != SendEncryption::Auto),
        ":receipt": d.request_receipt.then_some(&me),
        ":ephemeral": Some(d.ephemeral_seconds).filter(|s| *s > 0),
        ":id": id,
    })?;
    w.run("DELETE FROM recipients WHERE msg_id=?1", [id])?;
    write_recipients(w, id, RecipientKind::To, &d.to)?;
    write_recipients(w, id, RecipientKind::Cc, &d.cc)?;
    write_recipients(w, id, RecipientKind::Bcc, &d.bcc)?;
    w.run("DELETE FROM attachments WHERE msg_id=?1", [id])?;
    for (i, a) in d.attachments.iter().enumerate() {
        w.run(
            "INSERT INTO attachments(msg_id, idx, filename, mime_type, size, blob) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            (id, i as i64, &a.filename, &a.mime_type, a.data.len() as i64, w.blobs.put(&a.data)?),
        )?;
    }
    Ok(id)
}

pub(super) fn write_references(w: &Write<'_>, id: i64, references: &[String]) -> Result<()> {
    for (i, r) in references.iter().enumerate() {
        w.run("INSERT INTO msg_refs(msg_id, idx, ref) VALUES(?1, ?2, ?3)", (id, i as i64, r))?;
    }
    Ok(())
}

pub(super) fn write_recipients(w: &Write<'_>, id: i64, kind: RecipientKind, list: &[Address]) -> Result<()> {
    for (i, a) in list.iter().enumerate() {
        w.run(
            "INSERT INTO recipients(msg_id, kind, idx, addr, name) VALUES(?1, ?2, ?3, ?4, ?5)",
            (id, kind, i as i64, a.addr.trim(), a.name.trim()),
        )?;
    }
    Ok(())
}

fn attachments(m: &Mailbox, d: &Detail) -> Vec<Attachment> {
    let read = |blob: &str| m.blobs.get(blob).unwrap_or_default();
    let list = d.attachments.iter();
    list.map(|a| Attachment { filename: a.filename.clone(), mime_type: a.mime_type.clone(), data: read(&a.blob) })
        .collect()
}

/// A stored draft, to go on writing it.
pub fn load_draft(m: &Mailbox, id: i64) -> Result<Option<Draft>> {
    let Some(d) = search::detail(&m.db, id)?.filter(|d| d.state == MessageState::Draft) else { return Ok(None) };
    // As written: it went through the composer's whitelist, not the reader's.
    let html: Option<Option<String>> = m.db.one("SELECT body_html FROM messages WHERE id=?1", [id])?;
    Ok(Some(Draft {
        id: Some(id),
        to: d.to.clone(),
        subject: d.subject.clone(),
        importance: d.importance,
        html: html.flatten().unwrap_or_default(),
        in_reply_to: m.db.one("SELECT id FROM messages WHERE message_id=?1", [&d.in_reply_to])?,
        attachments: attachments(m, &d),
        encryption: d.send_encryption,
        request_receipt: !d.receipt_to.is_empty(),
        ephemeral_seconds: d.ephemeral_seconds,
        cc: d.cc,
        bcc: d.bcc,
        text: d.body_text,
        ..Default::default()
    }))
}

pub fn delete_draft(w: &Write<'_>, id: i64) -> Result<()> {
    if w.has("SELECT 1 FROM messages WHERE id=?1 AND state=?2", (id, MessageState::Draft))? {
        organize::purge(w, id)?;
    }
    Ok(())
}

fn addresses<'a>(lists: impl IntoIterator<Item = &'a Vec<Address>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for addr in lists.into_iter().flatten().map(|a| normalize_addr(&a.addr)) {
        if !addr.is_empty() && !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

/// Now, in whole seconds as the Date header has them, so the stored date and
/// the one every recipient sees sort the same way.
fn mail_date() -> i64 {
    now_ms() / 1000 * 1000
}

/// A mail of e3mail's own to `to`, from this account and with its key.
pub(crate) fn machine_mail(w: &mut Write<'_>, to: &str, subject: &str, text: &str) -> Result<OutgoingMail> {
    let autocrypt = keyring::own_autocrypt(w)?;
    let me = w.config().get(config::ADDR)?;
    Ok(OutgoingMail {
        from: Address::new(w.config().get(config::DISPLAY_NAME)?, &me),
        to: vec![Address::new("", to)],
        subject: subject.into(),
        date: mail_date(),
        message_id: generate_message_id(&me),
        text: text.into(),
        extra_headers: vec![autocrypt],
        ..Default::default()
    })
}

/// `entity` encrypted to `recipients` and ourselves, and signed, as a whole
/// message whose outside does not show the subject.
pub(crate) fn seal(w: &mut Write<'_>, mail: &OutgoingMail, entity: &str, recipients: &[String]) -> Result<Vec<u8>> {
    let me = keyring::ensure_self(w)?;
    let mut keys: Vec<&str> = recipients.iter().map(String::as_str).filter(|f| *f != me).collect();
    keys.push(&me);
    let armored = w.pgp.encrypt(mail.with_protected_headers(entity).as_bytes(), &keys, Some(&me))?;
    let armored = String::from_utf8_lossy(&armored);
    Ok((mail.header_block(Some("...")) + &encrypted_body(&armored)).into_bytes())
}

/// Applies the encryption policy, writes the message and puts it in the
/// outbox. It becomes Sent once the server has taken it. When the policy
/// says no, the error is `Refused` and nothing has changed.
pub fn queue(w: &mut Write<'_>, draft: &Draft) -> Result<i64> {
    let rcpts = addresses([&draft.to, &draft.cc, &draft.bcc]);
    if rcpts.is_empty() {
        return Err(Error::Refused(Refusal::NoRecipient));
    }
    let ready = w.readiness(rcpts.iter().map(String::as_str), draft.encryption)?;
    if let Some(refusal) = ready.refusal {
        return Err(Error::Refused(refusal));
    }

    let me = w.config().get(config::ADDR)?;
    let my_key = keyring::ensure_self(w)?;
    let id = save_draft(w, draft)?;
    let parent = parent_of(w, draft.in_reply_to)?;
    let (in_reply_to, references) = parent.map(|p| (p.message_id, p.references)).unwrap_or_default();
    let mut mail = OutgoingMail {
        from: Address::new(w.config().get(config::DISPLAY_NAME)?, &me),
        to: draft.to.clone(),
        cc: draft.cc.clone(),
        subject: draft.subject.clone(),
        date: mail_date(),
        message_id: organize::message_id(w, id)?,
        in_reply_to,
        references,
        text: draft.text.clone(),
        html: draft.html.clone(),
        attachments: draft.attachments.clone(),
        importance: draft.importance,
        extra_headers: vec![keyring::own_autocrypt(w)?],
        inner_headers: Vec::new(),
        calendar: draft.calendar.clone(),
        calendar_method: draft.calendar_method.clone(),
        structured: draft.structured.clone(),
    };
    // Asking for a read receipt, and how long the message should live: inside
    // the encryption when there is one, so the server does not learn it.
    let mut asks = Vec::new();
    if draft.request_receipt {
        asks.push(("Disposition-Notification-To".to_owned(), mail.from.format()));
        // Delta Chat answers only its own name for the same request.
        asks.push(("Chat-Disposition-Notification-To".to_owned(), me.clone()));
    }
    if draft.ephemeral_seconds > 0 {
        asks.push(("Ephemeral-Timer".to_owned(), draft.ephemeral_seconds.to_string()));
    }
    let raw = if ready.will_encrypt {
        mail.inner_headers = asks;
        // Every recipient's key to the others, so that a reply to all can be
        // encrypted without each of them having met. Bcc stays out of it.
        let visible = addresses([&draft.to, &draft.cc]);
        for addr in visible.iter().filter(|_| visible.len() > 1) {
            let fpr = contacts::get(w, addr)?.map(|c| c.fingerprint).unwrap_or_default();
            if ready.fingerprints.contains(&fpr) {
                let key = w.pgp.export_autocrypt(&fpr, addr)?;
                mail.extra_headers.push(("Autocrypt-Gossip".into(), autocrypt::format(addr, &key, false)));
            }
        }
        let entity = mail.content_entity();
        seal(w, &mail, &entity, &ready.fingerprints)?
    } else {
        mail.extra_headers.extend(asks);
        mail.build()
    };

    let (blob, expires) = keep_raw(w, &raw, mail.date)?;
    let calendar = ical::parse(draft.calendar.as_bytes(), &draft.calendar_method);
    w.prepare_cached(
        "UPDATE messages SET state=:state, date=:date, encrypted=:encrypted, signed_fpr=:signed, raw_blob=:blob,
         raw_expires_at=:raw_expires, preview=:preview, expires_at=:expires, calendar=:calendar, cal_uid=:uid,
         cal_method=:method, structured=:structured WHERE id=:id",
    )?
    .execute(named_params! {
        ":state": MessageState::Pending,
        ":date": mail.date,
        ":encrypted": ready.will_encrypt,
        ":signed": ready.will_encrypt.then_some(my_key),
        ":blob": blob,
        ":raw_expires": expires,
        ":preview": ingest::make_preview(&draft.text),
        // Our own copy of disappearing mail starts its timer as it is sent.
        ":expires": (draft.ephemeral_seconds > 0).then(|| mail.date + draft.ephemeral_seconds * 1000),
        // Our own invitation shows its card, and its answers, from Sent.
        ":calendar": non_empty(&draft.calendar),
        ":uid": calendar.as_ref().and_then(|c| c.events.first()).map(|e| &e.uid),
        ":method": calendar.as_ref().and_then(|c| c.method).map(ical::Method::name),
        ":structured": non_empty(&structured::accept(draft.structured.as_bytes())),
        ":id": id,
    })?;
    put_in_outbox(w, id, &raw, &me, &rcpts)?;
    // Writing to someone puts them in the address book, on every device, and
    // releases any mail of theirs in Unverified (ADR 0008 amendment).
    for a in [&draft.to, &draft.cc, &draft.bcc].into_iter().flatten() {
        if contacts::is_self(w, &a.addr)? || !a.addr.contains('@') {
            continue;
        }
        let known = contacts::get(w, &a.addr)?.is_some_and(|c| c.origin >= ContactOrigin::Manual);
        contacts::touch(w, &a.addr, &a.name, ContactOrigin::Manual)?;
        if !known {
            w.record(kind::ACCEPT, &payload! {"addr": normalize_addr(&a.addr)})?;
        }
        organize::release_held(w, &a.addr)?;
    }
    search::index(w, id)?;
    w.record(kind::MESSAGE_ADDED, &payload! {"mid": mail.message_id, "raw": blob.unwrap_or_default()})?;
    tracing::info!(id, encrypted = ready.will_encrypt, "queued a message");
    Ok(id)
}

/// Keeps a message's original for as long as the setting says: its blob, and
/// when it goes. Neither when originals are not kept.
pub(super) fn keep_raw(w: &Write<'_>, raw: &[u8], now: i64) -> Result<(Option<String>, Option<i64>)> {
    let days = w.config().get_int(config::RAW_MIME_DAYS)?;
    if days == 0 {
        return Ok((None, None));
    }
    let expires = (days > 0).then(|| now.saturating_add(days.saturating_mul(DAY_MS)));
    Ok((Some(w.blobs.put(raw)?), expires))
}

fn put_in_outbox(w: &Write<'_>, id: i64, raw: &[u8], from: &str, rcpts: &[String]) -> Result<()> {
    w.run(
        "INSERT INTO outbox(msg_id, raw, mail_from, rcpts) VALUES(?1, ?2, ?3, ?4)",
        (id, raw, from, rcpts.join("\n")),
    )?;
    Ok(())
}

/// Mail e3mail sends by itself (a SecureJoin step, a read receipt): a hidden
/// message, never listed, threaded or synced.
pub(crate) fn queue_machine_mail(w: &Write<'_>, mail: &OutgoingMail, raw: &[u8], encrypted: bool) -> Result<i64> {
    let signed = if encrypted { Some(keyring::self_fingerprint(w)?) } else { None };
    w.prepare_cached(
        "INSERT INTO messages(message_id, direction, state, subject, from_addr, date, received_at, encrypted,
         signed_fpr, hidden) VALUES(:mid, :direction, :state, :subject, :from, :date, :date, :encrypted, :signed, 1)",
    )?
    .execute(named_params! {
        ":mid": mail.message_id,
        ":direction": Direction::Outgoing,
        ":state": MessageState::Pending,
        ":subject": mail.subject,
        ":from": mail.from.addr,
        ":date": mail.date,
        ":encrypted": encrypted,
        ":signed": signed,
    })?;
    let id = w.last_insert_rowid();
    put_in_outbox(w, id, raw, &mail.from.addr, &addresses([&mail.to]))?;
    Ok(id)
}

/// Not translated: another prefix breaks threading in the other's client.
fn prefixed(prefix: &str, subject: &str) -> String {
    let subject = subject.trim();
    if subject.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix)) {
        return subject.to_owned();
    }
    format!("{prefix} {subject}")
}

/// A reply, to whoever asked for replies or wrote it; `all` adds everyone
/// else it went to.
pub fn reply(conn: &Connection, id: i64, all: bool, words: &impl Words) -> Result<Option<Draft>> {
    let Some(m) = search::detail(conn, id)? else { return Ok(None) };
    let to = match m.direction {
        // Replying to our own message goes on to its recipients.
        Direction::Outgoing => m.to.clone(),
        Direction::Incoming if !m.reply_to.is_empty() => vec![Address::new("", &m.reply_to)],
        Direction::Incoming => vec![m.from.clone()],
    };
    let mut cc = Vec::new();
    if all {
        let mut have = addresses([&to]);
        for a in m.to.iter().chain(&m.cc) {
            let addr = normalize_addr(&a.addr);
            if !have.contains(&addr) && !contacts::is_self(conn, &addr)? {
                have.push(addr);
                cc.push(a.clone());
            }
        }
    }
    let attribution = words.attribution(&m);
    let quoted: String =
        m.body_text.split('\n').map(|l| format!(">{}{l}\n", if l.starts_with('>') { "" } else { " " })).collect();
    // HTML mail is quoted as HTML, so its formatting survives. The composer
    // puts it through its own whitelist before anything is sent.
    let html = match m.body_html.as_str() {
        "" => String::new(),
        body => {
            format!("<p><br></p><p><br></p><p>{}</p><blockquote>{body}</blockquote>", escape_html(&attribution))
        }
    };
    Ok(Some(Draft {
        to,
        cc,
        subject: prefixed("Re:", &m.subject),
        text: format!("\n\n{attribution}\n{quoted}"),
        html,
        in_reply_to: Some(id),
        // A reply to encrypted mail asks for encryption.
        encryption: if m.encrypted { SendEncryption::Required } else { SendEncryption::Auto },
        ..Default::default()
    }))
}

pub fn forward(m: &Mailbox, id: i64, words: &impl Words) -> Result<Option<Draft>> {
    let Some(d) = search::detail(&m.db, id)? else { return Ok(None) };
    let header = words.forwarded(&d);
    let html = match d.body_html.as_str() {
        "" => String::new(),
        body => format!("<p><br></p><p><br></p>{}{body}", text_to_html(&header)),
    };
    Ok(Some(Draft {
        subject: prefixed("Fwd:", &d.subject),
        text: format!("\n\n{header}\n\n{}", d.body_text),
        html,
        attachments: attachments(m, &d),
        ..Default::default()
    }))
}

/// A message waiting to be handed to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub id: i64,
    pub msg_id: i64,
    pub raw: Vec<u8>,
    pub from: String,
    pub rcpts: Vec<String>,
    pub attempts: i64,
}

pub fn due(conn: &Connection) -> Result<Vec<Outgoing>> {
    let mut st = conn.prepare_cached(
        "SELECT id, msg_id, raw, mail_from, rcpts, attempts FROM outbox WHERE next_attempt <= ?1 ORDER BY id",
    )?;
    let rows = st.query_map([now_ms()], |r| {
        Ok(Outgoing {
            id: r.get(0)?,
            msg_id: r.get(1)?,
            raw: r.get(2)?,
            from: r.get(3)?,
            rcpts: r.get::<_, String>(4)?.split('\n').map(str::to_owned).collect(),
            attempts: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// For a copy of a mailbox: what was waiting to be sent when it was made is
/// for the device it was made on to send. Here it is in `state` instead.
pub(crate) fn let_go(conn: &Connection, state: MessageState) -> Result<()> {
    conn.execute("UPDATE messages SET state=?1 WHERE state=?2", (state, MessageState::Pending))?;
    conn.execute("DELETE FROM outbox", [])?;
    Ok(())
}

/// `refused` are the recipients the server would not take.
pub fn mark_sent(w: &Write<'_>, o: &Outgoing, refused: &[String]) -> Result<()> {
    w.run("DELETE FROM outbox WHERE id=?1", [o.id])?;
    w.run("UPDATE messages SET state=?1 WHERE id=?2", (MessageState::Sent, o.msg_id))?;
    for addr in refused {
        w.run("INSERT OR IGNORE INTO undelivered(msg_id, addr) VALUES(?1, ?2)", (o.msg_id, addr))?;
    }
    Ok(())
}

/// Tries again later: after 30 seconds, then twice as long each time, up to
/// an hour. After the tenth failure the message is Failed.
pub fn mark_failed(w: &Write<'_>, o: &Outgoing, error: &str) -> Result<()> {
    let attempts = o.attempts + 1;
    if attempts >= MAX_ATTEMPTS {
        w.run("DELETE FROM outbox WHERE id=?1", [o.id])?;
        w.run("UPDATE messages SET state=?1 WHERE id=?2", (MessageState::Failed, o.msg_id))?;
        tracing::warn!(id = o.msg_id, "giving up on a message: {error}");
        return Ok(());
    }
    let delay = (30_i64 << o.attempts.clamp(0, 7)).min(3600) * 1000;
    w.run(
        "UPDATE outbox SET attempts=?1, next_attempt=?2, last_error=?3 WHERE id=?4",
        (attempts, now_ms() + delay, error, o.id),
    )?;
    Ok(())
}
