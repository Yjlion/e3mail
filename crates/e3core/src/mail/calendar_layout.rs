// SPDX-License-Identifier: MPL-2.0
//! Where events sit in a week or a day drawn as a grid of hours (ADR 0025,
//! amendment 2026-11-10). It only places: it knows no event beyond when it
//! starts and ends.
//!
//! A day is drawn as 24 rows of the clock in the reader's zone, also on the
//! two days a year that last 23 or 25 hours: an event sits at the time its
//! clock shows.

use std::cmp::Reverse;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;

use crate::util::time::{DAY_MS, add_days, civil_in, date_utc};

/// The shortest a block is drawn, in minutes, and so the least two blocks
/// must be apart to share a column.
pub const MIN_DRAWN: i32 = 20;
pub const DAY_MINUTES: i32 = 24 * 60;

#[derive(Debug, Clone, Copy)]
pub struct Item {
    pub start: i64,
    /// Exclusive.
    pub end: i64,
    /// The dates are then those of `start` and `end` in UTC.
    pub all_day: bool,
}

/// A timed event's part on one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// Index into the items given.
    pub item: usize,
    /// Minutes of the clock from the day's midnight.
    pub start_min: i32,
    /// 1440 when it runs to midnight.
    pub end_min: i32,
    /// Among the blocks it overlaps.
    pub column: usize,
    /// How many columns that group needs.
    pub columns: usize,
    /// It began on an earlier day.
    pub before: bool,
    /// It goes on into the next day.
    pub after: bool,
}

impl Block {
    /// Never shorter than MIN_DRAWN, and never past midnight: a late short
    /// event is moved up rather than cut off.
    fn drawn(&self) -> (i32, i32) {
        let start = self.start_min.min(DAY_MINUTES - MIN_DRAWN);
        (start, self.end_min.max(start + MIN_DRAWN))
    }
}

/// An all-day event, or one lasting a day or more: a bar above the hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    pub item: usize,
    /// Index into the days shown.
    pub first_day: usize,
    pub days: usize,
    /// Its row in the band.
    pub lane: usize,
    pub before: bool,
    pub after: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    pub date: Date,
    /// By start, then the longer first.
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Layout {
    pub days: Vec<Day>,
    /// By first day, then the longer first.
    pub bars: Vec<Bar>,
    /// Rows the band needs.
    pub lanes: usize,
}

pub fn layout(items: &[Item], first: Date, day_count: usize, zone: &TimeZone) -> Layout {
    let mut days: Vec<Day> =
        (0..day_count).map(|i| Day { date: add_days(first, i as i64), blocks: Vec::new() }).collect();
    let Some(last) = days.last().map(|d| d.date) else { return Layout::default() };
    let index_of = |d: Date| (d - first).get_days() as usize;
    let mut bars = Vec::new();

    for (item, it) in items.iter().enumerate() {
        let end = it.end.max(it.start);
        let (s, t) = (civil_in(it.start, zone), civil_in(end, zone));
        // The first and last day it touches. An end at midnight belongs to
        // the day before.
        let (from, to) = if it.all_day {
            (date_utc(it.start), date_utc((end - 1).max(it.start)))
        } else if t > s && t.time() == Time::midnight() {
            (s.date(), add_days(t.date(), -1))
        } else {
            (s.date(), t.date())
        };
        let to = to.max(from);
        if to < first || from > last {
            continue;
        }
        let (shown_from, shown_to) = (from.max(first), to.min(last));
        if it.all_day || end - it.start >= DAY_MS {
            bars.push(Bar {
                item,
                first_day: index_of(shown_from),
                days: index_of(shown_to) - index_of(shown_from) + 1,
                lane: 0,
                before: from < first,
                after: to > last,
            });
            continue;
        }
        for day in &mut days[index_of(shown_from)..=index_of(shown_to)] {
            let (before, after) = (day.date > from, day.date < to);
            let start_min = if before { 0 } else { minute_of(s.time(), false) };
            let mut end_min = if after || t.date() > day.date { DAY_MINUTES } else { minute_of(t.time(), true) };
            // The hour the clocks repeat: an event may end at an earlier
            // clock time than it began. It is drawn as long as it lasts.
            if !before && !after && end_min < start_min {
                end_min = start_min + ((end - it.start + 59_999) / 60_000) as i32;
            }
            let end_min = end_min.clamp(start_min, DAY_MINUTES);
            day.blocks.push(Block { item, start_min, end_min, column: 0, columns: 1, before, after });
        }
    }

    for day in &mut days {
        pack(&mut day.blocks);
    }
    // Each bar in the first lane free there.
    bars.sort_by_key(|b| (b.first_day, Reverse(b.days)));
    let mut lane_ends: Vec<usize> = Vec::new();
    for bar in &mut bars {
        bar.lane = take_free(&mut lane_ends, bar.first_day, bar.first_day + bar.days);
    }
    Layout { days, bars, lanes: lane_ends.len() }
}

