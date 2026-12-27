// The data of `settings.json`. Values are stored directly on their native scales. Reading and
// writing the file is the call core's.

use std::collections::BTreeMap;

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, DeserializeOwned, IgnoredAny, IntoDeserializer, value::StrDeserializer},
};

use crate::{Cue, KeyCombo, PreferredCodec};

/// Current on-disk schema version for `settings.json`. A new field has a default and leaves it as
/// it is.
pub const SETTINGS_VERSION: u32 = 1;

/// The level a microphone has to reach for the gate to open, on the scale `0.0..=100.0`. The
/// capture chain's own default, repeated here because this crate is built without it.
const DEFAULT_GATE_THRESHOLD: f32 = 15.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredProfile {
    #[default]
    Speech,
    Hifi,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredNoiseSuppression {
    Off,
    #[default]
    Rnnoise,
    Standard,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredEchoReference {
    #[default]
    Own,
    Loopback,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredInputMode {
    #[default]
    VoiceActivity,
    /// The microphone is on while the talk key is held.
    PushToTalk,
    /// Each press of the talk key turns the microphone on or off.
    ToggleToTalk,
}

fn default_device_str() -> String {
    "default".into()
}

fn default_one() -> f32 {
    1.0
}

fn default_gate_threshold() -> f32 {
    DEFAULT_GATE_THRESHOLD
}

fn default_share_fps() -> u32 {
    30
}

fn default_share_bitrate_kbps() -> u32 {
    10_000
}

fn default_share_height() -> u32 {
    1080
}

fn default_share_codec() -> PreferredCodec {
    PreferredCodec::Automatic
}

fn default_amount() -> f32 {
    50.0
}

fn default_true() -> bool {
    true
}

/// User-configured stream attenuation settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AttenuationSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Reduction percentage (`0.0..=100.0`). `0` lowers nothing; `100` mutes stream audio.
    #[serde(default = "default_amount")]
    pub amount: f32,
    /// Duck stream audio when audible remote peers speak.
    #[serde(default = "default_true")]
    pub others: bool,
    /// Duck stream audio when the local user speaks.
    #[serde(default)]
    pub self_speaking: bool,
}

impl Default for AttenuationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            amount: default_amount(),
            others: true,
            self_speaking: false,
        }
    }
}

impl AttenuationSettings {
    pub fn normalized(self) -> Self {
        let amount = if self.amount.is_finite() {
            self.amount.clamp(0.0, 100.0)
        } else {
            0.0
        };
        Self { amount, ..self }
    }
}

/// Persisted microphone, playback, PTT, and stream attenuation settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    #[serde(default = "default_device_str")]
    pub input_device: String,
    #[serde(default = "default_device_str")]
    pub output_device: String,
    #[serde(default)]
    pub echo_reference: StoredEchoReference,
    #[serde(default = "default_one")]
    pub master_volume: f32,
    #[serde(default)]
    pub input_mode: StoredInputMode,
    #[serde(default)]
    pub profile: StoredProfile,
    #[serde(default)]
    pub echo_cancellation: bool,
    #[serde(default)]
    pub noise_suppression: StoredNoiseSuppression,
    #[serde(default)]
    pub gain_control: bool,
    #[serde(default)]
    pub gate: bool,
    /// Raw speech level scale `0.0..=100.0`.
    #[serde(default = "default_gate_threshold")]
    pub gate_threshold: f32,
    #[serde(default)]
    pub mic_gain_db: f32,
    #[serde(default)]
    pub attenuation: AttenuationSettings,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input_device: default_device_str(),
            output_device: default_device_str(),
            echo_reference: StoredEchoReference::Own,
            master_volume: 1.0,
            input_mode: StoredInputMode::VoiceActivity,
            profile: StoredProfile::Speech,
            echo_cancellation: false,
            noise_suppression: StoredNoiseSuppression::Rnnoise,
            gain_control: false,
            gate: false,
            gate_threshold: default_gate_threshold(),
            mic_gain_db: 0.0,
            attenuation: AttenuationSettings::default(),
        }
    }
}

impl AudioSettings {
    pub fn clamp(&mut self) {
        self.master_volume = clamp_finite(self.master_volume, 0.0, 2.0, 1.0);
        self.gate_threshold =
            clamp_finite(self.gate_threshold, 0.0, 100.0, default_gate_threshold());
        self.mic_gain_db = clamp_finite(self.mic_gain_db, -24.0, 24.0, 0.0);
        self.attenuation = self.attenuation.normalized();
    }
}

/// Persisted video decode, screen share, and webcam preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoSettings {
    #[serde(default)]
    pub decode_adapter: Option<String>,
    #[serde(default)]
    pub software_only: bool,
    #[serde(default = "default_share_fps")]
    pub share_fps: u32,
    #[serde(default = "default_share_bitrate_kbps")]
    pub share_max_bitrate_kbps: u32,
    #[serde(default = "default_true")]
    pub share_prefer_motion: bool,
    #[serde(default)]
    pub camera_device: Option<String>,
    #[serde(default = "default_share_height")]
    pub share_height: u32,
    #[serde(default = "default_share_codec")]
    pub share_codec: PreferredCodec,
    #[serde(default = "default_true")]
    pub share_sound: bool,
    /// Figures of the stream on each picture. Left out of the file while off, so that an older one
    /// is written back as it was.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub debug_info: bool,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            decode_adapter: None,
            software_only: false,
            share_fps: default_share_fps(),
            share_max_bitrate_kbps: default_share_bitrate_kbps(),
            share_prefer_motion: true,
            camera_device: None,
            share_height: default_share_height(),
            share_codec: default_share_codec(),
            share_sound: true,
            debug_info: false,
        }
    }
}

