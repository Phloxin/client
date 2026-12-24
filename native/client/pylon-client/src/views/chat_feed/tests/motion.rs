//! What moves in the feed: messages that slide in, reactions that come, go and count, the fade of
//! another part of the history, and what lies over the list. The clock is the test's.

use pylon_chat_api::Reaction;
use pylon_ui::motion::{MotionSwitches, set_motion};

use super::*;

fn motion(change: impl FnOnce(&mut MotionSwitches), cx: &mut TestAppContext) {
    let mut switches = MotionSwitches::ALL_ON;
    change(&mut switches);
    cx.update(|cx| set_motion(switches, cx));
}

/// Four messages under a day line, which leave room under the pointer.
fn short(cx: &mut TestAppContext) -> Feed<'_> {
    let mut feed = Feed::filled(messages(1000, 1003), Some(1003), cx);
    feed.rest();
    feed
}

fn long(cx: &mut TestAppContext) -> Feed<'_> {
    let mut feed = Feed::filled(messages(1000, 1119), Some(1119), cx);
    feed.rest();
    feed
}

impl Feed<'_> {
    /// The next frame, `later` milliseconds on. Says whether anybody had asked for it.
    fn frame(&mut self, later: u64) -> bool {
        self.cx
            .executor()
            .advance_clock(Duration::from_millis(later));
        let asked = self.cx.update(|window, cx| window.simulate_next_frame(cx));
        self.cx.run_until_parked();
        asked > 0
    }

    /// Lets all that moves come to its end.
    fn rest(&mut self) {
        self.frame(1000);
        self.frame(16);
        assert!(!self.frame(16), "something asks for frames without end");
    }

    fn back_to_the_foot(&mut self) {
        for _ in 0..20 {
            if self.below() == 0.0 {
                return;
            }
            self.scroll(-500.0);
        }
        panic!("{} above the foot", self.below());
    }

    /// How far under its place a message is drawn.
    #[track_caller]
    fn off(&mut self, id: u64) -> f32 {
        let drawn = self.bounds(&format!("message-{id}")).expect("drawn").top();
        let list = self.see(|feed| feed.bounds.top());
        let place = self.top_of(id).expect("on screen");
        // Drawn from under the space over it, which is the row's.
        f32::from(drawn - list) - place
    }

    fn reacts(&mut self, message: u64, emoji: &str, client: u64, added: bool) {
        self.hear(ChatEvent::ReactionChanged {
            channel: GENERAL.into(),
            message_id: message.into(),
            emoji: emoji.into(),
            client: client.into(),
            added,
        });
    }

    fn width(&mut self, selector: &str) -> f32 {
        f32::from(self.bounds(selector).expect(selector).size.width)
    }
}

fn reaction(emoji: &str, count: u32) -> Reaction {
    Reaction {
        emoji: emoji.into(),
        count,
        me: false,
        reactors: Vec::new(),
        reactors_loaded: false,
    }
}

// ── Messages ───────────────────────────────────────────────────────────────

#[gpui::test]
fn a_new_message_slides_up_into_its_place_while_nothing_that_is_measured_moves(
    cx: &mut TestAppContext,
) {
    motion(|_| (), cx);
    let mut feed = short(cx);
    // Where a message with a header stands in its row.
    let stands = feed.off(1003);
    // Ours too.
    feed.arrives(message(1004, ME, "written just now"));
    let (place, height) = (feed.top_of(1004), {
        let row = RowId::Message(1004.into());
        feed.see(|feed| feed.place.height_of(&row))
    });
    let mut last = feed.off(1004) - stands;
    assert!((last - 10.0).abs() < 0.6, "{last}");
    for _ in 0..3 {
        assert!(feed.frame(60));
        let now = feed.off(1004) - stands;
        assert!(now <= last, "{last} then {now}");
        last = now;
        assert_eq!(feed.top_of(1004), place);
        let row = RowId::Message(1004.into());
        assert_eq!(feed.see(|feed| feed.place.height_of(&row)), height);
        assert_eq!(feed.below(), 0.0);
        assert_eq!(feed.off(1003), stands);
    }
    assert!(last < 1.0, "nearly there after three quarters: {last}");
    assert!(feed.frame(60));
    assert_eq!(feed.off(1004), stands);
    assert!(!feed.frame(16), "it stands, and nobody asks for a frame");
}

