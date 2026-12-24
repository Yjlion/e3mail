// SPDX-License-Identifier: MPL-2.0
//! The calendar (ADR 0025). Days travel as ISO dates and times as "HH:MM";
//! a whole day's dates are UTC's, whatever this device's clock says.

use std::pin::Pin;

use cxx_qt_lib::{QDateTime, QString, QUrl};
use e3core::engine::Account;
use e3core::mail::calendar::{self, Event, Occurrence, Sent};
use e3core::mail::calendar_layout::{DAY_MINUTES, Item, layout};
use e3core::mail::ical::{Attendee, Freq, PartStat, Rule};
use e3core::mail::{self, SendEncryption, search, structured, zones};
use e3core::mime::headers::{Address, normalize_addr, parse_address_list};
use e3core::store::{Database, config};
use e3core::util::time::{DAY_MS, add_days, civil_utc, date_utc, midnight_utc, ms_in, ms_utc};
use jiff::ToSpan;
use jiff::civil::{Date, DateTime, Time, Weekday};

use crate::qobjects::MailApp;
use crate::shim::ffi;
use crate::value::{Fields, List, Map, list, strings};
use crate::words::AppWords;
use crate::{locale, session, words};

/// The longest stretch of days the grid shows.
const MAX_DAYS: i32 = 14;

fn date(iso: &str) -> Option<Date> {
    Date::strptime("%Y-%m-%d", iso).ok()
}

fn time(text: &str) -> Option<Time> {
    Time::strptime("%H:%M", text).ok()
}

fn iso_time(t: Time) -> String {
    format!("{:02}:{:02}", t.hour(), t.minute())
}

/// `minutes` into a day here, 24:00 being the start of the next.
fn at_minute(day: Date, minutes: i32) -> Option<i64> {
    let minutes = minutes.clamp(0, DAY_MINUTES);
    let day = add_days(day, i64::from(minutes / DAY_MINUTES));
    let time = Time::midnight().checked_add((minutes % DAY_MINUTES).minutes()).ok()?;
    ms_in(day.to_datetime(time), &zones::here())
}

fn midnight_here(d: Date) -> i64 {
    at_minute(d, 0).unwrap_or_else(|| midnight_utc(d))
}

/// Its first and last day. The end is exclusive.
fn days_of(start: i64, end: i64, all_day: bool) -> (Date, Date) {
    if all_day {
        let first = date_utc(start);
        (first, first.max(add_days(date_utc(end), -1)))
    } else {
        let last = if end > start { end - 1 } else { start };
        (locale::local(start).date(), locale::local(last).date())
    }
}

pub(super) fn attendee_list(attendees: &[Attendee]) -> List {
    list(attendees.iter().map(|a| {
        map! { "addr": &a.addr, "name": words::attendee_name(a), "status": words::part_stat(a.partstat) }
    }))
}

fn occurrence(db: &Database, e: &Event, start: i64, end: i64) -> mail::Result<Map> {
    let ours = calendar::organized_by_us(db, e)?;
    let (first, last) = days_of(start, end, e.all_day);
    let time = |ms| locale::short_time(locale::local(ms).time());
    Ok(map! {
        "uid": &e.uid,
        "title": if e.summary.is_empty() { tr!("MailApp", "(No title)") } else { e.summary.clone() },
        "start": start,
        "end": end,
        "allDay": e.all_day,
        "location": &e.location,
        "description": &e.description,
        "url": &e.url,
        "organizer": e.organizer.as_ref().map(|o| o.addr.as_str()).unwrap_or_default(),
        "organizerName": e.organizer.as_ref().map(words::attendee_name).unwrap_or_default(),
        "mine": e.organizer.is_none() || ours,
        "status": e.status as i32,
        "myStatus": calendar::our_status(db, e)?.map(words::part_stat).unwrap_or_default(),
        "recurring": !e.rrule.is_empty(),
        "recurrence": words::rule(&e.rrule),
        "attendees": attendee_list(&e.attendees),
        "reminder": e.reminder_minutes.unwrap_or(-1),
        "when": words::event_time(start, end, e.all_day),
        "timeText": if e.all_day { tr!("MailApp", "All day") } else { format!("{} – {}", time(start), time(end)) },
        "day": first.to_string(),
        "lastDay": last.to_string(),
        "movable": calendar::movable(db, e)?,
        "sent": ours && !e.attendees.is_empty(),
    })
}

