// The server's settings: who may register, and the invites with the ways to make one.
//
// Reads `m.admin.registration`, `m.invite_rows()`, `m.server_settings_busy()` and what our rights leave
// of the two parts. Sends `Ask(SetRegistration | CreateInvite | RevokeInvite)`, `CreateInvite` with what
// is typed, and `Ask(Settings | Invites)` to load again after a failure. A code goes nowhere but to the
// screen and the clipboard.

use gpui::{AnyElement, Context, Div, Entity, Window, div, prelude::*, px, svg};
use pylon_chat_api::{AdminAsk, RegistrationMode};
use pylon_client_state::{
    Changed,
    admin::{
        AdminAction, InviteRow, InviteStatus, Loaded,
        words::{
            INVITE_CODE_COPIED, INVITE_LENGTH_DEFAULT, INVITE_LENGTHS, INVITE_LINK_COPIED,
            INVITE_PRESETS, REGISTRATION_MODES,
        },
    },
};
use pylon_ui::{
    Icon, code_font, emoji_text, theme,
    widgets::{PylonTooltipExt, Select, SelectModel, SelectOption, TextInput},
};

use super::{Scrolled, act, button, failed, heading, icon_button, nothing, page};
use crate::views::{attachment_inline::attachments::calls, connection::ViewApp, profile::named};

/// Tabler's ticket.
const TICKET: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 5l0 2M15 11l0 2M15 17l0 2M5 5h14a2 2 0 0 1 2 2v3a2 2 0 0 0 0 4v3a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-3a2 2 0 0 0 0 -4v-3a2 2 0 0 1 2 -2"/></svg>"#;

/// As high as the fields beside it.
const FIELD_HEIGHT: f32 = 34.0;

pub(crate) struct ServerSettingsView {
    app: ViewApp,
    label: Entity<TextInput>,
    length: Entity<Select>,
    uses: Entity<TextInput>,
    scrolled: Scrolled,
}

