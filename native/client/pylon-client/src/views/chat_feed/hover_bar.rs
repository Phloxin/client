// The bar over the message under the pointer: five emoji to react with, all the others, and Reply.
//
// It lies over the list and is no part of a row, so that it changes no height. It hangs over the top
// of its message, a little into the one above, and belongs to its message there too. Which message
// that is comes from the finished layout, so that it follows the rows as they scroll under a pointer
// that stands still.

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, MouseButton, Pixels, Point, SharedString, div,
    point, prelude::*, px, size,
};
use pylon_chat_api::MessageId;
use pylon_client_state::{ChatAction, chat::rows::RowId};
use pylon_ui::{
    Icon, emoji_font, icon, theme,
    widgets::{EMOJI_PICKER_WIDTH, PylonTooltipExt},
};

use super::{ChatFeedView, ComposerWanted};
use crate::views::{emoji_popover, message_row};

const QUICK: [&str; 5] = ["👍", "👎", "😂", "❤️", "🍅"];
const BUTTON: f32 = 28.0;
const PADDING: f32 = 2.0;
/// With its frame of one pixel.
const HEIGHT: f32 = BUTTON + 2.0 * PADDING + 2.0;
const WIDTH: f32 = 7.0 * BUTTON + 2.0 * PADDING + 2.0;
/// How far it hangs over the top of its message.
const OVER: f32 = 14.0;
/// Between it and the right edge of the list.
const BESIDE: f32 = 16.0;

/// The pointer while it is over the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pointer {
    at: Point<Pixels>,
    /// It is on the messages, with nothing between, and holds nothing.
    direct: bool,
}

/// The message with the bar, and where the bar is in the window.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Lit {
    pub message: MessageId,
    pub bar: Bounds<Pixels>,
}

impl ChatFeedView {
    /// The pointer moved. `over`: the list is under it. `direct`: and nothing between. `holds`: with the
    /// left button down.
    pub(super) fn pointer_moved(
        &mut self,
        at: Point<Pixels>,
        over: bool,
        direct: bool,
        holds: bool,
        cx: &mut Context<Self>,
    ) {
        if self.scrolls.is_some() {
            if holds {
                self.drag_scrollbar(at.y, cx);
            } else {
                // The button went up outside of the window.
                self.let_go_of_the_bar(cx);
            }
        }
        let was_over = self.pointer.is_some();
        self.pointer = over.then_some(Pointer { at, direct });
        if was_over != over || self.find_lit(self.bounds, cx) != self.lit {
            cx.notify();
        }
    }

    pub(super) fn pointer_left(&mut self, cx: &mut Context<Self>) {
        if self.pointer.take().is_some() {
            cx.notify();
        }
    }

    /// The left button went down somewhere in the window. Any selection there is ends with that, unless
    /// a menu or the scrollbar keeps the press for itself.
    pub(super) fn pressed(&mut self, at: Point<Pixels>, on_messages: bool, cx: &mut Context<Self>) {
        let menu = self
            .app
            .read_model(cx, |m| m.ui.open_menu.is_some() || m.ui.confirm.is_some());
        let on_scrollbar = self.scrollbar_track().contains(&at) && self.pointer.is_some();
        if !menu && !on_scrollbar {
            self.pressed_in = on_messages.then(|| self.message_at(at)).flatten();
        }
    }

    /// The message whose row is at a height of the window.
    fn message_at(&self, at: Point<Pixels>) -> Option<MessageId> {
        let y = at.y - self.bounds.top();
        let rows = self.place.on_screen();
        let row = rows.iter().find(|row| (row.top..row.bottom).contains(&y))?;
        match self.place.ids().get(row.index)? {
            RowId::Message(id) => Some(id.clone()),
            _ => None,
        }
    }

    /// Which message has the bar, going by where the rows are now.
    pub(super) fn find_lit(&self, bounds: Bounds<Pixels>, cx: &App) -> Option<Lit> {
        let pointer = self.pointer.filter(|pointer| pointer.direct)?;
        if self.scrolls.is_some() {
            return None;
        }
        self.app.read_model(cx, |m| {
            if m.ui.open_menu.is_some() || !m.can_write_in(&self.channel) {
                return None;
            }
            let editing = m.chat.composer.editing(&self.channel);
            let compact = message_row::is_compact(m);
            let rows = m.rows(self.pane, &self.channel);
            let lit = self.place.on_screen().iter().filter_map(|drawn| {
                let row = rows.get(drawn.index)?.message()?;
                if editing == Some(&row.id) {
                    return None;
                }
                let top = bounds.top() + drawn.top + message_row::space_over(row, compact);
                let bar = bar_bounds(top, bounds);
                let on_row = (top..bounds.top() + drawn.bottom).contains(&pointer.at.y);
                // On the bar itself: its message, not the one behind it.
                let has_it = self.lit.as_ref().is_some_and(|lit| lit.message == row.id);
                let on_bar = has_it && bar.contains(&pointer.at);
                (on_row || on_bar).then(|| {
                    let message = row.id.clone();
                    (on_bar, Lit { message, bar })
                })
            });
            lit.max_by_key(|(on_bar, _)| *on_bar).map(|(_, lit)| lit)
        })
    }

