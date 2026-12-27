use std::{sync::Arc, time::Instant};

use gpui::{
    AppContext, Context, EventEmitter, Focusable, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, div, point, prelude::*, px, size,
};
use pylon_call_api::{
    ClientCommand, ClientEvent, Cue, DeviceEntry, DeviceState, DeviceTrouble, KeyAction, KeyCombo,
    KeyStatus, MicLevel, NativeSettings, PreferredCodec, StoredEchoReference, StoredInputMode,
    StoredNoiseSuppression, StoredProfile,
};
use pylon_chat_api::{ChatCommand, ChatEvent};
use pylon_client_state::{Action, ClientModel, HostChange, SettingsTab};

use super::{SettingsBackend, SettingsView, audio::scale_to_dbfs};
use crate::app::ModelChanged;

mod pages;

/// Minimal test host wrapping a real `ClientModel` and recording every emitted `Action` and
/// `ClientCommand`.
pub(crate) struct TestSettingsHost {
    pub(crate) model: ClientModel,
    pub(crate) actions: Vec<Action>,
    pub(crate) commands: Vec<ClientCommand>,
    /// What the chat core was asked for.
    pub(crate) chat: Vec<ChatCommand>,
    pub(crate) now: Instant,
    /// `Some`: the settings come back only when a test hands them on.
    held: Option<Vec<NativeSettings>>,
}

impl EventEmitter<ModelChanged> for TestSettingsHost {}

impl TestSettingsHost {
    fn new() -> Self {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let devices = DeviceState {
            inputs: vec![
                DeviceEntry {
                    id: "mic-1".into(),
                    name: "USB Studio Mic".into(),
                    is_default: true,
                },
                DeviceEntry {
                    id: "mic-2".into(),
                    name: "Headset Mic".into(),
                    is_default: false,
                },
            ],
            outputs: vec![
                DeviceEntry {
                    id: "out-1".into(),
                    name: "Desk Speakers".into(),
                    is_default: true,
                },
                DeviceEntry {
                    id: "out-2".into(),
                    name: "Studio Headphones".into(),
                    is_default: false,
                },
            ],
            cameras: vec![
                DeviceEntry {
                    id: "cam-1".into(),
                    name: "Built-in Camera".into(),
                    is_default: true,
                },
                DeviceEntry {
                    id: "cam-2".into(),
                    name: "USB Webcam".into(),
                    is_default: false,
                },
            ],
            input_trouble: None,
            output_trouble: None,
        };
        let _ = model.event(ClientEvent::Devices(devices), now);
        let _ = model.event(
            ClientEvent::Settings(Arc::new(NativeSettings::default())),
            now,
        );
        let _ = model.act(Action::OpenSettings(SettingsTab::Audio), now);
        Self {
            model,
            actions: Vec::new(),
            commands: Vec::new(),
            chat: Vec::new(),
            now,
            held: None,
        }
    }

