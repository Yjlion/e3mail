// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::crypto::pgp::Pgp;
use crate::mime::{Attachment, parse};

#[test]
fn a_conversation_becomes_encrypted() {
    let mut w = World::new(&[ALICE, BOB, CAROL]);
    // 1. Alice writes first. She has no key for Bob, so it goes cleartext,
    //    carrying her Autocrypt header.
    let r = w.readiness(ALICE, &[BOB], SendEncryption::Auto);
    assert!(!r.will_encrypt && r.can_send());
    assert_eq!(r.missing_keys, [BOB]);
    let first = Draft {
        cc: vec![Address::new("Carol", CAROL)],
        attachments: vec![Attachment {
            filename: "q3.csv".into(),
            mime_type: "text/csv".into(),
            data: b"a,b\n1,2\n".into(),
        }],
        importance: 1,
        ..draft(BOB, "Thursday's numbers", "Hi Bob,\nnumbers attached.")
    };
    let sent = w.send(ALICE, &first);
    assert_eq!(w.detail(ALICE, sent).state, MessageState::Pending);
    w.sync(ALICE);
    assert_eq!(w.detail(ALICE, sent).state, MessageState::Sent);
    assert_eq!(w.count(ALICE, Tag::Sent), 1);
    assert!(w.wire[0].data.contains("Autocrypt: addr=alice@x.test"));

    // 2. Alice is a stranger to Bob, so it waits in Unverified, readable,
    //    with Alice's key learned but not verified.
    let out = w.sync(BOB);
    assert!(out[0].held && !out[0].trashed && !out[0].hidden);
    assert_eq!((w.count(BOB, Tag::Unverified), w.count(BOB, Tag::Inbox)), (1, 0));
    let msg = w.detail(BOB, out[0].id.unwrap());
    assert_eq!(msg.subject, "Thursday's numbers");
    assert_eq!(msg.cc, [Address::new("Carol", CAROL)]);
    assert_eq!(msg.importance, 1);
    assert_eq!(msg.attachments[0].filename, "q3.csv");
    assert_eq!(w.at(BOB).blobs.get(&msg.attachments[0].blob).unwrap(), b"a,b\n1,2\n");
    assert!(!msg.encrypted && msg.unread && msg.held_at.is_some());
    let alice = w.contact(BOB, ALICE).unwrap();
    assert!(!alice.fingerprint.is_empty() && !alice.verified && alice.prefer_encrypt);

    // 3. Accepting Alice releases her mail into the Inbox.
    assert_eq!(w.write(BOB, |w| organize::accept(w, ALICE)), 1);
    assert_eq!((w.count(BOB, Tag::Unverified), w.count(BOB, Tag::Inbox)), (0, 1));

    // 4. Bob replies: to Alice, and encrypted, now that her key is known.
    let mut reply = compose::reply(&w.at(BOB).db, msg.id, false, &English).unwrap().unwrap();
    assert_eq!(reply.to, [Address::new("alice", ALICE)]);
    assert_eq!(reply.subject, "Re: Thursday's numbers");
    assert_eq!(reply.text, "\n\nOn 6 Oct 2026, alice wrote:\n> Hi Bob,\n> numbers attached.\n");
    reply.text.insert_str(0, "The second column is off by one.");
    let id = w.send(BOB, &reply);
    assert!(w.detail(BOB, id).encrypted);
    w.sync(BOB);
    let wire = &w.wire.last().unwrap().data;
    assert!(wire.contains("multipart/encrypted") && wire.contains("Subject: ...\r\n"));
    assert!(!wire.contains("off by one") && !wire.contains("Thursday"));

    // 5. Alice wrote to Bob, so he is known: straight to her Inbox,
    //    decrypted, signed, and in the conversation.
    w.sync(ALICE);
    let inbox = w.list(ALICE, Tag::Inbox);
    assert_eq!(inbox.len(), 1);
    let got = w.detail(ALICE, inbox[0].id);
    assert_eq!(got.subject, "Re: Thursday's numbers");
    assert_eq!(got.preview, "The second column is off by one.");
    assert!(got.encrypted && got.signed_by_sender && !got.verified && !got.undecryptable);
    assert_eq!(search::thread(&w.at(ALICE).db, got.id).unwrap(), [sent, got.id]);

    // 6. Search finds the decrypted body.
    let find = |text: &str| search::Filter { tag: Tag::All, text: text.into(), ..Default::default() };
    assert_eq!(w.list(ALICE, find("colu one.")).len(), 1);
    assert_eq!(w.list(ALICE, find("\"OR ( — column")).len(), 0);
    assert_eq!(w.list(ALICE, find("— column")).len(), 1);
    assert_eq!(w.list(ALICE, find("—")).len(), 0);

    // 7. Bcc reaches the envelope, never a header.
    let secret = Draft { bcc: vec![Address::new("", CAROL)], ..draft(BOB, "bcc test", "x") };
    w.send(ALICE, &secret);
    w.sync(ALICE);
    let sent = w.wire.last().unwrap();
    assert_eq!(sent.rcpts, [BOB, CAROL]);
    assert!(!sent.data.contains(CAROL));
}

