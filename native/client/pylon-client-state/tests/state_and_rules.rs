mod common;

use std::sync::Arc;
use std::time::Duration;

use pylon_call_api::{
    AccountState, CallEnd, CallPhase, CallState, ClientCommand, ClientEvent, DeviceTrouble,
    EventLink, IncomingRing, KeyAction, KeyCombo, KeyStatus, MicLevel, NativeSettings, Notice,
    Presence, Rings, SignInError, StoredInputMode, VideoSource, WatchState,
};
use pylon_client_state::text::{
    call_end_text, device_trouble_text, key_status_text, mic_test_status_text, notice_text,
    sign_in_button_label, sign_in_error_text,
};
use pylon_client_state::{
    Action, BannerAction, BannerKind, Changed, DeviceKind, HostChange, KeySource, OpenMenu, Page,
    SettingsTab, StartHost, VideoState, WindowHost,
};

use common::{
    Harness, client_info, client_info_with_avatar, cues_from, id, remote_video, sample_directory,
    screen,
};

#[test]
fn optimism_applies_only_to_mute_and_deafen_and_is_corrected_by_call_slice() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    // Optimistic mute and deafen update model state immediately.
    let out = h.act(Action::ToggleMute);
    assert!(h.model.core.call.muted);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMuted(true)))
    );

    let out = h.act(Action::ToggleDeafen);
    assert!(h.model.core.call.deafened);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetDeafened(true)))
    );

    // Core's authoritative Call slice corrects optimism if it disagrees.
    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: id(100) },
        muted: false,
        deafened: false,
        ..Default::default()
    }));
    assert!(!h.model.core.call.muted);
    assert!(!h.model.core.call.deafened);
    assert!(
        out.changed
            .contains(Changed::DOCK | Changed::SIDEBAR | Changed::CALL_BAR)
    );

    // Settings changes are NOT optimistic: core.settings stays unchanged until Settings event.
    let mut new_audio = h.model.core.settings.audio.clone();
    new_audio.gate = true;
    let out = h.act(Action::SetAudio(new_audio.clone()));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetAudio(a) if a.gate))
    );
    assert!(!h.model.core.settings.audio.gate);

    let mut next_settings = (*h.model.core.settings).clone();
    next_settings.audio = new_audio;
    h.event(ClientEvent::Settings(Arc::new(next_settings)));
    assert!(h.model.core.settings.audio.gate);
}

#[test]
fn changed_bits_are_minimal_and_new_layer_and_picture_size_always_set_stage() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    // MicLevel marks ONLY METER.
    let out = h.event(ClientEvent::MicLevel(MicLevel {
        level: 42.0,
        gate_open: true,
        threshold: 15.0,
    }));
    assert_eq!(out.changed, Changed::METER);

    // Speaking marks ONLY SIDEBAR | CALL_BAR; our own sound is on the tray's icon as well.
    let out = h.event(ClientEvent::Speaking(vec![id(2)]));
    assert_eq!(out.changed, Changed::SIDEBAR | Changed::CALL_BAR);
    let out = h.event(ClientEvent::LocalSound(true));
    assert_eq!(
        out.changed,
        Changed::SIDEBAR | Changed::CALL_BAR | Changed::DESKTOP
    );

    // Heartbeat marks nothing.
    let out = h.event(ClientEvent::Heartbeat);
    assert_eq!(out.changed, Changed::EMPTY);

    // NewLayer ALWAYS sets STAGE, even on repeated invocations.
    let out1 = h.host(HostChange::NewLayer);
    assert_eq!(out1.changed, Changed::STAGE);
    assert_eq!(h.model.host.video.layer, 1);
    let out2 = h.host(HostChange::NewLayer);
    assert_eq!(out2.changed, Changed::STAGE);
    assert_eq!(h.model.host.video.layer, 2);

    // PictureSize ALWAYS sets STAGE, even when size is unchanged.
    let out1 = h.host(HostChange::PictureSize(screen(2), (1920, 1080)));
    assert_eq!(out1.changed, Changed::STAGE);
    let out2 = h.host(HostChange::PictureSize(screen(2), (1920, 1080)));
    assert_eq!(out2.changed, Changed::STAGE);

    // Quiet tick with no expiries or visible timer changes reports EMPTY.
    h.advance(Duration::from_secs(1));
    let out = h.tick();
    assert_eq!(out.changed, Changed::EMPTY);
}

