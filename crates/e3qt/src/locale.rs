// SPDX-License-Identifier: MPL-2.0
//! Dates, times and sizes as the interface's language writes them. Qt has
//! most of it; what a skeleton is needed for comes from ICU4X.

use cxx_qt_lib::{QDate, QTime};
use e3core::mail::zones;
use e3core::util::time::{civil_in, date_utc};
use icu::calendar::Iso;
use icu::datetime::input::Date as IcuDate;
use icu::datetime::input::Time as IcuTime;
use icu::datetime::options::TimePrecision;
use icu::datetime::parts;
use icu::datetime::{DateTimeFormatter, DateTimeFormatterPreferences, NoCalendarFormatter, fieldsets};
use icu::locale::Locale;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use writeable::{Part, PartsWrite, Writeable};

use crate::shim::ffi;
use crate::value::strings;

fn q_date(d: Date) -> QDate {
    QDate::new(d.year().into(), d.month().into(), d.day().into())
}

fn q_time(t: Time) -> QTime {
    QTime::new(t.hour().into(), t.minute().into(), t.second().into(), 0)
}

/// On this device's clock.
pub fn local(ms: i64) -> DateTime {
    civil_in(ms, &zones::here())
}

pub fn today() -> Date {
    zones::here().to_datetime(Timestamp::now()).date()
}

pub fn long_date(d: Date) -> String {
    ffi::long_date(&q_date(d)).to_string()
}

pub fn short_date(d: Date) -> String {
    ffi::short_date(&q_date(d)).to_string()
}

pub fn short_time(t: Time) -> String {
    ffi::short_time(&q_time(t)).to_string()
}

pub fn short(t: DateTime) -> String {
    ffi::short_date_time(&q_date(t.date()), &q_time(t.time())).to_string()
}

pub fn long(t: DateTime) -> String {
    ffi::long_date_time(&q_date(t.date()), &q_time(t.time())).to_string()
}

/// A time, or an all-day event's date, which is UTC's.
pub fn when(ms: i64, all_day: bool) -> String {
    if all_day { long_date(date_utc(ms)) } else { short(local(ms)) }
}

pub fn data_size(bytes: i64) -> String {
    ffi::data_size(bytes).to_string()
}

pub fn day_name(d: jiff::civil::Weekday, brief: bool) -> String {
    ffi::day_name(d.to_monday_one_offset().into(), brief).to_string()
}

pub fn separated_list(items: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    ffi::separated_list(&strings(items)).to_string()
}

/// The time today, the day this year, the date before that.
pub fn list_date(ms: i64) -> String {
    let (t, today) = (local(ms), today());
    match () {
        () if t.date() == today => short_time(t.time()),
        () if t.year() == today.year() => month_day(t.date()),
        () => short_date(t.date()),
    }
}

fn here() -> Locale {
    let name = ffi::locale_name().to_string().replace('_', "-");
    name.parse().unwrap_or(icu::locale::locale!("en-US"))
}

fn iso(d: Date) -> IcuDate<Iso> {
    let (month, day) = (d.month().unsigned_abs(), d.day().unsigned_abs());
    IcuDate::try_new_iso(d.year().into(), month, day).expect("jiff's dates are valid")
}

/// "6 Oct", "10月6日".
pub fn month_day(d: Date) -> String {
    match DateTimeFormatter::try_new(here().into(), fieldsets::MD::medium()) {
        Ok(f) => f.format(&iso(d)).to_string(),
        Err(_) => short_date(d),
    }
}

/// The hour alone, in the locale's own cycle: "9 AM", "09", "15 Uhr".
pub fn hour(h: i8) -> String {
    hour_in(here(), h).unwrap_or_else(|| short_time(Time::constant(h, 0, 0, 0)))
}

fn hour_in(locale: Locale, h: i8) -> Option<String> {
    let fields = fieldsets::T::medium().with_time_precision(TimePrecision::Hour);
    let time = IcuTime::try_new(h.unsigned_abs(), 0, 0, 0).ok()?;
    Some(NoCalendarFormatter::try_new(locale.into(), fields).ok()?.format(&time).to_string())
}

/// "9–15 November 2026". `brief`, for a phone's width: "9–15 Nov 2026", and
/// "Mon, 9 Nov 2026" for a single day.
pub fn date_range(first: Date, last: Date, brief: bool) -> String {
    range_in(&here(), first, last, brief).unwrap_or_else(|| format!("{} – {}", long_date(first), long_date(last)))
}

