// Audio as the OS delivers it, with its capture times, cut into frames of one packet's length on
// a timeline the capture times keep in step: small differences pass as jitter, gaps are filled
// with zeros, overlaps with what was already framed are trimmed, and a jump starts a new
// timeline. Time is handed in, so the rules are tested without waiting.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use super::{CHANNELS, SAMPLE_RATE};

/// A chunk this close to where the timeline expects it continues the timeline as it is.
pub(crate) const CONTINUOUS: Duration = Duration::from_millis(10);
/// A gap or an overlap up to this long is filled with zeros or trimmed. Beyond it (a suspend, a
/// device reset) a new timeline starts.
pub(crate) const MAX_GAP: Duration = Duration::from_millis(500);
/// How long past the end of the frame being filled the OS may still deliver it. Nothing delivered
/// by then: the OS has nothing to give, and that frame is finished with zeros.
pub(crate) const QUIET_LAG: Duration = Duration::from_millis(20);
/// A finished frame captured longer ago than this is dropped, not encoded: after a stall the stream
/// returns to real time and the receiver conceals, instead of its buffer growing.
pub(crate) const STALE: Duration = Duration::from_millis(120);

/// Samples per channel in `d`, to the nearest.
fn samples_in(d: Duration) -> u64 {
    ((d.as_nanos() * SAMPLE_RATE as u128 + 500_000_000) / 1_000_000_000) as u64
}

/// The length of `samples` per channel.
fn duration_of(samples: u64) -> Duration {
    Duration::from_nanos((samples as u128 * 1_000_000_000 / SAMPLE_RATE as u128) as u64)
}

/// One frame of interleaved stereo samples.
#[derive(Debug, PartialEq)]
pub(crate) struct FramedPcm {
    pub samples: Vec<f32>,
    /// The capture time of its first sample: the timeline's end when it was finished, less the
    /// samples from its first to that end.
    pub capture_time: Instant,
    /// Every sample is zero, whether the OS delivered the zeros or the framer filled them in.
    pub silence: bool,
    /// A new timeline starts with it, or frames before it were dropped as stale.
    pub discontinuity: bool,
}

/// A frame finished during a push, measured once the push has set the timeline's end.
struct Finished {
    samples: Vec<f32>,
    /// Its first sample's place on the timeline.
    start: u64,
    silence: bool,
    discontinuity: bool,
}

pub(crate) struct Framer {
    /// Samples per channel in one frame.
    frame: usize,
    /// The capture time expected for the next sample: the timeline's end.
    next_time: Instant,
    /// Samples per channel put on the timeline so far.
    total: u64,
    /// Duration of the last chunk delivered by the OS: the next chunk will not arrive before at
    /// least this much audio has been captured.
    chunk: Duration,
    /// The frame being filled.
    pending: Vec<f32>,
    /// The next frame finished starts a new timeline.
    restarted: bool,
    finished: Vec<Finished>,
    ready: VecDeque<FramedPcm>,
    /// Frames dropped as stale, in all, and whether the next frame handed out follows one.
    stale: u64,
    after_stale: bool,
}

impl Framer {
    /// Frames of `frame_samples` per channel, on a timeline that starts at `start` (the source's
    /// start), so a target silent from the start still sends.
    pub(crate) fn new(start: Instant, frame_samples: u32) -> Self {
        let frame = frame_samples as usize;
        Framer {
            frame,
            next_time: start,
            total: 0,
            chunk: Duration::ZERO,
            pending: Vec::with_capacity(frame * CHANNELS),
            restarted: false,
            finished: Vec::new(),
            ready: VecDeque::new(),
            stale: 0,
            after_stale: false,
        }
    }

