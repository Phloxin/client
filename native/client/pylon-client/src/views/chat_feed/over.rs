// What a feed shows beside its rows: the bar about unread messages above, the pill back to the newest
// message, the first page being waited for, and who is typing.

use std::time::Duration;

use gpui::{
    AnyElement, Context, CursorStyle, FontWeight, Hsla, Point, SharedString, div, prelude::*, px,
};
use pylon_client_state::{ChatAction, chat::messages::Edge};
use pylon_ui::{
    Icon, emoji_text, icon,
    motion::{EASE_OUT, Enter, Moves, Pace, SPRING, enter},
    theme,
};

use super::{ChatFeedView, Over, Pill};
use crate::views::message_row::dots;

/// How what lies over the list appears: from this far under its place, or over it when negative.
const fn springs_from(y: f32) -> Enter {
    Enter {
        from: Point {
            x: px(0.0),
            y: px(y),
        },
        opacity: Pace::Spring(SPRING),
        place: Pace::Spring(SPRING),
    }
}

const PILL_COMES: Enter = springs_from(8.0);
const BAR_COMES: Enter = springs_from(-8.0);
const TYPING_COMES: Enter = Enter {
    from: Point {
        x: px(0.0),
        y: px(4.0),
    },
    opacity: Pace::Curve(Duration::from_millis(150), EASE_OUT),
    place: Pace::Curve(Duration::from_millis(150), EASE_OUT),
};

impl ChatFeedView {
    pub(super) fn render_over(&self, over: Over, cx: &mut Context<Self>) -> AnyElement {
        div()
            .relative()
            .size_full()
            .children(self.lit.as_ref().map(|lit| self.render_hover_bar(lit, cx)))
            .children(self.render_scrollbar(cx))
            .children(over.unread_bar.map(|busy| self.render_unread_bar(busy, cx)))
            .children(over.pill.map(|pill| self.render_pill(pill, cx)))
            .into_any_element()
    }

