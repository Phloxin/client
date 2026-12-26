//! What the model asks of the program around it, beyond the commands for the two cores: things of
//! the desktop, and files to write. Plain data; the program does it.

use pylon_call_api::Secret;
use pylon_chat_api::{Bookmark, NotificationSpec};
use serde::{Deserialize, Serialize};

use crate::chat::desk::{AttentionEffect, BookmarkFile, DesktopEffect, DraftFile, NotifyEffect};
use crate::chat::layout::SavedLayouts;

/// What the tray's icon says about our voice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TrayVoice {
    #[default]
    Idle,
    Talking,
    Muted,
    Deafened,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct TrayState {
    pub voice: TrayVoice,
    /// The conversations waiting, 0 with the badge switched off.
    pub unread: u32,
}

/// One thing for the desktop to do. Several are done in the order given.
#[derive(Debug, Clone)]
pub enum DesktopRequest {
    /// Takes the place of one with the same key.
    Notify(NotificationSpec),
    CloseNotification {
        key: String,
    },
    /// The number on the program's icon; 0 takes it away.
    Badge(u32),
    /// The taskbar button's flashing.
    Flash(bool),
    Tray(TrayState),
    /// The window's title.
    Title(String),
    /// Restore the window if it is minimised, and bring it to the front.
    ActivateWindow,
    /// Read how long the system has been without input and answer with `HostChange::Idle`.
    ReadIdle,
    /// Look a bookmark's password up in the keyring and answer with
    /// `ServerAction::PasswordRead`.
    ReadPassword {
        bookmark: String,
    },
    /// Keep this password for the bookmark, in the place of an earlier one.
    SavePassword {
        bookmark: Bookmark,
        password: Secret,
    },
    ForgetPassword {
        bookmark: String,
    },
    /// Persist dismissal of the one-time Electron audio-device reset notice to `migration.json`.
    DismissMigrationDeviceResetNotice,
    /// Persist dismissal of the one-time Electron `servers.json` decrypt failure notice.
    DismissMigrationServersDecryptFailedNotice,
    /// Delete the recorded old Electron data folder after migration reached `Done`.
    DeleteOldElectronData,
    /// Enable or disable launching Pylon on Windows sign-in.
    SetLaunchOnStartup(bool),
    /// Manually check for a native update.
    CheckForUpdates,
    /// Download the currently available native update package.
    DownloadUpdate,
    /// Write `pending-update.json` (`restart: true`) and exit cleanly for supervisor apply.
    RestartAndInstallUpdate,
    /// Open a verified external URL (such as release notes) in the system browser.
    OpenExternalUrl(String),
}

impl DesktopRequest {
    /// Whether it changes what the desktop shows, and is not a question or the keyring's.
    pub(crate) fn is_shown(&self) -> bool {
        !matches!(
            self,
            Self::ReadIdle
                | Self::ReadPassword { .. }
                | Self::SavePassword { .. }
                | Self::ForgetPassword { .. }
                | Self::DismissMigrationDeviceResetNotice
                | Self::DismissMigrationServersDecryptFailedNotice
                | Self::DeleteOldElectronData
                | Self::SetLaunchOnStartup(_)
                | Self::CheckForUpdates
                | Self::DownloadUpdate
                | Self::RestartAndInstallUpdate
                | Self::OpenExternalUrl(_)
        )
    }
}

impl From<DesktopEffect> for DesktopRequest {
    fn from(effect: DesktopEffect) -> Self {
        match effect {
            DesktopEffect::Notify(NotifyEffect::Show { spec, .. }) => Self::Notify(spec),
            DesktopEffect::Notify(NotifyEffect::Close { key, .. }) => {
                Self::CloseNotification { key }
            }
            DesktopEffect::Attention(AttentionEffect::Badge(count)) => Self::Badge(count),
            DesktopEffect::Attention(AttentionEffect::Flash(on)) => Self::Flash(on),
        }
    }
}

/// What was last chosen in the players of videos, for the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityPlayer {
    /// 0 to 100
    pub volume: u8,
    pub muted: bool,
    pub subtitles: bool,
}

impl Default for ActivityPlayer {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            subtitles: false,
        }
    }
}

impl ActivityPlayer {
    pub(crate) fn clamped(self) -> Self {
        Self {
            volume: self.volume.min(100),
            ..self
        }
    }
}

/// A file to write in the data folder, whole. The program turns it into JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum FileWrite {
    Drafts(DraftFile),
    Bookmarks(BookmarkFile),
    /// Every server's tabs.
    TabLayouts(SavedLayouts),
    ActivityPlayer(ActivityPlayer),
}

impl FileWrite {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Drafts(_) => "drafts.json",
            Self::Bookmarks(_) => "bookmarks.json",
            Self::TabLayouts(_) => "tab-layout.json",
            Self::ActivityPlayer(_) => "activity-player.json",
        }
    }
}

/// What those files held when the program started. One that was missing or unreadable is left at
/// its default.
#[derive(Debug, Clone, Default)]
pub struct StoredFiles {
    pub drafts: DraftFile,
    pub bookmarks: BookmarkFile,
    pub layouts: SavedLayouts,
    pub activity_player: ActivityPlayer,
}
