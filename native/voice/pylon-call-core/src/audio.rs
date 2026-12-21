// The headless client's side of the devices: pylon-voice-audio opened as the arguments ask, its
// events split into the speaking wake-ups the session acts on and the JSON lines it prints, and
// the `devices` command.

use std::{collections::HashMap, process::ExitCode, time::Duration};

use audio_capture_core::{DeviceInfo, DeviceList, list_devices, watch_devices};
use pylon_media::audio::PcmAudioSource;
use pylon_voice_audio::{
    AudioConfig, AudioEvent, ChainReport, Device, EchoReference, Feeder, LoopbackNote, MicConfig,
    PlayoutConfig, ReopenNote, ReopenState, Settings, Speaking, StageState, StageStates,
    StreamEvent, StreamFigures, VoiceAudio, Way,
};
use pylon_voice_capture::db_of_level;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tracing::warn;

use crate::{args::Devices, emit};

/// The microphone to capture and how to process it.
pub struct MicSetup<'a> {
    /// A device id, or "default".
    pub device: &'a str,
    pub settings: Settings,
    pub reference: EchoReference,
}

/// The devices of a run, and what the session takes from them.
pub struct Opened {
    pub audio: VoiceAudio,
    /// The playback's network end, with a speaker.
    pub feeder: Option<Feeder>,
    /// The device events to print.
    pub notes: UnboundedReceiver<AudioEvent>,
    /// The captured microphone: the source a microphone session encodes, the chain's speaking
    /// state, and a wake-up on each change of it.
    pub mic: Option<(PcmAudioSource, Speaking, UnboundedReceiver<bool>)>,
}

/// Opens the output on `speaker` and the microphone on `mic` (device ids, or "default"), either
/// or both, the microphone with its processing, fed the far end when there is an output. A device
/// named by id that goes is waited for (no default stands in). An error is a device that cannot
/// be opened.
pub fn open(
    mic: Option<MicSetup>,
    speaker: Option<&str>,
    volume: f32,
    gains: HashMap<u64, f32>,
) -> Result<Opened, String> {
    let input = mic.map(|setup| {
        let mut settings = setup.settings;
        // The canceller's reference: there is none without an output.
        if settings.stages().echo_cancellation && speaker.is_none() {
            warn!("echo cancellation needs --speaker for its reference: the canceller is off");
            settings.echo_cancellation = false;
        }
        MicConfig {
            device: Device::parse(setup.device),
            settings,
            reference: setup.reference,
            muted: false,
        }
    });
    let has_mic = input.is_some();
    let mic_device = input.as_ref().map(|mic| mic.device.to_string());
    let (audio, feeder, events) = VoiceAudio::open(AudioConfig {
        input,
        output: Device::parse(speaker.unwrap_or("default")),
        open_output: speaker.is_some(),
        playout: PlayoutConfig::default(),
        volume,
        gains,
        fallback_to_default: false,
    })?;
    // A device that did not open at the start ends the run before it joins.
    if has_mic && audio.input_device().is_none() {
        return Err(format!(
            "the microphone {} did not open",
            mic_device.as_deref().unwrap_or("default")
        ));
    }
    if speaker.is_some() && !audio.output_open() {
        return Err(format!(
            "the speaker {} did not open",
            speaker.unwrap_or("default")
        ));
    }
    let (notes_tx, notes) = unbounded_channel();
    let (speaking_tx, speaking) = unbounded_channel();
    std::thread::Builder::new()
        .name("pylon-voice-cli devices".into())
        .spawn(move || {
            let mut sound = false;
            while let Ok(event) = events.recv() {
                let sent = match event {
                    // The session reads the state itself; it is woken for a change of it.
                    AudioEvent::MicSpeaking { sound: now, .. } => {
                        if now == std::mem::replace(&mut sound, now) {
                            continue;
                        }
                        speaking_tx.send(now).is_ok()
                    }
                    // The session prints nothing for these.
                    AudioEvent::MicLevel(_) | AudioEvent::Device { .. } => continue,
                    event => notes_tx.send(event).is_ok(),
                };
                if !sent {
                    break;
                }
            }
        })
        .map_err(|error| format!("device thread: {error}"))?;
    let mic = if has_mic {
        // The microphone session here always encodes speech, mono.
        let source = audio.encoder_source(1)?;
        let state = audio.speaking().ok_or("no microphone chain")?;
        Some((source, state, speaking))
    } else {
        None
    };
    Ok(Opened {
        feeder: speaker.is_some().then_some(feeder),
        audio,
        notes,
        mic,
    })
}

