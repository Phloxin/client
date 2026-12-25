// The feed in a window of its own over a model, with a server that answers when it is told to.

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, Pixels, Render, ScrollDelta,
    ScrollEvent, Size, TestAppContext, VisualTestContext, point, size,
};
use pylon_call_api::{ClientEvent, MessageDisplay};
use pylon_chat_api::{AttachmentKind, ChatCommand, ChatEvent, Message, MessageKind, RequestError};
use pylon_client_state::{
    DeskAction, HostChange, OpenMenu, TabAction, WindowHost,
    chat::{
        layout::Content,
        rows::{EdgeState, Header, RowContent},
    },
};

use super::*;
use crate::{
    app::ModelChanged,
    views::{
        connection::test_store::TestAppStore,
        test_window::{self, ANA, GENERAL, ME, MIA, client_of, connected, id_of},
    },
};

/// The model's clock at the start of every test.
const NOW: u64 = 1_700_000_000_000;
const MINUTE: u64 = 60_000;
/// A page of the server's.
const PAGE: usize = 50;

/// Message `id`, written ten minutes after the one before it, so that each has its own header.
fn message(id: u64, author: u64, content: &str) -> Message {
    Message {
        id: id.into(),
        channel_id: GENERAL.into(),
        author_id: author.into(),
        kind: MessageKind::Default,
        content: content.to_owned(),
        timestamp_ms: NOW - 1000 * MINUTE + (id - 1000) * 10 * MINUTE,
        edited_timestamp_ms: None,
        mentions: Vec::new(),
        mention_everyone: false,
        attachments: Vec::new(),
        embeds: Vec::new(),
        poll: None,
        other_interactable: false,
        reactions: Vec::new(),
        reply: None,
        call_duration_ms: None,
        activity: None,
        label: None,
        missed_call: false,
    }
}

fn file(id: u64) -> Attachment {
    Attachment {
        id: id.into(),
        filename: format!("file-{id}.bin"),
        content_type: "application/octet-stream".into(),
        size: 10,
        url: format!("/files/{id}"),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::File,
    }
}

/// Messages `from` to `to`, by mia and ana in turn.
fn messages(from: u64, to: u64) -> Vec<Message> {
    (from..=to)
        .map(|id| message(id, MIA + id % 2, &format!("Message number {id}.")))
        .collect()
}

struct Room {
    feed: Entity<ChatFeedView>,
    size: Size<Pixels>,
}

impl Render for Room {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(self.size.width)
            .h(self.size.height)
            .child(self.feed.clone())
    }
}

struct Feed<'a> {
    store: Entity<TestAppStore>,
    feed: Entity<ChatFeedView>,
    room: Entity<Room>,
    cx: &'a mut VisualTestContext,
    history: Vec<Message>,
    /// Outcomes looked at for requests already.
    heard: usize,
    asked: Vec<ChatCommand>,
}

impl<'a> Feed<'a> {
    /// The channel's chat, just opened: its first page is asked for and not here yet. `read` is how
    /// far we have read it.
    fn open(history: Vec<Message>, read: Option<u64>, cx: &'a mut TestAppContext) -> Self {
        let mut model = connected();
        let now = Instant::now();
        let window = WindowHost {
            focused: true,
            ..model.host.window
        };
        let _ = model.host(HostChange::Window(window), now);
        let ready = ChatEvent::ReadyChat {
            was_resync: false,
            read_states: BTreeMap::from([(GENERAL.into(), read.map(MessageId::from))]),
            channel_last_message: BTreeMap::from([(
                GENERAL.into(),
                history.last().map(|m| m.id.clone()),
            )]),
            extras: BTreeMap::new(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        };
        let _ = model.chat_event(1, ready, now);
        let store = cx.new(|_| {
            let mut store = TestAppStore::new();
            store.model = model;
            store
        });
        store.update(cx, |store, cx| {
            let open = TabAction::OpenChat(GENERAL.into());
            store.act(Action::Tabs(open), cx);
        });
        let pane = store.read_with(cx, |store, _| store.model.chat.layout.active_pane_id());
        let app = ViewApp::Test(store.clone());
        let (room, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let feed = cx.new(|cx| ChatFeedView::new(app, pane, GENERAL.into(), window, cx));
            Room {
                feed,
                size: size(px(700.0), px(600.0)),
            }
        });
        cx.simulate_resize(size(px(1000.0), px(900.0)));
        cx.run_until_parked();
        let feed = room.read_with(cx, |room, _| room.feed.clone());
        Self {
            store,
            feed,
            room,
            cx,
            history,
            heard: 0,
            asked: Vec::new(),
        }
    }

    /// The same with its first page and whatever the feed asked for after it.
    fn filled(history: Vec<Message>, read: Option<u64>, cx: &'a mut TestAppContext) -> Self {
        let mut feed = Self::open(history, read, cx);
        feed.answer();
        feed
    }

    fn hear(&mut self, event: ChatEvent) {
        self.store.update(self.cx, |store, cx| {
            let outcome = store.model.chat_event(1, event, Instant::now());
            cx.emit(ModelChanged(outcome.changed));
            store.outcomes.push(outcome);
        });
        self.cx.run_until_parked();
    }

    fn act(&mut self, action: Action) {
        self.store
            .update(self.cx, |store, cx| store.act(action, cx));
        self.cx.run_until_parked();
    }

    /// What was asked of the server and not answered.
    fn requests(&mut self) -> &[ChatCommand] {
        let (heard, new) = self.store.read_with(self.cx, |store, _| {
            let new = store.outcomes[self.heard..].iter();
            let new: Vec<ChatCommand> = new
                .flat_map(|outcome| outcome.chat.iter().map(|(_, command)| command.clone()))
                .collect();
            (store.outcomes.len(), new)
        });
        self.heard = heard;
        self.asked.extend(new);
        &self.asked
    }

    fn asks_for_older(&mut self) -> bool {
        let older = |command: &ChatCommand| matches!(command, ChatCommand::LoadOlder { .. });
        self.requests().iter().any(older)
    }

