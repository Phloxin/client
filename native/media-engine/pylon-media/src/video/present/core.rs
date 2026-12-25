// Presentation timing and lip sync, driven by a caller-supplied clock over an opaque payload so
// every sync rule can be tested deterministically without a GPU or real sleeps.
//
// Each sink tracks its own delivery jitter on a sliding window of ready times relative to its
// unwrapped 90 kHz RTP timeline. In a sync group (`Follow::Sound` or `Follow::Voice`), the audio
// sink's `Played` sample is mapped through the audio sink's `SenderReport`, less Opus's 6.5 ms
// decode delay, to the local monotonic instant when each capture instant is heard:
//
// - `Follow::Own`: capture/RTP timeline plus the delay sized on the stream's jitter.
// - `Follow::Sound`: share picture and sound form one group; whichever is later sets the delay.
//   When sound is later, pictures wait for it from the very first picture with capture times on
//   both sides; when pictures are later, the presenter writes the audio delay needed
//   (`played.delay + lag`) to `PlayedClocks::hold` and re-writes it on every decision so a hold
//   written before the first audio pull is never lost.
// - `Follow::Voice`: while its owner's voice plays, each webcam picture is due on screen at the
//   later of the voice's moment for its capture instant and its own smoothed moment (the latter
//   capped at 60 ms after the voice), with the screen taken to be `DISPLAY_ALLOWANCE` after
//   hand-out, and never before the picture is ready. The voice is never held.
//
// When a sink's waiting queue reaches its surface bound, the oldest waiting picture is handed out
// ahead of its time rather than dropped, so a stream whose delay exceeds the bound keeps flowing
// evenly. A picture whose presentation time has passed when a newer one is already due is dropped
// as late, and pictures are handed out no closer together than `HANDOUT_SPACING_MAX_US` (less
// above 60 fps), so late ones that come together are not handed out several to a refresh; a key
// picture arriving after a gap is shown at once when not waiting for sound.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use pylon_video_output::{DisplaySample, PresentationFeedback};

use super::{Follow, PresentStats};
use crate::{Played, SenderReport, SinkId};

/// Opus's algorithmic decode delay at 48 kHz (312 samples = 6.5 ms): at `Played.plays_at`, the
/// sample actually reaching the output was captured this much earlier than `Played.rtp_time`.
pub(crate) const OPUS_DECODE_DELAY: Duration = Duration::from_micros(6_500);

/// Estimated delay from handing a picture out to its appearance on screen (the window's import and
/// compositor refreshes), estimated for a 60 Hz display. Used for `Follow::Voice` so a webcam's
/// hand-out leads its owner's voice by this path's latency and its estimated screen time is what
/// is compared against the voice.
pub(crate) const DISPLAY_ALLOWANCE: Duration = Duration::from_millis(33);

/// A `Played` sample whose `plays_at` is further in the past than this comes from a stopped
/// output and is treated as playing nothing.
pub(crate) const STALE_PLAYED: Duration = Duration::from_millis(200);

/// The longest hold the audio playout accepts for a stream's sound, and the largest plausible
/// offset between two sinks' sender reports before a report is treated as bad.
const MAX_HOLD_US: i64 = 1_000_000;
const MAX_SYNC_OFFSET_US: i64 = 1_000_000;
/// Maximum lag a webcam's jitter smoothing may add to its estimated screen time after its owner's
/// voice plays the picture's capture instant (the bar for lips against voice).
const WEBCAM_VOICE_LAG_CAP_US: i64 = 60_000;

/// Sliding window for a video sink's own jitter estimate. Five seconds keeps 300 ppm clock drift
/// within 1.5 ms while smoothing network jitter over hundreds of frames.
const JITTER_WINDOW_US: i64 = 5_000_000;
const MAX_JITTER_SAMPLES: usize = 512;
const JITTER_PERCENTILE: f64 = 0.95;
/// Upper bound on a sink's own jitter buffer delay.
const MAX_OWN_DELAY_US: i64 = 400_000;
/// Time constant for raising a sink's own jitter delay: fast enough to absorb sustained network
/// jitter within half a second, while preventing a single sub-millisecond repair burst from
/// instantaneously inflating the buffer.
const OWN_DELAY_GROW_TAU_US: f64 = 200_000.0;
/// Rate at which a sink's own jitter delay shrinks once jitter subsides, as a fraction of elapsed
/// time: 15 % drains 30 ms in 200 ms without ever collapsing two frames onto the same instant.
const OWN_DELAY_DECAY_RATE: f64 = 0.15;

/// A gap of this long in arrival or RTP time makes an incoming key picture show at once. After a
/// gap this long in arrival, the pictures that catch up (later than the delay covers, each come
/// faster than its RTP step: a blackout's repaired burst) are not taken for jitter.
const GAP_THRESHOLD_US: i64 = 250_000;

/// The least time between two hand-outs of a sink: 12 ms, or 0.7 of the stream's own picture
/// interval when that is shorter (above 60 fps). Pictures that come late and close together (those
/// held behind a repaired one, a blackout's burst) are not handed out several to a refresh, where
/// the screen would show only the last: a picture due sooner after the last hand-out waits, and a
/// newer one due by then supersedes it (dropped and counted late). It stands in for what an output
/// timed by the display does by itself; below every spacing the timing makes on purpose (a 60 fps
/// stream's 16.7 ms, 14.2 ms while its own delay decays, 14.7 ms while a share's sound
/// accelerates), so it never holds an ordinary picture.
const HANDOUT_SPACING_MAX_US: i64 = 12_000;
const HANDOUT_SPACING_OF_INTERVAL: f64 = 0.7;
/// The RTP steps between pictures the stream's picture interval is the least of.
const INTERVAL_STEPS: usize = 16;
/// After a pause at least this long, the jitter window starts afresh on the next key picture.
const PAUSE_RESET_US: i64 = 1_000_000;
/// An RTP timeline jump further than this from wall time resets the sink's jitter window.
const TIMELINE_RESET_US: i64 = 5_000_000;

/// Minimum discrepancy between an updated sender report's capture time and its continuous RTP
/// timeline that marks the report as jumped rather than normal clock drift (scaled by 500 ppm of
/// elapsed time so a 300 ppm sender clock is never rejected, even after a long pause).
const SR_JUMP_BASE_US: i64 = 100_000;
const SR_RESTART_RTP_US: i64 = 2_000_000;
const SR_RESTART_WALL_US: i64 = 500_000;
/// How close two streams' simultaneous report steps must be to treat them as one sender clock
/// step and change both anchors over together.
const PAIR_STEP_TOLERANCE_US: i64 = 100_000;
/// Maximum age since a pending candidate was last seen when pairing two streams' steps.
/// The voice node writes reports every 1.0 to 1.5 s (2.0 to 3.0 s if one report is lost);
/// 4 s lets a live candidate survive one lost node report plus jitter while expiring promptly
/// once the stream stops confirming it.
const PAIR_FRESH_US: i64 = 4_000_000;
/// How long a new self-consistent mapping on one side alone must persist before it is adopted.
/// The voice node computes reports every 1.0 to 1.5 s from the sender's last report; an audio
/// sender reports every 5 s +/- 50 % (up to 7.5 s), so one bad audio report can live in
/// consistent node reports for up to 7.5 s. 10 s outlives that with room for a lost node report,
/// and lets a staggered pair step (second stream up to 7.5 s later) change over together first.
const SOLO_ADOPT_US: i64 = 10_000_000;

