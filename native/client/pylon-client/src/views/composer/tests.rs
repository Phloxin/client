//! The composer in a window of its own over a model that records what it is told, and in the whole
//! window where files, dialogs and focus come in.

use std::{path::PathBuf, sync::Arc, time::Instant};

use gpui::{
    AppContext as _, ClipboardItem, Entity, ExternalPaths, FileDropEvent, Image, ImageFormat,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, TestAppContext,
    VisualTestContext, point, size,
};
use pylon_call_api::{ClientEvent, ClientId};
use pylon_chat_api::{ChatCommand, ChatEvent, Message, MessageKind, UploadSource};
use pylon_client_state::{Outcome, TabAction, chat::desk::NewFile};

use super::*;
use crate::{
    app::ModelChanged,
    views::{
        connection::test_store::TestAppStore,
        emoji_popover::EmojiPopoverView,
        test_window::{
            ANA, GAMES, GENERAL, ME, MIA, TestWindow, chat, connected, directory, id_of, open,
            open_sized,
        },
    },
};

// ── The bench: a composer alone ────────────────────────────────────────────

struct Desk {
    composer: Entity<ComposerView>,
    emoji: Entity<EmojiPopoverView>,
    focus: FocusHandle,
}

impl Render for Desk {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("desk")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1())
            .child(self.composer.clone())
            .child(self.emoji.clone())
    }
}

struct Bench<'a> {
    store: Entity<TestAppStore>,
    desk: Entity<Desk>,
    cx: &'a mut VisualTestContext,
}

