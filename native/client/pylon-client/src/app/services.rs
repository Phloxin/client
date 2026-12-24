//! The desktop as the program uses it, behind one trait: the host's own services in a real run,
//! nothing at all in a run that must leave the desktop alone (a fixture, a test harness), and a
//! recorder in tests.

use std::{path::Path, sync::Arc, thread::JoinHandle, time::Duration};

use gpui::{App, Task};
#[cfg(target_os = "linux")]
use pylon_client_host::notifications::Notifications;
use pylon_client_host::{
    attention::Attention,
    awake::SystemAwake,
    idle::IdleTime,
    instance::FocusRequest,
    keychain::CredentialWrite,
    layer_glue::WindowHandles,
    notifications::{NotificationEvent, NotificationRequest},
    tray::{Tray, TrayEvent, TrayState},
};

/// What the desktop tells the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DesktopEvent {
    Notification(NotificationEvent),
    Tray(TrayEvent),
    /// The program was started again on the same data folder.
    StartedAgain(FocusRequest),
}

/// Called on any thread; must not block.
pub(crate) type TellDesktop = Arc<dyn Fn(DesktopEvent) + Send + Sync>;

/// What a keyring has under a key: the user name and the password.
pub(crate) type Credentials = Option<(String, Vec<u8>)>;

pub(crate) trait Services {
    /// Shows it in the place of the one with the same key.
    fn notify(&mut self, request: NotificationRequest, cx: &mut App);
    fn close_notification(&mut self, key: &str, cx: &mut App);
    fn set_badge(&mut self, count: u32);
    fn set_flashing(&mut self, on: bool);
    fn set_tray(&mut self, state: TrayState);
    fn set_system_awake(&mut self, on: bool);
    /// Has the system open a file in the program it has for its type.
    fn open_file(&mut self, path: &Path, cx: &mut App);
    /// How long the system has been without input. `None`: this desktop does not say.
    fn idle_for(&self) -> Option<Duration>;
    fn write_password(&mut self, write: &CredentialWrite, cx: &mut App)
    -> Task<Result<(), String>>;
    fn read_password(&mut self, key: &str, cx: &mut App) -> Task<Result<Credentials, String>>;
    fn delete_password(&mut self, key: &str, cx: &mut App) -> Task<Result<(), String>>;
    /// Takes everything of ours off the desktop. What waits for the desktop to confirm does so on
    /// the thread given back.
    fn stop(self: Box<Self>) -> Option<JoinHandle<()>>;
}

/// The host's services and GPUI's.
pub(crate) struct DesktopServices {
    #[cfg(target_os = "linux")]
    notifications: Notifications,
    tray: Tray,
    idle: IdleTime,
    attention: Attention,
    system_awake: SystemAwake,
}

impl DesktopServices {
    /// On the main window's thread, with the window there: on Windows the count and the flashing
    /// hang on its taskbar button.
    pub(crate) fn start(window: &WindowHandles, tell: &TellDesktop, cx: &mut App) -> Self {
        #[cfg(target_os = "linux")]
        let notifications = {
            let _ = cx;
            let tell = Arc::clone(tell);
            Notifications::start(Arc::new(move |event| {
                tell(DesktopEvent::Notification(event));
            }))
        };
        #[cfg(windows)]
        {
            let tell = Arc::clone(tell);
            cx.on_system_notification_response(move |response, _| {
                tell(DesktopEvent::Notification(NotificationEvent::Clicked {
                    key: response.tag.to_string(),
                    target: None,
                    activation_token: None,
                }));
            });
        }
        let tell = Arc::clone(tell);
        Self {
            #[cfg(target_os = "linux")]
            notifications,
            tray: Tray::start(Arc::new(move |event| tell(DesktopEvent::Tray(event)))),
            idle: IdleTime::start(),
            attention: Attention::start(Some(window.window)),
            system_awake: SystemAwake::new("Pylon is set to keep the system awake"),
        }
    }
}

