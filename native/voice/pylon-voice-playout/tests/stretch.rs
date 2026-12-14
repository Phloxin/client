// The delay's movement through sound that never pauses: accelerate and preemptive expand (a pitch
// period taken out of or played twice in the decoded audio), the jump to the target from a delay
// far too long, the floor under the target while loss is seen, and what time-scaling does to a
// steady tone, to speech, and to music it cannot scale cleanly.

mod common;

use common::*;
use pylon_voice_playout::{FrameKind, PlayoutConfig, PlayoutStats};

fn config() -> PlayoutConfig {
    PlayoutConfig::default()
}

/// Without time-scaling, as the stream was before it.
fn no_stretch() -> PlayoutConfig {
    PlayoutConfig {
        time_stretch: false,
        ..config()
    }
}

/// Every packet `base_ms` after it was sent, but what arrives from `at_ms` for `stall_ms` is
/// read at the end of that, all at once (a network that held them, or, with the pulls stopped
/// too, a receiver that stalled).
fn stalled(sent: &[Sent], base_ms: f64, at_ms: f64, stall_ms: f64) -> Vec<(f64, Sent)> {
    held_back(sent, base_ms, at_ms, stall_ms, 0.0)
}

/// Continuous `pcm` over a path with 5 ms of half-normal jitter, the packet of frame 250 lost
/// (at 5 s): the floor goes from 20 to 40 ms, and the buffer, often about to run dry, expands.
fn jittery_with_a_loss(pcm: &[f32]) -> Vec<(f64, Sent)> {
    let (sent, _) = encode_pcm(pcm, false);
    let mut path = Path::new(
        Network {
            jitter: Jitter::HalfNormal { sigma_ms: 5.0 },
            ..Network::clean()
        },
        9,
    );
    let mut times = Vec::new();
    let mut arrivals = Vec::new();
    for p in sent.iter().filter(|p| p.frame != 250) {
        path.carry(sent_ms(p.frame), &mut times);
        arrivals.extend(times.iter().map(|t| (*t, p.clone())));
    }
    arrivals
}

/// Continuous `pcm` from a sender 300 ppm slow over a path with 2 ms of jitter, and the
/// seconds to play of it.
fn slow_sender(pcm: &[f32]) -> (Vec<(f64, Sent)>, f64) {
    let ppm = -300.0;
    let (sent, _) = encode_pcm(pcm, false);
    let mut path = Path::new(Network::clean(), 5);
    let mut times = Vec::new();
    let mut arrivals = Vec::new();
    for p in &sent {
        path.carry(sent_ms(p.frame) / (1.0 + ppm * 1e-6), &mut times);
        arrivals.extend(times.iter().map(|t| (*t, p.clone())));
    }
    (arrivals, pcm.len() as f64 / RATE as f64 - 1.0)
}

/// The stats after the first pull at or after `ms`.
fn at(played: &Played, ms: f64) -> PlayoutStats {
    played
        .timeline
        .iter()
        .find(|(t, _)| *t >= ms)
        .map(|(_, s)| *s)
        .unwrap()
}

/// Speech that never pauses: the clips back to back.
fn continuous_speech(seconds: f64) -> Vec<f32> {
    let mut talker = Talker::with_source(Source::ContinuousSpeech, speech_clips(), 21);
    let mut pcm = vec![0f32; (seconds * RATE as f64) as usize];
    talker.frame(&mut pcm);
    pcm
}

/// The first time from `from_ms` on that the delay is within `margin_ms` of the target.
fn settled_after(played: &Played, from_ms: f64, margin_ms: f32) -> Option<f64> {
    played
        .timeline
        .iter()
        .filter(|(t, _)| *t >= from_ms)
        .find(|(_, s)| s.current_delay_ms <= s.target_delay_ms + margin_ms)
        .map(|(t, _)| t - from_ms)
}

#[test]
fn a_receiver_stall_does_not_raise_the_target_once_it_is_over() {
    let voice = continuous_speech(30.0);
    let (sent, _) = encode_pcm(&voice, false);
    // The pulls' play times are the output's latency after them, and the backlog is stamped as
    // the receiver wakes, all at once or over its first 10 ms: neither may hide the burst.
    for lead in [0.0, 10.0, 40.0] {
        for spread in [0.0, 10.0] {
            for (stall, name) in [(1_300.0, "1.3 s"), (800.0, "0.8 s")] {
                let name = format!("{name}, latency {lead} ms, burst over {spread} ms");
                // Nothing pulled from 5 s for the stall; what came meanwhile is read at its end.
                let arrivals = held_back(&sent, 20.0, 5_000.0, stall, spread);
                let pulls = Pulls {
                    gap: Some((5_000.0, stall)),
                    lead_ms: lead,
                    ..Pulls::default()
                };
                let played = play_pulled(&arrivals, 25.0, 480, config(), pulls);
                receiver_stall_is_over(&played, stall, &name);
            }
        }
    }
}

