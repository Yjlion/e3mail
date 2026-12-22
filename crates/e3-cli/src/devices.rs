// SPDX-License-Identifier: MPL-2.0
//! The account's other devices.

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use e3core::engine::pairing::{self, Code, Progress};
use e3core::engine::{Account, Engine};
use e3core::store::config;
use e3core::sync;
use serde_json::json;

use crate::{english, print};

pub fn list(a: &Account) -> Result<ExitCode> {
    let devices: Vec<_> = sync::devices::list(&a.mailbox.db)?
        .into_iter()
        .map(|d| {
            json!({"device": d.id, "name": d.name, "endpoint": d.node,
                   "last_seen": d.last_seen.map(english::iso)})
        })
        .collect();
    print(&json!({
        "device": a.mailbox.ops.device_id(),
        "name": a.mailbox.config().get(config::DEVICE_NAME)?,
        "devices": devices,
    }))?;
    Ok(ExitCode::SUCCESS)
}

pub async fn mail_changes(a: &mut Account) -> Result<ExitCode> {
    let queued = a.mail_changes()?;
    if queued && let Some(e) = a.pass()?.once().await?.unsent {
        bail!("the changes wait in the outbox: {e}");
    }
    print(&json!({"queued": queued}))?;
    Ok(ExitCode::SUCCESS)
}

async fn ask(question: String) -> Result<bool> {
    eprint!("{question} [y/N] ");
    std::io::stderr().flush().context("cannot ask")?;
    let answer = tokio::task::spawn_blocking(|| {
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer).map(|_| answer)
    });
    Ok(answer.await??.trim().to_lowercase().starts_with('y'))
}

pub async fn offer(a: &mut Account, yes: bool) -> Result<ExitCode> {
    let out = offer_to(a, yes).await;
    a.stop_devices().await;
    let message = match &out {
        Ok(name) => format!("{name} is a device of this account now"),
        Err(e) => english::error(e),
    };
    print(&json!({"paired": out.is_ok(), "message": message}))?;
    Ok(if out.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// The name of the device that joined.
async fn offer_to(a: &mut Account, yes: bool) -> Result<String> {
    let addr = a.mailbox.config().get(config::ADDR)?;
    let offer = a.offer()?.await?;
    print(&json!({"code": offer.code().to_string()}))?;
    let who = offer.requested().await?;
    let name = who.name.clone();
    if !yes {
        let question = format!("Allow \"{}\" to become a device of {addr}?", printable(&name));
        let allowed = tokio::select! {
            allowed = ask(question) => allowed?,
            () = who.gone() => bail!("the other device gave up"),
        };
        if !allowed {
            who.deny();
            bail!("it was not allowed");
        }
    }
    who.allow(|_| ()).await?;
    Ok(name)
}

/// The other device chose its name: it must not draw on the terminal.
fn printable(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).collect()
}

pub async fn join(engine: &mut Engine, code: &str, name: Option<String>) -> Result<ExitCode> {
    let code: Code = code.trim().parse()?;
    if engine.has(&code.account) {
        bail!("{} is on this device already", code.account);
    }
    let asked = |p| {
        if p == Progress::Asked {
            eprintln!("waiting for {} to be allowed on the other device", printable(&code.account));
        }
    };
    let joined = pairing::join(engine.root(), &code, &crate::device_name(name), asked).await;
    let out = match joined {
        Ok(staged) => engine.take_in(staged).map(|a| a.id()).map_err(anyhow::Error::from),
        Err(e) => Err(e.into()),
    };
    let message = out.as_ref().map_or_else(english::error, |_| format!("this is a device of {} now", code.account));
    print(&json!({"paired": out.is_ok(), "message": message, "id": out.as_ref().ok()}))?;
    Ok(if out.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
