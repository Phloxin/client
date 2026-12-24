//! The saved servers, connecting to one of them, and the dialog that adds a server, registers an
//! account or sets a new password. Passwords pass through and are never kept here longer than the
//! request they belong to.

use std::time::Instant;

use pylon_call_api::{AccountState, ClientCommand, Secret, SignInError};
use pylon_chat_api::{
    AuthReadyKind, Bookmark, ChatCommand, RegistrationMode, RequestError, ServerProbe,
};

use crate::chat::desk::{BOOKMARK_REQUIRED, BookmarkForm, normalize_code, parse_invite};
use crate::chat_events::code_of;
use crate::desktop::{DesktopRequest, FileWrite};
use crate::{Changed, ClientModel, text};

/// The server's shortest password.
pub const PASSWORD_MIN: usize = 8;
/// The server's longest login name.
pub const USERNAME_MAX: usize = 64;

const ALL_REQUIRED: &str = "All fields are required.";
const INVITE_REQUIRED: &str = "This server is invite-only. Enter an invite code or link.";
const INVITE_INVALID: &str = "That invite is not valid or has expired.";

/// Which form the server dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerForm {
    /// Make an account and save it.
    Register,
    /// Save an account there is already, and connect.
    Login,
    /// Set a new password with a reset code.
    Recover,
    /// Change this bookmark.
    Edit(String),
}

/// What a server said about itself, asked while its address was typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub host: String,
    pub(crate) request: u64,
    /// `None`: still asking. `Some(None)`: the server does not respond.
    pub answer: Option<Option<ServerProbe>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerDialog {
    pub form: ServerForm,
    /// What the address and invite fields start with. Everything typed after that is the view's.
    pub host: String,
    pub invite: String,
    pub probe: Option<Probe>,
    /// A registration or a new password is on its way: the button is held.
    pub busy: bool,
    pub error: Option<String>,
}

impl ServerDialog {
    fn new(form: ServerForm) -> Self {
        Self {
            form,
            host: String::new(),
            invite: String::new(),
            probe: None,
            busy: false,
            error: None,
        }
    }

    /// What is known of the address as it reads now.
    pub fn probe_of(&self, host: &str) -> Option<&Probe> {
        self.probe
            .as_ref()
            .filter(|probe| probe.host == host.trim())
    }

    /// Whether the server at this address takes only invited accounts.
    pub fn needs_invite(&self, host: &str) -> bool {
        self.probe_of(host)
            .and_then(|probe| probe.answer.as_ref()?.as_ref())
            .is_some_and(|server| server.registration == RegistrationMode::Invite)
    }
}

/// Settings, Account: the password change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PasswordChange {
    #[default]
    Idle,
    Sending,
    Failed(String),
    /// Done: the view empties its fields.
    Done,
}

/// The bookmark a sign-in on its way belongs to.
#[derive(Debug, Clone)]
pub(crate) struct Connecting {
    pub bookmark: String,
    /// A password typed for it, to be kept once it has let us in.
    pub typed: Option<Secret>,
}

/// An account or a new password on its way, with what its bookmark will hold.
#[derive(Debug, Clone)]
pub(crate) struct SignUp {
    request: u64,
    nickname: String,
    username: String,
    password: Secret,
}

