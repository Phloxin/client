use pylon_chat_api::{MessageKind, UploadSource};

use super::super::*;
use super::support::{NOW, id, message};

fn store() -> DraftStore {
    let mut drafts = DraftStore::default();
    drafts.set_scope(Some("scope".to_owned()), NOW);
    drafts
}

const ME: u64 = 1;
const CHAT: u64 = 70;

fn files(count: usize) -> PendingFiles {
    let mut files = PendingFiles::default();
    let new = (0..count)
        .map(|i| NewFile {
            source: UploadSource::Path(format!("f{i}").into()),
            name: format!("f{i}"),
            content_type: "text/plain".to_owned(),
            size: 1,
        })
        .collect();
    files.add(Some(&Default::default()), new).unwrap();
    files
}

#[test]
fn wire_text_has_unix_line_ends_and_nothing_around_it() {
    assert_eq!(wire_text("  a\r\nb\rc\n\nd  \n"), "a\nb\nc\n\nd");
    assert_eq!(wire_text(" \r\n\t"), "");
    assert_eq!(wire_text("<@5> @everyone"), "<@5> @everyone");
}

#[test]
fn a_message_over_the_servers_limit_is_told_in_grouped_numbers() {
    let text = "é".repeat(16_385);
    assert_eq!(
        message_too_long(&text, Some(16_384)).as_deref(),
        Some("Message is 16,385 characters; the limit is 16,384.")
    );
    assert_eq!(message_too_long(&"😀".repeat(16_384), Some(16_384)), None);
    assert_eq!(
        message_too_long(&"a".repeat(1_000_000), Some(999)).as_deref(),
        Some("Message is 1,000,000 characters; the limit is 999.")
    );
    assert_eq!(message_too_long(&text, None), None);
}

#[test]
fn a_paste_past_the_limit_is_told_by_what_is_typed_and_what_is_pasted() {
    assert!(!paste_too_long("  abcd  ", "123456", Some(10)));
    assert!(paste_too_long("  abcd  ", "1234567", Some(10)));
    assert!(!paste_too_long("abcd", &"x".repeat(100), None));
}

#[test]
fn a_reply_is_set_kept_in_the_draft_and_cancelled() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let chat = id(CHAT);
    assert!(!composer.cancel_reply(&mut drafts, &chat, NOW));
    composer.start_reply(&mut drafts, &chat, &message(10, CHAT, 2), NOW);
    assert_eq!(
        composer.reply(&chat),
        Some(&ReplyTarget {
            message: id(10),
            author: id(2)
        })
    );
    assert_eq!(drafts.get("70").unwrap().reply_to, Some(id(10)));
    assert!(composer.cancel_reply(&mut drafts, &chat, NOW));
    assert_eq!(composer.reply(&chat), None);
    assert_eq!(drafts.get("70"), None);
}

#[test]
fn the_drafts_reply_comes_back_when_its_message_is_loaded() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let chat = id(CHAT);
    drafts.set_reply("70", Some(id(10)), NOW);
    drafts.set_text("70", "text", NOW);
    assert_eq!(composer.reply(&chat), None);
    let find = |wanted: &_| (*wanted == id(10)).then(|| id(2));
    composer.restore_reply(&mut drafts, &chat, find, NOW);
    assert_eq!(composer.reply(&chat).unwrap().author, id(2));

    // Not among the loaded rows: dropped from the draft, the text stays.
    composer.restore_reply(&mut drafts, &chat, |_| None, NOW);
    assert_eq!(composer.reply(&chat), None);
    let draft = drafts.get("70").unwrap();
    assert_eq!((draft.text.as_str(), &draft.reply_to), ("text", &None));
    composer.restore_reply(&mut drafts, &chat, |_| Some(id(2)), NOW);
    assert_eq!(composer.reply(&chat), None);
}