#[test]
fn wake_at_tracks_loading_chrome_notices_channel_errors_and_rejoined_banner() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    // The tabs are written half a second after the call's opened.
    h.advance(Duration::from_millis(500));
    h.tick();

    // 1. Rejoined banner wakes at 10 s and disappears on tick.
    let out = h.host(HostChange::Start(StartHost {
        rejoined_after_crash: true,
        resuming_session: false,
        after_crashes: None,
    }));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_secs(10)));
    assert_eq!(
        h.model.active_banner(h.now).unwrap().kind,
        BannerKind::RejoinedAfterCrash
    );

    // 2. Notice wakes at 6 s (earlier than 10 s banner).
    let out = h.event(ClientEvent::Notice(Notice::SettingsNotSaved(
        "disk full".into(),
    )));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_secs(6)));

    // 3. Stage pointer move wakes at 4 s (earlier than 6 s notice).
    let out = h.act(Action::StagePointerMoved);
    assert!(h.model.ui.stage_chrome_visible);
    assert_eq!(out.wake_at, Some(h.now + Duration::from_secs(4)));

    // 4. Watching a tile wakes at 500 ms for "Loading…" (earliest).
    let out = h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Asked,
    )]));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_millis(500)));

    // Advance 500 ms -> STAGE repaints for "Loading…", next wake is 4 s chrome hide (3.5 s left).
    h.advance(Duration::from_millis(500));
    let out = h.tick();
    assert!(out.changed.contains(Changed::STAGE));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_millis(3500)));

    // Open a menu -> stage chrome stays open and wake skips chrome hide to the 6 s notice (5.5 s left).
    let out = h.act(Action::OpenMenu(OpenMenu::ServerMenu));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_millis(5500)));

    // Close menu -> chrome hide re-arms for 4 s (earlier than 5.5 s notice).
    let out = h.act(Action::CloseMenu);
    assert_eq!(out.wake_at, Some(h.now + Duration::from_secs(4)));

    // Advance 4 s -> chrome hides (STAGE), notice still has 1.5 s left.
    h.advance(Duration::from_secs(4));
    let out = h.tick();
    assert!(!h.model.ui.stage_chrome_visible);
    assert!(out.changed.contains(Changed::STAGE));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_millis(1500)));

    // Advance 1.5 s -> notice expires (OVERLAY), banner still has 4 s left.
    h.advance(Duration::from_millis(1500));
    let out = h.tick();
    assert!(h.model.ui.notices.is_empty());
    assert!(out.changed.contains(Changed::OVERLAY));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_secs(4)));

    // Advance 4 s -> rejoined banner expires (BANNER). All that is left is midnight, when the days in
    // the call's chat are worded anew.
    h.advance(Duration::from_secs(4));
    let out = h.tick();
    assert!(h.model.active_banner(h.now).is_none());
    assert!(out.changed.contains(Changed::BANNER));
    let midnight = 1_700_006_400_000;
    assert_eq!(
        out.wake_at,
        Some(h.now + Duration::from_millis(midnight - h.unix_ms))
    );
}

#[test]
fn notices_cap_at_three_and_can_be_dismissed() {
    let mut h = Harness::new();
    for i in 1..=4 {
        h.event(ClientEvent::Notice(Notice::RingLimited(format!("msg {i}"))));
    }
    assert_eq!(h.model.ui.notices.len(), 3);
    assert_eq!(h.model.ui.notices[0].text, "msg 2");
    assert_eq!(h.model.ui.notices[2].text, "msg 4");

    let first_id = h.model.ui.notices[0].id;
    let out = h.act(Action::DismissNotice(first_id));
    assert!(out.changed.contains(Changed::OVERLAY));
    assert_eq!(h.model.ui.notices.len(), 2);
}

