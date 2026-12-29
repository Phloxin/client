// The bar at the right edge that shows where a feed stands in what is loaded, and moves it.
//
// It lies over the list and takes no room from it. Rows that were not laid out yet count with a
// guess, so the handle may shift a little as they are. While it is held it is where the pointer
// holds it, whatever the rows turn out to be.

use gpui::{
    AnyElement, Bounds, Context, CursorStyle, MouseButton, MouseDownEvent, Pixels, div, point,
    prelude::*, px, size,
};
use pylon_ui::{theme, widgets::ScrollbarModel};

use super::ChatFeedView;

/// Between the bar and the edges.
const INSET: f32 = 2.0;
/// Of what can be pressed: more than of what is seen.
const ROOM: f32 = theme::SCROLLBAR_WIDTH + 4.0;

/// The handle while it is held.
#[derive(Clone, Copy, Debug)]
pub(super) struct Held {
    /// Where on it the pointer is, from its top.
    grab: f32,
    /// Its top, from the top of its track.
    top: f32,
}

impl ChatFeedView {
    /// What can be pressed, in the window.
    pub(super) fn scrollbar_track(&self) -> Bounds<Pixels> {
        let list = self.bounds;
        Bounds::new(
            point(list.right() - px(INSET + ROOM), list.top() + px(INSET)),
            size(px(ROOM), (list.size.height - px(2.0 * INSET)).max(px(0.0))),
        )
    }

    fn scrollbar(&self) -> ScrollbarModel {
        let [height, above, below] =
            [self.place.height(), self.place.above(), self.place.below()].map(f32::from);
        let track = f32::from(self.scrollbar_track().size.height);
        ScrollbarModel::new(height, height + above + below, above, track)
    }

    fn press_scrollbar(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some((top, height)) = self.scrollbar().thumb_geometry() else {
            return;
        };
        let at = f32::from(y - self.scrollbar_track().top());
        let on_handle = (top..top + height).contains(&at);
        let grab = if on_handle { at - top } else { height / 2.0 };
        self.scrolls = Some(Held { grab, top });
        if !on_handle {
            self.drag_scrollbar(y, cx);
        }
        cx.notify();
    }

    pub(super) fn drag_scrollbar(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let at = f32::from(y - self.scrollbar_track().top());
        let bar = self.scrollbar();
        let (Some(held), Some((_, height))) = (&mut self.scrolls, bar.thumb_geometry()) else {
            return;
        };
        let way = (bar.track_len - height).max(1.0);
        let top = (at - held.grab).clamp(0.0, way);
        if top != held.top {
            held.top = top;
            self.place.go_to_share(top / way);
            cx.notify();
        }
    }

    pub(super) fn let_go_of_the_bar(&mut self, cx: &mut Context<Self>) {
        if self.scrolls.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn render_scrollbar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let held = self.scrolls;
        if held.is_none() && self.pointer.is_none() {
            return None;
        }
        let bar = self.scrollbar();
        let (top, height) = bar.thumb_geometry()?;
        let top = held.map_or(top, |held| held.top.min(bar.track_len - height));
        let handle = div()
            .debug_selector(|| "feed-scrollbar-handle".to_string())
            .absolute()
            .right(px(1.0))
            .top(px(top))
            .w(px(theme::SCROLLBAR_WIDTH))
            .h(px(height))
            .rounded_full()
            .map(|el| {
                if held.is_some() {
                    el.bg(theme::primary())
                } else {
                    el.bg(theme::border_light())
                        .group_hover("feed-scrollbar", |s| s.bg(theme::text_3()))
                }
            });
        Some(
            div()
                .id("feed-scrollbar")
                .debug_selector(|| "feed-scrollbar".to_string())
                .group("feed-scrollbar")
                .absolute()
                .top(px(INSET))
                .bottom(px(INSET))
                .right(px(INSET))
                .w(px(ROOM))
                .block_mouse_except_scroll()
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        // What is selected stays, and so does the keyboard.
                        window.prevent_default();
                        cx.stop_propagation();
                        this.press_scrollbar(event.position.y, cx);
                    }),
                )
                .child(handle)
                .into_any_element(),
        )
    }
}
