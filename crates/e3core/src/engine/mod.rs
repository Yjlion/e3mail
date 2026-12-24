// SPDX-License-Identifier: MPL-2.0
//! The accounts, and what runs for each of them.

mod account;
pub mod at_rest;
pub mod autoconfig;
pub mod backups;
mod devices;
mod disk;
mod events;
pub mod pairing;
mod secrets;
mod settings;
#[cfg(test)]
mod tests;
mod worker;

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

pub use account::Account;
pub use at_rest::{AtRest, Guard};
pub use devices::Devices;
use events::Events;
pub use events::{Event, State, Status};
pub use secrets::{Secret, SecretStore, Secrets, Vault};
pub use settings::{Auth, Endpoint, Incoming, Settings, Side, check};
pub use worker::{Error as WorkerError, Pass, Round};

use crate::mail;
use crate::mime::headers::normalize_addr;
use crate::store::config;
use crate::util::paths;

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error(transparent)]
    AtRest(#[from] at_rest::Error),
    #[error(transparent)]
    Mail(#[from] mail::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.to_path_buf();
    move |source| Error::Io { path, source }
}

const LIST: &str = "accounts.json";

/// An account that was put together beside the others, for
/// `Engine::take_in`. Dropped, it is deleted.
pub struct Staged {
    _work: TempDir,
    dir: PathBuf,
    secrets: Vec<(Secret, String)>,
}

impl Staged {
    fn new(root: &Path, prefix: &str) -> std::io::Result<Self> {
        let work = tempfile::Builder::new().prefix(prefix).tempdir_in(root)?;
        let dir = work.path().join("account");
        std::fs::create_dir(&dir)?;
        Ok(Self { _work: work, dir, secrets: Vec::new() })
    }

    fn dir(&self) -> &Path {
        &self.dir
    }

    /// As `Vault::shared` gave them on the other device.
    fn with_secrets(self, shared: &[(String, String)]) -> Self {
        Self { secrets: secrets::received(shared), ..self }
    }
}

/// Removes what a crash left of copies being made: they start with these. One
/// that is still being made, by another process, is younger.
fn sweep(dir: &Path) {
    const LEFT: [&str; 4] = [".join-", ".pairing-", ".backup-", ".restore-"];
    let old = SystemTime::now() - Duration::from_secs(24 * 3600);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let ours = e.file_name().to_str().is_some_and(|n| LEFT.iter().any(|l| n.starts_with(l)));
        if ours && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < old) {
            tracing::info!("removing {}, left from a copy", e.path().display());
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The accounts, as stored.
#[derive(Default, Serialize, Deserialize)]
struct List {
    accounts: Vec<i32>,
    selected: i32,
    next_id: i32,
}

/// The accounts in a data directory, each in `accounts/<id>/`. Every one of
/// them fetches, not only the one on screen: mail for a mailbox nobody is
/// looking at has still arrived.
pub struct Engine {
    root: PathBuf,
    at_rest: AtRest,
    rt: Handle,
    events: broadcast::Sender<(i32, Event)>,
    accounts: Vec<Account>,
    /// Accounts that did not open. They stay on the list: a keyring that is
    /// locked today is no reason to forget a mailbox.
    closed: Vec<(i32, OpenError)>,
    selected: i32,
    next_id: i32,
}

impl Engine {
    /// `rt` is where the accounts' tasks run. The app owns it.
    pub fn open(data_dir: &Path, at_rest: AtRest, rt: Handle) -> Result<Self> {
        let root = paths::accounts_dir(data_dir);
        std::fs::create_dir_all(&root).map_err(io(&root))?;
        sweep(&root);
        let list = read_list(&root)?;
        let mut engine = Self {
            root,
            at_rest,
            rt,
            events: broadcast::channel(1024).0,
            accounts: Vec::new(),
            closed: Vec::new(),
            selected: list.selected,
            next_id: list.accounts.iter().map(|id| id + 1).fold(list.next_id.max(1), i32::max),
        };
        for id in list.accounts {
            engine.try_open(id);
        }
        engine.settle_selection();
        Ok(engine)
    }

    fn dir(&self, id: i32) -> PathBuf {
        self.root.join(id.to_string())
    }

    fn open_account(&self, id: i32) -> Result<Account, OpenError> {
        Account::open(id, &self.dir(id), &self.at_rest, Events::new(id, self.events.clone()), &self.rt)
    }

    fn try_open(&mut self, id: i32) {
        match self.open_account(id) {
            Ok(a) => {
                self.accounts.push(a);
                self.accounts.sort_by_key(Account::id);
            }
            Err(e) => {
                tracing::error!(id, "an account does not open: {e}");
                self.closed.push((id, e));
            }
        }
    }

    /// Tries again those that did not open: the keyring may be unlocked now.
    pub fn reopen(&mut self) {
        for (id, _) in std::mem::take(&mut self.closed) {
            self.try_open(id);
        }
        self.settle_selection();
    }

    pub fn accounts(&self) -> &[Account] {
        &self.accounts
    }

    pub fn accounts_mut(&mut self) -> &mut [Account] {
        &mut self.accounts
    }

    pub fn closed(&self) -> &[(i32, OpenError)] {
        &self.closed
    }

    pub fn account(&self, id: i32) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id() == id)
    }

    pub fn account_mut(&mut self, id: i32) -> Option<&mut Account> {
        self.accounts.iter_mut().find(|a| a.id() == id)
    }

    /// The one on screen. 0 if there is none.
    pub fn selected(&self) -> i32 {
        self.selected
    }

    pub fn select(&mut self, id: i32) -> Result<()> {
        if id != self.selected && self.account(id).is_some() {
            self.selected = id;
            self.save()?;
        }
        Ok(())
    }

    fn settle_selection(&mut self) {
        if self.account(self.selected).is_none() {
            self.selected = self.accounts.first().map_or(0, Account::id);
        }
    }

    /// What happens in any of the accounts, with its id.
    pub fn subscribe(&self) -> broadcast::Receiver<(i32, Event)> {
        self.events.subscribe()
    }

    /// Where accounts live. What is staged for `adopt` must be on the same
    /// file system.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn at_rest(&self) -> &AtRest {
        &self.at_rest
    }

    pub fn create(&mut self) -> Result<&mut Account> {
        let id = self.fresh_id();
        self.add(id)
    }

    /// Never one that has a directory, whatever is in it.
    fn fresh_id(&self) -> i32 {
        (self.next_id..).find(|id| !self.dir(*id).exists()).expect("there are ids left")
    }

    /// Takes in a directory filled elsewhere: a restore, or pairing.
    pub fn adopt(&mut self, staged: &Path) -> Result<&mut Account> {
        let id = self.fresh_id();
        let dir = self.dir(id);
        std::fs::rename(staged, &dir).map_err(io(&dir))?;
        self.add(id)
    }

    /// Whether an account with this address is here already.
    pub fn has(&self, addr: &str) -> bool {
        self.accounts.iter().any(|a| {
            a.mailbox.config().get(config::ADDR).is_ok_and(|here| normalize_addr(&here) == normalize_addr(addr))
        })
    }

    /// Takes in what `pairing::join` or `backups::restore` brought.
    pub fn take_in(&mut self, staged: Staged) -> Result<&mut Account> {
        let a = self.adopt(&staged.dir)?;
        for (which, value) in &staged.secrets {
            a.vault().write(&a.mailbox.db, *which, value).map_err(|e| OpenError::Mail(e.into()))?;
        }
        Ok(a)
    }

    fn add(&mut self, id: i32) -> Result<&mut Account> {
        self.next_id = id + 1;
        self.accounts.push(self.open_account(id)?);
        self.selected = id;
        self.save()?;
        Ok(self.accounts.last_mut().expect("just added"))
    }

    /// Deletes an account and its mail from this device, opened or not.
    pub async fn remove(&mut self, id: i32) -> Result<()> {
        if let Some(i) = self.accounts.iter().position(|a| a.id() == id) {
            let mut a = self.accounts.remove(i);
            a.stop().await;
            a.vault().forget_all();
        } else if let Some(i) = self.closed.iter().position(|(c, _)| *c == id) {
            self.closed.remove(i);
        } else {
            return Ok(());
        }
        // Off the list first: half a directory is worse than a stray one.
        self.settle_selection();
        self.save()?;
        let dir = self.dir(id);
        self.at_rest.forget(&dir);
        std::fs::remove_dir_all(&dir).map_err(io(&dir))
    }

    /// Whether an account waits for the passphrase.
    pub fn is_locked(&self) -> bool {
        self.closed.iter().any(|(_, e)| matches!(e, OpenError::AtRest(at_rest::Error::Passphrase)))
    }

    /// Opens what is locked with this passphrase. False if it opens nothing.
    pub fn unlock(&mut self, passphrase: &str) -> Result<bool> {
        let opens = |(id, e): &(i32, OpenError)| {
            matches!(e, OpenError::AtRest(at_rest::Error::Passphrase)) && self.at_rest.opens(&self.dir(*id), passphrase)
        };
        if passphrase.is_empty() || !self.closed.iter().any(opens) {
            return Ok(false);
        }
        // If changing the passphrase was interrupted, some accounts have the
        // old one. Those open already now get the one just given, so that in
        // the end there is one again.
        self.at_rest.set_passphrase(passphrase);
        self.guard_all()?;
        self.reopen();
        Ok(true)
    }

    /// Sets, changes or, when empty, removes the passphrase of all accounts.
    /// All must be open: one that is locked would keep the old one.
    pub fn set_passphrase(&mut self, passphrase: &str) -> Result<()> {
        if self.is_locked() {
            return Err(OpenError::from(at_rest::Error::Passphrase).into());
        }
        self.at_rest.set_passphrase(passphrase);
        self.guard_all()
    }

    fn guard_all(&self) -> Result<()> {
        for a in &self.accounts {
            self.at_rest.guard(a.dir(), a.key()).map_err(OpenError::from)?;
        }
        Ok(())
    }

    /// One that does not start does not keep the others from it.
    pub fn start_all(&mut self) {
        for a in &mut self.accounts {
            if let Err(e) = a.start() {
                tracing::warn!(id = a.id(), "an account does not start: {e}");
            }
        }
    }

    pub async fn stop_all(&mut self) {
        for a in &mut self.accounts {
            a.stop().await;
        }
    }

    fn save(&self) -> Result<()> {
        let mut accounts: Vec<i32> =
            self.accounts.iter().map(Account::id).chain(self.closed.iter().map(|(id, _)| *id)).collect();
        accounts.sort_unstable();
        let list = List { accounts, selected: self.selected, next_id: self.next_id };
        let path = self.root.join(LIST);
        let write = || -> std::io::Result<()> {
            let mut f = tempfile::NamedTempFile::new_in(&self.root)?;
            f.write_all(&serde_json::to_vec_pretty(&list)?)?;
            f.as_file().sync_all()?;
            f.persist(&path)?;
            Ok(())
        };
        write().map_err(io(&path))
    }
}

/// The list, or if it is lost or damaged, what is in the directory.
fn read_list(root: &Path) -> Result<List> {
    let path = root.join(LIST);
    match std::fs::read(&path) {
        Ok(json) => match serde_json::from_slice(&json) {
            Ok(list) => return Ok(list),
            Err(e) => tracing::error!("the list of accounts is damaged: {e}"),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io(&path)(e)),
    }
    let mut accounts: Vec<i32> = std::fs::read_dir(root)
        .map_err(io(root))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .filter(|id| root.join(id.to_string()).join("mail.db").exists())
        .collect();
    accounts.sort_unstable();
    Ok(List { accounts, ..Default::default() })
}
