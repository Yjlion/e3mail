// SPDX-License-Identifier: MPL-2.0
//! The calendar (ADR 0025): events that live on the person's devices and
//! nowhere else, arranged by mail. What the person does (creating, editing,
//! answering, taking an event out) is recorded as ops; what arriving mail
//! does to an event the person already has (an organizer's update or
//! cancellation, an attendee's answer) is worked out on every device from the
//! message itself, which every device fetches.

use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};

use rusqlite::{Connection, OptionalExtension, Row, named_params};
use serde_json::{Value, json};

use super::ical::{self, Attendee, Document, Method, PartStat, Status};
use super::mailbox::{Error, Query, Result, Write, non_empty};
use super::{Detail, Direction, Draft, Invite, InviteText, SendEncryption, Words, compose, contacts, policy, search};
use crate::mime::Address;
use crate::mime::headers::normalize_addr;
use crate::mime::html::escape_html;
use crate::payload;
use crate::store::oplog::{Payload, kind};
use crate::store::{Config, config};
use crate::util::now_ms;
use crate::util::text::{one_line, paragraphs};
use crate::util::time::{DAY_MS, civil_utc, date_utc, midnight_utc};

const MINUTE_MS: i64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Event {
    pub ical: ical::Event,
    pub id: i64,
    /// Message-ID of the invitation it came from, or empty.
    pub source_mid: String,
    pub updated_at: i64,
    /// Attendee to the time of the newest answer seen.
    pub replied: BTreeMap<String, i64>,
}

impl From<ical::Event> for Event {
    fn from(ical: ical::Event) -> Self {
        Self { ical, ..Default::default() }
    }
}

impl Deref for Event {
    type Target = ical::Event;
    fn deref(&self) -> &ical::Event {
        &self.ical
    }
}

impl DerefMut for Event {
    fn deref_mut(&mut self) -> &mut ical::Event {
        &mut self.ical
    }
}

impl Event {
    fn organizer_addr(&self) -> &str {
        self.organizer.as_ref().map_or("", |o| &o.addr)
    }
}

/// One instance of an event, with its own times when it recurs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub event: Event,
    pub start: i64,
    pub end: i64,
}

/// Why an invitation cannot be acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not one that can be answered: held, not from its organizer, not from
    /// someone trusted, or no invitation at all.
    NotAnswerable,
    NotAddable,
    /// A newer version is in the calendar.
    Outdated,
}

const SELECT: &str = "SELECT id, uid, summary, description, location, url, start_ms, end_ms, all_day, tzid, rrule,
    exdates, organizer, organizer_name, sequence, status, reminder_min, coalesce(source_mid, ''), stamp_ms, updated_ms
    FROM events ";

fn me(conn: &Connection) -> Result<String> {
    Ok(normalize_addr(&Config::new(conn).get(config::ADDR)?))
}

/// Our name, or our address without one.
fn my_name(conn: &Connection) -> Result<String> {
    let name = Config::new(conn).get(config::DISPLAY_NAME)?;
    Ok(if name.trim().is_empty() { me(conn)? } else { name.trim().to_owned() })
}

fn from_row(r: &Row<'_>) -> rusqlite::Result<Event> {
    let organizer = Attendee { addr: r.get(12)?, name: r.get(13)?, ..Default::default() };
    Ok(Event {
        id: r.get(0)?,
        source_mid: r.get(17)?,
        updated_at: r.get(19)?,
        replied: BTreeMap::new(),
        ical: ical::Event {
            uid: r.get(1)?,
            summary: r.get(2)?,
            description: r.get(3)?,
            location: r.get(4)?,
            url: r.get(5)?,
            start: r.get(6)?,
            end: r.get(7)?,
            all_day: r.get(8)?,
            tzid: r.get(9)?,
            rrule: r.get(10)?,
            exdates: serde_json::from_str(&r.get::<_, String>(11)?).unwrap_or_default(),
            organizer: Some(organizer).filter(|o| !o.addr.is_empty()),
            attendees: Vec::new(),
            sequence: r.get(14)?,
            status: Status::from_repr(r.get(15)?).unwrap_or_default(),
            reminder_minutes: r.get(16)?,
            stamp: Some(r.get(18)?),
            recurrence_id: None,
        },
    })
}

