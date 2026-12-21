// The mixer against the streams it sums: a stream through the mixer is compared with an
// identical stream (same packets at the same times) pulled directly.

mod common;

use std::time::{Duration, Instant};

use common::*;
use pylon_voice_playout::{Mixer, PlayoutConfig, PlayoutStream, mixer::LIMITER_THRESHOLD};

const RAMP: usize = 480;
const PULL: usize = 480;

/// Speech from the TTS clips at `gain`, as packets on time.
fn speech(seconds: f64, gain: f32, seed: u64) -> Vec<(f64, Sent)> {
    let mut talker = Talker::new(speech_clips(), seed);
    let mut pcm = vec![0f32; (seconds * RATE as f64) as usize];
    for chunk in pcm.chunks_mut(FRAME) {
        talker.frame(chunk);
    }
    pcm.iter_mut().for_each(|s| *s *= gain);
    on_time(&encode_pcm(&pcm, false).0, 20.0)
}

fn voice(seconds: f64, gain: f32) -> Vec<(f64, Sent)> {
    let mut pcm = continuous_voice(seconds);
    pcm.iter_mut().for_each(|s| *s *= gain);
    on_time(&encode_pcm(&pcm, false).0, 20.0)
}

/// Streams fed and pulled in step, each twice: once in the mixer, once alone.
struct Bench {
    mixer: Mixer,
    alone: Vec<PlayoutStream>,
    /// Streams not in the mixer yet, pulled anyway so they stay in step with their twins.
    waiting: Vec<Option<PlayoutStream>>,
    feeds: Vec<Vec<(f64, Sent)>>,
    next: Vec<usize>,
    start: Instant,
    pulled: u64,
}

impl Bench {
    fn new(feeds: Vec<Vec<(f64, Sent)>>, in_mixer: &[bool]) -> Self {
        let mut mixer = Mixer::new();
        let mut waiting = Vec::new();
        for (id, present) in in_mixer.iter().enumerate() {
            let stream = PlayoutStream::new(PlayoutConfig::default()).unwrap();
            if *present {
                mixer.add(id as u64, stream).ok().unwrap();
                waiting.push(None);
            } else {
                waiting.push(Some(stream));
            }
        }
        Bench {
            mixer,
            alone: (0..feeds.len())
                .map(|_| PlayoutStream::new(PlayoutConfig::default()).unwrap())
                .collect(),
            waiting,
            next: vec![0; feeds.len()],
            feeds,
            start: Instant::now(),
            pulled: 0,
        }
    }

    /// One pull: the mixer's output and each stream's alone.
    fn pull(&mut self) -> (Vec<f32>, Vec<Vec<f32>>) {
        let now_ns = self.pulled * 1_000_000_000 / RATE as u64;
        let now = self.start + Duration::from_nanos(now_ns);
        for id in 0..self.feeds.len() {
            while let Some((arrival, packet)) = self.feeds[id].get(self.next[id]) {
                if *arrival > now_ns as f64 / 1e6 {
                    break;
                }
                let at = self.start + Duration::from_nanos((arrival * 1e6) as u64);
                self.alone[id].insert(packet.packet(), at);
                let twin = match self.waiting[id].as_mut() {
                    Some(stream) => Some(stream),
                    None => self.mixer.stream_mut(id as u64),
                };
                if let Some(twin) = twin {
                    twin.insert(packet.packet(), at);
                }
                self.next[id] += 1;
            }
        }
        let mut out = vec![0f32; PULL * 2];
        let mut scratch = vec![0f32; PULL * 2];
        for stream in self.waiting.iter_mut().flatten() {
            stream.pull(&mut scratch, now, now);
        }
        self.mixer.pull(&mut out, now, now);
        let alone = self
            .alone
            .iter_mut()
            .map(|stream| {
                let mut out = vec![0f32; PULL * 2];
                stream.pull(&mut out, now, now);
                out
            })
            .collect();
        self.pulled += PULL as u64;
        (out, alone)
    }

    fn add(&mut self, id: usize) {
        let stream = self.waiting[id].take().unwrap();
        self.mixer.add(id as u64, stream).ok().unwrap();
    }

    fn add_on_bus(&mut self, id: usize) {
        let stream = self.waiting[id].take().unwrap();
        self.mixer
            .add_on_bus(id as u64, stream, 1.0, false)
            .ok()
            .unwrap();
    }
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0f32, |m, s| m.max(s.abs()))
}