/// What a receiver stall of `stall` ms from 5 s must leave behind.
fn receiver_stall_is_over(played: &Played, stall: f64, name: &str) {
    let end = 5_000.0 + stall;
    let stats = played.stream.stats();
    let after = at(played, end + 3_000.0);
    println!(
        "{name}: target 3 s after {} ms; {stats:?}",
        after.target_delay_ms
    );
    assert_eq!(stats.pull_gaps, 1, "{name}");
    assert!(
        stats.gap_packets as f64 >= stall / 20.0 - 2.0,
        "{name}: {stats:?}"
    );
    // Back at the delay before within 3.5 s: jumped at once (1.3 s is more than a second over
    // the target) or accelerated away (0.8 s, at up to twice the speed where the speech has a
    // clean period).
    let back = settled_after(played, end, 20.0).unwrap();
    assert!(back <= 3_500.0, "{name}: {back}");
    if stall > 1_000.0 {
        assert!(back <= 100.0, "{name}: {back}");
    }
    // Three seconds on, the target is the 20 ms it was: the stall left nothing in it.
    assert_eq!(after.target_delay_ms, 20.0, "{name}: {after:?}");
    assert!(after.current_delay_ms <= 20.0 + 15.0, "{name}: {after:?}");
    if stall > 1_000.0 {
        assert_eq!(stats.catch_ups, 1, "{name}: {stats:?}");
    } else {
        assert_eq!(stats.catch_ups, 0, "{name}: {stats:?}");
        assert!(
            stats.accelerated_ms > 0.9 * (stall - 40.0),
            "{name}: {stats:?}"
        );
    }
}

#[test]
fn network_lateness_of_the_same_size_still_raises_the_target() {
    let voice = continuous_speech(30.0);
    let (sent, _) = encode_pcm(&voice, false);
    // The network holds the packets for 1.3 s while the device goes on pulling.
    let played = play(&stalled(&sent, 20.0, 5_000.0, 1_300.0), 25.0, 480, config());
    let stats = at(&played, 6_300.0 + 3_000.0);
    assert_eq!(played.stream.stats().pull_gaps, 0);
    assert_eq!(played.stream.stats().gap_packets, 0);
    // The window's percentile holds the ceiling while the late packets are in it.
    assert_eq!(stats.target_delay_ms, 400.0, "{stats:?}");
}

#[test]
fn after_the_network_holds_packets_for_1_3_s_the_delay_comes_back_within_a_bound() {
    for (name, pcm) in [
        ("speech", continuous_speech(45.0)),
        ("buzz", continuous_voice(45.0)),
        ("tone", steady_tone(440.0, 45.0)),
    ] {
        let (sent, _) = encode_pcm(&pcm, false);
        let arrivals = stalled(&sent, 20.0, 5_000.0, 1_300.0);
        let played = play(&arrivals, 45.0, 480, config());
        let end = 6_300.0;
        let peak = at(&played, end + 100.0).current_delay_ms;
        let to_target = settled_after(&played, end, 20.0);
        // The stall lifts the target to its ceiling (400 ms) for the 10 s it is in the window.
        let back = played
            .timeline
            .iter()
            .filter(|(t, _)| *t >= end)
            .find(|(_, s)| s.current_delay_ms <= 40.0)
            .map(|(t, _)| t - end);
        let stats = played.stream.stats();
        println!("{name}: peak {peak} to target {to_target:?} back {back:?} {stats:?}");
        assert!(peak > 1_200.0, "{name}: {peak}");
        // 900 ms over the target: gone in 4 s.
        assert!(
            to_target.is_some_and(|t| t <= 4_000.0),
            "{name}: {to_target:?}"
        );
        // Back to where it was within 13 s: the 10 s the stall raises the target, and the 380 ms
        // over the target then left, at 15 to 40 % faster.
        assert!(back.is_some_and(|t| t <= 13_000.0), "{name}: {back:?}");
        // Speech's unvoiced stretches have no clean period: the last resort may drop a frame.
        assert!(stats.frames_dropped <= 2, "{name}: {stats:?}");
        assert_eq!(stats.catch_ups, 0, "{name}");

        // Without time-scaling the buzz and the tone keep most of it: their frames are never
        // silent, and dropping one a second takes far longer.
        if name != "speech" {
            let old = play(&arrivals, 45.0, 480, no_stretch());
            assert!(settled_after(&old, end, 20.0).is_none_or(|t| t > 10_000.0));
        }
    }
}