#[test]
fn a_reply_to_all_can_be_encrypted_by_gossip() {
    let mut w = World::new(&[ALICE, BOB, CAROL]);
    w.introduce(ALICE, BOB);
    w.introduce(ALICE, CAROL);
    let d = Draft { cc: vec![Address::new("", CAROL)], ..draft(BOB, "all", "x") };
    let id = w.send(ALICE, &d);
    assert!(w.detail(ALICE, id).encrypted);
    w.sync_all(&[ALICE, BOB]);
    assert!(!w.wire.last().unwrap().data.contains("Gossip"));
    let carol = w.own_key(CAROL).0;
    assert_eq!(w.contact(BOB, CAROL).unwrap().fingerprint, carol);
    let id = w.find(BOB, Tag::Inbox, "all").unwrap();
    let mut reply = compose::reply(&w.at(BOB).db, id, true, &English).unwrap().unwrap();
    assert_eq!(reply.to[0].addr, ALICE);
    assert_eq!(reply.cc, [Address::new("", CAROL)]);
    assert_eq!(reply.encryption, SendEncryption::Required);
    // Bcc'd people are not told of.
    reply.bcc = vec![Address::new("", BOB)];
    w.send(BOB, &reply);
    w.sync_all(&[BOB, CAROL]);
    assert!(w.list(CAROL, Tag::Unverified)[0].encrypted);
}

#[test]
fn strict_refuses_cleartext() {
    let mut w = World::new(&[ALICE]);
    w.set(ALICE, config::ENCRYPTION_MODE, "2");
    let none = vec!["x@y.test".to_owned()];
    let refused = |r: Result<i64>| match r {
        Err(Error::Refused(r)) => r,
        other => panic!("{other:?}"),
    };
    let d = draft("X@y.test", "s", "t");
    let got = refused(w.at(ALICE).write(|w| compose::queue(w, &d)));
    assert_eq!(got, policy::Refusal::RequiredNoKey(none.clone()));
    // Nor can the padlock ask for it.
    let r = w.readiness(ALICE, &["x@y.test"], SendEncryption::Plaintext);
    assert!(!r.can_send() && r.padlock_locked());
    assert_eq!(r.refusal, Some(policy::Refusal::Required));
    w.set(ALICE, config::ENCRYPTION_MODE, "1");
    let d = Draft { encryption: SendEncryption::Required, ..d };
    assert_eq!(refused(w.at(ALICE).write(|w| compose::queue(w, &d))), policy::Refusal::NoKey(none));
    let nobody = refused(w.at(ALICE).write(|w| compose::queue(w, &Draft::default())));
    assert_eq!(nobody, policy::Refusal::NoRecipient);
    // A refusal leaves nothing behind.
    assert_eq!(w.number(ALICE, "SELECT count(*) FROM messages"), 0);
}

