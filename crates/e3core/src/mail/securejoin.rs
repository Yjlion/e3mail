// SPDX-License-Identifier: MPL-2.0
//! SecureJoin's setup-contact protocol, as Delta Chat speaks it (ADR 0021):
//! two people verify each other's keys by one scanning the other's invite.
//!
//! Alice shows an invite: her fingerprint, address, and two random tokens.
//! Bob scans it and writes to her (vc-request, cleartext, carrying his key).
//! She answers encrypted (vc-auth-required). If her key is the one the invite
//! named, Bob verifies her and sends the second token back encrypted
//! (vc-request-with-auth); if the token is hers and his signature is by the
//! key he names, Alice verifies him and confirms (vc-contact-confirm).
//!
//! Every handshake message is stored hidden and never shown. Invites and
//! joins travel to the account's other devices as ops, so whichever device
//! fetches the next step can answer it.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension, Row, named_params};
use serde_json::Value;
use strum::FromRepr;

use super::mailbox::{Error, Query, Result, Write};
use super::{ContactOrigin, compose, contacts, keyring, organize};
use crate::crypto::autocrypt;
use crate::crypto::pgp::normalize_fingerprint;
use crate::crypto::seal::random;
use crate::mime::HeaderList;
use crate::mime::headers::normalize_addr;
use crate::payload;
use crate::store::config;
use crate::store::oplog::{Payload, kind};
use crate::util::now_ms;
use crate::util::time::DAY_MS;

const SCHEME: &str = "OPENPGP4FPR:";
/// Delta Chat's invite links: `https://i.delta.chat/#FPR&a=...`.
const LINKS: [&str; 2] = ["https://i.delta.chat/#", "https://i.delta.chat#"];

const STEP: &str = "Secure-Join";
const INVITENUMBER: &str = "Secure-Join-Invitenumber";
const AUTH: &str = "Secure-Join-Auth";
const FINGERPRINT: &str = "Secure-Join-Fingerprint";
pub(super) const HEADERS: [&str; 4] = [STEP, INVITENUMBER, AUTH, FINGERPRINT];

/// A join is given up after this long without an answer.
pub const JOIN_TIMEOUT_MS: i64 = 7 * DAY_MS;
/// Handshake messages older than this are not answered: a device that
/// fetches an old one late must not start a conversation nobody waits for.
const ANSWER_WITHIN_MS: i64 = 7 * DAY_MS;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Invite {
    /// The inviter's key, normalised.
    pub fpr: String,
    pub addr: String,
    pub name: String,
    /// Asks for the inviter's key.
    pub invitenumber: String,
    /// Proves the joiner saw the invite.
    pub authcode: String,
}

/// Why a scanned invite cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// It is this account's own.
    OwnCode,
    Blocked(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRepr)]
#[repr(i64)]
pub enum JoinState {
    /// Waiting for their key.
    Requested = 1,
    /// Their key is verified; waiting for them to verify ours.
    AuthSent = 2,
    Done = 3,
    /// Nobody answered in time.
    Failed = -1,
}

/// An invite we scanned, and how far it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    pub invite: Invite,
    pub state: JoinState,
    pub started_at: i64,
}

/// 18 random bytes: within what Delta Chat accepts as a token.
fn new_token() -> String {
    URL_SAFE_NO_PAD.encode(random::<18>())
}

fn valid_token(s: &str) -> bool {
    (11..=32).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn valid_fingerprint(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// As Delta Chat encodes them: everything but letters, digits, `.` and `_`
/// percent-encoded, and spaces as `+`.
fn encode_param(s: &str) -> String {
    let encode = |b: u8| match b {
        b' ' => "+".to_owned(),
        b'.' | b'_' => char::from(b).to_string(),
        _ if b.is_ascii_alphanumeric() => char::from(b).to_string(),
        _ => format!("%{b:02X}"),
    };
    s.bytes().map(encode).collect()
}

fn decode_param(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&c, tail)) = rest.split_first() {
        rest = tail;
        let mut byte = [0];
        match c {
            b'%' if tail.len() >= 2 && hex::decode_to_slice(&tail[..2], &mut byte).is_ok() => {
                out.push(byte[0]);
                rest = &tail[2..];
            }
            b'+' => out.push(b' '),
            _ => out.push(c),
        }
    }
    String::from_utf8_lossy(&out).trim().to_owned()
}

