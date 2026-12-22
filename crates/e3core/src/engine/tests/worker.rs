// SPDX-License-Identifier: MPL-2.0
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use e3_testsupport::{FakeMailServer, FakeOAuthServer};
use tokio::sync::broadcast::Receiver;

use super::*;
use crate::mail::tests::{ALICE, BOB, draft};
use crate::mail::{MessageState, Tag, compose, contacts, search};
use crate::net;
use crate::net::oauth::{self, Tokens};
use crate::store::config;
use crate::sync::devices;
use crate::util::now_ms;

fn numbered(i: usize) -> Vec<u8> {
    format!("From: a@b.test\r\nTo: {ALICE}\r\nSubject: number {i}\r\nMessage-ID: <m{i}@b.test>\r\n\r\ntext {i}\r\n")
        .into()
}

fn has(a: &Account, i: usize) -> bool {
    number(a, &format!("SELECT count(*) FROM messages WHERE message_id='m{i}@b.test'")) == 1
}

fn messages(a: &Account) -> i64 {
    number(a, "SELECT count(*) FROM messages")
}

/// One round, as the CLI does it.
async fn sync(a: &Account) -> Round {
    a.pass().unwrap().once().await.unwrap()
}

struct Setup {
    srv: FakeMailServer,
    e: Engine,
    news: Receiver<(i32, Event)>,
    _dir: TempDir,
}

impl Setup {
    /// Alice's account, with `there` messages on the server before it.
    async fn new(protocol: Incoming, there: usize) -> Self {
        let srv = FakeMailServer::start().await;
        srv.add_user(ALICE, "pw");
        srv.add_user(BOB, "pw");
        for i in 0..there {
            srv.deliver(ALICE, &numbered(i));
        }
        let dir = dir();
        let mut e = engine(dir.path(), Secrets::none());
        let news = e.subscribe();
        let s = settings(ALICE, protocol, port(&srv, protocol), srv.smtp_port);
        e.create().unwrap().configure(&s).unwrap();
        Self { srv, e, news, _dir: dir }
    }

    fn a(&mut self) -> &mut Account {
        &mut self.e.accounts_mut()[0]
    }

    fn set(&mut self, key: &str, value: &str) {
        self.a().mailbox.config().set(key, value).unwrap();
    }

    fn on_server(&self) -> usize {
        self.srv.mailbox(ALICE).len()
    }

    /// Ids of the new mail announced so far.
    fn announced(&mut self) -> Vec<i64> {
        std::iter::from_fn(|| self.news.try_recv().ok())
            .filter_map(|(_, e)| if let Event::NewMail(id) = e { Some(id) } else { None })
            .collect()
    }

    async fn until_status(&mut self, what: &str, f: impl Fn(&Status) -> bool) {
        until(what, || f(&self.e.accounts()[0].state().status)).await;
    }

    fn queue(&mut self, to: &str, subject: &str) -> i64 {
        self.a().mailbox.write(|w| compose::queue(w, &draft(to, subject, "text"))).unwrap()
    }
}

fn port(srv: &FakeMailServer, protocol: Incoming) -> u16 {
    match protocol {
        Incoming::Imap => srv.imap_port,
        Incoming::Pop3 => srv.pop3_port,
    }
}

fn online(s: &Status) -> bool {
    matches!(s, Status::Online)
}

#[tokio::test]
async fn the_first_sync_pages_newest_first() {
    let mut t = Setup::new(Incoming::Imap, 250).await;
    // A round is new mail, then the newest page of what was there.
    assert_eq!(sync(t.a()).await.older, 150);
    assert_eq!(messages(t.a()), 100);
    assert!(has(t.a(), 249) && has(t.a(), 150) && !has(t.a(), 149));

    // New mail goes first, also in between, and is not "found there".
    t.set(config::SERVER_RETENTION, "keep");
    t.set(config::SERVER_KEEP_DAYS, "30");
    t.srv.deliver(ALICE, &numbered(1000));
    assert_eq!(sync(t.a()).await.older, 50);
    assert!(has(t.a(), 1000) && has(t.a(), 50) && !has(t.a(), 49));

    // A new connection resumes where the last stopped: nothing twice.
    assert_eq!(sync(t.a()).await.older, 0);
    assert_eq!(messages(t.a()), 251);
    assert_eq!(t.srv.counts().fetch, 251);
    assert_eq!(t.on_server(), 251);

    // A new UIDVALIDITY reads it all again and adds nothing. Each copy keeps
    // what it was: the 250 were there before, the new one is still
    // retention's to delete.
    t.srv.switch(|s| s.uid_validity = 778);
    assert_eq!(sync(t.a()).await.older, 151);
    assert_eq!(sync(t.a()).await.older, 51);
    t.set(config::SERVER_KEEP_DAYS, "0");
    assert_eq!(sync(t.a()).await.older, 0);
    assert_eq!(messages(t.a()), 251);
    assert_eq!(t.on_server(), 250);
    assert!(!t.srv.mailbox(ALICE).iter().any(|m| contains(m, "m1000@")));
}

