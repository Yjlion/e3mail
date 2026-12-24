// SPDX-License-Identifier: MPL-2.0
//! Two devices of Alice's, "a" and "b", and Bob who writes to her. The
//! second starts as a copy of the first, which is what pairing leaves.

use std::collections::{HashMap, HashSet, VecDeque};
use std::thread::sleep;
use std::time::Duration;

use super::*;
use crate::mail::mailbox::Query;
use crate::mail::tests::{ALICE, BOB, World, draft};
use crate::mail::{
    ContactDetails, Detail, EncryptionMode, Phone, Tag, TrashReason, calendar, compose, contacts, ical, import, ingest,
    organize, preferences, search, signatures,
};
use crate::mime::Address;
use crate::payload;
use crate::store::oplog::kind;
use crate::store::{Op, config};
use crate::util::now_ms;
use crate::util::time::ms_utc;

const A: &str = ALICE;
const B: &str = "b";

struct Devices {
    w: World,
    sessions: HashMap<String, Session>,
    /// Device id to the name it has here.
    names: HashMap<String, String>,
    flying: VecDeque<(String, Action)>,
    /// How many of the next messages are lost.
    drop: usize,
    /// Every blob asked for is said not to be there.
    withhold: bool,
}

impl Devices {
    fn new() -> Self {
        let mut w = World::new(&[ALICE, BOB]);
        // They know each other, so what Bob writes is encrypted, and is in
        // the Inbox.
        w.introduce(BOB, ALICE);
        w.second_device(ALICE, B);
        let mut d = Self {
            w,
            sessions: HashMap::new(),
            names: HashMap::new(),
            flying: VecDeque::new(),
            drop: 0,
            withhold: false,
        };
        let (a, b) = (d.id(A), d.id(B));
        assert_ne!(a, b);
        d.w.write(A, |w| devices::remember(w, &b, "B", None));
        d.w.write(B, |w| devices::remember(w, &a, "A", None));
        for (name, id) in [(A, a), (B, b)] {
            d.sessions.insert(name.into(), Session::default());
            d.names.insert(id, name.into());
        }
        d
    }

    fn id(&mut self, name: &str) -> String {
        self.w.at(name).ops.device_id().to_owned()
    }

    fn react(&mut self, from: &str, r: Reaction) {
        self.flying.extend(r.actions.into_iter().map(|a| (from.to_owned(), a)));
    }

    fn connect(&mut self) {
        for (name, other) in [(A, B), (B, A)] {
            let other = self.id(other);
            let r = self.sessions.get_mut(name).unwrap().connect(self.w.at(name), &other).unwrap();
            self.react(name, r);
        }
        self.settle();
    }

    fn disconnect(&mut self) {
        for (name, other) in [(A, B), (B, A)] {
            let other = self.id(other);
            self.sessions.get_mut(name).unwrap().disconnect(&other);
        }
        self.flying.clear();
    }

    fn push(&mut self) {
        for name in [A, B] {
            let r = self.sessions.get_mut(name).unwrap().push(self.w.at(name)).unwrap();
            self.react(name, r);
        }
        self.settle();
    }

    fn settle(&mut self) {
        let mut n = 0;
        while let Some((from, action)) = self.flying.pop_front() {
            n += 1;
            assert!(n < 1000, "they never stop talking");
            let me = self.id(&from);
            match action {
                Action::Send { device, message } => {
                    if self.drop > 0 {
                        self.drop -= 1;
                        continue;
                    }
                    let to = self.names[&device].clone();
                    let r = self.sessions.get_mut(&to).unwrap().receive(self.w.at(&to), &me, &message).unwrap();
                    self.react(&to, r);
                }
                Action::Fetch { device, blob: name } => {
                    let holder = self.names[&device].clone();
                    let data = blob(self.w.at(&holder), &me, &name).unwrap().filter(|_| !self.withhold);
                    if let Some(data) = data {
                        let session = self.sessions.get_mut(&from).unwrap();
                        let r = session.stored(self.w.at(&from), &device, &name, &data).unwrap();
                        self.react(&from, r);
                    }
                }
            }
        }
    }

    /// Bob writes to Alice. Returns the message as the server holds it.
    fn bob_writes(&mut self, subject: &str) -> Vec<u8> {
        self.w.send(BOB, &draft(ALICE, subject, &format!("text of {subject}")));
        let o = compose::due(&self.w.at(BOB).db).unwrap().remove(0);
        self.w.write(BOB, |w| compose::mark_sent(w, &o, &[]));
        o.raw
    }

