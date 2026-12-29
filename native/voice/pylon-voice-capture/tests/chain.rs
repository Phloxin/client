// The rest of the chain on generated signals: noise suppression and gain control hold their
// figures (well under what they measured when written, in the comments), the gate and the speaking
// decisions follow the Electron client's rules, stages switch without a click, and the reference
// is queued, fed, dropped and thrown away as it should be.

mod common;

use std::time::{Duration, Instant};

use common::*;
use pylon_voice_capture::{BLOCK, MicChain, Settings, StageState};

/// RNNoise's delay.
const NS_LAG: usize = 480;

fn process_alone(
    chain: &mut MicChain,
    mic: &[f32],
) -> (Vec<f32>, Vec<pylon_voice_capture::BlockFacts>) {
    let base = Instant::now();
    let mut out = vec![0.0f32; mic.len()];
    let mut facts = Vec::new();
    for b in 0..mic.len() / BLOCK {
        let r = b * BLOCK..(b + 1) * BLOCK;
        let mut block = [0.0f32; BLOCK];
        block.copy_from_slice(&mic[r.clone()]);
        facts.push(chain.process(&mut block, base + Duration::from_millis(10 * b as u64)));
        out[r].copy_from_slice(&block);
    }
    (out, facts)
}

/// Mean power over frames where the clean voice is more than 40 dB under its loudest: the
/// noise as it is in the pauses, output over input, dB.
fn pause_attenuation(clean: &[f32], mic: &[f32], out: &[f32], lag: usize) -> f64 {
    let f = 2400;
    let cmax = clean.chunks(f).map(power).fold(0.0, f64::max);
    let (mut pi, mut po) = (0.0, 0.0);
    for k in 2..clean.len() / f - 1 {
        let r = k * f..(k + 1) * f;
        if power(&clean[r.clone()]) > cmax * 1e-4 {
            continue;
        }
        pi += power(&mic[r.clone()]);
        po += power(&out[r.start + lag..r.end + lag]);
    }
    db(pi) - db(po)
}

#[test]
fn rnnoise_takes_a_fan_down_in_the_pauses_and_leaves_the_voice() {
    let voice = voice(12.0, 190.0, 31);
    let noise = fan(12.0, -36.0, 41);
    let mut mic = voice.clone();
    add(&mut mic, &noise);
    let mut chain = MicChain::new(only(false, true, false));
    let (out, facts) = process_alone(&mut chain, &mic);
    let pauses = pause_attenuation(&voice, &mic, &out, NS_LAG);
    let kept = near_kept_db(&voice, &noise, &out, NS_LAG, 1.0, 11.5);
    eprintln!("fan at 10 dB SNR: {pauses:.1} dB down in the pauses, voice {kept:.1} dB");
    // Measured: 29.2 dB down in the pauses (the spike measured 29.2 on recorded speech), the
    // voice at −2.8 dB (0.2 to 0.5 dB on recorded speech: RNNoise trusts these generated voices
    // a little less).
    assert!(pauses >= 12.0, "{pauses:.1} dB in the pauses");
    assert!(kept >= -5.0, "voice {kept:.1} dB");
    assert!(
        facts
            .iter()
            .all(|f| f.voice_probability.is_some() && f.echo.is_none())
    );
}

