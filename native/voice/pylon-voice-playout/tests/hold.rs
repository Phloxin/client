// The sound of a stream (a share's) as the playout plays it: its own configuration, the hold
// that keeps it waiting for its picture (reached and let go without a gap or a click), and the
// sender's timestamp each pull starts with, which the picture is synced to.

mod common;

use std::time::{Duration, Instant};

use common::*;
use pylon_voice_playout::{
    FrameEvent, FrameKind, PlayedSample, PlayoutConfig, PlayoutStats, PlayoutStream,
};

const PULL: usize = 480;
/// Each pull plays this long after it happens (the output's latency).
const LEAD_MS: f64 = 20.0;

/// What a stream played, pull by pull.
struct Run {
    /// The left channel.
    output: Vec<f32>,
    events: Vec<FrameEvent>,
    /// After each pull: its time (ms, on the arrival clock), the stats, and what it reported
    /// playing with the play time it was given.
    pulls: Vec<(f64, PlayoutStats, Option<PlayedSample>, Instant)>,
}

impl Run {
    /// The stats after the first pull at or after `ms`.
    fn at(&self, ms: f64) -> PlayoutStats {
        self.pulls.iter().find(|p| p.0 >= ms).map(|p| p.1).unwrap()
    }

    /// The first pull time from `from_ms` on at which the delay is at least `delay_ms`.
    fn delay_reached(&self, from_ms: f64, delay_ms: f32) -> Option<f64> {
        self.pulls
            .iter()
            .filter(|p| p.0 >= from_ms)
            .find(|p| p.1.current_delay_ms >= delay_ms)
            .map(|p| p.0 - from_ms)
    }

    /// The first pull time from `from_ms` on at which the delay is at most `delay_ms`.
    fn delay_back(&self, from_ms: f64, delay_ms: f32) -> Option<f64> {
        self.pulls
            .iter()
            .filter(|p| p.0 >= from_ms)
            .find(|p| p.1.current_delay_ms <= delay_ms)
            .map(|p| p.0 - from_ms)
    }

    /// The kinds of the frames made from `from_ms` to `to_ms` of output.
    fn kinds(&self, from_ms: f64, to_ms: f64) -> Vec<FrameKind> {
        let (from, to) = ((from_ms * 48.0) as u64, (to_ms * 48.0) as u64);
        let mut kinds: Vec<FrameKind> = self
            .events
            .iter()
            .filter(|e| e.position >= from && e.position < to)
            .map(|e| e.kind)
            .collect();
        kinds.sort_by_key(|k| *k as u8);
        kinds.dedup();
        kinds
    }
}

/// Plays `arrivals` (ms from the start) through a stream of `config`, pulled 480 frames at a time,
/// the stream held at `hold(ms)` before the pull at `ms`.
fn run(
    arrivals: &[(f64, Sent)],
    seconds: f64,
    config: PlayoutConfig,
    hold: impl Fn(f64) -> Duration,
) -> Run {
    let mut order: Vec<&(f64, Sent)> = arrivals.iter().collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut stream = PlayoutStream::new(config).unwrap();
    let start = Instant::now();
    let mut out = vec![0f32; PULL * 2];
    let mut run = Run {
        output: Vec::new(),
        events: Vec::new(),
        pulls: Vec::new(),
    };
    let mut next = 0;
    let mut pulled = 0u64;
    while (pulled as f64) < seconds * RATE as f64 {
        let now_ns = pulled * 1_000_000_000 / RATE as u64;
        let now_ms = now_ns as f64 / 1e6;
        while let Some((arrival, packet)) = order.get(next) {
            if *arrival > now_ms {
                break;
            }
            stream.insert(
                packet.packet(),
                start + Duration::from_nanos((arrival * 1e6) as u64),
            );
            next += 1;
        }
        stream.set_hold(hold(now_ms));
        let now = start + Duration::from_nanos(now_ns);
        let play = now + Duration::from_secs_f64(LEAD_MS / 1000.0);
        stream.pull(&mut out, play, now);
        run.output.extend(out.chunks(2).map(|pair| pair[0]));
        while let Some(event) = stream.next_event() {
            run.events.push(event);
        }
        run.pulls
            .push((now_ms, stream.stats(), stream.played(), play));
        pulled += PULL as u64;
    }
    run
}

/// The largest step from one sample to the next.
fn largest_step(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max)
}