/// What the bookmarks and the server dialog do.
#[derive(Debug, Clone)]
pub enum ServerAction {
    /// A bookmark was clicked.
    Connect(String),
    /// The keyring's answer to `DesktopRequest::ReadPassword`; `None`: it has none.
    PasswordRead {
        bookmark: String,
        password: Option<Secret>,
    },
    /// The password the user was asked for.
    PasswordTyped {
        bookmark: String,
        password: Secret,
    },
    CancelPassword,
    /// The bin: at once, without asking.
    Delete(String),
    OpenDialog(ServerForm),
    /// An invite: a link the program was started with, or one a second start handed over. With a
    /// code no server gives it is only said to be none.
    OpenInvite {
        host: Option<String>,
        code: String,
    },
    /// The dialog's other tab; what the server said is kept.
    SwitchForm(ServerForm),
    CloseDialog,
    /// The address field was left, or an invite filled it.
    Probe(String),
    /// Login: save the account and connect.
    SaveLogin {
        form: BookmarkForm,
        password: Secret,
    },
    /// Edit: save without connecting. `None` leaves the password as it is.
    SaveEdit {
        form: BookmarkForm,
        password: Option<Secret>,
    },
    Register {
        form: BookmarkForm,
        password: Secret,
        confirm: Secret,
        invite: String,
    },
    Recover {
        host: String,
        username: String,
        code: Secret,
        password: Secret,
        confirm: Secret,
    },
    /// Settings, Account.
    ChangePassword {
        current: Secret,
        password: Secret,
        confirm: Secret,
    },
}

fn chat_secret(secret: &Secret) -> pylon_chat_api::Secret {
    pylon_chat_api::Secret::new(secret.expose().to_owned())
}

/// Why two typed copies cannot be a new password.
fn password_error(password: &Secret, confirm: &Secret) -> Option<String> {
    if password.expose().chars().count() < PASSWORD_MIN {
        return Some(format!(
            "Password must be at least {PASSWORD_MIN} characters."
        ));
    }
    (password.expose() != confirm.expose()).then(|| "Passwords do not match.".to_owned())
}

