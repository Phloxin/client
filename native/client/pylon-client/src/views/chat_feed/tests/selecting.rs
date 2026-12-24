//! Selecting over several messages: what a drag down or up selects and copies, what becomes of it when
//! messages come, change and go, and how the list scrolls with the pointer at its edge.

use pylon_chat_api::{Poll, PollOption};
use pylon_ui::widgets::markdown_view::SelectedEnd;

use super::*;

const LETTER: f32 = 8.4;
const DAY: u64 = 24 * 60 * MINUTE;

/// Two messages of mia's, a call, and on the next day an answer, a poll, files and a last message.
fn mixed() -> Vec<Message> {
    let mut history = messages(1000, 1006);
    let words = [
        "first words here",
        "second",
        "",
        "two\n\nparts",
        "",
        "see",
        "the last one",
    ];
    for (message, words) in history.iter_mut().zip(words) {
        message.content = words.into();
    }
    history[1].author_id = MIA.into();
    history[1].timestamp_ms = history[0].timestamp_ms + MINUTE;
    history[1].edited_timestamp_ms = Some(NOW);
    history[2].kind = MessageKind::CallStarted;
    let reply = answer_to(1003, &history[0], false).reply;
    history[3].reply = reply;
    history[4].kind = MessageKind::Interactable;
    history[4].poll = Some(Arc::new(poll()));
    let picture = Attachment {
        kind: AttachmentKind::Image,
        filename: "cat.png".into(),
        content_type: "image/png".into(),
        ..file(8)
    };
    history[5].attachments = vec![file(7), picture];
    history[5].reactions = vec![reaction("👍", 2, false)];
    for message in &mut history[3..] {
        message.timestamp_ms += DAY;
    }
    history
}

fn poll() -> Poll {
    let option = |(id, text, count): (u64, &str, u32)| PollOption {
        id: id.into(),
        text: text.into(),
        emoji: None,
        by: Some(MIA.into()),
        custom: false,
        count,
        preview: Vec::new(),
    };
    Poll {
        generation: 1,
        question: "Which evening?".into(),
        answers: [(1, "Friday", 3), (2, "Sunday", 1)].map(option).into(),
        multi: false,
        custom: false,
        anonymous: false,
        voters: 4,
        expires_at_ms: NOW,
        closed_at_ms: Some(NOW),
        mine: Some(Vec::new()),
    }
}

/// All of the mixed chat on screen, read up to the call.
fn mixed_feed(cx: &mut TestAppContext) -> Feed<'_> {
    let mut feed = Feed::filled(mixed(), Some(1002), cx);
    feed.cx.simulate_resize(size(px(1000.0), px(1500.0)));
    feed.resize(700.0, 1400.0);
    assert!(feed.shows("text-1000") && feed.shows("text-1006"));
    feed
}

impl Feed<'_> {
    /// Before a letter in the first line of a message's text.
    #[track_caller]
    fn letter(&mut self, id: u64, letter: usize) -> Point<Pixels> {
        let text = self.bounds(&format!("text-{id}")).expect("its text");
        text.origin + point(px(letter as f32 * LETTER + 1.0), px(10.0))
    }

    fn time(&self, id: u64) -> String {
        self.row(id, |row| row.time.clone())
    }

    fn row<R>(
        &self,
        id: u64,
        read: impl Fn(&pylon_client_state::chat::rows::MessageRow) -> R,
    ) -> R {
        self.model(|m| {
            let pane = m.chat.layout.active_pane_id();
            let rows = m.rows(pane, &id_of(GENERAL)).iter();
            let mut rows = rows.filter_map(Row::message);
            read(rows.find(|row| row.id == id.into()).expect("the row"))
        })
    }

    fn day_over(&self, id: u64) -> String {
        self.model(|m| {
            let pane = m.chat.layout.active_pane_id();
            let rows = m.rows(pane, &id_of(GENERAL));
            let at = rows
                .iter()
                .position(|row| row.id == RowId::Message(id.into()));
            let day = rows[..at.unwrap()]
                .iter()
                .rev()
                .find_map(|row| match &row.content {
                    RowContent::Day(day) => Some(day.clone()),
                    _ => None,
                });
            day.expect("a day line")
        })
    }

    /// The whole middle of the mixed chat as it is copied, from the second message to the files.
    fn middle(&self) -> String {
        let hint = self.row(1004, |row| row.poll.as_ref().unwrap().hint.clone());
        let footer = self.row(1004, |row| row.poll.as_ref().unwrap().footer.clone());
        let call = self.row(1002, |row| match &row.body {
            MessageBody::CallStarted { line, .. } => line.with_names(|_| Some("mia".into())),
            other => panic!("{other:?}"),
        });
        let [call_at, two, three, four] = [1002, 1003, 1004, 1005].map(|id| self.time(id));
        let day = self.day_over(1003);
        format!(
            "second\n(edited)\n\n{call}\n{call_at}\n\n{day}\nNew\n\
             mia\nfirst words here\nana\n{two}\ntwo\nparts\n\n\
             mia\n{three}\nPoll\nFinal results\nWhich evening?\n{hint}\n\
             Friday\n3\n75%\nSunday\n1\n25%\n{footer}\n\n\
             ana\n{four}\nsee\nfile-7.bin\n10 B\ncat.png\n10 B"
        )
    }
}