/// Blocks that overlap, directly or through others, share a column count;
/// each takes the first column that is free when it starts.
fn pack(blocks: &mut [Block]) {
    blocks.sort_by_key(|b| (b.start_min, Reverse(b.end_min)));
    let mut ends: Vec<i32> = Vec::new(); // where each column of the group ends
    let mut group = 0;
    for i in 0..blocks.len() {
        let (start, end) = blocks[i].drawn();
        if ends.iter().all(|e| *e <= start) {
            blocks[group..i].iter_mut().for_each(|b| b.columns = ends.len());
            ends.clear();
            group = i;
        }
        blocks[i].column = take_free(&mut ends, start, end);
    }
    blocks[group..].iter_mut().for_each(|b| b.columns = ends.len());
}

/// The first row free from `start`, now taken until `end`.
fn take_free<T: PartialOrd>(ends: &mut Vec<T>, start: T, end: T) -> usize {
    match ends.iter().position(|e| *e <= start) {
        Some(i) => {
            ends[i] = end;
            i
        }
        None => {
            ends.push(end);
            ends.len() - 1
        }
    }
}

fn minute_of(t: Time, round_up: bool) -> i32 {
    let partial = round_up && (t.second() > 0 || t.subsec_nanosecond() > 0);
    i32::from(t.hour()) * 60 + i32::from(t.minute()) + i32::from(partial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::time::{midnight_utc, ms_in, ms_utc};
    use jiff::civil::date;

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn berlin() -> TimeZone {
        zone("Europe/Berlin")
    }

    /// A Monday, in a week without a clock change.
    fn day(offset: i64) -> Date {
        add_days(date(2026, 11, 9), offset)
    }

    fn at(from: (Date, i8, i8), to: (Date, i8, i8)) -> Item {
        let ms = |(d, h, m): (Date, i8, i8)| ms_in(d.at(h, m, 0, 0), &berlin()).unwrap();
        Item { start: ms(from), end: ms(to), all_day: false }
    }

    fn on(d: Date, from: (i8, i8), to: (i8, i8)) -> Item {
        at((d, from.0, from.1), (d, to.0, to.1))
    }

    /// Both days included.
    fn all_day(first: Date, last: Date) -> Item {
        Item { start: midnight_utc(first), end: midnight_utc(add_days(last, 1)), all_day: true }
    }

    fn week(items: &[Item]) -> Layout {
        layout(items, day(0), 7, &berlin())
    }

    fn block(l: &Layout, day: usize, item: usize) -> Block {
        *l.days[day].blocks.iter().find(|b| b.item == item).unwrap()
    }

    fn bar(l: &Layout, item: usize) -> Bar {
        *l.bars.iter().find(|b| b.item == item).unwrap()
    }

    /// (column, columns) of each item, on the first day.
    fn columns(items: &[Item]) -> Vec<(usize, usize)> {
        let l = week(items);
        (0..items.len()).map(|i| block(&l, 0, i)).map(|b| (b.column, b.columns)).collect()
    }

    #[test]
    fn a_day_of_its_own() {
        let l = week(&[on(day(1), (10, 0), (11, 30))]);
        assert_eq!((l.days[0].date, l.days[6].date, l.days.len()), (day(0), day(6), 7));
        assert!(l.days[0].blocks.is_empty() && l.bars.is_empty() && l.lanes == 0);
        let expected =
            Block { item: 0, start_min: 600, end_min: 690, column: 0, columns: 1, before: false, after: false };
        assert_eq!(l.days[1].blocks, [expected]);
    }

    #[test]
    fn placed_in_the_readers_zone() {
        let noon = ms_utc(day(0).at(12, 0, 0, 0));
        let item = Item { start: noon, end: noon + 3_600_000, all_day: false };
        for (name, hour) in [("Europe/Berlin", 13), ("Asia/Tokyo", 21)] {
            assert_eq!(layout(&[item], day(0), 1, &zone(name)).days[0].blocks[0].start_min, hour * 60);
        }
        // 20:00 in New York on Monday is Tuesday in Berlin.
        let start = ms_in(day(0).at(20, 0, 0, 0), &zone("America/New_York")).unwrap();
        let l = week(&[Item { start, end: start + 3_600_000, all_day: false }]);
        assert!(l.days[0].blocks.is_empty());
        assert_eq!(l.days[1].blocks[0].start_min, 2 * 60);
    }

    #[test]
    fn overlaps_share_the_width() {
        let d = day(0);
        // Two at once are side by side; a third, later, has the day to itself.
        let two = [on(d, (10, 0), (11, 0)), on(d, (10, 30), (11, 30)), on(d, (14, 0), (15, 0))];
        assert_eq!(columns(&two), [(0, 2), (1, 2), (0, 1)]);
        // A overlaps B, B overlaps C, A and C do not: two columns do.
        let chain = [on(d, (9, 0), (10, 30)), on(d, (10, 0), (11, 30)), on(d, (11, 0), (12, 0))];
        assert_eq!(columns(&chain), [(0, 2), (1, 2), (0, 2)]);
        // The longer of two that start together comes first; the fourth
        // starts as the second ends, and takes its column.
        let four = [on(d, (9, 0), (12, 0)), on(d, (9, 0), (10, 0)), on(d, (9, 30), (10, 30)), on(d, (10, 0), (11, 0))];
        assert_eq!(columns(&four), [(0, 3), (1, 3), (2, 3), (1, 3)]);
        // Back to back is not an overlap.
        assert_eq!(columns(&[on(d, (9, 0), (10, 0)), on(d, (10, 0), (11, 0))]), [(0, 1), (0, 1)]);
    }

    /// Never drawn shorter than MIN_DRAWN, two short events ten minutes apart
    /// would be drawn over each other: they get a column each.
    #[test]
    fn short_events_do_not_cover_each_other() {
        let d = day(0);
        let short = [on(d, (9, 0), (9, 5)), on(d, (9, 10), (9, 15)), on(d, (9, 20), (9, 25))];
        assert_eq!(columns(&short), [(0, 2), (1, 2), (0, 2)]);
        let b = block(&week(&short), 0, 0);
        assert_eq!((b.start_min, b.end_min), (540, 545)); // still its own time
        // No length, and an end before the start, which is read as none.
        assert_eq!(columns(&[on(d, (12, 0), (12, 0)), on(d, (12, 10), (13, 0))])[0], (0, 2));
        let b = block(&week(&[on(d, (12, 0), (11, 0))]), 0, 0);
        assert_eq!((b.start_min, b.end_min), (720, 720));
        // Drawn from 23:40 to midnight, it overlaps the one until 23:50.
        let late = [on(d, (23, 50), (23, 55)), on(d, (23, 30), (23, 45))];
        assert_eq!(columns(&late)[0].1, 2);
        assert_eq!(block(&week(&late), 0, 0).start_min, 23 * 60 + 50);
    }

    #[test]
    fn across_midnight_and_until_it() {
        let l = week(&[at((day(0), 22, 0), (day(1), 1, 30)), at((day(3), 21, 0), (day(4), 0, 0))]);
        let parts = |b: Block| (b.start_min, b.end_min, b.before, b.after);
        assert_eq!(parts(block(&l, 0, 0)), (22 * 60, 1440, false, true));
        assert_eq!(parts(block(&l, 1, 0)), (0, 90, true, false));
        // Ending at midnight is ending that day.
        assert_eq!(parts(block(&l, 3, 1)), (21 * 60, 1440, false, false));
        assert!(l.days[4].blocks.is_empty() && l.bars.is_empty());
    }

    #[test]
    fn clipped_to_the_days_shown() {
        let l = week(&[
            at((day(-1), 23, 0), (day(0), 2, 0)),
            at((day(6), 23, 0), (day(7), 2, 0)),
            on(day(8), (9, 0), (10, 0)),
            on(day(-2), (9, 0), (10, 0)),
        ]);
        let first = l.days[0].blocks[0];
        assert_eq!((first.before, first.start_min, first.end_min), (true, 0, 120));
        let last = l.days[6].blocks[0];
        assert_eq!((last.after, last.end_min), (true, 1440));
        assert_eq!(l.days.iter().map(|d| d.blocks.len()).sum::<usize>(), 2);
    }

    #[test]
    fn whole_days_are_bars() {
        // One day; three days; one that began last week and ends next.
        let l = week(&[all_day(day(2), day(2)), all_day(day(3), day(5)), all_day(day(-3), day(9))]);
        assert!(l.days.iter().all(|d| d.blocks.is_empty()));
        let b =
            |item, first_day, days, lane, beyond| Bar { item, first_day, days, lane, before: beyond, after: beyond };
        assert_eq!(l.bars, [b(2, 0, 7, 0, true), b(0, 2, 1, 1, false), b(1, 3, 3, 1, false)]);
        assert_eq!(l.lanes, 2);

        let l =
            week(&[all_day(day(0), day(1)), all_day(day(1), day(2)), all_day(day(2), day(3)), all_day(day(0), day(0))]);
        assert_eq!([0, 1, 2, 3].map(|i| bar(&l, i).lane), [0, 1, 0, 1]);
        assert_eq!(l.lanes, 2);
    }

    /// The tenth is the tenth in Tokyo and in Los Angeles.
    #[test]
    fn a_whole_day_keeps_its_date() {
        let items = [all_day(day(1), day(1))];
        for name in ["Asia/Tokyo", "America/Los_Angeles", "Pacific/Kiritimati", "Europe/Berlin"] {
            let l = layout(&items, day(0), 7, &zone(name));
            assert_eq!((l.bars.len(), l.bars[0].first_day, l.bars[0].days), (1, 1, 1));
        }
        assert!(layout(&items, day(0), 1, &zone("America/Los_Angeles")).bars.is_empty());
        assert!(layout(&items, day(2), 1, &zone("Asia/Tokyo")).bars.is_empty());
    }

    /// A day long or longer is a bar, timed or not; a minute less is blocks.
    #[test]
    fn a_day_long_is_a_bar() {
        let l = week(&[
            at((day(0), 9, 0), (day(1), 9, 0)),
            at((day(3), 9, 0), (day(4), 8, 59)),
            at((day(1), 18, 0), (day(3), 0, 0)),
        ]);
        assert_eq!(l.bars.len(), 2);
        assert_eq!((bar(&l, 0).first_day, bar(&l, 0).days), (0, 2));
        assert_eq!((bar(&l, 2).first_day, bar(&l, 2).days), (1, 2)); // not into Thursday
        assert_eq!([0, 3, 4].map(|d: usize| l.days[d].blocks.len()), [0, 1, 1]);
    }

    #[test]
    fn the_days_the_clocks_change() {
        // 29 March 2026 in Berlin has no 02:00 to 03:00.
        let d = date(2026, 3, 29);
        let start = on(d, (1, 30), (1, 30)).start;
        let across = Item { start, end: start + 3_600_000, all_day: false };
        let l = layout(&[across, on(d, (9, 0), (10, 0))], d, 1, &berlin());
        assert_eq!((block(&l, 0, 0).start_min, block(&l, 0, 0).end_min), (90, 210)); // ends 03:30
        assert_eq!(block(&l, 0, 1).start_min, 540);
        // 25 October has it twice. From the first 02:30 to the second 02:15,
        // it ends at an earlier clock time than it began.
        let d = date(2026, 10, 25);
        let start = on(d, (0, 30), (0, 30)).start + 2 * 3_600_000;
        let item = Item { start, end: start + 45 * 60_000, all_day: false };
        let l = layout(&[item, on(d, (12, 0), (13, 0))], d, 1, &berlin());
        assert_eq!((block(&l, 0, 0).start_min, block(&l, 0, 0).end_min), (150, 195));
        assert_eq!((block(&l, 0, 1).start_min, block(&l, 0, 1).end_min), (720, 780));
    }

    #[test]
    fn nothing_to_show() {
        assert_eq!(layout(&[], day(0), 0, &berlin()), Layout::default());
        assert_eq!(week(&[]).days.len(), 7);
    }
}
