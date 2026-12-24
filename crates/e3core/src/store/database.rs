// SPDX-License-Identifier: MPL-2.0
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, TransactionBehavior};

use super::{Error, Result, schema};
use crate::crypto::seal::Key;

/// One connection to an account's database. The worker and the UI each have
/// their own on the same file.
pub struct Database {
    conn: Connection,
    path: PathBuf,
}

impl Database {
    /// Opens (creating if needed) and migrates. The file is encrypted page by
    /// page under `key` (ADR 0023); a wrong key is `Error::WrongKey`.
    pub fn open(path: &Path, key: &Key) -> Result<Self> {
        let mut db = Self::open_as_is(path, key)?;
        schema::migrate(&mut db)?;
        Ok(db)
    }

    /// Opens without migrating.
    pub(super) fn open_as_is(path: &Path, key: &Key) -> Result<Self> {
        let conn = Connection::open(path)?;
        // So the worker and the UI thread can share one file.
        conn.busy_timeout(Duration::from_secs(10))?;
        // A wrong key is an answer here, not something to print about.
        conn.execute_batch("PRAGMA cipher_log_level=NONE")?;
        conn.pragma_update(None, "key", raw_key(key).as_str())?;
        // The key is checked on first read; read now, to fail here.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(())).map_err(|e| {
            match e.sqlite_error_code() {
                Some(ErrorCode::NotADatabase) => Error::WrongKey,
                _ => e.into(),
            }
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;",
        )?;
        Ok(Self { conn, path: path.to_path_buf() })
    }

    /// Re-encrypts in place. Only on a connection that has the file to itself.
    pub fn rekey(&mut self, key: &Key) -> Result<()> {
        self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
        self.conn.pragma_update(None, "rekey", raw_key(key).as_str())?;
        self.conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        Ok(())
    }

    /// Starts a write transaction, which rolls back unless committed. It takes
    /// the write lock at once, so it never fails halfway for a lock.
    pub fn transaction(&mut self) -> Result<Tx<'_>> {
        Ok(Tx(self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn user_version(&self) -> Result<usize> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize)
    }
}

/// Reads go straight to the connection. Changes a person would see need a
/// `Tx`, because `OpLog::record` does.
impl Deref for Database {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

/// A write transaction. Functions that change the mailbox take one, so the
/// change and the op that describes it commit together.
pub struct Tx<'a>(rusqlite::Transaction<'a>);

impl Tx<'_> {
    pub fn commit(self) -> Result<()> {
        Ok(self.0.commit()?)
    }
}

impl Deref for Tx<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0
    }
}

/// SQLCipher's form for a key used as it is, without stretching: ours are
/// random already.
fn raw_key(key: &Key) -> zeroize::Zeroizing<String> {
    zeroize::Zeroizing::new(format!("x'{}'", key.to_hex().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(db: &Connection, table: &str) -> i64 {
        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn encrypted_and_only_its_key_opens_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let key = Key::random();
        {
            let db = Database::open(&path, &key).unwrap();
            db.execute("INSERT INTO msg_fts(subject, body, people) VALUES('Grüße', 'needle-in-the-clear', '')", [])
                .unwrap();
            // Diacritics do not matter to a search.
            let n: i64 = db
                .query_row("SELECT count(*) FROM msg_fts WHERE msg_fts MATCH 'grusse OR gruße'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1);
            for f in std::fs::read_dir(dir.path()).unwrap() {
                let bytes = std::fs::read(f.unwrap().path()).unwrap();
                assert!(!bytes.windows(9).any(|w| w == b"needle-in"));
                assert!(!bytes.starts_with(b"SQLite format 3"));
            }
        }
        assert!(matches!(Database::open(&path, &Key::random()), Err(Error::WrongKey)));
        assert_eq!(count(&Database::open(&path, &key).unwrap(), "msg_fts"), 1);
    }

    #[test]
    fn rekeying_locks_out_the_old_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let (old, new) = (Key::random(), Key::random());
        let mut db = Database::open(&path, &old).unwrap();
        db.rekey(&new).unwrap();
        assert_eq!(count(&db, "labels"), 1);
        drop(db);
        assert!(matches!(Database::open(&path, &old), Err(Error::WrongKey)));
        assert_eq!(count(&Database::open(&path, &new).unwrap(), "labels"), 1);
    }

    #[test]
    fn a_dropped_transaction_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("mail.db"), &Key::random()).unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO threads(last_activity) VALUES(1)", []).unwrap();
        drop(tx);
        assert_eq!(count(&db, "threads"), 0);
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO threads(last_activity) VALUES(1)", []).unwrap();
        tx.commit().unwrap();
        assert_eq!(count(&db, "threads"), 1);
    }

    #[test]
    fn migrating_twice_is_harmless_and_a_newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let key = Key::random();
        assert_eq!(Database::open(&path, &key).unwrap().user_version().unwrap(), schema::CURRENT);
        let db = Database::open(&path, &key).unwrap();
        assert_eq!(count(&db, "labels"), 1);
        db.pragma_update(None, "user_version", 99).unwrap();
        drop(db);
        assert!(matches!(Database::open(&path, &key), Err(Error::NewerSchema(99))));
    }
}
