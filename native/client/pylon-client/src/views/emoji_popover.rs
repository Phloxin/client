// The emoji picker of a composer or for a reaction.
//
// Mounted by the window's root over the panes; open while the model's menu is `OpenMenu::Emoji`.
// Whoever opens it notes the button it belongs to: `emoji_popover::open(&app, channel, message,
// bounds of the button, cx)`.
//
// Reads `OpenMenu::Emoji { channel, message }`: with no message the picked emoji goes into the
// channel's composer, else it is a reaction.
//
// Open too while the menu is `OpenMenu::PlusPollEmoji`, for an option of a poll: `polls.picking` says for
// which, and the button is given to `open_for_poll`. There the emoji can be taken away again. It stands
// over the dialog the option may be in.
//
// Sends `PollAction::ChooseEmoji` for a poll and `ChatAction::React { channel, message, emoji }` for a reaction, and closes. A pick for the
// composer is told with `EmojiPicked`, which the composer hears through `on_picked`; the picker
// stays open for another.

use gpui::{
    Anchor, App, Bounds, Context, Entity, EventEmitter, Pixels, Subscription, WeakEntity, Window,
    div, point, prelude::*, px, size,
};
use pylon_call_api::{ChannelId, Snowflake as MessageId};
use pylon_client_state::{
    Action, Changed, ChatAction, ClientModel, OpenMenu, PollAction, polls::EmojiFor,
};
use pylon_ui::{
    Icon, theme,
    widgets::{EMOJI_PICKER_HEIGHT, EMOJI_PICKER_WIDTH, EmojiPicker, EmojiPickerEvent, Popover},
};

use crate::views::connection::ViewApp;

/// How far the widget stands under what it is opened for, and how far over a composer's button: clear
/// of the box the button is in.
const GAP_UNDER: f32 = 6.0;
const GAP_OVER: f32 = 10.0;
const CLEAR_HEIGHT: f32 = 33.0;

/// An emoji was picked for the composer of `channel`.
#[derive(Debug, Clone)]
pub struct EmojiPicked {
    pub channel: ChannelId,
    pub emoji: String,
}

#[derive(Default)]
struct Button(Bounds<Pixels>);

impl gpui::Global for Button {}

/// The window's one popover, for the composers that hear its picks.
struct Shared(WeakEntity<EmojiPopoverView>);

impl gpui::Global for Shared {}

/// Opens the picker at `button`, for `channel`'s composer or for a reaction to `message`.
pub(crate) fn open(
    app: &ViewApp,
    channel: ChannelId,
    message: Option<MessageId>,
    button: Bounds<Pixels>,
    cx: &mut App,
) {
    cx.set_global(Button(button));
    app.act(Action::OpenMenu(OpenMenu::Emoji { channel, message }), cx);
}

/// Opens the picker at `button`, for an option of a poll.
pub(crate) fn open_for_poll(app: &ViewApp, of: EmojiFor, button: Bounds<Pixels>, cx: &mut App) {
    cx.set_global(Button(button));
    app.act(Action::Poll(PollAction::PickEmoji(of)), cx);
}

/// Whether the option the picker is open for has an emoji.
fn has_emoji(m: &ClientModel) -> bool {
    let polls = &m.polls;
    match polls.picking {
        Some(EmojiFor::Row(key)) => polls.dialog.as_ref().is_some_and(|dialog| {
            let mut options = dialog.form.options.iter();
            options.any(|option| option.key == key && option.emoji.is_some())
        }),
        Some(EmojiFor::Added) => (polls.add_option.as_ref()).is_some_and(|add| add.emoji.is_some()),
        None => false,
    }
}

/// Takes the emoji away from a poll's option, over the picker.
fn no_emoji(app: &ViewApp) -> impl IntoElement + use<> {
    let app = app.clone();
    div()
        .id("emoji-popover-clear")
        .debug_selector(|| "emoji-popover-clear".to_string())
        .w_full()
        .h(px(CLEAR_HEIGHT))
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .border_b_1()
        .border_color(theme::border_light())
        .rounded_t(px(theme::MENU_RADIUS - 1.0))
        .text_size(px(theme::TEXT_SM))
        .text_color(theme::text_2())
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
        .on_click(move |_, _, cx| {
            app.act(Action::Poll(PollAction::ChooseEmoji(None)), cx);
        })
        .child(Icon::X.render(px(14.0), theme::text_2()))
        .child("No emoji")
}

/// Hears every emoji picked for a composer. `None` when the window has no picker.
pub(crate) fn on_picked<V: 'static>(
    window: &Window,
    cx: &mut Context<V>,
    heard: impl Fn(&mut V, &EmojiPicked, &mut Window, &mut Context<V>) + 'static,
) -> Option<Subscription> {
    let popover = cx.try_global::<Shared>()?.0.upgrade()?;
    Some(
        cx.subscribe_in(&popover, window, move |view, _, picked, window, cx| {
            heard(view, picked, window, cx);
        }),
    )
}

