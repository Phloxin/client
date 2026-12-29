// The box a message is written in, under a chat's feed, and what hangs on it: the reply bar, the
// messages with files on their way, the waiting files, the mention popup, the "+" and the emoji
// button, a direct chat's call button.
//
// Mounted by `chat_view.rs` at the bottom of a chat, one view for each pane that has the chat in
// front: made when its tab comes to the front, dropped when another takes its place.
//
// Reads, for `self.channel`:
// - `m.chat.draft_text(channel)` when the chat is opened, and again whenever
//   `m.chat.composer_revision(channel)` has moved or the chat's other composer changed it; the undo
//   history goes with the text that was there
// - `m.chat.composer.reply(channel)`, `m.chat.sends`, `m.chat.limits`, `m.can_write_in(channel)`,
//   `m.dm_call_button_state(channel)`; the waiting files in `strip.rs`, a file's dialog in
//   `file_dialog.rs`, the people in `mention_popup.rs`, a poll that waits in `poll_waiting.rs` and
//   its dialog in `../poll_dialog.rs`
//
// Sends `ChatAction::{Typed, Send, EditLast, CancelSend, CancelReply}`, what is pasted through
// `app.attach_images / attach_paths / attach_text`, `Action::Escape`, the "+" menu and the emoji
// picker, and for the call button `Action::{JoinChannel, LeaveCall}`.

mod file_dialog;
pub(crate) mod mention_popup;
mod poll_waiting;
mod strip;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use gpui::{
    AnyElement, App, BoxShadow, Context, CursorStyle, DevicePixels, Entity, EntityId, FocusHandle,
    Focusable as _, FontWeight, Hsla, MouseButton, Rgba, Size, Subscription, Window, div, point,
    prelude::*, px,
};
use pylon_call_api::ChannelId;
use pylon_client_state::{
    Action, CallButtonState, Changed, ChatAction, ClientModel, DeskAction, OpenMenu, Page,
    PollAccess,
    chat::{
        desk::format_bytes,
        layout::{Content, PaneId},
    },
    polls::text::PASTE_BLOCKED,
};
use pylon_ui::{
    Icon, emoji_text,
    motion::{Curve, Moves, Pace, moves},
    theme,
    widgets::{
        IconButton, PylonTooltipExt,
        multi_line_input::{EditorState, MultiLineInput, MultiLineInputEvent},
    },
};

use self::{
    file_dialog::FileDialog,
    mention_popup::{MentionPopup, PopupSide},
    poll_waiting::Waiting,
    strip::WaitingStrip,
};
use crate::{
    app::{ClientApp, PictureState},
    views::{
        connection::ViewApp,
        emoji_popover::{self, EmojiPicked},
        menus::attach,
        parts::{BoundsSlot, count_of, measure},
        poll_dialog::PollDialogView,
    },
};

const PLUS_TURNS: Pace = Pace::Curve(
    std::time::Duration::from_millis(280),
    Curve(0.2, 0.9, 0.3, 1.2),
);

const PLACEHOLDER: &str = "Message...";
const PLACEHOLDER_DISABLED: &str = "Join a channel to chat";

const BUTTON: f32 = 34.0;
/// The call button is as high as the box with one line in it.
const CALL_BUTTON: f32 = 48.0;

pub struct ComposerView {
    app: ViewApp,
    pane: PaneId,
    channel: ChannelId,
    editor: Entity<MultiLineInput>,
    mentions: Entity<MentionPopup>,
    strip: Entity<WaitingStrip>,
    dialog: Entity<FileDialog>,
    poll_dialog: Entity<PollDialogView>,
    /// What of the model the editor was last brought up to.
    revision: u64,
    draft: String,
    writable: bool,
    paste_limit: Option<usize>,
    /// The message the reply bar was last drawn for.
    replies_to: Option<pylon_call_api::Snowflake>,