// ─── Lines ───────────────────────────────────────────────────────

fn stream_event_line(way: Way, event: &StreamEvent) -> Value {
    let (state, device_id) = match event {
        StreamEvent::Opened { device_id } => ("opened", Some(device_id.clone())),
        StreamEvent::DefaultChanged { device_id } => ("default_changed", Some(device_id.clone())),
        // A stream on the default waits for one.
        StreamEvent::NoDevice => ("no_device", None),
        // A stream on one device has ended with it, and is opened again once it is back.
        StreamEvent::DeviceLost { device_id } => ("device_lost", Some(device_id.clone())),
        // Opened again with backoff: a failure is often a device going (PipeWire may drop the
        // stream before it tells of the device), and a call never ends for a device.
        StreamEvent::Failed(_) => ("failed", None),
    };
    let mut line = json!({
        "event": "device",
        "direction": way.as_str(),
        "state": state,
        "device_id": device_id,
    });
    if let StreamEvent::Failed(message) = event {
        line["error"] = json!(message);
    }
    line
}

fn device_list_line(list: &DeviceList) -> Value {
    let ids = |devices: &[DeviceInfo]| devices.iter().map(|d| d.id.clone()).collect::<Vec<_>>();
    json!({
        "event": "device_list",
        "inputs": ids(&list.inputs),
        "outputs": ids(&list.outputs),
        "default_input": list.default_input().map(|d| d.id.clone()),
        "default_output": list.default_output().map(|d| d.id.clone()),
    })
}

fn reopen_line(note: &ReopenNote) -> Value {
    let state = match &note.state {
        ReopenState::Down => "down",
        ReopenState::Unstable { .. } => "unstable",
        ReopenState::WaitingForDevice { .. } => "waiting_for_device",
        ReopenState::Retrying => "retrying",
        ReopenState::Reopened { .. } => "reopened",
    };
    let mut line = json!({
        "event": "device_reopen",
        "direction": note.way.as_str(),
        "device": note.device.to_string(),
        "state": state,
    });
    if let Some(reason) = &note.reason {
        line["reason"] = json!(reason);
        line["attempts"] = json!(note.attempts);
    }
    if let Some(error) = &note.error {
        line["error"] = json!(error);
    }
    match &note.state {
        ReopenState::Down | ReopenState::Unstable { .. } => {
            if let ReopenState::Unstable { ran_ms } = note.state {
                line["ran_ms"] = json!(ran_ms);
            }
            // What going without the stream means.
            match note.way {
                Way::Input => line["microphone"] = json!("sending_nothing"),
                Way::Output => line["playout"] = json!("discarded"),
                _ => {}
            }
        }
        ReopenState::WaitingForDevice { unlisted: true } => line["unlisted"] = json!(true),
        ReopenState::Reopened {
            device_id,
            down_ms,
            stable,
        } => {
            line["device_id"] = json!(device_id);
            line["down_ms"] = json!(down_ms);
            line["attempts"] = json!(note.attempts);
            if *stable {
                line["stable"] = json!(true);
            }
        }
        _ => {}
    }
    line
}

fn echo_reference_line(note: &LoopbackNote) -> Value {
    match note {
        LoopbackNote::Reopened {
            device_id,
            previous,
        } => json!({
            "event": "echo_reference", "state": "reopened",
            "device_id": device_id, "previous_device_id": previous,
        }),
        LoopbackNote::ReopenFailed {
            device_id,
            previous,
            error,
        } => json!({
            "event": "echo_reference", "state": "reopen_failed",
            "device_id": device_id, "previous_device_id": previous, "error": error,
        }),
        LoopbackNote::Closed { previous } => json!({
            "event": "echo_reference", "state": "closed",
            "device_id": Value::Null, "previous_device_id": previous,
        }),
    }
}