fn range_in(locale: &Locale, first: Date, last: Date, brief: bool) -> Option<String> {
    let preferences = DateTimeFormatterPreferences::from(locale);
    if first == last && brief {
        let f = DateTimeFormatter::try_new(preferences, fieldsets::YMDE::medium()).ok()?;
        return Some(f.format(&iso(first)).to_string());
    }
    let length = if brief { fieldsets::YMD::medium() } else { fieldsets::YMD::long() };
    let f = DateTimeFormatter::try_new(preferences, length).ok()?;
    let (from, to) = (f.format(&iso(first)), f.format(&iso(last)));
    if first == last {
        return Some(from.to_string());
    }
    // ICU4X has a DateRangeFormatter, but in most languages (2.4) it does
    // not have the names of the months that its own patterns ask for. So
    // what the two dates have in common is written once, here.
    let differ: &[Part] = match () {
        () if first.year() != last.year() => &[],
        () if first.month() != last.month() => &[parts::DAY, parts::MONTH],
        () => &[parts::DAY],
    };
    let dash = match (locale.id.language.as_str(), differ) {
        ("ja", _) => "～",
        (_, [_]) => "–",
        _ => " – ",
    };
    let ((before, from, _), (_, to, after)) = (around(&from, differ)?, around(&to, differ)?);
    Some(format!("{before}{from}{dash}{to}{after}"))
}

/// A date cut around the smallest piece with all of these parts, or whole
/// for none. A mark that belongs to the last one ("9.", "9日") stays with it.
fn around(date: &impl Writeable, wanted: &[Part]) -> Option<(String, String, String)> {
    let mut cut = Cut { text: String::new(), wanted, found: Vec::new() };
    date.write_to_parts(&mut cut).ok()?;
    let Cut { mut text, found, .. } = cut;
    if wanted.is_empty() {
        return Some((String::new(), text, String::new()));
    }
    if found.len() != wanted.len() {
        return None;
    }
    let start = found.iter().map(|r| r.start).min()?;
    let end = found.iter().map(|r| r.end).max()?;
    let own = |c: char| c == '.' || c.is_alphabetic();
    let end = end + text[end..].find(|c| !own(c)).unwrap_or(text.len() - end);
    let after = text.split_off(end);
    let middle = text.split_off(start);
    Some((text, middle, after))
}

struct Cut<'a> {
    text: String,
    wanted: &'a [Part],
    found: Vec<std::ops::Range<usize>>,
}

impl std::fmt::Write for Cut<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.text.push_str(s);
        Ok(())
    }
}

impl PartsWrite for Cut<'_> {
    type SubPartsWrite = Self;

    fn with_part(&mut self, part: Part, mut f: impl FnMut(&mut Self) -> std::fmt::Result) -> std::fmt::Result {
        let start = self.text.len();
        f(self)?;
        if self.wanted.contains(&part) {
            self.found.push(start..self.text.len());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    fn range(locale: &str, first: Date, last: Date, brief: bool) -> String {
        range_in(&locale.parse().unwrap(), first, last, brief).unwrap()
    }

    #[test]
    fn a_week() {
        let week = |l, brief| range(l, date(2026, 11, 9), date(2026, 11, 15), brief);
        assert_eq!(week("en-GB", false), "9–15 November 2026");
        assert_eq!(week("en-US", false), "November 9–15, 2026");
        assert_eq!(week("de-DE", false), "9.–15. November 2026");
        assert_eq!(week("fr", false), "9–15 novembre 2026");
        assert_eq!(week("pl", false), "9–15 listopada 2026");
        assert_eq!(week("es", false), "9–15 de noviembre de 2026");
        assert_eq!(week("ja-JP", false), "2026年11月9日～15日");
        assert_eq!(week("zh-CN", false), "2026年11月9日–15日");
        assert_eq!(week("en-GB", true), "9–15 Nov 2026");
        assert_eq!(week("de-DE", true), "09.–15.11.2026");
        for l in ["ar", "he", "ru", "yi"] {
            assert_eq!(week(l, false).matches("2026").count(), 1, "{}", week(l, false));
        }
    }

    #[test]
    fn across_months_and_years() {
        let months = |l| range(l, date(2026, 11, 30), date(2026, 12, 6), false);
        assert_eq!(months("en-GB"), "30 November – 6 December 2026");
        assert_eq!(months("en-US"), "November 30 – December 6, 2026");
        assert_eq!(months("de"), "30. November – 6. Dezember 2026");
        assert_eq!(months("es"), "30 de noviembre – 6 de diciembre de 2026");
        assert_eq!(months("ja"), "2026年11月30日～12月6日");
        let years = |l| range(l, date(2026, 12, 28), date(2027, 1, 3), true);
        assert_eq!(years("en-GB"), "28 Dec 2026 – 3 Jan 2027");
        assert_eq!(years("en-US"), "Dec 28, 2026 – Jan 3, 2027");
    }

    #[test]
    fn one_day() {
        let one = |brief| range("en-GB", date(2026, 11, 9), date(2026, 11, 9), brief);
        assert_eq!((one(false).as_str(), one(true).as_str()), ("9 November 2026", "Mon, 9 Nov 2026"));
    }

    #[test]
    fn hours() {
        let hour = |l: &str, h| hour_in(l.parse().unwrap(), h).unwrap().replace('\u{202f}', " ");
        assert_eq!((hour("en-US", 9), hour("en-US", 15)), ("9 AM".into(), "3 PM".into()));
        assert_eq!((hour("en-GB", 9), hour("de-DE", 15)), ("09".into(), "15 Uhr".into()));
        assert_eq!(hour("ja-JP", 9), "9時");
    }
}
