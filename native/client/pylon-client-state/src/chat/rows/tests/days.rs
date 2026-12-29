use std::collections::BTreeSet;

use jiff::tz::TimeZone;

use super::support::*;
use crate::chat::rows::{HourFormat, Row, RowContent, RowContext, RowId, build_rows};

fn day_labels(rows: &[Row]) -> Vec<&str> {
    rows.iter()
        .filter_map(|row| match &row.content {
            RowContent::Day(label) => Some(label.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_day_line_says_today_yesterday_or_the_date_of_the_local_day() {
    let chat = chat(vec![
        msg(1, ms("2026-12-10T12:00:00Z")),
        msg(2, ms("2026-12-22T03:00:00Z")),
        msg(3, ms("2026-12-22T16:00:00Z")),
        msg(4, ms("2026-12-23T11:00:00Z")),
    ]);
    let labels = |zone: &TimeZone| {
        let rows = build_rows(&chat, &chan(), &context(zone));
        day_labels(&rows).join(" / ")
    };
    // Where it is noon, 7 AM and 9 PM of the 23rd.
    assert_eq!(labels(&UTC), "December 10, 2026 / Yesterday / Today");
    assert_eq!(
        labels(&new_york()),
        "December 10, 2026 / December 21, 2026 / Yesterday / Today"
    );
    assert_eq!(labels(&tokyo()), "December 10, 2026 / Yesterday / Today");
    let rows = build_rows(&chat, &chan(), &context(&tokyo()));
    // 16:00 UTC of the 22nd is the 23rd in Tokyo.
    assert_eq!(shape(&rows)[3..6], ["Yesterday", "2 Shown", "Today"]);
}

#[test]
fn yesterday_is_the_day_before_also_over_a_new_year() {
    let chat = chat(vec![msg(1, ms("2026-12-31T12:00:00Z"))]);
    let context = RowContext {
        now_ms: ms("2027-01-01T00:00:00Z"),
        ..context(&UTC)
    };
    let rows = build_rows(&chat, &chan(), &context);
    assert_eq!(day_labels(&rows), ["Yesterday"]);
}

#[test]
fn a_day_that_comes_twice_as_the_clocks_go_back_over_midnight_has_two_ids() {
    // At 00:01 the clocks went back to 23:01 of the day before.
    let zone = zone("NST3:30NDT,M3.2.0/0:01,M11.1.0/0:01");
    let chat = chat(vec![
        msg(1, ms("2026-11-01T02:20:00Z")),
        msg(2, ms("2026-11-01T02:30:30Z")),
        msg(3, ms("2026-11-01T02:40:00Z")),
        msg(4, ms("2026-11-01T03:40:00Z")),
    ]);
    let rows = build_rows(&chat, &chan(), &context(&zone));
    assert_eq!(
        day_labels(&rows),
        [
            "October 31, 2026",
            "November 1, 2026",
            "October 31, 2026",
            "November 1, 2026"
        ]
    );
    let ids: BTreeSet<String> = rows.iter().map(|r| r.id.to_string()).collect();
    assert_eq!(ids.len(), rows.len());
}

#[test]
fn a_day_line_is_known_by_its_day_whatever_it_says() {
    let chat = chat(vec![msg(1, ms("2026-12-23T11:00:00Z"))]);
    let today = context(&UTC);
    let tomorrow = RowContext {
        now_ms: today.now_ms + 86_400_000,
        ..today
    };
    let (a, b) = (
        build_rows(&chat, &chan(), &today),
        build_rows(&chat, &chan(), &tomorrow),
    );
    assert!(matches!(a[1].id, RowId::Day { again: 0, .. }));
    assert_eq!(a[1].id, b[1].id);
    assert_eq!(
        (day_labels(&a), day_labels(&b)),
        (vec!["Today"], vec!["Yesterday"])
    );
}

#[test]
fn times_are_written_with_12_or_24_hours() {
    let times = [
        ("2026-12-10T00:05:00Z", "12:05 AM", "00:05"),
        ("2026-12-10T09:41:59Z", "9:41 AM", "09:41"),
        ("2026-12-10T12:00:00Z", "12:00 PM", "12:00"),
        ("2026-12-10T23:09:00Z", "11:09 PM", "23:09"),
    ];
    for (at, h12, h24) in times {
        let chat = chat(vec![msg(1, ms(at))]);
        for (hours, expected) in [(HourFormat::H12, h12), (HourFormat::H24, h24)] {
            let context = RowContext {
                hours,
                ..context(&UTC)
            };
            let rows = build_rows(&chat, &chan(), &context);
            let row = message_rows(&rows)[0];
            assert_eq!(row.time, expected);
            assert_eq!(row.full_time, format!("December 10, 2026 at {expected}"));
        }
    }
}

#[test]
fn a_message_without_a_time_has_no_day_line_and_no_time() {
    let rows = rows(vec![msg(1, 0)]);
    assert_eq!(shape(&rows), ["beginning", "1 Shown"]);
    assert_eq!(message_rows(&rows)[0].time, "");
    assert_eq!(message_rows(&rows)[0].full_time, "");
}
