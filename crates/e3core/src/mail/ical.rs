// SPDX-License-Identifier: MPL-2.0
//! iCalendar (RFC 5545) and the iTIP methods (RFC 5546) e3mail speaks: enough
//! of it for invitations by mail (ADR 0025). Everything read is bounded and
//! plain text; what is written is what other clients read: UTC times, or a
//! zone with its VTIMEZONE where a recurrence needs one.

use std::collections::HashMap;

use jiff::civil::{Date, Time, Weekday};
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ToSpan};
use strum::{EnumString, FromRepr, IntoStaticStr};

use super::contentline::{self, Line, escape, fold, unescape};
use super::zones;
use crate::mime::headers::normalize_addr;
use crate::util::now_ms;
use crate::util::text::{one_line, paragraphs};
use crate::util::time::{DAY_MS, add_days, civil_in, civil_utc, date_utc, midnight_utc, ms_in, ms_utc};

pub const MAX_BYTES: usize = 256 * 1024;
pub const MAX_EVENTS: usize = 64;
pub const MAX_ATTENDEES: usize = 200;
pub const MAX_EXDATES: usize = 500;
/// A description.
pub const MAX_TEXT: usize = 4000;
/// Everything else.
pub const MAX_SHORT: usize = 400;
pub const MAX_OCCURRENCES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum Method {
    Publish,
    Request,
    Reply,
    Cancel,
}

impl Method {
    pub fn from_name(name: &str) -> Option<Self> {
        name.trim().parse().ok()
    }

    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, EnumString, IntoStaticStr, FromRepr)]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
#[repr(i64)]
pub enum PartStat {
    #[default]
    #[strum(serialize = "NEEDS-ACTION")]
    NeedsAction = 0,
    Accepted = 1,
    Tentative = 2,
    Declined = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromRepr)]
#[repr(i64)]
pub enum Status {
    #[default]
    Confirmed = 0,
    Tentative = 1,
    Cancelled = 2,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Attendee {
    /// Normalised.
    pub addr: String,
    pub name: String,
    pub partstat: PartStat,
    pub rsvp: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "UPPERCASE")]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// The recurrences e3mail understands: a frequency, an interval, an end by
/// count or date, and weekdays for weekly rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: i32,
    /// 0: not bounded by count.
    pub count: i32,
    /// The last moment an occurrence may start.
    pub until: Option<i64>,
    /// Weekly only; empty: the start's weekday.
    pub by_day: Vec<Weekday>,
}

/// Times are ms since the epoch. A whole day is its midnight in UTC.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Event {
    pub uid: String,
    pub summary: String,
    pub description: String,
    pub location: String,
    pub url: String,
    pub start: i64,
    /// Exclusive. All-day: the midnight after the last day.
    pub end: i64,
    pub all_day: bool,
    /// The IANA zone the times were given in (the reader's, for floating
    /// times), or empty for UTC.
    pub tzid: String,
    /// The RRULE value as received, or empty.
    pub rrule: String,
    /// Occurrence starts left out.
    pub exdates: Vec<i64>,
    pub organizer: Option<Attendee>,
    pub attendees: Vec<Attendee>,
    pub sequence: i64,
    pub status: Status,
    /// The first alarm before the start.
    pub reminder_minutes: Option<i64>,
    /// DTSTAMP.
    pub stamp: Option<i64>,
    /// Set on a changed occurrence, which is not applied.
    pub recurrence_id: Option<i64>,
}

impl Event {
    /// The rule, if it is one e3mail understands.
    pub fn rule(&self) -> Option<Rule> {
        Rule::parse(&self.rrule)
    }

    /// The zone recurrence follows. Without one the times are whole days, or
    /// were given in UTC or by an offset; RFC 5545 has those repeat at the
    /// same instant, not at the reader's clock time.
    pub fn zone(&self) -> TimeZone {
        zones::find(&self.tzid).map_or(TimeZone::UTC, |(_, tz)| tz)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub method: Option<Method>,
    pub events: Vec<Event>,
}

#[derive(Default, Clone)]
struct When {
    ms: i64,
    all_day: bool,
    tzid: String,
}

/// "20261103T084000Z", "20261103T084000" (floating, or with a TZID), or
/// "20261103".
fn parse_time(value: &str, tzid: &str, offsets: &HashMap<String, i32>) -> Option<When> {
    let v = value.trim();
    let number = |r| v.get(r).filter(|n: &&str| n.bytes().all(|c| c.is_ascii_digit()))?.parse::<u16>().ok();
    if !v.is_ascii() {
        return None;
    }
    let date = Date::new(number(0..4)? as i16, number(4..6)? as i8, number(6..8)? as i8).ok()?;
    if v.len() == 8 {
        return Some(When { ms: midnight_utc(date), all_day: true, tzid: String::new() });
    }
    if v.as_bytes()[8] != b'T' {
        return None;
    }
    let time = Time::new(number(9..11)? as i8, number(11..13)? as i8, number(13..15)?.min(59) as i8, 0).ok()?;
    let local = date.to_datetime(time);
    let at = |ms, tzid| Some(When { ms, all_day: false, tzid });
    if v.ends_with('Z') {
        return at(ms_utc(local), String::new());
    }
    if let Some((name, tz)) = zones::find(tzid) {
        return at(ms_in(local, &tz)?, name);
    }
    // An unknown zone: the offset its VTIMEZONE declared, if any.
    if let Some(offset) = offsets.get(tzid).and_then(|s| Offset::from_seconds(*s).ok()) {
        return at(ms_in(local, &offset.to_time_zone())?, String::new());
    }
    // Floating: the reader's own time. The zone it was read in is kept, so
    // that a floating event that repeats keeps its clock time.
    let here = zones::here();
    at(ms_in(local, &here)?, here.iana_name().unwrap_or_default().to_owned())
}

/// "+0100", "-0530", "+013000", in seconds.
fn parse_offset(v: &str) -> Option<i32> {
    let sign = match v.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let number = |r: std::ops::Range<usize>| v.get(r)?.parse::<u8>().ok().map(i32::from);
    let seconds = if v.len() >= 7 { number(5..7)? } else { 0 };
    Some(sign * (number(1..3)? * 3600 + number(3..5)? * 60 + seconds))
}

/// "-PT15M", "P1DT2H" in seconds, with whether it is negative.
fn parse_duration(v: &str) -> Option<(bool, i64)> {
    let v = v.trim();
    let (negative, v) = match v.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, v.strip_prefix('+').unwrap_or(v)),
    };
    let mut seconds: i64 = 0;
    let mut digits = String::new();
    let mut in_time = false;
    for c in v.strip_prefix('P')?.chars() {
        let unit = match (c, in_time) {
            ('0'..='9', _) => {
                digits.push(c);
                continue;
            }
            ('T', false) if digits.is_empty() => {
                in_time = true;
                continue;
            }
            ('W', false) => 7 * 86400,
            ('D', false) => 86400,
            ('H', true) => 3600,
            ('M', true) => 60,
            ('S', true) => 1,
            _ => return None,
        };
        let n: i64 = digits.parse().ok()?;
        seconds = seconds.saturating_add(n.saturating_mul(unit));
        digits.clear();
    }
    digits.is_empty().then_some((negative, seconds.min(366 * 86400)))
}

