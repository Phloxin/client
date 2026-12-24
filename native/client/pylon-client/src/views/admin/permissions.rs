// What is set on a channel for a role or a person: the rows, the list "Add override…" opens, and the
// editor with its thirteen rights, which takes the rows' place while it is open. A part of the page of
// a channel's details.
//
// Reads `m.overwrite_rows(&channel)`, `m.overwrite_targets(&channel)`, `m.admin.overwrite_editor` and
// `m.right_rows()`. Sends `EditOverwrite`, `SetRight`, `SaveOverwrite`, `CloseOverwrite` and
// `Ask(RemoveOverwrite)`.

use gpui::{
    Anchor, AnyElement, Context, Div, FocusHandle, KeyDownEvent, MouseButton, ScrollHandle,
    SharedString, Window, anchored, deferred, div, point, prelude::*, px,
};
use pylon_chat_api::{AdminAsk, ChannelId, OverwriteKind, Permissions};
use pylon_client_state::{
    Changed,
    admin::{AdminAction, OverwriteTarget, RightRow, RightState},
};
use pylon_ui::{
    Icon, emoji_text,
    motion::{MENU, Moves, appears},
    theme,
    widgets::{Button, ButtonSize, ButtonVariant, PylonTooltipExt},
};

use super::{act, heading, placeholder, quiet_button, section};
use crate::views::{
    connection::ViewApp,
    parts::{BoundsSlot, measure},
    profile::named,
    roles_popup::menu_line,
};

const LIST_WIDTH: f32 = 230.0;
const SEGMENT_WIDTH: f32 = 30.0;

const STATES: [(RightState, &str, Icon, &str); 3] = [
    (RightState::Deny, "deny", Icon::X, "Deny"),
    (RightState::Inherit, "inherit", Icon::Minus, "Inherit"),
    (RightState::Allow, "allow", Icon::Check, "Allow"),
];

pub(crate) struct PermissionsView {
    app: ViewApp,
    channel: ChannelId,
    /// The list of whom an override can be added for is open, with the line the keyboard is on.
    picking: Option<Option<usize>>,
    picks_under: BoundsSlot,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

fn kind_name(kind: OverwriteKind) -> (&'static str, &'static str) {
    match kind {
        OverwriteKind::Role => ("role", "ROLE"),
        OverwriteKind::User => ("user", "USER"),
    }
}

fn kind_sign(kind: OverwriteKind) -> Div {
    div()
        .flex_none()
        .text_size(px(theme::TEXT_XS))
        .text_color(theme::text_muted())
        .child(kind_name(kind).1)
}

impl PermissionsView {
    pub(crate) fn new(app: ViewApp, channel: ChannelId, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            // The people's names come with the sidebar's changes.
            if changed.intersects(Changed::ADMIN | Changed::ROSTER | Changed::SIDEBAR) {
                if this.targets(cx).is_empty() {
                    this.picking = None;
                }
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            channel,
            picking: None,
            picks_under: BoundsSlot::default(),
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        }
    }

    /// Whom an override can be added for. Nobody where that is not ours to do.
    fn targets(&self, cx: &gpui::App) -> Vec<OverwriteTarget> {
        self.app.read_model(cx, |m| {
            if m.can_manage_overwrites(&self.channel) {
                m.overwrite_targets(&self.channel)
            } else {
                Vec::new()
            }
        })
    }

    fn edit(&mut self, target: &OverwriteTarget, cx: &mut Context<Self>) {
        self.picking = None;
        let action = AdminAction::EditOverwrite {
            channel: self.channel.clone(),
            kind: target.kind,
            id: target.id.clone(),
        };
        act(&self.app, action, cx);
        cx.notify();
    }

    // ── The rows ───────────────────────────────────────────────────────────

