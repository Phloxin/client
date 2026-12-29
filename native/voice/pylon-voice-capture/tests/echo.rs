// What the canceller has to keep doing, on generated voices in a generated room: a library
// upgrade that cancels less, converges later, loses its delay or eats the near talker fails here.
// The figures each test asserts are well under what the chain measured when they were written
// (in the comments), so that only a real loss trips them.

mod common;

use std::time::{Duration, Instant};

use common::*;
use pylon_voice_capture::{BLOCK, MicChain};

/// The chain's delay with the canceller alone: the high-pass filter and the band split.
const ECHO_LAG: usize = 569;

/// 12 s of far-end single talk, 6 s of double talk, 4 s of the near talker alone.
fn echo_only(
    path: &EchoPath,
    lead_error_ms: f64,
) -> (Scene, Vec<f32>, Vec<pylon_voice_capture::BlockFacts>) {
    let sc = scene(path, 12.0, 6.0, 4.0);
    let mut chain = MicChain::new(only(true, false, false));
    let (out, facts) = run(&mut chain, &sc.far, &sc.mic, path.delay_ms + lead_error_ms);
    (sc, out, facts)
}

#[test]
fn echo_in_far_end_single_talk_is_cancelled_by_30_db_within_a_second() {
    let (sc, out, facts) = echo_only(&EchoPath::default(), 0.0);
    let trace = erle_trace(&sc.echo, &out, 0.0, 12.0);
    let erle = mean(
        &trace
            .iter()
            .filter(|(t, _)| *t >= 3.0)
            .cloned()
            .collect::<Vec<_>>(),
    );
    let at = converged(&trace, 20.0);
    eprintln!("ERLE {erle:.1} dB, 20 dB at {at:?} s");
    // Measured: 50.8 dB, 20 dB from 0.0 s.
    assert!(erle >= 35.0, "ERLE {erle:.1} dB");
    assert!(at.is_some_and(|t| t <= 1.0), "20 dB at {at:?}");
    // The canceller reports its own figures, and the delay stated to it stays in the lead.
    let last = facts.last().unwrap().echo.unwrap();
    assert!(last.erl_db.is_some() && last.erle_db.is_some());
    assert!(
        facts[200..]
            .iter()
            .all(|f| f.echo.unwrap().reported_delay_ms <= 50),
        "{last:?}"
    );
}

#[test]
fn a_delay_stated_30_ms_early_or_late_cancels_as_well() {
    for err in [-30.0, 30.0] {
        let (sc, out, _) = echo_only(&EchoPath::default(), err);
        let erle = mean(&erle_trace(&sc.echo, &out, 3.0, 12.0));
        eprintln!("stated {err:+} ms: ERLE {erle:.1} dB");
        // Measured: 50.6 and 50.8 dB.
        assert!(erle >= 35.0, "stated {err:+} ms: ERLE {erle:.1} dB");
    }
}

#[test]
fn a_20_ms_jump_of_the_delay_is_followed_at_once() {
    let path = EchoPath {
        jump: Some((6.0, 20.0)),
        ..EchoPath::default()
    };
    let (sc, out, _) = echo_only(&path, 0.0);
    let trace = erle_trace(&sc.echo, &out, 6.0, 12.0);
    let erle = mean(&trace);
    let worst = trace.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
    eprintln!("after the jump: ERLE {erle:.1} dB, worst window {worst:.1} dB");
    assert!(erle >= 35.0, "ERLE {erle:.1} dB after the jump");
    assert!(worst >= 15.0, "worst window {worst:.1} dB after the jump");
}

#[test]
fn a_clipping_loudspeaker_still_cancels() {
    let path = EchoPath {
        clip: true,
        echo_rel_db: 0.0,
        ..EchoPath::default()
    };
    let (sc, out, _) = echo_only(&path, 0.0);
    let erle = mean(&erle_trace(&sc.echo, &out, 3.0, 12.0));
    eprintln!("clipping: ERLE {erle:.1} dB");
    assert!(
        erle >= 35.0,
        "ERLE {erle:.1} dB with a clipping loudspeaker"
    );
}

