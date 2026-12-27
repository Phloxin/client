// Controls that lie over a video or an activity: they come when the pointer moves, and go once it has
// rested, as those of the stage do.
//
// Used by `activity_view.rs` and `player.rs`. The one who has them draws `Chrome::draw`'s opacity on
// `pill`, and tells `pointer_moved` of every movement over it. What lies under the controls must let the
// pointer's movement through to the view: an element that occludes would keep them away.

use gpui::{Context, Div, Instant, MouseButton, Stateful, Task, Window, div, prelude::*, px};
use pylon_client_state::STAGE_CHROME_DURATION;
use pylon_ui::{
    Icon,
    motion::Glide,
    theme,
    widgets::{IconButton, PylonTooltipExt},
};

use super::tile::fade;

pub(super) struct Chrome {
    /// Until when they are there. `None` while they are not.
    until: Option<Instant>,
    glide: Glide,
    /// Takes them away.
    timer: Option<Task<()>>,
}

/// A view that has such controls.
pub(super) trait HasChrome: Sized + 'static {
    fn chrome(&mut self) -> &mut Chrome;
}

impl Chrome {
    pub(super) fn new() -> Self {
        Self {
            until: None,
            glide: Glide::resting(0.0),
            timer: None,
        }
    }

    /// How opaque the controls are now, `None` when they are not there. `always` keeps them.
    pub(super) fn draw<V>(
        &mut self,
        always: bool,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Option<f32> {
        let there = always || self.until.is_some();
        let (opacity, fades) = fade(&mut self.glide, there, cx);
        if fades {
            window.request_animation_frame();
        }
        (there || fades).then_some(opacity)
    }
}

/// The pointer moved over the view.
pub(super) fn pointer_moved<V: HasChrome>(view: &mut V, cx: &mut Context<V>) {
    let now = cx.background_executor().now();
    let chrome = view.chrome();
    let was_there = chrome.until.replace(now + STAGE_CHROME_DURATION).is_some();
    if was_there {
        return;
    }
    chrome.timer = Some(cx.spawn(async move |view, cx| {
        loop {
            let left = view.update(cx, |view, cx| {
                let now = cx.background_executor().now();
                let chrome = view.chrome();
                let left = chrome.until?.saturating_duration_since(now);
                if left.is_zero() {
                    chrome.until = None;
                    cx.notify();
                    return None;
                }
                Some(left)
            });
            let Ok(Some(left)) = left else { return };
            cx.background_executor().timer(left).await;
        }
    }));
    cx.notify();
}

/// The box the controls are in, in the top right corner.
pub(super) fn pill() -> Div {
    pill_box().top(px(8.0)).right(px(8.0))
}

/// The box the controls are in, in the bottom right corner (used for YouTube players so they do
/// not overlap YouTube's top-right overlay icons).
pub(super) fn pill_bottom_right() -> Div {
    pill_box().bottom(px(8.0)).right(px(8.0))
}

fn pill_box() -> Div {
    div()
        .absolute()
        .p(px(3.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::border_light())
        .bg(theme::canvas())
        .shadow(theme::shadow_2())
        // A press or scroll on them is not one on what is under them.
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

/// One of the controls.
pub(super) fn glyph(
    id: &'static str,
    glyph: Icon,
    says: &'static str,
    off: bool,
    pressed: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .flex_none()
        .pylon_tooltip(says)
        .child(
            IconButton::new((id, 0_usize), glyph)
                .size(px(28.0))
                .icon_size(px(16.0))
                .disabled(off)
                .on_click(pressed),
        )
}
