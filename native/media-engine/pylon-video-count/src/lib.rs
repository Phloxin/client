// An output that shows nothing and counts: each picture handed to it is let go at once (its
// surface goes back to the decoder), and per sink it keeps what the user-facing figures are made
// of: pictures handed out, how long each stayed before the next, how late each hand-out was,
// order, sizes, capture to hand-out. A handle reads them from any thread.
//
// The presenter calls `present` on its own thread, which must never block: a hand-out takes one
// short lock that only a reader's copy of the figures competes for, and allocates nothing once
// its sink is known.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Instant, SystemTime},
};

use pylon_video_output::{FrameOutput, Picture, PresentedFrame, SinkId};
use serde::Serialize;

#[cfg(test)]
mod tests;

/// Width of one bucket of the stay histogram: fine enough to tell 16.7 ms from 33.3 ms, and one
/// refresh more or less at any rate up to 500 Hz.
pub const STAY_BUCKET_US: u64 = 1_000;
/// Buckets of the stay histogram below `LONG_STAY_US`; one more counts every stay from there on.
pub const STAY_BUCKETS: usize = 100;
/// A stay longer than this is one the user sees as a stall.
pub const LONG_STAY_US: u64 = 100_000;
/// A hand-out more than this after its picture's moment is counted late.
pub const LATE_US: i64 = 5_000;
/// Width of one bucket of the capture to hand-out histogram.
pub const CAPTURE_BUCKET_US: u64 = 5_000;
/// Buckets of the capture to hand-out histogram (0 to 500 ms); one more counts every one from
/// there on.
pub const CAPTURE_BUCKETS: usize = 100;
/// Sizes kept per sink: the first one and the first 32 changes after it; later changes are only
/// counted, so that a stream that keeps resizing cannot grow the figures.
pub const SIZES_KEPT: usize = 33;

/// Where the output reads the time of a hand-out: the presenter's clock and the wall clock that
/// capture times are on. Injected so that tests drive it.
pub trait Clock: Send + 'static {
    fn now(&self) -> Instant;
    fn wall(&self) -> SystemTime;
}

/// The system's clocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// One size a sink's pictures had (the visible part), and the hand-out it began at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SizeSeen {
    pub width: u32,
    pub height: u32,
    /// Microseconds since the output's epoch.
    pub since_us: u64,
}

/// One sink's figures since the last reset, as plain data. Instants are microseconds since the
/// epoch the output was made with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SinkCounts {
    pub sink: SinkId,
    /// No `sink_removed` since its last picture.
    pub active: bool,
    /// `sink_removed` calls for it.
    pub sink_removed: u64,
    pub pictures: u64,
    pub first_handout_us: Option<u64>,
    /// Stays measured: each picture's stay is the time to the next hand-out of its sink, so the
    /// last picture before a removal has none.
    pub stays: u64,
    pub stay_longest_us: u64,
    /// Stays longer than `LONG_STAY_US`, and their total.
    pub long_stays: u64,
    pub long_stays_total_us: u64,
    /// `STAY_BUCKETS` buckets of `STAY_BUCKET_US` from 0, then one for every stay from
    /// `STAY_BUCKETS * STAY_BUCKET_US` on.
    pub stay_histogram: Vec<u64>,
    /// The latest hand-out against its picture's `presentation` instant (negative when every one
    /// came early), and how many were more than `LATE_US` late.
    pub late_most_us: Option<i64>,
    pub late: u64,
    /// Pictures whose `timestamp_us` or `frame` did not increase over the sink's picture before.
    pub out_of_order: u64,
    pub sizes: Vec<SizeSeen>,
    /// Size changes after the `SIZES_KEPT` sizes kept.
    pub sizes_not_kept: u64,
    /// The size of the sink's last picture, and the hand-out it began at (which may be before the
    /// reset): what the next taking's first size is compared with, also when `sizes` overflowed.
    pub last_size: Option<SizeSeen>,
    /// Pictures with a capture time, and capture to hand-out over them on the wall clock.
    pub captured: u64,
    pub capture_least_us: Option<i64>,
    pub capture_most_us: Option<i64>,
    /// Hand-outs the wall clock put before their capture (the sender's clock mapped ahead).
    pub capture_negative: u64,
    /// `CAPTURE_BUCKETS` buckets of `CAPTURE_BUCKET_US` from 0, then one for every one from
    /// `CAPTURE_BUCKETS * CAPTURE_BUCKET_US` on.
    pub capture_histogram: Vec<u64>,
}

/// The picture before, of a sink: what the next one's stay and order are measured against.
#[derive(Clone, Copy)]
struct Last {
    at: Instant,
    timestamp_us: u64,
    frame: u64,
}