fn message(id: u64, author: u64, content: &str) -> Message {
    Message {
        id: id.into(),
        channel_id: id_of(GENERAL),
        author_id: author.into(),
        kind: MessageKind::Default,
        content: content.into(),
        timestamp_ms: 1_700_000_000_000 + id,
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

/// The server channel in front, with a message of mia's (5) and one of ours (6), the newest.
fn in_general() -> ClientModel {
    let now = Instant::now();
    let mut model = connected();
    let out = model.act(Action::Tabs(TabAction::OpenChat(id_of(GENERAL))), now);
    let asked = out.chat.iter().find_map(|(_, command)| match command {
        ChatCommand::LoadLatest { req_id, .. } => Some(*req_id),
        _ => None,
    });
    let page = vec![message(6, ME, "mine"), message(5, MIA, "hers")];
    let page = ChatEvent::LatestPage {
        req_id: asked.expect("the newest page is asked for"),
        channel: id_of(GENERAL),
        result: Ok((page, true)),
    };
    let _ = model.chat_event(1, page, now);
    model
}

fn bench(model: ClientModel, cx: &mut TestAppContext) -> Bench<'_> {
    let store = cx.new(|_| {
        let mut store = TestAppStore::new();
        store.model = model;
        store
    });
    let of = store.clone();
    let (desk, cx) = cx.add_window_view(|window, cx| {
        let _ = pylon_ui::init(cx);
        let app = ViewApp::Test(of);
        let pane = app.read_model(cx, |m| m.chat.layout.active_pane_id());
        let emoji = cx.new(|cx| EmojiPopoverView::new(app.clone(), cx));
        let composer = cx.new(|cx| ComposerView::new(app, pane, id_of(GENERAL), window, cx));
        Desk {
            composer,
            emoji,
            focus: cx.focus_handle(),
        }
    });
    cx.simulate_resize(size(px(900.0), px(700.0)));
    cx.run_until_parked();
    Bench { store, desk, cx }
}

impl Bench<'_> {
    fn model<R>(&self, read: impl FnOnce(&ClientModel) -> R) -> R {
        self.store
            .read_with(&*self.cx, |store, _| read(&store.model))
    }

    fn draft(&self) -> String {
        self.model(|m| m.chat.draft_text(&id_of(GENERAL)).to_owned())
    }

    fn act(&mut self, action: Action) {
        self.store
            .update(self.cx, |store, cx| store.act(action, cx));
        self.cx.run_until_parked();
    }

    fn chat(&mut self, action: ChatAction) {
        self.act(Action::Chat(action));
    }

    fn event(&mut self, event: ClientEvent) {
        self.store
            .update(self.cx, |store, cx| store.event(event, cx));
        self.cx.run_until_parked();
    }

    fn chat_event(&mut self, event: ChatEvent) {
        self.chat_event_of(1, event);
    }

    fn chat_event_of(&mut self, session: u64, event: ChatEvent) {
        self.store.update(self.cx, |store, cx| {
            let out: Outcome = store.model.chat_event(session, event, Instant::now());
            cx.emit(ModelChanged(out.changed));
        });
        self.cx.run_until_parked();
    }

    /// What the views sent since the last time, in words.
    fn told(&mut self) -> Vec<ChatAction> {
        self.store.update(self.cx, |store, _| {
            let actions = std::mem::take(&mut store.actions);
            actions
                .into_iter()
                .filter_map(|action| match action {
                    Action::Chat(action) => Some(action),
                    _ => None,
                })
                .collect()
        })
    }

    fn at(&mut self, selector: &str) -> Point<Pixels> {
        self.bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
            .center()
    }

    fn bounds(&mut self, selector: &str) -> Option<gpui::Bounds<Pixels>> {
        self.cx.debug_bounds(selector.to_owned().leak())
    }

    fn shows(&mut self, selector: &str) -> bool {
        self.bounds(selector).is_some()
    }

    fn click(&mut self, selector: &str) {
        let position = self.at(selector);
        self.cx
            .simulate_mouse_move(position, None, Modifiers::default());
        self.cx.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        self.cx.simulate_event(MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// The editor's text as another program would get it, the pills by their names.
    fn as_read(&mut self) -> String {
        let nothing = ClipboardItem::new_string(String::new());
        self.cx.write_to_clipboard(nothing);
        self.keys("ctrl-a ctrl-c end");
        let copied = self.cx.read_from_clipboard().and_then(|item| item.text());
        copied.unwrap_or_default()
    }

    fn attach(&mut self, names: &[&str]) {
        let files = names.iter().map(|name| file(name)).collect();
        let channel = id_of(GENERAL);
        self.chat(ChatAction::Attach { channel, files });
    }

    /// The names of the waiting files, in their order.
    fn waiting(&self) -> Vec<String> {
        self.model(|m| {
            let files = m.chat.pending_files(&id_of(GENERAL));
            files.iter().map(|file| file.name.clone()).collect()
        })
    }

    fn move_held(&mut self, to: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        self.cx.run_until_parked();
    }
}

fn file(name: &str) -> NewFile {
    let bytes: Arc<[u8]> = b"some text\nand more\n".as_slice().into();
    NewFile {
        name: name.to_owned(),
        content_type: "text/plain".into(),
        size: bytes.len() as u64,
        source: UploadSource::Bytes(bytes),
    }
}

// ── The text ───────────────────────────────────────────────────────────────

#[gpui::test]
fn what_is_typed_is_told_and_a_send_leaves_an_empty_box_with_nothing_to_undo(
    cx: &mut TestAppContext,
) {
    let mut b = bench(in_general(), cx);
    b.type_text("hi");
    assert_eq!(b.draft(), "hi");
    assert!(matches!(
        &b.told()[..],
        [ChatAction::Typed { text: one, .. }, ChatAction::Typed { text: two, .. }]
            if one == "h" && two == "hi"
    ));
    b.keys("shift-enter");
    b.type_text("there");
    b.told();
    b.keys("enter");
    assert!(matches!(
        &b.told()[..],
        [ChatAction::Send { channel, text }]
            if *channel == id_of(GENERAL) && text == "hi\nthere"
    ));
    assert_eq!(b.draft(), "");
    assert_eq!(b.model(|m| m.chat.sends.len()), 1);
    assert_eq!(b.as_read(), "");
    b.keys("ctrl-z");
    b.type_text("x");
    assert_eq!(b.draft(), "x", "nothing of the message came back");
}

#[gpui::test]
fn a_message_that_is_not_taken_stays_in_the_box(cx: &mut TestAppContext) {
    let mut model = in_general();
    let limits = pylon_chat_api::ServerLimits {
        message_content_chars: Some(3),
        ..Default::default()
    };
    let _ = model.chat_event(1, ChatEvent::ServerLimits(limits), Instant::now());
    let mut b = bench(model, cx);
    b.type_text("four");
    b.keys("enter");
    assert_eq!(b.as_read(), "four");
    assert_eq!(
        b.model(|m| m.ui.notices[0].text.clone()),
        "Message is 4 characters; the limit is 3."
    );
}

#[gpui::test]
fn a_box_the_model_empties_is_emptied_with_its_history(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.type_text("sent by something else");
    b.chat(ChatAction::Send {
        channel: id_of(GENERAL),
        text: "sent by something else".into(),
    });
    assert_eq!(b.as_read(), "");
    b.keys("ctrl-z");
    b.type_text("next");
    assert_eq!(b.draft(), "next");
}

#[gpui::test]
fn a_draft_is_in_the_box_when_the_chat_opens_and_nothing_undoes_it(cx: &mut TestAppContext) {
    let mut model = in_general();
    let typed = ChatAction::Typed {
        channel: id_of(GENERAL),
        text: "half a <@2>".into(),
    };
    let _ = model.act(Action::Chat(typed), Instant::now());
    let mut b = bench(model, cx);
    assert_eq!(b.as_read(), "half a @mia");
    b.keys("ctrl-z");
    b.type_text("!");
    assert_eq!(b.draft(), "half a <@2>!", "the caret stands at the end");
}

#[gpui::test]
fn a_chat_that_cannot_be_written_in_takes_nothing_until_it_can(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.type_text("a");
    b.chat_event(ChatEvent::SessionClosed);
    assert!(!b.model(|m| m.can_write_in(&id_of(GENERAL))));
    b.told();
    b.click("composer-text");
    b.type_text("b");
    b.keys("enter");
    b.click("composer-plus");
    b.click("composer-emoji");
    assert!(b.told().is_empty());
    assert_eq!(b.model(|m| m.ui.open_menu.clone()), None);
    b.chat_event_of(2, ChatEvent::SessionOpened { me: ME.into() });
    assert!(b.model(|m| m.can_write_in(&id_of(GENERAL))));
    b.click("composer-text");
    b.type_text("c");
    let told = b.told();
    assert!(
        matches!(&told[..], [ChatAction::Typed { text, .. }] if text.ends_with('c')),
        "{told:?}"
    );
}

#[gpui::test]
fn up_asks_for_the_last_message_only_from_an_empty_box(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.type_text("a");
    b.keys("up");
    assert!(b.model(|m| m.chat.composer.editing(&id_of(GENERAL)).is_none()));
    b.keys("end backspace");
    b.told();
    b.keys("up");
    assert!(matches!(
        &b.told()[..],
        [ChatAction::EditLast { text, .. }] if text.is_empty()
    ));
    assert_eq!(
        b.model(|m| m.chat.composer.editing(&id_of(GENERAL)).cloned()),
        Some(6.into())
    );
}

// ── Mentions ───────────────────────────────────────────────────────────────

#[gpui::test]
fn a_mention_is_moved_through_with_the_arrows_and_picked_with_enter(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.type_text("hey @");
    // Everyone, then the four people in the order of their accounts.
    assert!(b.shows("mention-0-highlighted"));
    assert!(b.shows("mention-4") && !b.shows("mention-5"));
    b.keys("up");
    assert!(b.shows("mention-4-highlighted"), "it goes round");
    b.keys("down down down down");
    assert!(b.shows("mention-3-highlighted"));
    b.keys("enter");
    assert_eq!(b.draft(), format!("hey <@{ANA}> "));
    assert!(!b.shows("mention-popup"));
    assert!(b.model(|m| m.chat.sends.is_empty()), "Enter only picked");

    b.type_text("@ev");
    b.keys("tab");
    assert_eq!(b.draft(), format!("hey <@{ANA}> @everyone "));
}

#[gpui::test]
fn a_new_query_highlights_the_first_row_and_one_without_matches_shows_no_list(
    cx: &mut TestAppContext,
) {
    let mut b = bench(in_general(), cx);
    b.type_text("@");
    b.keys("down");
    assert!(b.shows("mention-1-highlighted"));
    b.type_text("i");
    // chris and mia.
    assert!(b.shows("mention-0-highlighted") && b.shows("mention-1"));
    assert!(!b.shows("mention-2"));
    b.type_text("zz");
    assert!(!b.shows("mention-popup"));
    b.keys("enter");
    assert_eq!(b.model(|m| m.chat.sends.len()), 1, "Enter sends again");
}

#[gpui::test]
fn a_press_on_a_person_picks_them_and_leaves_the_keyboard_in_the_box(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.type_text("@mi");
    let popup = b.bounds("mention-popup").expect("the list");
    let above = b.bounds("composer-box").expect("the box").top();
    assert!(popup.bottom() < above, "it stands over the box");
    b.click("mention-0-highlighted");
    b.type_text("hi");
    assert_eq!(b.draft(), format!("<@{MIA}> hi"));
}

#[gpui::test]
fn escape_closes_the_list_first_and_the_reply_after_it(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.chat(ChatAction::Reply {
        channel: id_of(GENERAL),
        message: 5.into(),
    });
    b.type_text("@m");
    b.keys("escape");
    assert!(!b.shows("mention-popup"));
    assert!(b.shows("composer-reply"));
    b.keys("escape");
    assert!(!b.shows("composer-reply"));
    assert!(b.model(|m| m.chat.composer.reply(&id_of(GENERAL)).is_none()));
    assert_eq!(b.draft(), "@m");
}

#[gpui::test]
fn a_rename_relabels_the_pills_and_lists_an_open_query_anew(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    let rename = |to: &str| {
        let mut people = directory();
        let mia = people.clients.get_mut(&ClientId::from(MIA));
        mia.expect("mia").name = to.into();
        ClientEvent::Directory(Arc::new(people))
    };
    b.type_text("@mia");
    b.keys("enter");
    assert_eq!(b.as_read(), "@mia ");
    b.event(rename("Milena"));
    assert_eq!(b.as_read(), "@Milena ");
    b.type_text("@mil");
    assert!(b.shows("mention-popup"));
    b.event(rename("mia"));
    assert!(!b.shows("mention-popup"), "nobody has that name any more");
    b.event(rename("Mildred"));
    assert!(b.shows("mention-popup"));
}

// ── The bars over the box ──────────────────────────────────────────────────

#[gpui::test]
fn a_chosen_reply_shows_its_bar_and_brings_the_keyboard_and_the_cross_drops_it(
    cx: &mut TestAppContext,
) {
    let mut b = bench(in_general(), cx);
    let desk = b.desk.read_with(&*b.cx, |desk, _| desk.focus.clone());
    b.cx.update(|window, cx| window.focus(&desk, cx));
    b.chat(ChatAction::Reply {
        channel: id_of(GENERAL),
        message: 5.into(),
    });
    assert!(b.shows("composer-reply"));
    b.type_text("yes");
    assert_eq!(b.draft(), "yes");
    b.told();
    b.click("composer-reply-cancel");
    assert!(
        matches!(&b.told()[..], [ChatAction::CancelReply(channel)] if *channel == id_of(GENERAL))
    );
    assert!(!b.shows("composer-reply"));
    b.type_text("!");
    assert_eq!(b.draft(), "yes!", "the box kept the keyboard");
}

#[gpui::test]
fn a_message_with_files_shows_how_far_it_is_and_can_be_stopped(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.type_text("only text");
    b.keys("enter");
    let text = b.model(|m| *m.chat.sends.keys().next().expect("on its way"));
    assert!(!b.shows(&format!("composer-sending-{text}")));
    b.attach(&["a.txt", "b.txt"]);
    b.keys("enter");
    let id = b.model(|m| *m.chat.sends.keys().last().expect("on its way"));
    assert!(b.shows(&format!("composer-sending-{id}")));
    assert!(!b.shows("waiting-files"), "the files went with it");
    b.chat_event(ChatEvent::UploadProgress {
        req_id: id,
        sent: 10,
        total: 40,
    });
    b.click(&format!("composer-sending-cancel-{id}"));
    assert!(!b.shows(&format!("composer-sending-{id}")));
    assert!(b.model(|m| !m.chat.sends.contains_key(&id)));
}

// ── Emoji ──────────────────────────────────────────────────────────────────

#[gpui::test]
fn picked_emoji_go_to_the_caret_one_after_another_and_escape_closes_the_picker(
    cx: &mut TestAppContext,
) {
    let mut b = bench(in_general(), cx);
    b.type_text("ab");
    b.keys("left");
    b.click("composer-emoji");
    let picker = b.bounds("emoji-popover").expect("the picker");
    let button = b.bounds("composer-emoji").expect("the button");
    assert!(picker.bottom() < button.top(), "it stands over the button");
    b.click("emoji-grinning_face");
    b.click("emoji-grinning_face");
    assert_eq!(b.draft(), "a😀😀b");
    assert!(b.shows("emoji-popover"));
    b.keys("escape");
    assert!(!b.shows("emoji-popover"));
    b.type_text("c");
    assert_eq!(b.draft(), "a😀😀cb");
    b.keys("backspace backspace");
    assert_eq!(b.draft(), "a😀b", "an emoji goes with one key");
}

#[gpui::test]
fn an_emoji_picked_for_a_message_is_a_reaction_and_closes_the_picker(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    let app = ViewApp::Test(b.store.clone());
    let button = gpui::Bounds::new(point(px(400.0), px(80.0)), size(px(28.0), px(28.0)));
    b.cx.update(|_, cx| emoji_popover::open(&app, id_of(GENERAL), Some(5.into()), button, cx));
    b.cx.run_until_parked();
    let picker = b.bounds("emoji-popover").expect("the picker");
    assert!(picker.top() > button.bottom(), "it stands under the button");
    b.click("emoji-grinning_face");
    assert!(!b.shows("emoji-popover"));
    assert!(matches!(
        &b.told()[..],
        [ChatAction::React { message, emoji, .. }] if *message == 5.into() && emoji == "😀"
    ));
    assert_eq!(b.draft(), "", "the box got nothing");
}

#[gpui::test]
fn a_second_press_on_the_button_closes_the_picker_and_a_send_does_too(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.click("composer-emoji");
    b.click("composer-emoji");
    assert!(!b.shows("emoji-popover"));
    b.click("composer-emoji");
    b.click("emoji-grinning_face");
    b.keys("enter");
    assert_eq!(b.model(|m| m.chat.sends.len()), 1);
    assert!(!b.shows("emoji-popover"));
    b.type_text("next");
    assert_eq!(b.draft(), "next");
}

// ── The waiting files ──────────────────────────────────────────────────────

#[gpui::test]
fn a_waiting_file_is_removed_with_its_cross_or_a_key_and_the_keyboard_goes_on(
    cx: &mut TestAppContext,
) {
    let mut b = bench(in_general(), cx);
    b.attach(&["a.txt", "b.txt", "c.txt"]);
    b.click("waiting-remove-2");
    assert_eq!(b.waiting(), ["a.txt", "c.txt"]);
    // The one that took its place has the keyboard, then the one before it, then the text.
    b.keys("delete");
    assert_eq!(b.waiting(), ["a.txt"]);
    b.keys("backspace");
    assert!(b.waiting().is_empty());
    assert!(!b.shows("waiting-files"));
    b.type_text("text");
    assert_eq!(b.draft(), "text");
}

#[gpui::test]
fn alt_and_an_arrow_move_a_waiting_file_and_keep_it_in_hand(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.attach(&["a.txt", "b.txt", "c.txt"]);
    b.click("waiting-file-1");
    b.keys("escape");
    b.keys("alt-right alt-right alt-right");
    assert_eq!(b.waiting(), ["b.txt", "c.txt", "a.txt"]);
    b.keys("alt-left");
    assert_eq!(b.waiting(), ["b.txt", "a.txt", "c.txt"]);
}

#[gpui::test]
fn a_dragged_file_takes_the_place_it_is_dropped_on(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.attach(&["a.txt", "b.txt", "c.txt"]);
    let (from, to) = (b.at("waiting-file-1"), b.at("waiting-file-3"));
    b.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    b.move_held(point(from.x + px(60.0), from.y));
    b.move_held(to);
    assert!(b.at("waiting-file-2").x < b.at("waiting-file-3").x);
    assert!(
        (b.at("waiting-file-2").x - from.x).abs() < px(1.0),
        "the others made room"
    );
    b.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    b.cx.run_until_parked();
    assert_eq!(b.waiting(), ["b.txt", "c.txt", "a.txt"]);
    assert!(!b.shows("file-dialog"), "the end of a drag is no click");

    // Escape gives a drag up.
    b.cx.simulate_mouse_down(to, MouseButton::Left, Modifiers::default());
    b.move_held(from);
    b.keys("escape");
    b.cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::default());
    b.cx.run_until_parked();
    assert_eq!(b.waiting(), ["b.txt", "c.txt", "a.txt"]);
}

#[gpui::test]
fn many_files_scroll_sideways_and_a_new_one_is_scrolled_to(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.attach(&["1", "2", "3", "4", "5", "6", "7", "8"]);
    let row = b.bounds("composer-box").expect("the box");
    assert!(
        b.at("waiting-file-8").x < row.right(),
        "the last one is in view"
    );
    assert!(b.shows("waiting-scroll-left") && !b.shows("waiting-scroll-right"));
    b.click("waiting-scroll-left");
    assert!(b.shows("waiting-scroll-right") && !b.shows("waiting-scroll-left"));
    let first = b.at("waiting-file-1");
    assert!(first.x > row.left());
    b.cx.simulate_event(gpui::ScrollEvent {
        position: first,
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-100.0))),
        ..Default::default()
    });
    b.cx.run_until_parked();
    assert_eq!(b.at("waiting-file-1").x, first.x - px(100.0));
}

