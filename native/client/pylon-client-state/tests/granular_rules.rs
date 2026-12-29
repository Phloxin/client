mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_call_api::{
    AudioLevel, CallEnd, CallPhase, CallQuality, CallState, ChangedBy, ClientCommand, ClientEvent,
    Cue, DeviceState, DeviceTrouble, Encryption, IncomingRing, KeyAction, KeyCombo, KeyStatus,
    Listing, NativeSettings, Notice, Optimize, PreferredCodec, Rings, Secret, ShareOptions,
    ShareRequest, ShareSound, ShareState, ShareTarget, SignInError, StoredInputMode, TileStats,
    VideoSource, WatchState,
};
use pylon_client_state::chat::layout::Content;
use pylon_client_state::text::{
    call_end_text, device_trouble_text, notice_text, sign_in_error_text,
};
use pylon_client_state::{
    Action, Changed, ClientModel, ConfirmAction, DeviceKind, HostChange, KeySource, OpenMenu, Page,
    SettingsTab, SharePickerTab, SidebarTab, VideoState,
};

use common::{
    Harness, camera, cues_from, id, live_share, remote_video, sample_directory, screen, voice_info,
};

// ── Dock share & camera controls ───────────────────────────────────────────

#[test]
fn share_and_camera_dock_buttons_do_nothing_outside_call_or_while_starting() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    // Outside call -> no commands.
    assert!(h.act(Action::ToggleShare).commands.is_empty());
    assert!(h.act(Action::ToggleCamera).commands.is_empty());
    assert!(h.act(Action::PauseShare(true)).commands.is_empty());
    assert!(h.act(Action::PauseCamera(true)).commands.is_empty());

    // Connected, Starting -> disabled / no-op.
    h.connect_call(id(100));
    h.event(ClientEvent::Share(ShareState::Starting));
    h.event(ClientEvent::Camera(ShareState::Starting));
    assert!(h.act(Action::ToggleShare).commands.is_empty());
    assert!(h.act(Action::ToggleCamera).commands.is_empty());
    assert!(h.act(Action::PauseShare(true)).commands.is_empty());
    assert!(h.act(Action::PauseCamera(true)).commands.is_empty());

    // Live -> ToggleShare stops share, ToggleCamera stops camera, Pause/Retune work.
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    h.event(ClientEvent::Camera(live_share(Some(2), false)));
    let out = h.act(Action::PauseShare(true));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::PauseShare(true)))
    );
    let out = h.act(Action::PauseCamera(true));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::PauseCamera(true)))
    );
    let opts = ShareOptions {
        fps: 60,
        height: 1440,
        optimize: Optimize::Detail,
        codec: PreferredCodec::Av1,
        sound: ShareSound::Off,
    };
    let out = h.act(Action::RetuneShare(opts.clone()));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::RetuneShare(o) if o == &opts))
    );
    let out = h.act(Action::ToggleShare);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::StopShare))
    );
    let out = h.act(Action::ToggleCamera);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::StopCamera))
    );
}

#[test]
fn share_picker_lists_sources_on_open_stops_on_close_and_saves_video_choices_on_start() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    let out = h.act(Action::ToggleShare);
    assert!(h.model.ui.share_picker.is_some());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::ListShareSources(true)))
    );
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::ListSoundApps(true)))
    );

    let out = h.act(Action::SelectSharePickerTab(SharePickerTab::Apps));
    assert_eq!(out.changed, Changed::OVERLAY);
    assert_eq!(
        h.model.ui.share_picker.as_ref().unwrap().tab,
        SharePickerTab::Apps
    );

    let req = ShareRequest {
        target: ShareTarget::Source("window:42:0".into()),
        options: ShareOptions {
            fps: 60,
            height: 720,
            optimize: Optimize::Detail,
            codec: PreferredCodec::H264,
            sound: ShareSound::Off,
        },
    };
    let out = h.act(Action::StartShare(req.clone()));
    assert!(h.model.ui.share_picker.is_none());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::ListShareSources(false)))
    );
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetVideo(v) if v.share_fps == 60 && v.share_height == 720 && !v.share_prefer_motion && !v.share_sound))
    );
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::StartShare(r) if r == &req))
    );
}

