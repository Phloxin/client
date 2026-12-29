mod common;

use std::sync::Arc;
use std::time::Duration;

use pylon_call_api::{
    AccountState, CallEnd, CallPhase, CallQuality, CallState, ClientCommand, ClientEvent,
    DeviceState, DeviceTrouble, Encryption, EventLink, IncomingRing, NativeSettings, Notice,
    Presence, Rings, VideoSource, WatchState,
};
use pylon_client_state::call::{
    call_bar_caption, connection_quality, dm_display_name, format_elapsed, in_call_text,
    member_status_icon, needs_leave_confirm,
};
use pylon_client_state::{
    AbsentStatus, Action, CallButtonState, ConfirmAction, ConnectionQuality, MemberStatusIcon,
    PeopleSection,
};

use common::{Harness, client_info, id, remote_video, sample_directory, voice_info};

#[test]
fn pending_or_active_join_to_same_channel_is_ignored() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));

    // Already joining channel 100 -> joining 100 again emits nothing.
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Joining { channel: id(100) },
        ..Default::default()
    }));
    assert!(h.act(Action::JoinChannel(id(100))).commands.is_empty());

    // Already connected to channel 100 -> joining 100 emits nothing.
    h.connect_call(id(100));
    assert!(h.act(Action::JoinChannel(id(100))).commands.is_empty());

    // Switching to channel 101 -> joining 101 emits nothing.
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Switching {
            from: id(100),
            to: id(101),
        },
        ..Default::default()
    }));
    assert!(h.act(Action::JoinChannel(id(101))).commands.is_empty());

    // Offline / reconnecting event link -> joining emits nothing.
    h.event(ClientEvent::Call(CallState::default()));
    h.event(ClientEvent::Account(AccountState::Online {
        me: id(1),
        server: "example.com".into(),
        link: EventLink::Reconnecting { attempt: 1 },
    }));
    assert!(h.act(Action::JoinChannel(id(100))).commands.is_empty());
}

#[test]
fn leave_confirmation_rule_and_wording_match_voice_and_dm_transitions() {
    // Pure rule matrix.
    assert!(!needs_leave_confirm(&CallPhase::None, false, true));
    assert!(!needs_leave_confirm(
        &CallPhase::Connected { channel: id(100) },
        false,
        false
    ));
    assert!(needs_leave_confirm(
        &CallPhase::Connected { channel: id(100) },
        false,
        true
    ));
    assert!(needs_leave_confirm(
        &CallPhase::Connected { channel: id(200) },
        true,
        false
    ));
    assert!(needs_leave_confirm(
        &CallPhase::Connected { channel: id(200) },
        true,
        true
    ));
    assert!(!needs_leave_confirm(
        &CallPhase::Switching {
            from: id(200),
            to: id(100),
        },
        true,
        false
    ));

    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100)); // General (voice channel)

    // Voice -> Voice never asks: Join goes out directly.
    let out = h.act(Action::JoinChannel(id(101)));
    assert!(h.model.ui.confirm.is_none());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Join(ch) if ch == &id(101)))
    );

    // Voice -> empty DM asks with "Calling Mia" and "Leave and call".
    let out = h.act(Action::JoinChannel(id(200)));
    assert!(out.commands.is_empty());
    let dialog = h.model.ui.confirm.clone().expect("confirm dialog");
    assert_eq!(dialog.title, "Leave General?");
    assert_eq!(dialog.body, "Calling Mia will disconnect you from General.");
    assert_eq!(dialog.confirm_label, "Leave and call");
    assert_eq!(dialog.cancel_label, "Cancel");
    assert_eq!(dialog.action, ConfirmAction::Join(id(200)));

    // Confirming emits Join(200).
    let out = h.act(Action::ConfirmDialog);
    assert!(h.model.ui.confirm.is_none());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Join(ch) if ch == &id(200)))
    );

    // Voice -> running DM call asks with "Joining the call with Mia" and "Leave and join".
    let mut dir = (*sample_directory()).clone();
    dir.voice.insert(id(2), voice_info(id(200)));
    h.event(ClientEvent::Directory(Arc::new(dir)));
    h.act(Action::JoinChannel(id(200)));
    let dialog = h.model.ui.confirm.clone().expect("running call dialog");
    assert_eq!(
        dialog.body,
        "Joining the call with Mia will disconnect you from General."
    );
    assert_eq!(dialog.confirm_label, "Leave and join");

    // Switching our active channel meanwhile drops the pending confirmation dialog.
    h.connect_call(id(200));
    assert!(h.model.ui.confirm.is_none());

    // DM -> Voice channel asks with "your call with Mia".
    h.act(Action::JoinChannel(id(100)));
    let dialog = h.model.ui.confirm.clone().expect("dm to voice dialog");
    assert_eq!(dialog.title, "Leave your call with Mia?");
    assert_eq!(
        dialog.body,
        "Joining General will disconnect you from your call with Mia."
    );
    assert_eq!(dialog.confirm_label, "Leave and join");

    // Sign out while in a call asks "Sign out? You will leave the call."
    h.act(Action::CancelDialog);
    let out = h.act(Action::RequestSignOut);
    assert!(out.commands.is_empty());
    let sign_out_dialog = h.model.ui.confirm.clone().expect("sign out confirm");
    assert_eq!(sign_out_dialog.title, "Sign out?");
    assert_eq!(sign_out_dialog.body, "You will leave the call.");
    let out = h.act(Action::ConfirmDialog);
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SignOut))
    );
}

