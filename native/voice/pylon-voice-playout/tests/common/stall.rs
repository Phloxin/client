// A share's sound through stalls of its sender: stereo sound encoded as the app encodes a share
// (128 kb/s, stereo, 20 ms frames), the packets due during a stall all leaving at its end (late,
// none lost), carried by a seeded network, and pulled 10 ms at a time on a driven clock. Read off
// each run: the lag from the sender to the ear pull by pull, and every place where the stream put
// a skip or a repeat into the sound, with its size and how loud the sound was there.

use std::time::{Duration, Instant};

use opusic_sys as sys;
use pylon_voice_playout::{PlayoutConfig, PlayoutStats, PlayoutStream};

use super::{FIRST_SEQ, FIRST_TS, FRAME, Network, Path, RATE, Sent, music, sent_ms, steady_tone};

/// Frames per pull: 10 ms.
pub const PULL: usize = 480;
/// Each pull plays this long after it happens (the output's latency).
pub const LEAD_MS: f64 = 20.0;

/// A share's sound as sent, with the clean stereo source it was made from.
pub struct ShareSound {
    pub sent: Vec<Sent>,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

/// Stereo music: two `Music` voices of different seeds, each mostly on one side, so the two
/// channels differ but share much of their sound, as a mix does.
pub fn stereo_music(seconds: f64, seed: u64) -> ShareSound {
    let (a, b) = (music(seconds, seed), music(seconds, seed + 1));
    let left: Vec<f32> = a.iter().zip(&b).map(|(a, b)| 0.8 * a + 0.35 * b).collect();
    let right: Vec<f32> = a.iter().zip(&b).map(|(a, b)| 0.35 * a + 0.8 * b).collect();
    let sent = encode_share(&left, &right);
    ShareSound { sent, left, right }
}

/// Music that does have clean periods, as a bass or synth line does: a note every 400 ms whose
/// harmonics are whole multiples of it (every root above 67 Hz, so its period fits the longest
/// period a cut takes out, 15 ms), with an attack and a decay, the two sides weighting its
/// harmonics differently, and a noise hi-hat every 200 ms, louder on the left.
pub fn stereo_notes(seconds: f64, seed: u64) -> ShareSound {
    const ROOTS: [f64; 5] = [110.0, 123.47, 130.81, 146.83, 164.81];
    let mut rng = super::Rng::new(seed ^ 0x6E07);
    let len = (seconds * RATE as f64) as usize;
    let (mut left, mut right) = (vec![0f32; len], vec![0f32; len]);
    let note = RATE * 2 / 5;
    let (mut root, mut phase, mut hat) = (ROOTS[0], 0.0f64, 0.0f64);
    for i in 0..len {
        if i % note == 0 {
            root = ROOTS[(rng.next_u64() % ROOTS.len() as u64) as usize];
        }
        if i % (note / 2) == 0 {
            hat = 1.0;
        }
        let age = (i % note) as f64;
        let envelope = (age / (0.01 * RATE as f64)).min(1.0)
            * (0.5 + 0.5 * (-age / (0.2 * RATE as f64)).exp());
        let (mut l, mut r) = (0.0, 0.0);
        for h in 1..=6 {
            let s = (phase * h as f64).sin();
            l += s / h as f64;
            r += s / (h as f64).powf(1.5);
        }
        let noise = hat * 0.04 * (rng.uniform() * 2.0 - 1.0);
        left[i] = (0.12 * envelope * l + noise) as f32;
        right[i] = (0.12 * envelope * r + 0.5 * noise) as f32;
        phase = (phase + std::f64::consts::TAU * root / RATE as f64) % std::f64::consts::TAU;
        hat *= (-1.0 / (0.015 * RATE as f64)).exp();
    }
    let sent = encode_share(&left, &right);
    ShareSound { sent, left, right }
}

/// A steady 1 kHz tone on both channels: clean periods everywhere, the easiest sound to scale.
pub fn stereo_tone(seconds: f64) -> ShareSound {
    let tone = steady_tone(1_000.0, seconds);
    let sent = encode_share(&tone, &tone);
    ShareSound {
        sent,
        left: tone.clone(),
        right: tone,
    }
}

/// The app's share sound as its encoder makes it: stereo, 128 kb/s, in-band FEC asked for,
/// full band, 20 ms frames.
pub fn encode_share(left: &[f32], right: &[f32]) -> Vec<Sent> {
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
    let stereo: Vec<f32> = left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).collect();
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

/// Stall starts every `every_ms` from `first_ms` until `until_ms`.
pub fn every(first_ms: f64, every_ms: f64, until_ms: f64) -> Vec<f64> {
    let mut starts = Vec::new();
    let mut at = first_ms;
    while at < until_ms {
        starts.push(at);
        at += every_ms;
    }
    starts
}

/// When each packet arrives: a packet due while the sender is stalled (from a start in `stalls`
/// for `stall_ms`) leaves at the stall's end; the network then carries it as it carries any.
pub fn arrivals(
    sent: &[Sent],
    stalls: &[f64],
    stall_ms: f64,
    network: Network,
    seed: u64,
) -> Vec<(f64, Sent)> {
    let mut path = Path::new(network, seed);
    let mut times = Vec::new();
    let mut out = Vec::new();
    for packet in sent {
        let due = sent_ms(packet.frame);
        let leaves = stalls
            .iter()
            .find(|start| due >= **start && due < **start + stall_ms)
            .map_or(due, |start| start + stall_ms);
        path.carry(leaves, &mut times);
        out.extend(times.iter().map(|t| (*t, packet.clone())));
    }
    out
}

/// One pull: its time on the arrival clock (ms), the stream's stats after it, and the lag from
/// the sender to the ear of its first sample (its play time less the time the sender captured
/// it), when that sample was the sender's.
#[derive(Clone, Copy, Debug)]
pub struct Pull {
    pub ms: f64,
    pub stats: PlayoutStats,
    pub lag_ms: Option<f64>,
}

pub struct ShareRun {
    pub pulls: Vec<Pull>,
}

/// Plays `arrivals` (ms from the start) through a stream of `config` for `seconds`.
pub fn play_share(arrivals: &[(f64, Sent)], seconds: f64, config: PlayoutConfig) -> ShareRun {
    let mut order: Vec<&(f64, Sent)> = arrivals.iter().collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut stream = PlayoutStream::new(config).unwrap();
    let start = Instant::now();
    let mut out = vec![0f32; PULL * 2];
    let mut pulls = Vec::new();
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
        let now = start + Duration::from_nanos(now_ns);
        let play = now + Duration::from_secs_f64(LEAD_MS / 1000.0);
        stream.pull(&mut out, play, now);
        let lag_ms = stream.played().map(|played| {
            let captured = f64::from(played.timestamp.wrapping_sub(FIRST_TS)) / 48.0;
            now_ms + LEAD_MS - captured
        });
        pulls.push(Pull {
            ms: now_ms,
            stats: stream.stats(),
            lag_ms,
        });
        pulled += PULL as u64;
    }
    ShareRun { pulls }
}