    /// A chunk of interleaved stereo samples from the OS, its first captured at `t`.
    pub(crate) fn push(&mut self, chunk: &[f32], t: Instant) {
        let len = chunk.len() / CHANNELS;
        let chunk = &chunk[..len * CHANNELS];
        self.chunk = duration_of(len as u64);
        let end = t + self.chunk;
        if t >= self.next_time {
            let gap = t - self.next_time;
            if gap > MAX_GAP {
                self.restart(t);
            } else if gap > CONTINUOUS {
                self.append_zeros(samples_in(gap));
            }
            self.append(chunk);
            self.next_time = end;
        } else {
            let overlap = self.next_time - t;
            if overlap > MAX_GAP {
                self.restart(t);
                self.append(chunk);
                self.next_time = end;
            } else if overlap > CONTINUOUS {
                // What overlaps the timeline was already framed (silence, most likely).
                let skip = (samples_in(overlap) as usize).min(len);
                if skip < len {
                    self.append(&chunk[skip * CHANNELS..]);
                    self.next_time = end;
                }
            } else {
                self.append(chunk);
                self.next_time = end;
            }
        }
        self.measure();
    }

    /// Nothing was delivered by `now`: every frame that ended `QUIET_LAG` or more before now is
    /// finished with zeros, one whole frame at a time, so silence leaves a frame's length apart.
    /// Quiet for longer than `MAX_GAP` starts a new timeline `QUIET_LAG` before now instead, as a
    /// chunk that late would; what a shorter stall finishes at once and is too old to send, the
    /// stale rule drops.
    pub(crate) fn tick(&mut self, now: Instant) {
        if now.saturating_duration_since(self.next_time) > MAX_GAP + QUIET_LAG {
            self.restart(now - QUIET_LAG);
        }
        while now >= self.quiet_deadline() {
            let rest = self.rest_of_frame();
            self.append_zeros(rest);
            self.next_time += duration_of(rest);
        }
        self.measure();
    }

    /// When the frame being filled is finished with zeros if nothing arrives before: the later of
    /// the frame's end and the expected arrival of a chunk matching the last one, plus `QUIET_LAG`.
    pub(crate) fn quiet_deadline(&self) -> Instant {
        self.next_time + duration_of(self.rest_of_frame()).max(self.chunk) + QUIET_LAG
    }

    /// How long to wait for the OS at `now`: until the quiet deadline, at most `longest`.
    pub(crate) fn wait(&self, now: Instant, longest: Duration) -> Duration {
        self.quiet_deadline().saturating_duration_since(now).min(longest)
    }

    /// Samples per channel still missing from the frame being filled.
    fn rest_of_frame(&self) -> u64 {
        (self.frame - self.pending.len() / CHANNELS) as u64
    }

    /// The next finished frame at `now`. Those captured more than `STALE` before `now` are
    /// dropped and counted, and the frame after them is flagged `discontinuity`.
    pub(crate) fn pop(&mut self, now: Instant) -> Option<FramedPcm> {
        while let Some(mut frame) = self.ready.pop_front() {
            if now.saturating_duration_since(frame.capture_time) > STALE {
                self.stale += 1;
                self.after_stale = true;
                continue;
            }
            frame.discontinuity |= std::mem::take(&mut self.after_stale);
            return Some(frame);
        }
        None
    }

    /// Frames dropped as stale, in all.
    pub(crate) fn frames_dropped_stale(&self) -> u64 {
        self.stale
    }

    /// A new timeline from `t`: the frame being filled is dropped.
    fn restart(&mut self, t: Instant) {
        self.pending.clear();
        self.next_time = t;
        self.restarted = true;
    }

    /// `samples` per channel of zeros, written into the frame being filled.
    fn append_zeros(&mut self, mut samples: u64) {
        let full = self.frame * CHANNELS;
        while samples > 0 {
            let take = ((full - self.pending.len()) / CHANNELS).min(samples as usize);
            self.pending.resize(self.pending.len() + take * CHANNELS, 0.0);
            self.total += take as u64;
            samples -= take as u64;
            self.finish_if_full();
        }
    }

