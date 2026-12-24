//! Sending, replying, editing, deleting and the files that wait to be sent.

use std::sync::Arc;

use pylon_call_api::{AccountState, ClientEvent, Cue};
use pylon_chat_api::{
    Attachment, AttachmentKind, ChatCommand, ChatEvent, Message, MessageKind, RequestError,
    ServerLimits, UploadSource,
};
use pylon_client_state::chat::desk::{NewFile, PendingFile};
use pylon_client_state::{Action, Changed, ChatAction, TabAction};

use crate::support::*;

fn send(desk: &mut Desk, channel: u64, text: &str) -> pylon_client_state::Outcome {
    desk.say(ChatAction::Send {
        channel: id(channel),
        text: text.into(),
    })
}

fn file(name: &str, size: u64) -> NewFile {
    NewFile {
        source: UploadSource::Bytes(Arc::from([0_u8; 4])),
        name: name.into(),
        content_type: "text/plain".into(),
        size,
    }
}

fn attach(desk: &mut Desk, channel: u64, files: Vec<NewFile>) {
    desk.say(ChatAction::Attach {
        channel: id(channel),
        files,
    });
}

#[test]
fn sending_empties_the_box_pins_the_preview_and_goes_out_with_the_reply_and_the_files() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.say(ChatAction::Typed {
        channel: id(GENERAL),
        text: " hi ".into(),
    });
    desk.say(ChatAction::Reply {
        channel: id(GENERAL),
        message: id(10),
    });
    attach(&mut desk, GENERAL, vec![file("a.txt", 10)]);
    let revision = desk.model.chat.composer_revision(&id(GENERAL));

    let out = send(&mut desk, GENERAL, " hi ");
    let commands = asked(&desk, &out);
    let Some(ChatCommand::SendMessage {
        content,
        reply_to,
        attachments,
        req_id,
        ..
    }) = commands.last()
    else {
        panic!("{commands:?}");
    };
    assert_eq!(content, "hi");
    assert_eq!(*reply_to, Some(id(10)));
    assert_eq!(attachments.len(), 1);

    let chat = &desk.model.chat;
    assert_ne!(chat.composer_revision(&id(GENERAL)), revision);
    assert_eq!(chat.draft_text(&id(GENERAL)), "");
    assert!(chat.composer.reply(&id(GENERAL)).is_none());
    assert!(chat.pending_files(&id(GENERAL)).is_empty());
    let tab = desk.tab_of(&chat_of(GENERAL));
    assert!(chat.layout.tab(tab).unwrap().pinned);

    let req_id = *req_id;
    let out = desk.chat(ChatEvent::UploadProgress {
        req_id,
        sent: 5,
        total: 12,
    });
    assert_eq!(out.changed, Changed::COMPOSER);
    assert_eq!(desk.model.chat.sends[&req_id].progress, Some((5, 12)));
    let out = desk.say(ChatAction::CancelSend(req_id));
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::CancelSend { req_id: r }] if *r == req_id));
}

#[test]
fn what_cannot_be_sent_stays_in_its_box() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![]);
    let long = "x".repeat(21);
    desk.say(ChatAction::Typed {
        channel: id(GENERAL),
        text: long.clone(),
    });
    let out = send(&mut desk, GENERAL, &long);
    assert!(out.chat.is_empty());
    assert_eq!(
        notices(&desk),
        ["Message is 21 characters; the limit is 20."]
    );
    assert_eq!(desk.model.chat.draft_text(&id(GENERAL)), long);
    assert!(send(&mut desk, GENERAL, "  \n ").chat.is_empty());
    assert!(!desk.model.can_write_in(&id(999)));
    assert!(
        send(&mut desk, 999, "hi").chat.is_empty(),
        "no such channel"
    );
}

#[test]
fn sending_puts_the_divider_away_and_goes_back_to_the_present() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(12), Some(10))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 12, MIA)]);
    assert!(desk.model.chat.messages.divider(&id(GENERAL)).is_some());
    send(&mut desk, GENERAL, "hi");
    assert!(desk.model.chat.messages.divider(&id(GENERAL)).is_none());
}

#[test]
fn an_upload_the_server_cut_off_says_what_that_usually_means() {
    let mut desk = Desk::connected();
    attach(&mut desk, GENERAL, vec![file("a.txt", 10)]);
    send(&mut desk, GENERAL, "");
    let req_id = *desk.model.chat.sends.keys().next().unwrap();
    desk.chat(ChatEvent::SendFailed {
        req_id,
        channel: id(GENERAL),
        error: RequestError::NoAnswer("connection reset".into()),
    });
    assert_eq!(
        notices(&desk),
        [
            "Failed to send message: the server closed the connection during the upload. \
          The attachment may be larger than it accepts."
        ]
    );
}

#[test]
fn files_and_reply_belong_to_their_chat() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.say(ChatAction::Reply {
        channel: id(GENERAL),
        message: id(10),
    });
    attach(&mut desk, GENERAL, vec![file("a.txt", 10)]);
    desk.open_with(GAMES, vec![]);
    let chat = &desk.model.chat;
    assert!(chat.pending_files(&id(GAMES)).is_empty());
    assert!(chat.composer.reply(&id(GAMES)).is_none());
    assert_eq!(chat.pending_files(&id(GENERAL)).len(), 1);
    assert!(chat.composer.reply(&id(GENERAL)).is_some());
}

#[test]
fn files_past_the_limits_are_turned_away_with_the_reason() {
    let mut desk = Desk::connected();
    attach(
        &mut desk,
        GENERAL,
        vec![file("a.txt", 10), file("big.txt", 1001)],
    );
    assert_eq!(desk.model.chat.pending_files(&id(GENERAL)).len(), 1);
    assert!(notices(&desk)[0].starts_with("Couldn't attach file: big.txt is"));
    desk.chat(ChatEvent::SessionClosed);
    attach(&mut desk, GENERAL, vec![file("b.txt", 10)]);
    assert_eq!(notices(&desk).len(), 2, "without limits nothing is taken");
}

#[test]
fn a_waiting_file_is_moved_changed_and_removed() {
    let mut desk = Desk::connected();
    attach(
        &mut desk,
        GENERAL,
        vec![file("a.txt", 10), file("b.txt", 10)],
    );
    let ids: Vec<u64> = desk
        .model
        .chat
        .pending_files(&id(GENERAL))
        .iter()
        .map(|f| f.id)
        .collect();
    let channel = id(GENERAL);
    desk.say(ChatAction::MoveFile {
        channel: channel.clone(),
        file: ids[1],
        to: 0,
    });
    let names = |desk: &Desk| -> Vec<String> {
        let files = desk.model.chat.pending_files(&id(GENERAL));
        files.iter().map(|f| f.name.clone()).collect()
    };
    assert_eq!(names(&desk), ["b.txt", "a.txt"]);

    desk.say(ChatAction::EditFile {
        channel: channel.clone(),
        file: ids[0],
    });
    let save = |name: &str| ChatAction::SaveFile {
        name: name.into(),
        description: "d".into(),
        public: true,
    };
    desk.say(save("much-too-long.txt"));
    assert!(desk.model.chat.file_edit.as_ref().unwrap().error.is_some());
    desk.say(save("c.txt"));
    assert!(desk.model.chat.file_edit.is_none());
    assert_eq!(names(&desk), ["b.txt", "c.txt"]);
    desk.say(ChatAction::EditFile {
        channel: channel.clone(),
        file: ids[0],
    });
    desk.act(Action::Escape);
    assert!(desk.model.chat.file_edit.is_none());
    desk.say(ChatAction::RemoveFile {
        channel,
        file: ids[1],
    });
    assert_eq!(names(&desk), ["c.txt"]);
}