#[test]
fn the_strictest_setting_wins() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    let id = w.contact(ALICE, BOB).unwrap().id;
    w.write(ALICE, |w| contacts::set_encryption_override(w, id, Some(EncryptionMode::Strict)));
    let r = w.readiness(ALICE, &[BOB, "x@y.test"], SendEncryption::Auto);
    assert_eq!(r.refusal, Some(policy::Refusal::RequiredNoKey(vec!["x@y.test".into()])));
    // Lenient encrypts only for those who prefer it.
    w.write(ALICE, |w| contacts::set_encryption_override(w, id, None));
    w.set(ALICE, config::ENCRYPTION_MODE, "0");
    assert!(w.readiness(ALICE, &[BOB], SendEncryption::Auto).will_encrypt);
    w.at(ALICE).db.execute("UPDATE contacts SET prefer_encrypt=0", []).unwrap();
    assert!(!w.readiness(ALICE, &[BOB], SendEncryption::Auto).will_encrypt);
    assert!(w.readiness(ALICE, &[BOB], SendEncryption::Required).can_send());
}

#[test]
fn mail_to_oneself_is_encrypted() {
    let mut w = World::new(&[ALICE, BOB]);
    let me = "Alice@X.test"; // compared normalised
    for mode in ["0", "1", "2"] {
        w.set(ALICE, config::ENCRYPTION_MODE, mode);
        let r = w.readiness(ALICE, &[me], SendEncryption::Auto);
        assert!(r.will_encrypt && r.can_send() && r.missing_keys.is_empty());
    }
    w.set(ALICE, config::ENCRYPTION_MODE, "1");
    let note = w.send(ALICE, &draft(me, "note", "remember the milk"));
    assert!(w.detail(ALICE, note).encrypted);
    w.sync(ALICE);
    let wire = &w.wire.last().unwrap().data;
    assert!(wire.contains("multipart/encrypted") && !wire.contains("milk"));

    // As it was sent it stays encrypted; decrypted, it is a plain message
    // any program can open.
    let src = export::source(w.at(ALICE), note).unwrap().unwrap();
    assert!(src.encrypted && String::from_utf8_lossy(&src.raw).contains("multipart/encrypted"));
    let eml = src.decrypted_eml().unwrap();
    let plain = parse(&eml);
    assert_ne!(plain.mime_type, "multipart/encrypted");
    assert_eq!(plain.headers.text("Subject"), "note");
    assert_eq!(plain.headers.all("Subject").count(), 1);
    assert!(String::from_utf8_lossy(&eml).contains("remember the milk"));
    assert_eq!(export::file_name(w.at(ALICE), note, "eml").unwrap(), "note.eml");

    // Its copy coming back is the same message. It shows in Sent and, being
    // addressed to us, in the Inbox.
    w.sync(ALICE);
    assert_eq!((w.count(ALICE, Tag::Sent), w.count(ALICE, Tag::Inbox)), (1, 1));
    assert_eq!(w.number(ALICE, "SELECT count(*) FROM messages"), 1);

    // With a stranger along, the stranger decides.
    let mixed = w.readiness(ALICE, &[me, "x@y.test"], SendEncryption::Auto);
    assert!(!mixed.will_encrypt);
    assert_eq!(mixed.missing_keys, ["x@y.test"]);

    // A Bcc to oneself keeps a message encrypted.
    w.send(ALICE, &draft(BOB, "hi", "x"));
    w.sync_all(&[ALICE, BOB]);
    let id = w.send(BOB, &Draft { bcc: vec![Address::new("", BOB)], ..draft(ALICE, "re", "secret plans") });
    assert!(w.detail(BOB, id).encrypted);
    w.sync(BOB);
    assert!(!w.wire.last().unwrap().data.contains("secret plans"));
}

