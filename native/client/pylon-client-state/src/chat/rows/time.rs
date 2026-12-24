//! Times and days as a chat writes them, in the zone given.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

/// How the hours of a day are counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum HourFormat {
    /// `9:41 AM`
    #[default]
    H12,
    /// `09:41`
    H24,
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `None` for a time no calendar here reaches.
pub(crate) fn local(ms: u64, zone: &TimeZone) -> Option<DateTime> {
    let timestamp = Timestamp::from_millisecond(i64::try_from(ms).ok()?).ok()?;
    Some(zone.to_datetime(timestamp))
}

pub(crate) fn hour_minute(at: DateTime, hours: HourFormat) -> String {
    let (hour, minute) = (at.hour(), at.minute());
    match hours {
        HourFormat::H24 => format!("{hour:02}:{minute:02}"),
        HourFormat::H12 => {
            let half = if hour < 12 { "AM" } else { "PM" };
            let hour = if hour % 12 == 0 { 12 } else { hour % 12 };
            format!("{hour}:{minute:02} {half}")
        }
    }
}

fn month(date: Date) -> &'static str {
    usize::try_from(date.month() - 1)
        .ok()
        .and_then(|m| MONTHS.get(m))
        .copied()
        .unwrap_or("")
}

/// `December 10, 2026`
pub(crate) fn long_date(date: Date) -> String {
    format!("{} {}, {}", month(date), date.day(), date.year())
}

/// `Dec 23, 2:14 PM`, or `Dec 23, 14:14`
pub(crate) fn short_date_time(at: DateTime, hours: HourFormat) -> String {
    let month: String = month(at.date()).chars().take(3).collect();
    format!("{month} {}, {}", at.day(), hour_minute(at, hours))
}

/// A day line's text.
pub(super) fn day_label(date: Date, today: Option<Date>) -> String {
    if today == Some(date) {
        "Today".to_owned()
    } else if today.and_then(|t| t.yesterday().ok()) == Some(date) {
        "Yesterday".to_owned()
    } else {
        long_date(date)
    }
}
