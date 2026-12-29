// "Roles and Groups": the server's roles and groups, each on a tab, and the field that makes a group.
// Mounted over the panes.
//
// Reads `m.admin.roles_popup`, which says whether it is open and on which tab, `m.named_roles()` and
// `m.admin.groups`. Sends `AdminAction::{ShowRoles, CloseRoles}` and `Ask(CreateGroup)`.
//
// The pictures of roles and groups, and a line of a list to pick them from, are drawn alike wherever
// they stand: the menu of a person, their profile, the filter of the people. They are here too.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, DevicePixels, Entity, EntityId, FocusHandle, FontWeight, MouseButton,
    ObjectFit, RenderImage, Rgba, ScrollHandle, Window, div, img, prelude::*, px, size, svg,
};
use pylon_chat_api::{AdminAsk, Attachment, AttachmentKind, Group, Snowflake};
use pylon_client_state::{
    Action, Changed,
    admin::{AdminAction, RoleMark, RolesTab, role_mark},
};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{IconButton, Modal, PylonTooltipExt, TextInput},
};

use crate::{
    app::{PictureState, picture_of_data_url},
    views::{
        attachment_inline::attachments::calls, connection::ViewApp, crop_dialog::pick_picture,
        parts::even_tabs, profile::named,
    },
};

const WIDTH: f32 = 420.0;
/// The most of the window the dialog takes, and what its title, tabs and field take of that.
const HEIGHT: f32 = 520.0;
const BESIDE_THE_LIST: f32 = 180.0;

macro_rules! shield {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" "#,
            r#"viewBox="0 0 24 24" fill="currentColor"><path d=""#,
            $path,
            r#""/></svg>"#
        )
    };
}

/// Tabler's shield-checkered, shield and shield-half, filled.
const OWNER: &str = shield!(
    "M11.013 12v9.754a13 13 0 0 1 -8.733 -9.754h8.734zm9.284 3.794a13 13 0 0 1 -7.283 5.951l-.001 -9.745h8.708a12.96 12.96 0 0 1 -1.424 3.794zm-9.283 -13.268l-.001 7.474h-8.986c-.068 -1.432 .101 -2.88 .514 -4.282a1 1 0 0 1 1.005 -.717a11 11 0 0 0 7.192 -2.256l.276 -.219zm1.999 7.474v-7.453l-.09 -.073a11 11 0 0 0 7.189 2.537l.342 -.01a1 1 0 0 1 1.005 .717c.413 1.403 .582 2.85 .514 4.282h-8.96z"
);
const ADMIN: &str = shield!(
    "M11.884 2.007l.114 -.007l.118 .007l.059 .008l.061 .013l.111 .034a.993 .993 0 0 1 .217 .112l.104 .082l.255 .218a11 11 0 0 0 7.189 2.537l.342 -.01a1 1 0 0 1 1.005 .717a13 13 0 0 1 -9.208 16.25a1 1 0 0 1 -.502 0a13 13 0 0 1 -9.209 -16.25a1 1 0 0 1 1.005 -.717a11 11 0 0 0 7.531 -2.527l.263 -.225l.096 -.075a.993 .993 0 0 1 .217 -.112l.112 -.034a.97 .97 0 0 1 .119 -.021z"
);
const MOD: &str = shield!(
    "M11.998 2l.032 .002l.086 .005a1 1 0 0 1 .342 .104l.105 .062l.097 .076l.016 .015l.247 .21a11 11 0 0 0 7.189 2.537l.342 -.01a1 1 0 0 1 1.005 .717a13 13 0 0 1 -9.208 16.25a1 1 0 0 1 -.502 0a13 13 0 0 1 -9.209 -16.25a1 1 0 0 1 1.005 -.717a11 11 0 0 0 7.791 -2.75l.046 -.036l.053 -.041a1 1 0 0 1 .217 -.112l.075 -.023l.036 -.01a1 1 0 0 1 .12 -.022l.086 -.005zm.002 2.296l-.176 .135a13 13 0 0 1 -7.288 2.572l-.264 .006l-.064 .31a11 11 0 0 0 1.064 7.175l.17 .314a11 11 0 0 0 6.49 5.136l.068 .019z"
);