    /// The message box, its frame included.
    frame: BoundsSlot,
    plus: BoundsSlot,
    smile: BoundsSlot,
    call_focus: FocusHandle,
    /// The emoji picker was opened from here: the chat's other composer hears its picks too.
    picks_emoji: bool,
    emoji: Option<Subscription>,
    _editor: Subscription,
}

impl ComposerView {
    pub(crate) fn new(
        app: ViewApp,
        pane: PaneId,
        channel: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The people's names come with `SIDEBAR`, whether we are connected too.
        let watched = Changed::COMPOSER | Changed::CALL_BAR | Changed::SIDEBAR | Changed::OVERLAY;
        app.subscribe(cx, move |_, changed, cx| {
            if changed.intersects(watched) {
                cx.notify();
            }
        })
        .detach();
        let (draft, revision, writable, paste_limit, replies_to) = app.read_model(cx, |m| {
            (
                m.chat.draft_text(&channel).to_owned(),
                m.chat.composer_revision(&channel),
                m.can_write_in(&channel),
                paste_limit(m),
                reply_target(m, &channel),
            )
        });
        let editor = cx.new(|cx| {
            let mut editor = MultiLineInput::new(window, cx)
                .placeholder(placeholder(writable))
                .with_wire(&draft);
            editor.set_paste_limit(paste_limit);
            editor.set_disabled(!writable, window, cx);
            editor
        });
        let heard = cx.subscribe(&editor, |this, _, event, cx| this.on_editor(event, cx));
        let frame = BoundsSlot::default();
        let mentions = {
            let (app, editor, around) = (app.clone(), editor.clone(), Rc::clone(&frame));
            cx.new(|cx| MentionPopup::new(app, editor, PopupSide::Above, around, window, cx))
        };
        let strip =
            cx.new(|cx| WaitingStrip::new(app.clone(), channel.clone(), editor.clone(), cx));
        let dialog = {
            let (app, channel, strip) = (app.clone(), channel.clone(), strip.clone());
            cx.new(|cx| FileDialog::new(app, pane, channel, strip, cx))
        };
        let poll_dialog = {
            let (app, channel) = (app.clone(), channel.clone());
            let back_to = editor.focus_handle(cx);
            cx.new(|cx| PollDialogView::new(app, pane, channel, back_to, cx))
        };
        // Who had the keyboard before; the frame that is being drawn is over when it is taken.
        let before = Keyboard::of(window);
        cx.defer_in(window, move |this, window, cx| {
            if this.takes_keyboard(before, cx) {
                this.focus_editor(window, cx);
            }
        });
        Self {
            app,
            pane,
            channel,
            editor,
            mentions,
            strip,
            dialog,
            poll_dialog,
            revision,
            draft,
            writable,
            paste_limit,
            replies_to,
            frame,
            plus: BoundsSlot::default(),
            smile: BoundsSlot::default(),
            call_focus: cx.focus_handle().tab_stop(true),
            picks_emoji: false,
            emoji: None,
            _editor: heard,
        }
    }

    // ── The keyboard ───────────────────────────────────────────────────────

