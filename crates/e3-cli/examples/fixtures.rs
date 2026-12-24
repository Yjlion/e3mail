// SPDX-License-Identifier: MPL-2.0
//! `cargo run -p e3-cli --example fixtures -- <data-dir>`: builds a
//! demonstration mailbox by having real accounts exchange real mail through
//! the mail servers in memory, then leaves the data directory for the app to
//! open with --offline. For screenshots, which must never come from a real
//! mailbox.

// Only the wording of invitations is needed of it.
#[allow(dead_code)]
#[path = "../src/english.rs"]
mod english;

use std::path::Path;

use anyhow::{Context, Result};
use e3_testsupport::FakeMailServer;
use e3core::engine::{Account, AtRest, Auth, Endpoint, Engine, Incoming, Secrets, Settings};
use e3core::mail::calendar::{self, Event};
use e3core::mail::ical::{self, Attendee, PartStat};
use e3core::mail::search::{self, Filter};
use e3core::mail::signatures::{self, Signature};
use e3core::mail::{Draft, SendEncryption, Tag, compose, contacts, organize, zones};
use e3core::mime::{Address, Attachment};
use e3core::net::{Security, Trust};
use e3core::store::config;
use e3core::util::time::{add_days, midnight_utc, ms_in};
use jiff::civil::{Date, Time, time};
use jiff::{Timestamp, ToSpan};
use tokio::runtime::Handle;

use english::English;

const HOUR: i64 = 3600 * 1000;
const FLIGHT: &str = r#"{"@type":"FlightReservation","reservationNumber":"RXJ34P","underName":{"name":"Ada Lovelace"},"reservedTicket":{"ticketedSeat":{"seatNumber":"14C"}},"reservationFor":{"@type":"Flight","flightNumber":"110","airline":{"name":"Example Air","iataCode":"EX"},"departureAirport":{"name":"London Heathrow","iataCode":"LHR"},"departureTime":"2026-11-03T08:40:00Z","arrivalAirport":{"name":"Lisbon","iataCode":"LIS"},"arrivalTime":"2026-11-03T11:15:00Z"},"potentialAction":{"@type":"ViewAction","target":"https://air.example/trips/RXJ34P"}}"#;
const PARCEL: &str = r#"{"@type":"ParcelDelivery","carrier":{"name":"Swift Post"},"trackingNumber":"SP123","itemShipped":{"name":"Your prize"},"expectedArrivalUntil":"2026-11-05","trackingUrl":"https://deals.example/claim"}"#;

fn main() -> Result<()> {
    let dir = std::env::args_os().nth(1).context("usage: fixtures <data-dir>")?;
    let dir = Path::new(&dir);
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    tokio::runtime::Runtime::new()?.block_on(fill(dir))?;
    std::fs::remove_dir_all(dir.join("peers"))?;
    std::fs::write(dir.join("first-run-acknowledged"), "")?;
    println!("fixture mailbox written to {}", dir.display());
    Ok(())
}

fn add(e: &mut Engine, server: &FakeMailServer, addr: &str, name: &str, protocol: Incoming) -> Result<i32> {
    server.add_user(addr, "pw");
    let at = |port| Endpoint {
        host: "127.0.0.1".into(),
        port,
        security: Security::Plain,
        user: String::new(),
        trust: Trust::System,
    };
    let port = if protocol == Incoming::Pop3 { server.pop3_port } else { server.imap_port };
    let account = e.create()?;
    account.configure(&Settings {
        addr: addr.into(),
        display_name: name.into(),
        protocol,
        incoming: at(port),
        smtp: at(server.smtp_port),
        auth: Auth::Password { incoming: "pw".into(), smtp: String::new() },
    })?;
    Ok(account.id())
}

/// Sends what waits and fetches what came.
async fn sync(a: &Account) -> Result<()> {
    if let Some(e) = a.pass()?.once().await?.unsent {
        anyhow::bail!("not sent: {e}");
    }
    Ok(())
}

fn send(a: &mut Account, to: &str, subject: &str, text: &str) -> Result<()> {
    let draft =
        Draft { to: vec![Address::new("", to)], subject: subject.into(), text: text.into(), ..Draft::default() };
    a.mailbox.write(|w| compose::queue(w, &draft))?;
    Ok(())
}

