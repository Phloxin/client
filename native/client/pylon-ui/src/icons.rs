use gpui::{Hsla, Pixels, Styled, Svg, svg};

/// Typed catalog of embedded vector icons (Tabler outline/filled and Pylon signal arcs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    // Outline icons
    Microphone,
    MicrophoneOff,
    Headphones,
    HeadphonesOff,
    ScreenShare,
    ScreenShareOff,
    Video,
    VideoOff,
    Settings,
    DoorExit,
    ShieldExclamation,
    Volume,
    Volume2,
    VolumeOff,
    MoodSilence,
    Phone,
    PhoneOff,
    AlertTriangle,
    Eye,
    EyeOff,
    Maximize,
    Minimize,
    ChevronUp,
    ChevronDown,
    ChevronRight,
    X,
    Check,
    LayoutGrid,
    Focus2,
    AdjustmentsHorizontal,
    DeviceDesktop,
    AppWindow,
    Search,

    // Filled icons
    MicrophoneFilled,
    VideoFilled,
    LockFilled,
    PlayerPlayFilled,
    PlayerPauseFilled,
    PhoneFilled,

    // Pylon signal strength icons (0 to 3 lit arc pairs)
    Signal0,
    Signal1,
    Signal2,
    Signal3,
}

impl Icon {
    /// Returns every icon in catalog order.
    pub const fn all() -> &'static [Icon] {
        &[
            Self::Microphone,
            Self::MicrophoneOff,
            Self::Headphones,
            Self::HeadphonesOff,
            Self::ScreenShare,
            Self::ScreenShareOff,
            Self::Video,
            Self::VideoOff,
            Self::Settings,
            Self::DoorExit,
            Self::ShieldExclamation,
            Self::Volume,
            Self::Volume2,
            Self::VolumeOff,
            Self::MoodSilence,
            Self::Phone,
            Self::PhoneOff,
            Self::AlertTriangle,
            Self::Eye,
            Self::EyeOff,
            Self::Maximize,
            Self::Minimize,
            Self::ChevronUp,
            Self::ChevronDown,
            Self::ChevronRight,
            Self::X,
            Self::Check,
            Self::LayoutGrid,
            Self::Focus2,
            Self::AdjustmentsHorizontal,
            Self::DeviceDesktop,
            Self::AppWindow,
            Self::Search,
            Self::MicrophoneFilled,
            Self::VideoFilled,
            Self::LockFilled,
            Self::PlayerPlayFilled,
            Self::PlayerPauseFilled,
            Self::PhoneFilled,
            Self::Signal0,
            Self::Signal1,
            Self::Signal2,
            Self::Signal3,
        ]
    }

    /// Selects the signal strength icon for a clamped 0..=3 level.
    pub const fn signal(level: u8) -> Self {
        match level {
            0 => Self::Signal0,
            1 => Self::Signal1,
            2 => Self::Signal2,
            _ => Self::Signal3,
        }
    }

    /// Asset path used by GPUI's `svg().path(...)` and `PylonAssets`.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Microphone => "icons/outline/microphone.svg",
            Self::MicrophoneOff => "icons/outline/microphone-off.svg",
            Self::Headphones => "icons/outline/headphones.svg",
            Self::HeadphonesOff => "icons/outline/headphones-off.svg",
            Self::ScreenShare => "icons/outline/screen-share.svg",
            Self::ScreenShareOff => "icons/outline/screen-share-off.svg",
            Self::Video => "icons/outline/video.svg",
            Self::VideoOff => "icons/outline/video-off.svg",
            Self::Settings => "icons/outline/settings.svg",
            Self::DoorExit => "icons/outline/door-exit.svg",
            Self::ShieldExclamation => "icons/outline/shield-exclamation.svg",
            Self::Volume => "icons/outline/volume.svg",
            Self::Volume2 => "icons/outline/volume-2.svg",
            Self::VolumeOff => "icons/outline/volume-off.svg",
            Self::MoodSilence => "icons/outline/mood-silence.svg",
            Self::Phone => "icons/outline/phone.svg",
            Self::PhoneOff => "icons/outline/phone-off.svg",
            Self::AlertTriangle => "icons/outline/alert-triangle.svg",
            Self::Eye => "icons/outline/eye.svg",
            Self::EyeOff => "icons/outline/eye-off.svg",
            Self::Maximize => "icons/outline/maximize.svg",
            Self::Minimize => "icons/outline/minimize.svg",
            Self::ChevronUp => "icons/outline/chevron-up.svg",
            Self::ChevronDown => "icons/outline/chevron-down.svg",
            Self::ChevronRight => "icons/outline/chevron-right.svg",
            Self::X => "icons/outline/x.svg",
            Self::Check => "icons/outline/check.svg",
            Self::LayoutGrid => "icons/outline/layout-grid.svg",
            Self::Focus2 => "icons/outline/focus-2.svg",
            Self::AdjustmentsHorizontal => "icons/outline/adjustments-horizontal.svg",
            Self::DeviceDesktop => "icons/outline/device-desktop.svg",
            Self::AppWindow => "icons/outline/app-window.svg",
            Self::Search => "icons/outline/search.svg",
            Self::MicrophoneFilled => "icons/filled/microphone.svg",
            Self::VideoFilled => "icons/filled/video.svg",
            Self::LockFilled => "icons/filled/lock.svg",
            Self::PlayerPlayFilled => "icons/filled/player-play.svg",
            Self::PlayerPauseFilled => "icons/filled/player-pause.svg",
            Self::PhoneFilled => "icons/filled/phone.svg",
            Self::Signal0 => "icons/signal-0.svg",
            Self::Signal1 => "icons/signal-1.svg",
            Self::Signal2 => "icons/signal-2.svg",
            Self::Signal3 => "icons/signal-3.svg",
        }
    }

    /// Raw embedded SVG bytes.
    pub const fn bytes(self) -> &'static [u8] {
        match self {
            Self::Microphone => include_bytes!("../assets/icons/outline/microphone.svg"),
            Self::MicrophoneOff => include_bytes!("../assets/icons/outline/microphone-off.svg"),
            Self::Headphones => include_bytes!("../assets/icons/outline/headphones.svg"),
            Self::HeadphonesOff => include_bytes!("../assets/icons/outline/headphones-off.svg"),
            Self::ScreenShare => include_bytes!("../assets/icons/outline/screen-share.svg"),
            Self::ScreenShareOff => include_bytes!("../assets/icons/outline/screen-share-off.svg"),
            Self::Video => include_bytes!("../assets/icons/outline/video.svg"),
            Self::VideoOff => include_bytes!("../assets/icons/outline/video-off.svg"),
            Self::Settings => include_bytes!("../assets/icons/outline/settings.svg"),
            Self::DoorExit => include_bytes!("../assets/icons/outline/door-exit.svg"),
            Self::ShieldExclamation => {
                include_bytes!("../assets/icons/outline/shield-exclamation.svg")
            }
            Self::Volume => include_bytes!("../assets/icons/outline/volume.svg"),
            Self::Volume2 => include_bytes!("../assets/icons/outline/volume-2.svg"),
            Self::VolumeOff => include_bytes!("../assets/icons/outline/volume-off.svg"),
            Self::MoodSilence => include_bytes!("../assets/icons/outline/mood-silence.svg"),
            Self::Phone => include_bytes!("../assets/icons/outline/phone.svg"),
            Self::PhoneOff => include_bytes!("../assets/icons/outline/phone-off.svg"),
            Self::AlertTriangle => include_bytes!("../assets/icons/outline/alert-triangle.svg"),
            Self::Eye => include_bytes!("../assets/icons/outline/eye.svg"),
            Self::EyeOff => include_bytes!("../assets/icons/outline/eye-off.svg"),
            Self::Maximize => include_bytes!("../assets/icons/outline/maximize.svg"),
            Self::Minimize => include_bytes!("../assets/icons/outline/minimize.svg"),
            Self::ChevronUp => include_bytes!("../assets/icons/outline/chevron-up.svg"),
            Self::ChevronDown => include_bytes!("../assets/icons/outline/chevron-down.svg"),
            Self::ChevronRight => include_bytes!("../assets/icons/outline/chevron-right.svg"),
            Self::X => include_bytes!("../assets/icons/outline/x.svg"),
            Self::Check => include_bytes!("../assets/icons/outline/check.svg"),
            Self::LayoutGrid => include_bytes!("../assets/icons/outline/layout-grid.svg"),
            Self::Focus2 => include_bytes!("../assets/icons/outline/focus-2.svg"),
            Self::AdjustmentsHorizontal => {
                include_bytes!("../assets/icons/outline/adjustments-horizontal.svg")
            }
            Self::DeviceDesktop => include_bytes!("../assets/icons/outline/device-desktop.svg"),
            Self::AppWindow => include_bytes!("../assets/icons/outline/app-window.svg"),
            Self::Search => include_bytes!("../assets/icons/outline/search.svg"),
            Self::MicrophoneFilled => include_bytes!("../assets/icons/filled/microphone.svg"),
            Self::VideoFilled => include_bytes!("../assets/icons/filled/video.svg"),
            Self::LockFilled => include_bytes!("../assets/icons/filled/lock.svg"),
            Self::PlayerPlayFilled => include_bytes!("../assets/icons/filled/player-play.svg"),
            Self::PlayerPauseFilled => include_bytes!("../assets/icons/filled/player-pause.svg"),
            Self::PhoneFilled => include_bytes!("../assets/icons/filled/phone.svg"),
            Self::Signal0 => include_bytes!("../assets/icons/signal-0.svg"),
            Self::Signal1 => include_bytes!("../assets/icons/signal-1.svg"),
            Self::Signal2 => include_bytes!("../assets/icons/signal-2.svg"),
            Self::Signal3 => include_bytes!("../assets/icons/signal-3.svg"),
        }
    }

    /// Resolves an asset path back to its typed `Icon`.
    pub fn from_path(path: &str) -> Option<Self> {
        Self::all().iter().copied().find(|i| i.path() == path)
    }

    /// Builds a GPUI SVG element sized to `size` and tinted with `color`.
    pub fn render(self, size: Pixels, color: impl Into<Hsla>) -> Svg {
        svg()
            .path(self.path())
            .size(size)
            .text_color(color)
            .flex_none()
    }
}

/// Convenience helper for creating a sized, tinted icon element.
pub fn icon(icon: Icon, size: Pixels, color: impl Into<Hsla>) -> Svg {
    icon.render(size, color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_icons_have_unique_paths_and_valid_svg_markup() {
        let mut seen = std::collections::BTreeSet::new();
        assert_eq!(Icon::all().len(), 43);
        for &ic in Icon::all() {
            assert!(seen.insert(ic.path()), "duplicate path: {}", ic.path());
            assert_eq!(Icon::from_path(ic.path()), Some(ic));
            let text = std::str::from_utf8(ic.bytes()).expect("SVG is UTF-8");
            assert!(text.contains("<svg"), "missing <svg in {}", ic.path());
            assert!(text.contains("</svg>"), "missing </svg> in {}", ic.path());
        }
    }

    #[test]
    fn signal_helper_clamps_levels() {
        assert_eq!(Icon::signal(0), Icon::Signal0);
        assert_eq!(Icon::signal(1), Icon::Signal1);
        assert_eq!(Icon::signal(2), Icon::Signal2);
        assert_eq!(Icon::signal(3), Icon::Signal3);
        assert_eq!(Icon::signal(9), Icon::Signal3);
    }
}