#[test]
fn typing_is_told_once_in_ten_seconds_and_not_for_an_empty_box() {
    let mut desk = Desk::connected();
    let typed = |desk: &mut Desk, text: &str| {
        desk.say(ChatAction::Typed {
            channel: id(GENERAL),
            text: text.into(),
        })
        .chat
        .len()
    };
    assert_eq!(typed(&mut desk, " "), 0);
    assert_eq!(typed(&mut desk, "a"), 1);
    assert_eq!(typed(&mut desk, "ab"), 0);
    desk.wait(10_000);
    assert_eq!(typed(&mut desk, "abc"), 1);
}

#[test]
fn a_reply_comes_back_with_the_draft_once_the_message_it_answers_is_loaded() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.say(ChatAction::Reply {
        channel: id(GENERAL),
        message: id(10),
    });
    desk.event(pylon_call_api::ClientEvent::Account(
        pylon_call_api::AccountState::SignedOut(None),
    ));
    let mut out = desk.connect();
    out.then(desk.open(GENERAL));
    assert!(desk.model.chat.composer.reply(&id(GENERAL)).is_none());
    desk.answer_latest(GENERAL, vec![message(GENERAL, 10, MIA)], &out.chat);
    let reply = desk.model.chat.composer.reply(&id(GENERAL)).unwrap();
    assert_eq!((&reply.message, &reply.author), (&id(10), &id(MIA)));
    desk.say(ChatAction::CancelReply(id(GENERAL)));
    assert!(desk.model.chat.composer.reply(&id(GENERAL)).is_none());
}

#[test]
fn we_edit_only_our_own_plain_messages_and_the_arrow_takes_our_last() {
    let mut desk = Desk::connected();
    let own = message(GENERAL, 11, ME);
    desk.open_with(
        GENERAL,
        vec![
            message(GENERAL, 9, MIA),
            of_kind(MessageKind::Poke, GENERAL, 10, ME),
            own,
        ],
    );
    let start = |desk: &mut Desk, n: u64| {
        desk.say(ChatAction::StartEdit {
            channel: id(GENERAL),
            message: id(n),
        });
        desk.model.chat.composer.editing(&id(GENERAL)).cloned()
    };
    assert_eq!(start(&mut desk, 9), None);
    assert_eq!(start(&mut desk, 10), None);
    assert_eq!(start(&mut desk, 11), Some(id(11)));
    let out = desk.say(ChatAction::CancelEdit(id(GENERAL)));
    assert!(out.changed.contains(Changed::CHAT_FEED));

    let up = |desk: &mut Desk, text: &str| {
        desk.say(ChatAction::EditLast {
            channel: id(GENERAL),
            text: text.into(),
        });
        desk.model.chat.composer.editing(&id(GENERAL)).is_some()
    };
    assert!(!up(&mut desk, "draft"));
    assert!(up(&mut desk, ""));

    let save = |desk: &mut Desk, text: &str| {
        let out = desk.say(ChatAction::SaveEdit {
            channel: id(GENERAL),
            text: text.into(),
        });
        asked(desk, &out)
    };
    assert!(save(&mut desk, "  ").is_empty());
    assert!(desk.model.chat.composer.editing(&id(GENERAL)).is_some());
    assert!(matches!(&save(&mut desk, "better")[..],
        [ChatCommand::EditMessage { message, content, .. }]
            if *message == id(11) && content == "better"));
    assert!(desk.model.chat.composer.editing(&id(GENERAL)).is_none());
}

#[test]
fn what_is_typed_into_an_editor_is_kept_until_it_closes() {
    let mut desk = Desk::connected();
    desk.open_with(
        GENERAL,
        vec![message(GENERAL, 11, ME), message(GENERAL, 12, ME)],
    );
    let start = |desk: &mut Desk, n: u64| {
        desk.say(ChatAction::StartEdit {
            channel: id(GENERAL),
            message: id(n),
        });
    };
    let write = |desk: &mut Desk, text: &str| {
        desk.say(ChatAction::EditTyped {
            channel: id(GENERAL),
            text: text.into(),
        });
    };
    let held = |desk: &Desk| {
        let typed = desk.model.chat.composer.typed_edit(&id(GENERAL));
        typed.map(str::to_owned)
    };
    write(&mut desk, "nothing is open");
    assert_eq!(held(&desk), None);
    start(&mut desk, 11);
    assert_eq!(held(&desk), None, "it starts with the message's own text");
    write(&mut desk, "better");
    start(&mut desk, 11);
    assert_eq!(
        held(&desk).as_deref(),
        Some("better"),
        "it was open already"
    );
    desk.say(ChatAction::SaveEdit {
        channel: id(GENERAL),
        text: "  ".into(),
    });
    assert_eq!(held(&desk).as_deref(), Some("better"), "nothing was saved");
    start(&mut desk, 12);
    assert_eq!(held(&desk), None, "another message");
    write(&mut desk, "worse");
    desk.say(ChatAction::CancelEdit(id(GENERAL)));
    start(&mut desk, 12);
    assert_eq!(held(&desk), None);
}

#[test]
fn an_open_editor_goes_with_its_message() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 11, ME)]);
    desk.say(ChatAction::StartEdit {
        channel: id(GENERAL),
        message: id(11),
    });
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(11),
        last_message_id: None,
    });
    assert!(desk.model.chat.composer.editing(&id(GENERAL)).is_none());
}

#[test]
fn a_message_is_deleted_after_the_question_and_only_ours_is_asked_about() {
    let mut desk = Desk::connected();
    desk.open_with(
        GENERAL,
        vec![message(GENERAL, 10, MIA), message(GENERAL, 11, ME)],
    );
    let ask = |desk: &mut Desk, n: u64| {
        desk.say(ChatAction::AskDelete {
            channel: id(GENERAL),
            message: id(n),
        });
    };
    ask(&mut desk, 10);
    assert!(desk.model.ui.confirm.is_none());
    ask(&mut desk, 11);
    assert!(desk.act(Action::CancelDialog).chat.is_empty());
    ask(&mut desk, 11);
    let out = desk.act(Action::ConfirmDialog);
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::DeleteMessage { message, .. }] if *message == id(11)));
    desk.chat(ChatEvent::DeleteFailed {
        req_id: 1,
        channel: id(GENERAL),
        error: refused(404, ""),
    });
    assert_eq!(
        notices(&desk),
        ["Failed to delete message: refused with 404"]
    );
}

#[test]
fn nothing_is_asked_about_a_line_on_a_call_or_an_activity_of_ours() {
    let mut desk = Desk::connected();
    let of = |n: u64, kind| Message {
        kind,
        ..message(GENERAL, n, ME)
    };
    desk.open_with(
        GENERAL,
        vec![
            of(10, MessageKind::CallStarted),
            of(11, MessageKind::CallEnded),
            of(12, MessageKind::Activity),
            of(13, MessageKind::Poke),
        ],
    );
    for (n, asks) in [(10, false), (11, false), (12, false), (13, true)] {
        desk.say(ChatAction::AskDelete {
            channel: id(GENERAL),
            message: id(n),
        });
        assert_eq!(desk.model.ui.confirm.is_some(), asks, "{n}");
    }
}

#[test]
fn a_reaction_shows_at_once_and_is_undone_when_refused() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let out = desk.say(ChatAction::React {
        channel: id(GENERAL),
        message: id(10),
        emoji: "👍".into(),
    });
    assert!(matches!(
        &asked(&desk, &out)[..],
        [ChatCommand::ToggleReaction { add: true, .. }]
    ));
    let count = |desk: &Desk| {
        desk.model.chat.messages.window(&id(GENERAL)).rows()[0]
            .reactions
            .len()
    };
    assert_eq!(count(&desk), 1);
    desk.chat(ChatEvent::ReactionFailed {
        channel: id(GENERAL),
        message_id: id(10),
        emoji: "👍".into(),
        added: true,
        error: refused(403, ""),
    });
    assert_eq!(count(&desk), 0);
    assert_eq!(notices(&desk), ["Failed to add reaction: refused with 403"]);

    desk.chat(ChatEvent::ReactionChanged {
        channel: id(GENERAL),
        message_id: id(10),
        emoji: "👍".into(),
        client: id(ANA),
        added: true,
    });
    assert_eq!(count(&desk), 1);
}

