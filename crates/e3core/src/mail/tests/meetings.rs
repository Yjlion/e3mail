// SPDX-License-Identifier: MPL-2.0
use jiff::civil::date;

use super::*;
use crate::mail::calendar::{self, Event, Refusal, Sent};
use crate::mail::ical::{Attendee, Document, Method, Status};
use crate::mime::{OutgoingMail, parse};
use crate::util::now_ms;
use crate::util::time::{DAY_MS, ms_utc};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

/// In November 2026, UTC.
fn nov(day: i8, hour: i8, minute: i8) -> i64 {
    ms_utc(date(2026, 11, day).at(hour, minute, 0, 0))
}

fn guest(addr: &str) -> Attendee {
    Attendee { addr: addr.into(), rsvp: true, ..Default::default() }
}

fn event(summary: &str, start: i64, end: i64, guests: &[&str]) -> Event {
    let attendees = guests.iter().map(|g| guest(g)).collect();
    ical::Event { summary: summary.into(), start, end, attendees, ..Default::default() }.into()
}

/// Alice, Bob and Carol know each other; Dana is a stranger to all.
fn world() -> World {
    let mut w = World::new(&[ALICE, BOB, CAROL, DANA]);
    for name in [ALICE, BOB, CAROL] {
        for other in [ALICE, BOB, CAROL].iter().filter(|o| **o != name) {
            w.write(name, |w| organize::accept(w, other));
        }
    }
    w
}

fn everyone(w: &mut World) {
    w.sync_all(&[ALICE, BOB, CAROL, DANA]);
    w.sync_all(&[ALICE, BOB, CAROL, DANA]);
}

fn save(w: &mut World, name: &str, e: Event) -> Sent {
    let sent = w.write(name, |w| calendar::save(w, e, true, &English));
    assert_eq!(sent.refusal, None);
    everyone(w);
    sent
}

/// Alice's event with Bob and Carol, sent and fetched. Returns its uid.
fn alice_invites(w: &mut World) -> String {
    let mut e = event("Design review", nov(10, 9, 0), nov(10, 10, 0), &[BOB, CAROL]);
    e.description = "Mockups, then lunch.".into();
    e.location = "Room 4".into();
    save(w, ALICE, e).uid
}

fn get(w: &mut World, name: &str, uid: &str) -> Option<Event> {
    calendar::get(&w.at(name).db, uid).unwrap()
}

fn status(w: &mut World, name: &str, uid: &str) -> Option<PartStat> {
    let e = get(w, name, uid).unwrap();
    calendar::our_status(&w.at(name).db, &e).unwrap()
}

/// The answer Alice's calendar has from someone.
fn heard(w: &mut World, uid: &str, from: &str) -> PartStat {
    get(w, ALICE, uid).unwrap().attendees.iter().find(|a| a.addr == from).unwrap().partstat
}

fn message(w: &mut World, name: &str, subject: &str) -> Detail {
    let id = w.find(name, Tag::All, subject).or_else(|| w.find(name, Tag::Unverified, subject));
    w.detail(name, id.unwrap_or_else(|| panic!("{name} has no “{subject}”")))
}

fn card(w: &mut World, name: &str, subject: &str) -> calendar::Invitation {
    let d = message(w, name, subject);
    calendar::invitation(&w.at(name).db, &d).unwrap().unwrap()
}

fn actionable(w: &mut World, name: &str, subject: &str) -> bool {
    let d = message(w, name, subject);
    calendar::actionable(&w.at(name).db, &d).unwrap()
}

fn answer(w: &mut World, name: &str, subject: &str, status: PartStat) -> Result<Sent> {
    let id = message(w, name, subject).id;
    let sent = w.at(name).write(|w| calendar::answer(w, id, status, &English));
    everyone(w);
    sent
}

fn november(w: &mut World, name: &str) -> usize {
    calendar::list(&w.at(name).db, nov(1, 0, 0), nov(30, 0, 0)).unwrap().len()
}

/// A mail with a calendar of the sender's own making.
fn forge(w: &mut World, from: &str, to: &str, subject: &str, method: Method, e: &ical::Event) {
    let d = Draft {
        calendar: ical::write(&Document { method: Some(method), events: vec![e.clone()] }),
        calendar_method: method.name().into(),
        ..draft(to, subject, "x")
    };
    w.send(from, &d);
    everyone(w);
}

