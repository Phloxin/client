use jiff::tz::TimeZone;
use pylon_chat_api::{ActivityCard, ActivityCardEnded, ChatEvent, Message, MessageKind, RoomId};

use super::support::*;
use crate::chat::messages::ChatMessages;
use crate::chat::rows::{
    ChannelHead, ChatRows, Edit, RowContext, RowId, RowsChange, Splice, diff_rows,
};

const PANEL: u64 = 3;
const AT: u64 = 1_765_000_000_000;

fn splice(start: usize, removed: usize, inserted: usize) -> Splice {
    Splice {
        start,
        removed,
        inserted,
    }
}

fn update(rows: &mut ChatRows, chat: &ChatMessages) -> Edit {
    edit(rows.update(chat, PANEL, &chan(), &context(&UTC)))
}

fn edit(change: RowsChange) -> Edit {
    match change {
        RowsChange::Edit(edit) => edit,
        RowsChange::Reset => panic!("the list is the same one"),
    }
}

/// The ids changed in place.
fn changed(edit: &Edit) -> Vec<String> {
    edit.changed.iter().map(|c| c.id.to_string()).collect()
}

fn given(chat: &ChatMessages) -> ChatRows {
    let mut rows = ChatRows::new();
    let change = rows.update(chat, PANEL, &chan(), &context(&UTC));
    assert_eq!(change, RowsChange::Reset);
    rows
}

fn shown(rows: &ChatRows) -> Vec<String> {
    shape(rows.rows(PANEL, &chan()))
}

#[test]
fn a_live_message_is_one_row_put_in_at_the_end() {
    let mut chat = chat(vec![msg(1, AT)]);
    let mut rows = given(&chat);
    chat.handle(EPOCH, ChatEvent::MessageCreated(msg(2, AT + 1)));
    let edit = update(&mut rows, &chat);
    assert_eq!(edit.splices, [splice(3, 0, 1)]);
    assert_eq!(changed(&edit), [""; 0]);
    assert_eq!(update(&mut rows, &chat), Edit::default());
}

#[test]
fn a_page_at_the_top_goes_in_above_and_the_row_it_joins_loses_its_header() {
    let mut chat = chat_read_to(Some(6), vec![msg(5, AT), msg(6, AT + 1)], false);
    let mut rows = given(&chat);
    let out = chat.load_older(&chan());
    let edit = update(&mut rows, &chat);
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["older"]);
    chat.handle(
        EPOCH,
        ChatEvent::OlderPage {
            req_id: asked(&out).expect("a page is asked for"),
            channel: chan(),
            before: id(5),
            result: Ok((vec![msg(3, AT - 86_400_000), msg(4, AT - 1)], false)),
        },
    );
    let edit = update(&mut rows, &chat);
    // The day before with its message goes in above the day line, the other message below it.
    assert_eq!(edit.splices, [splice(1, 0, 2), splice(4, 0, 1)]);
    assert_eq!(changed(&edit), ["older", "message-5"]);
    assert_eq!(edit.changed[1].index, 5);
    assert_eq!(
        shown(&rows),
        [
            "older Idle",
            "December 5, 2025",
            "3 Shown",
            "December 6, 2025",
            "4 Shown",
            "5 Grouped",
            "6 Grouped"
        ]
    );
}

#[test]
fn an_edit_a_reaction_and_a_file_made_public_change_their_row_in_place() {
    let mut with_file = msg(2, AT + 1);
    with_file.attachments = vec![file(1)];
    let mut chat = chat(vec![msg(1, AT), with_file.clone()]);
    let mut rows = given(&chat);
    let update_message = |chat: &mut ChatMessages, message: Message| {
        let channel = chan();
        chat.handle(EPOCH, ChatEvent::MessageUpdated { channel, message });
    };
    let mut edited = msg(1, AT);
    edited.content = "other words".to_owned();
    update_message(&mut chat, edited);
    let edit = update(&mut rows, &chat);
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["message-1"]);

    chat.toggle_reaction(&chan(), &id(1), "👍");
    let edit = update(&mut rows, &chat);
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["message-1"]);

    with_file.attachments[0].public = true;
    update_message(&mut chat, with_file);
    let edit = update(&mut rows, &chat);
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["message-2"]);
}

#[test]
fn an_activity_that_ends_changes_its_row_in_place() {
    let card = |ended| {
        let mut message = msg(1, AT);
        message.kind = MessageKind::Activity;
        message.activity = Some(ActivityCard {
            room_id: RoomId::new("r").unwrap(),
            activity_id: "chess".to_owned(),
            name: "Chess".to_owned(),
            ended,
        });
        message
    };
    let mut chat = chat(vec![card(None)]);
    let mut rows = given(&chat);
    let ended = ActivityCardEnded {
        duration_ms: 1,
        participants: Vec::new(),
        results: None,
        summary: None,
    };
    let event = ChatEvent::MessageUpdated {
        channel: chan(),
        message: card(Some(ended)),
    };
    chat.handle(EPOCH, event);
    let edit = update(&mut rows, &chat);
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["message-1"]);
}

#[test]
fn a_deleted_message_goes_and_the_one_below_gets_the_header() {
    let mut chat = chat((1..=3).map(|n| msg(n, AT + n)).collect());
    let mut rows = given(&chat);
    chat.handle(
        EPOCH,
        ChatEvent::MessageDeleted {
            channel: chan(),
            message_id: id(1),
            last_message_id: Some(id(3)),
        },
    );
    let edit = update(&mut rows, &chat);
    assert_eq!(edit.splices, [splice(2, 1, 0)]);
    assert_eq!(changed(&edit), ["message-2"]);
}