    /// The server's answer to one request for a page.
    fn page(&self, command: ChatCommand) -> Option<ChatEvent> {
        let newest_first = |messages: &[Message]| messages.iter().rev().cloned().collect();
        let of = |id: &MessageId| id.as_u64();
        let all = &self.history;
        Some(match command {
            ChatCommand::LoadLatest { req_id, channel } => {
                let from = all.len().saturating_sub(PAGE);
                let result = Ok((newest_first(&all[from..]), all.len() < PAGE));
                ChatEvent::LatestPage {
                    req_id,
                    channel,
                    result,
                }
            }
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } => {
                let end = all.partition_point(|m| of(&m.id) < of(&before));
                let page = &all[end.saturating_sub(PAGE)..end];
                ChatEvent::OlderPage {
                    req_id,
                    channel,
                    before,
                    result: Ok((newest_first(page), page.len() < PAGE)),
                }
            }
            ChatCommand::LoadNewer {
                req_id,
                channel,
                after,
            } => {
                let start = all.partition_point(|m| of(&m.id) <= of(&after));
                let page = &all[start..(start + PAGE).min(all.len())];
                ChatEvent::NewerPage {
                    req_id,
                    channel,
                    after,
                    result: Ok((newest_first(page), page.len() < PAGE)),
                }
            }
            ChatCommand::LoadAround {
                req_id,
                channel,
                around,
            } => {
                let at = all.partition_point(|m| of(&m.id) < of(&around));
                let start = at.saturating_sub(PAGE / 2);
                let page = &all[start..(start + PAGE).min(all.len())];
                let whole = page.len() < PAGE;
                ChatEvent::AroundPage {
                    req_id,
                    channel,
                    around,
                    result: Ok((newest_first(page), whole, whole)),
                }
            }
            _ => return None,
        })
    }

    /// Answers one round of requests for pages.
    fn answer_once(&mut self) -> bool {
        self.requests();
        let asked = std::mem::take(&mut self.asked);
        let mut answers = Vec::new();
        for command in asked {
            match self.page(command.clone()) {
                Some(answer) => answers.push(answer),
                None => self.asked.push(command),
            }
        }
        let any = !answers.is_empty();
        for answer in answers {
            self.hear(answer);
        }
        any
    }

    fn answer(&mut self) {
        while self.answer_once() {}
    }

    /// Somebody writes.
    fn arrives(&mut self, message: Message) {
        self.history.push(message.clone());
        self.hear(ChatEvent::MessageCreated(message));
    }

    fn edited(&mut self, id: u64, content: &str) {
        let at = self.history.iter().position(|m| m.id == id.into()).unwrap();
        self.history[at].content = content.to_owned();
        self.history[at].edited_timestamp_ms = Some(NOW);
        let message = self.history[at].clone();
        self.hear(ChatEvent::MessageUpdated {
            channel: GENERAL.into(),
            message,
        });
    }

    fn deleted(&mut self, id: u64) {
        self.history.retain(|m| m.id != id.into());
        self.hear(ChatEvent::MessageDeleted {
            channel: GENERAL.into(),
            message_id: id.into(),
            last_message_id: self.history.last().map(|m| m.id.clone()),
        });
    }

    /// Turns the wheel: a positive distance goes towards the older messages.
    fn scroll(&mut self, up: f32) {
        self.cx.simulate_event(ScrollEvent {
            position: point(px(350.0), px(300.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(up))),
            ..ScrollEvent::default()
        });
        self.cx.run_until_parked();
    }

    /// Turns the wheel in steps, answering what is asked for on the way when `answers`.
    fn scroll_far(&mut self, up: f32, answers: bool) {
        let steps = (up.abs() / 200.0).ceil();
        for _ in 0..steps as usize {
            self.scroll(up / steps);
            if answers {
                self.answer();
            }
        }
    }

    fn resize(&mut self, width: f32, height: f32) {
        self.room.update(self.cx, |room, cx| {
            room.size = size(px(width), px(height));
            cx.notify();
        });
        self.cx.run_until_parked();
    }

    fn see<R>(&self, read: impl FnOnce(&ChatFeedView) -> R) -> R {
        self.feed.read_with(&*self.cx, |feed, _| read(feed))
    }

    fn model<R>(&self, read: impl FnOnce(&pylon_client_state::ClientModel) -> R) -> R {
        self.store
            .read_with(&*self.cx, |store, _| read(&store.model))
    }

    fn below(&self) -> f32 {
        self.see(|feed| f32::from(feed.place.below()))
    }

    /// How far a message's top is under the top of the list, if it is on screen.
    fn top_of(&self, id: u64) -> Option<f32> {
        self.see(|feed| feed.place.top_of(&RowId::Message(id.into())))
            .map(f32::from)
    }

    /// A message well inside the view: its id and top.
    fn eye(&self) -> (u64, f32) {
        self.see(|feed| {
            let mut visible = feed.place.visible();
            let found = visible.find_map(|index| {
                let id = &feed.place.ids()[index];
                let RowId::Message(message) = id else {
                    return None;
                };
                let top = f32::from(feed.place.top_of(id)?);
                (top >= 60.0).then(|| (message.as_u64().unwrap(), top))
            });
            found.expect("a message on screen")
        })
    }

    #[track_caller]
    fn assert_still(&self, (id, top): (u64, f32)) {
        let now = self.top_of(id);
        assert!(
            now.is_some_and(|now| (now - top).abs() < 1.0),
            "message {id} was at {top} and is at {now:?}"
        );
    }

    /// The list has exactly the model's rows.
    #[track_caller]
    fn assert_rows(&self) {
        let rows: Vec<RowId> = self.model(|m| {
            let pane = m.chat.layout.active_pane_id();
            let rows = m.rows(pane, &id_of(GENERAL));
            rows.iter().map(|row| row.id.clone()).collect()
        });
        self.see(|feed| {
            assert_eq!(feed.place.ids(), rows);
            assert_eq!(feed.place.count(), rows.len());
        });
    }

    /// What the view told the model, taken.
    fn told(&mut self) -> Vec<ChatAction> {
        self.store.update(self.cx, |store, _| {
            let actions = std::mem::take(&mut store.actions).into_iter();
            actions
                .filter_map(|action| match action {
                    Action::Chat(action) => Some(action),
                    _ => None,
                })
                .collect()
        })
    }

    fn told_at_foot(&mut self) -> Vec<bool> {
        let told = self.told().into_iter();
        told.filter_map(|action| match action {
            ChatAction::AtBottom { at_bottom, .. } => Some(at_bottom),
            _ => None,
        })
        .collect()
    }

    fn bounds(&mut self, selector: &str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(selector.to_owned().leak())
    }

    fn shows(&mut self, selector: &str) -> bool {
        self.bounds(selector).is_some()
    }

    #[track_caller]
    fn click(&mut self, selector: &str, button: MouseButton) {
        let at = self
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
            .center();
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx
            .simulate_mouse_down(at, button, Modifiers::default());
        self.cx.simulate_mouse_up(at, button, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn compact(&mut self) {
        self.store.update(self.cx, |store, cx| {
            let mut settings = (*store.model.core.settings).clone();
            settings.chat.message_display = MessageDisplay::Compact;
            store.event(ClientEvent::Settings(Arc::new(settings)), cx);
        });
        self.cx.run_until_parked();
    }
}

fn count<T>(of: &[T], is: impl Fn(&T) -> bool) -> usize {
    of.iter().filter(|it| is(it)).count()
}

// ── The list and the model's rows ──────────────────────────────────────────

#[gpui::test]
fn each_change_the_model_tells_leaves_the_list_with_the_models_rows(cx: &mut TestAppContext) {
    let mut feed = Feed::open(messages(1000, 1119), None, cx);
    feed.assert_rows();
    assert_eq!(feed.see(|f| f.place.ids().to_vec()), [RowId::FirstLoad]);
    // The first page, a live message, a page at the top, an edit, a delete.
    feed.answer_once();
    feed.assert_rows();
    assert_eq!(feed.see(|f| f.place.ids()[0].clone()), RowId::Older);
    feed.arrives(message(1120, MIA, "live"));
    feed.assert_rows();
    feed.scroll_far(4000.0, false);
    feed.assert_rows();
    assert!(feed.answer_once());
    feed.assert_rows();
    assert!(feed.see(|f| f.place.index_of(&RowId::Message(1021.into())).is_some()));
    feed.edited(1060, "another text");
    feed.assert_rows();
    feed.deleted(1061);
    feed.assert_rows();
    assert_eq!(
        feed.see(|f| f.place.index_of(&RowId::Message(1061.into()))),
        None
    );
}

#[gpui::test]
fn a_new_view_of_a_chat_the_model_told_everything_about_has_all_rows(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let app = ViewApp::Test(feed.store.clone());
    let pane = feed.model(|m| m.chat.layout.active_pane_id());
    let room = feed.room.clone();
    feed.feed = feed.cx.update(|window, cx| {
        let again = cx.new(|cx| ChatFeedView::new(app, pane, GENERAL.into(), window, cx));
        room.update(cx, |room, cx| {
            room.feed = again.clone();
            cx.notify();
        });
        again
    });
    feed.cx.run_until_parked();
    feed.assert_rows();
    assert!(feed.top_of(1119).is_some());
}

// ── Keeping the place ──────────────────────────────────────────────────────

#[gpui::test]
fn a_chat_opens_at_its_newest_message(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    assert_eq!(feed.below(), 0.0);
    let last = feed.bounds("message-1119").unwrap();
    // The line for who is typing is under the list.
    assert!((f32::from(last.bottom()) - 576.0).abs() < 1.0, "{last:?}");
}

#[gpui::test]
fn the_message_being_read_stays_when_a_page_arrives_above(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1199), None, cx);
    while !feed.asks_for_older() {
        feed.scroll(150.0);
    }
    let eye = feed.eye();
    assert!(feed.answer_once());
    feed.assert_still(eye);
    assert!(feed.see(|f| f.place.index_of(&RowId::Message(1101.into())).is_some()));
}