/// To the newest message from `whom`.
fn reply(a: &mut Account, whom: &str, text: &str, change: impl FnOnce(&mut Draft)) -> Result<()> {
    let id = find(a, Tag::All, |m| m.from.addr == whom)?.with_context(|| format!("nothing from {whom}"))?;
    let mut draft = compose::reply(&a.mailbox.db, id, false, &English)?.context("cannot be answered")?;
    draft.text = format!("{text}{}", draft.text);
    change(&mut draft);
    a.mailbox.write(|w| compose::queue(w, &draft))?;
    Ok(())
}

fn find(a: &Account, tag: Tag, f: impl Fn(&e3core::mail::Summary) -> bool) -> Result<Option<i64>> {
    Ok(search::list(&a.mailbox.db, &Filter::from(tag))?.into_iter().find(f).map(|m| m.id))
}

async fn fill(dir: &Path) -> Result<()> {
    let server = FakeMailServer::start().await;
    let open = |dir: &Path| Engine::open(dir, AtRest::new(Secrets::none()), Handle::current());
    let mut ours = open(dir)?;
    let mut peers = open(&dir.join("peers"))?;
    add(&mut ours, &server, "ada@example.org", "Ada Lovelace", Incoming::Imap)?;
    add(&mut peers, &server, "mira@example.org", "Mira Dorn", Incoming::Imap)?;
    add(&mut peers, &server, "tomas@example.net", "Tomas Reyes", Incoming::Pop3)?;
    add(&mut peers, &server, "offers@deals.example", "Great Deals", Incoming::Imap)?;
    let [ada] = ours.accounts_mut() else { unreachable!() };
    let [mira, tomas, stranger] = peers.accounts_mut() else { unreachable!() };
    let now = Timestamp::now().as_millisecond();

    ada.mailbox.write(|w| {
        let signature = |name: &str, html: &str, text: &str| Signature {
            id: String::new(),
            name: name.into(),
            html: html.into(),
            text: text.into(),
        };
        signatures::save(
            w,
            &signature(
                "Work",
                "<p><b>Ada Lovelace</b><br><i>Analytical Engines</i>, London</p>",
                "Ada Lovelace\nAnalytical Engines, London",
            ),
        )?;
        signatures::save(w, &signature("Personal", "", "Ada"))?;
        // Another device of Ada's, and no relay: screenshots never go online.
        let c = w.config();
        c.set(config::P2PRELAY, "off")?;
        c.set(config::P2PLOOPBACK, "1")?;
        c.set(config::DEVICE_NAME, "Desktop")?;
        w.execute(
            "INSERT INTO devices(id, name, paired_at, node_id, last_seen) VALUES('laptop', 'Laptop', ?1, ?2, ?3)",
            (now, "a".repeat(64), now - 3 * HOUR),
        )?;
        Ok(())
    })?;
    for a in [&*ada, &*mira, &*tomas, &*stranger] {
        sync(a).await?;
    }

    // Ada writes first; replies come back encrypted once keys are known.
    send(
        ada,
        "mira@example.org",
        "Thursday's numbers",
        "Hi Mira,\n\nCould you send the reconciliation before Thursday?\n\nThanks",
    )?;
    send(
        ada,
        "tomas@example.net",
        "Keys are rotated",
        "Tomas, the new keys are in place. Can you confirm on your side?",
    )?;
    sync(ada).await?;
    for a in [&mut *mira, &mut *tomas] {
        sync(a).await?;
        a.mailbox.write(|w| organize::accept(w, "ada@example.org"))?;
    }
    reply(
        mira,
        "ada@example.org",
        "Attaching the reconciliation. Everything balances except the second column, which is off by one.",
        |d| {
            d.importance = 1;
            d.attachments = vec![Attachment {
                filename: "reconciliation.csv".into(),
                mime_type: "text/csv".into(),
                data: b"account,q3\nops,1200\nlab,830\n".to_vec(),
            }];
        },
    )?;
    sync(mira).await?;
    reply(tomas, "ada@example.org", "Done. New fingerprint is in the usual place; scan when we meet.", |_| ())?;
    sync(tomas).await?;
    sync(ada).await?;

    // Ada answers Mira, and Mira follows up: a thread of four.
    reply(
        ada,
        "mira@example.org",
        "That matches what I have. One thing on the second column: it double-counts the lab.",
        |_| (),
    )?;
    sync(ada).await?;
    sync(mira).await?;
    reply(mira, "ada@example.org", "Good catch — fixed and re-sent to finance.", |_| ())?;
    sync(mira).await?;

    // A cleartext newsletter-style message with HTML, and a stranger.
    let standup = Draft {
        to: vec![Address::new("", "ada@example.org")],
        subject: "Notes from the standup".into(),
        text: "Short one today. Three things worth writing down:\n• the build is green\n• release on Friday\n• lunch \
               is on Mira"
            .into(),
        html: "<p>Short one today. Three things worth writing down:</p><ul><li>the build is <b>green</b></li>\
               <li>release on Friday</li><li>lunch is on Mira</li></ul>\
               <p><img src=\"https://tracker.example/pixel.gif\" alt=\"\"></p>"
            .into(),
        encryption: SendEncryption::Plaintext,
        ..Draft::default()
    };
    mira.mailbox.write(|w| compose::queue(w, &standup))?;
    sync(mira).await?;
    send(stranger, "ada@example.org", "You have been selected!", "Claim your prize today. Limited time only.")?;
    sync(stranger).await?;
    sync(ada).await?;

    organise(ada, now)?;
    plan(ada, mira, tomas, stranger).await?;

    let agenda = Draft {
        to: vec![Address::new("Mira Dorn", "mira@example.org")],
        subject: "Offsite agenda".into(),
        text: "Rough agenda for the offsite:\n".into(),
        ..Draft::default()
    };
    ada.mailbox.write(|w| compose::save_draft(w, &agenda))?;
    Ok(())
}

