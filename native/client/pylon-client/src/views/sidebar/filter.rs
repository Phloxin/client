//! The filter of the people by their roles and groups: a button beside the search, lit while it leaves
//! somebody out, and the list under it. And the people who are banned, after the others.

use gpui::{
    AnyElement, App, Context, FocusHandle, FontWeight, MouseButton, MouseDownEvent, Window, canvas,
    div, prelude::*, px,
};
use pylon_chat_api::Ban;
use pylon_client_state::{Action, AdminAction, OpenMenu, admin::Tag};
use pylon_ui::{
    Avatar, AvatarSize, Icon, Presence as UiPresence, emoji_text, theme,
    widgets::{MenuAnchor, PylonTooltipExt},
};

use super::{SidebarItemKey, SidebarView, tags::Shown};
use crate::views::{
    member_menu,
    parts::{BoundsSlot, focus_on_open, measure, panel_under},
    roles_popup::{bare_line, choice, group_icon, nothing, role_icon, server_picture},
};

pub(super) struct FilterMenu {
    /// The search and the button.
    row: BoundsSlot,
    focus: FocusHandle,
    was_open: bool,
}

impl FilterMenu {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            row: BoundsSlot::default(),
            focus: cx.focus_handle(),
            was_open: false,
        }
    }
}

/// A square button of the rail with one sign on it.
fn rail_button(
    name: &'static str,
    icon: Icon,
    lit: bool,
    says: String,
    press: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(name)
        .debug_selector(move || name.to_owned())
        .group(name)
        .size(px(28.0))
        .flex_none()
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(if lit {
            theme::primary()
        } else {
            theme::hairline()
        })
        .hover(|s| s.bg(theme::surface()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .pylon_tooltip(says)
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            press(cx);
        })
        .child(if lit {
            icon.render(px(16.0), theme::primary())
        } else {
            icon.render(px(16.0), theme::text_3())
                .group_hover(name, |s| s.text_color(theme::text()))
        })
}

impl SidebarView {
    /// The way to the first channel, beside the tabs: a menu that makes one needs a channel.
    pub(super) fn render_add_channel(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let app = self.app.clone();
        let may = app.read_model(cx, |m| m.can_manage_channels());
        may.then(|| {
            rail_button(
                "sidebar-add-channel",
                Icon::Plus,
                false,
                "Add Channel".to_owned(),
                move |cx| {
                    let open = AdminAction::OpenAddChannel { after: None };
                    app.act(Action::Admin(open), cx);
                },
            )
        })
    }

    /// Puts the button beside the search, where there are roles to filter by.
    pub(super) fn with_filter_button(&self, search: AnyElement, cx: &App) -> AnyElement {
        let (knows, picked) = self
            .app
            .read_model(cx, |m| (m.knows_rights(), m.admin.people_filter.len()));
        if !knows {
            return search;
        }
        let app = self.app.clone();
        let says = if picked > 0 {
            format!("Filtering by {picked}")
        } else {
            "Filter users".to_owned()
        };
        let button = rail_button("people-filter", Icon::Filter, picked > 0, says, move |cx| {
            app.act(Action::OpenMenu(OpenMenu::PeopleFilter), cx)
        });
        div()
            .relative()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .child(measure(&self.filter.row))
            .child(div().flex_1().min_w_0().child(search))
            .child(button)
            .into_any_element()
    }