const INVITED: &str = "Invitation: Design review";

/// JSON-LD first, text, HTML, the calendar last; read back, from us and from
/// others, it lists no attachment and shows no raw VCALENDAR.
#[test]
fn the_shape_of_an_invitation() {
    let mail = OutgoingMail {
        text: "Alice invites you.".into(),
        html: "<p>Alice invites you.</p>".into(),
        calendar: "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:u\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            .into(),
        calendar_method: "REQUEST".into(),
        structured: r#"{"@type":"Event","name":"x"}"#.into(),
        ..Default::default()
    };
    let raw = mail.build();
    let p = parse(&raw);
    let types: Vec<_> = p.children.iter().map(|c| c.mime_type.as_str()).collect();
    assert_eq!(types, ["application/ld+json", "text/plain", "text/html", "text/calendar"]);
    let c = ingest::Content::extract(&p);
    assert_eq!((c.calendar, c.calendar_method), (mail.calendar.into_bytes(), mail.calendar_method));
    assert_eq!((c.structured, c.text), (mail.structured.into_bytes(), mail.text));
    assert!(c.html.contains("invites") && c.attachments.is_empty());

    for (name, text) in [("gmail", ""), ("thunderbird", "has invited you")] {
        let path = format!("{}/../../tests/data/ical/{name}-request.eml", env!("CARGO_MANIFEST_DIR"));
        let raw = std::fs::read(path).unwrap();
        let p = parse(&raw);
        let c = ingest::Content::extract(&p);
        assert!(String::from_utf8_lossy(&c.calendar).contains("BEGIN:VCALENDAR"), "{name}");
        assert_eq!(c.calendar_method, "REQUEST");
        assert!(c.attachments.is_empty() && !c.text.contains("VCALENDAR") && c.text.contains(text), "{name}");
    }
}

#[test]
fn an_invitation_and_its_answer() {
    let mut w = world();
    let uid = alice_invites(&mut w);
    let e = get(&mut w, ALICE, &uid).unwrap();
    assert!(calendar::organized_by_us(&w.at(ALICE).db, &e).unwrap());
    assert_eq!((e.attendees.len(), e.sequence), (2, 0));
    let inv = card(&mut w, ALICE, INVITED);
    assert!(inv.organizer_is_self && inv.in_calendar && inv.attendees.len() == 2);

    // Bob has a card he can act on, and nothing in his calendar yet.
    let d = message(&mut w, BOB, INVITED);
    assert_eq!((d.cal_method.as_str(), &d.cal_uid), ("REQUEST", &uid));
    assert!(d.body_text.contains("alice invites you") && !d.body_text.contains("VCALENDAR"));
    assert!(d.attachments.is_empty() && structured::parse(&d.structured).len() == 1);
    assert!(actionable(&mut w, BOB, INVITED));
    let inv = card(&mut w, BOB, INVITED);
    assert!(inv.organizer_is_sender && !inv.organizer_is_self && !inv.in_calendar);
    assert_eq!(inv.event.summary, "Design review");
    assert_eq!(november(&mut w, BOB), 0);

    // He accepts: in his calendar, with his answer and the default reminder.
    let sent = answer(&mut w, BOB, INVITED, PartStat::Accepted).unwrap();
    assert_eq!((&sent.uid, sent.queued.len()), (&uid, 1));
    let on_bob = get(&mut w, BOB, &uid).unwrap();
    assert_eq!(on_bob.reminder_minutes, Some(15));
    assert_eq!(on_bob.source_mid, d.message_id);
    assert_eq!(november(&mut w, BOB), 1);
    let inv = card(&mut w, BOB, INVITED);
    assert!(inv.in_calendar && inv.our_status == Some(PartStat::Accepted));

    // The answer reaches Alice.
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::Accepted);
    assert_eq!(heard(&mut w, &uid, CAROL), PartStat::NeedsAction);
    let ans = card(&mut w, ALICE, "Accepted: Design review");
    assert_eq!(ans.method, Some(Method::Reply));
    assert_eq!(ans.reply.map(|r| (r.name, r.partstat)), Some(("bob".into(), PartStat::Accepted)));
    assert!(!actionable(&mut w, ALICE, "Accepted: Design review"));
    let sent_copy = card(&mut w, ALICE, INVITED);
    assert_eq!(sent_copy.attendees[0].partstat, PartStat::Accepted);

    // Declined, it leaves his lists but not his calendar.
    answer(&mut w, BOB, INVITED, PartStat::Declined).unwrap();
    assert_eq!(november(&mut w, BOB), 0);
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::Declined);
}

