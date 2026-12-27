//! Read-only reader and translator for Electron `app-settings.json` and `localStorage`
//! preferences across Electron `0.1.0` through `0.1.9`.
//!
//! Each source and preference group fails independently, logging a warning and falling back to
//! native defaults without aborting other groups.

use std::{collections::HashMap, fs, io, path::Path};

use pylon_call_api::{
    AppShortcutSettings, AudioLevel, Cue, KeyCombo, MessageDisplay, NativeSettings,
    NotificationRow, PreferredCodec, SidebarSide, SoundPack, SoundState, StoredNoiseSuppression,
    StoredProfile, ThemeId, UiFont, WindowBounds,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::migration::{
    ELECTRON_APP_SETTINGS_FILE, ELECTRON_LOCAL_STORAGE_ORIGIN, electron_leveldb_dir, leveldb,
};

/// File name for persisted activity video player preferences inside the native data directory.
pub const ACTIVITY_PLAYER_FILE: &str = "activity-player.json";

const MAX_APP_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
const MIN_WINDOW_WIDTH: f64 = 800.0;
const MIN_WINDOW_HEIGHT: f64 = 500.0;
const DEFAULT_GATE_THRESHOLD: f32 = 15.0;
const MIN_MIC_SETTINGS_VERSION: f64 = 3.0;
const DEFAULT_IDLE_MINUTES: u32 = 15;
const MAX_IDLE_MINUTES: f64 = 1440.0;

/// Target platform rules for settings whose Electron storage differs between Linux and Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefsPlatform {
    Linux,
    Windows,
}

impl PrefsPlatform {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self::Linux
        }
    }
}

/// On-disk schema for `<data_dir>/activity-player.json`, matching `pylon_client_state::ActivityPlayer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityPlayerPrefs {
    /// 0 to 100.
    pub volume: u8,
    pub muted: bool,
    pub subtitles: bool,
}

impl Default for ActivityPlayerPrefs {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            subtitles: false,
        }
    }
}

/// Result of reading and translating Electron's preference sources.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedPrefs {
    pub settings: NativeSettings,
    /// `Some` when at least one of Electron's activity player preference keys was present.
    pub activity_player: Option<ActivityPlayerPrefs>,
    /// `true` when Electron had a non-default audio input or output device selected.
    pub device_reset_notice: bool,
    /// Count of corrupt files, damaged LevelDB spans, or malformed preference groups encountered.
    pub warnings: usize,
}

/// Reads `<electron_dir>/app-settings.json` and `<electron_dir>/Local Storage/leveldb` read-only
/// for the current platform and translates every transferable preference into native structures.
pub fn read_prefs(electron_dir: &Path) -> LoadedPrefs {
    read_prefs_for_platform(electron_dir, PrefsPlatform::current())
}

/// Platform-explicit version of [`read_prefs`], allowing deterministic tests for both Linux and
/// Windows transparency rules.
pub fn read_prefs_for_platform(electron_dir: &Path, platform: PrefsPlatform) -> LoadedPrefs {
    let mut warnings = 0usize;

    let app_settings = read_app_settings_json(electron_dir, &mut warnings);
    let local_storage = read_electron_local_storage(electron_dir, &mut warnings);

    let mut loaded = translate_prefs(app_settings.as_ref(), &local_storage, platform);
    loaded.warnings += warnings;
    loaded
}

/// Pure translation from parsed `app-settings.json` and `file://` `localStorage` key-value pairs
/// into [`LoadedPrefs`].
pub fn translate_prefs(
    app_settings: Option<&Value>,
    local_storage: &HashMap<String, String>,
    platform: PrefsPlatform,
) -> LoadedPrefs {
    let mut settings = NativeSettings::default();
    let mut device_reset_notice = false;
    let mut warnings = 0usize;

    if let Some(app) = app_settings {
        apply_app_settings(app, platform, &mut settings, &mut warnings);
    }

    apply_theme(local_storage, &mut settings, &mut warnings);
    apply_appearance_settings(local_storage, platform, &mut settings, &mut warnings);
    apply_animation_settings(local_storage, &mut settings, &mut warnings);
    apply_mic_settings(
        local_storage,
        &mut settings,
        &mut device_reset_notice,
        &mut warnings,
    );
    apply_audio_overrides(
        local_storage,
        "clientAudioOverrides",
        true,
        &mut settings,
        &mut warnings,
    );
    apply_audio_overrides(
        local_storage,
        "streamAudioOverrides",
        false,
        &mut settings,
        &mut warnings,
    );
    apply_auto_idle_settings(local_storage, &mut settings, &mut warnings);
    apply_notification_settings(local_storage, &mut settings, &mut warnings);
    apply_keybind_settings(local_storage, &mut settings, &mut warnings);
    apply_app_shortcut_settings(local_storage, &mut settings, &mut warnings);
    apply_interface_settings(local_storage, &mut settings, &mut warnings);
    apply_stream_prefs(local_storage, &mut settings, &mut warnings);
    apply_attachment_audio_volume(local_storage, &mut settings, &mut warnings);
    let activity_player = read_activity_player_prefs(local_storage, &mut warnings);

    settings.clamp();

    LoadedPrefs {
        settings,
        activity_player,
        device_reset_notice,
        warnings,
    }
}