    /// The list of roles and groups to filter by, while it is open.
    pub(super) fn render_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self
            .app
            .read_model(cx, |m| m.ui.open_menu == Some(OpenMenu::PeopleFilter));
        let filter = &mut self.filter;
        focus_on_open(&mut filter.was_open, open, &filter.focus, window, cx);
        if !open {
            return None;
        }
        let (roles, groups, picked) = self.app.read_model(cx, |m| {
            let roles: Vec<_> = m.named_roles().cloned().collect();
            (roles, m.admin.groups.clone(), m.admin.people_filter.clone())
        });
        let view = cx.entity_id();
        let toggles = |tag: &Tag| {
            let (app, tag) = (self.app.clone(), tag.clone());
            move |_: &mut Window, cx: &mut App| {
                app.act(Action::Admin(AdminAction::ToggleFilter(tag.clone())), cx);
            }
        };
        let (side, color) = (theme::MENU_ICON_SIZE, theme::text_2());
        let heading = |words: &str| {
            div()
                .flex_none()
                .px(px(6.0))
                .pt(px(6.0))
                .pb(px(4.0))
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_3())
                .child(words.to_uppercase())
                .into_any_element()
        };
        let mut rows = Vec::new();
        if roles.is_empty() && groups.is_empty() {
            rows.push(nothing("No roles or groups").into_any_element());
        }
        if !roles.is_empty() {
            rows.push(heading("Roles"));
        }
        for role in &roles {
            let tag = Tag::Role(role.id.clone());
            let (id, glyph) = (
                format!("filter-role-{}", role.id),
                role_icon(&role.name, side, color),
            );
            let held = picked.contains(&tag);
            let row = choice(id, held, false, false, glyph, &role.name, toggles(&tag));
            rows.push(row.into_any_element());
        }
        if !groups.is_empty() {
            rows.push(heading("Groups"));
        }
        for group in &groups {
            let tag = Tag::Group(group.id.clone());
            let id = format!("filter-group-{}", group.id);
            let glyph = Some(group_icon(&self.app, view, group, side, color, window, cx));
            let held = picked.contains(&tag);
            let row = choice(id, held, false, false, glyph, &group.name, toggles(&tag));
            rows.push(row.into_any_element());
        }
        // Under the list, not in it: it is in reach however many groups there are.
        let clear = (!picked.is_empty()).then(|| {
            let app = self.app.clone();
            bare_line("filter-clear".into(), move |_, cx| {
                app.act(Action::Admin(AdminAction::ClearFilter), cx);
            })
            .text_color(theme::danger())
            .hover(|s| s.bg(theme::danger_tint()).text_color(theme::danger()))
            .child(Icon::X.render(px(side), theme::danger()))
            .child("Clear filters")
        });
        let content = div()
            .p(px(theme::MENU_PADDING))
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                div()
                    .flex_none()
                    .px(px(4.0))
                    .pb(px(6.0))
                    .mb(px(4.0))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child("Filter by"),
            )
            .child(
                div()
                    .id("people-filter-list")
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(rows),
            )
            .children(clear.map(|clear| {
                div()
                    .flex_none()
                    .mt(px(4.0))
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(theme::hairline())
                    .child(clear)
            }));
        Some(panel_under(
            "people-filter-panel",
            self.filter.row.get(),
            theme::MENU_WIDTH,
            &self.filter.focus,
            &self.app,
            content,
        ))
    }

    /// The rows of the banned who are away, under a heading of their own.
    pub(super) fn render_banned(
        &self,
        banned: Vec<Ban>,
        first: bool,
        list_focused: bool,
        keyboard: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if banned.is_empty() {
            return Vec::new();
        }
        let mut rows = vec![
            div()
                .px(px(theme::SPACE_2))
                .pt(px(if first { 2.0 } else { 10.0 }))
                .pb(px(4.0))
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_3())
                .child("Banned")
                .into_any_element(),
        ];
        let shown = self.shown_of_groups(false, cx);
        for ban in banned {
            let key = SidebarItemKey::Banned(ban.client.clone());
            let selected = keyboard && self.selected_key.as_ref() == Some(&key);
            let (bounds, key_bounds, key_click) =
                (self.row_bounds.clone(), key.clone(), key.clone());
            let picture = ban.avatar.as_deref().and_then(|url| {
                let side = theme::MEMBER_AVATAR_SIZE;
                server_picture(
                    &self.app,
                    cx.entity_id(),
                    &ban.client,
                    url,
                    side,
                    window,
                    cx,
                )
            });
            let (app, client) = (self.app.clone(), ban.client.clone());
            let selector = format!("banned-{}", ban.client);
            let name = self.named(
                &ban.client,
                ban.name.clone(),
                theme::text_muted(),
                shown,
                window,
                cx,
            );
            rows.push(
                div()
                    .id(gpui::SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .px(px(theme::SPACE_2))
                    .py(px(5.0))
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(if selected && list_focused {
                        theme::focus_ring()
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .when(selected, |el| el.bg(theme::row_hover()))
                    .hover(|s| s.bg(theme::row_hover()))
                    .child(
                        canvas(
                            move |at, _, _| {
                                bounds.borrow_mut().insert(key_bounds.clone(), at);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(
                        Avatar::new(ban.name.clone())
                            .id(gpui::SharedString::from(format!(
                                "ban-filter-avatar-{}",
                                ban.client.as_str()
                            )))
                            .image(picture)
                            .size(AvatarSize::Xs)
                            .presence(Some(UiPresence::Offline)),
                    )
                    .child(name)
                    .child(Icon::Ban.render(px(14.0), theme::text_muted()).flex_none())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.selected_key = Some(key_click.clone());
                            window.focus(&this.list_focus, cx);
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        member_menu::set_anchor(MenuAnchor::Point(event.position), cx);
                        let menu = OpenMenu::MemberMenu {
                            client: client.clone(),
                            channel: None,
                        };
                        app.act(Action::OpenMenu(menu), cx);
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    /// What of the groups the settings show. The pictures belong to the people of a channel.
    pub(super) fn shown_of_groups(&self, in_channel: bool, cx: &App) -> Shown {
        self.app.read_model(cx, |m| {
            let look = &m.core.settings.appearance;
            Shown {
                tags: look.group_tags,
                icons: in_channel && look.group_icons,
            }
        })
    }

    /// Somebody's name, with their groups if they have any.
    pub(super) fn named(
        &self,
        client: &pylon_call_api::ClientId,
        name: String,
        color: gpui::Rgba,
        shown: Shown,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let groups = self.app.read_model(cx, |m| m.groups_held(client).to_vec());
        if groups.is_empty() || !(shown.tags || shown.icons) {
            return div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(theme::TEXT_BASE))
                .text_color(color)
                .child(emoji_text(name))
                .into_any_element();
        }
        super::tags::name_and_groups(
            self.app.clone(),
            cx.entity_id(),
            client.to_string(),
            name,
            color,
            groups,
            shown,
            window.text_style(),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests;
