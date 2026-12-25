//! What a message in the feed offers: reactions, the bar over it, the line of what it answers, its
//! menu, the search, changing it where it stands, selecting in it; and the feed's scrollbar. In the
//! feed alone, and in the whole window where the keyboard, a menu or a popup comes in.

use gpui::{MouseDownEvent, MouseUpEvent, Point};
use pylon_chat_api::{Reaction, ReplyPreview, ServerLimits};
use pylon_client_state::chat::layout::Side;

use super::*;
use crate::views::{
    composer::ComposerView,
    menus::message::MessageMenuView,
    test_window::{DM_MIA, GAMES, TestWindow, chat, open_sized},
};

/// How long the pointer rests on something before it is explained.
const RESTS: Duration = Duration::from_millis(600);

fn reaction(emoji: &str, count: u32, me: bool) -> Reaction {
    Reaction {
        emoji: emoji.into(),
        count,
        me,
        reactors: Vec::new(),
        reactors_loaded: false,
    }
}

/// An answer of ana's to message `to`.
fn answer_to(id: u64, to: &Message, deleted: bool) -> Message {
    let held = !deleted;
    Message {
        reply: Some(ReplyPreview {
            message_id: to.id.clone(),
            author_id: held.then(|| to.author_id.clone()),
            kind: MessageKind::Default,
            content: if held {
                to.content.clone()
            } else {
                String::new()
            },
            attachment_count: 0,
            has_embeds: false,
            call_duration_ms: None,
            label: None,
            deleted,
        }),
        ..message(id, ANA, "an answer")
    }
}

impl Feed<'_> {
    fn point_at(&mut self, at: Point<Pixels>) {
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx.run_until_parked();
    }

    #[track_caller]
    fn point_at_row(&mut self, id: u64) {
        let row = self.bounds(&format!("message-{id}")).expect("the row");
        // Near its foot, which is no margin.
        self.point_at(point(px(200.0), row.bottom() - px(4.0)));
    }

    /// The message the bar is over.
    fn lit(&self) -> Option<u64> {
        self.see(|f| f.lit.as_ref().and_then(|lit| lit.message.as_u64()))
    }

    fn wait(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    /// The reactions sent, taken.
    fn reacted(&mut self) -> Vec<(u64, String)> {
        let told = self.told().into_iter();
        told.filter_map(|action| match action {
            ChatAction::React { message, emoji, .. } => Some((message.as_u64().unwrap(), emoji)),
            _ => None,
        })
        .collect()
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let left = MouseButton::Left;
        self.cx
            .simulate_mouse_move(from, None, Modifiers::default());
        self.cx
            .simulate_mouse_down(from, left, Modifiers::default());
        for n in 1..=4 {
            let at = from + (to - from) * (n as f32 / 4.0);
            self.cx.simulate_mouse_move(at, left, Modifiers::default());
        }
        self.cx.run_until_parked();
    }

    fn drag_to(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn release(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.cx.run_until_parked();
    }
}

// ── Reactions ──────────────────────────────────────────────────────────────

#[gpui::test]
fn a_chip_shows_ours_and_a_click_adds_or_takes_back_ours(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1001);
    history[0].reactions = vec![reaction("👍", 2, false), reaction("🍅", 3, true)];
    let mut feed = Feed::filled(history, None, cx);
    assert!(feed.shows("reaction-1000-👍") && feed.shows("reaction-1000-🍅-ours"));
    assert!(!feed.shows("reactions-1001"));

    feed.told();
    feed.click("reaction-1000-👍", MouseButton::Left);
    assert_eq!(feed.reacted(), [(1000, "👍".to_owned())]);
    assert!(feed.shows("reaction-1000-👍-ours"));
    assert!(matches!(
        feed.requests().last(),
        Some(ChatCommand::ToggleReaction { add: true, .. })
    ));

    feed.click("reaction-1000-🍅-ours", MouseButton::Left);
    assert!(feed.shows("reaction-1000-🍅") && !feed.shows("reaction-1000-🍅-ours"));

    // The server refuses the first: it is as it was.
    feed.hear(ChatEvent::ReactionFailed {
        channel: GENERAL.into(),
        message_id: 1000.into(),
        emoji: "👍".into(),
        added: true,
        error: RequestError::NoAnswer("no".into()),
    });
    assert!(feed.shows("reaction-1000-👍") && !feed.shows("reaction-1000-👍-ours"));
}

#[gpui::test]
fn who_reacted_is_asked_for_once_and_named_when_it_is_known(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1001);
    history[0].reactions = vec![reaction("👍", 2, false)];
    let mut feed = Feed::filled(history, None, cx);
    let asked = |feed: &mut Feed| {
        count(feed.requests(), |command| {
            matches!(command, ChatCommand::FetchReactors { .. })
        })
    };
    let chip = feed.bounds("reaction-1000-👍").unwrap().center();
    feed.point_at(chip);
    assert_eq!(asked(&mut feed), 1);
    feed.wait(RESTS);
    assert!(feed.shows("who-reacted: 2 reactions"));
    feed.hear(ChatEvent::ReactorsLoaded {
        channel: GENERAL.into(),
        message_id: 1000.into(),
        emoji: "👍".into(),
        expected_count: 2,
        result: Ok(vec![MIA.into(), ANA.into()]),
    });
    assert!(feed.shows("who-reacted: mia and ana reacted with 👍"));

    feed.point_at(point(px(300.0), px(20.0)));
    feed.point_at(chip);
    assert_eq!(asked(&mut feed), 1);
}

#[gpui::test]
fn a_press_on_a_chip_takes_away_who_reacted_also_before_it_was_named(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1001);
    history[0].reactions = vec![reaction("👍", 2, false)];
    let mut feed = Feed::filled(history, None, cx);
    // Pressed before the names were up, and pressed while they were. Each press adds ours or takes
    // it back.
    let presses = [
        (Duration::from_millis(100), "reaction-1000-👍"),
        (RESTS, "reaction-1000-👍-ours"),
    ];
    for (before_press, chip) in presses {
        feed.point_at(point(px(300.0), px(20.0)));
        let at = feed.bounds(chip).expect(chip).center();
        feed.point_at(at);
        feed.wait(before_press);
        assert_eq!(feed.shows("tooltip"), before_press == RESTS, "{chip}");
        feed.click(chip, MouseButton::Left);
        assert!(!feed.shows("tooltip"), "{chip}");
        feed.wait(RESTS);
        assert!(!feed.shows("tooltip"), "{chip}");
    }
}

#[gpui::test]
fn many_chips_go_on_in_the_next_line(cx: &mut TestAppContext) {
    let emoji = [
        "👍", "👎", "😂", "🍅", "🎉", "🚀", "👀", "🔥", "💯", "🙏", "😭", "🤔",
    ];
    let mut history = messages(1000, 1001);
    history[0].reactions = emoji.map(|emoji| reaction(emoji, 12, false)).to_vec();
    let mut feed = Feed::filled(history, None, cx);
    feed.resize(340.0, 600.0);
    let room = feed.bounds("message-1000").unwrap();
    let chips = emoji.map(|emoji| feed.bounds(&format!("reaction-1000-{emoji}")).unwrap());
    assert!(chips.iter().all(|chip| chip.right() <= room.right()));
    assert!(chips.last().unwrap().top() > chips[0].bottom());
}