#[test]
fn repeated_underruns_do_not_ratchet_the_delay_up() {
    let voice = continuous_voice(50.0);
    let (sent, _) = encode_pcm(&voice, false);
    // The path stalls 60 ms every 3 s from 2 s to 20 s: each stall runs the stream dry.
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            let into = (t - 2_000.0).rem_euclid(3_000.0);
            let t = if (2_000.0..20_000.0).contains(&t) && into < 60.0 {
                t - into + 60.0
            } else {
                t
            };
            (t + 20.0, p.clone())
        })
        .collect();
    let played = play(&arrivals, 50.0, 480, config());
    let stats = played.stream.stats();
    let worst = played
        .timeline
        .iter()
        .map(|(_, s)| s.current_delay_ms)
        .fold(0f32, f32::max);
    println!("{stats:?} worst {worst}");
    assert!(stats.underruns >= 2, "{stats:?}");
    // Each stall adds what the stream waited for, never on top of the last one's.
    assert!(worst <= 20.0 + 60.0 + 25.0, "{worst}");
    // Ten seconds after the last stall the raise has left the window; two seconds on the delay
    // is back at the target.
    let end = at(&played, 32_000.0);
    assert!(
        end.current_delay_ms <= end.target_delay_ms + 20.0,
        "{end:?}"
    );
    let old = play(&arrivals, 50.0, 480, no_stretch());
    let end = at(&old, 32_000.0);
    assert!(end.current_delay_ms > end.target_delay_ms + 20.0, "{end:?}");
}

#[test]
fn a_delay_more_than_a_second_over_the_target_jumps_to_the_target() {
    let voice = continuous_speech(30.0);
    let (sent, _) = encode_pcm(&voice, false);
    // The network holds the packets for 2.5 s: the delay is 2.5 s, the target 400 ms.
    let arrivals = stalled(&sent, 20.0, 5_000.0, 2_500.0);
    let played = play(&arrivals, 30.0, 480, config());
    let stats = played.stream.stats();
    println!("{stats:?}");
    assert_eq!(stats.catch_ups, 1, "{stats:?}");
    assert!(stats.caught_up_ms > 1_500.0, "{stats:?}");
    let skip = played
        .events
        .iter()
        .find(|e| e.kind == FrameKind::Skipped)
        .unwrap();
    // The frame after the jump plays at the target, crossfaded from the one that was due.
    let landed = played
        .events
        .iter()
        .find(|e| e.position == skip.position && e.kind == FrameKind::Decoded)
        .unwrap();
    assert!(landed.spliced > 0);
    // The window started afresh: the initial target, then the 20 ms the network needs.
    let target = at(&played, 7_600.0).target_delay_ms;
    assert_eq!(target, 40.0);
    let delay = landed.delay_ms.unwrap();
    assert!(
        delay >= target - 1.0 && delay <= target + 25.0,
        "{delay} {target}"
    );
    assert_eq!(at(&played, 10_000.0).target_delay_ms, 20.0);
    let after: f32 = played
        .events
        .iter()
        .filter(|e| e.position > skip.position && !not_in_output(e.kind))
        .filter_map(|e| e.delay_ms)
        .fold(0.0, f32::max);
    assert!(after <= 40.0 + 25.0, "{after}");
    // Without the jump the 2.5 s are played out.
    let old = play(
        &arrivals,
        30.0,
        480,
        PlayoutConfig {
            catch_up_above_target_ms: 1_000_000,
            ..config()
        },
    );
    assert_eq!(old.stream.stats().catch_ups, 0);
    let worst = old
        .events
        .iter()
        .filter_map(|e| e.delay_ms)
        .fold(0f32, f32::max);
    assert!(worst > 2_000.0, "{worst}");
}

/// Accelerate's speed: the share of the output it takes out over `window_ms` stretches.
fn accelerate_share(played: &Played, from_ms: f64, to_ms: f64) -> f64 {
    let removed = at(played, to_ms).accelerated_ms - at(played, from_ms).accelerated_ms;
    removed / (to_ms - from_ms)
}

