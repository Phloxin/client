// Sign-in form view subscribed to `Changed::SIGN_IN`.
//
// Handles initial field focus, masked password with hold-to-reveal eye button, inline refusal
// errors keeping the password selected, post-session-end and `--after-crashes` reason banners
// with the log folder path, crash-resume "Signing in again…" without fields, and Audio settings.

use gpui::{
    Context, CursorStyle, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Window, div, prelude::*, px,
};
use pylon_call_api::{AccountState, Secret, SignInError};
use pylon_client_state::{
    Action, Changed, SettingsTab,
    text::{sign_in_button_label, sign_in_error_text},
};
use pylon_ui::{
    Icon, icon, theme,
    widgets::{Button, ButtonSize, ButtonVariant, PylonTooltipExt, TextInput},
};

use crate::app::ClientApp;
use crate::views::connection::ViewApp;

pub struct SignInView {
    app: ViewApp,
    server_input: Entity<TextInput>,
    user_input: Entity<TextInput>,
    password_input: Entity<TextInput>,
    submit_focus: FocusHandle,
    settings_focus: FocusHandle,
    revealing_password: bool,
    seeded_from_settings: bool,
    last_account: AccountState,
    pending_select_password: bool,
}

impl SignInView {
    pub fn new(app: Entity<ClientApp>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_view_app(ViewApp::live(app), window, cx)
    }