    /// What one device's own outbox holds, handed to the server.
    fn sent_by(&mut self, name: &str) -> Vec<Vec<u8>> {
        let due = compose::due(&self.w.at(name).db).unwrap();
        for o in &due {
            self.w.write(name, |w| compose::mark_sent(w, o, &[]));
        }
        due.into_iter().map(|o| o.raw).collect()
    }

    /// As the worker does it: stored, and the others told that it is.
    fn fetch(&mut self, name: &str, key: &str, raw: &[u8]) -> ingest::Outcome {
        let out = ingest::process(self.w.at(name), raw).unwrap();
        self.w.write(name, |w| {
            w.run("INSERT INTO server_msgs(remote_key, first_seen, msg_id) VALUES(?1, 1, ?2)", (key, out.id))?;
            w.record(kind::SERVER_ACK, &payload! {"key": key})
        });
        out
    }

    fn mail_if_due(&mut self, name: &str) -> bool {
        self.w.write(name, |w| by_mail::queue_if_due(w, &HashSet::new()))
    }

    fn mid(&mut self, name: &str, id: i64) -> String {
        self.w.detail(name, id).message_id.clone()
    }

    fn has(&mut self, name: &str, mid: &str) -> bool {
        self.w.at(name).db.has("SELECT 1 FROM messages WHERE message_id=?1", [mid]).unwrap()
    }

    fn msg(&mut self, name: &str, mid: &str) -> Detail {
        self.w.by_mid(name, mid)
    }

    fn block(&mut self, name: &str, addr: &str) {
        self.w.write(name, |w| contacts::block(w, addr));
    }

    fn blocks(&mut self, name: &str, addr: &str) -> bool {
        contacts::is_blocked(&self.w.at(name).db, addr).unwrap()
    }
}

/// So that what follows is later by the clock too.
fn tick() {
    sleep(Duration::from_millis(3));
}

#[test]
fn changes_travel() {
    let mut d = Devices::new();
    let raws = [d.bob_writes("one"), d.bob_writes("two")];
    let ids = [("1", &raws[0]), ("2", &raws[1])].map(|(key, raw)| d.fetch(A, key, raw).id.unwrap());
    let [one, two] = ids.map(|id| d.mid(A, id));
    d.w.write(A, |w| {
        organize::mark_read(w, ids[0], true)?;
        let work = organize::create_label(w, "Work", "#1971c2")?.unwrap();
        organize::set_label(w, ids[0], work, true)?;
        organize::trash(w, ids[1], TrashReason::User)?;
        contacts::block(w, "spam@z.test")?;
        preferences::set(w, config::TRASH_PURGE_DAYS, "7")?;
        preferences::set(w, config::POLL_SECONDS, "600") // stays here
    });
    d.connect();

    // B had neither message. It got both from A, and then did what A did.
    let on_b = d.msg(B, &one);
    assert!(!on_b.unread && on_b.encrypted);
    assert_eq!((on_b.labels[0].name.as_str(), on_b.body_text.trim()), ("Work", "text of one"));
    assert!(d.msg(B, &two).trashed.is_some());
    assert!(d.blocks(B, "spam@z.test"));
    let get = |d: &mut Devices, key| d.w.at(B).config().get_int(key).unwrap();
    assert_eq!((get(&mut d, config::TRASH_PURGE_DAYS), get(&mut d, config::POLL_SECONDS)), (7, 300));
    let labels = organize::labels(&d.w.at(B).db).unwrap();
    assert_eq!(labels[0].color, "#1971c2");

    // And back, live: B restores, and renames the label.
    let id = d.msg(B, &two).id;
    d.w.write(B, |w| {
        organize::restore(w, id)?;
        organize::rename_label(w, labels[0].id, "Job", "")
    });
    d.push();
    assert!(d.msg(A, &two).trashed.is_none());
    let labels = organize::labels(&d.w.at(A).db).unwrap();
    assert_eq!((labels.len(), labels[0].name.as_str()), (1, "Job"));

    // What Alice sends from A is in Sent on B, though no server has a copy.
    let id = d.w.send(A, &draft(BOB, "from A", "sent from A"));
    let sent = d.mid(A, id);
    d.sent_by(A);
    d.push();
    assert_eq!(d.msg(B, &sent).body_text.trim(), "sent from A");
    assert!(d.w.find(B, Tag::Sent, "from A").is_some());
}