    /// Gives the box the keyboard.
    pub(crate) fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
    }

    /// Whether the chat that just came to the front takes the keyboard: in the pane things open
    /// into, with nothing over it. Not from somebody who writes in a search field, and not from
    /// somebody who goes through the tabs with keys that would then be typed.
    fn takes_keyboard(&self, before: Keyboard, cx: &App) -> bool {
        let free = match before {
            Keyboard::Message | Keyboard::Pointer => true,
            Keyboard::Field | Keyboard::Keys => false,
        };
        free && self.app.read_model(cx, |m| is_uncovered(m, self.pane))
    }

    // ── What the editor tells ──────────────────────────────────────────────

    fn on_editor(&mut self, event: &MultiLineInputEvent, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        match event {
            MultiLineInputEvent::Changed => {
                let text = self.editor.read(cx).wire();
                self.act(ChatAction::Typed { channel, text }, cx);
                // The model may keep less of a very long text.
                self.draft = self
                    .app
                    .read_model(cx, |m| m.chat.draft_text(&self.channel).to_owned());
            }
            MultiLineInputEvent::Submit => {
                let text = self.editor.read(cx).wire();
                self.act(ChatAction::Send { channel, text }, cx);
            }
            // With a poll in it the box is not empty.
            MultiLineInputEvent::ArrowUpInEmpty if self.has_poll(cx) => {}
            MultiLineInputEvent::ArrowUpInEmpty => {
                let text = self.editor.read(cx).wire();
                self.act(ChatAction::EditLast { channel, text }, cx);
            }
            MultiLineInputEvent::Escape => self.app.act(Action::Escape, cx),
            MultiLineInputEvent::PasteImages(images) => {
                let images = images.clone();
                self.with_app(cx, |app, cx| app.attach_images(channel, images, cx));
            }
            MultiLineInputEvent::PasteFiles(files) => {
                let paths = files.paths().to_vec();
                self.with_app(cx, |app, cx| app.attach_paths(channel, paths, cx));
            }
            MultiLineInputEvent::PasteLongText(_) if self.has_poll(cx) => {
                let why = DeskAction::Say(PASTE_BLOCKED.to_owned());
                self.app.act(Action::Desk(why), cx);
            }
            MultiLineInputEvent::PasteLongText(text) => {
                let text = text.clone();
                self.with_app(cx, |app, cx| app.attach_text(channel, text, cx));
            }
            MultiLineInputEvent::Focused | MultiLineInputEvent::Blurred => cx.notify(),
            // The popup's own.
            MultiLineInputEvent::MentionQueryStarted(_)
            | MultiLineInputEvent::MentionQueryChanged(_)
            | MultiLineInputEvent::MentionQueryEnded
            | MultiLineInputEvent::PopupKey(_) => {}
        }
    }

    /// Whether a poll waits to go with the message.
    fn has_poll(&self, cx: &App) -> bool {
        self.app
            .read_model(cx, |m| m.polls.waiting(&self.channel).is_some())
    }

    fn act(&self, action: ChatAction, cx: &mut App) {
        self.app.act(Action::Chat(action), cx);
    }

    fn with_app(
        &self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut ClientApp, &mut Context<ClientApp>),
    ) {
        match &self.app {
            ViewApp::Live(app) => app.update(cx, run),
            #[cfg(test)]
            ViewApp::Test(_) => {}
        }
    }

    // ── What the model tells ───────────────────────────────────────────────

    /// Brings the editor up to the model, before it is drawn.
    fn follow_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (draft, revision, writable, limit, replies_to, emoji_open, elsewhere) =
            self.app.read_model(cx, |m| {
                let draft = m.chat.draft_text(&self.channel);
                (
                    (draft != self.draft).then(|| draft.to_owned()),
                    m.chat.composer_revision(&self.channel),
                    m.can_write_in(&self.channel),
                    paste_limit(m),
                    reply_target(m, &self.channel),
                    m.ui.open_menu.as_ref() == Some(&self.emoji_menu()),
                    is_in_both_panes(m, &self.channel),
                )
            });
        let emptied = revision != self.revision;
        // A draft that is gone though nobody sent it was only dropped to make room for others.
        let written_elsewhere = draft
            .as_ref()
            .is_some_and(|draft| !draft.is_empty() || elsewhere);
        if emptied || written_elsewhere {
            self.revision = revision;
            self.draft = draft.unwrap_or_else(|| self.draft.clone());
            let state = EditorState::from_wire(&self.draft);
            self.editor.update(cx, |editor, cx| {
                editor.replace_state(state, window, cx);
            });
        }
        if emptied && emoji_open {
            let app = self.app.clone();
            cx.defer(move |cx| app.act(Action::CloseMenu, cx));
        }
        if writable != self.writable {
            self.writable = writable;
            self.editor.update(cx, |editor, cx| {
                editor.set_disabled(!writable, window, cx);
                editor.set_placeholder(placeholder(writable), cx);
            });
        }
        if limit != self.paste_limit {
            self.paste_limit = limit;
            self.editor
                .update(cx, |editor, _| editor.set_paste_limit(limit));
        }
        if replies_to != self.replies_to {
            let chosen = replies_to.is_some();
            self.replies_to = replies_to;
            if chosen && self.app.read_model(cx, |m| is_uncovered(m, self.pane)) {
                self.focus_editor(window, cx);
            }
        }
        self.picks_emoji &= emoji_open;
    }

    fn emoji_menu(&self) -> OpenMenu {
        OpenMenu::Emoji {
            channel: self.channel.clone(),
            message: None,
        }
    }

    // ── The buttons ────────────────────────────────────────────────────────

    fn open_attach_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Closing the menu gives the keyboard back to who has it now.
        self.focus_editor(window, cx);
        attach::open(&self.app, self.channel.clone(), self.plus.get(), cx);
    }

    fn open_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.emoji.is_none() {
            self.emoji = emoji_popover::on_picked(window, cx, Self::on_emoji);
        }
        self.picks_emoji = true;
        self.focus_editor(window, cx);
        emoji_popover::open(&self.app, self.channel.clone(), None, self.smile.get(), cx);
    }

    fn on_emoji(&mut self, picked: &EmojiPicked, window: &mut Window, cx: &mut Context<Self>) {
        if !self.picks_emoji || picked.channel != self.channel {
            return;
        }
        self.editor.update(cx, |editor, cx| {
            editor.insert_text(&picked.emoji, window, cx);
            editor.focus(window, cx);
        });
    }

    // ── Drawing ────────────────────────────────────────────────────────────

    fn render_reply(&self, name: String) -> impl IntoElement + use<> {
        let (app, channel) = (self.app.clone(), self.channel.clone());
        bar()
            .debug_selector(|| "composer-reply".to_string())
            .child(Icon::ArrowBackUp.render(px(14.0), theme::text_3()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .child(div().flex_none().child("Replying to\u{a0}"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::BOLD)
                            .child(emoji_text(name)),
                    ),
            )
            .child(cross(
                "composer-reply-cancel",
                "Cancel reply (Esc)",
                move |cx| {
                    let action = ChatAction::CancelReply(channel.clone());
                    app.act(Action::Chat(action), cx);
                },
            ))
    }

    /// A message with files that is still on its way: how far it is, and a way to stop it.
    fn render_sending(&self, sending: &OnItsWay) -> impl IntoElement + use<> {
        let (app, id) = (self.app.clone(), sending.id);
        let done = match sending.progress {
            Some((sent, total)) if total > 0 => (sent as f32 / total as f32).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let told = sending.progress.map(|(sent, total)| {
            div()
                .flex_none()
                .font_features(theme::tabular_nums())
                .text_color(theme::text_muted())
                .child(format!("{} of {}", format_bytes(sent), format_bytes(total)))
        });
        bar()
            .debug_selector(move || format!("composer-sending-{id}"))
            .relative()
            .overflow_hidden()
            .child(Icon::Paperclip.render(px(14.0), theme::text_3()))
            .child(div().flex_1().min_w_0().truncate().child(format!(
                "Sending {}",
                count_of(sending.files, "file", "files")
            )))
            .children(told)
            .child(cross(
                &format!("composer-sending-cancel-{id}"),
                "Cancel",
                move |cx| app.act(Action::Chat(ChatAction::CancelSend(id)), cx),
            ))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .h(px(2.0))
                    .w(gpui::relative(done))
                    .bg(theme::primary()),
            )
    }

    fn icon_button(
        &self,
        (id, icon, tooltip): (&'static str, Icon, &'static str),
        open: bool,
        at: &BoundsSlot,
        run: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.entity();
        div()
            .id((id, 0_usize))
            .debug_selector(move || id.to_string())
            .relative()
            .flex_none()
            .when(!open, |el| el.pylon_tooltip(tooltip))
            .child(measure(at))
            .child(
                IconButton::new(id, icon)
                    .size(px(BUTTON))
                    .icon_size(px(20.0))
                    .active(open)
                    .disabled(!self.writable)
                    // The plus becomes a cross while its menu is open.
                    .when(icon == Icon::Plus, |button| {
                        let open = open && moves(Moves::Overlays, cx);
                        button.icon_turn(if open { 45.0 } else { 0.0 }, PLUS_TURNS, Moves::Overlays)
                    })
                    .on_click(move |window, cx| this.update(cx, |this, cx| run(this, window, cx))),
            )
    }

    fn render_box(
        &self,
        menu: Option<OpenMenu>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_keyboard = self.editor.focus_handle(cx).is_focused(window)
            || self.strip.read(cx).has_keyboard(window);
        let attach_open = menu == Some(OpenMenu::Attach(self.channel.clone()));
        let emoji_open = menu == Some(self.emoji_menu());
        let (makes_polls, poll) = self.app.read_model(cx, |m| {
            (
                m.poll_access(&self.channel) != PollAccess::Unsupported,
                Waiting::of(m, &self.channel),
            )
        });
        let plus = if makes_polls {
            "Attach or poll"
        } else {
            "Attach"
        };
        let poll = poll.map(|poll| {
            let this = cx.entity();
            poll_waiting::render(&self.app, &self.channel, poll, move |window, cx| {
                this.update(cx, |this, cx| this.focus_editor(window, cx));
            })
        });
        let attach = self.icon_button(
            ("composer-plus", Icon::Plus, plus),
            attach_open,
            &self.plus,
            Self::open_attach_menu,
            cx,
        );
        let smile = self.icon_button(
            ("composer-emoji", Icon::MoodSmile, "Emoji"),
            emoji_open,
            &self.smile,
            Self::open_emoji,
            cx,
        );
        let text = div()
            .id("composer-text")
            .debug_selector(|| "composer-text".to_string())
            .flex_1()
            .min_w_0()
            .px(px(6.0))
            .py(px(7.0))
            .map(|el| {
                if self.writable {
                    el.cursor(CursorStyle::IBeam)
                } else {
                    el.cursor(CursorStyle::OperationNotAllowed)
                }
            })
            // The room around the text belongs to it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.prevent_default();
                    this.focus_editor(window, cx);
                }),
            )
            .child(self.editor.clone());
        div()
            .debug_selector(|| "composer-box".to_string())
            .relative()
            .flex_1()
            .min_w_0()
            .p(px(6.0))
            .rounded(px(theme::RADIUS_XL))
            .bg(theme::ground(theme::Ground::Composer))
            .border_1()
            .border_color(if has_keyboard {
                Hsla::from(theme::primary()).opacity(0.55)
            } else {
                theme::hairline().into()
            })
            .when(has_keyboard, |el| {
                if theme::see_through() {
                    // A shadow would show under the box too, which lets it through.
                    el.child(glow_ring())
                } else {
                    el.shadow(focus_glow())
                }
            })
            .child(frame_measure(&self.frame))
            .children(poll)
            .child(self.strip.clone())
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(4.0))
                    .min_w_0()
                    .child(attach)
                    .child(text)
                    .child(smile),
            )
            .into_any_element()
    }

    fn render_call_button(&self, state: &CallButtonState) -> impl IntoElement + use<> {
        let leaves = matches!(state, CallButtonState::Leave);
        let joins = matches!(state, CallButtonState::Join { .. });
        let enabled = state.enabled();
        let tooltip = match state {
            CallButtonState::Leave => "Leave call".to_owned(),
            CallButtonState::Join { tooltip, .. } => tooltip.clone(),
            other => other.label().to_owned(),
        };
        let (icon, color) = if matches!(state, CallButtonState::Leave | CallButtonState::Leaving) {
            (Icon::PhoneOff, theme::danger())
        } else {
            (Icon::PhoneCall, theme::success())
        };
        let ground = |share: f32| over(color, share, box_ground());
        let hovered = ground(if joins { 0.26 } else { 0.16 });
        let (app, channel) = (self.app.clone(), self.channel.clone());
        div()
            .id("composer-call")
            .debug_selector(|| "composer-call".to_string())
            .flex_none()
            .size(px(CALL_BUTTON))
            .rounded(px(theme::RADIUS_XL))
            .border_1()
            .border_color(theme::hairline())
            .bg(if joins { ground(0.16) } else { box_ground() })
            .flex()
            .items_center()
            .justify_center()
            .pylon_tooltip(tooltip)
            .map(|el| {
                if !enabled {
                    return el.opacity(0.45).cursor(CursorStyle::OperationNotAllowed);
                }
                el.cursor_pointer()
                    .hover(move |style| style.bg(hovered))
                    .track_focus(&self.call_focus)
                    .focus_visible(|style| style.border_color(theme::focus_ring()))
                    .on_click(move |_, _, cx| {
                        let action = if leaves {
                            Action::LeaveCall
                        } else {
                            Action::JoinChannel(channel.clone())
                        };
                        app.act(action, cx);
                    })
            })
            .child(icon.render(px(20.0), color))
    }
}