/// The keys that are assigned. A combination that does not parse reads as `None`; it never makes
/// the file unreadable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeySettings {
    #[serde(default, deserialize_with = "assigned")]
    pub mute: Option<KeyCombo>,
    #[serde(default, deserialize_with = "assigned")]
    pub deafen: Option<KeyCombo>,
    #[serde(default, deserialize_with = "assigned")]
    pub talk: Option<KeyCombo>,
}

/// Reads any value: the combination it writes, else no combination.
fn assigned<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<KeyCombo>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Text(String),
        Other(IgnoredAny),
    }
    Ok(match Written::deserialize(deserializer)? {
        Written::Text(text) => KeyCombo::parse(&text),
        Written::Other(_) => None,
    })
}

/// How many of the shortcuts go to a tab by its place.
pub const TAB_SHORTCUTS: usize = 8;

/// The shortcuts that act on tabs while a window of ours is focused. One the file leaves out has
/// its default; `null`, and a combination that does not parse, read as `None`: no key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppShortcutSettings {
    #[serde(deserialize_with = "assigned")]
    pub next_tab: Option<KeyCombo>,
    #[serde(deserialize_with = "assigned")]
    pub previous_tab: Option<KeyCombo>,
    #[serde(deserialize_with = "assigned")]
    pub close_tab: Option<KeyCombo>,
    #[serde(deserialize_with = "assigned")]
    pub reopen_tab: Option<KeyCombo>,
    /// The first goes to the first tab.
    #[serde(deserialize_with = "assigned_tabs")]
    pub tabs: [Option<KeyCombo>; TAB_SHORTCUTS],
    #[serde(deserialize_with = "assigned")]
    pub last_tab: Option<KeyCombo>,
}

impl Default for AppShortcutSettings {
    fn default() -> Self {
        Self {
            next_tab: KeyCombo::parse("Ctrl+Tab"),
            previous_tab: KeyCombo::parse("Ctrl+Shift+Tab"),
            close_tab: KeyCombo::parse("Ctrl+W"),
            reopen_tab: KeyCombo::parse("Ctrl+Shift+T"),
            tabs: std::array::from_fn(|at| KeyCombo::parse(&format!("Ctrl+{}", at + 1))),
            last_tab: KeyCombo::parse("Ctrl+9"),
        }
    }
}

/// `assigned` for each tab in turn. Tabs a shorter list leaves out have their defaults.
fn assigned_tabs<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<[Option<KeyCombo>; TAB_SHORTCUTS], D::Error> {
    #[derive(Deserialize)]
    struct Assigned(#[serde(deserialize_with = "assigned")] Option<KeyCombo>);

    let mut tabs = AppShortcutSettings::default().tabs;
    let written = Vec::<Assigned>::deserialize(deserializer)?;
    for (tab, Assigned(combo)) in tabs.iter_mut().zip(written) {
        *tab = combo;
    }
    Ok(tabs)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    /// Of every sound of the client, 0 to 1. Which of them play is said by the notification rows.
    pub volume: f32,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self { volume: 0.5 }
    }
}

impl SoundSettings {
    pub fn clamp(&mut self) {
        self.volume = clamp_finite(self.volume, 0.0, 1.0, 0.5);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceSettings {
    pub server: String,
    pub user: String,
    pub sidebar_width: f32,
    pub call_bar_expanded: bool,
    /// Our status is Away because the client set it for want of input, not because the user did.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub away_for_idle: bool,
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            server: String::new(),
            user: String::new(),
            sidebar_width: 240.0,
            call_bar_expanded: false,
            away_for_idle: false,
        }
    }
}

impl InterfaceSettings {
    pub fn clamp(&mut self) {
        // Nothing narrower than 204 holds the rows of the sidebar.
        self.sidebar_width = clamp_finite(self.sidebar_width, 204.0, 550.0, 240.0);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDisplay {
    #[default]
    Cozy,
    Compact,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarSide {
    #[default]
    Left,
    Right,
}

/// How times of day are written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockFormat {
    /// As the system writes them.
    #[default]
    Auto,
    H12,
    H24,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatSettings {
    pub message_display: MessageDisplay,
    pub sidebar_side: SidebarSide,
    pub clock: ClockFormat,
}

/// What moves in the window: the switch for all of it, and one for each kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionSettings {
    pub enabled: bool,
    pub switch_views: bool,
    pub user_join: bool,
    pub channel_list: bool,
    pub new_messages: bool,
    pub overlays: bool,
    pub stream_focus: bool,
    pub tabs: bool,
    pub call_bar: bool,
}

impl Default for MotionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            switch_views: true,
            user_join: true,
            channel_list: true,
            new_messages: true,
            overlays: true,
            stream_focus: true,
            tabs: true,
            call_bar: true,
        }
    }
}

/// The name of a value, or the default for a name nobody here has.
fn known_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let name = String::deserialize(deserializer)?;
    let name: StrDeserializer<'_, de::value::Error> = name.as_str().into_deserializer();
    Ok(T::deserialize(name).unwrap_or_default())
}

