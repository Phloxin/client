// Desktop notifications, each under a key of the caller's: a second one with the same key replaces
// the first, and a key can be closed again when what it told of is over. All are silent, since the
// program plays its own sounds, and none asks the desktop to break through its Do Not Disturb.
//
// Whether an event deserves a notification is the caller's question. Nothing here blocks: what
// became of a notification comes back through the function given to `start`.

use std::sync::Arc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod private_bus;
#[cfg(target_os = "linux")]
pub(crate) mod session_bus;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
use windows as platform;

/// The most notifications that are on the desktop at once: one more closes the oldest.
pub const LIVE_MAX: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationRequest {
    /// What it is about ("dm:<channel>", "call:<channel>").
    pub key: String,
    pub title: String,
    /// Plain text: anything in it that looks like markup is shown as it is written.
    pub body: String,
    /// Handed back with a click.
    pub target: Option<NotificationTarget>,
    /// Shown whatever the settings say (their "Send test"). For the caller's own gate: everything
    /// that reaches `show` is shown.
    pub force: bool,
}

/// What a click opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationTarget {
    pub server: String,
    pub channel_id: String,
    pub is_dm: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationEvent {
    /// Whether the desktop shows notifications: told once after the start and at every change.
    Available(bool),
    Shown {
        key: String,
    },
    NotShown {
        key: String,
        why: NotShown,
    },
    /// The user clicked it, and it is gone.
    Clicked {
        key: String,
        target: Option<NotificationTarget>,
        /// Lets a Wayland window take the focus, where the desktop gives one.
        activation_token: Option<String>,
    },
    /// It is gone without a click, and not by `close` or `close_all`.
    Closed {
        key: String,
        why: Closed,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotShown {
    /// Nothing on this desktop shows notifications.
    Unavailable,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    Expired,
    Dismissed,
    /// Closed here to make room for a newer one.
    Evicted,
    /// The desktop's notification service ended, or closed it for a reason of its own.
    ByDesktop,
}

/// The notifications of this program. Dropping it closes those that are still shown.
pub struct Notifications(platform::Notifications);

impl Notifications {
    /// `tell` is called on another thread and must not block.
    pub fn start(tell: Arc<dyn Fn(NotificationEvent) + Send + Sync>) -> Self {
        Self(platform::Notifications::start(tell))
    }

    /// Shows it in the place of the one with the same key, if that is still there.
    pub fn show(&self, request: NotificationRequest) {
        self.0.show(request);
    }

    pub fn close(&self, key: &str) {
        self.0.close(key);
    }

    pub fn close_all(&self) {
        self.0.close_all();
    }
}
