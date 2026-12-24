// SPDX-License-Identifier: MPL-2.0
//! SecureJoin's setup-contact protocol (ADR 0021): Alice shows an invite, Bob
//! scans it.

use super::*;
use crate::crypto::autocrypt;
use crate::mime::OutgoingMail;
use crate::mime::builder::encrypted_body;
use crate::util::now_ms;
use securejoin::{Invite, JoinState};

const MALLORY: &str = "mallory@x.test";

/// Runs a handshake to its end: each fetches and answers in turn. A pass
/// sends before it fetches, so an answer leaves on the pass after.
fn exchange(w: &mut World, a: &str, b: &str) {
    for _ in 0..7 {
        w.sync_all(&[b, a]);
    }
}

fn verified(w: &mut World, name: &str, addr: &str) -> bool {
    let theirs = w.own_key(addr).0;
    w.contact(name, addr).is_some_and(|c| c.verified && c.fingerprint == theirs)
}

fn state(w: &mut World, name: &str, addr: &str) -> Option<JoinState> {
    securejoin::join_for(&w.at(name).db, addr).unwrap().map(|j| j.state)
}

fn invite(w: &mut World) -> Invite {
    Invite::parse(&w.write(ALICE, securejoin::invite).format()).unwrap()
}

fn on_wire(w: &World, what: &str) -> bool {
    w.wire.iter().any(|e| e.data.contains(what))
}

#[test]
fn invites_round_trip() {
    let inv = Invite {
        fpr: "0123456789ABCDEF0123456789ABCDEF01234567".into(),
        addr: "ann+x@x.test".into(),
        name: "Ann Ödegaard & Co".into(),
        invitenumber: "AbCdEfGhIjKlMn-_12".into(),
        authcode: "zyxwvutsrqponm_-98".into(),
    };
    let text = inv.format();
    assert!(text.starts_with("OPENPGP4FPR:0123456789ABCDEF") && !text.contains(' '));
    assert_eq!(Invite::parse(&text), Some(inv));

    // Delta Chat's own link form, as its apps share it.
    let link = "https://i.delta.chat/#0123456789ABCDEF0123456789ABCDEF01234567&v=3&i=AbCdEfGhIjKlMn&s=zyxwvutsrqponm\
                &a=dc%40x.test&n=Dee+Cee";
    let dc = Invite::parse(link).unwrap();
    assert_eq!((dc.addr.as_str(), dc.name.as_str()), ("dc@x.test", "Dee Cee"));
    // Lower case and a percent-encoded '#' from a phone's camera app.
    let tokens = "a=x%40x.test&i=AbCdEfGhIjKlMn&s=zyxwvutsrqponm";
    let fpr = "0123456789abcdef0123456789abcdef01234567";
    assert!(Invite::parse(&format!("openpgp4fpr:{fpr}%23{tokens}")).is_some());

    // Not invites: groups and channels, missing tokens, a short fingerprint,
    // no address, and anything else.
    for bad in [
        format!("{text}&g=Team&x=abcdefghijklmn"),
        format!("OPENPGP4FPR:{fpr}#a=x%40x.test"),
        format!("OPENPGP4FPR:{fpr}"),
        format!("OPENPGP4FPR:0123#{tokens}"),
        format!("OPENPGP4FPR:{fpr}#i=AbCdEfGhIjKlMn&s=zyxwvutsrqponm"),
        "E3PAIR1:whatever".into(),
        "é".into(),
        String::new(),
    ] {
        assert_eq!(Invite::parse(&bad), None, "{bad}");
    }
}