/// The colours of the window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeId {
    #[default]
    Studio,
    Daylight,
    Midnight,
    Aurora,
    Mocha,
    Terra,
    Frappe,
    Dracula,
    RosePine,
    Gruvbox,
}

/// The interface's typeface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFont {
    #[default]
    Inter,
    /// The system's own.
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    #[serde(deserialize_with = "known_or_default")]
    pub theme: ThemeId,
    /// The desktop shows through the window's grounds.
    pub transparent: bool,
    /// How solid they are then, in percent, 10 to 100.
    pub opacity: u8,
    pub gradients: bool,
    pub shadows: bool,
    /// The names of somebody's groups beside their name.
    pub group_tags: bool,
    /// The pictures of their groups.
    pub group_icons: bool,
    #[serde(deserialize_with = "known_or_default")]
    pub font: UiFont,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: ThemeId::Studio,
            transparent: false,
            opacity: 85,
            gradients: true,
            shadows: true,
            group_tags: true,
            group_icons: true,
            font: UiFont::Inter,
        }
    }
}

impl AppearanceSettings {
    pub fn clamp(&mut self) {
        self.opacity = self.opacity.clamp(10, 100);
    }
}

/// How sounds and films in the chat are played.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerSettings {
    /// In percent, 0 to 100.
    pub volume: u8,
    pub muted: bool,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
        }
    }
}

impl PlayerSettings {
    pub fn clamp(&mut self) {
        self.volume = self.volume.min(100);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralSettings {
    /// Our status becomes away after `auto_idle_minutes` without input.
    pub auto_idle_enabled: bool,
    /// 1 to 1440.
    pub auto_idle_minutes: u32,
    pub retain_window_bounds: bool,
    pub keep_system_awake: bool,
    #[serde(default = "default_true")]
    pub check_updates_on_launch: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            auto_idle_enabled: true,
            auto_idle_minutes: 15,
            retain_window_bounds: true,
            keep_system_awake: false,
            check_updates_on_launch: true,
        }
    }
}

impl GeneralSettings {
    pub fn clamp(&mut self) {
        self.auto_idle_minutes = self.auto_idle_minutes.clamp(1, 24 * 60);
    }
}

/// Whose clips the sounds are played from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundPack {
    #[default]
    Default,
    #[serde(rename = "tts")]
    TeamSpeakTts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundState {
    /// No sound, and no desktop notification either.
    Off,
    /// Both, but not while deafened.
    On,
    /// Both, while deafened too.
    Pinned,
}

/// A row of the notification settings: an event with a sound, or one that has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotificationRow {
    /// Written as the cue is.
    Sound(Cue),
    /// Written "direct_message".
    DirectMessage,
    /// Written "mention".
    Mention,
}

impl Serialize for NotificationRow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Sound(cue) => cue.serialize(serializer),
            Self::DirectMessage => serializer.serialize_str("direct_message"),
            Self::Mention => serializer.serialize_str("mention"),
        }
    }
}

impl<'de> Deserialize<'de> for NotificationRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        match name.as_str() {
            "direct_message" => Ok(Self::DirectMessage),
            "mention" => Ok(Self::Mention),
            cue => Cue::deserialize(cue.into_deserializer()).map(Self::Sound),
        }
    }
}

/// Every cue, in the order the enum has them.
const CUES: [Cue; 43] = [
    Cue::ChannelSwitched,
    Cue::TakenOut,
    Cue::SomeoneJoined,
    Cue::SomeoneLeft,
    Cue::MicMuted,
    Cue::MicUnmuted,
    Cue::SoundMuted,
    Cue::SoundUnmuted,
    Cue::StreamStarted,
    Cue::StreamStopped,
    Cue::IncomingCall,
    Cue::MissedCall,
    Cue::TalkingWhileMuted,
    Cue::Gagged,
    Cue::Ungagged,
    Cue::Connected,
    Cue::Disconnected,
    Cue::ConnectionLost,
    Cue::MessageReceived,
    Cue::MessageSent,
    Cue::Poked,
    Cue::AwayOn,
    Cue::AwayOff,
    Cue::ChannelCreated,
    Cue::ChannelEdited,
    Cue::ChannelDeleted,
    Cue::YourChannelEdited,
    Cue::YouKickedServer,
    Cue::YouWereBanned,
    Cue::SomeoneKickedChannel,
    Cue::SomeoneKickedServer,
    Cue::SomeoneBanned,
    Cue::Error,
    Cue::InsufficientPermissions,
    Cue::ChannelMoved,
    Cue::ActivityCardDeal,
    Cue::ActivityCardSlide,
    Cue::ActivityCardShuffle,
    Cue::ActivityCardPlace,
    Cue::YouWereMoved,
    Cue::SomeoneMovedIn,
    Cue::SomeoneMovedOut,
    Cue::SomeoneConnectionLost,
];

/// None is there twice, and none before the last is left out.
const _: () = {
    let mut at = 0;
    while at < CUES.len() {
        assert!(CUES[at] as usize == at);
        at += 1;
    }
};