#[test]
fn banners_follow_strict_priority_order_for_all_video_and_start_states() {
    let mut h = Harness::new();

    // Rejoined after crash (lowest priority).
    h.sign_in_online(id(1), "example.com");
    h.host(HostChange::Start(StartHost {
        rejoined_after_crash: true,
        resuming_session: false,
        after_crashes: None,
    }));
    assert_eq!(
        h.model.active_banner(h.now).unwrap().kind,
        BannerKind::RejoinedAfterCrash
    );

    // Event socket reconnecting outranks rejoined banner.
    h.event(ClientEvent::Account(AccountState::Online {
        me: id(1),
        server: "example.com".into(),
        link: EventLink::Reconnecting { attempt: 2 },
    }));
    let b = h.model.active_banner(h.now).unwrap();
    assert_eq!(b.kind, BannerKind::EventReconnecting);
    assert_eq!(b.text, "Reconnecting to the server…");

    // VideoSoftware outranks event reconnecting.
    h.host(HostChange::Video(VideoState::Software {
        reason: "driver reset".into(),
    }));
    let b = h.model.active_banner(h.now).unwrap();
    assert_eq!(b.kind, BannerKind::VideoSoftware);
    assert_eq!(b.text, "Video runs in software after a graphics error");

    // VideoRestarting outranks software.
    h.host(HostChange::Video(VideoState::Restarting));
    let b = h.model.active_banner(h.now).unwrap();
    assert_eq!(b.kind, BannerKind::VideoRestarting);
    assert_eq!(b.text, "Video is restarting…");

    // VideoOff outranks restarting and offers RetryVideo action.
    h.host(HostChange::Video(VideoState::Off {
        reason: "no adapter".into(),
    }));
    let b = h.model.active_banner(h.now).unwrap();
    assert_eq!(b.kind, BannerKind::VideoOff);
    assert_eq!(b.text, "Video is off (audio continues)");
    assert_eq!(b.action, Some(BannerAction::RetryVideo));

    // SafeMode outranks VideoOff and offers TurnVideoOn action.
    h.host(HostChange::Video(VideoState::SafeMode));
    let b = h.model.active_banner(h.now).unwrap();
    assert_eq!(b.kind, BannerKind::SafeMode);
    assert_eq!(b.text, "Audio only: Pylon crashed twice");
    assert_eq!(b.action, Some(BannerAction::TurnVideoOn));

    // AfterCrashes outranks SafeMode.
    h.host(HostChange::Start(StartHost {
        rejoined_after_crash: false,
        resuming_session: false,
        after_crashes: Some("Crashed three times. Log at /tmp/log".into()),
    }));
    let b = h.model.active_banner(h.now).unwrap();
    assert_eq!(b.kind, BannerKind::AfterCrashes);
    assert!(b.text.contains("Crashed three times"));

    // SessionEnded outranks AfterCrashes.
    h.event(ClientEvent::Account(AccountState::SignedOut(Some(
        SignInError::SessionExpired,
    ))));
    assert_eq!(
        h.model.active_banner(h.now).unwrap().kind,
        BannerKind::SessionEnded
    );

    // UpdateRequired outranks everything.
    h.event(ClientEvent::Account(AccountState::SignedOut(Some(
        SignInError::UpdateRequired("0.2.0".into()),
    ))));
    assert_eq!(
        h.model.active_banner(h.now).unwrap().kind,
        BannerKind::UpdateRequired
    );
}

