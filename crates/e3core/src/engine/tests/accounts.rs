// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::mail::tests::ALICE;
use crate::net::Security;
use crate::net::oauth::{self, Tokens};
use crate::store::config;

#[tokio::test]
async fn accounts_are_kept_and_found_again() {
    let dir = dir();
    {
        let mut e = engine(dir.path(), Secrets::none());
        assert_eq!(e.selected(), 0);
        for id in 1..=3 {
            assert_eq!(e.create().unwrap().id(), id);
        }
        e.select(2).unwrap();
        e.select(9).unwrap();
        e.remove(3).await.unwrap();
        assert_eq!(e.selected(), 2);
    }
    let list = dir.path().join("accounts-2/accounts.json");
    {
        let mut e = engine(dir.path(), Secrets::none());
        assert_eq!((e.accounts().len(), e.selected()), (2, 2));
        // A number is not given twice.
        assert_eq!(e.create().unwrap().id(), 4);
        e.remove(4).await.unwrap();
    }
    for damage in ["", "{\"accounts\":"] {
        std::fs::write(&list, damage).unwrap();
        let mut e = engine(dir.path(), Secrets::none());
        assert_eq!(e.accounts().iter().map(Account::id).collect::<Vec<_>>(), [1, 2]);
        e.select(2).unwrap();
    }
    // What is left of an account that was not deleted whole is not taken for
    // a new one.
    std::fs::create_dir(dir.path().join("accounts-2/5")).unwrap();
    std::fs::remove_file(&list).unwrap();
    let mut e = engine(dir.path(), Secrets::none());
    assert_eq!(e.accounts().len(), 2);
    let ids = [e.create().unwrap().id(), e.create().unwrap().id(), e.create().unwrap().id()];
    assert_eq!(ids, [3, 4, 6]);
}

/// The C++ version's accounts can be in the same data directory (ADR 0028).
#[tokio::test]
async fn an_older_version_beside_it_is_left_alone() {
    let dir = dir();
    let list = dir.path().join("accounts/accounts.json");
    let theirs = r#"{"accounts":[1],"selected":1,"next_id":2}"#;
    std::fs::create_dir_all(dir.path().join("accounts/1")).unwrap();
    std::fs::write(&list, theirs).unwrap();
    let mut e = engine(dir.path(), Secrets::none());
    assert!(e.accounts().is_empty() && e.closed().is_empty());
    e.create().unwrap();
    assert_eq!(std::fs::read_to_string(&list).unwrap(), theirs);
    assert_eq!(std::fs::read_dir(dir.path().join("accounts/1")).unwrap().count(), 0);
}

#[tokio::test]
async fn settings_are_stored_and_secrets_apart() {
    for keyring in [None, Some(FakeKeyring::default())] {
        let dir = dir();
        let secrets = keyring.clone().map_or_else(Secrets::none, Secrets::with);
        let mut e = engine(dir.path(), secrets);
        let a = e.create().unwrap();
        assert!(!a.is_configured().unwrap());
        let mut s = settings(ALICE, Incoming::Pop3, 995, 465);
        s.incoming.security = Security::Tls;
        s.incoming.trust = Trust::Pinned("ab".repeat(32));
        s.smtp.user = "other".into();
        s.auth = Auth::Password { incoming: "hunter2".into(), smtp: "hunter3".into() };
        a.configure(&s).unwrap();
        assert!(a.is_configured().unwrap());
        assert!(a.settings().unwrap() == s);
        assert_eq!(a.secrets_in_keyring().unwrap(), keyring.is_some());
        let stored = a.mailbox.config().get(config::IN_PASSWORD).unwrap();
        assert_eq!(stored, if keyring.is_some() { "" } else { "hunter2" });

        // To a sign-in at the provider: the passwords are gone, and the
        // client is the one that the token was issued to.
        let mut provider = oauth::known("google").unwrap();
        provider.client_id = "ours".into();
        let tokens = Tokens { access: String::new(), expires: 0, refresh: Some("r1".into()), email: None };
        s.auth = Auth::OAuth { provider: Box::new(provider), tokens };
        a.configure(&s).unwrap();
        assert!(a.settings().unwrap() == s);
        assert_eq!(a.vault().read(&a.mailbox.db, Secret::IncomingPassword).unwrap(), "");
        if let Some(k) = keyring {
            assert!(!k.holds("hunter2") && k.holds("r1"));
            e.remove(1).await.unwrap();
            assert_eq!(k.names(), Vec::<String>::new());
        }
    }
}

/// Another mailbox may number its mail as the last one did.
#[tokio::test]
async fn another_mailbox_starts_from_nothing() {
    let dir = dir();
    let mut e = engine(dir.path(), Secrets::none());
    let a = e.create().unwrap();
    let mut s = settings(ALICE, Incoming::Imap, 143, 25);
    a.configure(&s).unwrap();
    let known = "INSERT INTO server_msgs(remote_key, first_seen) VALUES('imap:1:1', 0)";
    a.mailbox.db.execute(known, []).unwrap();
    s.display_name = "New".into();
    s.smtp.host = "elsewhere.test".into();
    s.incoming.user = ALICE.into(); // which it was already
    a.configure(&s).unwrap();
    assert_eq!(number(a, "SELECT count(*) FROM server_msgs"), 1);
    s.incoming.host = "elsewhere.test".into();
    a.configure(&s).unwrap();
    assert_eq!(number(a, "SELECT count(*) FROM server_msgs"), 0);
}
