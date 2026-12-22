// SPDX-License-Identifier: MPL-2.0
//! The database and blobs encrypted at rest (ADR 0023).

use super::super::at_rest::{Error, guard, stage};
use super::*;
use crate::crypto::seal::Key;
use crate::mail::compose;
use crate::mail::tests::{BOB, draft};
use crate::mime::Attachment;
use crate::store::{self, Database, snapshot};

const SECRET: &str = "the plan is under the third stone";

fn write_draft(a: &mut Account) {
    let mut d = draft(BOB, "plans", SECRET);
    d.attachments = vec![Attachment {
        filename: "plan.txt".into(),
        mime_type: "text/plain".into(),
        data: format!("attached {SECRET}").into(),
    }];
    a.mailbox.write(|w| compose::save_draft(w, &d)).unwrap();
    a.mailbox.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
}

#[tokio::test]
async fn nothing_is_on_the_disk_in_the_clear() {
    let dir = dir();
    let mut e = engine(dir.path(), Secrets::none());
    let a = e.create().unwrap();
    write_draft(a);
    // Neither the text nor the attachment, nor its hash as a file name.
    assert!(!contains(&everything(a.dir()), SECRET));
    let sha: String = a.mailbox.db.one("SELECT blob FROM attachments LIMIT 1", []).unwrap().unwrap();
    assert!(!a.dir().join("blobs").join(&sha).exists());
    assert_eq!(a.mailbox.blobs.get(&sha).unwrap(), format!("attached {SECRET}").as_bytes());
    // No keyring: the key is in the file, which says so.
    assert_eq!(guard(a.dir()).unwrap(), Some(Guard::None));
    assert!(contains(&everything(a.dir()), &a.key().to_hex()));

    let path = a.dir().join("mail.db");
    assert!(matches!(Database::open(&path, &Key::random()), Err(store::Error::WrongKey)));
    // A copy for a backup or a new device has a key of its own.
    let (copy, own) = (dir.path().join("copy.db"), Key::random());
    snapshot(&a.mailbox.db, a.key(), &copy, &own).unwrap();
    assert!(matches!(Database::open(&copy, a.key()), Err(store::Error::WrongKey)));
    let n = Database::open(&copy, &own).unwrap().one("SELECT count(*) FROM messages", []).unwrap();
    assert_eq!(n, Some(1_i64));
}

#[tokio::test]
async fn a_passphrase_guards_the_keys() {
    let dir = dir();
    let (path, key);
    {
        let mut e = engine(dir.path(), Secrets::none());
        let a = e.create().unwrap();
        (path, key) = (a.dir().to_path_buf(), a.key().to_hex());
        e.create().unwrap();
        e.set_passphrase("correct horse").unwrap();
    }
    assert_eq!(guard(&path).unwrap(), Some(Guard::Passphrase));
    assert!(!contains(&everything(&path), &key));

    let mut e = engine(dir.path(), Secrets::none());
    assert!(e.is_locked() && e.accounts().is_empty());
    // One that is locked would keep the old passphrase, unnoticed.
    assert!(e.set_passphrase("other").is_err());
    assert!(!e.unlock("").unwrap());
    assert!(!e.unlock("wrong horse").unwrap());
    assert!(e.unlock("correct horse").unwrap());
    assert!(!e.is_locked());
    assert_eq!(e.accounts().len(), 2);
    assert_eq!(e.accounts()[0].key().to_hex(), key);

    e.set_passphrase("").unwrap();
    assert_eq!(guard(&path).unwrap(), Some(Guard::None));
    drop(e);
    assert_eq!(engine(dir.path(), Secrets::none()).accounts().len(), 2);
}

