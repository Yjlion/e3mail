// SPDX-License-Identifier: MPL-2.0
//! Devices of one account over real Iroh endpoints on this machine, with the
//! relay off: nothing here reaches out.

use e3_testsupport::FakeMailServer;

use super::super::pairing::{self, Code, Offer, Progress};
use super::*;
use crate::mail::tests::{ALICE, BOB, draft};
use crate::mail::{Detail, MessageState, Tag, compose, contacts, organize, search};
use crate::net::oauth::{self, Tokens};
use crate::store::config;
use crate::store::oplog::kind;
use crate::sync::{devices, node};
use crate::util::now_ms;

struct Setup {
    srv: FakeMailServer,
    /// Alice's first device, with Bob's account beside hers.
    a: Engine,
    dir: TempDir,
}

fn alice(e: &mut Engine) -> &mut Account {
    &mut e.accounts_mut()[0]
}

fn id(a: &Account) -> String {
    a.mailbox.ops.device_id().to_owned()
}

fn connected(a: &Engine, b: &Engine) -> bool {
    let sees = |x: &Engine, y: &Engine| {
        x.accounts()[0].devices().is_some_and(|d| d.connected().contains(&id(&y.accounts()[0])))
    };
    sees(a, b) && sees(b, a)
}

fn paired(a: &Account, device: &str) -> bool {
    devices::is_paired(&a.mailbox.db, device).unwrap()
}

fn find(a: &Account, subject: &str) -> Option<Detail> {
    let sql = "SELECT id FROM messages WHERE subject=?1";
    let id: i64 = a.mailbox.db.one(sql, [subject]).unwrap()?;
    search::detail(&a.mailbox.db, id).unwrap()
}

async fn fetch(a: &Account) {
    a.pass().unwrap().once().await.unwrap();
}

impl Setup {
    async fn new() -> Self {
        let srv = FakeMailServer::start().await;
        let dir = dir();
        let mut a = engine(&dir.path().join("A"), Secrets::none());
        for addr in [ALICE, BOB] {
            srv.add_user(addr, "pw");
            let account = a.create().unwrap();
            account.configure(&settings(addr, Incoming::Imap, srv.imap_port, srv.smtp_port)).unwrap();
            account.mailbox.config().set(config::P2PRELAY, "off").unwrap();
            account.mailbox.config().set(config::P2PLOOPBACK, "1").unwrap();
        }
        alice(&mut a).mailbox.write(|w| organize::accept(w, BOB)).unwrap();
        fetch(alice(&mut a)).await;
        Self { srv, a, dir }
    }

    async fn bob_writes(&mut self, subject: &str) {
        let bob = &mut self.a.accounts_mut()[1];
        bob.mailbox.write(|w| compose::queue(w, &draft(ALICE, subject, &format!("text of {subject}")))).unwrap();
        fetch(bob).await;
    }

    fn engine(&self, name: &str) -> Engine {
        engine(&self.dir.path().join(name), Secrets::none())
    }

    async fn offer(&mut self) -> Offer {
        alice(&mut self.a).offer().unwrap().await.unwrap()
    }

    async fn join(&mut self, name: &str) -> pairing::Result<Staged> {
        let offer = self.offer().await;
        let e = self.engine(name);
        let code = offer.code().clone();
        let (allowed, joined) = tokio::join!(
            async { offer.requested().await?.allow(|_| ()).await },
            pairing::join(e.root(), &code, name, |_| ()),
        );
        allowed?;
        joined
    }

    /// A second device of Alice's, connected.
    async fn second(&mut self) -> Engine {
        let joined = self.join("B").await.unwrap();
        let mut b = self.engine("B");
        b.take_in(joined).unwrap().start_devices().unwrap();
        until("they are connected", || connected(&self.a, &b)).await;
        b
    }

    fn block(&mut self, pattern: &str) {
        let a = alice(&mut self.a);
        a.mailbox.write(|w| contacts::block(w, pattern)).unwrap();
        a.changed();
    }
}