/// Maximum per-frame sync offset samples retained in `StatsWindow` if `stats()` is not called.
const MAX_SYNC_OFFSET_SAMPLES: usize = 256;

/// Returns the next process-wide picture id (strictly increasing, never reused).
pub fn next_frame_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Time constants for smoothing changes to a stream's audio hold (fast up so sync locks well
/// within 2 s, gentle down so transient fast frames do not cause audio acceleration cycles).
const HOLD_RISE_TAU_US: f64 = 100_000.0;
const HOLD_FALL_TAU_US: f64 = 500_000.0;
/// Stream audio's natural jitter-buffer floor: a hold at or below this adds nothing, so we write
/// `Duration::ZERO` instead.
const STREAM_AUDIO_FLOOR_US: i64 = 40_000;
/// Minimum change in smoothed hold before updating the written hold, avoiding chatter from
/// pull-granularity noise.
const HOLD_DEADBAND_US: i64 = 3_000;
/// How often a waiting sink with an active hold refreshes it even when no new pictures arrive
/// (for example a frozen share whose audio restarted).
const HOLD_REFRESH_US: i64 = 100_000;

/// What the timing core reads from sync and writes back as audio holds.
pub(crate) trait ClockSource {
    fn played(&self, sink: SinkId) -> Option<Played>;
    fn report(&self, sink: SinkId) -> Option<SenderReport>;
    fn hold(&mut self, sink: SinkId, delay: Duration);
}

/// Timing metadata of one decoded picture, apart from its surface payload.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameMeta {
    pub key: bool,
    pub rtp_time: u32,
    pub capture_time: Option<SystemTime>,
    pub arrival: Instant,
    pub decoded: Instant,
    pub decode_time: Duration,
    pub width: u32,
    pub height: u32,
}

/// One picture ready to be handed to the output.
#[derive(Debug)]
pub(crate) struct Handout<P> {
    pub frame: u64,
    pub presentation: Instant,
    pub timestamp_us: u64,
    pub payload: P,
}

/// Finalizes a picture's hand-out moment from its target presentation time.
/// Kept in one place so a refresh-boundary avoidance rule can be added here if needed.
fn handout_moment(target: Instant) -> Instant {
    target
}