/// 120 ms held from 3 s to 10 s.
fn held_3_to_10(ms: f64) -> Duration {
    if (3_000.0..10_000.0).contains(&ms) {
        Duration::from_millis(120)
    } else {
        Duration::ZERO
    }
}

#[test]
fn a_streams_sound_keeps_a_40_ms_floor_where_a_voice_comes_down_to_20() {
    let (sent, _) = encode_pcm(&steady_tone(440.0, 12.0), false);
    let arrivals = on_time(&sent, 20.0);
    let voice = run(&arrivals, 12.0, PlayoutConfig::default(), |_| {
        Duration::ZERO
    });
    let stream = run(&arrivals, 12.0, PlayoutConfig::stream_audio(), |_| {
        Duration::ZERO
    });
    let (voice, stream) = (voice.at(11_000.0), stream.at(11_000.0));
    println!("voice {voice:?}\nstream {stream:?}");
    assert_eq!(voice.target_delay_ms, 20.0);
    assert_eq!(stream.target_delay_ms, 40.0);
    assert!(stream.current_delay_ms >= 39.0, "{stream:?}");
    assert_eq!(PlayoutConfig::stream_audio().min_target_ms, 40);
}

#[test]
fn a_hold_lifts_a_tones_delay_to_its_floor_without_a_gap_or_a_click_and_its_release_lets_it_fall_back()
 {
    let (sent, _) = encode_pcm(&steady_tone(440.0, 16.0), false);
    let played = run(
        &on_time(&sent, 20.0),
        16.0,
        PlayoutConfig::stream_audio(),
        held_3_to_10,
    );
    let before = played.at(2_900.0);
    let during = played.at(6_000.0);
    let after = played.at(15_000.0);
    println!("before {before:?}\nduring {during:?}\nafter {after:?}");
    assert_eq!(before.target_delay_ms, 40.0);
    assert!(before.current_delay_ms < 60.0, "{before:?}");
    // Held: the target is the floor, 80 ms of it the hold's, and the delay reaches it within a
    // second, by repeated periods (no more than about a third of the output meanwhile).
    assert_eq!(during.target_delay_ms, 120.0);
    assert_eq!(during.hold_ms, 80.0);
    let reached = played.delay_reached(3_000.0, 118.0).unwrap();
    println!("reached in {reached} ms");
    assert!(reached <= 1_000.0, "{reached}");
    let added = played.at(3_000.0 + reached + 20.0).expanded_ms - before.expanded_ms;
    assert!(added >= 70.0, "{added}");
    assert!(
        added <= 0.35 * (reached + 20.0) + 15.0,
        "{added} in {reached} ms"
    );
    // Without a gap: from the start of the hold to well after it was reached, only the sender's
    // frames as decoded or with periods repeated, and no step in the waveform beyond the tone's
    // own.
    let lifting = played.kinds(3_000.0 + LEAD_MS, 3_000.0 + reached + 500.0);
    assert_eq!(
        lifting,
        [FrameKind::Decoded, FrameKind::Expanded],
        "{lifting:?}"
    );
    let own = largest_step(&played.output[48 * 2_000..48 * 2_900]);
    let around = largest_step(&played.output[48 * 3_000..48 * (3_000 + reached as usize + 500)]);
    assert!(around <= own * 1.2, "{around} against {own}");
    // It stays there while held.
    assert!(
        during.current_delay_ms >= 118.0 && during.current_delay_ms <= 120.0 + 15.0,
        "{during:?}"
    );
    // Let go at 10 s: the target is the natural one again and the delay comes back within a
    // period of it, by periods taken out, again with no gap and no step.
    assert_eq!(after.target_delay_ms, 40.0);
    assert_eq!(after.hold_ms, 0.0);
    let back = played.delay_back(10_000.0, 40.0 + 15.0).unwrap();
    println!("back in {back} ms");
    assert!(back <= 2_000.0, "{back}");
    let falling = played.kinds(10_000.0 + LEAD_MS, 10_000.0 + back + 500.0);
    assert_eq!(
        falling,
        [FrameKind::Decoded, FrameKind::Accelerated],
        "{falling:?}"
    );
    let around = largest_step(&played.output[48 * 10_000..48 * (10_000 + back as usize + 500)]);
    assert!(around <= own * 1.2, "{around} against {own}");
}

