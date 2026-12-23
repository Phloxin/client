//! Live audio check against a private PipeWire rig:
//! opens `VoiceAudio` in the background on OS devices, switches output and input devices live,
//! exercises echo-reference, monitor, and push-to-talk controls, and feeds real Opus packets into
//! `Feeder` while driving `AttenuationController` from the output callback's `Report::Talking`.
//!
//! Run only inside the private sound rig (`client/e2e/rig/in-private.sh <rig>`), never against
//! the desktop's PipeWire session.

use std::{
    collections::HashMap,
    ffi::c_int,
    ptr::NonNull,
    time::{Duration, Instant},
};

use opusic_sys as sys;
use pylon_call_core::{
    AttenuationController, AttenuationSettings, Device, EchoReference, InputMode, MicSettings,
    SinkId,
    audio::{MicSetup, open},
};
use pylon_media::ReceivedAudio;
use pylon_voice_audio::{AudioEvent, DeviceLists, DeviceState, Report, Way};

struct OpusTestEncoder(NonNull<sys::OpusEncoder>);

impl OpusTestEncoder {
    fn new(dtx: bool) -> Self {
        let mut error: c_int = 0;
        // SAFETY: libopus allocates encoder state and writes `error`.
        let raw =
            unsafe { sys::opus_encoder_create(48_000, 1, sys::OPUS_APPLICATION_VOIP, &mut error) };
        assert_eq!(error, sys::OPUS_OK, "opus_encoder_create failed: {error}");
        let raw = NonNull::new(raw).expect("non-null opus encoder");
        // SAFETY: valid encoder pointer and integer ctl arguments.
        unsafe {
            sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_BITRATE_REQUEST, 64_000 as c_int);
            sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_INBAND_FEC_REQUEST, 1 as c_int);
            sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_DTX_REQUEST, c_int::from(dtx));
        }
        Self(raw)
    }

    fn encode(&mut self, pcm: &[f32]) -> Vec<u8> {
        let mut out = vec![0u8; 1500];
        // SAFETY: 960 mono samples in, 1500-byte output buffer.
        let len = unsafe {
            sys::opus_encode_float(self.0.as_ptr(), pcm.as_ptr(), 960, out.as_mut_ptr(), 1500)
        };
        assert!(len > 0, "opus_encode_float failed: {len}");
        out.truncate(len as usize);
        out
    }
}

impl Drop for OpusTestEncoder {
    fn drop(&mut self) {
        // SAFETY: created by `opus_encoder_create`, destroyed once.
        unsafe { sys::opus_encoder_destroy(self.0.as_ptr()) };
    }
}

fn tone_frame(hz: f32, amp: f32, frame_idx: usize) -> Vec<f32> {
    (frame_idx * 960..(frame_idx + 1) * 960)
        .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin() * amp)
        .collect()
}