#[tokio::test]
async fn only_what_arrives_is_news() {
    let mut t = Setup::new(Incoming::Imap, 150).await;
    t.a().mailbox.write(|w| contacts::create(w, "a@b.test", "")).unwrap();
    t.a().start().unwrap();
    until("the worker goes on from page to page", || messages(&t.e.accounts()[0]) == 150).await;
    until("it says so", || t.e.accounts()[0].state().older == 0).await;
    assert_eq!(t.announced(), Vec::<i64>::new());
    t.srv.deliver(ALICE, &numbered(500));
    until("new mail comes through IDLE", || messages(&t.e.accounts()[0]) == 151).await;
    t.a().stop().await;
    let news = t.announced();
    assert_eq!(news.len(), 1);
    assert!(search::list(&t.a().mailbox.db, &Tag::Inbox.into()).unwrap().iter().any(|m| m.id == news[0]));
}

#[tokio::test]
async fn retention_spares_what_was_there_before() {
    for protocol in [Incoming::Imap, Incoming::Pop3] {
        let mut t = Setup::new(protocol, 3).await;
        t.set(config::SERVER_RETENTION, "delete");
        sync(t.a()).await;
        assert_eq!((messages(t.a()), t.on_server()), (3, 3), "{protocol:?}");
        t.srv.deliver(ALICE, &numbered(10));
        sync(t.a()).await;
        assert_eq!((messages(t.a()), t.on_server()), (4, 3), "{protocol:?}");
        // One deleted here for good is still deleted there.
        t.set(config::SERVER_RETENTION, "never");
        t.srv.deliver(ALICE, &numbered(11));
        sync(t.a()).await;
        assert_eq!(t.on_server(), 4);
        t.a().mailbox.db.execute("DELETE FROM messages WHERE message_id='m11@b.test'", []).unwrap();
        t.set(config::SERVER_RETENTION, "delete");
        sync(t.a()).await;
        assert_eq!(t.on_server(), 3, "{protocol:?}");
    }
}

/// Of a first download by POP3 that broke off, the rest was there before too.
#[tokio::test]
async fn an_interrupted_first_download_deletes_nothing() {
    let mut t = Setup::new(Incoming::Pop3, 200).await;
    t.set(config::SERVER_RETENTION, "delete");
    t.a().start().unwrap();
    until("some of it is here", || messages(&t.e.accounts()[0]) >= 3).await;
    t.a().stop().await;
    assert!(messages(t.a()) < 200, "it was over before it was interrupted");
    sync(t.a()).await;
    sync(t.a()).await;
    assert_eq!((messages(t.a()), t.on_server()), (200, 200));
}

#[tokio::test]
async fn deleting_waits_for_every_device() {
    let mut t = Setup::new(Incoming::Imap, 0).await;
    sync(t.a()).await;
    t.set(config::SERVER_RETENTION, "delete");
    t.a().mailbox.write(|w| devices::remember(w, "other", "B", None)).unwrap();
    t.srv.deliver(ALICE, &numbered(1));
    sync(t.a()).await;
    assert_eq!((messages(t.a()), t.on_server()), (1, 1));
    let ack = "INSERT INTO server_acks(remote_key, device) SELECT remote_key, 'other' FROM server_msgs";
    t.a().mailbox.db.execute(ack, []).unwrap();
    sync(t.a()).await;
    assert_eq!(t.on_server(), 0);
    // Without the other one, nothing waits.
    t.srv.deliver(ALICE, &numbered(2));
    sync(t.a()).await;
    assert_eq!(t.on_server(), 1);
    t.a().mailbox.write(|w| devices::unpair(w, "other")).unwrap();
    sync(t.a()).await;
    assert_eq!(t.on_server(), 0);
}