/// Minutes before the start; None when it is after it, or not a duration.
fn trigger_minutes(v: &str) -> Option<i64> {
    let (before, seconds) = parse_duration(v)?;
    (before || seconds == 0).then_some((seconds + 59) / 60)
}

const DAYS: [(&str, Weekday); 7] = [
    ("MO", Weekday::Monday),
    ("TU", Weekday::Tuesday),
    ("WE", Weekday::Wednesday),
    ("TH", Weekday::Thursday),
    ("FR", Weekday::Friday),
    ("SA", Weekday::Saturday),
    ("SU", Weekday::Sunday),
];

impl Rule {
    pub fn new(freq: Freq) -> Self {
        Self { freq, interval: 1, count: 0, until: None, by_day: Vec::new() }
    }

    pub fn parse(rrule: &str) -> Option<Self> {
        let rrule = rrule.to_ascii_uppercase();
        let mut freq = None;
        let mut r = Self::new(Freq::Weekly);
        for part in rrule.split(';').filter(|p| !p.trim().is_empty()) {
            let (key, val) = part.split_once('=').unwrap_or((part, ""));
            let val = val.trim();
            match key.trim() {
                "FREQ" => freq = Some(val.parse().ok()?),
                "INTERVAL" => r.interval = val.parse().ok().filter(|n| (1..=1000).contains(n))?,
                "COUNT" => r.count = val.parse().ok().filter(|n| *n >= 1)?,
                "UNTIL" => {
                    let t = parse_time(val, "", &HashMap::new())?;
                    // A date means the whole of that day.
                    r.until = Some(if t.all_day { t.ms + DAY_MS - 1000 } else { t.ms });
                }
                "BYDAY" => {
                    for d in val.split(',').map(str::trim).filter(|d| !d.is_empty()) {
                        // "2MO" and the like are not understood.
                        let (_, day) = DAYS.iter().find(|(name, _)| *name == d)?;
                        if !r.by_day.contains(day) {
                            r.by_day.push(*day);
                        }
                    }
                }
                // Matters only with an interval over 1 and days across it;
                // weeks here are counted from Monday.
                "WKST" => {}
                _ => return None, // BYMONTHDAY, BYSETPOS, ...
            }
        }
        r.freq = freq?;
        (r.by_day.is_empty() || r.freq == Freq::Weekly).then_some(r)
    }

    pub fn write(&self) -> String {
        let mut out = format!("FREQ={}", <&str>::from(self.freq));
        if self.interval > 1 {
            out += &format!(";INTERVAL={}", self.interval);
        }
        if self.count > 0 {
            out += &format!(";COUNT={}", self.count);
        } else if let Some(until) = self.until {
            out += &format!(";UNTIL={}", utc_stamp(until));
        }
        if self.freq == Freq::Weekly && !self.by_day.is_empty() {
            let name = |d: &Weekday| DAYS[d.to_monday_zero_offset() as usize].0;
            out += &format!(";BYDAY={}", self.by_day.iter().map(name).collect::<Vec<_>>().join(","));
        }
        out
    }
}