/// What put a skip (time taken out of the sound) or a repeat (time put in) into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Pitch periods taken out (accelerate).
    PeriodsOut,
    /// Pitch periods played twice (expand).
    PeriodsIn,
    /// A whole frame dropped.
    FrameDropped,
    /// Audio jumped over to reach the target.
    Jumped,
    /// Concealment played while the next packet was late: the stream ran dry.
    RanDry,
    /// Silence taken out or added.
    SilenceOut,
    SilenceIn,
}

/// One place where the stream changed the sound's timing, within one pull: what did it, how many
/// places (cuts) it was made of, how much in all (ms; negative for time taken out, positive for
/// time put in), and the level of the source there against the source's median level (dB).
#[derive(Clone, Copy, Debug)]
pub struct Discontinuity {
    pub at_ms: f64,
    pub cause: Cause,
    pub count: u64,
    pub total_ms: f64,
    pub level_db: f64,
}

impl Discontinuity {
    /// The largest single place it can have been: the whole of it when it was one cut, the mean
    /// of several otherwise (no cut of accelerate is longer than 15 ms).
    pub fn single_ms(&self) -> f64 {
        self.total_ms.abs() / self.count.max(1) as f64
    }

    /// In sound within 6 dB of the source's median level or louder.
    pub fn loud(&self) -> bool {
        self.level_db >= -6.0
    }
}

/// Each 20 ms of the source's level (both channels, dB), and their median.
pub struct Levels {
    db: Vec<f64>,
    median: f64,
}

impl Levels {
    pub fn of(sound: &ShareSound) -> Levels {
        let step = RATE / 50;
        let db: Vec<f64> = sound
            .left
            .chunks(step)
            .zip(sound.right.chunks(step))
            .map(|(l, r)| {
                let power = l
                    .iter()
                    .chain(r)
                    .map(|s| f64::from(*s).powi(2))
                    .sum::<f64>()
                    / (l.len() + r.len()) as f64;
                10.0 * power.max(1e-12).log10()
            })
            .collect();
        let mut sorted = db.clone();
        sorted.sort_by(f64::total_cmp);
        let median = sorted[sorted.len() / 2];
        Levels { db, median }
    }

