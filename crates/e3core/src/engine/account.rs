// SPDX-License-Identifier: MPL-2.0
use std::path::{Path, PathBuf};

use tokio::runtime::Handle;

use super::events::{Event, Events, State, Status};
use super::settings::{self, Link, Settings, Side};
use super::worker::{Pass, Worker};
use super::{AtRest, OpenError, Secret, Vault};
use crate::crypto::seal::Key;
use crate::mail::{Mailbox, Result};
use crate::store::config;

/// One account on this device. `mailbox` is for whoever holds the account;
/// the worker has its own connection to the same database.
pub struct Account {
    id: i32,
    dir: PathBuf,
    key: Key,
    pub mailbox: Mailbox,
    vault: Vault,
    events: Events,
    rt: Handle,
    worker: Option<Worker>,
}

impl Account {
    pub(super) fn open(
        id: i32,
        dir: &Path,
        at_rest: &AtRest,
        events: Events,
        rt: &Handle,
    ) -> std::result::Result<Self, OpenError> {
        let key = at_rest.open(dir)?;
        let mailbox = Mailbox::open(dir, &key)?;
        let vault = Vault::new(at_rest.secrets().clone(), dir, &key, mailbox.ops.device_id());
        Ok(Self { id, dir: dir.to_path_buf(), key, mailbox, vault, events, rt: rt.clone(), worker: None })
    }

    pub fn id(&self) -> i32 {
        self.id
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    pub fn is_configured(&self) -> Result<bool> {
        Ok(self.mailbox.config().get_bool(config::CONFIGURED)?)
    }

    pub fn settings(&self) -> Result<Settings> {
        settings::load(&self.mailbox.db, &self.vault)
    }

    /// Takes effect when the worker is next started.
    pub fn configure(&mut self, s: &Settings) -> Result<()> {
        self.mailbox.write(|w| settings::save(w, &self.vault, s))
    }

    /// Whether the keyring holds the secrets, and not the database.
    pub fn secrets_in_keyring(&self) -> Result<bool> {
        let c = self.mailbox.config();
        Ok(!c.is_set(config::IN_PASSWORD)? && !c.is_set(config::OAUTH_REFRESH)?)
    }

    pub fn state(&self) -> State {
        self.events.state()
    }

    /// The account's exchange with its servers, for one round or for good.
    pub fn pass(&self) -> Result<Pass> {
        let vault = self.vault.clone();
        // Stored at once: the old one no longer works.
        let link = Link::new(&self.settings()?, move |token| {
            if let Err(e) = vault.write_now(Secret::OAuthRefresh, token) {
                tracing::error!("the new sign-in token is not stored: {e}");
            }
        });
        Ok(Pass::new(Mailbox::open(&self.dir, &self.key)?, link, self.events.clone()))
    }

    pub fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    /// Does nothing without settings, or if it runs already.
    pub fn start(&mut self) -> Result<()> {
        if self.worker.is_none() && self.is_configured()? {
            self.worker = Some(Worker::start(&self.rt, self.pass()?));
        }
        Ok(())
    }

    pub async fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.stop().await;
        }
    }

    /// With settings that have changed.
    pub async fn restart(&mut self) -> Result<()> {
        self.stop().await;
        self.start()
    }

    /// There is something to send, or someone wants to know now.
    pub fn sync_now(&mut self) -> Result<()> {
        match &self.worker {
            Some(worker) => worker.wake(),
            None => self.start()?,
        }
        Ok(())
    }

    /// Accepts the certificate that was just refused, from this server only
    /// (ADR 0017). False if none was.
    pub async fn trust_refused_certificate(&mut self) -> Result<bool> {
        let Status::Certificate { side, info } = self.state().status else { return Ok(false) };
        settings::set_pin(self.mailbox.config(), side, &info.sha256)?;
        self.restart().await?;
        Ok(true)
    }

    pub async fn forget_certificate(&mut self, side: Side) -> Result<()> {
        settings::set_pin(self.mailbox.config(), side, "")?;
        self.restart().await
    }

    /// Tells whoever listens that the mailbox was changed here.
    pub fn changed(&self) {
        self.events.send(Event::Changed);
    }
}
