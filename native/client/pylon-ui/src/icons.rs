use gpui::{Hsla, Pixels, Styled, Svg, svg};

/// Declares the catalog: one line per icon gives its variant, asset path and embedded bytes.
macro_rules! icons {
    ($($(#[$doc:meta])* $name:ident => $file:literal,)+) => {
        /// Typed catalog of embedded vector icons (Tabler outline/filled and Pylon signal arcs).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon {
            $($(#[$doc])* $name,)+
        }

        impl Icon {
            /// Returns every icon in catalog order.
            pub const fn all() -> &'static [Icon] {
                &[$(Self::$name,)+]
            }

            /// Asset path used by GPUI's `svg().path(...)` and `PylonAssets`.
            pub const fn path(self) -> &'static str {
                match self {
                    $(Self::$name => concat!("icons/", $file, ".svg"),)+
                }
            }

            /// Raw embedded SVG bytes.
            pub const fn bytes(self) -> &'static [u8] {
                match self {
                    $(Self::$name => {
                        include_bytes!(concat!("../assets/icons/", $file, ".svg"))
                    })+
                }
            }
        }
    };
}

icons! {
    Microphone => "outline/microphone",
    MicrophoneOff => "outline/microphone-off",
    Headphones => "outline/headphones",
    HeadphonesOff => "outline/headphones-off",
    ScreenShare => "outline/screen-share",
    ScreenShareOff => "outline/screen-share-off",
    Video => "outline/video",
    VideoOff => "outline/video-off",
    Settings => "outline/settings",
    DoorExit => "outline/door-exit",
    ShieldExclamation => "outline/shield-exclamation",
    Volume => "outline/volume",
    Volume2 => "outline/volume-2",
    VolumeOff => "outline/volume-off",
    MoodSilence => "outline/mood-silence",
    Phone => "outline/phone",
    PhoneOff => "outline/phone-off",
    AlertTriangle => "outline/alert-triangle",
    Eye => "outline/eye",
    EyeOff => "outline/eye-off",
    Maximize => "outline/maximize",
    Minimize => "outline/minimize",
    ChevronUp => "outline/chevron-up",
    ChevronDown => "outline/chevron-down",
    ChevronRight => "outline/chevron-right",
    X => "outline/x",
    Check => "outline/check",
    LayoutGrid => "outline/layout-grid",
    Focus2 => "outline/focus-2",
    AdjustmentsHorizontal => "outline/adjustments-horizontal",
    DeviceDesktop => "outline/device-desktop",
    AppWindow => "outline/app-window",
    Search => "outline/search",
    Activity => "outline/activity",
    Adjustments => "outline/adjustments",
    AlignLeft2 => "outline/align-left-2",
    ArrowBackUp => "outline/arrow-back-up",
    ArrowBarToRight => "outline/arrow-bar-to-right",
    ArrowDown => "outline/arrow-down",
    ArrowUp => "outline/arrow-up",
    Ban => "outline/ban",
    Bell => "outline/bell",
    BellRinging => "outline/bell-ringing",
    BreadOff => "outline/bread-off",
    Broadcast => "outline/broadcast",
    Cards => "outline/cards",
    Chalkboard => "outline/chalkboard",
    Checkbox => "outline/checkbox",
    Chess => "outline/chess",
    ChevronLeft => "outline/chevron-left",
    CircleCheck => "outline/circle-check",
    Circles => "outline/circles",
    Clock => "outline/clock",
    ClockStop => "outline/clock-stop",
    Clover => "outline/clover",
    CornerDownLeft => "outline/corner-down-left",
    Copy => "outline/copy",
    DeviceDesktopOff => "outline/device-desktop-off",
    DeviceGamepad2 => "outline/device-gamepad-2",
    DeviceTv => "outline/device-tv",
    Dots => "outline/dots",
    Download => "outline/download",
    ExternalLink => "outline/external-link",
    File => "outline/file",
    FileText => "outline/file-text",
    Files => "outline/files",
    Filter => "outline/filter",
    HandFinger => "outline/hand-finger",
    HourglassLow => "outline/hourglass-low",
    Inbox => "outline/inbox",
    InfoCircle => "outline/info-circle",
    Key => "outline/key",
    Keyboard => "outline/keyboard",
    LayoutColumns => "outline/layout-columns",
    LayoutRows => "outline/layout-rows",
    Link => "outline/link",
    Loader2 => "outline/loader-2",
    Lock => "outline/lock",
    Message => "outline/message",
    Message2 => "outline/message-2",
    Minus => "outline/minus",
    MoodPlus => "outline/mood-plus",
    MoodSmile => "outline/mood-smile",
    Movie => "outline/movie",
    Music => "outline/music",
    Palette => "outline/palette",
    Paperclip => "outline/paperclip",
    Pencil => "outline/pencil",
    PhoneCall => "outline/phone-call",
    PhoneEnd => "outline/phone-end",
    Photo => "outline/photo",
    PhotoOff => "outline/photo-off",
    PhotoUp => "outline/photo-up",
    PhotoX => "outline/photo-x",
    Pin => "outline/pin",
    PinnedOff => "outline/pinned-off",
    PlayerPlay => "outline/player-play",
    PlayerStop => "outline/player-stop",
    PlugConnectedX => "outline/plug-connected-x",
    Plus => "outline/plus",
    PokerChip => "outline/poker-chip",
    Refresh => "outline/refresh",
    Scale => "outline/scale",
    Server => "outline/server",
    Spade => "outline/spade",
    Spy => "outline/spy",
    Square => "outline/square",
    SquareX => "outline/square-x",
    TicTac => "outline/tic-tac",
    Trash => "outline/trash",
    Trophy => "outline/trophy",
    User => "outline/user",
    UserCheck => "outline/user-check",
    UserShield => "outline/user-shield",
    UserX => "outline/user-x",
    Users => "outline/users",
    UsersGroup => "outline/users-group",
    Volume4 => "outline/volume-4",
    World => "outline/world",
    ZoomIn => "outline/zoom-in",
    ZoomReset => "outline/zoom-reset",

    MicrophoneFilled => "filled/microphone",
    VideoFilled => "filled/video",
    LockFilled => "filled/lock",
    PlayerPlayFilled => "filled/player-play",
    PlayerPauseFilled => "filled/player-pause",
    PhoneFilled => "filled/phone",
    BreadFilled => "filled/bread",
    DiamondsFilled => "filled/diamonds",
    MessageCircleFilled => "filled/message-circle",
    PinFilled => "filled/pin",
    PointFilled => "filled/point",

    /// A person's status as a dot 10 pixels wide at 16: filled for online and away.
    StatusDot => "status-dot",
    /// Do not disturb: the dot with a bar cut out of it.
    StatusDnd => "status-dnd",
    /// Invisible: a ring.
    StatusInvisible => "status-invisible",

    /// No signal arc lit.
    Signal0 => "signal-0",
    /// One of three signal arcs lit.
    Signal1 => "signal-1",
    /// Two of three signal arcs lit.
    Signal2 => "signal-2",
    /// All three signal arcs lit.
    Signal3 => "signal-3",
}

impl Icon {
    /// Selects the signal strength icon for a clamped 0..=3 level.
    pub const fn signal(level: u8) -> Self {
        match level {
            0 => Self::Signal0,
            1 => Self::Signal1,
            2 => Self::Signal2,
            _ => Self::Signal3,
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
        assert_eq!(Icon::all().len(), 139);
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