#[tokio::test]
async fn stopping_does_not_wait_for_the_server() {
    let mut t = Setup::new(Incoming::Imap, 0).await;
    t.a().start().unwrap();
    t.until_status("online", online).await;
    tokio::time::sleep(Duration::from_millis(200)).await; // into IDLE
    t.srv.switch(|s| s.stalled = true);
    // It leaves IDLE for this, and then waits for an answer in vain.
    t.srv.deliver(ALICE, &numbered(1));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = Instant::now();
    t.a().stop().await;
    assert!(before.elapsed() < Duration::from_secs(2));
    assert!(matches!(t.a().state().status, Status::Offline(None)));
}

/// When `stop` returns, the files can be moved or deleted.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_written_after_stopping() {
    let mut t = Setup::new(Incoming::Imap, 300).await;
    for _ in 0..5 {
        let before = messages(t.a());
        t.a().start().unwrap();
        until("it is at work", || messages(&t.e.accounts()[0]) > before).await;
        t.a().stop().await;
        let n = messages(t.a());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(messages(t.a()), n);
    }
    let dir = t.a().dir().to_path_buf();
    t.a().start().unwrap();
    t.e.remove(1).await.unwrap();
    assert!(!dir.exists());
}

#[tokio::test]
async fn queued_mail_goes_at_once_when_woken() {
    let mut t = Setup::new(Incoming::Imap, 0).await;
    t.a().start().unwrap();
    t.until_status("online", online).await;
    let id = t.queue(BOB, "hello");
    t.a().sync_now().unwrap();
    until("Bob has it", || t.srv.mailbox(BOB).len() == 1).await;
    t.a().stop().await;
    let sent = std::iter::from_fn(|| t.news.try_recv().ok()).any(|(_, e)| matches!(e, Event::Sent(s) if s == id));
    assert!(sent);
}

/// Being offline says nothing about a message, however long it lasts.
#[tokio::test]
async fn a_server_out_of_reach_is_not_held_against_the_mail() {
    let mut t = Setup::new(Incoming::Imap, 1).await;
    let good = t.a().settings().unwrap();
    let mut bad = good.clone();
    bad.smtp.port = 1;
    t.a().configure(&bad).unwrap();
    let id = t.queue(BOB, "hello");
    for _ in 0..12 {
        let round = sync(t.a()).await;
        assert!(matches!(round.unsent.as_deref(), Some(WorkerError::Net(Side::Smtp, _))));
    }
    // Mail comes in all the same.
    assert!(has(t.a(), 0));
    assert_eq!(number(t.a(), "SELECT attempts FROM outbox"), 0);
    t.a().configure(&good).unwrap();
    assert!(sync(t.a()).await.unsent.is_none());
    assert_eq!(t.srv.mailbox(BOB).len(), 1);
    assert_eq!(search::detail(&t.a().mailbox.db, id).unwrap().unwrap().state, MessageState::Sent);
}

#[tokio::test]
async fn one_that_is_refused_does_not_hold_up_the_next() {
    let mut t = Setup::new(Incoming::Imap, 0).await;
    t.queue("reject@x.test", "to nobody");
    t.queue(BOB, "to Bob");
    let round = sync(t.a()).await;
    assert!(round.unsent.is_none());
    assert_eq!(t.srv.mailbox(BOB).len(), 1);
    assert_eq!(number(t.a(), "SELECT count(*) FROM outbox WHERE attempts=1"), 1);
    assert!(number(t.a(), "SELECT next_attempt FROM outbox") > now_ms());
}