#[gpui::test]
fn three_messages_at_once_slide_and_four_do_not(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    let mut feed = short(cx);
    let stands = feed.off(1003);
    for (from, to, slide) in [(1004, 1006, true), (1007, 1010, false)] {
        feed.store.update(feed.cx, |store, cx| {
            for message in messages(from, to) {
                let event = ChatEvent::MessageCreated(message);
                let outcome = store.model.chat_event(1, event, Instant::now());
                cx.emit(ModelChanged(outcome.changed));
            }
        });
        feed.cx.run_until_parked();
        for id in from..=to {
            assert_eq!(feed.off(id) > stands + 9.0, slide, "message {id}");
        }
        feed.rest();
    }
}

#[gpui::test]
fn the_place_that_is_held_stays_while_a_message_slides_under_it(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    let mut feed = long(cx);
    feed.scroll(100.0);
    let eye = feed.eye();
    feed.arrives(message(1120, MIA, "under what is read"));
    for _ in 0..5 {
        feed.assert_still(eye);
        feed.frame(60);
    }
    feed.assert_still(eye);
}

#[gpui::test]
fn older_pages_and_a_jump_bring_no_message_that_slides(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    // The last page has two messages, few enough to be taken for new ones.
    let mut feed = Feed::filled(messages(1000, 1051), Some(1051), cx);
    feed.rest();
    let sliding = |feed: &Feed<'_>| {
        feed.see(|feed| {
            let ids = feed.place.ids().iter();
            ids.filter(|row| match row {
                RowId::Message(id) => feed.arrivals.progress(id, feed.now).is_some(),
                _ => false,
            })
            .count()
        })
    };
    while !feed.asks_for_older() {
        feed.scroll(150.0);
    }
    assert!(feed.answer_once());
    assert!(feed.see(|f| f.place.index_of(&RowId::Message(1000.into())).is_some()));
    assert_eq!(sliding(&feed), 0);
    drop(feed);

    let mut feed = long(cx);
    feed.act(Action::Chat(ChatAction::JumpTo {
        channel: GENERAL.into(),
        message: 1020.into(),
    }));
    feed.answer_once();
    assert!(feed.top_of(1020).is_some());
    assert_eq!(sliding(&feed), 0);
}

#[gpui::test]
fn a_message_scrolled_out_of_sight_and_back_does_not_slide_again(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    let mut feed = long(cx);
    let stands = feed.off(1119);
    feed.arrives(message(1120, MIA, "new"));
    assert!(feed.off(1120) > stands + 9.0);
    feed.rest();
    feed.scroll(2000.0);
    assert_eq!(feed.top_of(1120), None);
    feed.back_to_the_foot();
    assert_eq!(feed.off(1120), stands);
    // And one that comes back while it would still slide goes on, it does not begin anew.
    feed.arrives(message(1121, MIA, "newer"));
    feed.scroll(2000.0);
    feed.frame(200);
    feed.back_to_the_foot();
    assert!(feed.off(1121) < stands + 1.0);
}

#[gpui::test]
fn without_its_switch_a_new_message_stands_in_its_first_frame(cx: &mut TestAppContext) {
    motion(|switches| switches.new_messages = false, cx);
    let mut feed = short(cx);
    let stands = feed.off(1003);
    feed.arrives(message(1004, MIA, "written just now"));
    assert_eq!(feed.off(1004), stands);
    feed.reacts(1004, "👍", ANA, true);
    assert!(!feed.frame(16));
    feed.reacts(1004, "👍", ANA, false);
    assert!(!feed.shows("reactions-1004"));
    assert!(!feed.frame(16));
}

// ── Another part of the history ────────────────────────────────────────────

#[gpui::test]
fn the_messages_fade_in_after_a_jump_and_not_after_an_older_page(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    let mut feed = long(cx);
    assert!(feed.see(|feed| feed.fade.is_none()), "opened by itself");
    while !feed.asks_for_older() {
        feed.scroll(150.0);
    }
    assert!(feed.answer_once());
    assert!(feed.see(|feed| feed.fade.is_none()));
    feed.rest();

    feed.act(Action::Chat(ChatAction::JumpTo {
        channel: GENERAL.into(),
        message: 1010.into(),
    }));
    assert!(feed.see(|feed| feed.fade.is_none()), "nothing has come yet");
    feed.answer_once();
    let faded = |feed: &mut Feed<'_>| {
        feed.feed
            .update(feed.cx, |feed, cx| feed.faded(cx))
            .unwrap_or(1.0)
    };
    assert_eq!(faded(&mut feed), 0.0);
    assert!(feed.frame(80));
    assert!((faded(&mut feed) - 0.8024).abs() < 0.001);
    assert!(feed.frame(80));
    assert_eq!(faded(&mut feed), 1.0);
}