#[test]
fn both_become_verified() {
    let mut w = World::new(&[ALICE, BOB]);
    let inv = invite(&mut w);
    assert_eq!(invite(&mut w), inv); // the same until renewed
    assert_eq!(inv.fpr, w.own_key(ALICE).0);
    w.write(BOB, |w| securejoin::join(w, &inv));
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Requested));
    // The first step is cleartext and carries only the invite number, never
    // the token.
    w.sync(BOB);
    let request = &w.wire[0].data;
    assert!(request.contains("Secure-Join: vc-request") && request.contains(&inv.invitenumber));
    assert!(request.contains("Autocrypt: addr=bob@x.test"));

    exchange(&mut w, ALICE, BOB);
    assert!(verified(&mut w, ALICE, BOB) && verified(&mut w, BOB, ALICE));
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Done));
    assert!(!on_wire(&w, &inv.authcode)); // only ever encrypted
    for name in [ALICE, BOB] {
        // Nothing of it is mail to read.
        assert_eq!(w.number(name, "SELECT count(*) FROM messages WHERE hidden=0"), 0);
    }
    assert!(w.trusts(ALICE, BOB) && w.trusts(BOB, ALICE));
    assert_eq!((w.ops(ALICE, "contact.verify"), w.ops(ALICE, "sj.invite")), (1, 1));
    assert_eq!(w.ops(BOB, "sj.join"), 3);
    // Mail between them is now marked verified.
    w.send(BOB, &draft(ALICE, "after", "after"));
    w.sync_all(&[BOB, ALICE]);
    assert!(w.list(ALICE, Tag::Inbox)[0].verified);
}

#[test]
fn a_known_key_skips_a_step() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    let inv = invite(&mut w);
    w.write(BOB, |w| securejoin::join(w, &inv));
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::AuthSent));
    exchange(&mut w, ALICE, BOB);
    assert!(verified(&mut w, ALICE, BOB) && verified(&mut w, BOB, ALICE));
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Done));
}

/// The invite names a key that is not Alice's: Bob never sends the token.
#[test]
fn a_wrong_fingerprint_ends_it() {
    let mut w = World::new(&[ALICE, BOB, MALLORY]);
    let inv = Invite { fpr: w.own_key(MALLORY).0, ..invite(&mut w) };
    w.write(BOB, |w| securejoin::join(w, &inv));
    exchange(&mut w, ALICE, BOB);
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Requested));
    assert!(!w.contact(BOB, ALICE).unwrap().verified && !w.contact(ALICE, BOB).unwrap().verified);
}

#[test]
fn a_wrong_token_verifies_only_one_side() {
    let mut w = World::new(&[ALICE, BOB]);
    let inv = Invite { authcode: "notTheRealToken123".into(), ..invite(&mut w) };
    w.write(BOB, |w| securejoin::join(w, &inv));
    exchange(&mut w, ALICE, BOB);
    // Alice's key was the one named; Alice never confirmed Bob.
    assert!(verified(&mut w, BOB, ALICE) && !w.contact(ALICE, BOB).unwrap().verified);
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::AuthSent));
}

#[test]
fn a_renewed_invite_stops_working() {
    let mut w = World::new(&[ALICE, BOB]);
    let old = invite(&mut w);
    let new = w.write(ALICE, securejoin::renew_invite);
    assert_ne!(new.invitenumber, old.invitenumber);
    w.write(BOB, |w| securejoin::join(w, &old));
    exchange(&mut w, ALICE, BOB);
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Requested));
    assert!(!on_wire(&w, "BEGIN PGP MESSAGE"));
}

#[derive(PartialEq)]
enum Forged {
    /// Encrypted, signed with her own key, and saying it is meant for Alice.
    Whole,
    Unsigned,
    NotSaidToBeForAlice,
    Cleartext,
}