// ── The bar over a message ─────────────────────────────────────────────────

#[gpui::test]
fn the_bar_is_over_the_message_under_the_pointer_and_moves_nothing(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1119);
    // The last one is grouped with the one before it.
    history[119].author_id = history[118].author_id.clone();
    history[119].timestamp_ms = history[118].timestamp_ms + 1;
    let mut feed = Feed::filled(history, None, cx);
    let places = |feed: &mut Feed| {
        [1117, 1118, 1119].map(|id| feed.bounds(&format!("message-{id}")).unwrap())
    };
    let before = places(&mut feed);
    assert!(!feed.shows("hover-bar"));
    for id in [1118, 1119, 1117] {
        feed.point_at_row(id);
        assert_eq!(feed.lit(), Some(id));
        assert_eq!(places(&mut feed), before);
        let (bar, row) = (
            feed.bounds("hover-bar").unwrap(),
            feed.bounds(&format!("message-{id}")).unwrap(),
        );
        assert!(bar.top() < row.bottom() && bar.right() < row.right());
    }
    // On the part of it that hangs over the message above it still belongs to its own.
    feed.point_at_row(1119);
    let bar = feed.bounds("hover-bar").unwrap();
    feed.point_at(point(bar.center().x, bar.top() + px(2.0)));
    assert_eq!(feed.lit(), Some(1119));
    // Beside it that height is the message above.
    feed.point_at(point(px(200.0), bar.top() + px(2.0)));
    assert_eq!(feed.lit(), Some(1118));

    // The rows go on under a pointer that stands still.
    let still = point(px(350.0), px(300.0));
    feed.point_at(still);
    let mut seen = Vec::new();
    for _ in 0..12 {
        feed.scroll(20.0);
        // Between two messages it is over neither.
        if let Some(under) = feed.lit() {
            let row = feed.bounds(&format!("message-{under}")).unwrap();
            assert!(row.contains(&still), "{under}: {row:?}");
            seen.push(under);
        }
    }
    seen.dedup();
    assert!(
        seen.len() > 2 && seen.is_sorted_by(|a, b| a > b),
        "{seen:?}"
    );
    // Out of the list.
    feed.point_at(point(px(350.0), px(800.0)));
    assert!(!feed.shows("hover-bar"));
}

#[gpui::test]
fn the_bar_reacts_opens_the_picker_and_answers(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1002), None, cx);
    let wanted = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = std::rc::Rc::clone(&wanted);
    let view = feed.feed.clone();
    let _heard = feed.cx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &ComposerWanted, _| {
            counted.set(counted.get() + 1);
        })
    });
    for (n, emoji) in ["👍", "👎", "😂", "❤️", "🍅"].into_iter().enumerate() {
        feed.point_at_row(1001);
        feed.told();
        feed.click(&format!("hover-react-{n}"), MouseButton::Left);
        assert_eq!(feed.reacted(), [(1001, emoji.to_owned())]);
        assert!(feed.shows(&format!("reaction-1001-{emoji}-ours")));
    }
    feed.point_at_row(1001);
    feed.click("hover-reply", MouseButton::Left);
    let target = feed.model(|m| {
        let reply = m.chat.composer.reply(&id_of(GENERAL));
        reply.map(|reply| reply.message.clone())
    });
    assert_eq!(target, Some(1001.into()));
    assert_eq!(wanted.get(), 1);

    feed.point_at_row(1001);
    feed.click("hover-more", MouseButton::Left);
    let picker = OpenMenu::Emoji {
        channel: GENERAL.into(),
        message: Some(1001.into()),
    };
    assert_eq!(feed.model(|m| m.ui.open_menu.clone()), Some(picker));
    assert!(!feed.shows("hover-bar"), "a menu is open");
    feed.act(Action::CloseMenu);
    assert!(feed.shows("hover-bar"));
}

// ── The line of what is answered ───────────────────────────────────────────

#[gpui::test]
fn a_click_on_what_is_answered_goes_there_and_marks_it(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1119);
    history[118] = answer_to(1118, &history[90], false);
    history[119] = answer_to(1119, &history[91], true);
    let mut feed = Feed::filled(history, None, cx);
    let (line, name) = (
        feed.bounds("reply-line-1118").unwrap(),
        feed.bounds("author-1118").unwrap(),
    );
    assert!(line.bottom() <= name.top());
    assert!(feed.shows("reply-line-1119"));
    feed.told();
    feed.click("reply-line-1119", MouseButton::Left);
    assert_eq!(
        count(&feed.told(), |a| matches!(a, ChatAction::JumpTo { .. })),
        0,
        "what is deleted is nowhere"
    );
    feed.click("reply-line-1118", MouseButton::Left);
    let told = feed.told();
    assert_eq!(
        count(
            &told,
            |a| matches!(a, ChatAction::JumpTo { message, .. } if *message == 1090.into())
        ),
        1
    );
    let row = feed.bounds("message-1090").unwrap();
    assert!((f32::from(row.center().y) - 288.0).abs() < 1.0, "{row:?}");
    let flash = feed.bounds("message-flash").unwrap();
    assert!(row.contains(&flash.center()));
}

// ── The search ─────────────────────────────────────────────────────────────

/// 120 messages, of which 1080, 1090 and 1110 say where the pylon is.
fn with_pylons() -> Vec<Message> {
    let mut history = messages(1000, 1119);
    for id in [1080, 1090, 1110] {
        history[id - 1000].content = "The Pylon is here, the pylon is there.".into();
    }
    history
}

/// General's chat in the whole window, with these messages. All there are.
fn chat_window(history: Vec<Message>, cx: &mut TestAppContext) -> TestWindow<'_> {
    let mut model = connected();
    let now = Instant::now();
    let opened = model.act(Action::Tabs(TabAction::OpenChat(GENERAL.into())), now);
    let req_id = opened.chat.iter().find_map(|(_, command)| match command {
        ChatCommand::LoadLatest { req_id, .. } => Some(*req_id),
        _ => None,
    });
    let page = ChatEvent::LatestPage {
        req_id: req_id.expect("the newest page is asked for"),
        channel: GENERAL.into(),
        result: Ok((history.into_iter().rev().collect(), true)),
    };
    let _ = model.chat_event(1, page, now);
    open_sized(model, 1280.0, 800.0, cx)
}

impl TestWindow<'_> {
    fn clipboard(&self) -> Option<String> {
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn draft(&self) -> String {
        self.model(|m| m.chat.draft_text(&id_of(GENERAL)).to_owned())
    }

    fn row_of(&mut self, id: u64) -> Bounds<Pixels> {
        self.bounds(&format!("message-{id}")).expect("the row")
    }

    /// Clicks once more than before on the start of a message's text.
    fn click_text(&mut self, id: u64, clicks: usize) {
        let text = self.bounds(&format!("text-{id}")).expect("its text");
        let at = text.origin + point(px(12.0), px(10.0));
        for click in 1..=clicks {
            self.click_at(at, MouseButton::Left, click);
        }
    }

    /// The labels of the menu that is open cannot be seen here: it is chosen by its place.
    fn choose(&mut self, place: usize) {
        for _ in 0..place {
            self.keys("down");
        }
        self.keys("enter");
    }
}