fn read_app_settings_json(electron_dir: &Path, warnings: &mut usize) -> Option<Value> {
    let path = electron_dir.join(ELECTRON_APP_SETTINGS_FILE);
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(%err, "failed to stat Electron app-settings.json; using defaults");
            *warnings += 1;
            return None;
        }
    };
    if meta.len() > MAX_APP_SETTINGS_BYTES {
        tracing::warn!(
            bytes = meta.len(),
            "Electron app-settings.json exceeds size cap; using defaults"
        );
        *warnings += 1;
        return None;
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(%err, "failed to read Electron app-settings.json; using defaults");
            *warnings += 1;
            return None;
        }
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) if value.is_object() => Some(value),
        Ok(_) => {
            tracing::warn!("Electron app-settings.json root is not a JSON object; using defaults");
            *warnings += 1;
            None
        }
        Err(err) => {
            tracing::warn!(%err, "Electron app-settings.json is corrupt; using defaults");
            *warnings += 1;
            None
        }
    }
}

fn read_electron_local_storage(
    electron_dir: &Path,
    warnings: &mut usize,
) -> HashMap<String, String> {
    let leveldb_dir = electron_leveldb_dir(electron_dir);
    if !leveldb_dir.is_dir() {
        return HashMap::new();
    }
    let store = match leveldb::read(&leveldb_dir) {
        Ok(store) => store,
        Err(err) => {
            tracing::warn!(%err, "failed to read Electron LevelDB localStorage; using defaults");
            *warnings += 1;
            return HashMap::new();
        }
    };
    let (values, bad_entries) = leveldb::local_storage(&store, ELECTRON_LOCAL_STORAGE_ORIGIN);
    let total_damage = store.damaged + bad_entries;
    if total_damage > 0 {
        tracing::warn!(
            damaged_spans = store.damaged,
            bad_entries,
            "Electron LevelDB localStorage contained damaged entries; using recovered values"
        );
        *warnings += total_damage;
    }
    values
}

