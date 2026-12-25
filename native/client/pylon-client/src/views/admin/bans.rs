// The bans: who, for how long and why, with the button that lifts one, and a search by name or reason.
//
// Reads `m.admin.bans` and `m.ban_rows(&query)`. Sends `Ask(Unban)`, and `Ask(Bans)` to load the list
// again after a failure.

use gpui::{AnyElement, Context, Entity, Focusable, Window, div, prelude::*, px};
use pylon_chat_api::AdminAsk;
use pylon_client_state::{
    Changed,
    admin::{AdminAction, BanRow},
    chat::layout::PaneId,
};
use pylon_ui::{Avatar, AvatarSize, Icon, emoji_text, theme, widgets::TextInput};

use super::{Scrolled, act, button, failed, nothing, page};
use crate::views::{connection::ViewApp, roles_popup::server_picture};

const PICTURE: f32 = 32.0;

pub(crate) struct BansView {
    app: ViewApp,
    pane: PaneId,
    search: Entity<TextInput>,
    /// The search was given the keyboard once, when the first list was there.
    focused: bool,
    scrolled: Scrolled,
}

impl BansView {
    pub(crate) fn new(app: ViewApp, pane: PaneId, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            // The pictures of who is banned come as files do.
            if changed.intersects(Changed::ADMIN | Changed::FILES) {
                cx.notify();
            }
        })
        .detach();
        let typed = cx.weak_entity();
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search by name or reason")
                .embedded(true)
                .text_size(theme::TEXT_MD)
                .on_change(move |_, _, cx| {
                    let _ = typed.update(cx, |_, cx| cx.notify());
                })
        });
        Self {
            app,
            pane,
            search,
            focused: false,
            scrolled: Scrolled::default(),
        }
    }

    fn render_search(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let focus = self.search.focus_handle(cx);
        div()
            .debug_selector(|| "bans-search".to_owned())
            .mt(px(14.0))
            .mx(px(18.0))
            .px(px(10.0))
            .py(px(3.0))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::well())
            .border_1()
            .border_color(if focus.is_focused(window) {
                theme::primary()
            } else {
                theme::hairline()
            })
            .child(Icon::Search.render(px(16.0), theme::text_2()))
            .child(div().flex_1().min_w_0().child(self.search.clone()))
    }

    fn render_row(&self, row: BanRow, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let picture = row.avatar.as_deref().and_then(|url| {
            let view = cx.entity_id();
            server_picture(&self.app, view, &row.client, url, PICTURE, window, cx)
        });
        let (app, client) = (self.app.clone(), row.client.clone());
        let selector = format!("ban-{client}");
        div()
            .debug_selector(move || selector)
            .w_full()
            .px(px(8.0))
            .py(px(9.0))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .rounded(px(theme::RADIUS_MD))
            .hover(|s| s.bg(theme::row_hover()))
            .child(
                Avatar::new(row.name.clone())
                    .id(gpui::SharedString::from(format!(
                        "ban-avatar-{}",
                        row.client.as_str()
                    )))
                    .image(picture)
                    .size(AvatarSize::Custom(PICTURE)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::TEXT_MD))
                            .child(emoji_text(row.name)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::TEXT_BASE))
                            .text_color(theme::text_2())
                            .child(emoji_text(row.line)),
                    ),
            )
            .child(button(
                format!("unban-{client}"),
                Some(Icon::UserCheck),
                "Unban",
                !row.lifting,
                move |_, cx| {
                    let ask = AdminAsk::Unban(client.clone());
                    act(&app, AdminAction::Ask(ask), cx);
                },
            ))
            .into_any_element()
    }
}

impl Render for BansView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).text().to_owned();
        let (count, loading, error, rows, leads) = self.app.read_model(cx, |m| {
            let bans = &m.admin.bans;
            (
                bans.value.as_ref().map(Vec::len),
                bans.loading,
                bans.error.clone(),
                m.ban_rows(&query),
                m.chat.layout.active_pane_id() == self.pane,
            )
        });
        let any = count.is_some_and(|count| count > 0);
        if any && !self.focused {
            self.focused = true;
            if leads {
                window.focus(&self.search.focus_handle(cx), cx);
            }
        }
        let list: Vec<AnyElement> = if rows.is_empty() {
            let app = self.app.clone();
            let says = match (count, error) {
                (_, Some(error)) => failed(
                    "bans-error",
                    format!("Failed to load bans: {error}"),
                    loading,
                    move |_, cx| act(&app, AdminAction::Ask(AdminAsk::Bans), cx),
                ),
                (None, None) => nothing("bans-loading", None, "Loading…"),
                (Some(0), None) => nothing("bans-none", Some(Icon::Ban), "No banned users"),
                (Some(_), None) => nothing("bans-no-match", None, "No matches"),
            };
            vec![says.into_any_element()]
        } else {
            rows.into_iter()
                .map(|row| self.render_row(row, window, cx))
                .collect()
        };
        let content = div()
            .w_full()
            .when(any, |el| el.child(self.render_search(window, cx)))
            .child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .pt(px(12.0))
                    .pb(px(16.0))
                    .children(list),
            );
        let scrolled: fn(&mut Self) -> &mut Scrolled = |view| &mut view.scrolled;
        page("bans", &self.scrolled, scrolled, content, cx)
    }
}