#[test]
fn the_near_talker_keeps_most_of_his_level_in_double_talk_and_all_of_it_alone() {
    let (sc, out, _) = echo_only(&EchoPath::default(), 0.0);
    let mut interference = sc.echo.clone();
    add(&mut interference, &sc.noise);
    let dt = near_kept_db(&sc.near, &interference, &out, ECHO_LAG, 12.5, 18.0);
    let alone = near_kept_db(&sc.near, &interference, &out, ECHO_LAG, 18.5, 22.0);
    eprintln!("double talk {dt:.1} dB, near alone {alone:.1} dB");
    // Measured: −7.7 dB in double talk (AEC3's suppressor takes the near talker down where the
    // echo is comparable; sonora alone measures the same on these voices, the unprocessed
    // microphone +0.3), −0.4 dB alone.
    assert!(dt >= -10.0, "double talk: {dt:.1} dB");
    assert!(alone >= -1.5, "near alone: {alone:.1} dB");
}

/// Two devices on clocks `ppm` apart, each stamping its blocks truthfully on one clock: the
/// output plays `1 + ppm` far-end samples per microphone sample, so its blocks come every
/// `10 ms / (1 + ppm)`, and its echo is the far end resampled to the microphone's rate. The
/// reference stays aligned in time; once the clocks have slipped a whole block the canceller is
/// fed two reference blocks with one microphone block (output faster) or none (output slower).
/// At 300 ppm that happens every 33 s, at 100 ppm every 100 s.
///
/// Not asserted: with the output 300 ppm or more slower than the microphone, AEC3 itself (sonora
/// fed one to one, without the chain) loses the echo for 10 to 15 s at a time while the echo
/// creeps away from its estimate; 100 ppm either way holds for minutes.
#[test]
fn drifting_clocks_are_followed_through_the_time_stamps() {
    for (ppm, seconds) in [(300.0, 40.0), (-100.0, 110.0)] {
        let path = EchoPath {
            drift_ppm: ppm,
            ..EchoPath::default()
        };
        let sc = scene(&path, seconds, 0.0, 0.0);
        let mut chain = MicChain::new(only(true, false, false));
        let base = Instant::now();
        let out_period = 0.010 / (1.0 + ppm * 1e-6);
        let mut next_out = 0usize;
        let mut out = vec![0.0f32; sc.mic.len()];
        let mut uneven = Vec::new();
        let mut drift = None;
        for b in 0..sc.mic.len() / BLOCK {
            let capture_s = b as f64 * 0.010;
            // Every output block the output has asked for by the time this microphone block is
            // processed (its lead is the bulk delay) is pushed first.
            while (next_out as f64) * out_period <= capture_s + 0.010 + path.delay_ms / 1000.0
                && (next_out + 1) * BLOCK <= sc.far.len()
            {
                let mut reference = [0.0f32; BLOCK];
                reference.copy_from_slice(&sc.far[next_out * BLOCK..(next_out + 1) * BLOCK]);
                let play = base
                    + Duration::from_secs_f64(
                        next_out as f64 * out_period + path.delay_ms / 1000.0,
                    );
                chain.push_reference(&reference, play);
                next_out += 1;
            }
            let mut block = [0.0f32; BLOCK];
            block.copy_from_slice(&sc.mic[b * BLOCK..(b + 1) * BLOCK]);
            let facts = chain.process(&mut block, base + Duration::from_secs_f64(capture_s));
            let fed = facts.echo.unwrap().fed;
            if b > 2 && capture_s < seconds - 0.2 && fed != 1 {
                uneven.push((capture_s, fed));
            }
            drift = facts.drift_ppm;
            out[b * BLOCK..(b + 1) * BLOCK].copy_from_slice(&block);
        }
        let trace = erle_trace(&sc.echo, &out, 3.0, seconds);
        let erle = mean(&trace);
        let worst = trace.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
        eprintln!(
            "{ppm:+} ppm: ERLE {erle:.1} dB, worst window {worst:.1} dB, uneven feeds {uneven:?}"
        );
        // Measured: 35.2 dB (300 ppm) and 49.5 dB (−100 ppm) means; worst windows 5.4 and 15.4 dB.
        assert!(erle >= 25.0, "{ppm:+} ppm: ERLE {erle:.1} dB");
        let slips = (seconds * ppm.abs() * 1e-6 / 0.010) as usize;
        assert_eq!(uneven.len(), slips, "{ppm:+} ppm: {uneven:?}");
        let expected = if ppm > 0.0 { 2 } else { 0 };
        assert!(uneven.iter().all(|&(_, fed)| fed == expected), "{uneven:?}");
        assert_eq!(chain.reference_counts().dropped_full, 0);
        // The clocks' drift read from the time stamps, and the slips counted.
        let drift = f64::from(drift.unwrap());
        assert!(
            (drift - ppm).abs() < 10.0,
            "{ppm:+} ppm read as {drift:+.1}"
        );
        assert_eq!(
            chain.reference_counts().slips,
            ppm.signum() as i64 * slips as i64
        );
    }
}