fn blocks(e: &Engine, pattern: &str) -> bool {
    contacts::is_blocked(&e.accounts()[0].mailbox.db, pattern).unwrap()
}

#[tokio::test]
async fn changes_travel_while_both_are_online() {
    let mut t = Setup::new().await;
    let mut b = t.second().await;
    t.bob_writes("over iroh").await;
    fetch(alice(&mut t.a)).await;
    let m = find(alice(&mut t.a), "over iroh").unwrap();
    alice(&mut t.a).mailbox.write(|w| organize::mark_read(w, m.id, true)).unwrap();
    alice(&mut t.a).changed();
    // B never fetched it: the message comes from A, then that it was read.
    until("B has it, read", || find(&b.accounts()[0], "over iroh").is_some_and(|m| !m.unread)).await;
    let on_b = find(alice(&mut b), "over iroh").unwrap();
    assert_eq!(on_b.body_text.trim(), "text of over iroh");
    alice(&mut b).mailbox.write(|w| organize::archive(w, on_b.id, true)).unwrap();
    alice(&mut b).changed();
    until("A follows", || search::count(&t.a.accounts()[0].mailbox.db, Tag::Inbox, false).unwrap() == 0).await;
    let to_b = t.a.accounts()[0].devices().unwrap().path(&id(&b.accounts()[0]));
    assert_eq!(to_b, Some(crate::sync::node::Path::Direct));
}

/// Unlike in the first test, the worker runs, and hears what to tell B.
#[tokio::test]
async fn what_the_worker_fetches_travels_at_once() {
    let mut t = Setup::new().await;
    let b = t.second().await;
    alice(&mut t.a).start().unwrap();
    t.bob_writes("live").await;
    until("B has it", || find(&b.accounts()[0], "live").is_some()).await;
    t.a.stop_all().await;
    assert!(alice(&mut t.a).devices().is_none());
    until("B sees it go", || b.accounts()[0].devices().unwrap().connected().is_empty()).await;
}

#[tokio::test]
async fn devices_find_each_other_again() {
    let mut t = Setup::new().await;
    let mut b = t.second().await;
    // Where each was last is where it is: with neither a relay nor that,
    // two that both moved could not meet.
    for turn in 0..2 {
        let a = alice(if turn == 0 { &mut t.a } else { &mut b });
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        a.mailbox.config().set_int(config::P2PPORT, port.into()).unwrap();
        a.stop_devices().await;
        a.start_devices().unwrap();
        until("they are connected", || connected(&t.a, &b)).await;
    }
    for round in 0..4 {
        until("they are connected", || connected(&t.a, &b)).await;
        alice(&mut b).stop_devices().await;
        until("A sees it go", || t.a.accounts()[0].devices().unwrap().connected().is_empty()).await;
        let pattern = format!("round{round}@z.test");
        t.block(&pattern);
        alice(&mut b).start_devices().unwrap();
        if round % 2 == 0 {
            // Both dial at once, and settle on one connection.
            alice(&mut t.a).stop_devices().await;
            alice(&mut t.a).start_devices().unwrap();
        }
        until("they are connected", || connected(&t.a, &b)).await;
        until("B has heard", || blocks(&b, &pattern)).await;
        t.block(&format!("live{round}@z.test"));
        until("B hears", || blocks(&b, &format!("live{round}@z.test"))).await;
    }
}

/// Its process ends without a word, and another starts: the connection that
/// still looks alive on this side gives way.
#[tokio::test]
async fn one_that_vanished_is_replaced_when_it_returns() {
    let mut t = Setup::new().await;
    let joined = t.join("B").await.unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let root = t.dir.path().join("B");
    let mut b = Engine::open(&root, AtRest::new(Secrets::none()), rt.handle().clone()).unwrap();
    b.take_in(joined).unwrap().start_devices().unwrap();
    until("they are connected", || connected(&t.a, &b)).await;
    let at = t.a.accounts()[0].devices().unwrap().connected();
    rt.shutdown_background();
    assert_eq!(t.a.accounts()[0].devices().unwrap().connected(), at);
    let mut again = t.engine("B");
    alice(&mut again).start_devices().unwrap();
    until("they are connected again", || connected(&t.a, &again)).await;
    t.block("back@z.test");
    until("it hears", || blocks(&again, "back@z.test")).await;
}