impl Invite {
    /// Reads `OPENPGP4FPR:` invites, and Delta Chat's `https://i.delta.chat/#`
    /// ones. None for anything else, and for groups and channels, which
    /// e3mail does not have.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let after = |prefix: &str| {
            text.get(..prefix.len()).filter(|s| s.eq_ignore_ascii_case(prefix)).map(|_| &text[prefix.len()..])
        };
        let (fpr, params) = match after(SCHEME) {
            // Some phones percent-encode the '#'.
            Some(s) => s.split_once('#').or_else(|| s.split_once("%23"))?,
            None => LINKS.into_iter().find_map(after)?.split_once('&')?,
        };
        let mut invite = Self { fpr: normalize_fingerprint(fpr), ..Default::default() };
        for (key, value) in params.split('&').filter_map(|kv| kv.split_once('=')) {
            match key {
                "a" => invite.addr = decode_param(value),
                "n" => invite.name = decode_param(value),
                "i" => invite.invitenumber = value.to_owned(),
                "s" => invite.authcode = value.to_owned(),
                "g" | "x" | "b" | "j" => return None,
                _ => {}
            }
        }
        // A Delta Chat name cut short ends in '_'.
        if let Some(cut) = invite.name.strip_suffix('_') {
            invite.name = format!("{cut}…");
        }
        let valid = valid_fingerprint(&invite.fpr)
            && invite.addr.contains('@')
            && valid_token(&invite.invitenumber)
            && valid_token(&invite.authcode);
        valid.then_some(invite)
    }

    /// The text of the QR code.
    pub fn format(&self) -> String {
        let mut out = format!("{SCHEME}{}#a={}", self.fpr, encode_param(&self.addr));
        if !self.name.is_empty() {
            let name: String = self.name.chars().take(25).collect();
            out += &format!("&n={}", encode_param(&name));
        }
        out + &format!("&i={}&s={}", self.invitenumber, self.authcode)
    }
}