// ── Stage interaction rules ────────────────────────────────────────────────

#[test]
fn clicking_unwatched_tile_watches_it_and_double_click_toggles_fullscreen() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.event(ClientEvent::Video(vec![
        remote_video(2, VideoSource::Screen, WatchState::No),
        remote_video(3, VideoSource::Screen, WatchState::No),
    ]));

    let out = h.act(Action::ClickTile(screen(2)));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::Watch { tile, on: true } if tile == &screen(2)
    )));

    let out = h.act(Action::DoubleClickTile(screen(3)));
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::Watch { tile, on: true } if tile == &screen(3)
    )));
    assert_eq!(h.model.ui.selected_tile, Some(screen(3)));
    assert!(h.model.wants_fullscreen());
}

#[test]
fn focus_client_stream_picks_screen_over_camera_leaves_settings_and_watches() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.event(ClientEvent::Video(vec![
        remote_video(2, VideoSource::Camera, WatchState::No),
        remote_video(2, VideoSource::Screen, WatchState::No),
    ]));
    h.act(Action::OpenSettings(SettingsTab::Audio));

    let out = h.act(Action::FocusClientStream(id(2)));
    assert_eq!(h.model.ui.page, Page::Stage);
    assert_eq!(h.model.ui.selected_tile, Some(screen(2)));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetLevelMeter(false)))
    );
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::Watch { tile, on: true } if tile == &screen(2)
    )));
}

#[test]
fn switching_phase_hides_old_channel_tiles_immediately() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));
    h.act(Action::SelectStage);
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    assert_eq!(h.model.laid_out(), vec![screen(2)]);

    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Switching {
            from: id(100),
            to: id(101),
        },
        ..Default::default()
    }));
    assert!(h.model.laid_out().is_empty());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetViewRoles(r) if r.is_empty()))
    );
}

#[test]
fn stage_control_focus_holds_chrome_open_and_rearms_timer_on_blur() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    h.act(Action::StagePointerMoved);
    assert!(h.model.ui.stage_chrome_visible);
    h.act(Action::SetStageControlFocused(true));

    // Advance 10 s while control is focused -> chrome stays visible.
    h.advance(Duration::from_secs(10));
    let out = h.tick();
    assert!(h.model.ui.stage_chrome_visible);
    assert_eq!(out.changed, Changed::EMPTY);

    // Blur stage control -> arms 4 s hide timer.
    let out = h.act(Action::SetStageControlFocused(false));
    assert_eq!(out.wake_at, Some(h.now + Duration::from_secs(4)));
    h.advance(Duration::from_secs(4));
    let out = h.tick();
    assert!(!h.model.ui.stage_chrome_visible);
    assert!(out.changed.contains(Changed::STAGE));
}

// ── Menus closing when their subject leaves ────────────────────────────────

#[test]
fn member_menu_closes_when_member_leaves_channel_and_tile_menu_closes_when_tile_ends() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    let mut dir = (*sample_directory()).clone();
    dir.voice.insert(id(2), voice_info(id(100)));
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    h.connect_call(id(100));

    h.act(Action::OpenMenu(OpenMenu::MemberMenu {
        client: id(2),
        channel: Some(id(100)),
    }));
    assert!(h.model.ui.open_menu.is_some());

    // Member 2 leaves voice channel 100 -> menu closes.
    dir.voice.remove(&id(2));
    let out = h.event(ClientEvent::Directory(Arc::new(dir)));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Tile menu closes when its tile disappears from Video.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    h.act(Action::OpenMenu(OpenMenu::TileMenu(screen(2))));
    assert!(h.model.ui.open_menu.is_some());
    let out = h.event(ClientEvent::Video(Vec::new()));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));
}

// ── Exact Changed bit checks ───────────────────────────────────────────────