    fn render_row(&self, row: OverwriteTarget, cx: &mut Context<Self>) -> AnyElement {
        let id = format!("{}-{}", kind_name(row.kind).0, row.id);
        let selector = format!("overwrite-{id}");
        let edits = cx.weak_entity();
        let (app, channel, target) = (self.app.clone(), self.channel.clone(), row.clone());
        let removes = AdminAsk::RemoveOverwrite {
            channel,
            kind: row.kind,
            id: row.id.clone(),
        };
        div()
            .debug_selector(move || selector)
            .w_full()
            .min_h(px(38.0))
            .px(px(8.0))
            .py(px(4.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(theme::hairline())
            .bg(theme::surface())
            .child(div().min_w_0().truncate().child(emoji_text(row.name)))
            .child(kind_sign(row.kind))
            .child(div().flex_1())
            .when(row.can_edit, |el| {
                el.child(
                    quiet_button(
                        format!("edit-overwrite-{id}"),
                        Icon::Pencil,
                        15.0,
                        false,
                        None,
                        move |_, cx| {
                            let _ = edits.update(cx, |this, cx| this.edit(&target, cx));
                        },
                    )
                    .pylon_tooltip("Edit"),
                )
                .child(
                    quiet_button(
                        format!("remove-overwrite-{id}"),
                        Icon::Trash,
                        15.0,
                        true,
                        None,
                        move |_, cx| act(&app, AdminAction::Ask(removes.clone()), cx),
                    )
                    .pylon_tooltip("Remove"),
                )
            })
            .into_any_element()
    }

    // ── "Add override…" ────────────────────────────────────────────────────

    fn render_adder(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let field = div()
            .id("add-override")
            .debug_selector(|| "add-override".to_owned())
            .relative()
            .self_start()
            .h(px(30.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(if self.picking.is_some() {
                theme::focus_ring()
            } else {
                theme::hairline()
            })
            .hover(|s| s.border_color(theme::border_light()))
            .bg(theme::well())
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| {
                this.picking = Some(None);
                this.scroll = ScrollHandle::new();
                window.focus(&this.focus, cx);
                cx.notify();
            }))
            .child(measure(&self.picks_under))
            .child("Add override…")
            .child(Icon::ChevronDown.render(px(14.0), theme::text_2()));
        let list = self.picking.map(|lit| self.render_list(lit, window, cx));
        div()
            .mt(px(6.0))
            .flex()
            .child(field)
            .children(list)
            .into_any_element()
    }

    fn render_list(
        &self,
        lit: Option<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = |words: &'static str| {
            div()
                .flex_none()
                .px(px(6.0))
                .py(px(4.0))
                .child(heading(words))
                .into_any_element()
        };
        let mut lines = Vec::new();
        let mut last = None;
        for (at, target) in self.targets(cx).into_iter().enumerate() {
            if last != Some(target.kind) {
                last = Some(target.kind);
                lines.push(title(match target.kind {
                    OverwriteKind::Role => "Roles",
                    OverwriteKind::User => "Users",
                }));
            }
            let id = format!("override-{}-{}", kind_name(target.kind).0, target.id);
            let (picks, name) = (cx.weak_entity(), target.name.clone());
            let line = menu_line(id, lit == Some(at), move |_, cx| {
                let _ = picks.update(cx, |this, cx| this.edit(&target, cx));
            });
            let name = div().min_w_0().truncate().child(emoji_text(name));
            lines.push(line.child(name).into_any_element());
        }
        let panel = div()
            .id("override-list")
            .debug_selector(|| "override-list".to_owned())
            .track_focus(&self.focus)
            .w(px(LIST_WIDTH))
            .max_h(px(300.0))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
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
            .on_key_down(cx.listener(Self::on_key))
            .children(lines);
        let panel = appears(panel, "override-list-appears", MENU, Moves::Overlays);
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            cx.stop_propagation();
            this.picking = None;
            cx.notify();
        };
        let whole = window.viewport_size();
        let backdrop = div()
            .w(whole.width)
            .h(whole.height)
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
                    .attach(self.picks_under.get(), Anchor::BottomLeft)
                    .offset(point(px(0.0), px(4.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(panel),
            );
        deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
            .with_priority(25)
            .into_any_element()
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(lit) = self.picking else { return };
        let targets = self.targets(cx);
        let last = targets.len().saturating_sub(1);
        let to = match event.keystroke.key.as_str() {
            "escape" => {
                self.picking = None;
                cx.stop_propagation();
                return cx.notify();
            }
            "enter" => {
                cx.stop_propagation();
                if let Some(target) = lit.and_then(|at| targets.get(at)) {
                    self.edit(target, cx);
                }
                return;
            }
            "down" => lit.map_or(0, |at| if at >= last { 0 } else { at + 1 }),
            "up" => lit.map_or(last, |at| if at == 0 { last } else { at - 1 }),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        self.picking = Some(Some(to));
        // The titles above it are lines of the list too.
        let titles = usize::from(targets[0].kind == OverwriteKind::Role)
            + usize::from(targets[to].kind == OverwriteKind::User);
        self.scroll.scroll_to_item(to + titles);
        cx.notify();
    }

    // ── The editor ─────────────────────────────────────────────────────────

    fn render_right(&self, n: usize, row: RightRow) -> AnyElement {
        let RightRow {
            right,
            label,
            purpose,
            state,
            can_change,
        } = row;
        let segments = STATES.into_iter().enumerate().map(|(at, segment)| {
            let (of, name, icon, title) = segment;
            let on = state == of;
            let (ground, color) = match of {
                RightState::Deny if on => (theme::danger(), theme::on_primary()),
                RightState::Allow if on => (theme::success(), theme::on_primary()),
                RightState::Inherit if on => (theme::well(), theme::text()),
                _ => (theme::surface(), theme::text_3()),
            };
            let id = format!("right-{n}-{name}");
            let (selector, group) = (id.clone(), SharedString::from(id.clone()));
            let app = self.app.clone();
            div()
                .id(gpui::ElementId::Name(id.into()))
                .debug_selector(move || selector)
                .group(group.clone())
                .w(px(SEGMENT_WIDTH))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(ground)
                // What is drawn in the frame is cut off square: the ends keep its round corners.
                .when(at == 0, |el| el.rounded_l(px(theme::RADIUS_MD - 1.0)))
                .when(at == 2, |el| el.rounded_r(px(theme::RADIUS_MD - 1.0)))
                .when(at > 0, |el| el.border_l_1().border_color(theme::hairline()))
                .pylon_tooltip(title)
                .when(can_change, |el| {
                    el.cursor_pointer().on_click(move |_, _, cx| {
                        set_right(&app, right, of, cx);
                    })
                })
                .child(icon.render(px(15.0), color).when(can_change && !on, |el| {
                    el.group_hover(group, |s| s.text_color(theme::text()))
                }))
        });
        let selector = format!("right-{n}");
        div()
            .debug_selector(move || selector)
            .w_full()
            .py(px(4.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .when(!can_change, |el| el.opacity(0.5))
            .child(
                div()
                    .id(("right-label", n))
                    .min_w_0()
                    .truncate()
                    .pylon_tooltip(purpose)
                    .child(label),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(25.0))
                    .flex()
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(theme::hairline())
                    .children(segments),
            )
            .into_any_element()
    }

    fn render_editor(&self, kind: OverwriteKind, name: String, rows: Vec<RightRow>) -> Div {
        let (cancels, saves) = (self.app.clone(), self.app.clone());
        let rows = rows.into_iter().enumerate();
        div()
            .debug_selector(|| "overwrite-editor".to_owned())
            .w_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .mb(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div().min_w_0().flex().gap(px(4.0)).child("Editing").child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(emoji_text(name)),
                        ),
                    )
                    .child(kind_sign(kind)),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(rows.map(|(n, row)| self.render_right(n, row))),
            )
            .child(
                div()
                    .w_full()
                    .mt(px(12.0))
                    .flex()
                    .justify_end()
                    .gap(px(8.0))
                    .child(named(
                        "overwrite-cancel",
                        Button::new("overwrite-cancel-button", "Cancel")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                act(&cancels, AdminAction::CloseOverwrite, cx);
                            }),
                    ))
                    .child(named(
                        "overwrite-save",
                        Button::new("overwrite-save-button", "Save")
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                act(&saves, AdminAction::SaveOverwrite, cx);
                            }),
                    )),
            )
    }
}