#[test]
fn a_hold_lifts_the_delay_of_music_that_seldom_has_a_clean_period_to_its_floor_without_a_gap() {
    let (sent, _) = encode_pcm(&music(16.0, 5), false);
    let played = run(
        &on_time(&sent, 20.0),
        16.0,
        PlayoutConfig::stream_audio(),
        held_3_to_10,
    );
    let before = played.at(2_900.0);
    let during = played.at(6_000.0);
    println!("before {before:?}\nduring {during:?}");
    // Periods were looked for and refused, and the hold was reached all the same, a second or
    // more sooner than the same music reaches it with clean periods alone: the best period
    // repeated once none had been clean for a while is what reaches it.
    let reached = played.delay_reached(3_000.0, 118.0).unwrap();
    println!("reached in {reached} ms");
    assert!(reached <= 1_500.0, "{reached}");
    assert!(
        during.stretch_refused > before.stretch_refused + 5,
        "{during:?}"
    );
    assert!(during.current_delay_ms <= 120.0 + 15.0, "{during:?}");
    let clean_only = run(
        &on_time(&sent, 20.0),
        16.0,
        PlayoutConfig {
            hold_unclean_after_ms: u32::MAX,
            ..PlayoutConfig::stream_audio()
        },
        held_3_to_10,
    );
    let slow = clean_only.delay_reached(3_000.0, 118.0);
    println!("clean periods only: reached in {slow:?} ms");
    assert!(
        slow.is_none_or(|slow| slow >= reached + 1_000.0),
        "{slow:?}"
    );
    // No gap: nothing but the sender's frames, as decoded or with periods repeated.
    let lifting = played.kinds(3_000.0 + LEAD_MS, 3_000.0 + reached + 500.0);
    assert_eq!(
        lifting,
        [FrameKind::Decoded, FrameKind::Expanded],
        "{lifting:?}"
    );
    // Let go: it comes down as any excess does (periods taken out where they are clean, a frame
    // dropped now and then where none is), to within 60 ms of the target at the most.
    let after = played.at(15_500.0);
    println!("after {after:?}");
    assert_eq!(after.target_delay_ms, 40.0);
    assert!(after.current_delay_ms <= 40.0 + 60.0 + 20.0, "{after:?}");
}

#[test]
fn a_hold_that_comes_before_the_first_packet_is_reached_by_waiting_not_by_stretching() {
    let (sent, _) = encode_pcm(&steady_tone(440.0, 4.0), false);
    let played = run(
        &on_time(&sent, 20.0),
        4.0,
        PlayoutConfig::stream_audio(),
        |_| Duration::from_millis(150),
    );
    let stats = played.at(3_000.0);
    println!("{stats:?}");
    assert!(
        stats.current_delay_ms >= 149.0 && stats.current_delay_ms <= 151.0,
        "{stats:?}"
    );
    assert_eq!(stats.periods_repeated, 0);
    assert_eq!(stats.hold_ms, 150.0 - 40.0);
}

#[test]
fn a_hold_is_at_most_a_second() {
    let mut stream = PlayoutStream::new(PlayoutConfig::stream_audio()).unwrap();
    stream.set_hold(Duration::from_secs(5));
    assert_eq!(stream.stats().target_delay_ms, 1_000.0);
    stream.set_hold(Duration::ZERO);
    assert_eq!(stream.stats().target_delay_ms, 40.0);
}

/// The output's last event that covers `position` (frames taken out or jumped over are not in
/// the output).
fn event_at(events: &[FrameEvent], position: u64) -> Option<&FrameEvent> {
    events
        .iter()
        .filter(|e| !matches!(e.kind, FrameKind::Dropped | FrameKind::Skipped))
        .rfind(|e| e.position <= position && position < e.position + u64::from(e.samples))
}