#[test]
fn updates_and_cancellations() {
    let mut w = world();
    let uid = alice_invites(&mut w);
    answer(&mut w, BOB, INVITED, PartStat::Accepted).unwrap();

    // Alice moves the meeting: Bob's copy follows and asks him again; Carol,
    // who never acted, still has nothing.
    let mut e = get(&mut w, ALICE, &uid).unwrap();
    (e.start, e.end) = (nov(11, 14, 0), nov(11, 15, 0));
    save(&mut w, ALICE, e);
    assert_eq!(get(&mut w, ALICE, &uid).unwrap().sequence, 1);
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::Accepted); // kept
    let on_bob = get(&mut w, BOB, &uid).unwrap();
    assert_eq!((on_bob.start, on_bob.sequence, on_bob.reminder_minutes), (nov(11, 14, 0), 1, Some(15)));
    assert_eq!(status(&mut w, BOB, &uid), Some(PartStat::NeedsAction));
    assert!(get(&mut w, CAROL, &uid).is_none());
    // The first invitation is outdated; the new one can be answered.
    assert!(card(&mut w, BOB, INVITED).outdated);
    let old = answer(&mut w, BOB, INVITED, PartStat::Accepted);
    assert!(matches!(old, Err(Error::Calendar(Refusal::Outdated))));
    answer(&mut w, BOB, "Updated invitation: Design review", PartStat::Tentative).unwrap();
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::Tentative);

    // Carol is taken off: she hears it is off, Bob gets the list without her.
    let mut e = get(&mut w, ALICE, &uid).unwrap();
    e.attendees.retain(|a| a.addr == BOB);
    assert_eq!(save(&mut w, ALICE, e).queued.len(), 2);
    let on_bob = get(&mut w, BOB, &uid).unwrap();
    assert_eq!((on_bob.attendees.len(), on_bob.sequence), (1, 2));
    let id = message(&mut w, CAROL, "Cancelled: Design review").id;
    w.write(CAROL, |w| calendar::add_from_message(w, id));
    assert_eq!(get(&mut w, CAROL, &uid).unwrap().status, Status::Cancelled);

    // Alice calls it off: gone from Bob's lists, and the card says why.
    w.write(ALICE, |w| calendar::cancel(w, &uid, true, &English)).unwrap();
    everyone(&mut w);
    assert_eq!(get(&mut w, BOB, &uid).unwrap().status, Status::Cancelled);
    assert_eq!(november(&mut w, BOB), 0);
    let inv = card(&mut w, BOB, "Cancelled: Design review");
    assert!(inv.method == Some(Method::Cancel) && inv.cancelled);
    // An older request arriving late does not bring it back.
    let mut stale = get(&mut w, ALICE, &uid).unwrap().ical;
    (stale.sequence, stale.status) = (0, Status::Confirmed);
    forge(&mut w, ALICE, BOB, INVITED, Method::Request, &stale);
    assert_eq!(get(&mut w, BOB, &uid).unwrap().status, Status::Cancelled);
}