#[test]
fn the_new_line_moves_past_the_messages_and_they_stay() {
    let messages = || (1..=5).map(|n| msg(n, AT + n)).collect::<Vec<_>>();
    let list = |read| {
        let mut rows = ChatRows::new();
        let chat = chat_read_to(Some(read), messages(), true);
        rows.update(&chat, PANEL, &chan(), &context(&UTC));
        rows.rows(PANEL, &chan()).to_vec()
    };
    let (high, low) = (list(1), list(4));
    assert_eq!(shape(&high)[3], "new");
    assert_eq!(shape(&low)[6], "new");
    let down = diff_rows(&high, &low);
    assert_eq!(down.splices, [splice(3, 1, 0), splice(6, 0, 1)]);
    assert_eq!(changed(&down), ["message-2", "message-5"]);
    let up = diff_rows(&low, &high);
    assert_eq!(up.splices, [splice(3, 0, 1), splice(7, 1, 0)]);
    assert_eq!(changed(&up), ["message-2", "message-5"]);
}

#[test]
fn the_new_line_goes_when_the_chat_is_marked_as_read() {
    let mut chat = chat_read_to(Some(1), vec![msg(1, AT), msg(2, AT + 1)], true);
    let mut rows = given(&chat);
    chat.mark_read(&chan());
    let edit = update(&mut rows, &chat);
    assert_eq!(edit.splices, [splice(3, 1, 0)]);
    assert_eq!(changed(&edit), ["message-2"]);
}

#[test]
fn midnight_rewords_the_day_lines_and_touches_nothing_else() {
    let chat = chat(vec![
        msg(1, ms("2026-12-22T11:00:00Z")),
        msg(2, ms("2026-12-23T11:00:00Z")),
    ]);
    let mut rows = given(&chat);
    let mut later = context(&UTC);
    later.now_ms = ms("2026-12-23T23:59:59Z");
    let edit_at = |rows: &mut ChatRows, context: &RowContext| {
        edit(rows.update(&chat, PANEL, &chan(), context))
    };
    assert!(edit_at(&mut rows, &later).is_empty());
    later.now_ms += 1000;
    let edit = edit_at(&mut rows, &later);
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["day-2026-12-22", "day-2026-12-23"]);
    assert_eq!(shown(&rows)[1], "December 22, 2026");
    assert_eq!(shown(&rows)[3], "Yesterday");
}

#[test]
fn another_zone_rewords_the_times() {
    let chat = chat(vec![msg(1, ms("2026-12-10T12:00:00Z"))]);
    let mut rows = given(&chat);
    let zone = new_york();
    let edit = edit(rows.update(&chat, PANEL, &chan(), &context(&zone)));
    assert!(edit.splices.is_empty());
    assert_eq!(changed(&edit), ["message-1"]);
    assert_eq!(message_rows(rows.rows(PANEL, &chan()))[0].time, "7:00 AM");
}

#[test]
fn a_renamed_channel_changes_its_beginning() {
    let chat = chat(vec![msg(1, AT)]);
    let mut rows = given(&chat);
    let zone = TimeZone::UTC;
    let renamed = RowContext {
        channel: ChannelHead {
            name: "lobby",
            ..head()
        },
        ..context(&zone)
    };
    let edit = edit(rows.update(&chat, PANEL, &chan(), &renamed));
    assert_eq!(changed(&edit), ["beginning"]);
}

#[test]
fn two_panels_with_one_chat_are_each_told_every_change() {
    let mut chat = chat(vec![msg(1, AT)]);
    let mut rows = given(&chat);
    let zone = TimeZone::UTC;
    let context = context(&zone);
    assert_eq!(rows.update(&chat, 4, &chan(), &context), RowsChange::Reset);
    chat.handle(EPOCH, ChatEvent::MessageCreated(msg(2, AT + 1)));
    let first = rows.update(&chat, PANEL, &chan(), &context);
    let second = rows.update(&chat, 4, &chan(), &context);
    assert_eq!(first, second);
    assert_eq!(edit(first).splices.len(), 1);
}

#[test]
fn a_forgotten_list_starts_over() {
    let chat = chat(vec![msg(1, AT)]);
    let mut rows = given(&chat);
    let forget: [fn(&mut ChatRows); 3] = [
        |rows| rows.forget_panel(PANEL),
        |rows| rows.forget_list(PANEL, &chan()),
        |rows| rows.forget_channel(&chan()),
    ];
    for forget in forget {
        forget(&mut rows);
        assert!(rows.rows(PANEL, &chan()).is_empty());
        let change = rows.update(&chat, PANEL, &chan(), &context(&UTC));
        assert_eq!(change, RowsChange::Reset);
    }
}

#[test]
fn a_row_is_found_by_its_id() {
    let chat = chat(vec![msg(1, AT), msg(2, AT + 1)]);
    let rows = given(&chat);
    let at = |id: &RowId| rows.index_of(PANEL, &chan(), id);
    assert_eq!(at(&RowId::Message(id(2))), Some(3));
    assert_eq!(at(&RowId::New), None);
}

/// "9" comes after "10" as text.
#[test]
fn ids_of_different_lengths_keep_their_messages_in_place() {
    let mut chat = chat((8..=10).map(|n| msg(n, AT + n)).collect());
    let mut rows = given(&chat);
    chat.handle(EPOCH, ChatEvent::MessageCreated(msg(100, AT + 100)));
    let edit = update(&mut rows, &chat);
    assert_eq!(edit.splices, [splice(5, 0, 1)]);
    assert_eq!(
        shown(&rows)[2..],
        ["8 Shown", "9 Grouped", "10 Grouped", "100 Grouped"]
    );
}