#[test]
fn answering_incoming_ring_joins_immediately_without_confirmation() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    h.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(200),
            caller: id(2),
            deadline_unix_ms: h.unix_ms + 20_000,
        }],
        outgoing: None,
    }));

    let out = h.act(Action::AnswerRing(id(200)));
    assert!(h.model.ui.confirm.is_none());
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Join(ch) if ch == &id(200)))
    );
}

#[test]
fn dm_call_button_covers_all_states_and_offline_start() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    let mut dir = (*sample_directory()).clone();
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));

    // Nobody in it -> Start call (enabled).
    let btn = h.model.dm_call_button_state(&id(200));
    assert_eq!(btn, CallButtonState::Start { enabled: true });
    assert_eq!(btn.label(), "Start call");
    assert!(btn.enabled());

    // Others in it -> Join with natural-language tooltip.
    dir.voice.insert(id(2), voice_info(id(200)));
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));
    let btn = h.model.dm_call_button_state(&id(200));
    assert_eq!(btn.label(), "Join");
    assert!(btn.enabled());
    assert!(matches!(
        btn,
        CallButtonState::Join { ref tooltip, .. } if tooltip == "Join call — Mia is in the call"
    ));

    // Our join under way -> Joining… (disabled).
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Joining { channel: id(200) },
        ..Default::default()
    }));
    let btn = h.model.dm_call_button_state(&id(200));
    assert_eq!(btn, CallButtonState::Joining);
    assert_eq!(btn.label(), "Joining…");
    assert!(!btn.enabled());

    // Another switch under way -> Switching call… (disabled).
    let btn_other = h.model.dm_call_button_state(&id(201));
    assert_eq!(btn_other, CallButtonState::Switching);
    assert_eq!(btn_other.label(), "Switching call…");
    assert!(!btn_other.enabled());

    // Connected to DM 200 -> Leave (enabled).
    h.connect_call(id(200));
    let btn = h.model.dm_call_button_state(&id(200));
    assert_eq!(btn, CallButtonState::Leave);
    assert_eq!(btn.label(), "Leave");
    assert!(btn.enabled());

    // Leaving DM 200 -> Leaving… (disabled), never "Switching call…".
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Leaving { channel: id(200) },
        ..Default::default()
    }));
    for target in [id(200), id(201)] {
        let btn = h.model.dm_call_button_state(&target);
        assert_eq!(btn, CallButtonState::Leaving);
        assert_eq!(btn.label(), "Leaving…");
        assert_ne!(btn.label(), "Switching call…");
        assert!(!btn.enabled());
    }

    // Natural-language helper for 1, 2, and 3 names.
    assert_eq!(in_call_text(&["Alice".into()]), "Alice is in the call");
    assert_eq!(
        in_call_text(&["Alice".into(), "Bob".into()]),
        "Alice and Bob are in the call"
    );
    assert_eq!(
        in_call_text(&["Alice".into(), "Bob".into(), "Cara".into()]),
        "Alice, Bob and Cara are in the call"
    );
}