/// What the user is told of, and how. The maps hold only the rows that were changed: the methods
/// give a row's value whether it is in them or not. A row this version does not know, or whose
/// value it cannot read, is passed over and never makes the file unreadable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    pub soundpack: SoundPack,
    #[serde(deserialize_with = "known_rows")]
    pub sounds: BTreeMap<NotificationRow, SoundState>,
    /// Whether the row's event shows a banner in the window.
    #[serde(deserialize_with = "known_rows")]
    pub banners: BTreeMap<NotificationRow, bool>,
    /// Desktop notifications at all.
    pub os_enabled: bool,
    /// Whether the row's event shows a desktop notification.
    #[serde(deserialize_with = "known_rows")]
    pub os_rows: BTreeMap<NotificationRow, bool>,
    pub unread_badge: bool,
    pub taskbar_flash: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            soundpack: SoundPack::Default,
            sounds: BTreeMap::new(),
            banners: BTreeMap::new(),
            os_enabled: true,
            os_rows: BTreeMap::new(),
            unread_badge: true,
            taskbar_flash: true,
        }
    }
}

impl NotificationSettings {
    fn turn_every_sound_off(&mut self) {
        let rows = CUES.map(NotificationRow::Sound).into_iter();
        let rows = rows.chain([NotificationRow::DirectMessage, NotificationRow::Mention]);
        self.sounds = rows.map(|row| (row, SoundState::Off)).collect();
    }

    /// Of a row without a sound it says whether its desktop notification may show.
    pub fn sound_state(&self, row: NotificationRow) -> SoundState {
        self.sounds.get(&row).copied().unwrap_or(match row {
            NotificationRow::Sound(
                Cue::MicMuted | Cue::MicUnmuted | Cue::SoundMuted | Cue::SoundUnmuted | Cue::Poked,
            ) => SoundState::Pinned,
            _ => SoundState::On,
        })
    }

    /// `None` for a row whose event has no banner.
    pub fn banner(&self, row: NotificationRow) -> Option<bool> {
        let NotificationRow::Sound(cue) = row else {
            return None;
        };
        let default = match cue {
            Cue::YouKickedServer
            | Cue::YouWereBanned
            | Cue::InsufficientPermissions
            | Cue::ChannelEdited
            | Cue::ChannelMoved
            | Cue::Error
            | Cue::TalkingWhileMuted => true,
            _ => return None,
        };
        Some(self.banners.get(&row).copied().unwrap_or(default))
    }

    /// `None` for a row whose event has no desktop notification. `os_enabled` is not looked at.
    pub fn os_row(&self, row: NotificationRow) -> Option<bool> {
        let default = match row {
            NotificationRow::DirectMessage
            | NotificationRow::Mention
            | NotificationRow::Sound(Cue::IncomingCall | Cue::Poked) => true,
            NotificationRow::Sound(
                Cue::ConnectionLost
                | Cue::SomeoneJoined
                | Cue::YouKickedServer
                | Cue::YouWereBanned
                | Cue::StreamStarted,
            ) => false,
            NotificationRow::Sound(_) => return None,
        };
        Some(self.os_rows.get(&row).copied().unwrap_or(default))
    }
}

/// Reads the rows whose name and value are known, and passes over the others.
fn known_rows<'de, D, R, T>(deserializer: D) -> Result<BTreeMap<R, T>, D::Error>
where
    D: Deserializer<'de>,
    R: DeserializeOwned + Ord,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Read<T> {
        Known(T),
        Other(IgnoredAny),
    }
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct Row<R>(Option<R>);
    impl<'de, R: DeserializeOwned> Deserialize<'de> for Row<R> {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            let name = String::deserialize(deserializer)?;
            let name: StrDeserializer<'_, de::value::Error> = name.as_str().into_deserializer();
            Ok(Self(R::deserialize(name).ok()))
        }
    }
    Ok(BTreeMap::<Row<R>, Read<T>>::deserialize(deserializer)?
        .into_iter()
        .filter_map(|(row, value)| match value {
            Read::Known(value) => Some((row.0?, value)),
            Read::Other(_) => None,
        })
        .collect())
}

/// Where the main window was, in logical pixels, when it was neither minimised nor maximised, and
/// whether it was maximised. Wayland tells no position: `x` and `y` are 0 there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBounds {
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
}

/// A volume and a mute for one peer or one stream. `gain` is 0 to 2.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioLevel {
    #[serde(default = "default_one")]
    pub gain: f32,
    #[serde(default)]
    pub muted: bool,
}

impl Default for AudioLevel {
    fn default() -> Self {
        Self {
            gain: 1.0,
            muted: false,
        }
    }
}

impl AudioLevel {
    pub fn clamp(&mut self) {
        self.gain = clamp_finite(self.gain, 0.0, 2.0, 1.0);
    }
}

/// Local audio overrides scoped to one server host (client IDs are only unique per server).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerAudioOverrides {
    #[serde(default)]
    pub peers: BTreeMap<String, AudioLevel>,
    #[serde(default)]
    pub streams: BTreeMap<String, AudioLevel>,
}

fn default_version() -> u32 {
    SETTINGS_VERSION
}

/// Root document stored in `<data_dir>/settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "WrittenSettings")]
pub struct NativeSettings {
    pub version: u32,
    pub audio: AudioSettings,
    pub video: VideoSettings,
    pub per_server: BTreeMap<String, ServerAudioOverrides>,
    pub keys: KeySettings,
    pub sounds: SoundSettings,
    pub interface: InterfaceSettings,
    pub chat: ChatSettings,
    pub motion: MotionSettings,
    pub appearance: AppearanceSettings,
    pub player: PlayerSettings,
    pub general: GeneralSettings,
    pub notifications: NotificationSettings,
    pub shortcuts: AppShortcutSettings,
    /// `None` until the window was first moved, resized or closed.
    pub window_bounds: Option<WindowBounds>,
}

