// SPDX-License-Identifier: MPL-2.0
//! Times are milliseconds since the epoch everywhere in the engine. A whole
//! day is its midnight in UTC, whatever zone the reader is in.

use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, civil};

pub const DAY_MS: i64 = 24 * 3600 * 1000;

/// The clock in `zone` at `ms`.
pub fn civil_in(ms: i64, zone: &TimeZone) -> civil::DateTime {
    zone.to_datetime(Timestamp::from_millisecond(ms).unwrap_or_default())
}

pub fn civil_utc(ms: i64) -> civil::DateTime {
    civil_in(ms, &TimeZone::UTC)
}

/// When the clock in `zone` shows `t`. A time the clocks skip moves on by as
/// much as they do; of two, the first.
pub fn ms_in(t: civil::DateTime, zone: &TimeZone) -> Option<i64> {
    Some(zone.to_ambiguous_timestamp(t).compatible().ok()?.as_millisecond())
}

pub fn ms_utc(t: civil::DateTime) -> i64 {
    Offset::UTC.to_timestamp(t).map_or(0, |t| t.as_millisecond())
}

pub fn midnight_utc(d: civil::Date) -> i64 {
    ms_utc(d.to_datetime(civil::Time::midnight()))
}

pub fn date_utc(ms: i64) -> civil::Date {
    civil_utc(ms).date()
}

/// `d` days later, staying within the years a date can have.
pub fn add_days(d: civil::Date, days: i64) -> civil::Date {
    d.saturating_add(jiff::Span::new().days(days.clamp(-3_000_000, 3_000_000)))
}
