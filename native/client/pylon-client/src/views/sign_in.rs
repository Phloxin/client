// The server dialog (a new account, a saved login, a reset password, a changed bookmark) and the
// question for a password the system's keyring does not have.
//
// The model holds which form is open, what the server at the typed address said, whether a request
// is on its way and what is wrong. The fields' text is the dialog's own.

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, MouseButton, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use pylon_call_api::Secret;
use pylon_client_state::{
    Action, Changed, ServerAction,
    chat::desk::{BookmarkForm, invite_field},
    servers::ServerForm,
};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Modal, PylonTooltipExt, TextInput},
};

use crate::views::{connection::ViewApp, parts::even_tabs};

/// Everything there can be to fill in. Which of them a form shows is `fields_of`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Nickname,
    Host,
    Username,
    Code,
    Password,
    Confirm,
    Invite,
}

const FIELDS: [Field; 7] = [
    Field::Nickname,
    Field::Host,
    Field::Username,
    Field::Code,
    Field::Password,
    Field::Confirm,
    Field::Invite,
];

fn fields_of(form: &ServerForm) -> &'static [Field] {
    use Field::*;
    match form {
        ServerForm::Register => &[Nickname, Host, Username, Password, Confirm, Invite],
        ServerForm::Login | ServerForm::Edit(_) => &[Nickname, Host, Username, Password],
        ServerForm::Recover => &[Host, Username, Code, Password, Confirm],
    }
}

fn title_of(form: &ServerForm) -> &'static str {
    match form {
        ServerForm::Register => "Register New Server",
        ServerForm::Login => "Add Existing Login",
        ServerForm::Recover => "Reset Password",
        ServerForm::Edit(_) => "Edit Server Bookmark",
    }
}

fn button_of(form: &ServerForm) -> &'static str {
    match form {
        ServerForm::Register => "Register",
        ServerForm::Login => "Login",
        ServerForm::Recover => "Reset Password",
        ServerForm::Edit(_) => "Save Changes",
    }
}

/// The dialog's text fields and its modal, for as long as it is open.
struct Open {
    form: ServerForm,
    modal: Entity<Modal>,
    inputs: [Entity<TextInput>; FIELDS.len()],
    /// The answer whose name the nickname was filled from, once.
    named_from: Option<String>,
    masked: bool,
    submit_focus: FocusHandle,
    cancel_focus: FocusHandle,
    _left_address: Subscription,
}

impl Open {
    fn input(&self, field: Field) -> &Entity<TextInput> {
        &self.inputs[field as usize]
    }

    fn text(&self, field: Field, cx: &App) -> String {
        self.input(field).read(cx).text().to_owned()
    }

    fn secret(&self, field: Field, cx: &App) -> Secret {
        Secret::new(self.text(field, cx))
    }
}

pub struct ServerDialogView {
    app: ViewApp,
    open: Option<Open>,
    /// What had the focus before the dialog.
    back_to: Option<FocusHandle>,
    /// How many invites the fields have taken in.
    invites: u64,
}