/// Signed microseconds from `epoch` to `at`.
fn instant_us(epoch: Instant, at: Instant) -> i64 {
    match at.checked_duration_since(epoch) {
        Some(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        None => -(i64::try_from(epoch.duration_since(at).as_micros()).unwrap_or(i64::MAX)),
    }
}

/// Converts signed microseconds relative to `epoch` back to an `Instant`, clamped at `epoch` if
/// subtraction would underflow the platform clock.
fn us_to_instant(epoch: Instant, us: i64) -> Instant {
    if us >= 0 {
        epoch.checked_add(Duration::from_micros(us as u64)).unwrap_or(epoch)
    } else {
        epoch.checked_sub(Duration::from_micros(us.unsigned_abs())).unwrap_or(epoch)
    }
}

/// Signed microseconds `a - b` between two `SystemTime` values.
fn system_diff_us(a: SystemTime, b: SystemTime) -> Option<i64> {
    match a.duration_since(b) {
        Ok(d) => i64::try_from(d.as_micros()).ok(),
        Err(e) => i64::try_from(e.duration().as_micros()).ok().and_then(i64::checked_neg),
    }
}

/// Shifts a `SystemTime` by signed microseconds.
fn shift_system_time(base: SystemTime, delta_us: i64) -> Option<SystemTime> {
    if delta_us >= 0 {
        base.checked_add(Duration::from_micros(delta_us as u64))
    } else {
        base.checked_sub(Duration::from_micros(delta_us.unsigned_abs()))
    }
}

/// Unwraps a 32-bit RTP timestamp into continuous microseconds at `clock_rate` Hz.
#[derive(Clone, Copy, Debug)]
struct RtpUnwrapper {
    clock_rate: u32,
    last: Option<(u32, i64)>,
}

impl RtpUnwrapper {
    fn new(clock_rate: u32) -> Self {
        RtpUnwrapper { clock_rate: clock_rate.max(1), last: None }
    }

    fn unwrap_us(&mut self, rtp: u32) -> i64 {
        let ticks = match self.last {
            None => i64::from(rtp),
            Some((prev_u32, prev_ticks)) => {
                let delta = i64::from(rtp.wrapping_sub(prev_u32) as i32);
                prev_ticks + delta
            }
        };
        self.last = Some((rtp, ticks));
        (i128::from(ticks) * 1_000_000).div_euclid(i128::from(self.clock_rate)) as i64
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

/// Validates a sink's sender-report capture times against its continuous RTP timeline so one
/// jumped report cannot throw the delay far, while genuine clock drift (e.g. 300 ppm), RTP
/// timeline restarts, coordinated two-stream clock steps, and persistent new mappings (including
/// recovery from a wrong first report) are adopted cleanly.
#[derive(Clone, Copy, Debug, Default)]
struct ReportGuard {
    anchor: Option<ReportAnchor>,
    candidate: Option<ReportCandidate>,
}

#[derive(Clone, Copy, Debug)]
struct ReportAnchor {
    rtp_us: i64,
    capture: SystemTime,
    at_us: i64,
}

#[derive(Clone, Copy, Debug)]
struct ReportCandidate {
    rtp_us: i64,
    capture: SystemTime,
    first_seen_us: i64,
    last_seen_us: i64,
    /// Offset from the current anchor's projection to this candidate (`cand - projected_anchor`).
    step_us: i64,
}

impl ReportGuard {
    fn reset(&mut self) {
        self.anchor = None;
        self.candidate = None;
    }

    fn project(&self, rtp_us: i64) -> Option<SystemTime> {
        let anchor = self.anchor?;
        shift_system_time(anchor.capture, rtp_us - anchor.rtp_us)
    }

    /// Observes `raw_capture` at `(rtp_us, now_us)`. Reports agreeing with the current anchor
    /// advance it and clear any pending candidate; disagreeing reports track a self-consistent
    /// candidate without changing the active anchor until adopted (either together with the paired
    /// stream or after `SOLO_ADOPT_US`).
    fn observe(&mut self, rtp_us: i64, raw_capture: Option<SystemTime>, now_us: i64) {
        let Some(cap) = raw_capture else {
            return;
        };
        let Some(prev) = self.anchor else {
            self.anchor = Some(ReportAnchor { rtp_us, capture: cap, at_us: now_us });
            self.candidate = None;
            return;
        };
        let rtp_delta = rtp_us - prev.rtp_us;
        let wall_elapsed = (now_us - prev.at_us).max(0);
        let Some(cap_delta) = system_diff_us(cap, prev.capture) else {
            return;
        };
        let step_us = cap_delta - rtp_delta;
        // 100 ms plus 500 ppm of elapsed time (capped at 200 ms) comfortably admits 300 ppm drift
        // even after long pauses, while rejecting sudden jumps in the sender report.
        let tolerance = SR_JUMP_BASE_US + (wall_elapsed / 2_000).min(200_000);
        let rtp_restarted =
            (rtp_delta - wall_elapsed).abs() > SR_RESTART_RTP_US && (cap_delta - wall_elapsed).abs() <= SR_RESTART_WALL_US;
        if step_us.abs() <= tolerance || rtp_restarted {
            self.anchor = Some(ReportAnchor { rtp_us, capture: cap, at_us: now_us });
            self.candidate = None;
            return;
        }
        // Track whether disagreeing reports agree with each other on a new mapping.
        if let Some(mut cand) = self.candidate
            && let Some(cand_proj) = shift_system_time(cand.capture, rtp_us - cand.rtp_us)
            && let Some(cand_diff) = system_diff_us(cap, cand_proj)
        {
            let cand_elapsed = (now_us - cand.last_seen_us).max(0);
            let cand_tol = SR_JUMP_BASE_US + (cand_elapsed / 2_000).min(200_000);
            if cand_diff.abs() <= cand_tol {
                cand.rtp_us = rtp_us;
                cand.capture = cap;
                cand.last_seen_us = now_us;
                cand.step_us = step_us;
                self.candidate = Some(cand);
                return;
            }
        }
        self.candidate = Some(ReportCandidate {
            rtp_us,
            capture: cap,
            first_seen_us: now_us,
            last_seen_us: now_us,
            step_us,
        });
    }

    fn fresh_candidate(&self, now_us: i64) -> Option<ReportCandidate> {
        self.candidate.filter(|c| now_us - c.last_seen_us <= PAIR_FRESH_US)
    }

    fn candidate_ready_solo(&self, now_us: i64) -> bool {
        self.fresh_candidate(now_us).is_some_and(|c| c.last_seen_us - c.first_seen_us >= SOLO_ADOPT_US)
    }

    /// Promotes the pending candidate to the active anchor and returns the step taken (in
    /// microseconds relative to the previous anchor).
    fn adopt_candidate(&mut self) -> Option<i64> {
        let cand = self.candidate.take()?;
        self.anchor = Some(ReportAnchor { rtp_us: cand.rtp_us, capture: cand.capture, at_us: cand.last_seen_us });
        Some(cand.step_us)
    }
}

/// Sliding-window jitter estimator for one video sink's own timing.
struct VideoJitter {
    entries: VecDeque<(i64, i64)>,
    scratch: Vec<i64>,
    base_us: Option<i64>,
    jitter_us: i64,
    own_delay_us: i64,
    last_rtp_us: Option<i64>,
    last_decoded_us: Option<i64>,
    /// During a catch-up after an arrival gap: the transit of its last picture, left out.
    catching_up: Option<i64>,
}

impl VideoJitter {
    fn new() -> Self {
        VideoJitter {
            entries: VecDeque::with_capacity(MAX_JITTER_SAMPLES),
            scratch: Vec::with_capacity(MAX_JITTER_SAMPLES),
            base_us: None,
            jitter_us: 0,
            own_delay_us: 0,
            last_rtp_us: None,
            last_decoded_us: None,
            catching_up: None,
        }
    }

    fn reset(&mut self) {
        self.entries.clear();
        self.base_us = None;
        self.jitter_us = 0;
        self.own_delay_us = 0;
        self.catching_up = None;
    }

    /// Records a decoded picture and returns its own-timing presentation instant in microseconds
    /// relative to `epoch`. `arrival_gap`: the picture came `GAP_THRESHOLD_US` or more after the
    /// one before.
    fn record(&mut self, rtp_us: i64, decoded_us: i64, key: bool, arrival_gap: bool) -> i64 {
        let elapsed_us = self.last_decoded_us.map_or(0, |prev| (decoded_us - prev).max(0));
        if let (Some(prev_rtp), Some(prev_dec)) = (self.last_rtp_us, self.last_decoded_us) {
            let rtp_step = rtp_us - prev_rtp;
            let wall_step = decoded_us - prev_dec;
            let timeline_jumped = rtp_step <= -1_000_000 || (rtp_step - wall_step).abs() > TIMELINE_RESET_US;
            let resumed_key = key && wall_step >= PAUSE_RESET_US;
            if timeline_jumped || resumed_key {
                self.reset();
            }
        }
        self.last_rtp_us = Some(rtp_us);
        self.last_decoded_us = Some(decoded_us);

        // A catch-up after an arrival gap (a blackout's repaired pictures, and those held behind
        // them) is not jitter: from a picture after the gap that is later than the delay covers,
        // while each comes faster than its RTP step (a lower transit than the one before) and is
        // still late, the pictures are left out of the estimate. The first on time, or not
        // faster, ends it and is recorded: a lasting step of the path's latency is taken as today.
        let transit = decoded_us - rtp_us;
        if let Some(base) = self.base_us {
            let late = transit - base > self.own_delay_us;
            let catching_up = match self.catching_up {
                _ if arrival_gap => late,
                Some(before) => late && transit < before,
                None => false,
            };
            if catching_up {
                self.catching_up = Some(transit);
                return base + rtp_us + self.own_delay_us;
            }
        }
        self.catching_up = None;

        let cutoff = decoded_us - JITTER_WINDOW_US;
        while let Some(&(at, _)) = self.entries.front() {
            if at >= cutoff {
                break;
            }
            self.entries.pop_front();
        }
        if self.entries.len() == MAX_JITTER_SAMPLES {
            self.entries.pop_front();
        }
        self.entries.push_back((decoded_us, transit));

        let base = self.entries.iter().map(|&(_, t)| t).min().unwrap_or(transit);
        let rise = self.base_us.map_or(0, |before| (base - before).max(0));
        self.base_us = Some(base);

        let p95 = if self.entries.len() < 2 {
            0
        } else {
            self.scratch.clear();
            self.scratch.extend(self.entries.iter().map(|&(_, t)| (t - base).max(0)));
            let rank = ((self.scratch.len() as f64 * JITTER_PERCENTILE).ceil() as usize).clamp(1, self.scratch.len()) - 1;
            let (_, at, _) = self.scratch.select_nth_unstable(rank);
            (*at).min(MAX_OWN_DELAY_US)
        };
        self.jitter_us = p95;

        // After a lasting rise of the path's latency the delay grew by it, over the base of the
        // pictures from before. Once those leave the window the base rises by it as well: the same
        // rise counted twice would hold every picture back by it again, a second freeze. So the
        // delay gives up what the base took over, down to what the pictures in the window need.
        self.own_delay_us = (self.own_delay_us - rise).max(p95.min(self.own_delay_us));

        if p95 >= self.own_delay_us {
            let alpha = 1.0 - (-(elapsed_us as f64) / OWN_DELAY_GROW_TAU_US).exp();
            let step = ((p95 - self.own_delay_us) as f64 * alpha).round() as i64;
            self.own_delay_us = (self.own_delay_us + step).min(p95);
        } else {
            let max_drop = (elapsed_us as f64 * OWN_DELAY_DECAY_RATE).round() as i64;
            self.own_delay_us = (self.own_delay_us - max_drop).max(p95);
        }

        base + rtp_us + self.own_delay_us
    }

    fn jitter_ms(&self) -> f64 {
        self.jitter_us as f64 / 1000.0
    }
}

/// Sliding-window measurement of display presentation latency (`presented - handout`) and latest
/// refresh period reported by a video layer, tracked per sink with a global fallback. Falls back to
/// `DISPLAY_ALLOWANCE` (33 ms) before the first valid non-discarded sample so tests without display
/// feedback keep their exact baseline.
#[derive(Default)]
pub(crate) struct GlassLatency {
    state: Mutex<GlassMap>,
}

#[derive(Default)]
struct GlassMap {
    global: GlassState,
    sinks: HashMap<SinkId, GlassState>,
}

#[derive(Default)]
struct GlassState {
    samples: VecDeque<Duration>,
    refresh_period: Option<Duration>,
}

const GLASS_SAMPLES_KEPT: usize = 30;
const GLASS_MAX_ALLOWANCE: Duration = Duration::from_millis(120);
const GLASS_MIN_REFRESH_PERIOD: Duration = Duration::from_millis(1);
const GLASS_MAX_REFRESH_PERIOD: Duration = Duration::from_millis(100);

impl GlassState {
    fn allowance(&self) -> Option<Duration> {
        if self.samples.is_empty() {
            return None;
        }
        let mut sorted: Vec<Duration> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let med = sorted[sorted.len() / 2];
        Some(med.min(GLASS_MAX_ALLOWANCE))
    }

    fn record_refresh(&mut self, period: Duration) {
        self.refresh_period = Some(period);
    }

    fn record_latency(&mut self, latency: Duration) {
        if self.samples.len() == GLASS_SAMPLES_KEPT {
            self.samples.pop_front();
        }
        self.samples.push_back(latency);
    }
}

impl GlassLatency {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    #[cfg(test)]
    pub(crate) fn allowance(&self) -> Duration {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).global.allowance().unwrap_or(DISPLAY_ALLOWANCE)
    }

    #[cfg(test)]
    pub(crate) fn refresh_period(&self) -> Option<Duration> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).global.refresh_period
    }

    pub(crate) fn allowance_for(&self, sink: SinkId) -> Duration {
        let map = self.state.lock().unwrap_or_else(|e| e.into_inner());
        map.sinks
            .get(&sink)
            .and_then(GlassState::allowance)
            .or_else(|| map.global.allowance())
            .unwrap_or(DISPLAY_ALLOWANCE)
    }

    pub(crate) fn refresh_period_for(&self, sink: SinkId) -> Option<Duration> {
        let map = self.state.lock().unwrap_or_else(|e| e.into_inner());
        map.sinks
            .get(&sink)
            .and_then(|s| s.refresh_period)
            .or(map.global.refresh_period)
    }

    pub(crate) fn remove_sink(&self, sink: SinkId) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).sinks.remove(&sink);
    }
}

