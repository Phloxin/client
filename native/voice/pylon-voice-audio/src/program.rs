// The continuous stereo 48 kHz sounds that are not a call's, each fed by a thread of its own (the
// file player, a web page) and mixed by the speaker's pull callback.
//
// Like cues, they are added after the mixer has applied output volume, attenuation, deafen, and the
// call limiter, and before the echo canceller's reference capture so remote participants do not
// hear them. Only the sum of everything is clamped to full scale.
//
// There are `MAX_SOURCES` places, all made with the first source and kept until the last end goes:
// a source is added by taking a place and removed by giving it back, on the feeding side alone. The
// audio callback is never asked, so it makes no difference whether an output runs or who owns the
// tap at that moment, and nothing is allocated or freed for it.
//
// Samples cross to the audio thread through a preallocated wait-free ring (`rtrb`) storing stereo
// `[f32; 2]` frames, so an odd sample count can never split a frame. What is no finite number goes
// in as silence, so that the callback need not look for it. The audio callback never allocates,
// frees, blocks, or locks.
//
// What a source that has stopped left in its ring is played out like a cue: within `LATE`, for a
// device that takes its time to open, and never later.

use std::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::cue::LATE;

/// Output sample rate expected by the speaker pull callback.
pub const SAMPLE_RATE: u32 = 48_000;
/// Interleaved stereo channel count.
pub const CHANNELS: usize = 2;
/// Ring buffer capacity in stereo frames: 400 ms at 48 kHz (38,400 `f32` samples).
pub const RING_FRAMES: usize = (SAMPLE_RATE as usize * 400) / 1000;
/// How many sources there can be at once, the one `program` returns included.
pub const MAX_SOURCES: usize = 4;

/// What `hold_fill` is given unless there is a reason for another value.
pub const HELD_FILL: Duration = Duration::from_millis(40);
/// How far a held fill may be from its target before it is corrected: 10 ms.
const BAND: usize = 480;
/// A held fill this far above its target is cut down to it at once: the feeding thread, or the
/// output, stood still for a while. One dropped frame after another would take seconds.
const CUT: usize = 4 * BAND;
/// One frame is dropped or repeated in this many (2 ms), which follows a clock up to 1 % off.
const SPACING: usize = 96;

type WakeFn = Arc<dyn Fn() + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What both ends of all the sources share. The callback never touches the mutexes.
struct Shared {
    /// A bit for each place the callback has to look at: its source runs, or has frames waiting, or
    /// frames to discard. Set after every such change, cleared by the callback.
    work: AtomicU32,
    /// A bit for each source that wants an open output device outside a call.
    running: AtomicU32,
    places: [Place; MAX_SOURCES],
    /// The feeding ends of the places nobody has.
    free: Mutex<Vec<FeedingEnd>>,
    /// Optional wakeup invoked off the audio thread when `running` changes.
    wake: Mutex<Option<WakeFn>>,
    /// Active output device latency in microseconds, updated when playback opens or closes.
    output_delay_us: AtomicU64,
    /// What `Place::stopped_at` counts from.
    since: Instant,
}

struct Place {
    /// Total stereo frames ever consumed (played or discarded) by the audio callback.
    consumed: AtomicU64,
    /// Absolute frame index up to which a pending `flush()` asks the callback to discard buffered
    /// frames without counting them toward `heard()`.
    flush_target: AtomicU64,
    /// Linear gain stored as `f32` bits, clamped to `0.0..=1.0`.
    gain_bits: AtomicU32,
    /// The fill to hold, in frames; 0 when it is not held.
    held: AtomicU32,
    /// The frames pushed before a source here last stopped, and when that was, in ms.
    stopped_frames: AtomicU64,
    stopped_at: AtomicU64,
    dropped: AtomicU64,
    padded: AtomicU64,
    underruns: AtomicU64,
}

impl Place {
    fn new() -> Place {
        Place {
            consumed: AtomicU64::new(0),
            flush_target: AtomicU64::new(0),
            gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            held: AtomicU32::new(0),
            stopped_frames: AtomicU64::new(0),
            stopped_at: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            padded: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
        }
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Acquire))
    }
}

impl Shared {
    fn is_running(&self, at: usize) -> bool {
        self.running.load(Ordering::Acquire) & (1 << at) != 0
    }

    fn any_running(&self) -> bool {
        self.running.load(Ordering::Acquire) != 0
    }

    fn now_ms(&self) -> u64 {
        self.since.elapsed().as_millis() as u64
    }

    /// Whether it is too late to play what the source at `place` left as it stopped.
    fn too_late(&self, place: &Place) -> bool {
        let stopped_at = place.stopped_at.load(Ordering::Relaxed);
        self.now_ms().saturating_sub(stopped_at) > LATE.as_millis() as u64
    }

    /// Whether a source that has stopped still has something to be played.
    fn is_unfinished(&self) -> bool {
        self.places.iter().any(|place| {
            let stopped = place.stopped_frames.load(Ordering::Acquire);
            stopped > place.consumed.load(Ordering::Acquire)
                && stopped > place.flush_target.load(Ordering::Acquire)
                && !self.too_late(place)
        })
    }

    /// Has the callback look at the place `at`. After what it is to see there: whichever of this and
    /// its clearing the bit comes first, it finds it.
    fn look_at(&self, at: usize) {
        self.work.fetch_or(1 << at, Ordering::AcqRel);
    }

    fn set_running(&self, at: usize, on: bool) {
        let bit = 1 << at;
        let before = if on {
            self.running.fetch_or(bit, Ordering::AcqRel)
        } else {
            self.running.fetch_and(!bit, Ordering::AcqRel)
        };
        self.look_at(at);
        if on != (before & bit != 0) {
            let wake = lock(&self.wake).clone();
            if let Some(wake) = wake {
                wake();
            }
        }
    }

    fn set_wake(&self, wake: Option<WakeFn>) {
        *lock(&self.wake) = wake;
    }
}

/// A place's feeding end, passed on from one source to the next.
struct FeedingEnd {
    at: usize,
    tx: Producer<[f32; 2]>,
    /// Total stereo frames ever pushed into the ring (never reset).
    pushed_frames: u64,
}