// ── What is selected and copied ────────────────────────────────────────────

#[gpui::test]
fn a_drag_down_copies_everything_between_as_the_list_reads(cx: &mut TestAppContext) {
    let mut feed = mixed_feed(cx);
    let (from, to) = (feed.letter(1000, 6), feed.letter(1006, 8));
    feed.drag(from, to);
    feed.release(to);
    let (middle, last) = (feed.middle(), feed.time(1006));
    let wanted = format!("words here\n\n{middle}\n\nmia\n{last}\nthe last");
    assert_eq!(feed.selected().as_deref(), Some(&*wanted));
    assert_eq!(feed.copied_by_key().as_deref(), Some(&*wanted));
    // Lines, polls and files between are shown to be selected, and of the last its name.
    for id in [1001, 1002, 1003, 1004, 1005, 1006] {
        assert!(feed.shows(&format!("message-{id}-selected")), "{id}");
    }
    assert!(feed.shows("new-selected"));
    assert!(!feed.shows("message-1000-selected"));
}

#[gpui::test]
fn a_drag_up_copies_the_same_in_the_same_order(cx: &mut TestAppContext) {
    let mut feed = mixed_feed(cx);
    let (from, to) = (feed.letter(1006, 8), feed.letter(1000, 6));
    feed.drag(from, to);
    feed.release(to);
    let (middle, last) = (feed.middle(), feed.time(1006));
    let wanted = format!("words here\n\n{middle}\n\nmia\n{last}\nthe last");
    assert_eq!(feed.copied_by_key().as_deref(), Some(&*wanted));
}

#[gpui::test]
fn a_poll_and_the_files_under_a_text_are_taken_past_their_middle(cx: &mut TestAppContext) {
    let mut feed = mixed_feed(cx);
    let from = feed.letter(1003, 0);
    let poll = feed.bounds("message-1004").unwrap();
    let ends = |feed: &mut Feed| {
        let feed = feed.see(|feed| (feed.picked, feed.place.ids().to_vec()));
        let (picked, ids) = (feed.0.expect("several messages"), feed.1);
        let RowId::Message(last) = &ids[picked.last.0] else {
            panic!("{picked:?}")
        };
        (last.as_u64().unwrap(), picked.last.1)
    };
    feed.drag(from, point(from.x, poll.top() + px(20.0)));
    assert_eq!(ends(&mut feed), (1004, SelectedEnd::Before));
    assert_eq!(feed.selected().as_deref(), Some("two\nparts"));
    feed.drag_to(point(from.x, poll.bottom() - px(20.0)));
    assert_eq!(ends(&mut feed), (1004, SelectedEnd::After));
    let text = feed.selected().unwrap();
    assert!(text.starts_with("two\nparts\n\nmia\n") && text.contains("Which evening?"));
    let (text, row) = (
        feed.bounds("text-1005").unwrap(),
        feed.bounds("message-1005").unwrap(),
    );
    feed.drag_to(point(from.x, text.bottom() + px(4.0)));
    assert_eq!(ends(&mut feed), (1005, SelectedEnd::Within));
    assert!(feed.selected().unwrap().ends_with("\nsee"));
    feed.drag_to(point(from.x, row.bottom() - px(4.0)));
    assert_eq!(ends(&mut feed), (1005, SelectedEnd::After));
    assert!(feed.selected().unwrap().ends_with("cat.png\n10 B"));
    // Back in the message it began in.
    let back = feed.letter(1003, 2);
    feed.drag_to(back);
    assert_eq!(feed.see(|feed| feed.picked), None);
    assert_eq!(feed.selected().as_deref(), Some("tw"));
}