#[test]
fn all_call_end_sign_in_device_trouble_notice_and_key_status_texts_are_non_empty_and_exact() {
    // CallEnd
    assert_eq!(call_end_text(&CallEnd::Left), None);
    assert_eq!(call_end_text(&CallEnd::SignedOut), None);
    assert_eq!(
        call_end_text(&CallEnd::UpdateRequired("2.0".into())).as_deref(),
        Some("This version of Pylon can no longer join voice on this server; update to continue.")
    );
    assert_eq!(
        call_end_text(&CallEnd::Encryption(String::new())).as_deref(),
        Some("Couldn't set up encryption for this call.")
    );
    for end in [
        CallEnd::TakenOut,
        CallEnd::Kicked,
        CallEnd::Banned,
        CallEnd::Replaced,
        CallEnd::ChannelGone,
        CallEnd::GaveUp,
        CallEnd::JoinRefused {
            code: "FULL".into(),
            message: "Channel is full".into(),
        },
        CallEnd::NoVoiceServer,
        CallEnd::Failed("timeout".into()),
    ] {
        assert!(!call_end_text(&end).unwrap().is_empty());
    }

    // SignInError + button labels
    assert_eq!(
        sign_in_error_text(&SignInError::WrongPassword, "host"),
        "Wrong user name or password."
    );
    assert_eq!(
        sign_in_error_text(&SignInError::RateLimited, "host"),
        "Too many attempts. Wait a moment."
    );
    assert_eq!(
        sign_in_error_text(&SignInError::UpdateRequired(String::new()), "host"),
        "This version of Pylon is no longer supported by the server."
    );
    assert_eq!(
        sign_in_error_text(&SignInError::BadServer("pylon.test".into()), "fallback"),
        "Could not reach pylon.test."
    );
    assert_eq!(
        sign_in_button_label(&AccountState::SignedOut(Some(SignInError::BadServer(
            "pylon.test".into()
        )))),
        "Try again"
    );
    assert_eq!(
        sign_in_button_label(&AccountState::SigningIn),
        "Signing in…"
    );
    assert_eq!(
        sign_in_button_label(&AccountState::SignedOut(None)),
        "Sign in"
    );
    for err in [
        SignInError::Banned("spam".into()),
        SignInError::SessionExpired,
        SignInError::Kicked("bye".into()),
        SignInError::ReplacedElsewhere,
        SignInError::Other("oops".into()),
    ] {
        assert!(!sign_in_error_text(&err, "srv").is_empty());
    }

    // DeviceTrouble
    assert_eq!(
        device_trouble_text(
            &DeviceTrouble::UsingDefault {
                chosen: "USB".into()
            },
            DeviceKind::Input
        ),
        "Your selected microphone is unavailable. Using the default input device until it returns."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::None_, DeviceKind::Input),
        "Your selected microphone is unavailable. Choose another in Settings → Audio."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::InUse, DeviceKind::Input),
        "Your microphone is in use by another application."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::Denied, DeviceKind::Input),
        "Microphone access is blocked. Allow it in your system privacy settings."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::Failed(String::new()), DeviceKind::Input),
        "The microphone could not be started."
    );

    // Notices
    let dir = sample_directory();
    assert_eq!(
        notice_text(
            &Notice::ShareEnded {
                source: VideoSource::Screen,
                reason: None,
            },
            &dir
        ),
        "Stream ended because the shared window closed."
    );
    assert_eq!(
        notice_text(&Notice::NotAvailable(id(2)), &dir),
        "Mia is not available"
    );
    assert_eq!(
        notice_text(
            &Notice::ShareUnchanged {
                source: VideoSource::Screen,
                reason: "cancelled".into(),
            },
            &dir
        ),
        "Could not change screen share: cancelled"
    );
    for notice in [
        Notice::JoinFailed {
            channel: id(100),
            text: "denied".into(),
        },
        Notice::CallFailed {
            client: id(2),
            text: "offline".into(),
        },
        Notice::RingFailed {
            client: id(2),
            text: "500".into(),
        },
        Notice::RingLimited("slow down".into()),
        Notice::DeclineFailed("network".into()),
        Notice::MissedCall {
            channel: id(200),
            caller: id(2),
        },
        Notice::ShareSoundLost("lost".into()),
        Notice::HiFiFailed("codec".into()),
        Notice::SettingsReset {
            kept_as: "settings.json.bad-1".into(),
        },
        Notice::SettingsNotSaved("ro".into()),
    ] {
        assert!(!notice_text(&notice, &dir).is_empty());
    }

    // KeyStatus
    assert_eq!(key_status_text(&KeyStatus::Unassigned), "");
    assert_eq!(
        key_status_text(&KeyStatus::Global {
            shown_as: Some("Ctrl+M".into())
        }),
        "Works everywhere. Your desktop shows it as Ctrl+M."
    );
    assert_eq!(
        key_status_text(&KeyStatus::Global {
            shown_as: Some(String::new())
        }),
        "Set the key in your desktop's shortcut settings."
    );
    assert_eq!(
        key_status_text(&KeyStatus::Global { shown_as: None }),
        "Works everywhere."
    );
    assert_eq!(
        key_status_text(&KeyStatus::Duplicate(KeyAction::Mute)),
        "Already assigned to Mute."
    );
    assert_eq!(
        key_status_text(&KeyStatus::Refused),
        "Your desktop did not allow this. It works while Pylon has the focus."
    );
    assert_eq!(
        key_status_text(&KeyStatus::NoPortal),
        "This desktop has no global shortcuts. It works while Pylon has the focus."
    );
    assert_eq!(
        key_status_text(&KeyStatus::Failed("hook err".into())),
        "hook err"
    );

    // Mic test status
    assert_eq!(mic_test_status_text(false, false), "Gate disabled");
    assert_eq!(mic_test_status_text(true, true), "Audio transmitting");
    assert_eq!(mic_test_status_text(true, false), "Audio filtered");
}