#[test]
fn accelerate_runs_at_15_percent_near_the_target_and_twice_as_fast_far_above_it() {
    // A buzz, which has a clean period everywhere: speech takes longer, its unvoiced stretches
    // having none.
    let voice = continuous_voice(40.0);
    let (sent, _) = encode_pcm(&voice, false);
    let config = PlayoutConfig {
        raise_target_on_underrun: false,
        ..config()
    };
    // 150 ms too long, with the rate held at 15 % however far above the target.
    let steady = PlayoutConfig {
        accelerate_max_rate: 0.15,
        ..config
    };
    let small = play(&stalled(&sent, 20.0, 5_000.0, 150.0), 40.0, 480, steady);
    // 800 ms too long: twice as fast while far above.
    let large = play(&stalled(&sent, 20.0, 5_000.0, 800.0), 40.0, 480, config);
    for (name, played, stall) in [("small", &small, 150.0), ("large", &large, 800.0)] {
        let end = 5_000.0 + stall;
        let settled = settled_after(played, end + 100.0, 20.0).unwrap();
        let stats = played.stream.stats();
        println!("{name}: settled after {settled} ms, {stats:?}");
        assert_eq!(stats.frames_dropped, 0);
        // Taken out over the whole episode, against the output meanwhile.
        let share = accelerate_share(played, end, end + settled + 100.0);
        println!("{name}: {share:.3} of the output taken out");
        if name == "small" {
            // 15 %, and a period's slack over the second or so it takes.
            assert!(share <= 0.17, "{share}");
            assert!(share >= 0.10, "{share}");
            // 140 ms at 15 %: about 0.9 s.
            assert!(settled <= 1_400.0, "{settled}");
        } else {
            // At most twice as fast (half the input taken out, as much as is played).
            for half in 0..2 {
                let from = end + 200.0 + half as f64 * 500.0;
                let share = accelerate_share(played, from, from + 500.0);
                println!("{name}: {share:.3} in the {half}th half second");
                assert!(share <= 1.05, "{share}");
            }
            // 780 ms over the target gone in 1.6 s (the first 200 ms waiting for the trigger): on
            // average at least half the output taken out, near twice as fast.
            assert!(settled <= 1_600.0, "{settled}");
        }
    }
}

#[test]
fn expand_keeps_a_slow_sender_from_running_the_stream_dry() {
    // A sender 300 ppm slow over a path with 2 ms of jitter: the delay sinks 0.3 ms a second,
    // and in sound that never pauses nothing but expand or an underrun lifts it.
    let seconds = 300.0;
    for (name, pcm) in [
        ("speech", continuous_speech(seconds)),
        ("tone", steady_tone(440.0, seconds)),
    ] {
        let (arrivals, seconds) = slow_sender(&pcm);
        let played = play(&arrivals, seconds, 480, config());
        let stats = played.stream.stats();
        println!("{name}: {stats:?}");
        assert_eq!(stats.underruns, 0, "{name}: {stats:?}");
        // About what the clock took (90 ms), never more than 15 % of the output.
        assert!(stats.expanded_ms >= 45.0, "{name}: {stats:?}");
        assert!(
            stats.expanded_ms <= 0.15 * seconds * 1000.0,
            "{name}: {stats:?}"
        );
        // Without it the stream runs dry again and again.
        let old = play(&arrivals, seconds, 480, no_stretch());
        assert!(
            old.stream.stats().underruns >= 3,
            "{name}: {:?}",
            old.stream.stats()
        );
    }
}

#[test]
fn expand_slows_by_at_most_15_percent() {
    // A loss raises the floor from 20 to 40 ms: 20 ms to add, at most 15 % of the output.
    let arrivals = jittery_with_a_loss(&continuous_speech(20.0));
    let played = play(&arrivals, 20.0, 480, config());
    let loss = 5_020.0;
    let before = at(&played, loss);
    let mut previous = before;
    for step in 1..=20 {
        let now = at(&played, loss + step as f64 * 100.0);
        // Over any 100 ms: at most 15 ms added, and a period's slack.
        assert!(
            now.expanded_ms - previous.expanded_ms <= 15.0 + 15.0,
            "{now:?}"
        );
        previous = now;
    }
    let after = at(&played, loss + 2_000.0);
    println!("{before:?}\n{after:?}");
    assert_eq!(after.target_delay_ms, 40.0);
    assert!(after.expanded_ms - before.expanded_ms > 5.0, "{after:?}");
    let added = after.expanded_ms - before.expanded_ms;
    assert!(added <= 0.15 * 2_000.0 + 15.0, "{added}");
}

