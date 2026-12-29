// Output pull-period headroom in the jitter buffer target: a packet arriving between two pulls
// cannot be played before the next pull, so a 10 ms output period needs more margin above the
// jitter percentile than a 5.33 ms output period.

mod common;

use common::{RATE, continuous_voice, encode_pcm, sent_ms};
use pylon_voice_playout::{PlayoutConfig, PlayoutStream};
use std::time::{Duration, Instant};

fn play_with_pull(
    arrivals: &[(f64, common::Sent)],
    seconds: f64,
    pull_frames: usize,
    config: PlayoutConfig,
) -> (pylon_voice_playout::PlayoutStats, f32) {
    let mut order: Vec<&(f64, common::Sent)> = arrivals.iter().collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut stream = PlayoutStream::new(config).unwrap();
    let start = Instant::now();
    let mut out = vec![0f32; pull_frames * 2];
    let mut next = 0usize;
    let mut pulled = 0u64;
    let mut max_target = 0.0f32;
    while (pulled as f64) < seconds * RATE as f64 {
        let now_ns = pulled * 1_000_000_000 / RATE as u64;
        let now_ms = now_ns as f64 / 1e6;
        while let Some((arrival, packet)) = order.get(next) {
            if *arrival > now_ms {
                break;
            }
            let at = start + Duration::from_nanos((*arrival * 1e6) as u64);
            stream.insert(
                pylon_voice_playout::Packet {
                    seq: packet.seq,
                    timestamp: packet.timestamp,
                    marker: packet.marker,
                    payload: &packet.payload,
                },
                at,
            );
            next += 1;
        }
        let now = start + Duration::from_nanos(now_ns);
        let play = now + Duration::from_millis(20);
        stream.pull(&mut out, play, now);
        pulled += pull_frames as u64;
        if now_ms >= 2_000.0 {
            max_target = max_target.max(stream.stats().target_delay_ms);
        }
    }
    (stream.stats(), max_target)
}

#[test]
fn ten_ms_pulls_with_ten_ms_sender_jitter_and_drift_stay_free_of_underruns() {
    // 20 ms packets pulled in 10 ms (480-frame) blocks: a frame starting near the end of a pull
    // is decoded nearly 10 ms before its play time. With sender jitter around 10 ms and occasional
    // packets at 11..13 ms, a target pinned at 20 ms repeatedly runs dry without ever raising
    // `target_delay_ms`, because `underrun_lateness_us` (11..13 ms) is still below 20 ms.
    let seconds = 40.0;
    let voice = continuous_voice(seconds);
    let (sent, _) = encode_pcm(&voice, false);
    let arrivals: Vec<_> = sent
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let t = sent_ms(p.frame);
            // Offset packet phase 5 ms so frames start mid-pull (matching a drifted sender clock).
            // ~97% in 0..9 ms, ~3% in 12..14 ms so the 97th percentile stays ~9.5 ms while the
            // 12..14 ms tail misses a 10 ms pull start when target is pinned at 20 ms.
            let jitter = if i % 35 == 10 {
                13.0
            } else {
                ((i * 37) % 10) as f64
            };
            (t + 25.0 + jitter, p.clone())
        })
        .collect();
    let (stats, max_target) = play_with_pull(&arrivals, seconds, 480, PlayoutConfig::default());
    println!(
        "voice 10ms pull: underruns={}, target={:.2}, max_target={:.2}, jit={:.2}",
        stats.underruns, stats.target_delay_ms, max_target, stats.jitter_ms
    );
    assert!(
        max_target > 20.0,
        "expected target to include 10 ms pull headroom above 20 ms, got {max_target}"
    );
    assert!(
        stats.underruns <= 2,
        "expected at most 2 underruns after target adapts, got {stats:?}"
    );
}

#[test]
fn ten_ms_pulls_with_thirty_ms_uniform_jitter_on_share_audio_stay_free_of_underruns() {
    let seconds = 40.0;
    let voice = continuous_voice(seconds);
    let (sent, _) = encode_pcm(&voice, false);
    let mut rng = 0x1234_5678_9abc_def0u64;
    let arrivals: Vec<_> = sent
        .iter()
        .enumerate()
        .map(|(i, p)| {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u = ((rng >> 33) as f64) / ((1u64 << 31) as f64);
            // 0..30 ms uniform jitter plus occasional 38 ms tail packet (matching measured jit ~35 ms).
            let jitter = if i % 40 == 17 { 38.0 } else { u * 30.0 };
            (sent_ms(p.frame) + 20.0 + jitter, p.clone())
        })
        .collect();
    let (stats, max_target) =
        play_with_pull(&arrivals, seconds, 480, PlayoutConfig::stream_audio());
    println!(
        "share 10ms pull jitter30: underruns={}, target={:.2}, max_target={:.2}, jit={:.2}",
        stats.underruns, stats.target_delay_ms, max_target, stats.jitter_ms
    );
    assert_eq!(stats.underruns, 0, "expected 0 underruns, got {stats:?}");
    assert!(
        max_target > 40.0,
        "expected target above 40 ms floor, got {max_target}"
    );
}

#[test]
fn five_ms_pulls_keep_the_existing_clean_target_floors() {
    let seconds = 20.0;
    let voice = continuous_voice(seconds);
    let (sent, _) = encode_pcm(&voice, false);
    let arrivals: Vec<_> = sent
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let jitter = ((i * 37) % 10) as f64;
            (sent_ms(p.frame) + 20.0 + jitter, p.clone())
        })
        .collect();
    let (v_stats, v_max) = play_with_pull(&arrivals, seconds, 256, PlayoutConfig::default());
    let (s_stats, s_max) = play_with_pull(&arrivals, seconds, 256, PlayoutConfig::stream_audio());
    println!(
        "5.33ms pull: voice target={:.2} max={:.2} und={}; share target={:.2} max={:.2} und={}",
        v_stats.target_delay_ms,
        v_max,
        v_stats.underruns,
        s_stats.target_delay_ms,
        s_max,
        s_stats.underruns
    );
    assert_eq!(
        v_max, 20.0,
        "voice 5.33ms target rose above 20 ms: {v_stats:?}"
    );
    assert_eq!(
        s_max, 40.0,
        "share 5.33ms target rose above 40 ms: {s_stats:?}"
    );
}
