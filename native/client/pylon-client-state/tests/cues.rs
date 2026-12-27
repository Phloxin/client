mod common;

use std::sync::Arc;
use std::time::Duration;

use pylon_call_api::{
    AccountState, CallPhase, CallState, ChangedBy, ClientEvent, Cue, EventLink, IncomingRing,
    KeyAction, NativeSettings, Notice, Rings, ShareState, StoredInputMode, VideoSource,
    VoiceChangeReason, WatchState,
};
use pylon_client_state::{Action, KeySource};

use common::{Harness, cues_from, id, live_share, remote_video, sample_directory, voice_info};

#[test]
fn own_channel_changes_play_switched_taken_out_or_silence() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));

    // Voluntary join -> ChannelSwitched.
    let out = h.event(ClientEvent::ChannelChanged {
        from: None,
        to: Some(id(100)),
        by: ChangedBy::Us,
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::ChannelSwitched]);

    // Voluntary switch -> ChannelSwitched.
    let out = h.event(ClientEvent::ChannelChanged {
        from: Some(id(100)),
        to: Some(id(101)),
        by: ChangedBy::Us,
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::ChannelSwitched]);

    // Moderator move -> YouWereMoved.
    let out = h.event(ClientEvent::ChannelChanged {
        from: Some(id(101)),
        to: Some(id(100)),
        by: ChangedBy::Moderator,
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::YouWereMoved]);

    // Recovery -> silent.
    let out = h.event(ClientEvent::ChannelChanged {
        from: Some(id(100)),
        to: Some(id(100)),
        by: ChangedBy::Recovery,
    });
    assert!(cues_from(&out.commands).is_empty());

    // Taken out by moderator -> TakenOut.
    let out = h.event(ClientEvent::ChannelChanged {
        from: Some(id(100)),
        to: None,
        by: ChangedBy::Moderator,
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::TakenOut]);

    // Voluntary leave -> silent.
    let out = h.event(ClientEvent::ChannelChanged {
        from: Some(id(100)),
        to: None,
        by: ChangedBy::Us,
    });
    assert!(cues_from(&out.commands).is_empty());
}

#[test]
fn others_entering_and_leaving_our_channel_play_join_and_leave_cues() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    // Seed directory with peer 2 already in channel 100 before we join.
    let mut dir = (*sample_directory()).clone();
    dir.voice.insert(id(2), voice_info(id(100)));
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));

    // Joining channel 100 must NOT play SomeoneJoined for peer 2 who was already there.
    let out = h.connect_call(id(100));
    assert!(cues_from(&out.commands).is_empty());

    // Peer 3 enters channel 100 -> SomeoneJoined.
    dir.voice.insert(id(3), voice_info(id(100)));
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneJoined]);

    // Peer 4 enters a different channel 101 -> silent.
    dir.voice.insert(id(4), voice_info(id(101)));
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert!(cues_from(&out.commands).is_empty());

    // Peer 3 leaves channel 100 -> SomeoneLeft.
    dir.voice.remove(&id(3));
    let out = h.event(ClientEvent::Directory(Arc::new(dir)));
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneLeft]);
}