// ── A file's dialog ────────────────────────────────────────────────────────

#[gpui::test]
fn a_files_dialog_renames_describes_and_publishes_it(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.attach(&["notes.old.txt"]);
    b.click("waiting-file-1");
    assert!(b.shows("file-dialog") && b.shows("file-dialog-text"));
    // The name is selected without its extension.
    b.type_text("plan");
    b.keys("tab");
    b.type_text("what we said");
    b.click("file-dialog-public");
    assert!(b.shows("file-dialog-public-chosen"));
    b.told();
    b.click("file-dialog-save");
    assert!(matches!(
        &b.told()[..],
        [ChatAction::SaveFile { name, description, public: true }]
            if name == "plan.txt" && description == "what we said"
    ));
    assert!(!b.shows("file-dialog"));
    assert!(b.shows("waiting-public-1"));
    // The keyboard is on the file again.
    b.keys("enter");
    assert!(b.shows("file-dialog"));
}

#[gpui::test]
fn a_files_dialog_is_given_up_with_its_button_escape_or_a_press_beside_it(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.attach(&["a.txt"]);
    for way in ["button", "escape", "beside"] {
        b.click("waiting-modify-1");
        b.type_text("renamed");
        b.told();
        match way {
            "button" => b.click("file-dialog-cancel"),
            "escape" => b.keys("escape"),
            _ => {
                let beside = point(px(4.0), px(4.0));
                b.cx.simulate_click(beside, Modifiers::default());
                b.cx.run_until_parked();
            }
        }
        assert!(
            matches!(&b.told()[..], [ChatAction::CancelFileEdit]),
            "{way}"
        );
        assert!(!b.shows("file-dialog"), "{way}");
        assert_eq!(b.waiting(), ["a.txt"], "{way}");
    }
}