impl ServerDialogView {
    pub(crate) fn new(app: ViewApp, window: &mut Window, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::BOOKMARKS) {
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            app,
            open: None,
            back_to: None,
            invites: 0,
        };
        this.sync(window, cx);
        this
    }

    fn servers(&self, action: ServerAction, cx: &mut App) {
        self.app.act(Action::Servers(action), cx);
    }

    /// Opens, changes or closes the dialog so that it shows what the model has.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let invites = self.app.read_model(cx, |m| m.chat.invites_opened);
        let invited = std::mem::replace(&mut self.invites, invites) != invites;
        let dialog = self.app.read_model(cx, |m| {
            let dialog = m.chat.server_dialog.as_ref()?;
            let saved = match &dialog.form {
                ServerForm::Edit(id) => m.chat.bookmarks.get(id).cloned(),
                _ => None,
            };
            let answer = dialog
                .probe
                .as_ref()
                .and_then(|probe| Some((probe.host.clone(), probe.answer.clone()??.name?)));
            Some((
                dialog.form.clone(),
                dialog.host.clone(),
                dialog.invite.clone(),
                saved,
                answer,
            ))
        });
        let Some((form, host, invite, saved, answer)) = dialog else {
            if let Some(open) = self.open.take() {
                open.modal.update(cx, |modal, cx| {
                    modal.close(false, window, cx);
                });
                if let Some(focus) = self.back_to.take() {
                    window.focus(&focus, cx);
                }
            }
            return;
        };

        if invited && let Some(open) = &self.open {
            if matches!(open.form, ServerForm::Edit(_)) {
                // The fields are a saved server's, and none of them is the invite's.
                open.modal.update(cx, |modal, cx| {
                    modal.close(false, window, cx);
                });
                self.open = None;
            } else {
                for (field, text) in [(Field::Host, &host), (Field::Invite, &invite)] {
                    open.input(field)
                        .update(cx, |input, cx| input.set_text(text, cx));
                }
            }
        }

        match &self.open {
            None => {
                self.back_to = self.back_to.take().or_else(|| window.focused(cx));
                let inputs = self.make_inputs(cx);
                let set = |field: Field, text: &str, cx: &mut Context<Self>| {
                    inputs[field as usize].update(cx, |input, cx| input.set_text(text, cx));
                };
                set(Field::Host, &host, cx);
                set(Field::Invite, &invite, cx);
                if let Some(saved) = &saved {
                    set(Field::Nickname, &saved.nickname, cx);
                    set(Field::Username, &saved.username, cx);
                }
                self.show_form(form, inputs, true, None, window, cx);
            }
            Some(open) if open.form != form => {
                // The other tab keeps what was typed.
                let (inputs, masked) = (open.inputs.clone(), open.masked);
                let named = open.named_from.clone();
                open.modal.update(cx, |modal, cx| {
                    modal.close(false, window, cx);
                });
                self.show_form(form, inputs, masked, named, window, cx);
            }
            Some(_) => {}
        }

        // The server's name for a bookmark that has none yet, once for each answer, so that a
        // nickname cleared afterwards stays cleared.
        if let (Some(open), Some((of, name))) = (&mut self.open, answer) {
            let typed = open.text(Field::Host, cx);
            if typed.trim() == of && open.named_from.as_ref() != Some(&of) {
                open.named_from = Some(of);
                if open.text(Field::Nickname, cx).trim().is_empty() {
                    open.input(Field::Nickname)
                        .update(cx, |input, cx| input.set_text(name, cx));
                }
            }
        }
    }

    fn make_inputs(&self, cx: &mut Context<Self>) -> [Entity<TextInput>; FIELDS.len()] {
        FIELDS.map(|field| {
            let (changed, submitted) = (cx.weak_entity(), cx.weak_entity());
            cx.new(|cx| {
                let secret = matches!(field, Field::Password | Field::Confirm);
                let input = TextInput::new(cx)
                    .masked(secret)
                    .on_change(move |text, window, cx| {
                        let changed = changed.clone();
                        let text = if field == Field::Invite { text } else { "" }.to_owned();
                        // The input is in the middle of its own change.
                        window.defer(cx, move |_, cx| {
                            let _ = changed.update(cx, |this, cx| this.typed(field, &text, cx));
                        });
                    })
                    .on_submit(move |_, window, cx| {
                        let submitted = submitted.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = submitted.update(cx, |this, cx| this.submit(cx));
                        });
                    });
                if field == Field::Password {
                    input.trailing_pad(38.0)
                } else {
                    input
                }
            })
        })
    }

    /// Puts up the modal of `form` around the fields.
    fn show_form(
        &mut self,
        form: ServerForm,
        inputs: [Entity<TextInput>; FIELDS.len()],
        masked: bool,
        named_from: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for field in FIELDS {
            let placeholder = match field {
                Field::Nickname => "My Server",
                Field::Host => "1.2.3.4:3000",
                Field::Username => "Enter username",
                Field::Code => "XXXX-XXXX-XXXX",
                Field::Password if form == ServerForm::Recover => "Enter new password",
                Field::Password => "Enter password",
                Field::Confirm => "Re-enter password",
                Field::Invite => "Optional",
            };
            inputs[field as usize].update(cx, |input, _| {
                input.model.placeholder = placeholder.to_owned();
            });
        }
        let submit_focus = cx.focus_handle();
        let cancel_focus = cx.focus_handle();
        let mut ring: Vec<FocusHandle> = fields_of(&form)
            .iter()
            .map(|field| inputs[*field as usize].read(cx).focus_handle.clone())
            .collect();
        ring.push(cancel_focus.clone());
        ring.push(submit_focus.clone());

        let address = inputs[Field::Host as usize].read(cx).focus_handle.clone();
        let left_address = cx.on_blur(&address, window, |this, _, cx| this.probe(cx));

        let (body, footer) = (cx.weak_entity(), cx.weak_entity());
        let app = self.app.clone();
        let modal = cx.new(|cx| {
            Modal::new(title_of(&form), cx)
                .focus_ring(ring)
                .body(move |window, cx| {
                    body.update(cx, |this, cx| this.render_fields(window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .footer(move |_, cx| {
                    footer
                        .update(cx, |this, cx| this.render_footer(cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .on_cancel(move |_, cx| {
                    app.act(Action::Servers(ServerAction::CloseDialog), cx);
                })
        });
        modal.update(cx, |modal, cx| modal.open(0, None, window, cx));
        self.open = Some(Open {
            form,
            modal,
            inputs,
            named_from,
            masked,
            submit_focus,
            cancel_focus,
            _left_address: left_address,
        });
    }

    /// A field's text changed under the user's hands.
    fn typed(&mut self, field: Field, text: &str, cx: &mut Context<Self>) {
        if field == Field::Invite
            && let Some(open) = &self.open
        {
            // A pasted link gives its code, and its address to the address field.
            let (code, host) = invite_field(text);
            if code != text {
                open.input(Field::Invite)
                    .update(cx, |input, cx| input.set_text(code, cx));
            }
            if let Some(host) = host {
                open.input(Field::Host)
                    .update(cx, |input, cx| input.set_text(host.clone(), cx));
                self.servers(ServerAction::Probe(host), cx);
            }
        }
        cx.notify();
    }

    fn probe(&self, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            let host = open.text(Field::Host, cx);
            self.servers(ServerAction::Probe(host), cx);
        }
    }

    fn switch_to(&self, form: ServerForm, cx: &mut Context<Self>) {
        self.servers(ServerAction::SwitchForm(form), cx);
        self.probe(cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let form = BookmarkForm {
            nickname: open.text(Field::Nickname, cx),
            host: open.text(Field::Host, cx),
            username: open.text(Field::Username, cx),
        };
        let password = open.secret(Field::Password, cx);
        let action = match &open.form {
            ServerForm::Login => ServerAction::SaveLogin { form, password },
            ServerForm::Edit(_) => ServerAction::SaveEdit {
                form,
                // Left empty: the saved one stays.
                password: (!password.expose().is_empty()).then_some(password),
            },
            ServerForm::Register => ServerAction::Register {
                form,
                password,
                confirm: open.secret(Field::Confirm, cx),
                invite: open.text(Field::Invite, cx),
            },
            ServerForm::Recover => ServerAction::Recover {
                host: form.host,
                username: form.username,
                code: open.secret(Field::Code, cx),
                password,
                confirm: open.secret(Field::Confirm, cx),
            },
        };
        self.servers(action, cx);
    }

    fn toggle_masked(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.open {
            open.masked = !open.masked;
            let masked = open.masked;
            for field in [Field::Password, Field::Confirm] {
                open.input(field)
                    .update(cx, |input, cx| input.set_masked(masked, cx));
            }
            cx.notify();
        }
    }

    // ── What is drawn ──────────────────────────────────────────────────────

    fn render_fields(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        let form = open.form.clone();
        let host = open.text(Field::Host, cx);
        let (probe, needs_invite) = self.app.read_model(cx, |m| {
            let dialog = m.chat.server_dialog.as_ref();
            (
                dialog
                    .and_then(|dialog| dialog.probe_of(&host))
                    .map(|probe| {
                        probe
                            .answer
                            .clone()
                            .map(|answer| answer.map(|server| server.name))
                    }),
                dialog.is_some_and(|dialog| dialog.needs_invite(&host)),
            )
        });

        let fields: Vec<AnyElement> = fields_of(&form)
            .iter()
            .map(|&field| {
                let label = match field {
                    Field::Nickname => "Server Nickname",
                    Field::Host => "Address",
                    Field::Username => "Username",
                    Field::Code => "Reset Code",
                    Field::Password if form == ServerForm::Recover => "New Password",
                    Field::Password => "Password",
                    Field::Confirm => "Confirm Password",
                    Field::Invite => "Invite code or link",
                };
                let input = open.input(field).clone();
                let control = if field == Field::Password {
                    let this = cx.weak_entity();
                    password_control(input, open.masked, "server-dialog-eye", move |cx| {
                        let _ = this.update(cx, |this, cx| this.toggle_masked(cx));
                    })
                } else {
                    input.into_any_element()
                };
                let hint = match field {
                    Field::Host => probe.as_ref().map(probe_hint),
                    Field::Code => Some(hint("An admin of the server can issue one.")),
                    Field::Invite if needs_invite => Some(hint("This server is invite-only.")),
                    Field::Invite => Some(hint(
                        "Optional. Paste a pylon://join link to fill in the address too.",
                    )),
                    _ => None,
                };
                let link = (field == Field::Password && form == ServerForm::Login).then(|| {
                    div()
                        .id("server-dialog-forgot")
                        .debug_selector(|| "server-dialog-forgot".to_string())
                        .self_end()
                        .mt(px(1.0))
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::primary())
                        .cursor(gpui::CursorStyle::PointingHand)
                        .hover(|s| s.underline())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.switch_to(ServerForm::Recover, cx);
                            }),
                        )
                        .child("Forgot password?")
                });
                let selector = format!("server-dialog-{field:?}").to_lowercase();
                field_row(label, control)
                    .debug_selector(move || selector)
                    .children(hint)
                    .children(link)
                    .into_any_element()
            })
            .collect();
        if form == ServerForm::Register {
            let required = if needs_invite { "Required" } else { "Optional" };
            open.input(Field::Invite).update(cx, |input, _| {
                input.model.placeholder = required.to_owned();
            });
        }

        let tabs = (!matches!(form, ServerForm::Edit(_))).then(|| {
            // Neither is lit while a password is being reset.
            let selected = match form {
                ServerForm::Register => Some(false),
                ServerForm::Login => Some(true),
                _ => None,
            };
            let this = cx.weak_entity();
            even_tabs(
                &[
                    ("server-dialog-register", "Register", false),
                    ("server-dialog-login", "Login", true),
                ],
                selected,
                move |login, _, cx| {
                    let form = if login {
                        ServerForm::Login
                    } else {
                        ServerForm::Register
                    };
                    let _ = this.update(cx, |this, cx| this.switch_to(form, cx));
                },
            )
        });
        let app = self.app.clone();
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .child(close_button(move |cx| {
                app.act(Action::Servers(ServerAction::CloseDialog), cx);
            }))
            // Room under the title, as the forms without tabs have it from their first label.
            .children(tabs.map(|tabs| div().mt(px(6.0)).child(tabs)))
            .children(fields)
            .into_any_element()
    }

    fn render_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        let (busy, error) = self.app.read_model(cx, |m| {
            m.chat
                .server_dialog
                .as_ref()
                .map_or((false, None), |dialog| (dialog.busy, dialog.error.clone()))
        });
        let this = cx.weak_entity();
        let app = self.app.clone();
        footer_row(
            error,
            Button::new("server-dialog-cancel", "Cancel")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Md)
                .focus_handle(open.cancel_focus.clone())
                .on_click(move |_, cx| {
                    app.act(Action::Servers(ServerAction::CloseDialog), cx);
                }),
            Button::new("server-dialog-submit", button_of(&open.form))
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Md)
                .focus_handle(open.submit_focus.clone())
                .disabled(busy)
                .on_click(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.submit(cx));
                }),
        )
    }
}