#[test]
fn peer_voice_transitions_play_reason_specific_cues_without_double_chime() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    let mut dir = (*sample_directory()).clone();
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    h.connect_call(id(100));

    // Peer 2 moved into our channel -> SomeoneMovedIn, followed by Directory without double chime.
    let out = h.event(ClientEvent::VoiceTransition {
        client: id(2),
        from: Some(id(101)),
        to: Some(id(100)),
        reason: Some(VoiceChangeReason::Moved),
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneMovedIn]);
    dir.voice.insert(id(2), voice_info(id(100)));
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert!(cues_from(&out.commands).is_empty());

    // Peer 2 moved out of our channel -> SomeoneMovedOut.
    let out = h.event(ClientEvent::VoiceTransition {
        client: id(2),
        from: Some(id(100)),
        to: Some(id(101)),
        reason: Some(VoiceChangeReason::Moved),
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneMovedOut]);
    dir.voice.insert(id(2), voice_info(id(101)));
    let out = h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    assert!(cues_from(&out.commands).is_empty());

    // Peer 3 joins, then kicked from channel -> SomeoneKickedChannel.
    let out = h.event(ClientEvent::VoiceTransition {
        client: id(3),
        from: None,
        to: Some(id(100)),
        reason: Some(VoiceChangeReason::SelfAction),
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneJoined]);
    dir.voice.insert(id(3), voice_info(id(100)));
    assert!(cues_from(&h.event(ClientEvent::Directory(Arc::new(dir.clone()))).commands).is_empty());

    let out = h.event(ClientEvent::VoiceTransition {
        client: id(3),
        from: Some(id(100)),
        to: None,
        reason: Some(VoiceChangeReason::KickedChannel),
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneKickedChannel]);
    dir.voice.remove(&id(3));
    assert!(cues_from(&h.event(ClientEvent::Directory(Arc::new(dir.clone()))).commands).is_empty());

    // Peer 4 joins, then loses connection -> SomeoneConnectionLost.
    let _ = h.event(ClientEvent::VoiceTransition {
        client: id(4),
        from: None,
        to: Some(id(100)),
        reason: Some(VoiceChangeReason::SelfAction),
    });
    dir.voice.insert(id(4), voice_info(id(100)));
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));

    let out = h.event(ClientEvent::VoiceTransition {
        client: id(4),
        from: Some(id(100)),
        to: None,
        reason: Some(VoiceChangeReason::ConnectionLost),
    });
    assert_eq!(cues_from(&out.commands), vec![Cue::SomeoneConnectionLost]);
    dir.voice.remove(&id(4));
    assert!(cues_from(&h.event(ClientEvent::Directory(Arc::new(dir.clone()))).commands).is_empty());

    // Peer 5 kicked/banned from server -> VoiceTransition stays silent (ClientKicked/Banned handles it).
    for reason in [VoiceChangeReason::KickedServer, VoiceChangeReason::Banned] {
        let _ = h.event(ClientEvent::VoiceTransition {
            client: id(5),
            from: None,
            to: Some(id(100)),
            reason: Some(VoiceChangeReason::SelfAction),
        });
        dir.voice.insert(id(5), voice_info(id(100)));
        h.event(ClientEvent::Directory(Arc::new(dir.clone())));

        let out = h.event(ClientEvent::VoiceTransition {
            client: id(5),
            from: Some(id(100)),
            to: None,
            reason: Some(reason),
        });
        assert!(cues_from(&out.commands).is_empty());
        dir.voice.remove(&id(5));
        assert!(
            cues_from(&h.event(ClientEvent::Directory(Arc::new(dir.clone()))).commands).is_empty()
        );
    }
}

#[test]
fn mute_and_deafen_toggles_play_pinned_cues_even_while_deafened() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    // Deafen ON plays SoundMuted (pinned).
    let out = h.act(Action::ToggleDeafen);
    assert_eq!(cues_from(&out.commands), vec![Cue::SoundMuted]);

    // While deafened, mute ON and OFF still play (pinned).
    let out = h.act(Action::ToggleMute);
    assert_eq!(cues_from(&out.commands), vec![Cue::MicMuted]);
    let out = h.act(Action::ToggleMute);
    assert_eq!(cues_from(&out.commands), vec![Cue::MicUnmuted]);

    // While deafened, unpinned cues (e.g. peer join, incoming call, gagged) are silent.
    let mut dir = (*sample_directory()).clone();
    dir.voice.insert(id(2), voice_info(id(100)));
    let out = h.event(ClientEvent::Directory(Arc::new(dir)));
    assert!(cues_from(&out.commands).is_empty());

    let out = h.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(200),
            caller: id(2),
            deadline_unix_ms: h.unix_ms + 20_000,
        }],
        outgoing: None,
    }));
    assert!(cues_from(&out.commands).is_empty());

    // Deafen OFF plays SoundUnmuted (pinned).
    let out = h.act(Action::ToggleDeafen);
    assert_eq!(cues_from(&out.commands), vec![Cue::SoundUnmuted]);
}