#[test]
fn who_may_act() {
    let mut w = world();
    // Without gating a stranger's invitation reaches the Inbox, but it is
    // inert; adding it by hand keeps only the facts.
    w.set(BOB, config::GATING, "0");
    let prize = "Invitation: Free prize";
    save(&mut w, DANA, event("Free prize", nov(20, 9, 0), nov(20, 10, 0), &[BOB]));
    assert!(message(&mut w, BOB, prize).held_at.is_none() && !actionable(&mut w, BOB, prize));
    let refused = answer(&mut w, BOB, prize, PartStat::Accepted);
    assert!(matches!(refused, Err(Error::Calendar(Refusal::NotAnswerable))));
    let id = message(&mut w, BOB, prize).id;
    let uid = w.write(BOB, |w| calendar::add_from_message(w, id));
    assert!(get(&mut w, BOB, &uid).unwrap().organizer.is_none());
    w.write(BOB, |w| calendar::remove_local(w, &uid));
    w.write(BOB, |w| organize::accept(w, DANA));
    assert!(actionable(&mut w, BOB, prize));

    // Held, nothing can be done with it.
    save(&mut w, DANA, event("Free prize", nov(20, 9, 0), nov(20, 10, 0), &[CAROL]));
    let d = message(&mut w, CAROL, prize);
    assert!(d.held_at.is_some() && !actionable(&mut w, CAROL, prize));
    let refused = w.at(CAROL).write(|w| calendar::add_from_message(w, d.id));
    assert!(matches!(refused, Err(Error::Calendar(Refusal::NotAddable))));

    // The sender must be the organizer the calendar names.
    let mut forged = event("Not mine", nov(21, 9, 0), nov(21, 10, 0), &[BOB]).ical;
    (forged.uid, forged.organizer) = ("forged@x.test".into(), Some(guest(ALICE)));
    forge(&mut w, CAROL, BOB, "Invitation: Not mine", Method::Request, &forged);
    assert!(!actionable(&mut w, BOB, "Invitation: Not mine"));
    assert!(!card(&mut w, BOB, "Invitation: Not mine").organizer_is_sender);
    let id = message(&mut w, BOB, "Invitation: Not mine").id;
    w.write(BOB, |w| calendar::add_from_message(w, id));
    let added = get(&mut w, BOB, "forged@x.test").unwrap();
    assert!(added.organizer.is_none() && added.attendees.is_empty());

    // Nor may anyone but the organizer change an event afterwards.
    let uid = alice_invites(&mut w);
    answer(&mut w, BOB, INVITED, PartStat::Accepted).unwrap();
    for organizer in [CAROL, ALICE] {
        let mut e = get(&mut w, BOB, &uid).unwrap().ical;
        (e.sequence, e.summary, e.organizer) = (7, "Hijacked".into(), Some(guest(organizer)));
        forge(&mut w, CAROL, BOB, "Updated invitation: Design review", Method::Request, &e);
        forge(&mut w, CAROL, BOB, "Cancelled: Design review", Method::Cancel, &e);
        let e = get(&mut w, BOB, &uid).unwrap();
        assert_eq!((e.summary.as_str(), e.sequence, e.status), ("Design review", 0, Status::Confirmed));
    }
}

#[test]
fn answers_are_their_own() {
    let mut w = world();
    w.set(ALICE, config::GATING, "0");
    let uid = alice_invites(&mut w);
    let reply = |stamp: i64, partstat| ical::Event {
        uid: uid.clone(),
        start: nov(10, 9, 0),
        stamp: Some(stamp),
        attendees: vec![Attendee { partstat, ..guest(BOB) }],
        ..Default::default()
    };
    // Dana answers in Bob's name.
    forge(&mut w, DANA, ALICE, "Accepted: Design review", Method::Reply, &reply(now_ms(), PartStat::Accepted));
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::NeedsAction);
    // An older answer of Bob's arriving later does not undo the newer.
    answer(&mut w, BOB, INVITED, PartStat::Accepted).unwrap();
    forge(
        &mut w,
        BOB,
        ALICE,
        "Declined: Design review",
        Method::Reply,
        &reply(nov(1, 0, 0) - 300 * DAY_MS, PartStat::Declined),
    );
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::Accepted);
    // Taken out of the calendar, later answers are moot.
    w.write(ALICE, |w| calendar::remove_local(w, &uid));
    answer(&mut w, BOB, INVITED, PartStat::Tentative).unwrap();
    assert!(get(&mut w, ALICE, &uid).is_none());
}

#[test]
fn an_encrypted_invitation() {
    let mut w = world();
    w.introduce(ALICE, BOB);
    let sent = save(&mut w, ALICE, event("Secret plans", nov(12, 9, 0), nov(12, 10, 0), &[BOB]));
    assert!(message(&mut w, BOB, "Invitation: Secret plans").encrypted);
    assert!(actionable(&mut w, BOB, "Invitation: Secret plans"));
    answer(&mut w, BOB, "Invitation: Secret plans", PartStat::Accepted).unwrap();
    assert!(message(&mut w, ALICE, "Accepted: Secret plans").encrypted);
    assert_eq!(heard(&mut w, &sent.uid, BOB), PartStat::Accepted);
    // The server never saw what it is about.
    assert!(w.wire.iter().all(|e| !e.data.contains("Secret plans") && !e.data.contains("VCALENDAR")));
}