// ── Reactions ──────────────────────────────────────────────────────────────

#[gpui::test]
fn a_reaction_comes_in_its_whole_room_and_those_there_from_the_start_stand(
    cx: &mut TestAppContext,
) {
    motion(|_| (), cx);
    let mut history = messages(1000, 1003);
    history[3].reactions = vec![reaction("👍", 2)];
    let mut feed = Feed::filled(history, Some(1003), cx);
    feed.rest();
    let moving = |feed: &Feed<'_>| feed.see(|feed| feed.reaction_motion.moving(feed.now));
    assert!(!moving(&feed));
    let line = feed.bounds("reactions-1003").unwrap();

    feed.reacts(1003, "🔥", ANA, true);
    assert!(moving(&feed));
    let whole = feed.bounds("reaction-1003-🔥").unwrap();
    for _ in 0..2 {
        assert!(feed.frame(50));
        assert_eq!(feed.bounds("reaction-1003-🔥"), Some(whole));
        assert_eq!(feed.bounds("reactions-1003").unwrap().size, line.size);
    }
    // It can be clicked before it is there.
    feed.click("reaction-1003-🔥", MouseButton::Left);
    assert!(feed.shows("reaction-1003-🔥-ours"));
    feed.rest();
    assert!(!moving(&feed));
    assert_eq!(feed.bounds("reaction-1003-🔥-ours"), Some(whole));
}

#[gpui::test]
fn a_reaction_that_goes_closes_its_room_and_takes_no_click(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    let mut history = messages(1000, 1003);
    history[3].reactions = vec![reaction("👍", 1), reaction("🔥", 1)];
    let mut feed = Feed::filled(history, Some(1003), cx);
    feed.rest();
    let (first, second) = (
        feed.bounds("reaction-1003-👍").unwrap(),
        feed.bounds("reaction-1003-🔥").unwrap(),
    );
    feed.reacts(1003, "👍", ANA, false);
    assert!(!feed.shows("reaction-1003-👍"));
    let going = "reaction-going-1003-👍";
    assert_eq!(feed.bounds(going), Some(first), "it begins where it was");
    assert_eq!(feed.bounds("reaction-1003-🔥"), Some(second));
    feed.told();
    feed.click(going, MouseButton::Left);
    let reacted = feed
        .told()
        .iter()
        .any(|a| matches!(a, ChatAction::React { .. }));
    assert!(!reacted);

    let mut last = (feed.width(going), second.left());
    for _ in 0..2 {
        assert!(feed.frame(50));
        let now = (
            feed.width(going),
            feed.bounds("reaction-1003-🔥").unwrap().left(),
        );
        assert!(now.0 < last.0 && now.1 < last.1, "{last:?} then {now:?}");
        last = now;
    }
    assert!(feed.frame(50));
    assert!(!feed.shows(going));
    assert_eq!(
        feed.bounds("reaction-1003-🔥").unwrap().origin,
        first.origin
    );
    assert!(!feed.frame(16));
}

#[gpui::test]
fn the_line_of_reactions_keeps_its_height_until_the_last_is_gone_and_the_foot_follows(
    cx: &mut TestAppContext,
) {
    motion(|_| (), cx);
    let mut history = messages(1000, 1119);
    history[119].reactions = vec![reaction("👍", 1)];
    let mut feed = Feed::filled(history, Some(1119), cx);
    feed.rest();
    let row = RowId::Message(1119.into());
    let height = |feed: &Feed<'_>| feed.see(|feed| feed.place.height_of(&row).unwrap());
    let before = height(&feed);
    feed.reacts(1119, "👍", ANA, false);
    for _ in 0..2 {
        assert_eq!(height(&feed), before);
        assert!(feed.frame(50));
    }
    feed.frame(50);
    assert!(height(&feed) < before);
    assert!(!feed.shows("reactions-1119"));
    assert_eq!(feed.below(), 0.0);
    assert!(!feed.frame(16));
}

