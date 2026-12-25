use jiff::tz::TimeZone;
use pylon_chat_api::{ChatEvent, Embed, Message, MessageKind};

use super::support::*;
use crate::chat::messages::{Edge, JumpMode};
use crate::chat::rows::{
    Beginning, ChannelHead, EdgeState, EmojiSize, Header, MessageBody, Row, RowContent, RowContext,
    RowId, build_rows,
};

const AT: u64 = 1_765_000_000_000;

fn beginning(messages: Vec<Message>, channel: ChannelHead) -> Beginning {
    let zone = TimeZone::UTC;
    let context = RowContext {
        channel,
        ..context(&zone)
    };
    let rows = build_rows(&chat(messages), &chan(), &context);
    match &rows[0].content {
        RowContent::Beginning(beginning) => beginning.clone(),
        other => panic!("{other:?}"),
    }
}

fn list(chat: &crate::chat::messages::ChatMessages) -> Vec<Row> {
    build_rows(chat, &chan(), &context(&UTC))
}

#[test]
fn the_beginning_names_the_channel_or_the_conversation() {
    let channel = beginning(vec![msg(1, AT)], head());
    assert_eq!(channel.title, "Beginning of general");
    assert_eq!(channel.line, "This is where the channel starts.");
    assert_eq!((channel.icon, channel.direct), (None, false));

    let dm = beginning(vec![msg(1, AT)], direct());
    assert_eq!(dm.title, "Alice");
    assert_eq!(dm.line, "This is the beginning of your conversation.");
    assert_eq!(
        (dm.icon.as_deref(), dm.direct),
        (Some("/files/alice"), true)
    );

    for channel in [head(), direct()] {
        assert_eq!(
            beginning(vec![], channel).line,
            "No messages yet. Say something to get it started."
        );
    }
}

#[test]
fn the_first_page_is_one_row_while_it_loads_and_when_it_failed() {
    let (mut chat, request) = opening(None, Some(9));
    let rows = list(&chat);
    assert_eq!(shape(&rows), ["first-load Loading"]);
    assert_eq!(rows[0].id.edge(), Some(Edge::Latest));
    answer_latest(&mut chat, request, Err(no_answer()));
    assert_eq!(shape(&list(&chat)), ["first-load Failed"]);
}

#[test]
fn the_older_edge_is_there_idle_loading_and_failed_until_the_beginning_is_held() {
    let mut chat = chat_read_to(Some(5), vec![msg(5, AT)], false);
    let first = |chat: &_| list(chat)[0].clone();
    assert_eq!(first(&chat).id, RowId::Older);
    assert_eq!(first(&chat).id.edge(), Some(Edge::Older));
    assert_eq!(first(&chat).content, RowContent::Edge(EdgeState::Idle));
    for state in [EdgeState::Failed, EdgeState::Loading] {
        let out = if state == EdgeState::Failed {
            chat.load_older(&chan())
        } else {
            chat.retry(&chan(), Edge::Older)
        };
        assert_eq!(first(&chat).content, RowContent::Edge(EdgeState::Loading));
        let result = match state {
            EdgeState::Failed => Err(no_answer()),
            _ => Ok((vec![msg(4, AT - 1)], true)),
        };
        chat.handle(
            EPOCH,
            ChatEvent::OlderPage {
                req_id: asked(&out).expect("a page is asked for"),
                channel: chan(),
                before: id(5),
                result,
            },
        );
        if state == EdgeState::Failed {
            assert_eq!(first(&chat).content, RowContent::Edge(EdgeState::Failed));
        }
    }
    assert_eq!(first(&chat).id, RowId::Beginning);
}