#[test]
fn two_quick_clicks_on_a_reaction_that_both_fail_leave_none() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let chips = |desk: &Desk| {
        let rows = desk.model.chat.messages.window(&id(GENERAL)).rows();
        rows[0].reactions.len()
    };
    for _ in 0..2 {
        desk.say(ChatAction::React {
            channel: id(GENERAL),
            message: id(10),
            emoji: "👍".into(),
        });
    }
    assert_eq!(chips(&desk), 0, "taken back again");
    for added in [true, false] {
        desk.chat(ChatEvent::ReactionFailed {
            channel: id(GENERAL),
            message_id: id(10),
            emoji: "👍".into(),
            added,
            error: no_answer(),
        });
    }
    assert_eq!(chips(&desk), 0, "the server has no reaction of ours");
}

#[test]
fn a_send_from_a_chat_of_the_calls_group_changes_no_tab() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    let out = send(&mut desk, GENERAL, "hi");
    assert!(!out.changed.contains(Changed::TABS));
    desk.tab(TabAction::OpenProfile(id(MIA)));
}

fn no_answer() -> RequestError {
    RequestError::NoAnswer("the connection was lost".into())
}

const NO_ANSWER_TEXT: &str = "Failed to send message: the connection was lost";

/// Sends a text and returns the request's number.
fn send_out(desk: &mut Desk, channel: u64, text: &str) -> u64 {
    let out = send(desk, channel, text);
    match asked(desk, &out).last() {
        Some(ChatCommand::SendMessage { req_id, .. }) => *req_id,
        other => panic!("{other:?}"),
    }
}

fn fail(desk: &mut Desk, channel: u64, req_id: u64) -> pylon_client_state::Outcome {
    desk.chat(ChatEvent::SendFailed {
        req_id,
        channel: id(channel),
        error: no_answer(),
    })
}

fn done(desk: &mut Desk, channel: u64, req_id: u64, n: u64) {
    desk.chat(ChatEvent::SendDone {
        req_id,
        channel: id(channel),
        message_id: id(n),
    });
}

fn ours(channel: u64, n: u64, text: &str) -> Message {
    Message {
        content: text.into(),
        ..message(channel, n, ME)
    }
}

fn box_of(desk: &Desk, channel: u64) -> String {
    desk.model.chat.draft_text(&id(channel)).to_owned()
}

fn typed(desk: &mut Desk, channel: u64, text: &str) {
    desk.say(ChatAction::Typed {
        channel: id(channel),
        text: text.into(),
    });
}

#[test]
fn a_text_whose_sending_was_not_answered_leaves_the_box_again_when_it_arrives_after_all() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let req = send_out(&mut desk, GENERAL, "hi");
    let before = desk.model.chat.composer_revision(&id(GENERAL));
    let out = fail(&mut desk, GENERAL, req);
    assert!(out.changed.contains(Changed::COMPOSER | Changed::OVERLAY));
    assert_eq!(box_of(&desk, GENERAL), "hi");
    let given = desk.model.chat.composer_revision(&id(GENERAL));
    assert!(given > before, "the view takes it from there");
    assert_eq!(notices(&desk), [NO_ANSWER_TEXT]);

    let out = desk.arrives(ours(GENERAL, 20, "hi"));
    assert!(out.changed.contains(Changed::COMPOSER | Changed::OVERLAY));
    assert_eq!(box_of(&desk, GENERAL), "");
    assert!(desk.model.chat.composer_revision(&id(GENERAL)) > given);
    assert!(notices(&desk).is_empty());
}

#[test]
fn a_message_that_arrived_before_its_send_failed_is_not_given_back() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let req = send_out(&mut desk, GENERAL, "hi");
    desk.arrives(ours(GENERAL, 20, "hi"));
    let out = fail(&mut desk, GENERAL, req);
    assert_eq!(cues(&out), [Cue::MessageSent]);
    assert_eq!(box_of(&desk, GENERAL), "");
    assert!(notices(&desk).is_empty() && desk.model.chat.sends.is_empty());
}

#[test]
fn a_text_given_back_and_changed_since_stays_when_its_message_arrives() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let req = send_out(&mut desk, GENERAL, "hi");
    fail(&mut desk, GENERAL, req);
    typed(&mut desk, GENERAL, "hi there");
    desk.arrives(ours(GENERAL, 20, "hi"));
    assert_eq!(box_of(&desk, GENERAL), "hi there");
    assert!(notices(&desk).is_empty(), "the message is there");

    // Written anew letter by letter, it is the user's own.
    let req = {
        typed(&mut desk, GENERAL, "");
        send_out(&mut desk, GENERAL, "yes")
    };
    fail(&mut desk, GENERAL, req);
    typed(&mut desk, GENERAL, "ye");
    typed(&mut desk, GENERAL, "yes");
    desk.arrives(ours(GENERAL, 21, "yes"));
    assert_eq!(box_of(&desk, GENERAL), "yes");
}

#[test]
fn a_text_given_back_is_not_touched_by_another_chats_or_another_persons_same_text() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    typed(&mut desk, GAMES, "hi");
    let req = send_out(&mut desk, GENERAL, "hi");
    fail(&mut desk, GENERAL, req);
    desk.arrives(ours(GAMES, 20, "hi"));
    let theirs = Message {
        content: "hi".into(),
        ..message(GENERAL, 21, MIA)
    };
    desk.arrives(theirs);
    assert_eq!(box_of(&desk, GENERAL), "hi");
    assert_eq!(notices(&desk), [NO_ANSWER_TEXT]);
    desk.arrives(ours(GENERAL, 22, "hi"));
    assert_eq!(box_of(&desk, GENERAL), "");
    assert_eq!(box_of(&desk, GAMES), "hi");
}

#[test]
fn a_text_is_not_given_back_over_another_one() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let req = send_out(&mut desk, GENERAL, "hi");
    typed(&mut desk, GENERAL, "next");
    fail(&mut desk, GENERAL, req);
    assert_eq!(box_of(&desk, GENERAL), "next");
    desk.arrives(ours(GENERAL, 20, "hi"));
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert!(notices(&desk).is_empty());
}

fn turn_down(desk: &mut Desk, req_id: u64, error: RequestError) {
    desk.chat(ChatEvent::SendFailed {
        req_id,
        channel: id(GENERAL),
        error,
    });
}

#[test]
fn a_message_that_was_refused_or_failed_here_comes_back_whole_with_the_reason() {
    let local = RequestError::Local("the file has changed".into());
    for (error, reason) in [
        (refused(429, "rate_limited"), "refused with 429"),
        (local, "the file has changed"),
    ] {
        let (mut desk, req, waited) = upload("look");
        turn_down(&mut desk, req, error.clone());
        assert_eq!(box_of(&desk, GENERAL), "look");
        assert_eq!(files_of(&desk, GENERAL), waited);
        assert_eq!(replies_to(&desk), Some(10));
        assert_eq!(
            notices(&desk),
            [format!("Failed to send message: {reason}")]
        );
        // It is nowhere else: what reads the same comes from another device.
        desk.arrives(ours_with_files(12, "look", &[10, 20]));
        assert_eq!(box_of(&desk, GENERAL), "look");
        assert_eq!(files_of(&desk, GENERAL), waited);

        // Over what was written meanwhile the text stays away.
        let (mut desk, req, _) = upload("look");
        typed(&mut desk, GENERAL, "next");
        turn_down(&mut desk, req, error);
        assert_eq!(box_of(&desk, GENERAL), "next");
    }
}