/// One second's figures of a device stream.
pub fn stream_line(figures: &StreamFigures) -> Value {
    let info = &figures.info;
    let mut line = json!({
        "event": "device_stats",
        "direction": figures.way.as_str(),
        "device_id": info.device_id,
        "os_period_frames": info.os_period_frames,
        "os_period_ms": info.os_period_frames.map(|frames| f64::from(frames) / 48.0),
        "latency_ms": info.latency.map(|latency| latency.as_secs_f64() * 1000.0),
        "realtime": info.realtime,
        "xruns": info.xruns,
        "ended": info.ended,
    });
    if let Some(raw) = &figures.raw {
        line["blocks_pushed"] = json!(raw.pushed);
        line["blocks_dropped_full"] = json!(raw.dropped_full);
        line["blocks_refused"] = json!(raw.refused);
        line["reopens"] = json!(figures.reopens);
    }
    if let Some(encoder) = &figures.encoder {
        line["encoder_blocks_pushed"] = json!(encoder.pushed);
        line["encoder_blocks_dropped_full"] = json!(encoder.dropped_full);
        line["encoder_blocks_dropped_idle"] = json!(encoder.dropped_idle);
    }
    line
}

fn state_name(state: StageState) -> &'static str {
    match state {
        StageState::Off => "off",
        StageState::Starting => "starting",
        StageState::On => "on",
        StageState::Stopping => "stopping",
    }
}

/// The figure the Electron app shows beside "dB" for a stored gate threshold: the level less 50,
/// rounded as JavaScript's Math.round rounds (VolumeGateMeter). It is not dBFS: the meter's 0 to
/// 100 spans -60 to -5 dBFS, so a stored 35 shows as -15 and is -40.75 dBFS.
pub fn app_gate_figure(level: f32) -> f64 {
    (f64::from(level) - 50.0 + 0.5).floor()
}

fn round_2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

/// The chain's second as a line.
pub fn chain_line(report: &ChainReport, reference: EchoReference) -> Value {
    let stage = |f: fn(&StageStates) -> StageState| report.stages.map(|s| state_name(f(&s)));
    let round = |v: f32| (f64::from(v) * 10.0).round() / 10.0;
    let r = report;
    let mut line = json!({
        "event": "mic_chain",
        "echo_cancellation": stage(|s| s.echo_cancellation),
        "noise_suppression": stage(|s| s.noise_suppression),
        "gain_control": stage(|s| s.gain_control),
        "gate": stage(|s| s.gate),
        // The threshold three ways: as the app stores it (and as --gate-threshold takes it),
        // as the app shows it beside "dB" (not dBFS), and in dBFS.
        "gate_threshold_level": round(r.gate_threshold),
        "gate_threshold_app_figure": app_gate_figure(r.gate_threshold),
        "gate_threshold_dbfs": round_2(db_of_level(f64::from(r.gate_threshold)) as f32),
        "echo_reference": match reference { EchoReference::Own => "own", EchoReference::Loopback => "loopback" },
        "gate_open": r.gate_open,
        "gate_open_ms": r.gate_open_blocks * 10,
        "speaking": r.sound,
        "talking": r.talking,
        "input_dbfs": r.input_dbfs.is_finite().then(|| round(r.input_dbfs)),
        "output_dbfs": r.output_dbfs.is_finite().then(|| round(r.output_dbfs)),
        "input_level": round(r.input_level),
        "gate_input_level": round(r.level),
        "output_level": round(r.output_level),
        "output_level_dbfs": round(r.output_level_dbfs),
        "voice_probability": r.voice_probability.map(round_2),
        "erl_db": r.erl_db.map(round),
        "erle_db": r.erle_db.map(round),
        "reported_delay_ms": r.reported_delay_ms,
        "reported_delay_min_ms": r.reported_delay_min_ms,
        "reported_delay_max_ms": r.reported_delay_max_ms,
        "estimated_delay_ms": r.estimated_delay_ms,
        "drift_ppm": r.drift_ppm.map(round),
        "reference_slips": r.reference.slips,
        "reference_pushed": r.reference.pushed,
        "reference_fed": r.reference.fed,
        "reference_queued": r.reference_queued,
        "reference_dropped_ring_full": r.reference_ring_drops,
        "reference_dropped_queue_full": r.reference.dropped_full,
        "reference_dropped_late": r.reference.late,
        "reference_starved_blocks": r.reference.starved,
        "reference_discarded": r.reference.discarded,
        "reference_restarts": r.reference.restarts,
        "reference_dropped_restart": r.reference.dropped_restart,
        "capture_dropped": r.capture_dropped,
        "process_mean_us": round(r.process_mean_us),
        "process_max_us": round(r.process_max_us),
    });
    // Set apart: one object literal this long is past what the macro expands.
    line["standard_noise_suppression"] = json!(stage(|s| s.standard_noise_suppression));
    line["blocks_sent"] = json!(r.blocks_sent);
    line["blocks_held"] = json!(r.blocks_held);
    let counts = &r.counts;
    for (key, value) in [
        ("input_non_finite_samples", counts.input_non_finite),
        ("reference_non_finite_samples", counts.reference_non_finite),
        ("output_non_finite_samples", counts.output_non_finite),
        ("echo_cancellation_failed_blocks", counts.echo_failures),
        ("noise_suppression_failed_blocks", counts.noise_failures),
        (
            "standard_noise_suppression_failed_blocks",
            counts.standard_noise_failures,
        ),
        ("gain_control_failed_blocks", counts.gain_control_failures),
    ] {
        line[key] = json!(value);
    }
    line
}