    pub(crate) fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        self.actions.push(action.clone());
        let outcome = self.model.act(action, self.now);
        // Mirror core echo for settings events so subsequent interactions see updated values.
        let mut echo_settings: Option<NativeSettings> = None;
        for cmd in &outcome.commands {
            match cmd {
                ClientCommand::SetAudio(audio) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.audio = audio.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetVideo(video) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.video = video.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetKeys(keys) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.keys = keys.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetSounds(sounds) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.sounds = sounds.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetChat(chat) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.chat = chat.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetMotion(motion) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.motion = *motion;
                    echo_settings = Some(s);
                }
                ClientCommand::SetAppearance(appearance) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.appearance = *appearance;
                    echo_settings = Some(s);
                }
                ClientCommand::SetGeneral(general) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.general = general.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetNotifications(notifications) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.notifications = notifications.clone();
                    echo_settings = Some(s);
                }
                ClientCommand::SetShortcuts(shortcuts) => {
                    let mut s = (*self.model.core.settings).clone();
                    s.shortcuts = (**shortcuts).clone();
                    echo_settings = Some(s);
                }
                _ => {}
            }
        }
        self.commands.extend(outcome.commands);
        self.chat
            .extend(outcome.chat.into_iter().map(|(_, command)| command));

        let mut changed = outcome.changed;
        if let Some(held) = &mut self.held {
            held.extend(echo_settings.take());
        }
        if let Some(next) = echo_settings {
            let echo = self
                .model
                .event(ClientEvent::Settings(Arc::new(next)), self.now);
            changed |= echo.changed;
            self.commands.extend(echo.commands);
        }
        if !changed.is_empty() {
            cx.emit(ModelChanged(changed));
        }
    }

    fn push_event(&mut self, event: ClientEvent, cx: &mut Context<Self>) {
        let outcome = self.model.event(event, self.now);
        self.commands.extend(outcome.commands);
        if !outcome.changed.is_empty() {
            cx.emit(ModelChanged(outcome.changed));
        }
    }

    fn push_chat(&mut self, event: ChatEvent, cx: &mut Context<Self>) {
        let outcome = self.model.chat_event(1, event, self.now);
        if !outcome.changed.is_empty() {
            cx.emit(ModelChanged(outcome.changed));
        }
    }

    pub(super) fn for_general_test() -> Self {
        let mut this = Self::new();
        let _ = this
            .model
            .act(Action::OpenSettings(SettingsTab::General), this.now);
        this
    }

    pub(super) fn push_host(&mut self, change: HostChange, cx: &mut Context<Self>) {
        let outcome = self.model.host(change, self.now);
        self.commands.extend(outcome.commands);
        if !outcome.changed.is_empty() {
            cx.emit(ModelChanged(outcome.changed));
        }
    }
}

fn open_settings(
    is_wayland: bool,
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<TestSettingsHost>,
    gpui::Entity<SettingsView>,
    &mut gpui::VisualTestContext,
) {
    let host = cx.new(|_| TestSettingsHost::new());
    let host_for_view = host.clone();
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        SettingsView::from_backend(SettingsBackend::Test(host_for_view), is_wayland, cx)
    });
    cx.run_until_parked();
    (host, view, cx)
}

#[test]
fn dbfs_scale_maps_zero_default_and_ceiling() {
    assert!((scale_to_dbfs(0.0) - (-60.0)).abs() < 1e-4);
    assert!((scale_to_dbfs(15.0) - (-51.75)).abs() < 1e-4);
    assert!((scale_to_dbfs(100.0) - (-5.0)).abs() < 1e-4);
}

#[gpui::test]
fn meter_updates_notify_only_mic_meter_not_settings_page(cx: &mut TestAppContext) {
    let (host, view, cx) = open_settings(false, cx);
    let (page_notifies, audio_notifies, meter_notifies, meter_renders) =
        view.read_with(cx, |v, cx| {
            let a = v.audio_tab.read(cx);
            let m = a.mic_meter().read(cx);
            (
                v.notify_count.clone(),
                a.notify_count.clone(),
                m.notify_count.clone(),
                m.render_count.clone(),
            )
        });

    let base_page_notifies = page_notifies.get();
    let base_audio_notifies = audio_notifies.get();
    let base_meter_notifies = meter_notifies.get();
    let base_meter_renders = meter_renders.get();

    for i in 1..=25u32 {
        let level = (i as f32) * 3.5;
        host.update(cx, |h, cx| {
            h.push_event(
                ClientEvent::MicLevel(MicLevel {
                    level,
                    gate_open: level >= 15.0,
                    threshold: 15.0,
                }),
                cx,
            );
        });
        cx.run_until_parked();
    }

    assert_eq!(
        page_notifies.get(),
        base_page_notifies,
        "25 Hz MicLevel events must not notify SettingsView"
    );
    assert_eq!(
        audio_notifies.get(),
        base_audio_notifies,
        "25 Hz MicLevel events must not notify AudioTabView"
    );
    assert_eq!(
        meter_notifies.get() - base_meter_notifies,
        25,
        "MicMeterView must receive every MicLevel update"
    );
    assert!(
        meter_renders.get() > base_meter_renders,
        "MicMeterView must repaint on MicLevel events"
    );
}