fn read_attendees(conn: &Connection, e: &mut Event) -> Result<()> {
    let mut st = conn.prepare_cached(
        "SELECT addr, name, partstat, replied_ms FROM event_attendees WHERE event_id=?1 ORDER BY rowid",
    )?;
    let mut rows = st.query([e.id])?;
    while let Some(r) = rows.next()? {
        let partstat = PartStat::from_repr(r.get(2)?).unwrap_or_default();
        let a = Attendee { addr: r.get(0)?, name: r.get(1)?, partstat, rsvp: true };
        if let Some(at) = r.get(3)? {
            e.replied.insert(a.addr.clone(), at);
        }
        e.attendees.push(a);
    }
    Ok(())
}

pub fn get(conn: &Connection, uid: &str) -> Result<Option<Event>> {
    let sql = format!("{SELECT} WHERE uid=?1");
    let mut e = conn.prepare_cached(&sql)?.query_row([uid], from_row).optional()?;
    if let Some(e) = &mut e {
        read_attendees(conn, e)?;
    }
    Ok(e)
}

/// Instances overlapping [from, to), in time order. Cancelled events and
/// invitations we declined are left out.
pub fn list(conn: &Connection, from: i64, to: i64) -> Result<Vec<Occurrence>> {
    let me = me(conn)?;
    let sql = format!("{SELECT} WHERE start_ms < ?1 AND status <> 2 AND (rrule <> '' OR end_ms >= ?2)");
    let events: Vec<Event> = conn.prepare_cached(&sql)?.query_map([to, from], from_row)?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for mut e in events {
        read_attendees(conn, &mut e)?;
        if status_of(&e, &me) == Some(PartStat::Declined) {
            continue;
        }
        let length = e.end - e.start;
        for start in ical::occurrences(&e, from, to, ical::MAX_OCCURRENCES) {
            out.push(Occurrence { event: e.clone(), start, end: start + length });
        }
    }
    out.sort_by_key(|o| o.start);
    Ok(out)
}

/// `me`'s standing in an event someone else organizes.
fn status_of(e: &Event, me: &str) -> Option<PartStat> {
    let mine = e.attendees.iter().find(|a| a.addr == me)?;
    (e.organizer_addr() != me).then_some(mine.partstat)
}

/// Our own standing in an event someone else organizes, if we are asked.
pub fn our_status(conn: &Connection, e: &Event) -> Result<Option<PartStat>> {
    Ok(status_of(e, &me(conn)?))
}

pub fn organized_by_us(conn: &Connection, e: &Event) -> Result<bool> {
    Ok(e.organizer.is_some() && e.organizer_addr() == me(conn)?)
}

/// The event as an .ics file.
pub fn export_ics(conn: &Connection, uid: &str) -> Result<Option<String>> {
    let event = get(conn, uid)?;
    Ok(event.map(|e| ical::write(&Document { method: Some(Method::Publish), events: vec![e.ical] })))
}

/// What a person or another device hands over, within the limits.
fn cleaned(mut e: Event) -> Event {
    let short = |s: &mut String| *s = one_line(s, ical::MAX_SHORT);
    let v = &mut e.ical;
    for s in [&mut v.uid, &mut v.summary, &mut v.location, &mut v.url, &mut v.tzid, &mut v.rrule] {
        short(s);
    }
    v.description = paragraphs(&v.description, ical::MAX_TEXT);
    let url = v.url.to_ascii_lowercase();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        v.url.clear();
    }
    if v.all_day {
        v.start = midnight_utc(date_utc(v.start));
        v.end = midnight_utc(date_utc(v.end)).max(v.start + DAY_MS);
    }
    v.end = v.end.max(v.start);
    for a in v.organizer.iter_mut().chain(&mut v.attendees) {
        a.addr = normalize_addr(&a.addr);
        short(&mut a.name);
    }
    v.organizer.take_if(|o| !o.addr.contains('@'));
    let mut seen = std::collections::HashSet::new();
    v.attendees.retain(|a| a.addr.contains('@') && seen.insert(a.addr.clone()));
    v.attendees.truncate(ical::MAX_ATTENDEES);
    v.exdates.truncate(ical::MAX_EXDATES);
    v.reminder_minutes.take_if(|m| *m < 0);
    e
}