/// Far-end single talk with the loudspeaker playing on while the reference stops reaching the
/// chain for `stall_s` from 8 s (the output's callback or its ring held up), then comes all at
/// once with its true play times: most of the backlog had played before the microphone block it
/// arrives with. ERLE over the 2 s after the backlog, its worst 250 ms window, and the time from
/// the backlog until 20 dB holds for a second.
fn reference_stall(stall_s: f64) -> (f64, f64, Option<f64>, MicChain) {
    let path = EchoPath::default();
    let sc = scene(&path, 20.0, 0.0, 0.0);
    let mut chain = MicChain::new(only(true, false, false));
    let base = Instant::now();
    let (from, to) = (800, 800 + (stall_s * 100.0) as usize);
    let mut held = Vec::new();
    let mut out = vec![0.0f32; sc.mic.len()];
    for b in 0..sc.mic.len() / BLOCK {
        let r = b * BLOCK..(b + 1) * BLOCK;
        let capture = base + Duration::from_millis(10 * b as u64);
        let mut reference = [0.0f32; BLOCK];
        reference.copy_from_slice(&sc.far[r.clone()]);
        let play = capture + Duration::from_secs_f64(path.delay_ms / 1000.0);
        if (from..to).contains(&b) {
            held.push((reference, play));
        } else {
            for (samples, at) in held.drain(..) {
                chain.push_reference(&samples, at);
            }
            chain.push_reference(&reference, play);
        }
        let mut block = [0.0f32; BLOCK];
        block.copy_from_slice(&sc.mic[r.clone()]);
        chain.process(&mut block, capture);
        out[r].copy_from_slice(&block);
    }
    let end = to as f64 / 100.0;
    let after = erle_trace(&sc.echo, &out, end, end + 2.0);
    let worst = after.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
    let back = converged(&erle_trace(&sc.echo, &out, end, 20.0), 20.0).map(|t| t - end);
    (mean(&after), worst, back, chain)
}

#[test]
fn a_reference_that_stalls_and_then_comes_all_at_once_is_followed_again() {
    for stall in [0.2, 0.3, 0.5, 1.3] {
        let (erle, worst, back, chain) = reference_stall(stall);
        let counts = chain.reference_counts();
        eprintln!(
            "reference stalled {stall} s: ERLE {erle:.1} dB over the 2 s after, worst window {worst:.1} dB, 20 dB again {back:?} s after; {counts:?}"
        );
        // Measured: 0.2 s 50.6 dB, worst window 37.9, back at 0.05 s; 0.3 s 47.3, 32.0, 0.2 s;
        // 0.5 s 43.0, 19.3, 0.25 s; 1.3 s (a backlog over what the queue holds) 41.7, 33.4,
        // 0.2 s. Fed to the canceller, the backlog's late blocks held the echo at 5 to 11 dB for
        // about 4 s after a stall of 0.5 s or less.
        assert!(counts.late > 0, "{counts:?}");
        assert!(erle >= 30.0, "{stall} s: ERLE {erle:.1} dB");
        assert!(worst >= 15.0, "{stall} s: worst window {worst:.1} dB");
        assert!(
            back.is_some_and(|t| t < 0.5),
            "{stall} s: 20 dB again {back:?} s after"
        );
        // A stall is no slip of the clocks.
        if counts.dropped_full == 0 {
            assert_eq!(counts.slips, 0, "{counts:?}");
        }
    }
}