#[test]
fn a_blank_box_without_files_sends_nothing() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let mut none = PendingFiles::default();
    let chat = id(CHAT);
    let send = composer.send(&mut drafts, &chat, " \r\n ", &mut none, Some(10), NOW);
    assert_eq!(send, SendCheck::Nothing);
}

#[test]
fn a_mention_alone_or_files_alone_are_not_blank() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let chat = id(CHAT);
    let mut none = PendingFiles::default();
    let send = composer.send(&mut drafts, &chat, "<@5>", &mut none, None, NOW);
    assert!(matches!(send, SendCheck::Send(out) if out.content == "<@5>"));
    let mut two = files(2);
    let send = composer.send(&mut drafts, &chat, "", &mut two, None, NOW);
    assert!(matches!(send, SendCheck::Send(out) if out.attachments.len() == 2));
}

#[test]
fn a_send_over_the_limit_keeps_the_text_the_reply_and_the_files() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let chat = id(CHAT);
    drafts.set_text("70", "abcdef", NOW);
    composer.start_reply(&mut drafts, &chat, &message(10, CHAT, 2), NOW);
    let mut held = files(1);
    let send = composer.send(&mut drafts, &chat, "abcdef", &mut held, Some(5), NOW);
    assert_eq!(
        send,
        SendCheck::TooLong("Message is 6 characters; the limit is 5.".to_owned())
    );
    assert_eq!(held.files().len(), 1);
    assert!(composer.reply(&chat).is_some());
    assert_eq!(drafts.get("70").unwrap().text, "abcdef");
}

#[test]
fn a_send_clears_the_draft_the_reply_and_the_files_at_once() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let chat = id(CHAT);
    drafts.set_text("70", " hi \r\n there ", NOW);
    composer.start_reply(&mut drafts, &chat, &message(10, CHAT, 2), NOW);
    drafts.flush(NOW);
    let mut held = files(1);
    let send = composer.send(
        &mut drafts,
        &chat,
        " hi \r\n there ",
        &mut held,
        Some(100),
        NOW,
    );
    let SendCheck::Send(out) = send else {
        panic!("{send:?}");
    };
    assert_eq!(out.content, "hi \n there");
    assert_eq!(out.reply_to, Some(id(10)));
    assert_eq!(out.attachments[0].filename, "f0");
    assert!(held.is_empty());
    assert_eq!(composer.reply(&chat), None);
    assert_eq!(drafts.get("70"), None);
    assert_eq!(drafts.next_save_ms(), Some(NOW));
}

#[test]
fn only_our_own_plain_messages_can_be_edited() {
    let me = id(ME);
    assert!(can_edit(&message(10, CHAT, ME), &me));
    assert!(!can_edit(&message(10, CHAT, 2), &me));
    let mut composer = Composer::default();
    for kind in [
        MessageKind::Poke,
        MessageKind::CallStarted,
        MessageKind::Activity,
        MessageKind::Interactable,
        MessageKind::Unknown,
    ] {
        let mut held = message(10, CHAT, ME);
        held.kind = kind;
        assert!(!composer.start_edit(&held, &me), "{kind:?}");
    }
    assert_eq!(composer.editing(&id(CHAT)), None);
}

#[test]
fn our_own_messages_can_be_deleted_but_not_what_the_server_wrote_about_a_call_or_an_activity() {
    let me = id(ME);
    for (kind, ours) in [
        (MessageKind::Default, true),
        (MessageKind::Poke, true),
        (MessageKind::Interactable, true),
        (MessageKind::Unknown, true),
        (MessageKind::CallStarted, false),
        (MessageKind::CallEnded, false),
        (MessageKind::Activity, false),
    ] {
        let mut held = message(10, CHAT, ME);
        held.kind = kind;
        assert_eq!(can_delete(&held, &me), ours, "{kind:?}");
        held.author_id = id(2);
        assert!(!can_delete(&held, &me), "{kind:?}");
    }
}