#[gpui::test]
fn a_name_the_server_would_refuse_cannot_be_saved(cx: &mut TestAppContext) {
    let mut b = bench(in_general(), cx);
    b.attach(&["a"]);
    b.click("waiting-file-1");
    b.keys("ctrl-a backspace");
    assert!(b.shows("file-dialog-refusal"));
    b.told();
    b.keys("enter");
    b.click("file-dialog-save");
    assert!(b.told().is_empty());
    b.type_text("b");
    assert!(!b.shows("file-dialog-refusal"));
    b.keys("enter");
    assert_eq!(b.waiting(), ["b"]);
    assert!(!b.shows("file-dialog"));
}

// ── In the whole window ────────────────────────────────────────────────────

/// What a chat's box holds, as the model has it.
fn draft(w: &TestWindow<'_>, channel: u64) -> String {
    w.model(|m| m.chat.draft_text(&id_of(channel)).to_owned())
}

fn waiting(w: &TestWindow<'_>) -> Vec<(String, u64)> {
    w.model(|m| {
        let files = m.chat.pending_files(&id_of(GENERAL));
        files.iter().map(|f| (f.name.clone(), f.size)).collect()
    })
}

#[gpui::test]
fn an_opened_chat_takes_the_keyboard_and_each_keeps_its_own_text(cx: &mut TestAppContext) {
    let mut w = open(connected(), cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.type_text("for general");
    w.tab(TabAction::OpenChat(id_of(GAMES)));
    w.type_text("for games");
    assert_eq!(draft(&w, GENERAL), "for general");
    assert_eq!(draft(&w, GAMES), "for games");
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.keys("ctrl-z");
    w.type_text("!");
    assert_eq!(draft(&w, GENERAL), "for general!");
    assert_eq!(draft(&w, GAMES), "for games");
}

#[gpui::test]
fn the_same_chat_in_both_panes_has_one_text_one_picker_and_one_dialog(cx: &mut TestAppContext) {
    // Opening a chat the other pane holds goes to it there, so the second copy is made by naming
    // the pane.
    let mut model = connected();
    let now = Instant::now();
    let mut pinned = Vec::new();
    for channel in [GENERAL, GAMES] {
        let _ = model.act(Action::Tabs(TabAction::OpenChat(id_of(channel))), now);
        let tab = model.chat.layout.active_tab().expect("its tab").id;
        let _ = model.act(Action::Tabs(TabAction::Pin(tab)), now);
        pinned.push(tab);
    }
    let side = pylon_client_state::chat::layout::Side::Right;
    let _ = model.act(
        Action::Tabs(TabAction::Split {
            tab: pinned[1],
            side,
        }),
        now,
    );
    let right = model.chat.layout.active_pane_id();
    model.chat.layout.open(chat(GENERAL), Some(right), false);
    let copy = model.chat.layout.active_tab().expect("the copy").id;
    let _ = model.act(Action::Tabs(TabAction::Activate(copy)), now);
    let mut w = open(model, cx);
    assert_eq!(w.fronts(), [chat(GENERAL), chat(GENERAL)]);
    // Written in the second pane, gone on with in the first.
    w.type_text("one");
    let [first, _] = w.pane_ids()[..] else {
        panic!("two panes");
    };
    let second_box = w.at("composer-text");
    let first_box = point(second_box.x - px(500.0), second_box.y);
    w.click_at(first_box, MouseButton::Left, 1);
    assert_eq!(w.layout().active_pane_id(), first);
    w.keys("end");
    w.type_text(" two");
    assert_eq!(draft(&w, GENERAL), "one two");
    // Picked once, not once for each box, though both opened the picker.
    let second_smile = w.at("composer-emoji");
    let first_smile = point(
        second_smile.x - (second_box.x - first_box.x),
        second_smile.y,
    );
    w.click_at(first_smile, MouseButton::Left, 1);
    w.keys("escape");
    w.click_at(second_box, MouseButton::Left, 1);
    w.keys("home");
    w.click("composer-emoji");
    w.keys("escape");
    w.click_at(first_box, MouseButton::Left, 1);
    w.keys("end");
    w.click_at(first_smile, MouseButton::Left, 1);
    w.click("emoji-grinning_face");
    assert_eq!(draft(&w, GENERAL), "one two😀");
    w.keys("escape");
    w.act(Action::Chat(ChatAction::Attach {
        channel: id_of(GENERAL),
        files: vec![file("a.txt")],
    }));
    w.click("waiting-file-1");
    let drawn_by = w.model(|m| {
        let panes = m.chat.layout.panes().iter();
        panes
            .filter(|pane| file_dialog::edited(m, &id_of(GENERAL), pane.id).is_some())
            .count()
    });
    assert_eq!(drawn_by, 1);
    w.keys("ctrl-a");
    w.type_text("b.txt");
    w.keys("enter");
    assert_eq!(waiting(&w)[0].0, "b.txt");
    assert!(!w.shows("file-dialog"));
}

#[gpui::test]
fn a_chat_that_opens_leaves_the_keyboard_to_a_search_field(cx: &mut TestAppContext) {
    let mut w = open(connected(), cx);
    w.click("tab-people");
    w.click("people-search");
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.type_text("mi");
    assert_eq!(w.model(|m| m.ui.people_search.clone()), "mi");
    assert_eq!(draft(&w, GENERAL), "");
}

#[gpui::test]
fn pasted_pictures_files_and_too_long_a_text_become_waiting_files(cx: &mut TestAppContext) {
    let folder = Folder::new("pasted");
    let path = folder.0.join("copied.bin");
    std::fs::write(&path, [1, 2, 3]).unwrap();
    let mut model = connected();
    let limits = pylon_chat_api::ServerLimits {
        message_content_chars: Some(10),
        ..Default::default()
    };
    let _ = model.chat_event(1, ChatEvent::ServerLimits(limits), Instant::now());
    let mut w = open(model, cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));

    let picture = Image::from_bytes(ImageFormat::PNG, vec![7; 5]);
    w.cx.write_to_clipboard(ClipboardItem::new_image(&picture));
    w.keys("ctrl-v");
    let first = waiting(&w);
    assert!(first[0].0.starts_with("pasted-image-") && first[0].0.ends_with(".png"));

    w.cx.write_to_clipboard(ClipboardItem {
        entries: vec![gpui::ClipboardEntry::ExternalPaths(ExternalPaths(
            [path].into_iter().collect(),
        ))],
    });
    w.keys("ctrl-v");
    w.cx.write_to_clipboard(ClipboardItem::new_string("eleven char".into()));
    w.keys("ctrl-v");
    assert_eq!(
        waiting(&w)[1..],
        [("copied.bin".to_owned(), 3), ("message.txt".to_owned(), 11)]
    );
    assert_eq!(draft(&w, GENERAL), "", "nothing of it went into the text");
    w.cx.write_to_clipboard(ClipboardItem::new_string("ten chars.".into()));
    w.keys("ctrl-v");
    assert_eq!(draft(&w, GENERAL), "ten chars.");
}