#[test]
fn ops_wait_for_their_message() {
    let mut d = Devices::new();
    d.withhold = true;
    let raw = d.bob_writes("late");
    let id = d.fetch(A, "k", &raw).id.unwrap();
    let mid = d.mid(A, id);
    d.w.write(A, |w| {
        organize::mark_read(w, id, true)?;
        organize::archive(w, id, true)
    });
    d.connect();
    assert!(!d.has(B, &mid));
    // The server still has it. Nobody is told of it as news.
    let out = d.fetch(B, "k", &raw);
    assert!(out.read && !out.duplicate);
    let m = d.msg(B, &mid);
    assert!(!m.unread && m.archived);
}

/// A device can go away between saying it has a message and handing it over.
#[test]
fn a_message_that_was_not_handed_over_is_asked_for_again() {
    let mut d = Devices::new();
    d.withhold = true;
    let raw = d.bob_writes("half way");
    let id = d.fetch(A, "k", &raw).id.unwrap();
    let mid = d.mid(A, id);
    d.connect();
    assert!(!d.has(B, &mid));
    d.disconnect();
    d.withhold = false;
    d.connect();
    assert!(d.has(B, &mid));
}

#[test]
fn a_purge_is_final() {
    let mut d = Devices::new();
    let raw = d.bob_writes("doomed");
    let id = d.fetch(A, "k", &raw).id.unwrap();
    let mid = d.mid(A, id);
    d.w.write(A, |w| {
        organize::trash(w, id, TrashReason::User)?;
        organize::empty_trash(w)
    });
    d.connect();
    assert!(!d.has(B, &mid));
    assert!(d.fetch(B, "k", &raw).duplicate); // from the server, later
    assert!(!d.has(B, &mid));
}

#[test]
fn the_last_change_wins_on_both() {
    let mut d = Devices::new();
    let raw = d.bob_writes("contested");
    let id = d.fetch(A, "k", &raw).id.unwrap();
    let mid = d.mid(A, id);
    let id_b = d.fetch(B, "k", &raw).id.unwrap();
    d.w.write(A, |w| organize::mark_read(w, id, true));
    tick();
    d.w.write(B, |w| {
        organize::mark_read(w, id_b, true)?;
        organize::mark_read(w, id_b, false)
    });
    tick();
    d.w.write(A, |w| {
        let label = organize::create_label(w, "Later", "")?.unwrap();
        organize::set_label(w, id, label, true)
    });
    d.connect();
    for name in [A, B] {
        let m = d.msg(name, &mid);
        assert!(m.unread && m.labels[0].name == "Later", "{name}");
    }
}

#[test]
fn mail_read_elsewhere_disappears_by_that_clock() {
    let mut d = Devices::new();
    let raw = d.bob_writes("brief");
    let id = d.fetch(A, "k", &raw).id.unwrap();
    d.w.write(A, |w| Ok(w.run("UPDATE messages SET ephemeral_seconds=600 WHERE id=?1", [id])?));
    let read_at = now_ms() - 100_000;
    let read = Op {
        device: "elsewhere".into(),
        seq: 1,
        hlc: read_at << 16,
        kind: kind::READ_STATE.into(),
        payload: payload! {"mid": d.mid(A, id), "read": true},
    };
    d.w.write(A, |w| apply(w, &[read]));
    let mid = d.mid(A, id);
    let m = d.msg(A, &mid);
    assert_eq!((m.unread, m.expires_at), (false, Some(read_at + 600_000)));
}

#[test]
fn ties_gaps_and_repeats() {
    let mut d = Devices::new();
    let op = |device: &str, seq, hlc, kind: &str| Op {
        device: device.into(),
        seq,
        hlc,
        kind: kind.into(),
        payload: payload! {"pattern": "x@z.test"},
    };
    let same = 1 << 50;
    // Equal clocks: the device id decides, the same way everywhere.
    let ops = [op("dev-z", 1, same, kind::BLOCK), op("dev-a", 1, same, kind::UNBLOCK)];
    assert_eq!(d.w.write(A, |w| apply(w, &ops)).accepted, 2);
    assert!(d.blocks(A, "x@z.test"));
    assert_eq!(d.w.write(A, |w| apply(w, &ops)), Applied::default());
    let r = d.w.write(A, |w| apply(w, &[op("dev-a", 3, same + 1, kind::UNBLOCK)]));
    assert!(r.gap && r.accepted == 0 && d.blocks(A, "x@z.test"));
}

