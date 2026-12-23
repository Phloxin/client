use std::time::Instant;

use pylon_call_api::{
    AccountState, CallEnd, ClientId, DeviceTrouble, Directory, EventLink, KeyAction, KeyStatus,
    Notice, SignInError, VideoSource,
};

use crate::{ClientModel, VideoState};

/// Whether a device trouble applies to the microphone or the playback output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Input,
    Output,
}

/// Top-of-window banner, in strict priority order. Call-end reasons are never banners; they appear
/// under the channel row or the call bar instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub kind: BannerKind,
    pub text: String,
    pub action: Option<BannerAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    UpdateRequired,
    SessionEnded,
    AfterCrashes,
    SafeMode,
    VideoOff,
    VideoRestarting,
    VideoSoftware,
    EventReconnecting,
    RejoinedAfterCrash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerAction {
    TurnVideoOn,
    RetryVideo,
}

/// Computes the single highest-priority banner currently applicable, if any.
pub fn active_banner(model: &ClientModel, now: Instant) -> Option<Banner> {
    if let AccountState::SignedOut(Some(err)) = &model.core.account {
        match err {
            SignInError::UpdateRequired(_) => {
                return Some(Banner {
                    kind: BannerKind::UpdateRequired,
                    text: sign_in_error_text(err, &model.core.settings.interface.server),
                    action: None,
                });
            }
            SignInError::SessionExpired
            | SignInError::Kicked(_)
            | SignInError::ReplacedElsewhere
            | SignInError::Banned(_) => {
                return Some(Banner {
                    kind: BannerKind::SessionEnded,
                    text: sign_in_error_text(err, &model.core.settings.interface.server),
                    action: None,
                });
            }
            _ => {}
        }
    }

    if let Some(reason) = &model.host.start.after_crashes {
        return Some(Banner {
            kind: BannerKind::AfterCrashes,
            text: reason.clone(),
            action: None,
        });
    }

    match &model.host.video.state {
        VideoState::SafeMode => {
            return Some(Banner {
                kind: BannerKind::SafeMode,
                text: "Audio only: Pylon crashed twice".into(),
                action: Some(BannerAction::TurnVideoOn),
            });
        }
        VideoState::Off { .. } => {
            return Some(Banner {
                kind: BannerKind::VideoOff,
                text: "Video is off (audio continues)".into(),
                action: Some(BannerAction::RetryVideo),
            });
        }
        VideoState::Restarting => {
            return Some(Banner {
                kind: BannerKind::VideoRestarting,
                text: "Video is restarting…".into(),
                action: None,
            });
        }
        VideoState::Software { .. } => {
            return Some(Banner {
                kind: BannerKind::VideoSoftware,
                text: "Video runs in software after a graphics error".into(),
                action: None,
            });
        }
        VideoState::Running => {}
    }

    if matches!(
        model.core.account,
        AccountState::Online {
            link: EventLink::Reconnecting { .. } | EventLink::Offline,
            ..
        }
    ) {
        return Some(Banner {
            kind: BannerKind::EventReconnecting,
            text: "Reconnecting to the server…".into(),
            action: None,
        });
    }

    if model
        .ui
        .rejoined_banner_until
        .is_some_and(|until| now < until)
    {
        return Some(Banner {
            kind: BannerKind::RejoinedAfterCrash,
            text: "Rejoined after a crash".into(),
            action: None,
        });
    }

    None
}

/// User-facing error line for the sign-in screen and session-end banners.
pub fn sign_in_error_text(error: &SignInError, server: &str) -> String {
    match error {
        SignInError::BadServer(host) => {
            let target = if !host.is_empty() { host } else { server };
            if target.is_empty() {
                "Could not reach the server.".into()
            } else {
                format!("Could not reach {target}.")
            }
        }
        SignInError::WrongPassword => "Wrong user name or password.".into(),
        SignInError::Banned(reason) => {
            if reason.is_empty() {
                "You are banned from this server.".into()
            } else {
                format!("You are banned from this server: {reason}")
            }
        }
        SignInError::RateLimited => "Too many attempts. Wait a moment.".into(),
        SignInError::UpdateRequired(_) => {
            "This version of Pylon is no longer supported by the server.".into()
        }
        SignInError::SessionExpired => "Your session expired. Sign in again.".into(),
        SignInError::Kicked(reason) => {
            if reason.is_empty() {
                "You were disconnected by the server.".into()
            } else {
                format!("You were disconnected: {reason}")
            }
        }
        SignInError::ReplacedElsewhere => "Signed out because you signed in elsewhere.".into(),
        SignInError::Other(msg) => {
            if msg.is_empty() {
                "Sign in failed.".into()
            } else {
                msg.clone()
            }
        }
    }
}

