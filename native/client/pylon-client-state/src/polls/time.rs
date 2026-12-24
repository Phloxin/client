//! A poll's countdown and the times around it, as words. Every function takes the times it needs.

use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::chat::rows::HourFormat;
use crate::chat::rows::time::{hour_minute, local, long_date};

const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// With this much time left or less the countdown is a warning.
pub const ENDS_SOON_MS: u64 = 5 * MINUTE;

/// The shortest wait for the next words, a frame or two.
const SHORTEST_WAIT_MS: u64 = 20;

/// How long an open poll goes on, as its card says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeLeft {
    /// `Closes in 2 h 14 m`
    pub text: String,
    /// It is in its last minutes.
    pub ends_soon: bool,
}

/// The words at this many seconds left, and how many seconds their last unit is.
fn countdown(seconds: u64) -> (u64, String) {
    let pair = |a: u64, a_unit, b: u64, b_unit| match b {
        0 => format!("{a} {a_unit}"),
        b => format!("{a} {a_unit} {b} {b_unit}"),
    };
    if seconds >= 86_400 {
        (
            3600,
            pair(seconds / 86_400, "d", seconds % 86_400 / 3600, "h"),
        )
    } else if seconds >= 3600 {
        (60, pair(seconds / 3600, "h", seconds % 3600 / 60, "m"))
    } else if seconds >= 60 {
        (60, format!("{} m", seconds / 60))
    } else {
        (1, format!("{seconds} s"))
    }
}

/// `3 d 4 h`, `2 h 14 m`, `45 m`, `45 s`. Seconds are rounded up: `1 s` shows until the very end.
pub fn format_time_left(remaining_ms: u64) -> String {
    countdown(remaining_ms.div_ceil(SECOND)).1
}

pub fn time_left(remaining_ms: u64) -> TimeLeft {
    TimeLeft {
        text: format!("Closes in {}", format_time_left(remaining_ms)),
        ends_soon: remaining_ms <= ENDS_SOON_MS,
    }
}

/// How long until the countdown reads otherwise, turns into a warning or is over. `None` once it
/// is over.
pub fn next_change_ms(remaining_ms: u64) -> Option<u64> {
    if remaining_ms == 0 {
        return None;
    }
    let seconds = remaining_ms.div_ceil(SECOND);
    let (step, _) = countdown(seconds);
    // The words hold while the seconds, rounded up, are at or above the start of the last unit.
    let held = seconds / step * step;
    let until_words = remaining_ms - held.saturating_sub(1) * SECOND;
    let until_soon = remaining_ms
        .checked_sub(ENDS_SOON_MS)
        .filter(|&left| left > 0)
        .unwrap_or(u64::MAX);
    let next = until_words.min(until_soon).min(remaining_ms);
    Some(next.max(SHORTEST_WAIT_MS))
}

/// The day of a moment seen from today: `today`, `yesterday`, `tomorrow`, `on Friday` within the
/// coming week, else `on December 26, 2026`.
fn day_phrase(day: Date, today: Date) -> String {
    let days = today.until(day).map_or(i32::MAX, |span| span.get_days());
    match days {
        0 => "today".to_owned(),
        -1 => "yesterday".to_owned(),
        1 => "tomorrow".to_owned(),
        2..7 => format!("on {}", day.strftime("%A")),
        _ => format!("on {}", long_date(day)),
    }
}

/// The day and the time of day of a moment: `today`, `9:41 AM`.
pub fn day_and_time(
    at_ms: u64,
    now_ms: u64,
    zone: &TimeZone,
    hours: HourFormat,
) -> Option<(String, String)> {
    let (at, now) = (local(at_ms, zone)?, local(now_ms, zone)?);
    Some((day_phrase(at.date(), now.date()), hour_minute(at, hours)))
}

/// `1 vote`, `3 votes`
pub(crate) fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A duration in its closest round unit: `1 hour`, `24 hours`, `3 days`, `2 weeks`.
pub fn duration_words(ms: u64) -> String {
    let (n, unit) = if ms >= 7 * DAY && ms.is_multiple_of(7 * DAY) {
        (ms / (7 * DAY), "week")
    } else if ms > DAY && ms.is_multiple_of(DAY) {
        (ms / DAY, "day")
    } else if ms >= HOUR && ms.is_multiple_of(HOUR) {
        (ms / HOUR, "hour")
    } else if ms >= MINUTE {
        ((ms + MINUTE / 2) / MINUTE, "minute")
    } else {
        (((ms + SECOND / 2) / SECOND).max(1), "second")
    };
    plural(n, unit, &format!("{unit}s"))
}

/// The dialog's line under the durations, for a poll sent now.
pub fn closes_around_text(
    duration_ms: u64,
    now_ms: u64,
    zone: &TimeZone,
    hours: HourFormat,
) -> String {
    let after = duration_words(duration_ms);
    match day_and_time(now_ms.saturating_add(duration_ms), now_ms, zone, hours) {
        Some((day, time)) => {
            format!("Voting closes {after} after you send it, around {time} {day}.")
        }
        None => format!("Voting closes {after} after you send it."),
    }
}