impl PresentationFeedback for GlassLatency {
    fn report(&self, sample: DisplaySample) {
        let mut map = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(period) = sample.refresh_period
            && (GLASS_MIN_REFRESH_PERIOD..=GLASS_MAX_REFRESH_PERIOD).contains(&period)
        {
            map.global.record_refresh(period);
            map.sinks.entry(sample.sink).or_default().record_refresh(period);
        }
        if sample.discarded || sample.presented <= sample.handout {
            return;
        }
        let latency = sample.presented.duration_since(sample.handout);
        map.global.record_latency(latency);
        map.sinks.entry(sample.sink).or_default().record_latency(latency);
    }
}

/// How often a waiting `Follow::Sound` sink wakes to recompute live dues from draining audio even
/// when no new video pictures arrive (Ruling 76).
const SOUND_DRAIN_POLL_MS: u64 = 8;

/// One picture waiting in a sink's presentation queue.
struct Queued<P> {
    meta: FrameMeta,
    capture_time: Option<SystemTime>,
    own_due: Instant,
    due: Instant,
    payload: P,
}

/// Per-interval figures reset on each `stats()` call.
struct StatsWindow {
    since: Instant,
    presented: u64,
    buffer_delay_sum_ms: f64,
    sync_offsets_ms: VecDeque<f64>,
}

impl StatsWindow {
    fn new(now: Instant) -> Self {
        StatsWindow {
            since: now,
            presented: 0,
            buffer_delay_sum_ms: 0.0,
            sync_offsets_ms: VecDeque::with_capacity(MAX_SYNC_OFFSET_SAMPLES),
        }
    }

    fn record(&mut self, meta: &FrameMeta, presented_at: Instant, sync_offset_ms: Option<f64>) {
        self.presented += 1;
        let wait = presented_at.saturating_duration_since(meta.arrival).saturating_sub(meta.decode_time);
        self.buffer_delay_sum_ms += wait.as_secs_f64() * 1000.0;
        if let Some(offset) = sync_offset_ms {
            if self.sync_offsets_ms.len() == MAX_SYNC_OFFSET_SAMPLES {
                self.sync_offsets_ms.pop_front();
            }
            self.sync_offsets_ms.push_back(offset);
        }
    }

    fn peek(&self, now: Instant) -> (f64, Option<f64>, Option<f64>) {
        let elapsed = now.saturating_duration_since(self.since).as_secs_f64();
        let fps = if elapsed > 0.0 { self.presented as f64 / elapsed } else { 0.0 };
        let buffer_delay = if self.presented > 0 { Some(self.buffer_delay_sum_ms / self.presented as f64) } else { None };
        let mut offsets: Vec<f64> = self.sync_offsets_ms.iter().copied().collect();
        let sync_offset = median(&mut offsets);
        (fps, buffer_delay, sync_offset)
    }

    fn take(&mut self, now: Instant) -> (f64, Option<f64>, Option<f64>) {
        let elapsed = now.saturating_duration_since(self.since).as_secs_f64();
        let fps = if elapsed > 0.0 { self.presented as f64 / elapsed } else { 0.0 };
        let buffer_delay = if self.presented > 0 { Some(self.buffer_delay_sum_ms / self.presented as f64) } else { None };
        let sync_offset = median(self.sync_offsets_ms.make_contiguous());
        self.since = now;
        self.presented = 0;
        self.buffer_delay_sum_ms = 0.0;
        self.sync_offsets_ms.clear();
        (fps, buffer_delay, sync_offset)
    }
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 { Some(values[mid]) } else { Some((values[mid - 1] + values[mid]) * 0.5) }
}