#[test]
fn messages_sent_while_the_connection_is_down_all_come_back_in_their_order_under_one_notice() {
    let lost = |count: usize| match count {
        1 => NO_ANSWER_TEXT.to_owned(),
        _ => format!("Failed to send {count} messages: the connection was lost"),
    };
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let reqs = ["first", "second", "third"].map(|text| send_out(&mut desk, GENERAL, text));
    // A later one may fail before an earlier one.
    for (count, at) in [(1, 0), (2, 2), (3, 1)] {
        fail(&mut desk, GENERAL, reqs[at]);
        assert_eq!(notices(&desk), [lost(count)]);
    }
    assert_eq!(box_of(&desk, GENERAL), "first\n\nsecond\n\nthird");

    // One went out after all: it leaves, and the others stay.
    desk.arrives(ours(GENERAL, 20, "second"));
    assert_eq!(box_of(&desk, GENERAL), "first\n\nthird");
    assert_eq!(notices(&desk), [lost(2)]);
    desk.arrives(ours(GENERAL, 21, "first"));
    assert_eq!(box_of(&desk, GENERAL), "third");
    desk.arrives(ours(GENERAL, 22, "third"));
    assert_eq!(box_of(&desk, GENERAL), "");
    assert!(notices(&desk).is_empty());

    // Once the user writes there the box is theirs.
    let first = send_out(&mut desk, GENERAL, "one");
    let second = send_out(&mut desk, GENERAL, "two");
    fail(&mut desk, GENERAL, first);
    typed(&mut desk, GENERAL, "one!");
    fail(&mut desk, GENERAL, second);
    assert_eq!(box_of(&desk, GENERAL), "one!");
}

/// Saves the open editor's text and returns the request's number.
fn save(desk: &mut Desk, text: &str) -> u64 {
    let out = desk.say(ChatAction::SaveEdit {
        channel: id(GENERAL),
        text: text.into(),
    });
    match asked(desk, &out).last() {
        Some(ChatCommand::EditMessage { req_id, .. }) => *req_id,
        other => panic!("{other:?}"),
    }
}

fn edit(desk: &mut Desk, n: u64) {
    desk.say(ChatAction::StartEdit {
        channel: id(GENERAL),
        message: id(n),
    });
}

fn edit_fails(desk: &mut Desk, req_id: u64) -> pylon_client_state::Outcome {
    desk.chat(ChatEvent::EditFailed {
        req_id,
        channel: id(GENERAL),
        error: no_answer(),
    })
}

#[test]
fn an_edit_that_failed_opens_its_editor_again_with_the_text() {
    let mut desk = Desk::connected();
    let two = vec![message(GENERAL, 10, ME), message(GENERAL, 11, ME)];
    desk.open_with(GENERAL, two);
    let open = |desk: &Desk| desk.model.chat.composer.editing(&id(GENERAL)).cloned();
    let text = |desk: &Desk, n: u64| {
        let composer = &desk.model.chat.composer;
        composer.failed_edit(&id(n)).map(str::to_owned)
    };
    edit(&mut desk, 10);
    let req_id = save(&mut desk, "much better");
    let out = edit_fails(&mut desk, req_id);
    assert!(out.changed.contains(Changed::CHAT_FEED));
    assert_eq!(open(&desk), Some(id(10)));
    assert_eq!(text(&desk, 10).as_deref(), Some("much better"));
    assert_eq!(
        notices(&desk),
        ["Failed to edit message: the connection was lost"]
    );
    // Of two the text of the later stands.
    let first = save(&mut desk, "much better");
    edit(&mut desk, 10);
    let second = save(&mut desk, "best");
    edit_fails(&mut desk, first);
    assert_eq!(open(&desk), None);
    edit_fails(&mut desk, second);
    assert_eq!(text(&desk, 10).as_deref(), Some("best"));

    // Another message is being changed by then: the text waits for its own editor.
    let req_id = save(&mut desk, "best");
    edit(&mut desk, 11);
    edit_fails(&mut desk, req_id);
    assert_eq!(open(&desk), Some(id(11)));
    edit(&mut desk, 10);
    assert_eq!(text(&desk, 10).as_deref(), Some("best"));
    desk.say(ChatAction::CancelEdit(id(GENERAL)));
    assert_eq!(text(&desk, 10), None, "given up");
}

#[test]
fn the_same_text_sent_twice_is_told_apart_by_the_answer() {
    // The first is answered before it arrives: what arrives then is not the second.
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let first = send_out(&mut desk, GENERAL, "hi");
    let second = send_out(&mut desk, GENERAL, "hi");
    done(&mut desk, GENERAL, first, 20);
    desk.arrives(ours(GENERAL, 20, "hi"));
    fail(&mut desk, GENERAL, second);
    assert_eq!(box_of(&desk, GENERAL), "hi");

    // Sent again after no answer: the first arrives, then the second is answered by its own name.
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let first = send_out(&mut desk, GENERAL, "hi");
    fail(&mut desk, GENERAL, first);
    let second = send_out(&mut desk, GENERAL, "hi");
    desk.arrives(ours(GENERAL, 20, "hi"));
    assert_eq!(notices(&desk), [NO_ANSWER_TEXT], "it may be the second");
    done(&mut desk, GENERAL, second, 21);
    assert!(notices(&desk).is_empty(), "so it was the first");
}

#[test]
fn a_cut_off_upload_gives_its_text_back_and_a_message_without_the_file_is_another() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    attach(&mut desk, GENERAL, vec![file("a.txt", 10)]);
    let req = send_out(&mut desk, GENERAL, "look");
    fail(&mut desk, GENERAL, req);
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert!(desk.model.chat.pending_files(&id(GENERAL)).is_empty());
    desk.arrives(ours(GENERAL, 20, "look"));
    assert_eq!(box_of(&desk, GENERAL), "look");
}

/// General open with a message of Mia's and an old one of ours that says "hi", and the number of a
/// "hi" sent after them.
fn hi_again() -> (Desk, u64) {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(11), Some(11))]);
    let held = vec![message(GENERAL, 10, MIA), ours(GENERAL, 11, "hi")];
    desk.open_with(GENERAL, held);
    let req = send_out(&mut desk, GENERAL, "hi");
    (desk, req)
}

/// The connection is back, and the chat's newest page is asked for and comes.
fn newest_page(desk: &mut Desk, messages: Vec<Message>) -> pylon_client_state::Outcome {
    let last = messages.last().and_then(|m| m.id.as_u64());
    let out = desk.ready_with(&[(GENERAL, last, last)], true, None);
    desk.answer_latest(GENERAL, messages, &out.chat)
}

/// The chat leaves its present and its newer messages are asked for and come.
fn newer_page(desk: &mut Desk, messages: Vec<Message>) -> pylon_client_state::Outcome {
    let out = desk.say(ChatAction::JumpTo {
        channel: id(GENERAL),
        message: id(5),
    });
    let around = asked(desk, &out).iter().find_map(|command| match command {
        ChatCommand::LoadAround { req_id, .. } => Some(*req_id),
        _ => None,
    });
    desk.chat(ChatEvent::AroundPage {
        req_id: around.expect("an old message is asked for"),
        channel: id(GENERAL),
        around: id(5),
        result: Ok((vec![message(GENERAL, 5, MIA)], true, false)),
    });
    let out = desk.say(ChatAction::LoadNewer(id(GENERAL)));
    let newer = asked(desk, &out).iter().find_map(|command| match command {
        ChatCommand::LoadNewer { req_id, after, .. } => Some((*req_id, after.clone())),
        _ => None,
    });
    let (req_id, after) = newer.expect("the newer ones are asked for");
    desk.chat(ChatEvent::NewerPage {
        req_id,
        channel: id(GENERAL),
        after,
        result: Ok((messages, true)),
    })
}

type Page = fn(&mut Desk, Vec<Message>) -> pylon_client_state::Outcome;
const PAGES: [Page; 2] = [newest_page, newer_page];

#[test]
fn a_text_given_back_leaves_the_box_when_a_newest_or_newer_page_holds_its_message() {
    for page in PAGES {
        let (mut desk, req) = hi_again();
        fail(&mut desk, GENERAL, req);
        assert_eq!(box_of(&desk, GENERAL), "hi");
        let out = page(
            &mut desk,
            vec![ours(GENERAL, 11, "hi"), ours(GENERAL, 12, "hi")],
        );
        assert!(out.changed.contains(Changed::COMPOSER | Changed::OVERLAY));
        assert_eq!(box_of(&desk, GENERAL), "");
        assert!(notices(&desk).is_empty());
    }
}