#[test]
fn quality_and_encryption_mark_overlay_only_when_connection_popover_is_open() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    let out = h.event(ClientEvent::Quality(Some(CallQuality {
        rtt_ms: Some(25.0),
        loss_in: Some(0.0),
        loss_out: Some(0.0),
    })));
    assert_eq!(out.changed, Changed::DOCK);

    let out = h.event(ClientEvent::Encryption(Encryption {
        failed: false,
        call_code: Some("1234".into()),
        can_decrypt: vec![id(1)],
    }));
    assert_eq!(out.changed, Changed::DOCK);

    h.act(Action::OpenMenu(OpenMenu::ConnectionPopover));
    let out = h.event(ClientEvent::Quality(Some(CallQuality {
        rtt_ms: Some(30.0),
        loss_in: Some(0.0),
        loss_out: Some(0.0),
    })));
    assert_eq!(out.changed, Changed::DOCK | Changed::OVERLAY);

    let out = h.event(ClientEvent::Encryption(Encryption {
        failed: false,
        call_code: Some("5678".into()),
        can_decrypt: vec![id(1)],
    }));
    assert_eq!(out.changed, Changed::DOCK | Changed::OVERLAY);
}

#[test]
fn tile_stats_and_listings_and_host_changes_mark_exact_bits() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    let out = h.event(ClientEvent::TileStats(vec![TileStats {
        tile: screen(2),
        width: Some(1920),
        height: Some(1080),
        fps: 60.0,
        hardware: Some(true),
        codec: "H264".into(),
    }]));
    assert_eq!(out.changed, Changed::STAGE);

    h.act(Action::OpenMenu(OpenMenu::TileMenu(screen(2))));
    let out = h.event(ClientEvent::TileStats(vec![TileStats {
        tile: screen(2),
        width: Some(1920),
        height: Some(1080),
        fps: 59.0,
        hardware: Some(true),
        codec: "H264".into(),
    }]));
    assert_eq!(out.changed, Changed::STAGE | Changed::OVERLAY);

    assert_eq!(
        h.event(ClientEvent::ShareSources(Listing::Loading)).changed,
        Changed::OVERLAY
    );
    assert_eq!(
        h.event(ClientEvent::SoundApps(Listing::Loading)).changed,
        Changed::OVERLAY
    );
    assert_eq!(
        h.event(ClientEvent::VideoOutputLost("reset".into()))
            .changed,
        Changed::STAGE | Changed::BANNER
    );
    assert_eq!(
        h.host(HostChange::Key(KeyAction::Mute, KeyStatus::NoPortal))
            .changed,
        Changed::SETTINGS
    );
    assert_eq!(
        h.host(HostChange::Video(VideoState::Restarting)).changed,
        Changed::STAGE | Changed::BANNER
    );
    assert_eq!(h.event(ClientEvent::Ended).changed, Changed::EMPTY);
    assert!(h.model.core.ended);
}

#[test]
fn settings_event_marks_only_affected_views() {
    let mut h = Harness::new();
    let mut s = (*h.model.core.settings).clone();
    s.interface.sidebar_width = 300.0;
    let out = h.event(ClientEvent::Settings(Arc::new(s.clone())));
    assert_eq!(out.changed, Changed::SETTINGS | Changed::SIDEBAR);

    s.interface.call_bar_expanded = true;
    let out = h.event(ClientEvent::Settings(Arc::new(s.clone())));
    assert_eq!(out.changed, Changed::SETTINGS | Changed::CALL_BAR);

    s.audio.input_mode = StoredInputMode::PushToTalk;
    let out = h.event(ClientEvent::Settings(Arc::new(s.clone())));
    assert_eq!(out.changed, Changed::SETTINGS | Changed::DOCK);

    // Identical Settings slice reports EMPTY.
    let out = h.event(ClientEvent::Settings(Arc::new(s)));
    assert_eq!(out.changed, Changed::EMPTY);
}

