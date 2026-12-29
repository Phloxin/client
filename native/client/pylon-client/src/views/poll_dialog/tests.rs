//! The dialog, the poll that waits in the composer and what the menus offer of polls, in the whole
//! window.

use std::time::{Duration, Instant};

use gpui::{ExternalPaths, FileDropEvent, TestAppContext};
use pylon_chat_api::{ChatEvent, ServerLimits, UploadSource};
use pylon_client_state::{
    ChatAction, HostChange, OpenMenu, TabAction, WindowHost,
    chat::desk::NewFile,
    polls::text::{ATTACH_BLOCKED, POLL_BLOCKED},
};

use super::*;
use crate::views::test_window::{GENERAL, TestWindow, connected, id_of, open};

const HOUR: u64 = 60 * 60 * 1000;

fn limits() -> ServerLimits {
    ServerLimits {
        message_content_chars: Some(10),
        poll_question_chars: Some(300),
        poll_answer_chars: Some(20),
        poll_min_answers: Some(2),
        poll_max_answers: Some(4),
        poll_min_duration_ms: Some(HOUR),
        poll_max_duration_ms: Some(7 * 24 * HOUR),
        ..ServerLimits::default()
    }
}

/// General's chat on a server that has polls.
fn chat(cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut model = connected();
    let _ = model.chat_event(1, ChatEvent::ServerLimits(limits()), Instant::now());
    let window = WindowHost {
        focused: true,
        ..model.host.window
    };
    let _ = model.host(HostChange::Window(window), Instant::now());
    let mut w = open(model, cx);
    w.cx.update(|window, _| window.activate_window());
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w
}

/// With the dialog opened from the "+".
fn dialog(cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut w = chat(cx);
    w.click("composer-plus");
    w.click("poll");
    assert!(w.shows("poll-dialog"));
    w
}

fn form(w: &TestWindow<'_>) -> pylon_client_state::polls::PollForm {
    w.model(|m| m.polls.dialog.as_ref().expect("the dialog").form.clone())
}

fn texts(w: &TestWindow<'_>) -> Vec<String> {
    form(w).options.iter().map(|o| o.text.clone()).collect()
}

/// The question and two options, typed with nothing but the keyboard, up to the last Enter.
fn fill(w: &mut TestWindow<'_>) {
    w.type_text("Which evening?");
    w.keys("enter");
    w.type_text("Friday");
    w.keys("enter");
    w.type_text("Sunday");
}

fn waits(w: &TestWindow<'_>) -> bool {
    w.model(|m| m.polls.waiting(&id_of(GENERAL)).is_some())
}

#[gpui::test]
fn a_poll_is_written_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    fill(&mut w);
    assert_eq!(form(&w).question, "Which evening?");
    assert_eq!(texts(&w), ["Friday", "Sunday"]);
    // After the last filled option Enter makes a row, and in an empty last one it saves.
    w.keys("enter");
    assert!(w.shows("poll-dialog-option-3"));
    w.keys("enter");
    assert!(!w.shows("poll-dialog") && waits(&w));
    assert!(w.shows("waiting-poll"));
    w.type_text("hello");
    let draft = w.model(|m| m.chat.draft_text(&id_of(GENERAL)).to_owned());
    assert_eq!(draft, "hello", "the box has the keyboard");
}

#[gpui::test]
fn a_question_stays_as_it_is_typed(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    w.type_text("Is **this** for <@2>?");
    w.keys("shift-enter");
    w.type_text("Or not");
    assert_eq!(form(&w).question, "Is **this** for <@2>? Or not");
}

#[gpui::test]
fn rows_come_and_go_between_what_the_server_takes(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    assert!(!w.shows("poll-dialog-remove-1"), "two is the least");
    w.click("poll-dialog-add");
    w.type_text("third");
    w.click("poll-dialog-add");
    w.type_text("fourth");
    assert_eq!(texts(&w), ["", "", "third", "fourth"]);
    assert!(!w.shows("poll-dialog-add"), "four is the most");
    w.click("poll-dialog-remove-3");
    assert_eq!(texts(&w), ["", "", "fourth"]);
    // The one in its place has the keyboard.
    w.type_text("!");
    assert_eq!(texts(&w)[2], "fourth!");
}

#[gpui::test]
fn a_save_with_mistakes_shows_them_and_goes_to_the_first(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    w.click("poll-dialog-save");
    assert!(w.shows("poll-dialog-wrong-Question") && w.shows("poll-dialog-wrong-Options"));
    w.type_text("Which?");
    assert_eq!(form(&w).question, "Which?");
    assert!(!w.shows("poll-dialog-wrong-Question"));
    w.keys("enter");
    w.type_text("same");
    w.keys("enter");
    w.type_text("Same");
    assert!(w.shows("poll-dialog-wrong-2") && !w.shows("poll-dialog-wrong-1"));
    assert!(!waits(&w));
}

