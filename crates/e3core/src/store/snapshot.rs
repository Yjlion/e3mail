// SPDX-License-Identifier: MPL-2.0
use std::path::Path;

use super::{Database, Result, config};
use crate::crypto::seal::Key;

/// A consistent copy of an account's database at `path`, without the settings
/// that belong to this device alone, encrypted with `snapshot_key` (ADR 0023):
/// the copy never carries the account's own key. Pairing sends it; backups
/// seal it.
pub fn snapshot(db: &Database, db_key: &Key, path: &Path, snapshot_key: &Key) -> Result<()> {
    db.execute("VACUUM INTO ?1", [path.to_string_lossy()])?;
    // The copy is encrypted as the database is; it then gets a key of its own.
    let mut snap = Database::open_as_is(path, db_key)?;
    for key in config::DEVICE_ONLY {
        snap.execute("DELETE FROM config WHERE key=?1", [key])?;
    }
    snap.rekey(snapshot_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Config, Error};

    #[test]
    fn leaves_the_device_and_its_key_behind() {
        let dir = tempfile::tempdir().unwrap();
        let (key, snap_key) = (Key::random(), Key::random());
        let db = Database::open(&dir.path().join("mail.db"), &key).unwrap();
        Config::new(&db).set(config::ADDR, "alice@e3.test").unwrap();
        Config::new(&db).set(config::IN_PASSWORD, "hunter2").unwrap();
        let path = dir.path().join("it's a copy.db");
        snapshot(&db, &key, &path, &snap_key).unwrap();

        assert!(matches!(Database::open(&path, &key), Err(Error::WrongKey)));
        let snap = Database::open(&path, &snap_key).unwrap();
        assert_eq!(Config::new(&snap).get(config::ADDR).unwrap(), "alice@e3.test");
        assert!(!Config::new(&snap).is_set(config::IN_PASSWORD).unwrap());
        assert_eq!(Config::new(&db).get(config::IN_PASSWORD).unwrap(), "hunter2");
    }
}
