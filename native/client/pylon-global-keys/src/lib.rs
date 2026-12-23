// Keys that act on a call whether or not the client has the focus, on Windows and Linux.

pub mod matcher;
pub mod win_input;
pub mod xdg_trigger;

#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(windows)]
mod windows;

use std::sync::Arc;

use pylon_call_api::{KeyEvent, KeySettings, StoredInputMode};
use raw_window_handle::RawWindowHandle;

pub use crate::{
    matcher::{
        ACTIONS, CROSS_SOURCE_DEDUP_WINDOW, ComboMatcher, KeySource, KeySourceMerger,
        MatcherSetResult, Modifiers, SlotAssignment, resolve_assignments,
    },
    xdg_trigger::{is_wayland_portal_supported, key_name_to_xkb, to_xdg_trigger},
};

/// Optional parent window handle passed to desktop shortcut dialogs on Linux.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ParentWindow {
    #[default]
    None,
    /// X11 window XID.
    X11(u64),
    /// Wayland `xdg-foreign` exported surface handle.
    Wayland(String),
}

impl ParentWindow {
    pub fn none() -> Self {
        Self::None
    }

    pub fn from_raw(handle: RawWindowHandle) -> Self {
        match handle {
            #[allow(clippy::unnecessary_cast)] // c_ulong is u32 on Windows and u64 on 64-bit Unix
            RawWindowHandle::Xlib(h) => Self::X11(h.window as u64),
            RawWindowHandle::Xcb(h) => Self::X11(u64::from(h.window.get())),
            _ => Self::None,
        }
    }
}

impl From<RawWindowHandle> for ParentWindow {
    fn from(handle: RawWindowHandle) -> Self {
        Self::from_raw(handle)
    }
}

#[cfg(target_os = "linux")]
use crate::wayland::PlatformBackend;
#[cfg(windows)]
use crate::windows::PlatformBackend;

#[cfg(not(any(target_os = "linux", windows)))]
struct PlatformBackend {
    tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
}

#[cfg(not(any(target_os = "linux", windows)))]
impl PlatformBackend {
    fn start(
        _app_id: &'static str,
        _parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
    ) -> Self {
        Self { tell }
    }

    fn set(&self, keys: &KeySettings, input_mode: StoredInputMode) {
        use pylon_call_api::KeyStatus;
        for (action, slot) in resolve_assignments(keys, input_mode) {
            let status = match slot {
                SlotAssignment::Unassigned => KeyStatus::Unassigned,
                SlotAssignment::Duplicate(other) => KeyStatus::Duplicate(other),
                SlotAssignment::Bound(_) => {
                    KeyStatus::Failed("Global shortcuts are not supported on this platform".into())
                }
            };
            (self.tell)(KeyEvent::Status(action, status));
        }
    }

    fn capture(&self, _on: bool) -> bool {
        false
    }
}

/// System-wide key listener running on its own `pylon-keys` thread.
pub struct GlobalKeys {
    backend: PlatformBackend,
}

impl GlobalKeys {
    /// Starts the platform global-keys backend. Never blocks; errors arrive as [`KeyEvent::Status`].
    /// `app_id` is the installed `.desktop` file identifier (unused on Windows).
    pub fn start(
        app_id: &'static str,
        parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
    ) -> Self {
        Self {
            backend: PlatformBackend::start(app_id, parent, tell),
        }
    }

    /// Starts the Linux portal backend against an explicit D-Bus address (used for private-bus
    /// integration tests without touching the user's session bus).
    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    pub fn start_with_bus_address(
        app_id: &'static str,
        parent: ParentWindow,
        tell: Arc<dyn Fn(KeyEvent) + Send + Sync>,
        bus_address: String,
    ) -> Self {
        Self {
            backend: PlatformBackend::start_on_address(app_id, parent, tell, bus_address),
        }
    }

    /// Updates the bound key combinations and current input mode.
    pub fn set(&self, keys: &KeySettings, input_mode: StoredInputMode) {
        self.backend.set(keys, input_mode);
    }

    /// Enables or cancels global key capture.
    ///
    /// Returns `true` on Windows when raw input is active (the next combination arrives as
    /// [`KeyEvent::Captured`]). Returns `false` on Linux or if raw input is unavailable, meaning
    /// the caller should capture from the focused window.
    pub fn capture(&self, on: bool) -> bool {
        self.backend.capture(on)
    }
}