/// What the editor adds to it.
fn editable(db: &Database, e: &Event) -> mail::Result<Map> {
    let mut m = occurrence(db, e, e.start, e.end)?;
    let (from, to) = if e.all_day {
        // On screen a whole day's end is the last day.
        (civil_utc(e.start), civil_utc(e.end - DAY_MS))
    } else {
        (locale::local(e.start), locale::local(e.end))
    };
    let rule = e.rule();
    let freq = match &rule {
        Some(r) => match r.freq {
            Freq::Daily => "daily",
            Freq::Weekly => "weekly",
            Freq::Monthly => "monthly",
            Freq::Yearly => "yearly",
        },
        None if e.rrule.is_empty() => "none",
        // Kept as it came; it cannot be edited here.
        None => "other",
    };
    let until = rule.as_ref().and_then(|r| r.until);
    let count = rule.as_ref().map_or(0, |r| r.count);
    let until_day = until.map(|t| if e.all_day { date_utc(t) } else { locale::local(t).date() });
    let guests = e.attendees.iter().map(|a| Address::new(a.name.as_str(), a.addr.as_str()).to_string());
    let extra = map! {
        "startDate": from.date().to_string(),
        "startTime": iso_time(from.time()),
        "endDate": to.date().to_string(),
        "endTime": iso_time(to.time()),
        "attendees": guests.collect::<Vec<_>>().join(", "),
        "attendeeList": attendee_list(&e.attendees),
        "freq": freq,
        "rrule": &e.rrule,
        "interval": rule.as_ref().map_or(1, |r| r.interval),
        "byDay": list(rule.iter().flat_map(|r| &r.by_day).map(|d| i32::from(d.to_monday_one_offset()))),
        "ends": if count > 0 { "count" } else if until.is_some() { "until" } else { "never" },
        "count": count,
        "untilDate": until_day.map(|d| d.to_string()).unwrap_or_default(),
        "sequence": e.sequence,
    };
    for (k, v) in extra.iter() {
        m.insert_clone(k, v);
    }
    Ok(m)
}

/// The rule the editor holds; None for one it could not edit.
fn rule_from(f: &Map, all_day: bool) -> Option<String> {
    let freq = match f.text("freq").as_str() {
        "other" => return None,
        "daily" => Freq::Daily,
        "weekly" => Freq::Weekly,
        "monthly" => Freq::Monthly,
        "yearly" => Freq::Yearly,
        _ => return Some(String::new()),
    };
    let mut r = Rule::new(freq);
    r.interval = f.int("interval", 1).clamp(1, 999);
    if freq == Freq::Weekly {
        for d in f.items("byDay").iter() {
            let day = i8::try_from(d.value_or_default::<i32>()).ok();
            if let Some(day) = day.and_then(|d| Weekday::from_monday_one_offset(d).ok())
                && !r.by_day.contains(&day)
            {
                r.by_day.push(day);
            }
        }
    }
    match f.text("ends").as_str() {
        "count" => r.count = f.int("count", 1).clamp(1, 10_000),
        "until" => {
            let last = date(&f.text("untilDate")).map(|d| d.at(23, 59, 59, 0));
            r.until = last.and_then(|t| if all_day { Some(ms_utc(t)) } else { ms_in(t, &zones::here()) });
        }
        _ => {}
    }
    Some(r.write())
}