#[test]
fn a_message_a_page_held_before_its_send_failed_is_not_given_back() {
    for page in PAGES {
        let (mut desk, req) = hi_again();
        page(
            &mut desk,
            vec![ours(GENERAL, 11, "hi"), ours(GENERAL, 12, "hi")],
        );
        fail(&mut desk, GENERAL, req);
        assert_eq!(box_of(&desk, GENERAL), "");
        assert!(notices(&desk).is_empty());
    }
}

#[test]
fn a_message_from_before_the_send_with_the_same_text_is_not_taken_for_it() {
    for page in PAGES {
        let (mut desk, req) = hi_again();
        fail(&mut desk, GENERAL, req);
        page(
            &mut desk,
            vec![ours(GENERAL, 9, "hi"), ours(GENERAL, 11, "hi")],
        );
        assert_eq!(box_of(&desk, GENERAL), "hi");
        assert_eq!(notices(&desk), [NO_ANSWER_TEXT]);

        let (mut desk, req) = hi_again();
        page(&mut desk, vec![ours(GENERAL, 11, "hi")]);
        fail(&mut desk, GENERAL, req);
        assert_eq!(box_of(&desk, GENERAL), "hi");
    }
}

/// 9 is an older message than 10, though it sorts behind it as text.
#[test]
fn what_was_there_before_the_send_goes_by_the_number_of_the_id() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(9), Some(9))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 9, MIA)]);
    let req = send_out(&mut desk, GENERAL, "hi");
    fail(&mut desk, GENERAL, req);
    newest_page(&mut desk, vec![ours(GENERAL, 10, "hi")]);
    assert_eq!(box_of(&desk, GENERAL), "");
}

#[test]
fn a_message_that_arrived_and_comes_again_in_a_page_is_not_taken_for_a_second_one() {
    let (mut desk, first) = hi_again();
    let second = send_out(&mut desk, GENERAL, "hi");
    desk.arrives(ours(GENERAL, 12, "hi"));
    done(&mut desk, GENERAL, first, 12);
    newest_page(&mut desk, vec![ours(GENERAL, 12, "hi")]);
    fail(&mut desk, GENERAL, second);
    assert_eq!(box_of(&desk, GENERAL), "hi");
    newest_page(
        &mut desk,
        vec![ours(GENERAL, 12, "hi"), ours(GENERAL, 13, "hi")],
    );
    assert_eq!(box_of(&desk, GENERAL), "");
}

#[test]
fn a_page_leaves_other_text_and_another_persons_message_alone() {
    let (mut desk, req) = hi_again();
    typed(&mut desk, GENERAL, "next");
    fail(&mut desk, GENERAL, req);
    assert_eq!(box_of(&desk, GENERAL), "next");
    let theirs = Message {
        content: "hi".into(),
        ..message(GENERAL, 12, MIA)
    };
    newest_page(&mut desk, vec![theirs.clone()]);
    assert_eq!(notices(&desk), [NO_ANSWER_TEXT]);
    newest_page(&mut desk, vec![theirs, ours(GENERAL, 13, "hi")]);
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert!(notices(&desk).is_empty());
}

fn reply_to(desk: &mut Desk, n: u64) {
    desk.say(ChatAction::Reply {
        channel: id(GENERAL),
        message: id(n),
    });
}

fn replies_to(desk: &Desk) -> Option<u64> {
    let reply = desk.model.chat.composer.reply(&id(GENERAL))?;
    reply.message.as_u64()
}

/// A reply to Mia's message that got no answer.
fn lost_reply() -> Desk {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(11), Some(11))]);
    let held = vec![message(GENERAL, 10, MIA), message(GENERAL, 11, ANA)];
    desk.open_with(GENERAL, held);
    reply_to(&mut desk, 10);
    let req = send_out(&mut desk, GENERAL, "hi");
    assert_eq!(replies_to(&desk), None);
    fail(&mut desk, GENERAL, req);
    desk
}

#[test]
fn what_a_lost_text_answered_comes_back_with_it_and_goes_with_it() {
    let mut desk = lost_reply();
    assert_eq!(box_of(&desk, GENERAL), "hi");
    assert_eq!(replies_to(&desk), Some(10));
    let out = send(&mut desk, GENERAL, "hi");
    assert!(matches!(asked(&desk, &out).last(),
        Some(ChatCommand::SendMessage { reply_to: Some(to), .. }) if *to == id(10)));

    let mut desk = lost_reply();
    desk.arrives(ours(GENERAL, 12, "hi"));
    assert_eq!(box_of(&desk, GENERAL), "");
    assert_eq!(replies_to(&desk), None, "the next message is no answer");
}

#[test]
fn a_reply_target_the_user_chose_meanwhile_is_kept() {
    let mut desk = lost_reply();
    reply_to(&mut desk, 11);
    desk.arrives(ours(GENERAL, 12, "hi"));
    assert_eq!(box_of(&desk, GENERAL), "");
    assert_eq!(replies_to(&desk), Some(11));

    let mut desk = Desk::connected();
    desk.open_with(
        GENERAL,
        vec![message(GENERAL, 10, MIA), message(GENERAL, 11, ANA)],
    );
    reply_to(&mut desk, 10);
    let req = send_out(&mut desk, GENERAL, "hi");
    reply_to(&mut desk, 11);
    fail(&mut desk, GENERAL, req);
    assert_eq!(box_of(&desk, GENERAL), "hi");
    assert_eq!(replies_to(&desk), Some(11));
}

#[test]
fn over_other_text_what_a_lost_message_answered_stays_away_too() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    reply_to(&mut desk, 10);
    let req = send_out(&mut desk, GENERAL, "hi");
    typed(&mut desk, GENERAL, "next");
    fail(&mut desk, GENERAL, req);
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert_eq!(replies_to(&desk), None);
}

/// General open with Mia's message, answered with `text` and two files, the first public and renamed;
/// the request's number, and the files as they waited.
fn upload(text: &str) -> (Desk, u64, Vec<PendingFile>) {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    reply_to(&mut desk, 10);
    let on_disk = NewFile {
        source: UploadSource::Path("/tmp/b.txt".into()),
        ..file("b.txt", 20)
    };
    attach(&mut desk, GENERAL, vec![file("a.txt", 10), on_disk]);
    let first = files_of(&desk, GENERAL)[0].id;
    desk.say(ChatAction::EditFile {
        channel: id(GENERAL),
        file: first,
    });
    desk.say(ChatAction::SaveFile {
        name: "notes.txt".into(),
        description: "from today".into(),
        public: true,
    });
    typed(&mut desk, GENERAL, text);
    let waited = files_of(&desk, GENERAL);
    assert_eq!((waited.len(), &waited[0].name[..]), (2, "notes.txt"));
    let req = send_out(&mut desk, GENERAL, text);
    assert!(files_of(&desk, GENERAL).is_empty());
    (desk, req, waited)
}

fn files_of(desk: &Desk, channel: u64) -> Vec<PendingFile> {
    desk.model.chat.pending_files(&id(channel)).to_vec()
}

fn stop(desk: &mut Desk, req_id: u64) -> pylon_client_state::Outcome {
    let out = desk.say(ChatAction::CancelSend(req_id));
    assert!(matches!(&asked(desk, &out)[..],
        [ChatCommand::CancelSend { req_id: r }] if *r == req_id));
    assert!(!desk.model.chat.sends.contains_key(&req_id));
    out
}

/// A message takes two files at most here.
fn replace_second_file(desk: &mut Desk, waited: &[PendingFile]) {
    desk.say(ChatAction::RemoveFile {
        channel: id(GENERAL),
        file: waited[1].id,
    });
    attach(desk, GENERAL, vec![file("c.txt", 5)]);
}