fn apply_app_settings(
    root: &Value,
    platform: PrefsPlatform,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = root.as_object() else {
        tracing::warn!("Electron app-settings.json is not a JSON object; using defaults");
        *warnings += 1;
        return;
    };

    if let Some(val) = obj.get("hardwareAcceleration") {
        match val.as_bool() {
            Some(hw) => settings.video.software_only = !hw,
            None => {
                tracing::warn!("invalid app-settings hardwareAcceleration; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(val) = obj.get("retainWindowBounds") {
        match val.as_bool() {
            Some(retain) => settings.general.retain_window_bounds = retain,
            None => {
                tracing::warn!("invalid app-settings retainWindowBounds; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(val) = obj.get("windowBounds")
        && !val.is_null()
    {
        match parse_window_bounds(val) {
            Some(bounds) => settings.window_bounds = Some(bounds),
            None => {
                tracing::warn!("invalid app-settings windowBounds; leaving unset");
                *warnings += 1;
            }
        }
    }

    if let Some(val) = obj.get("preventSleep") {
        match val.as_bool() {
            Some(prevent) => settings.general.keep_system_awake = prevent,
            None => {
                tracing::warn!("invalid app-settings preventSleep; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(val) = obj.get("checkUpdatesOnLaunch") {
        match val.as_bool() {
            Some(check) => settings.general.check_updates_on_launch = check,
            None => {
                tracing::warn!("invalid app-settings checkUpdatesOnLaunch; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(val) = obj.get("nativeShareMaxBitrateMbps") {
        match parse_share_max_bitrate_kbps(val) {
            Some(kbps) => settings.video.share_max_bitrate_kbps = kbps,
            None => {
                tracing::warn!("invalid app-settings nativeShareMaxBitrateMbps; using default");
                *warnings += 1;
            }
        }
    }

    if platform == PrefsPlatform::Linux
        && let Some(val) = obj.get("transparentWindow")
    {
        match val.as_bool() {
            Some(transparent) => settings.appearance.transparent = transparent,
            None => {
                tracing::warn!("invalid app-settings transparentWindow; using default");
                *warnings += 1;
            }
        }
    }
}

fn parse_window_bounds(val: &Value) -> Option<WindowBounds> {
    let obj = val.as_object()?;
    let x = obj.get("x")?.as_f64().filter(|v| v.is_finite())?;
    let y = obj.get("y")?.as_f64().filter(|v| v.is_finite())?;
    let width = obj
        .get("width")?
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let height = obj
        .get("height")?
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let maximized = obj.get("maximized").and_then(Value::as_bool) == Some(true);

    let x = x.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let y = y.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let width = width.round().clamp(MIN_WINDOW_WIDTH, f64::from(u32::MAX)) as u32;
    let height = height.round().clamp(MIN_WINDOW_HEIGHT, f64::from(u32::MAX)) as u32;

    Some(WindowBounds {
        x,
        y,
        width,
        height,
        maximized,
    })
}

fn parse_share_max_bitrate_kbps(val: &Value) -> Option<u32> {
    let mbps = val.as_f64().filter(|v| v.is_finite())?;
    if mbps.fract() != 0.0 {
        return None;
    }
    let whole = mbps as i64;
    match whole {
        4 | 6 | 8 | 10 | 15 | 20 => Some((whole as u32) * 1000),
        _ => None,
    }
}

fn apply_theme(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(raw) = local_storage.get("app-theme") else {
        return;
    };
    let trimmed = raw.trim();
    settings.appearance.theme = match trimmed {
        "studio" | "classic-dark" | "one-dark-pro" => ThemeId::Studio,
        "daylight" | "classic-light" => ThemeId::Daylight,
        "midnight" | "tokyo-night" => ThemeId::Midnight,
        "aurora" | "nord" => ThemeId::Aurora,
        "mocha" | "catppuccin-mocha" => ThemeId::Mocha,
        "terra" => ThemeId::Terra,
        "frappe" | "catppuccin-frappe" => ThemeId::Frappe,
        "dracula" => ThemeId::Dracula,
        "rose-pine" | "rose_pine" => ThemeId::RosePine,
        "gruvbox" => ThemeId::Gruvbox,
        _ => {
            tracing::warn!(theme = trimmed, "unknown Electron app-theme; using studio");
            *warnings += 1;
            ThemeId::Studio
        }
    };
}

fn parse_json_object(
    local_storage: &HashMap<String, String>,
    key: &str,
    warnings: &mut usize,
) -> Option<serde_json::Map<String, Value>> {
    let raw = local_storage.get(key)?;
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Some(map),
        Ok(_) => {
            tracing::warn!(
                key,
                "Electron localStorage preference is not a JSON object; using defaults"
            );
            *warnings += 1;
            None
        }
        Err(err) => {
            tracing::warn!(key, %err, "Electron localStorage preference is invalid JSON; using defaults");
            *warnings += 1;
            None
        }
    }
}

fn apply_appearance_settings(
    local_storage: &HashMap<String, String>,
    platform: PrefsPlatform,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "appearanceSettings", warnings) else {
        return;
    };

    if platform == PrefsPlatform::Windows
        && let Some(val) = obj.get("transparencyEnabled").and_then(Value::as_bool)
    {
        settings.appearance.transparent = val;
    }

    if let Some(opacity) = obj
        .get("transparencyOpacity")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        settings.appearance.opacity = opacity.round().clamp(10.0, 100.0) as u8;
    }

    if let Some(gradients) = obj.get("gradientsEnabled").and_then(Value::as_bool) {
        settings.appearance.gradients = gradients;
    }

    if let Some(shadows) = obj.get("shadowsEnabled").and_then(Value::as_bool) {
        settings.appearance.shadows = shadows;
    }

    if let Some(font) = obj.get("fontFamily").and_then(Value::as_str) {
        settings.appearance.font = if font == "system" {
            UiFont::System
        } else {
            UiFont::Inter
        };
    }

    if let Some(side) = obj.get("clientPanelPosition").and_then(Value::as_str) {
        settings.chat.sidebar_side = if side == "right" {
            SidebarSide::Right
        } else {
            SidebarSide::Left
        };
    }

    if let Some(display) = obj.get("messageDisplay").and_then(Value::as_str) {
        settings.chat.message_display = if display == "compact" {
            MessageDisplay::Compact
        } else {
            MessageDisplay::Cozy
        };
    }

    if let Some(tags) = obj.get("showGroupTags").and_then(Value::as_bool) {
        settings.appearance.group_tags = tags;
    }

    if let Some(icons) = obj.get("showGroupIcons").and_then(Value::as_bool) {
        settings.appearance.group_icons = icons;
    }
}

fn apply_animation_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "animationSettings", warnings) else {
        return;
    };

    let motion_on = |key: &str| -> bool {
        obj.get(key)
            .and_then(Value::as_str)
            .is_none_or(|val| val != "off")
    };

    if let Some(enabled) = obj.get("enabled").and_then(Value::as_bool) {
        settings.motion.enabled = enabled;
    }
    settings.motion.switch_views = motion_on("channelSwitch");
    settings.motion.user_join = motion_on("userJoin");
    settings.motion.channel_list = motion_on("channelList");
    settings.motion.new_messages = motion_on("messages");
    settings.motion.overlays = motion_on("overlays");
    settings.motion.stream_focus = motion_on("streamFocus");
    settings.motion.tabs = motion_on("tabs");
    settings.motion.call_bar = motion_on("callBar");
}

fn is_non_default_device(val: Option<&Value>) -> bool {
    matches!(val.and_then(Value::as_str), Some(id) if !id.is_empty() && id != "default")
}

fn apply_mic_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    device_reset_notice: &mut bool,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "micSettings", warnings) else {
        return;
    };

    if is_non_default_device(obj.get("deviceId"))
        || is_non_default_device(obj.get("outputDeviceId"))
    {
        *device_reset_notice = true;
    }

    if let Some(output_vol) = obj
        .get("outputVolume")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        settings.audio.master_volume = ((output_vol / 100.0) as f32).clamp(0.0, 2.0);
    }

    if let Some(hifi) = obj.get("hifiVoice").and_then(Value::as_bool) {
        settings.audio.profile = if hifi {
            StoredProfile::Hifi
        } else {
            StoredProfile::Speech
        };
    }

    if let Some(ec) = obj.get("echoCancellation").and_then(Value::as_bool) {
        settings.audio.echo_cancellation = ec;
    }

    let use_rnnoise = obj.get("useRnnoise").and_then(Value::as_bool);
    let noise_suppression = obj.get("noiseSuppression").and_then(Value::as_bool);
    settings.audio.noise_suppression = match (use_rnnoise, noise_suppression) {
        (Some(true), _) => StoredNoiseSuppression::Rnnoise,
        (_, Some(true)) => StoredNoiseSuppression::Standard,
        (None, None) => StoredNoiseSuppression::Rnnoise,
        _ => StoredNoiseSuppression::Off,
    };

    if let Some(agc) = obj.get("autoGainControl").and_then(Value::as_bool) {
        settings.audio.gain_control = agc;
    }

    if let Some(gate) = obj.get("useVolumeGate").and_then(Value::as_bool) {
        settings.audio.gate = gate;
    }

    let settings_version_ok = obj
        .get("settingsVersion")
        .and_then(Value::as_f64)
        .is_some_and(|v| v.is_finite() && v >= MIN_MIC_SETTINGS_VERSION);
    if !settings_version_ok {
        settings.audio.gate_threshold = DEFAULT_GATE_THRESHOLD;
    } else if let Some(threshold) = obj
        .get("volumeGateThreshold")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        settings.audio.gate_threshold = (threshold as f32).clamp(0.0, 100.0);
    }

    if let Some(enabled) = obj.get("streamAttenuationEnabled").and_then(Value::as_bool) {
        settings.audio.attenuation.enabled = enabled;
    }
    if let Some(amount) = obj
        .get("streamAttenuation")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        settings.audio.attenuation.amount = (amount as f32).clamp(0.0, 100.0);
    }
    if let Some(others) = obj.get("streamAttenuationOthers").and_then(Value::as_bool) {
        settings.audio.attenuation.others = others;
    }
    if let Some(self_speaking) = obj.get("streamAttenuationSelf").and_then(Value::as_bool) {
        settings.audio.attenuation.self_speaking = self_speaking;
    }
}

fn apply_audio_overrides(
    local_storage: &HashMap<String, String>,
    key: &str,
    is_peers: bool,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, key, warnings) else {
        return;
    };

    for (host, clients_val) in obj {
        let host = host.trim();
        if host.is_empty() {
            continue;
        }
        let Some(clients_obj) = clients_val.as_object() else {
            tracing::warn!(key, "skipping non-object server audio overrides entry");
            *warnings += 1;
            continue;
        };
        for (client_id, entry_val) in clients_obj {
            let client_id = client_id.trim();
            if client_id.is_empty() {
                continue;
            }
            let Some(entry_obj) = entry_val.as_object() else {
                tracing::warn!(key, "skipping non-object client audio override entry");
                *warnings += 1;
                continue;
            };
            let gain = entry_obj
                .get("volume")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .map_or(1.0, |v| (v as f32).clamp(0.0, 2.0));
            let muted = entry_obj.get("muted").and_then(Value::as_bool) == Some(true);
            if gain == 1.0 && !muted {
                continue;
            }
            let level = AudioLevel { gain, muted };
            let server_entry = settings.per_server.entry(host.to_owned()).or_default();
            if is_peers {
                server_entry.peers.insert(client_id.to_owned(), level);
            } else {
                server_entry.streams.insert(client_id.to_owned(), level);
            }
        }
    }
}

fn apply_auto_idle_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "autoIdleSettings", warnings) else {
        return;
    };

    if let Some(enabled) = obj.get("enabled").and_then(Value::as_bool) {
        settings.general.auto_idle_enabled = enabled;
    }

    if let Some(raw_minutes) = obj.get("minutes") {
        let valid = raw_minutes
            .as_f64()
            .filter(|v| v.is_finite() && v.fract() == 0.0 && (1.0..=MAX_IDLE_MINUTES).contains(v))
            .map(|v| v as u32);
        match valid {
            Some(minutes) => settings.general.auto_idle_minutes = minutes,
            None => {
                tracing::warn!("invalid Electron autoIdleSettings.minutes; using default");
                *warnings += 1;
                settings.general.auto_idle_minutes = DEFAULT_IDLE_MINUTES;
            }
        }
    }
}