#[gpui::test]
fn the_search_steps_through_its_matches_around_the_ends(cx: &mut TestAppContext) {
    let mut w = chat_window(with_pylons(), cx);
    w.keys("ctrl-f");
    assert!(w.shows("feed-search"));
    // What is typed goes into the search and not into the box.
    w.type_text("PYLON");
    assert_eq!(w.draft(), "");
    let view = w
        .model(|m| m.chat.messages.search(&id_of(GENERAL)))
        .unwrap();
    assert_eq!(view.query, "PYLON");
    let middle = |w: &mut TestWindow, id: u64| {
        let list = w.bounds(&format!("chat-feed-{GENERAL}")).unwrap();
        let row = w.row_of(id);
        let off = f32::from(row.center().y - list.center().y).abs();
        assert!(off < 1.0, "{id} is {off} off");
    };
    assert!(w.shows("feed-search-count: 1/3"));
    middle(&mut w, 1080);
    for (key, at, id) in [
        ("enter", "2/3", 1090),
        ("enter", "3/3", 1110),
        ("enter", "1/3", 1080),
        ("shift-enter", "3/3", 1110),
        ("shift-enter", "2/3", 1090),
    ] {
        w.keys(key);
        assert!(w.shows(&format!("feed-search-count: {at}")), "{at}");
        if id != 1110 {
            middle(&mut w, id);
        }
        assert!(w.shows(&format!("message-{id}")) && w.shows("message-flash"));
    }
    w.click("feed-search-next");
    assert!(w.shows("feed-search-count: 3/3"));
    w.click("feed-search-previous");
    assert!(w.shows("feed-search-count: 2/3"));
    // The keyboard is still in the field. All of it is selected by the same key.
    w.keys("ctrl-f");
    w.type_text("nowhere");
    assert!(w.shows("feed-search-count: 0/0"));

    w.keys("escape");
    assert!(!w.shows("feed-search"));
    assert!(w.model(|m| m.chat.messages.search(&id_of(GENERAL)).is_none()));
    assert_eq!(w.fronts(), [chat(GENERAL)]);
    w.type_text("x");
    assert_eq!(w.draft(), "x");
    // From the box, with the bar open.
    w.keys("ctrl-f");
    w.type_text("here");
    w.click("composer-text");
    w.keys("ctrl-f");
    w.type_text("there");
    let query = w.model(|m| m.chat.messages.search(&id_of(GENERAL)).map(|s| s.query));
    assert_eq!(query.as_deref(), Some("there"));
    w.click("feed-search-close");
    assert!(!w.shows("feed-search"));
    w.type_text("y");
    assert_eq!(w.draft(), "xy");
}

#[gpui::test]
fn matches_are_marked_and_the_one_that_is_meant_differently(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(with_pylons(), None, cx);
    let marks = |feed: &Feed, id: u64| feed.see(|f| f.marks_of(&id.into()));
    feed.act(Action::Chat(ChatAction::OpenSearch));
    assert_eq!(marks(&feed, 1080), None);
    let (channel, query) = (id_of(GENERAL), " pylon ".to_owned());
    feed.act(Action::Chat(ChatAction::Search { channel, query }));
    let mark = |current| {
        Some(Marks {
            query: "pylon".into(),
            current,
        })
    };
    assert_eq!(marks(&feed, 1080), mark(true));
    assert_eq!(marks(&feed, 1110), mark(false));
    assert_eq!(marks(&feed, 1111), None);
}

#[gpui::test]
fn a_page_that_arrives_above_does_not_pull_the_search_along(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1199);
    for message in &mut history {
        message.content = "pylon".into();
    }
    let mut feed = Feed::filled(history, None, cx);
    feed.act(Action::Chat(ChatAction::OpenSearch));
    let input = feed.bounds("feed-search").unwrap();
    assert!(input.size.width > px(200.0));
    feed.cx.simulate_input("p");
    feed.cx.run_until_parked();
    // The oldest loaded one, near the end where a page is due.
    assert!(feed.top_of(1150).is_some());
    let eye = feed.eye();
    assert!(feed.answer_once());
    feed.assert_still(eye);
    assert!(feed.see(|f| f.place.index_of(&RowId::Message(1101.into())).is_some()));
}

#[gpui::test]
fn the_match_on_screen_stays_the_one_that_is_meant_when_its_step_loads_a_page(
    cx: &mut TestAppContext,
) {
    let mut history = messages(1000, 1199);
    for message in &mut history {
        message.content = "pylon".into();
    }
    let mut feed = Feed::filled(history, None, cx);
    feed.act(Action::Chat(ChatAction::OpenSearch));
    feed.cx.simulate_input("p");
    feed.cx.run_until_parked();
    let current = |feed: &Feed, id: u64| {
        let marks = feed.see(|f| f.marks_of(&id.into()));
        marks.expect("a match").current
    };
    assert!(current(&feed, 1150) && feed.top_of(1150).is_some());
    assert!(feed.shows("feed-search-count: 1/50"));
    assert!(feed.answer_once());
    assert!(current(&feed, 1150) && feed.top_of(1150).is_some());
    assert!(feed.shows("feed-search-count: 51/100"));
    // The next one is beside it and not a page away.
    feed.click("feed-search-previous", MouseButton::Left);
    assert!(current(&feed, 1149) && feed.top_of(1149).is_some());
    assert!(!current(&feed, 1150));
    assert!(feed.shows("feed-search-count: 50/100"));
}

// ── Changing a message ─────────────────────────────────────────────────────

/// The feed over the box a message is written in, with the menu of a message.
struct Desk {
    room: Entity<Room>,
    composer: Entity<ComposerView>,
    menu: Entity<MessageMenuView>,
    focus: gpui::FocusHandle,
}

impl Render for Desk {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("desk")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .child(self.room.clone())
            .child(self.composer.clone())
            .child(self.menu.clone())
    }
}

/// A feed on such a desk, with its first page. The keyboard is in the box.
fn at_a_desk(history: Vec<Message>, cx: &mut TestAppContext) -> Feed<'_> {
    let bare = Feed::filled(history, None, cx);
    let Feed {
        store,
        feed,
        room,
        cx,
        history,
        heard,
        ..
    } = bare;
    let (of, view, inner) = (store.clone(), feed.clone(), room.clone());
    cx.update(|window, cx| {
        window.replace_root(cx, |window, cx| {
            let app = ViewApp::Test(of);
            let pane = app.read_model(cx, |m| m.chat.layout.active_pane_id());
            let composer =
                cx.new(|cx| ComposerView::new(app.clone(), pane, GENERAL.into(), window, cx));
            cx.subscribe_in(
                &view,
                window,
                |this: &mut Desk, _, _: &ComposerWanted, window, cx| {
                    let composer = this.composer.clone();
                    composer.update(cx, |composer, cx| composer.focus_editor(window, cx));
                },
            )
            .detach();
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            composer.update(cx, |composer, cx| composer.focus_editor(window, cx));
            Desk {
                room: inner,
                composer,
                menu: cx.new(|cx| MessageMenuView::new(app, cx)),
                focus,
            }
        });
    });
    cx.run_until_parked();
    Feed {
        store,
        feed,
        room,
        cx,
        history,
        heard,
        asked: Vec::new(),
    }
}