#[test]
fn the_floor_is_40_ms_while_a_loss_is_in_the_window_and_20_ms_otherwise() {
    let (sent, _) = encode_talk(30.0, true, 31);
    // One speech packet lost at about 5 s.
    let lost = sent
        .iter()
        .find(|p| p.frame >= 250 && p.payload.len() > 2)
        .unwrap()
        .seq;
    let arrivals: Vec<_> = on_time(&sent, 20.0)
        .into_iter()
        .filter(|(_, p)| p.seq != lost)
        .collect();
    let played = play(&arrivals, 30.0, 480, config());
    assert_eq!(at(&played, 4_000.0).target_delay_ms, 20.0);
    let during = at(&played, 8_000.0);
    assert_eq!(during.lost, 1);
    assert_eq!(during.target_delay_ms, 40.0);
    // 10 s after the loss the floor falls back.
    assert_eq!(at(&played, 17_000.0).target_delay_ms, 20.0);
    let without = play(
        &arrivals,
        30.0,
        480,
        PlayoutConfig {
            min_target_with_loss_ms: 0,
            ..config()
        },
    );
    assert_eq!(at(&without, 8_000.0).target_delay_ms, 20.0);
}

#[test]
fn sound_that_never_pauses_comes_down_from_the_initial_target() {
    for (name, pcm) in [
        ("speech", continuous_speech(20.0)),
        ("tone", steady_tone(440.0, 20.0)),
    ] {
        let (sent, _) = encode_pcm(&pcm, false);
        let played = play(&on_time(&sent, 20.0), 20.0, 480, config());
        let early = at(&played, 900.0);
        let late = at(&played, 19_000.0);
        println!("{name}: {early:?}\n{late:?}");
        assert!(early.current_delay_ms >= 39.0, "{early:?}");
        // Within a period of the 20 ms target.
        assert!(late.current_delay_ms <= 20.0 + 15.0, "{late:?}");
        let old = play(&on_time(&sent, 20.0), 20.0, 480, no_stretch());
        assert!(at(&old, 19_000.0).current_delay_ms >= 39.0);
    }
}

/// The tone's figures over the output windows that hold a scaled frame and over those that do
/// not: (windows, worst |cents|, worst sidebands dB) each.
fn tone_windows(played: &Played, hz: f64) -> [(u64, f64, f64); 2] {
    let left = played.left();
    let scaled: Vec<u64> = played
        .events
        .iter()
        .filter(|e| matches!(e.kind, FrameKind::Accelerated | FrameKind::Expanded))
        .map(|e| e.position)
        .collect();
    let impaired: Vec<u64> = played
        .events
        .iter()
        .filter(|e| {
            !matches!(
                e.kind,
                FrameKind::Accelerated | FrameKind::Expanded | FrameKind::Decoded
            )
        })
        .map(|e| e.position)
        .collect();
    let mut out = [(0, 0f64, f64::MIN); 2];
    let mut start = 2 * RATE;
    while start + TONE_WINDOW <= left.len() {
        let range = start as u64..(start + TONE_WINDOW) as u64;
        start += TONE_WINDOW / 4;
        if impaired.iter().any(|p| range.contains(p)) {
            continue;
        }
        let (cents, sidebands) = tone_metrics(&left[range.start as usize..range.end as usize], hz);
        let index = usize::from(scaled.iter().any(|p| range.contains(p)));
        out[index].0 += 1;
        out[index].1 = out[index].1.max(cents.abs());
        out[index].2 = out[index].2.max(sidebands);
    }
    out
}

#[test]
fn a_steady_tone_keeps_its_pitch_through_accelerate_and_expand() {
    let hz = 440.0;
    let tone = steady_tone(hz, 40.0);
    let (sent, _) = encode_pcm(&tone, false);
    // Accelerate: the network holds packets for 600 ms. Expand: the floor rises after a loss.
    let accelerated = play(&stalled(&sent, 20.0, 5_000.0, 600.0), 40.0, 480, config());
    let expanded = play(&jittery_with_a_loss(&tone), 40.0, 480, config());
    for (name, played) in [("accelerate", &accelerated), ("expand", &expanded)] {
        let stats = played.stream.stats();
        let [plain, scaled] = tone_windows(played, hz);
        println!("{name}: plain {plain:?} scaled {scaled:?} {stats:?}");
        assert!(scaled.0 >= 5, "{name}: {scaled:?}");
        assert!(stats.periods_removed + stats.periods_repeated >= 5);
        // The pitch where it was (within 2 cents; a semitone is 100, and a pitch change is heard
        // from about 5), and no more beside it than plain decoding leaves.
        assert!(scaled.1 <= 2.0, "{name}: {plain:?} {scaled:?}");
        assert!(scaled.2 <= plain.2 + 3.0, "{name}: {plain:?} {scaled:?}");
    }
}