impl Render for ServerDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(window, cx);
        // The modal covers what it is laid out in, which must be the whole window.
        div()
            .absolute()
            .inset_0()
            .children(self.open.as_ref().map(|open| open.modal.clone()))
    }
}

/// What the check of the typed address says: still asking, the server's name, or no answer.
fn probe_hint(answer: &Option<Option<Option<String>>>) -> AnyElement {
    let (selector, color, icon, text): (_, _, _, SharedString) = match answer {
        None => (
            "probe-checking",
            theme::text_muted(),
            None,
            "Checking…".into(),
        ),
        Some(Some(name)) => (
            "probe-ok",
            theme::success(),
            Some(Icon::Check),
            name.clone()
                .map_or_else(|| "Server is responding".into(), Into::into),
        ),
        Some(None) => (
            "probe-down",
            theme::danger(),
            None,
            "Server not responding".into(),
        ),
    };
    div()
        .debug_selector(move || selector.to_string())
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(theme::TEXT_XS))
        .text_color(color)
        .children(icon.map(|icon| icon.render(px(13.0), color)))
        .child(text)
        .into_any_element()
}

fn hint(text: &'static str) -> AnyElement {
    div()
        .text_size(px(theme::TEXT_XS))
        .text_color(theme::text_3())
        .child(text)
        .into_any_element()
}