/// `NativeSettings` as a file may hold them: with the switch of earlier files that silenced every
/// sound.
#[derive(Deserialize)]
struct WrittenSettings {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    audio: AudioSettings,
    #[serde(default)]
    video: VideoSettings,
    #[serde(default)]
    per_server: BTreeMap<String, ServerAudioOverrides>,
    #[serde(default)]
    keys: KeySettings,
    #[serde(default)]
    sounds: WrittenSounds,
    #[serde(default)]
    interface: InterfaceSettings,
    #[serde(default)]
    chat: ChatSettings,
    #[serde(default)]
    motion: MotionSettings,
    #[serde(default)]
    appearance: AppearanceSettings,
    #[serde(default)]
    player: PlayerSettings,
    #[serde(default)]
    general: GeneralSettings,
    #[serde(default)]
    notifications: NotificationSettings,
    #[serde(default)]
    shortcuts: AppShortcutSettings,
    #[serde(default)]
    window_bounds: Option<WindowBounds>,
}

#[derive(Deserialize)]
#[serde(default)]
struct WrittenSounds {
    on: bool,
    volume: f32,
}

impl Default for WrittenSounds {
    fn default() -> Self {
        let SoundSettings { volume } = SoundSettings::default();
        Self { on: true, volume }
    }
}

impl From<WrittenSettings> for NativeSettings {
    /// Whoever had every sound switched off hears none afterwards either: each row is off. The
    /// switch is not written again, so a row that is switched on later stays on.
    fn from(written: WrittenSettings) -> Self {
        let mut notifications = written.notifications;
        if !written.sounds.on {
            notifications.turn_every_sound_off();
        }
        Self {
            version: written.version,
            audio: written.audio,
            video: written.video,
            per_server: written.per_server,
            keys: written.keys,
            sounds: SoundSettings {
                volume: written.sounds.volume,
            },
            interface: written.interface,
            chat: written.chat,
            motion: written.motion,
            appearance: written.appearance,
            player: written.player,
            general: written.general,
            notifications,
            shortcuts: written.shortcuts,
            window_bounds: written.window_bounds,
        }
    }
}

impl Default for NativeSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            audio: AudioSettings::default(),
            video: VideoSettings::default(),
            per_server: BTreeMap::new(),
            keys: KeySettings::default(),
            sounds: SoundSettings::default(),
            interface: InterfaceSettings::default(),
            chat: ChatSettings::default(),
            motion: MotionSettings::default(),
            appearance: AppearanceSettings::default(),
            player: PlayerSettings::default(),
            general: GeneralSettings::default(),
            notifications: NotificationSettings::default(),
            shortcuts: AppShortcutSettings::default(),
            window_bounds: None,
        }
    }
}

impl NativeSettings {
    pub fn clamp(&mut self) {
        self.audio.clamp();
        self.sounds.clamp();
        self.interface.clamp();
        self.general.clamp();
        self.appearance.clamp();
        self.player.clamp();
        for server in self.per_server.values_mut() {
            for ov in server.peers.values_mut() {
                ov.clamp();
            }
            for ov in server.streams.values_mut() {
                ov.clamp();
            }
        }
    }

    pub fn peer_audio(&self, host: &str, client_id: &str) -> AudioLevel {
        self.per_server
            .get(host)
            .and_then(|s| s.peers.get(client_id))
            .copied()
            .unwrap_or_default()
    }

    pub fn set_peer_audio(&mut self, host: &str, client_id: &str, gain: f32, muted: bool) {
        let mut ov = AudioLevel { gain, muted };
        ov.clamp();
        self.per_server
            .entry(host.to_string())
            .or_default()
            .peers
            .insert(client_id.to_string(), ov);
    }

    pub fn stream_audio(&self, host: &str, client_id: &str) -> AudioLevel {
        self.per_server
            .get(host)
            .and_then(|s| s.streams.get(client_id))
            .copied()
            .unwrap_or_default()
    }

    pub fn set_stream_audio(&mut self, host: &str, client_id: &str, gain: f32, muted: bool) {
        let mut ov = AudioLevel { gain, muted };
        ov.clamp();
        self.per_server
            .entry(host.to_string())
            .or_default()
            .streams
            .insert(client_id.to_string(), ov);
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// Every section, as the version before the chat's settings wrote it.
    const BEFORE_CHAT: &str = r#"{
      "version": 1,
      "audio": {
        "input_device": "usb-mic", "output_device": "default", "echo_reference": "own",
        "master_volume": 0.75, "input_mode": "push_to_talk", "profile": "speech",
        "echo_cancellation": true, "noise_suppression": "standard", "gain_control": false,
        "gate": true, "gate_threshold": 20.0, "mic_gain_db": 3.0,
        "attenuation": { "enabled": true, "amount": 65.0, "others": true, "self_speaking": false }
      },
      "video": {
        "decode_adapter": null, "software_only": false, "share_fps": 60,
        "share_max_bitrate_kbps": 8000, "share_prefer_motion": true, "camera_device": null,
        "share_height": 1080, "share_codec": "Automatic", "share_sound": true
      },
      "per_server": {
        "pylon.example": { "peers": { "100": { "gain": 1.5, "muted": false } }, "streams": {} }
      },
      "keys": { "mute": "Ctrl+Shift+F9", "deafen": null, "talk": null },
      "sounds": { "on": true, "volume": 0.25 },
      "interface": {
        "server": "pylon.example", "user": "ana", "sidebar_width": 300.0, "call_bar_expanded": true
      }
    }"#;