#[gpui::test]
fn the_text_at_the_very_top_stays_when_a_page_takes_its_day_line_and_header_away(
    cx: &mut TestAppContext,
) {
    // One author, a minute apart: the first message held has a header only while it is the first.
    let mut history = messages(1000, 1119);
    for (n, message) in history.iter_mut().enumerate() {
        message.author_id = MIA.into();
        message.timestamp_ms = NOW - 200 * MINUTE + n as u64 * MINUTE;
    }
    let mut feed = Feed::filled(history, None, cx);
    feed.scroll_far(6000.0, false);
    assert_eq!(feed.see(|f| f32::from(f.place.above())), 0.0);
    assert!(feed.shows("older"));
    let text = feed.bounds("text-1072").unwrap().top();
    assert!(feed.answer_once());
    let now = feed.bounds("text-1072").unwrap().top();
    assert!((now - text).abs() < px(1.0), "{text:?} {now:?}");
    let header = |m: &pylon_client_state::ClientModel, id: u64| {
        let pane = m.chat.layout.active_pane_id();
        let row = m.row_index(pane, &id_of(GENERAL), &RowId::Message(id.into()));
        let row = &m.rows(pane, &id_of(GENERAL))[row.unwrap()];
        row.message().unwrap().header
    };
    assert_eq!(feed.model(|m| header(m, 1070)), Header::Grouped);
}

#[gpui::test]
fn the_message_being_read_stays_when_one_above_grows_or_goes(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.scroll(1500.0);
    let eye = feed.eye();
    // Above the view, and just above what is read.
    let long = "word ".repeat(400);
    for id in [eye.0 - 12, eye.0 - 6] {
        feed.edited(id, &long);
        feed.assert_still(eye);
    }
    for id in [eye.0 - 11, eye.0 - 5] {
        feed.deleted(id);
        feed.assert_still(eye);
    }
    // One under it, on screen.
    feed.edited(eye.0 + 2, &long);
    feed.assert_still(eye);
}

#[gpui::test]
fn when_the_message_being_read_is_deleted_the_next_one_stays(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.scroll(1500.0);
    let first = feed.see(|f| match &f.place.ids()[f.place.visible().start] {
        RowId::Message(id) => id.as_u64().unwrap(),
        other => panic!("{other}"),
    });
    let next = (first + 1, feed.top_of(first + 1).unwrap());
    feed.deleted(first);
    feed.assert_still(next);
}

#[gpui::test]
fn a_live_message_below_moves_nothing_while_scrolled_up(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.scroll(500.0);
    let eye = feed.eye();
    for id in 1120..1125 {
        feed.arrives(message(id, ME, "a new one\n\nwith two paragraphs"));
        feed.assert_still(eye);
    }
    assert!(feed.below() > 500.0);
}

#[gpui::test]
fn the_message_being_read_stays_through_changes_of_the_lists_size(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1119);
    for message in &mut history {
        message.content = "a text of some length that breaks when the pane is narrow ".repeat(4);
    }
    let mut feed = Feed::filled(history, None, cx);
    feed.scroll(900.0);
    let eye = feed.see(|f| f.place.held()).unwrap();
    for (width, height) in [(700.0, 480.0), (420.0, 480.0), (700.0, 600.0)] {
        feed.resize(width, height);
        feed.assert_still(eye);
    }
}

#[gpui::test]
fn a_page_below_moves_nothing_even_at_the_very_end_of_what_is_loaded(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1299), None, cx);
    let to = ChatAction::JumpTo {
        channel: GENERAL.into(),
        message: 1100.into(),
    };
    feed.act(Action::Chat(to));
    feed.answer_once();
    assert!(!feed.model(|m| m.chat.messages.window(&id_of(GENERAL)).at_latest()));
    feed.scroll_far(-6000.0, false);
    assert!(feed.below() < 0.1);
    let eye = feed.eye();
    assert!(feed.answer_once());
    feed.assert_still(eye);
    assert!(feed.below() > 500.0);
}