/// Mail that may not go does not cost the person the event.
#[test]
fn a_refused_mail_keeps_the_event() {
    let mut w = world();
    w.set(ALICE, config::ENCRYPTION_MODE, "2");
    let e = event("Plan", nov(12, 9, 0), nov(12, 10, 0), &[BOB]);
    let sent = w.write(ALICE, |w| calendar::save(w, e, true, &English));
    assert_eq!(sent.refusal, Some(policy::Refusal::RequiredNoKey(vec![BOB.into()])));
    assert!(sent.queued.is_empty() && get(&mut w, ALICE, &sent.uid).is_some());
}

#[test]
fn a_booking_becomes_an_event() {
    let mut w = world();
    let path = format!("{}/../../tests/data/structured-flight.json", env!("CARGO_MANIFEST_DIR"));
    let item = structured::parse(&structured::accept(&std::fs::read(path).unwrap())).remove(0);
    let e = item.to_event("", "Flight".into(), String::new()).unwrap();
    let uid = w.write(ALICE, |w| calendar::add(w, e, "flight@air.example"));
    let saved = get(&mut w, ALICE, &uid).unwrap();
    assert_eq!(Some(saved.start), item.start);
    assert_eq!((saved.source_mid.as_str(), saved.reminder_minutes), ("flight@air.example", Some(15)));
    assert!(calendar::export_ics(&w.at(ALICE).db, &uid).unwrap().unwrap().contains("METHOD:PUBLISH"));
}

#[test]
fn reminders_show_once() {
    let mut w = world();
    let now = now_ms();
    let mut add = |summary: &str, start: i64, reminder: Option<i64>| {
        let mut e = event(summary, start, start + HOUR, &[]);
        e.reminder_minutes = reminder;
        w.write(ALICE, |w| calendar::save_local(w, e));
    };
    add("Soon", now + 10 * MINUTE, Some(15));
    add("Next week", now + 6 * DAY_MS, Some(7 * 24 * 60));
    add("Later", now + 2 * HOUR, Some(30));
    add("Silent", now + 5 * MINUTE, None);
    add("Over", now - 2 * HOUR, Some(5));
    let due = w.write(ALICE, |w| calendar::due_reminders(w, now));
    let names: Vec<_> = due.iter().map(|o| o.event.summary.as_str()).collect();
    assert_eq!(names, ["Soon", "Next week"]);
    assert!(w.write(ALICE, |w| calendar::due_reminders(w, now)).is_empty());
    assert_eq!(calendar::next_reminder(&w.at(ALICE).db, now).unwrap(), Some(now + 90 * MINUTE));
}