#[test]
fn a_single_stream_under_minus_3_dbfs_passes_the_mixer_bit_exact() {
    let mut bench = Bench::new(vec![speech(10.0, 0.5, 1)], &[true]);
    let mut loudest = 0f32;
    for _ in 0..1000 {
        let (mixed, alone) = bench.pull();
        loudest = loudest.max(peak(&alone[0]));
        let mixed: Vec<u32> = mixed.iter().map(|s| s.to_bits()).collect();
        let alone: Vec<u32> = alone[0].iter().map(|s| s.to_bits()).collect();
        assert_eq!(mixed, alone);
    }
    // It was loud, just under the knee.
    assert!(loudest > 0.3 && loudest < LIMITER_THRESHOLD, "{loudest}");
}

#[test]
fn a_gain_change_ramps_over_10_ms_without_a_step() {
    let mut bench = Bench::new(vec![voice(3.0, 1.0)], &[true]);
    for _ in 0..100 {
        bench.pull();
    }
    bench.mixer.set_gain(0, 0.5);
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = (1.0 - 0.5 * (i + 1) as f32 / RAMP as f32).max(0.5);
        for c in 0..2 {
            let want = alone[0][i * 2 + c] * gain;
            assert!((mixed[i * 2 + c] - want).abs() < 1e-5, "{i}");
        }
    }
    let (mixed, alone) = bench.pull();
    for (m, a) in mixed.iter().zip(&alone[0]) {
        assert_eq!(*m, a * 0.5);
    }
    // Out of range gains are held to 0..2.
    bench.mixer.set_gain(0, 9.0);
    for _ in 0..2 {
        bench.pull();
    }
    let (mixed, alone) = bench.pull();
    for (m, a) in mixed.iter().zip(&alone[0]) {
        assert!((m - a * 2.0).abs() < 1e-6 || a.abs() * 2.0 > LIMITER_THRESHOLD);
    }
}

#[test]
fn muting_ramps_to_silence_and_unmuting_ramps_back() {
    let mut bench = Bench::new(vec![voice(3.0, 1.0)], &[true]);
    for _ in 0..100 {
        bench.pull();
    }
    bench.mixer.set_muted(0, true);
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = (1.0 - (i + 1) as f32 / RAMP as f32).max(0.0);
        assert!((mixed[i * 2] - alone[0][i * 2] * gain).abs() < 1e-5, "{i}");
    }
    let (mixed, _) = bench.pull();
    assert!(mixed.iter().all(|s| *s == 0.0));
    bench.mixer.set_muted(0, false);
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = ((i + 1) as f32 / RAMP as f32).min(1.0);
        assert!((mixed[i * 2] - alone[0][i * 2] * gain).abs() < 1e-5, "{i}");
    }
}

#[test]
fn loud_speakers_summed_are_bent_under_full_scale_and_never_clipped() {
    // Four loud voices in phase and one at double gain: the plain sum reaches far past 1.
    let feeds = (0..5).map(|_| voice(3.0, 2.2)).collect();
    let mut bench = Bench::new(feeds, &[true; 5]);
    bench.mixer.set_gain(4, 2.0);
    let (mut sum_peak, mut out_peak) = (0f32, 0f32);
    for _ in 0..250 {
        let (mixed, alone) = bench.pull();
        for (i, out) in mixed.iter().enumerate() {
            let gains = [1.0, 1.0, 1.0, 1.0, 2.0];
            let sum: f32 = alone.iter().zip(gains).map(|(a, g)| a[i] * g).sum();
            sum_peak = sum_peak.max(sum.abs());
            out_peak = out_peak.max(out.abs());
            // Bent toward zero, never flipped or pushed past the sum.
            assert!(out.abs() <= sum.abs() + 1e-6);
            assert!(*out == 0.0 || out.signum() == sum.signum());
        }
    }
    assert!(sum_peak > 2.0, "{sum_peak}");
    assert!(
        out_peak <= 1.0 && out_peak > LIMITER_THRESHOLD,
        "{out_peak}"
    );
}

#[test]
fn a_stream_added_while_pulling_fades_in_and_a_removed_one_fades_out() {
    let mut bench = Bench::new(vec![voice(4.0, 1.0)], &[false]);
    for _ in 0..50 {
        let (mixed, _) = bench.pull();
        assert!(mixed.iter().all(|s| *s == 0.0));
    }
    bench.add(0);
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = ((i + 1) as f32 / RAMP as f32).min(1.0);
        assert!((mixed[i * 2] - alone[0][i * 2] * gain).abs() < 1e-5, "{i}");
    }
    for _ in 0..50 {
        bench.pull();
    }
    assert!(bench.mixer.remove(0));
    assert!(!bench.mixer.contains(0));
    // Not handed back before its fade is over.
    assert!(bench.mixer.take_removed().is_none());
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = (1.0 - (i + 1) as f32 / RAMP as f32).max(0.0);
        assert!((mixed[i * 2] - alone[0][i * 2] * gain).abs() < 1e-5, "{i}");
    }
    let (id, _stream) = bench.mixer.take_removed().unwrap();
    assert_eq!(id, 0);
    let (mixed, _) = bench.pull();
    assert!(mixed.iter().all(|s| *s == 0.0));
}