/// Per-sink timing, sync and queue state.
struct SinkState<P> {
    id: SinkId,
    follow: Follow,
    video_rtp: RtpUnwrapper,
    video_guard: ReportGuard,
    audio_rtp: RtpUnwrapper,
    audio_guard: ReportGuard,
    /// Last `(plays_at, rtp_time)` fed to `audio_guard`, so repeated 8 ms drain polls do not
    /// refresh a pending candidate's `last_seen_us`.
    last_observed_played: Option<(Instant, u32)>,
    jitter: VideoJitter,
    /// Last arrival and RTP times seen on this sink, for gap detection.
    last_arrival_us: Option<i64>,
    last_rtp_us: Option<i64>,
    /// Extra delay above own timing kept while the followed audio is silent or stopped.
    last_audio_extra_us: Option<i64>,
    /// Smoothed and last-written audio hold for `Follow::Sound` (microseconds).
    smoothed_hold_us: Option<f64>,
    written_hold_us: Option<i64>,
    /// When `smoothed_hold_us` was last stepped by `update_sound_hold` (separate from the 100 ms
    /// refresh timer so idle refreshes do not shrink the smoother's `dt`).
    last_hold_step_us: Option<i64>,
    /// When the active hold was last written to `ClockSource::hold` (for the 100 ms refresh timer).
    last_hold_refresh_us: Option<i64>,
    /// Waiting pictures in decode/arrival order.
    waiting: VecDeque<Queued<P>>,
    /// Monotonically increasing timestamp in microseconds since `epoch`.
    last_timestamp_us: Option<u64>,
    /// When the last picture was handed out.
    last_handout: Option<Instant>,
    /// The latest RTP steps between pictures, for the stream's own picture interval.
    rtp_steps: VecDeque<i64>,
    frames_presented: u64,
    frames_dropped_late: u64,
    last_size: Option<(u32, u32)>,
    window: StatsWindow,
}

impl<P> SinkState<P> {
    fn new(id: SinkId, follow: Follow, now: Instant) -> Self {
        SinkState {
            id,
            follow,
            video_rtp: RtpUnwrapper::new(90_000),
            video_guard: ReportGuard::default(),
            audio_rtp: RtpUnwrapper::new(48_000),
            audio_guard: ReportGuard::default(),
            last_observed_played: None,
            jitter: VideoJitter::new(),
            last_arrival_us: None,
            last_rtp_us: None,
            last_audio_extra_us: None,
            smoothed_hold_us: None,
            written_hold_us: None,
            last_hold_step_us: None,
            last_hold_refresh_us: None,
            waiting: VecDeque::new(),
            last_timestamp_us: None,
            last_handout: None,
            rtp_steps: VecDeque::with_capacity(INTERVAL_STEPS),
            frames_presented: 0,
            frames_dropped_late: 0,
            last_size: None,
            window: StatsWindow::new(now),
        }
    }

    /// The least time between two hand-outs (see `HANDOUT_SPACING_MAX_US`, Ruling 72: bounded by
    /// 12 ms, `0.7 * T_refresh` when known, and `0.7 * stream_interval`); none before the
    /// stream's picture interval is known. Isolated sub-2 ms RTP steps (e.g. an urgent keyframe)
    /// are ignored when normal steps exist so burst spacing does not collapse.
    fn handout_spacing(&self, refresh_period: Option<Duration>) -> Duration {
        const MIN_NORMAL_RTP_STEP_US: i64 = 2_000;
        let interval = self
            .rtp_steps
            .iter()
            .copied()
            .filter(|&step| step >= MIN_NORMAL_RTP_STEP_US)
            .min()
            .or_else(|| self.rtp_steps.iter().copied().min());
        let Some(interval) = interval else {
            return Duration::ZERO;
        };
        let mut limit_us = ((interval as f64) * HANDOUT_SPACING_OF_INTERVAL) as i64;
        if let Some(period) = refresh_period
            && !period.is_zero()
        {
            let refresh_us = ((period.as_secs_f64() * 1_000_000.0) * HANDOUT_SPACING_OF_INTERVAL) as i64;
            limit_us = limit_us.min(refresh_us);
        }
        Duration::from_micros(limit_us.clamp(0, HANDOUT_SPACING_MAX_US) as u64)
    }

    /// The earliest a picture may be handed out after the last one.
    fn next_handout_at(&self, refresh_period: Option<Duration>) -> Option<Instant> {
        self.last_handout.map(|at| at + self.handout_spacing(refresh_period))
    }

    fn release_hold(&mut self, clocks: &mut impl ClockSource) {
        if let Follow::Sound { audio } = self.follow
            && self.written_hold_us.take().is_some()
        {
            clocks.hold(audio, Duration::ZERO);
        }
        self.smoothed_hold_us = None;
        self.last_hold_step_us = None;
        self.last_hold_refresh_us = None;
    }

    /// Observes the followed audio sink's current non-stale `Played` sample and `SenderReport`,
    /// returning `(plays_at, audio_rtp_us, delay)` if playing.
    fn observe_audio(
        &mut self,
        audio: SinkId,
        clocks: &impl ClockSource,
        epoch: Instant,
        now: Instant,
    ) -> Option<(Instant, i64, Duration)> {
        let played = clocks.played(audio)?;
        if now.saturating_duration_since(played.plays_at) > STALE_PLAYED {
            return None;
        }
        let now_us = instant_us(epoch, now);
        let audio_rtp_us = self.audio_rtp.unwrap_us(played.rtp_time);
        let sample_key = (played.plays_at, played.rtp_time);
        if self.last_observed_played != Some(sample_key) {
            self.last_observed_played = Some(sample_key);
            let raw_cap = clocks.report(audio).and_then(|sr| sr.capture_time(played.rtp_time).checked_sub(OPUS_DECODE_DELAY));
            self.audio_guard.observe(audio_rtp_us, raw_cap, now_us);
        }
        Some((played.plays_at, audio_rtp_us, played.delay))
    }

    /// Recomputes `due` for waiting `Follow::Sound` / `Follow::Voice` pictures from the latest
    /// `Played` sample so draining audio delay does not leave queued frames trailing (Ruling 76).
    fn refresh_waiting_dues(&mut self, clocks: &impl ClockSource, epoch: Instant, now: Instant, allowance: Duration) {
        if self.waiting.is_empty() {
            return;
        }
        let now_us = instant_us(epoch, now);
        match self.follow {
            Follow::Own => {}
            Follow::Sound { audio } => {
                let Some((plays_at, audio_rtp_us, _)) = self.observe_audio(audio, clocks, epoch, now) else {
                    return;
                };
                self.reconcile_reports(now_us, epoch, true);
                let Some(audio_capture) = self.audio_guard.project(audio_rtp_us) else {
                    return;
                };
                let plays_at_us = instant_us(epoch, plays_at);
                for q in &mut self.waiting {
                    let Some(cap) = q.capture_time else { continue };
                    let Some(diff_us) = system_diff_us(cap, audio_capture) else { continue };
                    let audio_due_us = plays_at_us + diff_us;
                    let own_due_us = instant_us(epoch, q.own_due);
                    if (audio_due_us - own_due_us).abs() <= MAX_SYNC_OFFSET_US {
                        q.due = handout_moment(us_to_instant(epoch, own_due_us.max(audio_due_us)));
                    }
                }
            }
            Follow::Voice { mic } => {
                let Some((plays_at, audio_rtp_us, _)) = self.observe_audio(mic, clocks, epoch, now) else {
                    return;
                };
                self.reconcile_reports(now_us, epoch, true);
                let Some(audio_capture) = self.audio_guard.project(audio_rtp_us) else {
                    return;
                };
                let plays_at_us = instant_us(epoch, plays_at);
                let allowance_us = allowance.as_micros() as i64;
                for q in &mut self.waiting {
                    let Some(cap) = q.capture_time else { continue };
                    let Some(diff_us) = system_diff_us(cap, audio_capture) else { continue };
                    let audio_due_us = plays_at_us + diff_us;
                    let voice_handout_us = audio_due_us - allowance_us;
                    let own_due_us = instant_us(epoch, q.own_due);
                    if (voice_handout_us - own_due_us).abs() <= MAX_SYNC_OFFSET_US {
                        let decoded_us = instant_us(epoch, q.meta.decoded);
                        let target_us = own_due_us.clamp(voice_handout_us, voice_handout_us + WEBCAM_VOICE_LAG_CAP_US);
                        q.due = handout_moment(us_to_instant(epoch, decoded_us.max(target_us)));
                    }
                }
            }
        }
    }

