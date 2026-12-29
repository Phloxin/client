// The settings file (`<data_dir>/settings.json`, `version: 1`): reading and writing it, and what
// its values mean to the capture chain. Its data is in `pylon-call-api`.
//
// Written atomically via sibling temp file + `sync_all` + rename so crashes or power loss never
// leave a half-written settings file. Values are stored directly on their native scales (no
// Electron `- 50` gate threshold offset or localStorage duplication).

use std::{
    fmt,
    fs::{self, File},
    io::Write,
    path::Path,
};

use pylon_call_api::AudioLevel;
pub use pylon_call_api::{
    AudioSettings, NativeSettings, SETTINGS_VERSION, ServerAudioOverrides, StoredEchoReference,
    StoredInputMode, StoredNoiseSuppression, StoredProfile, VideoSettings,
};
use pylon_voice_audio::{Device, EchoReference, InputMode, NoiseSuppression, Profile, Settings};

#[cfg(test)]
use crate::attenuation::AttenuationSettings;

/// Per-peer or per-stream local volume/mute override.
pub type ChannelAudioOverride = AudioLevel;

/// Errors returned while loading or atomically saving `settings.json`.
#[derive(Debug)]
pub enum SettingsError {
    Io(std::io::Error),
    Json(serde_json::Error),
    UnsupportedVersion(u32),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsError::Io(err) => write!(f, "settings I/O error: {err}"),
            SettingsError::Json(err) => write!(f, "settings parse/serialize error: {err}"),
            SettingsError::UnsupportedVersion(v) => {
                write!(
                    f,
                    "unsupported settings.json version {v} (expected {SETTINGS_VERSION})"
                )
            }
        }
    }
}

impl std::error::Error for SettingsError {}

impl From<std::io::Error> for SettingsError {
    fn from(value: std::io::Error) -> Self {
        SettingsError::Io(value)
    }
}

impl From<serde_json::Error> for SettingsError {
    fn from(value: serde_json::Error) -> Self {
        SettingsError::Json(value)
    }
}

pub fn stored_profile(profile: Profile) -> StoredProfile {
    match profile {
        Profile::Speech => StoredProfile::Speech,
        Profile::HiFi => StoredProfile::Hifi,
    }
}

pub fn capture_profile(profile: StoredProfile) -> Profile {
    match profile {
        StoredProfile::Speech => Profile::Speech,
        StoredProfile::Hifi => Profile::HiFi,
    }
}

pub fn stored_noise_suppression(choice: NoiseSuppression) -> StoredNoiseSuppression {
    match choice {
        NoiseSuppression::Off => StoredNoiseSuppression::Off,
        NoiseSuppression::Rnnoise => StoredNoiseSuppression::Rnnoise,
        NoiseSuppression::Standard => StoredNoiseSuppression::Standard,
    }
}

pub fn capture_noise_suppression(choice: StoredNoiseSuppression) -> NoiseSuppression {
    match choice {
        StoredNoiseSuppression::Off => NoiseSuppression::Off,
        StoredNoiseSuppression::Rnnoise => NoiseSuppression::Rnnoise,
        StoredNoiseSuppression::Standard => NoiseSuppression::Standard,
    }
}

pub fn stored_echo_reference(reference: EchoReference) -> StoredEchoReference {
    match reference {
        EchoReference::Own => StoredEchoReference::Own,
        EchoReference::Loopback => StoredEchoReference::Loopback,
    }
}

pub fn capture_echo_reference(reference: StoredEchoReference) -> EchoReference {
    match reference {
        StoredEchoReference::Own => EchoReference::Own,
        StoredEchoReference::Loopback => EchoReference::Loopback,
    }
}

pub fn stored_input_mode(mode: InputMode) -> StoredInputMode {
    match mode {
        InputMode::VoiceActivity => StoredInputMode::VoiceActivity,
        InputMode::PushToTalk => StoredInputMode::PushToTalk,
    }
}

/// The capture chain has two modes: with `ToggleToTalk` it runs push to talk, and whoever hears
/// the key turns the talking on and off.
pub fn capture_input_mode(mode: StoredInputMode) -> InputMode {
    match mode {
        StoredInputMode::VoiceActivity => InputMode::VoiceActivity,
        StoredInputMode::PushToTalk | StoredInputMode::ToggleToTalk => InputMode::PushToTalk,
    }
}