/// Taking something out and changing it compete, whichever arrives first.
#[test]
fn removals_and_changes_may_arrive_in_any_order() {
    let mut d = Devices::new();
    let event =
        payload! {"uid": "u@z.test", "summary": "Lunch", "start": 1_800_000_000_000_i64, "end": 1_800_003_600_000_i64};
    let person = payload! {"addr": "ada@z.test", "name": "Ada"};
    let mut n = 0;
    for (change, payload, removal) in
        [(kind::CONTACT_EDIT, person, kind::CONTACT_REMOVE), (kind::CALENDAR_EVENT, event, kind::CALENDAR_REMOVE)]
    {
        for removed_last in [true, false] {
            for removal_arrives_first in [true, false] {
                n += 1;
                // Later than whatever the round before left.
                let op = |device: &str, kind: &str, late: bool| Op {
                    device: format!("{device}{n}"),
                    seq: 1,
                    hlc: (1 << 50) + n * 10 + i64::from(late),
                    kind: kind.into(),
                    payload: payload.clone(),
                };
                let (change, removal) = (op("x", change, !removed_last), op("y", removal, removed_last));
                let ops = if removal_arrives_first { [removal, change] } else { [change, removal] };
                for o in ops {
                    d.w.write(A, |w| apply(w, &[o]));
                }
                let there = d.w.contact(A, "ada@z.test").is_some()
                    || calendar::get(&d.w.at(A).db, "u@z.test").unwrap().is_some();
                assert_eq!(there, !removed_last, "round {n}");
                d.w.at(A).db.execute_batch("DELETE FROM contacts; DELETE FROM events").unwrap();
            }
        }
    }
}

#[test]
fn a_device_cannot_change_what_is_not_shared() {
    let mut d = Devices::new();
    let setting = |seq, key: &str| Op {
        device: "x".into(),
        seq,
        hlc: 1 << 50,
        kind: kind::SETTING.into(),
        payload: payload! {"key": key, "value": "evil.test"},
    };
    d.w.write(A, |w| apply(w, &[setting(1, config::SMTP_HOST), setting(2, config::DISPLAY_NAME)]));
    assert_eq!(d.w.at(A).config().get(config::SMTP_HOST).unwrap(), "");
    assert_eq!(d.w.at(A).config().get(config::DISPLAY_NAME).unwrap(), "evil.test");
}

/// A message lost on the way leaves a gap, which the next one shows.
#[test]
fn a_gap_is_filled() {
    let mut d = Devices::new();
    d.connect();
    d.drop = 1;
    d.block(A, "one@z.test");
    d.push();
    assert!(!d.blocks(B, "one@z.test"));
    // And A does not believe that B has it.
    let (a, b) = (d.id(A), d.id(B));
    let held = devices::holds(&d.w.at(A).db, &b).unwrap()[&a];
    assert!(held < versions(&d.w.at(A).db).unwrap()[&a]);
    d.block(A, "two@z.test");
    d.push();
    assert!(d.blocks(B, "one@z.test") && d.blocks(B, "two@z.test"));
    assert_eq!(devices::holds(&d.w.at(A).db, &b).unwrap(), versions(&d.w.at(B).db).unwrap());
}

#[test]
fn changes_are_passed_on() {
    let mut d = Devices::new();
    d.connect();
    d.block(A, "relay@z.test");
    d.push();
    // B offers A's op to whoever lacks it.
    let a = d.id(A);
    let ops = missing(&d.w.at(B).db, &Versions::new(), 10_000).unwrap();
    assert!(ops.iter().any(|o| o.device == a && o.kind == kind::BLOCK));
    // In as many mails or messages as it takes.
    assert_eq!(missing(&d.w.at(B).db, &Versions::new(), 3).unwrap().len(), 3);
}

#[test]
fn nobody_else_is_listened_to() {
    let mut d = Devices::new();
    d.connect();
    let a = d.id(A);
    d.w.write(B, |w| devices::unpair(w, &a)); // while connected
    d.block(A, "x@z.test");
    d.push();
    assert!(!d.blocks(B, "x@z.test"));
    let raw = d.bob_writes("private");
    let id = d.fetch(B, "k", &raw).id.unwrap();
    let mid = d.mid(B, id);
    let name: String = d.w.at(B).db.one("SELECT raw_blob FROM messages WHERE message_id=?1", [&mid]).unwrap().unwrap();
    assert_eq!(blob(d.w.at(B), &a, &name).unwrap(), None);
}