#[test]
fn sent_to_oneself_is_in_the_inbox_too() {
    let mut w = World::new(&[ALICE, BOB]);
    let to = w.send(ALICE, &draft("ALICE@x.test", "to", "a"));
    let cc = w.send(ALICE, &Draft { cc: vec![Address::new("", ALICE)], ..draft(BOB, "cc", "b") });
    let bcc = w.send(ALICE, &Draft { bcc: vec![Address::new("", ALICE)], ..draft(BOB, "bcc", "c") });
    let other = w.send(ALICE, &draft(BOB, "o", "d"));
    let ids = |w: &mut World, tag: Tag| {
        let mut ids: Vec<i64> = w.list(ALICE, tag).iter().map(|m| m.id).collect();
        ids.sort_unstable();
        ids
    };
    assert!(ids(&mut w, Tag::Inbox).is_empty()); // not sent yet
    w.sync(ALICE);
    w.sync(ALICE);
    assert_eq!(ids(&mut w, Tag::Inbox), [to, cc, bcc]);
    assert_eq!(ids(&mut w, Tag::Sent), [to, cc, bcc, other]);
    // Written by us, so it arrives read.
    assert_eq!(search::count(&w.at(ALICE).db, Tag::Inbox, true).unwrap(), 0);

    // Archiving takes it out of the Inbox only; All mail holds everything.
    w.write(ALICE, |w| organize::archive(w, to, true));
    assert_eq!(ids(&mut w, Tag::Inbox), [cc, bcc]);
    assert_eq!(ids(&mut w, Tag::Archive), [to]);
    assert_eq!(ids(&mut w, Tag::All), [to, cc, bcc, other]);
    w.write(ALICE, |w| organize::trash(w, cc, TrashReason::User));
    assert_eq!(ids(&mut w, Tag::Inbox), [bcc]);
    assert_eq!(ids(&mut w, Tag::Sent), [to, bcc, other]);
    assert_eq!(ids(&mut w, Tag::Trash), [cc]);
}

/// multipart/signed without encryption (RFC 3156), as other clients send it.
#[test]
fn signed_mail_is_verified() {
    let mut w = World::new(&[ALICE, BOB]);
    let (fpr, autocrypt) = w.own_key(ALICE);
    let mut message = |id: &str, body: &str, tamper: bool, lf: bool| {
        let mut part = format!("Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n");
        let sig = w.at(ALICE).pgp.sign_detached(part.as_bytes(), &fpr).unwrap();
        if tamper {
            part = part.replace("pay", "PAY");
        }
        let raw = format!(
            "From: Alice <{ALICE}>\r\nTo: {BOB}\r\nSubject: signed\r\nMessage-ID: <{id}@x.test>\r\n\
             Autocrypt: {autocrypt}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/signed; micalg=pgp-sha256; \
             protocol=\"application/pgp-signature\"; boundary=\"b1\"\r\n\r\n--b1\r\n{part}\r\n--b1\r\n\
             Content-Type: application/pgp-signature\r\n\r\n{}\r\n--b1--\r\n",
            String::from_utf8(sig).unwrap()
        );
        // Some servers hand mail out with bare LF; the signature still holds.
        w.deliver(BOB, if lf { raw.replace("\r\n", "\n") } else { raw });
    };
    message("s1", "please pay the invoice", false, false);
    message("s2", "please pay the invoice", true, false);
    message("s3", "line one\r\nline two", false, true);
    w.sync(BOB);
    // The first carries the key that signed it.
    let first = w.by_mid(BOB, "s1@x.test");
    assert!(first.signed_by_sender && !first.encrypted);
    assert!(first.body_text.contains("please pay") && first.attachments.is_empty());
    assert!(!w.by_mid(BOB, "s2@x.test").signed_by_sender);
    assert!(w.by_mid(BOB, "s3@x.test").signed_by_sender);
}

