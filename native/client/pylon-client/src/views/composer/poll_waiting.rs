// The poll that goes with the next message, inside the message box over the text, where files wait
// otherwise.
//
// Reads `m.polls.waiting(channel)` and `m.waiting_poll_line(channel)`.
//
// Sends `PollAction::{Open, Remove}`. While the poll is on its way neither can be done.

use gpui::{App, Div, FontWeight, Hsla, MouseButton, Window, div, prelude::*, px};
use pylon_call_api::ChannelId;
use pylon_client_state::{Action, ClientModel, polls::PollAction};
use pylon_ui::{Icon, emoji_text, theme, widgets::PylonTooltipExt};

use crate::views::{connection::ViewApp, poll_card::pill};

/// The poll as it is drawn.
pub(super) struct Waiting {
    question: String,
    line: String,
    multi: bool,
    custom: bool,
    anonymous: bool,
    sending: bool,
}

impl Waiting {
    pub(super) fn of(m: &ClientModel, channel: &ChannelId) -> Option<Self> {
        let waiting = m.polls.waiting(channel)?;
        let form = &waiting.form;
        Some(Self {
            question: form.question.trim().to_owned(),
            line: m.waiting_poll_line(channel).unwrap_or_default(),
            multi: form.multi,
            custom: form.custom && !form.anonymous,
            anonymous: form.anonymous,
            sending: waiting.is_sending(),
        })
    }
}

/// `removed` is called after the cross took the poll away.
pub(super) fn render(
    app: &ViewApp,
    channel: &ChannelId,
    poll: Waiting,
    removed: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let tile = div()
        .flex_none()
        .size(px(40.0))
        .rounded(px(theme::RADIUS_LG))
        .bg(Hsla::from(theme::primary()).opacity(0.16))
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::AlignLeft2.render(px(22.0), theme::primary()));
    let question = div()
        .id("waiting-poll-question")
        .w_full()
        .truncate()
        .text_size(px(theme::TEXT_BASE))
        .line_height(px(19.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .pylon_tooltip(poll.question.clone())
        .child(emoji_text(poll.question));
    let selector = format!("waiting-poll-line: {}", poll.line);
    let about = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .text_size(px(theme::TEXT_SM))
        .line_height(px(18.0))
        .text_color(theme::text_2())
        .child(div().debug_selector(move || selector).child(poll.line))
        .children(poll.multi.then(|| pill(Icon::Checkbox, "Multiple options")))
        .children(
            poll.custom
                .then(|| pill(Icon::Plus, "People can add options")),
        )
        .children(poll.anonymous.then(|| pill(Icon::Spy, "Anonymous")));
    let (edit, remove) = (app.clone(), app.clone());
    let (edited, dropped) = (channel.clone(), channel.clone());
    let buttons = div()
        .flex_none()
        .flex()
        .gap(px(3.0))
        .child(button(
            "waiting-poll-edit",
            "Edit poll",
            Icon::Pencil,
            poll.sending,
            move |_, cx| edit.act(Action::Poll(PollAction::Open(edited.clone())), cx),
        ))
        .child(button(
            "waiting-poll-remove",
            "Remove poll",
            Icon::X,
            poll.sending,
            move |window, cx| {
                remove.act(Action::Poll(PollAction::Remove(dropped.clone())), cx);
                removed(window, cx);
            },
        ));
    let card = div()
        .debug_selector(|| "waiting-poll".to_string())
        .w_full()
        .flex()
        .items_center()
        .gap(px(12.0))
        .py(px(10.0))
        .pl(px(10.0))
        .pr(px(8.0))
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::border_light())
        .bg(theme::ground(theme::Ground::Card))
        .when(poll.sending, |el| el.opacity(0.6))
        .child(tile)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(question)
                .child(about),
        )
        .child(buttons);
    div()
        .w_full()
        .pt(px(4.0))
        .px(px(4.0))
        .pb(px(12.0))
        .mb(px(6.0))
        .border_b_1()
        .border_color(theme::hairline())
        .child(card)
}

fn button(
    id: &'static str,
    tooltip: &'static str,
    icon: Icon,
    off: bool,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let glyph = icon.render(px(16.0), theme::text_2());
    let el = div()
        .id(id)
        .debug_selector(move || id.to_string())
        .group(id)
        .size(px(32.0))
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(gpui::rgba(0))
        .flex()
        .items_center()
        .justify_center()
        // The keyboard stays in the box.
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        });
    if off {
        return el.child(glyph);
    }
    el.cursor_pointer()
        .tab_index(0)
        .focus_visible(|s| s.border_color(theme::focus_ring()))
        .hover(|s| s.bg(theme::surface()))
        .pylon_tooltip(tooltip)
        .on_click(move |_, window, cx| run(window, cx))
        .child(glyph.group_hover(id, |s| s.text_color(theme::text())))
}