#[test]
fn malformed_messages_are_ignored() {
    let mut d = Devices::new();
    d.connect();
    let a = d.id(A);
    for bad in ["", "{}", "[]", r#"{"v":2,"t":"hello","have":{}}"#, r#"{"v":1,"t":"ops","ops":[{}]}"#] {
        let r = d.sessions.get_mut(B).unwrap().receive(d.w.at(B), &a, bad.as_bytes()).unwrap();
        assert_eq!(r, Reaction::default(), "{bad}");
    }
    let r = d.sessions.get_mut(B).unwrap().stored(d.w.at(B), &a, &"0".repeat(64), b"From: x@y.test\r\n\r\n").unwrap();
    assert!(!r.changed);
}

#[test]
fn signatures_merge_one_by_one() {
    let mut d = Devices::new();
    let sig =
        |name: &str, text: &str| signatures::Signature { name: name.into(), text: text.into(), ..Default::default() };
    let get = |d: &mut Devices, name: &str, id: &str| signatures::get(&d.w.at(name).db, id).unwrap();
    let home = d.w.write(A, |w| signatures::save(w, &sig("Home", "A")));
    d.connect();
    assert_eq!(get(&mut d, B, &home).unwrap().text, "A");
    assert_eq!(signatures::default(&d.w.at(B).db).unwrap().unwrap().id, home);
    // Different ones edited at the same time: both edits stay.
    let work = d.w.write(B, |w| signatures::save(w, &sig("Work", "W")));
    let edited = signatures::Signature { text: "A, edited".into(), ..get(&mut d, A, &home).unwrap() };
    d.w.write(A, |w| signatures::save(w, &edited));
    d.push();
    for name in [A, B] {
        assert_eq!(get(&mut d, name, &home).unwrap().text, "A, edited");
        assert_eq!(get(&mut d, name, &work).unwrap().text, "W");
    }
    tick();
    d.w.write(B, |w| signatures::remove(w, &home));
    d.push();
    assert!(get(&mut d, A, &home).is_none() && signatures::default(&d.w.at(A).db).unwrap().is_none());
}

#[test]
fn the_address_book_travels() {
    const ADA: &str = "ada@z.test";
    let mut d = Devices::new();
    let details = ContactDetails {
        organization: "Engines Ltd".into(),
        phones: vec![Phone::new("mobile", "+44 1")],
        ..Default::default()
    };
    d.w.write(A, |w| {
        let id = contacts::create(w, "Ada@Z.test", "Ada")?.unwrap();
        contacts::edit(w, id, "Ada", &details)?;
        contacts::set_encryption_override(w, id, Some(EncryptionMode::Strict))
    });
    d.connect();
    let on_b = d.w.contact(B, ADA).unwrap();
    assert_eq!((on_b.name.as_str(), &on_b.details), ("Ada", &details));
    assert!(d.w.trusts(B, ADA));
    assert!(!d.w.readiness(B, &[ADA], Default::default()).can_send());

    // B edits later: B's details win on both.
    tick();
    let details = ContactDetails { title: "Countess".into(), ..Default::default() };
    d.w.write(B, |w| contacts::edit(w, on_b.id, "Ada", &details));
    d.push();
    assert_eq!(d.w.contact(A, ADA).unwrap().details, details);

    // A takes her out, B edits after that: she stays in.
    let remove = |d: &mut Devices, name: &str| {
        let id = d.w.contact(name, ADA).unwrap().id;
        d.w.write(name, |w| contacts::remove(w, id));
    };
    tick();
    remove(&mut d, A);
    tick();
    d.w.write(B, |w| contacts::edit(w, on_b.id, "Ada L.", &details));
    d.push();
    for name in [A, B] {
        assert_eq!(d.w.contact(name, ADA).unwrap().name, "Ada L.");
    }
    // B takes her out last: gone, and no older edit brings her back.
    tick();
    remove(&mut d, B);
    d.push();
    for name in [A, B] {
        assert!(d.w.contact(name, ADA).is_none());
    }

    // Whoever is written to on A is known on B.
    d.w.send(A, &draft("ann@z.test", "hello", "x"));
    d.push();
    assert!(d.w.trusts(B, "ann@z.test"));
}