    pub(crate) fn with_view_app(app: ViewApp, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (initial_server, initial_user, initial_account) = app.read_model(cx, |m| {
            (
                m.core.settings.interface.server.clone(),
                m.core.settings.interface.user.clone(),
                m.core.account.clone(),
            )
        });

        let view_weak_srv_change = cx.weak_entity();
        let view_weak_srv_submit = cx.weak_entity();
        let server_input = cx.new(|cx| {
            let mut input = TextInput::new(cx)
                .placeholder("pylon.example.com:8443")
                .on_change(move |_, _, cx| {
                    let _ = view_weak_srv_change.update(cx, |_, cx| cx.notify());
                })
                .on_submit(move |text, window, cx| {
                    let text = text.to_string();
                    let _ = view_weak_srv_submit.update(cx, |view, cx| {
                        view.on_field_enter(FieldKind::Server, &text, window, cx);
                    });
                });
            if !initial_server.is_empty() {
                input.set_text(initial_server.clone(), cx);
            }
            input
        });

        let view_weak_usr_change = cx.weak_entity();
        let view_weak_usr_submit = cx.weak_entity();
        let user_input = cx.new(|cx| {
            let mut input = TextInput::new(cx)
                .placeholder("username")
                .on_change(move |_, _, cx| {
                    let _ = view_weak_usr_change.update(cx, |_, cx| cx.notify());
                })
                .on_submit(move |text, window, cx| {
                    let text = text.to_string();
                    let _ = view_weak_usr_submit.update(cx, |view, cx| {
                        view.on_field_enter(FieldKind::User, &text, window, cx);
                    });
                });
            if !initial_user.is_empty() {
                input.set_text(initial_user.clone(), cx);
            }
            input
        });

        let view_weak_pw_change = cx.weak_entity();
        let view_weak_pw_submit = cx.weak_entity();
        let password_input = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("password")
                .masked(true)
                .trailing_pad(36.0)
                .on_change(move |_, _, cx| {
                    let _ = view_weak_pw_change.update(cx, |_, cx| cx.notify());
                })
                .on_submit(move |text, window, cx| {
                    let text = text.to_string();
                    let _ = view_weak_pw_submit.update(cx, |view, cx| {
                        view.on_field_enter(FieldKind::Password, &text, window, cx);
                    });
                })
        });

        // Initial focus: Server on first start, Password when server and user are remembered.
        let initial_focus = if initial_server.is_empty() {
            server_input.read(cx).focus_handle.clone()
        } else if initial_user.is_empty() {
            user_input.read(cx).focus_handle.clone()
        } else {
            password_input.read(cx).focus_handle.clone()
        };
        window.focus(&initial_focus, cx);

        app.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SIGN_IN | Changed::BANNER) {
                let (srv, usr, next_account) = this.app.read_model(cx, |m| {
                    (
                        m.core.settings.interface.server.clone(),
                        m.core.settings.interface.user.clone(),
                        m.core.account.clone(),
                    )
                });
                if !this.seeded_from_settings {
                    if !srv.is_empty() && this.server_input.read(cx).text().is_empty() {
                        this.server_input
                            .update(cx, |inp, cx| inp.set_text(srv.clone(), cx));
                    }
                    if !usr.is_empty() && this.user_input.read(cx).text().is_empty() {
                        this.user_input
                            .update(cx, |inp, cx| inp.set_text(usr.clone(), cx));
                    }
                    if !srv.is_empty() || !usr.is_empty() {
                        this.seeded_from_settings = true;
                    }
                }
                // Keep the password selected when a sign-in attempt is refused.
                if let AccountState::SignedOut(Some(ref err)) = next_account
                    && is_inline_refusal(err)
                    && this.last_account != next_account
                    && !this.password_input.read(cx).text().is_empty()
                {
                    this.pending_select_password = true;
                }
                this.last_account = next_account;
                cx.notify();
            }
        })
        .detach();

        Self {
            app,
            server_input,
            user_input,
            password_input,
            submit_focus: cx.focus_handle(),
            settings_focus: cx.focus_handle(),
            revealing_password: false,
            seeded_from_settings: !initial_server.is_empty() || !initial_user.is_empty(),
            last_account: initial_account,
            pending_select_password: false,
        }
    }

    fn on_field_enter(
        &mut self,
        field: FieldKind,
        submitted_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Avoid reading the TextInput entity currently invoking `on_submit` (it is already
        // mutably borrowed by GPUI during its submit handler).
        let (server, user, password) = match field {
            FieldKind::Server => (
                submitted_text.trim().to_string(),
                self.user_input.read(cx).text().trim().to_string(),
                self.password_input.read(cx).text().to_string(),
            ),
            FieldKind::User => (
                self.server_input.read(cx).text().trim().to_string(),
                submitted_text.trim().to_string(),
                self.password_input.read(cx).text().to_string(),
            ),
            FieldKind::Password => (
                self.server_input.read(cx).text().trim().to_string(),
                self.user_input.read(cx).text().trim().to_string(),
                submitted_text.to_string(),
            ),
        };

        if !server.is_empty() && !user.is_empty() && !password.is_empty() {
            self.submit_values(
                server,
                user,
                password,
                !matches!(field, FieldKind::Password),
                cx,
            );
            return;
        }
        match field {
            FieldKind::Server => {
                let target = if user.is_empty() {
                    self.user_input.read(cx).focus_handle.clone()
                } else {
                    self.password_input.read(cx).focus_handle.clone()
                };
                window.focus(&target, cx);
            }
            FieldKind::User => {
                let target = self.password_input.read(cx).focus_handle.clone();
                window.focus(&target, cx);
            }
            FieldKind::Password => {}
        }
    }

    fn set_reveal(&mut self, reveal: bool, cx: &mut Context<Self>) {
        if self.revealing_password != reveal {
            self.revealing_password = reveal;
            self.password_input
                .update(cx, |inp, cx| inp.set_masked(!reveal, cx));
            cx.notify();
        }
    }

    fn cycle_tab_focus(
        &self,
        reverse: bool,
        can_submit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut ring = vec![
            self.server_input.read(cx).focus_handle.clone(),
            self.user_input.read(cx).focus_handle.clone(),
            self.password_input.read(cx).focus_handle.clone(),
        ];
        if can_submit {
            ring.push(self.submit_focus.clone());
        }
        ring.push(self.settings_focus.clone());

        let cur = ring.iter().position(|fh| fh.is_focused(window));
        let next_idx = match cur {
            Some(i) if reverse => (i + ring.len() - 1) % ring.len(),
            Some(i) => (i + 1) % ring.len(),
            None if reverse => ring.len() - 1,
            None => 0,
        };
        window.focus(&ring[next_idx], cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let server = self.server_input.read(cx).text().trim().to_string();
        let user = self.user_input.read(cx).text().trim().to_string();
        let password = self.password_input.read(cx).text().to_string();
        self.submit_values(server, user, password, true, cx);
    }

    fn submit_values(
        &mut self,
        server: String,
        user: String,
        password: String,
        mask_now: bool,
        cx: &mut Context<Self>,
    ) {
        if server.is_empty() || user.is_empty() || password.is_empty() {
            return;
        }
        if mask_now {
            self.set_reveal(false, cx);
        } else {
            self.revealing_password = false;
        }
        self.app.act(
            Action::SignIn {
                server,
                user,
                password: Secret::new(password),
            },
            cx,
        );
    }
}

#[derive(Clone, Copy)]
enum FieldKind {
    Server,
    User,
    Password,
}

fn is_inline_refusal(err: &SignInError) -> bool {
    matches!(
        err,
        SignInError::WrongPassword
            | SignInError::BadServer(_)
            | SignInError::RateLimited
            | SignInError::Other(_)
    )
}

fn is_session_end_error(err: &SignInError) -> bool {
    matches!(
        err,
        SignInError::SessionExpired
            | SignInError::Kicked(_)
            | SignInError::ReplacedElsewhere
            | SignInError::Banned(_)
            | SignInError::UpdateRequired(_)
    )
}

impl Render for SignInView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (account, saved_server, after_crashes, rejoined_after_crash, resuming_session) =
            self.app.read_model(cx, |m| {
                (
                    m.core.account.clone(),
                    m.core.settings.interface.server.clone(),
                    m.host.start.after_crashes.clone(),
                    m.host.start.rejoined_after_crash,
                    m.host.start.resuming_session,
                )
            });

        let signing_in = matches!(account, AccountState::SigningIn);
        let crash_resuming = signing_in && (rejoined_after_crash || resuming_session);

        // Keep input disabled state synchronized with SigningIn.
        if self.server_input.read(cx).model.disabled != signing_in {
            self.server_input
                .update(cx, |inp, cx| inp.set_disabled(signing_in, cx));
        }
        if self.user_input.read(cx).model.disabled != signing_in {
            self.user_input
                .update(cx, |inp, cx| inp.set_disabled(signing_in, cx));
        }
        if self.password_input.read(cx).model.disabled != signing_in {
            self.password_input
                .update(cx, |inp, cx| inp.set_disabled(signing_in, cx));
        }
        if signing_in && self.revealing_password {
            self.revealing_password = false;
            self.password_input
                .update(cx, |inp, cx| inp.set_masked(true, cx));
        }

        // Select password text after a refusal so the user can retype immediately.
        if self.pending_select_password {
            self.pending_select_password = false;
            self.password_input.update(cx, |inp, cx| {
                inp.model.select_all();
                cx.notify();
            });
            let pw_focus = self.password_input.read(cx).focus_handle.clone();
            window.focus(&pw_focus, cx);
        }

        let typed_server = self.server_input.read(cx).text().trim().to_string();
        let display_server = if !typed_server.is_empty() {
            typed_server.as_str()
        } else {
            saved_server.as_str()
        };

        let session_end_banner = match &account {
            AccountState::SignedOut(Some(err)) if is_session_end_error(err) => {
                Some(sign_in_error_text(err, display_server))
            }
            _ => None,
        };
        let inline_error = match &account {
            AccountState::SignedOut(Some(err)) if is_inline_refusal(err) => {
                Some(sign_in_error_text(err, display_server))
            }
            _ => None,
        };

        let can_submit = !signing_in
            && !typed_server.is_empty()
            && !self.user_input.read(cx).text().trim().is_empty()
            && !self.password_input.read(cx).text().is_empty();
        let button_label = sign_in_button_label(&account);
        let log_dir_display = self.app.log_dir(cx).display().to_string();

        if crash_resuming {
            return div()
                .id("sign-in-crash-resume")
                .size_full()
                .bg(theme::background())
                .flex()
                .items_center()
                .justify_center()
                .p(px(theme::SPACE_5))
                .child(
                    div()
                        .w(px(380.0))
                        .p(px(theme::SPACE_5))
                        .rounded(px(theme::RADIUS_XL))
                        .bg(theme::canvas())
                        .border_1()
                        .border_color(theme::border())
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(theme::SPACE_3))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_XL))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::text())
                                .child("Pylon"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TEXT_BASE))
                                .text_color(theme::text_2())
                                .child("Signing in again…"),
                        ),
                )
                .into_any_element();
        }

        let app_settings = self.app.clone();
        let this = cx.entity().clone();
        let revealing = self.revealing_password;

        div()
            .id("sign-in-page")
            .size_full()
            .bg(theme::background())
            .flex()
            .items_center()
            .justify_center()
            .p(px(theme::SPACE_5))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "tab" {
                    cx.stop_propagation();
                    this.cycle_tab_focus(ev.keystroke.modifiers.shift, can_submit, window, cx);
                }
            }))
            .child(
                div()
                    .w(px(400.0))
                    .overflow_hidden()
                    .rounded(px(theme::RADIUS_XL))
                    .bg(theme::gradient_surface())
                    .border_1()
                    .border_color(theme::border_light())
                    .shadow(theme::floating_shadows())
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .p(px(theme::SPACE_5))
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_3))
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .text_size(px(theme::TEXT_XL))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::text())
                                    .child("Pylon"),
                            )
                            .when_some(after_crashes, |el, reason| {
                                el.child(
                                    div()
                                        .id("sign-in-after-crashes")
                                        .p(px(theme::SPACE_3))
                                        .rounded(px(theme::RADIUS_MD))
                                        .bg(theme::danger_tint())
                                        .border_1()
                                        .border_color(theme::danger())
                                        .flex()
                                        .flex_col()
                                        .gap(px(theme::SPACE_1))
                                        .child(
                                            div()
                                                .flex()
                                                .items_start()
                                                .gap(px(6.0))
                                                .child(div().pt(px(2.0)).flex_none().child(icon(
                                                    Icon::AlertTriangle,
                                                    px(15.0),
                                                    theme::danger(),
                                                )))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .text_size(px(theme::TEXT_SM))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme::text())
                                                        .child(reason),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_size(px(theme::TEXT_XS))
                                                .text_color(theme::text_2())
                                                .child(format!("Logs: {log_dir_display}")),
                                        ),
                                )
                            })
                            .when_some(session_end_banner, |el, reason| {
                                el.child(
                                    div()
                                        .id("sign-in-session-ended")
                                        .p(px(theme::SPACE_3))
                                        .rounded(px(theme::RADIUS_MD))
                                        .bg(theme::danger_tint())
                                        .border_1()
                                        .border_color(theme::danger())
                                        .flex()
                                        .items_start()
                                        .gap(px(6.0))
                                        .child(div().pt(px(2.0)).flex_none().child(icon(
                                            Icon::AlertTriangle,
                                            px(15.0),
                                            theme::danger(),
                                        )))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .text_size(px(theme::TEXT_SM))
                                                .text_color(theme::text())
                                                .child(reason),
                                        ),
                                )
                            })
                            .child(field_row(
                                "Server",
                                self.server_input.clone().into_any_element(),
                            ))
                            .child(field_row(
                                "User",
                                self.user_input.clone().into_any_element(),
                            ))
                            .child(field_row(
                                "Password",
                                div()
                                    .relative()
                                    .w_full()
                                    .child(self.password_input.clone())
                                    .child(
                                        div()
                                            .id("sign-in-reveal-password")
                                            .absolute()
                                            .right(px(4.0))
                                            .top(px(3.0))
                                            .size(px(28.0))
                                            .rounded(px(theme::RADIUS_SM))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor(if signing_in {
                                                CursorStyle::Arrow
                                            } else {
                                                CursorStyle::PointingHand
                                            })
                                            .pylon_tooltip("Hold to reveal password")
                                            .when(!signing_in, |el| {
                                                el.hover(|s| s.bg(theme::row_hover()))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            |this, _: &MouseDownEvent, _, cx| {
                                                                cx.stop_propagation();
                                                                this.set_reveal(true, cx);
                                                            },
                                                        ),
                                                    )
                                                    .on_mouse_up(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            |this, _: &MouseUpEvent, _, cx| {
                                                                this.set_reveal(false, cx);
                                                            },
                                                        ),
                                                    )
                                                    .on_mouse_up_out(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            |this, _: &MouseUpEvent, _, cx| {
                                                                this.set_reveal(false, cx);
                                                            },
                                                        ),
                                                    )
                                            })
                                            .child(icon(
                                                if revealing { Icon::EyeOff } else { Icon::Eye },
                                                px(16.0),
                                                if signing_in {
                                                    theme::text_muted()
                                                } else if revealing {
                                                    theme::primary()
                                                } else {
                                                    theme::text_2()
                                                },
                                            )),
                                    )
                                    .into_any_element(),
                            ))
                            .when_some(inline_error, |el, msg| {
                                el.child(
                                    div()
                                        .id("sign-in-error-line")
                                        .flex()
                                        .items_start()
                                        .gap(px(6.0))
                                        .child(div().pt(px(2.0)).flex_none().child(icon(
                                            Icon::AlertTriangle,
                                            px(14.0),
                                            theme::danger(),
                                        )))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .text_size(px(theme::TEXT_SM))
                                                .text_color(theme::danger())
                                                .child(msg),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(theme::SPACE_5))
                            .py(px(theme::SPACE_3))
                            .bg(gpui::rgba(0x0a0d1066))
                            .border_t_1()
                            .border_color(theme::hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("sign-in-audio-settings", "Audio settings")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .focus_handle(self.settings_focus.clone())
                                    .on_click(move |_, cx| {
                                        app_settings
                                            .act(Action::OpenSettings(SettingsTab::Audio), cx);
                                    }),
                            )
                            .child(
                                Button::new("sign-in-submit", button_label)
                                    .variant(ButtonVariant::Primary)
                                    .size(ButtonSize::Md)
                                    .focus_handle(self.submit_focus.clone())
                                    .disabled(!can_submit)
                                    .on_click(move |_, cx| {
                                        this.update(cx, |view, cx| view.submit(cx));
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn field_row(label: &'static str, control: gpui::AnyElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_1))
        .child(
            div()
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_3())
                .child(label.to_ascii_uppercase()),
        )
        .child(control)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pylon_call_api::{AccountState, ClientCommand, ClientEvent, NativeSettings, SignInError};
    use pylon_client_state::{Action, HostChange, Page, SettingsTab, StartHost};

    use super::*;
    use crate::views::connection::test_store::TestAppStore;

    #[gpui::test]
    fn first_start_focuses_server_and_remembered_credentials_focus_password(
        cx: &mut gpui::TestAppContext,
    ) {
        let store1 = cx.new(|_| TestAppStore::new());
        let (view1, cx1) = cx.add_window_view(|window, cx| {
            SignInView::with_view_app(ViewApp::Test(store1.clone()), window, cx)
        });
        cx1.run_until_parked();
        cx1.update(|window, cx| {
            assert!(
                view1
                    .read(cx)
                    .server_input
                    .read(cx)
                    .focus_handle
                    .is_focused(window)
            );
        });

        let store2 = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store2.update(cx, |s, cx| {
                let mut settings = NativeSettings::default();
                settings.interface.server = "pylon.example:8443".into();
                settings.interface.user = "chris".into();
                s.event(ClientEvent::Settings(Arc::new(settings)), cx);
            });
        });
        let (view2, cx2) = cx.add_window_view(|window, cx| {
            SignInView::with_view_app(ViewApp::Test(store2.clone()), window, cx)
        });
        cx2.run_until_parked();
        cx2.update(|window, cx| {
            assert!(
                view2
                    .read(cx)
                    .password_input
                    .read(cx)
                    .focus_handle
                    .is_focused(window)
            );
        });
    }

    #[gpui::test]
    fn sign_in_submit_hold_to_reveal_refusal_selection_and_audio_settings(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(pylon_ui::widgets::register_key_bindings);

        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                let mut settings = NativeSettings::default();
                settings.interface.server = "pylon.example:8443".into();
                settings.interface.user = "chris".into();
                s.event(ClientEvent::Settings(Arc::new(settings)), cx);
            });
        });

        let (view, cx) = cx.add_window_view(|window, cx| {
            SignInView::with_view_app(ViewApp::Test(store.clone()), window, cx)
        });
        cx.run_until_parked();

        // Type password into the focused password field and verify hold-to-reveal masking.
        cx.simulate_input("s3cret");
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, cx| v.password_input.read(cx).model.masked));

        cx.update(|_, cx| {
            view.update(cx, |v, cx| v.set_reveal(true, cx));
        });
        assert!(!view.read_with(cx, |v, cx| v.password_input.read(cx).model.masked));

        cx.update(|_, cx| {
            view.update(cx, |v, cx| v.set_reveal(false, cx));
        });
        assert!(view.read_with(cx, |v, cx| v.password_input.read(cx).model.masked));

        // Pressing Enter submits SignIn with the typed credentials.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SignIn { server, user, password }
                        if server == "pylon.example:8443"
                            && user == "chris"
                            && password.expose() == "s3cret"
                )
            })
        }));

        // Transitioning through SigningIn -> WrongPassword disables during SigningIn and selects
        // the password text on refusal.
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.event(ClientEvent::Account(AccountState::SigningIn), cx);
            });
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, cx| {
            v.server_input.read(cx).model.disabled
                && v.user_input.read(cx).model.disabled
                && v.password_input.read(cx).model.disabled
        }));

        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.event(
                    ClientEvent::Account(AccountState::SignedOut(Some(SignInError::WrongPassword))),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |v, cx| {
            let pw = v.password_input.read(cx);
            !pw.model.disabled && pw.model.sel == (0..6)
        }));

        // BadServer updates button label to "Try again".
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.event(
                    ClientEvent::Account(AccountState::SignedOut(Some(SignInError::BadServer(
                        "pylon.example:8443".into(),
                    )))),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(
            store.read_with(cx, |s, _| sign_in_button_label(&s.model.core.account)),
            "Try again"
        );

        // Audio settings link opens settings without a session.
        cx.update(|window, cx| {
            let fh = view.read(cx).settings_focus.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.model.ui.page == Page::Settings
                && s.actions
                    .iter()
                    .any(|a| matches!(a, Action::OpenSettings(SettingsTab::Audio)))
        }));

        // Crash resume state (`rejoined_after_crash` + `SigningIn`) renders without fields.
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.act(Action::CloseSettings, cx);
                s.host(
                    HostChange::Start(StartHost {
                        rejoined_after_crash: true,
                        resuming_session: false,
                        after_crashes: None,
                    }),
                    cx,
                );
                s.event(ClientEvent::Account(AccountState::SigningIn), cx);
            });
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            matches!(s.model.core.account, AccountState::SigningIn)
                && s.model.host.start.rejoined_after_crash
        }));

        // Non-crash session resumption (`resuming_session` + `SigningIn`) also renders without fields.
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.event(ClientEvent::Account(AccountState::SignedOut(None)), cx);
                s.host(
                    HostChange::Start(StartHost {
                        rejoined_after_crash: false,
                        resuming_session: true,
                        after_crashes: None,
                    }),
                    cx,
                );
                s.event(ClientEvent::Account(AccountState::SigningIn), cx);
            });
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            matches!(s.model.core.account, AccountState::SigningIn)
                && !s.model.host.start.rejoined_after_crash
                && s.model.host.start.resuming_session
        }));
    }
}