impl Feed<'_> {
    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn draft(&self) -> String {
        self.model(|m| m.chat.draft_text(&id_of(GENERAL)).to_owned())
    }

    /// The new texts sent to the server.
    fn edits(&mut self) -> Vec<String> {
        let sent = self.requests().iter();
        sent.filter_map(|command| match command {
            ChatCommand::EditMessage { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
    }

    /// Gives the editor another text.
    fn write(&mut self, text: &str) {
        let editor = self.see(|f| f.editing.as_ref().expect("an editor").editor.clone());
        self.cx.update(|window, cx| {
            editor.update(cx, |editor, cx| editor.set_wire(text, window, cx));
        });
        self.cx.run_until_parked();
    }
}

/// Ours are the even ones.
fn with_ours() -> Vec<Message> {
    let mut history = messages(1000, 1119);
    for message in history.iter_mut().step_by(2) {
        message.author_id = ME.into();
    }
    history
}

fn start_edit(id: u64) -> Action {
    Action::Chat(ChatAction::StartEdit {
        channel: GENERAL.into(),
        message: id.into(),
    })
}

#[gpui::test]
fn a_message_is_changed_where_it_stands(cx: &mut TestAppContext) {
    let mut w = at_a_desk(with_ours(), cx);
    w.act(start_edit(1118));
    assert!(w.shows("message-editor") && !w.shows("text-1118"));
    w.point_at_row(1118);
    assert!(!w.shows("hover-bar"));
    w.point_at_row(1117);
    assert_eq!(w.lit(), Some(1117));
    // The caret is after the last character.
    w.type_text(" And more.");
    w.keys("enter");
    assert_eq!(w.edits(), ["Message number 1118. And more."]);
    assert!(!w.shows("message-editor") && w.shows("text-1118"));
    // The keyboard is back in the box.
    w.type_text("a");
    assert_eq!(w.draft(), "a");
    w.keys("backspace");

    // The up arrow in the empty box changes the last one, if it is ours.
    w.hear(ChatEvent::MessageCreated(message(1120, ME, "the last")));
    w.keys("up");
    assert!(w.shows("message-editor"));
    w.type_text("!");
    w.keys("escape");
    assert!(!w.shows("message-editor"));
    assert_eq!(w.edits().len(), 1);

    // Both words do what the keys do.
    w.act(start_edit(1118));
    w.type_text("?");
    w.click("edit-cancel", MouseButton::Left);
    assert!(!w.shows("message-editor"));
    w.act(start_edit(1118));
    w.type_text("?");
    w.click("edit-save", MouseButton::Left);
    assert_eq!(w.edits().last().unwrap(), "Message number 1118.?");
}

#[gpui::test]
fn an_edit_that_failed_is_in_the_editor_again_and_the_keyboard_stays_in_the_box(
    cx: &mut TestAppContext,
) {
    let mut w = at_a_desk(with_ours(), cx);
    w.act(start_edit(1118));
    w.type_text(" And more.");
    w.keys("enter");
    let req_id = w.requests().iter().find_map(|command| match command {
        ChatCommand::EditMessage { req_id, .. } => Some(*req_id),
        _ => None,
    });
    w.type_text("a");
    w.hear(ChatEvent::EditFailed {
        req_id: req_id.unwrap(),
        channel: GENERAL.into(),
        error: pylon_chat_api::RequestError::NoAnswer("gone".into()),
    });
    assert!(w.shows("message-editor"));
    w.type_text("b");
    assert_eq!(w.draft(), "ab");
    w.click("edit-save", MouseButton::Left);
    assert_eq!(
        w.edits(),
        ["Message number 1118. And more."; 2],
        "saved once more as it was"
    );
}

#[gpui::test]
fn a_blank_text_is_not_saved_and_an_unchanged_one_sends_nothing(cx: &mut TestAppContext) {
    let mut w = at_a_desk(with_ours(), cx);
    w.act(start_edit(1118));
    w.keys("ctrl-a backspace");
    assert!(w.shows("edit-save-off") && !w.shows("edit-save"));
    w.keys("enter");
    assert!(w.shows("message-editor"));
    w.keys("escape");
    w.act(start_edit(1118));
    w.keys("enter");
    assert!(!w.shows("message-editor"));
    assert_eq!(w.edits(), [] as [String; 0]);

    // One the server would not take stays open, too.
    let limits = ServerLimits {
        message_content_chars: Some(25),
        ..Default::default()
    };
    w.hear(ChatEvent::ServerLimits(limits));
    w.act(start_edit(1118));
    w.type_text(" too long now");
    w.keys("enter");
    assert!(w.shows("message-editor"));
    assert_eq!(w.edits(), [] as [String; 0]);
}

#[gpui::test]
fn the_editor_goes_with_its_message(cx: &mut TestAppContext) {
    let mut w = at_a_desk(with_ours(), cx);
    w.act(start_edit(1118));
    w.hear(ChatEvent::MessageDeleted {
        channel: GENERAL.into(),
        message_id: 1118.into(),
        last_message_id: Some(1119.into()),
    });
    assert!(!w.shows("message-editor") && !w.shows("message-1118"));
    w.type_text("a");
    assert_eq!(w.draft(), "a");
}

#[gpui::test]
fn the_newest_message_may_go_while_one_far_above_is_being_changed(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(with_ours(), None, cx);
    feed.act(start_edit(1080));
    // Back down to read what is new, with the editor out of sight.
    feed.scroll_far(-6000.0, false);
    assert!(feed.see(|f| f.place.follows()));
    assert!(feed.top_of(1080).is_none());
    feed.deleted(1119);
    assert!(feed.see(|f| f.editing.is_some()));
}

#[gpui::test]
fn somebody_is_named_in_the_editor_from_the_list_under_it(cx: &mut TestAppContext) {
    let mut w = at_a_desk(with_ours(), cx);
    w.act(start_edit(1110));
    w.type_text(" @mi");
    let (list, editor) = (
        w.bounds("mention-popup").expect("the list of people"),
        w.bounds("edit-box").unwrap(),
    );
    assert!(list.top() >= editor.bottom());
    // Enter picks, and does not save.
    w.keys("enter");
    assert!(w.shows("message-editor") && !w.shows("mention-popup"));
    // Escape closes only the list.
    w.type_text("@a");
    assert!(w.shows("mention-popup"));
    w.keys("escape");
    assert!(w.shows("message-editor") && !w.shows("mention-popup"));
    w.keys("backspace backspace enter");
    let sent = w.edits();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("Message number 1110. <@2>"), "{sent:?}");
}

#[gpui::test]
fn a_message_out_of_sight_comes_into_view_when_it_is_changed(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(with_ours(), None, cx);
    // Cut off at the top, above the view, and far under it.
    feed.scroll(1530.0);
    let first = feed.see(|f| f.place.held()).unwrap().0;
    let ours = first + first % 2;
    for id in [ours, ours - 20, 1118] {
        feed.act(start_edit(id));
        let editor = feed.bounds("message-editor").expect("the editor");
        assert!(editor.top() >= px(0.0), "{id}: {editor:?}");
        assert!(editor.bottom() <= px(576.5), "{id}: {editor:?}");
    }
}

#[gpui::test]
fn the_editor_keeps_the_keyboard_while_it_is_scrolled_away(cx: &mut TestAppContext) {
    let mut w = at_a_desk(with_ours(), cx);
    w.act(start_edit(1118));
    w.scroll_far(3000.0, false);
    assert!(w.top_of(1118).is_none());
    // Typing brings it back.
    w.type_text("!");
    let editor = w.bounds("message-editor").unwrap();
    assert!(editor.bottom() <= px(576.5), "{editor:?}");
    w.keys("enter");
    assert_eq!(w.edits(), ["Message number 1118.!"]);
}

#[gpui::test]
fn what_is_read_stays_while_an_editor_under_it_grows_and_closes(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(with_ours(), None, cx);
    feed.scroll(1500.0);
    let eye = feed.see(|f| f.place.held()).unwrap();
    let under = eye.0 + 2 + eye.0 % 2;
    feed.act(start_edit(under));
    feed.assert_still(eye);
    let height = |feed: &mut Feed| feed.bounds("message-editor").unwrap().size.height;
    let before = height(&mut feed);
    for text in ["one\ntwo\nthree\nfour", "x", "one\ntwo\nthree"] {
        feed.write(text);
        feed.assert_still(eye);
    }
    assert!(height(&mut feed) > before + px(30.0));
    feed.act(Action::Chat(ChatAction::CancelEdit(GENERAL.into())));
    feed.assert_still(eye);
    assert!(!feed.shows("message-editor"));
}

#[gpui::test]
fn what_is_typed_at_the_foot_of_the_view_stays_in_sight(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(with_ours(), None, cx);
    feed.scroll(1500.0);
    let last = feed.see(|f| {
        let visible = f.place.visible();
        let ids = f.place.ids()[visible].iter().rev();
        ids.filter_map(|id| match id {
            RowId::Message(id) => id.as_u64().filter(|id| id.is_multiple_of(2)),
            _ => None,
        })
        .next()
        .unwrap()
    });
    feed.act(start_edit(last));
    feed.write("1\n2\n3\n4\n5\n6\n7\n8");
    let shown = feed.bounds("message-editor").unwrap();
    assert!(shown.bottom() <= px(576.5), "{shown:?}");
    assert!(feed.below() > 0.0);
}

/// The parts a message has beside its text come, go and change their height, in an order that is made
/// up but always the same.
#[gpui::test]
fn whatever_messages_get_what_is_read_stays(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1299);
    for at in 0..history.len() {
        let id = 1000 + at as u64;
        history[at].author_id = [ME, MIA, ANA][(id / 4 % 3) as usize].into();
        history[at].timestamp_ms = NOW - (1300 - id) * 3 * MINUTE;
        history[at].content = "word ".repeat((id * 7 % 50) as usize + 1);
        if id.is_multiple_of(5) {
            history[at].reactions = vec![reaction("👍", 2, false), reaction("🔥", 1, true)];
        }
        if id % 7 == 3 {
            let to = history[at - 1].clone();
            history[at].reply = answer_to(id, &to, id.is_multiple_of(2)).reply;
        }
    }
    let mut feed = Feed::filled(history, None, cx);
    let mut state = 11_u64;
    let mut roll = move |below: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % below
    };
    let (mut still, mut followed, mut edited) = (0, 0, 0);
    for step in 0..500 {
        let follows = feed.see(|f| f.place.follows());
        let held = feed.see(|f| f.place.held());
        let below = feed.below();
        let loaded = |feed: &Feed, nth: u64| {
            feed.model(|m| {
                let rows = m.chat.messages.window(&id_of(GENERAL)).rows();
                rows[nth as usize % rows.len()].id.as_u64().unwrap()
            })
        };
        // Scrolling moves the list, and so may bringing an editor into view.
        let moves = match roll(13) {
            0..=3 => {
                let far = roll(600) as f32;
                feed.scroll(if roll(2) == 0 { far } else { -1.5 * far });
                true
            }
            4 => {
                feed.answer_once();
                false
            }
            5 => {
                let id = feed.history.last().unwrap().id.as_u64().unwrap() + 1;
                let mut new = message(id, MIA, "a new one");
                new.timestamp_ms = NOW + id * MINUTE;
                feed.arrives(new);
                false
            }
            6..=8 => {
                let id = loaded(&feed, roll(1000));
                let emoji = ["👍", "👎", "🎉", "🚀", "👀", "🔥"][roll(6) as usize];
                feed.hear(ChatEvent::ReactionChanged {
                    channel: GENERAL.into(),
                    message_id: id.into(),
                    emoji: emoji.into(),
                    client: [MIA, ANA][roll(2) as usize].into(),
                    added: roll(3) > 0,
                });
                false
            }
            9 => {
                let nth = roll(1000);
                let id = (nth..)
                    .map(|nth| loaded(&feed, nth))
                    .find(|id| id / 4 % 3 == 0);
                feed.act(start_edit(id.unwrap()));
                true
            }
            10 | 11 if feed.see(|f| f.editing.is_some()) => {
                feed.write(&"line\n".repeat(roll(8) as usize));
                edited += 1;
                true
            }
            _ => {
                feed.act(Action::Chat(ChatAction::CancelEdit(GENERAL.into())));
                false
            }
        };
        feed.assert_rows();
        if moves {
            continue;
        }
        if follows {
            // A little above the foot it stays until something changes.
            let now = feed.below();
            assert!(now == 0.0 || now == below, "step {step}: {below} {now}");
            followed += 1;
        } else if let Some((id, top)) = held
            && feed.see(|f| f.place.above() > px(0.0) && f.place.below() > px(0.0))
        {
            let now = feed.top_of(id);
            let row = RowId::Message(id.into());
            let height = feed.see(|f| f.place.height_of(&row)).map_or(0.0, f32::from);
            assert!(
                now.is_some_and(|now| (now - top.max(1.0 - height)).abs() < 1.0),
                "step {step}: message {id} was at {top} and is at {now:?}"
            );
            still += 1;
        }
    }
    assert!(
        still > 80 && followed > 3 && edited > 10,
        "{still} {followed} {edited}"
    );
}