/// Armour in a text body, as older clients and hand-made mail send it.
#[test]
fn inline_pgp() {
    let mut w = World::new(&[ALICE, BOB]);
    let ((alice, autocrypt), (bob, _)) = (w.own_key(ALICE), w.own_key(BOB));
    let bobs_key = w.at(BOB).pgp.export_public(&bob).unwrap();
    w.at(ALICE).pgp.import(&bobs_key).unwrap();
    let latin1 = |s: &str| s.chars().map(|c| c as u8).collect::<Vec<u8>>();
    let message = |id: &str, content_type: &str, body: &[u8]| {
        let head = format!(
            "From: Alice <{ALICE}>\r\nTo: {BOB}\r\nSubject: inline\r\nMessage-ID: <{id}@x.test>\r\n\
             Autocrypt: {autocrypt}\r\nMIME-Version: 1.0\r\nContent-Type: {content_type}\r\n\r\n"
        );
        [head.as_bytes(), body].concat()
    };
    let secret = w.at(ALICE).pgp.encrypt(&latin1("Geheim: Größe"), &[&bob], Some(&alice)).unwrap();
    let body = [&latin1("Grüße vorher\r\n")[..], &secret, b"\r\nnachher\r\n"].concat();
    w.deliver(BOB, message("i1", "text/plain; charset=iso-8859-1", &body));
    let clear = w.at(ALICE).pgp.sign_cleartext(b"Pay 5 EUR\r\n", &alice).unwrap();
    w.deliver(BOB, message("i2", "text/plain", &clear));
    let changed = String::from_utf8(clear.clone()).unwrap().replace("Pay 5", "Pay 500");
    w.deliver(BOB, message("i3", "text/plain", changed.as_bytes()));
    // By a key that is not the sender's.
    let mut stranger = Pgp::new();
    let theirs = stranger.generate("<alice@x.test>").unwrap();
    w.deliver(BOB, message("i4", "text/plain", &stranger.sign_cleartext(b"hello\r\n", &theirs).unwrap()));
    // An HTML alternative showing the same armour.
    let alternative = [
        &b"--b\r\nContent-Type: text/plain\r\n\r\n"[..],
        &clear,
        b"\r\n--b\r\nContent-Type: text/html\r\n\r\n<pre>",
        &clear,
        b"</pre>\r\n--b--\r\n",
    ];
    w.deliver(BOB, message("i5", "multipart/alternative; boundary=\"b\"", &alternative.concat()));
    w.sync(BOB);

    let i1 = w.by_mid(BOB, "i1@x.test");
    assert!(i1.encrypted && i1.signed_by_sender);
    assert_eq!(i1.body_text, "Grüße vorher\nGeheim: Größe\nnachher\n");
    let eml = export::source(w.at(BOB), i1.id).unwrap().unwrap().decrypted_eml().unwrap();
    let eml = String::from_utf8(eml).unwrap();
    assert!(eml.contains("Geheim: Größe") && eml.contains("Subject: inline") && !eml.contains("BEGIN PGP"));
    let i2 = w.by_mid(BOB, "i2@x.test");
    assert!(!i2.encrypted && i2.signed_by_sender);
    assert_eq!(i2.body_text.trim(), "Pay 5 EUR");
    assert!(!w.by_mid(BOB, "i3@x.test").signed_by_sender);
    let i4 = w.by_mid(BOB, "i4@x.test");
    assert!(!i4.signed_by_sender && !i4.body_text.contains("BEGIN PGP"));
    let i5 = w.by_mid(BOB, "i5@x.test");
    assert!(i5.signed_by_sender && i5.body_html.is_empty() && !i5.body_text.contains("BEGIN PGP"));
}

#[test]
fn undecryptable_mail_says_so_without_words() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    // A new key on Bob's side: what Alice encrypts to the old one is lost.
    w.at(BOB).db.execute("DELETE FROM keys WHERE secret=1", []).unwrap();
    w.at(BOB).config().set(config::SELF_FINGERPRINT, "").unwrap();
    w.restart(BOB);
    w.send(ALICE, &draft(BOB, "lost", "secret"));
    w.sync_all(&[ALICE, BOB]);
    let got = w.list(BOB, Tag::Inbox).remove(0);
    assert!(got.undecryptable && got.encrypted && !got.signed_by_sender);
    assert_eq!((got.subject.as_str(), got.preview.as_str()), ("...", ""));
    let d = w.detail(BOB, got.id);
    assert!(d.decrypt_error.is_some() && d.body_text.is_empty());
}