/// What the user was at when a chat came to the front.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keyboard {
    /// Writing a message, in another chat then.
    Message,
    /// Writing in a field of one line: a search.
    Field,
    /// Pressing keys that are typed nowhere.
    Keys,
    Pointer,
}

impl Keyboard {
    fn of(window: &Window) -> Self {
        let contexts = window.context_stack();
        let within = |name: &str| contexts.iter().any(|context| context.contains(name));
        if within("MultiLineInput") {
            Self::Message
        } else if within("TextInput") {
            Self::Field
        } else if window.last_input_was_keyboard() {
            Self::Keys
        } else {
            Self::Pointer
        }
    }
}

/// A message on its way, as it is drawn.
struct OnItsWay {
    id: u64,
    files: usize,
    progress: Option<(u64, u64)>,
}

fn placeholder(writable: bool) -> &'static str {
    if writable {
        PLACEHOLDER
    } else {
        PLACEHOLDER_DISABLED
    }
}

fn paste_limit(m: &ClientModel) -> Option<usize> {
    m.chat.limits.as_ref()?.message_content_chars
}

fn reply_target(m: &ClientModel, channel: &ChannelId) -> Option<pylon_call_api::Snowflake> {
    let reply = m.chat.composer.reply(channel)?;
    Some(reply.message.clone())
}

