// SPDX-License-Identifier: MPL-2.0
use super::*;

fn stranger(w: &mut World, from: &str) -> i64 {
    w.deliver(BOB, format!("From: {from}\r\nSubject: hi\r\n\r\nx\r\n"));
    w.sync(BOB)[0].id.unwrap()
}

#[test]
fn the_address_book() {
    let mut w = World::new(&[BOB]);
    // Added by hand: in the book, so their mail is trusted.
    for bad in ["not an address", "@b.test", "a@", "a b@c.test"] {
        assert_eq!(w.write(BOB, |w| contacts::create(w, bad, "")), None, "{bad}");
    }
    let id = w.write(BOB, |w| contacts::create(w, "Ada@B.test", "Ada")).unwrap();
    assert_eq!(w.write(BOB, |w| contacts::create(w, "ada@b.test", "")), None); // already there
    assert!(w.trusts(BOB, "ada@b.test"));
    assert_eq!(w.ops(BOB, "contact.edit"), 1);

    let details = ContactDetails {
        organization: "  Engines  ".into(),
        birthday: "not a date".into(),
        phones: vec![Phone::new("work", " +1 "), Phone::new("home", "  ")],
        ..Default::default()
    };
    w.write(BOB, |w| contacts::edit(w, id, "Ada", &details));
    let c = w.contact(BOB, "ada@b.test").unwrap();
    let want =
        ContactDetails { organization: "Engines".into(), phones: vec![Phone::new("work", "+1")], ..Default::default() };
    assert_eq!(c.details, want);
    assert_eq!(w.ops(BOB, "contact.details"), 1);
    w.write(BOB, |w| contacts::edit(w, id, "Ada", &c.details)); // nothing changed, nothing recorded
    assert_eq!((w.ops(BOB, "contact.details"), w.ops(BOB, "contact.edit")), (1, 1));

    // Removed: their next mail waits in Unverified again.
    w.write(BOB, |w| contacts::remove(w, id));
    assert!(w.contact(BOB, "ada@b.test").is_none());
    assert_eq!(w.ops(BOB, "contact.remove"), 1);
    assert_eq!(w.number(BOB, "SELECT count(*) FROM contact_phones"), 0);
    stranger(&mut w, "ada@b.test");
    assert_eq!(w.count(BOB, Tag::Unverified), 1);

    // Import fills only what is missing, and takes people into the book.
    w.write(BOB, |w| contacts::create(w, "grace@c.test", "Grace H."));
    let cards = vcard::parse(
        b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Grace Hopper\r\nEMAIL:grace@c.test\r\nORG:Navy\r\nEND:VCARD\r\n\
          BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada Lovelace\r\nEMAIL:ada@b.test\r\nEMAIL:ada2@b.test\r\n\
          TEL;TYPE=CELL:+44\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nobody\r\nEND:VCARD\r\n",
    );
    let r = w.write(BOB, |w| contacts::import(w, &cards));
    assert_eq!(r, contacts::Imported { added: 1, updated: 2, skipped: 1 });
    let grace = w.contact(BOB, "grace@c.test").unwrap();
    assert_eq!((grace.name.as_str(), grace.details.organization.as_str()), ("Grace H.", "Navy"));
    assert!(w.trusts(BOB, "ada@b.test"));
    assert_eq!(w.contact(BOB, "ada2@b.test").unwrap().details.phones[0].number, "+44");
    let again = w.write(BOB, |w| contacts::import(w, &cards));
    assert_eq!((again.added, again.updated), (0, 0));

    let db = &w.at(BOB).db;
    let names = |f: &str| contacts::list(db, f, 10).unwrap().into_iter().map(|c| c.addr).collect::<Vec<_>>();
    assert_eq!(names("ada"), ["ada2@b.test", "ada@b.test"]);
    assert_eq!(names("%"), [""; 0]);
    assert_eq!(contacts::address_book(db).unwrap().len(), 3);
}

/// Everyone written to goes into the address book, once, and their held mail
/// is released; ourselves never.
#[test]
fn recipients_join_the_book() {
    let mut w = World::new(&[BOB]);
    stranger(&mut w, "ann@y.test");
    assert_eq!(w.count(BOB, Tag::Unverified), 1);
    assert_eq!(w.contact(BOB, "ann@y.test").unwrap().origin, ContactOrigin::IncomingFrom);
    let d = Draft {
        cc: vec![Address::new("Me", "Bob@x.test")],
        bcc: vec![Address::new("Cy", "cy@y.test")],
        ..draft("ANN@y.test", "re", "x")
    };
    w.send(BOB, &d);
    for addr in ["ann@y.test", "cy@y.test"] {
        let c = w.contact(BOB, addr).unwrap();
        assert!(c.origin == ContactOrigin::Manual && !c.verified);
    }
    assert_eq!(w.contact(BOB, "cy@y.test").unwrap().name, "Cy");
    assert!(w.contact(BOB, BOB).is_none());
    assert_eq!(w.ops(BOB, "contact.accept"), 2);
    assert_eq!((w.count(BOB, Tag::Unverified), w.count(BOB, Tag::Inbox)), (0, 1));
    w.send(BOB, &d); // records nothing new
    assert_eq!(w.ops(BOB, "contact.accept"), 2);
}