#[test]
fn a_lost_secret_key_is_not_replaced_quietly() {
    let mut w = World::new(&[ALICE]);
    w.own_key(ALICE);
    w.at(ALICE).db.execute("DELETE FROM keys", []).unwrap();
    w.restart(ALICE);
    let d = draft(BOB, "s", "t");
    assert!(matches!(w.at(ALICE).write(|w| compose::queue(w, &d)), Err(Error::Pgp(_))));
}

#[test]
fn html_is_quoted_as_html() {
    let mut w = World::new(&[BOB]);
    w.deliver(
        BOB,
        "From: Ada <ada@b.test>\r\nSubject: plans\r\nMessage-ID: <h1@b.test>\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/html; charset=utf-8\r\n\r\n<p>The <b>plan</b> is \
         <a href=\"https://plan.test/\">here</a>.</p><script>x()</script>\r\n",
    );
    w.deliver(BOB, "From: ada@b.test\r\nSubject: RE: p\r\nMessage-ID: <p1@b.test>\r\n\r\nplain\r\n> old\r\n");
    w.sync(BOB);
    let (html, plain) = (w.by_mid(BOB, "h1@b.test").id, w.by_mid(BOB, "p1@b.test").id);
    let reply = compose::reply(&w.at(BOB).db, html, false, &English).unwrap().unwrap();
    let quote = "<blockquote><p>The <b>plan</b> is <a href=\"https://plan.test/\">";
    assert!(reply.html.contains(quote) && reply.html.contains("Ada wrote:"), "{}", reply.html);
    assert!(!reply.html.contains("script") && reply.text.contains("> The plan is"));
    let fwd = compose::forward(w.at(BOB), html, &English).unwrap().unwrap();
    assert!(fwd.html.contains("Forwarded message") && fwd.html.contains("<b>plan</b>"));
    assert_eq!(fwd.subject, "Fwd: plans");
    let reply = compose::reply(&w.at(BOB).db, plain, false, &English).unwrap().unwrap();
    assert!(reply.html.is_empty() && reply.text.ends_with("> plain\n>> old\n> \n"), "{:?}", reply.text);
    assert_eq!(reply.subject, "RE: p");
}

#[test]
fn drafts_keep_everything() {
    let mut w = World::new(&[ALICE, BOB]);
    w.deliver(
        ALICE,
        format!(
            "From: {BOB}\r\nSubject: q\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\nMessage-ID: <q@x.test>\r\n\r\nq?\r\n"
        ),
    );
    w.sync(ALICE);
    let parent = w.by_mid(ALICE, "q@x.test").id;
    let mut d = Draft {
        bcc: vec![Address::new("Cy", CAROL)],
        html: "<p>a</p>".into(),
        attachments: vec![Attachment { filename: "a.bin".into(), mime_type: "x/y".into(), data: vec![0, 1] }],
        in_reply_to: Some(parent),
        importance: -1,
        encryption: SendEncryption::Plaintext,
        request_receipt: true,
        ephemeral_seconds: 60,
        ..draft(BOB, "a", "a")
    };
    let id = w.write(ALICE, |w| compose::save_draft(w, &d));
    d.id = Some(id);
    assert_eq!(compose::load_draft(w.at(ALICE), id).unwrap().unwrap(), d);
    d.text = "b".into();
    d.bcc.clear();
    assert_eq!(w.write(ALICE, |w| compose::save_draft(w, &d)), id);
    assert_eq!(compose::load_draft(w.at(ALICE), id).unwrap().unwrap(), d);
    assert_eq!(w.count(ALICE, Tag::Drafts), 1);
    // Not in the conversation until it is sent.
    assert_eq!(search::thread(&w.at(ALICE).db, parent).unwrap(), [parent]);
    // Sending the draft is sending that message.
    assert_eq!(w.send(ALICE, &d), id);
    assert_eq!(search::thread(&w.at(ALICE).db, parent).unwrap(), [parent, id]);
    assert!(compose::load_draft(w.at(ALICE), id).unwrap().is_none());
    w.write(ALICE, |w| compose::delete_draft(w, id)); // not a draft any more
    assert_eq!(w.count(ALICE, Tag::Sent), 1);
    let sent = w.detail(ALICE, id);
    assert_eq!((sent.in_reply_to.as_str(), &sent.references[..]), ("q@x.test", &["q@x.test".to_owned()][..]));
}