impl ClientModel {
    pub(crate) fn act_on_servers(&mut self, action: ServerAction, now: Instant) {
        match action {
            ServerAction::Connect(id) => {
                if self.is_signed_out() && self.chat.bookmarks.get(&id).is_some() {
                    self.chat.connecting = Some(Connecting {
                        bookmark: id.clone(),
                        typed: None,
                    });
                    self.chat.ask_password = None;
                    self.chat.mark(Changed::BOOKMARKS);
                    self.chat
                        .request_desktop(DesktopRequest::ReadPassword { bookmark: id });
                }
            }
            ServerAction::PasswordRead { bookmark, password } => {
                let waiting = self.chat.connecting.as_ref().is_some_and(|connecting| {
                    connecting.bookmark == bookmark && connecting.typed.is_none()
                });
                if !waiting || !self.is_signed_out() {
                    return;
                }
                match password {
                    Some(password) => self.sign_in_to(&bookmark, password),
                    None => {
                        self.chat.connecting = None;
                        self.chat.ask_password = Some(bookmark);
                        self.chat.mark(Changed::BOOKMARKS);
                    }
                }
            }
            ServerAction::PasswordTyped { bookmark, password } => {
                if self.is_signed_out() && !password.expose().is_empty() {
                    self.chat.ask_password = None;
                    self.chat.connecting = Some(Connecting {
                        bookmark: bookmark.clone(),
                        typed: Some(password.clone()),
                    });
                    self.sign_in_to(&bookmark, password);
                }
            }
            ServerAction::CancelPassword => {
                if self.chat.ask_password.take().is_some() {
                    self.chat.mark(Changed::BOOKMARKS);
                }
            }
            ServerAction::Delete(id) => {
                if self.chat.bookmarks.delete(&id).is_some() {
                    self.write_bookmarks();
                    self.chat
                        .request_desktop(DesktopRequest::ForgetPassword { bookmark: id });
                }
            }
            ServerAction::OpenDialog(form) => {
                let mut dialog = ServerDialog::new(form);
                if let ServerForm::Edit(id) = &dialog.form {
                    let Some(bookmark) = self.chat.bookmarks.get(id) else {
                        return;
                    };
                    dialog.host.clone_from(&bookmark.host);
                }
                let host = dialog.host.clone();
                self.chat.server_dialog = Some(dialog);
                self.chat.mark(Changed::BOOKMARKS);
                self.probe(&host);
            }
            ServerAction::OpenInvite { host, code } => {
                let Some(code) = normalize_code(&code) else {
                    return self.say_error(INVITE_INVALID, None, now);
                };
                let mut dialog = ServerDialog::new(ServerForm::Register);
                dialog.host = host.unwrap_or_default().trim().to_owned();
                dialog.invite = code;
                self.chat.invites_opened += 1;
                let host = dialog.host.clone();
                self.chat.server_dialog = Some(dialog);
                self.chat.mark(Changed::BOOKMARKS);
                self.probe(&host);
            }
            ServerAction::SwitchForm(form) => {
                if let Some(dialog) = &mut self.chat.server_dialog
                    && !dialog.busy
                    && dialog.form != form
                {
                    dialog.form = form;
                    dialog.error = None;
                    self.chat.mark(Changed::BOOKMARKS);
                }
            }
            ServerAction::CloseDialog => self.close_server_dialog(),
            ServerAction::Probe(host) => {
                let host = host.trim();
                // One that did not respond may be up by now.
                let known = self
                    .chat
                    .server_dialog
                    .as_ref()
                    .and_then(|dialog| dialog.probe_of(host))
                    .is_some_and(|probe| probe.answer != Some(None));
                if !known {
                    self.probe(host);
                }
            }
            ServerAction::SaveLogin { form, password } => {
                let id = self.new_bookmark_id(now);
                match self.chat.bookmarks.add(&id, &form) {
                    Ok(()) => {
                        self.keep_bookmark(&id, &password);
                        self.close_server_dialog();
                        if self.is_signed_out() {
                            self.chat.connecting = Some(Connecting {
                                bookmark: id.clone(),
                                typed: None,
                            });
                            self.sign_in_to(&id, password);
                        }
                    }
                    Err(error) => self.dialog_error(error),
                }
            }
            ServerAction::SaveEdit { form, password } => {
                let Some(ServerForm::Edit(id)) =
                    self.chat.server_dialog.as_ref().map(|d| d.form.clone())
                else {
                    return;
                };
                match self.chat.bookmarks.edit(&id, &form) {
                    Ok(()) => {
                        match password.filter(|p| !p.expose().is_empty()) {
                            Some(password) => self.keep_bookmark(&id, &password),
                            None => self.write_bookmarks(),
                        }
                        self.close_server_dialog();
                    }
                    Err(error) => self.dialog_error(error),
                }
            }
            ServerAction::Register {
                form,
                password,
                confirm,
                invite,
            } => self.register(&form, password, &confirm, &invite),
            ServerAction::Recover {
                host,
                username,
                code,
                password,
                confirm,
            } => self.recover(&host, &username, &code, password, &confirm),
            ServerAction::ChangePassword {
                current,
                password,
                confirm,
            } => self.change_password(&current, password, &confirm),
        }
    }

    fn is_signed_out(&self) -> bool {
        matches!(self.core.account, AccountState::SignedOut(_))
    }

    fn sign_in_to(&mut self, id: &str, password: Secret) {
        let Some(bookmark) = self.chat.bookmarks.get(id).cloned() else {
            return;
        };
        self.chat.signing_in = Some(bookmark.username.clone());
        self.chat.gathered.commands.push(ClientCommand::SignIn {
            server: bookmark.host,
            user: bookmark.username,
            password,
        });
        self.chat.mark(Changed::BOOKMARKS | Changed::SIGN_IN);
    }

    fn write_bookmarks(&mut self) {
        let file = self.chat.bookmarks.file();
        self.chat.write(FileWrite::Bookmarks(file));
        self.chat.mark(Changed::BOOKMARKS);
    }

    /// Writes the list and gives the keyring this bookmark's password.
    fn keep_bookmark(&mut self, id: &str, password: &Secret) {
        self.write_bookmarks();
        if let Some(bookmark) = self.chat.bookmarks.get(id).cloned() {
            self.chat.request_desktop(DesktopRequest::SavePassword {
                bookmark,
                password: password.clone(),
            });
        }
    }

