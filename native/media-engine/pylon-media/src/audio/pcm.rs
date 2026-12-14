// A microphone's audio handed in as PCM. Blocks of 10 ms (48 kHz f32, mono or stereo, each with
// the capture time of its first frame) cross from the capture's real-time thread to the source's
// thread through a preallocated single-producer single-consumer ring (rtrb): a push never blocks,
// allocates or locks, and a block that finds the ring full is dropped and counted. The source
// runs each block through a processing hook in place (where echo cancellation, noise suppression
// and a gate will sit), gathers the blocks into frames of the session's packet length, and encodes
// and pushes them as the tone does: with their capture times, their level, and DTX left to the
// encoder and the session.
//
// The source's thread parks while the ring is empty, and each push unparks it: an atomic swap,
// and a wake of the OS only when the thread is parked. The thread a source runs on changes when a
// paused session resumes it, so the thread to wake is published through an atomic pointer; every
// thread handle published stays alive until both ends are gone, so a push never touches a freed
// one.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering},
    },
    thread::Thread,
    time::{Duration, Instant},
};

use super::{AudioControl, AudioFrameSink, AudioSource, CHANNELS, EncodedAudioFrame, framer::STALE, level_dbov, opus};
use crate::PushError;

/// Frames in one block: 10 ms at 48 kHz.
pub const PCM_BLOCK_FRAMES: usize = 480;
const BLOCK_DURATION: Duration = Duration::from_millis(10);
const MAX_BLOCK_SAMPLES: usize = PCM_BLOCK_FRAMES * CHANNELS;
/// A block whose capture time is further than this from where the one before it ended starts a
/// new timeline: the OS lost audio, or the device changed.
const CONTINUOUS: Duration = Duration::from_millis(5);
/// How long the source's thread stays parked without a push before it looks at its stop flag.
const IDLE_WAIT: Duration = Duration::from_millis(100);

/// One block as it waits in the ring.
struct Block {
    samples: [f32; MAX_BLOCK_SAMPLES],
    capture_time: Instant,
    discontinuity: bool,
}

/// What became of the blocks pushed, since the queue was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PcmCounts {
    /// Taken into the ring.
    pub pushed: u64,
    /// Dropped because the ring was full: the source fell behind.
    pub dropped_full: u64,
    /// Dropped because no source was running (before the transport connected, while paused).
    pub dropped_idle: u64,
    /// Refused for their length.
    pub refused: u64,
}

#[derive(Default)]
struct Counters {
    pushed: AtomicU64,
    dropped_full: AtomicU64,
    dropped_idle: AtomicU64,
    refused: AtomicU64,
}

/// What both ends share.
struct Shared {
    counters: Counters,
    /// A source is running and takes blocks.
    running: AtomicBool,
    /// The thread to unpark after a push: one of `threads`, or null. Only ever read through as a
    /// shared reference.
    waiter: AtomicPtr<Thread>,
    /// Every thread handle ever published in `waiter`, kept until both ends are gone. Only the
    /// source's side takes this lock. Each handle sits in an `Arc` of its own, so it stays where
    /// `waiter` points when the vector grows, and moving the `Arc` asserts no unique access the
    /// way moving a `Box` would.
    threads: Mutex<Vec<Arc<Thread>>>,
}

impl Shared {
    /// Makes `thread` the one pushes wake.
    fn publish(&self, thread: Thread) {
        let Ok(mut threads) = self.threads.lock() else {
            return;
        };
        let handle = Arc::new(thread);
        let pointer = Arc::as_ptr(&handle).cast_mut();
        threads.push(handle);
        self.waiter.store(pointer, Ordering::Release);
    }

    fn wake(&self) {
        let pointer = self.waiter.load(Ordering::Acquire);
        // SAFETY: a non-null pointer came from `Arc::as_ptr` of one of `threads`' handles, which
        // are never removed and live as long as `self`; nothing writes through it.
        if let Some(thread) = unsafe { pointer.as_ref() } {
            thread.unpark();
        }
    }