    /// The source's level at `captured_ms` on the sender's timeline, against its median.
    pub fn at(&self, captured_ms: f64) -> f64 {
        let i = (captured_ms / 20.0).max(0.0) as usize;
        self.db
            .get(i)
            .map_or(f64::NEG_INFINITY, |db| db - self.median)
    }
}

/// What one sender stall did to the sound.
#[derive(Debug)]
pub struct Descent {
    /// The lag before the stall (the median of the 2 s before it), and the highest after it.
    pub before_ms: f64,
    pub peak_ms: f64,
    /// The lag at the stall's end and each second after it (`None`: no sample of the sender's
    /// played at that pull).
    pub each_second: Vec<Option<f64>>,
    /// From the stall's end until the lag is within 20 ms of where it was and stays so for a
    /// second.
    pub back_ms: Option<f64>,
    /// From the stall's end until the target is back to where it was before the stall.
    pub target_back_ms: Option<f64>,
    /// Every change the stream made to the sound's timing from the stall's start until half a
    /// second after the lag was back (or the run's end).
    pub changes: Vec<Discontinuity>,
}

impl Descent {
    /// The largest single skip or repeat, in ms.
    pub fn largest_ms(&self) -> f64 {
        self.changes
            .iter()
            .map(Discontinuity::single_ms)
            .fold(0.0, f64::max)
    }

    /// The largest single skip or repeat in loud sound, in ms.
    pub fn largest_loud_ms(&self) -> f64 {
        self.changes
            .iter()
            .filter(|c| c.loud())
            .map(Discontinuity::single_ms)
            .fold(0.0, f64::max)
    }

    /// The most time taken out of the sound in any one second of the way down, in ms.
    pub fn most_taken_in_a_second_ms(&self) -> f64 {
        let taken: Vec<(f64, f64)> = self
            .changes
            .iter()
            .filter(|c| c.total_ms < 0.0)
            .map(|c| (c.at_ms, -c.total_ms))
            .collect();
        taken
            .iter()
            .map(|(from, _)| {
                taken
                    .iter()
                    .filter(|(at, _)| *at >= *from && *at < *from + 1_000.0)
                    .map(|(_, ms)| ms)
                    .sum::<f64>()
            })
            .fold(0.0, f64::max)
    }
}

/// The changes to the sound's timing in pull `n`, from the counters' movement since the pull
/// before.
fn changes_in(run: &ShareRun, n: usize, levels: &Levels, out: &mut Vec<Discontinuity>) {
    let (before, after) = (run.pulls[n - 1].stats, run.pulls[n].stats);
    let at_ms = run.pulls[n].ms;
    let lag = run.pulls[n]
        .lag_ms
        .or(run.pulls[n - 1].lag_ms)
        .unwrap_or(0.0);
    let level_db = levels.at(at_ms + LEAD_MS - lag);
    let moved = [
        (
            Cause::PeriodsOut,
            after.periods_removed - before.periods_removed,
            -(after.accelerated_ms - before.accelerated_ms),
        ),
        (
            Cause::PeriodsIn,
            after.periods_repeated - before.periods_repeated,
            after.expanded_ms - before.expanded_ms,
        ),
        (
            Cause::FrameDropped,
            after.frames_dropped - before.frames_dropped,
            -(after.dropped_ms - before.dropped_ms),
        ),
        (
            Cause::Jumped,
            after.catch_ups - before.catch_ups,
            -(after.caught_up_ms - before.caught_up_ms),
        ),
        (
            Cause::RanDry,
            after.frames_inserted.saturating_sub(before.frames_inserted),
            after.inserted_ms - before.inserted_ms,
        ),
        (
            Cause::SilenceOut,
            u64::from(after.silence_removed_ms > before.silence_removed_ms),
            -(after.silence_removed_ms - before.silence_removed_ms),
        ),
        (
            Cause::SilenceIn,
            u64::from(after.silence_added_ms > before.silence_added_ms),
            after.silence_added_ms - before.silence_added_ms,
        ),
    ];
    for (cause, count, total_ms) in moved {
        if total_ms.abs() > 0.01 {
            out.push(Discontinuity {
                at_ms,
                cause,
                count: count.max(1),
                total_ms,
                level_db,
            });
        }
    }
}