    /// A new id: the time, and a number where that is taken.
    fn new_bookmark_id(&self, now: Instant) -> String {
        let at = self.unix_now(now);
        (0_u32..)
            .map(|n| format!("{at:x}-{n}"))
            .find(|id| self.chat.bookmarks.get(id).is_none())
            .unwrap_or_default()
    }

    pub(crate) fn close_server_dialog(&mut self) {
        if self.chat.server_dialog.take().is_some() {
            // The answer to a registration still comes; nobody waits for it here.
            self.chat.mark(Changed::BOOKMARKS);
        }
    }

    fn dialog_error(&mut self, error: impl Into<String>) {
        if let Some(dialog) = &mut self.chat.server_dialog {
            dialog.error = Some(error.into());
            dialog.busy = false;
            self.chat.mark(Changed::BOOKMARKS);
        }
    }

    // ── Asking a server who it is ──────────────────────────────────────────

    fn probe(&mut self, host: &str) {
        let request = self.chat.request();
        let Some(dialog) = &mut self.chat.server_dialog else {
            return;
        };
        self.chat.gathered.changed.insert(Changed::BOOKMARKS);
        if host.is_empty() {
            dialog.probe = None;
            return;
        }
        dialog.probe = Some(Probe {
            host: host.to_owned(),
            request,
            answer: None,
        });
        self.chat.send_without_session(ChatCommand::ProbeServer {
            req_id: request,
            host: host.to_owned(),
        });
    }

    pub(crate) fn on_server_probed(
        &mut self,
        req_id: u64,
        result: Result<ServerProbe, RequestError>,
    ) {
        let probe = self
            .chat
            .server_dialog
            .as_mut()
            .and_then(|dialog| dialog.probe.as_mut())
            .filter(|probe| probe.request == req_id);
        if let Some(probe) = probe {
            probe.answer = Some(result.ok());
            self.chat.mark(Changed::BOOKMARKS);
        }
    }

    // ── A new account, a new password ──────────────────────────────────────

    fn register(&mut self, form: &BookmarkForm, password: Secret, confirm: &Secret, invite: &str) {
        let [nickname, host, username] =
            [&form.nickname, &form.host, &form.username].map(|field| field.trim().to_owned());
        let Some(dialog) = &self.chat.server_dialog else {
            return;
        };
        if dialog.busy {
            return;
        }
        let invite = invite.trim();
        let error = if nickname.is_empty()
            || host.is_empty()
            || username.is_empty()
            || password.expose().is_empty()
        {
            Some(ALL_REQUIRED.to_owned())
        } else if username.chars().count() > USERNAME_MAX {
            Some(format!(
                "Username must be {USERNAME_MAX} characters or fewer."
            ))
        } else if let Some(error) = password_error(&password, confirm) {
            Some(error)
        } else if invite.is_empty() && dialog.needs_invite(&host) {
            Some(INVITE_REQUIRED.to_owned())
        } else {
            None
        };
        if let Some(error) = error {
            return self.dialog_error(error);
        }
        // One that does not read as a code goes as it was typed, for the server to refuse.
        let invite = (!invite.is_empty())
            .then(|| parse_invite(invite).map_or_else(|| invite.to_owned(), |found| found.code));
        let request = self.chat.request();
        self.chat.send_without_session(ChatCommand::Register {
            req_id: request,
            host,
            username: username.clone(),
            password: chat_secret(&password),
            invite,
        });
        self.await_sign_up(SignUp {
            request,
            nickname,
            username,
            password,
        });
    }

    fn recover(
        &mut self,
        host: &str,
        username: &str,
        code: &Secret,
        password: Secret,
        confirm: &Secret,
    ) {
        let (host, username) = (host.trim().to_owned(), username.trim().to_owned());
        let code = Secret::new(code.expose().trim().to_owned());
        if self.chat.server_dialog.as_ref().is_none_or(|d| d.busy) {
            return;
        }
        if host.is_empty()
            || username.is_empty()
            || code.expose().is_empty()
            || password.expose().is_empty()
        {
            return self.dialog_error(ALL_REQUIRED);
        }
        if let Some(error) = password_error(&password, confirm) {
            return self.dialog_error(error);
        }
        let request = self.chat.request();
        self.chat
            .send_without_session(ChatCommand::RecoverPassword {
                req_id: request,
                host: host.clone(),
                username: username.clone(),
                code: chat_secret(&code),
                new_password: chat_secret(&password),
            });
        self.await_sign_up(SignUp {
            request,
            nickname: host,
            username,
            password,
        });
    }