#[test]
fn gain_control_lifts_quiet_speech_and_never_clips() {
    let mut quiet = voice(20.0, 120.0, 51);
    scale_to_active(&mut quiet, -40.0);
    add(&mut quiet, &fan(20.0, -70.0, 52));
    let mut chain = MicChain::new(only(false, false, true));
    let (out, _) = process_alone(&mut chain, &quiet);
    let late_in = active_level_db(&quiet[10 * 48_000..]);
    let late_out = active_level_db(&out[10 * 48_000..]);
    eprintln!("quiet: {late_in:.1} dBFS in, {late_out:.1} dBFS out after 10 s");
    // Measured: −40.0 in, −25.3 out.
    assert!(late_out - late_in >= 8.0, "{late_in:.1} → {late_out:.1}");

    let mut loud = voice(10.0, 120.0, 53);
    scale_to_active(&mut loud, -10.0);
    let clipped: Vec<f32> = loud.iter().map(|v| v.clamp(-1.0, 1.0)).collect();
    let mut chain = MicChain::new(only(false, false, true));
    let (out, _) = process_alone(&mut chain, &clipped);
    let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let change = active_level_db(&out[5 * 48_000..]) - active_level_db(&clipped[5 * 48_000..]);
    eprintln!("loud: peak out {peak:.3}, level change {change:.1} dB");
    assert!(peak <= 1.0, "peak {peak}");
    assert!(
        change > -3.0,
        "AGC2 does not turn loud speech down: {change:.1} dB"
    );
}

/// One second of a 500 Hz tone at −30 dBFS, then a second of the microphone's own hiss.
fn bursts(seconds: usize) -> Vec<f32> {
    let mut x = white(seconds as f64, -90.0, 61);
    for s in (0..seconds).step_by(2) {
        for (i, v) in x.iter_mut().enumerate().skip(s * 48_000).take(48_000) {
            *v += (0.0447 * (2.0 * std::f64::consts::PI * 500.0 * i as f64 / FS).sin()) as f32;
        }
    }
    x
}

#[test]
fn the_gate_opens_at_the_first_tick_of_a_word_and_shuts_after_the_level_falls_and_200_ms() {
    let mic = bursts(6);
    let mut chain = MicChain::new(Settings {
        gate: true,
        ..only(false, false, false)
    });
    let (out, facts) = process_alone(&mut chain, &mic);
    // Opens within the first tick of the tone and its 30 ms ramp.
    let opened = facts.iter().position(|f| f.gate_open).unwrap();
    assert!(opened <= 4, "opened at block {opened}");
    // Through the tone, unchanged.
    let mid = 500 * 48..900 * 48;
    assert!((db(power(&out[mid.clone()])) - db(power(&mic[mid]))).abs() < 0.01);
    // The level reaches the threshold again about 230 ms after the tone stops (the 180 ms
    // release from −30 dBFS down to −51.75), the hold adds 200 ms, the ramp 30 ms.
    let closed = facts[100..].iter().position(|f| !f.gate_open).unwrap() + 100;
    let closed_ms = (closed - 100) * 10;
    eprintln!("gate closed {closed_ms} ms after the tone");
    // Measured: 400 ms.
    assert!(
        (360..=520).contains(&closed_ms),
        "closed {closed_ms} ms after the tone"
    );
    let shut = (closed + 4) * BLOCK..2000 * 48;
    assert!(
        out[shut].iter().all(|&v| v == 0.0),
        "nothing passes while shut"
    );
    // Every burst opens it again.
    assert!(
        facts[200..210].iter().any(|f| f.gate_open) && facts[400..410].iter().any(|f| f.gate_open)
    );
}

#[test]
fn the_ring_stays_lit_on_steady_noise_that_is_sent_and_dark_when_the_gate_holds_it_back() {
    // −60 dBFS of hiss is over the ring's −68 and under the gate's −51.75.
    let hiss = white(3.0, -60.0, 71);
    let mut open = MicChain::new(only(false, false, false));
    let (_, facts) = process_alone(&mut open, &hiss);
    assert!(
        facts[20..].iter().all(|f| f.sound),
        "sent noise lights the ring"
    );
    assert!(
        facts[20..].iter().all(|f| !f.talking),
        "noise is not talking"
    );
    let mut gated = MicChain::new(Settings {
        gate: true,
        ..only(false, false, false)
    });
    let (_, facts) = process_alone(&mut gated, &hiss);
    assert!(facts.iter().all(|f| !f.sound && !f.gate_open));
    // A voice over it is talking and lights the ring through the open gate.
    let mut talk = voice(4.0, 150.0, 72);
    add(&mut talk, &white(4.0, -60.0, 73));
    let mut chain = MicChain::new(Settings {
        gate: true,
        ..only(false, false, false)
    });
    let (_, facts) = process_alone(&mut chain, &talk);
    assert!(facts.iter().any(|f| f.talking) && facts.iter().any(|f| f.sound && f.gate_open));
}