#[test]
fn closing_settings_or_switching_tabs_stops_mic_test_and_level_meter() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    // Opening Settings on Audio tab enables level meter.
    let out = h.act(Action::OpenSettings(SettingsTab::Audio));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetLevelMeter(true)))
    );

    // Starting Test Mic sends SetMicTest(true).
    let out = h.act(Action::SetMicTest(true));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMicTest(true)))
    );

    // Closing Settings stops both Test Mic and level meter.
    let out = h.act(Action::CloseSettings);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMicTest(false)))
    );
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetLevelMeter(false)))
    );
    assert!(!h.model.ui.mic_test_active);
    assert!(!h.model.ui.level_meter_active);

    // Reopening Audio, starting Test Mic, then switching to Video tab stops both.
    h.act(Action::OpenSettings(SettingsTab::Audio));
    h.act(Action::SetMicTest(true));
    let out = h.act(Action::SelectSettingsTab(SettingsTab::Video));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMicTest(false)))
    );
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetLevelMeter(false)))
    );

    // Returning to Audio tab re-enables meter; toggling gate stops active mic test.
    h.act(Action::SelectSettingsTab(SettingsTab::Audio));
    h.act(Action::SetMicTest(true));
    let mut audio = h.model.core.settings.audio.clone();
    audio.gate = true;
    let out = h.act(Action::SetAudio(audio));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMicTest(false)))
    );
}