#[gpui::test]
fn audio_controls_emit_expected_commands_and_hifi_disables_processing(cx: &mut TestAppContext) {
    let (host, view, cx) = open_settings(false, cx);
    let (out_sel, in_sel, out_vol, ns_sel, ec_ref_sel, attn_sl, gate_sl) =
        view.read_with(cx, |v, cx| {
            let a = v.audio_tab.read(cx);
            (
                a.output_select(),
                a.input_select(),
                a.output_volume(),
                a.noise_suppression_select(),
                a.echo_reference_select(),
                a.attenuation_amount(),
                a.mic_meter().read(cx).gate_slider(),
            )
        });

    // Output device select -> options: [default, out-1, out-2].
    cx.update(|window, cx| window.focus(&out_sel.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("down down down enter");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.audio.output_device.clone()),
        "out-2"
    );

    // Input device select -> options: [default, mic-1, mic-2].
    cx.update(|window, cx| window.focus(&in_sel.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("down down down enter");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.audio.input_device.clone()),
        "mic-2"
    );

    // Output volume slider: step down 1% from 100%.
    cx.update(|window, cx| window.focus(&out_vol.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(
        (host.read_with(cx, |h, _| h.model.core.settings.audio.master_volume) - 0.99).abs() < 1e-4
    );

    // Noise suppression select -> switch to Standard.
    cx.update(|window, cx| window.focus(&ns_sel.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.audio.noise_suppression),
        StoredNoiseSuppression::Standard
    );

    // Enable echo cancellation and change reference to Loopback.
    host.update(cx, |h, cx| {
        let mut audio = h.model.core.settings.audio.clone();
        audio.echo_cancellation = true;
        h.act(Action::SetAudio(audio), cx);
    });
    cx.run_until_parked();
    assert!(!ec_ref_sel.read_with(cx, |s, _| s.model.disabled));

    cx.update(|window, cx| window.focus(&ec_ref_sel.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.audio.echo_reference),
        StoredEchoReference::Loopback
    );

    // Enable attenuation and step amount slider up.
    host.update(cx, |h, cx| {
        let mut audio = h.model.core.settings.audio.clone();
        audio.attenuation.enabled = true;
        h.act(Action::SetAudio(audio), cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.focus(&attn_sl.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(
        (host.read_with(cx, |h, _| h.model.core.settings.audio.attenuation.amount) - 51.0).abs()
            < 1e-4
    );

    // Voice gate threshold slider step right from 15.
    cx.update(|window, cx| window.focus(&gate_sl.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(
        (host.read_with(cx, |h, _| h.model.core.settings.audio.gate_threshold) - 16.0).abs() < 1e-4
    );

    // Cue preview emits PlayCue.
    host.update(cx, |h, cx| {
        h.act(Action::PreviewCue(Cue::SomeoneJoined), cx);
    });
    assert!(host.read_with(cx, |h, _| {
        h.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::PlayCue(Cue::SomeoneJoined)))
    }));

    // Mic test toggle emits SetMicTest(true) then SetMicTest(false).
    host.update(cx, |h, cx| h.act(Action::ToggleMicTest, cx));
    host.update(cx, |h, cx| h.act(Action::ToggleMicTest, cx));
    assert!(host.read_with(cx, |h, _| {
        h.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMicTest(true)))
    }));
    assert!(host.read_with(cx, |h, _| {
        h.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::SetMicTest(false)))
    }));

    // Hi-Fi voice disables the bypassed processing controls.
    host.update(cx, |h, cx| {
        let mut audio = h.model.core.settings.audio.clone();
        audio.profile = StoredProfile::Hifi;
        h.act(Action::SetAudio(audio), cx);
    });
    cx.run_until_parked();
    assert!(ns_sel.read_with(cx, |s, _| s.model.disabled));
    assert!(ec_ref_sel.read_with(cx, |s, _| s.model.disabled));
    assert!(gate_sl.read_with(cx, |s, _| s.model.disabled));

    // Device unavailable + trouble text handled cleanly.
    host.update(cx, |h, cx| {
        let mut audio = h.model.core.settings.audio.clone();
        audio.output_device = "missing-out".into();
        h.act(Action::SetAudio(audio), cx);
        let mut devs = h.model.core.devices.clone();
        devs.output_trouble = Some(DeviceTrouble::UsingDefault {
            chosen: "missing-out".into(),
        });
        h.push_event(ClientEvent::Devices(devs), cx);
    });
    cx.run_until_parked();
    assert!(out_sel.read_with(cx, |s, _| s.model.is_selected_unavailable()));
}

#[gpui::test]
fn older_settings_do_not_move_a_slider_back_that_is_being_dragged(cx: &mut TestAppContext) {
    let (host, view, cx) = open_settings(false, cx);
    cx.simulate_resize(size(px(900.0), px(4000.0)));
    host.update(cx, |h, cx| {
        let mut audio = h.model.core.settings.audio.clone();
        audio.attenuation.enabled = true;
        h.act(Action::SetAudio(audio), cx);
    });
    cx.run_until_parked();
    let sliders = view.read_with(cx, |view, cx| {
        let audio = view.audio_tab.read(cx);
        [
            ("settings-output-volume", audio.output_volume()),
            ("settings-gate", audio.mic_meter().read(cx).gate_slider()),
            ("settings-attn-amount", audio.attenuation_amount()),
        ]
    });
    let come_back = |settings: NativeSettings, cx: &mut VisualTestContext| {
        host.update(cx, |h, cx| {
            h.push_event(ClientEvent::Settings(Arc::new(settings)), cx);
        });
        cx.run_until_parked();
    };
    for (name, slider) in sliders {
        let value = |cx: &VisualTestContext| slider.read_with(cx, |slider, _| slider.value());
        let track = cx.debug_bounds(name).expect(name);
        let at = |part: f32| point(track.left() + track.size.width * part, track.center().y);
        let (left, none) = (MouseButton::Left, Modifiers::default());

        host.update(cx, |h, _| h.held = Some(Vec::new()));
        cx.simulate_mouse_down(at(0.1), left, none);
        cx.run_until_parked();
        for part in [0.3, 0.6] {
            cx.simulate_mouse_move(at(part), Some(left), none);
            cx.run_until_parked();
        }
        let dragged_to = value(cx);
        let mut sent = host.update(cx, |h, _| h.held.take()).unwrap();
        assert!(sent.len() >= 2, "{name} tells while it is dragged");
        let last = sent.pop().unwrap();
        for older in sent {
            come_back(older, cx);
            assert_eq!(value(cx), dragged_to, "{name} went back");
        }
        come_back(last.clone(), cx);
        assert_eq!(value(cx), dragged_to, "{name}");
        cx.simulate_mouse_up(at(0.6), left, none);
        cx.run_until_parked();

        // Changed elsewhere, the setting is taken over again.
        let mut elsewhere = last;
        elsewhere.audio.master_volume = 0.2;
        elsewhere.audio.gate_threshold = 20.0;
        elsewhere.audio.attenuation.amount = 20.0;
        come_back(elsewhere, cx);
        assert_eq!(value(cx), 20.0, "{name}");
    }
}

#[gpui::test]
fn video_tab_controls_emit_set_video_commands(cx: &mut TestAppContext) {
    let (host, view, cx) = open_settings(false, cx);
    host.update(cx, |h, cx| {
        h.act(Action::SelectSettingsTab(SettingsTab::Video), cx);
    });
    cx.run_until_parked();

    let (cam_sel, bitrate_sel) = view.read_with(cx, |v, cx| {
        let video = v.video_tab.read(cx);
        (video.camera_select(), video.bitrate_select())
    });

    // Camera select -> pick USB Webcam (cam-2).
    cx.update(|window, cx| window.focus(&cam_sel.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.video.camera_device.clone()),
        Some("cam-2".to_string())
    );

    // Bitrate select -> move from 10 Mbps to 15 Mbps.
    cx.update(|window, cx| window.focus(&bitrate_sel.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h
            .model
            .core
            .settings
            .video
            .share_max_bitrate_kbps),
        15_000
    );

    // Verify share defaults and software decoding mutations emit SetVideo.
    host.update(cx, |h, cx| {
        let mut video = h.model.core.settings.video.clone();
        video.share_fps = 60;
        video.share_height = 1440;
        video.share_prefer_motion = false;
        video.share_codec = PreferredCodec::Av1;
        video.share_sound = false;
        video.software_only = true;
        h.act(Action::SetVideo(video), cx);
    });
    cx.run_until_parked();
    let stored = host.read_with(cx, |h, _| h.model.core.settings.video.clone());
    assert_eq!(stored.share_fps, 60);
    assert_eq!(stored.share_height, 1440);
    assert!(!stored.share_prefer_motion);
    assert_eq!(stored.share_codec, PreferredCodec::Av1);
    assert!(!stored.share_sound);
    assert!(stored.software_only);
}

#[gpui::test]
fn keys_tab_captures_clears_and_surfaces_warnings(cx: &mut TestAppContext) {
    let (host, view, cx) = open_settings(true, cx);
    host.update(cx, |h, cx| {
        h.act(Action::SelectSettingsTab(SettingsTab::Keys), cx);
    });
    cx.run_until_parked();

    let (mute_cap, talk_cap) = view.read_with(cx, |v, cx| {
        let k = v.keys_tab.read(cx);
        (
            k.capture_entity(KeyAction::Mute),
            k.capture_entity(KeyAction::Talk),
        )
    });

    // Capture Mute combo via simulated keyboard input.
    cx.update(|window, cx| window.focus(&mute_cap.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("enter ctrl-shift-m");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.keys.mute.clone()),
        KeyCombo::parse("Ctrl+Shift+M")
    );

    // Escape cancels capture without overwriting existing key.
    cx.simulate_keystrokes("enter escape");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.keys.mute.clone()),
        KeyCombo::parse("Ctrl+Shift+M")
    );

    // Switch to Push to talk without a talk key -> warning active.
    host.update(cx, |h, cx| {
        let mut audio = h.model.core.settings.audio.clone();
        audio.input_mode = StoredInputMode::PushToTalk;
        h.act(Action::SetAudio(audio), cx);
    });
    cx.run_until_parked();
    assert!(host.read_with(cx, |h, _| h.model.needs_talk_key_warning()));

    // Capture Talk key with Super modifier -> normalized to Meta.
    cx.update(|window, cx| window.focus(&talk_cap.read(cx).focus_handle(cx), cx));
    cx.simulate_keystrokes("enter cmd-k");
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.keys.talk.clone()),
        KeyCombo::parse("Meta+K")
    );
    assert!(!host.read_with(cx, |h, _| h.model.needs_talk_key_warning()));

    // Clear Mute emits ClearKey and removes combo.
    host.update(cx, |h, cx| {
        h.act(Action::ClearKey(KeyAction::Mute), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.keys.mute.clone()),
        None
    );

    // Refused status renders without panicking and keeps the retry path wired.
    host.update(cx, |h, cx| {
        h.push_host(HostChange::Key(KeyAction::Talk, KeyStatus::Refused), cx);
    });
    cx.run_until_parked();
    cx.draw(Default::default(), size(px(1280.0), px(800.0)), |_, _| {
        div().size_full().child(view.clone())
    });
    assert_eq!(
        host.read_with(cx, |h, _| h.model.host.keys.get(&KeyAction::Talk).cloned()),
        Some(KeyStatus::Refused)
    );
}

