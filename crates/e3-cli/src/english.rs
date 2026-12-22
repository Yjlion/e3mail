// SPDX-License-Identifier: MPL-2.0
//! What the engine leaves to the app to say (ADR 0030). The CLI says it in
//! English.

use e3core::engine::{Side, Status};
use e3core::mail::calendar::{self, Event};
use e3core::mail::ical::{Freq, PartStat, Rule};
use e3core::mail::{self, Detail, Invite, InviteText, Words, policy, securejoin, zones};
use e3core::util::time::{add_days, civil_in, date_utc};
use jiff::Timestamp;
use jiff::civil::Weekday;

/// "2026-12-22T10:00:00Z".
pub fn iso(ms: i64) -> String {
    Timestamp::from_second(ms.div_euclid(1000)).unwrap_or_default().to_string()
}

pub fn refusal(r: &policy::Refusal) -> String {
    use policy::Refusal::*;
    match r {
        NoRecipient => "there is no recipient".into(),
        NoKey(who) => format!("no key for {}, so it cannot be encrypted", who.join(", ")),
        RequiredNoKey(who) => format!("the settings require encryption, and there is no key for {}", who.join(", ")),
        Required => "the settings require encryption".into(),
    }
}

fn mail_error(e: &mail::Error) -> String {
    match e {
        mail::Error::Refused(r) => refusal(r),
        mail::Error::Calendar(calendar::Refusal::NotAnswerable) => "this invitation cannot be answered".into(),
        mail::Error::Calendar(calendar::Refusal::NotAddable) => "this invitation cannot be added".into(),
        mail::Error::Calendar(calendar::Refusal::Outdated) => {
            "a newer version of this invitation is in the calendar".into()
        }
        mail::Error::Join(securejoin::Refusal::OwnCode) => "this is the account's own code".into(),
        mail::Error::Join(securejoin::Refusal::Blocked(addr)) => format!("{addr} is blocked"),
        e => e.to_string(),
    }
}

pub fn error(e: &anyhow::Error) -> String {
    e.downcast_ref().map_or_else(|| format!("{e:#}"), mail_error)
}

/// How an account's connection stands, and why.
pub fn status(s: &Status) -> (&'static str, String) {
    let server = |side: &Side| if *side == Side::Smtp { "outgoing" } else { "incoming" };
    match s {
        Status::Online => ("online", String::new()),
        Status::Offline(why) => ("offline", why.as_ref().map(ToString::to_string).unwrap_or_default()),
        Status::SignIn { side, reason } => ("sign-in", format!("{} server: {reason}", server(side))),
        Status::Certificate { side, info } => ("certificate", format!("{} server: {info}", server(side))),
    }
}

fn plural(n: i32, one: &str) -> String {
    if n == 1 { one.to_owned() } else { format!("{n} {one}s") }
}

fn weekday(d: Weekday) -> &'static str {
    match d {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    }
}

fn repeats(r: &Rule) -> String {
    let unit = match r.freq {
        Freq::Daily => "day",
        Freq::Weekly => "week",
        Freq::Monthly => "month",
        Freq::Yearly => "year",
    };
    let mut out = format!("every {}", plural(r.interval, unit));
    if !r.by_day.is_empty() {
        let days: Vec<_> = r.by_day.iter().map(|d| weekday(*d)).collect();
        out += &format!(" on {}", days.join(", "));
    }
    if r.count > 0 {
        out += &format!(", {}", if r.count == 1 { "once".into() } else { format!("{} times", r.count) });
    } else if let Some(until) = r.until {
        out += &format!(", until {}", civil_in(until, &zones::here()).strftime("%-d %B %Y"));
    }
    out
}

/// In the event's own zone, and saying so: whoever reads it may be elsewhere.
fn when(e: &Event) -> String {
    const DAY: &str = "%A, %-d %B %Y";
    if e.all_day {
        let (first, last) = (date_utc(e.start), add_days(date_utc(e.end), -1));
        let first_day = first.strftime(DAY);
        return if last <= first { first_day.to_string() } else { format!("{first_day} – {}", last.strftime(DAY)) };
    }
    let zone = e.zone();
    let at = |ms: i64| Timestamp::from_millisecond(ms).unwrap_or_default().to_zoned_datetime(zone.clone());
    let (from, to) = (at(e.start), at(e.end));
    let start = from.strftime("%A, %-d %B %Y, %H:%M");
    match () {
        () if to <= from => format!("{start} {}", from.strftime("%Z")),
        () if to.date() == from.date() => format!("{start} – {}", to.strftime("%H:%M %Z")),
        () => format!("{start} – {}", to.strftime("%A, %-d %B %Y, %H:%M %Z")),
    }
}