/// Reads a calendar; None when it is not one or is over the limits.
/// `method_hint` is the Content-Type's method parameter, used when the
/// calendar itself names none.
pub fn parse(ics: &[u8], method_hint: &str) -> Option<Document> {
    if ics.len() > MAX_BYTES {
        return None;
    }
    let lines: Vec<Line> = contentline::unfold(ics, false).iter().filter_map(|l| contentline::parse(l)).collect();
    let offsets = declared_offsets(&lines);

    let mut doc = Document::default();
    let mut any = false;
    let mut in_calendar = false;
    let mut event: Option<PartialEvent> = None;
    let mut alarm: Option<Alarm> = None;
    let mut depth = 0; // inside components that are not read
    for l in &lines {
        let v = l.text();
        if l.name == "BEGIN" {
            match v.to_ascii_uppercase().as_str() {
                "VCALENDAR" if !in_calendar => (in_calendar, any) = (true, true),
                "VEVENT" if in_calendar && event.is_none() && depth == 0 => event = Some(PartialEvent::default()),
                "VALARM" if event.is_some() && alarm.is_none() && depth == 0 => alarm = Some(Alarm::default()),
                _ => depth += 1,
            }
        } else if l.name == "END" {
            match v.to_ascii_uppercase().as_str() {
                "VALARM" if alarm.is_some() && depth == 0 => {
                    if let (Some(a), Some(e)) = (alarm.take(), &mut event)
                        && !matches!(a.action.as_str(), "EMAIL" | "AUDIO")
                    {
                        e.event.reminder_minutes = e.event.reminder_minutes.or(trigger_minutes(&a.trigger));
                    }
                }
                "VEVENT" if event.is_some() && alarm.is_none() && depth == 0 => {
                    let done = event.take().and_then(PartialEvent::finish);
                    if doc.events.len() < MAX_EVENTS {
                        doc.events.extend(done);
                    }
                }
                "VCALENDAR" if in_calendar && depth == 0 => in_calendar = false,
                _ => depth = (depth - 1).max(0),
            }
        } else if !in_calendar || depth > 0 {
        } else if let Some(a) = &mut alarm {
            match l.name.as_str() {
                "TRIGGER" if !l.param("VALUE").eq_ignore_ascii_case("DATE-TIME") => a.trigger = v,
                "ACTION" => a.action = v.to_ascii_uppercase(),
                _ => {}
            }
        } else if let Some(e) = &mut event {
            e.read(l, &v, &offsets);
        } else if l.name == "METHOD" {
            doc.method = Method::from_name(&v);
        }
    }
    doc.method = doc.method.or_else(|| Method::from_name(method_hint));
    any.then_some(doc)
}

/// What each VTIMEZONE says its standard time is, for zones not known here.
fn declared_offsets(lines: &[Line]) -> HashMap<String, i32> {
    let mut offsets = HashMap::new();
    let mut tzid = String::new();
    let mut standard = false;
    for l in lines {
        let v = l.text();
        match (l.name.as_str(), v.to_ascii_uppercase().as_str()) {
            ("BEGIN", "VTIMEZONE") => tzid.clear(),
            ("BEGIN", "STANDARD") => standard = true,
            ("END", "STANDARD") => standard = false,
            ("TZID", _) if tzid.is_empty() => tzid = unescape(&v),
            ("TZOFFSETTO", _) if standard && !tzid.is_empty() => {
                if let Some(offset) = parse_offset(&v) {
                    offsets.entry(tzid.clone()).or_insert(offset);
                }
            }
            _ => {}
        }
    }
    offsets
}

#[derive(Default)]
struct Alarm {
    trigger: String,
    action: String,
}

#[derive(Default)]
struct PartialEvent {
    event: Event,
    start: Option<When>,
    end: Option<When>,
    duration: i64,
}

impl PartialEvent {
    fn read(&mut self, l: &Line, v: &str, offsets: &HashMap<String, i32>) {
        let e = &mut self.event;
        let short = || one_line(&unescape(v), MAX_SHORT);
        let time = |v: &str| {
            let v = v.trim();
            // VALUE=DATE is a date, whatever follows it.
            let v = if l.param("VALUE").eq_ignore_ascii_case("DATE") { v.get(..8).unwrap_or(v) } else { v };
            parse_time(v, l.param("TZID"), offsets)
        };
        let person = || {
            let addr = match v.get(..7) {
                Some(s) if s.eq_ignore_ascii_case("mailto:") => normalize_addr(&v[7..]),
                _ => normalize_addr(v),
            };
            addr.contains('@').then(|| Attendee {
                addr,
                name: one_line(&unescape(l.param("CN")), MAX_SHORT),
                partstat: l.param("PARTSTAT").parse().unwrap_or_default(),
                rsvp: l.param("RSVP").eq_ignore_ascii_case("TRUE"),
            })
        };
        match l.name.as_str() {
            "UID" => e.uid = short(),
            "SUMMARY" => e.summary = short(),
            "LOCATION" => e.location = short(),
            "DESCRIPTION" => e.description = paragraphs(&unescape(v), MAX_TEXT),
            "URL" => {
                let url = short();
                let lower = url.to_ascii_lowercase();
                if lower.starts_with("https://") || lower.starts_with("http://") {
                    e.url = url;
                }
            }
            "DTSTART" => self.start = time(v),
            "DTEND" => self.end = time(v),
            "DURATION" => self.duration = parse_duration(v).filter(|(neg, _)| !neg).map_or(0, |(_, s)| s * 1000),
            "RRULE" => e.rrule = one_line(v, MAX_SHORT),
            "EXDATE" => {
                let room = MAX_EXDATES - e.exdates.len();
                e.exdates.extend(v.split(',').filter_map(time).map(|t| t.ms).take(room));
            }
            "RECURRENCE-ID" => e.recurrence_id = time(v).map(|t| t.ms),
            // Only the address and the name; whether the organizer comes is
            // said by an ATTENDEE line.
            "ORGANIZER" => {
                e.organizer = person().map(|p| Attendee { partstat: PartStat::NeedsAction, rsvp: false, ..p })
            }
            "ATTENDEE" if e.attendees.len() < MAX_ATTENDEES => {
                e.attendees.extend(person().filter(|p| !e.attendees.iter().any(|x| x.addr == p.addr)));
            }
            "SEQUENCE" => e.sequence = v.parse().unwrap_or(0).clamp(0, 1_000_000),
            "STATUS" => {
                e.status = match v.to_ascii_uppercase().as_str() {
                    "CANCELLED" => Status::Cancelled,
                    "TENTATIVE" => Status::Tentative,
                    _ => Status::Confirmed,
                }
            }
            "DTSTAMP" => e.stamp = parse_time(v, "", &HashMap::new()).map(|t| t.ms),
            _ => {}
        }
    }

