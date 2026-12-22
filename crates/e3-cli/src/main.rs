// SPDX-License-Identifier: MPL-2.0
//! e3mail-cli: the engine the app uses, without a screen. One command each
//! time, JSON on stdout, and what went wrong on stderr. `sync` does one round
//! and returns, so that scripts and tests can take accounts step by step.

mod accounts;
mod args;
mod backups;
mod devices;
mod english;
mod mailbox;

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use e3core::engine::{Account, AtRest, Engine, Secrets};
use e3core::net::oauth::{Provider, SignIn, Tokens};
use e3core::util::paths;
use serde_json::Value;
use tracing_subscriber::EnvFilter;

use args::{Cli, Command, Repository};

/// Something has to be trusted first.
const ASK: u8 = 3;

/// Written at once: whoever reads it may be waiting for it.
fn write(out: &[u8]) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(out).and_then(|()| stdout.flush()).context("cannot write the answer")
}

fn print(v: &Value) -> Result<()> {
    write(format!("{v:#}\n").as_bytes())
}

fn device_name(given: Option<String>) -> String {
    given.unwrap_or_else(|| gethostname::gethostname().to_string_lossy().into_owned())
}

/// Signs in with a browser, which the person opens.
async fn sign_in(provider: Provider, hint: &str) -> Result<Tokens> {
    let signing_in = SignIn::start(provider, hint).await?;
    eprintln!("Open this in a browser on this machine to sign in:\n\n{}\n", signing_in.url);
    Ok(signing_in.finish("Signed in. You can close this page and go back to e3mail.").await?)
}

/// The passphrase comes from the environment and not the command line, which
/// other people on this machine can read.
fn open(data_dir: &Path) -> Result<Engine> {
    let at_rest = AtRest::new(Secrets::system());
    let mut engine = Engine::open(data_dir, at_rest, tokio::runtime::Handle::current())?;
    if engine.is_locked() {
        let given = std::env::var("E3MAIL_PASSPHRASE").unwrap_or_default();
        if !engine.unlock(&given)? || engine.is_locked() {
            bail!("the accounts are guarded by a passphrase; set E3MAIL_PASSPHRASE");
        }
    }
    for (id, e) in engine.closed() {
        eprintln!("e3mail-cli: account {id} does not open: {e}");
    }
    Ok(engine)
}

async fn run(cli: Cli) -> Result<ExitCode> {
    let data_dir = paths::data_dir(cli.data_dir.as_deref()).context("no data directory")?;
    // Those that need no account.
    let command = match cli.command {
        Command::Discover { addr } => return accounts::discover(&addr).await,
        Command::Cert { protocol, in_host, in_port, in_security } => {
            return accounts::certificate(protocol, in_host, in_port, in_security).await;
        }
        command => command,
    };
    let mut engine = open(&data_dir)?;
    let command = match command {
        Command::Accounts => return accounts::list(&engine),
        Command::AtRest => return accounts::at_rest(&engine),
        Command::SetPassphrase => return accounts::set_passphrase(&mut engine),
        Command::Add(add) => return accounts::add(&mut engine, *add).await,
        Command::PairJoin { code, device_name } => return devices::join(&mut engine, &code, device_name).await,
        Command::Restore { id: None, dest: Some(dest), dest_secret, passphrase, snapshot, device_name } => {
            let from = Repository { dest, dest_secret, passphrase: passphrase.unwrap_or_default() };
            return backups::restore(&mut engine, from, snapshot, device_name).await;
        }
        command => command,
    };
    let id = cli.account.unwrap_or(engine.selected());
    let account: &mut Account = engine.account_mut(id).context("no such account; add one first")?;
    match command {
        Command::Sync => accounts::sync(account).await,
        Command::Run { seconds } => accounts::run(account, seconds).await,
        Command::Devices => devices::list(account),
        Command::FallbackNow => devices::mail_changes(account).await,
        Command::PairOffer { yes } => devices::offer(account, yes).await,
        Command::BackupSetup { to } => backups::set_up(account, to).await,
        Command::BackupNow => backups::now(account).await,
        Command::BackupList => backups::list(account).await,
        Command::BackupForget => backups::forget(account),
        command => mailbox::run(&mut account.mailbox, command),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("error"));
    let colours = std::io::stderr().is_terminal();
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(colours).init();
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("e3mail-cli: {e}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(run(cli)).unwrap_or_else(|e| {
        eprintln!("e3mail-cli: {}", english::error(&e));
        ExitCode::FAILURE
    })
}