/// Dragging an event in the week (ADR 0025, amendment 2026-11-10).
#[test]
fn rescheduling() {
    let mut w = world();
    let shift = |w: &mut World, name: &str, uid: &str, start: i64, end: i64, notify: bool| {
        w.write(name, |w| calendar::reschedule(w, uid, start, end, notify, &English))
    };
    // A note of Alice's own moves, and keeps the rest of itself.
    let mut note = event("Dentist", nov(10, 8, 0), nov(10, 8, 45), &[]);
    (note.location, note.reminder_minutes) = ("Main St 4".into(), Some(30));
    let own = w.write(ALICE, |w| calendar::save_local(w, note));
    let r = shift(&mut w, ALICE, &own, nov(12, 15, 0), nov(12, 15, 45), true).unwrap();
    assert!(r.uid == own && r.queued.is_empty()); // nobody to tell
    let moved = get(&mut w, ALICE, &own).unwrap();
    assert_eq!((moved.start, moved.end), (nov(12, 15, 0), nov(12, 15, 45)));
    assert_eq!((moved.location.as_str(), moved.reminder_minutes), ("Main St 4", Some(30)));
    assert!(shift(&mut w, ALICE, &own, nov(12, 15, 0), nov(12, 15, 0), true).is_none());
    assert!(shift(&mut w, ALICE, "no-such-event", nov(12, 15, 0), nov(12, 16, 0), true).is_none());

    // A meeting Alice organizes: "save only" moves it and mails nobody;
    // sending asks the attendees again.
    let uid = alice_invites(&mut w);
    answer(&mut w, BOB, INVITED, PartStat::Accepted).unwrap();
    let r = shift(&mut w, ALICE, &uid, nov(10, 13, 0), nov(10, 14, 0), false).unwrap();
    assert!(r.queued.is_empty() && get(&mut w, ALICE, &uid).unwrap().sequence == 0);
    let r = shift(&mut w, ALICE, &uid, nov(11, 14, 0), nov(11, 15, 30), true).unwrap();
    assert_eq!((r.queued.len(), get(&mut w, ALICE, &uid).unwrap().sequence), (1, 1));
    everyone(&mut w);
    let on_bob = get(&mut w, BOB, &uid).unwrap();
    assert_eq!((on_bob.start, on_bob.end), (nov(11, 14, 0), nov(11, 15, 30)));
    assert_eq!(status(&mut w, BOB, &uid), Some(PartStat::NeedsAction));
    // Dropped where it already is: nothing is sent.
    let r = shift(&mut w, ALICE, &uid, nov(11, 14, 0), nov(11, 15, 30), true).unwrap();
    assert!(r.queued.is_empty() && get(&mut w, ALICE, &uid).unwrap().sequence == 1);

    // Not Bob's to move; nor one of a series, a whole day, a cancelled one.
    assert!(shift(&mut w, BOB, &uid, nov(12, 9, 0), nov(12, 10, 0), true).is_none());
    let mut weekly = event("Standup", nov(9, 9, 30), nov(9, 9, 45), &[]);
    weekly.rrule = "FREQ=WEEKLY;BYDAY=MO".into();
    let mut offsite = event("Offsite", nov(20, 0, 0), nov(21, 0, 0), &[]);
    offsite.all_day = true;
    w.write(ALICE, |w| calendar::cancel(w, &own, false, &English)).unwrap();
    let mut fixed = vec![own];
    for e in [weekly, offsite] {
        fixed.push(w.write(ALICE, |w| calendar::save_local(w, e)));
    }
    for uid in fixed {
        assert!(shift(&mut w, ALICE, &uid, nov(16, 11, 0), nov(16, 12, 0), true).is_none());
    }
}

#[test]
fn another_devices_change_is_the_same_event() {
    let mut w = world();
    let uid = alice_invites(&mut w);
    w.second_device(ALICE, "alice2");
    answer(&mut w, BOB, INVITED, PartStat::Accepted).unwrap(); // alice2 has not fetched it
    let payload = |w: &mut World, name: &str| {
        let sql = "SELECT payload FROM ops WHERE kind='cal.event' ORDER BY hlc DESC LIMIT 1";
        let p: String = w.at(name).db.one(sql, []).unwrap().unwrap();
        serde_json::from_str::<serde_json::Map<_, _>>(&p).unwrap()
    };
    // An edit on the second device does not undo the answer the first heard.
    let mut e = get(&mut w, "alice2", &uid).unwrap();
    e.location = "Room 5".into();
    e.exdates = vec![nov(17, 9, 0)];
    w.write("alice2", |w| calendar::save(w, e, false, &English));
    let p = payload(&mut w, "alice2");
    assert!(w.write(ALICE, |w| calendar::apply_event(w, &p)));
    let (mine, theirs) = (get(&mut w, ALICE, &uid).unwrap(), get(&mut w, "alice2", &uid).unwrap());
    assert_eq!(heard(&mut w, &uid, BOB), PartStat::Accepted);
    assert_eq!((&mine.location, &mine.exdates, mine.stamp), (&theirs.location, &theirs.exdates, theirs.stamp));
    // An older version is not taken, nor something that is no event.
    w.write(ALICE, |w| calendar::reschedule(w, &uid, nov(2, 9, 0), nov(2, 10, 0), true, &English)).unwrap();
    assert!(!w.write(ALICE, |w| calendar::apply_event(w, &p)));
    assert!(!w.write(ALICE, |w| calendar::apply_event(w, &crate::payload! {"uid": "x"})));
}