    /// None when it is not an event anyone could place.
    fn finish(self) -> Option<Event> {
        let mut e = self.event;
        let start = self.start.filter(|_| !e.uid.is_empty())?;
        (e.start, e.all_day, e.tzid) = (start.ms, start.all_day, start.tzid);
        let default = if e.all_day { DAY_MS } else { 0 };
        let length = if self.duration > 0 { self.duration } else { default };
        e.end = self.end.map_or(e.start + length, |t| t.ms).max(e.start);
        if e.all_day {
            // Whole days, at least one.
            e.end = midnight_utc(date_utc(e.end)).max(e.start + DAY_MS);
        }
        Some(e)
    }
}

/// The text to keep with a message: a calendar with events, within the
/// limits, or empty.
pub fn accept(ics: &[u8], method_hint: &str) -> String {
    let ics = ics.trim_ascii();
    match parse(ics, method_hint) {
        Some(doc) if !doc.events.is_empty() => String::from_utf8_lossy(ics).into_owned(),
        _ => String::new(),
    }
}

fn stamp(t: jiff::civil::DateTime) -> String {
    t.strftime("%Y%m%dT%H%M%S").to_string()
}

fn utc_stamp(ms: i64) -> String {
    stamp(civil_utc(ms)) + "Z"
}

/// "DTSTART;VALUE=DATE:20261103", "DTSTART:20261103T084000Z" or
/// "DTSTART;TZID=Europe/Berlin:20261103T094000", folded.
fn time_line(name: &str, ms: i64, all_day: bool, zone: Option<&(String, TimeZone)>) -> String {
    fold(&match zone {
        _ if all_day => format!("{name};VALUE=DATE:{}", civil_utc(ms).strftime("%Y%m%d")),
        Some((id, tz)) => format!("{name};TZID={id}:{}", stamp(civil_in(ms, tz))),
        None => format!("{name}:{}", utc_stamp(ms)),
    })
}

fn format_offset(offset: Offset) -> String {
    let s = offset.seconds();
    let a = s.abs();
    let mut out = format!("{}{:02}{:02}", if s < 0 { '-' } else { '+' }, a / 3600, a % 3600 / 60);
    if a % 60 != 0 {
        out += &format!("{:02}", a % 60);
    }
    out
}

/// A VTIMEZONE other clients can apply: one observance per transition in the
/// span, or a single fixed one.
fn vtimezone(id: &str, tz: &TimeZone, from: i64, to: i64) -> String {
    let at = |ms| Timestamp::from_millisecond(ms).unwrap_or_default();
    let mut out = format!("BEGIN:VTIMEZONE\r\n{}", fold(&format!("TZID:{id}")));
    let mut observance = |daylight: bool, start: String, before: Offset, after: Offset, name: &str| {
        let kind = if daylight { "DAYLIGHT" } else { "STANDARD" };
        out += &format!("BEGIN:{kind}\r\nDTSTART:{start}\r\nTZOFFSETFROM:{}\r\n", format_offset(before));
        out += &format!("TZOFFSETTO:{}\r\n{}END:{kind}\r\n", format_offset(after), fold(&format!("TZNAME:{name}")));
    };
    let to = at(to);
    let mut changes = tz.following(at(from)).take_while(|t| t.timestamp() <= to).peekable();
    if changes.peek().is_none() {
        let info = tz.to_offset_info(at(from));
        observance(false, "19700101T000000".into(), info.offset(), info.offset(), info.abbreviation());
    }
    for t in changes {
        let before = tz.to_offset(t.timestamp() - 1.second());
        observance(t.dst().is_dst(), stamp(before.to_datetime(t.timestamp())), before, t.offset(), t.abbreviation());
    }
    out + "END:VTIMEZONE\r\n"
}

fn person_line(name: &str, a: &Attendee, with_status: bool) -> String {
    let mut out = name.to_owned();
    if !a.name.is_empty() {
        out += &format!(";CN=\"{}\"", one_line(&a.name, MAX_SHORT).replace('"', ""));
    }
    if with_status {
        out += &format!(";ROLE=REQ-PARTICIPANT;PARTSTAT={}", <&str>::from(a.partstat));
        if a.rsvp {
            out += ";RSVP=TRUE";
        }
    }
    fold(&format!("{out}:mailto:{}", a.addr))
}