#[tokio::test]
async fn a_wrong_password_asks_to_sign_in() {
    let mut t = Setup::new(Incoming::Imap, 1).await;
    let mut s = t.a().settings().unwrap();
    check(&mut s).await.unwrap();
    // Only for sending: then mail still comes in.
    s.auth = Auth::Password { incoming: "pw".into(), smtp: "wrong".into() };
    assert!(matches!(check(&mut s).await, Err((Side::Smtp, net::Error::Auth(_)))));
    t.a().configure(&s).unwrap();
    t.queue(BOB, "hello");
    t.a().start().unwrap();
    t.until_status("asked", |s| matches!(s, Status::SignIn { side: Side::Smtp, .. })).await;
    assert!(has(t.a(), 0));
    s.auth = Auth::Password { incoming: "wrong".into(), smtp: "pw".into() };
    assert!(matches!(check(&mut s).await, Err((Side::Incoming, net::Error::Auth(_)))));
    t.a().configure(&s).unwrap();
    t.a().restart().await.unwrap();
    t.until_status("asked", |s| matches!(s, Status::SignIn { side: Side::Incoming, .. })).await;
    t.a().stop().await;
}

#[tokio::test]
async fn tokens_are_renewed_rotated_and_revoked() {
    for protocol in [Incoming::Imap, Incoming::Pop3] {
        let mut t = Setup::new(protocol, 0).await;
        let provider = FakeOAuthServer::start().await;
        let srv = Arc::new(std::mem::replace(&mut t.srv, FakeMailServer::start().await));
        srv.switch(|s| s.oauth = true);
        // How many tokens the server will refuse, though they are new.
        let not_taken = Arc::new(AtomicU32::new(0));
        let (taker, refuse) = (srv.clone(), not_taken.clone());
        provider.on_issued(move |email, access| {
            if refuse.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_err() {
                taker.set_token(email, access);
            }
        });
        provider.add_refresh_token("r1", ALICE);
        let mut s = t.a().settings().unwrap();
        let mut google = oauth::known("google").unwrap();
        google.client_id = "test-client".into();
        google.token_url = provider.token_url();
        let tokens = Tokens { access: String::new(), expires: 0, refresh: Some("r1".into()), email: None };
        s.auth = Auth::OAuth { provider: Box::new(google), tokens };
        t.a().configure(&s).unwrap();

        srv.deliver(ALICE, &numbered(1));
        t.queue(BOB, "out");
        assert!(sync(t.a()).await.unsent.is_none());
        assert_eq!(provider.refreshes(), 1);
        assert!(has(t.a(), 1));
        assert_eq!(srv.envelopes().len(), 1);

        // The server stops taking it before it expires: it is renewed at
        // once. The provider's new refresh token is the one kept.
        provider.set_rotate(true);
        not_taken.store(1, Ordering::SeqCst);
        t.a().start().unwrap();
        t.until_status("online", online).await;
        assert_eq!(provider.refreshes(), 3);
        t.a().stop().await;
        let refresh = |a: &Account| match a.settings().unwrap().auth {
            Auth::OAuth { tokens, .. } => tokens.refresh.unwrap(),
            Auth::Password { .. } => panic!("it signs in with a password"),
        };
        let kept = refresh(t.a());
        assert_ne!(kept, "r1");

        // Checking the settings may use up the refresh token as well.
        let mut s = t.a().settings().unwrap();
        check(&mut s).await.unwrap();
        t.a().configure(&s).unwrap();
        assert_ne!(refresh(t.a()), kept);

        provider.revoke(&refresh(t.a()));
        srv.set_token(ALICE, "nobody's");
        t.a().start().unwrap();
        t.until_status("asked", |s| matches!(s, Status::SignIn { .. })).await;
        t.a().stop().await;
    }
}

/// After a refused sign-in it waits half an hour, unless someone asks.
#[tokio::test]
async fn waking_tries_to_send_again() {
    let mut t = Setup::new(Incoming::Imap, 0).await;
    let mut s = t.a().settings().unwrap();
    s.smtp.user = "sender@x.test".into();
    t.a().configure(&s).unwrap();
    t.queue(BOB, "hello");
    t.a().start().unwrap();
    t.until_status("asked", |s| matches!(s, Status::SignIn { side: Side::Smtp, .. })).await;
    t.srv.add_user("sender@x.test", "pw");
    t.a().sync_now().unwrap();
    until("Bob has it", || t.srv.mailbox(BOB).len() == 1).await;
    t.until_status("online", online).await;
    t.a().stop().await;
}