#[gpui::test]
fn the_menu_of_every_message_in_it_copies_all_of_it(cx: &mut TestAppContext) {
    let mut w = chat_window(messages(1000, 1010), cx);
    let at = |w: &mut TestWindow, id: u64| {
        w.bounds(&format!("text-{id}")).unwrap().origin + point(px(1.0), px(10.0))
    };
    let (from, to) = (
        at(&mut w, 1006),
        at(&mut w, 1008) + point(px(60.0), px(0.0)),
    );
    w.press_and_drag(from, to);
    w.release(to);
    w.keys("ctrl-c");
    let all = w.clipboard().expect("the selection");
    assert!(all.starts_with("Message number 1006.\n\nana\n"), "{all}");
    assert!(all.ends_with("\nMessage"), "{all}");
    for id in [1006, 1007, 1008] {
        w.cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
        w.right_click(&format!("text-{id}"));
        w.choose(1);
        assert_eq!(w.clipboard().as_deref(), Some(&*all), "{id}");
    }
    // Beside it there is no Copy, only Copy Message.
    w.right_click("text-1009");
    w.choose(1);
    assert_eq!(w.clipboard().as_deref(), Some("Message number 1009."));
}

#[gpui::test]
fn a_press_with_shift_on_another_message_selects_up_to_there(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1010), None, cx);
    let (from, to) = (feed.letter(1006, 8), feed.letter(1008, 7));
    feed.drag(from, from);
    feed.release(from);
    feed.cx.simulate_click(to, Modifiers::shift());
    feed.cx.run_until_parked();
    let text = feed.selected().expect("a selection");
    assert!(text.starts_with("number 1006.\n\nana\n") && text.ends_with("\nMessage"));
    assert_eq!(feed.see(|f| f.pressed_in.clone()), Some(1006.into()));
    // A press without it begins anew.
    feed.cx.simulate_click(to, Modifiers::default());
    assert_eq!(feed.selected(), None);
}

// ── While messages come, change and go ─────────────────────────────────────

#[gpui::test]
fn it_stays_while_messages_arrive_change_and_go_between_its_ends(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let (from, to) = (feed.letter(1116, 8), feed.letter(1118, 7));
    feed.drag(from, to);
    feed.release(to);
    let whole = feed.selected().expect("a selection");
    feed.arrives(message(1120, MIA, "live"));
    assert_eq!(feed.selected().as_deref(), Some(&*whole));
    // An older page, with both ends far out of sight.
    feed.scroll_far(5000.0, true);
    assert!(!feed.shows("text-1118"));
    assert_eq!(feed.copied_by_key().as_deref(), Some(&*whole));
    feed.edited(1117, "changed");
    let text = feed.selected().expect("it goes on");
    assert!(text.contains("\n(edited)\nchanged\n\n"), "{text}");
    feed.deleted(1117);
    let text = feed.selected().expect("it goes on");
    assert!(
        !text.contains("changed") && text.ends_with("\nMessage"),
        "{text}"
    );
}

#[gpui::test]
fn it_ends_when_either_end_is_gone_or_reads_differently(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    type Change = fn(&mut Feed);
    let changes: [Change; 4] = [
        |feed| feed.edited(1116, "changed"),
        |feed| feed.edited(1118, "changed"),
        |feed| feed.deleted(1118),
        |feed| feed.deleted(1115),
    ];
    for (ends, change) in [(1116, 1119), (1115, 1118), (1115, 1118), (1115, 1119)]
        .into_iter()
        .zip(changes)
    {
        let (from, to) = (feed.letter(ends.0, 1), feed.letter(ends.1, 3));
        feed.drag(from, to);
        feed.release(to);
        assert!(feed.see(|feed| feed.picked).is_some(), "{ends:?}");
        change(&mut feed);
        assert_eq!(feed.selected(), None, "{ends:?}");
        assert_eq!(feed.see(|feed| feed.picked), None);
        assert_eq!(feed.copied_by_key().as_deref(), Some("before"));
    }
}

#[gpui::test]
fn an_end_that_changes_out_of_sight_ends_it_too(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let (from, to) = (feed.letter(1116, 8), feed.letter(1118, 7));
    feed.drag(from, to);
    feed.release(to);
    feed.scroll_far(2500.0, true);
    assert!(!feed.shows("text-1118"));
    assert!(feed.selected().is_some());
    feed.edited(1118, "changed");
    assert_eq!(feed.selected(), None);
}