/// Our message as the server has it, with files of these sizes.
fn ours_with_files(n: u64, text: &str, sizes: &[u64]) -> Message {
    let files = sizes.iter().zip(1..).map(|(size, at)| Attachment {
        id: id(100 + at),
        filename: format!("{at}.txt"),
        content_type: "text/plain".into(),
        size: *size,
        url: format!("/files/{at}"),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::File,
    });
    Message {
        attachments: files.collect(),
        ..ours(GENERAL, n, text)
    }
}

fn nothing_waits(desk: &Desk) -> bool {
    box_of(desk, GENERAL).is_empty()
        && files_of(desk, GENERAL).is_empty()
        && replies_to(desk).is_none()
}

#[test]
fn a_stopped_upload_puts_text_files_and_reply_back_as_they_were_and_can_be_sent_again() {
    let (mut desk, req, waited) = upload("look");
    let revision = desk.model.chat.composer_revision(&id(GENERAL));
    let out = stop(&mut desk, req);
    assert_eq!(out.changed, Changed::COMPOSER);
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert!(desk.model.chat.composer_revision(&id(GENERAL)) > revision);
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), Some(10));
    assert!(notices(&desk).is_empty());

    let out = send(&mut desk, GENERAL, "look");
    let commands = asked(&desk, &out);
    let Some(ChatCommand::SendMessage {
        content,
        reply_to,
        attachments,
        ..
    }) = commands.last()
    else {
        panic!("{commands:?}");
    };
    assert_eq!((&content[..], reply_to), ("look", &Some(id(10))));
    let sent: Vec<_> = attachments
        .iter()
        .map(|file| (&file.filename[..], &file.description[..], file.public))
        .collect();
    assert_eq!(
        sent,
        [("notes.txt", "from today", true), ("b.txt", "", false)]
    );
    assert!(nothing_waits(&desk));
}

#[test]
fn a_stopped_upload_without_text_puts_its_files_back() {
    let (mut desk, req, waited) = upload("");
    stop(&mut desk, req);
    assert_eq!(box_of(&desk, GENERAL), "");
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), Some(10));
}

#[test]
fn a_file_attached_after_a_stopped_upload_came_back_has_a_number_of_its_own() {
    let (mut desk, req, waited) = upload("look");
    stop(&mut desk, req);
    replace_second_file(&mut desk, &waited);
    let files = files_of(&desk, GENERAL);
    assert_eq!((files.len(), &files[0]), (2, &waited[0]));
    assert!(waited.iter().all(|held| held.id != files[1].id));
}

#[test]
fn a_stopped_upload_puts_its_files_beside_what_was_typed_meanwhile_and_leaves_the_text_alone() {
    let (mut desk, req, waited) = upload("look");
    typed(&mut desk, GENERAL, "next");
    let revision = desk.model.chat.composer_revision(&id(GENERAL));
    let out = stop(&mut desk, req);
    assert_eq!(out.changed, Changed::COMPOSER);
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert_eq!(desk.model.chat.composer_revision(&id(GENERAL)), revision);
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), Some(10));
    assert!(notices(&desk).is_empty());
}

#[test]
fn a_reply_target_chosen_beside_other_text_is_kept_when_an_upload_is_stopped() {
    let (mut desk, req, waited) = upload("look");
    desk.arrives(message(GENERAL, 11, ANA));
    reply_to(&mut desk, 11);
    typed(&mut desk, GENERAL, "next");
    stop(&mut desk, req);
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), Some(11));
    done(&mut desk, GENERAL, req, 12);
    assert!(files_of(&desk, GENERAL).is_empty());
    assert_eq!(replies_to(&desk), Some(11), "that one never came back");
}

#[test]
fn a_stopped_message_without_files_leaves_other_text_and_its_missing_reply_alone() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    reply_to(&mut desk, 10);
    let req = send_out(&mut desk, GENERAL, "look");
    typed(&mut desk, GENERAL, "next");
    stop(&mut desk, req);
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert_eq!(replies_to(&desk), None);
}

/// An upload of two files in a chat whose messages may take `most` files and `bytes`.
fn upload_within(most: usize, bytes: u64, text: &str) -> (Desk, u64, Vec<PendingFile>) {
    let (mut desk, req, waited) = upload(text);
    desk.model.chat.limits = Some(ServerLimits {
        attachments_per_message: Some(most),
        message_upload_bytes: Some(bytes),
        ..limits()
    });
    (desk, req, waited)
}

fn names_of(desk: &Desk) -> Vec<String> {
    let files = files_of(desk, GENERAL);
    files.into_iter().map(|file| file.name).collect()
}

#[test]
fn the_files_of_a_stopped_upload_come_before_those_attached_meanwhile() {
    for (typed_since, held) in [("", "look"), ("next", "next")] {
        let (mut desk, req, waited) = upload_within(5, 1500, "look");
        attach(&mut desk, GENERAL, vec![file("c.txt", 5), file("d.txt", 5)]);
        let mut expected = waited;
        expected.extend(files_of(&desk, GENERAL));
        typed(&mut desk, GENERAL, typed_since);
        stop(&mut desk, req);
        assert_eq!(files_of(&desk, GENERAL), expected);
        assert_eq!(box_of(&desk, GENERAL), held);
        assert_eq!(replies_to(&desk), Some(10));
        assert!(notices(&desk).is_empty());

        // It went out after all: what came back goes, what was attached stays.
        done(&mut desk, GENERAL, req, 12);
        assert_eq!(names_of(&desk), ["c.txt", "d.txt"]);
        assert_eq!(box_of(&desk, GENERAL), typed_since);
        assert_eq!(replies_to(&desk), None);
    }
}

#[test]
fn files_of_a_stopped_upload_that_no_longer_fit_are_named_and_the_new_ones_stay() {
    // One place left, for the first.
    let (mut desk, req, _) = upload("look");
    attach(&mut desk, GENERAL, vec![file("c.txt", 5)]);
    let out = stop(&mut desk, req);
    assert!(out.changed.contains(Changed::COMPOSER | Changed::OVERLAY));
    assert_eq!(names_of(&desk), ["notes.txt", "c.txt"]);
    assert_eq!(
        notices(&desk),
        ["Couldn't attach file: A message can carry at most 2 files."]
    );
    done(&mut desk, GENERAL, req, 12);
    assert_eq!(names_of(&desk), ["c.txt"]);

    // No place left: the text still comes back.
    let (mut desk, req, _) = upload("look");
    let new = vec![file("c.txt", 5), file("d.txt", 5)];
    attach(&mut desk, GENERAL, new);
    stop(&mut desk, req);
    assert_eq!(names_of(&desk), ["c.txt", "d.txt"]);
    assert_eq!(
        notices(&desk),
        ["2 files weren't attached. A message can carry at most 2 files."]
    );
    assert_eq!(box_of(&desk, GENERAL), "look");

    // Bytes left for the first of 10, and then not for the second of 20.
    let (mut desk, req, _) = upload_within(5, 1015, "look");
    attach(&mut desk, GENERAL, vec![file("big.txt", 1000)]);
    stop(&mut desk, req);
    assert_eq!(names_of(&desk), ["notes.txt", "big.txt"]);
    assert_eq!(
        notices(&desk),
        ["Couldn't attach file: b.txt would take this message past the 1015 B upload limit."]
    );
}

#[test]
fn nothing_of_a_stopped_upload_comes_back_when_neither_text_nor_a_file_can() {
    let (mut desk, req, _) = upload("look");
    attach(&mut desk, GENERAL, vec![file("c.txt", 5), file("d.txt", 5)]);
    typed(&mut desk, GENERAL, "next");
    stop(&mut desk, req);
    assert_eq!(names_of(&desk), ["c.txt", "d.txt"]);
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert_eq!(replies_to(&desk), None, "the user's message is no answer");
    assert_eq!(notices(&desk).len(), 1);
}

