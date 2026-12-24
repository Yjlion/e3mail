// SPDX-License-Identifier: MPL-2.0
//! Passwords and keys go into the system's keyring (Keychain, Credential
//! Manager, Secret Service) where there is one. Where there is none, they are
//! kept in the account's encrypted database, and Settings says so (ADR 0012).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;

use crate::crypto::seal::Key;
use crate::store::{Config, Database, Result, config};

/// Somewhere the system keeps secrets.
pub trait SecretStore: Send + Sync {
    /// False if it was not taken.
    fn write(&self, name: &str, value: &str) -> bool;
    fn read(&self, name: &str) -> Option<String>;
    fn remove(&self, name: &str);
}

/// The keyring, if this machine has one that works.
#[derive(Clone, Default)]
pub struct Secrets(Option<Arc<dyn SecretStore>>);

impl Secrets {
    pub fn none() -> Self {
        Self(None)
    }

    /// Uses `store` if it keeps what it is given.
    pub fn with(store: impl SecretStore + 'static) -> Self {
        let probe = format!("probe-{}", uuid::Uuid::new_v4());
        let works = store.write(&probe, "x") && store.read(&probe).as_deref() == Some("x");
        store.remove(&probe);
        Self(works.then(|| Arc::new(store) as _))
    }

    /// The system's, unless E3MAIL_NO_KEYCHAIN is set.
    pub fn system() -> Self {
        if std::env::var_os("E3MAIL_NO_KEYCHAIN").is_some_and(|v| !v.is_empty()) {
            return Self::none();
        }
        Self::with(system::Keyring)
    }

    pub fn available(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn write(&self, name: &str, value: &str) -> bool {
        // Read back: a key that is not really there would cost the mailbox.
        self.0.as_ref().is_some_and(|s| s.write(name, value) && s.read(name).as_deref() == Some(value))
    }

    pub(super) fn read(&self, name: &str) -> Option<String> {
        self.0.as_ref()?.read(name)
    }

    pub(super) fn remove(&self, name: &str) {
        if let Some(s) = &self.0 {
            s.remove(name);
        }
    }
}

#[cfg(target_os = "android")]
mod system {
    /// The Android Keystore.
    pub struct Keyring;

    impl super::SecretStore for Keyring {
        fn write(&self, name: &str, value: &str) -> bool {
            e3android::write_secret(name, value)
        }

        fn read(&self, name: &str) -> Option<String> {
            e3android::read_secret(name)
        }

        fn remove(&self, name: &str) {
            e3android::remove_secret(name);
        }
    }
}

#[cfg(not(target_os = "android"))]
mod system {
    use keyring::{Entry, Error, Result};

    pub struct Keyring;

    /// On a thread of its own: on Linux this waits for D-Bus, which must not
    /// happen on a thread of the async runtime.
    fn with<T: Send>(name: &str, f: impl FnOnce(Entry) -> Result<T> + Send) -> Option<T> {
        let out = std::thread::scope(|s| s.spawn(|| Entry::new("e3mail", name).and_then(f)).join());
        match out {
            Ok(Ok(v)) => Some(v),
            Ok(Err(Error::NoEntry)) | Err(_) => None,
            Ok(Err(e)) => {
                tracing::info!("the keyring does not answer: {e}");
                None
            }
        }
    }

    impl super::SecretStore for Keyring {
        fn write(&self, name: &str, value: &str) -> bool {
            with(name, |e| e.set_password(value)).is_some()
        }

        fn read(&self, name: &str) -> Option<String> {
            with(name, |e| e.get_password())
        }

        fn remove(&self, name: &str) {
            with(name, |e| e.delete_credential());
        }
    }
}

/// An account's secrets on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum Secret {
    IncomingPassword,
    SmtpPassword,
    OAuthRefresh,
    BackupKey,
    BackupDestination,
}

impl Secret {
    /// Its setting, where there is no keyring.
    fn setting(self) -> &'static str {
        match self {
            Self::IncomingPassword => config::IN_PASSWORD,
            Self::SmtpPassword => config::SMTP_PASSWORD,
            Self::OAuthRefresh => config::OAUTH_REFRESH,
            Self::BackupKey => config::BACKUP_KEY,
            Self::BackupDestination => config::BACKUP_DEST_SECRET,
        }
    }
}

/// Those that go with the account to a new device, as they are called there.
const SHARED: [(Secret, &str); 3] =
    [(Secret::IncomingPassword, "incoming"), (Secret::SmtpPassword, "smtp"), (Secret::OAuthRefresh, "oauth")];

/// What `Vault::shared` gave, on the new device.
pub(super) fn received(shared: &[(String, String)]) -> Vec<(Secret, String)> {
    let one = |(s, name): &(Secret, &str)| Some((*s, shared.iter().find(|(n, _)| n == name)?.1.clone()));
    SHARED.iter().filter_map(one).collect()
}

/// Where an account keeps its secrets.
#[derive(Clone)]
pub struct Vault {
    secrets: Secrets,
    dir: PathBuf,
    db_key: Key,
    /// The device id of the mailbox. Names in the keyring start with it, so
    /// that two data directories on one machine do not share entries.
    owner: String,
}

impl Vault {
    pub(super) fn new(secrets: Secrets, dir: &Path, db_key: &Key, owner: &str) -> Self {
        Self { secrets, dir: dir.to_path_buf(), db_key: db_key.clone(), owner: owner.to_owned() }
    }

    fn name(&self, s: Secret) -> String {
        format!("{}-{}", self.owner, s.setting())
    }

    /// Empty if there is none.
    pub fn read(&self, conn: &Connection, s: Secret) -> Result<String> {
        let config = Config::new(conn);
        if config.is_set(s.setting())? {
            return config.get(s.setting());
        }
        Ok(self.secrets.read(&self.name(s)).unwrap_or_default())
    }

    /// An empty value removes it.
    pub fn write(&self, conn: &Connection, s: Secret, value: &str) -> Result<()> {
        if !value.is_empty() && !self.secrets.write(&self.name(s), value) {
            return Config::new(conn).set(s.setting(), value);
        }
        if value.is_empty() {
            self.secrets.remove(&self.name(s));
        }
        conn.execute("DELETE FROM config WHERE key=?1", [s.setting()])?;
        Ok(())
    }

    /// What another device of the account should have, too. Backups are each
    /// device's own.
    pub(super) fn shared(&self, conn: &Connection) -> Result<Vec<(String, String)>> {
        SHARED.iter().map(|(s, name)| Ok(((*name).to_owned(), self.read(conn, *s)?))).collect()
    }

    /// For when there is no connection at hand.
    pub fn write_now(&self, s: Secret, value: &str) -> Result<()> {
        let db = Database::open(&self.dir.join("mail.db"), &self.db_key)?;
        self.write(&db, s, value)
    }

    pub(super) fn forget_all(&self) {
        for s in <Secret as strum::VariantArray>::VARIANTS {
            self.secrets.remove(&self.name(*s));
        }
    }
}