/// The JSON line of a device event, if it has one. None of them ends the session: a stream that
/// lost its device or failed is opened again once it can be.
pub fn event_line(event: &AudioEvent, reference: EchoReference) -> Option<Value> {
    Some(match event {
        AudioEvent::Stream { way, event, .. } => stream_event_line(*way, event),
        AudioEvent::DeviceList(list) => device_list_line(list),
        AudioEvent::Reopen(note) => reopen_line(note),
        AudioEvent::EchoReference(note) => echo_reference_line(note),
        AudioEvent::Figures(figures) => stream_line(figures),
        AudioEvent::Chain(report) => chain_line(report, reference),
        AudioEvent::MicLevel(_) | AudioEvent::MicSpeaking { .. } | AudioEvent::Device { .. } => {
            return None;
        }
    })
}

// ─── `devices` ───────────────────────────────────────────────────

fn device_line(event: &str, device: &DeviceInfo) -> Value {
    json!({
        "event": event,
        "direction": match device.direction {
            audio_capture_core::Direction::Input => "input",
            audio_capture_core::Direction::Output => "output",
        },
        "id": device.id,
        "name": device.name,
        "default": device.is_default,
        "default_communications": device.is_default_communications,
        "sample_rate": device.sample_rate,
        "channels": device.channels,
        "engine_periods": device.engine_periods.map(|p| json!({
            "default": p.default, "fundamental": p.fundamental, "min": p.min, "max": p.max, "rate": p.rate,
        })),
    })
}

/// Every device of `list`, inputs first.
pub fn list_lines(list: &DeviceList) -> Vec<Value> {
    list.inputs
        .iter()
        .chain(&list.outputs)
        .map(|device| device_line("device", device))
        .collect()
}

/// What changed from `before` to `after`: devices added, removed, and changed (a default mark,
/// a name, a format).
pub fn change_lines(before: &DeviceList, after: &DeviceList) -> Vec<Value> {
    let index = |list: &DeviceList| -> HashMap<(String, bool), DeviceInfo> {
        list.inputs
            .iter()
            .map(|d| ((d.id.clone(), true), d.clone()))
            .chain(
                list.outputs
                    .iter()
                    .map(|d| ((d.id.clone(), false), d.clone())),
            )
            .collect()
    };
    let (was, now) = (index(before), index(after));
    let mut lines = Vec::new();
    for device in after.inputs.iter().chain(&after.outputs) {
        let key = (
            device.id.clone(),
            device.direction == audio_capture_core::Direction::Input,
        );
        match was.get(&key) {
            None => lines.push(device_line("device_added", device)),
            Some(old) if old != device => lines.push(device_line("device_changed", device)),
            Some(_) => {}
        }
    }
    for device in before.inputs.iter().chain(&before.outputs) {
        let key = (
            device.id.clone(),
            device.direction == audio_capture_core::Direction::Input,
        );
        if !now.contains_key(&key) {
            lines.push(device_line("device_removed", device));
        }
    }
    lines
}

