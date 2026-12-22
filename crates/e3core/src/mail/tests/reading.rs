// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::store::oplog::merge_key;
use crate::util::now_ms;

/// Alice writes to Bob, and Bob fetches. Returns Bob's copy.
fn alice_writes(w: &mut World, subject: &str, receipt: bool, disappear: i64) -> i64 {
    let d = Draft {
        request_receipt: receipt,
        ephemeral_seconds: disappear,
        ..draft(BOB, subject, &format!("text of {subject}"))
    };
    w.send(ALICE, &d);
    w.sync(ALICE);
    w.sync(BOB)[0].id.unwrap()
}

fn sent(w: &mut World, subject: &str) -> Detail {
    let id = w.find(ALICE, Tag::Sent, subject).unwrap();
    w.detail(ALICE, id)
}

fn queued(w: &mut World, name: &str) -> i64 {
    w.number(name, "SELECT count(*) FROM messages WHERE hidden=1 AND subject='Receipt Notification'")
}

fn read(w: &mut World, name: &str, id: i64) {
    w.write(name, |w| organize::mark_read(w, id, true));
}

fn know_alice(w: &mut World) {
    w.write(BOB, |w| contacts::create(w, ALICE, ""));
}

#[test]
fn a_receipt_and_back() {
    let mut w = World::new(&[ALICE, BOB]);
    know_alice(&mut w);
    let id = alice_writes(&mut w, "minutes", true, 0);
    assert_eq!(w.detail(BOB, id).receipt_to, ALICE);
    assert_eq!(queued(&mut w, BOB), 0); // fetching is not reading
    read(&mut w, BOB, id);
    w.sync_all(&[BOB, ALICE]);
    let read_by = sent(&mut w, "minutes").read_by;
    assert_eq!(read_by.iter().map(|r| r.addr.as_str()).collect::<Vec<_>>(), [BOB]);
    // The receipt is not mail to read.
    assert_eq!((w.count(ALICE, Tag::Inbox), w.count(ALICE, Tag::Unverified)), (0, 0));
    // Reading again sends nothing more.
    w.write(BOB, |w| organize::mark_read(w, id, false));
    read(&mut w, BOB, id);
    assert_eq!((queued(&mut w, BOB), w.ops(BOB, "mdn.sent")), (1, 1));
}

#[test]
fn encrypted_mail_gets_an_encrypted_receipt() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    let id = alice_writes(&mut w, "secret", true, 0);
    assert!(w.detail(BOB, id).encrypted);
    // The request itself is inside the encryption.
    assert!(!w.wire.last().unwrap().data.contains("Disposition-Notification-To"));
    let before = w.wire.len();
    read(&mut w, BOB, id);
    w.sync_all(&[BOB, ALICE]);
    assert_eq!(w.wire.len(), before + 1);
    let wire = &w.wire.last().unwrap().data;
    assert!(wire.contains("multipart/encrypted") && !wire.contains("disposition-notification"));
    assert_eq!(sent(&mut w, "secret").read_by.len(), 1);
}

#[test]
fn no_receipt_unless_trusted_and_allowed() {
    let mut w = World::new(&[ALICE, BOB]);
    let check = |w: &mut World, subject: &str, held: bool| {
        let id = alice_writes(w, subject, true, 0);
        assert_eq!(w.detail(BOB, id).held_at.is_some(), held, "{subject}");
        read(w, BOB, id);
        assert_eq!(queued(w, BOB), 0, "{subject}");
    };
    check(&mut w, "a stranger", true);
    know_alice(&mut w);
    w.write(BOB, |w| contacts::set_trust(w, ALICE, Some(false)));
    check(&mut w, "untrusted by hand", true);
    w.set(BOB, config::GATING, "0");
    check(&mut w, "untrusted, not held", false);
    w.write(BOB, |w| contacts::set_trust(w, ALICE, None));
    w.set(BOB, config::MDN_SEND, "never");
    check(&mut w, "never", false);
    w.set(BOB, config::MDN_SEND, "trusted");
    // Asked to send it to someone other than the sender.
    w.deliver(
        BOB,
        format!("From: {ALICE}\r\nMessage-ID: <e@x.test>\r\nDisposition-Notification-To: spy@y.test\r\n\r\nhi\r\n"),
    );
    let id = w.sync(BOB)[0].id.unwrap();
    read(&mut w, BOB, id);
    let plain = alice_writes(&mut w, "plain", false, 0);
    read(&mut w, BOB, plain);
    assert_eq!(queued(&mut w, BOB), 0);
}

