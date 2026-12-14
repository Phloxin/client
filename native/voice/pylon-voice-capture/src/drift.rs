// How far the loudspeaker's clock and the microphone's run apart, from their time stamps alone.
//
// Each stream is a series of 10 ms blocks, each stamped on the caller's clock. One point per
// second of each stream (its block count and the stamp of that block) goes into a window of the
// last 60 points, and a least-squares line through them gives the stream's seconds per block. The
// drift is how many more reference blocks than microphone blocks a second of real time holds,
// in parts per million: positive when the output runs fast (it plays more than 48 000 samples in
// one of the microphone's seconds). A gap in a stream's stamps (a block more than 20 ms from where
// the line says it should be: the device restarted, or blocks were lost) starts that stream's
// window afresh. The estimate is given once both windows span 20 s; with stamps jittering by about
// a millisecond, a 60 s window settles to within about 10 ppm.

use std::time::Instant;

/// One point per this many blocks: a second.
const POINT_BLOCKS: u64 = 100;
/// Points in the window: 60 s.
const POINTS: usize = 60;
/// The shortest window the estimate is given on: 20 s.
const MIN_SPAN_S: f64 = 20.0;
/// A block further than this from where its stream's line puts it starts a new window.
const GAP_S: f64 = 0.020;
const BLOCK_S: f64 = 0.010;

/// The least-squares line through one stream's last points.
#[derive(Clone, Copy)]
struct Slope {
    /// (block count, seconds since `origin`), oldest first from `head`.
    points: [(f64, f64); POINTS],
    head: usize,
    len: usize,
    blocks: u64,
    last: Option<f64>,
}

impl Slope {
    fn new() -> Self {
        Slope {
            points: [(0.0, 0.0); POINTS],
            head: 0,
            len: 0,
            blocks: 0,
            last: None,
        }
    }

    fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.blocks = 0;
    }

    /// One block stamped `t` (s).
    fn push(&mut self, t: f64) {
        if let Some(last) = self.last
            && (t - last - BLOCK_S).abs() > GAP_S
        {
            self.reset();
        }
        self.last = Some(t);
        if self.blocks.is_multiple_of(POINT_BLOCKS) {
            let at = (self.head + self.len) % POINTS;
            self.points[at] = (self.blocks as f64, t);
            if self.len < POINTS {
                self.len += 1;
            } else {
                self.head = (self.head + 1) % POINTS;
            }
        }
        self.blocks += 1;
    }

    /// Seconds per block, once the window spans `MIN_SPAN_S`.
    fn seconds_per_block(&self) -> Option<f64> {
        if self.len < 2 {
            return None;
        }
        let first = self.points[self.head];
        let last = self.points[(self.head + self.len - 1) % POINTS];
        if last.1 - first.1 < MIN_SPAN_S {
            return None;
        }
        let n = self.len as f64;
        let (mut sx, mut sy) = (0.0, 0.0);
        for k in 0..self.len {
            let (x, y) = self.points[(self.head + k) % POINTS];
            sx += x - first.0;
            sy += y - first.1;
        }
        let (mx, my) = (sx / n, sy / n);
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for k in 0..self.len {
            let (x, y) = self.points[(self.head + k) % POINTS];
            let (dx, dy) = (x - first.0 - mx, y - first.1 - my);
            sxy += dx * dy;
            sxx += dx * dx;
        }
        (sxx > 0.0).then(|| sxy / sxx)
    }
}

/// The two streams' lines and the drift between them.
#[derive(Clone, Copy)]
pub struct DriftEstimator {
    origin: Option<Instant>,
    reference: Slope,
    microphone: Slope,
}

impl DriftEstimator {
    pub fn new() -> Self {
        DriftEstimator {
            origin: None,
            reference: Slope::new(),
            microphone: Slope::new(),
        }
    }

    fn seconds(&mut self, t: Instant) -> f64 {
        let origin = *self.origin.get_or_insert(t);
        if t >= origin {
            (t - origin).as_secs_f64()
        } else {
            -(origin - t).as_secs_f64()
        }
    }

    /// A reference block that plays from `play_time`.
    pub fn reference(&mut self, play_time: Instant) {
        let t = self.seconds(play_time);
        self.reference.push(t);
    }

    /// A microphone block captured from `capture_time`.
    pub fn microphone(&mut self, capture_time: Instant) {
        let t = self.seconds(capture_time);
        self.microphone.push(t);
    }

    /// The output's clock against the microphone's, ppm (positive: the output runs fast).
    pub fn ppm(&self) -> Option<f32> {
        let r = self.reference.seconds_per_block()?;
        let m = self.microphone.seconds_per_block()?;
        Some(((m / r - 1.0) * 1e6) as f32)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn run(ppm: f64, jitter_ms: f64, seconds: u64) -> Option<f32> {
        let mut d = DriftEstimator::new();
        let t0 = Instant::now() + Duration::from_secs(1);
        let mut seed = 7u64;
        let mut noise = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as f64 / (1u64 << 31) as f64 - 0.5) * 2.0 * jitter_ms / 1000.0
        };
        let out_period = 0.010 / (1.0 + ppm * 1e-6);
        for b in 0..seconds * 100 {
            let r = b as f64 * out_period + 0.040 + noise();
            d.reference(t0 + Duration::from_secs_f64(r.max(0.0)));
            let c = b as f64 * 0.010 + noise();
            d.microphone(t0 + Duration::from_secs_f64(c.max(0.0)));
        }
        d.ppm()
    }

    #[test]
    fn the_estimate_reads_the_drift_through_a_millisecond_of_jitter_once_20_s_are_in() {
        assert_eq!(run(100.0, 1.0, 15), None);
        for ppm in [-300.0, 0.0, 100.0, 1000.0] {
            let got = f64::from(run(ppm, 1.0, 90).unwrap());
            assert!((got - ppm).abs() < 10.0, "{ppm} ppm read as {got}");
        }
    }

    #[test]
    fn a_gap_in_a_stream_starts_its_window_again() {
        let mut d = DriftEstimator::new();
        let t0 = Instant::now();
        for b in 0..3_000u64 {
            // The output stops for half a second at 25 s.
            let extra = if b >= 2_500 { 0.5 } else { 0.0 };
            d.reference(t0 + Duration::from_secs_f64(b as f64 * 0.010 + extra));
            d.microphone(t0 + Duration::from_secs_f64(b as f64 * 0.010));
        }
        // 5 s since the gap: not enough for a new estimate.
        assert_eq!(d.ppm(), None);
    }
}