impl Services for DesktopServices {
    #[cfg(target_os = "linux")]
    fn notify(&mut self, request: NotificationRequest, _: &mut App) {
        self.notifications.show(request);
    }

    #[cfg(windows)]
    fn notify(&mut self, request: NotificationRequest, cx: &mut App) {
        cx.show_system_notification(gpui::SystemNotification {
            tag: request.key.into(),
            title: request.title.into(),
            body: request.body.into(),
            actions: Vec::new(),
        });
    }

    #[cfg(target_os = "linux")]
    fn close_notification(&mut self, key: &str, _: &mut App) {
        self.notifications.close(key);
    }

    #[cfg(windows)]
    fn close_notification(&mut self, key: &str, cx: &mut App) {
        cx.dismiss_system_notification(key).detach();
    }

    fn set_badge(&mut self, count: u32) {
        self.attention.set_unread(count);
    }

    fn set_flashing(&mut self, on: bool) {
        self.attention.set_flashing(on);
    }

    fn set_tray(&mut self, state: TrayState) {
        self.tray.set(state);
    }

    fn set_system_awake(&mut self, on: bool) {
        self.system_awake.set(on);
    }

    fn open_file(&mut self, path: &Path, cx: &mut App) {
        cx.open_with_system(path);
    }

    fn idle_for(&self) -> Option<Duration> {
        self.idle.idle_for()
    }

    fn write_password(
        &mut self,
        write: &CredentialWrite,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let written = cx.write_credentials(
            &write.key,
            &write.username,
            write.password.expose().as_bytes(),
        );
        cx.spawn(async move |_| written.await.map_err(|err| err.to_string()))
    }

    fn read_password(&mut self, key: &str, cx: &mut App) -> Task<Result<Credentials, String>> {
        let read = cx.read_credentials(key);
        cx.spawn(async move |_| read.await.map_err(|err| err.to_string()))
    }

    fn delete_password(&mut self, key: &str, cx: &mut App) -> Task<Result<(), String>> {
        let deleted = cx.delete_credentials(key);
        cx.spawn(async move |_| deleted.await.map_err(|err| err.to_string()))
    }

    fn stop(self: Box<Self>) -> Option<JoinHandle<()>> {
        let Self {
            #[cfg(target_os = "linux")]
            notifications,
            tray,
            idle,
            attention,
            system_awake,
        } = *self;
        // These two go on the thread they were made on.
        #[cfg(windows)]
        drop((attention, system_awake));
        std::thread::Builder::new()
            .name("pylon-desk-end".into())
            .spawn(move || {
                drop((tray, idle));
                #[cfg(target_os = "linux")]
                drop((notifications, attention, system_awake));
            })
            .ok()
    }
}

/// Leaves the desktop alone, and has no keyring.
pub(crate) struct NoServices;

const NO_KEYRING: &str = "this run uses no keyring";

impl Services for NoServices {
    fn notify(&mut self, _: NotificationRequest, _: &mut App) {}
    fn close_notification(&mut self, _: &str, _: &mut App) {}
    fn set_badge(&mut self, _: u32) {}
    fn set_flashing(&mut self, _: bool) {}
    fn set_tray(&mut self, _: TrayState) {}
    fn set_system_awake(&mut self, _: bool) {}
    fn open_file(&mut self, _: &Path, _: &mut App) {}

    fn idle_for(&self) -> Option<Duration> {
        None
    }

    fn write_password(&mut self, _: &CredentialWrite, _: &mut App) -> Task<Result<(), String>> {
        Task::ready(Err(NO_KEYRING.into()))
    }

    fn read_password(&mut self, _: &str, _: &mut App) -> Task<Result<Credentials, String>> {
        Task::ready(Err(NO_KEYRING.into()))
    }

    fn delete_password(&mut self, _: &str, _: &mut App) -> Task<Result<(), String>> {
        Task::ready(Err(NO_KEYRING.into()))
    }

    fn stop(self: Box<Self>) -> Option<JoinHandle<()>> {
        None
    }
}