    fn await_sign_up(&mut self, sign_up: SignUp) {
        self.chat.sign_up = Some(sign_up);
        if let Some(dialog) = &mut self.chat.server_dialog {
            dialog.busy = true;
            dialog.error = None;
        }
        self.chat.mark(Changed::BOOKMARKS);
    }

    pub(crate) fn on_account_ready(
        &mut self,
        req_id: u64,
        host: String,
        refresh_token: pylon_chat_api::Secret,
        kind: AuthReadyKind,
        now: Instant,
    ) {
        let Some(sign_up) = self.chat.sign_up.take_if(|s| s.request == req_id) else {
            return;
        };
        let form = BookmarkForm {
            nickname: sign_up.nickname.clone(),
            host: host.clone(),
            username: sign_up.username.clone(),
        };
        let saved = self
            .chat
            .bookmarks
            .list()
            .iter()
            .find(|b| b.host == host && b.username == sign_up.username)
            .map(|b| b.id.clone());
        let id = match saved {
            Some(id) if kind == AuthReadyKind::Recovered => id,
            _ => {
                let id = self.new_bookmark_id(now);
                if self.chat.bookmarks.add(&id, &form).is_err() {
                    return self.dialog_error(BOOKMARK_REQUIRED);
                }
                id
            }
        };
        self.keep_bookmark(&id, &sign_up.password);
        if kind == AuthReadyKind::Registered {
            self.say(
                format!(
                    "Registered \"{}\" on {}",
                    sign_up.username, sign_up.nickname
                ),
                now,
            );
        }
        self.close_server_dialog();
        // Connected elsewhere meanwhile: the account is saved, and used when it is clicked.
        if self.is_signed_out() {
            self.chat.signing_in = Some(sign_up.username);
            self.chat.connecting = Some(Connecting {
                bookmark: id,
                typed: None,
            });
            self.chat
                .gathered
                .commands
                .push(ClientCommand::ResumeSession {
                    server: host,
                    refresh_token: Secret::new(refresh_token.expose().to_owned()),
                    call: None,
                });
        }
    }

    pub(crate) fn on_account_failed(&mut self, req_id: u64, error: &RequestError) {
        let Some(sign_up) = self.chat.sign_up.take_if(|s| s.request == req_id) else {
            return;
        };
        let code = code_of(error);
        if code == "invite_required"
            && let Some(dialog) = &mut self.chat.server_dialog
            && let Some(probe) = &mut dialog.probe
        {
            // It answered, so it is up and takes only invited accounts, whatever it said before.
            let known = probe.answer.take().flatten();
            probe.answer = Some(Some(ServerProbe {
                registration: RegistrationMode::Invite,
                ..known.unwrap_or_else(|| ServerProbe {
                    host: probe.host.clone(),
                    name: None,
                    registration: RegistrationMode::Invite,
                    limits: Default::default(),
                })
            }));
        }
        let message = match (code, error) {
            ("invite_required", _) => INVITE_REQUIRED.to_owned(),
            ("invite_invalid", _) => INVITE_INVALID.to_owned(),
            ("username_taken", _) => format!(
                "Username \"{}\" is already taken on this server.",
                sign_up.username
            ),
            ("invalid_reset_code", _) => "That reset code is not valid or has expired.".to_owned(),
            ("user_banned", _) => "This account is banned on that server.".to_owned(),
            (_, RequestError::NoAnswer(_)) => {
                format!("Could not reach the server: {error}")
            }
            _ => error.to_string(),
        };
        self.dialog_error(message);
    }

