// The roles and groups on a profile: a pill each, with a cross on its corner under the pointer where we
// may take it away, and a last pill that opens the list to give more from.

use gpui::{
    Anchor, AnyElement, App, Context, FontWeight, KeyDownEvent, MouseButton, Window, anchored,
    deferred, div, point, prelude::*, px,
};
use pylon_chat_api::AdminAsk;
use pylon_client_state::{Action, AdminAction, ClientModel, admin::GroupChoice};
use pylon_ui::{
    Icon, emoji_text,
    motion::{MENU, Moves, appears},
    theme,
    widgets::PylonTooltipExt,
};

use super::{ProfileTabView, section, section_title};
use crate::views::{
    parts::measure,
    roles_popup::{choice, group_icon, menu_line, role_icon},
};

/// The icon at the head of a pill.
const ICON: f32 = 20.0;

/// Which of the two lists is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tags {
    Roles,
    Groups,
}

impl Tags {
    fn title(self) -> &'static str {
        match self {
            Self::Roles => "Server Roles",
            Self::Groups => "Server Groups",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Roles => "role",
            Self::Groups => "group",
        }
    }
}

struct Pill {
    id: String,
    name: String,
    glyph: Option<AnyElement>,
    /// What the cross says and asks for, where there is one.
    remove: Option<(String, AdminAsk)>,
}

fn ask(ask: AdminAsk) -> Action {
    Action::Admin(AdminAction::Ask(ask))
}

/// Whether there is anything to give from this list.
fn can_add(m: &ClientModel, of: Tags, client: &pylon_call_api::ClientId) -> bool {
    match of {
        Tags::Roles => !m.role_choices(client).is_empty(),
        Tags::Groups => m.person_rights(client).groups,
    }
}

impl ProfileTabView {
    fn pills(&self, of: Tags, window: &Window, cx: &mut Context<Self>) -> Vec<Pill> {
        let client = self.client.clone();
        match of {
            Tags::Roles => self.app.read_model(cx, |m| {
                let ours = m.roles_to_give(&client);
                let held = m.roles_held(&client).into_iter();
                held.map(|role| Pill {
                    id: role.id.to_string(),
                    name: role.name.clone(),
                    glyph: role_icon(&role.name, ICON, theme::text()),
                    remove: ours.contains(&role.id).then(|| {
                        let ask = AdminAsk::GiveRole {
                            client: client.clone(),
                            role: role.id.clone(),
                            give: false,
                        };
                        (format!("Remove the {} role", role.name), ask)
                    }),
                })
                .collect()
            }),
            Tags::Groups => {
                let (groups, may) = self.app.read_model(cx, |m| {
                    let may = m.person_rights(&client).groups;
                    (m.groups_held(&client).to_vec(), may)
                });
                let view = cx.entity_id();
                let mut pills = Vec::with_capacity(groups.len());
                for group in groups {
                    let color = theme::text();
                    let glyph = group_icon(&self.app, view, &group, ICON, color, window, cx);
                    pills.push(Pill {
                        id: group.id.to_string(),
                        glyph: Some(glyph),
                        remove: may.then(|| {
                            let ask = AdminAsk::GiveGroup {
                                client: client.clone(),
                                group: group.id.clone(),
                                give: false,
                            };
                            (format!("Remove from the {} group", group.name), ask)
                        }),
                        name: group.name,
                    });
                }
                pills
            }
        }
    }

    /// The section of this list. `None`: they have none of it, and we have none to give.
    pub(super) fn render_tags(
        &mut self,
        of: Tags,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let pills = self.pills(of, window, cx);
        let adds = self.app.read_model(cx, |m| can_add(m, of, &self.client));
        if !adds && self.picker == Some(of) {
            self.picker = None;
        }
        if pills.is_empty() && !adds {
            return None;
        }
        let kind = of.name();
        let pills: Vec<_> = pills
            .into_iter()
            .map(|pill| self.render_pill(kind, pill))
            .collect();
        let add = adds.then(|| {
            let open = self.picker == Some(of);
            let name = format!("profile-{kind}-add");
            div()
                .id(name.clone())
                .debug_selector(move || name)
                .relative()
                .h(px(32.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .rounded_full()
                .border_1()
                .border_dashed()
                .border_color(if open {
                    theme::text_2()
                } else {
                    theme::text_3()
                })
                .text_size(px(theme::TEXT_BASE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if open { theme::text() } else { theme::text_2() })
                .hover(|s| s.border_color(theme::text_2()).text_color(theme::text()))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.picker = Some(of);
                    window.focus(&this.picker_focus, cx);
                    cx.notify();
                }))
                .child(measure(&self.picker_at[of as usize]))
                .child("Add")
                .child(Icon::Plus.render(px(14.0), theme::text_2()))
        });
        let picker = (adds && self.picker == Some(of)).then(|| self.render_picker(of, window, cx));
        let list = div()
            .debug_selector(move || format!("profile-{kind}s"))
            .flex()
            .flex_wrap()
            .gap(px(6.0))
            .children(pills)
            .children(add)
            .children(picker);
        Some(section().child(section_title(of.title())).child(list))
    }