    fn counts(&self) -> PcmCounts {
        let c = &self.counters;
        PcmCounts {
            pushed: c.pushed.load(Ordering::Relaxed),
            dropped_full: c.dropped_full.load(Ordering::Relaxed),
            dropped_idle: c.dropped_idle.load(Ordering::Relaxed),
            refused: c.refused.load(Ordering::Relaxed),
        }
    }
}

/// Why a block was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmPushError {
    /// Not `PCM_BLOCK_FRAMES` frames of the queue's channels.
    Length,
    /// The source is behind and the ring is full: dropped, and the next block taken starts a new
    /// timeline.
    Full,
    /// No source is running: dropped.
    Idle,
}

/// The capture's end: hands blocks to the source. Made to be moved into a real-time callback.
pub struct PcmProducer {
    ring: rtrb::Producer<Block>,
    channels: u16,
    shared: Arc<Shared>,
    /// A block was dropped since the last one taken.
    after_drop: bool,
}

impl PcmProducer {
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Hands over one block of `PCM_BLOCK_FRAMES` frames (interleaved when stereo) whose first
    /// frame was captured at `capture_time`, `discontinuity` when the OS lost audio before it.
    /// Never blocks, allocates or locks: a block that finds the ring full, or no source running,
    /// is dropped and counted.
    pub fn push(&mut self, samples: &[f32], capture_time: Instant, discontinuity: bool) -> Result<(), PcmPushError> {
        let counters = &self.shared.counters;
        if samples.len() != PCM_BLOCK_FRAMES * usize::from(self.channels) {
            counters.refused.fetch_add(1, Ordering::Relaxed);
            return Err(PcmPushError::Length);
        }
        if !self.shared.running.load(Ordering::Acquire) {
            counters.dropped_idle.fetch_add(1, Ordering::Relaxed);
            self.after_drop = true;
            return Err(PcmPushError::Idle);
        }
        if self.ring.is_full() {
            counters.dropped_full.fetch_add(1, Ordering::Relaxed);
            self.after_drop = true;
            return Err(PcmPushError::Full);
        }
        let mut block = Block { samples: [0.0; MAX_BLOCK_SAMPLES], capture_time, discontinuity: discontinuity || self.after_drop };
        block.samples[..samples.len()].copy_from_slice(samples);
        if self.ring.push(block).is_err() {
            counters.dropped_full.fetch_add(1, Ordering::Relaxed);
            self.after_drop = true;
            return Err(PcmPushError::Full);
        }
        self.after_drop = false;
        counters.pushed.fetch_add(1, Ordering::Relaxed);
        self.shared.wake();
        Ok(())
    }

    pub fn counts(&self) -> PcmCounts {
        self.shared.counts()
    }
}

/// Reads what a queue's pushes came to, from anywhere.
#[derive(Clone)]
pub struct PcmQueueCounts(Arc<Shared>);

impl PcmQueueCounts {
    pub fn get(&self) -> PcmCounts {
        self.0.counts()
    }
}

/// Where processing of the microphone's audio sits: called on the source's thread with each
/// 10 ms block in place, interleaved as captured, before it is framed and encoded.
pub trait PcmProcessor: Send {
    fn process(&mut self, block: &mut [f32], channels: u16, capture_time: Instant);
}

/// No processing: the blocks are encoded as captured.
pub struct NoProcessing;

impl PcmProcessor for NoProcessing {
    fn process(&mut self, _block: &mut [f32], _channels: u16, _capture_time: Instant) {}
}

impl<F: FnMut(&mut [f32], u16, Instant) + Send> PcmProcessor for F {
    fn process(&mut self, block: &mut [f32], channels: u16, capture_time: Instant) {
        self(block, channels, capture_time)
    }
}