#[test]
fn tick_reports_call_bar_and_overlay_only_when_visible_seconds_change() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(200));
    h.act(Action::SelectDm(id(200)));

    // Sub-second advance -> elapsed second stays 0 -> EMPTY.
    h.advance(Duration::from_millis(400));
    assert_eq!(h.tick().changed, Changed::EMPTY);

    // Cross 1 s -> CALL_BAR updates.
    h.advance(Duration::from_millis(700));
    assert_eq!(h.tick().changed, Changed::CALL_BAR);

    // Incoming ring countdown ticks OVERLAY when second changes.
    h.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(201),
            caller: id(3),
            deadline_unix_ms: h.unix_ms + 10_000,
        }],
        outgoing: None,
    }));
    // First tick records 10s.
    let out = h.tick();
    assert!(out.changed.contains(Changed::OVERLAY));
    // Advancing 100 ms stays at 10s -> EMPTY.
    h.advance(Duration::from_millis(100));
    assert_eq!(h.tick().changed, Changed::EMPTY);
    // Advancing 1 s drops to 9s -> OVERLAY | CALL_BAR.
    h.advance(Duration::from_secs(1));
    let out = h.tick();
    assert!(out.changed.contains(Changed::OVERLAY));
    assert!(out.changed.contains(Changed::CALL_BAR));
}

// ── Sign-in, Sign-out, Quit, CallUser, Ring, Audio Clamping ────────────────

#[test]
fn sign_in_validates_non_empty_fields_and_settings_works_while_signed_out() {
    let mut h = Harness::new();

    // Empty fields emit no SignIn command.
    assert!(
        h.act(Action::SignIn {
            server: "  ".into(),
            user: "chris".into(),
            password: Secret::new("secret".into()),
        })
        .commands
        .is_empty()
    );
    assert!(
        h.act(Action::SignIn {
            server: "example.com".into(),
            user: "".into(),
            password: Secret::new("secret".into()),
        })
        .commands
        .is_empty()
    );
    assert!(
        h.act(Action::SignIn {
            server: "example.com".into(),
            user: "chris".into(),
            password: Secret::new("".into()),
        })
        .commands
        .is_empty()
    );

    // Audio settings work while signed out and return to SignIn on close.
    let out = h.act(Action::OpenSettings(SettingsTab::Audio));
    assert_eq!(h.model.ui.page, Page::Settings);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetLevelMeter(true)))
    );
    let out = h.act(Action::CloseSettings);
    assert_eq!(h.model.ui.page, Page::SignIn);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetLevelMeter(false)))
    );

    // Valid SignIn emits SignIn command.
    let out = h.act(Action::SignIn {
        server: "example.com".into(),
        user: "chris".into(),
        password: Secret::new("secret".into()),
    });
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SignIn { .. }))
    );

    // SignOut outside a call emits SignOut directly without a dialog.
    h.sign_in_online(id(1), "example.com");
    let out = h.act(Action::RequestSignOut);
    assert!(h.model.ui.confirm.is_none());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SignOut))
    );

    // Quit emits Shutdown exactly once.
    let out = h.act(Action::Quit);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Shutdown))
    );
    assert!(h.act(Action::Quit).commands.is_empty());
}

#[test]
fn call_user_opens_existing_dm_or_sends_call_user_with_confirmation_in_call() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));

    // Calling self is ignored.
    assert!(h.act(Action::CallUser(id(1))).commands.is_empty());

    // Calling Mia (who has existing 1:1 DM 200) opens DM 200 and joins it.
    let out = h.act(Action::CallUser(id(2)));
    assert_eq!(h.model.ui.page, Page::Stage);
    let front = h.model.chat.layout.active_tab().unwrap();
    assert_eq!(front.content, Content::Chat(id(200)));
    assert!(front.pinned);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Join(ch) if ch == &id(200)))
    );

    // While in voice channel 100, calling Ana (no 1:1 DM yet) asks confirmation first.
    h.connect_call(id(100));
    let out = h.act(Action::CallUser(id(3)));
    assert!(out.commands.is_empty());
    let dlg = h.model.ui.confirm.clone().unwrap();
    assert_eq!(dlg.title, "Leave General?");
    assert_eq!(dlg.confirm_label, "Leave and call");
    assert_eq!(dlg.action, ConfirmAction::CallUser(id(3)));

    let out = h.act(Action::ConfirmDialog);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::CallUser(c) if c == &id(3)))
    );
}