/// The picture of a role, if its name has one.
pub(crate) fn role_icon(name: &str, side: f32, color: Rgba) -> Option<AnyElement> {
    let shape = match role_mark(name)? {
        RoleMark::Owner => OWNER,
        RoleMark::Admin => ADMIN,
        RoleMark::Mod => MOD,
    };
    let icon = svg()
        .data(shape.as_bytes())
        .size(px(side))
        .flex_none()
        .text_color(color);
    Some(icon.into_any_element())
}

/// A picture that lies on the server and is no message's: a group's, or that of somebody who is not
/// in the directory. `None` until it is here, and when it cannot be had.
pub(crate) fn server_picture(
    app: &ViewApp,
    view: EntityId,
    of: &Snowflake,
    url: &str,
    side: f32,
    window: &Window,
    cx: &mut App,
) -> Option<std::sync::Arc<RenderImage>> {
    // The program fetches pictures as files.
    let file = Attachment {
        id: of.clone(),
        filename: String::new(),
        content_type: String::new(),
        size: 0,
        url: url.to_owned(),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Image,
    };
    let pixels = DevicePixels((side * window.scale_factor()).ceil() as i32);
    match calls::picture(app, view, of, &file, size(pixels, pixels), cx) {
        PictureState::Ready(shown) => Some(shown.image),
        PictureState::Loading | PictureState::TooLarge | PictureState::Failed(_) => None,
    }
}

/// A group's own picture, or the sign that stands for a group.
pub(crate) fn group_icon(
    app: &ViewApp,
    view: EntityId,
    group: &Group,
    side: f32,
    color: Rgba,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let picture = group
        .icon
        .as_deref()
        .and_then(|url| server_picture(app, view, &group.id, url, side, window, cx));
    match picture {
        Some(picture) => img(picture)
            .size(px(side))
            .flex_none()
            .rounded(px(theme::RADIUS_SM))
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => Icon::UsersGroup
            .render(px(side), color)
            .flex_none()
            .into_any_element(),
    }
}

/// The colour of a line's words and icon.
pub(crate) fn choice_color(lit: bool) -> Rgba {
    if lit { theme::text() } else { theme::text_2() }
}

/// A line of a list to pick from, ticked while `held`. `waits`: what it was pressed for is on its
/// way to the server.
pub(crate) fn choice(
    id: String,
    held: bool,
    waits: bool,
    lit: bool,
    glyph: Option<AnyElement>,
    name: &str,
    pick: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let ticked = format!("{id}-ticked");
    let tick = Icon::Check.render(px(theme::MENU_ICON_SIZE), choice_color(lit));
    menu_line(id, lit, pick)
        .when(waits, |el| el.opacity(0.55))
        .child(
            div()
                .size(px(theme::MENU_ICON_SIZE))
                .flex_none()
                .when(held, |el| el.debug_selector(move || ticked).child(tick)),
        )
        .children(glyph)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(emoji_text(name.to_owned())),
        )
}

/// A line of such a list with nothing in it yet.
pub(crate) fn menu_line(
    id: String,
    lit: bool,
    pick: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    bare_line(id, pick)
        .text_color(choice_color(lit))
        .when(lit, |el| el.bg(theme::surface()))
        .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
}

/// The same without its colours, for one that has others.
pub(crate) fn bare_line(
    id: String,
    pick: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let selector = id.clone();
    div()
        .id(gpui::ElementId::Name(id.into()))
        .debug_selector(move || selector)
        .w_full()
        .flex_none()
        .px(px(6.0))
        .py(px(6.0))
        .rounded(px(theme::RADIUS_MD))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_2))
        .text_size(px(theme::MENU_TEXT_SIZE))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            // The keyboard stays with the menu.
            window.prevent_default();
            cx.stop_propagation();
            pick(window, cx);
        })
}

/// What a list to pick from says when there is nothing in it.
pub(crate) fn nothing(words: &'static str) -> gpui::Div {
    div()
        .px(px(6.0))
        .py(px(6.0))
        .text_size(px(theme::TEXT_SM))
        .text_color(theme::text_2())
        .child(words)
}