#[gpui::test]
fn it_ends_when_an_end_is_trimmed_from_the_loaded_messages(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1010), None, cx);
    let (from, to) = (feed.letter(1009, 8), feed.letter(1007, 7));
    feed.drag(from, to);
    feed.release(to);
    assert!(feed.selected().is_some());
    // The oldest go as new ones come: the end that moved goes first.
    let held = |feed: &Feed, id: u64| {
        feed.model(|m| {
            let window = m.chat.messages.window(&GENERAL.into());
            window.message(&id.into()).is_some()
        })
    };
    let mut new = 1011;
    while held(&feed, 1007) {
        assert!(feed.selected().is_some());
        feed.arrives(message(new, MIA, "live"));
        new += 1;
        assert!(new < 1600, "none goes");
    }
    assert_eq!(feed.selected(), None);
    assert_eq!(feed.copied_by_key().as_deref(), Some("before"));
}

// ── The list and the pointer at its edge ───────────────────────────────────

impl Feed<'_> {
    fn next_frame(&mut self, later: u64) -> bool {
        let later = Duration::from_millis(later);
        self.cx.executor().advance_clock(later);
        let asked = self.cx.update(|window, cx| window.simulate_next_frame(cx));
        self.cx.run_until_parked();
        asked > 0
    }
}

#[gpui::test]
fn a_drag_scrolls_the_list_only_with_the_pointer_at_its_edge(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.next_frame(1000);
    feed.scroll(1500.0);
    let eye = feed.eye();
    let list = feed.see(|feed| feed.bounds);
    let from = feed.letter(eye.0 + 1, 4);
    // A press near the edge that does not move is none.
    let near = point(from.x, list.bottom() - px(2.0));
    feed.drag(near, near);
    feed.next_frame(500);
    feed.release(near);
    feed.assert_still(eye);

    feed.drag(from, point(from.x, list.top() + px(30.0)));
    for _ in 0..10 {
        feed.next_frame(16);
    }
    feed.assert_still(eye);
    // Up at its top edge, faster beyond it and never faster than a bound.
    let speed = |feed: &mut Feed, y: f32| {
        feed.drag_to(point(from.x, list.top() + px(y)));
        feed.next_frame(16);
        // Far enough in to stay in sight.
        let (eye, before) = feed.eye();
        for _ in 0..5 {
            assert!(feed.next_frame(20), "it goes on by itself");
        }
        (feed.top_of(eye).expect("in sight") - before) / 0.1
    };
    let (inside, edge) = (speed(&mut feed, 14.0), speed(&mut feed, 0.0));
    let (beyond, far) = (speed(&mut feed, -60.0), speed(&mut feed, -5000.0));
    assert!((inside - 150.0).abs() < 25.0, "{inside}");
    assert!((edge - 360.0).abs() < 25.0, "{edge}");
    assert!((beyond - 1260.0).abs() < 40.0, "{beyond}");
    assert!((far - 1800.0).abs() < 40.0, "{far}");
    // The selection went along, to the first message in sight.
    let first = feed.see(|feed| feed.place.visible().start);
    assert_eq!(feed.see(|feed| feed.picked.unwrap().first.0), first);
    // With the button up it stands.
    let up = point(from.x, list.top() - px(60.0));
    feed.drag_to(up);
    feed.release(up);
    let eye = feed.eye();
    feed.next_frame(16);
    feed.next_frame(500);
    feed.assert_still(eye);
}

#[gpui::test]
fn a_drag_that_scrolls_past_where_it_began_keeps_the_keyboard(cx: &mut TestAppContext) {
    // In the whole window, which takes the keyboard back from what is no longer there.
    let mut w = chat_window(messages(1000, 1119), cx);
    let frames = |w: &mut TestWindow, count: usize| {
        for _ in 0..count {
            w.cx.executor().advance_clock(Duration::from_millis(16));
            w.cx.update(|window, cx| window.simulate_next_frame(cx));
            w.cx.run_until_parked();
        }
    };
    let list = w.bounds(&format!("chat-feed-{GENERAL}")).unwrap();
    w.cx.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(1200.0))),
        ..ScrollEvent::default()
    });
    frames(&mut w, 2);
    let id = (1000..1119).find(|id| {
        let text = w.bounds(&format!("text-{id}"));
        text.is_some_and(|text| text.top() > list.top() + px(150.0))
    });
    let id = id.expect("a message in sight");
    // In front of its first letter: with the pointer there nothing is selected for a moment.
    let from = w.bounds(&format!("text-{id}")).unwrap().origin + point(px(1.0), px(10.0));
    w.press_and_drag(from, point(from.x, list.top() - px(20.0)));
    frames(&mut w, 60);
    assert!(!w.shows(&format!("text-{}", id - 1)), "far below");
    // Down now, with the pointer still while the message comes by it and goes.
    w.drag_to(point(from.x, list.bottom() + px(10.0)));
    frames(&mut w, 120);
    assert!(!w.shows(&format!("text-{}", id + 1)), "far above");
    w.keys("ctrl-c");
    let text = w.clipboard().expect("a selection");
    assert!(
        text.starts_with(&format!("Message number {id}.\n\n")),
        "{text}"
    );
}

