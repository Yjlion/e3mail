// SPDX-License-Identifier: MPL-2.0
//! Encrypted backups (ADR 0020).

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use e3core::backup::{Error, Place};
use e3core::crypto::seal::KdfParams;
use e3core::engine::{Account, Engine, backups};
use e3core::net::oauth;
use serde_json::json;

use crate::args::Repository;
use crate::{ASK, english, print, sign_in};

fn place(json: &str) -> Result<Place> {
    serde_json::from_str(json).context("--dest is not a place for backups")
}

/// What the person has to trust first is shown, for them to compare. The rest
/// are errors.
fn ask(e: Error) -> Result<ExitCode> {
    match e {
        Error::HostKey { fingerprint, changed } => print(&json!({
            "host_key": fingerprint,
            "changed": changed,
            "hint": "check it, then add \"hostKey\" to --dest",
        }))?,
        Error::Certificate(info) => print(&json!({
            "certificate": info.sha256,
            "hint": "check it, then add \"pin\" to --dest",
        }))?,
        e => return Err(e.into()),
    }
    Ok(ExitCode::from(ASK))
}

pub async fn set_up(a: &mut Account, to: Repository) -> Result<ExitCode> {
    let (mut place, mut secret) = (place(&to.dest)?, to.dest_secret);
    let sign_in_at = match &mut place {
        Place::GDrive(drive) => Some(("google", &mut drive.client)),
        Place::OneDrive(client) => Some(("microsoft", client)),
        _ => None,
    };
    if let Some((id, client)) = sign_in_at.filter(|_| secret.is_empty()) {
        let provider = oauth::for_backups(id).with_context(|| {
            format!("this build cannot sign in with {id}; set E3MAIL_OAUTH_{}_ID", id.to_uppercase())
        })?;
        client.client_id.clone_from(&provider.client_id);
        client.client_secret.clone_from(&provider.client_secret);
        client.token_url.clone_from(&provider.token_url);
        secret = sign_in(provider, "").await?.refresh.unwrap_or_default();
    }
    if to.passphrase.is_empty() {
        bail!("the passphrase is empty");
    }
    let opened = match backups::open_or_create(place, &secret, &to.passphrase, KdfParams::fresh()).await {
        Ok(opened) => opened,
        Err(Error::Passphrase) => bail!("there are backups there already, and the passphrase does not open them"),
        Err(e) => return ask(e),
    };
    a.set_up_backups(&opened)?;
    print(&json!({"set_up": true}))?;
    Ok(ExitCode::SUCCESS)
}

pub async fn now(a: &Account) -> Result<ExitCode> {
    let out = match a.back_up(|_, _| ()) {
        Ok(running) => running.await,
        Err(e) => Err(e),
    };
    let r = out.as_ref().ok().cloned().unwrap_or_default();
    print(&json!({
        "ok": out.is_ok(),
        "error": out.as_ref().err().map(ToString::to_string).unwrap_or_default(),
        "snapshot": r.snapshot,
        "uploaded": r.sent,
        "reused": r.reused,
        "bytes": r.bytes,
        "damaged": r.damaged,
    }))?;
    Ok(if out.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

pub async fn list(a: &Account) -> Result<ExitCode> {
    let repository = a.backups()?;
    let me = repository.device_tag(a.mailbox.ops.device_id());
    let snapshots: Vec<_> = repository
        .snapshots()
        .await?
        .into_iter()
        .map(|s| json!({"snapshot": s.name, "created": english::iso(s.created), "this_device": s.device == me}))
        .collect();
    let last = a.last_backup()?;
    print(&json!({"snapshots": snapshots, "last": last.at.map(english::iso), "last_error": last.problem}))?;
    Ok(ExitCode::SUCCESS)
}

pub fn forget(a: &mut Account) -> Result<ExitCode> {
    a.forget_backups()?;
    print(&json!({"set_up": false}))?;
    Ok(ExitCode::SUCCESS)
}

pub async fn restore(
    engine: &mut Engine,
    from: Repository,
    snapshot: Option<String>,
    name: Option<String>,
) -> Result<ExitCode> {
    let opened = match backups::open(place(&from.dest)?, &from.dest_secret, &from.passphrase).await {
        Ok(opened) => opened,
        Err(e) => return ask(e),
    };
    let name = crate::device_name(name);
    let restored = backups::restore(engine.root(), opened.repository(), snapshot.as_deref(), &name, |_, _| ()).await?;
    // Two of them here would share the mail between them, each with a part.
    if engine.has(&restored.account) {
        bail!("{} is on this device already", restored.account);
    }
    let a = engine.take_in(restored.staged)?;
    print(&json!({"id": a.id(), "addr": restored.account, "snapshot": restored.snapshot, "lost": restored.lost}))?;
    Ok(ExitCode::SUCCESS)
}