#[test]
fn the_up_arrow_edits_the_last_message_from_an_empty_composer_only() {
    let me = id(ME);
    let chat = id(CHAT);
    let mine = message(10, CHAT, ME);
    let none = PendingFiles::default();
    let mut composer = Composer::default();
    assert!(!composer.edit_last(Some(&mine), &me, " ", &none));
    assert!(!composer.edit_last(Some(&mine), &me, "a", &none));
    assert!(!composer.edit_last(Some(&mine), &me, "", &files(1)));
    assert!(!composer.edit_last(Some(&message(10, CHAT, 2)), &me, "", &none));
    assert!(!composer.edit_last(None, &me, "", &none));
    assert!(composer.edit_last(Some(&mine), &me, "", &none));
    assert_eq!(composer.editing(&chat), Some(&id(10)));
    composer.cancel_edit(&chat);
    assert_eq!(composer.editing(&chat), None);
}

#[test]
fn a_saved_edit_is_checked_for_blank_unchanged_and_over_the_limit() {
    let me = id(ME);
    let chat = id(CHAT);
    let mut composer = Composer::default();
    let open = |composer: &mut Composer| {
        composer.start_edit(&message(10, CHAT, ME), &me);
    };
    open(&mut composer);
    assert_eq!(
        composer.save_edit(&chat, "old", " \n ", None),
        EditCheck::Blank
    );
    assert!(composer.editing(&chat).is_some());
    assert_eq!(
        composer.save_edit(&chat, "one\r\ntwo ", " one\ntwo", Some(1)),
        EditCheck::Unchanged
    );
    assert_eq!(composer.editing(&chat), None);
    open(&mut composer);
    assert_eq!(
        composer.save_edit(&chat, "old", "newer", Some(4)),
        EditCheck::TooLong("Message is 5 characters; the limit is 4.".to_owned())
    );
    assert!(composer.editing(&chat).is_some());
    assert_eq!(
        composer.save_edit(&chat, "old", "  new  ", Some(4)),
        EditCheck::Send("new".to_owned())
    );
    assert_eq!(composer.editing(&chat), None);
}

#[test]
fn a_deleted_message_closes_its_editor_and_a_deleted_channel_takes_all_of_it() {
    let me = id(ME);
    let chat = id(CHAT);
    let mut drafts = store();
    let mut composer = Composer::default();
    composer.start_edit(&message(10, CHAT, ME), &me);
    composer.message_deleted(&chat, &id(9));
    assert!(composer.editing(&chat).is_some());
    composer.message_deleted(&chat, &id(10));
    assert_eq!(composer.editing(&chat), None);

    composer.start_edit(&message(10, CHAT, ME), &me);
    composer.start_reply(&mut drafts, &chat, &message(11, CHAT, 2), NOW);
    drafts.set_text("70", "words", NOW);
    composer.channel_deleted(&mut drafts, &chat, NOW);
    assert_eq!(composer, Composer::default());
    assert_eq!(drafts.get("70"), None);
}

#[test]
fn a_reply_is_dropped_only_with_its_own_message_and_from_a_draft_nobody_opened_yet_too() {
    let mut drafts = store();
    let mut composer = Composer::default();
    let chat = id(CHAT);
    drafts.set_text("70", "words", NOW);
    composer.start_reply(&mut drafts, &chat, &message(10, CHAT, 2), NOW);
    assert!(!composer.drop_reply_to(&mut drafts, &chat, &id(9), NOW));
    assert!(composer.reply(&chat).is_some());

    // As after a start: the draft has it, the composer does not yet.
    let mut composer = Composer::default();
    assert!(composer.drop_reply_to(&mut drafts, &chat, &id(10), NOW));
    let draft = drafts.get("70").unwrap();
    assert_eq!((draft.text.as_str(), &draft.reply_to), ("words", &None));
    assert!(!composer.drop_reply_to(&mut drafts, &chat, &id(10), NOW));
}