pub struct EmojiPopoverView {
    app: ViewApp,
    picker: Entity<EmojiPicker>,
    /// What the picker is open for, and the popover it is in.
    shown: Option<(OpenMenu, Entity<Popover>)>,
}

impl EventEmitter<EmojiPicked> for EmojiPopoverView {}

impl EmojiPopoverView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();
        let this = cx.weak_entity();
        let picker = cx.new(|cx| {
            EmojiPicker::new(cfg!(windows), cx).on_event(move |event, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    let Some((of, _)) = &this.shown else {
                        return;
                    };
                    let of = of.clone();
                    match event {
                        EmojiPickerEvent::Picked(emoji) => this.picked(&of, emoji.emoji, cx),
                        EmojiPickerEvent::Dismissed => this.close(&of, cx),
                    }
                });
            })
        });
        let this = cx.weak_entity();
        cx.set_global(Shared(this));
        Self {
            app,
            picker,
            shown: None,
        }
    }

    fn picked(&mut self, of: &OpenMenu, emoji: &str, cx: &mut Context<Self>) {
        let emoji = emoji.to_owned();
        if *of == OpenMenu::PlusPollEmoji {
            let choose = PollAction::ChooseEmoji(Some(emoji));
            return self.app.act(Action::Poll(choose), cx);
        }
        let OpenMenu::Emoji { channel, message } = of.clone() else {
            return;
        };
        match message {
            None => cx.emit(EmojiPicked { channel, emoji }),
            Some(message) => {
                self.close(of, cx);
                let react = ChatAction::React {
                    channel,
                    message,
                    emoji,
                };
                self.app.act(Action::Chat(react), cx);
            }
        }
    }

    /// Closes the menu, if it is still this one: another may have taken its place already.
    fn close(&self, of: &OpenMenu, cx: &mut Context<Self>) {
        if self
            .app
            .read_model(cx, |m| m.ui.open_menu.as_ref() == Some(of))
        {
            self.app.act(Action::CloseMenu, cx);
        }
    }

    /// Opens or closes the popover so that it is there for `wanted` alone.
    fn follow(&mut self, wanted: Option<OpenMenu>, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.as_ref().map(|(of, _)| of) == wanted.as_ref() {
            return;
        }
        if let Some((_, popover)) = self.shown.take() {
            // The keyboard goes back to where it was, unless it has gone somewhere else since.
            let focus = popover.read(cx).focus_handle.clone();
            let has_keyboard = focus.contains_focused(window, cx);
            popover.update(cx, |popover, cx| {
                popover.dismiss(has_keyboard, window, cx);
            });
        }
        let Some(of) = wanted else {
            return;
        };
        let button = cx.default_global::<Button>().0;
        let for_composer = matches!(of, OpenMenu::Emoji { message: None, .. });
        let for_poll = of == OpenMenu::PlusPollEmoji;
        let clears = for_poll && self.app.read_model(cx, has_emoji);
        let app = self.app.clone();
        let (picker, this, dismissed) = (self.picker.clone(), cx.weak_entity(), of.clone());
        let popover = cx.new(|cx| {
            let popover = Popover::new(cx)
                .width(px(EMOJI_PICKER_WIDTH + 2.0))
                .flush()
                .content(move |_, _| {
                    div()
                        .debug_selector(|| "emoji-popover".to_string())
                        .w(px(EMOJI_PICKER_WIDTH))
                        .children(clears.then(|| no_emoji(&app)))
                        .child(
                            div()
                                .w_full()
                                .h(px(EMOJI_PICKER_HEIGHT))
                                .child(picker.clone()),
                        )
                        .into_any_element()
                })
                .on_dismiss(move |_, cx| {
                    // Also called while this view is being drawn, when the model closed the menu.
                    let (this, dismissed) = (this.clone(), dismissed.clone());
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |this, cx| this.close(&dismissed, cx));
                    });
                });
            let popover = if for_poll {
                popover.over_dialogs()
            } else {
                popover
            };
            if for_composer {
                popover.placement(Anchor::TopRight, Anchor::BottomRight)
            } else {
                popover.placement(Anchor::BottomLeft, Anchor::TopLeft)
            }
        });
        let target = if for_composer {
            // The widget's gap goes down, also over the button, so the button is taken to be higher by
            // it and by the gap wanted, at either side.
            let more = px(GAP_UNDER + GAP_OVER);
            Bounds::new(
                button.origin - point(px(0.0), more),
                button.size + size(px(0.0), more * 2.0),
            )
        } else {
            button
        };
        let back_to = window.focused(cx);
        popover.update(cx, |popover, cx| {
            popover.open_for(target, back_to, window, cx);
        });
        self.picker.update(cx, |picker, cx| picker.open(window, cx));
        self.shown = Some((of, popover));
    }
}

impl Render for EmojiPopoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wanted = self.app.read_model(cx, |m| {
            m.ui.open_menu
                .clone()
                .filter(|menu| matches!(menu, OpenMenu::Emoji { .. } | OpenMenu::PlusPollEmoji))
        });
        self.follow(wanted, window, cx);
        match &self.shown {
            Some((_, popover)) => popover.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }
}
