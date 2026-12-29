// Settings, Account: another password for the account we are signed in to.
//
// Mounted by the settings page (`settings/mod.rs`) while its tab is the chosen one, which is offered
// only while connected; made once and kept as long as the window, so what was typed is forgotten
// when the page is left.
//
// Sends `ServerAction::ChangePassword`, which checks what was typed; `m.chat.password_change` says
// how it went.

use gpui::{AnyElement, App, Context, Entity, FontWeight, Window, div, prelude::*, px};
use pylon_call_api::Secret;
use pylon_client_state::{Action, Page, ServerAction, SettingsTab, servers::PasswordChange};
use pylon_ui::{
    emoji_text, theme,
    widgets::{Button, ButtonVariant, TextInput},
};

use super::{SettingsBackend, section_card, stacked_row};
use crate::views::profile::named;

#[derive(Clone, Copy)]
enum Field {
    Current,
    New,
    Confirm,
}

const FIELDS: [(Field, &str, &str); 3] = [
    (
        Field::Current,
        "Current Password",
        "settings-password-current",
    ),
    (Field::New, "New Password", "settings-password-new"),
    (
        Field::Confirm,
        "Confirm New Password",
        "settings-password-confirm",
    ),
];

pub struct AccountTabView {
    backend: SettingsBackend,
    fields: [Entity<TextInput>; 3],
    /// A change was asked for since the page was opened: how it went is said.
    asked: bool,
}

impl AccountTabView {
    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        backend.subscribe(cx, |this, _, cx| this.follow_model(cx));
        let this = cx.weak_entity();
        let fields = FIELDS.map(|_| {
            let this = this.clone();
            cx.new(|cx| {
                TextInput::new(cx)
                    .masked(true)
                    // The input is still at work when it tells of Enter.
                    .on_submit(move |_, window, cx| {
                        let this = this.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.submit(cx));
                        });
                    })
            })
        });
        Self {
            backend,
            fields,
            asked: false,
        }
    }

    fn is_shown(&self, cx: &App) -> bool {
        let m = self.backend.model(cx);
        m.ui.page == Page::Settings
            && m.ui.settings_tab == SettingsTab::Account
            && m.server_host().is_some()
    }

    fn follow_model(&mut self, cx: &mut Context<Self>) {
        if !self.is_shown(cx) {
            self.asked = false;
            self.empty_fields(cx);
            return;
        }
        if self.asked && self.backend.model(cx).chat.password_change == PasswordChange::Done {
            self.empty_fields(cx);
        }
        cx.notify();
    }

    fn empty_fields(&self, cx: &mut Context<Self>) {
        for field in &self.fields {
            field.update(cx, |input, cx| {
                if !input.text().is_empty() {
                    input.set_text("", cx);
                    input.model.clear_undo_history();
                }
            });
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let typed =
            |field: Field| Secret::new(self.fields[field as usize].read(cx).text().to_owned());
        let action = ServerAction::ChangePassword {
            current: typed(Field::Current),
            password: typed(Field::New),
            confirm: typed(Field::Confirm),
        };
        self.asked = true;
        self.backend.act(Action::Servers(action), cx);
        cx.notify();
    }

    fn render_field(&self, field: usize) -> AnyElement {
        let (_, label, name) = FIELDS[field];
        let input = named(name, self.fields[field].clone()).max_w(px(320.0));
        stacked_row(label, None, false, input).into_any_element()
    }
}

impl Render for AccountTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.backend.model(cx);
        let name = m.login_name().to_owned();
        let how = if self.asked {
            m.chat.password_change.clone()
        } else {
            PasswordChange::Idle
        };
        let sending = how == PasswordChange::Sending;
        let this = cx.weak_entity();
        let button = Button::new(
            "settings-password-change",
            if sending {
                "Changing…"
            } else {
                "Change Password"
            },
        )
        .variant(ButtonVariant::Primary)
        .disabled(sending)
        .on_click(move |_, cx| {
            let _ = this.update(cx, |this, cx| this.submit(cx));
        });
        let said = match how {
            PasswordChange::Failed(why) => Some(("settings-password-error", why, theme::danger())),
            PasswordChange::Done => Some((
                "settings-password-done",
                "Your password was changed.".to_owned(),
                theme::success(),
            )),
            PasswordChange::Idle | PasswordChange::Sending => None,
        };
        let mut items: Vec<AnyElement> =
            (0..FIELDS.len()).map(|at| self.render_field(at)).collect();
        items.extend(said.map(|(name, text, color)| {
            div()
                .debug_selector(move || name.to_owned())
                .text_size(px(theme::TEXT_SM))
                .text_color(color)
                .child(text)
                .into_any_element()
        }));
        items.push(
            div()
                .flex()
                .child(named("settings-password-change", button))
                .into_any_element(),
        );
        let who = div()
            .flex()
            .flex_wrap()
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_3())
            .child("Signed in as\u{a0}")
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child(emoji_text(name)),
            )
            .child(". Changing your password signs out your other devices.");
        div()
            .debug_selector(|| "settings-page-account".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .child(who)
            .child(section_card("Password", items))
    }
}