#[test]
fn call_bar_entries_order_participants_own_toggles_and_absent_statuses() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    let mut dir = (*sample_directory()).clone();
    // Group DM 201 has participants [1 (Chris), 2 (Mia), 3 (Ana)]. Add 4 (Ben, Offline) too.
    dir.channels[3].participants.push(id(4));
    // Mia is in DM 201 and streaming; Chris has roster muted=false but local optimistic muted=true.
    dir.voice.insert(id(2), voice_info(id(201)));
    dir.voice.insert(id(1), voice_info(id(201)));
    h.event(ClientEvent::Directory(Arc::new(dir)));

    // Before we join, call bar lists ONLY those currently in the call (no absent people).
    let not_joined = h.model.call_bar_entries(&id(201));
    assert_eq!(not_joined.len(), 2);
    assert!(not_joined.iter().all(|e| e.in_call));
    assert!(not_joined.iter().all(|e| !e.watchable));
    assert_eq!(h.model.dm_call_elapsed_text(&id(201), h.now), None);

    // Join DM 201, ring Ana (id 3), mute ourselves locally, Mia has a video tile.
    h.connect_call(id(201));
    h.act(Action::SetMuted(true));
    h.event(ClientEvent::Rings(Rings {
        incoming: Vec::new(),
        outgoing: Some((id(201), vec![id(3)])),
    }));
    h.event(ClientEvent::Video(vec![remote_video(
        2,
        VideoSource::Screen,
        WatchState::No,
    )]));

    let entries = h.model.call_bar_entries(&id(201));
    assert_eq!(entries.len(), 4);
    // In-call first, us first.
    assert_eq!(entries[0].id, id(1));
    assert!(entries[0].is_self);
    assert!(entries[0].in_call);
    assert!(entries[0].muted); // live toggle beats roster echo
    assert_eq!(entries[0].tooltip(), "Chris · Muted");

    assert_eq!(entries[1].id, id(2));
    assert!(entries[1].in_call);
    assert!(entries[1].streaming);
    assert!(entries[1].watchable);

    // Absent participants follow with Ringing / Offline / CanRing.
    assert_eq!(entries[2].id, id(3));
    assert!(!entries[2].in_call);
    assert_eq!(entries[2].absent_status, Some(AbsentStatus::Ringing));
    assert_eq!(entries[2].tooltip(), "Ana · Ringing…");

    assert_eq!(entries[3].id, id(4));
    assert!(!entries[3].in_call);
    assert_eq!(entries[3].absent_status, Some(AbsentStatus::Offline));
    assert_eq!(entries[3].tooltip(), "Ben · Offline");

    // Elapsed timer counts from our join time in m:ss and h:mm:ss.
    assert_eq!(
        h.model.dm_call_elapsed_text(&id(201), h.now).as_deref(),
        Some("0:00")
    );
    h.advance(Duration::from_secs(192));
    assert_eq!(
        h.model.dm_call_elapsed_text(&id(201), h.now).as_deref(),
        Some("3:12")
    );
    assert_eq!(format_elapsed(3661), "1:01:01");
    assert_eq!(call_bar_caption(2, 2), "2 in call · 2 not here");
    assert_eq!(call_bar_caption(2, 0), "2 in call");
    assert_eq!(
        dm_display_name(
            &h.model.core.directory.channels[3],
            Some(&id(1)),
            &h.model.core.directory
        ),
        "Mia, Ana, Ben"
    );
}