fn make_packet(sink: u64, frame: usize, data: Vec<u8>, arrival: Instant) -> ReceivedAudio {
    ReceivedAudio {
        sink: SinkId(sink),
        seq: frame as u16,
        extended_seq: 1000 + frame as u64,
        timestamp: (frame * 960) as u32,
        marker: false,
        audio_level: None,
        arrival,
        data,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let target_out = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "ear_cli".to_string());
    let target_in = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| "mic_alt".to_string());

    let mut opened = open(
        Some(MicSetup {
            device: "default",
            settings: MicSettings::default(),
            reference: EchoReference::Own,
        }),
        Some("default"),
        1.0,
        HashMap::new(),
    )?;

    let audio = opened.audio;
    let mut feeder = opened.feeder.take().expect("output requested");
    let mut notes = opened.notes;
    let _mic = opened.mic.take();

    // 1. Wait for initial device list and both streams opening on default nodes.
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut saw_list = false;
    let mut input_open: Option<String> = None;
    let mut output_open: Option<String> = None;
    let mut saw_mic_level = false;

    while !(saw_list && input_open.is_some() && output_open.is_some() && saw_mic_level) {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(format!(
                "timed out waiting for initial open (list={saw_list}, in={input_open:?}, out={output_open:?}, level={saw_mic_level})"
            )
            .into());
        }
        if let Ok(Some(ev)) = tokio::time::timeout(rem, notes.recv()).await {
            match ev {
                AudioEvent::DeviceList(list) => {
                    let lists = DeviceLists::from(&list);
                    let in_ids: Vec<&str> = lists.inputs.iter().map(|d| d.id.as_str()).collect();
                    let out_ids: Vec<&str> = lists.outputs.iter().map(|d| d.id.as_str()).collect();
                    println!("device_list inputs={in_ids:?} outputs={out_ids:?}");
                    if out_ids.iter().any(|id| *id == target_out)
                        && in_ids.iter().any(|id| *id == target_in)
                    {
                        saw_list = true;
                    }
                }
                AudioEvent::Device {
                    way: Way::Input,
                    state: DeviceState::Open,
                    id,
                    ..
                } => {
                    println!("initial_input_open id={id:?}");
                    input_open = id.or_else(|| Some("default".into()));
                }
                AudioEvent::Device {
                    way: Way::Output,
                    state: DeviceState::Open,
                    id,
                    ..
                } => {
                    println!("initial_output_open id={id:?}");
                    output_open = id.or_else(|| Some("default".into()));
                }
                AudioEvent::MicLevel(lvl) if !saw_mic_level => {
                    println!(
                        "mic_level_ok level={:.4} in={:.4}",
                        lvl.level, lvl.input_level
                    );
                    saw_mic_level = true;
                }
                _ => {}
            }
        }
    }

    // 2. Live output and input device switching.
    audio.set_output_device(Device::Id(target_out.clone()));
    audio.set_input_device(Device::Id(target_in.clone()));
    let switch_deadline = Instant::now() + Duration::from_secs(6);
    let mut switched_out = false;
    let mut switched_in = false;
    while !(switched_out && switched_in) {
        let rem = switch_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(format!(
                "timed out switching devices (out={switched_out}, in={switched_in})"
            )
            .into());
        }
        if let Ok(Some(ev)) = tokio::time::timeout(rem, notes.recv()).await {
            match ev {
                AudioEvent::Device {
                    way: Way::Output,
                    state: DeviceState::Open,
                    id: Some(id),
                    ..
                } if id == target_out => {
                    println!("switched_output_open id={id}");
                    switched_out = true;
                }
                AudioEvent::Device {
                    way: Way::Input,
                    state: DeviceState::Open,
                    id: Some(id),
                    ..
                } if id == target_in => {
                    println!("switched_input_open id={id}");
                    switched_in = true;
                }
                _ => {}
            }
        }
    }

    // 3. Exercise monitor, echo reference, and push-to-talk controls live.
    audio.set_echo_reference(EchoReference::Loopback);
    audio.set_monitor(true);
    audio.set_input_mode(InputMode::PushToTalk);
    audio.set_ptt_active(true);
    tokio::time::sleep(Duration::from_millis(80)).await;
    audio.set_ptt_active(false);
    audio.set_input_mode(InputMode::VoiceActivity);
    audio.set_monitor(false);
    audio.set_echo_reference(EchoReference::Own);
    println!("controls_ok echo_ref=toggled monitor=toggled ptt=toggled");

    // 4. Feed real Opus audio into Feeder (stream audio sink 2 = 440 Hz, remote mic sink 1 = 600 Hz
    //    during window B) and drive AttenuationController from the real PipeWire output callback.
    let mut stream_enc = OpusTestEncoder::new(false);
    let mut mic_enc = OpusTestEncoder::new(true);
    feeder.add_with(1, 101, 1.0, false)?;
    feeder.add_stream_audio(2, 202, 1.0, false)?;

    let mut atten = AttenuationController::new(AttenuationSettings {
        enabled: true,
        amount: 80.0,
        others: true,
        self_speaking: false,
    });

    let t0 = Instant::now();
    let total_frames = 250usize; // 5.0 s at 20 ms/frame
    // Window A: 0..60 (0.0..1.2 s) stream only (unducked)
    // Window B: 60..120 (1.2..2.4 s) remote peer 101 talks (ducks to 0.04)
    // Window C: 120..250 (2.4..5.0 s) remote peer 101 silent (800 ms hold + 350 ms release -> 1.0)
    let mut saw_talking_on = false;
    let mut saw_talking_off = false;
    let mut saw_ducked = false;
    let mut saw_released = false;
    let mut min_bus_gain = 1.0f32;
    let mut last_bus_gain = 1.0f32;

    for frame in 0..total_frames {
        let due = t0 + Duration::from_millis((frame as u64) * 20);
        let now = Instant::now();
        if due > now {
            tokio::time::sleep(due - now).await;
        }
        let now = Instant::now();

        let stream_pkt = stream_enc.encode(&tone_frame(440.0, 0.35, frame));
        feeder.packet(&make_packet(2, frame, stream_pkt, now));

        let mic_pcm = if (60..120).contains(&frame) {
            tone_frame(600.0, 0.35, frame)
        } else {
            vec![0.0; 960]
        };
        let mic_pkt = mic_enc.encode(&mic_pcm);
        // Send during speech and first silence frames so the talking detector observes speech stop.
        if (60..135).contains(&frame) || frame < 10 {
            feeder.packet(&make_packet(1, frame, mic_pkt, now));
        }

        for report in feeder.collect() {
            if let Report::Talking { sender, talking } = report
                && sender == 101
            {
                let elapsed_ms = now.duration_since(t0).as_millis();
                println!("report_talking t_ms={elapsed_ms} sender={sender} talking={talking}");
                if talking {
                    saw_talking_on = true;
                } else if saw_talking_on {
                    saw_talking_off = true;
                }
                if let Some(ramp) = atten.set_remote_talking(sender, talking, now) {
                    println!(
                        "bus_ramp t_ms={elapsed_ms} gain={:.4} ramp_ms={}",
                        ramp.gain,
                        ramp.ramp.as_millis()
                    );
                    feeder.set_stream_bus(ramp.gain, ramp.ramp);
                    min_bus_gain = min_bus_gain.min(ramp.gain);
                    last_bus_gain = ramp.gain;
                    if ramp.gain < 0.1 {
                        saw_ducked = true;
                    }
                }
            }
        }
        if let Some(ramp) = atten.poll(now) {
            let elapsed_ms = now.duration_since(t0).as_millis();
            println!(
                "bus_ramp_poll t_ms={elapsed_ms} gain={:.4} ramp_ms={}",
                ramp.gain,
                ramp.ramp.as_millis()
            );
            feeder.set_stream_bus(ramp.gain, ramp.ramp);
            last_bus_gain = ramp.gain;
            if saw_ducked && ramp.gain >= 0.99 {
                saw_released = true;
            }
        }
    }

    drop(audio);

    println!(
        "summary talking_on={saw_talking_on} talking_off={saw_talking_off} ducked={saw_ducked} released={saw_released} min_gain={min_bus_gain:.4} final_gain={last_bus_gain:.4}"
    );
    if !(saw_talking_on && saw_talking_off && saw_ducked && saw_released) {
        return Err("attenuation cycle did not complete end-to-end".into());
    }
    Ok(())
}