#[test]
fn the_master_gain_ramps_like_a_streams() {
    let mut bench = Bench::new(vec![voice(3.0, 1.0)], &[true]);
    for _ in 0..100 {
        bench.pull();
    }
    bench.mixer.set_master_gain(0.25);
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = (1.0 - 0.75 * (i + 1) as f32 / RAMP as f32).max(0.25);
        assert!((mixed[i * 2] - alone[0][i * 2] * gain).abs() < 1e-5, "{i}");
    }
}

#[test]
fn an_id_in_use_is_refused() {
    let mut mixer = Mixer::new();
    mixer
        .add(1, PlayoutStream::new(PlayoutConfig::default()).unwrap())
        .ok()
        .unwrap();
    assert!(
        mixer
            .add(1, PlayoutStream::new(PlayoutConfig::default()).unwrap())
            .is_err()
    );
    assert_eq!(mixer.ids().collect::<Vec<_>>(), vec![1]);
}

#[test]
fn the_bus_gain_moves_in_a_straight_line_over_its_ramp_on_the_bus_streams_alone() {
    // A voice off the bus and one on it, quiet enough together to stay under the limiter's knee.
    let mut bench = Bench::new(vec![voice(4.0, 0.3), voice(4.0, 0.25)], &[true, false]);
    bench.add_on_bus(1);
    for _ in 0..50 {
        bench.pull();
    }
    assert_eq!(bench.mixer.on_bus(0), Some(false));
    assert_eq!(bench.mixer.on_bus(1), Some(true));
    // From 1 to 0.2 over 100 ms (4800 samples): the bus stream's sound at each sample's place on
    // that line, the other's untouched.
    bench.mixer.set_bus_gain(0.2, Duration::from_millis(100));
    for pull in 0..12 {
        let (mixed, alone) = bench.pull();
        for i in 0..PULL {
            let n = pull * PULL + i + 1;
            let gain = (1.0 - 0.8 * n as f32 / 4800.0).max(0.2);
            for c in 0..2 {
                let (off, on) = (alone[0][i * 2 + c], alone[1][i * 2 + c]);
                let want = off + on * gain;
                assert!(
                    (mixed[i * 2 + c] - want).abs() <= 1e-6 + 1e-3 * on.abs(),
                    "pull {pull} sample {i}: {} against {want}",
                    mixed[i * 2 + c]
                );
            }
        }
    }
    assert_eq!(bench.mixer.bus_gain(), 0.2);
    // Settled, it holds.
    let (mixed, alone) = bench.pull();
    for i in 0..PULL * 2 {
        assert!((mixed[i] - (alone[0][i] + alone[1][i] * 0.2)).abs() <= 1e-6);
    }
}

#[test]
fn the_bus_gain_moves_on_with_nothing_on_the_bus_and_a_stream_added_starts_at_it() {
    let mut bench = Bench::new(vec![voice(4.0, 0.5)], &[false]);
    // Down to 0.2 over a second with nothing on the bus: halfway after half a second.
    bench.mixer.set_bus_gain(0.2, Duration::from_secs(1));
    for _ in 0..50 {
        bench.pull();
    }
    let halfway = bench.mixer.bus_gain();
    assert!((halfway - 0.6).abs() < 1e-3, "{halfway}");
    for _ in 0..51 {
        bench.pull();
    }
    assert_eq!(bench.mixer.bus_gain(), 0.2);
    // A stream added now fades in to the bus's gain.
    bench.add_on_bus(0);
    let (mixed, alone) = bench.pull();
    for i in 0..PULL {
        let gain = ((i + 1) as f32 / RAMP as f32).min(1.0) * 0.2;
        assert!((mixed[i * 2] - alone[0][i * 2] * gain).abs() < 1e-5, "{i}");
    }
    // A ramp asked shorter than 10 ms takes 10 ms: halfway after 5 ms.
    let mut mixer = Mixer::new();
    mixer.set_bus_gain(0.0, Duration::from_millis(1));
    let now = Instant::now();
    let mut out = vec![0f32; 240 * 2];
    mixer.pull(&mut out, now, now);
    assert!(
        (mixer.bus_gain() - 0.5).abs() < 1e-3,
        "{}",
        mixer.bus_gain()
    );
    mixer.pull(&mut out, now, now);
    assert_eq!(mixer.bus_gain(), 0.0);
}