#[gpui::test]
fn a_chat_at_its_foot_follows_new_messages_and_changes_of_height(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1119);
    history[115].attachments = vec![file(5000)];
    let mut feed = Feed::filled(history, None, cx);
    feed.arrives(message(1120, MIA, "one\n\ntwo\n\nthree"));
    assert_eq!(feed.below(), 0.0);
    assert!(feed.top_of(1120).is_some());
    feed.resize(700.0, 400.0);
    assert_eq!(feed.below(), 0.0);
    feed.resize(700.0, 560.0);
    assert_eq!(feed.below(), 0.0);
    feed.resize(400.0, 560.0);
    assert_eq!(feed.below(), 0.0);
    feed.edited(1118, &"word ".repeat(200));
    assert_eq!(feed.below(), 0.0);
    // A picture's size becomes known.
    feed.feed.update(feed.cx, |feed, cx| {
        feed.pictures.insert(1115.into(), 240);
        cx.notify();
    });
    feed.cx.run_until_parked();
    assert_eq!(feed.below(), 0.0);
    assert!(feed.top_of(1120).is_some());
}

#[gpui::test]
fn a_little_above_the_foot_the_list_waits_and_then_follows(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.scroll(79.0);
    assert_eq!(feed.below(), 79.0);
    // Being drawn again is no reason to move.
    feed.feed.update(feed.cx, |_, cx| cx.notify());
    feed.cx.run_until_parked();
    assert_eq!(feed.below(), 79.0);
    feed.arrives(message(1120, MIA, "new"));
    assert_eq!(feed.below(), 0.0);

    feed.scroll(81.0);
    let eye = feed.eye();
    feed.arrives(message(1121, MIA, "newer"));
    feed.assert_still(eye);
    assert!(feed.below() > 81.0);
}

#[gpui::test]
fn a_picture_above_that_gets_its_size_moves_nothing_that_is_read(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1119);
    for message in &mut history {
        message.attachments = vec![file(message.id.as_u64().unwrap() + 5000)];
    }
    let mut feed = Feed::filled(history, None, cx);
    feed.scroll(900.0);
    let eye = feed.eye();
    let above = feed.see(|f| f.place.above());
    // One that is measured and out of sight, one at the top of the view, one under what is read.
    let first = feed.see(|f| f.place.visible().start);
    let out = feed.see(|f| f.place.ids()[first - 3].clone());
    let RowId::Message(out) = out else {
        panic!("{out}");
    };
    for id in [out.as_u64().unwrap(), eye.0 - 1, eye.0 + 1] {
        feed.feed.update(feed.cx, |feed, cx| {
            feed.pictures.insert(id.into(), 200);
            cx.notify();
        });
        feed.cx.run_until_parked();
        let shown = feed.eye().0;
        assert!(feed.top_of(eye.0).is_some() || shown > eye.0, "{id}");
    }
    // The height out of sight was taken anew: there is that much more above.
    assert!(feed.see(|f| f.place.above()) > above + px(100.0));
}

/// Pages, live messages, edits, deletes, pictures, new sizes and turns of the wheel in an order that
/// is made up but always the same.
#[gpui::test]
fn whatever_happens_the_list_has_the_models_rows_and_what_is_read_stays(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1399);
    for message in &mut history {
        let id = message.id.as_u64().unwrap();
        message.author_id = (MIA + id / 5 % 2).into();
        message.timestamp_ms = NOW - (1400 - id) * 3 * MINUTE;
        message.content = "word ".repeat((id * 7 % 60) as usize + 1);
        if id.is_multiple_of(6) {
            message.attachments = vec![file(id + 9000)];
        }
    }
    let mut feed = Feed::filled(history, None, cx);
    let mut state = 7_u64;
    let mut roll = move |below: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % below
    };
    let (mut held_still, mut followed) = (0, 0);
    for step in 0..600 {
        let follows = feed.see(|f| f.place.follows());
        let held = feed.see(|f| f.place.held());
        let below = feed.below();
        let swaps = feed.model(|m| m.chat.messages.window(&id_of(GENERAL)).swaps());
        let landed = feed.see(|f| f.landed);
        let scrolls = match roll(20) {
            0..=6 => {
                let far = roll(700) as f32;
                feed.scroll(if roll(5) < 3 { far } else { -far });
                true
            }
            7..=9 => {
                feed.answer_once();
                false
            }
            10 | 11 => {
                let id = feed.history.last().unwrap().id.as_u64().unwrap() + 1;
                let mut new = message(id, MIA + roll(2), &"new ".repeat(roll(80) as usize + 1));
                new.timestamp_ms = NOW + id * MINUTE;
                feed.arrives(new);
                false
            }
            12..=15 => {
                let loaded = feed.model(|m| {
                    let rows = m.chat.messages.window(&id_of(GENERAL)).rows();
                    rows[roll(rows.len() as u64) as usize].id.as_u64().unwrap()
                });
                if held.as_ref().is_some_and(|(id, _)| *id == loaded) || roll(3) > 0 {
                    feed.edited(loaded, &"edit ".repeat(roll(120) as usize + 1));
                } else if feed.history.len() > 100 {
                    feed.deleted(loaded);
                }
                false
            }
            16 | 17 => {
                let height = roll(260) as u16;
                feed.feed.update(feed.cx, |feed, cx| {
                    let nth = roll(feed.files.len().max(1) as u64) as usize;
                    if let Some((id, _)) = feed.files.get(nth) {
                        feed.pictures.insert(id.clone(), height);
                    }
                    cx.notify();
                });
                feed.cx.run_until_parked();
                false
            }
            18 => {
                let nth = roll(feed.history.len() as u64) as usize;
                let message = feed.history[nth].id.clone();
                let channel = GENERAL.into();
                let to = if roll(3) > 0 {
                    ChatAction::JumpTo { channel, message }
                } else {
                    ChatAction::JumpToPresent(channel)
                };
                feed.act(Action::Chat(to));
                false
            }
            _ => {
                let (width, height) = (400.0 + roll(300) as f32, 300.0 + roll(400) as f32);
                feed.resize(width, height);
                false
            }
        };
        feed.assert_rows();
        if scrolls
            || swaps != feed.model(|m| m.chat.messages.window(&id_of(GENERAL)).swaps())
            || landed != feed.see(|f| f.landed)
        {
            continue;
        }
        if follows {
            // A little above the foot it stays until something changes.
            let now = feed.below();
            assert!(now == 0.0 || now == below, "step {step}: {below} {now}");
            followed += 1;
        } else if let Some((id, top)) = held
            // Unless the list ends before it could, or the message went with the rows.
            && feed.see(|f| f.place.above() > px(0.0) && f.place.below() > px(0.0))
            && feed.see(|f| f.place.index_of(&RowId::Message(id.into())).is_some())
            // Or its place is under a view that has become lower.
            && feed.see(|f| px(top) < f.place.height())
        {
            let now = feed.top_of(id);
            // One that shrank while its top was out of sight ends at the top of the view.
            let row = RowId::Message(id.into());
            let height = feed.see(|f| f.place.height_of(&row)).map_or(0.0, f32::from);
            assert!(
                now.is_some_and(|now| (now - top.max(1.0 - height)).abs() < 1.0),
                "step {step}: message {id} was at {top} and is at {now:?}"
            );
            held_still += 1;
        }
    }
    assert!(held_still > 200 && followed > 10, "{held_still} {followed}");
}