#[test]
fn the_calendar_travels() {
    let mut d = Devices::new();
    let start = ms_utc(jiff::civil::date(2026, 11, 10).at(9, 0, 0, 0));
    let person = |addr: &str| ical::Attendee { addr: addr.into(), rsvp: true, ..Default::default() };
    let e = ical::Event {
        summary: "Design review".into(),
        start,
        end: start + 3_600_000,
        tzid: "Europe/Berlin".into(),
        rrule: "FREQ=WEEKLY;BYDAY=TU;COUNT=3".into(),
        organizer: Some(person(ALICE)),
        attendees: vec![person(BOB)],
        reminder_minutes: Some(15),
        ..Default::default()
    };
    let uid = d.w.write(A, |w| calendar::save_local(w, e.clone().into()));
    let get = |d: &mut Devices, name: &str| calendar::get(&d.w.at(name).db, &uid).unwrap();
    let edit = |d: &mut Devices, name: &str, f: &dyn Fn(&mut calendar::Event)| {
        tick();
        let mut e = get(d, name).unwrap();
        f(&mut e);
        d.w.write(name, |w| calendar::save_local(w, e));
    };
    d.connect();
    let on_b = get(&mut d, B).unwrap();
    assert_eq!((&on_b.summary, on_b.start, &on_b.tzid, &on_b.rrule), (&e.summary, e.start, &e.tzid, &e.rrule));
    assert_eq!((on_b.attendees.len(), on_b.reminder_minutes), (1, Some(15)));
    let day = crate::util::time::DAY_MS;
    assert_eq!(calendar::list(&d.w.at(B).db, start - day, start + 60 * day).unwrap().len(), 3);

    edit(&mut d, B, &|e| e.location = "Room 2".into());
    d.push();
    assert_eq!(get(&mut d, A).unwrap().location, "Room 2");

    // Bob's answer reaches B only. A's later edit, made without knowing of
    // it, does not undo it there.
    let answer = ical::Event {
        uid: uid.clone(),
        start,
        stamp: Some(now_ms()),
        attendees: vec![ical::Attendee { partstat: ical::PartStat::Accepted, ..person(BOB) }],
        ..Default::default()
    };
    let method = ical::Method::Reply;
    let reply = crate::mail::Draft {
        calendar: ical::write(&ical::Document { method: Some(method), events: vec![answer] }),
        calendar_method: method.name().into(),
        ..draft(ALICE, "Accepted", "x")
    };
    d.w.send(BOB, &reply);
    let raw = d.sent_by(BOB).remove(0);
    d.fetch(B, "r", &raw);
    let partstat = |d: &mut Devices, name: &str| get(d, name).unwrap().attendees[0].partstat;
    assert_eq!(partstat(&mut d, B), ical::PartStat::Accepted);
    d.withhold = true;
    edit(&mut d, A, &|e| e.summary = "Design review, moved".into());
    d.push();
    assert_eq!(get(&mut d, B).unwrap().summary, "Design review, moved");
    assert_eq!(partstat(&mut d, B), ical::PartStat::Accepted);

    // A newer version that came by mail is not undone by an older op.
    d.w.at(B).db.execute("UPDATE events SET sequence=5, summary='Sequence five'", []).unwrap();
    edit(&mut d, A, &|e| e.summary = "Stale".into());
    d.push();
    assert_eq!(get(&mut d, B).unwrap().summary, "Sequence five");

    // Taken out on A, then edited on B: it stays. Taken out last: it goes.
    tick();
    d.w.write(A, |w| calendar::remove_local(w, &uid));
    edit(&mut d, B, &|e| e.summary = "Kept".into());
    d.push();
    assert_eq!(get(&mut d, A).unwrap().summary, "Kept");
    tick();
    d.w.write(B, |w| calendar::remove_local(w, &uid));
    d.push();
    assert!(get(&mut d, A).is_none() && get(&mut d, B).is_none());
}

/// Imported mail is old mail on the other device too: read, archived, and
/// not held back as a stranger's.
#[test]
fn imported_mail_travels_as_what_it_is() {
    let mut d = Devices::new();
    let eml = "From: old@z.test\r\nMessage-ID: <old@z.test>\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\n\r\nx\r\n";
    import::file(d.w.at(A), eml.as_bytes()).unwrap();
    d.connect();
    let m = d.msg(B, "old@z.test");
    assert!(!m.unread && m.archived && m.held_at.is_none());
}