/// Label for the primary sign-in button based on account state.
pub fn sign_in_button_label(account: &AccountState) -> &'static str {
    match account {
        AccountState::SigningIn => "Signing in…",
        AccountState::SignedOut(Some(SignInError::BadServer(_))) => "Try again",
        _ => "Sign in",
    }
}

/// User-facing error text shown under the channel row or call bar when a call ends abnormally.
/// Returns `None` for normal exits (`Left`, `SignedOut`).
pub fn call_end_text(end: &CallEnd) -> Option<String> {
    match end {
        CallEnd::Left | CallEnd::SignedOut => None,
        CallEnd::TakenOut => Some("You were disconnected from the voice channel.".into()),
        CallEnd::Kicked => Some("You were kicked from the server.".into()),
        CallEnd::Banned => Some("You were banned from the server.".into()),
        CallEnd::Replaced => Some("Voice session replaced by another connection.".into()),
        CallEnd::ChannelGone => Some("This channel is no longer available.".into()),
        CallEnd::GaveUp => Some("Lost connection to voice.".into()),
        CallEnd::JoinRefused { code, message } => {
            if !message.is_empty() {
                Some(message.clone())
            } else if !code.is_empty() {
                Some(format!("Could not join voice ({code})."))
            } else {
                Some("Could not join voice.".into())
            }
        }
        CallEnd::NoVoiceServer => Some("No voice server is available.".into()),
        CallEnd::UpdateRequired(_) => Some(
            "This version of Pylon can no longer join voice on this server; update to continue."
                .into(),
        ),
        CallEnd::Encryption(detail) => {
            if detail.is_empty() {
                Some("Couldn't set up encryption for this call.".into())
            } else {
                Some(format!(
                    "Couldn't set up encryption for this call: {detail}"
                ))
            }
        }
        CallEnd::Failed(msg) => {
            if msg.is_empty() {
                Some("Voice connection failed.".into())
            } else {
                Some(msg.clone())
            }
        }
    }
}

/// Remedy text for an audio input or output trouble.
pub fn device_trouble_text(trouble: &DeviceTrouble, kind: DeviceKind) -> String {
    match (kind, trouble) {
        (DeviceKind::Input, DeviceTrouble::UsingDefault { .. }) => {
            "Your selected microphone is unavailable. Using the default input device until it returns."
                .into()
        }
        (DeviceKind::Output, DeviceTrouble::UsingDefault { .. }) => {
            "Your selected output device is unavailable. Using the default output device until it returns."
                .into()
        }
        (DeviceKind::Input, DeviceTrouble::None_) => {
            "Your selected microphone is unavailable. Choose another in Settings → Audio.".into()
        }
        (DeviceKind::Output, DeviceTrouble::None_) => {
            "Your selected output device is unavailable. Choose another in Settings → Audio.".into()
        }
        (DeviceKind::Input, DeviceTrouble::InUse) => {
            "Your microphone is in use by another application.".into()
        }
        (DeviceKind::Output, DeviceTrouble::InUse) => {
            "Your output device is in use by another application.".into()
        }
        (DeviceKind::Input, DeviceTrouble::Denied) => {
            "Microphone access is blocked. Allow it in your system privacy settings.".into()
        }
        (DeviceKind::Output, DeviceTrouble::Denied) => {
            "Audio output access is blocked. Allow it in your system privacy settings.".into()
        }
        (DeviceKind::Input, DeviceTrouble::Failed(msg)) => {
            if msg.is_empty() {
                "The microphone could not be started.".into()
            } else {
                msg.clone()
            }
        }
        (DeviceKind::Output, DeviceTrouble::Failed(msg)) => {
            if msg.is_empty() {
                "Audio output could not be started.".into()
            } else {
                msg.clone()
            }
        }
    }
}