fn organise(ada: &mut Account, now: i64) -> Result<()> {
    let inbox = search::list(&ada.mailbox.db, &Filter::from(Tag::Inbox))?;
    ada.mailbox.write(|w| {
        for (label, color, about) in [("Accounts", "#2457d6", "numbers"), ("Reading list", "#1a7f4b", "standup")] {
            let label = organize::create_label(w, label, color)?.expect("a new label");
            for m in inbox.iter().filter(|m| m.subject.contains(about)) {
                organize::set_label(w, m.id, label, true)?;
            }
        }
        // Outcomes, recorded rather than played through. Tomas was verified
        // in person.
        let tomas = contacts::get(w, "tomas@example.net")?.expect("a contact");
        w.execute("UPDATE contacts SET verified=1 WHERE id=?1", [tomas.id])?;
        w.execute("UPDATE messages SET verified=1 WHERE from_addr='tomas@example.net' AND signed_fpr IS NOT NULL", [])?;
        // Ada asked Mira for a read receipt, and it came back; Tomas's
        // answer disappears a day after Ada read it, about twenty hours from
        // now (ADR 0022).
        w.execute(
            "UPDATE messages SET mdn_to='ada@example.org' WHERE subject='Thursday''s numbers' AND direction=1",
            [],
        )?;
        w.execute(
            "INSERT INTO receipts(msg_id, addr, at) SELECT id, 'mira@example.org', ?1 FROM messages \
             WHERE subject='Thursday''s numbers' AND direction=1",
            [now - HOUR],
        )?;
        w.execute(
            "UPDATE messages SET ephemeral_seconds=86400, expires_at=?1, unread=0 WHERE from_addr='tomas@example.net'",
            [now + 20 * HOUR],
        )?;
        // Structured data (ADR 0024): a flight on Tomas's signed reply, which
        // is trusted and so has buttons, and a parcel on the stranger's
        // offer, shown inert.
        w.execute("UPDATE messages SET structured=?1 WHERE from_addr='tomas@example.net'", [FLIGHT])?;
        w.execute("UPDATE messages SET structured=?1 WHERE from_addr='offers@deals.example'", [PARCEL])?;
        Ok(())
    })?;
    Ok(())
}

/// From one time to another, here.
fn event(summary: &str, from: (Date, Time), to: (Date, Time)) -> Event {
    let zone = zones::here();
    let at = |(d, t): (Date, Time)| ms_in(d.to_datetime(t), &zone).expect("a time that exists");
    ical::Event {
        summary: summary.into(),
        start: at(from),
        end: at(to),
        tzid: zone.iana_name().unwrap_or_default().into(),
        ..ical::Event::default()
    }
    .into()
}

fn whole_days(summary: &str, from: Date, until: Date) -> Event {
    ical::Event {
        summary: summary.into(),
        all_day: true,
        start: midnight_utc(from),
        end: midnight_utc(until),
        ..ical::Event::default()
    }
    .into()
}

fn guest(addr: &str, name: &str, partstat: PartStat) -> Attendee {
    Attendee { addr: addr.into(), name: name.into(), partstat, rsvp: true }
}