/// Lightweight handle for observing whether any source wants an output open and registering a
/// wakeup callback without owning the rings' far ends.
#[derive(Clone)]
pub struct ProgramSignal {
    shared: Arc<Shared>,
}

impl ProgramSignal {
    /// Whether any source currently wants an open output device outside a call.
    pub fn is_running(&self) -> bool {
        self.shared.any_running()
    }

    /// Whether a source that has stopped left something that is still to be played, for 2 s after
    /// it stopped: one that started and stopped again before anybody opened an output for it.
    pub fn is_unfinished(&self) -> bool {
        self.shared.is_unfinished()
    }

    /// Registers a callback invoked off the audio thread whenever a source starts or stops running.
    pub fn set_wake(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.shared.set_wake(wake);
    }

    /// Clears any registered wakeup callback.
    pub fn clear_wake(&self) {
        self.shared.set_wake(None);
    }

    /// Records the active output device latency so video surfaces can synchronize against sound.
    pub fn set_output_delay(&self, delay: Duration) {
        let us = delay.as_micros().min(u128::from(u64::MAX)) as u64;
        self.shared.output_delay_us.store(us, Ordering::Release);
    }
}

/// Adds sources beside the first one, from any thread and at any time: whoever owns the tap plays
/// them too.
#[derive(Clone)]
pub struct ProgramSources {
    shared: Arc<Shared>,
}

impl ProgramSources {
    /// A source of its own, at full gain, not running and with no fill held; `None` while there are
    /// `MAX_SOURCES`. Dropping it removes it: what it has not played by then is never heard.
    ///
    /// Frames the source before it left are discarded by the next pull. Until an output runs they
    /// may take room in the ring, so a source is set running without waiting for room.
    pub fn add(&self) -> Option<ProgramFeed> {
        let mut free = lock(&self.shared.free);
        // The one with the least left in its ring.
        let (index, _) = free
            .iter()
            .enumerate()
            .max_by_key(|(_, end)| end.tx.slots())?;
        let end = free.swap_remove(index);
        drop(free);
        let place = &self.shared.places[end.at];
        place.gain_bits.store(1.0_f32.to_bits(), Ordering::Release);
        place.held.store(0, Ordering::Release);
        for count in [&place.dropped, &place.padded, &place.underruns] {
            count.store(0, Ordering::Relaxed);
        }
        Some(ProgramFeed {
            end: Some(end),
            shared: Arc::clone(&self.shared),
        })
    }

    /// Returns the active output device latency last reported by the audio output stream.
    pub fn output_delay(&self) -> Duration {
        Duration::from_micros(self.shared.output_delay_us.load(Ordering::Acquire))
    }
}

/// How a source plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProgramFigures {
    /// Frames pushed and not yet taken by the output: what is pushed now is taken this much later
    /// (48 to the ms), and heard after the output device's own delay on top.
    pub fill: u64,
    /// Frames left out to hold the fill.
    pub dropped: u64,
    /// Frames played twice to hold the fill.
    pub padded: u64,
    /// Times a held source ran dry while running; it plays again once its fill is back.
    pub underruns: u64,
}

/// Producer end of a source, held by the thread that makes its sound. Dropping it removes the
/// source.
pub struct ProgramFeed {
    /// There until it is dropped.
    end: Option<FeedingEnd>,
    shared: Arc<Shared>,
}

/// Audio-callback consumer end of every source, mixed by `VoiceAudio` (inside a call or in
/// `IdleAudio`).
pub struct ProgramTap {
    sources: [Source; MAX_SOURCES],
    shared: Arc<Shared>,
}

/// The callback's side of a place.
struct Source {
    rx: Consumer<[f32; 2]>,
    /// Total stereo frames ever popped or discarded from the ring (never reset).
    popped_frames: u64,
    /// The flush last seen.
    flushed: u64,
    /// Held: it has been filled up to its target since it last began or ran dry.
    playing: bool,
    /// Held: what is being done about the fill, until it is back at its target.
    correcting: Correcting,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Correcting {
    No,
    Dropping,
    Repeating,
}

/// Creates the first source (`ProgramFeed`) and the audio-callback consumer of every source
/// (`ProgramTap`), whose `sources` adds more. Each has a 400 ms stereo 48 kHz wait-free ring buffer
/// (38,400 `f32` samples = 19,200 stereo frames).
pub fn program() -> (ProgramFeed, ProgramTap) {
    let mut free = Vec::with_capacity(MAX_SOURCES);
    let sources = std::array::from_fn(|at| {
        let (tx, rx) = RingBuffer::new(RING_FRAMES);
        free.push(FeedingEnd {
            at,
            tx,
            pushed_frames: 0,
        });
        Source {
            rx,
            popped_frames: 0,
            flushed: 0,
            playing: false,
            correcting: Correcting::No,
        }
    });
    let first = free.swap_remove(0);
    let shared = Arc::new(Shared {
        work: AtomicU32::new(0),
        running: AtomicU32::new(0),
        places: std::array::from_fn(|_| Place::new()),
        free: Mutex::new(free),
        wake: Mutex::new(None),
        output_delay_us: AtomicU64::new(0),
        since: Instant::now(),
    });
    (
        ProgramFeed {
            end: Some(first),
            shared: Arc::clone(&shared),
        },
        ProgramTap { sources, shared },
    )
}

impl ProgramFeed {
    fn end(&self) -> &FeedingEnd {
        self.end.as_ref().expect("there until it is dropped")
    }

    fn place(&self) -> &Place {
        &self.shared.places[self.end().at]
    }