    // ── The password of the account we are connected with ──────────────────

    fn change_password(&mut self, current: &Secret, password: Secret, confirm: &Secret) {
        if self.chat.password_change == PasswordChange::Sending {
            return;
        }
        let error = if current.expose().is_empty() || password.expose().is_empty() {
            Some("Enter your current password and a new one.".to_owned())
        } else if password.expose().chars().count() < PASSWORD_MIN {
            Some(format!(
                "The new password must be at least {PASSWORD_MIN} characters."
            ))
        } else if password.expose() != confirm.expose() {
            Some("The new passwords do not match.".to_owned())
        } else {
            None
        };
        self.chat.mark(Changed::SETTINGS);
        if let Some(error) = error {
            self.chat.password_change = PasswordChange::Failed(error);
            return;
        }
        let req_id = self.chat.request();
        let sent = self.chat.send(ChatCommand::ChangePassword {
            req_id,
            current_password: chat_secret(current),
            new_password: chat_secret(&password),
        });
        self.chat.password_change = if sent {
            self.chat.new_password = Some((req_id, password));
            PasswordChange::Sending
        } else {
            PasswordChange::Failed("Not connected.".to_owned())
        };
    }

    pub(crate) fn on_password_changed(
        &mut self,
        req_id: u64,
        result: Result<(), RequestError>,
        now: Instant,
    ) {
        let Some((_, password)) = self.chat.new_password.take_if(|(id, _)| *id == req_id) else {
            return;
        };
        self.chat.mark(Changed::SETTINGS);
        match result {
            Ok(()) => {
                self.chat.password_change = PasswordChange::Done;
                if let Some(bookmark) = self.chat.bookmarks.connected().cloned() {
                    self.chat
                        .request_desktop(DesktopRequest::SavePassword { bookmark, password });
                }
                self.say("Password changed", now);
            }
            Err(error) => {
                self.chat.password_change =
                    PasswordChange::Failed(if code_of(&error) == "invalid_password" {
                        "Your current password is incorrect.".to_owned()
                    } else {
                        error.to_string()
                    });
            }
        }
    }

    // ── What the account's state says ──────────────────────────────────────

    /// We are connected: to the bookmark that was clicked, or else the one this account belongs to.
    pub(crate) fn bookmark_connected(&mut self) {
        let Some(host) = self.server_host().map(str::to_owned) else {
            return;
        };
        let connecting = self.chat.connecting.take();
        let id = match &connecting {
            Some(connecting) => Some(connecting.bookmark.clone()),
            None => {
                let user = self
                    .chat
                    .signing_in
                    .as_deref()
                    .unwrap_or(&self.core.settings.interface.user);
                let of_account = |b: &&Bookmark| b.host == host && b.username == user;
                self.chat
                    .bookmarks
                    .list()
                    .iter()
                    .find(of_account)
                    .map(|b| b.id.clone())
            }
        };
        self.chat.bookmarks.set_connected(id.as_deref());
        if let Some(password) = connecting.and_then(|connecting| connecting.typed)
            && let Some(bookmark) = self.chat.bookmarks.connected().cloned()
        {
            self.chat
                .request_desktop(DesktopRequest::SavePassword { bookmark, password });
        }
    }

    /// The sign-in of a bookmark came to nothing.
    pub(crate) fn bookmark_refused(&mut self, error: &SignInError, now: Instant) {
        let Some(connecting) = self.chat.connecting.take() else {
            return;
        };
        self.chat.mark(Changed::BOOKMARKS);
        let Some(bookmark) = self.chat.bookmarks.get(&connecting.bookmark).cloned() else {
            return;
        };
        let reason = text::sign_in_error_text(error, &bookmark.host);
        self.say_error(
            format!("Failed to connect to {}: {reason}", bookmark.nickname),
            None,
            now,
        );
        if matches!(error, SignInError::WrongPassword) {
            self.chat.ask_password = Some(bookmark.id);
        }
    }
}