#[test]
fn connection_quality_buckets_and_connection_bar_cover_all_phases_and_e2ee() {
    // Boundary thresholds: Measuring (no RTT), Good (<=150ms, <=2%), Fair (>150ms or >2%), Poor (>300ms or >8%).
    assert_eq!(connection_quality(None), ConnectionQuality::Measuring);
    assert_eq!(connection_quality(None).signal_bars(), 3);
    assert_eq!(
        connection_quality(Some(CallQuality {
            rtt_ms: None,
            loss_in: Some(0.5),
            loss_out: None,
        })),
        ConnectionQuality::Measuring
    );
    assert_eq!(
        connection_quality(Some(CallQuality {
            rtt_ms: Some(150.0),
            loss_in: Some(0.02),
            loss_out: Some(0.01),
        })),
        ConnectionQuality::Good
    );
    assert_eq!(
        connection_quality(Some(CallQuality {
            rtt_ms: Some(151.0),
            loss_in: Some(0.0),
            loss_out: Some(0.0),
        })),
        ConnectionQuality::Fair
    );
    assert_eq!(
        connection_quality(Some(CallQuality {
            rtt_ms: Some(40.0),
            loss_in: Some(0.0),
            loss_out: Some(0.025),
        })),
        ConnectionQuality::Fair
    );
    assert_eq!(
        connection_quality(Some(CallQuality {
            rtt_ms: Some(301.0),
            loss_in: Some(0.0),
            loss_out: Some(0.0),
        })),
        ConnectionQuality::Poor
    );
    assert_eq!(
        connection_quality(Some(CallQuality {
            rtt_ms: Some(40.0),
            loss_in: Some(0.09),
            loss_out: Some(0.0),
        })),
        ConnectionQuality::Poor
    );
    assert_eq!(ConnectionQuality::Good.signal_bars(), 3);
    assert_eq!(ConnectionQuality::Fair.signal_bars(), 2);
    assert_eq!(ConnectionQuality::Poor.signal_bars(), 1);

    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    assert!(h.model.connection_bar().is_none());

    // Joining
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Joining { channel: id(100) },
        ..Default::default()
    }));
    let bar = h.model.connection_bar().unwrap();
    assert_eq!(bar.label, "Joining…");
    assert_eq!(bar.signal_bars, 0);
    assert!(!bar.e2ee.encrypted);

    // Connected with Good quality + E2EE + 1 unknown listener
    h.connect_call(id(100));
    h.event(ClientEvent::Quality(Some(CallQuality {
        rtt_ms: Some(24.4),
        loss_in: Some(0.005),
        loss_out: Some(0.0),
    })));
    h.event(ClientEvent::Encryption(Encryption {
        failed: false,
        call_code: Some("1234-5678".into()),
        can_decrypt: vec![id(1), id(2), id(999)],
    }));
    let bar = h.model.connection_bar().unwrap();
    assert_eq!(bar.label, "Voice Connected");
    assert_eq!(bar.channel_name, "General");
    assert_eq!(bar.signal_bars, 3);
    assert_eq!(bar.ping.as_deref(), Some("24 ms"));
    assert!(bar.e2ee.encrypted);
    assert_eq!(bar.e2ee.unknown_count, 1);
    assert_eq!(
        bar.e2ee.warning.as_deref(),
        Some("1 unknown listener can decrypt this call")
    );
    assert!(bar.tooltip.contains("Connection: Good"));
    assert!(bar.tooltip.contains("Ping: 24 ms"));
    assert!(bar.tooltip.contains("0.5% in / 0.0% out"));
    assert!(bar.tooltip.contains("call code 1234-5678"));

    // Multiple unknown listeners use plural wording.
    h.event(ClientEvent::Encryption(Encryption {
        failed: false,
        call_code: Some("1234-5678".into()),
        can_decrypt: vec![id(1), id(998), id(999)],
    }));
    assert_eq!(
        h.model.connection_bar().unwrap().e2ee.warning.as_deref(),
        Some("2 unknown listeners can decrypt this call")
    );

    // Encryption failed takes precedence over call code.
    h.event(ClientEvent::Encryption(Encryption {
        failed: true,
        call_code: Some("1234-5678".into()),
        can_decrypt: vec![id(1)],
    }));
    let bar = h.model.connection_bar().unwrap();
    assert!(!bar.e2ee.encrypted);
    assert_eq!(bar.e2ee.warning.as_deref(), Some("Encryption failed"));

    // Reconnecting hides ping, bars, and encrypted lock.
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Reconnecting { channel: id(100) },
        ..Default::default()
    }));
    let bar = h.model.connection_bar().unwrap();
    assert_eq!(bar.label, "Reconnecting…");
    assert_eq!(bar.signal_bars, 0);
    assert!(bar.is_reconnecting);
    assert!(bar.ping.is_none());
    assert!(!bar.e2ee.encrypted);

    // Leaving
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Leaving { channel: id(100) },
        ..Default::default()
    }));
    let bar = h.model.connection_bar().unwrap();
    assert_eq!(bar.label, "Leaving…");
    assert_eq!(bar.signal_bars, 0);
}

