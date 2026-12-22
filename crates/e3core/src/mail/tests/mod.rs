// SPDX-License-Identifier: MPL-2.0
//! Whole mailboxes writing to each other through a post office in memory:
//! what one queues, the others receive as the server would hand it over.

use std::collections::{BTreeMap, HashMap};

use tempfile::TempDir;

use super::ical::PartStat;
use super::mailbox::Query;
use super::*;
use crate::crypto::seal::Key;
use crate::mime::Address;
use crate::mime::headers::normalize_addr;
use crate::store::{Config, config, snapshot};

mod delivery;
mod joining;
mod meetings;
mod organizing;
mod reading;
mod threats;

pub const ALICE: &str = "alice@x.test";
pub const BOB: &str = "bob@x.test";
pub const CAROL: &str = "carol@x.test";
pub const DANA: &str = "dana@x.test";

pub struct Envelope {
    pub data: String,
    pub rcpts: Vec<String>,
}

pub struct World {
    dir: TempDir,
    boxes: BTreeMap<String, Mailbox>,
    waiting: HashMap<String, Vec<Vec<u8>>>,
    /// Everything ever sent.
    pub wire: Vec<Envelope>,
    key: Key,
}

impl World {
    pub fn new(addrs: &[&str]) -> Self {
        let mut w = Self {
            dir: tempfile::tempdir().unwrap(),
            boxes: BTreeMap::new(),
            waiting: HashMap::new(),
            wire: Vec::new(),
            key: Key::random(),
        };
        for addr in addrs {
            let m = w.open(addr);
            m.config().set(config::ADDR, addr).unwrap();
            m.config().set(config::DISPLAY_NAME, addr.split('@').next().unwrap()).unwrap();
            w.boxes.insert((*addr).to_owned(), m);
        }
        w
    }

    fn open(&self, name: &str) -> Mailbox {
        let dir = self.dir.path().join(name.replace('@', "_"));
        std::fs::create_dir_all(&dir).unwrap();
        Mailbox::open(&dir, &self.key).unwrap()
    }

    /// Closes a mailbox and opens it again, as a restart does.
    pub fn restart(&mut self, name: &str) {
        self.boxes.remove(name);
        let m = self.open(name);
        self.boxes.insert(name.to_owned(), m);
    }

    /// Another device of `addr`, as pairing leaves it: named `name` here.
    pub fn second_device(&mut self, addr: &str, name: &str) {
        let dir = self.dir.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        snapshot(&self.boxes[addr].db, &self.key, &dir.join("mail.db"), &self.key).unwrap();
        let m = self.open(name);
        self.boxes.insert(name.to_owned(), m);
    }

    pub fn at(&mut self, name: &str) -> &mut Mailbox {
        self.boxes.get_mut(name).unwrap()
    }