#[test]
fn key_actions_share_mute_deafen_path_dedup_across_sources_and_handle_ptt_modes() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    // Global and focused-window Mute within 500 ms count once.
    let out1 = h.act(Action::KeyPressed {
        action: KeyAction::Mute,
        source: KeySource::Global,
    });
    assert!(h.model.core.call.muted);
    assert!(
        out1.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMuted(true)))
    );

    h.advance(Duration::from_millis(100));
    let out2 = h.act(Action::KeyPressed {
        action: KeyAction::Mute,
        source: KeySource::FocusedWindow,
    });
    assert!(h.model.core.call.muted);
    assert!(out2.commands.is_empty());

    // After 500 ms, the next press toggles mute back off.
    h.advance(Duration::from_millis(500));
    let out3 = h.act(Action::KeyPressed {
        action: KeyAction::Mute,
        source: KeySource::FocusedWindow,
    });
    assert!(!h.model.core.call.muted);
    assert!(
        out3.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMuted(false)))
    );

    // Push-to-talk: held if either source holds; blur releases only FocusedWindow hold.
    let mut settings = NativeSettings::default();
    settings.audio.input_mode = StoredInputMode::PushToTalk;
    h.event(ClientEvent::Settings(Arc::new(settings.clone())));
    assert!(h.model.needs_talk_key_warning());

    // Capture mouse side button XButton1 and standalone Ctrl modifier.
    h.act(Action::StartKeyCapture(KeyAction::Talk));
    let combo = KeyCombo::parse("XButton1").expect("XButton1 parses");
    let out = h.act(Action::KeyCaptured(combo.clone()));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetKeys(k) if k.talk == Some(combo.clone())))
    );
    settings.keys.talk = Some(combo);
    h.event(ClientEvent::Settings(Arc::new(settings.clone())));
    assert!(!h.model.needs_talk_key_warning());

    h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: true,
    }));
    let out = h.act(Action::KeyPressed {
        action: KeyAction::Talk,
        source: KeySource::FocusedWindow,
    });
    assert!(h.model.ui.ptt_active);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetPttActive(true)))
    );

    // Blur releases focused hold.
    let out = h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: false,
    }));
    assert!(!h.model.ui.ptt_active);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetPttActive(false)))
    );

    // Toggle-to-talk: press flips, release does nothing, 500 ms dedup across sources.
    settings.audio.input_mode = StoredInputMode::ToggleToTalk;
    h.event(ClientEvent::Settings(Arc::new(settings)));
    let out = h.act(Action::KeyPressed {
        action: KeyAction::Talk,
        source: KeySource::Global,
    });
    assert!(h.model.ui.ptt_active);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetPttActive(true)))
    );
    // Deduped focused press within 500 ms does not flip it back.
    h.advance(Duration::from_millis(50));
    assert!(
        h.act(Action::KeyPressed {
            action: KeyAction::Talk,
            source: KeySource::FocusedWindow,
        })
        .commands
        .is_empty()
    );
    assert!(h.model.ui.ptt_active);

    // Changing input mode back to VoiceActivity turns PTT off.
    let mut audio = h.model.core.settings.audio.clone();
    audio.input_mode = StoredInputMode::VoiceActivity;
    let out = h.act(Action::SetAudio(audio));
    assert!(!h.model.ui.ptt_active);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetPttActive(false)))
    );
}