fn apply_notification_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    if let Some(raw) = local_storage.get("osNotifyEnabled") {
        settings.notifications.os_enabled = raw.trim() != "false";
    }
    if let Some(raw) = local_storage.get("unreadBadge") {
        settings.notifications.unread_badge = raw.trim() != "false";
    }
    if let Some(raw) = local_storage.get("taskbarFlash") {
        settings.notifications.taskbar_flash = raw.trim() != "false";
    }
    if let Some(raw) = local_storage.get("soundpack") {
        match raw.trim() {
            "default" => settings.notifications.soundpack = SoundPack::Default,
            "tts" => settings.notifications.soundpack = SoundPack::TeamSpeakTts,
            other => {
                tracing::warn!(
                    soundpack = other,
                    "unknown Electron soundpack; using default"
                );
                *warnings += 1;
                settings.notifications.soundpack = SoundPack::Default;
            }
        }
    }
    if let Some(raw) = local_storage.get("soundVolume") {
        match raw.trim().parse::<f64>() {
            Ok(vol) if vol.is_finite() => {
                settings.sounds.volume = (vol.clamp(0.0, 100.0) / 100.0) as f32;
            }
            _ => {
                tracing::warn!("invalid Electron soundVolume; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(obj) = parse_json_object(local_storage, "soundState", warnings) {
        for (electron_id, val) in obj {
            let Some(row) = map_electron_notification_row(&electron_id) else {
                continue;
            };
            let state = match val.as_str() {
                Some("off") => SoundState::Off,
                Some("on") => SoundState::On,
                Some("pin") => SoundState::Pinned,
                _ => continue,
            };
            settings.notifications.sounds.insert(row, state);
        }
    }

    if let Some(obj) = parse_json_object(local_storage, "toastState", warnings) {
        for (electron_id, val) in obj {
            let Some(row) = map_electron_notification_row(&electron_id) else {
                continue;
            };
            if settings.notifications.banner(row).is_some()
                && let Some(enabled) = val.as_bool()
            {
                settings.notifications.banners.insert(row, enabled);
            }
        }
    }

    if let Some(obj) = parse_json_object(local_storage, "osNotifyState", warnings) {
        for (electron_id, val) in obj {
            let Some(row) = map_electron_notification_row(&electron_id) else {
                continue;
            };
            if settings.notifications.os_row(row).is_some()
                && let Some(enabled) = val.as_bool()
            {
                settings.notifications.os_rows.insert(row, enabled);
            }
        }
    }
}

/// Maps an Electron `sounds.js` notification row ID to its native [`NotificationRow`].
///
/// The 2 Electron-only rows without a native equivalent return `None` and are dropped silently.
pub fn map_electron_notification_row(electron_id: &str) -> Option<NotificationRow> {
    use Cue::*;
    use NotificationRow::{DirectMessage, Mention, Sound};

    match electron_id {
        "channel_switched" => Some(Sound(ChannelSwitched)),
        "you_were_moved" => Some(Sound(YouWereMoved)),
        "you_kicked_channel" => Some(Sound(TakenOut)),
        "neutral_switched_tocurrentchannel" => Some(Sound(SomeoneJoined)),
        "neutral_switched_awayfromcurrentchannel" => Some(Sound(SomeoneLeft)),
        "neutral_moved_tocurrentchannel" => Some(Sound(SomeoneMovedIn)),
        "neutral_moved_awayfromcurrentchannel" => Some(Sound(SomeoneMovedOut)),
        "neutral_connection_connectionlost_currentchannel" => Some(Sound(SomeoneConnectionLost)),
        "mic_muted" => Some(Sound(MicMuted)),
        "mic_activated" => Some(Sound(MicUnmuted)),
        "sound_muted" => Some(Sound(SoundMuted)),
        "sound_resumed" => Some(Sound(SoundUnmuted)),
        "stream_started" => Some(Sound(StreamStarted)),
        "stream_stopped" => Some(Sound(StreamStopped)),
        "call_ringing" => Some(Sound(IncomingCall)),
        "chat_message_inbound" => Some(Sound(MessageReceived)),
        "chat_message_outbound" => Some(Sound(MessageSent)),
        "you_were_poked" => Some(Sound(Poked)),
        "stop_talking" => Some(Sound(TalkingWhileMuted)),
        "you_were_gagged" => Some(Sound(Gagged)),
        "you_were_ungagged" => Some(Sound(Ungagged)),
        "connected" => Some(Sound(Connected)),
        "disconnected" => Some(Sound(Disconnected)),
        "connection_lost" => Some(Sound(ConnectionLost)),
        "away_activated" => Some(Sound(AwayOn)),
        "away_deactivated" => Some(Sound(AwayOff)),
        "channel_created" => Some(Sound(ChannelCreated)),
        "channel_edited" => Some(Sound(ChannelEdited)),
        "channel_deleted" => Some(Sound(ChannelDeleted)),
        "your_channel_was_edited" => Some(Sound(YourChannelEdited)),
        "you_kicked_server" => Some(Sound(YouKickedServer)),
        "you_were_banned" => Some(Sound(YouWereBanned)),
        "neutral_kicked_channel_awayfromcurrentchannel" => Some(Sound(SomeoneKickedChannel)),
        "neutral_kicked_server_currentchannel" => Some(Sound(SomeoneKickedServer)),
        "neutral_banned_server_currentchannel" => Some(Sound(SomeoneBanned)),
        "error" => Some(Sound(Error)),
        "insufficient_permissions" => Some(Sound(InsufficientPermissions)),
        "channel_moved" => Some(Sound(ChannelMoved)),
        "activity_card_deal" => Some(Sound(ActivityCardDeal)),
        "activity_card_slide" => Some(Sound(ActivityCardSlide)),
        "activity_card_shuffle" => Some(Sound(ActivityCardShuffle)),
        "activity_card_place" => Some(Sound(ActivityCardPlace)),
        "dm_received" => Some(DirectMessage),
        "mentioned" => Some(Mention),
        _ => None,
    }
}

fn apply_keybind_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "keybindSettings", warnings) else {
        return;
    };

    settings.keys.mute = parse_optional_keybind(obj.get("toggleMicMute"), warnings);
    settings.keys.deafen = parse_optional_keybind(obj.get("toggleSoundMute"), warnings);
}