#[gpui::test]
fn a_drag_held_at_the_foot_goes_down_to_it_and_rests(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.next_frame(1000);
    feed.scroll(600.0);
    let eye = feed.eye();
    let from = feed.letter(eye.0, 4);
    let list = feed.see(|feed| feed.bounds);
    feed.drag(from, point(from.x, list.bottom() + px(100.0)));
    for _ in 0..80 {
        feed.next_frame(16);
    }
    assert_eq!(feed.below(), 0.0);
    assert!(!feed.next_frame(16), "nothing asks for more frames");
    let text = feed.selected().expect("a selection");
    assert!(text.ends_with("Message number 1119."), "{text}");
    // What is written meanwhile is selected too: it is under the pointer.
    feed.arrives(message(1120, MIA, "live"));
    assert!(feed.selected().unwrap().ends_with("\nlive"));
}

#[gpui::test]
fn selecting_over_messages_moves_nothing_that_is_read(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    for up in [40.0, 1500.0] {
        feed.scroll(up);
        let eye = feed.eye();
        let (from, to) = (feed.letter(eye.0 + 1, 4), feed.letter(eye.0 + 4, 4));
        feed.drag(from, to);
        feed.assert_still(eye);
        feed.release(to);
        feed.assert_still(eye);
        feed.cx.simulate_keystrokes("escape");
        feed.cx.run_until_parked();
        assert_eq!(feed.selected(), None);
        feed.assert_still(eye);
    }
}

// ── Escape ─────────────────────────────────────────────────────────────────

#[gpui::test]
fn escape_ends_the_selection_and_takes_the_key_from_nobody_else(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1010);
    // One we can delete.
    history[7].author_id = ME.into();
    let mut w = chat_window(history, cx);
    let selected = |w: &mut TestWindow| {
        w.cx.update(|_, cx| super::super::selection(cx).selected_text(cx))
    };
    let select = |w: &mut TestWindow| {
        let [from, to] = [1006, 1008].map(|id| {
            let text = w.bounds(&format!("text-{id}")).unwrap();
            text.origin + point(px(12.0), px(10.0))
        });
        w.press_and_drag(from, to);
        w.release(to);
        assert!(selected(w).is_some());
    };
    let reply = |w: &TestWindow| w.model(|m| m.chat.composer.reply(&id_of(GENERAL)).is_some());
    let answer = Action::Chat(ChatAction::Reply {
        channel: GENERAL.into(),
        message: 1005.into(),
    });

    // The first press ends the selection, the next one is for what else is open.
    w.act(answer.clone());
    select(&mut w);
    w.keys("escape");
    assert_eq!(selected(&mut w), None);
    assert!(reply(&w));
    w.keys("escape");
    assert!(!reply(&w));

    // A menu over it closes first.
    select(&mut w);
    w.right_click("text-1007");
    assert!(w.model(|m| m.ui.open_menu.is_some()));
    w.keys("escape");
    assert!(w.model(|m| m.ui.open_menu.is_none()));
    assert!(selected(&mut w).is_some());

    // And so does a question.
    w.act(Action::Chat(ChatAction::AskDelete {
        channel: GENERAL.into(),
        message: 1007.into(),
    }));
    assert!(w.model(|m| m.ui.confirm.is_some()));
    w.keys("escape");
    assert!(w.model(|m| m.ui.confirm.is_none()));
    assert!(selected(&mut w).is_some());

    // While the message box has the keyboard, Escape is for what is written there.
    w.act(answer);
    w.click("composer-text");
    w.type_text("a");
    w.keys("escape");
    assert!(!reply(&w));
}
