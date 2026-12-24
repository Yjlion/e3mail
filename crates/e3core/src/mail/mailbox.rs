// SPDX-License-Identifier: MPL-2.0
use std::ops::Deref;
use std::path::Path;

use rusqlite::types::FromSql;
use rusqlite::{Connection, OptionalExtension, Params};

use super::policy::{self, Readiness};
use super::{SendEncryption, calendar, keyring, securejoin};
use crate::crypto::pgp::{self, Pgp};
use crate::crypto::seal::Key;
use crate::store::oplog::Payload;
use crate::store::{self, BlobStore, Config, Database, OpLog, Tx};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] store::Error),
    #[error(transparent)]
    Pgp(#[from] pgp::Error),
    #[error("the message cannot be sent as asked: {0:?}")]
    Refused(policy::Refusal),
    #[error("the calendar cannot do that: {0:?}")]
    Calendar(calendar::Refusal),
    #[error("verifying cannot start: {0:?}")]
    Join(securejoin::Refusal),
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(e.into())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// One account's mail on this device: the database, the blobs beside it, its
/// keys, and its end of the op log. Each thread that uses it opens its own.
pub struct Mailbox {
    pub db: Database,
    pub blobs: BlobStore,
    pub pgp: Pgp,
    pub ops: OpLog,
}

impl Mailbox {
    pub fn open(dir: &Path, key: &Key) -> Result<Self> {
        let db = Database::open(&dir.join("mail.db"), key)?;
        let blobs = BlobStore::open(&dir.join("blobs"), key)?;
        let ops = OpLog::open(&db)?;
        let mut pgp = Pgp::new();
        keyring::load_all(&db, &mut pgp)?;
        Ok(Self { db, blobs, pgp, ops })
    }

    pub fn config(&self) -> Config<'_> {
        Config::new(&self.db)
    }

    /// Whether a message to these would be encrypted, and may go at all.
    pub fn readiness<'r>(
        &mut self,
        recipients: impl IntoIterator<Item = &'r str>,
        padlock: SendEncryption,
    ) -> Result<Readiness> {
        policy::evaluate(&self.db, &mut self.pgp, recipients, padlock)
    }

    /// Changes the mailbox: everything `f` does, or nothing if it fails.
    pub fn write<T>(&mut self, f: impl FnOnce(&mut Write<'_>) -> Result<T>) -> Result<T> {
        let tx = self.db.transaction()?;
        let mut w = Write { tx, blobs: &self.blobs, pgp: &mut self.pgp, ops: &self.ops };
        let out = f(&mut w)?;
        w.tx.commit()?;
        Ok(out)
    }
}

/// A change under way. Functions that change the mailbox take one, so what
/// belongs together, and the ops that describe it, commit together.
pub struct Write<'a> {
    tx: Tx<'a>,
    pub blobs: &'a BlobStore,
    pub pgp: &'a mut Pgp,
    pub ops: &'a OpLog,
}

impl Write<'_> {
    pub fn config(&self) -> Config<'_> {
        Config::new(&self.tx)
    }

    /// Tells the other devices.
    pub fn record(&self, kind: &str, payload: &Payload) -> Result<()> {
        self.ops.record(&self.tx, kind, payload)?;
        Ok(())
    }

    /// Loads a key if it is stored. False if there is none that can be read.
    pub fn ensure_key(&mut self, fpr: &str) -> Result<bool> {
        keyring::ensure(&self.tx, self.pgp, fpr)
    }

    pub fn readiness<'r>(
        &mut self,
        recipients: impl IntoIterator<Item = &'r str>,
        padlock: SendEncryption,
    ) -> Result<Readiness> {
        policy::evaluate(&self.tx, self.pgp, recipients, padlock)
    }

    /// Something that may fail without taking the rest of the change with it.
    /// None if it did, and then nothing of it remains.
    pub fn attempt<T>(&mut self, what: &str, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<Option<T>> {
        self.execute_batch("SAVEPOINT attempt")?;
        let out = match f(self) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("{what}: {e}");
                self.execute_batch("ROLLBACK TO attempt")?;
                None
            }
        };
        self.execute_batch("RELEASE attempt")?;
        Ok(out)
    }
}

impl Deref for Write<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.tx
    }
}

/// Queries of one column, with their statement cached.
pub(crate) trait Query {
    /// The first row, if there is one.
    fn one<T: FromSql>(&self, sql: &str, params: impl Params) -> rusqlite::Result<Option<T>>;
    fn column<T: FromSql>(&self, sql: &str, params: impl Params) -> rusqlite::Result<Vec<T>>;
    fn has(&self, sql: &str, params: impl Params) -> rusqlite::Result<bool>;
    /// Changes rows, and returns how many.
    fn run(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize>;
}

impl Query for Connection {
    fn one<T: FromSql>(&self, sql: &str, params: impl Params) -> rusqlite::Result<Option<T>> {
        self.prepare_cached(sql)?.query_row(params, |r| r.get(0)).optional()
    }

    fn column<T: FromSql>(&self, sql: &str, params: impl Params) -> rusqlite::Result<Vec<T>> {
        self.prepare_cached(sql)?.query_map(params, |r| r.get(0))?.collect()
    }

    fn has(&self, sql: &str, params: impl Params) -> rusqlite::Result<bool> {
        self.prepare_cached(sql)?.exists(params)
    }

    fn run(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }
}

/// NULL for an empty string.
pub(crate) fn non_empty(s: &str) -> Option<&str> {
    Some(s).filter(|s| !s.is_empty())
}