// ── Paging ─────────────────────────────────────────────────────────────────

#[gpui::test]
fn older_and_newer_pages_are_asked_for_near_the_ends_and_once(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1299), None, cx);
    let older = |told: &[ChatAction]| count(told, |a| matches!(a, ChatAction::LoadOlder(_)));
    let newer = |told: &[ChatAction]| count(told, |a| matches!(a, ChatAction::LoadNewer(_)));
    let told = feed.told();
    assert_eq!((older(&told), newer(&told)), (0, 0));
    // 50 messages are a few thousand pixels: far from the top nothing is due.
    while feed.see(|f| f.place.above()) >= px(400.0) {
        assert_eq!(older(&feed.told()), 0);
        feed.scroll(100.0);
    }
    assert_eq!(older(&feed.told()), 1);
    // It is on its way: neither the wheel nor another frame asks again.
    feed.scroll(50.0);
    feed.scroll(50.0);
    assert_eq!(older(&feed.told()), 0);
    feed.answer_once();
    assert_eq!(older(&feed.told()), 0);

    // In the middle of the history the other end is paged too.
    let to = ChatAction::JumpTo {
        channel: GENERAL.into(),
        message: 1100.into(),
    };
    feed.act(Action::Chat(to));
    feed.answer_once();
    assert_eq!(newer(&feed.told()), 0);
    while feed.see(|f| f.place.below()) >= px(400.0) {
        assert_eq!(newer(&feed.told()), 0);
        feed.scroll(-100.0);
    }
    assert_eq!(newer(&feed.told()), 1);
    feed.scroll(-50.0);
    assert_eq!(newer(&feed.told()), 0);
}

#[gpui::test]
fn a_chat_shorter_than_the_view_pages_by_itself_until_it_fills_it(cx: &mut TestAppContext) {
    // One author within a minute: 50 lines of 25 px do not fill 1800.
    let mut history = messages(1000, 1119);
    for message in &mut history {
        message.author_id = MIA.into();
        message.timestamp_ms = NOW - 5 * MINUTE + message.id.as_u64().unwrap();
        message.content = "x".into();
    }
    let mut feed = Feed::open(history, None, cx);
    feed.cx.simulate_resize(size(px(1000.0), px(2000.0)));
    feed.resize(700.0, 1800.0);
    feed.answer_once();
    let told = feed.told();
    assert_eq!(count(&told, |a| matches!(a, ChatAction::LoadOlder(_))), 1);
    feed.answer();
    assert!(feed.see(|f| f.place.above()) > px(400.0));
    assert_eq!(feed.below(), 0.0);
}

#[gpui::test]
fn a_loader_and_a_failure_take_the_height_of_nothing(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    feed.scroll_far(6000.0, false);
    let first = feed.bounds("older").unwrap();
    assert!(feed.shows("older-loading"));
    let asked = feed.requests().last().cloned();
    let Some(ChatCommand::LoadOlder {
        req_id,
        channel,
        before,
    }) = asked
    else {
        panic!("{asked:?}");
    };
    feed.asked.clear();
    feed.hear(ChatEvent::OlderPage {
        req_id,
        channel,
        before,
        result: Err(RequestError::NoAnswer("no".into())),
    });
    assert!(feed.shows("older-failed") && !feed.shows("older-loading"));
    assert_eq!(feed.bounds("older").unwrap(), first);
    feed.told();
    feed.scroll(-10.0);
    assert!(!feed.asks_for_older(), "it waits for the button");
    feed.click("older-retry", MouseButton::Left);
    assert!(feed.told().iter().any(|action| matches!(
        action,
        ChatAction::RetryLoad {
            edge: Edge::Older,
            ..
        }
    )));
    assert!(feed.shows("older-loading"));
    feed.answer();
    feed.assert_rows();
}

#[gpui::test]
fn the_first_page_shows_a_loader_only_when_it_takes_long_and_a_button_when_it_failed(
    cx: &mut TestAppContext,
) {
    let mut feed = Feed::open(messages(1000, 1002), None, cx);
    assert!(feed.shows("feed-first-load") && !feed.shows("feed-first-load-slow"));
    feed.cx.executor().advance_clock(Duration::from_millis(140));
    feed.cx.run_until_parked();
    assert!(!feed.shows("feed-first-load-slow"));
    feed.cx.executor().advance_clock(Duration::from_millis(20));
    feed.cx.run_until_parked();
    assert!(feed.shows("feed-first-load-slow"));
    assert!(!feed.shows("feed-pill-latest"));

    let Some(ChatCommand::LoadLatest { req_id, channel }) = feed.requests().last().cloned() else {
        panic!("the first page was not asked for");
    };
    feed.asked.clear();
    feed.hear(ChatEvent::LatestPage {
        req_id,
        channel,
        result: Err(RequestError::NoAnswer("no".into())),
    });
    assert!(feed.shows("feed-first-load-failed") && !feed.shows("feed-first-load-slow"));
    feed.click("feed-first-load-retry", MouseButton::Left);
    assert!(!feed.shows("feed-first-load-failed") && !feed.shows("feed-first-load-slow"));
    feed.answer();
    assert!(feed.shows("beginning") && feed.shows("message-1002"));
    assert!(!feed.shows("feed-first-load"));
}

// ── Unread ─────────────────────────────────────────────────────────────────

#[gpui::test]
fn the_foot_is_told_when_it_is_reached_or_left_and_not_otherwise(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    assert_eq!(feed.told_at_foot().last(), Some(&true));
    feed.arrives(message(1120, MIA, "new"));
    feed.scroll(79.0);
    feed.scroll(-79.0);
    assert_eq!(feed.told_at_foot(), [] as [bool; 0]);
    feed.scroll(80.0);
    assert_eq!(feed.told_at_foot(), [false]);
    feed.scroll(300.0);
    feed.arrives(message(1121, MIA, "newer"));
    assert_eq!(feed.told_at_foot(), [] as [bool; 0]);
    feed.scroll(-2000.0);
    assert_eq!(feed.told_at_foot(), [true]);
}

