mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use pylon_call_api::{
    AccountState, AudioLevel, CallEnd, CallPhase, CallQuality, CallState, ChangedBy, ClientCommand,
    ClientEvent, Cue, DeviceState, DeviceTrouble, Encryption, EventLink, IncomingRing, KeyAction,
    KeyCombo, KeyStatus, MicLevel, NativeSettings, Notice, NotificationRow, Optimize,
    PreferredCodec, Presence, RemoteVideo, Rings, Secret, ShareOptions, ShareRequest, ShareSound,
    ShareState, ShareTarget, SignInError, SoundState, StoredInputMode, TileKey, VideoSource,
    WatchState,
};
use pylon_client_state::{
    Action, ClientModel, HostChange, KeySource, OpenMenu, Page, SettingsTab, SharePickerTab,
    SidebarTab, StartHost, VideoState, WindowHost, activities::HostWindow,
};

use common::{
    camera, client_info_with_avatar, id, live_share, remote_video, sample_directory, screen,
    voice_info,
};

/// Minimal deterministic PRNG (xorshift64*) with no external dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

fn is_call_only_command(cmd: &ClientCommand) -> bool {
    matches!(
        cmd,
        ClientCommand::Leave
            | ClientCommand::Ring { .. }
            | ClientCommand::SetPttActive(_)
            | ClientCommand::Watch { .. }
            | ClientCommand::SetViewRoles(_)
            | ClientCommand::StartShare(_)
            | ClientCommand::RetuneShare(_)
            | ClientCommand::PauseShare(_)
            | ClientCommand::StopShare
            | ClientCommand::StartCamera
            | ClientCommand::PauseCamera(_)
            | ClientCommand::StopCamera
    )
}

fn held_tiles(model: &ClientModel) -> BTreeSet<TileKey> {
    let mut held: BTreeSet<TileKey> = model.core.video.iter().map(|v| v.tile.clone()).collect();
    if let Some(me) = model.self_id() {
        if matches!(model.core.share, ShareState::Live { .. }) {
            held.insert(TileKey {
                client: me.clone(),
                source: VideoSource::Screen,
            });
        }
        if matches!(model.core.camera, ShareState::Live { .. }) {
            held.insert(TileKey {
                client: me.clone(),
                source: VideoSource::Camera,
            });
        }
    }
    held
}