#[test]
fn escape_closes_layers_in_strict_order_and_never_leaves_call_or_quits() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.act(Action::SelectStage);
    h.event(ClientEvent::Video(vec![
        remote_video(2, VideoSource::Screen, WatchState::Yes),
        remote_video(3, VideoSource::Screen, WatchState::Yes),
    ]));

    // Stack every layer at once!
    h.act(Action::FocusTile(screen(2)));
    h.act(Action::OpenSettings(SettingsTab::Keys));
    h.act(Action::ToggleFullscreen);
    h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: true,
        focused: true,
    }));
    h.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(200),
            caller: id(2),
            deadline_unix_ms: h.unix_ms + 20_000,
        }],
        outgoing: None,
    }));
    h.act(Action::OpenSharePicker { replacing: false });
    h.act(Action::RequestSignOut); // creates confirm dialog
    h.act(Action::SetTooltip(Some("tip".into())));
    h.act(Action::OpenMenu(OpenMenu::ServerMenu));
    h.act(Action::StartKeyCapture(KeyAction::Mute));

    // 1. Key capture
    h.act(Action::Escape);
    assert!(h.model.ui.capturing_key.is_none());
    assert!(h.model.ui.open_menu.is_some());

    // 2. Open menu
    h.act(Action::Escape);
    assert!(h.model.ui.open_menu.is_none());
    assert!(h.model.ui.active_tooltip.is_some());

    // 3. Tooltip
    h.act(Action::Escape);
    assert!(h.model.ui.active_tooltip.is_none());
    assert!(h.model.ui.confirm.is_some());

    // 4a. Confirm dialog
    h.act(Action::Escape);
    assert!(h.model.ui.confirm.is_none());
    assert!(h.model.ui.share_picker.is_some());

    // 4b. Share picker (emits ListShareSources(false) / ListSoundApps(false))
    let out = h.act(Action::Escape);
    assert!(h.model.ui.share_picker.is_none());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::ListShareSources(false)))
    );
    assert!(!h.model.ui.hide_incoming_overlay);

    // 5. Incoming call overlay
    h.act(Action::Escape);
    assert!(h.model.ui.hide_incoming_overlay);
    assert!(h.model.wants_fullscreen());

    // 6. The stage alone, and the fullscreen it brought
    h.act(Action::Escape);
    assert!(!h.model.ui.stage_only);
    assert!(!h.model.wants_fullscreen());
    // Host reports fullscreen left.
    h.host(HostChange::Window(WindowHost {
        minimised: false,
        fullscreen: false,
        focused: true,
    }));
    assert_eq!(h.model.ui.page, Page::Settings);

    // 7. Settings page
    h.act(Action::Escape);
    assert_eq!(h.model.ui.page, Page::Stage);
    assert_eq!(h.model.ui.selected_tile, Some(screen(2)));

    // 8. Focused tile (when unfocusing changes something)
    h.act(Action::Escape);
    assert_eq!(h.model.ui.selected_tile, None);

    // Further Escapes never leave the call and never quit.
    let out = h.act(Action::Escape);
    assert!(out.commands.is_empty());
    assert!(h.model.in_call());
    assert!(!h.model.ui.quitting);
}

#[test]
fn memory_only_state_starts_off_and_crash_rejoin_restores_mute_and_deafen_silently() {
    let mut h = Harness::new();
    assert!(!h.model.core.call.muted);
    assert!(!h.model.core.call.deafened);
    assert!(h.model.core.rings.outgoing.is_none());
    assert!(h.model.ui.collapsed_channels.is_empty());

    // Simulate crash resume: host reports rejoined_after_crash, core delivers Call with mute/deafen.
    h.host(HostChange::Start(StartHost {
        rejoined_after_crash: true,
        resuming_session: false,
        after_crashes: None,
    }));
    h.sign_in_online(id(1), "example.com");
    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: id(100) },
        muted: true,
        deafened: true,
        ..Default::default()
    }));
    assert!(h.model.core.call.muted);
    assert!(h.model.core.call.deafened);
    // Restoring state on crash rejoin does not play mute/deafen toggle chimes.
    assert!(cues_from(&out.commands).is_empty());
}

#[test]
fn resuming_session_flag_notifies_sign_in_and_clears_when_attempt_finishes() {
    let mut h = Harness::new();
    let out = h.host(HostChange::Start(StartHost {
        rejoined_after_crash: false,
        resuming_session: true,
        after_crashes: None,
    }));
    assert!(h.model.host.start.resuming_session);
    assert!(out.changed.contains(Changed::SIGN_IN));

    // Stays set while the resume attempt is in flight.
    h.event(ClientEvent::Account(AccountState::SigningIn));
    assert!(h.model.host.start.resuming_session);

    // Clears once the resume attempt ends with a sign-out error, so a later manual sign-in is
    // distinguished from resumption.
    h.event(ClientEvent::Account(AccountState::SignedOut(Some(
        SignInError::SessionExpired,
    ))));
    assert!(!h.model.host.start.resuming_session);

    // Also clears when resumption succeeds and transitions online.
    h.host(HostChange::Start(StartHost {
        rejoined_after_crash: false,
        resuming_session: true,
        after_crashes: None,
    }));
    h.event(ClientEvent::Account(AccountState::SigningIn));
    h.sign_in_online(id(1), "example.com");
    assert!(!h.model.host.start.resuming_session);
}