// ── Selecting and the menu ─────────────────────────────────────────────────

#[gpui::test]
fn what_is_selected_is_copied_by_its_key_and_ends_with_another_selection(cx: &mut TestAppContext) {
    let mut w = chat_window(messages(1000, 1010), cx);
    w.click_text(1008, 2);
    w.keys("ctrl-c");
    assert_eq!(w.clipboard().as_deref(), Some("Message"));
    // A drag over the whole text of another.
    let text = w.bounds("text-1009").unwrap();
    let from = text.origin + point(px(0.0), px(10.0));
    let to = point(text.right() - px(4.0), from.y);
    w.press_and_drag(from, to);
    w.release(to);
    w.keys("ctrl-c");
    assert_eq!(w.clipboard().as_deref(), Some("Message number 1009."));
    let selected = w.cx.update(|_, cx| super::selection(cx).selected_text(cx));
    assert_eq!(selected.as_deref(), Some("Message number 1009."));
}

#[gpui::test]
fn what_is_selected_is_copied_also_after_its_message_was_scrolled_away(cx: &mut TestAppContext) {
    let mut w = chat_window(messages(1000, 1119), cx);
    w.click_text(1118, 2);
    let list = w.bounds(&format!("chat-feed-{GENERAL}")).unwrap();
    let scroll = |w: &mut TestWindow, up: f32| {
        for _ in 0..20 {
            w.cx.simulate_event(ScrollEvent {
                position: list.center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(up / 20.0))),
                ..ScrollEvent::default()
            });
            w.cx.run_until_parked();
        }
    };
    scroll(&mut w, 4000.0);
    // The one before it is not even laid out any more.
    assert!(!w.shows("message-1117"));
    let row = w.bounds("message-1118");
    assert!(row.is_none_or(|row| row.top() >= list.bottom()), "{row:?}");
    w.keys("ctrl-c");
    assert_eq!(w.clipboard().as_deref(), Some("Message"));
    // A press on another message ends it, and the key copies nothing more.
    let in_sight = (1000..1118).rev().find(|id| {
        let time = w.bounds(&format!("time-{id}"));
        time.is_some_and(|time| list.contains(&time.center()))
    });
    w.click(&format!("time-{}", in_sight.expect("a message in sight")));
    w.cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
    w.keys("ctrl-c");
    assert_eq!(w.clipboard().as_deref(), Some("before"));
}