/// Only someone the message went to can say they read it.
#[test]
fn a_forged_receipt_is_ignored() {
    let mut w = World::new(&[ALICE, BOB]);
    alice_writes(&mut w, "to bob only", true, 0);
    let mid = sent(&mut w, "to bob only").message_id;
    w.deliver(
        ALICE,
        format!(
            "From: {CAROL}\r\nTo: {ALICE}\r\nSubject: Read\r\nContent-Type: multipart/report; \
             report-type=disposition-notification; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nread\r\n\
             --b\r\nContent-Type: message/disposition-notification\r\n\r\nOriginal-Message-ID: <{mid}>\r\n\
             Disposition: manual-action/MDN-sent-manually; displayed\r\n--b--\r\n"
        ),
    );
    assert!(w.sync(ALICE)[0].hidden);
    assert!(sent(&mut w, "to bob only").read_by.is_empty());
}

/// Read on one device: another sends no second receipt.
#[test]
fn one_receipt_for_all_devices() {
    let mut w = World::new(&[ALICE, BOB]);
    know_alice(&mut w);
    let id = alice_writes(&mut w, "twice", true, 0);
    w.second_device(BOB, "bob2");
    let mid = w.detail(BOB, id).message_id;
    let key = merge_key("mdn.sent", &crate::payload! {"mid": mid});
    // As sync writes it down.
    w.at("bob2")
        .db
        .execute(
            "INSERT INTO ops(device, seq, hlc, kind, payload, mkey) VALUES('b', 1, 1, 'mdn.sent', '{}', ?1)",
            [key],
        )
        .unwrap();
    read(&mut w, "bob2", id);
    assert_eq!(queued(&mut w, "bob2"), 0);
    read(&mut w, BOB, id);
    assert_eq!(queued(&mut w, BOB), 1);
}

#[test]
fn disappearing_mail_goes_after_reading() {
    let mut w = World::new(&[ALICE, BOB]);
    know_alice(&mut w);
    let (now, hour) = (now_ms(), 3_600_000);
    let id = alice_writes(&mut w, "brief", false, 3600);
    let d = w.detail(BOB, id);
    assert_eq!((d.ephemeral_seconds, d.expires_at), (3600, None)); // unread: the clock has not started
    let expire = |w: &mut World, at: i64| w.write(BOB, |w| organize::expire_due(w, at));
    assert_eq!(expire(&mut w, now + 240 * hour), 0);
    read(&mut w, BOB, id);
    let at = w.detail(BOB, id).expires_at.unwrap();
    assert!((at - (now + hour)).abs() < 60_000);
    assert_eq!(organize::next_expiry(&w.at(BOB).db).unwrap(), Some(at));
    assert_eq!(expire(&mut w, at - 1), 0);
    assert_eq!(expire(&mut w, at), 1);
    assert_eq!(w.detail(BOB, id).trashed.as_ref().unwrap().reason, TrashReason::Expired);
    assert_eq!(w.ops(BOB, "msg.trash"), 1); // the other devices follow
    assert_eq!(organize::next_expiry(&w.at(BOB).db).unwrap(), None);
    // Alice's own copy started its clock when it was sent.
    let sent = sent(&mut w, "brief");
    assert!((sent.expires_at.unwrap() - (now + hour)).abs() < 60_000);
}

#[test]
fn trust_set_by_hand() {
    let mut w = World::new(&[ALICE, BOB]);
    // A stranger's mail waits; trusting them releases it and lets in the next.
    let held = alice_writes(&mut w, "one", false, 0);
    assert!(w.detail(BOB, held).held_at.is_some());
    w.write(BOB, |w| contacts::set_trust(w, ALICE, Some(true)));
    assert!(w.detail(BOB, held).held_at.is_none() && w.trusts(BOB, ALICE));
    let two = alice_writes(&mut w, "two", false, 0);
    assert!(w.detail(BOB, two).held_at.is_none());
    // Someone in the book, untrusted by hand: their mail waits again.
    know_alice(&mut w);
    w.write(BOB, |w| contacts::set_trust(w, ALICE, Some(false)));
    let three = alice_writes(&mut w, "three", false, 0);
    assert!(!w.trusts(BOB, ALICE) && w.detail(BOB, three).held_at.is_some());
    // Back to the rule: in the book, so trusted.
    w.write(BOB, |w| contacts::set_trust(w, ALICE, None));
    assert!(w.trusts(BOB, ALICE));
    assert_eq!(w.ops(BOB, "contact.trust"), 3);
    // Ourselves, always.
    w.write(BOB, |w| contacts::set_trust(w, BOB, Some(false)));
    assert!(w.trusts(BOB, BOB));
}