#[test]
fn avatars_fetch_once_deduplicate_by_source_evict_on_change_and_clear_on_sign_out() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    // Directory with two clients sharing source "hash-shared" and one client with "hash-a".
    let mut dir = (*sample_directory()).clone();
    dir.clients.insert(
        id(2),
        client_info_with_avatar("Mia", Presence::Online, "hash-a"),
    );
    dir.clients.insert(
        id(3),
        client_info_with_avatar("Ana", Presence::Online, "hash-shared"),
    );

    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    let fetched: Vec<(pylon_call_api::ClientId, String)> = out
        .commands
        .iter()
        .filter_map(|c| match c {
            ClientCommand::FetchAvatar { client, source } => Some((client.clone(), source.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        fetched,
        vec![(id(2), "hash-a".into()), (id(3), "hash-shared".into()),]
    );

    // Repeating the same directory does NOT re-fetch.
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert!(
        !out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::FetchAvatar { .. }))
    );

    // Avatar arrives -> stored and marks SIDEBAR | STAGE | CALL_BAR | OVERLAY.
    let bytes_a: Arc<[u8]> = Arc::from([1_u8, 2, 3, 4].as_slice());
    let out = h.event(ClientEvent::Avatar {
        client: id(2),
        source: "hash-a".into(),
        bytes: Some(bytes_a.clone()),
    });
    assert_eq!(
        out.changed,
        Changed::SIDEBAR | Changed::STAGE | Changed::CALL_BAR | Changed::OVERLAY
    );
    assert_eq!(
        h.model.core.avatars.bytes_for_client(&id(2)),
        Some(&bytes_a)
    );

    let bytes_shared: Arc<[u8]> = Arc::from([9_u8, 8, 7].as_slice());
    h.event(ClientEvent::Avatar {
        client: id(3),
        source: "hash-shared".into(),
        bytes: Some(bytes_shared.clone()),
    });
    assert_eq!(h.model.core.avatars.len(), 2);

    // Client 4 gets the ALREADY LOADED "hash-shared" -> deduplicated, no new FetchAvatar needed!
    dir.clients.insert(
        id(4),
        client_info_with_avatar("Ben", Presence::Online, "hash-shared"),
    );
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert!(
        !out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::FetchAvatar { .. }))
    );
    assert_eq!(
        h.model.core.avatars.bytes_for_client(&id(4)),
        Some(&bytes_shared)
    );
    assert_eq!(h.model.core.avatars.len(), 2);

    // Client 3 clears its avatar -> "hash-shared" stays cached because client 4 still uses it!
    dir.clients
        .insert(id(3), client_info("Ana", Presence::Online));
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert_eq!(
        h.model.core.avatars.bytes_for_source("hash-shared"),
        Some(&bytes_shared)
    );
    assert_eq!(h.model.core.avatars.bytes_for_client(&id(3)), None);

    // Client 2 changes avatar from "hash-a" to "hash-b" -> "hash-a" evicted, "hash-b" requested.
    dir.clients.insert(
        id(2),
        client_info_with_avatar("Mia", Presence::Online, "hash-b"),
    );
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert_eq!(h.model.core.avatars.bytes_for_source("hash-a"), None);
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::FetchAvatar { client, source } if client == &id(2) && source == "hash-b"
    )));

    // Stale Avatar response for evicted "hash-a" is ignored.
    h.event(ClientEvent::Avatar {
        client: id(2),
        source: "hash-a".into(),
        bytes: Some(bytes_a),
    });
    assert_eq!(h.model.core.avatars.bytes_for_source("hash-a"), None);

    // Sign out clears all stored avatars.
    h.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert!(h.model.core.avatars.is_empty());
    assert_eq!(h.model.core.avatars.bytes_for_source("hash-shared"), None);
}
