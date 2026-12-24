// SPDX-License-Identifier: MPL-2.0
//! The address book, everyone else ever seen on a message, and who is
//! trusted or blocked.

use rusqlite::{Connection, OptionalExtension, Params, Row};
use serde_json::{Value, json};

use super::mailbox::{Query, Result, Write};
use super::{Contact, ContactDetails, ContactOrigin, EncryptionMode, Phone, organize, vcard};
use crate::mime::headers::normalize_addr;
use crate::payload;
use crate::store::oplog::{Payload, kind};
use crate::store::{Config, config};
use crate::util::now_ms;

const SELECT: &str = "SELECT c.id, c.addr, c.name, c.origin, coalesce(c.fingerprint, ''), c.verified,
    c.prefer_encrypt, c.last_seen, p.encryption_mode, c.organization, c.title, c.notes, c.birthday, c.trust,
    EXISTS(SELECT 1 FROM blocklist WHERE pattern_norm IN (c.addr, substr(c.addr, instr(c.addr, '@'))))
    FROM contacts c LEFT JOIN contact_policy p ON p.contact_id = c.id ";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Contact> {
    Ok(Contact {
        id: r.get(0)?,
        addr: r.get(1)?,
        name: r.get(2)?,
        origin: r.get(3)?,
        fingerprint: r.get(4)?,
        verified: r.get(5)?,
        prefer_encrypt: r.get(6)?,
        last_seen: r.get(7)?,
        encryption_override: r.get(8)?,
        details: ContactDetails {
            organization: r.get(9)?,
            title: r.get(10)?,
            notes: r.get(11)?,
            birthday: r.get(12)?,
            phones: Vec::new(),
        },
        trust: r.get(13)?,
        blocked: r.get(14)?,
    })
}

