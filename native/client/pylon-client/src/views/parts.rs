// Small pieces several views share: an element that notes where it was laid out, and a panel anchored
// to a button.

use std::{cell::Cell, rc::Rc};

use gpui::{
    Anchor, AnyElement, App, Bounds, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, Pixels, Window, anchored, canvas, deferred, div, point, prelude::*, px,
};
use pylon_client_state::Action;
use pylon_ui::{
    motion::{Lit, MENU, Moves, appears},
    theme,
};

use crate::views::connection::ViewApp;

/// Where an element was laid out in the last frame.
pub(crate) type BoundsSlot = Rc<Cell<Bounds<Pixels>>>;

/// Fills its (relative) parent and notes the parent's bounds in `slot`.
pub(crate) fn measure(slot: &BoundsSlot) -> impl IntoElement + use<> {
    let slot = Rc::clone(slot);
    canvas(move |bounds, _, _| slot.set(bounds), |_, _, _, _| {})
        .absolute()
        .inset_0()
        .size_full()
}

/// A panel under the button at `under`, above the panes. Escape and a press outside close the open
/// menu, whichever it is; the panel itself is the caller's, without a frame.
pub(crate) fn panel_under(
    id: &'static str,
    under: Bounds<Pixels>,
    width: f32,
    focus: &FocusHandle,
    app: &ViewApp,
    content: impl IntoElement,
) -> AnyElement {
    let [close_left, close_right, close_key] = [app.clone(), app.clone(), app.clone()];
    let panel = div()
        .id(id)
        .debug_selector(move || id.to_string())
        .track_focus(focus)
        .w(px(width))
        .max_h(px(360.0))
        .rounded(px(theme::RADIUS_LG))
        .bg(theme::canvas())
        .border_1()
        .border_color(theme::border_light())
        .shadow(theme::floating_shadows())
        .overflow_hidden()
        .occlude()
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                close_key.act(Action::CloseMenu, cx);
            }
        })
        .child(content);
    let panel = appears(panel, (id, 0_usize), MENU, Moves::Overlays);
    let backdrop = div()
        .absolute()
        .inset_0()
        .size_full()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            close_left.act(Action::CloseMenu, cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            cx.stop_propagation();
            close_right.act(Action::CloseMenu, cx);
        })
        .child(
            anchored()
                .anchor(Anchor::TopLeft)
                .attach(under, Anchor::BottomLeft)
                .offset(point(px(0.0), px(4.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
        );
    deferred(backdrop).with_priority(25).into_any_element()
}

/// Focuses a panel's handle when it opens, and says whether it did.
pub(crate) fn focus_on_open(
    was_open: &mut bool,
    open: bool,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let opened = open && !*was_open;
    *was_open = open;
    if opened {
        window.focus(focus, cx);
    }
    opened
}

/// "1 row", "3 rows".
pub(crate) fn count_of(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// Two or more tabs sharing the width evenly, the chosen one raised. `selected` is `None` when none
/// of them is.
pub(crate) fn even_tabs<T: Copy + PartialEq + 'static>(
    tabs: &[(&'static str, &'static str, T)],
    selected: Option<T>,
    pick: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    EvenTabs {
        tabs: tabs.to_vec(),
        selected,
        pick: Rc::new(pick),
    }
}

type Pick<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

#[derive(IntoElement)]
struct EvenTabs<T: Copy + PartialEq + 'static> {
    tabs: Vec<(&'static str, &'static str, T)>,
    selected: Option<T>,
    pick: Pick<T>,
}

impl<T: Copy + PartialEq + 'static> RenderOnce for EvenTabs<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            tabs,
            selected,
            pick,
        } = self;
        let id = (tabs.first().map_or("tabs", |tab| tab.0), 0_usize);
        let chosen = tabs.iter().position(|tab| selected == Some(tab.2));
        let lit = Lit::new(id, tabs.len(), chosen, window, cx);
        let raised = |el: gpui::Div| el.bg(theme::surface()).shadow(theme::shadow_1());
        div()
            .relative()
            .w_full()
            .p(px(3.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(gpui::Hsla::from(theme::well()).opacity(0.8))
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .gap(px(2.0))
            .child(lit.bar())
            .children(
                lit.field()
                    .map(|field| raised(field.top(px(3.0)).bottom(px(3.0)).rounded(px(7.0)))),
            )
            .children(tabs.into_iter().enumerate().map(|(ix, (id, label, tab))| {
                let active = selected == Some(tab);
                let pick = Rc::clone(&pick);
                div()
                    .when(lit.is_on(ix), raised)
                    .id(id)
                    .debug_selector(move || id.to_string())
                    .relative()
                    .flex_1()
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme::TEXT_SM))
                    .line_height(px(theme::TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if active {
                        theme::text()
                    } else {
                        theme::text_2()
                    })
                    .hover(|s| s.text_color(theme::text()))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        pick(tab, window, cx);
                    })
                    .child(lit.segment(ix))
                    .child(label)
            }))
    }
}