/// The event as the editor left it, or what is wrong with it. `have` is what
/// it was, `me` this account's address.
fn edited(f: &Map, have: Event, me: &str, ours: bool) -> Result<Event, String> {
    let mut e = have;
    e.uid = f.text("uid");
    e.summary = f.trimmed("title");
    e.all_day = f.flag("allDay");
    e.location = f.trimmed("location");
    e.description = f.text("description");
    e.url = f.trimmed("url");
    if e.summary.is_empty() {
        return Err(tr!("MailApp", "Give the event a title."));
    }
    let no_start = || tr!("MailApp", "The start is not a date and time.");
    let first = date(&f.text("startDate")).ok_or_else(no_start)?;
    let last = date(&f.text("endDate")).unwrap_or(first);
    if e.all_day {
        e.start = midnight_utc(first);
        e.end = midnight_utc(add_days(last.max(first), 1));
        e.tzid = String::new();
    } else {
        const HOUR_MS: i64 = 3_600_000;
        let zone = zones::here();
        let ms = |t: DateTime| ms_in(t, &zone);
        e.start = time(&f.text("startTime")).and_then(|t| ms(first.to_datetime(t))).ok_or_else(no_start)?;
        let end = time(&f.text("endTime")).and_then(|t| ms(last.to_datetime(t)));
        e.end = end.filter(|end| *end > e.start).unwrap_or(e.start + HOUR_MS);
        e.tzid = zone.iana_name().unwrap_or_default().to_owned();
    }
    if let Some(rule) = rule_from(f, e.all_day) {
        e.rrule = rule;
    }
    e.reminder_minutes = Some(i64::from(f.int("reminder", -1))).filter(|m| *m >= 0);
    // Someone else's meeting keeps its attendees: only its organizer edits
    // them.
    if ours {
        e.attendees = guests(&f.text("attendees"), &e.attendees, me);
    }
    Ok(e)
}

/// A line of addresses, with the answers already given.
fn guests(line: &str, before: &[Attendee], me: &str) -> Vec<Attendee> {
    let mut out: Vec<Attendee> = Vec::new();
    for a in parse_address_list(line.as_bytes()) {
        let addr = normalize_addr(&a.addr);
        if !addr.contains('@') || addr == me || out.iter().any(|o| o.addr == addr) {
            continue;
        }
        let old = before.iter().find(|o| o.addr == addr);
        out.push(Attendee {
            name: if a.name.is_empty() { old.map(|o| o.name.clone()).unwrap_or_default() } else { a.name },
            partstat: old.map_or(PartStat::NeedsAction, |o| o.partstat),
            rsvp: true,
            addr,
        });
    }
    out
}

fn grid(a: &Account, first: Date, days: i32) -> mail::Result<Map> {
    let db = &a.mailbox.db;
    let days = i64::from(days.clamp(1, MAX_DAYS));
    // A day more on each side: a whole day's dates are UTC's, and the layout
    // leaves out what does not belong.
    let (from, to) = (midnight_here(add_days(first, -1)), midnight_here(add_days(first, days + 1)));
    let found = calendar::list(db, from, to)?;
    let items: Vec<_> = found.iter().map(|o| Item { start: o.start, end: o.end, all_day: o.event.all_day }).collect();
    let placed = layout(&items, first, usize::try_from(days).unwrap_or(1), &zones::here());
    let on_screen = |i: usize, place: Map| -> mail::Result<Map> {
        let o: &Occurrence = &found[i];
        let mut m = occurrence(db, &o.event, o.start, o.end)?;
        for (k, v) in place.iter() {
            m.insert_clone(k, v);
        }
        Ok(m)
    };
    let today = locale::today();
    let mut columns = Vec::new();
    for day in &placed.days {
        let blocks = day.blocks.iter().map(|b| {
            on_screen(
                b.item,
                map! {
                    "startMin": b.start_min, "endMin": b.end_min, "column": b.column, "columns": b.columns,
                    "before": b.before, "after": b.after,
                },
            )
        });
        columns.push(map! {
            "iso": day.date.to_string(),
            "weekday": locale::day_name(day.date.weekday(), true),
            "number": ffi::number(i32::from(day.date.day())),
            "label": locale::long_date(day.date),
            "today": day.date == today,
            "blocks": blocks.collect::<mail::Result<Vec<_>>>()?,
        });
    }
    let bars = placed.bars.iter().map(|b| {
        on_screen(
            b.item,
            map! {
                "firstDay": b.first_day, "days": b.days, "lane": b.lane, "before": b.before, "after": b.after,
            },
        )
    });
    let last = add_days(first, days - 1);
    let title = if days == 1 { locale::long_date(first) } else { locale::date_range(first, last, false) };
    Ok(map! {
        "title": title,
        "briefTitle": locale::date_range(first, last, true),
        "first": first.to_string(),
        "hours": (0..24).map(locale::hour).collect::<Vec<_>>(),
        "days": columns,
        "bars": bars.collect::<mail::Result<Vec<_>>>()?,
        "lanes": placed.lanes,
    })
}