#[test]
fn random_walk_ten_thousand_steps_preserves_all_model_invariants() {
    let mut rng = Rng::new(0x5EED_CAFE_BEEF_1234);
    let mut now = std::time::Instant::now();
    let mut unix_ms: u64 = 1_700_000_000_000;
    let mut model = ClientModel::new_at(now, unix_ms);

    let channels = [id(100), id(101), id(200), id(201)];
    let clients = [id(1), id(2), id(3), id(4)];
    let tiles = [
        screen(1),
        camera(1),
        screen(2),
        camera(2),
        screen(3),
        screen(4),
    ];

    for step in 0..10_000 {
        let had_call_before = model.in_call();

        let outcome = match rng.range(4) {
            0 => {
                // Core event
                let ev = match rng.range(16) {
                    0 => {
                        let acct = match rng.range(5) {
                            0 => AccountState::SignedOut(None),
                            1 => AccountState::SignedOut(Some(SignInError::SessionExpired)),
                            2 => AccountState::SigningIn,
                            3 => AccountState::Online {
                                me: id(1),
                                server: "example.com".into(),
                                link: EventLink::Connected,
                            },
                            _ => AccountState::Online {
                                me: id(1),
                                server: "example.com".into(),
                                link: EventLink::Reconnecting { attempt: 1 },
                            },
                        };
                        ClientEvent::Account(acct)
                    }
                    1 => {
                        let mut dir = (*sample_directory()).clone();
                        for c in &clients {
                            if rng.bool() {
                                let ch = channels[rng.range(channels.len())].clone();
                                dir.voice.insert(c.clone(), voice_info(ch));
                            }
                            if rng.bool() {
                                let src = if rng.bool() { "av-1" } else { "av-2" };
                                dir.clients.insert(
                                    c.clone(),
                                    client_info_with_avatar("User", Presence::Online, src),
                                );
                            }
                        }
                        ClientEvent::Directory(Arc::new(dir))
                    }
                    2 => {
                        let ch = channels[rng.range(channels.len())].clone();
                        let ch2 = channels[rng.range(channels.len())].clone();
                        let phase = match rng.range(6) {
                            0 => CallPhase::None,
                            1 => CallPhase::Joining {
                                channel: ch.clone(),
                            },
                            2 => CallPhase::Connected {
                                channel: ch.clone(),
                            },
                            3 => CallPhase::Switching {
                                from: ch.clone(),
                                to: ch2,
                            },
                            4 => CallPhase::Reconnecting {
                                channel: ch.clone(),
                            },
                            _ => CallPhase::Leaving {
                                channel: ch.clone(),
                            },
                        };
                        let ended = (phase == CallPhase::None && rng.bool())
                            .then_some((ch, CallEnd::GaveUp));
                        ClientEvent::Call(CallState {
                            phase,
                            muted: rng.bool(),
                            deafened: rng.bool(),
                            gagged: rng.bool(),
                            server_deafened: rng.bool(),
                            ended,
                        })
                    }
                    3 => {
                        let count = rng.range(4);
                        let mut vids: Vec<RemoteVideo> = Vec::new();
                        for _ in 0..count {
                            let peer = (rng.range(3) + 2) as u64;
                            let src = if rng.bool() {
                                VideoSource::Screen
                            } else {
                                VideoSource::Camera
                            };
                            let watch = match rng.range(5) {
                                0 => WatchState::No,
                                1 => WatchState::Asked,
                                2 => WatchState::Yes,
                                3 => WatchState::Refused("no".into()),
                                _ => WatchState::Failed("err".into()),
                            };
                            let mut rv = remote_video(peer, src, watch);
                            rv.paused = rng.bool();
                            if !vids.iter().any(|existing| existing.tile == rv.tile) {
                                vids.push(rv);
                            }
                        }
                        ClientEvent::Video(vids)
                    }
                    4 => {
                        let speakers = if rng.bool() { vec![id(2)] } else { Vec::new() };
                        ClientEvent::Speaking(speakers)
                    }
                    5 => ClientEvent::LocalSound(rng.bool()),
                    6 => ClientEvent::LocalTalking(rng.bool()),
                    7 => ClientEvent::Quality(if rng.bool() {
                        Some(CallQuality {
                            rtt_ms: Some((rng.range(400) + 5) as f32),
                            loss_in: Some(rng.range(12) as f32 / 100.0),
                            loss_out: Some(rng.range(12) as f32 / 100.0),
                        })
                    } else {
                        None
                    }),
                    8 => ClientEvent::Encryption(Encryption {
                        failed: rng.bool(),
                        call_code: rng.bool().then(|| "1111-2222".into()),
                        can_decrypt: vec![id(1), id(2)],
                    }),
                    9 => {
                        let incoming = if rng.bool() {
                            vec![IncomingRing {
                                channel: id(200),
                                caller: id(2),
                                deadline_unix_ms: unix_ms + 15_000,
                            }]
                        } else {
                            Vec::new()
                        };
                        ClientEvent::Rings(Rings {
                            incoming,
                            outgoing: None,
                        })
                    }
                    10 => ClientEvent::Devices(DeviceState {
                        input_trouble: rng.bool().then_some(DeviceTrouble::InUse),
                        ..Default::default()
                    }),
                    11 => {
                        let mut s = NativeSettings::default();
                        for cue in [Cue::MicMuted, Cue::SomeoneJoined, Cue::IncomingCall] {
                            if rng.bool() {
                                let row = NotificationRow::Sound(cue);
                                s.notifications.sounds.insert(row, SoundState::Off);
                            }
                        }
                        s.audio.input_mode = match rng.range(3) {
                            0 => StoredInputMode::VoiceActivity,
                            1 => StoredInputMode::PushToTalk,
                            _ => StoredInputMode::ToggleToTalk,
                        };
                        ClientEvent::Settings(Arc::new(s))
                    }
                    12 => {
                        let st = match rng.range(3) {
                            0 => ShareState::Off,
                            1 => ShareState::Starting,
                            _ => live_share(Some(1), rng.bool()),
                        };
                        if rng.bool() {
                            ClientEvent::Share(st)
                        } else {
                            ClientEvent::Camera(st)
                        }
                    }
                    13 => ClientEvent::MicLevel(MicLevel {
                        level: rng.range(100) as f32,
                        gate_open: rng.bool(),
                        threshold: 15.0,
                    }),
                    14 => {
                        let by = match rng.range(3) {
                            0 => ChangedBy::Us,
                            1 => ChangedBy::Moderator,
                            _ => ChangedBy::Recovery,
                        };
                        let to = rng
                            .bool()
                            .then(|| channels[rng.range(channels.len())].clone());
                        ClientEvent::ChannelChanged { from: None, to, by }
                    }
                    _ => {
                        if rng.bool() {
                            ClientEvent::Avatar {
                                client: id(2),
                                source: "av-1".into(),
                                bytes: Some(Arc::from([1_u8, 2].as_slice())),
                            }
                        } else {
                            ClientEvent::Notice(Notice::MissedCall {
                                channel: id(200),
                                caller: id(2),
                            })
                        }
                    }
                };
                model.event(ev, now)
            }
            1 => {
                // Host change
                let hc = match rng.range(6) {
                    0 => {
                        let vs = match rng.range(5) {
                            0 => VideoState::Running,
                            1 => VideoState::Software {
                                reason: "sw".into(),
                            },
                            2 => VideoState::Restarting,
                            3 => VideoState::Off {
                                reason: "off".into(),
                            },
                            _ => VideoState::SafeMode,
                        };
                        HostChange::Video(vs)
                    }
                    1 => HostChange::NewLayer,
                    2 => {
                        HostChange::PictureSize(tiles[rng.range(tiles.len())].clone(), (1280, 720))
                    }
                    3 => HostChange::Window(WindowHost {
                        minimised: rng.bool(),
                        fullscreen: rng.bool(),
                        focused: rng.bool(),
                    }),
                    4 => HostChange::Start(StartHost {
                        rejoined_after_crash: rng.bool(),
                        resuming_session: rng.bool(),
                        after_crashes: None,
                    }),
                    _ => HostChange::Key(KeyAction::Mute, KeyStatus::Refused),
                };
                model.host(hc, now)
            }
            2 => {
                // User / key action
                let act = match rng.range(24) {
                    0 => Action::SignIn {
                        server: "example.com".into(),
                        user: "chris".into(),
                        password: Secret::new("pw".into()),
                    },
                    1 => Action::RequestSignOut,
                    2 => Action::SelectSidebarTab(if rng.bool() {
                        SidebarTab::Channels
                    } else {
                        SidebarTab::People
                    }),
                    3 => Action::SelectDm(id(200)),
                    4 => Action::SelectStage,
                    5 => Action::ToggleChannelCollapsed(id(100)),
                    6 => Action::OpenSettings(match rng.range(3) {
                        0 => SettingsTab::Audio,
                        1 => SettingsTab::Video,
                        _ => SettingsTab::Keys,
                    }),
                    7 => Action::CloseSettings,
                    8 => Action::JoinChannel(channels[rng.range(channels.len())].clone()),
                    9 => Action::CallUser(clients[rng.range(clients.len())].clone()),
                    10 => Action::LeaveCall,
                    11 => Action::Ring {
                        channel: id(200),
                        clients: vec![id(2)],
                    },
                    12 => Action::AnswerRing(id(200)),
                    13 => Action::DeclineRing(id(200)),
                    14 => Action::ToggleMute,
                    15 => Action::ToggleDeafen,
                    16 => Action::ClickTile(tiles[rng.range(tiles.len())].clone()),
                    17 => Action::WatchTile {
                        tile: tiles[rng.range(tiles.len())].clone(),
                        on: rng.bool(),
                    },
                    18 => Action::ToggleStripCollapsed,
                    19 => Action::ToggleShare,
                    20 => Action::ToggleCamera,
                    21 => {
                        let req = ShareRequest {
                            target: ShareTarget::AskTheDesktop,
                            options: ShareOptions {
                                fps: 30,
                                height: 1080,
                                optimize: Optimize::Motion,
                                codec: PreferredCodec::Automatic,
                                sound: ShareSound::Off,
                            },
                        };
                        Action::StartShare(req)
                    }
                    22 => {
                        let action = match rng.range(3) {
                            0 => KeyAction::Mute,
                            1 => KeyAction::Deafen,
                            _ => KeyAction::Talk,
                        };
                        let source = if rng.bool() {
                            KeySource::Global
                        } else {
                            KeySource::FocusedWindow
                        };
                        if rng.bool() {
                            Action::KeyPressed { action, source }
                        } else {
                            Action::KeyReleased { action, source }
                        }
                    }
                    _ => match rng.range(8) {
                        0 => Action::Escape,
                        1 => Action::ConfirmDialog,
                        2 => Action::CancelDialog,
                        3 => Action::StagePointerMoved,
                        4 => Action::OpenMenu(OpenMenu::ServerMenu),
                        5 => Action::SelectSharePickerTab(SharePickerTab::Apps),
                        6 => Action::SetPeerAudio {
                            client: id(2),
                            level: AudioLevel {
                                gain: 1.0,
                                muted: rng.bool(),
                            },
                        },
                        _ => {
                            if rng.bool() {
                                Action::PreviewCue(Cue::Connected)
                            } else {
                                Action::KeyCaptured(KeyCombo::parse("F9").unwrap())
                            }
                        }
                    },
                };
                model.act(act, now)
            }
            _ => {
                // Advance time and tick
                let delta_ms = (rng.range(2500) + 100) as u64;
                now += Duration::from_millis(delta_ms);
                unix_ms += delta_ms;
                model.tick(now, unix_ms)
            }
        };

        // Invariant 1: Never emit a call-only command when no call exists (either before or after).
        if !had_call_before && !model.in_call() {
            for cmd in &outcome.commands {
                assert!(
                    !is_call_only_command(cmd),
                    "step {step}: emitted call-only command {cmd:?} without an active call"
                );
            }
        }

        // Invariant 2: `laid_out()` never names a tile whose stream the state does not hold.
        let held = held_tiles(&model);
        let laid = model.laid_out();
        for t in &laid {
            assert!(
                held.contains(t),
                "step {step}: laid_out() named {t:?} which is not held in state"
            );
        }

        // Invariant 3: `laid_out()` is empty when minimised, on Settings, or video unavailable.
        if model.host.window.minimised
            || model.ui.page == Page::Settings
            || matches!(
                model.host.video.state,
                VideoState::Off { .. } | VideoState::SafeMode | VideoState::Restarting
            )
            || !model.in_call()
        {
            assert!(
                laid.is_empty(),
                "step {step}: expected empty laid_out(), got {laid:?}"
            );
        }

        // Invariant 4: `keeps_display_awake()` holds only when either an active call has an
        // unpaused laid-out remote tile in an unminimised (or popped-out) window, or an activity
        // or video is fullscreen in an unminimised main window or a pop-out window.
        if model.keeps_display_awake() {
            let call_video = model.in_call()
                && (!model.host.window.minimised || model.ui.popped_out)
                && laid.iter().any(|t| {
                    model.core.video.iter().any(|rv| {
                        &rv.tile == t
                            && !rv.paused
                            && rv.watch == WatchState::Yes
                            && rv.sink.is_some()
                    })
                });
            let main_fullscreen = !model.host.window.minimised
                && model.activities.fullscreen(HostWindow::Main).is_some();
            let popout_fullscreen = model.activities.popouts().keys().any(|&id| {
                model
                    .activities
                    .fullscreen(HostWindow::Popout(id))
                    .is_some()
            });
            assert!(call_video || main_fullscreen || popout_fullscreen);
        }

        // Invariant 5: Focus and partition are consistent with `all_tiles()`.
        let all = model.all_tiles();
        let focus = model.focus_resolution();
        if let Some(ref f) = focus.focused {
            assert!(
                all.contains(f),
                "step {step}: focused tile {f:?} is not in all_tiles()"
            );
        }
        let part = model.stream_partition();
        assert_eq!(part.main.len() + part.strip.len(), all.len());
        let unique: BTreeSet<&TileKey> = part.main.iter().chain(part.strip.iter()).collect();
        assert_eq!(unique.len(), all.len());

        // Exercise view projections regularly to ensure they never panic under any state.
        if step % 25 == 0 {
            let _ = model.active_banner(now);
            let _ = model.connection_bar();
            let _ = model.channel_rows(now);
            let _ = model.people_rows();
            let _ = model.call_bar_entries(&id(200));
            let _ = model.dm_call_button_state(&id(200));
            let _ = model.incoming_call_cards(unix_ms);
            let _ = model.stage_tiles(now);
        }
    }
}