fn parse_optional_keybind(val: Option<&Value>, warnings: &mut usize) -> Option<KeyCombo> {
    let val = val?;
    if val.is_null() {
        return None;
    }
    let Some(raw) = val.as_str() else {
        tracing::warn!("invalid non-string Electron keybind value; clearing keybind");
        *warnings += 1;
        return None;
    };
    let parsed = translate_electron_keybind(raw);
    if parsed.is_none() {
        tracing::warn!("unrecognized Electron keybind string; clearing keybind");
        *warnings += 1;
    }
    parsed
}

fn apply_app_shortcut_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "appShortcutSettings", warnings) else {
        return;
    };

    let mut shortcuts = AppShortcutSettings::default();
    apply_shortcut_slot(&obj, "nextTab", &mut shortcuts.next_tab, warnings);
    apply_shortcut_slot(&obj, "prevTab", &mut shortcuts.previous_tab, warnings);
    apply_shortcut_slot(&obj, "closeTab", &mut shortcuts.close_tab, warnings);
    apply_shortcut_slot(&obj, "reopenTab", &mut shortcuts.reopen_tab, warnings);
    for (idx, slot) in shortcuts.tabs.iter_mut().enumerate() {
        let key = format!("tab{}", idx + 1);
        apply_shortcut_slot(&obj, &key, slot, warnings);
    }
    apply_shortcut_slot(&obj, "lastTab", &mut shortcuts.last_tab, warnings);

    settings.shortcuts = shortcuts;
}