#[test]
fn devices_come_and_go() {
    let mut d = Devices::new();
    d.connect();
    d.w.write(A, |w| {
        devices::pair(w, "c", "Phone", Some("node-c"))?;
        devices::pair(w, "d", "No endpoint", None)?;
        devices::pair(w, "e", "Nor this", None)
    });
    d.push();
    let names = |d: &mut Devices| -> Vec<String> {
        devices::list(&d.w.at(B).db).unwrap().into_iter().map(|d| d.name).collect()
    };
    assert_eq!(names(&mut d), ["A", "Phone", "No endpoint", "Nor this"]);
    assert_eq!(devices::by_node(&d.w.at(B).db, "node-c").unwrap().as_deref(), Some("c"));
    // Set up anew, the phone keeps its endpoint and has another id.
    // Later than the others: in the same millisecond, the id decides the order.
    tick();
    d.w.write(A, |w| devices::pair(w, "c2", "Phone 2", Some("node-c")));
    d.w.write(A, |w| devices::unpair(w, "d"));
    d.push();
    assert_eq!(names(&mut d), ["A", "Nor this", "Phone 2"]);
    // Told that it is removed itself, a device does nothing; it learns that
    // by being refused, and not just after pairing.
    let (a, b) = (d.id(A), d.id(B));
    d.w.write(A, |w| w.record(kind::DEVICE_UNPAIR, &payload! {"device": b}));
    d.push();
    assert!(!d.w.write(B, |w| devices::refused_by(w, &a)));
    d.w.at(B).db.execute("UPDATE devices SET paired_at=1", []).unwrap();
    assert!(d.w.write(B, |w| devices::refused_by(w, &a)));
    assert!(!devices::is_paired(&d.w.at(B).db, &a).unwrap());
    assert_eq!(d.w.at(B).config().get(config::P2PREMOVED_BY).unwrap(), "A");
}

/// Devices that are never online together.
#[test]
fn changes_go_by_mail() {
    let mut d = Devices::new();
    let raw = d.bob_writes("by mail");
    let id = d.fetch(A, "1", &raw).id.unwrap();
    let mid = d.mid(A, id);
    d.fetch(B, "1", &raw);
    d.w.write(A, |w| organize::mark_read(w, id, true));
    let a = d.id(A);
    let mine = versions(&d.w.at(A).db).unwrap()[&a];
    assert!(d.mail_if_due(A));
    assert!(!d.mail_if_due(A)); // nothing new since
    let parcel = d.sent_by(A).remove(0);
    // To the server it is mail like any other.
    let wire = String::from_utf8_lossy(&parcel);
    assert!(wire.contains("multipart/encrypted") && !wire.contains("msg.read"));
    d.fetch(A, "2", &parcel);
    assert!(d.fetch(B, "2", &parcel).hidden);
    assert!(!d.msg(B, &mid).unread);
    assert_eq!(d.w.number(B, "SELECT count(*) FROM messages WHERE hidden=1 AND body_text != ''"), 0);

    // B answers with what it holds, and that ends it.
    assert!(d.mail_if_due(B));
    let parcel = d.sent_by(B).remove(0);
    d.fetch(B, "3", &parcel);
    d.fetch(A, "3", &parcel);
    let b = d.id(B);
    assert!(devices::holds(&d.w.at(A).db, &b).unwrap()[&a] >= mine);
    assert!(!d.mail_if_due(A) && !d.mail_if_due(B));
    // Nothing is mailed to a device that is connected.
    d.block(A, "x@z.test");
    assert!(!d.w.write(A, |w| by_mail::queue_if_due(w, &HashSet::from([b]))));
}

/// More than one mail's worth: a full mail is answered, and the rest follows.
#[test]
fn many_changes_go_in_several_mails() {
    let mut d = Devices::new();
    let raw = d.bob_writes("toggled");
    let id = d.fetch(A, "1", &raw).id.unwrap();
    let mid = d.mid(A, id);
    d.fetch(B, "1", &raw);
    let mut key = 1;
    let mut round = |d: &mut Devices| {
        for name in [A, B] {
            d.mail_if_due(name);
            for parcel in d.sent_by(name) {
                key += 1;
                for to in [A, B] {
                    d.fetch(to, &key.to_string(), &parcel);
                }
            }
        }
    };
    for _ in 0..3 {
        round(&mut d);
    }
    assert!(!d.mail_if_due(A) && !d.mail_if_due(B));
    d.w.write(A, |w| (0..600).try_for_each(|i| organize::mark_read(w, id, i % 2 == 0)));
    let a = d.id(A);
    let last = versions(&d.w.at(A).db).unwrap()[&a];
    for _ in 0..3 {
        round(&mut d);
    }
    assert!(versions(&d.w.at(B).db).unwrap()[&a] >= last);
    assert!(d.msg(B, &mid).unread);
}

