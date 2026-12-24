//! What the viewers and the file card share: icon buttons, the keyboard focus that stays inside an
//! overlay, and telling a click on the backdrop from the end of a drag.

use gpui::{
    App, Div, ElementId, FocusHandle, KeyDownEvent, Pixels, Point, Role, SharedString, Stateful,
    Window, div, prelude::*, px,
};

use crate::icons::Icon;
use crate::theme;

/// The name by which an icon follows the pointer on its button.
const HOVERED: &str = "pylon-viewer-tool";

/// A square, bare icon button. The caller adds what a click does, and leaves it out while `enabled` is
/// false.
pub(super) fn tool_button(
    id: impl Into<ElementId>,
    icon: Icon,
    label: &'static str,
    side: f32,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .group(HOVERED)
        .flex_none()
        .size(px(side))
        .rounded(px(theme::RADIUS_MD))
        .flex()
        .items_center()
        .justify_center()
        .border_2()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(theme::focus_ring()))
        .map(|el| {
            if enabled {
                el.cursor_pointer()
                    .hover(|style| style.bg(theme::surface()))
            } else {
                el.opacity(0.5)
            }
        })
        .child(
            icon.render(px(18.0), theme::text_2())
                .when(enabled, |icon| {
                    icon.group_hover(HOVERED, |style| style.text_color(theme::text()))
                }),
        )
}

/// Moves the keyboard focus to the next of `stops`, or the one before, round and round. From anywhere
/// else it goes to the first, or the last.
fn cycle_focus(stops: &[FocusHandle], back: bool, window: &mut Window, cx: &mut App) {
    let Some(last) = stops.len().checked_sub(1) else {
        return;
    };
    let at = stops.iter().position(|stop| stop.is_focused(window));
    let next = match (at, back) {
        (None | Some(0), true) => last,
        (Some(at), true) => at - 1,
        (None, false) => 0,
        (Some(at), false) => (at + 1) % stops.len(),
    };
    window.focus(&stops[next], cx);
}

/// Tab stays among the overlay's own controls. `true` when the key was that.
pub(super) fn keep_tab_inside(
    event: &KeyDownEvent,
    stops: &[FocusHandle],
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let held = &event.keystroke.modifiers;
    // With these it is a shortcut of the application, not a move of the focus.
    if event.keystroke.key != "tab" || held.control || held.alt || held.platform {
        return false;
    }
    cycle_focus(stops, held.shift, window, cx);
    cx.stop_propagation();
    true
}

/// Whether a press and its release are one click. Further apart, it was a drag.
pub(super) fn is_click(pressed: Point<Pixels>, released: Point<Pixels>) -> bool {
    const SLOP: f32 = 5.0;
    let moved = released - pressed;
    f32::from(moved.x).hypot(f32::from(moved.y)) <= SLOP
}

/// One line of text in place of what cannot be shown.
pub(super) fn one_line(text: &str) -> SharedString {
    if text.contains(['\n', '\r']) {
        text.replace(['\n', '\r'], " ").into()
    } else {
        text.to_owned().into()
    }
}