fn drop_event(w: &mut TestWindow<'_>, event: FileDropEvent) {
    w.cx.simulate_event(event);
    w.cx.run_until_parked();
}

#[gpui::test]
fn files_held_over_the_chat_are_announced_and_dropped_ones_attached(cx: &mut TestAppContext) {
    let folder = Folder::new("dropped");
    let path = folder.0.join("dropped.txt");
    std::fs::write(&path, "dropped").unwrap();
    let paths = || ExternalPaths([path.clone()].into_iter().collect());
    let mut w = open(connected(), cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    let over = w.at(&format!("chat-feed-{GENERAL}"));
    let beside = w.at("rail");
    assert!(!w.shows("drop-overlay"));
    drop_event(
        &mut w,
        FileDropEvent::Entered {
            position: beside,
            paths: paths(),
        },
    );
    assert!(!w.shows("drop-overlay"));
    drop_event(&mut w, FileDropEvent::Pending { position: over });
    assert!(w.shows("drop-overlay"));
    drop_event(&mut w, FileDropEvent::Exited);
    assert!(!w.shows("drop-overlay"));
    assert!(waiting(&w).is_empty());

    // On the box as well as on the messages.
    for (n, at) in [over, w.at("composer-text")].into_iter().enumerate() {
        let entered = FileDropEvent::Entered {
            position: at,
            paths: paths(),
        };
        drop_event(&mut w, entered);
        drop_event(&mut w, FileDropEvent::Submit { position: at });
        assert!(!w.shows("drop-overlay"));
        assert_eq!(waiting(&w).len(), n + 1);
    }
    assert_eq!(waiting(&w)[0], ("dropped.txt".to_owned(), 7));
}

#[gpui::test]
fn the_plus_offers_a_file_and_opens_the_systems_dialog(cx: &mut TestAppContext) {
    let folder = Folder::new("plus");
    let path: PathBuf = folder.0.join("picked.txt");
    std::fs::write(&path, "picked").unwrap();
    let mut w = open(connected(), cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.click("composer-plus");
    assert_eq!(
        w.model(|m| m.ui.open_menu.clone()),
        Some(OpenMenu::Attach(id_of(GENERAL)))
    );
    w.keys("down enter");
    assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
    assert!(w.cx.did_prompt_for_paths());
    w.cx.simulate_path_prompt_response(|options| {
        assert!(options.multiple);
        Some(vec![path])
    });
    w.cx.run_until_parked();
    assert_eq!(waiting(&w), [("picked.txt".to_owned(), 6)]);
    w.type_text("with text");
    assert_eq!(draft(&w, GENERAL), "with text", "the box has the keyboard");
}

#[gpui::test]
fn a_file_past_a_limit_is_refused_in_the_models_words(cx: &mut TestAppContext) {
    let folder = Folder::new("refused");
    let path = folder.0.join("big.bin");
    std::fs::write(&path, vec![0; 2048]).unwrap();
    let mut model = connected();
    let limits = pylon_chat_api::ServerLimits {
        attachment_bytes: Some(1024),
        ..Default::default()
    };
    let _ = model.chat_event(1, ChatEvent::ServerLimits(limits), Instant::now());
    let mut w = open(model, cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    let at = w.at("composer-text");
    let paths = ExternalPaths([path].into_iter().collect());
    drop_event(
        &mut w,
        FileDropEvent::Entered {
            position: at,
            paths,
        },
    );
    drop_event(&mut w, FileDropEvent::Submit { position: at });
    assert!(waiting(&w).is_empty());
    assert_eq!(
        w.model(|m| m.ui.notices[0].text.clone()),
        "Couldn't attach file: big.bin is 2.0 KB; files can be at most 1.0 KB."
    );
}

#[gpui::test]
fn a_files_dialog_covers_the_window_from_a_narrow_pane(cx: &mut TestAppContext) {
    let mut w = open_sized(connected(), 700.0, 500.0, cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    w.act(Action::Chat(ChatAction::Attach {
        channel: id_of(GENERAL),
        files: vec![file("a.txt")],
    }));
    w.click("waiting-file-1");
    let dialog = w.bounds("file-dialog").expect("the dialog");
    let middle = dialog.center().x;
    assert!((middle - px(350.0)).abs() < px(2.0), "{middle:?}");
    // Its picture and buttons stay inside a low window.
    let save = w.bounds("file-dialog-save").expect("its button");
    assert!(dialog.top() > px(0.0) && save.bottom() < px(500.0));
    w.keys("escape");
    assert!(!w.shows("file-dialog"));
    assert!(w.model(|m| m.chat.file_edit.is_none()));
    assert_eq!(w.fronts(), [chat(GENERAL)], "only the dialog closed");
}

/// A folder of a test's own, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("pylon-composer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[gpui::test]
fn the_menu_of_the_plus_button_opens_above_it(cx: &mut TestAppContext) {
    let mut w = open(in_general(), cx);
    w.click("composer-plus");
    let menu = w.bounds("context-menu").expect("the menu is open");
    let button = w.bounds("composer-plus").unwrap();
    let between = button.top() - menu.bottom();
    // The menu itself stands on a whole pixel.
    assert!(
        (between - gpui::px(4.0)).abs() <= gpui::px(0.5),
        "{between:?}"
    );
    assert!((menu.left() - button.left()).abs() <= gpui::px(1.0));
    assert!(w.shows("attach-file"));
}