/// What the stall from `stall_ms` for `length_ms` did to `run`.
pub fn descent(run: &ShareRun, levels: &Levels, stall_ms: f64, length_ms: f64) -> Descent {
    let end = stall_ms + length_ms;
    let mut lags: Vec<f64> = run
        .pulls
        .iter()
        .filter(|p| p.ms >= stall_ms - 2_000.0 && p.ms < stall_ms)
        .filter_map(|p| p.lag_ms)
        .collect();
    lags.sort_by(f64::total_cmp);
    let before_ms = lags[lags.len() / 2];
    let target_before = run
        .pulls
        .iter()
        .rfind(|p| p.ms < stall_ms)
        .unwrap()
        .stats
        .target_delay_ms;
    let peak_ms = run
        .pulls
        .iter()
        .filter(|p| p.ms >= stall_ms && p.ms < end + 2_000.0)
        .filter_map(|p| p.lag_ms)
        .fold(f64::MIN, f64::max);
    let each_second = (0..=16)
        .map(|s| {
            let at = end + 1_000.0 * f64::from(s);
            run.pulls.iter().find(|p| p.ms >= at).and_then(|p| p.lag_ms)
        })
        .collect();
    let after: Vec<&Pull> = run.pulls.iter().filter(|p| p.ms >= end).collect();
    let within = |p: &Pull| p.lag_ms.is_some_and(|lag| lag <= before_ms + 20.0);
    let back_ms = after
        .iter()
        .enumerate()
        .find(|(i, p)| {
            let until = p.ms + 1_000.0;
            after.last().is_some_and(|last| last.ms >= until)
                && after[*i..]
                    .iter()
                    .take_while(|q| q.ms <= until)
                    .all(|q| within(q))
        })
        .map(|(_, p)| p.ms - end);
    let target_back_ms = after
        .iter()
        .enumerate()
        .find(|(i, _)| {
            after[*i..]
                .iter()
                .all(|q| q.stats.target_delay_ms <= target_before + 0.5)
        })
        .map(|(_, p)| p.ms - end);
    let until = back_ms.map_or(f64::INFINITY, |back| end + back + 500.0);
    let mut changes = Vec::new();
    for n in 1..run.pulls.len() {
        let ms = run.pulls[n].ms;
        if ms >= stall_ms && ms <= until {
            changes_in(run, n, levels, &mut changes);
        }
    }
    Descent {
        before_ms,
        peak_ms,
        each_second,
        back_ms,
        target_back_ms,
        changes,
    }
}

/// The ear's lag pull by pull, at most every `step_ms`, as text.
pub fn lag_trace(run: &ShareRun, from_ms: f64, to_ms: f64, step_ms: f64) -> String {
    let mut text = String::new();
    let mut next = from_ms;
    for pull in run.pulls.iter().filter(|p| p.ms >= from_ms && p.ms < to_ms) {
        if pull.ms >= next {
            let lag = pull
                .lag_ms
                .map_or("-".to_owned(), |lag| format!("{lag:.1}"));
            text.push_str(&format!(
                "{:>8.0} ms: lag {lag:>6} delay {:>6.1} target {:>6.1} underruns {}\n",
                pull.ms,
                pull.stats.current_delay_ms,
                pull.stats.target_delay_ms,
                pull.stats.underruns
            ));
            next = pull.ms + step_ms;
        }
    }
    text
}

/// What a run with repeated stalls did: underruns heard and the concealment they played, and
/// the mean and greatest lag.
#[derive(Clone, Copy, Debug)]
pub struct Summary {
    pub underruns: u64,
    pub inserted_ms: f64,
    pub concealed_ms: f64,
    pub lost: u64,
    pub mean_lag_ms: f64,
    pub max_lag_ms: f64,
    pub dropped: u64,
    pub accelerated_ms: f64,
}

pub fn summary(run: &ShareRun, from_ms: f64) -> Summary {
    let last = run.pulls.last().unwrap().stats;
    let first = run.pulls.iter().find(|p| p.ms >= from_ms).unwrap().stats;
    let lags: Vec<f64> = run
        .pulls
        .iter()
        .filter(|p| p.ms >= from_ms)
        .filter_map(|p| p.lag_ms)
        .collect();
    Summary {
        underruns: last.underruns - first.underruns,
        inserted_ms: last.inserted_ms - first.inserted_ms,
        concealed_ms: last.concealed_ms - first.concealed_ms,
        lost: last.lost - first.lost,
        mean_lag_ms: lags.iter().sum::<f64>() / lags.len().max(1) as f64,
        max_lag_ms: lags.iter().copied().fold(0.0, f64::max),
        dropped: last.frames_dropped - first.frames_dropped,
        accelerated_ms: last.accelerated_ms - first.accelerated_ms,
    }
}
