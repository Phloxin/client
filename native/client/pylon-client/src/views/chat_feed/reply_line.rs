// The line over a message that answers another: who wrote that one and how it begins. A click goes
// there. Drawn by `message_row.rs`.

use gpui::{AnyElement, App, CursorStyle, FontWeight, MouseButton, div, prelude::*, px};
use pylon_call_api::ChannelId;
use pylon_chat_api::MessageId;
use pylon_client_state::{
    Action, ChatAction,
    chat::rows::{Original, ReplyRow},
};
use pylon_ui::{Icon, emoji_text, icon, theme, widgets::PylonTooltipExt};

use crate::views::connection::ViewApp;

/// Lights the words up with the pointer anywhere on the line.
const HOVERED: &str = "reply-line";

pub(crate) fn render(
    app: &ViewApp,
    channel: &ChannelId,
    message: &MessageId,
    reply: &ReplyRow,
    cx: &App,
) -> AnyElement {
    let selector = format!("reply-line-{message}");
    let line = div()
        .id("reply-line")
        .debug_selector(move || selector)
        .w_full()
        .min_w_0()
        .mb(px(2.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(theme::TEXT_XS))
        .line_height(px(16.0))
        .text_color(theme::text_muted())
        .child(icon(Icon::ArrowBackUp, px(13.0), theme::text_muted()).flex_none());
    let text = || div().min_w_0().truncate();
    let (author, text_of) = match &reply.original {
        Original::Deleted => {
            let gone = text().italic().child("Original message was deleted");
            return line.child(gone).into_any_element();
        }
        Original::Held { author, line } => app.read_model(cx, |m| {
            let clients = &m.core.directory.clients;
            let text = line.with_names(|id| clients.get(id).map(|client| client.name.clone()));
            (m.name_of(author).to_owned(), text)
        }),
    };
    let (app, channel, original) = (app.clone(), channel.clone(), reply.message.clone());
    line.group(HOVERED)
        .cursor(CursorStyle::PointingHand)
        .tab_index(0)
        .rounded(px(theme::RADIUS_SM))
        .focus_visible(|s| s.text_color(theme::focus_ring()))
        .pylon_tooltip("Jump to the replied message")
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |_, _, cx| {
            let jump = ChatAction::JumpTo {
                channel: channel.clone(),
                message: original.clone(),
            };
            app.act(Action::Chat(jump), cx);
        })
        .child(
            div()
                .flex_none()
                .max_w(gpui::relative(0.5))
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_2())
                .group_hover(HOVERED, |s| s.text_color(theme::text()))
                .child(emoji_text(author)),
        )
        .child(
            text()
                .group_hover(HOVERED, |s| s.text_color(theme::text()))
                .child(emoji_text(text_of)),
        )
        .into_any_element()
}