#[test]
fn failed_sending_is_tried_again_then_given_up() {
    let mut w = World::new(&[ALICE]);
    let id = w.send(ALICE, &draft(BOB, "s", "t"));
    for attempt in 1..=10 {
        let due = compose::due(&w.at(ALICE).db).unwrap();
        assert_eq!(due.len(), 1, "{attempt}");
        w.write(ALICE, |w| compose::mark_failed(w, &due[0], "no route"));
        assert!(compose::due(&w.at(ALICE).db).unwrap().is_empty());
        w.at(ALICE).db.execute("UPDATE outbox SET next_attempt=0", []).unwrap();
    }
    assert_eq!(w.detail(ALICE, id).state, MessageState::Failed);
}

#[test]
fn long_reference_chains_keep_the_first_and_the_newest() {
    let mut w = World::new(&[ALICE]);
    let refs: String = (0..40).map(|i| format!(" <r{i}@y.test>\r\n")).collect();
    w.deliver(ALICE, format!("From: {BOB}\r\nMessage-ID: <last@y.test>\r\nReferences:{refs}\r\nx\r\n"));
    w.sync(ALICE);
    let id = w.by_mid(ALICE, "last@y.test").id;
    let reply = compose::reply(&w.at(ALICE).db, id, false, &English).unwrap().unwrap();
    let sent = w.send(ALICE, &reply);
    let refs = w.detail(ALICE, sent).references.clone();
    assert_eq!(refs.len(), 20);
    assert_eq!((refs[0].as_str(), refs[1].as_str(), refs[19].as_str()), ("r0@y.test", "r22@y.test", "last@y.test"));
}

#[test]
fn previews_skip_the_quote_in_any_language() {
    for attribution in [
        "On 6 Oct 2026 at 14:03, Bob wrote:",
        "Am 6. Oktober 2026 um 14:03 schrieb Bob:",
        "2026年10月6日 14:03、Bob さんは書きました:",
        "Bob 于 2026年10月6日 14:03 写道：",
        "ב־6 באוקטובר 2026 בשעה 14:03, Bob כתב:",
    ] {
        let body = format!("Sounds good.\n\n{attribution}\n\n> the plan\n> is set\n");
        assert_eq!(ingest::make_preview(&body), "Sounds good.");
    }
    // A colon that does not introduce a quote is text.
    assert_eq!(ingest::make_preview("Agenda:\n1. keys"), "Agenda: 1. keys");
}

/// JSON-LD beside the text is read, not listed; a .json the sender attaches
/// as a file stays an attachment.
#[test]
fn structured_parts_are_not_attachments() {
    let raw = "Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
        --m\r\nContent-Type: multipart/related; boundary=\"r\"\r\n\r\n\
        --r\r\nContent-Type: text/plain\r\n\r\nYour parcel is on its way.\r\n\
        --r\r\nContent-Type: application/ld+json\r\nContent-Purpose: Machine-readable\r\n\r\n\
        {\"@type\":\"ParcelDelivery\"}\r\n--r--\r\n\
        --m\r\nContent-Type: application/ld+json\r\nContent-Disposition: attachment; filename=\"data.json\"\r\n\r\n\
        {\"a\":1}\r\n--m--\r\n";
    let root = parse(raw.as_bytes());
    let c = ingest::Content::extract(&root);
    assert!(c.text.contains("on its way"));
    assert_eq!(c.structured, b"{\"@type\":\"ParcelDelivery\"}");
    let names: Vec<_> = c.attachments.iter().map(|a| a.filename.as_str()).collect();
    assert_eq!(names, ["data.json"]);
}