/// Checks each pull's report against the frame its first sample was made from: exact in a frame
/// as decoded, within a frame where periods were taken out or repeated, nothing off the sender's
/// timeline. How many pulls were checked with a timestamp.
fn check_played(played: &Run, name: &str) -> usize {
    let mut checked = 0;
    for (n, (_, _, sample, play)) in played.pulls.iter().enumerate() {
        let position = (n * PULL) as u64;
        let event = event_at(&played.events, position)
            .unwrap_or_else(|| panic!("{name}: no event at {position}"));
        let on_timeline = matches!(
            event.kind,
            FrameKind::Decoded
                | FrameKind::Accelerated
                | FrameKind::Expanded
                | FrameKind::Recovered
        ) || (event.kind == FrameKind::Concealed && event.timestamp.is_some());
        match sample {
            Some(sample) => {
                assert!(on_timeline, "{name}: {sample:?} reported in {event:?}");
                assert_eq!(sample.plays_at, *play, "{name}");
                let expected = event.timestamp.unwrap() + (position - event.position) as i64;
                let off = i64::from(sample.timestamp.wrapping_sub(expected as u32) as i32);
                if event.kind == FrameKind::Decoded {
                    assert_eq!(off, 0, "{name}: pull {n} in {event:?}");
                } else {
                    assert!(off.abs() <= FRAME as i64, "{name}: {off} in {event:?}");
                }
                checked += 1;
            }
            None => assert!(
                matches!(
                    event.kind,
                    FrameKind::Comfort
                        | FrameKind::Silence
                        | FrameKind::Inserted
                        | FrameKind::Concealed
                ),
                "{name}: nothing reported in {event:?}"
            ),
        }
    }
    checked
}

#[test]
fn each_pull_reports_the_senders_timestamp_its_first_sample_was_made_from() {
    // A tone held and let go (periods repeated and taken out), and talk with DTX over a lossy,
    // jittery path (silences, concealment, comfort noise).
    let (tone, _) = encode_pcm(&steady_tone(440.0, 14.0), false);
    let held = run(
        &on_time(&tone, 20.0),
        14.0,
        PlayoutConfig::stream_audio(),
        held_3_to_10,
    );
    let (talk, _) = encode_talk(20.0, true, 7);
    let mut path = Path::new(
        Network {
            base_ms: 20.0,
            jitter: Jitter::HalfNormal { sigma_ms: 15.0 },
            loss: Loss::Random(0.05),
            duplicate: 0.0,
        },
        11,
    );
    let mut times = Vec::new();
    let mut arrivals = Vec::new();
    for packet in &talk {
        path.carry(sent_ms(packet.frame), &mut times);
        arrivals.extend(times.iter().map(|t| (*t, packet.clone())));
    }
    let talked = run(&arrivals, 20.0, PlayoutConfig::default(), |_| {
        Duration::ZERO
    });
    let stats = talked.pulls.last().unwrap().1;
    println!("{stats:?}");
    assert!(stats.lost > 0 && stats.comfort_ms > 0.0, "{stats:?}");
    let (held, talked) = (
        check_played(&held, "held tone"),
        check_played(&talked, "talk"),
    );
    println!("checked {held} and {talked} pulls");
    assert!(held > 1_300 && talked > 500, "{held} {talked}");
}

/// The app's share sound as its encoder makes it: stereo, music, 128 kbps, in-band FEC asked.
fn encode_share(pcm: &[f32]) -> Vec<Sent> {
    use opusic_sys as sys;
    let mut error = 0;
    // SAFETY: libopus allocates the state; `error` is written.
    let raw = unsafe {
        sys::opus_encoder_create(RATE as i32, 2, sys::OPUS_APPLICATION_AUDIO, &mut error)
    };
    assert_eq!(error, sys::OPUS_OK);
    for (request, value) in [
        (sys::OPUS_SET_BITRATE_REQUEST, 128_000),
        (sys::OPUS_SET_INBAND_FEC_REQUEST, 1),
        (
            sys::OPUS_SET_MAX_BANDWIDTH_REQUEST,
            sys::OPUS_BANDWIDTH_FULLBAND,
        ),
    ] {
        // SAFETY: a setter request with its integer argument on a live encoder.
        assert_eq!(
            unsafe { sys::opus_encoder_ctl(raw, request, value) },
            sys::OPUS_OK
        );
    }
    let stereo: Vec<f32> = pcm.iter().flat_map(|s| [*s, *s]).collect();
    let mut out = vec![0u8; 1500];
    let sent = stereo
        .as_chunks::<{ FRAME * 2 }>()
        .0
        .iter()
        .enumerate()
        .map(|(frame, chunk)| {
            // SAFETY: `chunk` holds FRAME stereo samples, `out` 1500 bytes.
            let len = unsafe {
                sys::opus_encode_float(raw, chunk.as_ptr(), FRAME as i32, out.as_mut_ptr(), 1500)
            };
            assert!(len > 0, "opus encode: {len}");
            Sent {
                frame: frame as u64,
                seq: FIRST_SEQ + frame as u64,
                timestamp: FIRST_TS.wrapping_add((frame * FRAME) as u32),
                marker: false,
                payload: out[..len as usize].to_vec(),
            }
        })
        .collect();
    // SAFETY: created above, destroyed once.
    unsafe { sys::opus_encoder_destroy(raw) };
    sent
}