/// Whether `pane` is the one things open into, with no menu, dialog or page over it.
fn is_uncovered(m: &ClientModel, pane: PaneId) -> bool {
    m.chat.layout.active_pane_id() == pane
        && m.ui.page == Page::Stage
        && m.ui.open_menu.is_none()
        && m.ui.confirm.is_none()
        && m.ui.share_picker.is_none()
        && m.chat.server_dialog.is_none()
        && m.chat.ask_password.is_none()
        && m.chat.file_edit.is_none()
        && m.polls.dialog.is_none()
        && m.chat.viewer.is_none()
}

fn is_in_both_panes(m: &ClientModel, channel: &ChannelId) -> bool {
    let chat = Content::Chat(channel.clone());
    let layout = &m.chat.layout;
    let shown = |pane| {
        layout
            .front_tab(pane)
            .is_some_and(|tab| tab.content == chat)
    };
    layout.panes().iter().filter(|pane| shown(pane)).count() > 1
}

/// The picture of a file that waits in a composer.
fn waiting_picture(
    app: &ViewApp,
    view: EntityId,
    channel: &ChannelId,
    file: u64,
    shown_in: Size<DevicePixels>,
    cx: &mut App,
) -> PictureState {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| {
            app.waiting_picture(view, channel, file, shown_in, cx)
        }),
        #[cfg(test)]
        ViewApp::Test(_) => PictureState::Loading,
    }
}

