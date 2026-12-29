//! The rows a pane's list draws, as the model hands them out.

use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use pylon_call_api::{ClockFormat, MessageDisplay};
use pylon_chat_api::{ChatEvent, Message, MessageKind, ReplyPreview};
use pylon_client_state::chat::layout::Side;
use pylon_client_state::chat::rows::{Header, Original, RowContent, RowId, RowsChange};
use pylon_client_state::{Changed, HostChange, TabAction};

use crate::support::*;

fn update(desk: &mut Desk, channel: u64) -> RowsChange {
    let (pane, now) = (desk.pane(), desk.now);
    desk.model.update_rows(pane, &id(channel), now)
}

fn is_quiet(change: &RowsChange) -> bool {
    matches!(change, RowsChange::Edit(edit) if edit.is_empty())
}

fn times(desk: &Desk, channel: u64) -> Vec<String> {
    let rows = desk.model.rows(desk.pane(), &id(channel));
    rows.iter()
        .filter_map(|row| row.message())
        .map(|message| message.time.clone())
        .collect()
}

#[test]
fn a_list_is_given_whole_once_and_then_only_what_changed() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    assert_eq!(update(&mut desk, GENERAL), RowsChange::Reset);
    assert!(is_quiet(&update(&mut desk, GENERAL)));
    desk.arrives(message(GENERAL, 11, MIA));
    let RowsChange::Edit(edit) = update(&mut desk, GENERAL) else {
        panic!("a live message is no other list");
    };
    assert_eq!(edit.splices.len(), 1);
    assert_eq!((edit.splices[0].removed, edit.splices[0].inserted), (0, 1));
    let at = desk
        .model
        .row_index(desk.pane(), &id(GENERAL), &RowId::Message(id(11)))
        .unwrap();
    assert_eq!(at, edit.splices[0].start);
}

#[test]
fn each_pane_has_a_list_of_its_own_and_one_that_left_the_screen_starts_afresh() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    desk.tab(TabAction::OpenProfile(id(MIA)));
    let profile = desk.tab_of(&desk.fronts()[0].clone());
    desk.tab(TabAction::Split {
        tab: profile,
        side: Side::Right,
    });
    desk.second_copy(GENERAL);
    assert_eq!(update(&mut desk, GENERAL), RowsChange::Reset);
    desk.tab(TabAction::Activate(general));
    assert_eq!(
        update(&mut desk, GENERAL),
        RowsChange::Reset,
        "the other pane's"
    );
    desk.open(GAMES);
    desk.tab(TabAction::Activate(general));
    assert_eq!(update(&mut desk, GENERAL), RowsChange::Reset);
}

#[test]
fn the_rows_are_written_in_the_zone_clock_and_form_of_the_settings() {
    let mut desk = Desk::connected();
    let mut second = message(GENERAL, 11, MIA);
    second.timestamp_ms += 1000;
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA), second]);
    update(&mut desk, GENERAL);
    // 2023-11-14 22:13:20 UTC
    assert_eq!(times(&desk, GENERAL), ["22:13", "22:13"]);
    desk.host(HostChange::Zone(TimeZone::get("Asia/Tokyo").unwrap()));
    desk.settings(|s| s.chat.clock = ClockFormat::H12);
    update(&mut desk, GENERAL);
    assert_eq!(times(&desk, GENERAL), ["7:13 AM", "7:13 AM"]);

    let headers = |desk: &Desk| -> Vec<Header> {
        let rows = desk.model.rows(desk.pane(), &id(GENERAL));
        rows.iter()
            .filter_map(|r| r.message())
            .map(|m| m.header)
            .collect()
    };
    assert_eq!(headers(&desk), [Header::Shown, Header::Grouped]);
    let out = desk.settings(|s| s.chat.message_display = MessageDisplay::Compact);
    assert!(out.changed.contains(Changed::CHAT_FEED));
    update(&mut desk, GENERAL);
    assert_eq!(headers(&desk), [Header::Shown, Header::Shown]);
}

#[test]
fn today_becomes_yesterday_at_local_midnight() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    update(&mut desk, GENERAL);
    let day = |desk: &Desk| {
        let rows = desk.model.rows(desk.pane(), &id(GENERAL));
        rows.iter().find_map(|row| match &row.content {
            RowContent::Day(label) => Some(label.clone()),
            _ => None,
        })
    };
    assert_eq!(day(&desk).as_deref(), Some("Today"));
    let midnight = 86_400_000 - START_MS % 86_400_000;
    assert!(!desk.wait(midnight - 1).changed.contains(Changed::CHAT_FEED));
    assert!(desk.wait(1).changed.contains(Changed::CHAT_FEED));
    update(&mut desk, GENERAL);
    assert_eq!(day(&desk).as_deref(), Some("Yesterday"));
}