    /// Coordinates candidate report adoption between this video sink and its followed audio sink:
    /// if both sides stepped together, both change over atomically so sync and hold stay undisturbed;
    /// otherwise a mapping consistent with itself for `SOLO_ADOPT_US` is adopted on its own.
    fn reconcile_reports(&mut self, now_us: i64, epoch: Instant, paired: bool) {
        if paired
            && let (Some(cv), Some(ca)) = (self.video_guard.fresh_candidate(now_us), self.audio_guard.fresh_candidate(now_us))
            && (cv.step_us - ca.step_us).abs() <= PAIR_STEP_TOLERANCE_US
        {
            if let Some(step_v) = self.video_guard.adopt_candidate() {
                self.shift_waiting_capture(step_v);
            }
            let _ = self.audio_guard.adopt_candidate();
            return;
        }
        if self.video_guard.candidate_ready_solo(now_us)
            && let Some(step_v) = self.video_guard.adopt_candidate()
        {
            self.shift_waiting_capture(step_v);
            if paired && step_v < 0 {
                self.shift_waiting_due_earlier(epoch, step_v.unsigned_abs());
            }
        }
        if paired
            && self.audio_guard.candidate_ready_solo(now_us)
            && let Some(step_a) = self.audio_guard.adopt_candidate()
            && step_a > 0
        {
            self.shift_waiting_due_earlier(epoch, step_a as u64);
        }
    }

    fn shift_waiting_capture(&mut self, delta_us: i64) {
        for q in &mut self.waiting {
            if let Some(cap) = q.capture_time {
                q.capture_time = shift_system_time(cap, delta_us);
            }
        }
    }

    fn shift_waiting_due_earlier(&mut self, epoch: Instant, by_us: u64) {
        let by = Duration::from_micros(by_us);
        for q in &mut self.waiting {
            let floor = q.meta.decoded.max(q.own_due.min(q.due)).max(epoch);
            q.due = q.due.checked_sub(by).unwrap_or(floor).max(floor);
        }
    }

    /// Evaluates the local instant (microseconds from `epoch`) when the followed audio plays
    /// `video_capture`, using the active (validated) audio anchor.
    fn audio_play_us_at(
        &self,
        plays_at: Instant,
        audio_rtp_us: i64,
        video_capture: SystemTime,
        epoch: Instant,
    ) -> Option<i64> {
        let audio_capture = self.audio_guard.project(audio_rtp_us)?;
        let diff_us = system_diff_us(video_capture, audio_capture)?;
        Some(instant_us(epoch, plays_at) + diff_us)
    }

    /// Reads the followed audio sink and evaluates when it plays `video_capture` at hand-out time.
    fn audio_play_us(
        &mut self,
        audio: SinkId,
        video_capture: SystemTime,
        clocks: &impl ClockSource,
        epoch: Instant,
        now: Instant,
    ) -> Option<(i64, Duration)> {
        let (plays_at, audio_rtp_us, delay) = self.observe_audio(audio, clocks, epoch, now)?;
        let play_us = self.audio_play_us_at(plays_at, audio_rtp_us, video_capture, epoch)?;
        Some((play_us, delay))
    }

    /// Updates and writes the audio hold for `Follow::Sound`.
    fn update_sound_hold(&mut self, audio: SinkId, needed_us: i64, now_us: i64, clocks: &mut impl ClockSource) {
        let needed = needed_us.clamp(0, MAX_HOLD_US) as f64;
        let smoothed = match self.smoothed_hold_us {
            None => needed,
            Some(prev) => {
                let dt = self.last_hold_step_us.map_or(0, |at| (now_us - at).max(0)) as f64;
                let tau = if needed >= prev { HOLD_RISE_TAU_US } else { HOLD_FALL_TAU_US };
                let alpha = 1.0 - (-dt / tau).exp();
                prev + (needed - prev) * alpha
            }
        };
        self.smoothed_hold_us = Some(smoothed);
        self.last_hold_step_us = Some(now_us);
        self.last_hold_refresh_us = Some(now_us);
        let candidate = smoothed.round() as i64;
        let candidate = if candidate <= STREAM_AUDIO_FLOOR_US { 0 } else { candidate };
        let write = match self.written_hold_us {
            None => candidate,
            Some(prev) if candidate == 0 && prev > 0 => 0,
            Some(prev) if (candidate - prev).abs() >= HOLD_DEADBAND_US => candidate,
            Some(prev) => prev,
        };
        self.written_hold_us = Some(write);
        // Re-written at every decision: a hold written before the audio stream's first pull is
        // lost in `PlayedClocks`.
        clocks.hold(audio, Duration::from_micros(write.max(0) as u64));
    }

    fn refresh_hold_if_due(&mut self, now_us: i64, clocks: &mut impl ClockSource) {
        if let Follow::Sound { audio } = self.follow
            && let Some(hold_us) = self.written_hold_us
            && hold_us > 0
            && self.last_hold_refresh_us.is_none_or(|at| now_us - at >= HOLD_REFRESH_US)
        {
            self.last_hold_refresh_us = Some(now_us);
            clocks.hold(audio, Duration::from_micros(hold_us as u64));
        }
    }

    fn next_hold_refresh(&self, epoch: Instant) -> Option<Instant> {
        let Follow::Sound { .. } = self.follow else {
            return None;
        };
        let hold_us = self.written_hold_us?;
        if hold_us <= 0 {
            return None;
        }
        let at_us = self.last_hold_refresh_us.map_or(0, |at| at + HOLD_REFRESH_US);
        Some(us_to_instant(epoch, at_us))
    }

    fn stats_row(&self, (presented_fps, buffer_delay_ms, sync_offset_ms): (f64, Option<f64>, Option<f64>)) -> PresentStats {
        PresentStats {
            sink: self.id,
            frames_presented: self.frames_presented,
            frames_dropped_late: self.frames_dropped_late,
            presented_fps,
            jitter_ms: self.jitter.jitter_ms(),
            buffer_delay_ms,
            sync_offset_ms,
            width: self.last_size.map(|(w, _)| w),
            height: self.last_size.map(|(_, h)| h),
        }
    }
}

/// The pure presentation and sync core across all video sinks.
pub(crate) struct Core<P> {
    epoch: Instant,
    max_queued: usize,
    last_poll_at: Option<Instant>,
    glass: Arc<GlassLatency>,
    sinks: Vec<SinkState<P>>,
}