fn phones(conn: &Connection, id: i64) -> Result<Vec<Phone>> {
    let mut st = conn.prepare_cached("SELECT label, number FROM contact_phones WHERE contact_id=?1 ORDER BY idx")?;
    let rows = st.query_map([id], |r| Ok(Phone { label: r.get(0)?, number: r.get(1)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn find(conn: &Connection, clause: &str, params: impl Params) -> Result<Option<Contact>> {
    let mut found = conn.prepare_cached(&format!("{SELECT}{clause}"))?.query_row(params, from_row).optional()?;
    if let Some(c) = &mut found {
        c.details.phones = phones(conn, c.id)?;
    }
    Ok(found)
}

pub fn get(conn: &Connection, addr: &str) -> Result<Option<Contact>> {
    find(conn, "WHERE c.addr=?1", [normalize_addr(addr)])
}

pub fn by_id(conn: &Connection, id: i64) -> Result<Option<Contact>> {
    find(conn, "WHERE c.id=?1", [id])
}

/// People whose name or address contains `filter`, those in the address book
/// first.
pub fn list(conn: &Connection, filter: &str, limit: usize) -> Result<Vec<Contact>> {
    let pattern = format!("%{}%", filter.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut st = conn.prepare_cached(&format!(
        "{SELECT} WHERE c.addr LIKE ?1 ESCAPE '\\' OR c.name LIKE ?1 ESCAPE '\\'
         ORDER BY c.origin >= 20 DESC, lower(CASE WHEN c.name = '' THEN c.addr ELSE c.name END), c.addr LIMIT ?2"
    ))?;
    let mut out: Vec<Contact> =
        st.query_map((pattern, limit.min(i64::MAX as usize) as i64), from_row)?.collect::<Result<_, _>>()?;
    for c in &mut out {
        c.details.phones = phones(conn, c.id)?;
    }
    Ok(out)
}

/// The people added, accepted or written to, not everyone ever seen.
pub fn address_book(conn: &Connection) -> Result<Vec<Contact>> {
    let mut all = list(conn, "", usize::MAX)?;
    all.retain(Contact::is_known);
    Ok(all)
}

/// Notes that someone was seen on a message. Fills in a name we lack, and
/// never lowers how they are known. None if it is no address.
pub fn touch(w: &Write<'_>, addr: &str, name: &str, origin: ContactOrigin) -> Result<Option<i64>> {
    let addr = normalize_addr(addr);
    if !addr.contains('@') {
        return Ok(None);
    }
    w.run(
        "INSERT INTO contacts(addr, name, origin, last_seen) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(addr) DO UPDATE SET origin=max(origin, excluded.origin),
         name=CASE WHEN name = '' THEN excluded.name ELSE name END, last_seen=excluded.last_seen",
        (&addr, name.trim(), origin, now_ms()),
    )?;
    Ok(w.one("SELECT id FROM contacts WHERE addr=?1", [addr])?)
}

/// Whether mail from them goes to the Inbox: us, someone trusted by hand, or
/// someone in the address book.
pub fn is_trusted(conn: &Connection, addr: &str) -> Result<bool> {
    if is_self(conn, addr)? {
        return Ok(true);
    }
    Ok(get(conn, addr)?.is_some_and(|c| c.trust.unwrap_or(c.is_known())))
}

pub fn is_self(conn: &Connection, addr: &str) -> Result<bool> {
    Ok(normalize_addr(addr) == normalize_addr(&Config::new(conn).get(config::ADDR)?))
}

/// None leaves it to the rule.
pub fn set_trust(w: &Write<'_>, addr: &str, trust: Option<bool>) -> Result<()> {
    let addr = normalize_addr(addr);
    if addr.contains('@') {
        apply_trust(w, &addr, trust)?;
        w.record(kind::CONTACT_TRUST, &payload! {"addr": addr, "trust": trust})?;
    }
    Ok(())
}

/// Without telling the other devices.
pub fn apply_trust(w: &Write<'_>, addr: &str, trust: Option<bool>) -> Result<()> {
    touch(w, addr, "", ContactOrigin::IncomingFrom)?;
    w.run("UPDATE contacts SET trust=?1 WHERE addr=?2", (trust, normalize_addr(addr)))?;
    if is_trusted(w, addr)? {
        organize::release_held(w, addr)?;
    }
    Ok(())
}

/// Where a key was heard of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// Its owner's own mail, and whether they prefer encryption.
    Owner { prefer_encrypt: bool },
    /// Someone else's mail to both of us.
    Gossip,
}

/// Takes a key for someone, unless we have reason to keep the one we have.
/// Returns whether it is new.
pub(super) fn adopt_key(w: &Write<'_>, addr: &str, fpr: &str, source: KeySource, seen_at: i64) -> Result<bool> {
    let Some(c) = get(w, addr)? else { return Ok(false) };
    if c.fingerprint == fpr {
        if let KeySource::Owner { prefer_encrypt } = source {
            w.run(
                "UPDATE contacts SET prefer_encrypt=?1, key_seen_at=max(coalesce(key_seen_at, 0), ?2) WHERE id=?3",
                (prefer_encrypt, seen_at, c.id),
            )?;
        }
        return Ok(false);
    }
    if c.verified {
        return Ok(false); // pinned until the person verifies again
    }
    if !c.fingerprint.is_empty() {
        let seen: Option<i64> = w.one("SELECT coalesce(key_seen_at, 0) FROM contacts WHERE id=?1", [c.id])?;
        // Gossip never replaces a key they sent themselves; nor does old mail.
        if source == KeySource::Gossip || Some(seen_at) < seen {
            return Ok(false);
        }
    }
    let prefer_encrypt = match source {
        KeySource::Owner { prefer_encrypt } => prefer_encrypt,
        KeySource::Gossip => c.prefer_encrypt,
    };
    w.run(
        "UPDATE contacts SET fingerprint=?1, prefer_encrypt=?2, key_seen_at=?3 WHERE id=?4",
        (fpr, prefer_encrypt, seen_at, c.id),
    )?;
    w.record(kind::KEY_LEARNED, &payload! {"addr": c.addr, "fpr": fpr})?;
    Ok(true)
}

/// None follows the account's setting.
pub fn set_encryption_override(w: &Write<'_>, id: i64, mode: Option<EncryptionMode>) -> Result<()> {
    let Some(c) = by_id(w, id)? else { return Ok(()) };
    match mode {
        Some(_) => {
            w.run("INSERT OR REPLACE INTO contact_policy(contact_id, encryption_mode) VALUES(?1, ?2)", (id, mode))?
        }
        None => w.run("DELETE FROM contact_policy WHERE contact_id=?1", [id])?,
    };
    w.record(kind::CONTACT_POLICY, &payload! {"addr": c.addr, "mode": mode.map(|m| m as i64)})
}

fn record_name(w: &Write<'_>, addr: &str, name: &str) -> Result<()> {
    w.record(kind::CONTACT_EDIT, &payload! {"addr": addr, "name": name})
}

/// Adds someone to the address book. None if they are in it already, or it
/// is no address.
pub fn create(w: &Write<'_>, addr: &str, name: &str) -> Result<Option<i64>> {
    let addr = normalize_addr(addr);
    let valid = addr.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.ends_with('@'));
    let known = get(w, &addr)?;
    if !valid || addr.contains(char::is_whitespace) || known.as_ref().is_some_and(in_book) {
        return Ok(None);
    }
    let id = touch(w, &addr, "", ContactOrigin::Manual)?;
    let name = match name.trim() {
        "" => known.map(|c| c.name).unwrap_or_default(),
        name => name.to_owned(),
    };
    w.run("UPDATE contacts SET name=?1 WHERE id=?2", (&name, id))?;
    record_name(w, &addr, &name)?;
    Ok(id)
}

fn in_book(c: &Contact) -> bool {
    c.origin >= ContactOrigin::Manual
}

fn cleaned(d: &ContactDetails) -> ContactDetails {
    let phones = d.phones.iter().filter(|p| !p.number.trim().is_empty());
    ContactDetails {
        organization: d.organization.trim().to_owned(),
        title: d.title.trim().to_owned(),
        notes: d.notes.trim().to_owned(),
        birthday: vcard::normalize_birthday(&d.birthday),
        phones: phones
            .map(|p| Phone::new(if p.label.is_empty() { "other" } else { &p.label }, p.number.trim()))
            .collect(),
    }
}

fn write_details(w: &Write<'_>, id: i64, d: &ContactDetails) -> Result<()> {
    w.run(
        "UPDATE contacts SET organization=?1, title=?2, notes=?3, birthday=?4 WHERE id=?5",
        (&d.organization, &d.title, &d.notes, &d.birthday, id),
    )?;
    w.run("DELETE FROM contact_phones WHERE contact_id=?1", [id])?;
    for (i, p) in d.phones.iter().enumerate() {
        w.run(
            "INSERT INTO contact_phones(contact_id, idx, label, number) VALUES(?1, ?2, ?3, ?4)",
            (id, i as i64, &p.label, &p.number),
        )?;
    }
    Ok(())
}

fn record_details(w: &Write<'_>, addr: &str, d: &ContactDetails) -> Result<()> {
    let phones: Vec<Value> = d.phones.iter().map(|p| json!({"label": p.label, "number": p.number})).collect();
    w.record(
        kind::CONTACT_DETAILS,
        &payload! {
            "addr": addr, "organization": d.organization, "title": d.title, "notes": d.notes,
            "birthday": d.birthday, "phones": phones,
        },
    )
}

/// Changes what the address book says about someone, and puts them in it.
pub fn edit(w: &Write<'_>, id: i64, name: &str, details: &ContactDetails) -> Result<()> {
    let Some(c) = by_id(w, id)? else { return Ok(()) };
    let (name, details) = (name.trim(), cleaned(details));
    if name == c.name && details == c.details {
        return Ok(());
    }
    w.run("UPDATE contacts SET name=?1, origin=max(origin, ?2) WHERE id=?3", (name, ContactOrigin::Manual, id))?;
    if name != c.name {
        record_name(w, &c.addr, name)?;
    }
    if details != c.details {
        write_details(w, id, &details)?;
        record_details(w, &c.addr, &details)?;
    }
    Ok(())
}

/// Details another device wrote.
pub fn apply_details(w: &Write<'_>, addr: &str, p: &Payload) -> Result<()> {
    let Some(id) = touch(w, addr, "", ContactOrigin::Manual)? else { return Ok(()) };
    let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_owned();
    let phones = p.get("phones").and_then(Value::as_array).into_iter().flatten();
    let details = ContactDetails {
        organization: text(p.get("organization")),
        title: text(p.get("title")),
        notes: text(p.get("notes")),
        birthday: text(p.get("birthday")),
        phones: phones.map(|v| Phone::new(text(v.get("label")), text(v.get("number")))).collect(),
    };
    write_details(w, id, &cleaned(&details))
}

/// Forgets someone, so that their next mail waits in Unverified again.
pub fn remove(w: &Write<'_>, id: i64) -> Result<()> {
    let Some(c) = by_id(w, id)? else { return Ok(()) };
    w.run("DELETE FROM contacts WHERE id=?1", [id])?; // phones and policy go with it
    w.record(kind::CONTACT_REMOVE, &payload! {"addr": c.addr})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Imported {
    pub added: usize,
    pub updated: usize,
    /// Cards without an address.
    pub skipped: usize,
}

/// Takes people into the address book, filling in only what is missing:
/// nothing already there is overwritten.
pub fn import(w: &Write<'_>, cards: &[vcard::Card]) -> Result<Imported> {
    fn fill(have: &mut String, new: &str) {
        if have.is_empty() {
            new.clone_into(have);
        }
    }
    let mut r = Imported::default();
    for card in cards {
        r.skipped += usize::from(card.emails.is_empty());
        let new = cleaned(&card.details);
        for addr in &card.emails {
            let addr = normalize_addr(addr);
            let before = get(w, &addr)?;
            let Some(id) = touch(w, &addr, "", ContactOrigin::Manual)? else { continue };
            let have = before.clone().unwrap_or_default();
            let mut name = have.name.clone();
            fill(&mut name, card.name.trim());
            let mut d = have.details.clone();
            fill(&mut d.organization, &new.organization);
            fill(&mut d.title, &new.title);
            fill(&mut d.notes, &new.notes);
            fill(&mut d.birthday, &new.birthday);
            if d.phones.is_empty() {
                d.phones.clone_from(&new.phones);
            }
            let joins = !in_book(&have);
            if joins || name != have.name {
                w.run("UPDATE contacts SET name=?1 WHERE id=?2", (&name, id))?;
                record_name(w, &addr, &name)?;
            }
            if d != have.details {
                write_details(w, id, &d)?;
                record_details(w, &addr, &d)?;
            }
            if before.is_none() {
                r.added += 1;
            } else if joins || name != have.name || d != have.details {
                r.updated += 1;
            }
        }
    }
    Ok(r)
}

/// Pins a key: its owner proved it is theirs.
pub(super) fn set_verified(w: &Write<'_>, addr: &str, fpr: &str) -> Result<()> {
    let addr = normalize_addr(addr);
    touch(w, &addr, "", ContactOrigin::Manual)?;
    w.run("UPDATE contacts SET fingerprint=?1, verified=1 WHERE addr=?2", (fpr, &addr))?;
    w.record(kind::CONTACT_VERIFY, &payload! {"addr": addr, "fpr": fpr})
}

/// `pattern` is an address, or `@domain` for everyone there.
pub fn block(w: &Write<'_>, pattern: &str) -> Result<()> {
    let norm = normalize_addr(pattern);
    if norm.contains('@') {
        w.run(
            "INSERT OR IGNORE INTO blocklist(pattern_norm, pattern, created_at) VALUES(?1, ?2, ?3)",
            (&norm, pattern.trim(), now_ms()),
        )?;
        w.record(kind::BLOCK, &payload! {"pattern": norm})?;
    }
    Ok(())
}

pub fn unblock(w: &Write<'_>, pattern: &str) -> Result<()> {
    let norm = normalize_addr(pattern);
    w.run("DELETE FROM blocklist WHERE pattern_norm=?1", [&norm])?;
    w.record(kind::UNBLOCK, &payload! {"pattern": norm})
}

pub fn blocklist(conn: &Connection) -> Result<Vec<String>> {
    Ok(conn.column("SELECT pattern FROM blocklist ORDER BY pattern_norm", [])?)
}

pub fn is_blocked(conn: &Connection, addr: &str) -> Result<bool> {
    let addr = normalize_addr(addr);
    let domain = addr.find('@').map_or("", |i| &addr[i..]);
    Ok(conn.has("SELECT 1 FROM blocklist WHERE pattern_norm IN (?1, ?2)", [&addr, domain])?)
}