#[test]
fn a_dms_beginning_carries_the_other_persons_name_and_picture() {
    let mut desk = Desk::connected();
    desk.change_directory(|d| {
        d.clients.get_mut(&id(MIA)).unwrap().avatar = Some("/files/mia".into());
    });
    desk.open_with(MIA_DM, vec![message(MIA_DM, 10, MIA)]);
    update(&mut desk, MIA_DM);
    let RowContent::Beginning(beginning) = &desk.model.rows(desk.pane(), &id(MIA_DM))[0].content
    else {
        panic!("the channel's first message is loaded");
    };
    assert!(beginning.direct);
    assert_eq!(beginning.icon.as_deref(), Some("/files/mia"));
    assert!(beginning.title.contains("Mia"));
}

#[test]
fn times_outside_the_feed_are_written_in_the_windows_zone_and_clock_form_too() {
    let mut desk = Desk::connected();
    // 2023-11-14 22:13:20 UTC
    let texts = |desk: &Desk, at| (desk.model.clock_text(at), desk.model.short_date_time(at));
    let pair = |time: &str, date: &str| (time.to_owned(), date.to_owned());
    assert_eq!(texts(&desk, START_MS), pair("22:13", "Nov 14, 22:13"));
    desk.host(HostChange::TwelveHour(true));
    assert_eq!(texts(&desk, START_MS), pair("10:13 PM", "Nov 14, 10:13 PM"));
    desk.host(HostChange::Zone(TimeZone::fixed(jiff::tz::offset(2))));
    assert_eq!(texts(&desk, START_MS), pair("12:13 AM", "Nov 15, 12:13 AM"));
    assert_eq!(
        texts(&desk, START_MS + 9 * 3_600_000),
        pair("9:13 AM", "Nov 15, 9:13 AM")
    );
    assert_eq!(
        texts(&desk, u64::MAX),
        pair("", ""),
        "no calendar goes there"
    );
}

fn reply_to(content: &str, n: u64) -> Message {
    Message {
        reply: Some(ReplyPreview {
            message_id: id(10),
            author_id: Some(id(MIA)),
            kind: MessageKind::Default,
            content: content.into(),
            attachment_count: 0,
            has_embeds: false,
            call_duration_ms: None,
            label: None,
            deleted: false,
        }),
        ..message(GENERAL, n, ANA)
    }
}

#[test]
fn the_text_of_a_deleted_message_goes_from_the_replies_to_it() {
    let originals = |desk: &mut Desk| -> Vec<Original> {
        update(desk, GENERAL);
        let rows = desk.model.rows(desk.pane(), &id(GENERAL));
        rows.iter()
            .filter_map(|row| Some(row.message()?.reply.as_ref()?.original.clone()))
            .collect()
    };
    let secret = "my password is hunter2";
    let mut desk = Desk::connected();
    desk.open_with(
        GENERAL,
        vec![message(GENERAL, 10, MIA), reply_to(secret, 11)],
    );
    let deleted = || ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(10),
        last_message_id: Some(id(11)),
    };
    desk.chat(deleted());
    assert_eq!(originals(&mut desk), [Original::Deleted]);

    // A page read before it was deleted does not bring it back.
    let mut desk = Desk::connected();
    let out = desk.open(GENERAL);
    desk.chat(deleted());
    desk.answer_latest(GENERAL, vec![reply_to(secret, 11)], &out.chat);
    assert_eq!(originals(&mut desk), [Original::Deleted]);
}

/// One long message and the replies to it, each of which carries its text; then one more message
/// comes. The rows are made on the window's thread, for each pane that shows the chat. The bound is
/// for unoptimised builds on busy machines; the figures are printed.
#[test]
fn a_message_among_many_replies_to_a_long_one_is_drawn_quickly() {
    for unit in ["word ", "<@1", "<@1>", "**a "] {
        let content = unit.repeat(16_384 / unit.len());
        let mut desk = Desk::connected();
        let long = Message {
            content: content.clone(),
            ..message(GENERAL, 10, MIA)
        };
        desk.open_with(GENERAL, vec![long]);
        for n in 0..499 {
            desk.arrives(reply_to(&content, 11 + n));
        }
        let first = Instant::now();
        update(&mut desk, GENERAL);
        let first = first.elapsed();
        let mut best = Duration::MAX;
        for n in 0..5 {
            desk.arrives(message(GENERAL, 9_000 + n, ANA));
            let at = Instant::now();
            update(&mut desk, GENERAL);
            best = best.min(at.elapsed());
        }
        println!("499 replies to {unit:?}: first {first:?}, one more message {best:?}");
        assert!(best < Duration::from_millis(100), "{unit:?}: {best:?}");
    }
}
