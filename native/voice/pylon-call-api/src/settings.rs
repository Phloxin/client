// The data of `settings.json`. Values are stored directly on their native scales. Reading and
// writing the file is the call core's.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, de::IgnoredAny};

use crate::{KeyCombo, PreferredCodec};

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    pub on: bool,
    pub volume: f32,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            on: true,
            volume: 0.5,
        }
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
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            server: String::new(),
            user: String::new(),
            sidebar_width: 240.0,
            call_bar_expanded: false,
        }
    }
}

impl InterfaceSettings {
    pub fn clamp(&mut self) {
        self.sidebar_width = clamp_finite(self.sidebar_width, 180.0, 550.0, 240.0);
    }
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
pub struct NativeSettings {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub video: VideoSettings,
    #[serde(default)]
    pub per_server: BTreeMap<String, ServerAudioOverrides>,
    #[serde(default)]
    pub keys: KeySettings,
    #[serde(default)]
    pub sounds: SoundSettings,
    #[serde(default)]
    pub interface: InterfaceSettings,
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
        }
    }
}

impl NativeSettings {
    pub fn clamp(&mut self) {
        self.audio.clamp();
        self.sounds.clamp();
        self.interface.clamp();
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
