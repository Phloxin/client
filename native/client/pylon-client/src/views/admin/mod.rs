// The pages of a server's administration, each a tab of its own: a channel's details with its
// permissions, the bans, the server's settings with its invites, and its summary.
//
// Mounted by `pane_layout.rs` as the body of a pane whose front tab is one of them: made when the tab
// comes to the front, dropped when another takes its place. The model loads what a page shows when it
// comes to the front. What several of the pages draw is here.

pub(crate) mod bans;
pub(crate) mod channel_details;
pub(crate) mod permissions;
pub(crate) mod server_settings;
pub(crate) mod server_summary;

use gpui::{
    AnyElement, App, Context, Div, ElementId, FontWeight, ScrollHandle, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use pylon_client_state::{Action, AdminAction};
use pylon_ui::{
    Icon,
    theme::{self, Ground},
    widgets::Scrollbar,
};

use crate::views::connection::ViewApp;

fn act(app: &ViewApp, action: AdminAction, cx: &mut App) {
    app.act(Action::Admin(action), cx);
}

/// Where a page is scrolled to, and whether the pointer is over it, which shows its scrollbar.
#[derive(Default)]
struct Scrolled {
    handle: ScrollHandle,
    hovered: bool,
}

/// A page that scrolls as a whole. `scrolled` finds its state in the view again.
fn page<V: 'static>(
    name: &'static str,
    state: &Scrolled,
    scrolled: fn(&mut V) -> &mut Scrolled,
    content: impl IntoElement,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    div()
        .id(name)
        .debug_selector(move || name.to_owned())
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(theme::ground(Ground::Page))
        .overflow_hidden()
        .on_hover(cx.listener(move |view, hovered, _, cx| {
            scrolled(view).hovered = *hovered;
            cx.notify();
        }))
        .child(
            div()
                .id("admin-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&state.handle)
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text())
                .child(content),
        )
        .child(
            Scrollbar::new("admin-scrollbar", state.handle.clone()).parent_hovered(state.hovered),
        )
}

/// What the details of a channel and of the server are laid out in.
fn summary() -> Div {
    div().w_full().p(px(24.0)).flex().flex_col().gap(px(20.0))
}

fn section() -> Div {
    div().w_full().min_w_0().flex().flex_col().gap(px(6.0))
}

fn heading(words: &str) -> Div {
    div()
        .text_size(px(theme::TEXT_XS))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::text_muted())
        .child(words.to_uppercase())
}

/// What stands for something that is not set.
fn placeholder(words: impl Into<SharedString>) -> Div {
    div().text_color(theme::text_muted()).child(words.into())
}

/// A line in the middle of a list that is empty, with a sign or without.
fn nothing(name: &'static str, icon: Option<Icon>, words: impl Into<SharedString>) -> Div {
    div()
        .debug_selector(move || name.to_owned())
        .w_full()
        .px(px(6.0))
        .py(px(24.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(theme::SPACE_2))
        .text_center()
        .text_size(px(theme::TEXT_BASE))
        .text_color(theme::text_2())
        .children(icon.map(|icon| icon.render(px(22.0), theme::text_2())))
        .child(words.into())
}

/// Why a list could not be loaded, with the button that asks for it again.
fn failed(
    name: &'static str,
    words: String,
    loading: bool,
    again: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    nothing(name, None, words).child(button(
        format!("{name}-retry"),
        None,
        "Retry",
        !loading,
        again,
    ))
}

/// The framed button of these pages. Without `enabled` it is pale and takes no press.
fn button(
    name: String,
    icon: Option<Icon>,
    label: &'static str,
    enabled: bool,
    press: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    framed(name, enabled, press)
        .px(px(11.0))
        .gap(px(4.0))
        .text_size(px(theme::TEXT_BASE))
        .children(icon.map(|icon| icon.render(px(15.0), theme::text_2())))
        .child(label)
}

/// The same with a sign alone. In red under the pointer when it takes something away.
fn icon_button(
    name: String,
    icon: Icon,
    danger: bool,
    enabled: bool,
    press: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let group = SharedString::from(name.clone());
    let lit = if danger {
        theme::danger()
    } else {
        theme::text()
    };
    framed(name, enabled, press)
        .group(group.clone())
        .w(px(30.0))
        .justify_center()
        .child(
            icon.render(px(15.0), theme::text_2())
                .when(enabled, |el| el.group_hover(group, |s| s.text_color(lit))),
        )
}

fn framed(
    name: String,
    enabled: bool,
    press: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let selector = name.clone();
    div()
        .id(ElementId::Name(name.into()))
        .debug_selector(move || selector)
        .flex_none()
        .h(px(30.0))
        .flex()
        .items_center()
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(theme::hairline())
        .bg(theme::well())
        .text_color(theme::text_2())
        .map(|el| {
            if enabled {
                el.cursor_pointer()
                    .hover(|s| {
                        s.text_color(theme::text())
                            .border_color(theme::border_light())
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        press(window, cx);
                    })
            } else {
                el.opacity(0.5)
            }
        })
}

/// A bare sign that shows while the pointer is over the group `over`, or always without one.
fn quiet_button(
    name: String,
    icon: Icon,
    size: f32,
    danger: bool,
    over: Option<&'static str>,
    press: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (selector, group) = (name.clone(), SharedString::from(name.clone()));
    let lit = if danger {
        theme::danger()
    } else {
        theme::text()
    };
    // It stands on the page, or on a row of the surface's colour.
    let ground = if over.is_some() {
        theme::surface()
    } else {
        theme::well()
    };
    div()
        .id(ElementId::Name(name.into()))
        .debug_selector(move || selector)
        .group(group.clone())
        .flex_none()
        .p(px(if over.is_some() { 2.0 } else { 4.0 }))
        .rounded(px(theme::RADIUS_SM))
        .cursor_pointer()
        .hover(move |s| s.bg(ground))
        .when_some(over, |el, over| {
            el.opacity(0.0).group_hover(over, |s| s.opacity(1.0))
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            press(window, cx);
        })
        .child(
            icon.render(px(size), theme::text_3())
                .group_hover(group, move |s| s.text_color(lit)),
        )
}

/// The round sign at the head of a summary.
fn head_sign(icon: Icon) -> Div {
    div()
        .size(px(HEAD_SIGN))
        .flex_none()
        .rounded_full()
        .bg(theme::primary())
        .flex()
        .items_center()
        .justify_center()
        .child(icon.render(px(28.0), theme::on_primary()))
}

const HEAD_SIGN: f32 = 56.0;

/// The card at the head of a summary: a round picture and a name beside it.
fn head_card(sign: AnyElement, name: AnyElement) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(14.0))
        // With its edge 18 and 16.
        .py(px(17.0))
        .px(px(15.0))
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(gpui::transparent_black())
        .child(sign)
        .child(name)
}

fn head_name(name: impl IntoElement) -> Div {
    div()
        .min_w_0()
        .text_size(px(theme::TEXT_XL))
        .font_weight(FontWeight::SEMIBOLD)
        .child(name)
}

#[cfg(test)]
mod tests;
