// SPDX-License-Identifier: MPL-2.0
//! The receive path: one raw message in, one stored message out. Decrypts,
//! verifies, learns keys, holds strangers' mail, threads and indexes, all in
//! one transaction, so a crash leaves either the whole message or none of it.

use rusqlite::named_params;
use sha2::{Digest, Sha256};

use super::contacts::KeySource;
use super::mailbox::{Mailbox, Query, Result, Write, non_empty};
use super::{
    ContactOrigin, Direction, EncryptionMode, MessageState, RecipientKind, TrashReason, calendar, compose, contacts,
    ical, keyring, organize, policy, receipts, search, securejoin, structured, threading,
};
use crate::crypto::autocrypt;
use crate::crypto::pgp::{Decrypted, Pgp};
use crate::mime::encoding::decode_charset;
use crate::mime::headers::{normalize_addr, parse_address_list, parse_date, parse_message_ids};
use crate::mime::html::html_to_text;
use crate::mime::{HeaderList, Part, parse};
use crate::payload;
use crate::store::config;
use crate::store::oplog::kind;
use crate::sync::{self, by_mail};
use crate::util::now_ms;
use crate::util::time::DAY_MS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Outcome {
    /// The stored message. None when it was purged before.
    pub id: Option<i64>,
    /// Already here, or purged: nothing was stored.
    pub duplicate: bool,
    /// Waiting in Unverified.
    pub held: bool,
    pub trashed: bool,
    /// Machine mail, never shown or announced.
    pub hidden: bool,
    /// Read already, on another device.
    pub read: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Arrival {
    /// From the mail server.
    Received,
    /// From a file: old mail. It arrives read, waits for nobody's approval,
    /// answers nothing and changes nothing in the calendar.
    Imported,
}

/// Headers an encrypted part may protect (RFC 9788); inner copies win.
const PROTECTED: [&str; 16] = [
    "From",
    "To",
    "Cc",
    "Reply-To",
    "Subject",
    "Date",
    "Message-ID",
    "In-Reply-To",
    "References",
    "Importance",
    "X-Priority",
    "Priority",
    "Autocrypt",
    // Read receipts and disappearing mail (ADR 0022).
    "Disposition-Notification-To",
    "Chat-Disposition-Notification-To",
    "Ephemeral-Timer",
];

fn has_protocol(p: &Part<'_>, protocol: &str) -> bool {
    p.type_param("protocol").eq_ignore_ascii_case(protocol)
}

/// The armour of a PGP/MIME encrypted message (RFC 3156).
fn encrypted_part<'p>(p: &'p Part<'_>) -> Option<&'p [u8]> {
    let is = p.mime_type == "multipart/encrypted" && has_protocol(p, "application/pgp-encrypted");
    p.children.get(1).filter(|_| is).map(|c| &*c.body)
}

/// Signed without encryption, or inside it (RFC 3156).
fn is_signed(p: &Part<'_>) -> bool {
    p.mime_type == "multipart/signed" && p.children.len() == 2 && has_protocol(p, "application/pgp-signature")
}

/// Good signers of a multipart/signed. The signature covers the first part
/// exactly as sent, headers included, with CRLF line endings.
fn signers_of(pgp: &Pgp, signed: &Part<'_>) -> Vec<String> {
    let mut data = Vec::with_capacity(signed.children[0].raw.len());
    for line in signed.children[0].raw.split_inclusive(|c| *c == b'\n') {
        match line.strip_suffix(b"\n") {
            Some(l) => {
                data.extend_from_slice(l.strip_suffix(b"\r").unwrap_or(l));
                data.extend_from_slice(b"\r\n");
            }
            None => data.extend_from_slice(line),
        }
    }
    pgp.verify_detached(&data, &signed.children[1].body).unwrap_or_else(|e| {
        tracing::warn!("cannot read a signature: {e}");
        Vec::new()
    })
}

/// Inline PGP: a text part whose armour was replaced by what it holds.
struct Inline {
    text: String,
    encrypted: bool,
    signers: Vec<String>,
}

/// The part `walk` shows as the text.
fn text_part<'p, 'a>(p: &'p Part<'a>) -> Option<&'p Part<'a>> {
    if !p.is_multipart() {
        return Some(p).filter(|p| p.disposition != "attachment" && p.mime_type == "text/plain");
    }
    let alternative = p.mime_type == "multipart/alternative";
    let best = p.children.iter().rfind(|c| alternative && c.mime_type == "text/plain");
    best.or_else(|| p.children.iter().find_map(text_part))
}

/// The first armoured message or cleartext-signed block in a text.
fn armoured_block(body: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    for line in body.split_inclusive(|c| *c == b'\n') {
        let end: &[u8] = match line.trim_ascii() {
            b"-----BEGIN PGP MESSAGE-----" => b"-----END PGP MESSAGE-----",
            b"-----BEGIN PGP SIGNED MESSAGE-----" => b"-----END PGP SIGNATURE-----",
            _ => {
                start += line.len();
                continue;
            }
        };
        let end = start + memchr::memmem::find(&body[start..], end)?;
        return Some(start..memchr::memchr(b'\n', &body[end..]).map_or(body.len(), |i| end + i + 1));
    }
    None
}

fn open_inline(pgp: &Pgp, part: &Part<'_>) -> Option<Inline> {
    let block = armoured_block(&part.body)?;
    let d =
        pgp.decrypt(&part.body[block.clone()]).inspect_err(|e| tracing::warn!("cannot read inline PGP: {e}")).ok()?;
    let text = [&part.body[..block.start], &d.data, &part.body[block.end..]]
        .map(|piece| decode_charset(piece, part.type_param("charset")))
        .concat()
        .replace("\r\n", "\n");
    Some(Inline { text, encrypted: d.encrypted, signers: d.valid_signers })
}

/// What a message's body comes to.
#[derive(Debug, Default)]
pub struct Content<'p> {
    pub text: String,
    /// As sent; sanitized when shown.
    pub html: String,
    pub attachments: Vec<Attached<'p>>,
    /// Structured data (ADR 0024): the first application/ld+json part, never
    /// listed as an attachment.
    pub structured: Vec<u8>,
    /// The first text/calendar part (ADR 0025), wherever it sat, with the
    /// method its Content-Type named; never listed, never shown as text.
    pub calendar: Vec<u8>,
    pub calendar_method: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Attached<'p> {
    pub filename: String,
    pub mime_type: &'p str,
    pub content_id: &'p str,
    pub data: &'p [u8],
}

