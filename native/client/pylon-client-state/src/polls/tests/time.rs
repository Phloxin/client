use jiff::tz::TimeZone;

use super::super::time::*;
use crate::chat::rows::HourFormat;

const S: u64 = 1000;
const M: u64 = 60 * S;
const H: u64 = 60 * M;
const D: u64 = 24 * H;

/// 2026-12-12 16:12 at Greenwich, a Saturday.
const NOW: u64 = 1_797_091_920_000;

#[test]
fn the_countdown_reads_in_its_two_largest_units() {
    assert_eq!(format_time_left(3 * D + 4 * H + 20 * M), "3 d 4 h");
    assert_eq!(format_time_left(3 * D + 20 * M), "3 d");
    assert_eq!(format_time_left(2 * H + 14 * M + 30 * S), "2 h 14 m");
    assert_eq!(format_time_left(2 * H), "2 h");
    assert_eq!(format_time_left(45 * M + 59 * S), "45 m");
    assert_eq!(format_time_left(3 * M), "3 m");
    assert_eq!(format_time_left(45 * S), "45 s");
}

#[test]
fn seconds_round_up_so_that_the_last_one_shows_until_the_end() {
    assert_eq!(format_time_left(400), "1 s");
    assert_eq!(format_time_left(59_200), "1 m");
    assert_eq!(format_time_left(59_000), "59 s");
    assert_eq!(format_time_left(0), "0 s");
}

#[test]
fn the_countdown_warns_in_the_last_five_minutes() {
    let left = time_left(2 * H + 14 * M);
    assert_eq!(
        (left.text.as_str(), left.ends_soon),
        ("Closes in 2 h 14 m", false)
    );
    let left = time_left(3 * M);
    assert_eq!(
        (left.text.as_str(), left.ends_soon),
        ("Closes in 3 m", true)
    );
    assert!(time_left(ENDS_SOON_MS).ends_soon);
    assert!(!time_left(ENDS_SOON_MS + 1).ends_soon);
}

#[test]
fn the_next_change_is_when_the_words_change_and_not_a_moment_sooner() {
    for left in [
        45_300,
        59_200,
        61_000,
        2 * M + 14 * S,
        5 * M + 30 * S,
        50 * M + 1,
        H + 5,
        2 * H + 14 * M + 30 * S,
        3 * D + 4 * H + 20 * M,
    ] {
        let after = next_change_ms(left).unwrap();
        assert_ne!(time_left(left - after), time_left(left), "at {left}");
        assert_eq!(time_left(left - after + 1), time_left(left), "at {left}");
    }
}

#[test]
fn far_from_the_end_the_wait_is_as_long_as_the_words_hold() {
    assert_eq!(next_change_ms(3 * D + 4 * H + 20 * M), Some(20 * M + S));
    assert_eq!(next_change_ms(2 * H + 14 * M + 30 * S), Some(30 * S + S));
    assert!(next_change_ms(12 * S + 300).unwrap() <= S);
}

#[test]
fn the_end_itself_is_waited_for_and_nothing_after_it() {
    assert_eq!(next_change_ms(400), Some(400));
    assert_eq!(next_change_ms(0), None);
    assert!(next_change_ms(1).unwrap() >= 20);
}

#[test]
fn the_start_of_the_warning_is_waited_for() {
    assert_eq!(next_change_ms(ENDS_SOON_MS + 10 * S), Some(10 * S));
}

#[test]
fn a_day_is_named_from_today() {
    let day = |at: u64| {
        let named = day_and_time(at, NOW, &TimeZone::UTC, HourFormat::H24);
        named.unwrap().0
    };
    let midnight = NOW - 16 * H - 12 * M;
    assert_eq!(day(midnight + D - M), "today");
    assert_eq!(day(midnight - 15 * H), "yesterday");
    assert_eq!(day(midnight + D + H), "tomorrow");
    assert_eq!(day(midnight + 3 * D + H), "on Tuesday");
    assert_eq!(day(midnight + 6 * D + H), "on Friday");
    assert_eq!(day(midnight + 7 * D + H), "on December 19, 2026");
    assert_eq!(day(midnight + 14 * D + H), "on December 26, 2026");
    assert_eq!(day(midnight - 2 * D + H), "on December 10, 2026");
    // Across the end of a month.
    assert_eq!(day(midnight + 30 * D), "on January 11, 2027");
}

#[test]
fn a_duration_reads_in_its_round_unit() {
    assert_eq!(duration_words(H), "1 hour");
    assert_eq!(duration_words(24 * H), "24 hours");
    assert_eq!(duration_words(3 * D), "3 days");
    assert_eq!(duration_words(7 * D), "1 week");
    assert_eq!(duration_words(14 * D), "2 weeks");
    assert_eq!(duration_words(30 * D), "30 days");
    assert_eq!(duration_words(M), "1 minute");
    assert_eq!(duration_words(90 * M), "90 minutes");
}

#[test]
fn the_dialog_says_when_a_poll_sent_now_closes() {
    assert_eq!(
        closes_around_text(24 * H, NOW, &TimeZone::UTC, HourFormat::H12),
        "Voting closes 24 hours after you send it, around 4:12 PM tomorrow."
    );
}