/// This account's invite: the same one each time until `renew_invite`.
pub fn invite(w: &mut Write<'_>) -> Result<Invite> {
    let fpr = keyring::ensure_self(w)?;
    let current = w
        .prepare_cached(
            "SELECT invitenumber, authcode FROM sj_invites WHERE revoked=0 ORDER BY created_at DESC LIMIT 1",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (invitenumber, authcode) = match current {
        Some(tokens) => tokens,
        None => {
            let tokens = (new_token(), new_token());
            write_invite(w, &tokens.0, &tokens.1, now_ms(), false)?;
            tokens
        }
    };
    let config = w.config();
    let (addr, name) = (config.get(config::ADDR)?, config.get(config::DISPLAY_NAME)?);
    Ok(Invite { fpr, addr, name, invitenumber, authcode })
}

/// A new invite. Codes shown before stop working.
pub fn renew_invite(w: &mut Write<'_>) -> Result<Invite> {
    let old: Vec<(String, String, i64)> = w
        .prepare_cached("SELECT invitenumber, authcode, created_at FROM sj_invites WHERE revoked=0")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (invitenumber, authcode, at) in old {
        write_invite(w, &invitenumber, &authcode, at, true)?;
    }
    invite(w)
}

fn write_invite(w: &Write<'_>, invitenumber: &str, authcode: &str, at: i64, revoked: bool) -> Result<()> {
    let p = payload! {"i": invitenumber, "s": authcode, "at": at, "revoked": revoked};
    apply_invite(w, &p)?;
    w.record(kind::SECURE_JOIN_INVITE, &p)
}

fn text<'p>(p: &'p Payload, key: &str) -> &'p str {
    p.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(p: &Payload, key: &str) -> i64 {
    p.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// Without telling the other devices, as for `apply_join`.
pub fn apply_invite(w: &Write<'_>, p: &Payload) -> Result<()> {
    let (invitenumber, authcode) = (text(p, "i"), text(p, "s"));
    if valid_token(invitenumber) && valid_token(authcode) {
        w.run(
            "INSERT INTO sj_invites(invitenumber, authcode, created_at, revoked) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(invitenumber) DO UPDATE SET revoked=excluded.revoked",
            (invitenumber, authcode, number(p, "at"), p.get("revoked") == Some(&Value::Bool(true))),
        )?;
    }
    Ok(())
}

pub fn apply_join(w: &Write<'_>, p: &Payload) -> Result<()> {
    let addr = normalize_addr(text(p, "addr"));
    if !addr.contains('@') || JoinState::from_repr(number(p, "state")).is_none() {
        return Ok(());
    }
    w.prepare_cached(
        "INSERT OR REPLACE INTO sj_joins(addr, name, fpr, invitenumber, authcode, state, started_at)
         VALUES(:addr, :name, :fpr, :number, :code, :state, :at)",
    )?
    .execute(named_params! {
        ":addr": addr,
        ":name": text(p, "name"),
        ":fpr": text(p, "fpr"),
        ":number": text(p, "i"),
        ":code": text(p, "s"),
        ":state": number(p, "state"),
        ":at": number(p, "at"),
    })?;
    Ok(())
}

fn write_join(w: &Write<'_>, invite: &Invite, state: JoinState, started_at: i64) -> Result<()> {
    let p = payload! {
        "addr": normalize_addr(&invite.addr), "name": invite.name, "fpr": invite.fpr, "i": invite.invitenumber,
        "s": invite.authcode, "state": state as i64, "at": started_at,
    };
    apply_join(w, &p)?;
    w.record(kind::SECURE_JOIN_JOIN, &p)
}

const JOINS: &str = "SELECT addr, name, fpr, invitenumber, authcode, state, started_at FROM sj_joins";

fn read_join(r: &Row<'_>) -> rusqlite::Result<Join> {
    let invite =
        Invite { addr: r.get(0)?, name: r.get(1)?, fpr: r.get(2)?, invitenumber: r.get(3)?, authcode: r.get(4)? };
    let state = JoinState::from_repr(r.get(5)?).unwrap_or(JoinState::Failed);
    Ok(Join { invite, state, started_at: r.get(6)? })
}

pub fn join_for(conn: &Connection, addr: &str) -> Result<Option<Join>> {
    let sql = format!("{JOINS} WHERE addr=?1");
    Ok(conn.prepare_cached(&sql)?.query_row([normalize_addr(addr)], read_join).optional()?)
}

/// Newest first.
pub fn joins(conn: &Connection) -> Result<Vec<Join>> {
    let sql = format!("{JOINS} ORDER BY started_at DESC");
    Ok(conn.prepare_cached(&sql)?.query_map([], read_join)?.collect::<Result<_, _>>()?)
}

/// Gives up joins that waited too long. Returns how many.
pub fn expire(w: &Write<'_>, now: i64) -> Result<usize> {
    let mut stale = joins(w)?;
    stale.retain(|j| {
        matches!(j.state, JoinState::Requested | JoinState::AuthSent) && j.started_at < now - JOIN_TIMEOUT_MS
    });
    for j in &stale {
        write_join(w, &j.invite, JoinState::Failed, j.started_at)?;
    }
    Ok(stale.len())
}

/// Starts verifying the person who made `invite`. `Error::Join` says why it
/// cannot.
pub fn join(w: &mut Write<'_>, invite: &Invite) -> Result<()> {
    let me = keyring::ensure_self(w)?;
    if invite.fpr == me || contacts::is_self(w, &invite.addr)? {
        return Err(Error::Join(Refusal::OwnCode));
    }
    if contacts::is_blocked(w, &invite.addr)? {
        return Err(Error::Join(Refusal::Blocked(invite.addr.clone())));
    }
    contacts::touch(w, &invite.addr, &invite.name, ContactOrigin::Manual)?;
    // Already holding the key the invite names: straight to the token, as
    // Delta Chat does. Otherwise ask for the key first.
    if w.ensure_key(&invite.fpr)? && w.pgp.can_encrypt_to(&invite.fpr) {
        verify_and_send_token(w, invite, now_ms())
    } else {
        send(w, &invite.addr, "vc-request", &[(INVITENUMBER, &invite.invitenumber)], None)?;
        write_join(w, invite, JoinState::Requested, now_ms())
    }
}

fn verify_and_send_token(w: &mut Write<'_>, invite: &Invite, started_at: i64) -> Result<()> {
    let me = keyring::ensure_self(w)?;
    contacts::set_verified(w, &invite.addr, &invite.fpr)?;
    organize::release_held(w, &invite.addr)?;
    let headers = [(AUTH, invite.authcode.as_str()), (FINGERPRINT, &me)];
    send(w, &invite.addr, "vc-request-with-auth", &headers, Some(&invite.fpr))?;
    write_join(w, invite, JoinState::AuthSent, started_at)
}

/// Queues one handshake message, encrypted to `peer` if there is one.
fn send(w: &mut Write<'_>, to: &str, step: &str, headers: &[(&str, &str)], peer: Option<&str>) -> Result<()> {
    let mut mail = compose::machine_mail(w, to, "Secure-Join", &format!("Secure-Join: {step}"))?;
    let headers = [(STEP, step)].iter().chain(headers).map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
    let raw = match peer {
        Some(fpr) => {
            // The step and its secrets only inside the encryption. The peer's
            // own key, gossiped back, tells them the message was meant for
            // them (Delta Chat checks it against surreptitious forwarding).
            mail.inner_headers = headers;
            let key = w.pgp.export_autocrypt(fpr, to)?;
            mail.extra_headers.push(("Autocrypt-Gossip".into(), autocrypt::format(to, &key, false)));
            let entity = mail.content_entity();
            compose::seal(w, &mail, &entity, &[fpr.to_owned()])?
        }
        None => {
            mail.extra_headers.extend(headers);
            mail.build()
        }
    };
    compose::queue_machine_mail(w, &mail, &raw, peer.is_some())?;
    tracing::info!(step, "queued a SecureJoin step");
    Ok(())
}

/// Whether a message is a step of a handshake.
pub(super) fn is_handshake(headers: &HeaderList) -> bool {
    headers.has(STEP) || headers.has(INVITENUMBER)
}

pub(super) struct Incoming<'a> {
    /// With those the encryption protects in place of the outer ones.
    pub headers: &'a HeaderList,
    /// Autocrypt-Gossip from inside the encryption.
    pub gossip: Vec<&'a [u8]>,
    pub from: &'a str,
    pub encrypted: bool,
    pub signers: &'a [String],
    pub date: i64,
}