    pub fn write<T>(&mut self, name: &str, f: impl FnOnce(&mut Write<'_>) -> Result<T>) -> T {
        self.at(name).write(f).unwrap()
    }

    pub fn deliver(&mut self, to: &str, raw: impl AsRef<[u8]>) {
        self.waiting.entry(to.to_owned()).or_default().push(raw.as_ref().to_vec());
    }

    /// Sends what is queued, then fetches what is waiting.
    pub fn sync(&mut self, name: &str) -> Vec<ingest::Outcome> {
        for o in compose::due(&self.at(name).db).unwrap() {
            for rcpt in &o.rcpts {
                self.waiting.entry(rcpt.clone()).or_default().push(o.raw.clone());
            }
            self.write(name, |w| compose::mark_sent(w, &o, &[]));
            self.wire.push(Envelope { data: String::from_utf8(o.raw).unwrap(), rcpts: o.rcpts });
        }
        let addr = normalize_addr(&self.at(name).config().get(config::ADDR).unwrap());
        let raws = self.waiting.remove(&addr).unwrap_or_default();
        raws.iter().map(|raw| ingest::process(self.at(name), raw).unwrap()).collect()
    }

    pub fn sync_all(&mut self, names: &[&str]) {
        for name in names {
            self.sync(name);
        }
    }

    pub fn send(&mut self, from: &str, draft: &Draft) -> i64 {
        self.write(from, |w| compose::queue(w, draft))
    }

    /// Each writes to the other once, so that each has the other's key and
    /// has them in the address book.
    pub fn introduce(&mut self, a: &str, b: &str) {
        self.send(a, &draft(b, "hello", "hello"));
        self.sync_all(&[a, b]);
        self.send(b, &draft(a, "hello", "hello"));
        self.sync_all(&[b, a]);
    }

    pub fn list(&mut self, name: &str, filter: impl Into<search::Filter>) -> Vec<Summary> {
        search::list(&self.at(name).db, &filter.into()).unwrap()
    }

    pub fn count(&mut self, name: &str, tag: Tag) -> usize {
        search::count(&self.at(name).db, tag, false).unwrap()
    }

    pub fn detail(&mut self, name: &str, id: i64) -> Detail {
        search::detail(&self.at(name).db, id).unwrap().unwrap()
    }

    pub fn by_mid(&mut self, name: &str, mid: &str) -> Detail {
        let id = self.number(name, &format!("SELECT id FROM messages WHERE message_id='{mid}'"));
        self.detail(name, id)
    }

    /// The newest message with this subject.
    pub fn find(&mut self, name: &str, tag: Tag, subject: &str) -> Option<i64> {
        self.list(name, tag).iter().find(|m| m.subject == subject).map(|m| m.id)
    }

    pub fn number(&mut self, name: &str, sql: &str) -> i64 {
        self.at(name).db.one(sql, []).unwrap().unwrap()
    }

    pub fn ops(&mut self, name: &str, kind: &str) -> i64 {
        self.number(name, &format!("SELECT count(*) FROM ops WHERE kind='{kind}'"))
    }

    pub fn contact(&mut self, name: &str, addr: &str) -> Option<Contact> {
        contacts::get(&self.at(name).db, addr).unwrap()
    }

    pub fn trusts(&mut self, name: &str, addr: &str) -> bool {
        contacts::is_trusted(&self.at(name).db, addr).unwrap()
    }

    pub fn set(&mut self, name: &str, key: &str, value: &str) {
        self.write(name, |w| preferences::set(w, key, value));
    }

    /// Their key, and the header their mail would carry.
    pub fn own_key(&mut self, name: &str) -> (String, String) {
        self.write(name, |w| Ok((keyring::ensure_self(w)?, keyring::own_autocrypt(w)?.1)))
    }

    pub fn readiness(&mut self, name: &str, to: &[&str], padlock: SendEncryption) -> policy::Readiness {
        self.at(name).readiness(to.iter().copied(), padlock).unwrap()
    }
}

pub fn draft(to: &str, subject: &str, text: &str) -> Draft {
    Draft { to: vec![Address::new("", to)], subject: subject.into(), text: text.into(), ..Default::default() }
}

/// What the app would say in English.
pub struct English;

impl Words for English {
    fn attribution(&self, m: &Detail) -> String {
        format!("On 6 Oct 2026, {} wrote:", if m.from.name.is_empty() { &m.from.addr } else { &m.from.name })
    }

    fn forwarded(&self, m: &Detail) -> String {
        format!("---------- Forwarded message ----------\nFrom: {}\nSubject: {}", m.from, m.subject)
    }

    fn invite(&self, kind: Invite<'_>, e: &super::calendar::Event) -> InviteText {
        let organizer = e.organizer.as_ref().map(|o| o.name.clone()).unwrap_or_default();
        let (subject, opening) = match kind {
            Invite::New => ("Invitation", format!("{organizer} invites you to “{}”.", e.summary)),
            Invite::Changed => ("Updated invitation", format!("{organizer} has changed “{}”.", e.summary)),
            Invite::Cancelled => ("Cancelled", format!("{organizer} has cancelled “{}”.", e.summary)),
            Invite::Answer { who, status } => (
                match status {
                    PartStat::Accepted => "Accepted",
                    PartStat::Tentative => "Tentative",
                    _ => "Declined",
                },
                format!("{who} has answered “{}”.", e.summary),
            ),
        };
        let facts = vec![format!("Where: {}", e.location)];
        InviteText { subject: format!("{subject}: {}", e.summary), opening, facts }
    }
}

#[test]
fn the_mailbox_changes_as_a_whole_or_not_at_all() {
    let mut w = World::new(&[ALICE]);
    let failed: Result<()> = w.at(ALICE).write(|w| {
        contacts::create(w, BOB, "Bob")?;
        // Part of it may fail alone, and leaves nothing.
        let out = w.attempt("test", |w| {
            contacts::create(w, CAROL, "Carol")?;
            Err::<(), _>(Error::Refused(policy::Refusal::NoRecipient))
        })?;
        assert!(out.is_none());
        assert!(contacts::get(w, CAROL)?.is_none());
        assert!(contacts::get(w, BOB)?.is_some());
        Err(Error::Refused(policy::Refusal::NoRecipient))
    });
    assert!(failed.is_err());
    assert!(w.contact(ALICE, BOB).is_none());
    assert_eq!(w.ops(ALICE, "contact.edit"), 0);
    assert_eq!(Config::new(&w.at(ALICE).db).get(config::ADDR).unwrap(), ALICE);
}
