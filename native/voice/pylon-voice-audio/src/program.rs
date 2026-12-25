// A continuous stereo 48 kHz audio stream fed by the file player and mixed by the speaker's pull
// callback.
//
// Like cues, it is added after the mixer has applied output volume, attenuation, deafen, and the
// call limiter, and before the echo canceller's reference capture so remote participants do not
// hear the playing file. Only the sum is clamped to full scale.
//
// Samples cross to the audio thread through a preallocated wait-free ring (`rtrb`) storing stereo
// `[f32; 2]` frames, so an odd sample count can never split a frame. The audio callback never
// allocates, frees, blocks, or locks.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use rtrb::{Consumer, Producer, RingBuffer};

/// Output sample rate expected by the speaker pull callback.
pub const SAMPLE_RATE: u32 = 48_000;
/// Interleaved stereo channel count.
pub const CHANNELS: usize = 2;
/// Ring buffer capacity in stereo frames: 400 ms at 48 kHz (38,400 `f32` samples).
pub const RING_FRAMES: usize = (SAMPLE_RATE as usize * 400) / 1000;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

struct ProgramShared {
    /// Total stereo frames ever consumed (played or discarded by a flush) by the audio callback.
    consumed: AtomicU64,
    /// Absolute frame index up to which a pending `flush()` asks the callback to discard buffered
    /// frames without counting them toward `heard()`.
    flush_target: AtomicU64,
    /// Whether the player currently wants an open output device outside a call.
    running: AtomicBool,
    /// Linear gain stored as `f32` bits, clamped to `0.0..=1.0`.
    gain_bits: AtomicU32,
    /// Optional wakeup invoked off the audio thread when `running` changes.
    wake: Mutex<Option<WakeFn>>,
}

impl ProgramShared {
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Acquire))
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    fn set_wake(&self, wake: Option<WakeFn>) {
        let mut slot = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        *slot = wake;
    }

    fn notify(&self) {
        let wake = self.wake.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(wake) = wake {
            wake();
        }
    }
}

/// Lightweight handle for observing whether a program wants an output open and registering a
/// wakeup callback without owning the ring consumer.
#[derive(Clone)]
pub struct ProgramSignal {
    shared: Arc<ProgramShared>,
}

impl ProgramSignal {
    /// Whether the player currently wants an open output device outside a call.
    pub fn is_running(&self) -> bool {
        self.shared.is_running()
    }

    /// Registers a callback invoked off the audio thread whenever `set_running` changes state.
    pub fn set_wake(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.shared.set_wake(wake);
    }

    /// Clears any registered wakeup callback.
    pub fn clear_wake(&self) {
        self.shared.set_wake(None);
    }
}

/// Producer end held by the file player's audio thread.
pub struct ProgramFeed {
    tx: Producer<[f32; 2]>,
    /// Total stereo frames ever pushed into the ring (never reset).
    pushed_frames: u64,
    shared: Arc<ProgramShared>,
}

/// Audio-callback consumer end mixed by `VoiceAudio` (inside a call or in `IdleAudio`).
pub struct ProgramTap {
    rx: Consumer<[f32; 2]>,
    /// Total stereo frames ever popped or discarded from the ring (never reset).
    popped_frames: u64,
    shared: Arc<ProgramShared>,
}

/// Creates a paired producer (`ProgramFeed`) and audio-callback consumer (`ProgramTap`) backed by
/// a 400 ms stereo 48 kHz wait-free ring buffer (38,400 `f32` samples = 19,200 stereo frames).
pub fn program() -> (ProgramFeed, ProgramTap) {
    let (tx, rx) = RingBuffer::new(RING_FRAMES);
    let shared = Arc::new(ProgramShared {
        consumed: AtomicU64::new(0),
        flush_target: AtomicU64::new(0),
        running: AtomicBool::new(false),
        gain_bits: AtomicU32::new(1.0_f32.to_bits()),
        wake: Mutex::new(None),
    });
    (
        ProgramFeed {
            tx,
            pushed_frames: 0,
            shared: Arc::clone(&shared),
        },
        ProgramTap {
            rx,
            popped_frames: 0,
            shared,
        },
    )
}

impl ProgramFeed {
    /// Pushes interleaved stereo 48 kHz `f32` samples (pairs of L/R). Any trailing odd sample is
    /// ignored so the ring never splits a stereo frame. Returns the number of `f32` samples
    /// written (always even).
    pub fn push(&mut self, stereo_48k: &[f32]) -> usize {
        let pairs = stereo_48k.as_chunks::<2>().0;
        let to_write = pairs.len().min(self.tx.slots());
        if to_write == 0 {
            return 0;
        }
        let Ok(mut chunk) = self.tx.write_chunk(to_write) else {
            return 0;
        };
        let (first, second) = chunk.as_mut_slices();
        let n0 = first.len();
        first.copy_from_slice(&pairs[..n0]);
        if !second.is_empty() {
            second.copy_from_slice(&pairs[n0..n0 + second.len()]);
        }
        chunk.commit_all();
        self.pushed_frames += to_write as u64;
        to_write * 2
    }