fn seen(told: &[ChatAction]) -> usize {
    count(
        told,
        |a| matches!(a, ChatAction::DividerSeen { after, .. } if *after == 1099.into()),
    )
}

#[gpui::test]
fn the_unread_line_counts_as_seen_only_once_it_was_on_screen(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), Some(1099), cx);
    let told = feed.told();
    assert_eq!(seen(&told), 0);
    assert!(feed.see(|f| f.place.index_of(&RowId::New).is_some()));
    assert!(feed.shows("feed-unread-bar") && !feed.shows("new"));
    while !feed.shows("new") {
        assert_eq!(seen(&feed.told()), 0);
        feed.scroll(50.0);
    }
    // The first pixels of it that show are its foot: its top has to be there.
    feed.scroll(30.0);
    assert_eq!(seen(&feed.told()), 1);
    assert!(!feed.shows("feed-unread-bar"));
    feed.scroll(-600.0);
    feed.scroll(600.0);
    assert_eq!(seen(&feed.told()), 0);
    assert!(!feed.shows("feed-unread-bar"), "it does not come back");
}

#[gpui::test]
fn an_unread_line_on_screen_from_the_start_is_seen_at_once(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1101), Some(1099), cx);
    assert!(feed.shows("new") && !feed.shows("feed-unread-bar"));
    assert_eq!(seen(&feed.told()), 1);
}

#[gpui::test]
fn the_bar_brings_the_unread_line_to_its_place(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1139), Some(1099), cx);
    feed.told();
    feed.click("feed-unread-jump", MouseButton::Left);
    let told = feed.told();
    assert_eq!(
        count(&told, |a| matches!(a, ChatAction::JumpToUnread(_))),
        1
    );
    assert_eq!(count(&told, |a| matches!(a, ChatAction::Landed { .. })), 1);
    assert_eq!(seen(&told), 1);
    assert_eq!(
        feed.model(|m| m.chat.messages.landing(&id_of(GENERAL)).cloned()),
        None
    );
    let top = feed.see(|f| f.place.top_of(&RowId::New)).unwrap();
    // 30 % of a list of 576.
    assert!((f32::from(top) - 172.8).abs() < 1.0, "{top:?}");
    assert!(!feed.shows("feed-unread-bar"));
}

#[gpui::test]
fn unread_messages_that_are_not_loaded_are_fetched_by_the_bar(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1299), Some(1099), cx);
    assert!(feed.shows("feed-unread-bar"));
    assert!(feed.see(|f| f.place.index_of(&RowId::New).is_none()));
    feed.told();
    feed.click("feed-unread-jump", MouseButton::Left);
    feed.click("feed-unread-jump", MouseButton::Left);
    let told = feed.told();
    assert_eq!(
        count(&told, |a| matches!(a, ChatAction::JumpToUnread(_))),
        1
    );
    assert_eq!(seen(&told), 0);
    feed.answer_once();
    let told = feed.told();
    assert_eq!(count(&told, |a| matches!(a, ChatAction::Landed { .. })), 1);
    let top = feed.see(|f| f.place.top_of(&RowId::New)).unwrap();
    assert!((f32::from(top) - 172.8).abs() < 1.0, "{top:?}");
    assert_eq!(seen(&told), 1);
}

#[gpui::test]
fn marking_as_read_takes_the_line_and_the_bar_away_and_moves_nothing(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), Some(1099), cx);
    feed.scroll(200.0);
    let eye = feed.eye();
    feed.told();
    feed.click("feed-mark-read", MouseButton::Left);
    let told = feed.told();
    assert_eq!(count(&told, |a| matches!(a, ChatAction::MarkRead(_))), 1);
    assert!(!feed.shows("feed-unread-bar"));
    assert_eq!(feed.see(|f| f.place.index_of(&RowId::New)), None);
    feed.assert_still(eye);
}

// ── The pill ───────────────────────────────────────────────────────────────

#[gpui::test]
fn the_pill_shows_away_from_the_newest_message_and_says_what_is_there(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1299), None, cx);
    let shown = |feed: &mut Feed| {
        ["feed-pill-latest", "feed-pill-new", "feed-pill-loading"].map(|pill| feed.shows(pill))
    };
    assert_eq!(shown(&mut feed), [false; 3]);
    feed.scroll(160.0);
    assert_eq!(shown(&mut feed), [false; 3]);
    feed.scroll(1.0);
    assert_eq!(shown(&mut feed), [true, false, false]);
    feed.arrives(message(1300, MIA, "new"));
    assert_eq!(shown(&mut feed), [false, true, false]);
    feed.told();
    feed.click("feed-pill-new", MouseButton::Left);
    assert_eq!(feed.below(), 0.0);
    assert_eq!(shown(&mut feed), [false; 3]);
    // The rows reach the present: there is nothing to load.
    let loads = |told: &[ChatAction]| count(told, |a| matches!(a, ChatAction::JumpToPresent(_)));
    assert_eq!(loads(&feed.told()), 0);
    feed.scroll(300.0);
    assert_eq!(shown(&mut feed), [true, false, false]);

    // Elsewhere in the history it is there at the very end of what is loaded, too.
    let to = ChatAction::JumpTo {
        channel: GENERAL.into(),
        message: 1100.into(),
    };
    feed.act(Action::Chat(to));
    feed.answer_once();
    feed.requests();
    assert_eq!(shown(&mut feed), [true, false, false]);
    feed.arrives(message(1301, MIA, "missed"));
    assert_eq!(shown(&mut feed), [false, true, false]);
    feed.told();
    feed.click("feed-pill-new", MouseButton::Left);
    assert_eq!(shown(&mut feed), [false, false, true]);
    feed.click("feed-pill-loading", MouseButton::Left);
    assert_eq!(loads(&feed.told()), 1);
    feed.answer();
    assert_eq!(shown(&mut feed), [false; 3]);
    assert_eq!(feed.below(), 0.0);
    assert!(feed.top_of(1301).is_some());
}

#[gpui::test]
fn the_composer_is_asked_for_after_the_pill_and_the_bar(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), Some(1099), cx);
    let wanted = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = std::rc::Rc::clone(&wanted);
    let view = feed.feed.clone();
    let _heard = feed.cx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &ComposerWanted, _| {
            counted.set(counted.get() + 1);
        })
    });
    feed.click("feed-unread-jump", MouseButton::Left);
    assert_eq!(wanted.get(), 1);
    feed.click("feed-pill-latest", MouseButton::Left);
    assert_eq!(wanted.get(), 2);
}