    #[test]
    fn a_file_from_before_the_chat_settings_keeps_what_it_says_and_has_their_defaults() {
        let read: NativeSettings = serde_json::from_str(BEFORE_CHAT).unwrap();
        let defaults = NativeSettings::default();
        assert_eq!(read.chat, defaults.chat);
        assert_eq!(read.motion, defaults.motion);
        assert_eq!(read.general, defaults.general);
        assert_eq!(read.notifications, defaults.notifications);
        assert_eq!(read.shortcuts, defaults.shortcuts);
        assert_eq!(read.window_bounds, None);

        let mut old: Value = serde_json::from_str(BEFORE_CHAT).unwrap();
        // Which sounds play is said by their rows alone.
        old["sounds"].as_object_mut().unwrap().remove("on");
        let written = serde_json::to_value(&read).unwrap();
        for (section, value) in old.as_object().unwrap() {
            assert_eq!(&written[section], value, "{section}");
        }
    }

    #[test]
    fn the_defaults_of_the_chat_general_notification_and_shortcut_settings() {
        let settings = NativeSettings::default();
        assert_eq!(
            serde_json::to_value(&settings.chat).unwrap(),
            json!({ "message_display": "cozy", "sidebar_side": "left", "clock": "auto" })
        );
        assert_eq!(
            serde_json::to_value(&settings.general).unwrap(),
            json!({
                "auto_idle_enabled": true,
                "auto_idle_minutes": 15,
                "retain_window_bounds": true,
                "keep_system_awake": false,
                "check_updates_on_launch": true
            })
        );
        assert_eq!(
            serde_json::to_value(&settings.notifications).unwrap(),
            json!({
                "soundpack": "default",
                "sounds": {},
                "banners": {},
                "os_enabled": true,
                "os_rows": {},
                "unread_badge": true,
                "taskbar_flash": true
            })
        );
        assert_eq!(
            serde_json::to_value(&settings.shortcuts).unwrap(),
            json!({
                "next_tab": "Ctrl+Tab",
                "previous_tab": "Ctrl+Shift+Tab",
                "close_tab": "Ctrl+W",
                "reopen_tab": "Ctrl+Shift+T",
                "tabs": [
                    "Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5", "Ctrl+6", "Ctrl+7", "Ctrl+8"
                ],
                "last_tab": "Ctrl+9"
            })
        );
        fn empty<T: de::DeserializeOwned>() -> T {
            serde_json::from_str("{}").unwrap()
        }
        assert_eq!(empty::<ChatSettings>(), settings.chat);
        assert_eq!(empty::<GeneralSettings>(), settings.general);
        assert_eq!(empty::<NotificationSettings>(), settings.notifications);
        assert_eq!(empty::<AppShortcutSettings>(), settings.shortcuts);
    }