impl MailApp {
    pub fn calendar_events(&self, from: &QDateTime, to: &QDateTime) -> List {
        if !from.is_valid() || !to.is_valid() {
            return List::default();
        }
        let (from, to) = (from.to_msecs_since_epoch(), to.to_msecs_since_epoch());
        session::read(|a| {
            let db = &a.mailbox.db;
            let found = calendar::list(db, from, to)?;
            let maps = found.iter().map(|o| occurrence(db, &o.event, o.start, o.end));
            Ok(list(maps.collect::<mail::Result<Vec<_>>>()?))
        })
    }

    pub fn calendar_event(&self, uid: &QString) -> Map {
        session::read(|a| {
            let db = &a.mailbox.db;
            calendar::get(db, &uid.to_string())?.map(|e| editable(db, &e)).transpose().map(Option::unwrap_or_default)
        })
    }

    pub fn save_event(mut self: Pin<&mut Self>, fields: &Map, send_update: bool) -> QString {
        let event = session::read(|a| {
            let db = &a.mailbox.db;
            let have = calendar::get(db, &fields.text("uid"))?.unwrap_or_default();
            let ours = have.organizer.is_none() || calendar::organized_by_us(db, &have)?;
            let me = normalize_addr(&a.mailbox.config().get(config::ADDR)?);
            Ok(Some(edited(fields, have, &me, ours)))
        });
        match event {
            Some(Ok(e)) => {
                let sent = self.as_mut().write(|w| calendar::save(w, e, send_update, &AppWords));
                self.event_saved(sent)
            }
            Some(Err(problem)) => {
                self.say(&problem);
                QString::default()
            }
            None => QString::default(),
        }
    }

    /// Says what became of the invitations. The event's uid.
    fn event_saved(self: Pin<&mut Self>, sent: Option<Sent>) -> QString {
        let Some(sent) = sent else { return QString::default() };
        send_queued(&sent);
        if let Some(why) = &sent.refusal {
            self.say(&tr!("MailApp", "Saved, but the invitation was not sent: %1", words::refusal(why)));
        } else if !sent.queued.is_empty() {
            self.say(&tr!("MailApp", "Invitation sent."));
        }
        QString::from(&sent.uid)
    }

    pub fn cancel_event(mut self: Pin<&mut Self>, uid: &QString, send_cancel: bool) {
        let sent = self.as_mut().write(|w| calendar::cancel(w, &uid.to_string(), send_cancel, &AppWords));
        let Some(sent) = sent.flatten() else { return };
        send_queued(&sent);
        if let Some(why) = &sent.refusal {
            self.say(&tr!("MailApp", "Cancelled, but the attendees were not told: %1", words::refusal(why)));
        }
    }

    pub fn remove_event(self: Pin<&mut Self>, uid: &QString) {
        self.write(|w| calendar::remove_local(w, &uid.to_string()));
    }

    pub fn reply_to_invitation(mut self: Pin<&mut Self>, message_id: i64, answer: &QString) {
        let status = match answer.to_string().as_str() {
            "accept" => PartStat::Accepted,
            "decline" => PartStat::Declined,
            _ => PartStat::Tentative,
        };
        let Some(sent) = self.as_mut().write(|w| calendar::answer(w, message_id, status, &AppWords)) else { return };
        send_queued(&sent);
        self.say(&match &sent.refusal {
            Some(why) => {
                let why = words::refusal(why);
                tr!("MailApp", "Saved in your calendar, but the answer was not sent: %1", why)
            }
            None => tr!("MailApp", "Answer sent."),
        });
    }

    pub fn add_invitation_to_calendar(mut self: Pin<&mut Self>, message_id: i64) {
        if self.as_mut().write(|w| calendar::add_from_message(w, message_id)).is_some() {
            self.say(&tr!("MailApp", "Added to the calendar."));
        }
    }