#[gpui::test]
fn selecting_moves_nothing_that_is_read(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let select = |feed: &mut Feed, id: u64| {
        let text = feed.bounds(&format!("text-{id}")).expect("its text");
        let position = text.origin + point(px(12.0), px(10.0));
        for click_count in [1, 2] {
            feed.cx.simulate_event(MouseDownEvent {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            feed.release(position);
        }
        let kept = feed.see(|f| f.place.kept(Keeper::Selection).cloned());
        assert_eq!(kept, Some(RowId::Message(id.into())));
    };
    // A little above the foot, where the list would follow a new message.
    feed.scroll(40.0);
    let below = feed.below();
    assert!(below > 30.0 && below < 80.0, "{below}");
    select(&mut feed, 1117);
    assert!((feed.below() - below).abs() < 1.0);
    // The one that is cut off at the top, and then another with the first far away.
    feed.scroll(1530.0);
    let eye = feed.eye();
    let cut = feed.see(|f| f.place.ids()[f.place.visible().start].clone());
    let RowId::Message(cut) = cut else {
        panic!("{cut:?}")
    };
    let cut = cut.as_u64().unwrap();
    assert!(feed.top_of(cut).unwrap() < 0.0);
    select(&mut feed, cut);
    feed.assert_still(eye);
    feed.scroll_far(2000.0, true);
    let eye = feed.eye();
    select(&mut feed, eye.0);
    feed.assert_still(eye);
}

#[gpui::test]
fn the_menu_copies_what_is_selected_only_in_its_own_message(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1010);
    history[9].content = "**Message** for <@2>".into();
    let mut w = chat_window(history, cx);
    w.click_text(1008, 2);
    // On another message: Reply, Copy Message.
    w.right_click("text-1009");
    w.choose(1);
    assert_eq!(w.clipboard().as_deref(), Some("**Message** for <@2>"));
    // On its own there is Copy between them.
    w.right_click("text-1008");
    w.choose(1);
    assert_eq!(w.clipboard().as_deref(), Some("Message"));
    w.right_click("text-1008");
    w.choose(2);
    assert_eq!(w.clipboard().as_deref(), Some("Message number 1008."));
    // A press beside a menu closes that and ends no selection.
    w.right_click("text-1008");
    w.click("time-1005");
    w.right_click("text-1008");
    w.choose(1);
    assert_eq!(w.clipboard().as_deref(), Some("Message"));
    // A press elsewhere ends the selection, and Copy with it.
    w.click("time-1005");
    w.right_click("text-1008");
    w.choose(1);
    assert_eq!(w.clipboard().as_deref(), Some("Message number 1008."));
}

#[gpui::test]
fn the_menu_answers_changes_and_asks_before_it_deletes(cx: &mut TestAppContext) {
    let mut w = chat_window(with_ours(), cx);
    // Reply, Copy Message, Edit Message, Delete Message.
    w.right_click("text-1118");
    w.choose(0);
    let target = w.model(|m| {
        let reply = m.chat.composer.reply(&id_of(GENERAL));
        reply.map(|reply| reply.message.clone())
    });
    assert_eq!(target, Some(1118.into()));
    w.type_text("a");
    assert_eq!(w.draft(), "a");
    w.right_click("text-1118");
    w.choose(2);
    assert!(w.shows("message-editor"));
    w.type_text("!");
    w.keys("escape");
    w.type_text("b");
    assert_eq!(w.draft(), "ab");
    w.right_click("text-1118");
    w.choose(3);
    assert!(w.model(|m| m.ui.confirm.is_some()));
    assert!(w.shows("message-1118"));
}

// ── The scrollbar ──────────────────────────────────────────────────────────

#[gpui::test]
fn the_scrollbar_shows_the_place_and_moves_the_list(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let row = feed.bounds("message-1119").unwrap();
    assert!(!feed.shows("feed-scrollbar"));
    feed.point_at(point(px(300.0), px(300.0)));
    assert_eq!(
        feed.bounds("message-1119").unwrap(),
        row,
        "it takes no room"
    );
    let handle = feed.bounds("feed-scrollbar-handle").unwrap();
    let track = feed.bounds("feed-scrollbar").unwrap();
    assert!((handle.bottom() - track.bottom()).abs() < px(1.0));
    assert!(handle.size.height < track.size.height / 2.0);

    // Up, and to the very top.
    let (from, x) = (handle.center(), handle.center().x);
    feed.drag(from, point(x, from.y - px(150.0)));
    assert!(feed.below() > 300.0, "{}", feed.below());
    let held = feed.bounds("feed-scrollbar-handle").unwrap();
    assert!((held.top() - (handle.top() - px(150.0))).abs() < px(1.0));
    let eye = feed.eye();
    feed.drag_to(point(x, px(-50.0)));
    assert_eq!(feed.see(|f| f32::from(f.place.above())), 0.0);
    assert!(feed.top_of(eye.0).is_none());
    // Beside the list it is still held.
    feed.drag_to(point(px(900.0), px(890.0)));
    assert_eq!(feed.below(), 0.0);
    feed.release(point(px(900.0), px(890.0)));
    feed.point_at(point(px(300.0), px(100.0)));
    assert_eq!(feed.below(), 0.0);

    // A press beside the handle brings it there.
    let track = feed.bounds("feed-scrollbar").unwrap();
    let at = point(x, track.top() + px(80.0));
    feed.drag(at, at);
    feed.release(at);
    let handle = feed.bounds("feed-scrollbar-handle").unwrap();
    assert!((handle.center().y - at.y).abs() < px(24.0), "{handle:?}");
    assert!(feed.below() > 300.0);
}

#[gpui::test]
fn holding_the_scrollbar_ends_no_selection(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let at = feed.bounds("text-1119").unwrap().origin + point(px(12.0), px(10.0));
    for click_count in 1..=2 {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        feed.cx.simulate_event(MouseDownEvent {
            position: at,
            button,
            modifiers,
            click_count,
            first_mouse: false,
        });
        feed.cx.simulate_event(MouseUpEvent {
            position: at,
            button,
            modifiers,
            click_count,
        });
    }
    let selected = |feed: &mut Feed| {
        feed.cx
            .update(|_, cx| super::selection(cx).selected_text(cx))
    };
    assert_eq!(selected(&mut feed).as_deref(), Some("Message"));
    feed.point_at(at);
    let handle = feed.bounds("feed-scrollbar-handle").unwrap().center();
    feed.drag(handle, handle - point(px(0.0), px(20.0)));
    feed.release(handle);
    assert_eq!(selected(&mut feed).as_deref(), Some("Message"));
    assert_eq!(feed.see(|f| f.pressed_in.clone()), Some(1119.into()));
}

// ── What a harness scrolls ─────────────────────────────────────────────────

/// General with 120 messages, read up to 1059, beside Games with 120 of its own from 3000 on.
fn two_chats(cx: &mut TestAppContext) -> TestWindow<'_> {
    two_chats_after(|_| {}, cx)
}