/// `devices`: prints the list, and with `--watch` each change until Ctrl-C or `--for`.
pub fn devices(args: Devices) -> ExitCode {
    let list = match list_devices() {
        Ok(list) => list,
        Err(error) => {
            tracing::error!("the devices cannot be listed: {error}");
            return ExitCode::FAILURE;
        }
    };
    for line in list_lines(&list) {
        emit(line);
    }
    if !args.watch {
        return ExitCode::SUCCESS;
    }
    let mut last = list;
    let watch = watch_devices(move |list| {
        for line in change_lines(&last, &list) {
            emit(line);
        }
        last = list;
    });
    let mut watch = match watch {
        Ok(watch) => watch,
        Err(error) => {
            tracing::error!("the devices cannot be watched: {error}");
            return ExitCode::FAILURE;
        }
    };
    emit(json!({ "event": "watching" }));
    match args.stay {
        Some(stay) => std::thread::sleep(stay),
        None => loop {
            std::thread::sleep(Duration::from_secs(3600));
        },
    }
    watch.stop();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use audio_capture_core::{Direction, StreamInfo};
    use pylon_voice_audio::RawCounts;

    use super::*;

    fn device(id: &str, direction: Direction, default: bool) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: format!("{id} name"),
            direction,
            is_default: default,
            is_default_communications: default,
            sample_rate: Some(48_000),
            channels: Some(2),
            engine_periods: None,
        }
    }

    #[test]
    fn a_device_change_is_a_line_for_each_device_added_removed_or_changed() {
        let before = DeviceList {
            inputs: vec![device("mic", Direction::Input, true)],
            outputs: vec![
                device("speakers", Direction::Output, true),
                device("hdmi", Direction::Output, false),
            ],
        };
        let after = DeviceList {
            inputs: vec![
                device("mic", Direction::Input, true),
                device("usb-mic", Direction::Input, false),
            ],
            outputs: vec![
                device("speakers", Direction::Output, false),
                device("headset", Direction::Output, true),
            ],
        };
        let lines = change_lines(&before, &after);
        let summary: Vec<(String, String, bool)> = lines
            .iter()
            .map(|l| {
                (
                    l["event"].as_str().unwrap().to_owned(),
                    l["id"].as_str().unwrap().to_owned(),
                    l["default"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("device_added".into(), "usb-mic".into(), false),
                ("device_changed".into(), "speakers".into(), false),
                ("device_added".into(), "headset".into(), true),
                ("device_removed".into(), "hdmi".into(), false),
            ]
        );
        assert!(change_lines(&after, &after).is_empty());
        let listed = list_lines(&before);
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0]["direction"], "input");
        assert_eq!(listed[1]["direction"], "output");
        assert_eq!(listed[0]["sample_rate"], 48_000);
    }

    #[test]
    fn a_lost_missing_or_failed_device_is_said_in_a_line() {
        let stream = |way, event| AudioEvent::Stream {
            way,
            event,
            name: None,
        };
        let line = |event: &AudioEvent| event_line(event, EchoReference::Own).unwrap();
        let lost = line(&stream(
            Way::Output,
            StreamEvent::DeviceLost {
                device_id: "hdmi".into(),
            },
        ));
        assert_eq!(lost["state"], "device_lost");
        assert_eq!(lost["direction"], "output");
        assert_eq!(lost["device_id"], "hdmi");
        assert_eq!(
            line(&stream(Way::Input, StreamEvent::NoDevice))["state"],
            "no_device"
        );
        let moved = line(&stream(
            Way::Input,
            StreamEvent::DefaultChanged {
                device_id: "usb".into(),
            },
        ));
        assert_eq!(moved["state"], "default_changed");
        // A failure is often a device going: the stream is opened again, the call goes on.
        let failed = line(&stream(Way::Input, StreamEvent::Failed("gone".into())));
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["error"], "gone");
        let list = DeviceList {
            inputs: vec![device("mic", Direction::Input, true)],
            outputs: vec![],
        };
        let listed = line(&AudioEvent::DeviceList(list));
        assert_eq!(listed["event"], "device_list");
        assert_eq!(listed["inputs"], json!(["mic"]));
        assert_eq!(listed["default_input"], "mic");
        assert_eq!(listed["default_output"], Value::Null);
        // A reopen says what going without the stream means.
        let down = line(&AudioEvent::Reopen(ReopenNote {
            way: Way::Input,
            device: Device::Id("usb-mic".into()),
            state: ReopenState::Down,
            reason: Some("device usb-mic lost".into()),
            attempts: 0,
            error: None,
        }));
        assert_eq!(
            (down["event"].as_str(), down["state"].as_str()),
            (Some("device_reopen"), Some("down"))
        );
        assert_eq!(down["microphone"], "sending_nothing");
        assert_eq!(down["reason"], "device usb-mic lost");
        let speaking = AudioEvent::MicSpeaking {
            sound: true,
            talking: false,
        };
        assert!(event_line(&speaking, EchoReference::Own).is_none());
    }

    #[test]
    fn a_streams_line_carries_its_period_latency_xruns_and_the_capture_s_drops() {
        let info = StreamInfo {
            device_id: Some("mic".into()),
            os_period_frames: Some(256),
            latency: Some(Duration::from_millis(16)),
            realtime: Some(true),
            xruns: 2,
            ended: false,
        };
        let line = stream_line(&StreamFigures {
            way: Way::Input,
            info,
            raw: Some(RawCounts::default()),
            encoder: None,
            reopens: 1,
        });
        assert_eq!(line["os_period_frames"], 256);
        assert!((line["os_period_ms"].as_f64().unwrap() - 5.333).abs() < 0.01);
        assert_eq!(line["latency_ms"], 16.0);
        assert_eq!(line["realtime"], true);
        assert_eq!(line["xruns"], 2);
        assert_eq!(line["blocks_dropped_full"], 0);
        assert_eq!(line["reopens"], 1);
        let line = stream_line(&StreamFigures {
            way: Way::Output,
            info: StreamInfo::default(),
            raw: None,
            encoder: None,
            reopens: 0,
        });
        assert_eq!(line["latency_ms"], Value::Null);
        assert_eq!(line.get("blocks_pushed"), None);
    }

    #[test]
    fn the_apps_gate_figure_is_the_stored_level_less_50_rounded_as_javascript_rounds() {
        for (stored, shown) in [
            (35.0, -15.0),
            (15.0, -35.0),
            (0.0, -50.0),
            (100.0, 50.0),
            (50.5, 1.0),
            (49.5, 0.0),
            (49.4, -1.0),
        ] {
            assert_eq!(app_gate_figure(stored), shown, "{stored}");
        }
    }

    #[test]
    fn the_chain_line_names_its_stages_and_the_threshold_three_ways() {
        let report = ChainReport {
            stages: Some(StageStates {
                echo_cancellation: StageState::On,
                noise_suppression: StageState::Off,
                standard_noise_suppression: StageState::Off,
                gain_control: StageState::Off,
                gate: StageState::Off,
            }),
            blocks: 100,
            gate_threshold: 15.0,
            input_dbfs: f32::NEG_INFINITY,
            ..ChainReport::default()
        };
        let line = chain_line(&report, EchoReference::Own);
        assert_eq!(line["echo_cancellation"], "on");
        assert_eq!(line["noise_suppression"], "off");
        assert_eq!(line["echo_reference"], "own");
        assert_eq!(line["input_dbfs"], Value::Null);
        assert_eq!(line["echo_cancellation_failed_blocks"], 0);
        // The default threshold, 15: shown as -35 beside "dB" in the app, -51.75 dBFS.
        assert_eq!(line["gate_threshold_level"], 15.0);
        assert_eq!(line["gate_threshold_app_figure"], -35.0);
        assert_eq!(line["gate_threshold_dbfs"], -51.75);
    }
}