#[test]
fn ring_requires_connected_channel_and_audio_levels_clamp() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));

    // Not in DM 200 -> Ring ignored.
    assert!(
        h.act(Action::Ring {
            channel: id(200),
            clients: vec![id(2)],
        })
        .commands
        .is_empty()
    );

    h.connect_call(id(200));
    let out = h.act(Action::Ring {
        channel: id(200),
        clients: vec![id(2)],
    });
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Ring { channel, .. } if channel == &id(200)))
    );

    // Peer & stream audio gain clamps to [0.0, 2.0].
    let out = h.act(Action::SetPeerAudio {
        client: id(2),
        level: AudioLevel {
            gain: 5.0,
            muted: false,
        },
    });
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetPeerAudio { level, .. } if (level.gain - 2.0).abs() < f32::EPSILON
    )));

    let out = h.act(Action::SetStreamAudio {
        client: id(2),
        level: AudioLevel {
            gain: -1.0,
            muted: true,
        },
    });
    assert!(out.commands.iter().any(|c| matches!(
        c,
        ClientCommand::SetStreamAudio { level, .. } if level.gain == 0.0 && level.muted
    )));
}

#[test]
fn extended_key_names_clear_key_and_sidebar_controls_work() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    // Capture standalone Alt and mouse XButton2.
    h.act(Action::StartKeyCapture(KeyAction::Talk));
    let alt = KeyCombo::parse("Alt").expect("Alt parses");
    let out = h.act(Action::KeyCaptured(alt.clone()));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetKeys(k) if k.talk == Some(alt.clone())))
    );

    let mut s = (*h.model.core.settings).clone();
    s.audio.input_mode = StoredInputMode::ToggleToTalk;
    s.keys.talk = Some(alt);
    h.event(ClientEvent::Settings(Arc::new(s)));

    // Activate PTT, then ClearKey resets PTT to false.
    h.act(Action::KeyPressed {
        action: KeyAction::Talk,
        source: KeySource::Global,
    });
    assert!(h.model.ui.ptt_active);
    let out = h.act(Action::ClearKey(KeyAction::Talk));
    assert!(!h.model.ui.ptt_active);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetPttActive(false)))
    );
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetKeys(k) if k.talk.is_none()))
    );

    // Mouse XButton2 capture.
    h.act(Action::StartKeyCapture(KeyAction::Mute));
    let xb2 = KeyCombo::parse("XButton2").expect("XButton2 parses");
    let out = h.act(Action::KeyCaptured(xb2.clone()));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetKeys(k) if k.mute == Some(xb2.clone())))
    );

    // Sidebar tab & channel collapse toggle.
    let out = h.act(Action::SelectSidebarTab(SidebarTab::People));
    assert_eq!(out.changed, Changed::SIDEBAR);
    let out = h.act(Action::ToggleChannelCollapsed(id(100)));
    assert_eq!(out.changed, Changed::SIDEBAR);
    assert!(h.model.ui.collapsed_channels.contains(&id(100)));

    // ToggleCallBarExpanded updates core.settings optimistically and emits SetInterface.
    let out = h.act(Action::ToggleCallBarExpanded);
    assert!(h.model.core.settings.interface.call_bar_expanded);
    assert!(out.changed.contains(Changed::CALL_BAR));
    assert!(out.changed.contains(Changed::SETTINGS));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetInterface(i) if i.call_bar_expanded))
    );

    // PreviewCue emits PlayCue directly.
    let out = h.act(Action::PreviewCue(Cue::Connected));
    assert_eq!(cues_from(&out.commands), vec![Cue::Connected]);

    // RetryVideo emits RestartVideo.
    let out = h.act(Action::RetryVideo);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::RestartVideo))
    );
}