impl<'p> Content<'p> {
    pub fn extract(root: &'p Part<'_>) -> Self {
        let mut c = Self::default();
        c.walk(root);
        // Older senders put JSON-LD in the HTML (schema.org for email); read
        // it, since the sanitizer will drop it.
        if c.structured.is_empty() {
            c.structured = structured::from_html(&c.html).unwrap_or_default().into();
        }
        if c.text.is_empty() {
            c.text = html_to_text(&c.html);
        }
        c.text = c.text.replace("\r\n", "\n");
        c
    }

    fn walk(&mut self, p: &'p Part<'_>) {
        if p.is_multipart() && p.mime_type != "multipart/alternative" {
            return p.children.iter().for_each(|c| self.walk(c));
        }
        if p.is_multipart() {
            // The last representation of each kind is the best (RFC 2046).
            let last = |mime: &str| p.children.iter().rfind(|c| c.mime_type == mime);
            for c in &p.children {
                match c.mime_type.as_str() {
                    "application/ld+json" => self.take_structured(c),
                    "text/calendar" => self.take_calendar(c),
                    _ if c.is_multipart() => self.walk(c),
                    _ => {}
                }
            }
            if let Some(text) = last("text/plain").filter(|_| self.text.is_empty()) {
                self.text = text.text();
            }
            if let Some(html) = last("text/html").filter(|_| self.html.is_empty()) {
                self.html = html.text();
            }
            return;
        }
        let is_text = p.mime_type.starts_with("text/");
        let attachment = p.disposition == "attachment" || (!p.filename.is_empty() && !is_text);
        match p.mime_type.as_str() {
            "application/pgp-signature" | "application/pgp-encrypted" => {}
            // What the sender marked machine-readable, or did not offer as a
            // file.
            "application/ld+json"
                if !attachment || p.headers.raw("Content-Purpose").eq_ignore_ascii_case(b"machine-readable") =>
            {
                self.take_structured(p);
            }
            // Inline or as invite.ics: Gmail sends the same part twice.
            "text/calendar" | "application/ics" => self.take_calendar(p),
            "text/plain" if !attachment && self.text.is_empty() => self.text = p.text(),
            "text/html" if !attachment && self.html.is_empty() => self.html = p.text(),
            // A second inline text.
            _ if !attachment && is_text && !self.text.is_empty() => self.text += &format!("\n\n{}", p.text()),
            mime => {
                let unnamed = if mime == "message/rfc822" { "message.eml" } else { "attachment" };
                self.attachments.push(Attached {
                    filename: non_empty(&p.filename).unwrap_or(unnamed).to_owned(),
                    mime_type: &p.mime_type,
                    content_id: &p.content_id,
                    data: &p.body,
                });
            }
        }
    }