impl ServerSettingsView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::ADMIN | Changed::ROSTER) {
                cx.notify();
            }
        })
        .detach();
        let options = INVITE_LENGTHS
            .iter()
            .map(|(label, ms)| SelectOption::new(ms.to_string(), *label))
            .collect();
        let model = SelectModel::new(options, Some(INVITE_LENGTH_DEFAULT.to_string()));
        Self {
            app,
            label: Self::field("Label (optional)", cx),
            length: cx.new(|cx| Select::new(model, cx)),
            uses: Self::field("Max uses", cx),
            scrolled: Scrolled::default(),
        }
    }

    fn field(placeholder: &'static str, cx: &mut Context<Self>) -> Entity<TextInput> {
        let submitted = cx.weak_entity();
        cx.new(|cx| {
            TextInput::new(cx)
                .placeholder(placeholder)
                .on_submit(move |_, window, cx| {
                    let submitted = submitted.clone();
                    // The field is in the middle of its own key.
                    window.defer(cx, move |_, cx| {
                        let _ = submitted.update(cx, |this, cx| this.create(cx));
                    });
                })
        })
    }

    /// An invite as the fields say.
    fn create(&mut self, cx: &mut Context<Self>) {
        if self.app.read_model(cx, |m| m.server_settings_busy()) {
            return;
        }
        let length = self.length.read(cx).selected_id();
        let action = AdminAction::CreateInvite {
            label: self.label.read(cx).text().to_owned(),
            expires_in_ms: length
                .and_then(|ms| ms.parse().ok())
                .unwrap_or(INVITE_LENGTH_DEFAULT),
            max_uses: self.uses.read(cx).text().to_owned(),
        };
        act(&self.app, action, cx);
    }

    fn part(title: &str) -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                heading(title)
                    .mx(px(8.0))
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_3()),
            )
    }

    fn render_registration(&self, held: &Loaded<RegistrationMode>, busy: bool) -> AnyElement {
        if let (None, Some(error)) = (held.value, &held.error) {
            let app = self.app.clone();
            return Self::part("Registration")
                .child(failed(
                    "registration-error",
                    format!("Failed to load server settings: {error}"),
                    held.loading,
                    move |_, cx| act(&app, AdminAction::Ask(AdminAsk::Settings), cx),
                ))
                .into_any_element();
        }
        let enabled = held.value.is_some() && !busy;
        let modes = REGISTRATION_MODES.map(|(mode, label, line)| {
            let name = match mode {
                RegistrationMode::Open => "registration-open",
                RegistrationMode::Invite => "registration-invite",
            };
            let chosen = held.value == Some(mode);
            let app = self.app.clone();
            let ring = div()
                .mt(px(2.0))
                .size(px(16.0))
                .flex_none()
                .rounded_full()
                .border_2()
                .border_color(if chosen {
                    theme::primary()
                } else {
                    theme::text_3()
                })
                .flex()
                .items_center()
                .justify_center()
                .when(chosen, |el| {
                    el.child(
                        div()
                            .debug_selector(move || format!("{name}-chosen"))
                            .size(px(8.0))
                            .rounded_full()
                            .bg(theme::primary()),
                    )
                });
            div()
                .id(name)
                .debug_selector(move || name.to_owned())
                .w_full()
                .px(px(8.0))
                .py(px(9.0))
                .flex()
                .items_start()
                .gap(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_MD))
                .map(|el| {
                    if enabled {
                        el.cursor_pointer()
                            .hover(|s| s.bg(theme::row_hover()))
                            .when(!chosen, |el| {
                                el.on_click(move |_, _, cx| {
                                    let ask = AdminAsk::SetRegistration(mode);
                                    act(&app, AdminAction::Ask(ask), cx);
                                })
                            })
                    } else {
                        el.opacity(0.5)
                    }
                })
                .child(ring)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_size(px(theme::TEXT_MD)).child(label))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_BASE))
                                .text_color(theme::text_2())
                                .child(line),
                        ),
                )
        });
        Self::part("Registration")
            .child(div().w_full().flex().flex_col().children(modes))
            .into_any_element()
    }

    fn render_makers(&self, busy: bool, cx: &mut Context<Self>) -> [Div; 2] {
        let line = || {
            div()
                .w_full()
                .px(px(8.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(theme::SPACE_2))
        };
        let presets = (0..).zip(INVITE_PRESETS);
        let presets = presets.map(|(n, (label, expires_in_ms, max_uses))| {
            let app = self.app.clone();
            button(
                format!("invite-preset-{n}"),
                Some(Icon::Plus),
                label,
                !busy,
                move |_, cx| {
                    let ask = AdminAsk::CreateInvite {
                        label: None,
                        expires_in_ms,
                        max_uses,
                    };
                    act(&app, AdminAction::Ask(ask), cx);
                },
            )
        });
        let create = cx.weak_entity();
        [
            line().children(presets),
            line()
                .child(
                    named("invite-label", self.label.clone())
                        .flex_1()
                        .min_w(px(120.0)),
                )
                .child(named("invite-length", self.length.clone()).w(px(124.0)))
                .child(named("invite-uses", self.uses.clone()).w(px(96.0)))
                .child(
                    button(
                        "invite-create".into(),
                        Some(Icon::Plus),
                        "Create",
                        !busy,
                        move |_, cx| {
                            let _ = create.update(cx, |this, cx| this.create(cx));
                        },
                    )
                    .h(px(FIELD_HEIGHT)),
                ),
        ]
    }

    fn render_invite(&self, row: InviteRow, cx: &mut Context<Self>) -> AnyElement {
        let link = self.app.read_model(cx, |m| m.link_of_invite(&row.code));
        let id = row.id.clone();
        let [copies_code, copies_link, revokes] = [(); 3].map(|()| self.app.clone());
        let (code, selector) = (row.code.clone(), format!("invite-{id}"));
        let revocable = row.status != InviteStatus::Revoked && !row.revoking;
        let has_link = link.is_some();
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
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .text_size(px(theme::TEXT_MD))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w_full()
                                    .font(code_font(cx))
                                    .truncate()
                                    .child(row.code),
                            )
                            .children(row.label.map(|label| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme::text_2())
                                    .child(emoji_text(format!("\u{a0}· {label}")))
                            })),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::TEXT_BASE))
                            .text_color(theme::text_2())
                            .child(emoji_text(row.line)),
                    ),
            )
            .child(
                icon_button(
                    format!("copy-code-{id}"),
                    Icon::Copy,
                    false,
                    true,
                    move |_, cx| {
                        calls::copy_text(&copies_code, code.clone(), Some(INVITE_CODE_COPIED), cx);
                    },
                )
                .pylon_tooltip("Copy code"),
            )
            .child(
                icon_button(
                    format!("copy-link-{id}"),
                    Icon::Link,
                    false,
                    has_link,
                    move |_, cx| {
                        if let Some(link) = link.clone() {
                            calls::copy_text(&copies_link, link, Some(INVITE_LINK_COPIED), cx);
                        }
                    },
                )
                .pylon_tooltip("Copy link"),
            )
            .child(
                icon_button(
                    format!("revoke-{id}"),
                    Icon::Trash,
                    true,
                    revocable,
                    move |_, cx| {
                        let ask = AdminAsk::RevokeInvite(id.clone());
                        act(&revokes, AdminAction::Ask(ask), cx);
                    },
                )
                .pylon_tooltip("Revoke"),
            )
            .into_any_element()
    }

    fn render_invites(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let (rows, error, loading, known) = self.app.read_model(cx, |m| {
            let invites = &m.admin.invites;
            let known = invites.value.is_some();
            (
                m.invite_rows(),
                invites.error.clone(),
                invites.loading,
                known,
            )
        });
        let list = if !rows.is_empty() {
            let rows = rows.into_iter().map(|row| self.render_invite(row, cx));
            div().w_full().children(rows.collect::<Vec<_>>())
        } else if let Some(error) = error {
            let app = self.app.clone();
            failed(
                "invites-error",
                format!("Failed to load invites: {error}"),
                loading,
                move |_, cx| act(&app, AdminAction::Ask(AdminAsk::Invites), cx),
            )
        } else if known {
            let ticket = svg().data(TICKET.as_bytes()).size(px(22.0));
            div()
                .w_full()
                .child(
                    div()
                        .w_full()
                        .pt(px(24.0))
                        .flex()
                        .justify_center()
                        .child(ticket.text_color(theme::text_2())),
                )
                .child(nothing("invites-none", None, "No invites yet").pt(px(theme::SPACE_2)))
        } else {
            nothing("invites-loading", None, "Loading…")
        };
        Self::part("Invites")
            .children(self.render_makers(busy, cx))
            .child(list)
            .into_any_element()
    }
}

impl Render for ServerSettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (registration, invites, busy) = self.app.read_model(cx, |m| {
            let registration = m.can_set_registration();
            (
                registration.then(|| m.admin.registration.clone()),
                m.can_invite(),
                m.server_settings_busy(),
            )
        });
        let content = div()
            .w_full()
            .px(px(14.0))
            .pt(px(12.0))
            .pb(px(16.0))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .children(registration.map(|held| self.render_registration(&held, busy)))
            .when(invites, |el| el.child(self.render_invites(busy, cx)));
        let scrolled: fn(&mut Self) -> &mut Scrolled = |view| &mut view.scrolled;
        page("server-settings", &self.scrolled, scrolled, content, cx)
    }
}