fn field_row(label: &'static str, control: AnyElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_3())
                .child(label.to_ascii_uppercase()),
        )
        .child(control)
}

/// A password's input with the eye that shows and hides it.
fn password_control(
    input: Entity<TextInput>,
    masked: bool,
    id: &'static str,
    toggle: impl Fn(&mut App) + 'static,
) -> AnyElement {
    div()
        .relative()
        .w_full()
        .child(input)
        .child(
            div()
                .absolute()
                .right(px(6.0))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(id)
                        .debug_selector(move || id.to_string())
                        .group(id)
                        .size(px(28.0))
                        .rounded(px(theme::RADIUS_MD))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(theme::surface()))
                        .pylon_tooltip(if masked {
                            "Show password"
                        } else {
                            "Hide password"
                        })
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            // The typing goes on in the field.
                            window.prevent_default();
                            cx.stop_propagation();
                            toggle(cx);
                        })
                        .child(
                            if masked { Icon::Eye } else { Icon::EyeOff }
                                .render(px(16.0), theme::text_3())
                                .group_hover(id, |s| s.text_color(theme::text())),
                        ),
                ),
        )
        .into_any_element()
}

/// The cross in the dialog's upper right corner, level with its title.
fn close_button(close: impl Fn(&mut App) + 'static) -> impl IntoElement {
    div()
        .id("dialog-close")
        .debug_selector(|| "dialog-close".to_string())
        .group("dialog-close")
        .absolute()
        .top(px(-34.0))
        .right(px(-4.0))
        .size(px(28.0))
        .rounded(px(theme::RADIUS_MD))
        .flex()
        .items_center()
        .justify_center()
        .hover(|s| s.bg(theme::surface()))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            close(cx);
        })
        .child(
            Icon::X
                .render(px(18.0), theme::text_3())
                .group_hover("dialog-close", |s| s.text_color(theme::text())),
        )
}

/// The dialog's lower edge: what is wrong on the left, the two buttons on the right.
fn footer_row(error: Option<String>, cancel: Button, submit: Button) -> AnyElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(theme::SPACE_2))
        .children(error.map(|error| {
            div()
                .debug_selector(|| "dialog-error".to_string())
                .flex_1()
                .min_w_0()
                .text_size(px(theme::TEXT_SM))
                .line_height(theme::line_height_for(theme::TEXT_SM, 1.3))
                .text_color(theme::danger())
                .child(error)
        }))
        .child(
            div()
                .debug_selector(|| "dialog-cancel".to_string())
                .flex_none()
                .child(cancel),
        )
        .child(
            div()
                .debug_selector(|| "dialog-submit".to_string())
                .flex_none()
                .child(submit),
        )
        .into_any_element()
}