    pub fn add_structured_to_calendar(mut self: Pin<&mut Self>, message_id: i64, item: i32) -> QString {
        let found = session::read(|a| {
            let db = &a.mailbox.db;
            let Some(m) = search::detail(db, message_id)? else { return Ok(None) };
            // Only from a card that offers it: the same rule as the button.
            if !structured::actionable(db, &m)? {
                return Ok(None);
            }
            let mut items = structured::parse(&m.structured).into_iter();
            let event = usize::try_from(item).ok().and_then(|i| items.nth(i)).and_then(|item| {
                let line = |(l, v): &(structured::Label, String)| format!("{}: {v}", words::structured_label(*l));
                let description = item.fields.iter().map(line).collect::<Vec<_>>().join("\n");
                item.to_event("", words::structured_title(&item), description)
            });
            Ok(event.map(|e| (e, m.message_id)))
        });
        let Some((event, source)) = found else { return QString::default() };
        match self.as_mut().write(|w| calendar::add(w, event, &source)) {
            Some(uid) => {
                self.say(&tr!("MailApp", "Added to the calendar."));
                QString::from(&uid)
            }
            None => QString::default(),
        }
    }

    pub fn export_event(self: Pin<&mut Self>, uid: &QString, dest: &QUrl) -> bool {
        match session::read(|a| calendar::export_ics(&a.mailbox.db, &uid.to_string())) {
            Some(ics) => self.save_file(dest, ics.as_bytes()),
            None => {
                self.say(&tr!("MailApp", "Could not save the event."));
                false
            }
        }
    }

    pub fn suggested_event_file_name(&self, uid: &QString) -> QString {
        let e = session::read(|a| calendar::get(&a.mailbox.db, &uid.to_string()));
        let name = e.map(|e| e.ical.summary).unwrap_or_default();
        QString::from(&mail::export::safe_file_name(&name, &tr!("MailApp", "event"), "ics"))
    }

    pub fn describe_recurrence(&self, rrule: &QString) -> QString {
        QString::from(&words::rule(&rrule.to_string()))
    }

    pub fn attendee_policy(&self, attendees: &QString) -> Map {
        let line = attendees.to_string();
        let addrs: Vec<_> = parse_address_list(line.as_bytes())
            .iter()
            .map(|a| normalize_addr(&a.addr))
            .filter(|a| a.contains('@'))
            .collect();
        let ready = if addrs.is_empty() {
            None
        } else {
            session::read(|a| a.mailbox.readiness(addrs.iter().map(String::as_str), SendEncryption::Auto).map(Some))
        };
        match ready {
            Some(r) => map! {
                "encrypt": r.will_encrypt, "missing": strings(&r.missing_keys), "canSend": r.can_send(),
            },
            None => map! { "encrypt": false, "missing": strings(&addrs) },
        }
    }

    pub fn calendar_reminder_default(&self) -> i32 {
        let minutes = session::read(|a| Ok(Some(a.mailbox.config().get_int(config::CALENDAR_REMINDER)?)));
        minutes.and_then(|m| i32::try_from(m).ok()).unwrap_or(15)
    }

    pub fn format_day(&self, iso_date: &QString) -> QString {
        QString::from(&date(&iso_date.to_string()).map(locale::long_date).unwrap_or_default())
    }

    pub fn week_start(&self, iso_date: &QString) -> QString {
        let Some(d) = date(&iso_date.to_string()) else { return QString::default() };
        let back = (i32::from(d.weekday().to_monday_one_offset()) - ffi::first_day_of_week()).rem_euclid(7);
        QString::from(&add_days(d, -i64::from(back)).to_string())
    }

    pub fn calendar_grid(&self, first_day: &QString, days: i32) -> Map {
        let Some(first) = date(&first_day.to_string()) else { return Map::default() };
        session::read(|a| grid(a, first, days))
    }

    pub fn reschedule_event(
        self: Pin<&mut Self>,
        uid: &QString,
        day: &QString,
        start_min: i32,
        send_update: bool,
    ) -> QString {
        self.move_event(uid, send_update, |e| {
            let start = at_minute(date(&day.to_string())?, start_min.clamp(0, DAY_MINUTES - 1))?;
            Some((start, start + (e.end - e.start)))
        })
    }

    pub fn stretch_event(
        self: Pin<&mut Self>,
        uid: &QString,
        day: &QString,
        end_min: i32,
        send_update: bool,
    ) -> QString {
        self.move_event(uid, send_update, |e| Some((e.start, at_minute(date(&day.to_string())?, end_min)?)))
    }