#[test]
fn the_newer_edge_is_there_only_while_the_rows_stop_short_of_the_present() {
    let mut chat = chat_read_to(Some(90), vec![msg(90, AT)], false);
    assert!(list(&chat).iter().all(|r| r.id != RowId::Newer));
    let out = chat.jump_to(&chan(), &id(9), JumpMode::Message);
    chat.handle(
        EPOCH,
        ChatEvent::AroundPage {
            req_id: asked(&out).expect("a page is asked for"),
            channel: chan(),
            around: id(9),
            result: Ok((vec![msg(9, AT - 9)], false, false)),
        },
    );
    let last = |chat: &_| list(chat).last().cloned().expect("a row");
    assert_eq!(last(&chat).id, RowId::Newer);
    assert_eq!(last(&chat).id.edge(), Some(Edge::Newer));
    assert_eq!(last(&chat).content, RowContent::Edge(EdgeState::Idle));
    let out = chat.load_newer(&chan());
    assert_eq!(last(&chat).content, RowContent::Edge(EdgeState::Loading));
    chat.handle(
        EPOCH,
        ChatEvent::NewerPage {
            req_id: asked(&out).expect("a page is asked for"),
            channel: chan(),
            after: id(9),
            result: Err(no_answer()),
        },
    );
    assert_eq!(last(&chat).content, RowContent::Edge(EdgeState::Failed));
}

#[test]
fn no_new_line_while_the_unread_part_may_start_above_the_rows() {
    let messages = || vec![msg(10, AT), msg(11, AT + 1)];
    let rows = list(&chat_read_to(Some(8), messages(), false));
    assert!(rows.iter().all(|r| r.id != RowId::New));
    let rows = list(&chat_read_to(Some(8), messages(), true));
    // Below the day line of the message it goes above.
    assert_eq!(
        shape(&rows),
        [
            "beginning",
            "December 6, 2025",
            "new",
            "10 Shown",
            "11 Grouped"
        ]
    );
}

/// The body of the only message, a kind with its fields set, and the line in it.
fn drawn(change: impl Fn(&mut Message), channel: ChannelHead) -> (MessageBody, String) {
    let mut message = msg(1, AT);
    message.content = String::new();
    change(&mut message);
    let zone = TimeZone::UTC;
    let context = RowContext {
        channel,
        ..context(&zone)
    };
    let rows = build_rows(&chat(vec![message]), &chan(), &context);
    let body = message_rows(&rows)[0].body.clone();
    let line = match &body {
        MessageBody::CallStarted { line, .. }
        | MessageBody::CallEnded { line }
        | MessageBody::Poke { line }
        | MessageBody::Poll { line }
        | MessageBody::Activity { line } => line.with_names(name_of),
        _ => String::new(),
    };
    (body, line)
}

#[test]
fn a_call_that_started_names_its_caller_and_a_missed_one_says_so() {
    let (body, line) = drawn(|m| m.kind = MessageKind::CallStarted, direct());
    assert!(matches!(
        body,
        MessageBody::CallStarted { missed: false, .. }
    ));
    assert_eq!(line, "Bob started a call");
    let missed = |m: &mut Message| {
        m.kind = MessageKind::CallStarted;
        m.missed_call = true;
    };
    let (body, line) = drawn(missed, direct());
    assert!(matches!(
        body,
        MessageBody::CallStarted { missed: true, .. }
    ));
    assert_eq!(line, "Missed call from Bob");
}

#[test]
fn a_call_that_ended_says_how_long_it_was() {
    let line = |ms: Option<u64>| {
        let ended = |m: &mut Message| {
            m.kind = MessageKind::CallEnded;
            m.call_duration_ms = ms;
        };
        drawn(ended, direct()).1
    };
    assert_eq!(line(None), "Call ended");
    assert_eq!(line(Some(0)), "Call ended · 0:00");
    assert_eq!(line(Some(65_999)), "Call ended · 1:05");
    assert_eq!(line(Some(3_599_999)), "Call ended · 59:59");
    assert_eq!(line(Some(3_600_000)), "Call ended · 1:00:00");
    assert_eq!(line(Some(36_061_000)), "Call ended · 10:01:01");
}

#[test]
fn a_poke_reads_from_our_side() {
    let line = |author: u64, channel| {
        let poked = |m: &mut Message| {
            m.kind = MessageKind::Poke;
            m.author_id = client(author);
        };
        drawn(poked, channel).1
    };
    assert_eq!(line(2, direct()), "Bob poked you");
    assert_eq!(line(99, direct()), "Unknown poked you");
    assert_eq!(line(ME, direct()), "You poked Alice");
    assert_eq!(line(ME, head()), "You poked");
}