    /// Total stereo frames actually played out by the audio callback since the last `flush()`.
    /// Stands still whenever no output is running.
    pub fn heard(&self) -> u64 {
        let consumed = self.shared.consumed.load(Ordering::Acquire);
        let flush_target = self.shared.flush_target.load(Ordering::Acquire);
        consumed.saturating_sub(flush_target)
    }

    /// Signals the audio callback to discard buffered samples pushed so far and resets `heard()`
    /// to 0 without blocking or waiting on the audio thread. Samples pushed after `flush()` are
    /// preserved and played once the discarded range has been drained.
    pub fn flush(&mut self) {
        self.shared
            .flush_target
            .store(self.pushed_frames, Ordering::Release);
    }

    /// Tells the idle audio owner whether the program wants an open output outside a call.
    pub fn set_running(&self, on: bool) {
        let prev = self.shared.running.swap(on, Ordering::AcqRel);
        if on != prev {
            self.shared.notify();
        }
    }

    /// Whether the program is currently marked running.
    pub fn is_running(&self) -> bool {
        self.shared.is_running()
    }

    /// Linear gain clamped to `0.0..=1.0` (`0.0` when muted or non-finite).
    pub fn set_gain(&self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.shared
            .gain_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    /// Current linear gain in `0.0..=1.0`.
    pub fn gain(&self) -> f32 {
        self.shared.gain()
    }
}

impl ProgramTap {
    /// Whether the player currently wants an open output device outside a call.
    pub fn is_running(&self) -> bool {
        self.shared.is_running()
    }