/// Without an op: shared by the person's own changes, ops from other
/// devices, and what arriving mail does.
fn write(w: &Write<'_>, e: &Event) -> Result<()> {
    let now = now_ms();
    let organizer = e.organizer.clone().unwrap_or_default();
    let id: i64 = w
        .prepare_cached(
            "INSERT INTO events(uid, summary, description, location, url, start_ms, end_ms, all_day, tzid, rrule,
             exdates, organizer, organizer_name, sequence, status, reminder_min, source_mid, stamp_ms, updated_ms)
             VALUES(:uid, :summary, :description, :location, :url, :start, :end, :all_day, :tzid, :rrule, :exdates,
             :organizer, :organizer_name, :sequence, :status, :reminder, :source, :stamp, :now)
             ON CONFLICT(uid) DO UPDATE SET summary=excluded.summary, description=excluded.description,
             location=excluded.location, url=excluded.url, start_ms=excluded.start_ms, end_ms=excluded.end_ms,
             all_day=excluded.all_day, tzid=excluded.tzid, rrule=excluded.rrule, exdates=excluded.exdates,
             organizer=excluded.organizer, organizer_name=excluded.organizer_name, sequence=excluded.sequence,
             status=excluded.status, reminder_min=excluded.reminder_min,
             source_mid=coalesce(excluded.source_mid, source_mid), stamp_ms=excluded.stamp_ms,
             updated_ms=excluded.updated_ms RETURNING id",
        )?
        .query_row(
            named_params! {
                ":uid": e.uid,
                ":summary": e.summary,
                ":description": e.description,
                ":location": e.location,
                ":url": e.url,
                ":start": e.start,
                ":end": e.end,
                ":all_day": e.all_day,
                ":tzid": e.tzid,
                ":rrule": e.rrule,
                ":exdates": json!(e.exdates).to_string(),
                ":organizer": organizer.addr,
                ":organizer_name": organizer.name,
                ":sequence": e.sequence,
                ":status": e.status as i64,
                ":reminder": e.reminder_minutes,
                ":source": non_empty(&e.source_mid),
                ":stamp": e.stamp.unwrap_or(now),
                ":now": now,
            },
            |r| r.get(0),
        )?;
    w.run("DELETE FROM event_attendees WHERE event_id=?1", [id])?;
    for a in &e.attendees {
        w.run(
            "INSERT INTO event_attendees(event_id, addr, name, partstat, replied_ms) VALUES(?1, ?2, ?3, ?4, ?5)",
            (id, &a.addr, &a.name, a.partstat as i64, e.replied.get(&a.addr)),
        )?;
    }
    Ok(())
}

// --- The person's own changes ---

fn new_uid(conn: &Connection) -> Result<String> {
    let me = me(conn)?;
    Ok(format!("{}@{}", uuid::Uuid::new_v4(), me.split_once('@').map_or("e3mail.invalid", |(_, d)| d)))
}

/// Creates or updates by uid (a new one when empty), and returns the uid.
/// Mails nobody.
pub fn save_local(w: &Write<'_>, e: Event) -> Result<String> {
    let mut e = cleaned(e);
    if e.uid.is_empty() {
        e.uid = new_uid(w)?;
    }
    e.stamp = e.stamp.or_else(|| Some(now_ms()));
    write(w, &e)?;
    w.record(kind::CALENDAR_EVENT, &payload(&e))?;
    Ok(e.ical.uid)
}

/// Out of this calendar. Mails nobody.
pub fn remove_local(w: &Write<'_>, uid: &str) -> Result<()> {
    apply_remove(w, uid)?;
    w.record(kind::CALENDAR_REMOVE, &payload! {"uid": uid})
}

/// Takes in an event that is nobody's invitation, such as a booking
/// (ADR 0024 amendment), as a note of our own.
pub fn add(w: &Write<'_>, e: ical::Event, source_mid: &str) -> Result<String> {
    let e = ical::Event { attendees: Vec::new(), organizer: None, sequence: 0, status: Status::Confirmed, ..e };
    let mut e = Event { source_mid: source_mid.to_owned(), ..e.into() };
    default_reminder(w, &mut e)?;
    save_local(w, e)
}

fn default_reminder(conn: &Connection, e: &mut Event) -> Result<()> {
    if e.reminder_minutes.is_none() {
        let minutes = Config::new(conn).get_int(config::CALENDAR_REMINDER)?;
        e.reminder_minutes = Some(minutes).filter(|m| *m >= 0);
    }
    Ok(())
}

// --- Ops from other devices ---

fn payload(e: &Event) -> Payload {
    let attendees: Vec<Value> = e
        .attendees
        .iter()
        .map(|a| {
            let replied = e.replied.get(&a.addr);
            json!({"addr": a.addr, "name": a.name, "partstat": a.partstat as i64, "replied": replied})
        })
        .collect();
    let organizer = e.organizer.clone().unwrap_or_default();
    payload! {
        "uid": e.uid, "summary": e.summary, "description": e.description, "location": e.location, "url": e.url,
        "start": e.start, "end": e.end, "allDay": e.all_day, "tzid": e.tzid, "rrule": e.rrule, "exdates": e.exdates,
        "organizer": organizer.addr, "organizerName": organizer.name, "sequence": e.sequence,
        "status": e.status as i64, "sourceMid": e.source_mid, "stamp": e.stamp, "attendees": attendees,
        "reminder": e.reminder_minutes,
    }
}

