use pylon_call_api::{
    AttenuationSettings, AudioLevel, AudioSettings, InterfaceSettings, KeySettings, NativeSettings,
    PreferredCodec, SETTINGS_VERSION, SoundSettings, StoredEchoReference, StoredInputMode,
    StoredNoiseSuppression, StoredProfile, VideoSettings,
};

#[test]
fn the_defaults_of_a_new_settings_file() {
    let settings = NativeSettings::default();
    assert_eq!(SETTINGS_VERSION, 1);
    assert_eq!(settings.version, 1);
    assert!(settings.per_server.is_empty());

    let audio = settings.audio;
    assert_eq!(audio.input_device, "default");
    assert_eq!(audio.output_device, "default");
    assert_eq!(audio.echo_reference, StoredEchoReference::Own);
    assert_eq!(audio.master_volume, 1.0);
    assert_eq!(audio.input_mode, StoredInputMode::VoiceActivity);
    assert_eq!(audio.profile, StoredProfile::Speech);
    assert!(!audio.echo_cancellation);
    assert_eq!(audio.noise_suppression, StoredNoiseSuppression::Rnnoise);
    assert!(!audio.gain_control);
    assert!(!audio.gate);
    assert_eq!(audio.gate_threshold, 15.0);
    assert_eq!(audio.mic_gain_db, 0.0);
    assert!(!audio.attenuation.enabled);
    assert_eq!(audio.attenuation.amount, 50.0);
    assert!(audio.attenuation.others);
    assert!(!audio.attenuation.self_speaking);

    let video = settings.video;
    assert_eq!(video.decode_adapter, None);
    assert!(!video.software_only);
    assert_eq!(video.share_fps, 30);
    assert_eq!(video.share_max_bitrate_kbps, 10_000);
    assert!(video.share_prefer_motion);
    assert_eq!(video.camera_device, None);
    assert_eq!(video.share_height, 1080);
    assert_eq!(video.share_codec, PreferredCodec::Automatic);
    assert!(video.share_sound);

    assert_eq!(settings.keys.mute, None);
    assert_eq!(settings.keys.deafen, None);
    assert_eq!(settings.keys.talk, None);

    assert!(settings.sounds.on);
    assert_eq!(settings.sounds.volume, 0.5);

    assert_eq!(settings.interface.server, "");
    assert_eq!(settings.interface.user, "");
    assert_eq!(settings.interface.sidebar_width, 240.0);
    assert!(!settings.interface.call_bar_expanded);

    let level = AudioLevel::default();
    assert_eq!(level.gain, 1.0);
    assert!(!level.muted);
}

/// A field a file leaves out reads as the value a new file would have.
#[test]
fn an_empty_object_reads_as_the_defaults() {
    fn read<T: serde::de::DeserializeOwned>() -> T {
        serde_json::from_str("{}").unwrap()
    }
    assert_eq!(read::<NativeSettings>(), NativeSettings::default());
    assert_eq!(read::<AudioSettings>(), AudioSettings::default());
    assert_eq!(
        read::<AttenuationSettings>(),
        AttenuationSettings::default()
    );
    assert_eq!(read::<VideoSettings>(), VideoSettings::default());
    assert_eq!(read::<KeySettings>(), KeySettings::default());
    assert_eq!(read::<SoundSettings>(), SoundSettings::default());
    assert_eq!(read::<InterfaceSettings>(), InterfaceSettings::default());
    assert_eq!(read::<AudioLevel>(), AudioLevel::default());
}