/// The ring's two ends for blocks of `channels` (1 or 2), room for `capacity` blocks.
pub fn pcm_queue(channels: u16, capacity: usize) -> Result<(PcmProducer, PcmAudioSource), String> {
    if !matches!(channels, 1 | 2) {
        return Err(format!("PCM of {channels} channels: mono or stereo only"));
    }
    if capacity == 0 {
        return Err("a PCM queue needs room for a block".into());
    }
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let shared = Arc::new(Shared {
        counters: Counters::default(),
        running: AtomicBool::new(false),
        waiter: AtomicPtr::new(std::ptr::null_mut()),
        threads: Mutex::new(Vec::new()),
    });
    Ok((
        PcmProducer { ring: producer, channels, shared: shared.clone(), after_drop: false },
        PcmAudioSource { ring: consumer, channels, shared, processor: Box::new(NoProcessing) },
    ))
}

/// The source's end: encodes what the producer hands over, on the session's source thread.
pub struct PcmAudioSource {
    ring: rtrb::Consumer<Block>,
    channels: u16,
    shared: Arc<Shared>,
    processor: Box<dyn PcmProcessor>,
}

impl PcmAudioSource {
    /// Runs every block through `processor` before it is encoded.
    pub fn with_processor(mut self, processor: Box<dyn PcmProcessor>) -> Self {
        self.processor = processor;
        self
    }

    pub fn counts(&self) -> PcmQueueCounts {
        PcmQueueCounts(self.shared.clone())
    }
}

