// SPDX-License-Identifier: MPL-2.0
//! Mail made to do harm.

use super::*;
use crate::crypto::{autocrypt, pgp::Pgp};

/// Anyone can put our public key in their own header. It must not replace
/// the secret one in the database.
#[test]
fn our_own_key_in_anothers_header_does_not_cost_us_the_secret() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    let (fpr, _) = w.own_key(BOB);
    let key = w.at(BOB).pgp.export_autocrypt(&fpr, BOB).unwrap();
    let header = autocrypt::format("mallory@y.test", &key, true);
    w.deliver(BOB, format!("From: mallory@y.test\r\nSubject: hi\r\nAutocrypt: {header}\r\n\r\nx\r\n"));
    w.sync(BOB);
    w.restart(BOB);
    assert!(w.at(BOB).pgp.has_secret(&fpr));
    w.send(ALICE, &draft(BOB, "still", "readable"));
    w.sync_all(&[ALICE, BOB]);
    let id = w.find(BOB, Tag::Inbox, "still").unwrap();
    assert_eq!(w.detail(BOB, id).body_text.trim(), "readable");
}

/// Nor when the keyring in memory never loaded the secret, or could not.
#[test]
fn a_stored_secret_outlives_a_keyring_without_it() {
    let mut w = World::new(&[BOB]);
    let (fpr, _) = w.own_key(BOB);
    let key = w.at(BOB).pgp.export_autocrypt(&fpr, BOB).unwrap();
    let stored = |w: &mut World| {
        let row = "SELECT data, secret FROM keys WHERE fingerprint=?1";
        w.at(BOB).db.query_row(row, [&fpr], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, bool>(1)?))).unwrap()
    };

    w.at(BOB).pgp = Pgp::new();
    w.write(BOB, |w| keyring::store(w, &key));
    assert!(stored(&mut w).1);
    w.restart(BOB);
    assert!(w.at(BOB).pgp.has_secret(&fpr));

    // One that cannot be read is still no worse than the public half.
    w.at(BOB).db.execute("UPDATE keys SET data=x'00' WHERE fingerprint=?1", [&fpr]).unwrap();
    w.at(BOB).pgp = Pgp::new();
    w.write(BOB, |w| keyring::store(w, &key));
    assert_eq!(stored(&mut w), (vec![0], true));
}

#[test]
fn keys_are_not_replaced_by_old_mail_or_gossip_or_once_verified() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    let real = w.contact(BOB, ALICE).unwrap().fingerprint;
    let mut fake = Pgp::new();
    let theirs = fake.generate("<alice@x.test>").unwrap();
    let header = autocrypt::format(ALICE, &fake.export_autocrypt(&theirs, ALICE).unwrap(), true);
    let forged = |date: &str| format!("From: {ALICE}\r\nDate: {date}\r\nAutocrypt: {header}\r\n\r\n{date}\r\n");
    w.deliver(BOB, forged("Mon, 1 Jan 2024 10:00:00 +0000"));
    w.sync(BOB);
    assert_eq!(w.contact(BOB, ALICE).unwrap().fingerprint, real);
    let seen = w.number(BOB, "SELECT key_seen_at FROM contacts WHERE addr='alice@x.test'");
    w.write(BOB, |w| {
        assert!(!contacts::adopt_key(w, ALICE, &theirs, contacts::KeySource::Gossip, seen + 1000)?);
        Ok(())
    });
    w.write(BOB, |w| contacts::set_verified(w, ALICE, &real));
    w.deliver(BOB, forged(&crate::mime::headers::format_date(crate::util::now_ms() + 60_000)));
    w.sync(BOB);
    assert_eq!(w.contact(BOB, ALICE).unwrap().fingerprint, real);
    assert!(w.contact(BOB, ALICE).unwrap().verified);
}

/// A sender can only pass on the keys of people the message went to.
#[test]
fn gossip_about_others_is_ignored() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    w.write(BOB, |w| contacts::create(w, CAROL, ""));
    let (alice, bob) = (w.own_key(ALICE).0, w.own_key(BOB).0);
    let key = w.at(ALICE).pgp.export_autocrypt(&alice, CAROL).unwrap();
    let inner = format!(
        "From: {ALICE}\r\nTo: {BOB}\r\nSubject: s\r\nAutocrypt-Gossip: {}\r\n\r\nx\r\n",
        autocrypt::format(CAROL, &key, false)
    );
    let armored = w.at(ALICE).pgp.encrypt(inner.as_bytes(), &[&bob], Some(&alice)).unwrap();
    let body = crate::mime::builder::encrypted_body(&String::from_utf8(armored).unwrap());
    w.deliver(BOB, format!("From: {ALICE}\r\nTo: {BOB}\r\n{body}"));
    assert!(w.sync(BOB)[0].id.is_some());
    assert!(w.contact(BOB, CAROL).unwrap().fingerprint.is_empty());
}

/// The server can add headers to encrypted mail. They must not make it a
/// handshake, which would hide it.
#[test]
fn a_handshake_header_outside_the_encryption_hides_nothing() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    w.send(ALICE, &draft(BOB, "read me", "x"));
    let o = compose::due(&w.at(ALICE).db).unwrap().remove(0);
    w.deliver(BOB, [b"Secure-Join: vc-contact-confirm\r\n", &o.raw[..]].concat());
    assert!(!w.sync(BOB)[0].hidden);
    assert!(w.find(BOB, Tag::Inbox, "read me").is_some());
}

#[test]
fn malformed_mail_is_stored_all_the_same() {
    let mut w = World::new(&[BOB]);
    let junk: [&[u8]; 6] = [
        b"",
        b"\r\n\r\n",
        b"no headers at all",
        b"From: \xff\xfe\r\nDate: never\r\nMessage-ID: <>\r\n\r\n\0\xff",
        b"Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=b\r\n\r\n--b\r\n\r\n--b\r\n\r\n--b--",
        b"Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=b\r\n\r\n--b\r\n\r\nx\r\n--b\r\n\r\n--b--",
    ];
    for raw in junk {
        w.deliver(BOB, raw);
        w.deliver(BOB, raw);
    }
    let out = w.sync(BOB);
    assert!(out.chunks(2).all(|p| p[0].id.is_some() && !p[0].duplicate && p[1].duplicate));
}