fn apply_shortcut_slot(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    slot: &mut Option<KeyCombo>,
    warnings: &mut usize,
) {
    let Some(val) = obj.get(key) else {
        return;
    };
    if val.is_null() {
        *slot = None;
        return;
    }
    let Some(raw) = val.as_str() else {
        tracing::warn!(
            key,
            "invalid non-string Electron app shortcut; clearing slot"
        );
        *warnings += 1;
        *slot = None;
        return;
    };
    match translate_electron_keybind(raw) {
        Some(combo) => *slot = Some(combo),
        None => {
            tracing::warn!(key, "unrecognized Electron app shortcut; clearing slot");
            *warnings += 1;
            *slot = None;
        }
    }
}

fn apply_interface_settings(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    if let Some(raw) = local_storage.get("sidebar-width") {
        let trimmed = raw.trim();
        let numeric = trimmed.strip_suffix("px").unwrap_or(trimmed).trim();
        match numeric.parse::<f64>() {
            Ok(width) if width.is_finite() => {
                settings.interface.sidebar_width = (width as f32).clamp(204.0, 550.0);
            }
            _ => {
                tracing::warn!("invalid Electron sidebar-width; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(raw) = local_storage.get("dmCallBarExpanded") {
        settings.interface.call_bar_expanded = raw.trim() == "1";
    }

    if let Some(raw) = local_storage.get("streamDebugInfo") {
        settings.video.debug_info = raw.trim() == "1";
    }
}

fn apply_stream_prefs(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "streamPrefs", warnings) else {
        return;
    };

    if let Some(fps) = obj
        .get("fps")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        match fps.round() as i64 {
            30 => settings.video.share_fps = 30,
            60 => settings.video.share_fps = 60,
            _ => {
                tracing::warn!("unsupported Electron streamPrefs.fps; using default");
                *warnings += 1;
            }
        }
    }

    if let Some(res) = obj.get("resolution").and_then(Value::as_str) {
        settings.video.share_height = match res {
            "720p" => 720,
            "1080p" => 1080,
            "1440p" => 1440,
            "4K" | "2160p" => 2160,
            _ => 1080,
        };
    }

    if let Some(opt) = obj.get("optimizeFor").and_then(Value::as_str) {
        settings.video.share_prefer_motion = opt != "detail";
    }

    if let Some(codec) = obj.get("codecPref").and_then(Value::as_str) {
        settings.video.share_codec = match codec {
            "h264" => PreferredCodec::H264,
            "av1" => PreferredCodec::Av1,
            _ => PreferredCodec::Automatic,
        };
    }

    if let Some(audio_off) = obj.get("audioOff").and_then(Value::as_bool) {
        settings.video.share_sound = !audio_off;
    }
}

fn apply_attachment_audio_volume(
    local_storage: &HashMap<String, String>,
    settings: &mut NativeSettings,
    warnings: &mut usize,
) {
    let Some(obj) = parse_json_object(local_storage, "attachments.audio.volume", warnings) else {
        return;
    };

    if let Some(volume) = obj
        .get("volume")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        settings.player.volume = volume.round().clamp(0.0, 100.0) as u8;
    }

    if let Some(muted) = obj.get("muted").and_then(Value::as_bool) {
        settings.player.muted = muted;
    }
}