/// The one that stayed dials, too: the one that returns may not know where
/// the other is.
#[tokio::test]
async fn the_one_that_stayed_looks_for_the_one_that_left() {
    let mut t = Setup::new().await;
    let mut b = t.second().await;
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let m = &alice(&mut b).mailbox;
    m.config().set_int(config::P2PPORT, port.into()).unwrap();
    alice(&mut b).stop_devices().await;
    alice(&mut b).start_devices().unwrap();
    until("they are connected", || connected(&t.a, &b)).await;
    // Until A has seen that nobody is missing, and dials no more.
    tokio::time::sleep(Duration::from_secs(4)).await;
    alice(&mut b).stop_devices().await;
    until("A sees it go", || t.a.accounts()[0].devices().unwrap().connected().is_empty()).await;
    alice(&mut b).mailbox.db.execute("UPDATE devices SET addr=NULL", []).unwrap();
    alice(&mut b).start_devices().unwrap();
    until("they are connected", || connected(&t.a, &b)).await;
}

/// What a device says it is has to be what its key is known as.
#[tokio::test]
async fn a_device_cannot_say_it_is_another() {
    let mut t = Setup::new().await;
    let mut b = t.second().await;
    let on_b = id(alice(&mut b));
    let options = alice(&mut b).mailbox.write(|w| node::Options::load(w)).unwrap();
    let a = &devices::list(&alice(&mut b).mailbox.db).unwrap()[0].addr.clone().unwrap();
    alice(&mut b).stop_devices().await;
    until("A sees it go", || t.a.accounts()[0].devices().unwrap().connected().is_empty()).await;
    let raw = node::Node::start(options).await.unwrap();
    for (says, let_in) in [("somebody", false), (on_b.as_str(), true)] {
        let conn = raw.connect(a, node::SYNC).await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        node::write_json(&mut send, &serde_json::json!({"device": says, "addr": ""})).await.unwrap();
        // Its own greeting; then the session's first message, or the end.
        let greeted = matches!(node::read_frame(&mut recv).await, Ok(Some(_)));
        let went_on = greeted && matches!(node::read_frame(&mut recv).await, Ok(Some(_)));
        assert_eq!(went_on, let_in, "{says}");
    }
    raw.close().await;
}

#[tokio::test]
async fn a_stranger_gets_nowhere() {
    let mut t = Setup::new().await;
    let b = t.second().await;
    let a = id(alice(&mut t.a));
    let known = devices::list(&b.accounts()[0].mailbox.db).unwrap();
    let alice_at = known.iter().find(|d| d.id == a).unwrap().clone();
    // Bob takes Alice's device for one of his. It does not agree.
    let bob = &mut t.a.accounts_mut()[1];
    bob.mailbox.write(|w| devices::remember(w, &a, "Alice", alice_at.node.as_deref())).unwrap();
    bob.mailbox.db.execute("UPDATE devices SET addr=?1, paired_at=0", [alice_at.addr]).unwrap();
    let bob_id = id(bob);
    bob.start_devices().unwrap();
    until("Bob is told", || !paired(&t.a.accounts()[1], &a)).await;
    assert_eq!(t.a.accounts()[1].mailbox.config().get(config::P2PREMOVED_BY).unwrap(), "Alice");
    let sees = t.a.accounts()[0].devices().unwrap().connected();
    assert!(!sees.contains(&bob_id) && sees.len() == 1);
}

