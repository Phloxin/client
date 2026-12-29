use std::{collections::BTreeMap, fmt::Debug};

use pylon_call_api::{
    AttenuationSettings, AudioLevel, AudioSettings, InterfaceSettings, KeyCombo, KeySettings,
    NativeSettings, Optimize, PreferredCodec, ResumeCall, ServerAudioOverrides, ShareOptions,
    ShareSound, Snowflake, SoundSettings, StoredEchoReference, StoredInputMode,
    StoredNoiseSuppression, StoredProfile, TileKey, VideoSettings, VideoSource, ViewRole,
};
use serde::{Serialize, de::DeserializeOwned};

fn round_trips<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: T) {
    let written = serde_json::to_string(&value).unwrap();
    let read: T = serde_json::from_str(&written).unwrap();
    assert_eq!(read, value, "{written}");
}

fn combo(text: &str) -> Option<KeyCombo> {
    Some(KeyCombo::parse(text).unwrap())
}

#[test]
fn the_call_to_resume_round_trips() {
    for source in [VideoSource::Screen, VideoSource::Camera] {
        round_trips(source);
    }
    let tile = TileKey {
        client: Snowflake::from(383_686_472_366_030_848),
        source: VideoSource::Camera,
    };
    round_trips(tile.clone());
    round_trips(ResumeCall {
        channel: Snowflake::from(7),
        muted: true,
        deafened: false,
        watched: vec![tile],
    });
    for role in [
        ViewRole::Focused,
        ViewRole::Grid,
        ViewRole::Thumbnail,
        ViewRole::Hidden,
    ] {
        round_trips(role);
    }
}

#[test]
fn share_options_round_trip() {
    for optimize in [Optimize::Detail, Optimize::Motion] {
        round_trips(optimize);
    }
    for codec in [
        PreferredCodec::Automatic,
        PreferredCodec::H264,
        PreferredCodec::Av1,
    ] {
        round_trips(codec);
    }
    for sound in [
        ShareSound::Off,
        ShareSound::SharedApp,
        ShareSound::SystemWithoutPylon,
        ShareSound::System,
        ShareSound::Apps(vec!["mpv".into(), "firefox".into()]),
    ] {
        round_trips(sound.clone());
        round_trips(ShareOptions {
            fps: 60,
            height: 1440,
            optimize: Optimize::Motion,
            codec: PreferredCodec::Av1,
            sound,
        });
    }
}

#[test]
fn settings_round_trip() {
    for profile in [StoredProfile::Speech, StoredProfile::Hifi] {
        round_trips(profile);
    }
    for choice in [
        StoredNoiseSuppression::Off,
        StoredNoiseSuppression::Rnnoise,
        StoredNoiseSuppression::Standard,
    ] {
        round_trips(choice);
    }
    for reference in [StoredEchoReference::Own, StoredEchoReference::Loopback] {
        round_trips(reference);
    }
    for mode in [
        StoredInputMode::VoiceActivity,
        StoredInputMode::PushToTalk,
        StoredInputMode::ToggleToTalk,
    ] {
        round_trips(mode);
    }

    let attenuation = AttenuationSettings {
        enabled: true,
        amount: 65.0,
        others: false,
        self_speaking: true,
    };
    let audio = AudioSettings {
        input_device: "usb-mic".into(),
        input_mode: StoredInputMode::ToggleToTalk,
        attenuation,
        ..AudioSettings::default()
    };
    let video = VideoSettings {
        decode_adapter: Some("adapter".into()),
        share_height: 720,
        share_codec: PreferredCodec::H264,
        share_sound: false,
        ..VideoSettings::default()
    };
    let keys = KeySettings {
        mute: combo("Ctrl+Shift+F9"),
        deafen: None,
        talk: combo("AltGr+num0"),
    };
    let sounds = SoundSettings { volume: 0.25 };
    let interface = InterfaceSettings {
        server: "pylon.example".into(),
        user: "ana".into(),
        sidebar_width: 300.0,
        call_bar_expanded: true,
        away_for_idle: true,
    };
    let level = AudioLevel {
        gain: 1.75,
        muted: true,
    };
    let server = ServerAudioOverrides {
        peers: BTreeMap::from([("100".into(), level)]),
        streams: BTreeMap::from([("200".into(), AudioLevel::default())]),
    };
    round_trips(attenuation);
    round_trips(audio.clone());
    round_trips(video.clone());
    round_trips(keys.clone());
    round_trips(sounds.clone());
    round_trips(interface.clone());
    round_trips(level);
    round_trips(server.clone());
    round_trips(NativeSettings {
        audio,
        video,
        per_server: BTreeMap::from([("pylon.example".into(), server)]),
        keys,
        sounds,
        interface,
        ..NativeSettings::default()
    });
}

#[test]
fn clamp_bounds_sound_volume_and_sidebar_width() {
    let mut settings = NativeSettings::default();
    settings.sounds.volume = f32::NAN;
    settings.interface.sidebar_width = f32::INFINITY;
    settings.clamp();
    assert_eq!(settings.sounds.volume, 0.5);
    assert_eq!(settings.interface.sidebar_width, 240.0);

    settings.sounds.volume = 3.0;
    settings.interface.sidebar_width = 50.0;
    settings.clamp();
    assert_eq!(settings.sounds.volume, 1.0);
    assert_eq!(settings.interface.sidebar_width, 204.0);

    // A width stored before this was the least.
    settings.interface.sidebar_width = 180.0;
    settings.clamp();
    assert_eq!(settings.interface.sidebar_width, 204.0);

    settings.sounds.volume = -1.0;
    settings.interface.sidebar_width = 999.0;
    settings.clamp();
    assert_eq!(settings.sounds.volume, 0.0);
    assert_eq!(settings.interface.sidebar_width, 550.0);
}

#[test]
fn a_file_that_does_not_say_whose_away_it_is_leaves_it_to_the_user() {
    let text = r#"{ "interface": { "user": "ana", "call_bar_expanded": true } }"#;
    let read: NativeSettings = serde_json::from_str(text).unwrap();
    let interface = InterfaceSettings {
        user: "ana".into(),
        call_bar_expanded: true,
        ..InterfaceSettings::default()
    };
    assert_eq!(read.interface, interface);
    assert!(!read.interface.away_for_idle);
}