    /// Pushes interleaved stereo 48 kHz `f32` samples (pairs of L/R). Any trailing odd sample is
    /// ignored so the ring never splits a stereo frame, and one that is infinite or no number is
    /// silence. Returns the number of `f32` samples written (always even).
    pub fn push(&mut self, stereo_48k: &[f32]) -> usize {
        let end = self.end.as_mut().expect("there until it is dropped");
        let pairs = stereo_48k.as_chunks::<2>().0;
        let to_write = pairs.len().min(end.tx.slots());
        if to_write == 0 {
            return 0;
        }
        let Ok(mut chunk) = end.tx.write_chunk(to_write) else {
            return 0;
        };
        let (first, second) = chunk.as_mut_slices();
        let (start, rest) = pairs.split_at(first.len());
        for (to, from) in [(first, start), (second, rest)] {
            for (dst, src) in to.iter_mut().zip(from) {
                *dst = src.map(|sample| if sample.is_finite() { sample } else { 0.0 });
            }
        }
        chunk.commit_all();
        end.pushed_frames += to_write as u64;
        self.shared.look_at(end.at);
        to_write * 2
    }

    /// Total stereo frames actually played out by the audio callback since the last `flush()`.
    /// Stands still whenever no output is running. With a fill held it is the place reached in what
    /// was pushed: frames dropped are counted, frames repeated are not. What a source left as it
    /// stopped and no output played within 2 s is dropped, and counted, by the next one that runs.
    pub fn heard(&self) -> u64 {
        let place = self.place();
        let consumed = place.consumed.load(Ordering::Acquire);
        let flush_target = place.flush_target.load(Ordering::Acquire);
        consumed.saturating_sub(flush_target)
    }

    /// Signals the audio callback to discard buffered samples pushed so far and resets `heard()`
    /// to 0 without blocking or waiting on the audio thread. Samples pushed after `flush()` are
    /// preserved and played once the discarded range has been drained.
    pub fn flush(&mut self) {
        let end = self.end();
        self.place()
            .flush_target
            .store(end.pushed_frames, Ordering::Release);
        self.shared.look_at(end.at);
    }

    /// Tells the idle audio owner whether this source wants an open output outside a call.
    pub fn set_running(&self, on: bool) {
        let end = self.end();
        if !on && self.is_running() {
            // What it left may be played for a while from now. Whoever sees the count sees the time.
            let place = self.place();
            place
                .stopped_at
                .store(self.shared.now_ms(), Ordering::Relaxed);
            place
                .stopped_frames
                .store(end.pushed_frames, Ordering::Release);
        }
        self.shared.set_running(end.at, on);
    }

    /// Whether this source is currently marked running.
    pub fn is_running(&self) -> bool {
        self.shared.is_running(self.end().at)
    }

    /// Linear gain clamped to `0.0..=1.0` (`0.0` when muted or non-finite).
    pub fn set_gain(&self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.place()
            .gain_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    /// Current linear gain in `0.0..=1.0`.
    pub fn gain(&self) -> f32 {
        self.place().gain()
    }

    /// For a source made on another clock than the output's, which `heard` cannot pace: holds the
    /// fill near `target` (`HELD_FILL`, and at most half the ring), so that the sound is always
    /// about that late. `None` takes frames as they come, as a new source does.
    ///
    /// While the source runs it is silent until the ring holds `target`, at the start and after it
    /// ran dry. A fill more than 10 ms away from the target is brought back to it by single frames
    /// left out or played twice, 2 ms apart; one more than 40 ms above it is cut down to it at once.
    /// The fill of a source pushed in steady blocks thus stays within 10 ms and one block of the
    /// target, once what it began with above that is gone (4 s at most). Nothing is resampled.
    ///
    /// The target is never less than what the output takes at a time and 20 ms on top, 30 ms for one
    /// that takes 10 ms: a source pushed in blocks of up to 10 ms would run dry below it.
    pub fn hold_fill(&self, target: Option<Duration>) {
        let frames = target.map_or(0, |target| {
            let frames = target.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000;
            frames.clamp(1, RING_FRAMES as u128 / 2) as u32
        });
        self.place().held.store(frames, Ordering::Release);
    }

    /// How it plays now. The counts are those since the source was added.
    pub fn figures(&self) -> ProgramFigures {
        let place = self.place();
        let flushed = place.flush_target.load(Ordering::Acquire);
        let consumed = place.consumed.load(Ordering::Acquire);
        ProgramFigures {
            fill: self.end().pushed_frames - consumed.max(flushed),
            dropped: place.dropped.load(Ordering::Relaxed),
            padded: place.padded.load(Ordering::Relaxed),
            underruns: place.underruns.load(Ordering::Relaxed),
        }
    }
}

impl Drop for ProgramFeed {
    fn drop(&mut self) {
        self.flush();
        self.set_running(false);
        lock(&self.shared.free).extend(self.end.take());
    }
}

impl ProgramTap {
    /// Whether any source currently wants an open output device outside a call.
    pub fn is_running(&self) -> bool {
        self.shared.any_running()
    }