#[tokio::test]
async fn a_removed_device_is_dropped_and_refused() {
    let mut t = Setup::new().await;
    let mut b = t.second().await;
    let (on_a, on_b) = (id(alice(&mut t.a)), id(alice(&mut b)));
    alice(&mut t.a).remove_device(&on_b).unwrap();
    until("both let go", || {
        let none = |e: &Engine| e.accounts()[0].devices().unwrap().connected().is_empty();
        none(&t.a) && none(&b)
    })
    .await;
    assert_eq!(number(alice(&mut t.a), "SELECT count(*) FROM ops WHERE kind='device.unpair'"), 1);
    // Just paired, a refusal is not taken for a removal: A may not have
    // taken B in yet.
    alice(&mut b).stop_devices().await;
    alice(&mut b).start_devices().unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(paired(alice(&mut b), &on_a));
    assert!(!connected(&t.a, &b));
    // Paired an hour ago, it is.
    alice(&mut b).stop_devices().await;
    alice(&mut b).mailbox.db.execute("UPDATE devices SET paired_at=?1", [now_ms() - 3_600_000]).unwrap();
    alice(&mut b).start_devices().unwrap();
    until("B learns it", || !paired(&b.accounts()[0], &on_a)).await;
    // No op: the devices that B still has would drop A as well.
    let unpaired = format!("SELECT count(*) FROM ops WHERE kind='{}'", kind::DEVICE_UNPAIR);
    assert_eq!(number(alice(&mut b), &unpaired), 0);
}

#[tokio::test]
async fn a_new_device_has_everything() {
    let mut t = Setup::new().await;
    // On the server until every device has it, so it is there still.
    let b = t.second().await;
    t.bob_writes("before pairing").await;
    fetch(alice(&mut t.a)).await;

    let mut s = alice(&mut t.a).settings().unwrap();
    let tokens = Tokens { access: String::new(), expires: 0, refresh: Some("refresh".into()), email: None };
    s.auth = Auth::OAuth { provider: Box::new(oauth::known("google").unwrap()), tokens };
    alice(&mut t.a).configure(&s).unwrap();

    // Waiting there to be sent, which is for that device to do.
    alice(&mut t.a).mailbox.write(|w| compose::queue(w, &draft(BOB, "waiting", "x"))).unwrap();

    let offer = t.offer().await;
    let mut c = t.engine("C");
    let code: Code = format!(" {}\n", offer.code()).parse().unwrap();
    assert_eq!(code.account, ALICE);
    let seen = std::cell::RefCell::new(Vec::new());
    let (allowed, joined) = tokio::join!(
        async {
            let asked = offer.requested().await.unwrap();
            assert_eq!(asked.name, "Laptop");
            asked.allow(|_| ()).await
        },
        pairing::join(c.root(), &code, " Laptop ", |p| seen.borrow_mut().push(p)),
    );
    allowed.unwrap();
    let c1 = c.take_in(joined.unwrap()).unwrap();
    let seen = seen.into_inner();
    assert_eq!(seen[0], Progress::Asked);
    assert!(matches!(seen.last(), Some(Progress::Copied { done, total }) if done == total && *total > 0));

    // A device, an endpoint and a name of its own; the account's mail and
    // secrets.
    let (on_a, on_c) = (id(alice(&mut t.a)), id(c1));
    assert!(on_c != on_a && on_c != id(&b.accounts()[0]));
    let secret = |a: &Account| a.mailbox.config().get(config::P2PSECRET).unwrap();
    assert_ne!(secret(c1), secret(alice(&mut t.a)));
    assert_eq!(c1.mailbox.config().get(config::DEVICE_NAME).unwrap(), "Laptop");
    assert!(c1.settings().unwrap() == s);
    assert_eq!(find(c1, "before pairing").unwrap().body_text.trim(), "text of before pairing");
    assert_ne!(c1.key().to_hex(), alice(&mut t.a).key().to_hex());
    assert_eq!(number(c1, "SELECT count(*) FROM outbox"), 0);
    assert_eq!(find(c1, "waiting").unwrap().state, MessageState::Sent);
    // It says that it holds what the server has: nobody need wait for it.
    let acks = format!("SELECT count(*) FROM ops WHERE kind='server.ack' AND device='{on_c}'");
    assert!(number(c1, &acks) > 0);
    assert!(paired(alice(&mut t.a), &on_c));
    until("B hears of it", || paired(&b.accounts()[0], &on_c)).await;

    c1.start_devices().unwrap();
    until("they are connected", || connected(&t.a, &c)).await;
    until("B and C, too", || connected(&b, &c)).await;
    t.block("spam@z.test");
    until("C hears", || blocks(&c, "spam@z.test")).await;
    assert!(c.has("Alice@X.test") && !c.has(BOB));

    // The code was for one device.
    let d = t.engine("D");
    let again = pairing::join(d.root(), &code, "Phone", |_| ()).await;
    assert!(matches!(again, Err(pairing::Error::Refused)));
    assert_eq!(std::fs::read_dir(d.root()).unwrap().count(), 0);
}