/// What the box is filled with: the well's colour, a little of the canvas showing through.
fn box_ground() -> Rgba {
    over(theme::well(), 0.85, theme::canvas())
}

/// `share` of one colour laid over another.
fn over(color: Rgba, share: f32, ground: Rgba) -> Rgba {
    let mix = |top: f32, under: f32| top * share + under * (1.0 - share);
    Rgba {
        r: mix(color.r, ground.r),
        g: mix(color.g, ground.g),
        b: mix(color.b, ground.b),
        a: 1.0,
    }
}

/// The soft ring around the box while it has the keyboard.
fn focus_glow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: Hsla::from(theme::primary()).opacity(0.12),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(3.0),
        inset: false,
    }]
}

/// The same as a frame around the box.
fn glow_ring() -> impl IntoElement {
    const WIDE: f32 = 3.0;
    div()
        .absolute()
        // From inside the box's own frame.
        .inset(px(-1.0 - WIDE))
        .border(px(WIDE))
        .border_color(Hsla::from(theme::primary()).opacity(0.12))
        .rounded(px(theme::RADIUS_XL + WIDE))
}

/// Notes the box with its frame, which lies outside of what a child is laid out in.
fn frame_measure(slot: &BoundsSlot) -> impl IntoElement + use<> {
    div()
        .absolute()
        .top(px(-1.0))
        .left(px(-1.0))
        .right(px(-1.0))
        .bottom(px(-1.0))
        .child(measure(slot))
}