    /// Returns a cloneable signal handle for observing `running` and registering wakeups.
    pub fn signal(&self) -> ProgramSignal {
        ProgramSignal {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Returns a cloneable handle that adds sources, whoever owns this tap by then.
    pub fn sources(&self) -> ProgramSources {
        ProgramSources {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Registers a callback invoked off the audio thread whenever a source starts or stops running.
    pub fn set_wake(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.shared.set_wake(wake);
    }

    /// Clears any registered wakeup callback.
    pub fn clear_wake(&self) {
        self.shared.set_wake(None);
    }

    /// Records the active output device latency so video surfaces can synchronize against sound.
    pub fn set_output_delay(&self, delay: Duration) {
        let us = delay.as_micros().min(u128::from(u64::MAX)) as u64;
        self.shared.output_delay_us.store(us, Ordering::Release);
    }

    /// Mixes the buffered stereo 48 kHz frames of every source into `stereo_out` (interleaved L/R).
    ///
    /// Wait-free, zero allocation, zero locking. Leaves `stereo_out` bit-for-bit untouched when
    /// idle, underrun, or muted (`gain == 0.0`). Even when muted while running, frames are popped
    /// and `heard()` advances so playback remains synchronized. With nothing running and nothing
    /// left to play it is one relaxed load.
    pub fn mix_into(&mut self, stereo_out: &mut [f32]) {
        let shared = &*self.shared;
        let work = shared.work.load(Ordering::Relaxed);
        if work == 0 {
            return;
        }
        let mut mixed = false;
        for (at, source) in self.sources.iter_mut().enumerate() {
            if work & (1 << at) == 0 {
                continue;
            }
            mixed |= source.mix(shared, at, stereo_out);
            if source.idle(shared, at) {
                shared.work.fetch_and(!(1 << at), Ordering::AcqRel);
                // What was done just before had set the bit that this cleared.
                if !source.idle(shared, at) {
                    shared.look_at(at);
                }
            }
        }
        if mixed {
            // Clamp after mixing so the echo canceller's reference matches the speaker output.
            for sample in stereo_out {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
    }
}

impl Source {
    /// Nothing to play and nothing to discard, now or on the next pull, unless the feeding end does
    /// something.
    fn idle(&self, shared: &Shared, at: usize) -> bool {
        !shared.is_running(at)
            && self.popped_frames >= shared.places[at].flush_target.load(Ordering::Acquire)
            && self.rx.slots() == 0
    }

    /// Takes `frames` out of the ring unplayed.
    fn discard(&mut self, place: &Place, frames: usize) {
        if let Ok(chunk) = self.rx.read_chunk(frames) {
            chunk.commit_all();
            self.popped(place, frames);
        }
    }

    fn popped(&mut self, place: &Place, frames: usize) {
        self.popped_frames += frames as u64;
        place.consumed.store(self.popped_frames, Ordering::Release);
    }

    /// Adds the source's next frames to `stereo_out`, not clamped. False when it is as it was.
    fn mix(&mut self, shared: &Shared, at: usize, stereo_out: &mut [f32]) -> bool {
        let place = &shared.places[at];
        let flush_target = place.flush_target.load(Ordering::Acquire);
        if flush_target != self.flushed {
            self.flushed = flush_target;
            self.playing = false;
        }
        if self.popped_frames < flush_target {
            let pending = (flush_target - self.popped_frames) as usize;
            self.discard(place, pending.min(self.rx.slots()));
        }
        let stopped = place.stopped_frames.load(Ordering::Acquire);
        if self.popped_frames < stopped && shared.too_late(place) {
            // No output ran since: it would say now what happened then.
            let pending = (stopped - self.popped_frames) as usize;
            self.discard(place, pending.min(self.rx.slots()));
        }

        let pairs = stereo_out.as_chunks_mut::<2>().0;
        // What was set before the frames were pushed is read after they are seen.
        let fill = self.rx.slots();
        #[cfg(test)]
        tests::frames_seen();
        let gain = place.gain();
        let held = place.held.load(Ordering::Acquire) as usize;
        let running = shared.is_running(at);
        if place.flush_target.load(Ordering::Acquire) != flush_target {
            // Flushed since, and maybe another source's by now: the frames seen are not to be heard,
            // least of all at its gain. The next pull discards them.
            return false;
        }
        let (to_read, correct) = if held > 0 && running {
            self.hold(place, held, fill, pairs.len())
        } else {
            self.playing = false;
            (fill.min(pairs.len()), 0)
        };
        if to_read == 0 {
            return false;
        }
        let Ok(chunk) = self.rx.read_chunk(to_read) else {
            return false;
        };
        if gain > 0.0 {
            let (first, second) = chunk.as_slices();
            let add = |dst: &mut [f32; 2], src: &[f32; 2]| {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            };
            // Its corrections are spread evenly over the pull: at the end of each stretch a frame is
            // left out, or the one before is played again.
            if let Some(stretch) = pairs.len().checked_div(correct) {
                let mut frames = first.iter().chain(second);
                let mut last = &[0.0; 2];
                for (n, dst) in pairs.iter_mut().enumerate() {
                    let corrects = (n + 1) % stretch == 0 && (n + 1) / stretch <= correct;
                    if !corrects || self.correcting == Correcting::Dropping {
                        let Some(src) = frames.next() else { break };
                        last = src;
                    }
                    add(dst, last);
                    if corrects && self.correcting == Correcting::Dropping {
                        frames.next();
                    }
                }
            } else {
                let n0 = first.len();
                for (dst, src) in pairs.iter_mut().zip(first) {
                    add(dst, src);
                }
                for (dst, src) in pairs[n0..].iter_mut().zip(second) {
                    add(dst, src);
                }
            }
        }
        chunk.commit_all();
        self.popped(place, to_read);
        gain > 0.0
    }

    /// For a pull of `wanted` frames with the ring at `fill`, to be held at `held`: how many to take
    /// out, and how many of them are left out, or missing and made up for, on the way.
    fn hold(
        &mut self,
        place: &Place,
        held: usize,
        mut fill: usize,
        wanted: usize,
    ) -> (usize, usize) {
        // At its lowest, `BAND` and a block pushed below the target, it still fills the pull.
        let target = held.max(wanted + 2 * BAND);
        if !self.playing {
            if fill < target {
                return (0, 0);
            }
            self.playing = true;
            self.correcting = Correcting::No;
        }
        if fill > target + CUT {
            let cut = fill - target;
            self.discard(place, cut);
            place.dropped.fetch_add(cut as u64, Ordering::Relaxed);
            fill = target;
        }
        self.correcting = if fill > target + BAND {
            Correcting::Dropping
        } else if fill + BAND < target {
            Correcting::Repeating
        } else {
            match self.correcting {
                Correcting::Dropping if fill > target => Correcting::Dropping,
                Correcting::Repeating if fill < target => Correcting::Repeating,
                _ => Correcting::No,
            }
        };
        // A pull of one frame has none before it to repeat.
        let most = match wanted {
            0 | 1 => 0,
            _ => (wanted / SPACING).max(1).min(fill.abs_diff(target)),
        };
        let (take, correct) = match self.correcting {
            Correcting::No => (wanted, 0),
            Correcting::Dropping => (wanted + most, most),
            Correcting::Repeating => (wanted - most, most),
        };
        if fill < take {
            // It ran dry: what is left is played as it is, and then it fills up again.
            place.underruns.fetch_add(1, Ordering::Relaxed);
            self.playing = false;
            return (fill, 0);
        }
        if correct > 0 {
            let count = if self.correcting == Correcting::Dropping {
                &place.dropped
            } else {
                &place.padded
            };
            count.fetch_add(correct as u64, Ordering::Relaxed);
        }
        (take, correct)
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

    /// Interleaved frames numbered from `from` on, 1/2^20 each, in the channel `side` alone: sums of
    /// such samples are exact.
    fn numbered(from: u32, frames: usize, side: usize) -> Vec<f32> {
        let mut samples = vec![0.0; frames * 2];
        for (n, frame) in samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            frame[side] = (from + n as u32) as f32 / (1u32 << 20) as f32;
        }
        samples
    }

    fn bits(samples: &[f32]) -> Vec<u32> {
        samples.iter().map(|s| s.to_bits()).collect()
    }

    /// The first source and as many more as there may be.
    fn all_sources() -> (Vec<ProgramFeed>, ProgramTap) {
        let (first, tap) = program();
        let sources = tap.sources();
        let mut feeds = vec![first];
        feeds.extend(std::iter::from_fn(|| sources.add()));
        assert_eq!(feeds.len(), MAX_SOURCES);
        (feeds, tap)
    }

    #[test]
    fn every_source_keeps_its_own_order_and_count_while_all_wrap_at_different_places() {
        let (mut feeds, mut tap) = all_sources();
        // Each a different size, so that no two wrap in the same pull; far apart, so that a frame
        // of one that turned up in another would show.
        let steps = [12_000usize, 7_001, 19_200, 4_799];
        let mut from = [1u32; MAX_SOURCES];
        for _ in 0..12 {
            for (at, feed) in feeds.iter_mut().enumerate() {
                let input = numbered(from[at], steps[at], at % 2);
                assert_eq!(feed.push(&input), input.len());
                from[at] += steps[at] as u32;
                let mut out = vec![0.0; RING_FRAMES * 2];
                tap.mix_into(&mut out);
                assert_eq!(bits(&out[..input.len()]), bits(&input), "source {at}");
                assert!(out[input.len()..].iter().all(|s| *s == 0.0));
                assert_eq!(feed.heard(), u64::from(from[at] - 1));
            }
        }
        for (at, feed) in feeds.iter_mut().enumerate() {
            let more = vec![0.0; RING_FRAMES * 2 + 2];
            assert_eq!(feed.push(&more), RING_FRAMES * 2, "source {at} is empty");
        }
    }

    #[test]
    fn a_source_that_runs_dry_adds_nothing_and_stands_still_while_the_others_play_on() {
        let (mut feeds, mut tap) = all_sources();
        for feed in &feeds {
            feed.set_running(true);
        }
        assert_eq!(feeds[1].push(&numbered(1, 100, 1)), 200);
        let others = numbered(1, 480, 0);
        assert_eq!(feeds[0].push(&others), 960);
        let mut out = vec![0.0; 960];
        tap.mix_into(&mut out);
        let mut expected = others.clone();
        for (sum, own) in expected.iter_mut().zip(numbered(1, 100, 1)) {
            *sum += own;
        }
        assert_eq!(bits(&out), bits(&expected));
        assert_eq!((feeds[0].heard(), feeds[1].heard()), (480, 100));

        assert_eq!(feeds[0].push(&others), 960);
        let mut out = vec![0.0; 960];
        tap.mix_into(&mut out);
        assert_eq!(bits(&out), bits(&others));
        assert_eq!((feeds[0].heard(), feeds[1].heard()), (960, 100));
        assert_eq!((feeds[2].heard(), feeds[3].heard()), (0, 0));
    }

    #[test]
    fn two_and_four_sources_are_added_up_and_only_the_sum_is_clamped() {
        for (given, sum) in [
            // On its way past full scale and back: clamped after each it would be 0.25 and 0.5.
            (&[0.75, -0.75][..], 0.5),
            (&[0.75, 0.5, -0.75, -0.5][..], 0.5),
            // And past it in the end.
            (&[0.5, 0.25][..], 1.0),
            (&[0.25, 0.25, 0.25, 0.25][..], 1.0),
        ] {
            let (mut feeds, mut tap) = all_sources();
            for (feed, value) in feeds.iter_mut().zip(given) {
                assert_eq!(feed.push(&[*value, -*value]), 2);
            }
            let mut out = vec![0.5, -0.5];
            tap.mix_into(&mut out);
            assert_eq!(out, [sum, -sum], "{given:?}");
        }
        // Each at a gain of its own.
        let (mut feeds, mut tap) = all_sources();
        for (feed, gain) in feeds.iter_mut().zip([0.5, 0.25, 0.0, 1.0]) {
            feed.set_gain(gain);
            assert_eq!(feed.push(&[0.25, 0.5]), 2);
        }
        let mut out = vec![0.0; 2];
        tap.mix_into(&mut out);
        assert_eq!(out, [0.4375, 0.875]);
    }

    #[test]
    fn a_place_given_back_is_a_fresh_source_though_no_output_ran_in_between() {
        let (_first, mut tap) = program();
        let sources = tap.sources();
        let kept = [sources.add().unwrap(), sources.add().unwrap()];
        for round in 0..20 {
            let mut feed = sources.add().unwrap();
            assert!(sources.add().is_none(), "there are only {MAX_SOURCES}");
            assert_eq!((feed.gain(), feed.is_running()), (1.0, false));
            assert_eq!(
                (feed.heard(), feed.figures()),
                (0, ProgramFigures::default())
            );
            feed.set_gain(0.25);
            feed.hold_fill(Some(HELD_FILL));
            feed.set_running(true);
            assert!(tap.is_running());
            feed.push(&[0.9; 960]);
            drop(feed);
            assert!(!tap.is_running(), "round {round}");
        }
        // None of what those left is heard, and the last one's place plays as a new one.
        let mut feed = sources.add().unwrap();
        assert_eq!(feed.push(&numbered(1, 480, 0)), 960);
        let mut out = vec![0.0; 960];
        tap.mix_into(&mut out);
        assert_eq!(bits(&out), bits(&numbered(1, 480, 0)));
        assert_eq!(feed.heard(), 480);
        drop(kept);
        assert_eq!(
            std::iter::from_fn(|| sources.add())
                .collect::<Vec<_>>()
                .len(),
            2
        );
    }

    #[test]
    fn once_every_source_has_stopped_played_out_or_gone_the_callback_has_nothing_to_look_at() {
        let (mut feeds, mut tap) = all_sources();
        let work = |tap: &ProgramTap| tap.shared.work.load(Ordering::Relaxed);
        assert_eq!(work(&tap), 0);
        let mut out = vec![0.0; 960];
        for feed in &mut feeds {
            feed.set_running(true);
            feed.push(&[0.1; 1920]);
        }
        tap.mix_into(&mut out);
        feeds[0].set_running(false);
        feeds[1].flush();
        feeds[1].set_running(false);
        drop(feeds.remove(3));
        assert_eq!(
            work(&tap),
            0b1111,
            "each still has something to discard or to play"
        );
        tap.mix_into(&mut out);
        // Stopped, a source plays out what it had; the one still running is looked at though dry.
        assert_eq!(feeds[0].heard(), 960);
        assert_eq!(work(&tap), 1 << feeds[2].end().at);
        feeds[2].set_running(false);
        tap.mix_into(&mut out);
        assert_eq!(work(&tap), 0);
        // Pushed without running, as a file player's last frames are.
        feeds[0].push(&[0.1; 2]);
        tap.mix_into(&mut out);
        assert_eq!((feeds[0].heard(), work(&tap)), (961, 0));
    }

    #[test]
    fn a_frame_pushed_just_as_the_callback_stops_looking_is_played_all_the_same() {
        let (mut feed, mut tap) = program();
        let done = Arc::new(AtomicU32::new(0));
        let pulling = std::thread::spawn({
            let done = Arc::clone(&done);
            move || {
                while done.load(Ordering::Relaxed) == 0 {
                    tap.mix_into(&mut [0.0; 4]);
                }
            }
        });
        // Never running, so that nothing but the push itself has the callback look.
        let mut missed = None;
        for n in 1..=200_000 {
            feed.push(&[0.1, 0.1]);
            let since = std::time::Instant::now();
            while feed.heard() < n && missed.is_none() {
                std::hint::spin_loop();
                if since.elapsed() > Duration::from_secs(5) {
                    missed = Some(n);
                }
            }
            if missed.is_some() {
                break;
            }
        }
        done.store(1, Ordering::Relaxed);
        pulling.join().unwrap();
        assert_eq!(missed, None);
    }

    #[test]
    fn an_output_is_wanted_while_any_source_runs_and_each_start_and_stop_is_told() {
        let (feeds, tap) = all_sources();
        let signal = tap.signal();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        signal.set_wake(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));
        let mut feeds = feeds.into_iter();
        let (first, second) = (feeds.next().unwrap(), feeds.next().unwrap());
        first.set_running(true);
        second.set_running(true);
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        first.set_running(false);
        assert!(signal.is_running() && second.is_running() && !first.is_running());
        // Removed while it runs.
        drop(second);
        assert!(!signal.is_running());
        assert_eq!(wakes.load(Ordering::Relaxed), 4);
        // Those that never ran tell nothing as they go.
        drop(feeds);
        assert_eq!(wakes.load(Ordering::Relaxed), 4);
    }

    /// `minutes` of a source whose clock runs `off` (0.005: half a percent fast), pushed in blocks
    /// of 10 ms, against an output that pulls `pull` frames at a time, its fill held at `held`.
    fn held_for(minutes: u64, off: f64, pull: usize, held: Duration) -> (ProgramFigures, String) {
        const PUSH: usize = 480;
        // The numbers go round: a 32-bit sample holds no more.
        const ROUND: u64 = 1 << 16;
        let (mut feed, mut tap) = program();
        feed.hold_fill(Some(held));
        feed.set_running(true);
        let target = held.as_millis() as u64 * 48;
        let target = target.max((pull + 2 * BAND) as u64);
        let near = (BAND + PUSH) as u64;

        let mut pushed = 0u64;
        let mut push = vec![0.0; PUSH * 2];
        let mut out = vec![0.0; pull * 2];
        let (mut last, mut left_out, mut again) = (None, 0u64, 0u64);
        let (mut lowest, mut highest) = (u64::MAX, 0);
        let (mut silent, mut played) = (0u64, 0u64);
        for at in (0..minutes * 60 * 48_000).step_by(pull) {
            while pushed as f64 <= at as f64 * (1.0 + off) {
                for frame in push.as_chunks_mut::<2>().0 {
                    let value = (pushed % ROUND + 1) as f32 / (1u32 << 20) as f32;
                    *frame = [value, -value];
                    pushed += 1;
                }
                assert_eq!(feed.push(&push), push.len());
            }
            // It starts up to a pull above its target, which is gone within seconds.
            if at >= 10 * 48_000 {
                let fill = feed.figures().fill;
                lowest = lowest.min(fill);
                highest = highest.max(fill);
            }
            out.fill(0.0);
            tap.mix_into(&mut out);
            for frame in out.as_chunks::<2>().0 {
                if frame[0] == 0.0 {
                    silent += 1;
                    assert_eq!(last, None, "silence after it began");
                    continue;
                }
                assert_eq!(frame[1], -frame[0]);
                let number = (frame[0] * (1u32 << 20) as f32) as u64 - 1;
                if let Some(last) = last {
                    match (number + ROUND - last) % ROUND {
                        0 => again += 1,
                        1 => {}
                        2 => left_out += 1,
                        jump => panic!("{jump} frames on at once"),
                    }
                }
                last = Some(number);
                played += 1;
            }
        }
        let figures = feed.figures();
        // Left out after the last frame of the last pull.
        left_out += (feed.heard() + ROUND - 1 - last.unwrap()) % ROUND;
        let told = format!(
            "{off:+} in pulls of {pull}: {figures:?}, fill {lowest} to {highest} (target {target}), {silent} silent at the start"
        );
        println!("{told}");
        assert_eq!(
            (figures.dropped, figures.padded),
            (left_out, again),
            "{told}"
        );
        assert_eq!(figures.underruns, 0, "{told}");
        assert!(
            lowest + near >= target && highest <= target + near,
            "{told}"
        );
        // Every frame pushed was played, left out, or is still there.
        assert_eq!(pushed + again, played + left_out + figures.fill, "{told}");
        assert_eq!(feed.heard() + figures.fill, pushed, "{told}");
        // The clocks are this far apart by the end; the fill hides no more of it than its band.
        let apart = (minutes * 60 * 48_000) as f64 * off;
        let corrected = left_out as f64 - again as f64;
        assert!(
            (corrected - apart).abs() <= 2.0 * near as f64,
            "{apart}: {told}"
        );
        // The other way only what it began with above its target, less than a pull.
        assert!(left_out.min(again) < pull as u64, "{told}");
        (figures, told)
    }

    #[test]
    fn a_held_fill_stays_near_its_target_for_ten_minutes_of_a_clock_half_a_percent_fast_or_slow() {
        for off in [0.005, -0.005] {
            held_for(10, off, 480, HELD_FILL);
        }
    }

    #[test]
    fn a_held_fill_does_so_whatever_an_output_pulls_at_a_time_and_however_low_the_target() {
        for off in [0.005, -0.005] {
            for pull in [128, 1_024, 2_048] {
                held_for(3, off, pull, HELD_FILL);
            }
            held_for(3, off, 480, Duration::from_millis(1));
        }
        // Two clocks that agree are never corrected.
        let (figures, told) = held_for(3, 0.0, 480, HELD_FILL);
        assert_eq!((figures.dropped, figures.padded), (0, 0), "{told}");
    }

    #[test]
    fn a_held_source_is_silent_until_its_fill_is_there_and_again_after_it_ran_dry() {
        let (mut feed, mut tap) = program();
        feed.hold_fill(Some(HELD_FILL));
        feed.set_running(true);
        let mut pull = |frames: usize| {
            let mut out = vec![0.0; frames * 2];
            tap.mix_into(&mut out);
            out
        };
        feed.push(&numbered(1, 1_919, 0));
        assert!(pull(480).iter().all(|s| *s == 0.0));
        assert_eq!((feed.heard(), feed.figures().fill), (0, 1_919));
        feed.push(&numbered(1_920, 1, 0));
        assert_eq!(bits(&pull(480)), bits(&numbered(1, 480, 0)));
        assert_eq!(feed.figures().fill, 1_440);

        // Nothing more comes: it is stretched by single frames, then its last frames are played
        // as they are, once, and it is silent.
        let mut left = 0;
        while feed.figures().underruns == 0 {
            left += pull(480).iter().filter(|s| **s != 0.0).count() as u64;
        }
        let figures = feed.figures();
        assert_eq!((figures.fill, figures.underruns), (0, 1));
        assert_eq!(left, 1_440 + figures.padded);
        assert!((1..=15).contains(&figures.padded), "{figures:?}");
        assert!(pull(480).iter().all(|s| *s == 0.0));
        feed.push(&numbered(1, 1_000, 0));
        assert!(pull(480).iter().all(|s| *s == 0.0));
        feed.push(&numbered(1_001, 920, 0));
        assert_eq!(bits(&pull(480)), bits(&numbered(1, 480, 0)));
        assert_eq!(feed.figures().underruns, 1, "waiting is no underrun");

        // Stopped, what is left is played out without waiting for a fill.
        feed.set_running(false);
        assert_eq!(bits(&pull(480)), bits(&numbered(481, 480, 0)));
        assert_eq!(bits(&pull(960)), bits(&numbered(961, 960, 0)));
        assert_eq!(feed.figures().fill, 0);
        assert_eq!(feed.figures().underruns, 1);
        // And a flush has the next frames wait for theirs.
        feed.set_running(true);
        feed.push(&numbered(1, 2_400, 0));
        assert!(pull(480).iter().any(|s| *s != 0.0));
        feed.flush();
        feed.push(&numbered(1, 1_000, 0));
        assert!(pull(480).iter().all(|s| *s == 0.0));
        assert_eq!((feed.heard(), feed.figures().fill), (0, 1_000));
    }

    #[test]
    fn a_held_fill_left_far_too_high_by_a_pause_is_cut_to_its_target_at_once_and_counted() {
        let (mut feed, mut tap) = program();
        feed.hold_fill(Some(Duration::from_millis(30)));
        feed.set_running(true);
        feed.push(&numbered(1, 1_440, 0));
        let mut out = vec![0.0; 960];
        tap.mix_into(&mut out);
        assert_eq!(feed.figures().fill, 960);
        // The output stood still for 200 ms.
        feed.push(&numbered(1_441, 9_600, 0));
        let mut out = vec![0.0; 960];
        tap.mix_into(&mut out);
        let figures = feed.figures();
        assert_eq!(figures.dropped, 10_560 - 1_440);
        assert_eq!(figures.fill, 960);
        assert_eq!(bits(&out), bits(&numbered(481 + 9_120, 480, 0)));
        assert_eq!(feed.heard(), 10_080);
        // Without a fill held nothing is ever left out.
        feed.hold_fill(None);
        feed.push(&numbered(1, 9_600, 0));
        let mut out = vec![0.0; 10_560 * 2];
        tap.mix_into(&mut out);
        assert!(out.as_chunks::<2>().0.iter().all(|frame| frame[0] != 0.0));
        assert_eq!(feed.figures().dropped, figures.dropped);
    }

    #[test]
    fn a_sample_that_is_infinite_or_no_number_is_silence_and_nothing_else_is_touched() {
        let (mut feeds, mut tap) = all_sources();
        feeds[1].hold_fill(Some(Duration::from_millis(1)));
        feeds[1].set_running(true);
        let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125];
        assert_eq!(feeds[0].push(&bad), 4);
        assert_eq!(feeds[1].push(&bad.repeat(1_000)), 4_000);
        assert_eq!(feeds[2].push(&[0.0625; 4]), 4);
        let mut out = vec![0.25; 4];
        tap.mix_into(&mut out);
        assert_eq!(out, [0.3125, 0.3125, 0.3125, 0.5625]);
        assert_eq!(feeds[0].heard(), 2);
        // As large as a number can be, it is one: held to full scale, whatever it meets there.
        feeds[1].flush();
        for (feed, value) in feeds
            .iter_mut()
            .zip([f32::MAX, f32::MAX, f32::MAX, f32::MIN])
        {
            feed.set_running(false);
            feed.push(&[value, -value]);
        }
        let mut out = vec![0.25; 2];
        tap.mix_into(&mut out);
        assert_eq!(out, [1.0, -1.0]);
    }

    #[test]
    fn a_new_source_has_neither_the_held_fill_nor_the_counts_of_the_one_before_in_its_place() {
        let (mut feeds, mut tap) = all_sources();
        let sources = tap.sources();
        let mut before = feeds.remove(1);
        let mut out = vec![0.0; 960];
        before.hold_fill(Some(HELD_FILL));
        before.set_running(true);
        before.push(&vec![0.1; 2 * 10_000]);
        while before.figures().underruns == 0 {
            tap.mix_into(&mut out);
        }
        let left = before.figures();
        assert!(left.dropped > 0 && left.padded > 0, "{left:?}");
        drop(before);

        let mut after = sources.add().unwrap();
        assert_eq!(after.figures(), ProgramFigures::default());
        // 10 ms are far less than was held there before: they are played at once.
        after.set_running(true);
        assert_eq!(after.push(&numbered(1, 480, 0)), 960);
        out.fill(0.0);
        tap.mix_into(&mut out);
        assert_eq!(bits(&out), bits(&numbered(1, 480, 0)));
        assert_eq!(after.figures(), ProgramFigures::default());
    }

    #[test]
    fn a_new_source_gets_the_place_with_the_most_room_while_no_output_runs() {
        let (_first, tap) = program();
        let sources = tap.sources();
        let mut full = sources.add().unwrap();
        assert_eq!(full.push(&vec![0.1; RING_FRAMES * 2]), RING_FRAMES * 2);
        drop(full);
        let mut feeds = [sources.add().unwrap(), sources.add().unwrap()];
        for feed in &mut feeds {
            assert_eq!(feed.push(&vec![0.1; RING_FRAMES * 2]), RING_FRAMES * 2);
        }
    }

    #[test]
    fn what_a_stopped_sound_left_is_played_out_within_2_s_and_not_any_later() {
        let (mut feeds, mut tap) = all_sources();
        let signal = tap.signal();
        assert!(!signal.is_unfinished());
        for feed in &mut feeds[..2] {
            feed.set_running(true);
            feed.push(&numbered(1, 960, 0));
        }
        assert!(!signal.is_unfinished(), "nothing has stopped");
        feeds[0].set_running(false);
        assert!(signal.is_unfinished());
        let mut out = vec![0.0; 960];
        tap.mix_into(&mut out);
        assert_eq!((feeds[0].heard(), feeds[1].heard()), (480, 480));
        assert!(signal.is_unfinished());

        // No output runs for a while. One stopped, one still runs, and one never did.
        assert_eq!(feeds[2].push(&numbered(1, 480, 1)), 960);
        std::thread::sleep(crate::cue::LATE + Duration::from_millis(20));
        assert!(!signal.is_unfinished(), "too late for it");
        // The one that stopped starts again: only what is new of it is heard.
        feeds[0].set_running(true);
        assert_eq!(feeds[0].push(&[0.0, 0.25]), 2);
        out.fill(0.0);
        tap.mix_into(&mut out);
        let mut expected = numbered(481, 480, 0);
        for (sum, own) in expected.iter_mut().zip(numbered(1, 480, 1)) {
            *sum += own;
        }
        expected[1] += 0.25;
        assert_eq!(bits(&out), bits(&expected));
        // What was left out counts as passed, so that its feeder's place in the sound is right.
        assert_eq!(feeds[0].heard(), 961);
        // Flushed or gone, there is nothing of it left to play.
        feeds[1].set_running(false);
        feeds[0].push(&[0.1; 20]);
        feeds[0].set_running(false);
        assert!(signal.is_unfinished());
        feeds[0].flush();
        assert!(!signal.is_unfinished());
        feeds[1].set_running(true);
        feeds[1].push(&[0.1; 20]);
        drop(feeds);
        assert!(!signal.is_unfinished());
    }

    thread_local! {
        /// Run once by the next pull on this thread, when it has seen how many frames there are and
        /// nothing else of the source.
        static ON_FRAMES_SEEN: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) fn frames_seen() {
        if let Some(run) = ON_FRAMES_SEEN.take() {
            run();
        }
    }

    #[test]
    fn a_muted_source_is_not_heard_at_the_gain_of_one_that_takes_its_place_during_a_pull() {
        let (mut muted, mut tap) = program();
        let sources = tap.sources();
        muted.set_gain(0.0);
        muted.push(&[0.5; 2 * 480]);
        let next = std::rc::Rc::new(std::cell::Cell::new(None));
        ON_FRAMES_SEEN.set(Some(Box::new({
            let next = std::rc::Rc::clone(&next);
            move || {
                drop(muted);
                let others: Vec<_> = std::iter::from_fn(|| sources.add()).collect();
                let mut feed = others.into_iter().find(|feed| feed.end().at == 0).unwrap();
                feed.set_gain(1.0);
                feed.push(&[0.25; 2 * 480]);
                next.set(Some(feed));
            }
        })));
        let mut out = vec![0.0; 2 * 480];
        tap.mix_into(&mut out);
        assert!(out.iter().all(|s| *s == 0.0), "{}", out[0]);
        // The one that took its place is heard from its first frame.
        let feed = next.take().unwrap();
        tap.mix_into(&mut out);
        assert!(out.iter().all(|s| *s == 0.25), "{}", out[0]);
        assert_eq!(feed.heard(), 480);
    }

    #[test]
    fn output_delay_set_on_tap_is_visible_on_sources() {
        let (_feed, tap) = program();
        let sources = tap.sources();
        assert_eq!(sources.output_delay(), Duration::ZERO);

        tap.set_output_delay(Duration::from_micros(23_450));
        assert_eq!(sources.output_delay(), Duration::from_micros(23_450));

        tap.set_output_delay(Duration::ZERO);
        assert_eq!(sources.output_delay(), Duration::ZERO);
    }
}