#[test]
fn member_status_icon_priority_own_row_toggles_and_deafened_speaking_suppression() {
    // Priority order: Gagged > MutedByYou > Deafened > Muted > Speaking > Idle.
    assert_eq!(
        member_status_icon(true, true, true, true, true),
        MemberStatusIcon::Gagged
    );
    assert_eq!(
        member_status_icon(false, true, true, true, true),
        MemberStatusIcon::MutedByYou
    );
    assert_eq!(
        member_status_icon(false, false, true, true, true),
        MemberStatusIcon::Deafened
    );
    assert_eq!(
        member_status_icon(false, false, false, true, true),
        MemberStatusIcon::Muted
    );
    assert_eq!(
        member_status_icon(false, false, false, false, true),
        MemberStatusIcon::Speaking
    );
    assert_eq!(
        member_status_icon(false, false, false, false, false),
        MemberStatusIcon::Idle
    );

    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");

    // Put Chris (self) in channel 101 on another device (roster says muted=true), while this
    // client is NOT joined to 101 and its own toggle is muted=false.
    let mut dir = (*sample_directory()).clone();
    let mut other_device_self = voice_info(id(101));
    other_device_self.muted = true;
    dir.voice.insert(id(1), other_device_self);
    let mut mia = voice_info(id(100));
    mia.connected = false;
    dir.voice.insert(id(2), mia);
    dir.voice.insert(id(3), voice_info(id(100)));
    h.event(ClientEvent::Directory(Arc::new(dir.clone())));

    let rows = h.model.channel_rows(h.now);
    // In channel 101 (not joined by this client), own row uses roster's muted=true.
    assert_eq!(rows[1].members[0].status, MemberStatusIcon::Muted);
    // Mia is connecting to voice.
    let mia_row = rows[0].members.iter().find(|m| m.id == id(2)).unwrap();
    assert!(mia_row.connecting);
    assert_eq!(
        mia_row.connecting_tooltip.as_deref(),
        Some("Mia is connecting to voice…")
    );
    // Members sorted alphabetically: Ana before Mia.
    assert_eq!(rows[0].members[0].name, "Ana");
    assert_eq!(rows[0].members[1].name, "Mia");

    // Now this client joins channel 100 and locally mutes Ana via per-server peer override.
    dir.voice.insert(id(1), voice_info(id(100)));
    h.event(ClientEvent::Directory(Arc::new(dir)));
    h.connect_call(id(100));
    let mut settings = NativeSettings::default();
    settings.set_peer_audio("example.com", "3", 1.0, true);
    h.event(ClientEvent::Settings(Arc::new(settings)));

    // Mia is speaking; this client optimistically toggles muted=true (beats roster muted=false).
    h.event(ClientEvent::Speaking(vec![id(2)]));
    h.act(Action::SetMuted(true));

    let rows = h.model.channel_rows(h.now);
    let ana_row = rows[0].members.iter().find(|m| m.id == id(3)).unwrap();
    let chris_row = rows[0].members.iter().find(|m| m.id == id(1)).unwrap();
    let mia_row = rows[0].members.iter().find(|m| m.id == id(2)).unwrap();
    assert_eq!(ana_row.status, MemberStatusIcon::MutedByYou);
    assert_eq!(chris_row.status, MemberStatusIcon::Muted);
    assert_eq!(mia_row.status, MemberStatusIcon::Speaking);

    // Deafening hides other people's speaking rings.
    h.act(Action::SetDeafened(true));
    let rows = h.model.channel_rows(h.now);
    let mia_row = rows[0].members.iter().find(|m| m.id == id(2)).unwrap();
    assert_eq!(mia_row.status, MemberStatusIcon::Idle);

    // Undeafening restores Mia's speaking ring while Mia is still speaking.
    h.act(Action::SetDeafened(false));
    let rows = h.model.channel_rows(h.now);
    let mia_row = rows[0].members.iter().find(|m| m.id == id(2)).unwrap();
    assert_eq!(mia_row.status, MemberStatusIcon::Speaking);
}