fn from_payload(p: &Payload) -> Option<Event> {
    let field = |k: &str| p.get(k).unwrap_or(&Value::Null);
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let mut e = Event { source_mid: text(field("sourceMid")), ..Default::default() };
    e.ical = ical::Event {
        uid: text(field("uid")),
        summary: text(field("summary")),
        description: text(field("description")),
        location: text(field("location")),
        url: text(field("url")),
        start: field("start").as_i64()?,
        end: field("end").as_i64()?,
        all_day: field("allDay").as_bool().unwrap_or(false),
        tzid: text(field("tzid")),
        rrule: text(field("rrule")),
        exdates: field("exdates").as_array().into_iter().flatten().filter_map(Value::as_i64).collect(),
        organizer: Some(Attendee {
            addr: text(field("organizer")),
            name: text(field("organizerName")),
            ..Default::default()
        }),
        attendees: Vec::new(),
        sequence: field("sequence").as_i64().unwrap_or(0),
        status: field("status").as_i64().and_then(Status::from_repr).unwrap_or_default(),
        reminder_minutes: field("reminder").as_i64(),
        stamp: field("stamp").as_i64(),
        recurrence_id: None,
    };
    for a in field("attendees").as_array().into_iter().flatten() {
        let addr = normalize_addr(a["addr"].as_str().unwrap_or_default());
        if let Some(at) = a["replied"].as_i64() {
            e.replied.insert(addr.clone(), at);
        }
        let partstat = a["partstat"].as_i64().and_then(PartStat::from_repr).unwrap_or_default();
        e.attendees.push(Attendee { addr, name: text(&a["name"]), partstat, rsvp: true });
    }
    Some(cleaned(e)).filter(|e| !e.uid.is_empty())
}

/// Returns whether it was taken: a newer version may have come by mail.
pub fn apply_event(w: &Write<'_>, p: &Payload) -> Result<bool> {
    let Some(mut new) = from_payload(p) else { return Ok(false) };
    if let Some(have) = get(w, &new.uid)? {
        if new.sequence < have.sequence {
            return Ok(false);
        }
        // Each attendee's answer is whichever side heard the newer one.
        keep_answers(&mut new, &have, |theirs, ours| theirs < Some(ours));
    }
    write(w, &new)?;
    take_answers(w, &new.uid)?;
    Ok(true)
}

pub fn apply_remove(w: &Write<'_>, uid: &str) -> Result<()> {
    w.run("DELETE FROM events WHERE uid=?1", [uid])?;
    Ok(())
}

/// Carries the answers `have` heard over to `e`, where `keep` says so of the
/// times both heard them.
fn keep_answers(e: &mut Event, have: &Event, keep: impl Fn(Option<i64>, i64) -> bool) {
    let Event { ical, replied, .. } = e;
    for a in &mut ical.attendees {
        let known = have.attendees.iter().find(|h| h.addr == a.addr);
        if let (Some(known), Some(&at)) = (known, have.replied.get(&a.addr))
            && keep(replied.get(&a.addr).copied(), at)
        {
            a.partstat = known.partstat;
            replied.insert(a.addr.clone(), at);
        }
    }
}

// --- What arriving mail does ---