/// Human-readable text for a one-shot `Notice`.
pub fn notice_text(notice: &Notice, directory: &Directory) -> String {
    let client_name = |id: &ClientId| -> &str {
        directory
            .clients
            .get(id)
            .map(|c| c.name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("Unknown")
    };

    match notice {
        Notice::JoinFailed { text, .. } => {
            if text.is_empty() {
                "Could not join voice channel.".into()
            } else {
                text.clone()
            }
        }
        Notice::CallFailed { text, .. } => format!("Failed to start the call: {text}"),
        Notice::RingFailed { client, text } => {
            format!("Failed to ring {}: {text}", client_name(client))
        }
        Notice::NotAvailable(client) => format!("{} is not available", client_name(client)),
        Notice::RingLimited(msg) => {
            if msg.is_empty() {
                "You are ringing too often. Wait a moment.".into()
            } else {
                msg.clone()
            }
        }
        Notice::DeclineFailed(text) => format!("Failed to decline the call: {text}"),
        Notice::MissedCall { caller, .. } => format!("Missed call from {}", client_name(caller)),
        Notice::ShareEnded { source, reason } => match (source, reason.as_deref()) {
            (_, Some(msg)) if !msg.is_empty() => msg.to_owned(),
            (VideoSource::Screen, _) => "Stream ended because the shared window closed.".into(),
            (VideoSource::Camera, _) => "Camera stopped.".into(),
        },
        Notice::ShareSoundLost(reason) => {
            if reason.is_empty() {
                "Share audio stopped; video continues.".into()
            } else {
                format!("Share audio stopped: {reason}")
            }
        }
        Notice::ShareUnchanged { source, reason } => {
            let label = match source {
                VideoSource::Screen => "screen share",
                VideoSource::Camera => "camera",
            };
            if reason.is_empty() {
                format!("Could not change {label}.")
            } else {
                format!("Could not change {label}: {reason}")
            }
        }
        Notice::HiFiFailed(reason) => {
            if reason.is_empty() {
                "Could not switch to Hi-Fi voice.".into()
            } else {
                format!("Could not switch to Hi-Fi voice: {reason}")
            }
        }
        Notice::SettingsReset { kept_as } => {
            format!("Settings were reset; the previous file was kept as {kept_as}.")
        }
        Notice::SettingsNotSaved(reason) => {
            if reason.is_empty() {
                "Could not save settings.".into()
            } else {
                format!("Could not save settings: {reason}")
            }
        }
    }
}

/// Human-readable label for a keybind action.
pub fn key_action_label(action: KeyAction) -> &'static str {
    match action {
        KeyAction::Mute => "Mute",
        KeyAction::Deafen => "Deafen",
        KeyAction::Talk => "Talk",
    }
}

/// Status line shown under a keybind in Settings -> Keys.
pub fn key_status_text(status: &KeyStatus) -> String {
    match status {
        KeyStatus::Unassigned => String::new(),
        KeyStatus::Global {
            shown_as: Some(trigger),
        } if !trigger.is_empty() => {
            format!("Works everywhere. Your desktop shows it as {trigger}.")
        }
        KeyStatus::Global { shown_as: Some(_) } => {
            "Set the key in your desktop's shortcut settings.".into()
        }
        KeyStatus::Global { shown_as: None } => "Works everywhere.".into(),
        KeyStatus::Duplicate(other) => {
            format!("Already assigned to {}.", key_action_label(*other))
        }
        KeyStatus::Refused => {
            "Your desktop did not allow this. It works while Pylon has the focus.".into()
        }
        KeyStatus::NoPortal => {
            "This desktop has no global shortcuts. It works while Pylon has the focus.".into()
        }
        KeyStatus::Failed(msg) => {
            if msg.is_empty() {
                "Global shortcuts could not be started. It works while Pylon has the focus.".into()
            } else {
                msg.clone()
            }
        }
    }
}

/// Status line shown while microphone test playback is active in Settings -> Audio.
pub fn mic_test_status_text(gate_enabled: bool, gate_open: bool) -> &'static str {
    if !gate_enabled {
        "Gate disabled"
    } else if gate_open {
        "Audio transmitting"
    } else {
        "Audio filtered"
    }
}