/// `#general` on the left and `#games` on the right, with something done to the model before the
/// window opens.
fn two_chats_after(
    last: impl FnOnce(&mut pylon_client_state::ClientModel),
    cx: &mut TestAppContext,
) -> TestWindow<'_> {
    let mut model = connected();
    let now = Instant::now();
    let ready = ChatEvent::ReadyChat {
        was_resync: false,
        read_states: BTreeMap::from([(GENERAL.into(), Some(1059.into()))]),
        channel_last_message: BTreeMap::from([
            (GENERAL.into(), Some(1119.into())),
            (GAMES.into(), None),
        ]),
        extras: BTreeMap::new(),
        rooms: Vec::new(),
        server_clock_offset_ms: None,
    };
    let _ = model.chat_event(1, ready, now);
    let mut asked = Vec::new();
    for channel in [GENERAL, GAMES] {
        let opened = model.act(Action::Tabs(TabAction::OpenChat(channel.into())), now);
        asked.extend(opened.chat);
        let tab = model.chat.layout.active_tab().expect("its tab").id;
        let _ = model.act(Action::Tabs(TabAction::Pin(tab)), now);
        if channel == GAMES {
            let side = Side::Right;
            let split = model.act(Action::Tabs(TabAction::Split { tab, side }), now);
            asked.extend(split.chat);
        }
    }
    for (_, command) in asked {
        if let ChatCommand::LoadLatest { req_id, channel } = command {
            let mut history = messages(1000, 1119);
            if channel == id_of(GAMES) {
                for message in &mut history {
                    message.id = (message.id.as_u64().unwrap() + 2000).into();
                    message.channel_id = channel.clone();
                }
            }
            let page = ChatEvent::LatestPage {
                req_id,
                channel,
                result: Ok((history.into_iter().rev().collect(), true)),
            };
            let _ = model.chat_event(1, page, now);
        }
    }
    last(&mut model);
    open_sized(model, 1280.0, 800.0, cx)
}

#[gpui::test]
fn a_scroll_from_the_pipe_moves_the_list_of_the_chat_it_names_and_no_other(
    cx: &mut TestAppContext,
) {
    let mut w = two_chats(cx);
    let pipe = |w: &mut TestWindow, line: &str| {
        let command = serde_json::from_str(line).expect("a command");
        w.app
            .update(w.cx, |app, cx| app.handle_control_command(command, cx));
        w.cx.run_until_parked();
    };
    // How far this message is under the top of the list, as a share of its height.
    let at = |w: &mut TestWindow, channel: u64, row: &str| {
        let list = w.bounds(&format!("chat-feed-{channel}")).expect("a list");
        let row = w.bounds(row)?;
        let share = (row.top() - list.top()) / list.size.height;
        (row.bottom() > list.top() && row.top() < list.bottom()).then_some(share)
    };
    let (last, others_last) = ("message-1119", "message-3119");
    let (foot, others_foot) = (at(&mut w, GENERAL, last), at(&mut w, GAMES, others_last));
    assert!(foot.is_some() && others_foot.is_some());

    pipe(&mut w, r#"{"cmd":"scroll","to":"top","channel":"100"}"#);
    assert!(at(&mut w, GENERAL, "message-1000").is_some());
    assert_eq!(at(&mut w, GENERAL, last), None);
    assert_eq!(at(&mut w, GAMES, others_last), others_foot);

    pipe(&mut w, r#"{"cmd":"scroll","to":"unread","channel":"100"}"#);
    let line = at(&mut w, GENERAL, "new").expect("the line is in sight");
    assert!((line - UNREAD_AT).abs() < 0.01, "{line}");
    assert_eq!(at(&mut w, GAMES, others_last), others_foot);

    pipe(&mut w, r#"{"cmd":"scroll","to":"top","channel":"101"}"#);
    assert!(at(&mut w, GAMES, "message-3000").is_some());
    assert_eq!(at(&mut w, GENERAL, "new"), Some(line));

    pipe(&mut w, r#"{"cmd":"scroll","to":"bottom","channel":"100"}"#);
    assert_eq!(at(&mut w, GENERAL, last), foot);
    assert!(at(&mut w, GAMES, "message-3000").is_some());
}

// ── A selection and its message ────────────────────────────────────────────

impl Feed<'_> {
    /// Selects the first word of a message with a double click.
    fn select_word(&mut self, id: u64) {
        let text = self.bounds(&format!("text-{id}")).expect("its text");
        let position = text.origin + point(px(12.0), px(10.0));
        for click_count in [1, 2] {
            self.cx.simulate_event(MouseDownEvent {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            self.release(position);
        }
        assert_eq!(self.selected().as_deref(), Some("Message"));
    }

    fn selected(&mut self) -> Option<String> {
        self.cx
            .update(|_, cx| super::super::selection(cx).selected_text(cx))
    }

    /// What Ctrl+C leaves on a clipboard that held "before".
    fn copied_by_key(&mut self) -> Option<String> {
        self.cx
            .write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
        self.cx.simulate_keystrokes("ctrl-c");
        self.cx.run_until_parked();
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }
}

#[gpui::test]
fn a_selection_ends_when_its_message_is_deleted(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1010), None, cx);
    feed.select_word(1008);
    feed.deleted(1005);
    assert_eq!(feed.selected().as_deref(), Some("Message"), "another one");
    feed.deleted(1008);
    assert_eq!(feed.selected(), None);
    assert_eq!(feed.copied_by_key().as_deref(), Some("before"));
}

#[gpui::test]
fn a_selection_ends_when_its_message_is_trimmed_from_the_loaded_ones(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1010), None, cx);
    feed.select_word(1008);
    // As many as are held at most, so that all there were before are gone.
    feed.store.update(feed.cx, |store, cx| {
        let mut changed = Changed::EMPTY;
        for new in messages(2000, 2499) {
            let event = ChatEvent::MessageCreated(new);
            changed |= store.model.chat_event(1, event, Instant::now()).changed;
        }
        cx.emit(ModelChanged(changed));
    });
    feed.cx.run_until_parked();
    let held = feed.store.read_with(feed.cx, |store, _| {
        let window = store.model.chat.messages.window(&GENERAL.into());
        window.message(&1008.into()).is_some()
    });
    assert!(!held);
    assert_eq!(feed.selected(), None);
    assert_eq!(feed.copied_by_key().as_deref(), Some("before"));
}

#[gpui::test]
fn a_selection_ends_when_a_resync_no_longer_has_its_message(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1010), None, cx);
    feed.select_word(1008);
    // It was deleted while the connection was down, so that only the new page says so.
    feed.history.retain(|m| m.id != 1008.into());
    feed.hear(ChatEvent::ReadyChat {
        was_resync: true,
        read_states: BTreeMap::new(),
        channel_last_message: BTreeMap::new(),
        extras: BTreeMap::new(),
        rooms: Vec::new(),
        server_clock_offset_ms: None,
    });
    assert_eq!(feed.selected().as_deref(), Some("Message"), "not known yet");
    feed.answer();
    assert!(!feed.shows("message-1008"));
    assert_eq!(feed.selected(), None);
    assert_eq!(feed.copied_by_key().as_deref(), Some("before"));
}

