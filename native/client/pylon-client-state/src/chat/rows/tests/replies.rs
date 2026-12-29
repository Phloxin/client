use jiff::tz::TimeZone;
use pylon_chat_api::{MessageKind, ReplyPreview};

use super::support::*;
use crate::chat::rows::{Line, LinePart, Original, RowContext, build_rows};

const AT: u64 = 1_765_000_000_000;

/// The reply line of a message that answers `reply`, held alone.
fn original(reply: ReplyPreview) -> Original {
    let mut message = msg(50, AT);
    message.reply = Some(reply);
    let zone = TimeZone::UTC;
    let context = RowContext {
        channel: direct(),
        ..context(&zone)
    };
    let rows = build_rows(&chat(vec![message]), &chan(), &context);
    let reply = message_rows(&rows)[0].reply.clone().expect("a reply");
    assert_eq!(reply.message, id(5));
    reply.original
}

fn line(reply: ReplyPreview) -> String {
    match original(reply) {
        Original::Held { line, .. } => line.with_names(name_of),
        Original::Deleted => panic!("the original is there"),
    }
}

fn of_kind(kind: MessageKind, content: &str) -> ReplyPreview {
    ReplyPreview {
        kind,
        ..quote(5, content)
    }
}

#[test]
fn a_reply_shows_its_originals_author_and_text_on_one_line() {
    assert_eq!(
        original(quote(5, "  two\n\n lines\tand **marks** ")),
        Original::Held {
            author: client(3),
            line: Line(vec![LinePart::Text("two lines and marks".into())]).into(),
        }
    );
}

#[test]
fn a_reply_line_has_the_words_of_its_original_without_the_markdown() {
    let shown = |content: &str| line(quote(5, content));
    assert_eq!(
        shown("**Pylon** *is* __very__ ~~slow~~ `fast` :tada: 🎉"),
        "Pylon is very slow fast :tada: 🎉"
    );
    assert_eq!(shown("see [the page](https://example.com)"), "see the page");
    // What the chat would show as typed stays as typed.
    assert_eq!(shown("snake_case 2 * 3 * 4"), "snake_case 2 * 3 * 4");
    assert_eq!(shown("try\n```rust\nlet a = 1;\n```"), "try [code]");
    assert_eq!(shown("**<@2>** and @<@2>"), "@Bob and @@Bob");
}

#[test]
fn mentions_in_a_reply_line_are_people_and_everything_like_one_is_text() {
    let Original::Held { line, .. } = original(quote(5, "<@2> and <@99>, <@x> <@ <@>")) else {
        panic!("the original is there");
    };
    assert_eq!(
        line.0,
        [
            LinePart::Mention(client(2)),
            LinePart::Text(" and ".into()),
            LinePart::Mention(client(99)),
            LinePart::Text(", <@x> <@ <@>".into()),
        ]
    );
    assert_eq!(line.with_names(name_of), "@Bob and @unknown, <@x> <@ <@>");
}

#[test]
fn a_reply_line_is_made_of_the_start_of_a_long_original() {
    // Longer than any row, and cut between two characters.
    for word in ["word ", "é"] {
        let shown = line(quote(5, &format!("\n {}", word.repeat(8_000))));
        assert!(shown.len() > 1_000 && shown.len() <= 1_024, "{word:?}");
        assert!(shown.starts_with(&word.repeat(200)));
    }
}

#[test]
fn an_edit_of_the_original_reaches_the_line_of_a_list_that_is_there_already() {
    use pylon_chat_api::ChatEvent;

    use crate::chat::rows::ChatRows;
    let answer = |text: &str| {
        let mut message = msg(50, AT);
        message.reply = Some(quote(5, text));
        message
    };
    let mut chat = chat(vec![answer("before")]);
    let mut lists = ChatRows::new();
    lists.update(&chat, 1, &chan(), &context(&UTC));
    let (channel, message) = (chan(), answer("after"));
    chat.handle(EPOCH, ChatEvent::MessageUpdated { channel, message });
    lists.update(&chat, 1, &chan(), &context(&UTC));
    let rows = message_rows(lists.rows(1, &chan()));
    let Some(Original::Held { line, .. }) = rows[0].reply.as_ref().map(|r| &r.original) else {
        panic!("the original is there");
    };
    assert_eq!(line.with_names(name_of), "after");
}

#[test]
fn a_reply_to_a_message_without_text_says_what_it_has() {
    let with = |attachment_count, has_embeds, kind| ReplyPreview {
        attachment_count,
        has_embeds,
        ..of_kind(kind, " ")
    };
    let plain = MessageKind::Default;
    assert_eq!(line(with(1, false, plain)), "1 attachment");
    assert_eq!(line(with(3, true, plain)), "3 attachments");
    assert_eq!(line(with(0, true, plain)), "Embed");
    assert_eq!(line(with(0, false, plain)), "");
    assert_eq!(
        line(with(0, false, MessageKind::Unknown)),
        "Unable to display this message type"
    );
    assert_eq!(line(of_kind(MessageKind::Unknown, "words")), "words");
}

#[test]
fn a_reply_to_a_call_an_activity_or_a_poke_reads_as_its_label() {
    assert_eq!(
        line(of_kind(MessageKind::CallStarted, "")),
        "Carol started a call"
    );
    let ended = ReplyPreview {
        call_duration_ms: Some(61_000),
        ..of_kind(MessageKind::CallEnded, "")
    };
    assert_eq!(line(ended), "Call ended · 1:01");
    let activity = ReplyPreview {
        label: Some("Chess".into()),
        ..of_kind(MessageKind::Activity, "")
    };
    assert_eq!(line(activity.clone()), "Carol started Chess");
    let ours = ReplyPreview {
        author_id: Some(client(ME)),
        ..activity
    };
    assert_eq!(line(ours), "You started Chess");
    assert_eq!(line(of_kind(MessageKind::Poke, "")), "Carol poked you");
    let our_poke = ReplyPreview {
        author_id: Some(client(ME)),
        ..of_kind(MessageKind::Poke, "wake\nup <@3>")
    };
    assert_eq!(line(our_poke), "You poked Alice: wake up @Carol");
}

#[test]
fn a_reply_to_a_poll_has_the_question_while_the_poll_is_held() {
    assert_eq!(line(of_kind(MessageKind::Interactable, "")), "Poll");
    let mut poll = msg(5, AT);
    poll.kind = MessageKind::Interactable;
    poll.label = Some("Pizza?".to_owned());
    let mut answer = msg(6, AT + 1);
    answer.reply = Some(of_kind(MessageKind::Interactable, ""));
    let rows = rows(vec![poll, answer]);
    let reply = message_rows(&rows)[1].reply.clone().expect("a reply");
    let Original::Held { line, .. } = reply.original else {
        panic!("the original is there");
    };
    assert_eq!(line.with_names(name_of), "Poll: Pizza?");
}

#[test]
fn a_reply_to_a_deleted_message_says_only_that() {
    let deleted = ReplyPreview {
        author_id: None,
        deleted: true,
        ..quote(5, "")
    };
    assert_eq!(original(deleted), Original::Deleted);
}