/// A calendar as other clients read it: CRLF, folded, times in UTC, except
/// that a recurring timed event in a zone carries the zone and its VTIMEZONE.
pub fn write(doc: &Document) -> String {
    let mut out = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//e3mail//calendar//EN\r\n");
    if let Some(m) = doc.method {
        out += &format!("METHOD:{}\r\n", m.name());
    }
    let zone_of = |e: &Event| if e.all_day || e.rrule.is_empty() { None } else { zones::find(&e.tzid) };
    let year = 366 * DAY_MS;
    let now = now_ms();
    let mut written: Vec<String> = Vec::new();
    for (id, tz) in doc.events.iter().filter_map(zone_of) {
        if !written.contains(&id) {
            let starts = || doc.events.iter().filter(|e| e.tzid == id).map(|e| e.start);
            let from = starts().chain([now]).min().unwrap_or(now) - year;
            let to = starts().chain([now]).max().unwrap_or(now) + 3 * year;
            out += &vtimezone(&id, &tz, from, to);
            written.push(id);
        }
    }
    for e in &doc.events {
        let zone = zone_of(e);
        let time = |name, ms| time_line(name, ms, e.all_day, zone.as_ref());
        let text = |name: &str, value: &str| match value {
            "" => String::new(),
            _ => fold(&format!("{name}:{}", escape(value))),
        };
        out += "BEGIN:VEVENT\r\n";
        out += &text("UID", &e.uid);
        out += &format!("DTSTAMP:{}\r\n", utc_stamp(e.stamp.unwrap_or(now)));
        if e.sequence > 0 {
            out += &format!("SEQUENCE:{}\r\n", e.sequence);
        }
        out += &time("DTSTART", e.start);
        out += &time("DTEND", e.end);
        out += &fold(&format!("SUMMARY:{}", escape(&e.summary)));
        out += &text("DESCRIPTION", &e.description);
        out += &text("LOCATION", &e.location);
        if !e.url.is_empty() {
            out += &fold(&format!("URL:{}", e.url));
        }
        match e.status {
            Status::Confirmed => {}
            Status::Tentative => out += "STATUS:TENTATIVE\r\n",
            Status::Cancelled => out += "STATUS:CANCELLED\r\n",
        }
        if !e.rrule.is_empty() {
            out += &fold(&format!("RRULE:{}", e.rrule));
        }
        out.extend(e.exdates.iter().map(|x| time("EXDATE", *x)));
        out.extend(e.organizer.iter().map(|o| person_line("ORGANIZER", o, false)));
        out.extend(e.attendees.iter().map(|a| person_line("ATTENDEE", a, true)));
        if let Some(m) = e.reminder_minutes.filter(|m| *m >= 0) {
            out += "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\n";
            out += &format!("TRIGGER:-PT{m}M\r\nEND:VALARM\r\n");
        }
        out += "END:VEVENT\r\n";
    }
    out + "END:VCALENDAR\r\n"
}

/// Occurrence starts that overlap [from, to), in time order, without the
/// exdates; at most `limit`, and never past two years after `from`.
pub fn occurrences(e: &Event, from: i64, to: i64, limit: usize) -> Vec<i64> {
    let mut out = Vec::new();
    if to <= from || limit == 0 {
        return out;
    }
    let length = (e.end - e.start).max(0);
    let shown = |s: i64| {
        let excluded =
            if e.all_day { e.exdates.iter().any(|x| date_utc(*x) == date_utc(s)) } else { e.exdates.contains(&s) };
        s < to && s + length > from && !excluded
    };
    let Some(rule) = e.rule() else {
        out.extend(Some(e.start).filter(|s| shown(*s)));
        return out;
    };
    let zone = e.zone();
    let two_years = date_utc(from).checked_add(2.years()).map_or(to, |d| midnight_utc(d) + from.rem_euclid(DAY_MS));
    let end = to.min(two_years);
    let start = civil_in(e.start, &zone);
    let mut produced = 0;
    // The dates the rule gives, in order and without end.
    for date in dates(&rule, start.date()) {
        let Some(s) = ms_in(date.to_datetime(start.time()), &zone) else { break };
        if s < e.start {
            continue; // earlier in the first week
        }
        produced += 1;
        let over = rule.until.is_some_and(|u| s > u) || (rule.count > 0 && produced > rule.count) || s >= end;
        if over || out.len() >= limit {
            break;
        }
        if shown(s) {
            out.push(s);
        }
    }
    out
}

