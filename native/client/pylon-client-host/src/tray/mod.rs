// The program's item in the system tray: an icon that shows the microphone's state and whether
// something is unread, a tooltip that says both, and a menu. A desktop without a tray has none,
// and that is no error.

use std::sync::Arc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
use windows as platform;

/// Width and height of the icons.
pub const ICON_SIZE: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceState {
    #[default]
    Idle,
    Talking,
    Muted,
    Deafened,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub voice: VoiceState,
    /// Conversations with something unread.
    pub unread: u32,
}

impl TrayState {
    pub fn tooltip(&self) -> String {
        let voice = match self.voice {
            VoiceState::Idle => "Pylon — mic active",
            VoiceState::Talking => "Pylon — talking",
            VoiceState::Muted => "Pylon — mic muted",
            VoiceState::Deafened => "Pylon — deafened",
        };
        match self.unread {
            0 => voice.into(),
            unread => format!("{voice} · {unread} unread"),
        }
    }

    /// `ICON_SIZE` rows from the top, 4 bytes a pixel: red, green, blue, alpha, not premultiplied.
    pub fn icon_rgba(&self) -> &'static [u8; ICON_SIZE * ICON_SIZE * 4] {
        match (self.voice, self.unread > 0) {
            (VoiceState::Idle, false) => include_bytes!("icons/idle.rgba"),
            (VoiceState::Idle, true) => include_bytes!("icons/idle-unread.rgba"),
            (VoiceState::Talking, false) => include_bytes!("icons/talking.rgba"),
            (VoiceState::Talking, true) => include_bytes!("icons/talking-unread.rgba"),
            (VoiceState::Muted, false) => include_bytes!("icons/muted.rgba"),
            (VoiceState::Muted, true) => include_bytes!("icons/muted-unread.rgba"),
            (VoiceState::Deafened, false) => include_bytes!("icons/deafened.rgba"),
            (VoiceState::Deafened, true) => include_bytes!("icons/deafened-unread.rgba"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    /// Bring the window forward: the icon was clicked, or "Open Pylon" chosen.
    Open {
        /// Lets a Wayland window take the focus, where the desktop gives one.
        activation_token: Option<String>,
    },
    ToggleMute,
    ToggleDeafen,
    Quit,
}

/// One line of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    Item(&'static str, TrayEvent),
    Separator,
}

/// The menu, top to bottom.
pub const MENU: [MenuEntry; 6] = [
    MenuEntry::Item(
        "Open Pylon",
        TrayEvent::Open {
            activation_token: None,
        },
    ),
    MenuEntry::Separator,
    MenuEntry::Item("Toggle Mute", TrayEvent::ToggleMute),
    MenuEntry::Item("Toggle Deafen", TrayEvent::ToggleDeafen),
    MenuEntry::Separator,
    MenuEntry::Item("Quit Pylon", TrayEvent::Quit),
];

/// The item in the tray, there until this is dropped.
pub struct Tray(platform::Tray);

impl Tray {
    /// `tell` is called on another thread and must not block.
    pub fn start(tell: Arc<dyn Fn(TrayEvent) + Send + Sync>) -> Self {
        Self(platform::Tray::start(tell))
    }

    pub fn set(&self, state: TrayState) {
        self.0.set(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_states() -> Vec<(&'static str, TrayState)> {
        let voices = [
            ("idle", VoiceState::Idle),
            ("talking", VoiceState::Talking),
            ("muted", VoiceState::Muted),
            ("deafened", VoiceState::Deafened),
        ];
        voices
            .iter()
            .flat_map(|&(name, voice)| [0, 3].map(|unread| (name, TrayState { voice, unread })))
            .collect()
    }

    #[test]
    fn the_tooltip_says_the_voice_state_and_what_is_unread() {
        let said: Vec<String> = all_states().iter().map(|(_, s)| s.tooltip()).collect();
        assert_eq!(
            said,
            [
                "Pylon — mic active",
                "Pylon — mic active · 3 unread",
                "Pylon — talking",
                "Pylon — talking · 3 unread",
                "Pylon — mic muted",
                "Pylon — mic muted · 3 unread",
                "Pylon — deafened",
                "Pylon — deafened · 3 unread",
            ]
        );
    }

    #[test]
    fn each_state_has_an_icon_of_its_own() {
        let states = all_states();
        for (n, (_, one)) in states.iter().enumerate() {
            for (_, other) in &states[n + 1..] {
                assert_ne!(one.icon_rgba(), other.icon_rgba(), "{one:?} {other:?}");
            }
        }
    }

    // When a picture changes this fails until icons/convert.py has run and its sums are here.
    #[test]
    fn the_icons_are_made_from_the_pictures_in_the_repository() {
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../resources/tray");
        let sums = [
            ("idle", 0x9e67_f23a_e90c_b1e4),
            ("idle-unread", 0x6207_6479_fdf0_42c4),
            ("talking", 0xbf87_43ca_9c2f_87e5),
            ("talking-unread", 0xcde3_250e_a2f0_49e5),
            ("muted", 0xff9e_4d56_7beb_df12),
            ("muted-unread", 0x77c5_f583_bbbd_ffac),
            ("deafened", 0x7673_05c7_733a_4525),
            ("deafened-unread", 0x59c0_a562_d4cf_335b_u64),
        ];
        for ((name, state), (sum_name, sum)) in all_states().into_iter().zip(sums) {
            let name = if state.unread > 0 {
                format!("{name}-unread")
            } else {
                name.to_owned()
            };
            assert_eq!(name, sum_name);
            let png = std::fs::read(folder.join(format!("tray-{name}.png"))).unwrap();
            let now = png.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, byte| {
                (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
            });
            assert_eq!(now, sum, "{name}: run icons/convert.py");
        }
    }
}