#[gpui::test]
fn a_mistake_shows_once_its_field_is_left(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    assert!(!w.shows("poll-dialog-wrong-Question"));
    w.keys("tab");
    assert!(w.shows("poll-dialog-wrong-Question"));
}

#[gpui::test]
fn a_duration_is_picked_with_the_pointer_or_the_arrows(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    assert!(w.shows("poll-dialog-duration-24 h-chosen"));
    assert!(!w.shows("poll-dialog-duration-14 d"), "longer than allowed");
    w.click("poll-dialog-duration-7 d");
    assert_eq!(form(&w).duration_ms, 7 * 24 * HOUR);
    // Around the end to the first.
    w.keys("right");
    assert!(w.shows("poll-dialog-duration-1 h-chosen"));
    w.keys("left left");
    assert_eq!(form(&w).duration_ms, 3 * 24 * HOUR);
    assert!(w.shows("poll-dialog-closes"));
}

#[gpui::test]
fn two_of_the_switches_lock_each_other(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    w.click("poll-dialog-multi");
    assert!(form(&w).multi && w.shows("poll-dialog-multi-on"));
    w.click("poll-dialog-custom");
    assert!(form(&w).custom && w.shows("poll-dialog-anonymous-locked"));
    w.click("poll-dialog-anonymous");
    assert!(!form(&w).anonymous);
    w.click("poll-dialog-custom-on");
    w.click("poll-dialog-anonymous");
    assert!(form(&w).anonymous && w.shows("poll-dialog-custom-locked"));
}

#[gpui::test]
fn the_dialog_is_given_up_with_its_button_escape_or_a_press_beside_it(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    for way in 0..4 {
        match way {
            0 => w.click("poll-dialog-cancel"),
            1 => w.keys("escape"),
            // From an option's field too.
            2 => w.keys("enter escape"),
            _ => w.click_at(point(px(20.0), px(400.0)), MouseButton::Left, 1),
        }
        assert!(!w.shows("poll-dialog") && !waits(&w), "{way}");
        assert!(w.model(|m| m.polls.dialog.is_none()));
        w.act(Action::Poll(PollAction::Open(id_of(GENERAL))));
        assert!(w.shows("poll-dialog"));
    }
}

#[gpui::test]
fn an_options_emoji_is_picked_over_the_dialog_and_taken_away_again(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    w.click("poll-dialog-emoji-2");
    assert!(w.shows("emoji-popover") && !w.shows("emoji-popover-clear"));
    w.click("emoji-grinning_face");
    let picked = form(&w).options[1].emoji.clone();
    assert!(picked.as_deref() == Some("😀") && !w.shows("emoji-popover"));
    assert!(w.shows("poll-dialog"));

    w.click("poll-dialog-emoji-2");
    // Escape is the picker's first.
    w.keys("escape");
    assert!(!w.shows("emoji-popover") && w.shows("poll-dialog"));
    assert_eq!(form(&w).options[1].emoji, picked);

    w.click("poll-dialog-emoji-2");
    w.click("emoji-popover-clear");
    assert_eq!(form(&w).options[1].emoji, None);
    assert!(!w.shows("emoji-popover"));
}

#[gpui::test]
fn the_dialog_covers_the_window_and_fits_a_low_one(cx: &mut TestAppContext) {
    let mut w = dialog(cx);
    let body = w.bounds("poll-dialog").unwrap();
    assert!((body.center().x - px(640.0)).abs() < px(2.0), "{body:?}");
    w.cx.simulate_resize(gpui::size(px(900.0), px(420.0)));
    w.cx.run_until_parked();
    let save = w.bounds("poll-dialog-save").unwrap();
    assert!(save.bottom() < px(420.0), "{save:?}");
    assert!(w.bounds("poll-dialog").unwrap().top() > px(0.0));
}

// ── The poll that waits ────────────────────────────────────────────────────

fn with_waiting(cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut w = dialog(cx);
    fill(&mut w);
    w.click("poll-dialog-save");
    assert!(w.shows("waiting-poll"));
    w
}

#[gpui::test]
fn a_waiting_poll_is_changed_with_its_pencil_and_dropped_with_its_cross(cx: &mut TestAppContext) {
    let mut w = with_waiting(cx);
    assert!(w.shows("waiting-poll-line: 2 options · closes 24 h after you send it"));
    w.click("waiting-poll-edit");
    assert!(w.shows("poll-dialog"));
    assert!(w.model(|m| m.polls.dialog.as_ref().unwrap().editing));
    // The caret is after the question.
    w.keys("backspace");
    assert_eq!(form(&w).question, "Which evening");
    w.keys("escape");
    let question = |w: &TestWindow<'_>| {
        w.model(|m| {
            m.polls
                .waiting(&id_of(GENERAL))
                .unwrap()
                .form
                .question
                .clone()
        })
    };
    assert_eq!(question(&w), "Which evening?", "given up, it is as it was");
    w.click("waiting-poll-remove");
    assert!(!waits(&w) && !w.shows("waiting-poll"));
    w.type_text("a");
    assert_eq!(
        w.model(|m| m.chat.draft_text(&id_of(GENERAL)).to_owned()),
        "a"
    );
}