#[test]
fn a_file_from_when_one_switch_silenced_every_sound_silences_all_cues_including_pinned_ones() {
    let mut h = Harness::new();
    let settings: NativeSettings =
        serde_json::from_str(r#"{ "sounds": { "on": false } }"#).unwrap();
    h.event(ClientEvent::Settings(Arc::new(settings)));

    let out = h.sign_in_online(id(1), "example.com");
    assert!(cues_from(&out.commands).is_empty());

    h.connect_call(id(100));
    assert!(cues_from(&h.act(Action::ToggleMute).commands).is_empty());
    assert!(cues_from(&h.act(Action::ToggleDeafen).commands).is_empty());
    assert!(
        cues_from(
            &h.event(ClientEvent::ChannelChanged {
                from: None,
                to: Some(id(100)),
                by: ChangedBy::Us,
            })
            .commands
        )
        .is_empty()
    );
    assert!(
        cues_from(
            &h.event(ClientEvent::Notice(Notice::MissedCall {
                channel: id(200),
                caller: id(2),
            }))
            .commands
        )
        .is_empty()
    );
}

#[test]
fn stream_cues_are_silent_during_post_join_baseline_and_play_afterwards() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    // Within 2 s of join, remote and self streams start/stop silently.
    h.advance(Duration::from_millis(1000));
    let out = h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert!(cues_from(&out.commands).is_empty());

    // After 2 s baseline expires, new streams play StreamStarted and ending plays StreamStopped.
    h.advance(Duration::from_millis(1500));
    let out = h.event(ClientEvent::Video(vec![
        remote_video(2, VideoSource::Screen, WatchState::No),
        remote_video(3, VideoSource::Camera, WatchState::No),
    ]));
    assert_eq!(cues_from(&out.commands), vec![Cue::StreamStarted]);

    let out = h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::No,
    )]));
    assert_eq!(cues_from(&out.commands), vec![Cue::StreamStopped]);

    // Our own share and camera play StreamStarted and StreamStopped too.
    let out = h.event(ClientEvent::Share(live_share(Some(1), false)));
    assert_eq!(cues_from(&out.commands), vec![Cue::StreamStarted]);
    let out = h.event(ClientEvent::Share(ShareState::Off));
    assert_eq!(cues_from(&out.commands), vec![Cue::StreamStopped]);

    // Reconnecting re-arms the 2 s baseline.
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Reconnecting { channel: id(100) },
        ..Default::default()
    }));
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: id(100) },
        ..Default::default()
    }));
    let out = h.event(ClientEvent::Video(vec![
        remote_video(2, VideoSource::Screen, WatchState::No),
        remote_video(4, VideoSource::Screen, WatchState::No),
    ]));
    assert!(cues_from(&out.commands).is_empty());
}

#[test]
fn incoming_call_plays_once_only_when_more_than_five_seconds_remain() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    // 4 s remaining -> no chime.
    let out = h.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(200),
            caller: id(2),
            deadline_unix_ms: h.unix_ms + 4_000,
        }],
        outgoing: None,
    }));
    assert!(cues_from(&out.commands).is_empty());

    // New ring with 20 s remaining -> plays once.
    let ring = IncomingRing {
        channel: id(201),
        caller: id(3),
        deadline_unix_ms: h.unix_ms + 20_000,
    };
    let out = h.event(ClientEvent::Rings(Rings {
        incoming: vec![ring.clone()],
        outgoing: None,
    }));
    assert_eq!(cues_from(&out.commands), vec![Cue::IncomingCall]);

    // Re-delivering the same ring (e.g. alongside outgoing ring change) does not chime again.
    let out = h.event(ClientEvent::Rings(Rings {
        incoming: vec![ring],
        outgoing: Some((id(200), vec![id(2)])),
    }));
    assert!(cues_from(&out.commands).is_empty());
}

#[test]
fn missed_call_notice_plays_missed_call_cue() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));

    let out = h.event(ClientEvent::Notice(Notice::MissedCall {
        channel: id(200),
        caller: id(2),
    }));
    assert_eq!(cues_from(&out.commands), vec![Cue::MissedCall]);
}