#[test]
fn switching_any_stage_or_the_gain_mid_tone_makes_no_click() {
    // A switch crossfades two copies of the sound a stage's delay apart: RNNoise's 10 ms puts
    // them in phase at 200 Hz and in anti-phase at 150, 250 and 350 Hz, the canceller's 12 ms
    // nearly in anti-phase at 200 Hz.
    for hz in [150.0, 200.0, 250.0, 350.0] {
        switch_mid_tone(hz);
    }
}

fn switch_mid_tone(hz: f64) {
    let seconds = 6.0;
    let n = (seconds * FS) as usize;
    let w = 2.0 * std::f64::consts::PI * hz / FS;
    let mic: Vec<f32> = (0..n)
        .map(|i| (0.1414 * (w * i as f64).sin()) as f32)
        .collect();
    let mut settings = Settings {
        gate_threshold: 15.0,
        ..only(false, false, false)
    };
    let mut chain = MicChain::new(settings);
    let base = Instant::now();
    let mut out = vec![0.0f32; n];
    type Change<'a> = (usize, &'a dyn Fn(&mut Settings));
    let changes: [Change; 10] = [
        (50, &|s| s.echo_cancellation = true),
        (100, &|s| s.noise_suppression = true),
        (150, &|s| s.gain_control = true),
        (200, &|s| s.gate = true),
        (250, &|s| s.mic_gain_db = 6.0),
        (300, &|s| s.gain_control = false),
        (350, &|s| s.noise_suppression = false),
        (400, &|s| s.echo_cancellation = false),
        (450, &|s| s.gate = false),
        (500, &|s| s.mic_gain_db = 0.0),
    ];
    for b in 0..n / BLOCK {
        if let Some((_, change)) = changes.iter().find(|(at, _)| *at == b) {
            change(&mut settings);
            chain.set_settings(settings);
        }
        let mut block = [0.0f32; BLOCK];
        block.copy_from_slice(&mic[b * BLOCK..(b + 1) * BLOCK]);
        chain.process(&mut block, base + Duration::from_millis(10 * b as u64));
        out[b * BLOCK..(b + 1) * BLOCK].copy_from_slice(&block);
    }
    assert_eq!(chain.stage_states().echo_cancellation, StageState::Off);
    // The level over one period of the tone, in 1 ms steps, against the quieter of the steady
    // levels either side. A switch of RNNoise or the canceller dips where its two copies are near
    // anti-phase: they cancel at the fade's midpoint. Measured: 13 to 21 dB down at the lowest,
    // 10 to 14 ms under -3 dB (RNNoise at 150, 250 and 350 Hz, the canceller at 200 Hz); nothing
    // at the other switches. A dip that lasts longer than that fails.
    let period = (FS / hz).round() as usize;
    let rms_at = |i: usize| (power(&out[i..i + period])).sqrt();
    for (at, _) in changes {
        let start = at * BLOCK;
        let before = rms_at(start - period - 1);
        let after = rms_at((at + 8) * BLOCK);
        let floor = before.min(after);
        let mut lowest = f64::INFINITY;
        let (mut under3, mut under6) = (0, 0);
        for i in (start - BLOCK..(at + 7) * BLOCK).step_by(48) {
            let r = rms_at(i) / floor;
            lowest = lowest.min(r);
            under3 += usize::from(r < 10f64.powf(-3.0 / 20.0));
            under6 += usize::from(r < 10f64.powf(-6.0 / 20.0));
        }
        eprintln!(
            "{hz} Hz, switch at block {at}: before {:.1} dBFS, after {:.1} dBFS, lowest {:.1} dB under the quieter, {under3} ms under -3 dB, {under6} ms under -6 dB",
            db(before * before),
            db(after * after),
            db(lowest * lowest)
        );
        assert!(
            under3 <= 15,
            "{hz} Hz, switch at block {at}: {under3} ms under -3 dB"
        );
    }
    for (at, _) in changes {
        // Around each switch, no step from one sample to the next is larger than the tone at the
        // largest amplitude there can make (twice that, for the fade's own slope).
        let r = (at * BLOCK).saturating_sub(BLOCK)..(at + 6) * BLOCK;
        let peak = out[r.clone()].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let step = out[r]
            .windows(2)
            .map(|p| (p[1] - p[0]).abs())
            .fold(0.0f32, f32::max);
        let bound = 2.0 * peak * w as f32;
        assert!(
            step <= bound,
            "switch at block {at}: step {step:.5} over {bound:.5}"
        );
    }
}