fn read_activity_player_prefs(
    local_storage: &HashMap<String, String>,
    warnings: &mut usize,
) -> Option<ActivityPlayerPrefs> {
    let volume_obj = parse_json_object(local_storage, "activities.player.volume", warnings);
    let captions_obj = parse_json_object(local_storage, "activities.player.captions", warnings);

    if volume_obj.is_none() && captions_obj.is_none() {
        return None;
    }

    let mut prefs = ActivityPlayerPrefs::default();
    if let Some(obj) = volume_obj {
        if let Some(volume) = obj
            .get("volume")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
        {
            prefs.volume = volume.round().clamp(0.0, 100.0) as u8;
        }
        if let Some(muted) = obj.get("muted").and_then(Value::as_bool) {
            prefs.muted = muted;
        }
    }
    if let Some(obj) = captions_obj
        && let Some(on) = obj.get("on").and_then(Value::as_bool)
    {
        prefs.subtitles = on;
    }

    Some(prefs)
}

/// Translates an Electron accelerator, legacy DOM `code`, or `uIOhook` keybind string into a
/// native [`KeyCombo`].
///
/// Standalone modifier-only binds, duplicate modifiers, and unrecognized tokens return `None`.
pub fn translate_electron_keybind(raw: &str) -> Option<KeyCombo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut tokens: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    let key_token = tokens.pop()?;
    if key_token.is_empty() {
        return None;
    }

    let mut alt_gr = false;
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut meta = false;

    for token in tokens {
        if token.is_empty() {
            return None;
        }
        let slot = match token.to_ascii_lowercase().as_str() {
            "altgr" => &mut alt_gr,
            "ctrl" | "control" | "ctrlleft" | "ctrlright" | "controlleft" | "controlright"
            | "commandorcontrol" | "cmdorctrl" => &mut ctrl,
            "alt" | "altleft" | "altright" => &mut alt,
            "shift" | "shiftleft" | "shiftright" => &mut shift,
            "meta" | "super" | "command" | "cmd" | "metaleft" | "metaright" | "superleft"
            | "superright" | "osleft" | "osright" => &mut meta,
            _ => return None,
        };
        if std::mem::replace(slot, true) {
            return None;
        }
    }

    let key = normalize_electron_key_name(key_token)?;

    let mut formatted = String::new();
    for (held, name) in [
        (alt_gr, "AltGr"),
        (ctrl, "Ctrl"),
        (alt, "Alt"),
        (shift, "Shift"),
        (meta, "Meta"),
    ] {
        if held {
            formatted.push_str(name);
            formatted.push('+');
        }
    }
    formatted.push_str(&key);
    KeyCombo::parse(&formatted)
}