#[test]
fn unanchored_model_still_applies_incoming_ring_five_second_threshold() {
    let mut model = ClientModel::new();
    let now = Instant::now();
    // Deadline <= 5000 ms without clock anchor -> silent.
    let out = model.event(
        ClientEvent::Rings(Rings {
            incoming: vec![IncomingRing {
                channel: id(200),
                caller: id(2),
                deadline_unix_ms: 4_000,
            }],
            outgoing: None,
        }),
        now,
    );
    assert!(cues_from(&out.commands).is_empty());

    // Deadline > 5000 ms without clock anchor -> plays IncomingCall.
    let out = model.event(
        ClientEvent::Rings(Rings {
            incoming: vec![IncomingRing {
                channel: id(201),
                caller: id(3),
                deadline_unix_ms: 20_000,
            }],
            outgoing: None,
        }),
        now,
    );
    assert_eq!(cues_from(&out.commands), vec![Cue::IncomingCall]);
}

#[test]
fn output_device_trouble_and_empty_error_fallbacks_produce_clear_texts() {
    let dir = sample_directory();
    assert_eq!(
        device_trouble_text(&DeviceTrouble::None_, DeviceKind::Output),
        "Your selected output device is unavailable. Choose another in Settings → Audio."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::InUse, DeviceKind::Output),
        "Your output device is in use by another application."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::Denied, DeviceKind::Output),
        "Audio output access is blocked. Allow it in your system privacy settings."
    );
    assert_eq!(
        device_trouble_text(&DeviceTrouble::Failed(String::new()), DeviceKind::Output),
        "Audio output could not be started."
    );
    assert_eq!(
        notice_text(
            &Notice::ShareEnded {
                source: VideoSource::Camera,
                reason: None,
            },
            &dir
        ),
        "Camera stopped."
    );
    assert_eq!(
        notice_text(
            &Notice::ShareEnded {
                source: VideoSource::Screen,
                reason: Some("Encoder failed".into()),
            },
            &dir
        ),
        "Encoder failed"
    );
    assert_eq!(
        call_end_text(&CallEnd::JoinRefused {
            code: "NO_PERM".into(),
            message: String::new(),
        })
        .as_deref(),
        Some("Could not join voice (NO_PERM).")
    );
    assert_eq!(
        sign_in_error_text(&SignInError::BadServer(String::new()), ""),
        "Could not reach the server."
    );

    // Output trouble while in a call shows under the channel row.
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));
    h.event(ClientEvent::Devices(DeviceState {
        output_trouble: Some(DeviceTrouble::Denied),
        ..Default::default()
    }));
    assert_eq!(
        h.model.channel_error(&id(100), h.now),
        Some("Audio output access is blocked. Allow it in your system privacy settings.")
    );
}

#[test]
fn stream_settings_menu_dismisses_on_escape_call_end_and_channel_change() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    let out = h.act(Action::OpenMenu(OpenMenu::StreamSettings));
    assert_eq!(h.model.ui.open_menu, Some(OpenMenu::StreamSettings));
    assert!(out.changed.contains(Changed::OVERLAY));

    let out = h.act(Action::Escape);
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Closing call ends StreamSettings.
    h.act(Action::OpenMenu(OpenMenu::StreamSettings));
    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::None,
        ..Default::default()
    }));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Changing channel ends StreamSettings.
    h.connect_call(id(100));
    h.act(Action::OpenMenu(OpenMenu::StreamSettings));
    let out = h.event(ClientEvent::ChannelChanged {
        from: Some(id(100)),
        to: Some(id(101)),
        by: ChangedBy::Us,
    });
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));
}