/// The counter of what was mailed is a device's own: a copy of it would keep
/// the new device's first changes to itself.
#[test]
fn a_new_device_mails_its_first_changes() {
    let mut d = Devices::new();
    d.w.write(A, |w| (0..50).try_for_each(|i| contacts::block(w, &format!("{i}@z.test"))));
    assert!(d.mail_if_due(A));
    d.w.second_device(ALICE, "c");
    let a = d.id(A);
    d.w.write("c", |w| {
        w.run("DELETE FROM devices", [])?;
        devices::remember(w, &a, "A", None)?;
        contacts::block(w, "first@z.test")
    });
    assert!(d.mail_if_due("c"));
}

#[test]
fn forged_sync_mail_is_not_obeyed() {
    let mut d = Devices::new();
    let raw = d.bob_writes("keep me");
    let id = d.fetch(B, "1", &raw).id.unwrap();
    let mid = d.mid(B, id);
    // Bob, who has Alice's key, writes as if he were her device A.
    let (a, alice, bob) = (d.id(A), d.w.own_key(A).0, d.w.own_key(BOB).0);
    let have = versions(&d.w.at(B).db).unwrap();
    let forge = |d: &mut Devices, signer: Option<&str>, outside: bool| {
        let op = Op {
            device: a.clone(),
            seq: have.get(&a).copied().unwrap_or(0) + 1,
            hlc: i64::MAX / 2,
            kind: kind::TRASH.into(),
            payload: payload! {"mid": mid},
        };
        let text = serde_json::json!({"v": 1, "device": a, "ops": [op], "more": false, "have": {}}).to_string();
        let mail = crate::mime::OutgoingMail {
            from: Address::new("", ALICE),
            to: vec![Address::new("", ALICE)],
            message_id: format!("{}@x.test", uuid::Uuid::new_v4()),
            text,
            extra_headers: vec![(by_mail::HEADER.into(), "1".into())],
            ..Default::default()
        };
        let raw = if outside {
            mail.build()
        } else {
            let from = if signer == Some(alice.as_str()) { A } else { BOB };
            let armored = d.w.at(from).pgp.encrypt(mail.content_entity().as_bytes(), &[&alice], signer).unwrap();
            let armored = String::from_utf8(armored).unwrap();
            (mail.header_block(None) + &crate::mime::builder::encrypted_body(&armored)).into_bytes()
        };
        ingest::process(d.w.at(B), &raw).unwrap();
        d.msg(B, &mid).trashed.is_some()
    };
    assert!(!forge(&mut d, Some(&bob), false), "signed by Bob");
    assert!(!forge(&mut d, None, false), "not signed");
    assert!(!forge(&mut d, None, true), "cleartext");
    assert!(forge(&mut d, Some(&alice), false), "so the others failed for the right reason");
    // Nor can the header hide what someone else writes.
    let spoof = format!("From: {BOB}\r\nMessage-ID: <h@x.test>\r\nX-E3-Sync: 1\r\n\r\nread me\r\n");
    assert!(!ingest::process(d.w.at(B), spoof.as_bytes()).unwrap().hidden);
}

#[test]
fn every_change_is_recorded() {
    let mut d = Devices::new();
    d.w.write(A, |w| {
        let label = organize::create_label(w, "L", "")?.unwrap();
        organize::rename_label(w, label, "M", "")?;
        let id = contacts::create(w, "p@z.test", "")?.unwrap();
        contacts::set_encryption_override(w, id, Some(EncryptionMode::Strict))?;
        contacts::set_encryption_override(w, id, None)
    });
    assert_eq!((d.w.ops(A, kind::LABEL_RENAME), d.w.ops(A, kind::CONTACT_POLICY)), (1, 2));
    // Replayed in any order that keeps each device's own, both end up alike.
    d.connect();
    let state = |d: &mut Devices, name: &str| {
        let db = &d.w.at(name).db;
        let labels: Vec<String> = db.column("SELECT name_norm FROM labels ORDER BY 1", []).unwrap();
        (labels, contacts::list(db, "", 100).unwrap().len(), search::count(db, Tag::All, false).unwrap())
    };
    assert_eq!(state(&mut d, A), state(&mut d, B));
}