/// Appends a block of `from` channels to `frame` as `to` channels: stereo folded to mono by the
/// mean of its two channels, mono doubled to stereo.
fn append(frame: &mut Vec<f32>, block: &[f32], from: usize, to: usize) {
    match (from, to) {
        (a, b) if a == b => frame.extend_from_slice(block),
        (2, 1) => frame.extend(block.as_chunks::<2>().0.iter().map(|[left, right]| (left + right) * 0.5)),
        (1, 2) => frame.extend(block.iter().flat_map(|s| [*s, *s])),
        _ => {}
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Whether `at` is within `CONTINUOUS` of `expected`.
fn continues(at: Instant, expected: Instant) -> bool {
    let off = if at > expected { at - expected } else { expected - at };
    off <= CONTINUOUS
}

impl AudioSource for PcmAudioSource {
    fn run(&mut self, mut sink: AudioFrameSink, control: &AudioControl) {
        let settings = control.opus_settings();
        let channels = usize::from(settings.channels);
        let frame_samples = control.frame_samples();
        let mut encoder = match opus::OpusEncoder::with_settings(&settings, control.loss_perc()) {
            Ok(encoder) => encoder,
            Err(error) => {
                control.fail(error);
                return;
            }
        };
        tracing::info!(libopus = %opus::version(), bitrate = control.bitrate(), ptime_ms = control.ptime_ms(), channels, dtx = settings.dtx, input_channels = self.channels, "PCM audio source");
        self.shared.publish(std::thread::current());
        // What waited while no source ran is old: a fresh start.
        while self.ring.pop().is_ok() {}
        self.shared.running.store(true, Ordering::Release);

        let input_channels = usize::from(self.channels);
        let block_len = PCM_BLOCK_FRAMES * input_channels;
        let frame_len = frame_samples as usize * channels;
        let mut frame: Vec<f32> = Vec::with_capacity(frame_len + MAX_BLOCK_SAMPLES);
        let mut frame_time: Option<Instant> = None;
        // Where the timeline expects the next block.
        let mut expected: Option<Instant> = None;
        let mut discontinuity = false;
        while !control.stopped() {
            let Ok(mut block) = self.ring.pop() else {
                std::thread::park_timeout(IDLE_WAIT);
                continue;
            };
            let samples = &mut block.samples[..block_len];
            self.processor.process(samples, self.channels, block.capture_time);
            let broken = block.discontinuity || expected.is_some_and(|expected| !continues(block.capture_time, expected));
            if broken {
                frame.clear();
                discontinuity = true;
            }
            if frame.is_empty() {
                frame_time = Some(block.capture_time);
            }
            expected = Some(block.capture_time + BLOCK_DURATION);
            append(&mut frame, samples, input_channels, channels);
            if frame.len() < frame_len {
                continue;
            }
            let Some(capture_time) = frame_time.take() else {
                frame.clear();
                continue;
            };
            let began = Instant::now();
            // A thread that fell behind skips ahead, as the capture's framer does.
            if began.saturating_duration_since(capture_time) > STALE {
                frame.clear();
                discontinuity = true;
                control.update_report(|report| report.frames_dropped_stale += 1);
                continue;
            }
            let pcm = &frame[..frame_len];
            let silence = pcm.iter().all(|s| *s == 0.0);
            let audio_level = Some(level_dbov(pcm));
            let data = match encoder.set_loss_perc(control.loss_perc()).and_then(|()| encoder.encode(pcm)) {
                Ok(data) => data,
                Err(error) => {
                    control.fail(error);
                    break;
                }
            };
            frame.clear();
            let encode_ms = ms(began.elapsed());
            control.update_report(|report| {
                report.encode_ms.push(encode_ms);
                report.capture_delay_ms.push(ms(began.saturating_duration_since(capture_time)));
            });
            let frame = EncodedAudioFrame { data, capture_time, samples: frame_samples, silence, discontinuity: std::mem::take(&mut discontinuity), audio_level };
            if sink.push(frame) == Err(PushError::Closed) {
                break;
            }
        }
        self.shared.running.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{OpusApplication, OpusSettings, audio_frame_channel, opus::OpusDecoder};

    fn voice_settings() -> OpusSettings {
        OpusSettings { bitrate: 96_000, ptime_ms: 20, channels: 1, application: OpusApplication::Voip, fec: true, dtx: true, complexity: 9 }
    }

    fn sine(first: usize, frames: usize, hz: f32, amplitude: f32) -> Vec<f32> {
        (first..first + frames).map(|n| (std::f32::consts::TAU * hz * n as f32 / 48_000.0).sin() * amplitude).collect()
    }

    /// A sweep from 200 Hz up by 1 kHz a second at `amplitude`: no two stretches alike, so a
    /// correlation finds one lag.
    fn sweep(first: usize, frames: usize, amplitude: f32) -> Vec<f32> {
        (first..first + frames)
            .map(|n| {
                let t = n as f64 / 48_000.0;
                ((std::f64::consts::TAU * (200.0 * t + 500.0 * t * t)).sin() as f32) * amplitude
            })
            .collect()
    }

    fn rms(pcm: &[f32]) -> f32 {
        (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32).sqrt()
    }

    /// The best normalized correlation of `b` against `a` over lags of 0 to `max_lag` samples of
    /// `b` behind `a`, and that lag.
    fn best_correlation(a: &[f32], b: &[f32], max_lag: usize) -> (f64, usize) {
        let mut best = (f64::MIN, 0);
        for lag in 0..=max_lag {
            let n = a.len().min(b.len() - lag);
            let (mut ab, mut aa, mut bb) = (0f64, 0f64, 0f64);
            for i in 0..n {
                let (x, y) = (f64::from(a[i]), f64::from(b[i + lag]));
                ab += x * y;
                aa += x * x;
                bb += y * y;
            }
            let c = ab / (aa * bb).sqrt().max(1e-12);
            if c > best.0 {
                best = (c, lag);
            }
        }
        best
    }

    /// Runs a source on a thread of its own as a session does: its control, its sink, and the
    /// packets out of the sink.
    struct Running {
        control: Arc<AudioControl>,
        thread: std::thread::JoinHandle<PcmAudioSource>,
        frames: std::sync::mpsc::Receiver<EncodedAudioFrame>,
    }

    fn start(mut source: PcmAudioSource, settings: OpusSettings) -> Running {
        let control = Arc::new(AudioControl::with_settings(settings));
        let (sink, frames, _) = audio_frame_channel(256);
        let thread = {
            let control = control.clone();
            std::thread::spawn(move || {
                source.run(sink, &control);
                source
            })
        };
        Running { control, thread, frames }
    }

    impl Running {
        fn stop(self) -> PcmAudioSource {
            self.control.stop();
            self.thread.join().unwrap()
        }
    }

    /// Waits until the source takes blocks.
    fn wait_running(producer: &PcmProducer) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !producer.shared.running.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the source did not start");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Pushes `blocks` blocks of the sweep at real time (a block every 10 ms, each
    /// stamped when it is pushed), as a capture would. Returns the capture times.
    fn feed(producer: &mut PcmProducer, blocks: usize) -> Vec<Instant> {
        let channels = usize::from(producer.channels());
        let start = Instant::now();
        let mut times = Vec::new();
        for n in 0..blocks {
            let due = start + BLOCK_DURATION * n as u32;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let mono = sweep(n * PCM_BLOCK_FRAMES, PCM_BLOCK_FRAMES, 0.5);
            let block: Vec<f32> = mono.iter().flat_map(|s| std::iter::repeat_n(*s, channels)).collect();
            producer.push(&block, due, false).unwrap();
            times.push(due);
        }
        times
    }

    #[test]
    fn a_sweep_in_comes_out_of_the_decoder_as_the_same_sweep_on_the_capture_times() {
        let (mut producer, source) = pcm_queue(1, 16).unwrap();
        let running = start(source, voice_settings());
        wait_running(&producer);
        let times = feed(&mut producer, 100);
        let packets: Vec<EncodedAudioFrame> = (0..50).map(|_| running.frames.recv_timeout(Duration::from_secs(2)).expect("a packet")).collect();
        let control = running.control.clone();
        running.stop();
        assert_eq!(producer.counts(), PcmCounts { pushed: 100, ..PcmCounts::default() });
        // A packet of 20 ms for each two blocks, stamped with its first block's capture time.
        for (n, packet) in packets.iter().enumerate() {
            assert_eq!(packet.samples, 960);
            assert_eq!(packet.capture_time, times[2 * n], "packet {n}");
            assert!(!packet.discontinuity && !packet.silence);
            // A sweep of 0.5 is -9 dBov.
            assert_eq!(packet.audio_level, Some(9));
        }
        // Decoded, it is the sweep within what Opus changes: its level, and the same waveform a
        // few milliseconds behind (the codec's own delay).
        let mut decoder = OpusDecoder::new();
        let decoded: Vec<f32> = packets.iter().flat_map(|p| decoder.decode(&p.data).unwrap().chunks(2).map(|pair| pair[0]).collect::<Vec<_>>()).collect();
        let sent = sweep(0, 48_000, 0.5);
        let (correlation, lag) = best_correlation(&sent[4_800..43_200], &decoded[4_800..], 960);
        assert!(correlation > 0.98, "correlation {correlation} at lag {lag}");
        // libopus's own delay at 48 kHz is 6.5 ms (312 samples).
        assert!((300..=330).contains(&lag), "lag {lag}");
        assert!((rms(&decoded[4_800..]) - rms(&sent)).abs() < 0.03, "{}", rms(&decoded[4_800..]));
        let report = control.take_report();
        assert_eq!(report.encode_ms.len(), 50);
        // From the first block's capture to the encoder: the second block's 10 ms and little more.
        let mut delays = report.capture_delay_ms.clone();
        delays.sort_by(f64::total_cmp);
        assert!(delays[25] >= 10.0 && delays[25] < 20.0, "{delays:?}");
    }

    #[test]
    fn a_push_wakes_the_parked_source_at_once() {
        let (mut producer, source) = pcm_queue(1, 16).unwrap();
        let running = start(source, voice_settings());
        wait_running(&producer);
        let mut waits = Vec::new();
        for n in 0..20 {
            // The first block of a frame, then a pause long enough for the thread to park, then
            // the second block: the packet follows the push, not the thread's idle timeout.
            let at = Instant::now();
            producer.push(&sine(0, PCM_BLOCK_FRAMES, 440.0, 0.5), at, false).unwrap();
            std::thread::sleep(Duration::from_millis(15));
            let pushed = Instant::now();
            producer.push(&sine(0, PCM_BLOCK_FRAMES, 440.0, 0.5), at + BLOCK_DURATION, false).unwrap();
            let packet = running.frames.recv_timeout(Duration::from_secs(1)).expect("a packet");
            waits.push(pushed.elapsed());
            assert_eq!(packet.capture_time, at, "packet {n}");
            std::thread::sleep(Duration::from_millis(5));
        }
        running.stop();
        waits.sort();
        // Woken by the push, not by the 100 ms idle timeout.
        assert!(waits[10] < Duration::from_millis(10), "{waits:?}");
    }

    #[test]
    fn a_stalled_source_drops_and_counts_what_the_ring_cannot_hold_and_starts_a_new_timeline() {
        let (mut producer, source) = pcm_queue(1, 8).unwrap();
        // The processing stalls the source's thread for 300 ms on its 20th block.
        let mut seen = 0;
        let source = source.with_processor(Box::new(move |_: &mut [f32], _: u16, _: Instant| {
            seen += 1;
            if seen == 20 {
                std::thread::sleep(Duration::from_millis(300));
            }
        }));
        let running = start(source, voice_settings());
        wait_running(&producer);
        let mut results = Vec::new();
        let start_at = Instant::now();
        for n in 0..80 {
            let due = start_at + BLOCK_DURATION * n;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            results.push(producer.push(&sine(0, PCM_BLOCK_FRAMES, 440.0, 0.5), due, false));
        }
        std::thread::sleep(Duration::from_millis(100));
        let control = running.control.clone();
        let frames: Vec<EncodedAudioFrame> = running.frames.try_iter().collect();
        running.stop();
        let counts = producer.counts();
        // Eight blocks fit while the thread slept, the rest of the 300 ms was dropped and counted.
        assert!(counts.dropped_full >= 15, "{counts:?}");
        assert_eq!(counts.pushed + counts.dropped_full, 80);
        assert_eq!(results.iter().filter(|r| **r == Err(PcmPushError::Full)).count() as u64, counts.dropped_full);
        // What was too old when the thread woke was not encoded, and the packets after the gap
        // start a new timeline once.
        assert!(control.take_report().frames_dropped_stale >= 1);
        let breaks: Vec<usize> = frames.iter().enumerate().filter(|(_, f)| f.discontinuity).map(|(n, _)| n).collect();
        assert!(!breaks.is_empty(), "no discontinuity");
        for pair in frames.windows(2) {
            let step = pair[1].capture_time - pair[0].capture_time;
            assert!(pair[1].discontinuity || step == Duration::from_millis(20), "{step:?}");
        }
    }

    #[test]
    fn nothing_is_taken_while_no_source_runs_and_a_start_begins_with_what_comes_next() {
        let (mut producer, source) = pcm_queue(2, 4).unwrap();
        let block = vec![0.25; PCM_BLOCK_FRAMES * 2];
        assert_eq!(producer.push(&block, Instant::now(), false), Err(PcmPushError::Idle));
        assert_eq!(producer.push(&block[..100], Instant::now(), false), Err(PcmPushError::Length));
        assert_eq!(producer.counts(), PcmCounts { dropped_idle: 1, refused: 1, ..PcmCounts::default() });
        let counts = source.counts();
        let running = start(source, voice_settings());
        wait_running(&producer);
        let at = Instant::now();
        // Stereo blocks into a mono encoder: the mean of the channels.
        let stereo: Vec<f32> = sine(0, 960, 440.0, 0.5).iter().flat_map(|s| [*s, 0.0]).collect();
        producer.push(&stereo[..960], at, false).unwrap();
        producer.push(&stereo[960..], at + BLOCK_DURATION, false).unwrap();
        let packet = running.frames.recv_timeout(Duration::from_secs(1)).expect("a packet");
        running.stop();
        // Half the sine: -15 dBov. The block before the start does not mark it.
        assert_eq!(packet.audio_level, Some(15));
        assert_eq!(packet.capture_time, at);
        assert!(packet.discontinuity, "the first block after a drop starts a new timeline");
        assert_eq!(counts.get().pushed, 2);
        // Stopped, the source takes nothing more.
        assert_eq!(producer.push(&block, Instant::now(), false), Err(PcmPushError::Idle));
    }

    #[test]
    fn the_processing_hook_sees_each_block_in_place_before_the_encoder() {
        let (mut producer, source) = pcm_queue(1, 8).unwrap();
        let blocks = Arc::new(AtomicU64::new(0));
        let source = source.with_processor(Box::new({
            let blocks = blocks.clone();
            move |block: &mut [f32], channels: u16, _: Instant| {
                assert_eq!((block.len(), channels), (PCM_BLOCK_FRAMES, 1));
                blocks.fetch_add(1, Ordering::Relaxed);
                block.fill(0.0);
            }
        }));
        let running = start(source, voice_settings());
        wait_running(&producer);
        feed(&mut producer, 10);
        let packets: Vec<EncodedAudioFrame> = (0..5).map(|_| running.frames.recv_timeout(Duration::from_secs(1)).expect("a packet")).collect();
        running.stop();
        assert_eq!(blocks.load(Ordering::Relaxed), 10);
        // The hook zeroed every block: silence at the floor level.
        assert!(packets.iter().all(|p| p.silence && p.audio_level == Some(127)));
    }

    #[test]
    fn a_gap_in_the_capture_times_starts_a_new_timeline_and_drops_the_half_frame() {
        let (mut producer, source) = pcm_queue(1, 16).unwrap();
        let running = start(source, voice_settings());
        wait_running(&producer);
        let block = sine(0, PCM_BLOCK_FRAMES, 440.0, 0.5);
        let at = Instant::now();
        // One block, then a block 50 ms later: the first half frame goes.
        for offset in [0, 50, 60, 70, 80] {
            producer.push(&block, at + Duration::from_millis(offset), false).unwrap();
        }
        let first = running.frames.recv_timeout(Duration::from_secs(1)).expect("a packet");
        let second = running.frames.recv_timeout(Duration::from_secs(1)).expect("a packet");
        running.stop();
        assert_eq!(first.capture_time, at + Duration::from_millis(50));
        assert!(first.discontinuity);
        assert_eq!(second.capture_time, at + Duration::from_millis(70));
        assert!(!second.discontinuity);
    }

    #[test]
    fn a_stopped_source_returns_promptly_and_runs_again_on_another_thread() {
        let (mut producer, source) = pcm_queue(1, 8).unwrap();
        let running = start(source, voice_settings());
        wait_running(&producer);
        std::thread::sleep(Duration::from_millis(30));
        let stopping = Instant::now();
        let source = running.stop();
        assert!(stopping.elapsed() < IDLE_WAIT + Duration::from_millis(50), "{:?}", stopping.elapsed());
        // A resumed session runs the same source on a new thread, which pushes then wake.
        let running = start(source, voice_settings());
        wait_running(&producer);
        let at = Instant::now();
        producer.push(&sine(0, PCM_BLOCK_FRAMES, 440.0, 0.5), at, false).unwrap();
        producer.push(&sine(480, PCM_BLOCK_FRAMES, 440.0, 0.5), at + BLOCK_DURATION, false).unwrap();
        let packet = running.frames.recv_timeout(Duration::from_millis(50)).expect("a packet soon after the push");
        assert_eq!(packet.capture_time, at);
        running.stop();
        assert!(pcm_queue(3, 8).is_err());
        assert!(pcm_queue(1, 0).is_err());
    }
}