/// Takes the answers from every reply stored for an event we organize.
fn take_answers(w: &Write<'_>, uid: &str) -> Result<()> {
    let Some(mut e) = get(w, uid)? else { return Ok(()) };
    if !organized_by_us(w, &e)? {
        return Ok(());
    }
    let replies: Vec<(String, String)> = w
        .prepare_cached(
            "SELECT calendar, from_addr FROM messages WHERE cal_uid=?1 AND cal_method='REPLY' AND direction=0
             AND hidden=0 ORDER BY date, id",
        )?
        .query_map([uid], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let before = e.clone();
    for (calendar, from) in replies {
        let from = normalize_addr(&from);
        let Some(doc) = ical::parse(calendar.as_bytes(), Method::Reply.name()) else { continue };
        for r in doc.events.iter().filter(|r| r.uid == uid) {
            let Event { ical, replied, .. } = &mut e;
            // Only the sender's own answer counts.
            let answer = r.attendees.iter().find(|a| a.addr == from);
            let mine = ical.attendees.iter_mut().find(|a| a.addr == from);
            let (Some(answer), Some(mine)) = (answer, mine) else { continue };
            // DTSTAMP has whole seconds: of two answers stamped alike, the
            // later message wins.
            let at = r.stamp.unwrap_or(0);
            if replied.get(&from).is_none_or(|have| *have <= at) {
                mine.partstat = answer.partstat;
                replied.insert(from.clone(), at);
            }
        }
    }
    if e != before {
        write(w, &e)?;
    }
    Ok(())
}

/// What a message that has just come in means for events we have.
pub(super) fn receive(w: &Write<'_>, doc: &Document, from: &str, date: i64) -> Result<()> {
    let from = normalize_addr(from);
    for new in doc.events.iter().filter(|e| e.recurrence_id.is_none()) {
        // Nothing enters the calendar on arrival (ADR 0025).
        let Some(have) = get(w, &new.uid)? else { continue };
        let cancel = match doc.method {
            Some(Method::Reply) => {
                take_answers(w, &new.uid)?;
                continue;
            }
            Some(Method::Request) => false,
            Some(Method::Cancel) => true,
            _ => continue,
        };
        // Only the organizer the person took the event from, writing as
        // themselves, may change or cancel it; and never with older news.
        let organizer = new.organizer.as_ref().map_or("", |o| &o.addr);
        if have.organizer_addr() != from || organizer != from || new.sequence < have.sequence {
            continue;
        }
        if !contacts::is_trusted(w, &from)? {
            continue;
        }
        let mut e = have.clone();
        if cancel {
            e.status = Status::Cancelled;
            e.sequence = new.sequence;
        } else {
            e.ical = new.clone();
            e.reminder_minutes = have.reminder_minutes.or(new.reminder_minutes);
            // A changed meeting asks again; the same version keeps our answer.
            let me = me(w)?;
            let mine = status_of(&have, &me);
            let status = mine.filter(|_| new.sequence == have.sequence).unwrap_or_default();
            if let Some(a) = e.attendees.iter_mut().find(|a| a.addr == me) {
                a.partstat = status;
            } else if mine.is_some() {
                e.attendees.push(Attendee { name: my_name(w)?, addr: me, partstat: status, rsvp: true });
            }
        }
        e.stamp = new.stamp.or(Some(date));
        write(w, &cleaned(e))?;
        tracing::info!(cancel, "an organizer's mail changed an event");
    }
    Ok(())
}

// --- Invitations by mail ---

/// What became of the mail about an event. The event itself is saved whether
/// or not the mail could go.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sent {
    pub uid: String,
    /// The messages queued.
    pub queued: Vec<i64>,
    /// Why one could not go.
    pub refusal: Option<policy::Refusal>,
}