fn normalize_electron_key_name(token: &str) -> Option<String> {
    // Reject modifier-only binds; Electron never produced standalone modifier keybinds.
    let lower = token.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "ctrl"
            | "control"
            | "ctrlleft"
            | "ctrlright"
            | "controlleft"
            | "controlright"
            | "alt"
            | "altleft"
            | "altright"
            | "altgr"
            | "shift"
            | "shiftleft"
            | "shiftright"
            | "meta"
            | "metaleft"
            | "metaright"
            | "super"
            | "superleft"
            | "superright"
            | "command"
            | "cmd"
            | "commandorcontrol"
            | "cmdorctrl"
            | "osleft"
            | "osright"
    ) {
        return None;
    }

    // Single ASCII letter or digit.
    if let [b] = token.as_bytes() {
        if b.is_ascii_alphabetic() {
            return Some((b.to_ascii_uppercase() as char).to_string());
        }
        if b.is_ascii_digit() {
            return Some((*b as char).to_string());
        }
    }

    // DOM KeyboardEvent.code KeyA..KeyZ / Digit0..Digit9.
    if let Some(rest) = lower.strip_prefix("key")
        && let [b] = rest.as_bytes()
        && b.is_ascii_alphabetic()
    {
        return Some((b.to_ascii_uppercase() as char).to_string());
    }
    if let Some(rest) = lower.strip_prefix("digit")
        && let [b] = rest.as_bytes()
        && b.is_ascii_digit()
    {
        return Some((*b as char).to_string());
    }

    // Function keys F1..F24.
    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(n) = rest.parse::<u8>()
        && (1..=24).contains(&n)
        && n.to_string() == rest
    {
        return Some(format!("F{n}"));
    }

    // Numpad digits num0..num9 / Numpad0..Numpad9.
    if let Some(rest) = lower
        .strip_prefix("numpad")
        .or_else(|| lower.strip_prefix("num"))
        && let [b] = rest.as_bytes()
        && b.is_ascii_digit()
    {
        return Some(format!("num{}", *b as char));
    }

    let mapped = match lower.as_str() {
        "numpadinsert" => "num0",
        "numpadend" => "num1",
        "numpadarrowdown" => "num2",
        "numpadpagedown" => "num3",
        "numpadarrowleft" => "num4",
        "numpadarrowright" => "num6",
        "numpadhome" => "num7",
        "numpadarrowup" => "num8",
        "numpadpageup" => "num9",
        "numadd" | "numpadadd" => "numadd",
        "numsub" | "numpadsubtract" => "numsub",
        "nummult" | "numpadmultiply" => "nummult",
        "numdiv" | "numpaddivide" => "numdiv",
        "numdec" | "numpaddecimal" | "numpaddelete" => "numdec",
        "enter" | "numpadenter" => "Enter",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        "`" | "backquote" => "`",
        "\\" | "backslash" => "\\",
        "[" | "bracketleft" => "[",
        "]" | "bracketright" => "]",
        "," | "comma" => ",",
        "=" | "equal" => "=",
        "-" | "minus" => "-",
        "." | "period" => ".",
        "\"" | "quote" => "\"",
        ";" | "semicolon" => ";",
        "/" | "slash" => "/",
        "volumeup" | "audiovolumeup" => "VolumeUp",
        "volumedown" | "audiovolumedown" => "VolumeDown",
        "volumemute" | "audiovolumemute" => "VolumeMute",
        "mediaplaypause" => "MediaPlayPause",
        "mediastop" => "MediaStop",
        "medianexttrack" | "mediatracknext" => "MediaNextTrack",
        "mediaprevioustrack" | "mediatrackprevious" => "MediaPreviousTrack",
        "backspace" => "Backspace",
        "capslock" => "CapsLock",
        "delete" => "Delete",
        "end" => "End",
        "escape" => "Escape",
        "home" => "Home",
        "insert" => "Insert",
        "numlock" => "NumLock",
        "pagedown" => "PageDown",
        "pageup" => "PageUp",
        "printscreen" => "PrintScreen",
        "scrolllock" => "ScrollLock",
        "space" => "Space",
        "tab" => "Tab",
        "xbutton1" => "XButton1",
        "xbutton2" => "XButton2",
        _ => return None,
    };
    Some(mapped.to_owned())
}
