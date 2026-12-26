//! Auto-updater state and user actions exposed to settings and launch-prompt views.

/// Summarizes how this installation can apply updates without leaking host-layer paths into UI
/// state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum InstallCapability {
    /// Windows NSIS, writable AppImage, or `.deb`: supports in-app download and install.
    AutoInstall,
    /// AppImage located in a directory that cannot be written to.
    ReadOnlyAppImage { reason: String },
    /// Nix store installation (updated through the Nix flake; notify-only).
    Nix,
    /// Development build or unrecognized installation (notify-only).
    #[default]
    NotifyOnly,
}

impl InstallCapability {
    /// Whether the updater can download and install packages automatically on this build.
    pub fn can_auto_install(&self) -> bool {
        matches!(self, Self::AutoInstall)
    }

    /// Explanation when automatic installation is unavailable because an AppImage folder is read-only.
    pub fn read_only_reason(&self) -> Option<&str> {
        match self {
            Self::ReadOnlyAppImage { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// Lifecycle state of the native auto-updater.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        /// Installer byte size when an auto-installable platform artifact is present.
        size: Option<u64>,
        notes_url: String,
        can_install: bool,
        read_only_reason: Option<String>,
    },
    UnsupportedSchema {
        releases_url: String,
    },
    Downloading {
        version: String,
        downloaded: u64,
        total: u64,
    },
    Downloaded {
        version: String,
        notes_url: String,
    },
    Error {
        message: String,
    },
}

/// Auto-updater state reported by the host program (`model.host.updater`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdaterHost {
    /// Current client version string (e.g. `"0.1.0"`).
    pub current_version: String,
    /// Whether this installation supports automatic install or is notify-only.
    pub install: InstallCapability,
    /// Current update check / download status.
    pub status: UpdateStatus,
    /// `true` when the silent startup check found an update and the user has not dismissed it.
    pub launch_prompt_visible: bool,
    /// Set when the supervisor relaunched the previous worker after an update install failed or
    /// was cancelled.
    pub apply_error_banner: Option<String>,
}

impl UpdaterHost {
    /// Returns the verified release notes or releases page URL for the current status, if any.
    pub fn release_notes_url(&self) -> Option<&str> {
        match &self.status {
            UpdateStatus::Available { notes_url, .. }
            | UpdateStatus::Downloaded { notes_url, .. } => Some(notes_url.as_str()),
            UpdateStatus::UnsupportedSchema { releases_url } => Some(releases_url.as_str()),
            _ => None,
        }
    }
}

/// User actions for the native auto-updater.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UpdaterAction {
    /// Manually check for updates (surfaces errors in `UpdaterHost::status`).
    CheckForUpdates,
    /// Download the currently available update package.
    DownloadUpdate,
    /// Write `pending-update.json` (`restart: true`) and exit cleanly so the supervisor installs it.
    RestartAndInstall,
    /// Dismiss the launch update prompt modal; when `dont_show_again` is `true`, disables
    /// `general.check_updates_on_launch` and persists settings.
    DismissLaunchPrompt { dont_show_again: bool },
    /// Open the verified release notes or releases page URL in the user's browser.
    OpenReleaseNotes,
    /// Dismiss the banner shown after a failed or cancelled update installation.
    DismissApplyErrorBanner,
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use pylon_call_api::ClientCommand;

    use crate::{
        Action, Changed, ClientModel, DesktopRequest, HostChange, InstallCapability, UpdateStatus,
        UpdaterAction, UpdaterHost,
    };

    #[test]
    fn updater_actions_emit_expected_desktop_requests_and_update_state() {
        let now = Instant::now();
        let mut model = ClientModel::new();

        // CheckForUpdates emits desktop request while idle.
        let out = model.act(Action::Updater(UpdaterAction::CheckForUpdates), now);
        assert!(
            out.desktop
                .iter()
                .any(|r| matches!(r, DesktopRequest::CheckForUpdates))
        );

        // Seed an Available update with launch prompt visible.
        let out = model.host(
            HostChange::Updater(UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Available {
                    version: "0.2.1".into(),
                    size: Some(1024),
                    notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                    can_install: true,
                    read_only_reason: None,
                },
                launch_prompt_visible: true,
                apply_error_banner: Some("The update was cancelled.".into()),
            }),
            now,
        );
        assert!(
            out.changed
                .contains(Changed::SETTINGS | Changed::OVERLAY | Changed::BANNER)
        );

        // OpenReleaseNotes emits OpenExternalUrl with verified notes_url.
        let out = model.act(Action::Updater(UpdaterAction::OpenReleaseNotes), now);
        assert!(out.desktop.iter().any(|r| matches!(
            r,
            DesktopRequest::OpenExternalUrl(u)
                if u == "https://github.com/Phloxin/client/releases/tag/v0.2.1"
        )));

        // DismissApplyErrorBanner clears the banner.
        let out = model.act(Action::Updater(UpdaterAction::DismissApplyErrorBanner), now);
        assert!(out.changed.contains(Changed::BANNER));
        assert_eq!(model.host.updater.apply_error_banner, None);

        // Escape closes the launch prompt modal.
        let out = model.act(Action::Escape, now);
        assert!(out.changed.contains(Changed::OVERLAY));
        assert!(!model.host.updater.launch_prompt_visible);

        // DismissLaunchPrompt with dont_show_again persists general.check_updates_on_launch = false.
        model.host.updater.launch_prompt_visible = true;
        assert!(model.core.settings.general.check_updates_on_launch);
        let out = model.act(
            Action::Updater(UpdaterAction::DismissLaunchPrompt {
                dont_show_again: true,
            }),
            now,
        );
        assert!(!model.host.updater.launch_prompt_visible);
        assert!(!model.core.settings.general.check_updates_on_launch);
        assert!(out.commands.iter().any(|c| matches!(
            c,
            ClientCommand::SetGeneral(g) if !g.check_updates_on_launch
        )));

        // DownloadUpdate emits DesktopRequest::DownloadUpdate when Available and installable.
        let out = model.act(Action::Updater(UpdaterAction::DownloadUpdate), now);
        assert!(
            out.desktop
                .iter()
                .any(|r| matches!(r, DesktopRequest::DownloadUpdate))
        );

        // RestartAndInstall only fires when status is Downloaded.
        let out = model.act(Action::Updater(UpdaterAction::RestartAndInstall), now);
        assert!(out.desktop.is_empty());

        let _ = model.host(
            HostChange::Updater(UpdaterHost {
                status: UpdateStatus::Downloaded {
                    version: "0.2.1".into(),
                    notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                },
                ..model.host.updater.clone()
            }),
            now,
        );
        let out = model.act(Action::Updater(UpdaterAction::RestartAndInstall), now);
        assert!(
            out.desktop
                .iter()
                .any(|r| matches!(r, DesktopRequest::RestartAndInstallUpdate))
        );
    }
}
