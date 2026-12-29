// The fixtures are `settings.json` as written before the file had its `keys`, `sounds` and
// `interface` sections and the `video` section its height, codec and sound.

use pylon_call_api::{
    AudioLevel, NativeSettings, PreferredCodec, StoredEchoReference, StoredInputMode,
    StoredNoiseSuppression, StoredProfile,
};
use serde_json::Value;

const DEFAULTS: &str = include_str!("fixtures/settings-defaults.json");
const EVERY_FIELD: &str = include_str!("fixtures/settings-every-field.json");

fn read(contents: &str) -> NativeSettings {
    serde_json::from_str(contents).unwrap()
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
fn an_existing_file_loads_the_values_it_holds() {
    let settings = read(EVERY_FIELD);
    assert_eq!(settings.version, 1);

    let audio = &settings.audio;
    assert_eq!(audio.input_device, "usb-mic");
    assert_eq!(audio.output_device, "headphones");
    assert_eq!(audio.echo_reference, StoredEchoReference::Loopback);
    assert_eq!(audio.master_volume, 1.5);
    assert_eq!(audio.input_mode, StoredInputMode::PushToTalk);
    assert_eq!(audio.profile, StoredProfile::Hifi);
    assert!(audio.echo_cancellation);
    assert_eq!(audio.noise_suppression, StoredNoiseSuppression::Standard);
    assert!(audio.gain_control);
    assert!(audio.gate);
    assert_eq!(audio.gate_threshold, 35.0);
    assert_eq!(audio.mic_gain_db, -6.0);
    assert!(audio.attenuation.enabled);
    assert_eq!(audio.attenuation.amount, 65.0);
    assert!(!audio.attenuation.others);
    assert!(audio.attenuation.self_speaking);

    let video = &settings.video;
    assert_eq!(video.decode_adapter.as_deref(), Some("/dev/dri/renderD128"));
    assert!(video.software_only);
    assert_eq!(video.share_fps, 45);
    assert_eq!(video.share_max_bitrate_kbps, 25_000);
    assert!(video.share_prefer_motion);
    assert_eq!(video.camera_device.as_deref(), Some("camera-1"));

    let level = |gain, muted| AudioLevel { gain, muted };
    assert_eq!(settings.per_server.len(), 2);
    assert_eq!(
        settings.peer_audio("host-a.example", "100"),
        level(1.75, false)
    );
    assert_eq!(
        settings.peer_audio("host-b.example", "100"),
        level(0.25, true)
    );
    assert_eq!(
        settings.stream_audio("host-a.example", "200"),
        level(0.5, false)
    );
}

#[test]
fn an_existing_file_keeps_its_share_rate_and_detail_and_gains_the_new_defaults() {
    let settings = read(DEFAULTS);
    assert_eq!(settings.video.share_fps, 60);
    assert!(!settings.video.share_prefer_motion);
    assert_eq!(settings.video.share_height, 1080);
    assert_eq!(settings.video.share_codec, PreferredCodec::Automatic);
    assert!(settings.video.share_sound);
    let new = NativeSettings::default();
    assert_eq!(settings.audio, new.audio);
    assert_eq!(settings.keys, new.keys);
    assert_eq!(settings.sounds, new.sounds);
    assert_eq!(settings.interface, new.interface);
}

#[test]
fn an_existing_file_is_written_back_with_every_field_it_had() {
    for contents in [DEFAULTS, EVERY_FIELD] {
        let written = serde_json::to_value(read(contents)).unwrap();
        assert_keeps(&serde_json::from_str(contents).unwrap(), &written, "");
        assert_eq!(
            serde_json::from_value::<NativeSettings>(written).unwrap(),
            read(contents)
        );
    }
}

#[test]
fn a_key_combination_that_does_not_parse_reads_as_unassigned_and_keeps_the_rest() {
    for unreadable in [
        r#""""#,
        r#""Ctrl+""#,
        r#""Shift""#,
        r#""Ctrl+Ctrl""#,
        r#""Hyper+A""#,
        r#""Ctrl+Ctrl+A""#,
        r#""Ctrl+ArrowLeft""#,
        "null",
        "7",
        "-1.5",
        "true",
        r#"["Ctrl+A"]"#,
        r#"{"key": "A"}"#,
    ] {
        let mut file: Value = serde_json::from_str(EVERY_FIELD).unwrap();
        file["keys"] = serde_json::json!({
            "mute": serde_json::from_str::<Value>(unreadable).unwrap(),
            "deafen": "Ctrl+Shift+F9",
        });
        let settings = read(&file.to_string());
        assert_eq!(settings.keys.mute, None, "{unreadable}");
        assert_eq!(
            settings.keys.deafen.as_ref().unwrap().to_string(),
            "Ctrl+Shift+F9"
        );
        assert_eq!(settings.keys.talk, None);
        assert_eq!(settings.audio, read(EVERY_FIELD).audio, "{unreadable}");
        assert_eq!(settings.video, read(EVERY_FIELD).video);
        assert_eq!(settings.per_server, read(EVERY_FIELD).per_server);
    }
}

#[test]
fn a_file_of_a_newer_version_reads_as_that_version() {
    let settings = read(r#"{ "version": 2, "something_newer": true }"#);
    assert_eq!(settings.version, 2);
}