#[tokio::test]
async fn nobody_joins_without_the_code_and_a_yes() {
    let mut t = Setup::new().await;
    let c = t.engine("C");
    let offer = t.offer().await;
    let code = offer.code().clone();
    let (denied, joined) = tokio::join!(
        async { offer.requested().await.map(|r| r.deny()) },
        pairing::join(c.root(), &code, "Laptop", |_| ()),
    );
    denied.unwrap();
    assert!(matches!(joined, Err(pairing::Error::Denied)));

    // The right place with another code never gets as far as asking.
    let old = code;
    let offer = t.offer().await;
    let (asked, wrong) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(1), offer.requested()),
        pairing::join(c.root(), &old, "Laptop", |_| ()),
    );
    assert!(asked.is_err());
    assert!(matches!(wrong, Err(pairing::Error::Refused)));
    // A new offer is not taken back with the old one.
    let old = t.offer().await;
    let new = t.offer().await;
    drop(old);
    let code = new.code().clone();
    let (denied, joined) = tokio::join!(
        async { new.requested().await.map(|r| r.deny()) },
        pairing::join(c.root(), &code, "Laptop", |_| ()),
    );
    denied.unwrap();
    assert!(matches!(joined, Err(pairing::Error::Denied)));
    // Nor is anyone heard once the offer is taken back.
    let gone = t.offer().await.code().clone();
    let late = pairing::join(c.root(), &gone, "Laptop", |_| ()).await;
    assert!(matches!(late, Err(pairing::Error::Refused)));

    assert_eq!(std::fs::read_dir(c.root()).unwrap().count(), 0);
    assert_eq!(devices::list(&alice(&mut t.a).mailbox.db).unwrap(), []);
    for bad in ["", "E3PAIR2:", "E3PAIR2:e30", "https://x.test"] {
        assert!(matches!(bad.parse::<Code>(), Err(pairing::Error::Code)));
    }
}

#[tokio::test]
async fn a_damaged_file_stops_the_copy() {
    let mut t = Setup::new().await;
    t.bob_writes("damaged").await;
    let a = alice(&mut t.a);
    fetch(a).await;
    for f in std::fs::read_dir(a.dir().join("blobs")).unwrap() {
        let path = f.unwrap().path();
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(path, bytes).unwrap();
    }
    assert!(matches!(t.join("C").await, Err(pairing::Error::Damaged)));
    assert_eq!(devices::list(&alice(&mut t.a).mailbox.db).unwrap(), []);
    // One that is gone altogether does not: its message is, too, soon.
    for f in std::fs::read_dir(alice(&mut t.a).dir().join("blobs")).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    t.join("C").await.unwrap();
}

/// With no connection, changes go through the mailbox, and the worker sends
/// them without being asked.
#[tokio::test]
async fn changes_are_mailed_to_a_device_that_is_away() {
    let mut t = Setup::new().await;
    let mut b = t.second().await;
    alice(&mut b).stop_devices().await;
    until("A sees it go", || t.a.accounts()[0].devices().unwrap().connected().is_empty()).await;
    alice(&mut t.a).start().unwrap();
    until("it is online", || matches!(t.a.accounts()[0].state().status, Status::Online)).await;
    t.block("spam@z.test");
    assert!(alice(&mut t.a).mail_changes().unwrap());
    until("it is on the server", || t.srv.mailbox(ALICE).iter().any(|m| contains(m, "X-E3-Sync"))).await;
    fetch(alice(&mut b)).await;
    assert!(blocks(&b, "spam@z.test"));
    t.a.stop_all().await;
}