#[gpui::test]
fn keys_tab_captures_linux_numpad_operators_rejects_unparseable_and_tracks_capturing_key(
    cx: &mut TestAppContext,
) {
    let (host, view, cx) = open_settings(true, cx);
    host.update(cx, |h, cx| {
        h.act(Action::SelectSettingsTab(SettingsTab::Keys), cx);
    });
    cx.run_until_parked();

    let (mute_cap, deafen_cap) = view.read_with(cx, |v, cx| {
        let k = v.keys_tab.read(cx);
        (
            k.capture_entity(KeyAction::Mute),
            k.capture_entity(KeyAction::Deafen),
        )
    });

    let press = |cx: &mut VisualTestContext, key: &str| {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: Modifiers::default(),
                key: key.into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
    };

    // Start capturing Mute -> model.ui.capturing_key tracks it.
    cx.update(|window, cx| window.focus(&mute_cap.read(cx).focus_handle(cx), cx));
    press(cx, "enter");
    assert_eq!(
        host.read_with(cx, |h, _| h.model.ui.capturing_key),
        Some(KeyAction::Mute)
    );

    // An unparseable key is ignored instead of leaving stale unpersisted text in the field.
    press(cx, "!");
    assert!(mute_cap.read_with(cx, |c, _| c.is_capturing()));
    assert_eq!(
        mute_cap.read_with(cx, |c, _| c.combo().map(str::to_string)),
        None
    );
    assert_eq!(
        host.read_with(cx, |h, _| h.model.ui.capturing_key),
        Some(KeyAction::Mute)
    );

    // Wayland/XKB KP_Multiply arrives from GPUI as "multiply" -> saved as nummult.
    press(cx, "multiply");
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.keys.mute.clone()),
        KeyCombo::parse("nummult")
    );
    assert_eq!(host.read_with(cx, |h, _| h.model.ui.capturing_key), None);
    assert_eq!(
        mute_cap.read_with(cx, |c, _| c.combo().map(str::to_string)),
        Some("nummult".to_string())
    );

    // Wayland/XKB KP_Subtract arrives from GPUI as "subtract" -> saved as numsub.
    cx.update(|window, cx| window.focus(&deafen_cap.read(cx).focus_handle(cx), cx));
    press(cx, "enter");
    assert_eq!(
        host.read_with(cx, |h, _| h.model.ui.capturing_key),
        Some(KeyAction::Deafen)
    );
    press(cx, "subtract");
    assert_eq!(
        host.read_with(cx, |h, _| h.model.core.settings.keys.deafen.clone()),
        KeyCombo::parse("numsub")
    );
    assert_eq!(host.read_with(cx, |h, _| h.model.ui.capturing_key), None);

    // Cancelling with Escape clears model.ui.capturing_key too.
    press(cx, "enter");
    assert_eq!(
        host.read_with(cx, |h, _| h.model.ui.capturing_key),
        Some(KeyAction::Deafen)
    );
    press(cx, "escape");
    assert_eq!(host.read_with(cx, |h, _| h.model.ui.capturing_key), None);
    assert!(!deafen_cap.read_with(cx, |c, _| c.is_capturing()));
}