/// The cross in the upper right corner of a dialog, level with its title. For the dialog's body,
/// which must be `relative`.
pub(crate) fn close_cross(app: &ViewApp, close: AdminAction) -> impl IntoElement + use<> {
    let app = app.clone();
    div()
        .id("dialog-close")
        .debug_selector(|| "dialog-close".to_owned())
        .group("dialog-close")
        .absolute()
        .top(px(-34.0))
        .right(px(-6.0))
        .size(px(28.0))
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface()))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            app.act(Action::Admin(close.clone()), cx);
        })
        .child(
            Icon::X
                .render(px(16.0), theme::text_2())
                .group_hover("dialog-close", |s| s.text_color(theme::text())),
        )
}

struct Open {
    modal: Entity<Modal>,
    name: Entity<TextInput>,
    /// The picture the new group is to have, as it is sent and as it is shown.
    icon: Option<(String, Option<Arc<RenderImage>>)>,
    scroll: ScrollHandle,
}

pub(crate) struct RolesPopupView {
    app: ViewApp,
    open: Option<Open>,
    back_to: Option<FocusHandle>,
}

impl RolesPopupView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            let of_it = Changed::ADMIN | Changed::ROSTER | Changed::FILES;
            if changed.intersects(Changed::OVERLAY)
                || this.open.is_some() && changed.intersects(of_it)
            {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            open: None,
            back_to: None,
        }
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.app.read_model(cx, |m| m.admin.roles_popup.is_some());
        match (wanted, self.open.is_some()) {
            (true, false) => self.show(window, cx),
            (false, true) => {
                let open = self.open.take();
                if let Some(open) = open {
                    open.modal
                        .update(cx, |modal, cx| modal.close(false, window, cx));
                }
                if let Some(focus) = self.back_to.take() {
                    window.focus(&focus, cx);
                }
            }
            _ => {}
        }
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.back_to = window.focused(cx);
        let submitted = cx.weak_entity();
        let name = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("New group name")
                .text_size(theme::TEXT_SM)
                .on_submit(move |_, window, cx| {
                    let submitted = submitted.clone();
                    // The field is in the middle of its own key.
                    window.defer(cx, move |window, cx| {
                        let _ = submitted.update(cx, |this, cx| this.make_group(window, cx));
                    });
                })
        });
        let ring = vec![name.read(cx).focus_handle.clone()];
        let body = cx.weak_entity();
        let cancelled = self.app.clone();
        let modal = cx.new(|cx| {
            Modal::new("Roles and Groups", cx)
                .width(px(WIDTH))
                .focus_ring(ring)
                .body(move |window, cx| {
                    body.update(cx, |this, cx| this.render_body(window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .on_cancel(move |_, cx| {
                    cancelled.act(Action::Admin(AdminAction::CloseRoles), cx);
                })
        });
        modal.update(cx, |modal, cx| modal.open(0, None, window, cx));
        self.open = Some(Open {
            modal,
            name,
            icon: None,
            scroll: ScrollHandle::new(),
        });
    }

    fn pick_icon(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let picked = move |url: String, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                if let Some(open) = &mut this.open {
                    let shown = picture_of_data_url(&url);
                    open.icon = Some((url, shown));
                    cx.notify();
                }
            });
        };
        pick_picture(&self.app, picked, cx);
    }

    fn make_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let field = open.name.clone();
        let name = field.read(cx).text().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let ask = AdminAsk::CreateGroup {
            name: name.clone(),
            icon: open.icon.as_ref().map(|(url, _)| url.clone()),
        };
        self.app.act(Action::Admin(AdminAction::Ask(ask)), cx);
        // A name that was refused stays, to be put right.
        let sent = self.app.read_model(cx, |m| {
            m.is_asking(|ask| matches!(ask, AdminAsk::CreateGroup { name: n, .. } if *n == name))
        });
        if sent {
            if let Some(open) = &mut self.open {
                open.icon = None;
            }
            field.update(cx, |field, cx| field.set_text("", cx));
            // For the next one, also after a press of the button.
            let focus = field.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (tab, roles, groups) = self.app.read_model(cx, |m| {
            let roles: Vec<_> = m.named_roles().cloned().collect();
            (m.admin.roles_popup, roles, m.admin.groups.clone())
        });
        let (Some(tab), Some(open)) = (tab, &self.open) else {
            return div().into_any_element();
        };
        let view = cx.entity_id();
        let line = |id: String, glyph: Option<AnyElement>, name: String| {
            let selector = id.clone();
            div()
                .id(gpui::ElementId::Name(id.into()))
                .debug_selector(move || selector)
                .w_full()
                .flex_none()
                .px(px(6.0))
                .py(px(7.0))
                .rounded(px(theme::RADIUS_MD))
                .hover(|s| s.bg(theme::surface()))
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .children(glyph)
                .child(div().min_w_0().truncate().child(emoji_text(name)))
                .into_any_element()
        };
        let (lines, empty): (Vec<_>, _) = match tab {
            RolesTab::Roles => (
                roles
                    .iter()
                    .map(|role| {
                        let glyph = role_icon(&role.name, 18.0, theme::text());
                        line(format!("role-line-{}", role.id), glyph, role.name.clone())
                    })
                    .collect(),
                "No roles",
            ),
            RolesTab::Groups => (
                groups
                    .iter()
                    .map(|group| {
                        let color = theme::text();
                        let glyph = group_icon(&self.app, view, group, 18.0, color, window, cx);
                        let id = format!("group-line-{}", group.id);
                        line(id, Some(glyph), group.name.clone())
                    })
                    .collect(),
                "No groups yet",
            ),
        };
        let list_height = (f32::from(window.viewport_size().height) * 0.9).min(HEIGHT);
        let list = div()
            .id("roles-popup-list")
            .w_full()
            .min_h(px(120.0))
            .max_h(px((list_height - BESIDE_THE_LIST).max(120.0)))
            .overflow_y_scroll()
            .track_scroll(&open.scroll)
            .flex()
            .flex_col()
            .when(lines.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(6.0))
                        .py(px(12.0))
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text_2())
                        .child(empty),
                )
            })
            .children(lines);
        let maker = (tab == RolesTab::Groups).then(|| {
            let blank = open.name.read(cx).text().trim().is_empty();
            let make = cx.weak_entity();
            let picked = open.icon.is_some();
            let face = match open.icon.as_ref().and_then(|(_, shown)| shown.clone()) {
                Some(shown) => img(shown)
                    .size(px(18.0))
                    .rounded(px(theme::RADIUS_SM))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => Icon::PhotoUp
                    .render(px(16.0), theme::text_2())
                    .into_any_element(),
            };
            div()
                .w_full()
                .pt(px(theme::SPACE_2))
                .border_t_1()
                .border_color(theme::hairline())
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .child(
                    div()
                        .id("group-icon")
                        .debug_selector(|| "group-icon".to_owned())
                        .size(px(30.0))
                        .flex_none()
                        .rounded(px(theme::RADIUS_MD))
                        .bg(theme::well())
                        .border_1()
                        .border_color(theme::hairline())
                        .hover(|s| s.border_color(theme::border_light()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .pylon_tooltip(if picked {
                            "Change icon"
                        } else {
                            "Add icon (optional)"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.pick_icon(cx)))
                        .child(face),
                )
                .child(named("group-name", open.name.clone()).flex_1().min_w_0())
                .child(
                    named(
                        "group-create",
                        IconButton::new("group-create-button", Icon::Plus)
                            .size(px(30.0))
                            .icon_size(px(16.0))
                            .disabled(blank)
                            .on_click(move |window, cx| {
                                let _ = make.update(cx, |this, cx| this.make_group(window, cx));
                            }),
                    )
                    .id("group-create-tip")
                    .pylon_tooltip("Create group"),
                )
        });
        let app = self.app.clone();
        div()
            .debug_selector(|| "roles-popup".to_owned())
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_MD))
            .text_color(theme::text())
            .child(close_cross(&self.app, AdminAction::CloseRoles))
            .child(even_tabs(
                &[
                    ("roles-tab-roles", "Roles", RolesTab::Roles),
                    ("roles-tab-groups", "Groups", RolesTab::Groups),
                ],
                Some(tab),
                move |tab, _, cx| {
                    app.act(Action::Admin(AdminAction::ShowRoles(tab)), cx);
                },
            ))
            .child(list)
            .children(maker)
            .into_any_element()
    }
}

impl Render for RolesPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        // The dialog covers what it is laid out in, which must be the whole window.
        div()
            .absolute()
            .inset_0()
            .children(self.open.as_ref().map(|open| open.modal.clone()))
    }
}

#[cfg(test)]
pub(crate) mod tests;