/// A sink's figures since the last reset.
#[derive(Default)]
struct Figures {
    sink_removed: u64,
    pictures: u64,
    first_handout: Option<Instant>,
    stays: u64,
    stay_longest_us: u64,
    long_stays: u64,
    long_stays_total_us: u64,
    stay_histogram: Vec<u64>,
    late_most_us: Option<i64>,
    late: u64,
    out_of_order: u64,
    sizes: Vec<SizeSeen>,
    sizes_not_kept: u64,
    captured: u64,
    capture_least_us: Option<i64>,
    capture_most_us: Option<i64>,
    capture_negative: u64,
    capture_histogram: Vec<u64>,
}

impl Figures {
    /// The only allocations of a sink: its histograms and the room for its sizes.
    fn new() -> Figures {
        Figures {
            stay_histogram: vec![0; STAY_BUCKETS + 1],
            sizes: Vec::with_capacity(SIZES_KEPT),
            capture_histogram: vec![0; CAPTURE_BUCKETS + 1],
            ..Figures::default()
        }
    }

    /// Zeroes every figure in place, keeping the room already made.
    fn clear(&mut self) {
        let mut stay_histogram = std::mem::take(&mut self.stay_histogram);
        let mut sizes = std::mem::take(&mut self.sizes);
        let mut capture_histogram = std::mem::take(&mut self.capture_histogram);
        stay_histogram.fill(0);
        sizes.clear();
        capture_histogram.fill(0);
        *self = Figures { stay_histogram, sizes, capture_histogram, ..Figures::default() };
    }
}

struct SinkState {
    /// What the next picture's stay and order are measured against; kept over a reset, so the
    /// stay that ends after one is counted in the new figures.
    last: Option<Last>,
    /// The size of its last picture, and when that size began; kept over a reset.
    size: Option<SizeSeen>,
    removed: bool,
    figures: Figures,
}

impl SinkState {
    fn new() -> SinkState {
        SinkState { last: None, size: None, removed: false, figures: Figures::new() }
    }

    fn record(&mut self, handout: &Handout, epoch: Instant) {
        self.removed = false;
        let f = &mut self.figures;
        f.pictures += 1;
        f.first_handout.get_or_insert(handout.at);

        if let Some(last) = self.last {
            let stay_us = micros(handout.at.saturating_duration_since(last.at));
            f.stays += 1;
            f.stay_longest_us = f.stay_longest_us.max(stay_us);
            if stay_us > LONG_STAY_US {
                f.long_stays += 1;
                f.long_stays_total_us += stay_us;
            }
            f.stay_histogram[((stay_us / STAY_BUCKET_US) as usize).min(STAY_BUCKETS)] += 1;
            if handout.timestamp_us <= last.timestamp_us || handout.frame <= last.frame {
                f.out_of_order += 1;
            }
        }
        self.last = Some(Last { at: handout.at, timestamp_us: handout.timestamp_us, frame: handout.frame });

        let late_us = signed_us(handout.at, handout.presentation);
        f.late_most_us = Some(f.late_most_us.map_or(late_us, |most| most.max(late_us)));
        if late_us > LATE_US {
            f.late += 1;
        }

        let (width, height) = handout.size;
        let changed = self.size.is_none_or(|size| (size.width, size.height) != handout.size);
        if changed {
            self.size = Some(SizeSeen { width, height, since_us: since(epoch, handout.at) });
        }
        if f.sizes.is_empty() || changed {
            if f.sizes.len() < SIZES_KEPT {
                f.sizes.push(SizeSeen { width, height, since_us: since(epoch, handout.at) });
            } else {
                f.sizes_not_kept += 1;
            }
        }

        if let Some(captured_us) = handout.capture_us {
            f.captured += 1;
            f.capture_least_us = Some(f.capture_least_us.map_or(captured_us, |least| least.min(captured_us)));
            f.capture_most_us = Some(f.capture_most_us.map_or(captured_us, |most| most.max(captured_us)));
            if captured_us < 0 {
                f.capture_negative += 1;
            } else {
                f.capture_histogram[((captured_us as u64 / CAPTURE_BUCKET_US) as usize).min(CAPTURE_BUCKETS)] += 1;
            }
        }
    }

    fn removed(&mut self) {
        self.removed = true;
        self.figures.sink_removed += 1;
        // A sink added again starts its timing afresh: the time it was gone is no picture's stay.
        self.last = None;
    }