    fn render_pill(&self, kind: &'static str, pill: Pill) -> AnyElement {
        let Pill {
            id,
            name,
            glyph,
            remove,
        } = pill;
        let selector = format!("profile-{kind}-{id}");
        let hovered = selector.clone();
        let cross = remove.map(|(says, removes)| {
            let app = self.app.clone();
            let name = format!("{selector}-remove");
            div()
                .id(name.clone())
                .debug_selector(move || name)
                .group("remove-tag")
                .absolute()
                .top(px(-8.0))
                .right(px(-8.0))
                .size(px(20.0))
                .rounded_full()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border_light())
                .flex()
                .items_center()
                .justify_center()
                .opacity(0.0)
                .group_hover(hovered, |s| s.opacity(1.0))
                .hover(|s| s.bg(theme::danger()).border_color(theme::danger()))
                .cursor_pointer()
                .pylon_tooltip(says)
                .on_click(move |_, _, cx| app.act(ask(removes.clone()), cx))
                .child(
                    Icon::X
                        .render(px(12.0), theme::text_2())
                        .group_hover("remove-tag", |s| s.text_color(gpui::white())),
                )
        });
        div()
            .id(selector.clone())
            .group(selector.clone())
            .debug_selector(move || selector)
            .relative()
            .max_w_full()
            .h(px(32.0))
            // An icon stands closer to the round end than words do.
            .pl(px(if glyph.is_some() { 6.0 } else { 12.0 }))
            .pr(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded_full()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border_light())
            .text_size(px(theme::TEXT_BASE))
            .text_color(theme::text())
            .children(glyph)
            .child(div().min_w_0().truncate().child(emoji_text(name)))
            .children(cross)
            .into_any_element()
    }

    /// The list under the last pill, over the whole window. It stays open for several.
    fn render_picker(&self, of: Tags, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let client = self.client.clone();
        let view = cx.entity_id();
        let mut rows = Vec::new();
        let press = |action: Action| {
            let app = self.app.clone();
            move |_: &mut Window, cx: &mut App| app.act(action.clone(), cx)
        };
        match of {
            Tags::Roles => {
                for role in self.app.read_model(cx, |m| m.role_choices(&client)) {
                    let gives = ask(AdminAsk::GiveRole {
                        client: client.clone(),
                        role: role.id.clone(),
                        give: !role.held,
                    });
                    rows.push(choice(
                        format!("give-role-{}", role.id),
                        role.held,
                        role.asking,
                        false,
                        role_icon(&role.name, theme::MENU_ICON_SIZE, theme::text_2()),
                        &role.name,
                        press(gives),
                    ));
                }
            }
            Tags::Groups => {
                let create = cx.weak_entity();
                rows.push(
                    menu_line("give-group-create".into(), false, move |_, cx| {
                        let _ = create.update(cx, |this, cx| {
                            this.picker = None;
                            let open = Action::Admin(AdminAction::OpenRoles);
                            this.app.act(open, cx);
                            cx.notify();
                        });
                    })
                    .child(Icon::Plus.render(px(theme::MENU_ICON_SIZE), theme::text_2()))
                    .child("Create Group"),
                );
                let groups = self.app.read_model(cx, |m| m.group_choices(&client));
                for GroupChoice {
                    group,
                    held,
                    asking,
                } in groups
                {
                    let (side, color) = (theme::MENU_ICON_SIZE, theme::text_2());
                    let glyph = group_icon(&self.app, view, &group, side, color, window, cx);
                    let gives = ask(AdminAsk::GiveGroup {
                        client: client.clone(),
                        group: group.id.clone(),
                        give: !held,
                    });
                    let id = format!("give-group-{}", group.id);
                    let glyph = Some(glyph);
                    rows.push(choice(
                        id,
                        held,
                        asking,
                        false,
                        glyph,
                        &group.name,
                        press(gives),
                    ));
                }
            }
        }
        let panel = div()
            .id("profile-picker")
            .debug_selector(|| "profile-picker".to_owned())
            .track_focus(&self.picker_focus)
            .min_w(px(theme::MENU_WIDTH))
            .max_w(px(320.0))
            .max_h(px(320.0))
            .overflow_y_scroll()
            .p(px(theme::MENU_PADDING))
            .rounded(px(theme::MENU_RADIUS))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border_light())
            .shadow(theme::floating_shadows())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.picker = None;
                    cx.notify();
                }
            }))
            .children(rows);
        let panel = appears(panel, "tags-appear", MENU, Moves::Overlays);
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            cx.stop_propagation();
            this.picker = None;
            cx.notify();
        };
        let window_size = window.viewport_size();
        let backdrop = div()
            .w(window_size.width)
            .h(window_size.height)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| close(this, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| close(this, cx)),
            )
            .child(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .attach(self.picker_at[of as usize].get(), Anchor::BottomLeft)
                    .offset(point(px(0.0), px(4.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(panel),
            );
        deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
            .with_priority(25)
            .into_any_element()
    }
}