    fn append(&mut self, mut samples: &[f32]) {
        let full = self.frame * CHANNELS;
        while !samples.is_empty() {
            let take = (full - self.pending.len()).min(samples.len());
            self.pending.extend_from_slice(&samples[..take]);
            self.total += (take / CHANNELS) as u64;
            samples = &samples[take..];
            self.finish_if_full();
        }
    }

    fn finish_if_full(&mut self) {
        let full = self.frame * CHANNELS;
        if self.pending.len() == full {
            let done = std::mem::replace(&mut self.pending, Vec::with_capacity(full));
            self.finished.push(Finished {
                // One pass over the frame, stopped by its first sound.
                silence: done.iter().all(|s| *s == 0.0),
                samples: done,
                start: self.total - self.frame as u64,
                discontinuity: std::mem::take(&mut self.restarted),
            });
        }
    }

    /// Gives the frames finished their capture times from the timeline's end.
    fn measure(&mut self) {
        for frame in self.finished.drain(..) {
            let back = duration_of(self.total - frame.start);
            self.ready.push_back(FramedPcm {
                samples: frame.samples,
                capture_time: self.next_time.checked_sub(back).unwrap_or(self.next_time),
                silence: frame.silence,
                discontinuity: frame.discontinuity,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// `samples` per channel of the value `v` (never 0), interleaved.
    fn chunk(samples: usize, v: f32) -> Vec<f32> {
        vec![v; samples * CHANNELS]
    }

    fn all(framer: &mut Framer, now: Instant) -> Vec<FramedPcm> {
        std::iter::from_fn(|| framer.pop(now)).collect()
    }

    #[test]
    fn chunks_that_drift_or_jitter_within_10ms_continue_the_timeline_without_filling() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        // 10 ms chunks whose capture times run 0.1 ms slow each (20 ms over the run), and jitter
        // by up to 5 ms.
        let mut frames = Vec::new();
        for n in 0..200u32 {
            let jitter = if n % 3 == 1 { 5 * MS } else { Duration::ZERO };
            let t = t0 + n * 10 * MS + n * Duration::from_micros(100) + jitter;
            framer.push(&chunk(480, 1.0 + n as f32), t);
            frames.extend(all(&mut framer, t + 10 * MS));
        }
        assert_eq!(frames.len(), 100);
        // Nothing synthesised: every sample is one the OS gave, in order.
        let samples: Vec<f32> = frames.iter().flat_map(|f| f.samples.iter().step_by(CHANNELS * 480).copied()).collect();
        assert_eq!(samples, (0..200).map(|n| 1.0 + n as f32).collect::<Vec<_>>());
        assert!(frames.iter().all(|f| !f.silence && !f.discontinuity));
        // Each frame is measured back from the end of the chunk that finished it: its second chunk
        // plus 10 ms, less the frame's 20 ms.
        for (k, frame) in frames.iter().enumerate() {
            let n = 2 * k as u32 + 1;
            let jitter = if n % 3 == 1 { 5 * MS } else { Duration::ZERO };
            let end = t0 + n * 10 * MS + n * Duration::from_micros(100) + jitter + 10 * MS;
            assert_eq!(frame.capture_time, end - 20 * MS, "frame {k}");
        }
    }

    #[test]
    fn a_gap_over_10ms_is_filled_with_exactly_that_many_zeros() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        framer.push(&chunk(480, 1.0), t0);
        framer.push(&chunk(480, 2.0), t0 + 10 * MS);
        framer.push(&chunk(480, 3.0), t0 + 20 * MS);
        // Expected at 30 ms, delivered at 50 ms: 20 ms of zeros.
        framer.push(&chunk(480, 4.0), t0 + 50 * MS);
        framer.push(&chunk(480, 5.0), t0 + 60 * MS);
        let frames = all(&mut framer, t0 + 70 * MS);
        assert_eq!(frames.len(), 3);
        let values = |f: &FramedPcm| f.samples.iter().step_by(CHANNELS).copied().collect::<Vec<f32>>();
        let expect = |parts: &[(usize, f32)]| parts.iter().flat_map(|&(n, v)| std::iter::repeat_n(v, n)).collect::<Vec<f32>>();
        assert_eq!(values(&frames[0]), expect(&[(480, 1.0), (480, 2.0)]));
        assert_eq!(values(&frames[1]), expect(&[(480, 3.0), (480, 0.0)]));
        assert_eq!(values(&frames[2]), expect(&[(480, 0.0), (480, 4.0)]));
        assert_eq!(frames.iter().map(|f| f.capture_time - t0).collect::<Vec<_>>(), vec![Duration::ZERO, 20 * MS, 40 * MS]);
        // Half filled is not silence.
        assert!(frames.iter().all(|f| !f.silence && !f.discontinuity));
    }

    #[test]
    fn a_chunk_overlapping_the_timeline_loses_the_overlap() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        framer.push(&chunk(480, 1.0), t0);
        framer.push(&chunk(480, 2.0), t0 + 10 * MS);
        // 30 ms stamped at 5 ms: its first 15 ms overlap what was framed up to 20 ms.
        let mut late: Vec<f32> = chunk(720, 3.0);
        late.extend(chunk(720, 4.0));
        framer.push(&late, t0 + 5 * MS);
        // Entirely overlapping: dropped, the timeline's end stays at 35 ms.
        framer.push(&chunk(240, 9.0), t0 + 20 * MS);
        framer.push(&chunk(240, 5.0), t0 + 35 * MS);
        let frames = all(&mut framer, t0 + 40 * MS);
        assert_eq!(frames.len(), 2);
        let values = |f: &FramedPcm| f.samples.iter().step_by(CHANNELS).copied().collect::<Vec<f32>>();
        assert_eq!(values(&frames[0]), [vec![1.0; 480], vec![2.0; 480]].concat());
        assert_eq!(values(&frames[1]), [vec![4.0; 720], vec![5.0; 240]].concat());
        assert_eq!(frames[1].capture_time - t0, 20 * MS);
    }

    #[test]
    fn a_jump_over_500ms_drops_the_partial_frame_and_starts_a_flagged_timeline() {
        let t0 = Instant::now() + Duration::from_secs(10);
        for jump in [Duration::from_secs(2), Duration::ZERO] {
            let one = t0 + Duration::from_secs(1);
            let mut framer = Framer::new(one, 960);
            framer.push(&chunk(480, 1.0), one);
            framer.push(&chunk(480, 2.0), one + 10 * MS);
            framer.push(&chunk(480, 3.0), one + 20 * MS);
            let before = all(&mut framer, one + 30 * MS);
            assert_eq!(before.len(), 1);
            assert!(!before[0].discontinuity);
            // Forward by 1 s (a suspend), or back by 1 s (a device whose clock restarted).
            let t = t0 + jump;
            framer.push(&chunk(480, 4.0), t);
            framer.push(&chunk(480, 5.0), t + 10 * MS);
            let frames = all(&mut framer, t + 20 * MS);
            // The half frame of 3s is gone; the new timeline's first frame is flagged.
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].samples.iter().step_by(CHANNELS).copied().collect::<Vec<_>>(), [vec![4.0; 480], vec![5.0; 480]].concat());
            assert!(frames[0].discontinuity);
            assert_eq!(frames[0].capture_time, t);
        }
    }

    #[test]
    fn silence_from_the_start_when_nothing_arrives_then_the_target_takes_over() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        // Up to 20 ms past the first frame's end the OS may still deliver it.
        framer.tick(t0 + 30 * MS);
        framer.tick(t0 + 39 * MS);
        assert_eq!(framer.pop(t0 + 39 * MS), None);
        assert_eq!(framer.quiet_deadline(), t0 + 40 * MS);
        // Then one frame of zeros each time a frame's end is 20 ms past: ticks of 10 ms finish one
        // at 40, 60, ... 940 ms.
        let mut frames = Vec::new();
        for n in 4..=94u32 {
            let now = t0 + n * 10 * MS;
            framer.tick(now);
            let popped = all(&mut framer, now);
            assert_eq!(popped.len(), usize::from(n % 2 == 0), "at {n}0 ms");
            frames.extend(popped);
        }
        // Zeros up to 920 ms: 46 frames of 20 ms from the start.
        assert_eq!(frames.len(), 46);
        assert!(frames.iter().all(|f| f.silence && !f.discontinuity && f.samples.iter().all(|s| *s == 0.0)));
        for (k, frame) in frames.iter().enumerate() {
            assert_eq!(frame.capture_time - t0, k as u32 * 20 * MS);
        }
        // Audio arrives captured 5 ms past the timeline's end (920 ms): it continues it.
        framer.push(&chunk(480, 1.0), t0 + 925 * MS);
        framer.push(&chunk(480, 2.0), t0 + 935 * MS);
        let frame = framer.pop(t0 + 960 * MS).expect("a frame");
        assert!(!frame.silence && !frame.discontinuity);
        assert_eq!(frame.samples.iter().step_by(CHANNELS).copied().collect::<Vec<_>>(), [vec![1.0; 480], vec![2.0; 480]].concat());
        assert_eq!(frame.capture_time - t0, 925 * MS);
    }

    /// Runs the source's loop on injected time for `run`, nothing delivered: wait as the framer
    /// says (at most 10 ms), tick, take what is finished. The times frames are taken at.
    fn silent_source(frame_samples: u32, run: Duration) -> Vec<(Instant, FramedPcm)> {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, frame_samples);
        // The source wakes off the timeline's grid: the deadline, not the 10 ms, times the frames.
        let mut now = t0 + 7 * MS;
        let mut taken = Vec::new();
        while now < t0 + run {
            now += framer.wait(now, 10 * MS);
            framer.tick(now);
            taken.extend(std::iter::from_fn(|| framer.pop(now)).map(|f| (now, f)));
        }
        taken
    }

    #[test]
    fn a_silent_target_sends_one_frame_a_frame_length_apart_never_two_at_once() {
        for (frame_samples, length) in [(960u32, 20 * MS), (480, 10 * MS)] {
            let taken = silent_source(frame_samples, Duration::from_secs(3));
            assert!(taken.len() as u32 >= 3000 / (length.as_millis() as u32) - 3, "{}", taken.len());
            // Each frame taken 20 ms after its end, the next a frame later: never two together.
            for (k, (at, frame)) in taken.iter().enumerate() {
                assert_eq!(*at - frame.capture_time, length + QUIET_LAG, "frame {k}");
                assert!(frame.silence && !frame.discontinuity);
            }
            for pair in taken.windows(2) {
                assert_eq!(pair[1].0 - pair[0].0, length);
            }
        }
    }

    #[test]
    fn after_a_stall_only_what_is_not_stale_goes_and_a_long_one_starts_anew() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        framer.tick(t0 + 40 * MS);
        assert_eq!(all(&mut framer, t0 + 40 * MS).len(), 1);
        // Held up 400 ms: the frames up to 20 ms before now are finished at once, but only those
        // captured within 120 ms of now go, the rest are dropped as stale.
        let now = t0 + 440 * MS;
        framer.tick(now);
        let frames = all(&mut framer, now);
        assert_eq!(frames.iter().map(|f| now - f.capture_time).collect::<Vec<_>>(), [120, 100, 80, 60, 40].map(|v| v * MS).to_vec());
        assert_eq!(framer.frames_dropped_stale(), 15);
        assert!(frames[0].discontinuity && frames[1..].iter().all(|f| !f.discontinuity));
        // Then on as before: one frame 20 ms later.
        framer.tick(now + 20 * MS);
        assert_eq!(all(&mut framer, now + 20 * MS).len(), 1);
        // Held up 2 s: a new timeline 20 ms before now, nothing at once, then one frame a frame
        // length apart.
        let now = now + Duration::from_secs(2);
        framer.tick(now);
        assert!(all(&mut framer, now).is_empty());
        assert_eq!(framer.quiet_deadline(), now + 20 * MS);
        framer.tick(now + 20 * MS);
        let frame = framer.pop(now + 20 * MS).expect("a frame");
        assert!(frame.discontinuity && frame.silence);
        assert_eq!(frame.capture_time, now - 20 * MS);
        assert_eq!(framer.frames_dropped_stale(), 15);
    }

    #[test]
    fn a_frame_left_half_filled_is_finished_with_zeros_20ms_after_its_end() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        framer.push(&chunk(480, 1.0), t0);
        // The frame ends at 20 ms: finished at 40, not before.
        assert_eq!(framer.quiet_deadline(), t0 + 40 * MS);
        framer.tick(t0 + 39 * MS);
        assert_eq!(framer.pop(t0 + 39 * MS), None);
        framer.tick(t0 + 40 * MS);
        let frame = framer.pop(t0 + 40 * MS).expect("a frame");
        assert_eq!(frame.samples.iter().step_by(CHANNELS).copied().collect::<Vec<_>>(), [vec![1.0; 480], vec![0.0; 480]].concat());
        assert_eq!(frame.capture_time, t0);
        assert_eq!(framer.quiet_deadline(), t0 + 60 * MS);
    }

    #[test]
    fn a_frame_is_silence_when_every_sample_is_zero_whoever_made_the_zeros() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        // 0 to 20 ms: zeros the OS delivered (WASAPI process loopback while the target is quiet).
        framer.push(&vec![0.0; 960 * CHANNELS], t0);
        // 20 to 30 ms delivered zeros, 30 to 50 ms a gap the framer fills, then from 50 ms zeros with
        // one sample of sound at the end, on the right channel of its last sample (69.98 ms).
        framer.push(&vec![0.0; 480 * CHANNELS], t0 + 20 * MS);
        let mut one = vec![0.0; 960 * CHANNELS];
        *one.last_mut().unwrap() = 1e-6;
        framer.push(&one, t0 + 50 * MS);
        // 70 to 100 ms: negative zeros, which are zeros.
        framer.push(&vec![-0.0; 1440 * CHANNELS], t0 + 70 * MS);
        let frames = all(&mut framer, t0 + 100 * MS);
        assert_eq!(frames.iter().map(|f| f.capture_time - t0).collect::<Vec<_>>(), [0, 20, 40, 60, 80].map(|v| v * MS).to_vec());
        // Delivered; delivered and filled; filled and delivered; the sound; negative zeros.
        assert_eq!(frames.iter().map(|f| f.silence).collect::<Vec<_>>(), vec![true, true, true, false, true]);
        assert!(frames.iter().all(|f| !f.discontinuity));
    }

    #[test]
    fn quiet_longer_than_500ms_starts_a_new_timeline_without_filling() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        framer.push(&chunk(480, 1.0), t0);
        // A bridge that was not run for 2 s.
        framer.tick(t0 + Duration::from_secs(2));
        assert_eq!(framer.pop(t0 + Duration::from_secs(2)), None);
        framer.tick(t0 + Duration::from_secs(2) + 60 * MS);
        let frame = framer.pop(t0 + Duration::from_secs(2) + 60 * MS).expect("a frame");
        assert!(frame.silence && frame.discontinuity);
        assert_eq!(frame.capture_time, t0 + Duration::from_secs(2) - 20 * MS);
    }

    #[test]
    fn frames_finished_more_than_120ms_late_are_dropped_and_the_next_is_flagged() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        // A stall: 200 ms delivered at once.
        for n in 0..20u32 {
            framer.push(&chunk(480, 1.0 + n as f32), t0 + n * 10 * MS);
        }
        // At 230 ms the frames captured before 110 ms (0 to 100 ms) are stale.
        let frames = all(&mut framer, t0 + 230 * MS);
        assert_eq!(framer.frames_dropped_stale(), 6);
        assert_eq!(frames.iter().map(|f| f.capture_time - t0).collect::<Vec<_>>(), [120, 140, 160, 180].map(|v| v * MS).to_vec());
        assert_eq!(frames.iter().map(|f| f.discontinuity).collect::<Vec<_>>(), vec![true, false, false, false]);
        // 120 ms exactly is not stale.
        framer.push(&chunk(960, 30.0), t0 + 200 * MS);
        assert!(framer.pop(t0 + 320 * MS).is_some_and(|f| !f.discontinuity));
        assert_eq!(framer.frames_dropped_stale(), 6);
    }

    #[test]
    fn ten_ms_frames_and_uneven_chunks() {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 480);
        // PipeWire's quanta need not be a frame: 256 samples at a time.
        let mut at = Duration::ZERO;
        for _ in 0..15 {
            framer.push(&chunk(256, 1.0), t0 + at);
            at += duration_of(256);
        }
        let frames = all(&mut framer, t0 + at);
        // 3840 samples: 8 frames of 480.
        assert_eq!(frames.len(), 8);
        assert!(frames.iter().all(|f| f.samples.len() == 480 * CHANNELS && !f.silence));
        // 10 ms apart, but for the nanoseconds a third of a sample's length leaves.
        for pair in frames.windows(2) {
            let step = pair[1].capture_time - pair[0].capture_time;
            assert!(step.abs_diff(10 * MS) < Duration::from_micros(1), "{step:?}");
        }
    }

    /// Simulates a continuous target delivered `quantum` samples at a time, each chunk arriving
    /// `after` its last sample was captured. Returns `(samples_delivered, zeros_inserted,
    /// samples_lost)`.
    fn played_continuous(quantum: usize, after: Duration) -> (usize, usize, usize) {
        let t0 = Instant::now() + Duration::from_secs(10);
        let mut framer = Framer::new(t0, 960);
        let (mut now, mut framed) = (t0, Vec::new());
        let chunks = 5 * 48_000 / quantum;
        for n in 0..chunks {
            let t = t0 + duration_of((n * quantum) as u64);
            let arrives = t + duration_of(quantum as u64) + after;
            while now + framer.wait(now, 10 * MS) < arrives {
                now += framer.wait(now, 10 * MS);
                framer.tick(now);
                framed.extend(std::iter::from_fn(|| framer.pop(now)));
            }
            now = arrives;
            framer.push(&chunk(quantum, 1.0), t);
            framed.extend(std::iter::from_fn(|| framer.pop(now)));
        }
        let samples: Vec<f32> = framed.iter().flat_map(|f| f.samples.iter().step_by(CHANNELS).copied()).collect();
        // Leading zeros before the first chunk arrives are expected.
        let samples = &samples[samples.iter().position(|s| *s != 0.0).unwrap()..];
        let zeros = samples.iter().filter(|s| **s == 0.0).count();
        let left = framer.pending.len() / CHANNELS;
        (chunks * quantum, zeros, (chunks * quantum).saturating_sub(samples.len() - zeros + left))
    }

    #[test]
    fn continuous_audio_framed_without_zeros_across_pipewire_quanta() {
        let mut holes = Vec::new();
        for quantum in [256, 480, 512, 1024, 1115, 2048] {
            let (delivered, zeros, lost) = played_continuous(quantum, MS);
            // Up to one frame of the very first large chunk may be trimmed by initial silence.
            if zeros > 0 || lost > 960 {
                holes.push((quantum, delivered, zeros, lost));
            }
        }
        assert!(holes.is_empty(), "quanta with inserted zeros or lost samples: {holes:?}");
    }
}