    #[test]
    fn everything_moves_unless_a_file_says_otherwise() {
        let all_on = MotionSettings {
            enabled: true,
            switch_views: true,
            user_join: true,
            channel_list: true,
            new_messages: true,
            overlays: true,
            stream_focus: true,
            tabs: true,
            call_bar: true,
        };
        assert_eq!(NativeSettings::default().motion, all_on);
        let read = |text: &str| serde_json::from_str::<NativeSettings>(text).unwrap().motion;
        assert_eq!(read("{}"), all_on);
        let one_off = MotionSettings {
            tabs: false,
            ..all_on
        };
        assert_eq!(read(r#"{ "motion": { "tabs": false } }"#), one_off);
        let settings = NativeSettings {
            motion: one_off,
            ..NativeSettings::default()
        };
        assert_eq!(read(&serde_json::to_string(&settings).unwrap()), one_off);
    }

    #[test]
    fn every_chat_general_notification_and_shortcut_setting_reads_back_as_written() {
        let mut tabs = AppShortcutSettings::default().tabs;
        tabs[2] = None;
        let settings = NativeSettings {
            chat: ChatSettings {
                message_display: MessageDisplay::Compact,
                sidebar_side: SidebarSide::Right,
                clock: ClockFormat::H24,
            },
            general: GeneralSettings {
                auto_idle_enabled: false,
                auto_idle_minutes: 90,
                retain_window_bounds: false,
                keep_system_awake: true,
                check_updates_on_launch: false,
            },
            notifications: NotificationSettings {
                soundpack: SoundPack::TeamSpeakTts,
                sounds: BTreeMap::from([
                    (NotificationRow::Sound(Cue::Poked), SoundState::Off),
                    (NotificationRow::Sound(Cue::MicMuted), SoundState::On),
                    (NotificationRow::DirectMessage, SoundState::Pinned),
                    (NotificationRow::Mention, SoundState::Off),
                ]),
                banners: BTreeMap::from([(NotificationRow::Sound(Cue::Error), false)]),
                os_enabled: false,
                os_rows: BTreeMap::from([
                    (NotificationRow::Sound(Cue::StreamStarted), true),
                    (NotificationRow::DirectMessage, false),
                    (NotificationRow::Mention, false),
                ]),
                unread_badge: false,
                taskbar_flash: false,
            },
            shortcuts: AppShortcutSettings {
                next_tab: KeyCombo::parse("Alt+Right"),
                previous_tab: None,
                tabs,
                ..AppShortcutSettings::default()
            },
            window_bounds: Some(WindowBounds {
                x: -1920,
                y: 40,
                width: 1280,
                height: 800,
                maximized: true,
            }),
            ..NativeSettings::default()
        };
        let written = serde_json::to_value(&settings.notifications).unwrap();
        assert_eq!(
            written["sounds"],
            json!({ "poked": "off", "mic_muted": "on", "direct_message": "pinned", "mention": "off" })
        );
        assert_eq!(written["banners"], json!({ "error": false }));
        assert_eq!(
            written["os_rows"],
            json!({ "stream_started": true, "direct_message": false, "mention": false })
        );
        let text = serde_json::to_string_pretty(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<NativeSettings>(&text).unwrap(),
            settings
        );
    }

    #[test]
    fn a_row_of_a_later_version_is_passed_over_and_the_rest_of_the_file_is_kept() {
        let read: NativeSettings = serde_json::from_value(json!({
            "notifications": {
                "sounds": { "poked": "off", "role_given": "on", "error": "whisper" },
                "banners": { "error": false, "role_given": true },
                "os_rows": { "mention": false, "role_given": true },
                "later": 1
            },
            "shortcuts": { "close_tab": null, "next_tab": "Hyper+Q", "tabs": ["Alt+1", 7] },
            "window_bounds": { "width": 900, "height": 700 },
            "later": {}
        }))
        .unwrap();
        let notifications = read.notifications;
        assert_eq!(
            notifications.sounds,
            BTreeMap::from([(NotificationRow::Sound(Cue::Poked), SoundState::Off)])
        );
        assert_eq!(
            notifications.banners,
            BTreeMap::from([(NotificationRow::Sound(Cue::Error), false)])
        );
        assert_eq!(
            notifications.os_rows,
            BTreeMap::from([(NotificationRow::Mention, false)])
        );
        let shortcuts = read.shortcuts;
        assert_eq!((shortcuts.close_tab, shortcuts.next_tab), (None, None));
        assert_eq!(shortcuts.tabs[0], KeyCombo::parse("Alt+1"));
        assert_eq!(shortcuts.tabs[1], None);
        assert_eq!(shortcuts.tabs[2], KeyCombo::parse("Ctrl+3"));
        assert_eq!(shortcuts.last_tab, KeyCombo::parse("Ctrl+9"));
        let bounds = read.window_bounds.unwrap();
        assert_eq!((bounds.x, bounds.y, bounds.maximized), (0, 0, false));
    }

    #[test]
    fn a_row_that_was_not_changed_has_its_default_and_one_without_the_switch_has_none() {
        use NotificationRow::{DirectMessage, Mention, Sound};

        let mut settings = NotificationSettings::default();
        assert_eq!(settings.sound_state(Sound(Cue::Poked)), SoundState::Pinned);
        assert_eq!(
            settings.sound_state(Sound(Cue::SoundMuted)),
            SoundState::Pinned
        );
        assert_eq!(
            settings.sound_state(Sound(Cue::MessageReceived)),
            SoundState::On
        );
        assert_eq!(settings.sound_state(DirectMessage), SoundState::On);
        assert_eq!(settings.sound_state(Mention), SoundState::On);
        assert_eq!(settings.banner(Sound(Cue::YouWereBanned)), Some(true));
        assert_eq!(settings.banner(Sound(Cue::ChannelMoved)), Some(true));
        assert_eq!(settings.banner(Sound(Cue::MessageReceived)), None);
        assert_eq!(settings.banner(DirectMessage), None);
        assert_eq!(settings.os_row(DirectMessage), Some(true));
        assert_eq!(settings.os_row(Mention), Some(true));
        assert_eq!(settings.os_row(Sound(Cue::IncomingCall)), Some(true));
        assert_eq!(settings.os_row(Sound(Cue::SomeoneJoined)), Some(false));
        assert_eq!(settings.os_row(Sound(Cue::MicMuted)), None);

        settings.sounds.insert(Sound(Cue::Poked), SoundState::Off);
        settings.sounds.insert(Mention, SoundState::Pinned);
        settings.banners.insert(Sound(Cue::YouWereBanned), false);
        settings.os_rows.insert(Sound(Cue::SomeoneJoined), true);
        settings.os_rows.insert(DirectMessage, false);
        assert_eq!(settings.sound_state(Sound(Cue::Poked)), SoundState::Off);
        assert_eq!(settings.sound_state(Mention), SoundState::Pinned);
        assert_eq!(settings.sound_state(DirectMessage), SoundState::On);
        assert_eq!(settings.banner(Sound(Cue::YouWereBanned)), Some(false));
        assert_eq!(settings.os_row(Sound(Cue::SomeoneJoined)), Some(true));
        assert_eq!(settings.os_row(DirectMessage), Some(false));
    }

    /// A file with some rows changed, whose section of the sounds is `sounds`.
    fn file_with_sounds(sounds: Value) -> Value {
        json!({
            "version": 1,
            "sounds": sounds,
            "notifications": {
                "soundpack": "tts",
                "sounds": { "poked": "on", "someone_joined": "pinned", "mention": "off" },
                "banners": { "error": false },
                "os_rows": { "someone_joined": true }
            }
        })
    }

    #[test]
    fn a_file_with_the_switch_for_every_sound_off_reads_with_every_row_off_and_loses_the_switch() {
        let read: NativeSettings =
            serde_json::from_value(file_with_sounds(json!({ "on": false, "volume": 0.25 })))
                .unwrap();
        assert_eq!(read.sounds.volume, 0.25);
        let cues = Cue::SomeoneConnectionLost as usize + 1;
        assert_eq!(
            read.notifications.sounds.len(),
            cues + 2,
            "each cue, a direct message, a mention"
        );
        for row in read.notifications.sounds.keys() {
            assert_eq!(
                read.notifications.sound_state(*row),
                SoundState::Off,
                "{row:?}"
            );
        }
        // Nothing else of the section is touched.
        assert_eq!(read.notifications.soundpack, SoundPack::TeamSpeakTts);
        assert_eq!(
            read.notifications.banners,
            BTreeMap::from([(NotificationRow::Sound(Cue::Error), false)])
        );
        assert_eq!(
            read.notifications.os_rows,
            BTreeMap::from([(NotificationRow::Sound(Cue::SomeoneJoined), true)])
        );
        assert!(read.notifications.os_enabled);

        let written = serde_json::to_value(&read).unwrap();
        assert_eq!(written["sounds"], json!({ "volume": 0.25 }));
        assert_eq!(written["notifications"]["sounds"]["poked"], "off");
    }

    #[test]
    fn a_file_with_the_switch_on_or_without_it_keeps_its_rows() {
        for sounds in [
            json!({ "on": true, "volume": 0.25 }),
            json!({ "volume": 0.25 }),
        ] {
            let read: NativeSettings =
                serde_json::from_value(file_with_sounds(sounds.clone())).unwrap();
            assert_eq!(
                read.notifications.sounds,
                BTreeMap::from([
                    (
                        NotificationRow::Sound(Cue::SomeoneJoined),
                        SoundState::Pinned
                    ),
                    (NotificationRow::Sound(Cue::Poked), SoundState::On),
                    (NotificationRow::Mention, SoundState::Off),
                ]),
                "{sounds}"
            );
            assert_eq!(read.sounds.volume, 0.25);
            let written = serde_json::to_value(&read).unwrap();
            assert_eq!(written["sounds"], json!({ "volume": 0.25 }));
        }
    }

    #[test]
    fn a_row_switched_on_after_the_switch_was_read_stays_on_when_it_is_read_again() {
        let mut settings: NativeSettings =
            serde_json::from_value(file_with_sounds(json!({ "on": false }))).unwrap();
        let joined = NotificationRow::Sound(Cue::SomeoneJoined);
        settings.notifications.sounds.insert(joined, SoundState::On);
        let text = serde_json::to_string(&settings).unwrap();
        let again: NativeSettings = serde_json::from_str(&text).unwrap();
        assert_eq!(again, settings);
        assert_eq!(again.notifications.sound_state(joined), SoundState::On);
        assert_eq!(
            again
                .notifications
                .sound_state(NotificationRow::Sound(Cue::Poked)),
            SoundState::Off
        );
    }

    #[test]
    fn clamp_bounds_the_idle_minutes() {
        let mut settings = NativeSettings::default();
        settings.general.auto_idle_minutes = 0;
        settings.clamp();
        assert_eq!(settings.general.auto_idle_minutes, 1);
        settings.general.auto_idle_minutes = 100_000;
        settings.clamp();
        assert_eq!(settings.general.auto_idle_minutes, 1440);
    }

    /// Files from when only the cues had a sound state.
    #[test]
    fn a_file_whose_sound_rows_are_all_cues_reads_as_it_did() {
        use NotificationRow::{DirectMessage, Mention, Sound};

        let read: NotificationSettings = serde_json::from_value(json!({
            "soundpack": "tts",
            "sounds": { "poked": "off", "message_received": "pinned", "channel_moved": "off" },
            "banners": { "error": false },
            "os_enabled": true,
            "os_rows": { "direct_message": false },
            "unread_badge": true,
            "taskbar_flash": true
        }))
        .unwrap();
        assert_eq!(
            read.sounds,
            BTreeMap::from([
                (Sound(Cue::Poked), SoundState::Off),
                (Sound(Cue::MessageReceived), SoundState::Pinned),
                (Sound(Cue::ChannelMoved), SoundState::Off),
            ])
        );
        assert_eq!(read.sound_state(DirectMessage), SoundState::On);
        assert_eq!(read.sound_state(Mention), SoundState::On);
        assert_eq!(read.os_row(DirectMessage), Some(false));
    }

    #[test]
    fn general_settings_without_check_updates_on_launch_defaults_to_true() {
        let general: GeneralSettings = serde_json::from_value(json!({
            "auto_idle_enabled": false,
            "auto_idle_minutes": 20,
            "retain_window_bounds": false,
            "keep_system_awake": true
        }))
        .unwrap();
        assert!(general.check_updates_on_launch);
        assert!(!general.auto_idle_enabled);
        assert_eq!(general.auto_idle_minutes, 20);
        assert!(!general.retain_window_bounds);
        assert!(general.keep_system_awake);
    }
}