impl<P> Core<P> {
    /// Creates a core counting `timestamp_us` from `epoch`, holding at most `max_queued` waiting
    /// pictures per sink before handing out the oldest ahead of its time.
    #[cfg(test)]
    pub(crate) fn new(epoch: Instant, max_queued: usize) -> Self {
        Self::with_glass(epoch, max_queued, GlassLatency::new())
    }

    pub(crate) fn with_glass(epoch: Instant, max_queued: usize, glass: Arc<GlassLatency>) -> Self {
        Core { epoch, max_queued: max_queued.max(1), last_poll_at: None, glass, sinks: Vec::new() }
    }

    pub(crate) fn add_sink(&mut self, sink: SinkId, follow: Follow, now: Instant) {
        if let Some(existing) = self.sinks.iter_mut().find(|s| s.id == sink) {
            existing.follow = follow;
            return;
        }
        self.sinks.push(SinkState::new(sink, follow, now));
    }

    pub(crate) fn set_follow(&mut self, sink: SinkId, follow: Follow, clocks: &mut impl ClockSource) {
        let Some(state) = self.sinks.iter_mut().find(|s| s.id == sink) else {
            return;
        };
        if state.follow == follow {
            return;
        }
        let prev_audio = match state.follow {
            Follow::Sound { audio } => Some(audio),
            Follow::Voice { mic } => Some(mic),
            Follow::Own => None,
        };
        let next_audio = match follow {
            Follow::Sound { audio } => Some(audio),
            Follow::Voice { mic } => Some(mic),
            Follow::Own => None,
        };
        state.release_hold(clocks);
        state.follow = follow;
        if prev_audio != next_audio {
            state.audio_rtp.reset();
            state.audio_guard.reset();
            state.last_observed_played = None;
            state.last_audio_extra_us = None;
        }
    }

    /// Removes `sink`, dropping its waiting pictures and releasing any hold it set. Returns
    /// whether `sink` existed.
    pub(crate) fn remove_sink(&mut self, sink: SinkId, clocks: &mut impl ClockSource) -> bool {
        let Some(pos) = self.sinks.iter().position(|s| s.id == sink) else {
            return false;
        };
        let mut state = self.sinks.remove(pos);
        state.release_hold(clocks);
        state.waiting.clear();
        self.glass.remove_sink(sink);
        true
    }

    pub(crate) fn release_all_holds(&mut self, clocks: &mut impl ClockSource) {
        for state in &mut self.sinks {
            state.release_hold(clocks);
        }
    }

    /// Earliest moment the presenter needs to wake: the earliest due time of any waiting picture
    /// across all sinks, or the next refresh of an active (> 0) audio hold. `None` when idle.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let epoch = self.epoch;
        let poll_cap = self.last_poll_at.map(|at| at + Duration::from_millis(SOUND_DRAIN_POLL_MS));
        // A sink's earliest picture waits for the spacing after its last hand-out; waiting
        // `Follow::Sound` and `Follow::Voice` sinks wake at least every 8 ms to track draining audio.
        let earliest_picture = self
            .sinks
            .iter()
            .filter_map(|s| {
                let mut due = s.waiting.iter().map(|q| q.due).min()?;
                if matches!(s.follow, Follow::Sound { .. } | Follow::Voice { .. })
                    && let Some(cap) = poll_cap
                {
                    due = due.min(cap);
                }
                let refresh = self.glass.refresh_period_for(s.id);
                Some(s.next_handout_at(refresh).map_or(due, |at| due.max(at)))
            })
            .min();
        let earliest_refresh = self.sinks.iter().filter_map(|s| s.next_hold_refresh(epoch)).min();
        match (earliest_picture, earliest_refresh) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn sync_offset_sample_count(&self, sink: SinkId) -> usize {
        self.sinks.iter().find(|s| s.id == sink).map_or(0, |s| s.window.sync_offsets_ms.len())
    }

    /// Accepts one decoded picture for `sink`, computes its presentation time, updates any audio
    /// hold, and enforces the per-sink waiting bound. Call `poll` after enqueueing a batch of
    /// arrivals to hand out due pictures and drop superseded late ones.
    pub(crate) fn push(
        &mut self,
        sink: SinkId,
        meta: FrameMeta,
        payload: P,
        clocks: &mut impl ClockSource,
        now: Instant,
        out: &mut Vec<Handout<P>>,
    ) {
        let Some(idx) = self.sinks.iter().position(|s| s.id == sink) else {
            return;
        };
        let epoch = self.epoch;
        let max_queued = self.max_queued;
        let now_us = instant_us(epoch, now);
        let arrival_us = instant_us(epoch, meta.arrival);
        let decoded_us = instant_us(epoch, meta.decoded);

        let state = &mut self.sinks[idx];
        let rtp_us = state.video_rtp.unwrap_us(meta.rtp_time);
        let arrival_gap = state.last_arrival_us.is_some_and(|prev| arrival_us - prev >= GAP_THRESHOLD_US);
        let gap = arrival_gap || state.last_rtp_us.is_some_and(|prev| rtp_us - prev >= GAP_THRESHOLD_US);
        if let Some(step) = state.last_rtp_us.map(|prev| rtp_us - prev).filter(|step| *step > 0) {
            if state.rtp_steps.len() == INTERVAL_STEPS {
                state.rtp_steps.pop_front();
            }
            state.rtp_steps.push_back(step);
        }
        state.last_arrival_us = Some(arrival_us);
        state.last_rtp_us = Some(rtp_us);

        let raw_capture = meta.capture_time.or_else(|| clocks.report(sink).map(|sr| sr.capture_time(meta.rtp_time)));
        state.video_guard.observe(rtp_us, raw_capture, now_us);

        let audio_observed = match state.follow {
            Follow::Sound { audio } | Follow::Voice { mic: audio } => state.observe_audio(audio, clocks, epoch, now),
            Follow::Own => None,
        };
        let paired = !matches!(state.follow, Follow::Own);
        state.reconcile_reports(now_us, epoch, paired);

        let capture_time = state.video_guard.project(rtp_us);

        let own_due_us = state.jitter.record(rtp_us, decoded_us, meta.key, arrival_gap);
        let base_due_us = state.jitter.base_us.unwrap_or(decoded_us - rtp_us) + rtp_us;

        let due_us = match state.follow {
            Follow::Own => {
                if meta.key && gap {
                    now_us
                } else {
                    own_due_us
                }
            }
            Follow::Sound { audio } => {
                let synced = capture_time.zip(audio_observed).and_then(|(cap, (plays_at, audio_rtp_us, delay))| {
                    let audio_due_us = state.audio_play_us_at(plays_at, audio_rtp_us, cap, epoch)?;
                    Some((audio_due_us, delay))
                });
                if let Some((audio_due_us, audio_delay)) = synced
                    && (audio_due_us - own_due_us).abs() <= MAX_SYNC_OFFSET_US
                {
                    let video_behind_us = own_due_us - audio_due_us;
                    let audio_delay_us = i64::try_from(audio_delay.as_micros()).unwrap_or(MAX_HOLD_US);
                    let needed_hold_us = audio_delay_us + video_behind_us;
                    state.update_sound_hold(audio, needed_hold_us, now_us, clocks);
                    state.last_audio_extra_us = Some((audio_due_us - own_due_us).max(0));
                    own_due_us.max(audio_due_us)
                } else {
                    if let Some(hold_us) = state.written_hold_us
                        && hold_us > 0
                    {
                        state.last_hold_refresh_us = Some(now_us);
                        clocks.hold(audio, Duration::from_micros(hold_us as u64));
                    }
                    if meta.key && gap {
                        now_us
                    } else if let Some(extra) = state.last_audio_extra_us {
                        own_due_us + extra
                    } else {
                        own_due_us
                    }
                }
            }
            Follow::Voice { .. } => {
                // Voice is never held for a webcam.
                let synced = capture_time.zip(audio_observed).and_then(|(cap, (plays_at, audio_rtp_us, _))| {
                    state.audio_play_us_at(plays_at, audio_rtp_us, cap, epoch)
                });
                let allowance_us = self.glass.allowance_for(sink).as_micros() as i64;
                if let Some(audio_due_us) = synced
                    && let voice_handout_us = audio_due_us - allowance_us
                    && (voice_handout_us - own_due_us).abs() <= MAX_SYNC_OFFSET_US
                {
                    let extra = (voice_handout_us - base_due_us).max(0);
                    state.last_audio_extra_us = Some(extra);
                    // Estimated screen time is hand-out + `DISPLAY_ALLOWANCE`. Wait until the
                    // estimated screen time reaches the voice, or the stream's own smoothed moment
                    // capped at 60 ms behind the voice; hand out at once if already ready past it.
                    let target_us = own_due_us.clamp(voice_handout_us, voice_handout_us + WEBCAM_VOICE_LAG_CAP_US);
                    decoded_us.max(target_us)
                } else if meta.key && gap {
                    now_us
                } else if let Some(extra) = state.last_audio_extra_us {
                    (base_due_us + extra).max(own_due_us)
                } else {
                    own_due_us
                }
            }
        };

        let own_due = us_to_instant(epoch, own_due_us);
        let due = handout_moment(us_to_instant(epoch, due_us));
        state.waiting.push_back(Queued { meta, capture_time, own_due, due, payload });

        if state.waiting.len() > max_queued {
            let allowance = self.glass.allowance_for(sink);
            let refresh = self.glass.refresh_period_for(sink);
            Self::drain_sink(&mut self.sinks[idx], epoch, max_queued, clocks, now, allowance, refresh, out);
        }
    }