impl Incoming<'_> {
    fn header(&self, name: &str) -> String {
        self.headers.text(name)
    }

    /// Encrypted, signed by `fpr`, and with our own key gossiped back to us.
    /// Anything less is not a step of a handshake with that key.
    fn authentic(&self, w: &mut Write<'_>, fpr: &str) -> Result<bool> {
        if !self.encrypted || fpr.is_empty() || !self.signers.iter().any(|s| s == fpr) {
            return Ok(false);
        }
        let me = keyring::self_fingerprint(w)?;
        for gossip in self.gossip.iter().filter_map(|g| autocrypt::parse(g)) {
            if contacts::is_self(w, &gossip.addr)? && w.pgp.import(&gossip.keydata).is_ok_and(|f| f.contains(&me)) {
                return Ok(true);
            }
        }
        tracing::warn!("SecureJoin step without our own key gossiped back; ignored");
        Ok(false)
    }
}

/// Takes the next step for a handshake message, after the keys it carries
/// were learned.
pub(super) fn receive(w: &mut Write<'_>, m: &Incoming<'_>) -> Result<()> {
    let from = normalize_addr(m.from);
    if m.date < now_ms() - ANSWER_WITHIN_MS
        || !from.contains('@')
        || contacts::is_self(w, &from)?
        || contacts::is_blocked(w, &from)?
    {
        return Ok(());
    }
    let step = m.header(STEP);

    // Alice: someone scanned our invite and asks for our key. The request is
    // cleartext; it carried the joiner's key in its Autocrypt header, which
    // is learned by now. Answering reveals nothing but that key exchange.
    let invitenumber = m.header(INVITENUMBER);
    if !invitenumber.is_empty() {
        let fpr = contacts::get(w, &from)?.map(|c| c.fingerprint).unwrap_or_default();
        if !w.has("SELECT 1 FROM sj_invites WHERE invitenumber=?1 AND revoked=0", [&invitenumber])? {
            tracing::warn!("SecureJoin request with an unknown invite");
        } else if !w.ensure_key(&fpr)? || !w.pgp.can_encrypt_to(&fpr) {
            tracing::warn!("SecureJoin request without a usable key");
        } else {
            let step = if step.starts_with("vg-") { "vg-auth-required" } else { "vc-auth-required" };
            send(w, &from, step, &[], Some(&fpr))?;
        }
        return Ok(());
    }

    let join = join_for(w, &from)?;
    match (step.as_str(), join) {
        // Bob: the inviter answered. It counts only if it came from the key
        // the invite named, which makes that key verified.
        ("vc-auth-required", Some(j)) if j.state == JoinState::Requested => {
            if m.authentic(w, &j.invite.fpr)? {
                verify_and_send_token(w, &j.invite, j.started_at)?;
            }
        }
        // Alice: the joiner proves they saw the invite, signed by the key
        // they name. That key becomes verified.
        ("vc-request-with-auth", _) => {
            let fpr = normalize_fingerprint(&m.header(FINGERPRINT));
            if !m.authentic(w, &fpr)? {
                tracing::warn!("SecureJoin token not encrypted or not signed by the key it names");
            } else if !w.has("SELECT 1 FROM sj_invites WHERE authcode=?1 AND revoked=0", [m.header(AUTH)])? {
                tracing::warn!("SecureJoin token that is not ours");
            } else {
                contacts::set_verified(w, &from, &fpr)?;
                organize::release_held(w, &from)?;
                send(w, &from, "vc-contact-confirm", &[], Some(&fpr))?;
            }
        }
        ("vc-contact-confirm", Some(j)) if j.state != JoinState::Done && m.authentic(w, &j.invite.fpr)? => {
            let known = contacts::get(w, &from)?;
            if known.is_none_or(|c| !c.verified || c.fingerprint != j.invite.fpr) {
                contacts::set_verified(w, &from, &j.invite.fpr)?;
            }
            write_join(w, &j.invite, JoinState::Done, j.started_at)?;
        }
        // Group steps, deprecated acknowledgements, anything newer: hidden
        // and left alone.
        _ => {}
    }
    Ok(())
}