#[test]
fn a_poll_and_an_activity_are_a_label() {
    let line = |kind, author: u64, label: Option<&str>| {
        let labelled = |m: &mut Message| {
            m.kind = kind;
            m.author_id = client(author);
            m.label = label.map(str::to_owned);
        };
        drawn(labelled, head()).1
    };
    let (poll, activity) = (MessageKind::Interactable, MessageKind::Activity);
    assert_eq!(
        line(poll, 2, Some(" Pizza\n or  pasta? ")),
        "Poll: Pizza or pasta?"
    );
    assert_eq!(line(poll, 2, Some(" ")), "Poll");
    assert_eq!(line(poll, 2, None), "Poll");
    assert_eq!(line(activity, 2, Some("Chess")), "Bob started Chess");
    assert_eq!(line(activity, ME, Some("Chess")), "You started Chess");
    assert_eq!(line(activity, 2, None), "Bob started an activity");
}

#[test]
fn a_plain_message_with_nothing_left_lost_its_file() {
    let body = |change: fn(&mut Message)| drawn(change, head()).0;
    assert_eq!(body(|_| {}), MessageBody::FileRemoved);
    assert_eq!(body(|m| m.content = "x".into()), MessageBody::Text);
    assert_eq!(body(|m| m.attachments.push(file(1))), MessageBody::Text);
    let preview = |m: &mut Message| {
        m.embeds.push(Embed {
            title: None,
            description: None,
            url: None,
            image: None,
            thumbnail: None,
            video: None,
        });
    };
    assert_eq!(body(preview), MessageBody::Text);
}

#[test]
fn an_unknown_kind_shows_its_text_or_says_it_cannot_be_shown() {
    let unknown = |m: &mut Message| m.kind = MessageKind::Unknown;
    assert_eq!(drawn(unknown, head()).0, MessageBody::Unsupported);
    let with_text = |m: &mut Message| {
        m.kind = MessageKind::Unknown;
        m.content = "x".to_owned();
    };
    assert_eq!(drawn(with_text, head()).0, MessageBody::Text);
}

#[test]
fn text_of_one_to_three_emoji_is_enlarged() {
    let size = |text: &str| {
        let mut message = msg(1, AT);
        message.content = text.to_owned();
        only(message).emoji
    };
    assert_eq!(size("👍"), EmojiSize::Large);
    assert_eq!(size(" 👨‍👩‍👧 \n"), EmojiSize::Large);
    assert_eq!(size("🇩🇪👍🏽"), EmojiSize::Medium);
    assert_eq!(size("👍 👍 👍"), EmojiSize::Medium);
    assert_eq!(size("👍👍👍👍"), EmojiSize::Normal);
    assert_eq!(size("👍!"), EmojiSize::Normal);
    assert_eq!(size("1"), EmojiSize::Normal);
    assert_eq!(size(""), EmojiSize::Normal);
}

#[test]
fn a_pokes_note_is_enlarged_like_a_text() {
    let mut poke = msg(1, AT);
    poke.kind = MessageKind::Poke;
    poke.content = "👋".to_owned();
    assert_eq!(only(poke).emoji, EmojiSize::Large);
}

#[test]
fn a_message_mentions_us_by_name_or_with_everybody() {
    let mentions = |change: fn(&mut Message)| {
        let mut message = msg(1, AT);
        change(&mut message);
        only(message).mentions_me
    };
    assert!(!mentions(|_| {}));
    assert!(!mentions(|m| m.mentions = vec![client(3)]));
    assert!(mentions(|m| m.mentions = vec![client(3), client(ME)]));
    assert!(mentions(|m| m.mention_everyone = true));
}

#[test]
fn an_edit_is_marked_on_every_row_with_an_author() {
    let edited = |kind| {
        let mut message = msg(1, AT);
        message.kind = kind;
        message.edited_timestamp_ms = Some(AT + 1);
        let row = only(message);
        (row.edited, row.header)
    };
    assert_eq!(edited(MessageKind::Default), (true, Header::Shown));
    assert_eq!(edited(MessageKind::CallEnded), (false, Header::Without));
    assert!(!only(msg(1, AT)).edited);
}

#[test]
fn a_row_carries_the_reactions_as_the_window_has_them() {
    let mut message = msg(1, AT);
    message.reactions = vec![chip("👍", 2), chip("🍅", 1)];
    assert_eq!(only(message.clone()).reactions, message.reactions);
}