#[test]
fn signatures_by_name() {
    let mut w = World::new(&[BOB]);
    let sig =
        |name: &str, text: &str| signatures::Signature { name: name.into(), text: text.into(), ..Default::default() };
    let default = |w: &mut World| signatures::default(&w.at(BOB).db).unwrap().map(|s| s.id);
    assert!(signatures::list(&w.at(BOB).db).unwrap().is_empty() && default(&mut w).is_none());
    // The first is the default until someone chooses.
    let work = w.write(BOB, |w| signatures::save(w, &sig(" Work ", "Bob")));
    let home = w.write(BOB, |w| signatures::save(w, &sig("home", "B.")));
    assert_eq!(default(&mut w).as_ref(), Some(&work));
    let names: Vec<_> = signatures::list(&w.at(BOB).db).unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["home", "Work"]);
    w.write(BOB, |w| signatures::set_default(w, &home));
    assert_eq!(default(&mut w).as_ref(), Some(&home));
    // None is a choice too, and stays one.
    w.write(BOB, |w| signatures::set_default(w, ""));
    w.write(BOB, |w| signatures::save(w, &sig("third", "3")));
    assert!(default(&mut w).is_none());
    // Removing the default leaves none.
    w.write(BOB, |w| signatures::set_default(w, &work));
    w.write(BOB, |w| signatures::remove(w, &work));
    assert!(default(&mut w).is_none() && signatures::get(&w.at(BOB).db, &work).unwrap().is_none());
    // Every change travelled as a setting.
    assert_eq!(w.ops(BOB, "config.set"), 9);
}

#[test]
fn the_blocklist_trashes_on_arrival() {
    let mut w = World::new(&[BOB]);
    w.write(BOB, |w| contacts::block(w, "@Spam.test"));
    let id = stranger(&mut w, "a@spam.test");
    stranger(&mut w, "a@mail.spam.test"); // a subdomain is not the domain
    assert_eq!((w.count(BOB, Tag::Trash), w.count(BOB, Tag::Unverified)), (1, 1));
    assert_eq!(w.detail(BOB, id).trashed.as_ref().unwrap().reason, TrashReason::Blocked);
    assert_eq!(w.ops(BOB, "msg.trash"), 0); // every device decides this alone
    assert!(w.contact(BOB, "a@spam.test").unwrap().blocked && !w.contact(BOB, "a@mail.spam.test").unwrap().blocked);
    assert_eq!(contacts::blocklist(&w.at(BOB).db).unwrap(), ["@Spam.test"]);
    w.write(BOB, |w| contacts::unblock(w, "@spam.TEST"));
    assert!(!contacts::is_blocked(&w.at(BOB).db, "a@spam.test").unwrap());
}

#[test]
fn strict_mode_trashes_cleartext() {
    let mut w = World::new(&[ALICE, BOB]);
    w.set(BOB, config::ENCRYPTION_MODE, "2");
    w.send(ALICE, &draft(BOB, "clear", "x"));
    w.sync(ALICE);
    let out = w.sync(BOB)[0];
    assert!(out.trashed);
    assert_eq!(w.detail(BOB, out.id.unwrap()).trashed.as_ref().unwrap().reason, TrashReason::Cleartext);
}

#[test]
fn deadlines() {
    let mut w = World::new(&[BOB]);
    let id = stranger(&mut w, "stranger@z.test");
    // 0 days in Unverified means never sweep.
    w.set(BOB, config::UNVERIFIED_TRASH_DAYS, "0");
    w.at(BOB).db.execute("UPDATE held SET held_at = 0", []).unwrap();
    organize::housekeeping(w.at(BOB)).unwrap();
    assert_eq!(w.count(BOB, Tag::Unverified), 1);
    // Past the window it goes to Trash, recoverably.
    w.set(BOB, config::UNVERIFIED_TRASH_DAYS, "30");
    assert_eq!(organize::housekeeping(w.at(BOB)).unwrap().swept, 1);
    assert_eq!(w.detail(BOB, id).trashed.as_ref().unwrap().reason, TrashReason::Unaccepted);
    // Restoring it accepts its sender.
    w.write(BOB, |w| organize::restore(w, id));
    assert_eq!(w.count(BOB, Tag::Inbox), 1);
    assert!(w.trusts(BOB, "stranger@z.test"));
    // Trash with a window of 0 days destroys at the next housekeeping, and
    // the message does not come back.
    w.set(BOB, config::TRASH_PURGE_DAYS, "0");
    w.write(BOB, |w| organize::trash(w, id, TrashReason::User));
    assert_eq!(organize::housekeeping(w.at(BOB)).unwrap().purged, 1);
    assert!(search::detail(&w.at(BOB).db, id).unwrap().is_none());
    w.deliver(BOB, "From: stranger@z.test\r\nSubject: hi\r\n\r\nx\r\n");
    let out = w.sync(BOB)[0];
    assert!(out.duplicate && out.id.is_none());
    assert_eq!(w.number(BOB, "SELECT count(*) FROM threads"), 0);
}