#[gpui::test]
fn a_sound_volume_changed_elsewhere_after_a_drag_shows_on_the_page(cx: &mut TestAppContext) {
    let (host, view, cx) = open_settings(false, cx);
    cx.simulate_resize(size(px(900.0), px(4000.0)));
    host.update(cx, |h, cx| {
        h.act(Action::OpenSettings(SettingsTab::Notifications), cx);
    });
    cx.run_until_parked();
    let slider = view.read_with(cx, |view, cx| {
        view.notifications_tab.read(cx).volume_slider()
    });
    let value = |cx: &VisualTestContext| slider.read_with(cx, |slider, _| slider.value());
    let row = cx.debug_bounds("settings-notification-volume").unwrap();
    let at = |part: f32| point(row.left() + row.size.width * part, row.center().y);
    let (left, none) = (MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_down(at(0.1), left, none);
    cx.run_until_parked();
    cx.simulate_mouse_move(at(0.5), Some(left), none);
    cx.run_until_parked();
    cx.simulate_mouse_up(at(0.5), left, none);
    cx.run_until_parked();
    let dragged_to = value(cx);
    assert!(dragged_to > 20.0, "{dragged_to}");

    host.update(cx, |h, cx| {
        let mut elsewhere = (*h.model.core.settings).clone();
        elsewhere.sounds.volume = 0.1;
        h.push_event(ClientEvent::Settings(Arc::new(elsewhere)), cx);
    });
    cx.run_until_parked();
    assert_eq!(value(cx), 10.0);
}