#[test]
fn channel_errors_expire_after_ten_seconds_and_clear_early_except_mic_fallback_and_share_sound() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));

    // Call end error appears under channel 100 and expires after 10 s.
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::None,
        ended: Some((id(100), CallEnd::GaveUp)),
        ..Default::default()
    }));
    assert_eq!(
        h.model.channel_error(&id(100), h.now),
        Some("Lost connection to voice.")
    );
    assert!(h.model.active_banner(h.now).is_none());

    // Connecting clears normal errors early.
    h.connect_call(id(100));
    assert!(h.model.channel_error(&id(100), h.now).is_none());

    // Mic fallback message is NOT cleared early by Connected, but IS cleared when input_trouble clears.
    h.event(ClientEvent::Devices(DeviceState {
        input_trouble: Some(DeviceTrouble::UsingDefault {
            chosen: "USB Mic".into(),
        }),
        ..Default::default()
    }));
    assert_eq!(
        h.model.channel_error(&id(100), h.now),
        Some(
            "Your selected microphone is unavailable. Using the default input device until it returns."
        )
    );
    // Reconnect cycle: media ready does not clear fallback message early.
    h.event(ClientEvent::Call(CallState {
        phase: CallPhase::Reconnecting { channel: id(100) },
        ..Default::default()
    }));
    h.connect_call(id(100));
    assert!(h.model.channel_error(&id(100), h.now).is_some());

    // Device returns -> clears fallback error.
    h.event(ClientEvent::Devices(DeviceState::default()));
    assert!(h.model.channel_error(&id(100), h.now).is_none());

    // ShareSoundLost stays across Connected and expires at 10 s.
    h.event(ClientEvent::Notice(Notice::ShareSoundLost(
        "capture closed".into(),
    )));
    assert_eq!(
        h.model.channel_error(&id(100), h.now),
        Some("Share audio stopped: capture closed")
    );
    h.advance(Duration::from_secs(10));
    h.tick();
    assert!(h.model.channel_error(&id(100), h.now).is_none());
}

#[test]
fn people_tab_groups_in_call_groups_online_offline_and_clears_missed_call_on_select() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    let mut dir = (*sample_directory()).clone();
    // Mia's 1:1 DM (200) has an active call.
    dir.voice.insert(id(2), voice_info(id(200)));
    h.event(ClientEvent::Directory(Arc::new(dir)));

    // Record a missed call from Ana in group DM 201.
    h.event(ClientEvent::Notice(Notice::MissedCall {
        channel: id(201),
        caller: id(3),
    }));

    let rows = h.model.people_rows();
    // Order: InCall (Mia), Groups (Mia, Ana), Online (Ana, then us), Offline (Ben).
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0].section, PeopleSection::InCall);
    assert_eq!(rows[0].name, "Mia");
    assert!(rows[0].in_call);

    assert_eq!(rows[1].section, PeopleSection::Groups);
    assert_eq!(rows[1].channel_id, Some(id(201)));
    assert!(rows[1].missed_call);

    assert_eq!(rows[2].section, PeopleSection::Online);
    assert_eq!(rows[2].name, "Ana");
    assert_eq!(rows[2].presence, Presence::Away);

    assert_eq!(rows[3].section, PeopleSection::Online);
    assert_eq!(rows[3].name, "Chris");

    assert_eq!(rows[4].section, PeopleSection::Offline);
    assert_eq!(rows[4].name, "Ben");

    // Selecting DM 201 clears its missed call flag.
    h.act(Action::SelectDm(id(201)));
    let rows = h.model.people_rows();
    assert!(!rows[1].missed_call);

    // Search filters by name case-insensitively.
    h.act(Action::SetPeopleSearch("ben".into()));
    let rows = h.model.people_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "Ben");
}