    fn move_event(
        mut self: Pin<&mut Self>,
        uid: &QString,
        send_update: bool,
        to: impl FnOnce(&Event) -> Option<(i64, i64)>,
    ) -> QString {
        let uid = uid.to_string();
        let Some(e) = session::read(|a| calendar::get(&a.mailbox.db, &uid)) else { return QString::default() };
        let Some((start, end)) = to(&e) else { return QString::default() };
        let sent = self.as_mut().write(|w| calendar::reschedule(w, &uid, start, end, send_update, &AppWords));
        if sent == Some(None) {
            self.say(&tr!("MailApp", "This event cannot be moved here. Open it to change it."));
            return QString::default();
        }
        self.event_saved(sent.flatten())
    }
}

/// Without waiting for the next round.
fn send_queued(sent: &Sent) {
    if !sent.queued.is_empty()
        && let Some(Err(e)) = session::account(session::sync)
    {
        tracing::error!("sending: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::ToVariant;

    fn fields() -> Map {
        map! {
            "title": " Lunch ", "startDate": "2026-11-09", "startTime": "12:30", "endDate": "2026-11-09",
            "endTime": "13:15", "reminder": 10, "freq": "none",
            "attendees": "Ann <Ann@example.org>, me@example.org, ann@example.org, nobody",
        }
    }

    #[test]
    fn what_the_editor_holds() {
        let e = edited(&fields(), Event::default(), "me@example.org", true).unwrap();
        assert_eq!((e.summary.as_str(), e.end - e.start), ("Lunch", 45 * 60_000));
        assert_eq!(locale::local(e.start).to_string(), "2026-11-09T12:30:00");
        assert_eq!(e.reminder_minutes, Some(10));
        let guests: Vec<_> = e.attendees.iter().map(|a| (a.name.as_str(), a.addr.as_str(), a.rsvp)).collect();
        assert_eq!(guests, [("Ann", "ann@example.org", true)]);
    }

    #[test]
    fn whole_days_end_at_the_next_midnight() {
        let mut f = fields();
        for (k, v) in map! { "allDay": true, "endDate": "2026-11-10" }.iter() {
            f.insert_clone(k, v);
        }
        let e = edited(&f, Event::default(), "", true).unwrap();
        assert_eq!((date_utc(e.start).to_string(), e.end - e.start), ("2026-11-09".to_owned(), 2 * DAY_MS));
        assert_eq!(days_of(e.start, e.end, true).1.to_string(), "2026-11-10");
    }

    #[test]
    fn an_end_before_the_start() {
        let mut f = fields();
        f.insert(QString::from("endTime"), "11:00".variant());
        let e = edited(&f, Event::default(), "", true).unwrap();
        assert_eq!(e.end - e.start, 3_600_000);
    }

    #[test]
    fn answers_and_foreign_meetings_stay() {
        let ann = Attendee { addr: "ann@example.org".into(), partstat: PartStat::Accepted, ..Attendee::default() };
        let mut have = Event::default();
        have.ical.attendees.push(ann.clone());
        assert_eq!(edited(&fields(), have.clone(), "", true).unwrap().attendees[0].partstat, PartStat::Accepted);
        have.rrule = "FREQ=SECONDLY".into();
        let mut f = fields();
        f.insert(QString::from("freq"), "other".variant());
        let e = edited(&f, have, "", false).unwrap();
        assert_eq!((e.attendees.clone(), e.rrule.as_str()), (vec![ann], "FREQ=SECONDLY"));
    }

    #[test]
    fn rules() {
        let f = map! {
            "freq": "weekly", "interval": 2, "byDay": list([1, 3, 3, 9]), "ends": "count", "count": 5,
        };
        assert_eq!(rule_from(&f, false).unwrap(), "FREQ=WEEKLY;INTERVAL=2;COUNT=5;BYDAY=MO,WE");
        let f = map! { "freq": "daily", "ends": "until", "untilDate": "2026-12-31" };
        assert_eq!(rule_from(&f, true).unwrap(), "FREQ=DAILY;UNTIL=20261231T235959Z");
        assert_eq!(rule_from(&map! { "freq": "none" }, false).as_deref(), Some(""));
    }

    #[test]
    fn midnight_at_the_end_of_a_day() {
        let d = date("2026-11-09").unwrap();
        assert_eq!(at_minute(d, DAY_MINUTES), at_minute(add_days(d, 1), 0));
        assert_eq!(locale::local(at_minute(d, 615).unwrap()).to_string(), "2026-11-09T10:15:00");
    }
}