/// The open question: whose password it is, and what was typed so far.
struct Asked {
    bookmark: String,
    modal: Entity<Modal>,
    input: Entity<TextInput>,
    masked: bool,
}

/// Asks for a bookmark's password when the keyring has none, or when the one it had is wrong.
pub struct PasswordQuestionView {
    app: ViewApp,
    asked: Option<Asked>,
    back_to: Option<FocusHandle>,
}

impl PasswordQuestionView {
    pub(crate) fn new(app: ViewApp, window: &mut Window, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::BOOKMARKS) {
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            app,
            asked: None,
            back_to: None,
        };
        this.sync(window, cx);
        this
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.app.read_model(cx, |m| {
            let id = m.chat.ask_password.as_ref()?;
            m.chat.bookmarks.get(id).cloned()
        });
        let same = match (&self.asked, &wanted) {
            (Some(asked), Some(bookmark)) => asked.bookmark == bookmark.id,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if let Some(asked) = self.asked.take() {
            asked.modal.update(cx, |modal, cx| {
                modal.close(false, window, cx);
            });
            if wanted.is_none()
                && let Some(focus) = self.back_to.take()
            {
                window.focus(&focus, cx);
            }
        }
        let Some(bookmark) = wanted else {
            return;
        };
        self.back_to = window.focused(cx);
        let submitted = cx.weak_entity();
        let input = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Enter password")
                .masked(true)
                .trailing_pad(38.0)
                .on_submit(move |_, window, cx| {
                    let submitted = submitted.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = submitted.update(cx, |this, cx| this.submit(cx));
                    });
                })
        });
        let (cancel_focus, submit_focus) = (cx.focus_handle(), cx.focus_handle());
        let ring = vec![
            input.read(cx).focus_handle.clone(),
            cancel_focus.clone(),
            submit_focus.clone(),
        ];
        let who = format!("{} on {}", bookmark.username, bookmark.nickname);
        let (body, submit) = (cx.weak_entity(), cx.weak_entity());
        let (cancelled, cancel) = (self.app.clone(), self.app.clone());
        let modal = cx.new(|cx| {
            Modal::new("Enter Password", cx)
                .focus_ring(ring)
                .body(move |_, cx| {
                    body.update(cx, |this, cx| this.render_body(&who, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .footer(move |_, _| {
                    let (submit, cancel) = (submit.clone(), cancel.clone());
                    footer_row(
                        None,
                        Button::new("password-cancel", "Cancel")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Md)
                            .focus_handle(cancel_focus.clone())
                            .on_click(move |_, cx| {
                                cancel.act(Action::Servers(ServerAction::CancelPassword), cx);
                            }),
                        Button::new("password-submit", "Login")
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Md)
                            .focus_handle(submit_focus.clone())
                            .on_click(move |_, cx| {
                                let _ = submit.update(cx, |this, cx| this.submit(cx));
                            }),
                    )
                })
                .on_cancel(move |_, cx| {
                    cancelled.act(Action::Servers(ServerAction::CancelPassword), cx);
                })
        });
        modal.update(cx, |modal, cx| modal.open(0, None, window, cx));
        self.asked = Some(Asked {
            bookmark: bookmark.id,
            modal,
            input,
            masked: true,
        });
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if let Some(asked) = &self.asked {
            let action = ServerAction::PasswordTyped {
                bookmark: asked.bookmark.clone(),
                password: Secret::new(asked.input.read(cx).text().to_owned()),
            };
            self.app.act(Action::Servers(action), cx);
        }
    }

    fn render_body(&mut self, who: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(asked) = &self.asked else {
            return div().into_any_element();
        };
        let this = cx.weak_entity();
        let app = self.app.clone();
        div()
            .debug_selector(|| "password-question".to_string())
            .relative()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .child(close_button(move |cx| {
                app.act(Action::Servers(ServerAction::CancelPassword), cx);
            }))
            .child(
                div()
                    .text_size(px(theme::TEXT_BASE))
                    .text_color(theme::text_2())
                    .child(emoji_text(who.to_owned())),
            )
            .child(field_row(
                "Password",
                password_control(
                    asked.input.clone(),
                    asked.masked,
                    "password-eye",
                    move |cx| {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(asked) = &mut this.asked {
                                asked.masked = !asked.masked;
                                let masked = asked.masked;
                                asked
                                    .input
                                    .update(cx, |input, cx| input.set_masked(masked, cx));
                                cx.notify();
                            }
                        });
                    },
                ),
            ))
            .into_any_element()
    }
}

impl Render for PasswordQuestionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(window, cx);
        div()
            .absolute()
            .inset_0()
            .children(self.asked.as_ref().map(|asked| asked.modal.clone()))
    }
}

#[cfg(test)]
mod tests {
    use pylon_chat_api::{
        AuthReadyKind, Bookmark, ChatCommand, ChatEvent, RegistrationMode, RequestError,
        ServerProbe,
    };
    use pylon_client_state::{
        StoredFiles, chat::desk::BookmarkFile, desktop::DesktopRequest, desktop::FileWrite,
    };