    fn take_structured(&mut self, p: &Part<'_>) {
        if self.structured.is_empty() {
            self.structured = p.body.to_vec();
        }
    }

    fn take_calendar(&mut self, p: &Part<'_>) {
        if self.calendar.is_empty() {
            self.calendar = p.body.to_vec();
            self.calendar_method = p.type_param("method").to_owned();
        }
    }
}

/// -1 low, 0 normal, 1 high. An unknown value says nothing, and the next
/// header is tried.
pub fn importance_of(h: &HeaderList) -> i32 {
    let value = |name| h.text(name).to_ascii_lowercase();
    match value("Importance").as_str() {
        "high" => return 1,
        "low" => return -1,
        "normal" => return 0,
        _ => {}
    }
    match value("X-Priority").bytes().next() {
        Some(b'0'..=b'2') => return 1,
        Some(b'3') => return 0,
        Some(b'4'..=b'9') => return -1,
        _ => {}
    }
    match value("Priority").as_str() {
        "urgent" => 1,
        "non-urgent" => -1,
        _ => 0,
    }
}

/// The start of a message for lists: what its writer wrote, not what they
/// quoted.
pub fn make_preview(text: &str) -> String {
    let mut out = String::new();
    let mut lines = text.split('\n').map(str::trim).filter(|l| !l.is_empty()).peekable();
    while let Some(line) = lines.next() {
        if line.starts_with('>') || line == "--" {
            continue;
        }
        // The attribution above a quote, in any language: it ends with a
        // colon and the quote follows.
        if line.ends_with([':', '\u{FF1A}']) && lines.peek().is_some_and(|next| next.starts_with('>')) {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out += line;
        if out.len() > 1000 {
            break;
        }
    }
    out.chars().take(200).collect()
}

/// Stores a message from the mail server.
pub fn process(m: &mut Mailbox, raw: &[u8]) -> Result<Outcome> {
    take(m, raw, Arrival::Received)
}

pub(super) fn take(m: &mut Mailbox, raw: &[u8], arrival: Arrival) -> Result<Outcome> {
    let now = now_ms();
    let outer = parse(raw);
    let mut headers = outer.headers.clone();

    let opened = encrypted_part(&outer).map(|data| m.pgp.decrypt(data));
    let (decrypted, decrypt_error): (Option<Decrypted>, Option<String>) = match opened {
        Some(Ok(d)) => (Some(d), None),
        Some(Err(e)) => (None, Some(e.to_string())),
        None => (None, None),
    };
    if let Some(e) = &decrypt_error {
        tracing::warn!("cannot decrypt a message: {e}");
    }
    let inner = decrypted.as_ref().map(|d| parse(&d.data));
    let entity = inner.as_ref().unwrap_or(&outer);
    if let Some(inner) = &inner {
        for name in PROTECTED {
            headers.take_from(&inner.headers, name);
        }
        // SecureJoin's steps (ADR 0021) count only from inside.
        for name in securejoin::HEADERS {
            if !headers.take_from(&inner.headers, name) {
                headers.remove(name);
            }
        }
    }
    let signed = Some(entity).filter(|e| decrypt_error.is_none() && is_signed(e));
    let content = signed.map_or(entity, |s| &s.children[0]);
    let mut encrypted = decrypt_error.is_some() || decrypted.as_ref().is_some_and(|d| d.encrypted);
    let mut signers = decrypted.as_ref().map(|d| d.valid_signers.clone()).unwrap_or_default();
    if let Some(s) = signed {
        signers.extend(signers_of(&m.pgp, s));
    }

    let message_id = parse_message_ids(headers.raw("Message-ID")).into_iter().next().unwrap_or_else(|| {
        // The same each time it is fetched, so that it is still a duplicate.
        format!("{}@e3mail.invalid", &hex::encode(Sha256::digest(raw))[..32])
    });
    if let Some(out) = already_known(&m.db, &message_id)? {
        return Ok(out);
    }

    // Machine mail is recorded, so that it is fetched once, but never shown.
    let handshake = securejoin::is_handshake(&headers);
    let report = decrypt_error.is_none() && receipts::is_report(content);
    let from = parse_address_list(headers.raw("From")).into_iter().next().unwrap_or_default();
    let from_self = contacts::is_self(&m.db, &from.addr)?;
    let device_sync = headers.has(by_mail::HEADER) && from_self;
    let hidden = device_sync || handshake || report;

    let mut body = if decrypt_error.is_none() { Content::extract(content) } else { Content::default() };
    // Inline PGP, in mail without PGP/MIME.
    let inline_part = if encrypted || signed.is_some() { None } else { text_part(content) };
    let inline = inline_part.and_then(|p| open_inline(&m.pgp, p));
    if let Some(i) = &inline {
        body.text.clone_from(&i.text);
        body.html.clear(); // an HTML alternative would still show the armour
        encrypted = i.encrypted;
        signers.clone_from(&i.signers);
    }
    // Changes from another device are taken, not kept as text.
    let parcel = if device_sync { std::mem::take(&mut body.text) } else { String::new() };

    let to = parse_address_list(headers.raw("To"));
    let cc = parse_address_list(headers.raw("Cc"));
    let reply_to = parse_address_list(headers.raw("Reply-To")).into_iter().next().unwrap_or_default();
    let in_reply_to = parse_message_ids(headers.raw("In-Reply-To")).into_iter().next().unwrap_or_default();
    let references = parse_message_ids(headers.raw("References"));
    let date = parse_date(headers.raw("Date")).filter(|d| *d <= now + DAY_MS).unwrap_or(now);
    let received = arrival == Arrival::Received;
    let receipt_to = if received { receipts::requested_by(&headers) } else { String::new() };
    // In seconds, up to a year; anything else is ignored.
    let ephemeral = headers.text("Ephemeral-Timer").parse::<i64>().ok();
    let ephemeral = ephemeral.filter(|s| received && (1..=366 * 86_400).contains(s));

    // Blobs first: they are named by their content, so a crash before the
    // commit leaves only a file that housekeeping collects.
    let mut attachments = Vec::with_capacity(body.attachments.len());
    for a in &body.attachments {
        attachments.push((a, m.blobs.put(a.data)?));
    }

    m.write(|w| {
        // Looked at again: another connection may have stored it meanwhile.
        if let Some(out) = already_known(w, &message_id)? {
            return Ok(out);
        }
        // The sender wrote to us; everyone else on the message was seen.
        if !from_self {
            contacts::touch(w, &from.addr, &from.name, ContactOrigin::IncomingFrom)?;
        }
        for a in to.iter().chain(&cc) {
            if !contacts::is_self(w, &a.addr)? {
                contacts::touch(w, &a.addr, &a.name, ContactOrigin::IncomingCopy)?;
            }
        }
        if !from_self {
            if let Some(ac) = autocrypt::select(headers.all("Autocrypt"), &from.addr) {
                let source = KeySource::Owner { prefer_encrypt: ac.prefer_encrypt };
                learn_key(w, &from.addr, &ac.keydata, source, date)?;
            }
            // Only of people the message went to (Autocrypt 1.1, section 2.3).
            let gossip = entity.headers.all("Autocrypt-Gossip").filter(|_| encrypted);
            for g in gossip.filter_map(autocrypt::parse) {
                let addressed = to.iter().chain(&cc).any(|a| normalize_addr(&a.addr) == g.addr);
                if addressed && !contacts::is_self(w, &g.addr)? {
                    learn_key(w, &g.addr, &g.keydata, KeySource::Gossip, date)?;
                }
            }
        }
        // A first message carries the key that signed it: checked again, now
        // that the key is known.
        if signers.is_empty() {
            signers = match (encrypted_part(&outer), signed, inline_part) {
                (_, Some(s), _) => signers_of(w.pgp, s),
                (Some(data), ..) if decrypt_error.is_none() => {
                    w.pgp.decrypt(data).map(|d| d.valid_signers).unwrap_or_default()
                }
                (_, _, Some(p)) => open_inline(w.pgp, p).map(|i| i.signers).unwrap_or_default(),
                _ => Vec::new(),
            };
        }
        // Signed means: by the key we hold for its sender.
        let (sender_key, verified) = if from_self {
            (keyring::self_fingerprint(w)?, false)
        } else {
            contacts::get(w, &from.addr)?.map(|c| (c.fingerprint, c.verified)).unwrap_or_default()
        };
        let signed_by = Some(sender_key).filter(|k| !k.is_empty() && signers.contains(k));

        if received && handshake && decrypt_error.is_none() {
            let gossip = entity.headers.all("Autocrypt-Gossip").filter(|_| encrypted).collect();
            let step = securejoin::Incoming {
                headers: &headers,
                gossip,
                from: &from.addr,
                encrypted,
                signers: &signers,
                date,
            };
            // A step that cannot be answered must not stop the message being
            // stored: it would be fetched forever.
            w.attempt("SecureJoin step", |w| securejoin::receive(w, &step))?;
        }
        if report && !from_self {
            receipts::receive(w, content, &from.addr, date)?;
        }
        if received && device_sync && encrypted {
            w.attempt("changes from another device", |w| by_mail::receive(w, &parcel, &signers))?;
        }

        let cal_text = ical::accept(&body.calendar, &body.calendar_method);
        let cal = ical::parse(cal_text.as_bytes(), &body.calendar_method).filter(|_| !cal_text.is_empty());
        let (blob, raw_expires) = if decrypt_error.is_some() {
            // All there is of it, should its key turn up.
            (Some(w.blobs.put(raw)?), None)
        } else {
            compose::keep_raw(w, raw, now)?
        };
        w.prepare_cached(
            "INSERT INTO messages(message_id, direction, state, subject, from_addr, from_name, reply_to, date,
             received_at, in_reply_to, body_text, body_html, preview, importance, encrypted, decrypt_error, signed_fpr,
             verified, has_attachments, raw_blob, raw_expires_at, hidden, unread, mdn_to, ephemeral_seconds, expires_at,
             structured, calendar, cal_uid, cal_method)
             VALUES(:mid, :direction, :state, :subject, :from_addr, :from_name, :reply_to, :date, :now, :in_reply_to,
             :text, :html, :preview, :importance, :encrypted, :decrypt_error, :signed, :verified, :attachments, :blob,
             :raw_expires, :hidden, :unread, :receipt_to, :ephemeral, :expires, :structured, :calendar, :uid, :method)",
        )?
        .execute(named_params! {
            ":mid": message_id,
            ":direction": if from_self { Direction::Outgoing } else { Direction::Incoming },
            ":state": if from_self { MessageState::Sent } else { MessageState::Received },
            ":subject": headers.text("Subject"),
            ":from_addr": from.addr,
            ":from_name": from.name,
            ":reply_to": non_empty(&reply_to.addr),
            ":date": date,
            ":now": now,
            ":in_reply_to": in_reply_to,
            ":text": body.text,
            ":html": non_empty(&body.html),
            ":preview": make_preview(&body.text),
            ":importance": importance_of(&headers),
            ":encrypted": encrypted,
            ":decrypt_error": decrypt_error,
            ":signed": signed_by,
            ":verified": signed_by.is_some() && verified,
            ":attachments": !attachments.is_empty(),
            ":blob": blob,
            ":raw_expires": raw_expires,
            ":hidden": hidden,
            ":unread": received && !from_self,
            ":receipt_to": non_empty(&receipt_to),
            ":ephemeral": ephemeral,
            // Our own disappearing mail, from another device of ours: its
            // timer ran from when it was sent.
            ":expires": ephemeral.filter(|_| from_self).map(|s| date + s * 1000),
            ":structured": non_empty(&structured::accept(&body.structured)),
            ":calendar": non_empty(&cal_text),
            ":uid": cal.as_ref().and_then(|c| c.events.first()).map(|e| &e.uid),
            ":method": cal.as_ref().and_then(|c| c.method).map(ical::Method::name),
        })?;
        let id = w.last_insert_rowid();
        compose::write_recipients(w, id, RecipientKind::To, &to)?;
        compose::write_recipients(w, id, RecipientKind::Cc, &cc)?;
        compose::write_references(w, id, &references)?;
        for (i, (a, blob)) in attachments.iter().enumerate() {
            w.run(
                "INSERT INTO attachments(msg_id, idx, filename, mime_type, size, blob, content_id)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (id, i as i64, &a.filename, a.mime_type, a.data.len() as i64, blob, non_empty(a.content_id)),
            )?;
        }
        threading::assign(w, id, &message_id, &in_reply_to, &references, date)?;
        search::index(w, id)?;

        let mut out = Outcome { id: Some(id), hidden, ..Default::default() };
        // The blocklist has the last word; under strict mode cleartext goes
        // to Trash; otherwise strangers wait in Unverified.
        if received && !from_self && !hidden {
            if contacts::is_blocked(w, &from.addr)? {
                organize::trash(w, id, TrashReason::Blocked)?;
                out.trashed = true;
            } else if policy::account_mode(w)? == EncryptionMode::Strict && !encrypted {
                organize::trash(w, id, TrashReason::Cleartext)?;
                out.trashed = true;
            } else if w.config().get_bool(config::GATING)? && !contacts::is_trusted(w, &from.addr)? {
                organize::hold(w, id)?;
                out.held = true;
            }
        }
        // What an invitation, an answer or a cancellation means for the
        // calendar (ADR 0025): worked out here, on every device, never
        // recorded.
        if let Some(doc) = cal.filter(|_| received && !from_self && !hidden && !out.held && !out.trashed) {
            calendar::receive(w, &doc, &from.addr, date)?;
        }
        // Machine mail reaches every device from the server; passing it on
        // would only be more to sync.
        if !hidden {
            let mut p = payload! {"mid": message_id, "raw": blob.unwrap_or_default()};
            if !received {
                p.insert("imported".into(), true.into());
            }
            w.record(kind::MESSAGE_ADDED, &p)?;
            // What was already done with it on another device.
            sync::replay_for(w, &message_id)?;
            out.held = w.has("SELECT 1 FROM held WHERE msg_id=?1", [id])?;
            out.trashed = w.has("SELECT 1 FROM trashed WHERE msg_id=?1", [id])?;
            out.read = !w.has("SELECT 1 FROM messages WHERE id=?1 AND unread=1", [id])?;
        }
        tracing::info!(id, encrypted, held = out.held, trashed = out.trashed, hidden, "stored a message");
        Ok(out)
    })
}

/// Stored already, or purged here or on another device: then it stays gone.
fn already_known(conn: &rusqlite::Connection, message_id: &str) -> Result<Option<Outcome>> {
    let id = conn.one("SELECT id FROM messages WHERE message_id=?1", [message_id])?;
    let known = id.is_some() || conn.has("SELECT 1 FROM tombstones WHERE message_id=?1", [message_id])?;
    Ok(known.then_some(Outcome { id, duplicate: true, ..Default::default() }))
}

/// Takes the key a header carries for someone. One that cannot be used is
/// ignored.
fn learn_key(w: &mut Write<'_>, addr: &str, keydata: &[u8], source: KeySource, date: i64) -> Result<()> {
    let known = w.attempt("a key in a header", |w| keyring::store(w, keydata))?;
    if let Some(fpr) = known.iter().flatten().next() {
        contacts::adopt_key(w, addr, fpr, source, date)?;
    }
    Ok(())
}