    /// Hands out every picture due by `now` across all sinks and refreshes active audio holds.
    pub(crate) fn poll(&mut self, clocks: &mut impl ClockSource, now: Instant, out: &mut Vec<Handout<P>>) {
        let epoch = self.epoch;
        let max_queued = self.max_queued;
        let now_us = instant_us(epoch, now);
        self.last_poll_at = Some(now);
        for state in &mut self.sinks {
            let allowance = self.glass.allowance_for(state.id);
            let refresh = self.glass.refresh_period_for(state.id);
            state.refresh_hold_if_due(now_us, clocks);
            state.refresh_waiting_dues(clocks, epoch, now, allowance);
            Self::drain_sink(state, epoch, max_queued, clocks, now, allowance, refresh, out);
        }
    }

    /// Drains due pictures (dropping any older ones superseded by a newer due picture as late), no
    /// sooner than the sink's hand-out spacing after its last, and enforces the per-sink waiting
    /// bound by handing out the oldest picture ahead of its time.
    #[allow(clippy::too_many_arguments)]
    fn drain_sink(
        state: &mut SinkState<P>,
        epoch: Instant,
        max_queued: usize,
        clocks: &impl ClockSource,
        now: Instant,
        allowance: Duration,
        refresh: Option<Duration>,
        out: &mut Vec<Handout<P>>,
    ) {
        // Find the newest picture already due at `now`. Every picture before it is superseded and
        // dropped as late first so output order is preserved and overflow never emits a superseded
        // frame while waiting for handout spacing.
        if let Some(latest_due) = state.waiting.iter().rposition(|q| q.due <= now) {
            for _ in 0..latest_due {
                state.waiting.pop_front();
                state.frames_dropped_late += 1;
            }
            if state.next_handout_at(refresh).is_none_or(|at| now >= at)
                && let Some(item) = state.waiting.pop_front()
            {
                Self::emit(state, epoch, clocks, now, allowance, item, out);
            }
        }
        // When the waiting queue is over its surface bound, hand out the oldest waiting picture at
        // once, ahead of its time, and drop none for that.
        while state.waiting.len() > max_queued {
            if let Some(item) = state.waiting.pop_front() {
                Self::emit(state, epoch, clocks, now, allowance, item, out);
            }
        }
    }

    fn emit(
        state: &mut SinkState<P>,
        epoch: Instant,
        clocks: &impl ClockSource,
        now: Instant,
        allowance: Duration,
        item: Queued<P>,
        out: &mut Vec<Handout<P>>,
    ) {
        let presentation = now;
        let raw_us = presentation.saturating_duration_since(epoch).as_micros() as u64;
        let timestamp_us = match state.last_timestamp_us {
            Some(prev) if raw_us <= prev => prev + 1,
            _ => raw_us,
        };
        state.last_timestamp_us = Some(timestamp_us);

        let sync_offset_ms = match (state.follow, item.capture_time) {
            (Follow::Sound { audio }, Some(cap)) => {
                state.audio_play_us(audio, cap, clocks, epoch, now).and_then(|(audio_play_us, _)| {
                    let offset_us = instant_us(epoch, presentation) - audio_play_us;
                    (offset_us.abs() <= MAX_SYNC_OFFSET_US).then_some(offset_us as f64 / 1000.0)
                })
            }
            (Follow::Voice { mic }, Some(cap)) => {
                state.audio_play_us(mic, cap, clocks, epoch, now).and_then(|(audio_play_us, _)| {
                    let screen_us = instant_us(epoch, presentation) + allowance.as_micros() as i64;
                    let offset_us = screen_us - audio_play_us;
                    (offset_us.abs() <= MAX_SYNC_OFFSET_US).then_some(offset_us as f64 / 1000.0)
                })
            }
            _ => None,
        };

        state.frames_presented += 1;
        state.last_size = Some((item.meta.width, item.meta.height));
        state.last_handout = Some(now);
        state.window.record(&item.meta, presentation, sync_offset_ms);

        out.push(Handout { frame: next_frame_id(), presentation, timestamp_us, payload: item.payload });
    }

    /// Collects and resets interval statistics for every live sink, in the order added.
    pub(crate) fn stats(&mut self, now: Instant) -> Vec<PresentStats> {
        self.sinks
            .iter_mut()
            .map(|state| {
                let window = state.window.take(now);
                state.stats_row(window)
            })
            .collect()
    }

    /// Reads one sink's current statistics without resetting any sink's stats window.
    pub(crate) fn sink_stats(&self, sink: SinkId, now: Instant) -> Option<PresentStats> {
        let state = self.sinks.iter().find(|s| s.id == sink)?;
        Some(state.stats_row(state.window.peek(now)))
    }
}