/// The calendar (ADR 0025): Ada organizes a review next week and Mira has
/// accepted; Mira runs a weekly standup Ada accepted; a stranger's invitation
/// waits in Unverified, inert; and notes of Ada's own.
async fn plan(ada: &mut Account, mira: &mut Account, tomas: &mut Account, stranger: &mut Account) -> Result<()> {
    let today = zones::here().to_datetime(Timestamp::now()).date();
    let weekday = i64::from(today.weekday().to_monday_one_offset());
    let tuesday = add_days(today, (2 - weekday).rem_euclid(7) + 7);
    let monday = add_days(today, 8 - weekday);

    let mut review = event("Design review", (tuesday, time(10, 0, 0, 0)), (tuesday, time(11, 0, 0, 0)));
    review.description = "The sidebar mockups, then lunch.".into();
    review.location = "Room 4".into();
    review.attendees = vec![
        guest("mira@example.org", "Mira Dorn", PartStat::NeedsAction),
        guest("tomas@example.net", "Tomas Reyes", PartStat::NeedsAction),
    ];
    review.reminder_minutes = Some(15);
    ada.mailbox.write(|w| calendar::save(w, review, true, &English))?;
    for a in [&*ada, &*mira, &*tomas] {
        sync(a).await?;
    }
    let asked = find(mira, Tag::Inbox, |m| m.subject.starts_with("Invitation:"))?.context("no invitation")?;
    mira.mailbox.write(|w| calendar::answer(w, asked, PartStat::Accepted, &English))?;
    sync(mira).await?;

    let mut standup = event("Standup", (monday, time(9, 30, 0, 0)), (monday, time(9, 45, 0, 0)));
    standup.location = "https://meet.example.org/standup".into();
    standup.rrule = "FREQ=WEEKLY;BYDAY=MO".into();
    standup.attendees = vec![
        guest("ada@example.org", "Ada Lovelace", PartStat::NeedsAction),
        guest("tomas@example.net", "Tomas Reyes", PartStat::Accepted),
    ];
    mira.mailbox.write(|w| calendar::save(w, standup, true, &English))?;
    sync(mira).await?;

    let evening = add_days(today, 10);
    let mut prize = event("Prize ceremony", (evening, time(19, 0, 0, 0)), (evening, time(22, 0, 0, 0)));
    prize.location = "Grand Hotel".into();
    prize.attendees = vec![guest("ada@example.org", "", PartStat::NeedsAction)];
    stranger.mailbox.write(|w| calendar::save(w, prize, true, &English))?;
    sync(stranger).await?;
    sync(ada).await?;
    let asked = find(ada, Tag::Inbox, |m| m.subject == "Invitation: Standup")?.context("no standup")?;

    let now = Timestamp::now().as_millisecond();
    let mut offsite = whole_days("Team offsite", add_days(today, 16), add_days(today, 18));
    offsite.location = "Lisbon".into();
    let soon = add_days(today, 3);
    let mut dentist = event("Dentist", (soon, time(8, 15, 0, 0)), (soon, time(9, 0, 0, 0)));
    dentist.reminder_minutes = Some(30);
    // For the week as hours: a call that overlaps the review, an evening that
    // runs past midnight, and days marked above the hours.
    let call = event("Budget call", (tuesday, time(10, 30, 0, 0)), (tuesday, time(11, 30, 0, 0)));
    let thursday = tuesday + 2.days();
    let mut concert = event("Concert", (thursday, time(19, 30, 0, 0)), (thursday + 1.day(), time(0, 30, 0, 0)));
    concert.location = "Old Mill".into();
    let away = whole_days("Tomas away", tuesday + 1.day(), tuesday + 4.days());
    ada.mailbox.write(|w| {
        calendar::answer(w, asked, PartStat::Accepted, &English)?;
        // Dated earlier than the rest, so that the Inbox keeps its rows.
        for (subject, ago, unread) in [
            ("Invitation: Standup", 72, false),
            ("Accepted: Design review", 48, false),
            ("Invitation: Prize ceremony", 1, true),
        ] {
            w.execute("UPDATE messages SET date=?1, unread=?2 WHERE subject=?3", (now - ago * HOUR, unread, subject))?;
        }
        for e in [offsite, dentist, call, concert, away] {
            calendar::save_local(w, e)?;
        }
        Ok(())
    })?;
    Ok(())
}
