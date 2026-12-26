//! Carries out what the model asks for beyond the call: commands for the chat core, files to
//! write, requests of the desktop, and what is to be done for the rooms (`activities`). And the way
//! back: what the desktop tells becomes an action.

use std::{
    collections::VecDeque,
    mem,
    path::Path,
    sync::Arc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gpui::{AnyWindowHandle, Context, Task};
use pylon_call_api::WindowBounds;
use pylon_client_host::{
    activation::activate_with_token,
    bounds::BoundsSaver,
    instance::InstanceListener,
    notifications::{NotificationEvent, NotificationRequest, NotificationTarget},
    tray::{TrayEvent, TrayState, VoiceState},
};
use pylon_client_state::{
    Action, Changed, DeskAction, DesktopRequest, FileWrite, HostChange, Outcome, TrayVoice,
};
use serde_json::{Value, json};

use super::{
    ClientApp,
    keyring::Keyring,
    merge_wake,
    services::{DesktopEvent, Services, TellDesktop},
    stored::FileWriter,
};

/// How long the compositor has to bring the window forward before GPUI's own way is tried.
const ACTIVATION_WAIT: Duration = Duration::from_millis(200);

/// How many requests a harness can look back on.
const LOGGED_REQUESTS: usize = 100;

/// What of the desktop the program holds.
pub(super) struct Desk {
    /// `None` once the program is quitting.
    pub(super) services: Option<Box<dyn Services>>,
    listener: Option<InstanceListener>,
    /// `None` where nothing is saved.
    pub(super) files: Option<FileWriter>,
    pub(super) keyring: Keyring,
    pub(super) window: Option<AnyWindowHandle>,
    /// Came with the event being answered, for the window it brings forward.
    activation_token: Option<String>,
    bounds: BoundsSaver,
    bounds_timer: Option<Task<()>>,
    last_input: Instant,
    /// Every request in words, where a harness reads them.
    pub(super) log: Option<VecDeque<Value>>,
    ending: Vec<JoinHandle<()>>,
}

impl Desk {
    /// Touches nothing outside the process.
    #[cfg(test)]
    pub(super) fn apart() -> Self {
        Self::new(Box::new(super::services::NoServices), None, None)
    }

    pub(super) fn new(
        services: Box<dyn Services>,
        window: Option<AnyWindowHandle>,
        saved_bounds: Option<WindowBounds>,
    ) -> Self {
        Self {
            services: Some(services),
            listener: None,
            files: None,
            keyring: Keyring::default(),
            window,
            activation_token: None,
            bounds: BoundsSaver::new(saved_bounds),
            bounds_timer: None,
            last_input: Instant::now(),
            log: None,
            ending: Vec::new(),
        }
    }

    pub(super) fn logged(mut self) -> Self {
        self.log = Some(VecDeque::new());
        self
    }

    /// Saves files in this folder, and answers when the program is started again on it.
    pub(super) fn on_folder(mut self, data_dir: &Path, tell: &TellDesktop) -> Self {
        self.files = Some(FileWriter::start(data_dir));
        let tell = Arc::clone(tell);
        let listening = InstanceListener::start(
            data_dir,
            Arc::new(move |request| tell(DesktopEvent::StartedAgain(request))),
        );
        match listening {
            Ok(listener) => self.listener = Some(listener),
            Err(err) => {
                tracing::warn!(%err, "a second start will not reach this window");
            }
        }
        self
    }

    /// Takes everything of ours off the desktop and stops listening for a second start.
    pub(super) fn leave(&mut self) {
        if let Some(services) = self.services.take() {
            self.ending.extend(services.stop());
        }
        if let Some(listener) = self.listener.take() {
            // It waits for an exchange that is going on.
            let ended = std::thread::Builder::new()
                .name("pylon-listen-end".into())
                .spawn(move || drop(listener));
            self.ending.extend(ended);
        }
    }

    pub(super) fn has_left(&self) -> bool {
        self.services.is_none() && self.ending.iter().all(JoinHandle::is_finished)
    }

    /// Whether everything that was to be saved is, within `limit`.
    pub(super) fn save_all(&self, limit: Duration) -> bool {
        let saved = self.files.as_ref().is_none_or(|files| files.flush(limit));
        if !saved {
            tracing::warn!("drafts and tabs were not saved in time");
        }
        saved
    }

    pub(super) fn input_seen(&mut self) {
        self.last_input = Instant::now();
    }

    /// Since the last input to any program, or to ours alone where the desktop does not say.
    fn idle_for(&self) -> Duration {
        self.services
            .as_ref()
            .and_then(|services| services.idle_for())
            .unwrap_or_else(|| self.last_input.elapsed())
    }

    fn note(&mut self, request: &DesktopRequest) {
        if self.log.is_some() {
            self.write_down(in_words(request, self.activation_token.is_some()));
        }
    }

    fn write_down(&mut self, words: Value) {
        let Some(log) = &mut self.log else { return };
        if log.len() == LOGGED_REQUESTS {
            log.pop_front();
        }
        log.push_back(words);
    }
}

/// A request as a harness reads it. A password is never in it.
fn in_words(request: &DesktopRequest, has_token: bool) -> Value {
    match request {
        DesktopRequest::Notify(spec) => json!({
            "request": "notify", "key": spec.key, "title": spec.title, "body": spec.body,
            "channel": spec.target.as_ref().map(|target| target.channel_id.as_str()),
        }),
        DesktopRequest::CloseNotification { key } => {
            json!({ "request": "close_notification", "key": key })
        }
        DesktopRequest::Badge(count) => json!({ "request": "badge", "count": count }),
        DesktopRequest::Flash(on) => json!({ "request": "flash", "on": on }),
        DesktopRequest::Tray(state) => json!({
            "request": "tray", "voice": format!("{:?}", state.voice), "unread": state.unread,
        }),
        DesktopRequest::Title(title) => json!({ "request": "title", "title": title }),
        DesktopRequest::ActivateWindow => {
            json!({ "request": "activate_window", "with_token": has_token })
        }
        DesktopRequest::ReadIdle => json!({ "request": "read_idle" }),
        DesktopRequest::ReadPassword { bookmark } => {
            json!({ "request": "read_password", "bookmark": bookmark })
        }
        DesktopRequest::SavePassword { bookmark, .. } => {
            json!({ "request": "save_password", "bookmark": bookmark.id })
        }
        DesktopRequest::ForgetPassword { bookmark } => {
            json!({ "request": "forget_password", "bookmark": bookmark })
        }
        DesktopRequest::DismissMigrationDeviceResetNotice => {
            json!({ "request": "dismiss_migration_device_reset_notice" })
        }
        DesktopRequest::DismissMigrationServersDecryptFailedNotice => {
            json!({ "request": "dismiss_migration_servers_decrypt_failed_notice" })
        }
        DesktopRequest::DeleteOldElectronData => {
            json!({ "request": "delete_old_electron_data" })
        }
        DesktopRequest::SetLaunchOnStartup(enabled) => {
            json!({ "request": "set_launch_on_startup", "enabled": enabled })
        }
        DesktopRequest::CheckForUpdates => json!({ "request": "check_for_updates" }),
        DesktopRequest::DownloadUpdate => json!({ "request": "download_update" }),
        DesktopRequest::RestartAndInstallUpdate => {
            json!({ "request": "restart_and_install_update" })
        }
        DesktopRequest::OpenExternalUrl(url) => {
            json!({ "request": "open_external_url", "url": url })
        }
    }
}

fn notification(spec: pylon_chat_api::NotificationSpec) -> NotificationRequest {
    NotificationRequest {
        key: spec.key,
        title: spec.title,
        body: spec.body,
        target: spec.target.map(|target| NotificationTarget {
            server: target.server,
            channel_id: target.channel_id.to_string(),
            is_dm: target.is_dm,
        }),
        force: spec.force,
    }
}

fn tray(state: pylon_client_state::TrayState) -> TrayState {
    TrayState {
        voice: match state.voice {
            TrayVoice::Idle => VoiceState::Idle,
            TrayVoice::Talking => VoiceState::Talking,
            TrayVoice::Muted => VoiceState::Muted,
            TrayVoice::Deafened => VoiceState::Deafened,
        },
        unread: state.unread,
    }
}

impl ClientApp {
    /// Keeps what an outcome asks for beyond calls until [`Self::carry_out_noted`]. The rest of
    /// it goes on as it is.
    pub(super) fn noted(&mut self, mut outcome: Outcome) -> Outcome {
        self.noted.chat.append(&mut outcome.chat);
        self.noted.files.append(&mut outcome.files);
        self.noted.desktop.append(&mut outcome.desktop);
        self.noted.activities.append(&mut outcome.activities);
        outcome
    }

    /// Does what was noted, in order, and what answers to it ask for in their turn.
    pub(super) fn carry_out_noted(
        &mut self,
        changed: &mut Changed,
        wake_at: &mut Option<Instant>,
        cx: &mut Context<Self>,
    ) {
        loop {
            let Outcome {
                chat,
                files,
                desktop,
                activities,
                ..
            } = mem::take(&mut self.noted);
            // Also when nothing is asked for: the session the rooms belong to can be over.
            self.carry_out_activities(activities);
            if chat.is_empty() && files.is_empty() && desktop.is_empty() {
                return;
            }
            if let Some(core) = &self.chat {
                for (epoch, command) in chat {
                    core.send(epoch, command);
                }
            }
            self.save(files);
            for request in desktop {
                let Some(answer) = self.ask_desktop(request, cx) else {
                    continue;
                };
                let answer = self.noted(answer);
                changed.insert(answer.changed);
                merge_wake(wake_at, answer.wake_at);
                for command in answer.commands {
                    self.send_command(command);
                }
            }
        }
    }

    pub(super) fn save(&self, files: Vec<FileWrite>) {
        if let Some(writer) = &self.desk.files {
            for file in files {
                writer.write(file);
            }
        }
    }

    /// Does one request. What comes back is the outcome of an answer that was there at once.
    fn ask_desktop(&mut self, request: DesktopRequest, cx: &mut Context<Self>) -> Option<Outcome> {
        self.desk.note(&request);
        match request {
            DesktopRequest::Title(title) => {
                self.in_window(cx, move |window, _| window.set_window_title(&title));
                return None;
            }
            DesktopRequest::ActivateWindow => {
                self.bring_window_forward(cx);
                return None;
            }
            DesktopRequest::ReadIdle => {
                let idle = self.desk.idle_for();
                return Some(
                    self.model
                        .host(HostChange::Idle(Some(idle)), Instant::now()),
                );
            }
            DesktopRequest::ReadPassword { bookmark } => return self.read_password(bookmark, cx),
            DesktopRequest::SavePassword { bookmark, password } => {
                self.save_password(&bookmark, &password, cx);
                return None;
            }
            DesktopRequest::ForgetPassword { bookmark } => {
                self.forget_password(bookmark, cx);
                return None;
            }
            DesktopRequest::DismissMigrationDeviceResetNotice => {
                self.persist_dismiss_device_reset_notice();
                return None;
            }
            DesktopRequest::DismissMigrationServersDecryptFailedNotice => {
                self.persist_dismiss_servers_decrypt_failed_notice();
                return None;
            }
            DesktopRequest::DeleteOldElectronData => {
                return self.handle_delete_old_electron_data_request(cx);
            }
            DesktopRequest::SetLaunchOnStartup(enabled) => {
                if let Err(err) = pylon_client_host::windows_install::set_launch_on_startup(enabled)
                {
                    tracing::warn!(%err, enabled, "failed to update launch on startup setting");
                    return Some(self.model.act(
                        Action::Desk(DeskAction::Say(format!(
                            "Could not update launch on startup: {err}"
                        ))),
                        Instant::now(),
                    ));
                }
                return Some(self.model.host(
                    HostChange::LaunchOnStartup(Some(
                        pylon_client_host::windows_install::launch_on_startup_enabled(),
                    )),
                    Instant::now(),
                ));
            }
            DesktopRequest::CheckForUpdates => {
                self.request_manual_update_check(cx);
                return None;
            }
            DesktopRequest::DownloadUpdate => {
                self.request_update_download(cx);
                return None;
            }
            DesktopRequest::RestartAndInstallUpdate => {
                self.request_restart_and_install_update(cx);
                return None;
            }
            DesktopRequest::OpenExternalUrl(url) => {
                if self.desk.log.is_none() {
                    self.open_link(&url, cx);
                }
                return None;
            }
            _ => {}
        }
        let services = self.desk.services.as_mut()?;
        match request {
            DesktopRequest::Notify(spec) => services.notify(notification(spec), cx),
            DesktopRequest::CloseNotification { key } => services.close_notification(&key, cx),
            DesktopRequest::Badge(count) => services.set_badge(count),
            DesktopRequest::Flash(on) => services.set_flashing(on),
            DesktopRequest::Tray(state) => services.set_tray(tray(state)),
            _ => {}
        }
        None
    }

    /// Has the system open a file that is on the disk.
    pub(super) fn hand_to_system(&mut self, path: &Path, cx: &mut Context<Self>) {
        let name = path.file_name().map(|name| name.to_string_lossy());
        self.desk
            .write_down(json!({ "request": "open_file", "name": name }));
        if let Some(services) = &mut self.desk.services {
            services.open_file(path, cx);
        }
    }

    /// Runs something on the main window once nothing else is using it.
    pub(super) fn in_window(
        &self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut gpui::Window, &mut gpui::App) + 'static,
    ) {
        let Some(window) = self.desk.window else {
            return;
        };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| run(window, cx));
        });
    }

    fn bring_window_forward(&mut self, cx: &mut Context<Self>) {
        let token = self.desk.activation_token.take();
        self.in_window(cx, move |window, cx| {
            if !activate_with_token(&*window, token.as_deref()) {
                window.activate_window();
                return;
            }
            // Nobody says so when a token is refused.
            let window = window.window_handle();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(ACTIVATION_WAIT).await;
                let _ = window.update(cx, |_, window, _| {
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                });
            })
            .detach();
        });
    }

    /// What the desktop told, as the model takes it. The tray's "Quit" is not among it: that is
    /// the program's own way out.
    pub(super) fn heard_from_desktop(
        &mut self,
        event: DesktopEvent,
        now: Instant,
    ) -> Option<Outcome> {
        let action = match event {
            DesktopEvent::Notification(event) => match event {
                NotificationEvent::Available(on) => {
                    return Some(self.model.host(HostChange::Notifications(on), now));
                }
                NotificationEvent::Shown { .. } => return None,
                NotificationEvent::NotShown { key, .. } | NotificationEvent::Closed { key, .. } => {
                    Action::Desk(DeskAction::NotificationGone { key })
                }
                NotificationEvent::Clicked {
                    key,
                    activation_token,
                    ..
                } => {
                    self.desk.activation_token = activation_token;
                    Action::Desk(DeskAction::NotificationClicked { key })
                }
            },
            DesktopEvent::Tray(event) => match event {
                TrayEvent::Open { activation_token } => {
                    self.desk.activation_token = activation_token;
                    Action::Desk(DeskAction::OpenWindow)
                }
                TrayEvent::ToggleMute => Action::ToggleMute,
                TrayEvent::ToggleDeafen => Action::ToggleDeafen,
                TrayEvent::Quit => return None,
            },
            DesktopEvent::StartedAgain(request) => {
                self.desk.activation_token = request.activation_token;
                Action::Desk(DeskAction::StartedAgain {
                    invite: request.invite.map(|invite| (invite.host, invite.code)),
                })
            }
        };
        Some(self.model.act(action, now))
    }

    // ── The window's place ─────────────────────────────────────────────────

    /// The window was moved, sized or maximised. `None`: it is minimised, and its bounds mean
    /// nothing.
    pub(crate) fn window_moved(&mut self, bounds: Option<WindowBounds>, cx: &mut Context<Self>) {
        if !self.model.core.settings.general.retain_window_bounds || self.quitting {
            return;
        }
        let now = cx.background_executor().now();
        let Some(at) = self.desk.bounds.changed(bounds, now) else {
            self.desk.bounds_timer = None;
            return;
        };
        let wait = at.saturating_duration_since(now);
        self.desk.bounds_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |app, cx| {
                if let Some(bounds) = app.desk.bounds.due(at) {
                    app.act(Action::SetWindowBounds(Some(bounds)), cx);
                }
            });
        }));
    }

    /// Saves a place that still waits to be saved.
    pub(super) fn save_window_place(&mut self, cx: &mut Context<Self>) {
        self.desk.bounds_timer = None;
        if let Some(bounds) = self.desk.bounds.flush() {
            self.act(Action::SetWindowBounds(Some(bounds)), cx);
        }
    }
}