/// Beside text of the user's own, what came back is known by itself, however the text goes on.
#[test]
fn files_that_came_back_beside_other_text_leave_again_when_the_message_went_out_after_all() {
    let (mut desk, req, _) = upload("look");
    typed(&mut desk, GENERAL, "next");
    stop(&mut desk, req);
    typed(&mut desk, GENERAL, "next one");
    desk.arrives(ours_with_files(12, "look", &[10, 20]));
    assert_eq!(box_of(&desk, GENERAL), "next one");
    assert!(files_of(&desk, GENERAL).is_empty());
    assert_eq!(replies_to(&desk), None);

    // Sent with the user's own text, they are that message's.
    let (mut desk, req, waited) = upload("look");
    typed(&mut desk, GENERAL, "next");
    stop(&mut desk, req);
    let next = send_out(&mut desk, GENERAL, "next");
    done(&mut desk, GENERAL, req, 12);
    stop(&mut desk, next);
    assert_eq!(box_of(&desk, GENERAL), "next");
    assert_eq!(files_of(&desk, GENERAL), waited);
}

#[test]
fn two_stopped_uploads_put_the_files_of_both_back() {
    let (mut desk, first, waited) = upload_within(5, 1500, "look");
    attach(&mut desk, GENERAL, vec![file("c.txt", 5)]);
    let mut expected = files_of(&desk, GENERAL);
    let second = send_out(&mut desk, GENERAL, "more");
    stop(&mut desk, first);
    stop(&mut desk, second);
    expected.extend(waited);
    assert_eq!(files_of(&desk, GENERAL), expected);
    assert_eq!(box_of(&desk, GENERAL), "look");
    // The second alone went out after all.
    done(&mut desk, GENERAL, second, 12);
    assert_eq!(names_of(&desk), ["notes.txt", "b.txt"]);
    assert_eq!(box_of(&desk, GENERAL), "look");
}

#[test]
fn a_reply_target_chosen_meanwhile_is_kept_when_an_upload_is_stopped() {
    let (mut desk, req, waited) = upload("look");
    desk.arrives(message(GENERAL, 11, ANA));
    reply_to(&mut desk, 11);
    stop(&mut desk, req);
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), Some(11));
}

#[test]
fn an_upload_the_server_has_already_puts_nothing_back_when_it_is_stopped() {
    let (mut desk, req, _) = upload("look");
    desk.arrives(ours_with_files(12, "look", &[10, 20]));
    stop(&mut desk, req);
    assert!(nothing_waits(&desk));

    let (mut desk, req, _) = upload("look");
    done(&mut desk, GENERAL, req, 12);
    let out = desk.say(ChatAction::CancelSend(req));
    assert!(out.chat.is_empty() && out.changed == Changed::EMPTY);
    assert!(nothing_waits(&desk));
}

/// The word that the server has the message comes after the user stopped it: by its answer, as a
/// message, in a page, and in both orders.
#[test]
fn what_a_stop_that_came_too_late_put_back_leaves_the_composer_again() {
    type Word = fn(&mut Desk, u64, Message);
    let words: [Word; 5] = [
        |desk, req, _| done(desk, GENERAL, req, 12),
        |desk, _, message| drop(desk.arrives(message)),
        |desk, _, message| drop(newest_page(desk, vec![message])),
        |desk, req, message| {
            done(desk, GENERAL, req, 12);
            desk.arrives(message);
        },
        |desk, req, message| {
            desk.arrives(message);
            done(desk, GENERAL, req, 12);
        },
    ];
    for text in ["look", ""] {
        for (at, word) in words.iter().enumerate() {
            let (mut desk, req, _) = upload(text);
            stop(&mut desk, req);
            word(&mut desk, req, ours_with_files(12, text, &[10, 20]));
            assert!(nothing_waits(&desk), "{text:?}, {at}");
            assert!(send(&mut desk, GENERAL, "").chat.is_empty());
        }
    }
}

/// The word that the server has the message comes after the user stopped it and went on writing:
/// sending the box must not post its files a second time.
#[test]
fn files_and_reply_leave_again_when_a_stop_came_too_late_though_the_text_was_changed() {
    type Word = fn(&mut Desk, u64, Message);
    let words: [Word; 3] = [
        |desk, req, _| done(desk, GENERAL, req, 12),
        |desk, _, message| drop(desk.arrives(message)),
        |desk, _, message| drop(newest_page(desk, vec![message])),
    ];
    // A message of files alone leaves the box empty, so whatever is typed then is the user's too.
    for text in ["look", ""] {
        for (at, word) in words.iter().enumerate() {
            let (mut desk, req, _) = upload(text);
            stop(&mut desk, req);
            typed(&mut desk, GENERAL, "look here");
            word(&mut desk, req, ours_with_files(12, text, &[10, 20]));
            assert_eq!(box_of(&desk, GENERAL), "look here", "{text:?}, {at}");
            assert!(files_of(&desk, GENERAL).is_empty(), "{text:?}, {at}");
            assert_eq!(replies_to(&desk), None, "{text:?}, {at}");
        }
    }
    // Typed back to what it was, it is the user's text all the same.
    let (mut desk, req, _) = upload("look");
    stop(&mut desk, req);
    typed(&mut desk, GENERAL, "looks");
    typed(&mut desk, GENERAL, "look");
    done(&mut desk, GENERAL, req, 12);
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert!(files_of(&desk, GENERAL).is_empty());
}

#[test]
fn a_reply_target_the_user_chose_since_the_stop_stays_when_the_message_went_out() {
    // The one that came back, chosen again.
    let (mut desk, req, _) = upload("look");
    stop(&mut desk, req);
    desk.say(ChatAction::CancelReply(id(GENERAL)));
    reply_to(&mut desk, 10);
    done(&mut desk, GENERAL, req, 12);
    assert_eq!(replies_to(&desk), Some(10));
    assert!(files_of(&desk, GENERAL).is_empty());

    // Another one, beside a changed text.
    let (mut desk, req, _) = upload("look");
    stop(&mut desk, req);
    desk.arrives(message(GENERAL, 11, ANA));
    reply_to(&mut desk, 11);
    typed(&mut desk, GENERAL, "look here");
    done(&mut desk, GENERAL, req, 12);
    assert_eq!(replies_to(&desk), Some(11));
    assert!(files_of(&desk, GENERAL).is_empty());
}

#[test]
fn what_the_user_did_with_a_stopped_message_since_stays_when_it_went_out_after_all() {
    // Another file: that one stays, and the one that came back with the message leaves.
    let (mut desk, req, waited) = upload("look");
    stop(&mut desk, req);
    replace_second_file(&mut desk, &waited);
    typed(&mut desk, GENERAL, "look here");
    done(&mut desk, GENERAL, req, 12);
    assert_eq!(box_of(&desk, GENERAL), "look here");
    let left = files_of(&desk, GENERAL);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "c.txt");
}

#[test]
fn a_late_answer_to_a_stopped_message_does_not_touch_the_one_sent_after_it() {
    let (mut desk, first, waited) = upload("look");
    stop(&mut desk, first);
    let second = send_out(&mut desk, GENERAL, "look");
    // It reads like both: the answer says which it is.
    desk.arrives(ours_with_files(12, "look", &[10, 20]));
    done(&mut desk, GENERAL, first, 12);
    stop(&mut desk, second);
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert_eq!(files_of(&desk, GENERAL), waited);
}

#[test]
fn files_put_back_are_not_taken_by_another_message_of_files_alone() {
    let (mut desk, req, waited) = upload("");
    stop(&mut desk, req);
    desk.arrives(ours_with_files(12, "", &[10, 21]));
    assert_eq!(files_of(&desk, GENERAL), waited);
}

#[test]
fn an_upload_stopped_in_a_chat_that_is_not_on_screen_waits_there() {
    let (mut desk, req, waited) = upload("look");
    desk.open(GAMES);
    typed(&mut desk, GAMES, "here");
    stop(&mut desk, req);
    assert_eq!(box_of(&desk, GAMES), "here");
    assert!(files_of(&desk, GAMES).is_empty());
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert_eq!(files_of(&desk, GENERAL), waited);
    desk.open(GENERAL);
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), Some(10));
}