/// Mallory writes to Alice, naming whatever she likes as the step and its
/// headers.
fn forge(w: &mut World, headers: &[(&str, &str)], how: Forged) {
    let ((me, autocrypt), (peer, _)) = (w.own_key(MALLORY), w.own_key(ALICE));
    let headers = headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
    let mut mail = OutgoingMail {
        from: Address::new("", MALLORY),
        to: vec![Address::new("", ALICE)],
        subject: "Secure-Join".into(),
        date: now_ms(),
        message_id: format!("{}@x.test", uuid::Uuid::new_v4()),
        text: "Secure-Join".into(),
        extra_headers: vec![("Autocrypt".into(), autocrypt)],
        ..Default::default()
    };
    let raw = if how != Forged::Cleartext {
        mail.inner_headers = headers;
        let pgp = &w.at(MALLORY).pgp;
        if how != Forged::NotSaidToBeForAlice {
            let key = pgp.export_autocrypt(&peer, ALICE).unwrap();
            mail.extra_headers.push(("Autocrypt-Gossip".into(), autocrypt::format(ALICE, &key, false)));
        }
        let entity = mail.with_protected_headers(&mail.content_entity());
        let armored =
            pgp.encrypt(entity.as_bytes(), &[&peer, &me], (how != Forged::Unsigned).then_some(me.as_str())).unwrap();
        (mail.header_block(Some("...")) + &encrypted_body(&String::from_utf8(armored).unwrap())).into_bytes()
    } else {
        mail.extra_headers.extend::<Vec<_>>(headers);
        mail.build()
    };
    w.deliver(ALICE, raw);
    w.sync(ALICE);
}

/// Mallory saw Alice's code. Her token is right; what she claims is not.
#[test]
fn the_token_counts_only_from_the_key_it_names() {
    let mut w = World::new(&[ALICE, BOB, MALLORY]);
    w.introduce(ALICE, MALLORY);
    let inv = invite(&mut w);
    let (bobs, hers) = (w.own_key(BOB).0, w.own_key(MALLORY).0);
    let step = |fpr| {
        [
            ("Secure-Join", "vc-request-with-auth"),
            ("Secure-Join-Auth", inv.authcode.as_str()),
            ("Secure-Join-Fingerprint", fpr),
        ]
    };
    let nobody = |w: &mut World, why: &str| {
        assert_eq!(w.number(ALICE, "SELECT count(*) FROM contacts WHERE verified=1"), 0, "{why}");
    };
    forge(&mut w, &step(&bobs), Forged::Whole);
    nobody(&mut w, "signed by another key");
    forge(&mut w, &step(&hers), Forged::Cleartext);
    nobody(&mut w, "cleartext");
    forge(&mut w, &step(&hers), Forged::Unsigned);
    nobody(&mut w, "not signed");
    forge(&mut w, &step(&hers), Forged::NotSaidToBeForAlice);
    nobody(&mut w, "does not say it was meant for Alice, so it could be forwarded");
    // Encrypted and signed by the key she names, the token is what the
    // invite promises: Mallory, as Mallory, is verified.
    forge(&mut w, &step(&hers), Forged::Whole);
    assert!(verified(&mut w, ALICE, MALLORY));
    assert!(w.contact(ALICE, BOB).is_none());
}

/// Alice's second device fetches Bob's steps and answers them.
#[test]
fn another_device_answers() {
    let mut w = World::new(&[ALICE, BOB]);
    let inv = invite(&mut w);
    w.second_device(ALICE, "alice2");
    w.write(BOB, |w| securejoin::join(w, &inv));
    exchange(&mut w, "alice2", BOB);
    assert!(verified(&mut w, "alice2", BOB) && verified(&mut w, BOB, ALICE));
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Done));
}

#[test]
fn ones_own_code_the_blocked_and_the_late() {
    let mut w = World::new(&[ALICE, BOB]);
    let inv = invite(&mut w);
    let own = w.at(ALICE).write(|w| securejoin::join(w, &inv));
    assert!(matches!(own, Err(Error::Join(securejoin::Refusal::OwnCode))));
    w.write(BOB, |w| contacts::block(w, ALICE));
    let blocked = w.at(BOB).write(|w| securejoin::join(w, &inv));
    assert!(matches!(blocked, Err(Error::Join(securejoin::Refusal::Blocked(_)))));
    w.write(BOB, |w| contacts::unblock(w, ALICE));
    w.write(BOB, |w| securejoin::join(w, &inv));
    let later = now_ms() + securejoin::JOIN_TIMEOUT_MS + 1000;
    assert_eq!(w.write(BOB, |w| securejoin::expire(w, later)), 1);
    assert_eq!(state(&mut w, BOB, ALICE), Some(JoinState::Failed));
    assert_eq!(w.write(BOB, |w| securejoin::expire(w, later)), 0);
}