#[test]
fn the_reference_is_held_until_due_fed_one_per_block_and_thrown_away_while_off() {
    let mut chain = MicChain::new(only(true, false, false));
    let base = Instant::now();
    let silence = [0.0f32; BLOCK];
    // An output 300 ms ahead of the microphone: its blocks wait in the queue.
    let mut pushed = 0u64;
    let mut reported = Vec::new();
    for b in 0..200u64 {
        while pushed <= b + 30 {
            chain.push_reference(&silence, base + Duration::from_millis(300 + 10 * pushed));
            pushed += 1;
        }
        let mut block = [0.0f32; BLOCK];
        let facts = chain.process(&mut block, base + Duration::from_millis(10 * b));
        let echo = facts.echo.unwrap();
        if b >= 30 {
            assert_eq!(echo.fed, 1, "block {b}");
        }
        reported.push(echo.reported_delay_ms);
    }
    assert!(
        reported[40..].iter().all(|&d| (40..50).contains(&d)),
        "{:?}",
        &reported[40..50]
    );
    assert!(chain.reference_queued() > 25);
    // More than the queue holds: the oldest go.
    for k in 0..80u64 {
        chain.push_reference(
            &silence,
            base + Duration::from_secs(10) + Duration::from_millis(10 * k),
        );
    }
    assert!(chain.reference_counts().dropped_full > 0);
    // Blocks that played before the microphone block began are late.
    let mut late = MicChain::new(only(true, false, false));
    late.push_reference(&silence, base);
    let mut block = [0.0f32; BLOCK];
    late.process(&mut block, base + Duration::from_millis(50));
    assert_eq!(late.reference_counts().late, 1);
    // Off: nothing waits, nothing is fed.
    let mut off = MicChain::new(only(false, false, false));
    for k in 0..5u64 {
        off.push_reference(&silence, base + Duration::from_millis(10 * k));
        let mut block = [0.0f32; BLOCK];
        assert!(
            off.process(&mut block, base + Duration::from_millis(10 * k))
                .echo
                .is_none()
        );
    }
    assert_eq!(off.reference_counts().discarded, 5);
    assert_eq!(off.reference_queued(), 0);
}

#[test]
fn hifi_runs_no_speech_processing_whatever_the_switches_say() {
    let settings = Settings {
        profile: pylon_voice_capture::Profile::HiFi,
        echo_cancellation: true,
        gain_control: true,
        ..Settings::default()
    };
    let mut chain = MicChain::new(settings);
    let tone: Vec<f32> = (0..48_000).map(|i| 0.1 * (i as f32 * 0.05).sin()).collect();
    let (out, facts) = process_alone(&mut chain, &tone);
    assert_eq!(out, tone, "nothing touches the audio");
    assert!(
        facts
            .iter()
            .all(|f| f.echo.is_none() && f.voice_probability.is_none())
    );
    let states = chain.stage_states();
    assert_eq!(
        [
            states.echo_cancellation,
            states.noise_suppression,
            states.gain_control
        ],
        [StageState::Off; 3]
    );
}
