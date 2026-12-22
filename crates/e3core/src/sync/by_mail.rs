// SPDX-License-Identifier: MPL-2.0
//! Ops through the mailbox, for devices that are never online together
//! (ADR 0010, amended 2026-10-11). A device mails its own ops to its own
//! address, encrypted to the account's key and signed with it, under
//! `X-E3-Sync`; such mail is stored hidden and never shown. Each also says
//! what its sender holds, which is how the others learn what to send next.
//! To the server it is mail like any other, and goes when every device has it.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::apply::ops_after;
use super::session::BATCH;
use super::{Versions, apply, devices, versions};
use crate::mail::mailbox::Query;
use crate::mail::{Result, Write, compose, keyring};
use crate::store::{Op, config};

pub const HEADER: &str = "X-E3-Sync";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Parcel {
    v: u32,
    device: String,
    ops: Vec<Op>,
    /// Full: answer, so that the rest can follow.
    more: bool,
    have: Versions,
}

/// Puts one sync mail in the outbox if a device that is not connected lacks
/// ops of this one, or the rest of a full batch. False if nothing was due.
pub fn queue_if_due(w: &mut Write<'_>, connected: &HashSet<String>) -> Result<bool> {
    let me = w.ops.device_id().to_owned();
    // The least that any absent device is known to hold of ours.
    let mut from = None;
    for d in devices::list(w)?.iter().filter(|d| !connected.contains(&d.id)) {
        let has = devices::holds(w, &d.id)?.get(&me).copied().unwrap_or(0);
        from = Some(from.map_or(has, |f: i64| f.min(has)));
    }
    let Some(from) = from else { return Ok(false) };
    // News is any op since the last mail, but for having fetched a sync mail:
    // that would itself be mailed, fetched and acknowledged, every few
    // minutes, forever. It goes along with the next real change.
    let since = w.config().get_int(config::P2PMAILED)?.max(from);
    let news = w.has(
        "SELECT 1 FROM ops o WHERE o.device=?1 AND o.seq>?2 AND (o.kind != 'server.ack' OR NOT EXISTS (
         SELECT 1 FROM server_msgs s JOIN messages m ON m.id = s.msg_id
         WHERE s.remote_key = o.payload ->> '$.key' AND m.hidden = 1))",
        (&me, since),
    )?;
    if !news && !w.config().get_bool(config::P2PMAIL_OWED)? {
        return Ok(false);
    }

    // From what the device furthest behind holds, so that each mail stands
    // on its own, whichever arrives first.
    let ops = ops_after(w, &me, from, BATCH)?;
    let have = versions(w)?;
    let full = ops.len() == BATCH;
    let (count, mailed) = (ops.len(), have.get(&me).copied().unwrap_or(0));
    let parcel = Parcel { v: VERSION, device: me, ops, more: full, have };
    let text = serde_json::to_string(&parcel).map_err(crate::store::Error::from)?;

    let addr = w.config().get(config::ADDR)?;
    let mut mail = compose::machine_mail(w, &addr, "e3mail device sync", &text)?;
    mail.extra_headers.push((HEADER.into(), "1".into()));
    let raw = compose::seal(w, &mail, &mail.content_entity(), &[])?;
    compose::queue_machine_mail(w, &mail, &raw, true)?;
    w.config().set_int(config::P2PMAILED, mailed)?;
    w.config().set_int(config::P2PMAIL_OWED, 0)?;
    w.config().set_int(config::P2PMAIL_FULL, full.into())?;
    tracing::info!(count, "mailed changes for devices that are away");
    Ok(true)
}

/// Takes a sync mail, decrypted: does what its ops say, if this account's
/// own key signed it, and remembers what its sender holds.
pub(crate) fn receive(w: &Write<'_>, text: &str, signers: &[String]) -> Result<()> {
    let Some(p) = serde_json::from_str::<Parcel>(text.trim()).ok().filter(|p| p.v == VERSION) else { return Ok(()) };
    let me = w.ops.device_id();
    if !signers.contains(&keyring::self_fingerprint(w)?) {
        tracing::warn!("ignoring device-sync mail that this account did not sign");
        return Ok(());
    }
    if p.device == me || !devices::is_paired(w, &p.device)? {
        return Ok(());
    }
    if p.more {
        w.config().set_int(config::P2PMAIL_OWED, 1)?;
    }
    let applied = apply(w, &p.ops)?;
    let held = |have: &Versions| have.get(me).copied().unwrap_or(0);
    let (before, now) = (held(&devices::holds(w, &p.device)?), held(&p.have));
    devices::set_holds(w, &p.device, &p.have)?;
    // It took some of ours but not all, as the batch was full: the rest goes
    // from where it is. Its other news needs no answer; what this device
    // holds goes along with the next mail.
    if w.config().get_bool(config::P2PMAIL_FULL)? && now > before && now < held(&versions(w)?) {
        w.config().set_int(config::P2PMAIL_OWED, 1)?;
        w.config().set_int(config::P2PMAILED, now)?;
    }
    tracing::info!(accepted = applied.accepted, "took changes mailed by another device");
    Ok(())
}