/// The level of each 10 ms of `samples`, in dB.
fn levels_10ms(samples: &[f32]) -> Vec<f64> {
    samples
        .chunks(RATE / 100)
        .map(|w| {
            let power = w.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / w.len() as f64;
            10.0 * power.max(1e-12).log10()
        })
        .collect()
}

/// Runs of 10 ms windows at least `down_db` under the clean run's level: (first window, length).
fn runs_down(clean: &[f64], lossy: &[f64], down_db: f64) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, (c, l)) in clean.iter().zip(lossy).enumerate().skip(100) {
        if *l <= c - down_db {
            match runs.last_mut() {
                Some((start, len)) if *start + *len == i => *len += 1,
                _ => runs.push((i, 1)),
            }
        }
    }
    runs
}

#[test]
fn a_shares_tone_through_10_percent_loss_is_never_6_db_down_held_or_not_and_10_ms_concealment_calls_fade_faster_than_20_ms_ones()
 {
    let tone = steady_tone(1_000.0, 40.0);
    let sent = encode_share(&tone);
    let fec = sent.iter().filter(|p| opus_has_lbrr(&p.payload)).count();
    let mut rng = Rng::new(0x10_10_10);
    let kept: Vec<Sent> = sent.iter().filter(|_| !rng.chance(0.10)).cloned().collect();
    let lost = sent.len() - kept.len();
    let clean = run(
        &on_time(&sent, 20.0),
        40.0,
        PlayoutConfig::stream_audio(),
        |_| Duration::ZERO,
    );
    let lossy = run(
        &on_time(&kept, 20.0),
        40.0,
        PlayoutConfig::stream_audio(),
        |_| Duration::ZERO,
    );
    let (clean_db, lossy_db) = (levels_10ms(&clean.output), levels_10ms(&lossy.output));
    let dips = runs_down(&clean_db, &lossy_db, 6.0);
    let dropouts = runs_down(&clean_db, &lossy_db, 20.0);
    let last = lossy.pulls.last().unwrap().1;
    println!(
        "packets {} (with LBRR {fec}), lost {lost}; the stream's own: lost {}, recovered {}, concealed {} ms, underruns {}",
        sent.len(),
        last.lost,
        last.fec_recovered,
        last.concealed_ms,
        last.underruns
    );
    let worst = |played: &[f64]| {
        clean_db
            .iter()
            .zip(played)
            .skip(100)
            .map(|(c, l)| l - c)
            .fold(0.0, f64::min)
    };
    println!(
        "10 % loss: the worst 10 ms against the clean run {:.1} dB",
        worst(&lossy_db)
    );
    println!(
        "dips (>6 dB down): {} ({} ms in all); dropouts (>20 dB down): {} ({} ms, longest {} ms)",
        dips.len(),
        dips.iter().map(|(_, n)| n * 10).sum::<usize>(),
        dropouts.len(),
        dropouts.iter().map(|(_, n)| n * 10).sum::<usize>(),
        dropouts.iter().map(|(_, n)| n * 10).max().unwrap_or(0)
    );
    for (start, len) in dips.iter().take(12) {
        let (from, to) = (*start as f64 * 10.0, (*start + *len) as f64 * 10.0);
        let worst = (*start..*start + *len)
            .map(|i| lossy_db[i] - clean_db[i])
            .fold(0.0, f64::min);
        println!(
            "  dip at {from:.0} ms, {} ms, {worst:.1} dB: {:?}",
            len * 10,
            lossy.kinds(from, to)
        );
    }

    // The same tone and the same losses with the hold the share's picture put on its sound in
    // the measured 10 % row, second by second (the stream's target delay as its stats gave it).
    const HELD: [f64; 40] = [
        40.0, 40.0, 99.7, 116.8, 116.8, 132.1, 135.3, 126.0, 115.5, 111.9, 98.6, 111.5, 114.5,
        118.8, 121.8, 121.8, 102.3, 80.9, 90.8, 81.3, 67.6, 57.6, 77.7, 78.4, 103.1, 112.8, 112.8,
        106.7, 106.7, 107.0, 84.9, 95.5, 105.1, 105.1, 108.3, 91.8, 82.6, 53.6, 80.3, 42.7,
    ];
    let held = |ms: f64| {
        let s = (ms / 1000.0).clamp(0.0, 38.999);
        let (i, f) = (s.floor() as usize, s.fract());
        let target = HELD[i] + (HELD[i + 1] - HELD[i]) * f;
        if target > 40.0 {
            Duration::from_micros((target * 1000.0) as u64)
        } else {
            Duration::ZERO
        }
    };
    for (name, packets) in [("held, no loss", &sent), ("held, 10 % loss", &kept)] {
        let played = run(
            &on_time(packets, 20.0),
            40.0,
            PlayoutConfig::stream_audio(),
            held,
        );
        let played_db = levels_10ms(&played.output);
        let dips = runs_down(&clean_db, &played_db, 6.0);
        let dropouts = runs_down(&clean_db, &played_db, 20.0);
        let last = played.pulls.last().unwrap().1;
        println!(
            "{name}: worst 10 ms {:.1} dB; dips {} ({} ms), dropouts {} ({} ms, longest {} ms); lost {}, concealed {} ms, underruns {}",
            worst(&played_db),
            dips.len(),
            dips.iter().map(|(_, n)| n * 10).sum::<usize>(),
            dropouts.len(),
            dropouts.iter().map(|(_, n)| n * 10).sum::<usize>(),
            dropouts.iter().map(|(_, n)| n * 10).max().unwrap_or(0),
            last.lost,
            last.concealed_ms,
            last.underruns
        );
        for (start, len) in dips.iter().take(8) {
            let (from, to) = (*start as f64 * 10.0, (*start + *len) as f64 * 10.0);
            let worst = (*start..*start + *len)
                .map(|i| played_db[i] - clean_db[i])
                .fold(0.0, f64::min);
            println!(
                "  dip at {from:.0} ms, {} ms, {worst:.1} dB: {:?}",
                len * 10,
                played.kinds(from, to)
            );
        }
        assert!(
            worst(&played_db) > -6.0,
            "{name}: {:.1} dB",
            worst(&played_db)
        );
    }

    // The decoder alone: a clean second of the tone, then 60 ms of loss concealed in 10 ms calls
    // and in 20 ms calls, each 10 ms's level against the tone's.
    let tone_db = levels_10ms(&clean.output[RATE * 2..RATE * 3])
        .iter()
        .sum::<f64>()
        / 100.0;
    let mut by_step = Vec::new();
    for step in [480usize, 960] {
        let mut decoder = pylon_voice_playout::OpusDecoder::new().unwrap();
        let mut out = vec![0f32; FRAME * 2];
        for packet in &sent[..50] {
            decoder.decode(&packet.payload, &mut out).unwrap();
        }
        let mut concealed = Vec::new();
        let mut chunk = vec![0f32; step * 2];
        while concealed.len() < 60 * 48 {
            let made = decoder.conceal(&mut chunk).unwrap();
            concealed.extend(chunk[..made * 2].chunks(2).map(|pair| pair[0]));
        }
        let levels: Vec<f64> = levels_10ms(&concealed)
            .iter()
            .map(|l| l - tone_db)
            .collect();
        println!(
            "concealed in {} ms calls, each 10 ms against the tone (dB): {levels:.1?}",
            step / 48
        );
        by_step.push(levels);
    }
    // No in-band FEC at this rate: every loss is concealed.
    assert_eq!(fec, 0);
    assert!(worst(&lossy_db) > -6.0, "{:.1} dB", worst(&lossy_db));
    // The decoder fades its concealment by each call after the first, so 10 ms calls fade faster.
    assert!(by_step[0][2] < by_step[1][2] - 1.0, "{by_step:?}");
    assert!(by_step.iter().flatten().all(|l| *l > -10.0), "{by_step:?}");
}

/// Whether an Opus packet carries in-band FEC (LBRR) for the frame before it.
fn opus_has_lbrr(packet: &[u8]) -> bool {
    pylon_voice_playout::opus::packet_has_fec(packet)
}