// ── Landing on a message ───────────────────────────────────────────────────

#[gpui::test]
fn a_jump_lands_the_message_in_the_middle_marks_it_and_says_so(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1299), None, cx);
    feed.told();
    for (id, loads) in [(1100, true), (1105, false)] {
        let to = ChatAction::JumpTo {
            channel: GENERAL.into(),
            message: id.into(),
        };
        feed.act(Action::Chat(to));
        assert_eq!(feed.answer_once(), loads);
        let told = feed.told();
        assert_eq!(count(&told, |a| matches!(a, ChatAction::Landed { .. })), 1);
        assert_eq!(
            feed.model(|m| m.chat.messages.landing(&id_of(GENERAL)).cloned()),
            None
        );
        let row = feed.bounds(&format!("message-{id}")).unwrap();
        assert!((f32::from(row.center().y) - 288.0).abs() < 1.0, "{row:?}");
        assert!(feed.shows("message-flash"));
        feed.cx
            .executor()
            .advance_clock(Duration::from_millis(1300));
        feed.cx.run_until_parked();
        assert!(!feed.shows("message-flash"));
    }
    // Live messages do not pull the view away from it.
    let eye = feed.eye();
    feed.arrives(message(1300, MIA, "new"));
    feed.assert_still(eye);
}

// ── People ─────────────────────────────────────────────────────────────────

#[gpui::test]
fn an_authors_name_and_picture_lead_to_their_profile_and_menu(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1001);
    history.push(message(1002, 77, "from somebody who left"));
    let mut feed = Feed::filled(history, None, cx);
    let opened = |feed: &mut Feed| {
        feed.store.update(feed.cx, |store, _| {
            let last = store.actions.iter().rev();
            last.filter_map(|action| match action {
                Action::Tabs(TabAction::OpenProfile(client)) => Some(client.clone()),
                Action::OpenMenu(OpenMenu::MemberMenu { client, channel }) => {
                    assert_eq!(*channel, None);
                    Some(client.clone())
                }
                _ => None,
            })
            .next()
        })
    };
    // Not in the front any more once a profile is: the view goes on drawing here.
    feed.click("author-1000", MouseButton::Right);
    assert_eq!(opened(&mut feed), Some(client_of(MIA)));
    feed.click("author-1001", MouseButton::Left);
    assert_eq!(opened(&mut feed), Some(client_of(ANA)));
    feed.store.update(feed.cx, |store, _| store.actions.clear());
    feed.click("author-1002", MouseButton::Left);
    feed.click("author-1002", MouseButton::Right);
    assert_eq!(opened(&mut feed), None);
}

#[gpui::test]
fn a_click_on_a_name_opens_the_persons_tab_in_the_window(cx: &mut TestAppContext) {
    let mut model = connected();
    let now = Instant::now();
    let _ = model.act(Action::Tabs(TabAction::OpenChat(GENERAL.into())), now);
    let _ = model.chat_event(
        1,
        ChatEvent::MessageCreated(message(1000, MIA, "hello")),
        now,
    );
    let page = ChatEvent::LatestPage {
        req_id: 1,
        channel: GENERAL.into(),
        result: Ok((vec![message(1000, MIA, "hello")], true)),
    };
    let _ = model.chat_event(1, page, now);
    let mut w = test_window::open(model, cx);
    w.click("author-1000");
    assert_eq!(w.fronts(), [Content::Profile(client_of(MIA))]);
}

// ── What is drawn ──────────────────────────────────────────────────────────

#[gpui::test]
fn a_text_is_made_ready_once_for_each_version_of_its_message(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1009), None, cx);
    let made = |feed: &Feed| feed.see(|f| f.texts.made);
    assert_eq!(made(&feed), 10);
    for _ in 0..3 {
        feed.feed.update(feed.cx, |_, cx| cx.notify());
        feed.cx.run_until_parked();
    }
    feed.resize(500.0, 500.0);
    assert_eq!(made(&feed), 10);
    feed.edited(1005, "another text");
    assert_eq!(made(&feed), 11);
    feed.arrives(message(1010, MIA, "one more"));
    assert_eq!(made(&feed), 12);
}

/// One message of each kind, the newest last.
fn every_kind() -> Vec<Message> {
    let kind = |id, kind, content: &str| Message {
        kind,
        ..message(id, MIA, content)
    };
    let mut started = kind(1003, MessageKind::CallStarted, "");
    started.author_id = ANA.into();
    let mut ended = kind(1004, MessageKind::CallEnded, "");
    ended.call_duration_ms = Some(61_000);
    let mut poll = kind(1007, MessageKind::Interactable, "");
    poll.label = Some("When?".into());
    let mut activity = kind(1008, MessageKind::Activity, "");
    activity.label = Some("Chess".into());
    let mut mention = message(1011, ANA, "<@1> look at this");
    mention.mentions = vec![ME.into()];
    let mut joined = message(1013, ANA, "a second line of the same person");
    joined.edited_timestamp_ms = Some(NOW);
    joined.timestamp_ms = message(1012, ANA, "").timestamp_ms + 1;
    let mut with_file = message(1014, MIA, "");
    with_file.attachments = vec![file(5000)];
    vec![
        message(1002, ANA, "hello"),
        started,
        ended,
        kind(1005, MessageKind::Poke, "are you there?"),
        kind(1006, MessageKind::Poke, ""),
        poll,
        activity,
        kind(1009, MessageKind::Unknown, ""),
        message(1010, MIA, ""),
        mention,
        message(1012, ANA, "a first line"),
        joined,
        with_file,
    ]
}

#[gpui::test]
fn every_kind_of_row_is_drawn(cx: &mut TestAppContext) {
    let mut feed = Feed::open(every_kind(), Some(1012), cx);
    feed.cx.simulate_resize(size(px(1000.0), px(1700.0)));
    feed.resize(700.0, 1600.0);
    feed.answer();
    feed.assert_rows();
    for selector in [
        "beginning",
        "new",
        "message-1002",
        "author-1002",
        "time-1002",
        "text-1002",
        "message-1003-call-started",
        "message-1004-call-ended",
        "message-1005-poke",
        "text-1005",
        "message-1006-poke",
        "message-1007-poll",
        "message-1008-activity",
        "author-1008",
        "message-1009-unsupported",
        "message-1010-file-removed",
        "message-1011-mentions-us",
        "message-1013-edited",
        "message-1014",
    ] {
        assert!(feed.shows(selector), "{selector}");
    }
    for selector in ["author-1003", "text-1006", "text-1014"] {
        assert!(!feed.shows(selector), "{selector}");
    }
    let days = feed.see(|f| {
        let ids = f.place.ids().iter();
        ids.filter(|id| matches!(id, RowId::Day { .. }))
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    });
    assert!(!days.is_empty());
    for day in days {
        assert!(feed.shows(&day), "{day}");
    }
}