#[test]
fn time_scaled_speech_stays_close_to_the_clean_decode() {
    let voice = continuous_speech(40.0);
    let (sent, reference) = encode_pcm(&voice, false);
    let accelerated = play(&stalled(&sent, 20.0, 5_000.0, 600.0), 40.0, 480, config());
    let (slow, seconds) = slow_sender(&continuous_speech(120.0));
    let slow_reference = encode_pcm(&continuous_speech(120.0), false).1;
    let expanded = play(&slow, seconds, 480, config());
    for (name, played, reference) in [
        ("accelerate", &accelerated, &reference),
        ("expand", &expanded, &slow_reference),
    ] {
        let left = played.left();
        let mut aligned = Aligned::new();
        for event in &played.events {
            let (Some(ts), true) = (
                event.timestamp,
                matches!(
                    event.kind,
                    FrameKind::Decoded | FrameKind::Accelerated | FrameKind::Expanded
                ),
            ) else {
                continue;
            };
            let offset = (ts - FIRST_TS as i64) as usize;
            let position = event.position as usize;
            if offset < ALIGN_SEARCH
                || offset + FRAME + ALIGN_SEARCH > reference.len()
                || position + FRAME > left.len()
                || rms_dbfs(&reference[offset..offset + FRAME]) < -40.0
            {
                continue;
            }
            let window = &reference[offset - ALIGN_SEARCH..offset + FRAME + ALIGN_SEARCH];
            aligned.add(event.kind, &left[position..position + FRAME], window);
        }
        let summary = aligned.summary();
        println!("{name}: {summary:?}");
        let (scaled, frames) = if name == "accelerate" {
            (summary.accelerated_db, summary.accelerated_frames)
        } else {
            (summary.expanded_db, summary.expanded_frames)
        };
        assert!(frames >= 5, "{summary:?}");
        // Accelerate here runs at up to twice the speed, several periods out of a 40 or 60 ms
        // block; the bound is what that leaves (at 15 % it is under 1 dB).
        assert!(scaled <= summary.unscaled_db + 2.5, "{summary:?}");
    }
}

#[test]
fn music_without_a_clean_period_is_left_alone_and_falls_back_to_drops() {
    let pcm = music(40.0, 3);
    let (sent, _) = encode_pcm(&pcm, false);
    let played = play(&stalled(&sent, 20.0, 5_000.0, 600.0), 40.0, 480, config());
    let stats = played.stream.stats();
    println!("{stats:?}");
    // Many places looked at had no clean period; the delay still came down, partly by drops.
    assert!(stats.stretch_refused >= 10, "{stats:?}");
    assert!(stats.frames_dropped >= 1, "{stats:?}");
    let end = at(&played, 39_000.0);
    assert!(
        end.current_delay_ms <= end.target_delay_ms + 60.0 + 20.0,
        "{end:?}"
    );
}

#[test]
fn talk_spurts_that_start_partway_into_a_pull_are_not_expanded() {
    // DTX talk from a sender 300 ppm fast over a path with 2 ms of jitter: each spurt starts at
    // the target, wherever a pull begins. Expand must not lift it (and silence then take it out again) spurt after spurt.
    let (sent, _) = encode_talk(120.0, true, 41);
    let mut path = Path::new(Network::clean(), 3);
    let mut times = Vec::new();
    let mut arrivals = Vec::new();
    for p in &sent {
        path.carry(sent_ms(p.frame) / (1.0 + 300e-6), &mut times);
        arrivals.extend(times.iter().map(|t| (*t, p.clone())));
    }
    let played = play(&arrivals, 119.0, 480, config());
    let stats = played.stream.stats();
    println!("{stats:?}");
    assert!(stats.periods_repeated <= 3, "{stats:?}");
    assert_eq!(stats.underruns, 0, "{stats:?}");
}