    /// The pointer is on this message's bar, which hides the message from it.
    pub(super) fn is_under_its_bar(&self, message: &MessageId) -> bool {
        let lit = self.lit.as_ref().filter(|lit| &lit.message == message);
        lit.zip(self.pointer)
            .is_some_and(|(lit, pointer)| lit.bar.contains(&pointer.at))
    }

    pub(super) fn render_hover_bar(&self, lit: &Lit, cx: &mut Context<Self>) -> AnyElement {
        let at = lit.bar.origin - self.bounds.origin;
        let quick = QUICK.into_iter().enumerate().map(|(n, emoji)| {
            let message = lit.message.clone();
            button(("quick-reaction", n), format!("hover-react-{n}"))
                .font(emoji_font())
                .text_size(px(16.0))
                .hover(|s| s.bg(theme::surface()).text_size(px(18.0)))
                .pylon_tooltip(format!("React with {emoji}"))
                .child(emoji)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let react = ChatAction::React {
                        channel: this.channel.clone(),
                        message: message.clone(),
                        emoji: emoji.to_owned(),
                    };
                    this.tell(react, cx);
                }))
        });
        let more = {
            let message = lit.message.clone();
            // The sixth button.
            let left = lit.bar.left() + px(1.0 + PADDING + QUICK.len() as f32 * BUTTON);
            let top = lit.bar.top() + px(1.0 + PADDING);
            let bounds = Bounds::new(point(left, top), size(px(BUTTON), px(BUTTON)));
            glyph(
                "more-reactions",
                "hover-more",
                "More reactions",
                Icon::MoodPlus,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                // The picker's right edge is under the button's, away from the edge of the window.
                let width = px(EMOJI_PICKER_WIDTH + 2.0);
                let under = Bounds::new(
                    point(bounds.right() - width, bounds.top()),
                    size(width, bounds.size.height),
                );
                let (app, channel) = (this.app.clone(), this.channel.clone());
                emoji_popover::open(&app, channel, Some(message.clone()), under, cx);
            }))
        };
        let reply = {
            let message = lit.message.clone();
            glyph("reply", "hover-reply", "Reply", Icon::ArrowBackUp).on_click(cx.listener(
                move |this, _, _, cx| {
                    let reply = ChatAction::Reply {
                        channel: this.channel.clone(),
                        message: message.clone(),
                    };
                    this.tell(reply, cx);
                    cx.emit(ComposerWanted);
                },
            ))
        };
        div()
            .id("hover-bar")
            .debug_selector(|| "hover-bar".to_string())
            .absolute()
            .top(at.y)
            .left(at.x)
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .p(px(PADDING))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border_light())
            .bg(theme::canvas())
            .shadow(theme::shadow_2())
            .flex()
            .children(quick)
            .child(more)
            .child(reply)
            .into_any_element()
    }
}

/// Where the bar of a message at `top` is. Of a message that starts above the list it is at the list's
/// top, where it can be reached.
fn bar_bounds(top: Pixels, list: Bounds<Pixels>) -> Bounds<Pixels> {
    let top = (top - px(OVER)).max(list.top() + px(2.0));
    let left = list.right() - px(BESIDE + WIDTH);
    Bounds::new(point(left, top), size(px(WIDTH), px(HEIGHT)))
}

/// A button of the bar. The keyboard stays where it is.
fn button(
    id: impl Into<gpui::ElementId>,
    selector: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let selector = selector.into();
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .flex_none()
        .size(px(BUTTON))
        .rounded(px(theme::RADIUS_MD))
        .flex()
        .items_center()
        .justify_center()
        .line_height(px(BUTTON))
        .cursor(CursorStyle::PointingHand)
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

fn glyph(
    id: &'static str,
    selector: &'static str,
    tooltip: &'static str,
    shows: Icon,
) -> gpui::Stateful<gpui::Div> {
    button(id, selector)
        .hover(|s| s.bg(theme::surface()))
        .pylon_tooltip(tooltip)
        .child(icon(shows, px(16.0), theme::text_2()))
}