pub struct English;

impl Words for English {
    fn attribution(&self, m: &Detail) -> String {
        let who = if m.from.name.is_empty() { &m.from.addr } else { &m.from.name };
        format!("On {}, {who} wrote:", civil_in(m.date, &zones::here()).strftime("%-d %B %Y at %H:%M"))
    }

    fn forwarded(&self, m: &Detail) -> String {
        let to: Vec<String> = m.to.iter().map(ToString::to_string).collect();
        format!(
            "---------- Forwarded message ----------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}",
            m.from,
            civil_in(m.date, &zones::here()).strftime("%-d %B %Y at %H:%M"),
            m.subject,
            to.join(", ")
        )
    }

    fn invite(&self, kind: Invite<'_>, e: &Event) -> InviteText {
        let what = &e.summary;
        let organizer = e.organizer.as_ref().map_or("", |o| if o.name.is_empty() { &o.addr } else { &o.name });
        let (subject, opening) = match kind {
            Invite::New => ("Invitation", format!("{organizer} invites you to “{what}”.")),
            Invite::Changed => {
                ("Updated invitation", format!("{organizer} has changed “{what}”. Here are the new details."))
            }
            Invite::Cancelled => ("Cancelled", format!("{organizer} has cancelled “{what}”.")),
            Invite::Answer { who, status } => {
                let (subject, did) = match status {
                    PartStat::Accepted => ("Accepted", "accepted"),
                    PartStat::Tentative => ("Tentative", "tentatively accepted"),
                    PartStat::Declined => ("Declined", "declined"),
                    PartStat::NeedsAction => ("Not answered", "not answered"),
                };
                (subject, format!("{who} has {did} the invitation to “{what}”."))
            }
        };
        let mut facts = vec![format!("When: {}", when(e))];
        if !e.rrule.is_empty() {
            let rule = e.rule().map_or_else(|| e.rrule.clone(), |r| repeats(&r));
            facts.push(format!("Repeats: {rule}"));
        }
        if !e.location.is_empty() {
            facts.push(format!("Where: {}", e.location));
        }
        if !e.url.is_empty() {
            facts.push(format!("Link: {}", e.url));
        }
        let guests: Vec<_> = e.attendees.iter().map(|a| if a.name.is_empty() { &*a.addr } else { &*a.name }).collect();
        if !guests.is_empty() {
            facts.push(format!("Who: {}", guests.join(", ")));
        }
        InviteText { subject: format!("{subject}: {what}"), opening, facts }
    }
}

#[cfg(test)]
mod tests {
    use e3core::mail::ical;

    use super::*;

    #[test]
    fn events_in_words() {
        let ics = |lines: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Lunch\r\n{lines}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            Event::from(ical::parse(ics.as_bytes(), "").unwrap().events.remove(0))
        };
        let berlin = "DTSTART;TZID=Europe/Berlin:20270503T120000\r\nDTEND;TZID=Europe/Berlin:";
        assert_eq!(when(&ics(&format!("{berlin}20270503T130000"))), "Monday, 3 May 2027, 12:00 – 13:00 CEST");
        assert_eq!(
            when(&ics(&format!("{berlin}20270504T010000"))),
            "Monday, 3 May 2027, 12:00 – Tuesday, 4 May 2027, 01:00 CEST"
        );
        let days = |end: &str| ics(&format!("DTSTART;VALUE=DATE:20270503\r\nDTEND;VALUE=DATE:{end}"));
        assert_eq!(when(&days("20270504")), "Monday, 3 May 2027");
        assert_eq!(when(&days("20270505")), "Monday, 3 May 2027 – Tuesday, 4 May 2027");
        let rule = |r: &str| repeats(&Rule::parse(r).unwrap());
        assert_eq!(rule("FREQ=DAILY"), "every day");
        assert_eq!(rule("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,FR;COUNT=5"), "every 2 weeks on Monday, Friday, 5 times");
        let e = ics(&format!("{berlin}20270503T130000\r\nLOCATION:Café\r\nRRULE:FREQ=YEARLY"));
        let text = English.invite(Invite::Answer { who: "Bob", status: PartStat::Tentative }, &e);
        assert_eq!(text.subject, "Tentative: Lunch");
        assert_eq!(text.opening, "Bob has tentatively accepted the invitation to “Lunch”.");
        assert_eq!(text.facts[1..], ["Repeats: every year", "Where: Café"]);
    }

    #[test]
    fn times() {
        assert_eq!(iso(1_800_000_000_999), "2027-01-15T08:00:00Z");
    }
}