/// Changing the passphrase of two accounts, stopped after the first.
#[tokio::test]
async fn an_interrupted_change_of_passphrase_locks_nobody_out() {
    let dir = dir();
    {
        let mut e = engine(dir.path(), Secrets::none());
        e.create().unwrap();
        e.create().unwrap();
        e.set_passphrase("old").unwrap();
        let mut new = AtRest::new(Secrets::none());
        new.set_passphrase("new");
        new.guard(e.accounts()[0].dir(), e.accounts()[0].key()).unwrap();
    }
    let mut e = engine(dir.path(), Secrets::none());
    assert!(e.unlock("new").unwrap());
    assert!(e.is_locked());
    assert!(e.unlock("old").unwrap());
    assert!(!e.is_locked());
    drop(e);
    let mut e = engine(dir.path(), Secrets::none());
    assert!(e.unlock("old").unwrap());
    assert_eq!(e.accounts().len(), 2);
}

#[tokio::test]
async fn the_keyring_holds_the_key_where_there_is_one() {
    let dir = dir();
    let keyring = FakeKeyring::default();
    let secrets = Secrets::with(keyring.clone());
    let (path, key);
    {
        let a = &mut engine(dir.path(), secrets.clone());
        let a = a.create().unwrap();
        (path, key) = (a.dir().to_path_buf(), a.key().to_hex());
    }
    assert_eq!(guard(&path).unwrap(), Some(Guard::Keyring));
    assert!(!contains(&everything(&path), &key) && keyring.holds(&key));

    // Another data directory on the same machine, with an account 1 too.
    let other = tempfile::tempdir().unwrap();
    engine(other.path(), secrets.clone()).create().unwrap();
    assert!(keyring.holds(&key));

    // Locked: the account stays on the list, also when the list is written.
    keyring.lock(true);
    {
        let mut e = engine(dir.path(), secrets.clone());
        assert!(e.accounts().is_empty() && !e.is_locked());
        assert!(matches!(e.closed(), [(1, OpenError::AtRest(Error::Keyring))]));
        assert_eq!(e.create().unwrap().id(), 2);
        keyring.lock(false);
        e.reopen();
        assert_eq!(e.accounts().iter().map(Account::id).collect::<Vec<_>>(), [1, 2]);
    }

    // A passphrase takes the key out of the keyring, and gives it back.
    let mut e = engine(dir.path(), secrets);
    assert_eq!(e.accounts()[0].key().to_hex(), key);
    e.set_passphrase("horse").unwrap();
    assert!(!keyring.holds(&key));
    e.set_passphrase("").unwrap();
    assert!(keyring.holds(&key));
    e.remove(1).await.unwrap();
    assert!(!keyring.holds(&key) && !path.exists());
}

#[tokio::test]
async fn a_lost_key_is_not_replaced() {
    let dir = dir();
    let path = engine(dir.path(), Secrets::none()).create().unwrap().dir().to_path_buf();
    for damage in [None, Some("{"), Some("{\"guard\":\"none\",\"key\":\"12\"}")] {
        std::fs::remove_file(path.join("key.json")).unwrap_or_default();
        if let Some(text) = damage {
            std::fs::write(path.join("key.json"), text).unwrap();
        }
        let e = engine(dir.path(), Secrets::none());
        assert!(matches!(e.closed(), [(1, OpenError::AtRest(Error::Damaged))]), "{damage:?}");
        let now = std::fs::read_to_string(path.join("key.json")).ok();
        assert_eq!(now.as_deref(), damage);
    }
}

#[tokio::test]
async fn what_was_staged_is_guarded_when_it_is_opened() {
    let dir = dir();
    let keyring = FakeKeyring::default();
    let mut e = engine(dir.path(), Secrets::with(keyring.clone()));
    let staged = e.root().join("staged");
    std::fs::create_dir(&staged).unwrap();
    let key = stage(&staged).unwrap();
    crate::mail::Mailbox::open(&staged, &key).unwrap();
    let a = e.adopt(&staged).unwrap();
    assert_eq!(a.key().to_hex(), key.to_hex());
    assert_eq!(guard(a.dir()).unwrap(), Some(Guard::Keyring));
    assert!(!contains(&everything(a.dir()), &key.to_hex()));
}

#[cfg(unix)]
#[tokio::test]
async fn only_this_user_reads_the_key() {
    use std::os::unix::fs::PermissionsExt;
    let dir = dir();
    let mut e = engine(dir.path(), Secrets::none());
    let file = e.create().unwrap().dir().join("key.json");
    assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);
}