/// Only a trusted sender's signed card acts; anyone else's is shown inert.
#[test]
fn structured_cards_act_only_when_signed_and_trusted() {
    let mut w = World::new(&[ALICE, BOB]);
    w.introduce(ALICE, BOB);
    let json = r#"{"@type":"Event","name":"Dinner","startDate":"2026-11-10"}"#;
    w.send(BOB, &Draft { structured: json.into(), ..draft(ALICE, "signed", "x") });
    w.deliver(
        ALICE,
        format!(
            "From: {BOB}\r\nSubject: plain\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nx\r\n--b\r\nContent-Type: application/ld+json\r\n\r\n{json}\r\n--b--\r\n"
        ),
    );
    w.sync_all(&[BOB, ALICE]);
    let mut card = |subject: &str| {
        let id = w.find(ALICE, Tag::Inbox, subject).unwrap();
        let d = w.detail(ALICE, id);
        assert!(!d.structured.is_empty() && d.attachments.is_empty());
        structured::actionable(&w.at(ALICE).db, &d).unwrap()
    };
    assert!(card("signed"));
    assert!(!card("plain"));
    w.write(ALICE, |w| contacts::set_trust(w, BOB, Some(false)));
    let id = w.find(ALICE, Tag::Inbox, "signed").unwrap();
    let d = w.detail(ALICE, id);
    assert!(!structured::actionable(&w.at(ALICE).db, &d).unwrap());
}

#[test]
fn old_mail_is_imported_read_and_archived() {
    let mut w = World::new(&[BOB]);
    let mbox = "From ada@b.test Mon Jan  1 10:00:00 2024\r\nFrom: ada@b.test\r\nSubject: one\r\n\
        Message-ID: <1@b.test>\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\nDisposition-Notification-To: ada@b.test\r\n\
        \r\nfirst\r\nFrom here on\r\n\r\n>From the top\r\n>>From below\r\n\r\n\
        From bob Tue Jan  2 10:00:00 2024\r\nFrom: bob@x.test\r\nTo: ada@b.test\r\nSubject: two\r\n\
        Message-ID: <2@b.test>\r\n\r\nsecond\r\n\r\nFrom x\r\nnot mail\r\n";
    let r = import::file(w.at(BOB), mbox.as_bytes()).unwrap();
    assert_eq!(r, import::Imported { added: 2, duplicates: 0, skipped: 1 });
    let one = w.by_mid(BOB, "1@b.test");
    assert_eq!(one.body_text, "first\nFrom here on\n\nFrom the top\n>From below\n");
    assert!(!one.unread && one.archived && one.held_at.is_none() && one.receipt_to.is_empty());
    assert_eq!(one.date, 1_704_103_200_000);
    assert_eq!((w.count(BOB, Tag::Inbox), w.count(BOB, Tag::Sent), w.count(BOB, Tag::Archive)), (0, 1, 1));
    // It makes nobody known.
    assert!(!w.trusts(BOB, "ada@b.test"));
    // A second time adds nothing, and one .eml is one message.
    let r = import::file(w.at(BOB), mbox.as_bytes()).unwrap();
    assert_eq!((r.added, r.duplicates), (0, 2));
    let eml = "From: ada@b.test\nSubject: three\n\nx\n\nFrom y\nz\n";
    assert_eq!(import::file(w.at(BOB), eml.as_bytes()).unwrap().added, 1);
    let id = w.find(BOB, Tag::Archive, "three").unwrap();
    assert!(w.detail(BOB, id).body_text.contains("From y"));
    assert_eq!(import::file(w.at(BOB), &b""[..]).unwrap(), import::Imported::default());
}

#[test]
fn file_names_are_safe() {
    let name = |s: &str| export::safe_file_name(s, "message", "eml");
    assert_eq!(name("Re: a/b\\c?\u{7}"), "Re a b c.eml");
    assert_eq!(name("..\\..\\etc/passwd"), "etc passwd.eml");
    assert_eq!(name("  ... "), "message.eml");
    assert_eq!(name("con"), "_con.eml");
    assert_eq!(name("COM1.txt"), "_COM1.txt.eml");
    assert_eq!(name("Company"), "Company.eml");
}