/// What the audio settings mean to the devices and the capture chain.
pub trait CaptureSettings {
    fn input_device_parsed(&self) -> Device;
    fn output_device_parsed(&self) -> Device;
    fn to_capture_settings(&self) -> Settings;
    fn apply_capture_settings(&mut self, settings: Settings);
}

impl CaptureSettings for AudioSettings {
    fn input_device_parsed(&self) -> Device {
        Device::parse(&self.input_device)
    }

    fn output_device_parsed(&self) -> Device {
        Device::parse(&self.output_device)
    }

    fn to_capture_settings(&self) -> Settings {
        let mut settings = Settings {
            profile: capture_profile(self.profile),
            echo_cancellation: self.echo_cancellation,
            noise_suppression: false,
            standard_noise_suppression: false,
            gain_control: self.gain_control,
            gate: self.gate,
            gate_threshold: self.gate_threshold,
            mic_gain_db: self.mic_gain_db,
        };
        settings.set_noise_suppression(capture_noise_suppression(self.noise_suppression));
        settings
    }

    fn apply_capture_settings(&mut self, settings: Settings) {
        self.profile = stored_profile(settings.profile);
        self.echo_cancellation = settings.echo_cancellation;
        self.noise_suppression = stored_noise_suppression(settings.noise_suppression_choice());
        self.gain_control = settings.gain_control;
        self.gate = settings.gate;
        self.gate_threshold = settings.gate_threshold;
        self.mic_gain_db = settings.mic_gain_db;
        self.clamp();
    }
}

/// The settings as a file.
pub trait SettingsFile: Sized {
    /// Loads `settings.json` from `path`, returning `Default::default()` when the file does not
    /// exist yet.
    fn load(path: &Path) -> Result<Self, SettingsError>;

    /// Writes `settings.json` atomically to `path` (`write` sibling temp -> `sync_all` -> rename).
    fn save_atomic(&self, path: &Path) -> Result<(), SettingsError>;
}