#[test]
fn we_are_among_the_people_alone_or_not_under_the_status_we_have() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    let everybody = (*sample_directory()).clone();
    let mut alone = everybody.clone();
    alone.clients.retain(|client, _| *client == id(1));
    alone.channels.clear();
    for dir in [alone, everybody] {
        for (presence, section) in [
            (Presence::Online, PeopleSection::Online),
            (Presence::Away, PeopleSection::Online),
            (Presence::DoNotDisturb, PeopleSection::Online),
            (Presence::Offline, PeopleSection::Offline),
        ] {
            let mut dir = dir.clone();
            dir.clients.insert(id(1), client_info("Chris", presence));
            let clients = dir.clients.len();
            h.event(ClientEvent::Directory(Arc::new(dir)));
            let rows = h.model.people_rows();
            let people = rows.iter().filter(|r| r.client_id.is_some());
            assert_eq!(people.count(), clients);
            let ours: Vec<_> = rows.iter().filter(|r| r.is_self).collect();
            assert_eq!(ours.len(), 1);
            assert_eq!(ours[0].client_id, Some(id(1)));
            assert_eq!((ours[0].section, ours[0].presence), (section, presence));
        }
    }
}

#[test]
fn incoming_call_overlay_hides_without_declining_and_reappears_on_ring_change() {
    let mut h = Harness::new();
    h.sign_in_online(id(1), "example.com");
    h.event(ClientEvent::Directory(sample_directory()));
    h.connect_call(id(100));

    let ring1 = IncomingRing {
        channel: id(200),
        caller: id(2),
        deadline_unix_ms: h.unix_ms + 18_000,
    };
    h.event(ClientEvent::Rings(Rings {
        incoming: vec![ring1.clone()],
        outgoing: None,
    }));

    let cards = h.model.incoming_call_cards(h.unix_ms);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].caller_name, "Mia");
    assert_eq!(cards[0].subtitle, "Incoming call · 18s");
    assert_eq!(
        cards[0].disconnect_warning.as_deref(),
        Some("Answering will disconnect you from General")
    );

    // Escape hides overlay without sending DeclineRing.
    let out = h.act(Action::Escape);
    assert!(out.commands.is_empty());
    assert!(h.model.incoming_call_cards(h.unix_ms).is_empty());
    // Mia's row in People still reflects calling_you while hidden.
    assert!(
        h.model
            .people_rows()
            .iter()
            .any(|r| r.client_id == Some(id(2)) && r.calling_you)
    );

    // A second ring arrives (set of rings changed) -> overlay shows again.
    let ring2 = IncomingRing {
        channel: id(201),
        caller: id(3),
        deadline_unix_ms: h.unix_ms + 25_000,
    };
    h.event(ClientEvent::Rings(Rings {
        incoming: vec![ring1, ring2],
        outgoing: None,
    }));
    let cards = h.model.incoming_call_cards(h.unix_ms);
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[1].subtitle, "Calling Mia, Ana · 25s");

    // Explicit decline removes ring locally and sends DeclineRing.
    let out = h.act(Action::DeclineRing(id(200)));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::DeclineRing(ch) if ch == &id(200)))
    );
    assert_eq!(h.model.incoming_call_cards(h.unix_ms).len(), 1);
}