/// A line over the box, as wide as it.
fn bar() -> gpui::Div {
    div()
        .mt(px(theme::SPACE_2))
        .mx(px(theme::SPACE_5))
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(theme::hairline())
        .bg(theme::ground(theme::Ground::Well))
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(theme::TEXT_SM))
        .line_height(px(18.0))
        .text_color(theme::text_2())
}

/// The small cross at the end of a bar. It leaves the keyboard where it is.
fn cross(id: &str, tooltip: &'static str, run: impl Fn(&mut App) + 'static) -> impl IntoElement {
    let id = gpui::SharedString::from(id.to_owned());
    div()
        .id(id.clone())
        .debug_selector({
            let id = id.clone();
            move || id.to_string()
        })
        .group(id.clone())
        .flex_none()
        .p(px(2.0))
        .rounded(px(theme::RADIUS_MD))
        .cursor_pointer()
        .hover(|style| style.bg(theme::canvas()))
        .pylon_tooltip(tooltip)
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| run(cx))
        .child(
            Icon::X
                .render(px(14.0), theme::text_muted())
                .group_hover(id, |style| style.text_color(theme::text())),
        )
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_model(window, cx);
        let channel = &self.channel;
        let (reply, sending, call, menu) = self.app.read_model(cx, |m| {
            let sends = m.chat.sends.iter();
            (
                m.chat
                    .composer
                    .reply(channel)
                    .map(|reply| m.name_of(&reply.author).to_owned()),
                sends
                    // A message of text alone is there before a bar could be read.
                    .filter(|(_, sending)| &sending.channel == channel && sending.files > 0)
                    .map(|(&id, sending)| OnItsWay {
                        id,
                        files: sending.files,
                        progress: sending.progress,
                    })
                    .collect::<Vec<_>>(),
                m.is_dm_channel(channel)
                    .then(|| m.dm_call_button_state(channel)),
                m.ui.open_menu.clone(),
            )
        });
        let selector = format!("composer-{}", channel.as_str());
        div()
            .debug_selector(move || selector)
            .relative()
            .flex_none()
            .w_full()
            .min_w_0()
            .bg(theme::ground(theme::Ground::Page))
            .children(sending.iter().map(|sending| self.render_sending(sending)))
            .children(reply.map(|name| self.render_reply(name)))
            .child(
                div()
                    .mt(px(theme::SPACE_2))
                    .mx(px(theme::SPACE_5))
                    .mb(px(theme::SPACE_4))
                    .min_w_0()
                    .flex()
                    .items_end()
                    .gap(px(theme::SPACE_2))
                    .child(self.render_box(menu, window, cx))
                    .children(call.map(|state| self.render_call_button(&state))),
            )
            .child(self.mentions.clone())
            .child(self.dialog.clone())
            .child(self.poll_dialog.clone())
    }
}