impl SettingsFile for NativeSettings {
    fn load(path: &Path) -> Result<Self, SettingsError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(SettingsError::Io(err)),
        };
        let mut settings: NativeSettings = serde_json::from_slice(&bytes)?;
        if settings.version != SETTINGS_VERSION {
            return Err(SettingsError::UnsupportedVersion(settings.version));
        }
        settings.clamp();
        Ok(settings)
    }

    fn save_atomic(&self, path: &Path) -> Result<(), SettingsError> {
        let mut normalized = self.clone();
        normalized.version = SETTINGS_VERSION;
        normalized.clamp();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("settings.json"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        let bytes = serde_json::to_vec_pretty(&normalized)?;
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
        #[cfg(windows)]
        {
            if let Err(err) = fs::rename(&tmp_path, path) {
                if path.exists() {
                    let _ = fs::remove_file(path);
                    fs::rename(&tmp_path, path)?;
                } else {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(SettingsError::Io(err));
                }
            }
        }
        #[cfg(not(windows))]
        {
            if let Err(err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(SettingsError::Io(err));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "pylon-native-settings-{}-{}-{name}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn missing_file_loads_defaults_and_atomic_save_round_trips() {
        let path = temp_path("roundtrip");
        let _ = fs::remove_file(&path);
        let mut s = NativeSettings::load(&path).unwrap();
        assert_eq!(s.version, SETTINGS_VERSION);
        assert_eq!(s.audio.master_volume, 1.0);
        assert_eq!(
            s.audio.gate_threshold,
            pylon_voice_capture::DEFAULT_GATE_THRESHOLD
        );

        s.audio.input_device = "usb-mic".into();
        s.audio.output_device = "headphones".into();
        s.audio.master_volume = 1.4;
        s.audio.input_mode = StoredInputMode::PushToTalk;
        s.audio.profile = StoredProfile::Hifi;
        s.audio.gate = true;
        s.audio.gate_threshold = 35.0;
        s.audio.attenuation = AttenuationSettings {
            enabled: true,
            amount: 65.0,
            others: true,
            self_speaking: true,
        };
        s.set_peer_audio("host-a.example", "100", 1.75, false);
        s.set_peer_audio("host-b.example", "100", 0.25, true);
        s.set_stream_audio("host-a.example", "200", 0.5, false);

        s.save_atomic(&path).unwrap();
        let loaded = NativeSettings::load(&path).unwrap();
        assert_eq!(loaded, s);
        // Per-server isolation keeps client "100" independent across hosts.
        assert_eq!(
            loaded.peer_audio("host-a.example", "100"),
            ChannelAudioOverride {
                gain: 1.75,
                muted: false
            }
        );
        assert_eq!(
            loaded.peer_audio("host-b.example", "100"),
            ChannelAudioOverride {
                gain: 0.25,
                muted: true
            }
        );
        // Raw gate threshold is stored directly without Electron's -50 offset.
        assert_eq!(loaded.audio.to_capture_settings().gate_threshold, 35.0);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn clamps_out_of_range_values_and_rejects_unknown_version() {
        let path = temp_path("clamp");
        fs::write(
            &path,
            r#"{
                "version": 1,
                "audio": {
                    "master_volume": 9.0,
                    "gate_threshold": -10.0,
                    "attenuation": { "enabled": true, "amount": 250.0 }
                }
            }"#,
        )
        .unwrap();
        let loaded = NativeSettings::load(&path).unwrap();
        assert_eq!(loaded.audio.master_volume, 2.0);
        assert_eq!(loaded.audio.gate_threshold, 0.0);
        assert_eq!(loaded.audio.attenuation.amount, 100.0);

        fs::write(&path, r#"{ "version": 99 }"#).unwrap();
        assert!(matches!(
            NativeSettings::load(&path),
            Err(SettingsError::UnsupportedVersion(99))
        ));
        let _ = fs::remove_file(&path);
    }
}

#[cfg(test)]
mod file_tests {
    use serde_json::Value;

    use super::*;

    fn temp_file(name: &str, contents: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pylon-settings-file-{}-{name}.json",
            std::process::id()
        ));
        fs::write(&path, contents).unwrap();
        path
    }

    /// Every value `had` holds is in `has` at the same place; `has` may hold more.
    fn assert_keeps(had: &Value, has: &Value, at: &str) {
        match had {
            Value::Object(fields) => {
                for (name, value) in fields {
                    let written = has
                        .get(name)
                        .unwrap_or_else(|| panic!("{at}/{name} is gone"));
                    assert_keeps(value, written, &format!("{at}/{name}"));
                }
            }
            _ => assert_eq!(had, has, "{at}"),
        }
    }

    #[test]
    fn the_default_gate_threshold_of_the_settings_is_the_capture_chains() {
        assert_eq!(
            AudioSettings::default().gate_threshold,
            pylon_voice_capture::DEFAULT_GATE_THRESHOLD
        );
    }

    #[test]
    fn a_file_without_the_newer_sections_is_written_back_with_every_value_it_had() {
        for (name, contents) in [
            (
                "defaults",
                include_str!("../../pylon-call-api/tests/fixtures/settings-defaults.json"),
            ),
            (
                "every-field",
                include_str!("../../pylon-call-api/tests/fixtures/settings-every-field.json"),
            ),
        ] {
            let path = temp_file(name, contents);
            let loaded = NativeSettings::load(&path).unwrap();
            loaded.save_atomic(&path).unwrap();
            let written = fs::read(&path).unwrap();
            let _ = fs::remove_file(&path);
            assert_keeps(
                &serde_json::from_str(contents).unwrap(),
                &serde_json::from_slice(&written).unwrap(),
                name,
            );
        }
    }

    #[test]
    fn a_key_combination_that_does_not_parse_leaves_the_file_readable() {
        let path = temp_file(
            "keys",
            r#"{
                "version": 1,
                "audio": { "input_device": "usb-mic" },
                "keys": { "mute": "Ctrl+Nothing", "deafen": "Ctrl+Shift+F9" }
            }"#,
        );
        let loaded = NativeSettings::load(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!(loaded.keys.mute, None);
        assert_eq!(loaded.keys.deafen.unwrap().to_string(), "Ctrl+Shift+F9");
        assert_eq!(loaded.audio.input_device, "usb-mic");
    }

    #[test]
    fn loading_a_file_of_a_newer_version_is_an_error_and_does_not_touch_it() {
        let contents = r#"{ "version": 2, "audio": { "input_device": "usb-mic" } }"#;
        let path = temp_file("newer", contents);
        let loaded = NativeSettings::load(&path);
        let kept = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(matches!(loaded, Err(SettingsError::UnsupportedVersion(2))));
        assert_eq!(kept, contents);
    }
}