    fn render_unread_bar(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let part = |id: &'static str, busy: bool| {
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .min_w_0()
                .px(px(14.0))
                .py(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .bg(theme::primary())
                .text_size(px(theme::TEXT_SM))
                .line_height(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::on_primary())
                .whitespace_nowrap()
                .when(!busy, |el| {
                    el.cursor(CursorStyle::PointingHand)
                        .hover(|s| s.bg(theme::primary_hover()))
                })
        };
        let bar = div()
            .absolute()
            .top(px(8.0))
            .left_0()
            .right_0()
            .px(px(16.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "feed-unread-bar".to_string())
                    .flex()
                    .max_w(px(420.0))
                    .rounded_full()
                    .shadow(theme::shadow_2())
                    .block_mouse_except_scroll()
                    .child(
                        part("feed-unread-jump", busy)
                            .rounded_l_full()
                            .child(icon(Icon::ArrowUp, px(14.0), theme::on_primary()))
                            .child(div().min_w_0().truncate().child("New messages above"))
                            .on_click(cx.listener(|this, _, _, cx| this.go_to_unread(cx))),
                    )
                    .child(
                        part("feed-mark-read", false)
                            .relative()
                            .flex_none()
                            .rounded_r_full()
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(7.0))
                                    .bottom(px(7.0))
                                    .w(px(1.0))
                                    .bg(Hsla::from(theme::on_primary()).opacity(0.3)),
                            )
                            .child("Mark as read")
                            .on_click(cx.listener(|this, _, _, cx| this.mark_as_read(cx))),
                    ),
            );
        enter(
            bar,
            "feed-unread-bar-comes",
            0,
            BAR_COMES,
            Moves::Overlays,
            cx,
        )
    }

    fn render_pill(&self, pill: Pill, cx: &mut Context<Self>) -> AnyElement {
        let (selector, label) = match pill {
            Pill::Latest => ("feed-pill-latest", "Jump to latest"),
            Pill::New => ("feed-pill-new", "New messages"),
            Pill::Loading => ("feed-pill-loading", "Loading…"),
        };
        let new = pill == Pill::New;
        let (ground, edge, text) = if new {
            (theme::primary(), theme::primary(), theme::on_primary())
        } else {
            (theme::canvas(), theme::border_light(), theme::text_2())
        };
        let pill = div()
            .absolute()
            .bottom(px(10.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("feed-pill")
                    .debug_selector(move || selector.to_string())
                    .block_mouse_except_scroll()
                    .px(px(14.0))
                    .py(px(6.0))
                    .rounded_full()
                    .border_1()
                    .border_color(edge)
                    .bg(ground)
                    .shadow(theme::shadow_2())
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(theme::TEXT_SM))
                    .line_height(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(text)
                    .whitespace_nowrap()
                    .when(pill != Pill::Loading, |el| {
                        el.cursor(CursorStyle::PointingHand).hover(move |s| {
                            if new {
                                s.bg(theme::primary_hover())
                                    .border_color(theme::primary_hover())
                            } else {
                                s.bg(theme::surface()).text_color(theme::text())
                            }
                        })
                    })
                    .child(icon(Icon::ArrowDown, px(14.0), text))
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| this.go_to_latest(cx))),
            );
        enter(pill, "feed-pill-comes", 0, PILL_COMES, Moves::Overlays, cx)
    }

    /// A chat with nothing to show yet: its first page is on its way, or did not come.
    pub(super) fn render_first_load(&self, cx: &mut Context<Self>) -> AnyElement {
        let failed = self.app.read_model(cx, |m| {
            let held = m.chat.messages.window(&self.channel);
            held.loading().is_none() && held.error() == Some(Edge::Latest)
        });
        let slow = self.first_load.as_ref().is_some_and(|first| first.slow);
        let room = div()
            .debug_selector(|| "feed-first-load".to_string())
            .size_full()
            .p(px(24.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0));
        if failed {
            room.child(
                div()
                    .debug_selector(|| "feed-first-load-failed".to_string())
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_2())
                    .child("Couldn't load messages"),
            )
            .child(
                div()
                    .id("feed-first-load-retry")
                    .debug_selector(|| "feed-first-load-retry".to_string())
                    .px(px(16.0))
                    .py(px(7.0))
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(theme::border_light())
                    .bg(theme::ground(theme::Ground::Raised))
                    .text_size(px(theme::TEXT_SM))
                    .line_height(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| {
                        s.bg(theme::ground(theme::Ground::RaisedLit))
                            .text_color(theme::text())
                    })
                    .child("Retry")
                    .on_click(cx.listener(|this, _, _, cx| {
                        // Each attempt waits anew before it says that it loads.
                        this.first_load = None;
                        let channel = this.channel.clone();
                        let edge = Edge::Latest;
                        this.tell(ChatAction::RetryLoad { channel, edge }, cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
        } else {
            room.when(slow, |room| {
                room.child(
                    div()
                        .debug_selector(|| "feed-first-load-slow".to_string())
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(theme::TEXT_XS))
                        .text_color(theme::text_muted())
                        .child(dots("feed-first-load-dots"))
                        .child("Loading messages"),
                )
            })
            .into_any_element()
        }
    }

    /// Who is typing. It has its height always, so that nothing moves when somebody starts.
    pub(super) fn render_typing(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let typing = self
            .app
            .read_model(cx, |m| m.typing_text(&self.channel).map(SharedString::from));
        div()
            .debug_selector(|| "feed-typing-room".to_string())
            .flex_none()
            .w_full()
            .h(px(24.0))
            .pt(px(4.0))
            .px(px(24.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .children(typing.map(|text| {
                let line = div()
                    .debug_selector(|| "feed-typing".to_string())
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(dots("feed-typing-dots"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_3())
                            .child(emoji_text(text)),
                    );
                enter(
                    line,
                    "feed-typing-comes",
                    0,
                    TYPING_COMES,
                    Moves::Overlays,
                    cx,
                )
            }))
    }
}