fn set_right(app: &ViewApp, right: Permissions, state: RightState, cx: &mut gpui::App) {
    act(app, AdminAction::SetRight { right, state }, cx);
}

impl Render for PermissionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (editor, rows) = self.app.read_model(cx, |m| {
            let editor = m.admin.overwrite_editor.as_ref();
            let editor = editor.filter(|editor| editor.channel == self.channel);
            let editor = editor.map(|editor| {
                let (kind, id) = (editor.overwrite.kind, &editor.overwrite.id);
                (kind, m.target_name(kind, id), m.right_rows())
            });
            (editor, m.overwrite_rows(&self.channel))
        });
        let part = section()
            .debug_selector(|| "permissions".to_owned())
            .child(heading("Permissions"));
        if let Some((kind, name, rights)) = editor {
            return part.child(self.render_editor(kind, name, rights));
        }
        let none = rows.is_empty();
        let rows: Vec<_> = rows
            .into_iter()
            .map(|row| self.render_row(row, cx))
            .collect();
        let can_add = !self.targets(cx).is_empty();
        part.when(none, |el| {
            el.child(
                placeholder("No permission overrides.")
                    .debug_selector(|| "no-overwrites".to_owned()),
            )
        })
        .when(!none, |el| {
            el.child(div().w_full().flex().flex_col().gap(px(4.0)).children(rows))
        })
        .when(can_add, |el| el.child(self.render_adder(window, cx)))
    }
}