impl Sent {
    fn send(&mut self, w: &mut Write<'_>, draft: &Draft) -> Result<()> {
        match compose::queue(w, draft) {
            Ok(id) => self.queued.push(id),
            Err(Error::Refused(refusal)) => self.refusal = Some(refusal),
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

fn html_lines(lines: &[String]) -> String {
    format!("<p>{}</p>", lines.iter().map(|l| escape_html(l)).collect::<Vec<_>>().join("<br>"))
}

/// The mail that asks people to an event, tells them it changed, or that it
/// is off.
fn invite_draft(conn: &Connection, e: &Event, cancel: bool, words: &impl Words) -> Result<Draft> {
    let kind = match () {
        () if cancel => Invite::Cancelled,
        () if e.sequence > 0 => Invite::Changed,
        () => Invite::New,
    };
    let InviteText { subject, opening, facts } = words.invite(kind, e);
    let (mut text, mut html) = (format!("{opening}\n\n{}", facts.join("\n")), html_lines(&[opening]));
    html += &html_lines(&facts);
    if !e.description.is_empty() {
        text += &format!("\n\n{}", e.description);
        html += &html_lines(&e.description.split('\n').map(str::to_owned).collect::<Vec<_>>());
    }
    let mut out = e.ical.clone();
    out.stamp = Some(now_ms());
    out.reminder_minutes = None; // ours, not theirs
    if cancel {
        out.status = Status::Cancelled;
    }
    for a in &mut out.attendees {
        a.rsvp = !cancel;
    }
    let method = if cancel { Method::Cancel } else { Method::Request };
    let me = me(conn)?;
    let guests = e.attendees.iter().filter(|a| a.addr != me);
    Ok(Draft {
        to: guests.map(|a| Address::new(&a.name, &a.addr)).collect(),
        subject,
        text,
        html,
        calendar: ical::write(&Document { method: Some(method), events: vec![out] }),
        calendar_method: method.name().into(),
        structured: if cancel { String::new() } else { json_ld(e) },
        ..Default::default()
    })
}

/// The same facts as schema.org, for clients that read structured mail
/// (ADR 0024 amendment). Its end is the last day, not the one after.
fn json_ld(e: &Event) -> String {
    let time = |ms: i64| match e.all_day {
        true => date_utc(ms).to_string(),
        false => civil_utc(ms).strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
    };
    let organizer = e.organizer.clone().unwrap_or_default();
    let name = if organizer.name.is_empty() { &organizer.addr } else { &organizer.name };
    let mut ld = json!({
        "@context": "https://schema.org", "@type": "Event", "name": e.summary, "startDate": time(e.start),
        "endDate": time(if e.all_day { e.end - DAY_MS } else { e.end }),
        "organizer": {"@type": "Person", "name": name, "email": organizer.addr},
    });
    if !e.location.is_empty() {
        ld["location"] = json!({"@type": "Place", "name": e.location});
    }
    for (key, value) in [("description", &e.description), ("url", &e.url)] {
        if !value.is_empty() {
            ld[key] = json!(value);
        }
    }
    ld.to_string()
}

/// Saves. When we organize it and `notify`, everyone asked gets an
/// invitation, and anyone taken off the list hears that it is off, by mail
/// that follows the encryption policy and shows in Sent.
pub fn save(w: &mut Write<'_>, e: Event, notify: bool, words: &impl Words) -> Result<Sent> {
    let me = me(w)?;
    let mut e = cleaned(e);
    e.attendees.retain(|a| a.addr != me);
    if e.organizer.is_none() && !e.attendees.is_empty() {
        let name = w.config().get(config::DISPLAY_NAME)?.trim().to_owned();
        e.organizer = Some(Attendee { addr: me.clone(), name, ..Default::default() });
    }
    let ours = e.organizer_addr() == me;
    let before = if e.uid.is_empty() { None } else { get(w, &e.uid)? };
    let asked = before.as_ref().filter(|b| b.organizer_addr() == me).map(|b| b.attendees.clone()).unwrap_or_default();
    if let Some(before) = &before {
        // What attendees answered is theirs to say, not this edit's.
        keep_answers(&mut e, before, |_, _| true);
        e.sequence = e.sequence.max(before.sequence);
        if e.source_mid.is_empty() {
            e.source_mid.clone_from(&before.source_mid);
        }
    }
    if ours && notify && !asked.is_empty() {
        e.sequence += 1;
    }
    e.stamp = Some(now_ms());
    let mut sent = Sent { uid: save_local(w, e)?, ..Default::default() };
    if !notify || !ours {
        return Ok(sent);
    }
    let Some(saved) = get(w, &sent.uid)? else { return Ok(sent) };
    if !saved.attendees.is_empty() {
        let draft = invite_draft(w, &saved, false, words)?;
        sent.send(w, &draft)?;
    }
    let mut gone = saved.clone();
    gone.attendees = asked;
    gone.attendees.retain(|a| a.addr != me && !saved.attendees.iter().any(|s| s.addr == a.addr));
    if !gone.attendees.is_empty() {
        let draft = invite_draft(w, &gone, true, words)?;
        sent.send(w, &draft)?;
    }
    Ok(sent)
}

/// May `reschedule` move it? Only a timed event of our own that does not
/// repeat: someone else's meeting is theirs to move, and one occurrence of a
/// series cannot be changed alone.
pub fn movable(conn: &Connection, e: &Event) -> Result<bool> {
    let single = !e.all_day && e.rrule.is_empty() && e.status != Status::Cancelled;
    Ok(single && (e.organizer.is_none() || organized_by_us(conn, e)?))
}

/// Moves an event and keeps the rest of it, as dragging it in the week does
/// (ADR 0025, amendment 2026-11-10); then it is `save`. None if it may not
/// be moved, or not there.
pub fn reschedule(
    w: &mut Write<'_>,
    uid: &str,
    start: i64,
    end: i64,
    notify: bool,
    words: &impl Words,
) -> Result<Option<Sent>> {
    let Some(mut e) = get(w, uid)? else { return Ok(None) };
    if end <= start || !movable(w, &e)? {
        return Ok(None);
    }
    if (e.start, e.end) == (start, end) {
        // Dropped where it was: nothing to save, nobody to tell.
        return Ok(Some(Sent { uid: uid.to_owned(), ..Default::default() }));
    }
    (e.start, e.end) = (start, end);
    save(w, e, notify, words).map(Some)
}

/// Calls an event off, and tells everyone asked if we organize it and
/// `notify`. None if there is no such event.
pub fn cancel(w: &mut Write<'_>, uid: &str, notify: bool, words: &impl Words) -> Result<Option<Sent>> {
    let Some(mut e) = get(w, uid)? else { return Ok(None) };
    let tell = notify && !e.attendees.is_empty() && organized_by_us(w, &e)?;
    e.status = Status::Cancelled;
    e.sequence += i64::from(tell);
    e.stamp = Some(now_ms());
    let mut sent = Sent { uid: save_local(w, e.clone())?, ..Default::default() };
    if tell {
        let draft = invite_draft(w, &e, true, words)?;
        sent.send(w, &draft)?;
    }
    Ok(Some(sent))
}

/// What a message's calendar part means now, for the card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Invitation {
    pub method: Option<Method>,
    /// As the message says.
    pub event: ical::Event,
    pub organizer_is_sender: bool,
    /// Our own invitation.
    pub organizer_is_self: bool,
    pub in_calendar: bool,
    /// A newer version is in the calendar.
    pub outdated: bool,
    /// In the calendar, and cancelled since.
    pub cancelled: bool,
    pub our_status: Option<PartStat>,
    /// As the calendar has them, with the answers we heard.
    pub attendees: Vec<Attendee>,
    /// An answer: whose, and what.
    pub reply: Option<Attendee>,
}

pub fn invitation(conn: &Connection, m: &Detail) -> Result<Option<Invitation>> {
    let Some(doc) = ical::parse(m.calendar.as_bytes(), &m.cal_method) else { return Ok(None) };
    let main = doc.events.iter().find(|e| e.uid == m.cal_uid && e.recurrence_id.is_none());
    let Some(event) = main.or(doc.events.first()).cloned() else { return Ok(None) };
    let from = normalize_addr(&m.from.addr);
    let organizer = event.organizer.as_ref().map_or("", |o| &o.addr);
    let mut inv = Invitation {
        method: doc.method,
        organizer_is_sender: !organizer.is_empty() && organizer == from,
        organizer_is_self: m.direction == Direction::Outgoing || organizer == me(conn)?,
        attendees: event.attendees.clone(),
        reply: event.attendees.iter().find(|a| doc.method == Some(Method::Reply) && a.addr == from).cloned(),
        ..Default::default()
    };
    if let Some(have) = get(conn, &event.uid)? {
        inv.in_calendar = true;
        inv.cancelled = have.status == Status::Cancelled;
        inv.outdated = have.sequence > event.sequence;
        inv.our_status = our_status(conn, &have)?;
        inv.attendees = have.ical.attendees;
    }
    inv.event = event;
    Ok(Some(inv))
}

/// May the person answer this invitation? It must come from its organizer,
/// and they must be trusted (ADR 0022). A signature is not required, unlike
/// for the cards of ADR 0024.
pub fn actionable(conn: &Connection, m: &Detail) -> Result<bool> {
    let ask = |i: &Invitation| i.method == Some(Method::Request) && i.organizer_is_sender && !i.organizer_is_self;
    Ok(m.is_settled() && invitation(conn, m)?.as_ref().is_some_and(ask) && contacts::is_trusted(conn, &m.from.addr)?)
}

/// The invitation's event as ours, on top of what we have of it.
fn adopt(conn: &Connection, inv: &Invitation, message_id: &str) -> Result<Event> {
    let have = get(conn, &inv.event.uid)?;
    let mut e = Event::from(inv.event.clone());
    message_id.clone_into(&mut e.source_mid);
    // An alarm in the invitation is the organizer's; ours is what we set.
    e.reminder_minutes = have.as_ref().and_then(|h| h.reminder_minutes).or(e.reminder_minutes);
    if let Some(have) = &have {
        keep_answers(&mut e, have, |_, _| true);
    }
    default_reminder(conn, &mut e)?;
    Ok(e)
}

/// Answers the invitation a message carries: the event goes into the calendar
/// with our answer, and a reply to the organizer.
pub fn answer(w: &mut Write<'_>, msg: i64, status: PartStat, words: &impl Words) -> Result<Sent> {
    let no = |r| Err(Error::Calendar(r));
    let Some(d) = search::detail(w, msg)? else { return no(Refusal::NotAnswerable) };
    let inv = invitation(w, &d)?.filter(|_| actionable(w, &d).unwrap_or(false));
    let Some(inv) = inv else { return no(Refusal::NotAnswerable) };
    if inv.outdated {
        return no(Refusal::Outdated);
    }
    let (me, who, now) = (me(w)?, my_name(w)?, now_ms());
    let mut e = adopt(w, &inv, &d.message_id)?;
    match e.attendees.iter_mut().find(|a| a.addr == me) {
        Some(a) => a.partstat = status,
        None => e.attendees.push(Attendee { addr: me.clone(), name: who.clone(), partstat: status, rsvp: true }),
    }
    e.replied.insert(me.clone(), now);
    let mut sent = Sent { uid: save_local(w, e)?, ..Default::default() };
    let Some(saved) = get(w, &sent.uid)? else { return Ok(sent) };

    let InviteText { subject, opening, .. } = words.invite(Invite::Answer { who: &who, status }, &saved);
    let organizer = saved.organizer.clone().unwrap_or_default();
    // Our answer alone, about the event as it was asked.
    let reply = ical::Event {
        description: String::new(),
        location: String::new(),
        url: String::new(),
        exdates: Vec::new(),
        status: Status::Confirmed,
        reminder_minutes: None,
        stamp: Some(now),
        attendees: vec![Attendee { addr: me, name: who, partstat: status, rsvp: false }],
        ..saved.ical
    };
    let draft = Draft {
        to: vec![Address::new(organizer.name, organizer.addr)],
        subject,
        html: html_lines(std::slice::from_ref(&opening)),
        text: opening,
        calendar: ical::write(&Document { method: Some(Method::Reply), events: vec![reply] }),
        calendar_method: Method::Reply.name().into(),
        in_reply_to: Some(msg),
        // An answer to an encrypted invitation never goes in cleartext (as
        // read receipts, ADR 0022).
        encryption: if d.encrypted { SendEncryption::Required } else { SendEncryption::Auto },
        ..Default::default()
    };
    sent.send(w, &draft)?;
    Ok(sent)
}

/// Takes an invitation's event into the calendar without answering, and
/// returns its uid.
pub fn add_from_message(w: &Write<'_>, msg: i64) -> Result<String> {
    let no = |r| Err(Error::Calendar(r));
    let Some(d) = search::detail(w, msg)?.filter(Detail::is_settled) else { return no(Refusal::NotAddable) };
    let inv = invitation(w, &d)?.filter(|i| i.method != Some(Method::Reply));
    let Some(inv) = inv else { return no(Refusal::NotAddable) };
    if inv.outdated {
        return no(Refusal::Outdated);
    }
    let mut e = adopt(w, &inv, &d.message_id)?;
    if inv.method == Some(Method::Cancel) {
        e.status = Status::Cancelled;
    }
    // Someone we do not trust, or who is not the organizer they name, gets
    // no answer and no say later: the facts alone, as a note of our own.
    if !inv.organizer_is_sender || !contacts::is_trusted(w, &d.from.addr)? {
        e.attendees.clear();
        e.organizer = None;
    }
    save_local(w, e)
}

// --- Reminders, per device ---

const SHOWN: &str = "SELECT 1 FROM reminders_shown WHERE uid=?1 AND occurrence_ms=?2";

fn unshown(conn: &Connection, from: i64, to: i64) -> Result<Vec<(i64, Occurrence)>> {
    let mut out = Vec::new();
    for o in list(conn, from, to)? {
        if let Some(minutes) = o.event.reminder_minutes
            && !conn.has(SHOWN, (&o.event.uid, o.start))?
        {
            out.push((o.start.saturating_sub(minutes.saturating_mul(MINUTE_MS)), o));
        }
    }
    Ok(out)
}

/// How far ahead reminders are looked for.
const HORIZON_MS: i64 = 32 * DAY_MS;

/// The occurrences to remind of now, each once. One that began more than an
/// hour ago is past reminding of.
pub fn due_reminders(w: &Write<'_>, now: i64) -> Result<Vec<Occurrence>> {
    w.run("DELETE FROM reminders_shown WHERE occurrence_ms < ?1", [now - 7 * DAY_MS])?;
    let mut due = unshown(w, now - DAY_MS, now + HORIZON_MS)?;
    due.retain(|(at, o)| *at <= now && o.start >= now - 60 * MINUTE_MS);
    for (_, o) in &due {
        w.run("INSERT INTO reminders_shown(uid, occurrence_ms) VALUES(?1, ?2)", (&o.event.uid, o.start))?;
    }
    Ok(due.into_iter().map(|(_, o)| o).collect())
}

/// When the next reminder is due.
pub fn next_reminder(conn: &Connection, now: i64) -> Result<Option<i64>> {
    let ahead = unshown(conn, now, now + HORIZON_MS)?;
    Ok(ahead.into_iter().map(|(at, _)| at).filter(|at| *at > now).min())
}