    /// Returns a cloneable signal handle for observing `running` and registering wakeups.
    pub fn signal(&self) -> ProgramSignal {
        ProgramSignal {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Registers a callback invoked off the audio thread whenever `set_running` changes state.
    pub fn set_wake(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.shared.set_wake(wake);
    }

    /// Clears any registered wakeup callback.
    pub fn clear_wake(&self) {
        self.shared.set_wake(None);
    }

    /// Mixes buffered stereo 48 kHz program frames into `stereo_out` (interleaved L/R).
    ///
    /// Wait-free, zero allocation, zero locking. Leaves `stereo_out` bit-for-bit untouched when
    /// idle, underrun, or muted (`gain == 0.0`). Even when muted while running, frames are popped
    /// and `heard()` advances so playback remains synchronized.
    pub fn mix_into(&mut self, stereo_out: &mut [f32]) {
        let flush_target = self.shared.flush_target.load(Ordering::Acquire);
        if self.popped_frames < flush_target {
            let pending = (flush_target - self.popped_frames) as usize;
            let discard = pending.min(self.rx.slots());
            if discard > 0
                && let Ok(chunk) = self.rx.read_chunk(discard)
            {
                chunk.commit_all();
                self.popped_frames += discard as u64;
                self.shared
                    .consumed
                    .store(self.popped_frames, Ordering::Release);
            }
        }

        let running = self.shared.running.load(Ordering::Acquire);
        let available = self.rx.slots();
        if (!running && available == 0) || available == 0 {
            return;
        }

        let pairs = stereo_out.as_chunks_mut::<2>().0;
        let to_read = available.min(pairs.len());
        if to_read == 0 {
            return;
        }

        let gain = self.shared.gain();
        let Ok(chunk) = self.rx.read_chunk(to_read) else {
            return;
        };
        if gain > 0.0 {
            let (first, second) = chunk.as_slices();
            let n0 = first.len();
            for (dst, src) in pairs[..n0].iter_mut().zip(first) {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
            for (dst, src) in pairs[n0..n0 + second.len()].iter_mut().zip(second) {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
        }
        chunk.commit_all();

        self.popped_frames += to_read as u64;
        self.shared
            .consumed
            .store(self.popped_frames, Ordering::Release);

        if gain > 0.0 {
            // Clamp after mixing so the echo canceller's reference matches the speaker output.
            for sample in stereo_out {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn capacity_is_400_ms_stereo_48k_and_odd_trailing_sample_is_ignored() {
        let (mut feed, mut tap) = program();
        assert_eq!(RING_FRAMES, 19_200);

        let odd = vec![0.25_f32; RING_FRAMES * 2 + 1];
        assert_eq!(feed.push(&odd), RING_FRAMES * 2);
        assert_eq!(feed.push(&[0.5, 0.5]), 0);

        let mut out = vec![0.0_f32; RING_FRAMES * 2];
        tap.mix_into(&mut out);
        assert_eq!(feed.heard(), RING_FRAMES as u64);
        assert!(out.iter().all(|&s| s == 0.25));

        // After draining, the full capacity is writable again across the ring boundary.
        let half = vec![0.1_f32; RING_FRAMES];
        assert_eq!(feed.push(&half), RING_FRAMES);
        let mut out_half = vec![0.0_f32; RING_FRAMES];
        tap.mix_into(&mut out_half);
        assert_eq!(feed.heard(), (RING_FRAMES + RING_FRAMES / 2) as u64);
    }

    #[test]
    fn push_and_pop_wraparound_preserves_sample_order_and_stereo_channels() {
        let (mut feed, mut tap) = program();
        let step_frames = 12_000usize;
        let mut seq = 1u32;

        for _ in 0..5 {
            let mut input = Vec::with_capacity(step_frames * 2);
            for _ in 0..step_frames {
                let l = (seq as f32) * 1e-6;
                let r = -((seq as f32) * 1e-6);
                input.push(l);
                input.push(r);
                seq += 1;
            }
            assert_eq!(feed.push(&input), input.len());

            let mut out = vec![0.0_f32; step_frames * 2];
            tap.mix_into(&mut out);
            for (dst, src) in out.iter().zip(input.iter()) {
                assert_eq!(dst.to_bits(), src.to_bits());
            }
        }
        assert_eq!(feed.heard(), (step_frames * 5) as u64);
    }

    #[test]
    fn gain_is_clamped_and_muted_playback_advances_heard_without_modifying_output() {
        let (mut feed, mut tap) = program();
        feed.set_running(true);

        for (set_gain, expected) in [(-1.0, 0.0), (0.5, 0.25), (3.0, 0.5), (f32::NAN, 0.0)] {
            feed.set_gain(set_gain);
            let samples = vec![0.5_f32; 480 * 2];
            assert_eq!(feed.push(&samples), samples.len());
            let mut out = vec![0.0_f32; 480 * 2];
            tap.mix_into(&mut out);
            assert!(out.iter().all(|&s| s == expected), "gain={set_gain}");
        }

        // Muted while running: existing output samples stay bit-for-bit identical while `heard`
        // keeps advancing.
        let before = feed.heard();
        feed.set_gain(0.0);
        assert_eq!(feed.push(&vec![0.8_f32; 480 * 2]), 480 * 2);
        let sentinel = vec![1.25_f32; 480 * 2];
        let mut out = sentinel.clone();
        tap.mix_into(&mut out);
        assert_eq!(
            out.iter().map(|s| s.to_bits()).collect::<Vec<_>>(),
            sentinel.iter().map(|s| s.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(feed.heard(), before + 480);
    }

    #[test]
    fn underrun_leaves_output_untouched_and_does_not_advance_heard() {
        let (mut feed, mut tap) = program();
        feed.set_running(true);

        assert_eq!(feed.push(&[0.2, -0.2, 0.4, -0.4]), 4);
        let mut out = vec![0.0_f32; 8];
        tap.mix_into(&mut out);
        assert_eq!(out, vec![0.2, -0.2, 0.4, -0.4, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(feed.heard(), 2);

        // Next pull finds the ring empty while running: outputs silence (leaves buffer untouched)
        // and does not advance `heard`.
        let mut dry = vec![0.125_f32; 8];
        tap.mix_into(&mut dry);
        assert_eq!(dry, vec![0.125_f32; 8]);
        assert_eq!(feed.heard(), 2);
    }

    #[test]
    fn flush_discards_old_samples_resets_heard_and_preserves_samples_pushed_after_flush() {
        let (mut feed, mut tap) = program();
        feed.set_running(true);

        let old = vec![0.75_f32; 1000 * 2];
        assert_eq!(feed.push(&old), old.len());
        let mut first = vec![0.0_f32; 200 * 2];
        tap.mix_into(&mut first);
        assert_eq!(feed.heard(), 200);

        feed.flush();
        assert_eq!(feed.heard(), 0);

        // Push fresh samples immediately after flush before the callback drains the old tail.
        let fresh = vec![-0.25_f32; 300 * 2];
        assert_eq!(feed.push(&fresh), fresh.len());
        assert_eq!(feed.heard(), 0);

        let mut out = vec![0.0_f32; 300 * 2];
        tap.mix_into(&mut out);
        assert!(out.iter().all(|&s| s == -0.25));
        assert_eq!(feed.heard(), 300);
    }

    #[test]
    fn wake_callback_fires_on_running_transitions() {
        let (feed, tap) = program();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        tap.set_wake(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));

        feed.set_running(false);
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        feed.set_running(true);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        feed.set_running(true);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        feed.set_running(false);
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        tap.clear_wake();
        feed.set_running(true);
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn clamping_caps_mixed_sum_at_full_scale_and_idle_tap_leaves_buffer_identical() {
        let (mut feed, mut tap) = program();

        // Idle tap (not running, empty) must not touch even out-of-range sentinel values.
        let sentinel = vec![1.25_f32, -1.5, 0.3, -0.7];
        let mut out = sentinel.clone();
        tap.mix_into(&mut out);
        assert_eq!(
            out.iter().map(|s| s.to_bits()).collect::<Vec<_>>(),
            sentinel.iter().map(|s| s.to_bits()).collect::<Vec<_>>()
        );

        feed.set_running(true);
        assert_eq!(feed.push(&[0.8, -0.8, 0.2, -0.2]), 4);
        let mut mixed = vec![0.6, -0.6, 0.1, -0.1];
        tap.mix_into(&mut mixed);
        assert_eq!(mixed, vec![1.0, -1.0, 0.3, -0.3]);
    }
}