    fn counts(&self, sink: SinkId, epoch: Instant) -> SinkCounts {
        let f = &self.figures;
        SinkCounts {
            sink,
            active: !self.removed,
            sink_removed: f.sink_removed,
            pictures: f.pictures,
            first_handout_us: f.first_handout.map(|at| since(epoch, at)),
            stays: f.stays,
            stay_longest_us: f.stay_longest_us,
            long_stays: f.long_stays,
            long_stays_total_us: f.long_stays_total_us,
            stay_histogram: f.stay_histogram.clone(),
            late_most_us: f.late_most_us,
            late: f.late,
            out_of_order: f.out_of_order,
            sizes: f.sizes.clone(),
            sizes_not_kept: f.sizes_not_kept,
            last_size: self.size,
            captured: f.captured,
            capture_least_us: f.capture_least_us,
            capture_most_us: f.capture_most_us,
            capture_negative: f.capture_negative,
            capture_histogram: f.capture_histogram.clone(),
        }
    }
}

/// What a hand-out is recorded from, read before the picture is let go.
struct Handout {
    at: Instant,
    presentation: Instant,
    timestamp_us: u64,
    frame: u64,
    size: (u32, u32),
    capture_us: Option<i64>,
}

struct Shared {
    epoch: Instant,
    sinks: BTreeMap<SinkId, SinkState>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The output: give it to the presenter. Its figures are read through the `Counts` made with it.
pub struct CountingOutput<C: Clock = SystemClock> {
    shared: Arc<Mutex<Shared>>,
    clock: C,
}

/// Reads a `CountingOutput`'s figures from any thread.
#[derive(Clone)]
pub struct Counts {
    shared: Arc<Mutex<Shared>>,
}

impl CountingOutput<SystemClock> {
    /// An output on the system's clocks; `epoch` is the instant the figures' microseconds count
    /// from (the process's epoch, so that they line up with `timestamp_us`).
    pub fn new(epoch: Instant) -> (CountingOutput<SystemClock>, Counts) {
        CountingOutput::with_clock(epoch, SystemClock)
    }
}

impl<C: Clock> CountingOutput<C> {
    pub fn with_clock(epoch: Instant, clock: C) -> (CountingOutput<C>, Counts) {
        let shared = Arc::new(Mutex::new(Shared { epoch, sinks: BTreeMap::new() }));
        (CountingOutput { shared: shared.clone(), clock }, Counts { shared })
    }
}

impl<P: Picture, C: Clock> FrameOutput<P> for CountingOutput<C> {
    fn present(&mut self, frame: PresentedFrame<P>) {
        let at = self.clock.now();
        let picture = &frame.picture;
        let visible = picture.visible();
        let handout = Handout {
            at,
            presentation: frame.presentation,
            timestamp_us: frame.timestamp_us,
            frame: frame.frame,
            size: (visible.width, visible.height),
            capture_us: picture.capture_time().map(|captured| wall_us(self.clock.wall(), captured)),
        };
        let sink = picture.sink();
        // Let go before the lock: giving a surface back may wait on its pool, and a reader must
        // never wait on that.
        drop(frame);
        let mut shared = lock(&self.shared);
        let epoch = shared.epoch;
        shared.sinks.entry(sink).or_insert_with(SinkState::new).record(&handout, epoch);
    }

    fn sink_removed(&mut self, sink: SinkId) {
        lock(&self.shared).sinks.entry(sink).or_insert_with(SinkState::new).removed();
    }
}

impl Counts {
    /// Every sink's figures since the last reset, in sink order.
    pub fn snapshot(&self) -> Vec<SinkCounts> {
        let shared = lock(&self.shared);
        shared.sinks.iter().map(|(sink, state)| state.counts(*sink, shared.epoch)).collect()
    }

    /// Starts the figures again. A removed sink is forgotten.
    pub fn reset(&self) {
        let mut shared = lock(&self.shared);
        reset(&mut shared);
    }

    /// The snapshot and the reset as one step, so that no hand-out falls between them.
    pub fn take(&self) -> Vec<SinkCounts> {
        let mut shared = lock(&self.shared);
        let epoch = shared.epoch;
        let counts = shared.sinks.iter().map(|(sink, state)| state.counts(*sink, epoch)).collect();
        reset(&mut shared);
        counts
    }
}

fn reset(shared: &mut Shared) {
    shared.sinks.retain(|_, state| !state.removed);
    for state in shared.sinks.values_mut() {
        state.figures.clear();
    }
}

fn micros(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Microseconds from `epoch` to `at`, 0 for an instant before it.
fn since(epoch: Instant, at: Instant) -> u64 {
    micros(at.saturating_duration_since(epoch))
}

/// Signed microseconds `a - b`.
fn signed_us(a: Instant, b: Instant) -> i64 {
    match a.checked_duration_since(b) {
        Some(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        None => -i64::try_from(b.duration_since(a).as_micros()).unwrap_or(i64::MAX),
    }
}

/// Signed microseconds `a - b` on the wall clock.
fn wall_us(a: SystemTime, b: SystemTime) -> i64 {
    match a.duration_since(b) {
        Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_micros()).unwrap_or(i64::MAX),
    }
}