/// The one selection of the window may be in the other pane by the time a message of this one goes.
#[gpui::test]
fn a_message_that_goes_takes_no_selection_from_another_one(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1010), None, cx);
    feed.select_word(1008);
    feed.select_word(1006);
    feed.deleted(1008);
    assert_eq!(feed.selected().as_deref(), Some("Message"));
    assert_eq!(feed.copied_by_key().as_deref(), Some("Message"));
}

#[gpui::test]
fn a_message_that_goes_takes_no_selection_from_the_other_panes_chat(cx: &mut TestAppContext) {
    let mut w = two_chats(cx);
    // Pressed on the right last, then selected on the left.
    let id = 3119;
    w.click(&format!("text-{id}"));
    w.click_text(1119, 2);
    let selected = |w: &mut TestWindow| w.cx.update(|_, cx| super::selection(cx).selected_text(cx));
    assert_eq!(selected(&mut w).as_deref(), Some("Message"));
    w.app.update(w.cx, |app, cx| {
        app.hear_for_test(
            ChatEvent::MessageDeleted {
                channel: GAMES.into(),
                message_id: id.into(),
                last_message_id: Some(3118.into()),
            },
            cx,
        )
    });
    w.cx.run_until_parked();
    assert!(!w.shows("message-3119"));
    assert_eq!(selected(&mut w).as_deref(), Some("Message"));
}

#[gpui::test]
fn a_click_on_the_row_of_the_other_panes_chat_moves_the_typing_there(cx: &mut TestAppContext) {
    let mut w = two_chats(cx);
    // The box of the left pane has the keyboard.
    let right_box = w.at("composer-text");
    w.click_at(
        point(right_box.x - px(500.0), right_box.y),
        MouseButton::Left,
        1,
    );
    w.type_text("left");
    w.click(&format!("channel-{GAMES}"));
    assert_eq!(w.layout().active_pane_id(), w.pane_ids()[1]);
    w.type_text("right");
    let drafts =
        w.model(|m| [GENERAL, GAMES].map(|channel| m.chat.draft_text(&channel.into()).to_owned()));
    assert_eq!(drafts, ["left", "right"]);
}

#[gpui::test]
fn an_alert_for_the_other_panes_chat_moves_the_typing_there_as_its_panel_closes(
    cx: &mut TestAppContext,
) {
    let mut w = two_chats_after(
        |model| {
            let now = Instant::now();
            let mentions_us = Message {
                id: 9000.into(),
                channel_id: GAMES.into(),
                mention_everyone: true,
                ..message(9000, MIA, "@everyone")
            };
            // Nobody is looking, so that there is a notice to click.
            let away = WindowHost {
                focused: false,
                ..model.host.window
            };
            let _ = model.host(HostChange::Window(away), now);
            let _ = model.chat_event(1, ChatEvent::MessageCreated(mentions_us), now);
        },
        cx,
    );
    let right_box = w.at("composer-text");
    w.click_at(
        point(right_box.x - px(500.0), right_box.y),
        MouseButton::Left,
        1,
    );
    w.act(Action::OpenMenu(OpenMenu::Bell));
    let notice = w.model(|m| m.chat.bell.entries()[0].id);
    w.act(Action::Desk(DeskAction::OpenNotice(notice)));
    assert_eq!(w.layout().active_pane_id(), w.pane_ids()[1]);
    w.type_text("right");
    let drafts =
        w.model(|m| [GENERAL, GAMES].map(|channel| m.chat.draft_text(&channel.into()).to_owned()));
    assert_eq!(drafts, ["", "right"]);
}

#[gpui::test]
fn asking_for_the_files_the_other_pane_shows_moves_the_typing_into_their_search(
    cx: &mut TestAppContext,
) {
    let mut w = two_chats_after(
        |model| {
            // Into the right pane, which the split left with the keyboard.
            let open = Action::Tabs(TabAction::OpenFiles(GAMES.into()));
            let _ = model.act(open, Instant::now());
        },
        cx,
    );
    // The only box to write in is the left pane's.
    w.click("composer-text");
    w.type_text("left");
    w.tab(TabAction::OpenFiles(GAMES.into()));
    assert_eq!(w.layout().active_pane_id(), w.pane_ids()[1]);
    w.type_text("notes");
    let typed = w.model(|m| {
        let draft = m.chat.draft_text(&GENERAL.into()).to_owned();
        (
            draft,
            m.chat.file_lists[&ChannelId::from(GAMES)].query.clone(),
        )
    });
    assert_eq!(typed, ("left".to_owned(), "notes".to_owned()));
}

/// Notes the new texts of messages that the chat core is asked to save.
#[derive(Clone, Default)]
struct Edits(Arc<std::sync::Mutex<Vec<String>>>);

impl pylon_chat_api::ChatCore for Edits {
    fn send(&self, _: pylon_chat_api::Epoch, command: ChatCommand) {
        if let ChatCommand::EditMessage { content, .. } = command {
            self.0.lock().unwrap().push(content);
        }
    }
}

#[gpui::test]
fn what_is_typed_into_a_message_outlasts_a_look_into_another_chat(cx: &mut TestAppContext) {
    let mut w = two_chats(cx);
    let edits = Edits::default();
    w.app.update(w.cx, |app, cx| {
        app.chat_for_test(Arc::new(edits.clone()));
        let ours = message(1120, ME, "first words");
        app.hear_for_test(ChatEvent::MessageCreated(ours), cx);
    });
    let look_away_and_back = |w: &mut TestWindow<'_>| {
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        assert!(!w.shows("message-editor"));
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        assert!(w.shows("message-editor"), "it is still being changed");
    };
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.act(start_edit(1120));
    w.type_text(" and a long");
    look_away_and_back(&mut w);
    // The box under the list has the keyboard: a click takes it back.
    w.click("edit-box");
    w.keys("ctrl-end");
    w.type_text(" explanation");
    look_away_and_back(&mut w);
    w.click("edit-save");
    let saved = edits.0.lock().unwrap().clone();
    assert_eq!(saved, ["first words and a long explanation"]);
}

#[path = "selecting.rs"]
mod selecting;