fn dates(rule: &Rule, first: Date) -> Box<dyn Iterator<Item = Date>> {
    let step = i64::from(rule.interval);
    // Bounded, so a rule that never yields a date (30 February) ends.
    let steps = (0..100_000_i64).map(move |i| i * step);
    let last = Date::MAX;
    match rule.freq {
        Freq::Daily => Box::new(steps.map(move |n| add_days(first, n)).take_while(move |d| *d < last)),
        Freq::Weekly => {
            let mut days: Vec<i64> = rule.by_day.iter().map(|d| i64::from(d.to_monday_zero_offset())).collect();
            if days.is_empty() {
                days.push(first.weekday().to_monday_zero_offset().into());
            }
            days.sort_unstable();
            // Weeks start on Monday; the first week is the start's.
            let monday = add_days(first, -i64::from(first.weekday().to_monday_zero_offset()));
            let weeks = steps.map(move |n| add_days(monday, 7 * n)).take_while(move |d| *d < last);
            Box::new(weeks.flat_map(move |m| days.clone().into_iter().map(move |d| add_days(m, d))))
        }
        // A month without a 31st, or a year without 29 February, is skipped,
        // as the RFC says.
        Freq::Monthly | Freq::Yearly => {
            let months = if rule.freq == Freq::Yearly { 12 } else { 1 };
            let start = i64::from(first.year()) * 12 + i64::from(first.month()) - 1;
            let each = steps.map(move |n| start + n * months).take_while(|m| *m < 9999 * 12);
            Box::new(each.filter_map(move |m| Date::new((m / 12) as i16, (m % 12) as i8 + 1, first.day()).ok()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime::{self, Part};

    fn sample(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/../../tests/data/ical/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// The text/calendar part of a message, wherever it sits.
    fn calendar_part<'p>(p: &'p Part<'p>) -> Option<&'p Part<'p>> {
        if p.mime_type == "text/calendar" { Some(p) } else { p.children.iter().find_map(calendar_part) }
    }

    fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> i64 {
        ms_utc(jiff::civil::date(y, mo, d).at(h, mi, 0, 0))
    }

    fn one_event(body: &str) -> Event {
        let ics = format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:u\r\n{body}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        parse(ics.as_bytes(), "").unwrap().events.remove(0)
    }

    #[test]
    fn gmail_request() {
        let raw = sample("gmail-request.eml");
        let msg = mime::parse(&raw);
        let part = calendar_part(&msg).unwrap();
        assert_eq!(part.type_param("method"), "REQUEST");
        let doc = parse(&part.body, "").unwrap();
        assert_eq!((doc.method, doc.events.len()), (Some(Method::Request), 1));
        let e = &doc.events[0];
        assert_eq!(e.uid, "7k2p9q3rm1v8s4t6u0w2x5y7z9@google.com");
        assert_eq!(e.summary, "Design review");
        assert_eq!((e.start, e.end), (utc(2026, 11, 10, 9, 0), utc(2026, 11, 10, 10, 0)));
        assert!(!e.all_day && e.tzid.is_empty());
        assert_eq!(e.location, "Room 4, second floor");
        assert!(e.description.starts_with("Let's go over the sidebar mockups."));
        let organizer = e.organizer.as_ref().unwrap();
        assert_eq!((organizer.addr.as_str(), organizer.name.as_str()), ("mira@example.org", "Mira Dorn"));
        assert_eq!(e.attendees.len(), 2);
        assert_eq!(e.attendees[0].addr, "ada@example.org");
        assert_eq!((e.attendees[0].partstat, e.attendees[0].rsvp), (PartStat::NeedsAction, true));
        assert_eq!(e.attendees[1].partstat, PartStat::Accepted);
        assert_eq!((e.sequence, e.status, e.reminder_minutes), (0, Status::Confirmed, None));
        assert_eq!(e.stamp, Some(utc(2026, 11, 3, 8, 12) + 44_000));
    }

    #[test]
    fn thunderbird_request() {
        let raw = sample("thunderbird-request.eml");
        let msg = mime::parse(&raw);
        let doc = parse(&calendar_part(&msg).unwrap().body, "").unwrap();
        assert_eq!(doc.method, Some(Method::Request));
        let e = &doc.events[0];
        assert_eq!((e.summary.as_str(), e.tzid.as_str()), ("Weekly standup", "Europe/Berlin"));
        assert_eq!((e.start, e.end), (utc(2026, 11, 9, 8, 30), utc(2026, 11, 9, 8, 45))); // CET
        assert_eq!(e.rrule, "FREQ=WEEKLY;BYDAY=MO");
        assert_eq!(e.rule().unwrap().by_day, [Weekday::Monday]);
        assert_eq!(e.exdates, [utc(2026, 12, 21, 8, 30)]);
        assert_eq!(e.organizer.as_ref().unwrap().name, "Tomas Reyes");
        assert_eq!(e.description, "Fifteen minutes, cameras optional.");
        assert_eq!(e.reminder_minutes, Some(10));
        // A folded attendee line was unfolded across the dot.
        assert_eq!(e.attendees[1].addr, "tomas@example.net");
    }

    #[test]
    fn outlook_request() {
        let doc = parse(&sample("outlook-request.ics"), "").unwrap();
        assert_eq!(doc.method, Some(Method::Request));
        let e = &doc.events[0];
        // Windows zone names are mapped to IANA ones.
        assert_eq!((e.summary.as_str(), e.tzid.as_str()), ("Budget meeting", "Europe/Berlin"));
        assert_eq!((e.start, e.reminder_minutes), (utc(2026, 11, 12, 13, 0), Some(15)));
        assert_eq!(e.description, "Quarterly numbers.");
        assert_eq!(e.organizer.as_ref().unwrap().addr, "dana@example.com");
        assert!(e.uid.starts_with("040000008200E00074C5B7101A82E008"));
    }

    #[test]
    fn reply_and_cancel() {
        let reply = parse(&sample("reply.ics"), "").unwrap();
        assert_eq!(reply.method, Some(Method::Reply));
        let e = &reply.events[0];
        assert_eq!(e.attendees.len(), 1);
        assert_eq!((e.attendees[0].addr.as_str(), e.attendees[0].partstat), ("mira@example.org", PartStat::Accepted));
        assert_eq!(e.stamp, Some(utc(2026, 11, 3, 10, 15)));

        let cancel = parse(&sample("cancel.ics"), "").unwrap();
        assert_eq!(cancel.method, Some(Method::Cancel));
        assert_eq!((cancel.events[0].status, cancel.events[0].sequence), (Status::Cancelled, 1));
        assert_eq!(cancel.events[0].uid, "4f1c3a2e-9b7d-4c5a-8e6f-0a1b2c3d4e5f");
    }

    #[test]
    fn method_hint_and_accept() {
        let ics = String::from_utf8(sample("reply.ics")).unwrap().replace("METHOD:REPLY\r\n", "");
        assert_eq!(parse(ics.as_bytes(), "").unwrap().method, None);
        assert_eq!(parse(ics.as_bytes(), "reply").unwrap().method, Some(Method::Reply));
        assert!(!accept(ics.as_bytes(), "").is_empty());
        assert_eq!(accept(b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n", ""), ""); // no events
        assert_eq!(accept(b"hello", ""), "");
    }

    #[test]
    fn recurrence() {
        let doc = parse(&sample("recurring.ics"), "").unwrap();
        assert_eq!(doc.events.len(), 4);
        let of = |i: usize, from, to| occurrences(&doc.events[i], from, to, MAX_OCCURRENCES);
        let (from, to) = (utc(2026, 3, 1, 0, 0), utc(2026, 6, 1, 0, 0));

        // Every other Monday and Wednesday, six times, one left out, across
        // the clock change of 29 March: the clock time stays 09:00.
        let expected = [(3, 16, 8), (3, 18, 8), (3, 30, 7), (4, 13, 7), (4, 15, 7)];
        assert_eq!(of(0, from, to), expected.map(|(m, d, h)| utc(2026, m, d, h, 0)));

        // Three whole days, found when any of them is asked about.
        let trip = &doc.events[1];
        assert!(trip.all_day);
        assert_eq!((trip.start, trip.end), (utc(2026, 4, 20, 0, 0), utc(2026, 4, 23, 0, 0)));
        assert_eq!(of(1, utc(2026, 4, 22, 0, 0), utc(2026, 4, 23, 0, 0)).len(), 1);
        assert_eq!(of(1, utc(2026, 4, 23, 0, 0), utc(2026, 4, 24, 0, 0)).len(), 0);

        // Monthly on the 31st: months without one are skipped; UNTIL is
        // inclusive. Given in UTC, it repeats at noon UTC whatever the
        // reader's clock does.
        assert_eq!(doc.events[2].tzid, "");
        let monthly = of(2, utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0));
        assert_eq!(monthly, [1, 3, 5, 7].map(|m| utc(2026, m, 31, 12, 0)));

        // Daily in New York across its clock change on 8 March.
        let daily = of(3, from, utc(2026, 3, 11, 0, 0));
        assert_eq!(daily.len(), 10);
        assert_eq!((daily[0], daily[9]), (utc(2026, 3, 1, 13, 0), utc(2026, 3, 10, 12, 0)));
        // Without an end the series is capped.
        let endless = of(3, from, utc(2036, 3, 1, 0, 0));
        assert_eq!(endless.len(), 731);
        assert!(*endless.last().unwrap() < utc(2028, 3, 1, 0, 0));
        assert_eq!(occurrences(&doc.events[3], from, utc(2036, 3, 1, 0, 0), 20).len(), 20);
        // A window in the middle of a long series finds its instances.
        assert_eq!(of(3, utc(2027, 6, 1, 0, 0), utc(2027, 6, 3, 0, 0)).len(), 2);
    }

    /// A floating event is the reader's: it keeps the zone it was read in,
    /// and its clock time there. CI runs the suite again in Los Angeles.
    #[test]
    fn a_floating_event_keeps_the_readers_clock() {
        let e = one_event("DTSTART:20260301T080000\r\nRRULE:FREQ=DAILY;COUNT=20");
        let here = zones::here();
        assert_eq!(e.tzid, here.iana_name().unwrap_or_default());
        let mornings = occurrences(&e, utc(2026, 2, 28, 0, 0), utc(2026, 4, 1, 0, 0), 100);
        assert_eq!(mornings.len(), 20);
        for (i, m) in mornings.iter().enumerate() {
            assert_eq!(civil_in(*m, &here), jiff::civil::date(2026, 3, 1 + i as i8).at(8, 0, 0, 0));
        }
    }

    #[test]
    fn rules() {
        let r = Rule::parse("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;COUNT=6").unwrap();
        assert_eq!((r.interval, r.count), (2, 6));
        assert_eq!(r.write(), "FREQ=WEEKLY;INTERVAL=2;COUNT=6;BYDAY=MO,WE");
        let r = Rule::parse("FREQ=YEARLY;UNTIL=20301231").unwrap();
        assert_eq!(r.write(), "FREQ=YEARLY;UNTIL=20301231T235959Z");
        for beyond in ["FREQ=MONTHLY;BYMONTHDAY=1", "FREQ=MONTHLY;BYDAY=2MO", "FREQ=HOURLY", "INTERVAL=2", ""] {
            assert_eq!(Rule::parse(beyond), None, "{beyond}");
        }
        for nonsense in ["FREQ=DAILY;INTERVAL=0", "FREQ=DAILY;COUNT=-1", "FREQ=DAILY;UNTIL=soon"] {
            assert_eq!(Rule::parse(nonsense), None, "{nonsense}");
        }
    }

    #[test]
    fn a_rule_without_dates_ends() {
        let mut e = one_event("DTSTART;VALUE=DATE:20240229\r\nRRULE:FREQ=YEARLY;INTERVAL=1000");
        assert_eq!(occurrences(&e, e.start, e.start + DAY_MS, 10), [e.start]);
        assert!(occurrences(&e, e.start + DAY_MS, i64::MAX / 2, 10).is_empty());
        e.rrule = "FREQ=DAILY".into();
        assert!(occurrences(&e, i64::MAX / 4, i64::MAX / 2, 10).is_empty());
    }

    #[test]
    fn write_round_trip() {
        let person =
            |addr: &str, name: &str, partstat, rsvp| Attendee { addr: addr.into(), name: name.into(), partstat, rsvp };
        let e = Event {
            uid: "abc@e3mail".into(),
            summary: "Planning; the long one, with naïve ünïcode and a line that goes well past seventy-five \
                octets so that it folds"
                .into(),
            description: "First line\nSecond, with a comma; and a semicolon\\backslash".into(),
            location: "Room 1".into(),
            url: "https://example.org/meet".into(),
            start: utc(2026, 11, 10, 9, 0),
            end: utc(2026, 11, 10, 10, 30),
            tzid: "Europe/Berlin".into(),
            rrule: "FREQ=WEEKLY;BYDAY=TU;COUNT=4".into(),
            exdates: vec![utc(2026, 11, 17, 9, 0)],
            organizer: Some(person("ada@example.org", "Ada Lovelace", PartStat::NeedsAction, false)),
            attendees: vec![
                person("mira@example.org", "Mira Dorn", PartStat::NeedsAction, true),
                person("tomas@example.net", "", PartStat::Accepted, true),
            ],
            sequence: 2,
            status: Status::Tentative,
            reminder_minutes: Some(15),
            stamp: Some(utc(2026, 11, 3, 8, 0)),
            ..Default::default()
        };
        let doc = Document { method: Some(Method::Request), events: vec![e.clone()] };
        let ics = write(&doc);
        assert!(ics.lines().all(|l| l.len() <= 75));
        let unfolded = ics.replace("\r\n ", "");
        for expected in [
            "METHOD:REQUEST\r\n",
            // A recurring timed event travels in its zone, with the zone defined.
            "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n",
            "TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nTZNAME:CET\r\n",
            "BEGIN:DAYLIGHT\r\nDTSTART:20260329T020000\r\n",
            "DTSTART;TZID=Europe/Berlin:20261110T100000\r\n",
            "EXDATE;TZID=Europe/Berlin:20261117T100000\r\n",
            "ATTENDEE;CN=\"Mira Dorn\";ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:mira@example.org\r\n",
            "TRIGGER:-PT15M\r\n",
            "STATUS:TENTATIVE\r\n",
        ] {
            assert!(unfolded.contains(expected), "{expected}\n{unfolded}");
        }
        assert_eq!(parse(ics.as_bytes(), "").unwrap(), doc);

        // A single timed event is written in UTC, without a zone.
        let single = Event { rrule: String::new(), exdates: vec![], ..e };
        let one = write(&Document { method: None, events: vec![single] });
        assert!(one.contains("DTSTART:20261110T090000Z\r\n"));
        assert!(!one.contains("VTIMEZONE") && !one.contains("METHOD:"));
        // All-day: dates, the end exclusive.
        let day = Event {
            uid: "d".into(),
            all_day: true,
            start: utc(2026, 12, 24, 0, 0),
            end: utc(2026, 12, 27, 0, 0),
            stamp: Some(0),
            ..Default::default()
        };
        let doc = Document { method: None, events: vec![day] };
        let days = write(&doc);
        assert!(days.contains("DTSTART;VALUE=DATE:20261224\r\nDTEND;VALUE=DATE:20261227\r\n"));
        assert_eq!(parse(days.as_bytes(), "").unwrap(), doc);
    }

    #[test]
    fn hostile_input() {
        assert_eq!(parse(&vec![b'x'; MAX_BYTES + 1], ""), None);
        assert_eq!(parse(b"not a calendar", ""), None);
        assert_eq!(parse(b"", ""), None);
        // Unbalanced and unknown components are survived, and nothing
        // half-read is kept.
        let odd = b"BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nSUMMARY:x\r\nEND:VTODO\r\nBEGIN:VEVENT\r\nUID:u\r\n\
            DTSTART:20260101T100000Z\r\nSUMMARY:ok\r\nBEGIN:VFREEBUSY\r\nEND:VEVENT\r\n";
        assert!(parse(odd, "").unwrap().events.is_empty());
        // Markup and bidi controls become plain text; long values are cut.
        let e = one_event(&format!(
            "DTSTART:20260101T100000Z\r\nSUMMARY:<b>bold</b> \u{202e} reversed\r\nLOCATION:{}\r\nDESCRIPTION:{}\r\n\
            URL:javascript:alert(1)",
            "L".repeat(1000),
            "D".repeat(10_000)
        ));
        assert_eq!(e.summary, "<b>bold</b> reversed");
        assert_eq!((e.location.len(), e.description.len()), (MAX_SHORT, MAX_TEXT));
        assert_eq!(e.url, "");
        assert_eq!(e.end, e.start); // no DTEND, no DURATION: a point in time
        // Too many attendees are cut; duplicates are one.
        let crowd = |n: usize| -> String {
            let lines = (0..n + 50).map(|i| format!("\r\nATTENDEE:mailto:p{}@example.org", i % n));
            format!("DTSTART:20260101T100000Z{}", lines.collect::<String>())
        };
        assert_eq!(one_event(&crowd(250)).attendees.len(), MAX_ATTENDEES);
        assert_eq!(one_event(&crowd(100)).attendees.len(), 100);
        // Dates that are none, and text where digits belong.
        for bad in ["20261301", "2026é101", "20260101X100000", "+0260101", "20260101T1"] {
            let ics = format!("BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:u\nDTSTART:{bad}\nEND:VEVENT\nEND:VCALENDAR");
            assert!(parse(ics.as_bytes(), "").unwrap().events.is_empty(), "{bad}");
        }
    }

    #[test]
    fn unknown_zones_durations_and_alarms() {
        let zone = b"BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Mars/Olympus\r\nBEGIN:STANDARD\r\n\
            TZOFFSETFROM:+0300\r\nTZOFFSETTO:+0300\r\nDTSTART:19700101T000000\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
            BEGIN:VEVENT\r\nUID:u\r\nDTSTART;TZID=Mars/Olympus:20260101T100000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let e = parse(zone, "").unwrap().events.remove(0);
        assert_eq!((e.start, e.tzid.as_str()), (utc(2026, 1, 1, 7, 0), ""));
        let e = one_event("DTSTART:20260101T100000Z\r\nDURATION:PT1H30M");
        assert_eq!(e.end, utc(2026, 1, 1, 11, 30));
        // One after the start is no reminder; the one a day ahead is.
        let e = one_event(
            "DTSTART:20260101T100000Z\r\nBEGIN:VALARM\r\nTRIGGER:PT5M\r\nACTION:DISPLAY\r\nEND:VALARM\r\n\
            BEGIN:VALARM\r\nTRIGGER:-P1D\r\nACTION:DISPLAY\r\nEND:VALARM",
        );
        assert_eq!(e.reminder_minutes, Some(1440));
        assert_eq!(parse_duration("P99999999999999999999D"), None);
        assert_eq!(parse_duration("P9999999999999W"), Some((false, 366 * 86400)));
        for bad in ["", "P1", "PT", "15M", "P1H"] {
            assert!(trigger_minutes(bad).is_none() || bad == "PT", "{bad}");
        }
    }
}