#[test]
fn stopping_an_upload_after_the_session_ended_does_nothing() {
    let (mut desk, req, _) = upload("look");
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    let out = desk.say(ChatAction::CancelSend(req));
    assert!(out.chat.is_empty() && out.changed == Changed::EMPTY);
    assert!(files_of(&desk, GENERAL).is_empty());
    assert_eq!(box_of(&desk, GENERAL), "");
}

#[test]
fn an_upload_of_a_channel_that_is_gone_puts_nothing_back() {
    let (mut desk, req, _) = upload("look");
    let mut dir = (*sample_directory()).clone();
    dir.channels.retain(|channel| channel.id != id(GENERAL));
    desk.event(ClientEvent::Directory(Arc::new(dir)));
    stop(&mut desk, req);
    assert!(files_of(&desk, GENERAL).is_empty());
    assert_eq!(box_of(&desk, GENERAL), "");
}

#[test]
fn what_a_lost_text_answered_goes_when_it_arrives_though_the_text_was_changed() {
    // Typed back to what it was, the text is the user's all the same.
    for written in ["hi there", "hi"] {
        let mut desk = lost_reply();
        typed(&mut desk, GENERAL, "hi there");
        typed(&mut desk, GENERAL, written);
        desk.arrives(ours(GENERAL, 12, "hi"));
        assert_eq!(box_of(&desk, GENERAL), written);
        assert_eq!(replies_to(&desk), None, "{written:?}");
    }

    // Unless the user chose it since, the same one again included.
    for chosen in [10, 11] {
        let mut desk = lost_reply();
        desk.say(ChatAction::CancelReply(id(GENERAL)));
        reply_to(&mut desk, chosen);
        typed(&mut desk, GENERAL, "hi there");
        desk.arrives(ours(GENERAL, 12, "hi"));
        assert_eq!(replies_to(&desk), Some(chosen));
    }
}

fn deleted(desk: &mut Desk, channel: u64, n: u64) -> pylon_client_state::Outcome {
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(channel),
        message_id: id(n),
        last_message_id: None,
    })
}

/// What the server says to an answer to a message it does not have.
fn answered_is_gone() -> RequestError {
    RequestError::Refused {
        status: 400,
        code: "invalid_request".into(),
        message: "Referenced message not found".into(),
    }
}

/// The reply target and the number of files of the message that went out last.
fn sent_as(desk: &Desk, out: &pylon_client_state::Outcome) -> (Option<u64>, usize) {
    match asked(desk, out).last() {
        Some(ChatCommand::SendMessage {
            reply_to,
            attachments,
            ..
        }) => (
            reply_to.as_ref().and_then(|to| to.as_u64()),
            attachments.len(),
        ),
        other => panic!("{other:?}"),
    }
}

const DELETED_WHILE_REPLYING: &str = "The message you were replying to was deleted.";
const REFUSED_AS_DELETED: &str = "Failed to send message: the message you replied to was deleted";

#[test]
fn a_reply_ends_when_its_message_is_deleted_and_what_was_written_goes_out_as_a_message() {
    let mut desk = Desk::connected();
    let held = vec![message(GENERAL, 10, MIA), message(GENERAL, 11, ANA)];
    desk.open_with(GENERAL, held);
    typed(&mut desk, GENERAL, "look");
    reply_to(&mut desk, 10);
    attach(&mut desk, GENERAL, vec![file("a.txt", 10)]);
    let revision = desk.model.chat.composer_revision(&id(GENERAL));

    deleted(&mut desk, GENERAL, 11);
    assert_eq!(replies_to(&desk), Some(10), "that was another message");
    assert!(notices(&desk).is_empty());

    let out = deleted(&mut desk, GENERAL, 10);
    assert!(out.changed.contains(Changed::COMPOSER | Changed::OVERLAY));
    assert_eq!(replies_to(&desk), None);
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert_eq!(
        desk.model.chat.composer_revision(&id(GENERAL)),
        revision,
        "the box is not filled anew under the user's caret"
    );
    assert_eq!(files_of(&desk, GENERAL).len(), 1);
    assert_eq!(notices(&desk), [DELETED_WHILE_REPLYING]);
    // Told again, it is nothing new.
    let out = deleted(&mut desk, GENERAL, 10);
    assert!(!out.changed.contains(Changed::OVERLAY));

    let out = send(&mut desk, GENERAL, "look");
    assert_eq!(sent_as(&desk, &out), (None, 1));
}

#[test]
fn a_reply_waiting_in_a_chat_that_is_not_open_ends_with_its_message_too() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    typed(&mut desk, GENERAL, "look");
    reply_to(&mut desk, 10);
    desk.open_with(GAMES, vec![message(GAMES, 20, MIA)]);
    desk.say(ChatAction::Reply {
        channel: id(GAMES),
        message: id(20),
    });
    deleted(&mut desk, GENERAL, 10);
    let chat = &desk.model.chat;
    let draft = chat.drafts.get(&GENERAL.to_string()).expect("the text");
    assert_eq!((draft.text.as_str(), &draft.reply_to), ("look", &None));
    assert!(chat.composer.reply(&id(GENERAL)).is_none());
    assert!(chat.composer.reply(&id(GAMES)).is_some());
}

#[test]
fn a_message_refused_because_what_it_answers_is_gone_comes_back_as_an_ordinary_one() {
    let (mut desk, req, waited) = upload("look");
    turn_down(&mut desk, req, answered_is_gone());
    assert_eq!(box_of(&desk, GENERAL), "look");
    assert_eq!(files_of(&desk, GENERAL), waited);
    assert_eq!(replies_to(&desk), None);
    assert_eq!(notices(&desk), [REFUSED_AS_DELETED]);
    // The word of the deletion may come after the refusal.
    deleted(&mut desk, GENERAL, 10);
    assert_eq!(notices(&desk), [REFUSED_AS_DELETED]);
    let out = send(&mut desk, GENERAL, "look");
    assert_eq!(sent_as(&desk, &out), (None, 2));

    // Or before it, while the message is on its way.
    let (mut desk, req, _) = upload("look");
    deleted(&mut desk, GENERAL, 10);
    assert!(notices(&desk).is_empty(), "the composer answers nothing");
    turn_down(&mut desk, req, answered_is_gone());
    assert_eq!(
        (box_of(&desk, GENERAL).as_str(), replies_to(&desk)),
        ("look", None)
    );
    assert_eq!(notices(&desk), [REFUSED_AS_DELETED]);
}

#[test]
fn a_refused_reply_takes_the_same_reply_out_of_the_box_and_leaves_another() {
    for (chosen, left) in [(10, None), (11, Some(11))] {
        let mut desk = Desk::connected();
        let held = vec![message(GENERAL, 10, MIA), message(GENERAL, 11, ANA)];
        desk.open_with(GENERAL, held);
        reply_to(&mut desk, 10);
        let req = send_out(&mut desk, GENERAL, "hi");
        typed(&mut desk, GENERAL, "next");
        reply_to(&mut desk, chosen);
        turn_down(&mut desk, req, answered_is_gone());
        assert_eq!(box_of(&desk, GENERAL), "next");
        assert_eq!(replies_to(&desk), left);
    }
}

#[test]
fn a_message_whose_answer_was_lost_comes_back_without_a_reply_to_what_was_deleted_since() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    reply_to(&mut desk, 10);
    let req = send_out(&mut desk, GENERAL, "hi");
    deleted(&mut desk, GENERAL, 10);
    fail(&mut desk, GENERAL, req);
    assert_eq!(
        (box_of(&desk, GENERAL).as_str(), replies_to(&desk)),
        ("hi", None)
    );

    // Deleted after it came back, it leaves the text, which still goes when its message arrives.
    let mut desk = lost_reply();
    deleted(&mut desk, GENERAL, 10);
    assert_eq!(
        (box_of(&desk, GENERAL).as_str(), replies_to(&desk)),
        ("hi", None)
    );
    desk.arrives(ours(GENERAL, 12, "hi"));
    assert_eq!(box_of(&desk, GENERAL), "");
}