#[test]
fn stopping_own_share_or_camera_closes_matching_own_tile_menus() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    // Screen share live -> TileMenu(own_screen) closes when screen share ends.
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    h.act(Action::OpenMenu(OpenMenu::TileMenu(screen(1))));
    let out = h.event(ClientEvent::Share(ShareState::Off));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Screen share live -> ViewerList(own_screen) closes when screen share ends.
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    h.act(Action::OpenMenu(OpenMenu::ViewerList(screen(1))));
    let out = h.event(ClientEvent::Share(ShareState::Off));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Screen share live -> StreamSettings closes when screen share ends.
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    h.act(Action::OpenMenu(OpenMenu::StreamSettings));
    let out = h.event(ClientEvent::Share(ShareState::Off));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Camera live -> TileMenu(own_camera) and ViewerList(own_camera) close when camera ends.
    h.event(ClientEvent::Camera(live_share(Some(2), false)));
    h.act(Action::OpenMenu(OpenMenu::TileMenu(camera(1))));
    let out = h.event(ClientEvent::Camera(ShareState::Off));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    h.event(ClientEvent::Camera(live_share(Some(2), false)));
    h.act(Action::OpenMenu(OpenMenu::ViewerList(camera(1))));
    let out = h.event(ClientEvent::Camera(ShareState::Off));
    assert!(h.model.ui.open_menu.is_none());
    assert!(out.changed.contains(Changed::OVERLAY));

    // Stopping camera leaves screen-share StreamSettings open.
    h.event(ClientEvent::Share(live_share(Some(1), false)));
    h.event(ClientEvent::Camera(live_share(Some(2), false)));
    h.act(Action::OpenMenu(OpenMenu::StreamSettings));
    h.event(ClientEvent::Camera(ShareState::Off));
    assert_eq!(h.model.ui.open_menu, Some(OpenMenu::StreamSettings));

    // Remote tile menu stays open when own share ends.
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::Yes,
    )]));
    h.act(Action::OpenMenu(OpenMenu::TileMenu(screen(2))));
    h.event(ClientEvent::Share(ShareState::Off));
    assert_eq!(h.model.ui.open_menu, Some(OpenMenu::TileMenu(screen(2))));
}

#[test]
fn set_interface_updates_clamped_sidebar_width_and_call_bar_optimistically() {
    let mut h = Harness::new();

    let mut iface = h.model.core.settings.interface.clone();
    iface.sidebar_width = 999.0; // above 550.0 clamp
    let out = h.act(Action::SetInterface(iface));
    assert_eq!(h.model.core.settings.interface.sidebar_width, 550.0);
    assert!(out.changed.contains(Changed::SIDEBAR));
    assert!(out.changed.contains(Changed::SETTINGS));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetInterface(i) if i.sidebar_width == 550.0))
    );

    let mut iface = h.model.core.settings.interface.clone();
    iface.sidebar_width = 50.0; // below 204.0 clamp
    iface.call_bar_expanded = true;
    let out = h.act(Action::SetInterface(iface));
    assert_eq!(h.model.core.settings.interface.sidebar_width, 204.0);
    assert!(h.model.core.settings.interface.call_bar_expanded);
    assert!(out.changed.contains(Changed::SIDEBAR));
    assert!(out.changed.contains(Changed::CALL_BAR));
    assert!(out.changed.contains(Changed::SETTINGS));

    // Next Settings event corrects optimistic state.
    let mut corrected = NativeSettings::default();
    corrected.interface.sidebar_width = 310.0;
    corrected.interface.call_bar_expanded = false;
    let out = h.event(ClientEvent::Settings(Arc::new(corrected)));
    assert_eq!(h.model.core.settings.interface.sidebar_width, 310.0);
    assert!(!h.model.core.settings.interface.call_bar_expanded);
    assert!(out.changed.contains(Changed::SIDEBAR));
    assert!(out.changed.contains(Changed::CALL_BAR));
}

#[test]
fn retry_key_re_emits_current_keys_and_marks_settings_changed() {
    let mut h = Harness::new();
    let combo = KeyCombo::parse("Ctrl+Shift+M").expect("combo parses");
    let mut settings = NativeSettings::default();
    settings.keys.mute = Some(combo.clone());
    h.event(ClientEvent::Settings(Arc::new(settings)));

    let out = h.act(Action::RetryKey(KeyAction::Mute));
    assert_eq!(out.changed, Changed::SETTINGS);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetKeys(k) if k.mute == Some(combo.clone())))
    );
}