#[test]
fn originals_are_kept_as_long_as_the_setting_says() {
    let mut w = World::new(&[BOB]);
    w.set(BOB, config::RAW_MIME_DAYS, "0");
    let none = stranger(&mut w, "a@z.test");
    assert!(!w.detail(BOB, none).raw_available);
    w.set(BOB, config::RAW_MIME_DAYS, "-1");
    let forever = stranger(&mut w, "b@z.test");
    assert!(w.detail(BOB, forever).raw_available && w.detail(BOB, forever).raw_expires_at.is_none());
    w.set(BOB, config::RAW_MIME_DAYS, "30");
    let id = stranger(&mut w, "c@z.test");
    assert!(w.detail(BOB, id).raw_expires_at.is_some());
    w.at(BOB).db.execute("UPDATE messages SET raw_expires_at=1 WHERE raw_expires_at IS NOT NULL", []).unwrap();
    assert_eq!(organize::housekeeping(w.at(BOB)).unwrap().raw_expired, 1);
    assert!(!w.detail(BOB, id).raw_available);
    assert!(export::source(w.at(BOB), id).unwrap().is_none());
}

#[test]
fn labels_and_archive() {
    let mut w = World::new(&[BOB]);
    w.write(BOB, |w| organize::accept(w, "friend@z.test"));
    let id = stranger(&mut w, "friend@z.test");
    let label = w.write(BOB, |w| organize::create_label(w, "Reading list", "#2b8a3e")).unwrap();
    assert_eq!(w.write(BOB, |w| organize::create_label(w, "reading LIST", "")), Some(label));
    w.write(BOB, |w| {
        organize::set_label(w, id, label, true)?;
        organize::set_label(w, id, label, true)?; // no op for no change
        organize::archive(w, id, true)
    });
    assert_eq!((w.count(BOB, Tag::Inbox), w.count(BOB, Tag::Archive)), (0, 1));
    let list = w.list(BOB, search::Filter { label: Some(label), ..Default::default() });
    assert_eq!(list[0].labels[0].name, "Reading list");
    assert_eq!(organize::labels(&w.at(BOB).db).unwrap()[0].count, 1);
    assert_eq!(w.ops(BOB, "label.add"), 2);
    let other = w.write(BOB, |w| organize::create_label(w, "Work", "")).unwrap();
    assert!(!w.write(BOB, |w| organize::rename_label(w, other, "READING list", "")));
    assert!(w.write(BOB, |w| organize::rename_label(w, label, "Reading List", "#fff")));
    assert!(w.write(BOB, |w| organize::delete_label(w, label)));
    assert!(w.detail(BOB, id).labels.is_empty());
}

#[test]
fn turning_gating_off_releases_what_waits() {
    let mut w = World::new(&[BOB]);
    stranger(&mut w, "a@z.test");
    w.set(BOB, config::GATING, "0");
    stranger(&mut w, "b@z.test");
    assert_eq!((w.count(BOB, Tag::Unverified), w.count(BOB, Tag::Inbox)), (0, 2));
    // What belongs to this device is not told to the others.
    let before = w.ops(BOB, "config.set");
    w.set(BOB, config::POLL_SECONDS, "60");
    assert_eq!(w.ops(BOB, "config.set"), before);
}

#[test]
fn threads_join_when_a_message_connects_them() {
    let mut w = World::new(&[BOB]);
    w.deliver(BOB, "From: a@z.test\r\nMessage-ID: <1@z>\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\n\r\n1\r\n");
    w.deliver(BOB, "From: a@z.test\r\nMessage-ID: <3@z>\r\nDate: Wed, 3 Jan 2024 10:00:00 +0000\r\nIn-Reply-To: <2@z>\r\n\r\n3\r\n");
    w.sync(BOB);
    assert_eq!(w.number(BOB, "SELECT count(*) FROM threads"), 2);
    w.deliver(
        BOB,
        "From: a@z.test\r\nMessage-ID: <2@z>\r\nDate: Tue, 2 Jan 2024 10:00:00 +0000\r\nReferences: <1@z>\r\n\r\n2\r\n",
    );
    w.sync(BOB);
    assert_eq!(w.number(BOB, "SELECT count(*) FROM threads"), 1);
    let id = w.by_mid(BOB, "2@z").id;
    let thread = search::thread(&w.at(BOB).db, id).unwrap();
    let texts: Vec<String> = thread.iter().map(|id| w.detail(BOB, *id).preview.clone()).collect();
    assert_eq!(texts, ["1", "2", "3"]);
}