#[gpui::test]
fn compact_messages_have_their_text_beside_the_name_and_no_picture(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1003);
    history[3].timestamp_ms = history[2].timestamp_ms + 1;
    history[3].author_id = history[2].author_id.clone();
    let mut feed = Feed::filled(history, None, cx);
    let (name, text) = (
        feed.bounds("author-1002").unwrap(),
        feed.bounds("text-1002").unwrap(),
    );
    assert!(text.top() >= name.bottom());
    // 24 beside the row, 36 for the picture, 14 between them.
    assert_eq!(f32::from(name.left()), 74.0);
    assert!(!feed.shows("author-1003"));

    feed.compact();
    feed.assert_rows();
    let (name, text) = (
        feed.bounds("author-1002").unwrap(),
        feed.bounds("text-1002").unwrap(),
    );
    assert_eq!(f32::from(name.left()), 24.0);
    assert!(text.left() > name.right() && text.top() < name.bottom());
    assert!(feed.shows("author-1003"));
    assert_eq!(feed.below(), 0.0);
}

#[gpui::test]
fn who_is_typing_is_said_without_moving_the_list(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1119), None, cx);
    let room = feed.bounds("feed-typing-room").unwrap();
    let last = feed.bounds("message-1119").unwrap();
    assert!(!feed.shows("feed-typing"));
    let at_unix_ms = feed.model(|_| NOW);
    feed.hear(ChatEvent::TypingStarted {
        channel: GENERAL.into(),
        client: MIA.into(),
        at_unix_ms,
    });
    assert!(feed.shows("feed-typing"));
    assert_eq!(feed.bounds("feed-typing-room").unwrap(), room);
    assert_eq!(feed.bounds("message-1119").unwrap(), last);
}

#[gpui::test]
fn a_beginning_is_shown_only_where_the_channel_starts(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1059), None, cx);
    let first = |feed: &Feed| {
        feed.model(|m| {
            let pane = m.chat.layout.active_pane_id();
            m.rows(pane, &id_of(GENERAL))[0].content.clone()
        })
    };
    assert_eq!(first(&feed), RowContent::Edge(EdgeState::Idle));
    feed.scroll_far(6000.0, true);
    assert!(matches!(first(&feed), RowContent::Beginning(_)));
    assert!(feed.shows("beginning") && !feed.shows("older"));
}

#[gpui::test]
fn a_feed_without_room_reads_nothing(cx: &mut TestAppContext) {
    let mut feed = Feed::open(messages(1000, 1101), Some(1099), cx);
    // Only the line for who is typing has room.
    feed.resize(700.0, 20.0);
    feed.answer();
    let told = feed.told();
    assert_eq!(seen(&told), 0);
    let at_foot = |a: &ChatAction| {
        matches!(
            a,
            ChatAction::AtBottom {
                at_bottom: true,
                ..
            }
        )
    };
    assert_eq!(count(&told, at_foot), 0);
    feed.resize(700.0, 600.0);
    let told = feed.told();
    assert_eq!((seen(&told), count(&told, at_foot)), (1, 1));
}

#[gpui::test]
fn the_first_lines_of_a_text_file_move_nothing_that_is_read_when_they_arrive(
    cx: &mut TestAppContext,
) {
    let mut history = messages(1000, 1119);
    for message in &mut history {
        let mut text = file(message.id.as_u64().unwrap() + 5000);
        text.filename = "notes.txt".into();
        text.content_type = "text/plain".into();
        text.kind = AttachmentKind::File;
        message.attachments = vec![text];
    }
    let mut feed = Feed::filled(history, None, cx);
    let arrive = |feed: &mut Feed| {
        feed.requests();
        let mut arrived = 0;
        for command in std::mem::take(&mut feed.asked) {
            let ChatCommand::FetchTextPreview {
                file_id, max_bytes, ..
            } = command
            else {
                continue;
            };
            arrived += 1;
            // One line for some, more than are shown for others.
            let lines = 1 + arrived % 3 * 9;
            feed.hear(ChatEvent::TextPreviewLoaded {
                file_id,
                max_bytes,
                result: Ok(("a line of it\n".repeat(lines), false)),
            });
        }
        arrived
    };
    let height = feed.bounds("message-1119").unwrap().size.height;
    let arrived = arrive(&mut feed);
    assert!(arrived > 2, "{arrived}");
    assert_ne!(feed.bounds("message-1119").unwrap().size.height, height);
    assert_eq!(feed.below(), 0.0);

    // Rows that were not asked about yet come into view and beyond it.
    feed.scroll_far(2500.0, false);
    // The first message on screen: rows under it make room for theirs.
    let eye = feed.see(|f| f.place.held()).unwrap();
    let arrived = arrive(&mut feed);
    assert!(arrived > 2, "{arrived}");
    feed.assert_still(eye);
}

#[gpui::test]
fn a_turn_of_the_wheel_counts_when_a_page_arrives_before_it_is_drawn(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(messages(1000, 1299), None, cx);
    let to = ChatAction::JumpTo {
        channel: GENERAL.into(),
        message: 1100.into(),
    };
    feed.act(Action::Chat(to));
    feed.answer_once();
    let newest = feed.model(|m| {
        let rows = m.chat.messages.window(&id_of(GENERAL)).rows();
        rows.last().unwrap().id.as_u64().unwrap()
    });
    while feed.see(|f| f.place.below()) >= px(300.0) {
        feed.scroll(-100.0);
    }
    feed.requests();
    let asked = std::mem::take(&mut feed.asked);
    let page = asked.into_iter().find_map(|command| feed.page(command));
    // To the very end of what is loaded, and more is loaded at once.
    let (store, below) = (feed.store.clone(), feed.below());
    feed.cx.update(|window, cx| {
        let wheel = ScrollEvent {
            position: point(px(350.0), px(300.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-below - 50.0))),
            ..ScrollEvent::default()
        };
        window.dispatch_event(gpui::PlatformInput::Scroll(wheel), cx);
        store.update(cx, |store, cx| {
            let outcome = store.model.chat_event(1, page.unwrap(), Instant::now());
            cx.emit(ModelChanged(outcome.changed));
        });
    });
    feed.cx.run_until_parked();
    // Its loader was under it, 44 high, and its place is where that ended the list.
    let row = feed.bounds(&format!("message-{newest}")).unwrap();
    assert!((f32::from(row.bottom()) - 532.0).abs() < 1.5, "{row:?}");
    assert!(feed.below() > 500.0);
}

mod activities;
mod messages;
mod motion;
mod polls;