    use super::*;
    use crate::views::{connection::test_store::TestAppStore, test_window::signed_out};

    /// The dialog and the password's question over a store with one bookmark, "home".
    struct Screens {
        dialog: Entity<ServerDialogView>,
        question: Entity<PasswordQuestionView>,
    }

    impl Render for Screens {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(self.dialog.clone())
                .child(self.question.clone())
        }
    }

    struct Test<'a> {
        store: Entity<TestAppStore>,
        screens: Entity<Screens>,
        cx: &'a mut gpui::VisualTestContext,
    }

    fn start(cx: &mut gpui::TestAppContext) -> Test<'_> {
        let store = cx.new(|_| {
            let mut store = TestAppStore::new();
            store.model = signed_out();
            let bookmarks = BookmarkFile {
                bookmarks: vec![Bookmark {
                    id: "home".into(),
                    nickname: "Home".into(),
                    host: "home.example".into(),
                    username: "chris".into(),
                }],
            };
            let stored = StoredFiles {
                bookmarks,
                ..StoredFiles::default()
            };
            let _ = store.model.load(stored, std::time::Instant::now());
            store
        });
        let (screens, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = ViewApp::Test(store.clone());
            Screens {
                dialog: cx.new(|cx| ServerDialogView::new(app.clone(), window, cx)),
                question: cx.new(|cx| PasswordQuestionView::new(app, window, cx)),
            }
        });
        cx.simulate_resize(gpui::size(px(1280.0), px(900.0)));
        // Losing the focus is told only in the active window.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        Test { store, screens, cx }
    }

    impl Test<'_> {
        fn servers(&mut self, action: ServerAction) {
            self.cx.update(|_, cx| {
                self.store
                    .update(cx, |s, cx| s.act(Action::Servers(action), cx));
            });
            self.cx.run_until_parked();
        }

        /// The chat core's answer, as the store passes it on.
        fn answers(&mut self, event: ChatEvent) {
            self.cx.update(|_, cx| {
                self.store.update(cx, |s, cx| {
                    let now = std::time::Instant::now();
                    let outcome = s.model.chat_event(0, event, now);
                    s.commands.extend(outcome.commands.clone());
                    cx.emit(crate::app::ModelChanged(outcome.changed));
                    s.outcomes.push(outcome);
                });
            });
            self.cx.run_until_parked();
        }

        fn shows(&mut self, selector: &'static str) -> bool {
            self.cx.debug_bounds(selector).is_some()
        }

        fn click(&mut self, selector: &'static str) {
            let at = self.cx.debug_bounds(selector).expect(selector).center();
            self.cx.simulate_click(at, Default::default());
            self.cx.run_until_parked();
        }

        fn fill(&mut self, field: Field, text: &str) {
            let focus = self.screens.read_with(self.cx, |screens, cx| {
                let dialog = screens.dialog.read(cx);
                let open = dialog.open.as_ref().expect("the dialog is open");
                open.input(field).read(cx).focus_handle.clone()
            });
            self.cx.update(|window, cx| window.focus(&focus, cx));
            self.cx.simulate_keystrokes("ctrl-a");
            self.cx.simulate_input(text);
            self.cx.run_until_parked();
        }

        fn text(&self, field: Field) -> String {
            self.screens.read_with(self.cx, |screens, cx| {
                let dialog = screens.dialog.read(cx);
                dialog.open.as_ref().expect("open").text(field, cx)
            })
        }

        fn keys(&mut self, keys: &str) {
            self.cx.simulate_keystrokes(keys);
            self.cx.run_until_parked();
        }

        fn asked(&self) -> Vec<ChatCommand> {
            self.store.read_with(self.cx, |s, _| {
                s.outcomes
                    .iter()
                    .flat_map(|outcome| outcome.chat.iter().map(|(_, command)| command.clone()))
                    .collect()
            })
        }

        fn probe_request(&self, host: &str) -> u64 {
            self.asked()
                .into_iter()
                .rev()
                .find_map(|command| match command {
                    ChatCommand::ProbeServer { req_id, host: of } if of == host => Some(req_id),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{host} was not asked"))
        }

        fn is_open(&self) -> bool {
            self.store
                .read_with(self.cx, |s, _| s.model.chat.server_dialog.is_some())
        }

        fn signed_in_with(&self) -> Option<(String, String, String)> {
            self.store.read_with(self.cx, |s, _| {
                s.commands.iter().find_map(|command| match command {
                    pylon_call_api::ClientCommand::SignIn {
                        server,
                        user,
                        password,
                    } => Some((server.clone(), user.clone(), password.expose().to_owned())),
                    _ => None,
                })
            })
        }
    }

    fn server(host: &str, name: &str, registration: RegistrationMode) -> ServerProbe {
        ServerProbe {
            host: host.into(),
            name: Some(name.into()),
            registration,
            limits: Default::default(),
        }
    }

    #[gpui::test]
    fn leaving_the_address_asks_the_server_and_its_name_fills_an_empty_nickname_once(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut t = start(cx);
        t.servers(ServerAction::OpenDialog(ServerForm::Register));
        t.fill(Field::Host, "studio.example");
        assert!(!t.shows("probe-checking"), "nothing is asked while typing");
        t.keys("tab");
        assert!(t.shows("probe-checking"));
        let req_id = t.probe_request("studio.example");
        t.answers(ChatEvent::ServerProbed {
            req_id,
            result: Ok(server("studio.example", "Studio", RegistrationMode::Open)),
        });
        assert!(t.shows("probe-ok"));
        assert_eq!(t.text(Field::Nickname), "Studio");
        t.fill(Field::Nickname, " ");
        t.fill(Field::Username, "chris");
        assert_eq!(t.text(Field::Nickname), " ", "a cleared name stays cleared");

        t.fill(Field::Host, "nowhere.example");
        assert!(!t.shows("probe-ok"), "that answer was for another address");
        t.keys("tab");
        let req_id = t.probe_request("nowhere.example");
        t.answers(ChatEvent::ServerProbed {
            req_id,
            result: Err(RequestError::NoAnswer("timed out".into())),
        });
        assert!(t.shows("probe-down"));
    }

    #[gpui::test]
    fn registering_sends_the_fields_and_says_what_is_wrong(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        t.servers(ServerAction::OpenDialog(ServerForm::Register));
        t.click("dialog-submit");
        assert!(t.shows("dialog-error"));
        for (field, text) in [
            (Field::Nickname, "Studio"),
            (Field::Host, "studio.example"),
            (Field::Username, "chris"),
            (Field::Password, "long enough"),
            (Field::Confirm, "long enough"),
        ] {
            t.fill(field, text);
        }
        // A link pasted into the invite field gives its code and its address.
        t.fill(Field::Invite, "");
        let link = "pylon://join?host=other.example&code=ABCD-EFGH";
        t.cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.into()));
        t.keys("ctrl-v");
        assert_eq!(t.text(Field::Invite), "ABCDEFGH");
        assert_eq!(t.text(Field::Host), "other.example");
        t.keys("enter");
        let request = t.asked().into_iter().find_map(|command| match command {
            ChatCommand::Register {
                req_id,
                host,
                username,
                password,
                invite,
            } => {
                assert_eq!(
                    (host.as_str(), username.as_str()),
                    ("other.example", "chris")
                );
                assert_eq!(password.expose(), "long enough");
                assert_eq!(invite.as_deref(), Some("ABCDEFGH"));
                Some(req_id)
            }
            _ => None,
        });
        let req_id = request.expect("the account is asked for");
        t.answers(ChatEvent::AccountAuthReady {
            req_id,
            host: "other.example".into(),
            username: "chris".into(),
            refresh_token: pylon_chat_api::Secret::new("token".to_owned()),
            kind: AuthReadyKind::Registered,
        });
        assert!(!t.is_open());
        assert!(!t.shows("server-dialog-host"));
    }

    #[gpui::test]
    fn login_saves_the_server_and_connects_with_enter(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        t.servers(ServerAction::OpenDialog(ServerForm::Register));
        t.fill(Field::Host, "studio.example");
        t.click("server-dialog-login");
        assert_eq!(
            t.text(Field::Host),
            "studio.example",
            "what was typed stays"
        );
        assert!(!t.shows("server-dialog-confirm"));
        t.fill(Field::Nickname, "Studio");
        t.fill(Field::Username, "chris");
        t.fill(Field::Password, "secret pass");
        t.keys("enter");
        assert!(!t.is_open());
        assert_eq!(
            t.signed_in_with(),
            Some((
                "studio.example".into(),
                "chris".into(),
                "secret pass".into()
            ))
        );
        assert!(
            t.store
                .read_with(t.cx, |s, _| s.outcomes.iter().any(|outcome| {
                    outcome.files.iter().any(|file| {
                matches!(file, FileWrite::Bookmarks(file) if file.bookmarks.len() == 2)
            })
                }))
        );
    }

    #[gpui::test]
    fn a_forgotten_password_is_set_with_a_code(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        t.servers(ServerAction::OpenDialog(ServerForm::Login));
        t.click("server-dialog-forgot");
        assert!(t.shows("server-dialog-code"));
        assert!(!t.shows("server-dialog-nickname"));
        for (field, text) in [
            (Field::Host, "home.example"),
            (Field::Username, "chris"),
            (Field::Code, "ABCD-EFGH-JKMN"),
            (Field::Password, "a new secret"),
            (Field::Confirm, "a new secret"),
        ] {
            t.fill(field, text);
        }
        t.keys("enter");
        assert!(t.asked().iter().any(|command| matches!(
            command,
            ChatCommand::RecoverPassword { host, username, code, new_password, .. }
                if host == "home.example" && username == "chris"
                    && code.expose() == "ABCD-EFGH-JKMN" && new_password.expose() == "a new secret"
        )));
    }

    #[gpui::test]
    fn a_bookmark_is_changed_without_connecting(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        t.servers(ServerAction::OpenDialog(ServerForm::Edit("home".into())));
        assert_eq!(t.text(Field::Nickname), "Home");
        assert_eq!(t.text(Field::Host), "home.example");
        assert_eq!(t.text(Field::Username), "chris");
        assert!(!t.shows("server-dialog-register"), "there are no tabs");
        t.fill(Field::Nickname, "Our house");
        t.keys("enter");
        assert!(!t.is_open());
        assert_eq!(t.signed_in_with(), None);
        t.store.read_with(t.cx, |s, _| {
            assert_eq!(s.model.chat.bookmarks.list()[0].nickname, "Our house");
            // The password was not touched.
            assert!(!s.outcomes.iter().any(|outcome| {
                outcome
                    .desktop
                    .iter()
                    .any(|request| matches!(request, DesktopRequest::SavePassword { .. }))
            }));
        });
    }

    fn invited(host: &str, code: &str) -> ServerAction {
        ServerAction::OpenInvite {
            host: Some(host.into()),
            code: code.into(),
        }
    }

    #[gpui::test]
    fn an_invite_fills_the_dialog_it_opens_and_the_next_one_takes_its_place(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut t = start(cx);
        for (host, code) in [("one.example", "FRST"), ("two.example", "SECND")] {
            t.servers(invited(host, code));
            assert_eq!(t.text(Field::Host), host);
            assert_eq!(t.text(Field::Invite), code);
        }
        // What is typed there afterwards stays, whatever else changes in the dialog.
        t.fill(Field::Host, "three.example");
        t.keys("tab");
        assert!(t.shows("probe-checking"));
        assert_eq!(t.text(Field::Host), "three.example");
    }

    #[gpui::test]
    fn an_invite_fills_a_dialog_that_is_open_already(cx: &mut gpui::TestAppContext) {
        for form in [ServerForm::Register, ServerForm::Login, ServerForm::Recover] {
            let mut t = start(cx);
            t.servers(ServerAction::OpenDialog(form.clone()));
            t.fill(Field::Username, "chris");
            t.servers(invited("one.example", "FRST"));
            assert_eq!(t.text(Field::Host), "one.example", "{form:?}");
            assert_eq!(t.text(Field::Invite), "FRST", "{form:?}");
            assert_eq!(t.text(Field::Username), "chris", "{form:?}");
            assert!(t.shows("server-dialog-invite"), "{form:?}");
        }
    }

    #[gpui::test]
    fn an_invite_takes_nothing_from_a_bookmark_that_is_being_changed(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut t = start(cx);
        t.servers(ServerAction::OpenDialog(ServerForm::Edit("home".into())));
        t.servers(invited("one.example", "FRST"));
        assert_eq!(t.text(Field::Host), "one.example");
        assert_eq!(t.text(Field::Invite), "FRST");
        assert_eq!(t.text(Field::Nickname), "");
        assert_eq!(t.text(Field::Username), "");
    }

    #[gpui::test]
    fn the_eye_shows_the_passwords_and_a_reopened_dialog_hides_them(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        let masked = |t: &Test<'_>| {
            t.screens.read_with(t.cx, |screens, cx| {
                let dialog = screens.dialog.read(cx);
                let open = dialog.open.as_ref().expect("open");
                [Field::Password, Field::Confirm]
                    .map(|field| open.input(field).read(cx).model.masked)
            })
        };
        t.servers(ServerAction::OpenDialog(ServerForm::Register));
        assert_eq!(masked(&t), [true, true]);
        t.click("server-dialog-eye");
        assert_eq!(masked(&t), [false, false]);
        t.keys("escape");
        assert!(!t.is_open());
        t.servers(ServerAction::OpenDialog(ServerForm::Register));
        assert_eq!(masked(&t), [true, true]);
        t.click("dialog-close");
        assert!(!t.is_open());
    }

    #[gpui::test]
    fn a_bookmark_without_a_password_in_the_keyring_asks_for_it(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        t.servers(ServerAction::Connect("home".into()));
        assert!(!t.shows("password-question"), "the keyring is asked first");
        t.servers(ServerAction::PasswordRead {
            bookmark: "home".into(),
            password: None,
        });
        assert!(t.shows("password-question"));
        t.keys("enter");
        assert_eq!(t.signed_in_with(), None, "an empty one is not sent");
        assert!(t.shows("password-question"));
        t.cx.simulate_input("the secret");
        t.keys("enter");
        assert_eq!(
            t.signed_in_with(),
            Some(("home.example".into(), "chris".into(), "the secret".into()))
        );
        assert!(!t.shows("password-question"));
    }

    #[gpui::test]
    fn the_password_question_is_put_away_by_escape(cx: &mut gpui::TestAppContext) {
        let mut t = start(cx);
        t.servers(ServerAction::Connect("home".into()));
        t.servers(ServerAction::PasswordRead {
            bookmark: "home".into(),
            password: None,
        });
        t.keys("escape");
        assert!(!t.shows("password-question"));
        assert!(
            t.store
                .read_with(t.cx, |s, _| s.model.chat.ask_password.is_none())
        );
    }
}