#[test]
fn talking_while_muted_warns_at_most_every_ten_seconds_and_resets_on_new_mute() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));
    h.act(Action::SetMuted(true));

    // First talk while muted fires notice + cue.
    let out = h.event(ClientEvent::LocalTalking(true));
    assert_eq!(cues_from(&out.commands), vec![Cue::TalkingWhileMuted]);
    assert_eq!(
        h.model.ui.notices.last().unwrap().text,
        "Your microphone is muted"
    );

    // 5 s later -> suppressed by 10 s cooldown.
    h.advance(Duration::from_secs(5));
    let out = h.event(ClientEvent::LocalTalking(true));
    assert!(cues_from(&out.commands).is_empty());

    // 10 s after first warning -> fires again.
    h.advance(Duration::from_secs(5));
    let out = h.event(ClientEvent::LocalTalking(true));
    assert_eq!(cues_from(&out.commands), vec![Cue::TalkingWhileMuted]);

    // Unmuting and muting again resets the 10 s budget immediately.
    h.advance(Duration::from_secs(1));
    h.act(Action::SetMuted(false));
    h.act(Action::SetMuted(true));
    let out = h.event(ClientEvent::LocalTalking(true));
    assert_eq!(cues_from(&out.commands), vec![Cue::TalkingWhileMuted]);

    // Does not fire during mic test.
    h.advance(Duration::from_secs(15));
    h.act(Action::OpenSettings(pylon_client_state::SettingsTab::Audio));
    h.act(Action::SetMicTest(true));
    let out = h.event(ClientEvent::LocalTalking(true));
    assert!(cues_from(&out.commands).is_empty());
}

#[test]
fn gagged_and_ungagged_play_on_server_mute_transitions() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: id(100) },
        gagged: true,
        ..Default::default()
    }));
    assert_eq!(cues_from(&out.commands), vec![Cue::Gagged]);

    // Same gagged state again -> silent.
    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: id(100) },
        gagged: true,
        ..Default::default()
    }));
    assert!(cues_from(&out.commands).is_empty());

    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: id(100) },
        gagged: false,
        ..Default::default()
    }));
    assert_eq!(cues_from(&out.commands), vec![Cue::Ungagged]);
}

#[test]
fn connected_disconnected_and_connection_lost_follow_account_and_outage_recovery() {
    let mut h = Harness::new();

    // Sign in -> Connected.
    let out = h.sign_in_online(id(1), "example.com");
    assert_eq!(cues_from(&out.commands), vec![Cue::Connected]);

    // Normal join or switch does NOT play Connected.
    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Joining { channel: id(100) },
        ..Default::default()
    }));
    assert!(cues_from(&out.commands).is_empty());
    let out = h.connect_call(id(100));
    assert!(cues_from(&out.commands).is_empty());
    let out = h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Switching {
            from: id(100),
            to: id(101),
        },
        ..Default::default()
    }));
    assert!(cues_from(&out.commands).is_empty());
    let out = h.connect_call(id(101));
    assert!(cues_from(&out.commands).is_empty());

    // Event socket drop -> ConnectionLost; voice also drops to Reconnecting.
    let out = h.event(ClientEvent::Account(AccountState::Online {
        me: id(1),
        server: "example.com".into(),
        link: EventLink::Reconnecting { attempt: 1 },
    }));
    assert_eq!(cues_from(&out.commands), vec![Cue::ConnectionLost]);

    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Reconnecting { channel: id(101) },
        ..Default::default()
    }));

    // Event socket returns while voice is still reconnecting -> wait for voice!
    let out = h.event(ClientEvent::Account(AccountState::Online {
        me: id(1),
        server: "example.com".into(),
        link: EventLink::Connected,
    }));
    assert!(cues_from(&out.commands).is_empty());

    // Voice settles back to Connected -> plays Connected once!
    let out = h.connect_call(id(101));
    assert_eq!(cues_from(&out.commands), vec![Cue::Connected]);

    // Sign out -> Disconnected.
    let out = h.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert_eq!(cues_from(&out.commands), vec![Cue::Disconnected]);
}

#[test]
fn push_to_talk_and_toggle_to_talk_make_no_sound() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.connect_call(id(100));

    let mut settings = NativeSettings::default();
    settings.audio.input_mode = StoredInputMode::PushToTalk;
    h.event(ClientEvent::Settings(Arc::new(settings.clone())));

    let press = h.act(Action::KeyPressed {
        action: KeyAction::Talk,
        source: KeySource::Global,
    });
    assert!(cues_from(&press.commands).is_empty());
    let release = h.act(Action::KeyReleased {
        action: KeyAction::Talk,
        source: KeySource::Global,
    });
    assert!(cues_from(&release.commands).is_empty());

    settings.audio.input_mode = StoredInputMode::ToggleToTalk;
    h.event(ClientEvent::Settings(Arc::new(settings)));
    let toggle = h.act(Action::KeyPressed {
        action: KeyAction::Talk,
        source: KeySource::Global,
    });
    assert!(cues_from(&toggle.commands).is_empty());
}
