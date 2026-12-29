use pylon_chat_api::{Message, MessageKind};

use super::support::*;
use crate::chat::rows::{GROUP_WINDOW_MS, Header, RowContext, build_rows};

const NOON: &str = "2026-12-10T12:00:00Z";

/// How the second of two messages, `gap` apart, is headed.
fn second(gap: u64, change: impl Fn(&mut Message, &mut Message)) -> Header {
    let at = ms(NOON);
    let (mut first, mut second) = (msg(1, at), msg(2, at + gap));
    change(&mut first, &mut second);
    let rows = rows(vec![first, second]);
    message_rows(&rows)[1].header
}

#[test]
fn messages_of_one_author_less_than_seven_minutes_apart_share_a_header() {
    assert_eq!(GROUP_WINDOW_MS, 420_000);
    assert_eq!(second(0, |_, _| {}), Header::Grouped);
    assert_eq!(second(419_999, |_, _| {}), Header::Grouped);
    assert_eq!(second(420_000, |_, _| {}), Header::Shown);
    assert_eq!(second(420_001, |_, _| {}), Header::Shown);
}

#[test]
fn the_seven_minutes_count_from_the_message_above_not_from_the_header() {
    let at = ms(NOON);
    let rows = rows((0..4).map(|n| msg(n + 1, at + n * 400_000)).collect());
    let headers: Vec<Header> = message_rows(&rows).iter().map(|m| m.header).collect();
    assert_eq!(
        headers,
        [
            Header::Shown,
            Header::Grouped,
            Header::Grouped,
            Header::Grouped
        ]
    );
}

#[test]
fn another_author_starts_a_group() {
    assert_eq!(second(1000, |_, b| b.author_id = client(3)), Header::Shown);
}

#[test]
fn a_reply_starts_a_group_and_the_next_message_joins_it() {
    assert_eq!(
        second(1000, |_, b| b.reply = Some(quote(1, "x"))),
        Header::Shown
    );
    assert_eq!(
        second(1000, |a, _| a.reply = Some(quote(9, "x"))),
        Header::Grouped
    );
}

#[test]
fn call_rows_have_no_header_and_break_the_group() {
    for kind in [MessageKind::CallStarted, MessageKind::CallEnded] {
        assert_eq!(second(1000, |_, b| b.kind = kind), Header::Without);
        assert_eq!(second(1000, |a, _| a.kind = kind), Header::Shown);
    }
}

#[test]
fn activity_rows_always_keep_their_header_and_break_grouping() {
    assert_eq!(
        second(1000, |_, b| b.kind = MessageKind::Activity),
        Header::Shown
    );
    assert_eq!(
        second(1000, |a, _| a.kind = MessageKind::Activity),
        Header::Shown
    );
}

#[test]
fn pokes_polls_and_unknown_kinds_are_headed_and_grouped_like_any_message() {
    for kind in [
        MessageKind::Poke,
        MessageKind::Interactable,
        MessageKind::Unknown,
    ] {
        assert_eq!(second(1000, |_, b| b.kind = kind), Header::Grouped);
        assert_eq!(second(1000, |a, _| a.kind = kind), Header::Grouped);
        assert_eq!(second(GROUP_WINDOW_MS, |_, b| b.kind = kind), Header::Shown);
        let of_another = |_: &mut Message, b: &mut Message| {
            b.kind = kind;
            b.author_id = client(3);
        };
        assert_eq!(second(1000, of_another), Header::Shown);
    }
}

#[test]
fn the_new_line_starts_a_group() {
    let at = ms(NOON);
    let messages = (1..=3).map(|n| msg(n, at + n)).collect();
    let chat = chat_read_to(Some(1), messages, true);
    let rows = build_rows(&chat, &chan(), &context(&UTC));
    assert_eq!(
        shape(&rows),
        [
            "beginning",
            "December 10, 2026",
            "1 Shown",
            "new",
            "2 Shown",
            "3 Grouped"
        ]
    );
}

#[test]
fn local_midnight_starts_a_group_where_utc_midnight_does_not() {
    let zone = new_york();
    let context = context(&zone);
    // 23:59 and 00:01 in New York.
    let over = [ms("2026-12-11T04:59:00Z"), ms("2026-12-11T05:01:00Z")];
    let list = build_rows(
        &chat(vec![msg(1, over[0]), msg(2, over[1])]),
        &chan(),
        &context,
    );
    assert_eq!(
        shape(&list),
        [
            "beginning",
            "December 10, 2026",
            "1 Shown",
            "December 11, 2026",
            "2 Shown"
        ]
    );
    // 18:59 and 19:01 there, on both sides of midnight in UTC.
    let within = [ms("2026-12-10T23:59:00Z"), ms("2026-12-11T00:01:00Z")];
    let list = build_rows(
        &chat(vec![msg(1, within[0]), msg(2, within[1])]),
        &chan(),
        &context,
    );
    assert_eq!(
        shape(&list),
        ["beginning", "December 10, 2026", "1 Shown", "2 Grouped"]
    );
}

#[test]
fn the_clocks_changing_neither_breaks_a_group_nor_makes_one() {
    let zone = new_york();
    let context = context(&zone);
    let headers_and_times = |a: &str, b: &str| {
        let rows = build_rows(&chat(vec![msg(1, ms(a)), msg(2, ms(b))]), &chan(), &context);
        let second = message_rows(&rows)[1].clone();
        (
            message_rows(&rows)[0].time.clone(),
            second.time,
            second.header,
        )
    };
    // Two minutes, over which the clocks go from 1:59 to 3:01.
    assert_eq!(
        headers_and_times("2026-03-08T06:59:00Z", "2026-03-08T07:01:00Z"),
        ("1:59 AM".into(), "3:01 AM".into(), Header::Grouped)
    );
    // An hour and two minutes, over which they go from 1:30 back to 1:32.
    assert_eq!(
        headers_and_times("2026-11-01T05:30:00Z", "2026-11-01T06:32:00Z"),
        ("1:30 AM".into(), "1:32 AM".into(), Header::Shown)
    );
}

#[test]
fn compact_gives_every_message_a_header_and_calls_still_none() {
    let at = ms(NOON);
    let mut call = msg(3, at + 2);
    call.kind = MessageKind::CallEnded;
    let chat = chat(vec![msg(1, at), msg(2, at + 1), call]);
    let context = RowContext {
        compact: true,
        ..context(&UTC)
    };
    let rows = build_rows(&chat, &chan(), &context);
    let headers: Vec<Header> = message_rows(&rows).iter().map(|m| m.header).collect();
    assert_eq!(headers, [Header::Shown, Header::Shown, Header::Without]);
}