#[gpui::test]
fn a_poll_is_sent_from_an_empty_box_and_stays_until_the_server_has_it(cx: &mut TestAppContext) {
    let mut w = with_waiting(cx);
    // Up does not go to the last message: the box is not empty.
    w.keys("up");
    assert!(w.model(|m| m.chat.composer.editing(&id_of(GENERAL)).is_none()));
    w.keys("enter");
    let sending = w.model(|m| m.polls.waiting(&id_of(GENERAL)).unwrap().sending);
    assert!(sending.is_some() && w.shows("waiting-poll-line: Sending…"));
    // On its way it is neither changed nor dropped.
    w.click("waiting-poll-edit");
    w.click("waiting-poll-remove");
    assert!(waits(&w) && !w.shows("poll-dialog"));
}

#[gpui::test]
fn a_waiting_poll_takes_no_file_and_no_text_that_would_become_one(cx: &mut TestAppContext) {
    let mut w = with_waiting(cx);
    let long = gpui::ClipboardItem::new_string("far too long for a message".into());
    w.cx.write_to_clipboard(long);
    w.keys("ctrl-v");
    let said = |w: &TestWindow<'_>| w.model(|m| m.ui.notices.last().map(|n| n.text.clone()));
    let paste = pylon_client_state::polls::text::PASTE_BLOCKED;
    assert_eq!(said(&w).as_deref(), Some(paste));

    let at = w.at(&format!("chat-feed-{GENERAL}"));
    let wide = |w: &mut TestWindow<'_>| {
        let paths = ExternalPaths(["/tmp/a.txt".into()].into_iter().collect());
        w.cx.simulate_event(FileDropEvent::Entered {
            position: at,
            paths,
        });
        w.cx.run_until_parked();
        let width = w.bounds("drop-overlay").unwrap().size.width;
        w.cx.simulate_event(FileDropEvent::Exited);
        w.cx.run_until_parked();
        width
    };
    let refuses = wide(&mut w);
    w.click("waiting-poll-remove");
    assert!(wide(&mut w) < refuses, "the longer words say why not");
}

// ── The menus ──────────────────────────────────────────────────────────────

/// Presses an item of the "+" menu.
fn plus(w: &mut TestWindow<'_>, item: &str) {
    w.click("composer-plus");
    w.click(item);
}

/// The menu is still there: an item that is off does nothing.
fn plus_is_open(w: &TestWindow<'_>) -> bool {
    w.model(|m| matches!(m.ui.open_menu, Some(OpenMenu::Attach(_))))
}

/// What the model has to say of an item that is off, if a tooltip comes up over it.
fn says(w: &mut TestWindow<'_>, item: &str) -> Option<&'static str> {
    let at = w.at(item);
    w.cx.simulate_mouse_move(at, None, Default::default());
    w.cx.executor().advance_clock(Duration::from_secs(1));
    w.cx.run_until_parked();
    w.shows("tooltip").then(|| {
        w.model(|m| match item {
            "poll" => m.poll_blocked(&id_of(GENERAL)),
            _ => m.attach_blocked(&id_of(GENERAL)),
        })
        .expect("a reason")
    })
}

#[gpui::test]
fn a_poll_cannot_be_made_while_files_wait_or_on_a_server_without_polls(cx: &mut TestAppContext) {
    let mut w = chat(cx);
    let bytes: &[u8] = b"text";
    w.act(Action::Chat(ChatAction::Attach {
        channel: id_of(GENERAL),
        files: vec![NewFile {
            name: "a.txt".into(),
            content_type: "text/plain".into(),
            size: 4,
            source: UploadSource::Bytes(bytes.into()),
        }],
    }));
    plus(&mut w, "poll");
    assert!(plus_is_open(&w) && !w.shows("poll-dialog"));
    assert_eq!(says(&mut w, "poll"), Some(POLL_BLOCKED));
    assert_eq!(says(&mut w, "attach-file"), None);

    let mut w = open(connected(), cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.click("composer-plus");
    assert!(w.shows("attach-file") && !w.shows("poll"));
}

#[gpui::test]
fn no_file_can_be_attached_while_a_poll_waits_which_the_menu_edits(cx: &mut TestAppContext) {
    let mut w = with_waiting(cx);
    plus(&mut w, "attach-file");
    assert!(plus_is_open(&w) && !w.cx.did_prompt_for_paths());
    assert_eq!(says(&mut w, "attach-file"), Some(ATTACH_BLOCKED));
    assert_eq!(says(&mut w, "poll"), None);
    w.click("poll");
    assert!(w.shows("poll-dialog"));
    assert!(w.model(|m| m.polls.dialog.as_ref().unwrap().editing));
}