#[gpui::test]
fn a_count_ticks_and_two_changes_in_one_frame_both_move(cx: &mut TestAppContext) {
    motion(|_| (), cx);
    let mut history = messages(1000, 1003);
    history[3].reactions = vec![reaction("👍", 1), reaction("🔥", 1)];
    let mut feed = Feed::filled(history, Some(1003), cx);
    feed.rest();
    feed.store.update(feed.cx, |store, cx| {
        for (emoji, client, added) in [("👍", MIA, true), ("🔥", ANA, false), ("🎉", MIA, true)]
        {
            let event = ChatEvent::ReactionChanged {
                channel: GENERAL.into(),
                message_id: 1003.into(),
                emoji: emoji.into(),
                client: client.into(),
                added,
            };
            let outcome = store.model.chat_event(1, event, Instant::now());
            cx.emit(ModelChanged(outcome.changed));
        }
    });
    feed.cx.run_until_parked();
    let of =
        |feed: &Feed<'_>| feed.see(|feed| feed.reaction_motion.on_the_way(&1003.into(), feed.now));
    assert_eq!(
        of(&feed),
        [("👍", "counts"), ("🔥", "goes"), ("🎉", "comes")].map(|(e, how)| (e.to_owned(), how))
    );
    assert!(feed.frame(75));
    assert_eq!(of(&feed).len(), 3);
    assert!(feed.frame(75));
    assert_eq!(of(&feed), []);
    assert!(!feed.frame(16));
}

// ── Over the list and under it ─────────────────────────────────────────────

#[gpui::test]
fn the_pill_rises_the_unread_bar_comes_down_and_each_is_there_to_be_clicked(
    cx: &mut TestAppContext,
) {
    for on in [false, true] {
        motion(|switches| switches.overlays = on, cx);
        let mut feed = Feed::filled(messages(1000, 1119), Some(1079), cx);
        let first = |feed: &mut Feed<'_>, name| f32::from(feed.bounds(name).unwrap().top());
        let bar = first(&mut feed, "feed-unread-bar");
        feed.rest();
        let bar = bar - first(&mut feed, "feed-unread-bar");
        assert!((bar - if on { -8.0 } else { 0.0 }).abs() < 0.6, "{bar}");

        feed.scroll(300.0);
        let pill = first(&mut feed, "feed-pill-latest");
        feed.rest();
        let pill = pill - first(&mut feed, "feed-pill-latest");
        assert!((pill - if on { 8.0 } else { 0.0 }).abs() < 0.6, "{pill}");
        drop(feed);

        let mut feed = long(cx);
        feed.scroll(300.0);
        feed.click("feed-pill-latest", MouseButton::Left);
        assert_eq!(feed.below(), 0.0);
    }
}

// ── The "New" line ─────────────────────────────────────────────────────────

#[gpui::test]
fn the_new_line_is_drawn_out_of_its_tag_when_it_comes_and_when_a_jump_lands_on_it(
    cx: &mut TestAppContext,
) {
    for on in [true, false] {
        motion(|switches| switches.new_messages = on, cx);
        let mut feed = short(cx);
        feed.store.update(feed.cx, |store, _| {
            let away = pylon_client_state::WindowHost {
                focused: false,
                ..store.model.host.window
            };
            let change = pylon_client_state::HostChange::Window(away);
            let _ = store.model.host(change, Instant::now());
        });
        feed.arrives(messages(1004, 1004).remove(0));
        assert!(feed.shows("new"));
        let first = feed.width("new-line");
        feed.frame(60);
        let coming = feed.width("new-line");
        feed.rest();
        let whole = feed.width("new-line");
        if on {
            assert_eq!(first, 0.0);
            assert!(coming > 0.0 && coming < whole);
        } else {
            assert_eq!((first, coming), (whole, whole));
        }
        drop(feed);

        // What is there when the chat is opened stands, until a jump goes to it.
        let mut feed = Feed::filled(messages(1000, 1139), Some(1099), cx);
        feed.rest();
        feed.click("feed-unread-jump", MouseButton::Left);
        let first = feed.width("new-line");
        feed.rest();
        let whole = feed.width("new-line");
        let share = if on { 0.4 } else { 1.0 };
        assert!((first - share * whole).abs() < 1.0, "{first} of {whole}");
    }
}
