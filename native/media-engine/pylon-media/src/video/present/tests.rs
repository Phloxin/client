// Deterministic simulation tests for the timing core (clock driven by the test, no real sleeps)
// and threaded integration tests for `Presenter` using empty test surfaces (no GPU).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use super::{
    Follow, FrameOutput, INPUT_QUEUE, MAX_QUEUED, PictureSender, PresentedFrame, Presenter, SyncInputs,
    core::{ClockSource, Core, DISPLAY_ALLOWANCE, FrameMeta, Handout, OPUS_DECODE_DELAY, STALE_PLAYED},
    next_frame_id,
};
use crate::{
    Played, PlayedClocks, SenderReport, SenderReports, SinkId,
    video::decode::{ColorDescription, DecodedFrame, HOST_SURFACES, PRESENT_SURFACES, Rect, SINK_SURFACES, Surface},
};

/// Simple deterministic pseudo-random generator (xorshift64) for reproducible jitter tests.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform in `[0.0, 1.0)`.
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

/// One simulated audio stream in `SimClocks`: models `PlayoutStream`'s 40 ms floor (for stream
/// audio) or 20 ms floor (for voice), smooth hold stretching (+80 ms in ~500 ms, 1 s cap),
/// 10 ms pulls, 48 kHz RTP timestamps, output lead, DTX silence, and stopped-output staleness.
struct SimAudio {
    sink: SinkId,
    is_mic: bool,
    natural_delay_ms: f64,
    current_delay_ms: f64,
    hold_ms: f64,
    network_ms: f64,
    output_lead_ms: f64,
    /// Sender clock rate multiplier relative to local monotonic clock (1.0 = exact, 1.0003 = +300 ppm).
    clock_scale: f64,
    /// Audio RTP timestamp corresponding to `capture_origin`.
    rtp_origin: u32,
    capture_origin: SystemTime,
    /// Extra offset added to `SenderReport.ntp_time` (for simulating bad/jumped reports).
    sr_jump_ms: f64,
    /// Whether the audio stream has started pulling yet (holds before first pull are lost).
    started: bool,
    /// Whether the audio stream is in DTX silence (`played` returns `None`).
    silent: bool,
    /// Whether the output device has stopped (leaves the last `Played` frozen in place).
    stopped: bool,
    last_played: Option<Played>,
    last_pull_ms: f64,
    hold_calls: usize,
}

impl SimAudio {
    fn stream_audio(sink: SinkId, capture_origin: SystemTime) -> Self {
        SimAudio {
            sink,
            is_mic: false,
            natural_delay_ms: 40.0,
            current_delay_ms: 40.0,
            hold_ms: 0.0,
            network_ms: 20.0,
            output_lead_ms: 15.0,
            clock_scale: 1.0,
            rtp_origin: 100_000,
            capture_origin,
            sr_jump_ms: 0.0,
            started: true,
            silent: false,
            stopped: false,
            last_played: None,
            last_pull_ms: 0.0,
            hold_calls: 0,
        }
    }

    fn microphone(sink: SinkId, capture_origin: SystemTime) -> Self {
        SimAudio { is_mic: true, natural_delay_ms: 25.0, current_delay_ms: 25.0, ..Self::stream_audio(sink, capture_origin) }
    }

    /// Advances the simulated audio stream to `now_ms` on the local clock (epoch + `now_ms`).
    fn step_to(&mut self, epoch: Instant, now_ms: f64) {
        if !self.started || self.stopped {
            return;
        }
        let dt_ms = (now_ms - self.last_pull_ms).max(0.0);
        self.last_pull_ms = now_ms;
        // Target delay: stream audio never goes under its natural floor (40 ms), hold capped at 1 s;
        // a microphone ignores holds.
        let effective_hold = if self.is_mic { 0.0 } else { self.hold_ms.clamp(0.0, 1_000.0) };
        let target = self.natural_delay_ms.max(effective_hold);
        if self.current_delay_ms < target {
            // `PlayoutStream` expands at up to ~160 ms/s (+80 ms in ~500 ms).
            self.current_delay_ms = (self.current_delay_ms + dt_ms * 0.16).min(target);
        } else if self.current_delay_ms > target {
            // Accelerates down gently (~120 ms/s).
            self.current_delay_ms = (self.current_delay_ms - dt_ms * 0.12).max(target);
        }
        if self.silent {
            self.last_played = None;
            return;
        }
        // At `now_ms`, the pull's first sample plays at `now_ms + output_lead_ms`. That sample was
        // captured `network_ms + current_delay_ms` before `now_ms` (in sender time).
        // Because `PlayoutStream` timestamps the decoded packet before Opus's 6.5 ms lookahead, the
        // packet's RTP timestamp represents `heard_capture + 6.5 ms`.
        let sender_ms = (now_ms - self.network_ms - self.current_delay_ms) * self.clock_scale;
        let ticks = (sender_ms * 48.0).round() as i64;
        let rtp_time = self.rtp_origin.wrapping_add(ticks as u32);
        let plays_at = epoch + Duration::from_secs_f64((now_ms + self.output_lead_ms).max(0.0) / 1000.0);
        self.last_played = Some(Played {
            rtp_time,
            plays_at,
            delay: Duration::from_micros((self.current_delay_ms * 1000.0).round() as u64),
        });
    }

    /// The stream left the mixer and came back: its place there is new, so a hold asked for before
    /// is not its own, and its delay starts at its floor.
    fn restart(&mut self) {
        self.hold_ms = 0.0;
        self.current_delay_ms = self.natural_delay_ms;
        self.last_played = None;
    }

    /// The exact local monotonic time (ms from `epoch`) when capture instant `capture_ms` (sender
    /// ms from `capture_origin`) is ACTUALLY heard at the speaker (Opus's 6.5 ms decode delay and
    /// output lead included).
    fn heard_local_ms(&self, capture_ms: f64) -> f64 {
        let packet_capture_ms = capture_ms + OPUS_DECODE_DELAY.as_secs_f64() * 1000.0;
        packet_capture_ms / self.clock_scale + self.network_ms + self.current_delay_ms + self.output_lead_ms
    }

    fn report(&self, epoch: Instant, now_ms: f64) -> SenderReport {
        // Sender report reflects the sender's wall clock (plus any injected jump) at `now_ms`.
        let sender_ms = now_ms * self.clock_scale;
        let ticks = (sender_ms * 48.0).round() as i64;
        let ntp_ms = sender_ms + self.sr_jump_ms;
        let ntp_time = shift_ms(self.capture_origin, ntp_ms);
        SenderReport {
            rtp_time: self.rtp_origin.wrapping_add(ticks as u32),
            ntp_time,
            clock_rate: 48_000,
            received: epoch + Duration::from_secs_f64(now_ms.max(0.0) / 1000.0),
        }
    }
}

fn shift_ms(base: SystemTime, ms: f64) -> SystemTime {
    if ms >= 0.0 {
        base + Duration::from_micros((ms * 1000.0).round() as u64)
    } else {
        base - Duration::from_micros((-ms * 1000.0).round() as u64)
    }
}

/// Deterministic `ClockSource` holding simulated audio streams and optional static reports.
struct SimClocks {
    epoch: Instant,
    now_ms: f64,
    audio: BTreeMap<SinkId, SimAudio>,
    extra_reports: HashMap<SinkId, SenderReport>,
}

impl SimClocks {
    fn new(epoch: Instant) -> Self {
        SimClocks { epoch, now_ms: 0.0, audio: BTreeMap::new(), extra_reports: HashMap::new() }
    }

    fn add_audio(&mut self, stream: SimAudio) {
        self.audio.insert(stream.sink, stream);
    }

    fn advance(&mut self, now_ms: f64) {
        self.now_ms = now_ms;
        for stream in self.audio.values_mut() {
            stream.step_to(self.epoch, now_ms);
        }
    }
}

impl ClockSource for SimClocks {
    fn played(&self, sink: SinkId) -> Option<Played> {
        self.audio.get(&sink).and_then(|s| s.last_played)
    }

    fn report(&self, sink: SinkId) -> Option<SenderReport> {
        if let Some(sr) = self.extra_reports.get(&sink) {
            return Some(*sr);
        }
        self.audio.get(&sink).filter(|s| s.started).map(|s| s.report(self.epoch, self.now_ms))
    }

    fn hold(&mut self, sink: SinkId, delay: Duration) {
        if let Some(stream) = self.audio.get_mut(&sink) {
            stream.hold_calls += 1;
            // Matches `PlayedClocks::hold`: a hold written before the audio stream's first pull is
            // lost, and a microphone ignores holds.
            if stream.started && !stream.is_mic {
                stream.hold_ms = delay.as_secs_f64() * 1000.0;
            }
        }
    }
}

/// One simulated video frame scheduled to arrive at the presenter.
struct SimFrame {
    id: u64,
    capture_ms: f64,
    arrival_ms: f64,
    decoded_ms: f64,
    decode_ms: f64,
    key: bool,
    rtp_time: u32,
    capture_time: Option<SystemTime>,
    width: u32,
    height: u32,
}

impl SimFrame {
    fn meta(&self, epoch: Instant) -> FrameMeta {
        FrameMeta {
            key: self.key,
            rtp_time: self.rtp_time,
            capture_time: self.capture_time,
            arrival: at_ms(epoch, self.arrival_ms),
            decoded: at_ms(epoch, self.decoded_ms),
            decode_time: at_ms(epoch, self.decode_ms) - epoch,
            width: self.width,
            height: self.height,
        }
    }
}

/// The instant `ms` after `epoch`, in whole microseconds, as the core counts time.
fn at_ms(epoch: Instant, ms: f64) -> Instant {
    epoch + Duration::from_micros((ms.max(0.0) * 1000.0).round() as u64)
}

fn ms_from(epoch: Instant, at: Instant) -> f64 {
    at.saturating_duration_since(epoch).as_micros() as f64 / 1000.0
}

/// Runs `Core` as the presenter's thread does, on a simulated clock that starts where `clocks` is:
/// it moves only to the next picture that comes (`arrivals`, each at its `decoded`, or with the one
/// before it when that came later), to the next deadline the core names, or to the next of the
/// `scripted_ms`, and ends at `until_ms`. The core is polled when a picture came and at its own
/// deadlines, never otherwise, so a wake-up it does not ask for does not happen.
///
/// `on_stop` runs at every one of these moments before the core acts: it plays the test's events at
/// their scripted moments and looks at what the moments before left behind. `on_handout` takes every
/// picture handed out, with the clocks as they are then.
fn run_core<P>(
    core: &mut Core<P>,
    clocks: &mut SimClocks,
    arrivals: impl IntoIterator<Item = (SinkId, FrameMeta, P)>,
    scripted_ms: &[f64],
    until_ms: f64,
    mut on_stop: impl FnMut(f64, &mut Core<P>, &mut SimClocks),
    mut on_handout: impl FnMut(Handout<P>, &SimClocks),
) {
    let epoch = clocks.epoch;
    let until = at_ms(epoch, until_ms);
    let mut arrivals = arrivals.into_iter().peekable();
    let mut scripted: Vec<Instant> = scripted_ms.iter().map(|ms| at_ms(epoch, *ms)).chain([until]).collect();
    scripted.sort();
    let mut scripted = scripted.into_iter().peekable();
    let mut out: Vec<Handout<P>> = Vec::new();
    let mut now = at_ms(epoch, clocks.now_ms);
    loop {
        let next = [arrivals.peek().map(|(_, meta, _)| meta.decoded), core.next_deadline(), scripted.peek().copied()];
        let Some(next) = next.into_iter().flatten().min().map(|next| next.max(now)).filter(|next| *next <= until) else {
            return;
        };
        now = next;
        let now_ms = ms_from(epoch, now);
        clocks.advance(now_ms);
        while scripted.next_if(|at| *at <= now).is_some() {}
        on_stop(now_ms, core, clocks);
        let mut came = false;
        while let Some((sink, meta, payload)) = arrivals.next_if(|(_, meta, _)| meta.decoded <= now) {
            core.push(sink, meta, payload, clocks, now, &mut out);
            came = true;
        }
        if came || core.next_deadline().is_some_and(|due| due <= now) {
            core.poll(clocks, now, &mut out);
            let due = core.next_deadline();
            assert!(due.is_none_or(|due| due > now), "at {now_ms} ms, just polled, the core names that moment or an earlier one again: its thread would spin");
        }
        for handout in out.drain(..) {
            on_handout(handout, clocks);
        }
    }
}

/// `run_core` for one sink's `frames`: every `(frame_id, capture_ms, presented_local_ms)` handed out.
fn drive(
    core: &mut Core<u64>,
    clocks: &mut SimClocks,
    sink: SinkId,
    frames: &[SimFrame],
    until_ms: f64,
    scripted_ms: &[f64],
    on_stop: impl FnMut(f64, &mut Core<u64>, &mut SimClocks),
) -> Vec<(u64, f64, f64)> {
    let epoch = clocks.epoch;
    let captured: HashMap<u64, f64> = frames.iter().map(|f| (f.id, f.capture_ms)).collect();
    let mut presented = Vec::new();
    let arrivals = frames.iter().map(|f| (sink, f.meta(epoch), f.id));
    run_core(core, clocks, arrivals, scripted_ms, until_ms, on_stop, |handout, _| {
        presented.push((handout.payload, captured[&handout.payload], ms_from(epoch, handout.presentation)));
    });
    presented
}

/// `run_core` for one sink's `frames`: when each was handed out, in ms, and how much later than the
/// sound `audio` is heard for its capture instant, as the sound's delay is at that moment.
#[allow(clippy::too_many_arguments)]
fn drive_against_sound(
    core: &mut Core<u64>,
    clocks: &mut SimClocks,
    sink: SinkId,
    audio: SinkId,
    frames: &[SimFrame],
    until_ms: f64,
    scripted_ms: &[f64],
    on_stop: impl FnMut(f64, &mut Core<u64>, &mut SimClocks),
) -> Vec<(f64, f64)> {
    let epoch = clocks.epoch;
    let captured: HashMap<u64, f64> = frames.iter().map(|f| (f.id, f.capture_ms)).collect();
    let mut offsets = Vec::new();
    let arrivals = frames.iter().map(|f| (sink, f.meta(epoch), f.id));
    run_core(core, clocks, arrivals, scripted_ms, until_ms, on_stop, |handout, clocks| {
        let at = ms_from(epoch, handout.presentation);
        offsets.push((at, at - clocks.audio[&audio].heard_local_ms(captured[&handout.payload])));
    });
    offsets
}

/// The moments from `from_ms` to `to_ms`, `step_ms` apart, both ends included.
fn every(step_ms: f64, from_ms: f64, to_ms: f64) -> Vec<f64> {
    (0..).map(|n| from_ms + step_ms * f64::from(n)).take_while(|at| *at <= to_ms).collect()
}

struct FrameSpec {
    count: usize,
    fps: f64,
    start_ms: f64,
    network_ms: f64,
    decode_ms: f64,
    clock_scale: f64,
    rtp_origin: u32,
    capture_origin: SystemTime,
}

fn make_frames(spec: FrameSpec, mut extra_jitter: impl FnMut(usize) -> f64) -> Vec<SimFrame> {
    let interval = 1000.0 / spec.fps;
    (0..spec.count)
        .map(|i| {
            let capture_ms = spec.start_ms + i as f64 * interval;
            let local_capture_ms = capture_ms / spec.clock_scale;
            let jitter = extra_jitter(i);
            let arrival_ms = local_capture_ms + spec.network_ms + jitter;
            let decoded_ms = arrival_ms + spec.decode_ms;
            let rtp_time = spec.rtp_origin.wrapping_add((capture_ms * 90.0).round() as i64 as u32);
            SimFrame {
                id: i as u64,
                capture_ms,
                arrival_ms,
                decoded_ms,
                decode_ms: spec.decode_ms,
                key: i == 0,
                rtp_time,
                capture_time: Some(shift_ms(spec.capture_origin, capture_ms)),
                width: 1920,
                height: 1080,
            }
        })
        .collect()
}

fn steady_spec(count: usize, fps: f64, start_ms: f64, decode_ms: f64, origin: SystemTime) -> FrameSpec {
    FrameSpec { count, fps, start_ms, network_ms: 20.0, decode_ms, clock_scale: 1.0, rtp_origin: 0, capture_origin: origin }
}

fn percentile(mut values: Vec<f64>, p: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let idx = ((values.len() as f64 * p).ceil() as usize).clamp(1, values.len()) - 1;
    values[idx]
}

// ---- Timing core simulation tests ------------------------------------------------------------

#[test]
fn steady_stream_on_own_timing_presents_every_picture_evenly_with_zero_drops() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(1);
    core.add_sink(sink, Follow::Own, epoch);

    let frames = make_frames(FrameSpec { rtp_origin: 50_000, ..steady_spec(300, 60.0, 0.0, 3.0, origin) }, |_| 0.0);
    let presented = drive(&mut core, &mut clocks, sink, &frames, 5_200.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(5_200));

    assert_eq!(presented.len(), 300);
    assert_eq!(stats[0].frames_presented, 300);
    assert_eq!(stats[0].frames_dropped_late, 0);
    assert_eq!(stats[0].sync_offset_ms, None);
    assert_eq!((stats[0].width, stats[0].height), (Some(1920), Some(1080)));
    assert!(stats[0].jitter_ms < 0.5, "jitter_ms={}", stats[0].jitter_ms);
    assert!(stats[0].buffer_delay_ms.unwrap() < 2.0, "buffer_delay_ms={:?}", stats[0].buffer_delay_ms);
    for w in presented.windows(2) {
        let gap = w[1].2 - w[0].2;
        assert!((gap - 16.667).abs() < 0.5, "uneven interval {gap:.3} ms");
    }
}

#[test]
fn jittery_stream_on_own_timing_sizes_its_buffer_to_absorb_network_jitter() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(2);
    core.add_sink(sink, Follow::Own, epoch);

    let mut rng = Rng(0x5eed_cafe_1234_5678);
    let frames = make_frames(FrameSpec { rtp_origin: 10_000, ..steady_spec(600, 60.0, 0.0, 3.0, origin) }, |_| rng.unit() * 30.0);
    let presented = drive(&mut core, &mut clocks, sink, &frames, 10_500.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(10_500));

    // After the first second of warmup, jitter buffer absorbs the 30 ms uniform jitter.
    assert!(stats[0].jitter_ms >= 24.0 && stats[0].jitter_ms <= 32.0, "jitter_ms={}", stats[0].jitter_ms);
    let buf = stats[0].buffer_delay_ms.unwrap();
    assert!((10.0..=40.0).contains(&buf), "buffer_delay_ms={buf}");
    // Almost every picture is presented cleanly without drops.
    assert!(stats[0].frames_dropped_late <= 15, "late drops={}", stats[0].frames_dropped_late);
    assert!(presented.len() >= 585, "presented={}", presented.len());
}

#[test]
fn late_burst_after_repair_drops_superseded_pictures_and_recovers_cleanly() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(3);
    core.add_sink(sink, Follow::Own, epoch);

    // 180 frames at 60 fps: frames 60..66 are held back by a 110 ms repair and arrive together.
    let mut frames = make_frames(steady_spec(180, 60.0, 0.0, 3.0, origin), |_| 0.0);
    let burst_arrival = frames[60].arrival_ms + 110.0;
    for (k, f) in frames[60..66].iter_mut().enumerate() {
        f.arrival_ms = burst_arrival;
        f.decoded_ms = burst_arrival + 2.0 + k as f64 * 0.2;
    }
    let presented = drive(&mut core, &mut clocks, sink, &frames, 3_300.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(3_300));

    // Superseded pictures in the late burst were dropped; pictures after the burst run smoothly.
    assert!(stats[0].frames_dropped_late >= 4, "expected late drops in burst, got {}", stats[0].frames_dropped_late);
    assert_eq!(stats[0].frames_presented + stats[0].frames_dropped_late, 180);
    // Frames 100..180 all presented cleanly with zero drops; as the residual jitter delay drains
    // smoothly back to zero, intervals stay smooth (no freeze or burst), and the settled tail
    // returns to exact 16.67 ms pacing.
    let tail: Vec<_> = presented.iter().filter(|(id, _, _)| *id >= 100).collect();
    assert_eq!(tail.len(), 80);
    for w in tail.windows(2) {
        let gap = w[1].2 - w[0].2;
        assert!((13.0..=20.0).contains(&gap), "recovery tail gap {gap:.3} ms");
    }
    let settled: Vec<_> = presented.iter().filter(|(id, _, _)| *id >= 150).collect();
    for w in settled.windows(2) {
        let gap = w[1].2 - w[0].2;
        assert!((gap - 16.667).abs() < 0.5, "settled tail gap {gap:.3} ms");
    }
}

#[test]
fn paused_sink_shows_key_picture_after_gap_at_once() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(4);
    core.add_sink(sink, Follow::Own, epoch);

    // 1 s of jittery stream (builds ~30 ms own buffer), then a 2 s pause, then a key frame.
    let mut rng = Rng(0x1234_5678);
    let mut frames = make_frames(steady_spec(60, 60.0, 0.0, 3.0, origin), |_| rng.unit() * 30.0);
    let mut resumed = make_frames(steady_spec(60, 60.0, 3_000.0, 3.0, origin), |_| 0.0);
    for (idx, f) in resumed.iter_mut().enumerate() {
        f.id = 60 + idx as u64;
        f.key = idx == 0;
    }
    frames.extend(resumed);

    let presented = drive(&mut core, &mut clocks, sink, &frames, 4_200.0, &[], |_, _, _| {});
    let key_frame = presented.iter().find(|(id, _, _)| *id == 60).expect("key frame presented");
    let wait_after_decode = key_frame.2 - frames[60].decoded_ms;
    assert!(wait_after_decode < 1.0, "key picture after gap waited {wait_after_decode:.2} ms");
}

#[test]
fn share_locks_from_the_first_picture_when_sound_is_later_than_video() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(10);
    let video_sink = SinkId(11);

    let mut clocks = SimClocks::new(epoch);
    // Sound: 20 ms network + 40 ms jitter floor + 15 ms lead + 6.5 ms Opus = 81.5 ms total.
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video: 20 ms network + 4 ms decode = 24 ms total (57.5 ms earlier than sound).
    let frames = make_frames(steady_spec(300, 60.0, 200.0, 4.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 5_500.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(5_500));

    assert_eq!(presented.len(), 300);
    assert_eq!(stats[0].frames_dropped_late, 0);
    // Every single picture, starting from picture 0, is locked to when the sound is heard.
    let audio = &clocks.audio[&audio_sink];
    let offsets: Vec<f64> = presented.iter().map(|(_, cap, pres)| pres - audio.heard_local_ms(*cap)).collect();
    let max_abs = offsets.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
    assert!(max_abs <= 2.0, "first-picture lock max offset {max_abs:.2} ms (first={:.2})", offsets[0]);
    // Sound did not need to be held above its 40 ms natural floor.
    assert_eq!(audio.hold_ms, 0.0);
    assert!(stats[0].sync_offset_ms.unwrap().abs() <= 2.0, "stats offset={:?}", stats[0].sync_offset_ms);
}

#[test]
fn share_holds_sound_to_a_slower_picture_and_locks_within_30_ms_within_two_seconds() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(20);
    let video_sink = SinkId(21);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video is 80 ms slower than audio's natural 40 ms buffer (network 20 + decode 120 = 140 ms
    // against audio's 81.5 ms -> audio needs ~98.5 ms delay, +58.5 ms hold above 40 ms).
    // Even heavier: decode = 140 ms (total 160 ms -> audio needs ~118.5 ms, +78.5 ms hold).
    let frames = make_frames(steady_spec(600, 60.0, 200.0, 140.0, origin), |_| 0.0);
    let first_video_ms = frames[0].decoded_ms;
    // Each picture's offset from the sound at the very moment it was handed out, while the sound was
    // stretching and at rest.
    let heard_at_presentation: Vec<(f64, f64)> =
        drive_against_sound(&mut core, &mut clocks, video_sink, audio_sink, &frames, 10_500.0, &[], |_, _, _| {})
            .into_iter()
            .map(|(at, offset)| (at - first_video_ms, offset))
            .collect();

    assert_eq!(heard_at_presentation.len(), 600);
    // Find when sync permanently enters ±30 ms after the first picture.
    let settle_ms = heard_at_presentation
        .iter()
        .enumerate()
        .find(|(idx, _)| heard_at_presentation[*idx..].iter().all(|(_, off)| off.abs() <= 30.0))
        .map(|(_, (t, _))| *t)
        .expect("share never settled within 30 ms");
    let at_rest: Vec<f64> = heard_at_presentation
        .iter()
        .filter(|(t, _)| *t >= 2_000.0)
        .map(|(_, off)| off.abs())
        .collect();
    let max_rest = at_rest.iter().copied().fold(0.0_f64, f64::max);
    let p95_rest = percentile(at_rest, 0.95);
    eprintln!("share_slow_video: settle={settle_ms:.1} ms, rest max={max_rest:.2} ms, rest p95={p95_rest:.2} ms");
    assert!(settle_ms < 2_000.0, "took {settle_ms:.1} ms to settle within 30 ms");
    assert!(max_rest <= 5.0, "at rest offset reached {max_rest:.2} ms");
}

#[test]
fn share_locks_whether_sound_or_picture_arrives_first_and_rewrites_lost_holds() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(30);
    let video_sink = SinkId(31);

    // Picture starts at t = 0 ms; audio does not start pulling until t = 1500 ms.
    let mut clocks = SimClocks::new(epoch);
    let mut audio = SimAudio::stream_audio(audio_sink, origin);
    audio.started = false;
    clocks.add_audio(audio);
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video slower than audio (130 ms decode) so it needs a hold once audio starts.
    let frames = make_frames(steady_spec(420, 60.0, 0.0, 130.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 7_500.0, &[1_500.0], |now_ms, _, clocks| {
        if now_ms >= 1_500.0 {
            let a = clocks.audio.get_mut(&audio_sink).unwrap();
            if !a.started {
                a.started = true;
                a.last_pull_ms = now_ms;
            }
        }
    });

    assert_eq!(presented.len(), 420);
    let audio = &clocks.audio[&audio_sink];
    assert!(audio.hold_ms > 90.0, "hold was not re-written after audio started: {}", audio.hold_ms);
    // At rest (from 3.5 s on, 2 s after audio started), locked well within 30 ms.
    let rest: Vec<f64> = presented
        .iter()
        .filter(|(_, _, p)| *p >= 3_500.0)
        .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
        .collect();
    let max_rest = rest.iter().copied().fold(0.0_f64, f64::max);
    assert!(max_rest <= 5.0, "picture-first rest max offset {max_rest:.2} ms");

    // Sound first: audio runs for 1.5 s before the first picture arrives, and locks within 2 s.
    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    let frames = make_frames(steady_spec(240, 60.0, 1_500.0, 130.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 6_000.0, &[], |_, _, _| {});
    assert_eq!(presented.len(), 240);
    let audio = &clocks.audio[&audio_sink];
    let rest_sound_first: Vec<f64> = presented
        .iter()
        .filter(|(_, _, p)| *p >= 3_500.0)
        .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
        .collect();
    let max_sound_first = rest_sound_first.iter().copied().fold(0.0_f64, f64::max);
    assert!(max_sound_first <= 5.0, "sound-first rest max offset {max_sound_first:.2} ms");
}

#[test]
fn frozen_share_keeps_its_audio_hold_and_resumes_in_sync() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(40);
    let video_sink = SinkId(41);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // 2 s of motion, 5 s of frozen screen (no video frames), then 2 s of motion again.
    let mut frames = make_frames(steady_spec(120, 60.0, 200.0, 130.0, origin), |_| 0.0);
    let mut after = make_frames(steady_spec(120, 60.0, 7_200.0, 130.0, origin), |_| 0.0);
    for (idx, f) in after.iter_mut().enumerate() {
        f.id = 120 + idx as u64;
        f.key = idx == 0;
    }
    frames.extend(after);

    let mut hold_during_freeze = Vec::new();
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 9_600.0, &every(500.0, 3_000.0, 7_000.0), |now_ms, _, clocks| {
        if (3_000.0..=7_000.0).contains(&now_ms) && now_ms % 500.0 == 0.0 {
            hold_during_freeze.push(clocks.audio[&audio_sink].hold_ms);
        }
    });

    assert_eq!(presented.len(), 240);
    // Hold stayed steady throughout the 5 s freeze.
    assert!(hold_during_freeze.iter().all(|&h| h >= 95.0), "hold dropped during freeze: {hold_during_freeze:?}");
    let audio = &clocks.audio[&audio_sink];
    let after_offsets: Vec<f64> = presented
        .iter()
        .filter(|(id, _, _)| *id >= 120)
        .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
        .collect();
    let max_after = after_offsets.iter().copied().fold(0.0_f64, f64::max);
    assert!(max_after <= 5.0, "resumed frozen share max offset {max_after:.2} ms");
}

#[test]
fn the_sound_of_a_frozen_share_that_starts_again_is_held_again_within_100_ms_though_no_picture_comes() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(45);
    let video_sink = SinkId(46);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // 2 s of motion that needs its sound held, then a still screen: no picture comes any more, and
    // nothing but the presenter's own wake-ups can hold the sound again once it started again.
    let frames = make_frames(steady_spec(120, 60.0, 200.0, 130.0, origin), |_| 0.0);
    let mut hold_before = 0.0;
    let mut holds_after = Vec::new();
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 7_000.0, &[4_000.0, 4_101.0], |now_ms, _, clocks| {
        let audio = clocks.audio.get_mut(&audio_sink).unwrap();
        if now_ms == 4_000.0 {
            hold_before = audio.hold_ms;
            audio.restart();
        }
        if now_ms >= 4_101.0 {
            holds_after.push(audio.hold_ms);
        }
    });

    assert_eq!(presented.len(), 120);
    assert!(hold_before >= 95.0, "the sound was held {hold_before} ms before it started again");
    assert!(holds_after.iter().all(|hold| *hold == hold_before), "held {hold_before} ms before, {holds_after:?} from 101 ms after");
}

#[test]
fn removing_sound_from_a_share_releases_its_hold_and_continues_on_own_timing() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(50);
    let video_sink = SinkId(51);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    let frames = make_frames(steady_spec(300, 60.0, 200.0, 130.0, origin), |_| 0.0);
    let mut hold_before = 0.0;
    let mut hold_after = -1.0;
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 5_500.0, &[2_500.0], |now_ms, core, clocks| {
        if now_ms == 2_500.0 {
            hold_before = clocks.audio[&audio_sink].hold_ms;
            core.set_follow(video_sink, Follow::Own, clocks);
            hold_after = clocks.audio[&audio_sink].hold_ms;
        }
    });
    let stats = core.stats(epoch + Duration::from_millis(5_500));

    assert!(hold_before > 90.0, "hold_before={hold_before}");
    assert_eq!(hold_after, 0.0, "hold was not released on set_follow(Own)");
    assert_eq!(presented.len(), 300);
    assert_eq!(stats[0].frames_dropped_late, 0);
}

#[test]
fn stale_played_time_from_stopped_output_is_treated_as_playing_nothing() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(55);
    let video_sink = SinkId(56);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video faster than audio, so video waits ~57.5 ms for sound while output runs.
    let frames = make_frames(steady_spec(240, 60.0, 200.0, 4.0, origin), |_| 0.0);
    let mut stats_after_stop = None;
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 4_500.0, &[1_500.0, 2_000.0, 4_000.0], |now_ms, core, clocks| {
        if now_ms == 1_500.0 {
            // Stop output: `PlayedClocks` keeps its last value frozen.
            clocks.audio.get_mut(&audio_sink).unwrap().stopped = true;
        }
        if now_ms == 2_000.0 {
            // Reset stats window well after the 200 ms staleness cutoff.
            let _ = core.stats(epoch + Duration::from_millis(2_000));
        }
        if now_ms == 4_000.0 {
            stats_after_stop = Some(core.stats(epoch + Duration::from_millis(4_000)));
        }
    });

    assert_eq!(presented.len(), 240);
    let st = &stats_after_stop.unwrap()[0];
    assert_eq!(st.sync_offset_ms, None, "stale played time must not produce sync_offset_ms");
    // Pictures kept the delay they last had rather than jumping or freezing.
    let buf = st.buffer_delay_ms.unwrap();
    assert!((45.0..=70.0).contains(&buf), "kept delay buffer_delay_ms={buf:.2}");
    // Sanity check staleness threshold constant.
    assert_eq!(STALE_PLAYED, Duration::from_millis(200));
}

#[test]
fn webcam_follows_voice_without_ever_holding_voice_and_keeps_delay_in_silence() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mic_sink = SinkId(60);
    let cam_early = SinkId(61);
    let cam_late = SinkId(62);

    // Case 1: webcam arrives earlier than voice -> waits for voice; silence keeps delay.
    {
        let mut clocks = SimClocks::new(epoch);
        let mut mic = SimAudio::microphone(mic_sink, origin);
        mic.natural_delay_ms = 50.0;
        mic.current_delay_ms = 50.0;
        clocks.add_audio(mic);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_early, Follow::Voice { mic: mic_sink }, epoch);

        // Voice heard at 20 + 50 + 15 + 6.5 = 91.5 ms; webcam ready at 20 + 10 = 30 ms.
        let frames = make_frames(steady_spec(240, 30.0, 200.0, 10.0, origin), |_| 0.0);
        let presented = drive(&mut core, &mut clocks, cam_early, &frames, 8_500.0, &[3_000.0, 5_500.0], |now_ms, _, clocks| {
            // Voice silent from 3 s to 5.5 s (DTX).
            clocks.audio.get_mut(&mic_sink).unwrap().silent = (3_000.0..5_500.0).contains(&now_ms);
        });

        let mic = &clocks.audio[&mic_sink];
        assert_eq!(mic.hold_calls, 0, "voice must never be held");
        assert_eq!(mic.current_delay_ms, 50.0, "voice delay must be unchanged");
        assert_eq!(presented.len(), 240);
        let allowance_ms = DISPLAY_ALLOWANCE.as_secs_f64() * 1000.0;
        // While talking and while silent, pictures keep matching the 91.5 ms total delay on screen
        // (hand-out leads voice by `DISPLAY_ALLOWANCE`, no jump in silence, within ±5 ms).
        let max_err = presented
            .iter()
            .map(|(_, cap, p)| ((p + allowance_ms) - mic.heard_local_ms(*cap)).abs())
            .fold(0.0_f64, f64::max);
        eprintln!("webcam_early_plus_dtx: max_err={max_err:.2} ms, hold_calls={}", mic.hold_calls);
        assert!(max_err <= 5.0, "webcam early/silence max error {max_err:.2} ms");
    }

    // Case 2: webcam slower than voice -> shown as soon as decoded, voice never held, within 60 ms.
    {
        let mut clocks = SimClocks::new(epoch);
        let mic = SimAudio::microphone(mic_sink, origin); // 20 + 25 + 15 + 6.5 = 66.5 ms
        clocks.add_audio(mic);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_late, Follow::Voice { mic: mic_sink }, epoch);

        // Webcam ready at 20 + 52 = 72 ms -> estimated screen time 105 ms (38.5 ms behind voice,
        // well within the 60 ms bar).
        let frames = make_frames(steady_spec(150, 30.0, 200.0, 52.0, origin), |_| 0.0);
        let presented = drive(&mut core, &mut clocks, cam_late, &frames, 5_500.0, &[], |_, _, _| {});

        let allowance_ms = DISPLAY_ALLOWANCE.as_secs_f64() * 1000.0;
        let mic = &clocks.audio[&mic_sink];
        assert_eq!(mic.hold_calls, 0, "voice must never be held");
        assert_eq!(mic.current_delay_ms, 25.0, "voice delay must be unchanged");
        assert_eq!(presented.len(), 150);
        let max_lag = presented
            .iter()
            .map(|(_, cap, p)| ((p + allowance_ms) - mic.heard_local_ms(*cap)).abs())
            .fold(0.0_f64, f64::max);
        let max_extra_wait = presented
            .iter()
            .map(|(id, _, p)| p - frames[*id as usize].decoded_ms)
            .fold(0.0_f64, f64::max);
        eprintln!("webcam_late: max_lag={max_lag:.2} ms, max_extra_wait={max_extra_wait:.2} ms");
        assert!(max_extra_wait < 1.0, "late webcam waited {max_extra_wait:.2} ms after decode");
        assert!(max_lag <= 60.0, "webcam lag {max_lag:.2} ms exceeded 60 ms bar");
    }
}

#[test]
fn sender_clock_300_ppm_fast_or_slow_drifts_neither_own_timing_nor_share_sync() {
    for scale in [1.0003, 0.9997] {
        let epoch = Instant::now();
        let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let audio_sink = SinkId(70);
        let video_sink = SinkId(71);

        let mut clocks = SimClocks::new(epoch);
        let mut audio = SimAudio::stream_audio(audio_sink, origin);
        audio.clock_scale = scale;
        clocks.add_audio(audio);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

        // 30 seconds at 60 fps = 1800 frames (9 ms cumulative clock divergence over 30 s).
        let frames = make_frames(FrameSpec { clock_scale: scale, ..steady_spec(1800, 60.0, 200.0, 120.0, origin) }, |_| 0.0);
        let presented = drive(&mut core, &mut clocks, video_sink, &frames, 30_600.0, &[], |_, _, _| {});
        let stats = core.stats(epoch + Duration::from_millis(30_600));

        assert_eq!(presented.len(), 1800, "scale={scale}");
        assert_eq!(stats[0].frames_dropped_late, 0, "scale={scale}");
        let audio = &clocks.audio[&audio_sink];
        let rest_max = presented
            .iter()
            .filter(|(_, _, p)| *p >= 2_500.0)
            .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
            .fold(0.0_f64, f64::max);
        eprintln!("clock_drift scale={scale}: rest_max={rest_max:.2} ms, drops={}", stats[0].frames_dropped_late);
        assert!(rest_max <= 10.0, "scale={scale}: rest_max={rest_max:.2} ms");

        // Also check `Follow::Own`: 9 ms of cumulative 300 ppm drift over 30 s must not accumulate
        // in own-timing buffer delay or cause late drops.
        let own_sink = SinkId(72);
        let mut own_clocks = SimClocks::new(epoch);
        let mut own_core = Core::new(epoch, MAX_QUEUED);
        own_core.add_sink(own_sink, Follow::Own, epoch);
        let own_presented = drive(&mut own_core, &mut own_clocks, own_sink, &frames, 30_600.0, &[], |_, _, _| {});
        let own_stats = own_core.stats(epoch + Duration::from_millis(30_600));
        assert_eq!(own_presented.len(), 1800, "own scale={scale}");
        assert_eq!(own_stats[0].frames_dropped_late, 0, "own scale={scale}");
        let own_delay = own_stats[0].buffer_delay_ms.expect("own buffer_delay_ms");
        eprintln!("clock_drift own scale={scale}: buffer_delay={own_delay:.2} ms, jitter={:.2} ms", own_stats[0].jitter_ms);
        assert!(own_delay <= 3.0, "own scale={scale}: buffer_delay={own_delay:.2} ms drifted with 300 ppm clock");
        assert!(own_stats[0].jitter_ms <= 3.0, "own scale={scale}: jitter_ms={:.2} ms drifted with 300 ppm clock", own_stats[0].jitter_ms);
    }
}

#[test]
fn jumped_sender_reports_do_not_throw_delay_or_hold_far() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(80);
    let video_sink = SinkId(81);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video slower than audio (120 ms decode -> audio held ~98.5 ms).
    // At t = 3 s, audio SR jumps by +500 ms; at t = 4.5 s, audio SR jumps by -5000 ms;
    // at t = 6 s, video capture_time jumps by +800 ms.
    let mut frames = make_frames(steady_spec(480, 60.0, 200.0, 120.0, origin), |_| 0.0);
    for f in &mut frames {
        if f.capture_ms >= 6_000.0 {
            f.capture_time = Some(shift_ms(origin, f.capture_ms + 800.0));
        }
    }

    let mut max_hold_seen = 0.0_f64;
    let mut min_hold_after_settle = f64::MAX;
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 8_500.0, &[3_000.0, 4_500.0], |now_ms, _, clocks| {
        let a = clocks.audio.get_mut(&audio_sink).unwrap();
        if now_ms >= 4_500.0 {
            a.sr_jump_ms = -5_000.0;
        } else if now_ms >= 3_000.0 {
            a.sr_jump_ms = 500.0;
        }
        if now_ms >= 2_000.0 {
            max_hold_seen = max_hold_seen.max(a.hold_ms);
            min_hold_after_settle = min_hold_after_settle.min(a.hold_ms);
        }
    });

    assert_eq!(presented.len(), 480);
    let audio = &clocks.audio[&audio_sink];
    assert!(
        max_hold_seen <= 130.0 && min_hold_after_settle >= 80.0,
        "bad report threw hold: min={min_hold_after_settle:.1} max={max_hold_seen:.1}"
    );
    let rest_max = presented
        .iter()
        .filter(|(_, _, p)| *p >= 2_500.0)
        .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
        .fold(0.0_f64, f64::max);
    assert!(rest_max <= 10.0, "bad report threw sync offset to {rest_max:.2} ms");
}

#[test]
fn two_clock_sender_with_absurd_initial_report_skew_does_not_throw_hold_or_freeze_video() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(85);
    let video_sink = SinkId(86);

    let mut clocks = SimClocks::new(epoch);
    let mut audio = SimAudio::stream_audio(audio_sink, origin);
    // Audio SR is 5 seconds ahead of video's capture clock from the start.
    audio.sr_jump_ms = 5_000.0;
    clocks.add_audio(audio);
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    let frames = make_frames(steady_spec(180, 60.0, 200.0, 5.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 3_500.0, &[], |_, _, _| {});

    assert_eq!(presented.len(), 180);
    assert_eq!(clocks.audio[&audio_sink].hold_ms, 0.0, "absurd skew must not set a 1 s hold");
}

#[test]
fn jittery_share_stays_within_30_ms_of_sound_at_rest() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(88);
    let video_sink = SinkId(89);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // 60 fps share with 20 ms uniform jitter and 100 ms decode latency.
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let frames = make_frames(steady_spec(480, 60.0, 200.0, 100.0, origin), |_| rng.unit() * 20.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 8_600.0, &[], |_, _, _| {});

    let audio = &clocks.audio[&audio_sink];
    let rest: Vec<f64> = presented
        .iter()
        .filter(|(_, _, p)| *p >= 2_500.0)
        .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
        .collect();
    assert!(!rest.is_empty());
    let p95 = percentile(rest.clone(), 0.95);
    let max_rest = rest.iter().copied().fold(0.0_f64, f64::max);
    eprintln!("jittery_share: rest p95={p95:.2} ms, rest max={max_rest:.2} ms");
    assert!(p95 <= 15.0, "jittery share p95={p95:.2} ms");
    assert!(max_rest <= 30.0, "jittery share max={max_rest:.2} ms");
}

#[test]
fn rtp_wrap_around_on_both_90_khz_video_and_48_khz_audio_preserves_sync() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(90);
    let video_sink = SinkId(91);

    let mut clocks = SimClocks::new(epoch);
    let mut audio = SimAudio::stream_audio(audio_sink, origin);
    // Audio wraps 1 second into the stream.
    audio.rtp_origin = u32::MAX - 48_000;
    clocks.add_audio(audio);
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video wraps 1.5 seconds into the stream.
    let video_origin = u32::MAX - 135_000;
    let frames = make_frames(FrameSpec { rtp_origin: video_origin, ..steady_spec(300, 60.0, 200.0, 4.0, origin) }, |_| 0.0);
    // Confirm both wrapped across u32::MAX.
    assert!(frames.first().unwrap().rtp_time > frames.last().unwrap().rtp_time);

    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 5_500.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(5_500));

    assert_eq!(presented.len(), 300);
    assert_eq!(stats[0].frames_dropped_late, 0);
    let audio = &clocks.audio[&audio_sink];
    let max_err = presented
        .iter()
        .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
        .fold(0.0_f64, f64::max);
    assert!(max_err <= 2.0, "wrap-around max sync error {max_err:.2} ms");
}

#[test]
fn share_on_slow_output_hands_out_every_picture_within_30_ms_of_sound_without_drops() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(100);
    let video_sink = SinkId(101);

    // Output latency 200 ms above the usual 15 ms -> sound heard at 20 + 40 + 215 + 6.5 = 281.5 ms
    // while 60 fps video decodes at 20 + 4 = 24 ms (needs ~257.5 ms = 16 waiting pictures).
    let mut clocks = SimClocks::new(epoch);
    let mut audio = SimAudio::stream_audio(audio_sink, origin);
    audio.output_lead_ms += 200.0;
    clocks.add_audio(audio);

    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    let frames = make_frames(steady_spec(180, 60.0, 200.0, 4.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 3_800.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(3_800));

    assert_eq!(presented.len(), 180);
    assert_eq!(stats[0].frames_presented, 180);
    assert_eq!(stats[0].frames_dropped_late, 0);
    for (idx, (id, _, _)) in presented.iter().enumerate() {
        assert_eq!(*id, idx as u64, "out of order at {idx}");
    }
    let audio = &clocks.audio[&audio_sink];
    for &(id, cap, p) in &presented {
        let offset = p - audio.heard_local_ms(cap);
        assert!(
            offset.abs() <= 30.0,
            "frame {id} handed out {offset:.2} ms from its sound on a +200 ms output (limit ±30 ms)"
        );
    }
    let stats_offset = stats[0].sync_offset_ms.expect("sync_offset_ms reported");
    assert!(
        stats_offset.abs() <= 30.0,
        "stats sync_offset_ms {stats_offset:.2} ms exceeded ±30 ms on a +200 ms output"
    );
    assert_eq!(audio.hold_ms, 0.0, "sound did not need to be held");
}

#[test]
fn delay_longer_than_present_surfaces_at_60_fps_shows_every_picture_evenly() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(102);
    let video_sink = SinkId(103);

    // Sound delay of 550 ms exceeds the waiting bound (24 pictures at 60 fps = 400 ms): once the
    // waiting queue fills, each incoming picture must hand out the oldest waiting picture one by
    // one and evenly rather than dropping pictures or handing them out in a burst.
    let mut clocks = SimClocks::new(epoch);
    let mut audio = SimAudio::stream_audio(audio_sink, origin);
    audio.natural_delay_ms = 550.0;
    audio.current_delay_ms = 550.0;
    clocks.add_audio(audio);

    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    let frames = make_frames(steady_spec(180, 60.0, 200.0, 4.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 4_200.0, &[], |_, _, _| {});
    let stats = core.stats(epoch + Duration::from_millis(4_200));

    assert_eq!(presented.len(), 180);
    assert_eq!(stats[0].frames_presented, 180);
    assert_eq!(stats[0].frames_dropped_late, 0);
    for (idx, (id, _, _)) in presented.iter().enumerate() {
        assert_eq!(*id, idx as u64, "out of order at {idx}");
    }
    let period = 1000.0 / 60.0;
    for (idx, w) in presented[..presented.len() - MAX_QUEUED].windows(2).enumerate() {
        let dt = w[1].2 - w[0].2;
        assert!(
            (dt - period).abs() <= 2.0,
            "uneven interval under overflow at {idx}: {dt:.3} ms (expected ~{period:.3} ms)"
        );
    }
    let stats_offset = stats[0].sync_offset_ms.expect("sync_offset_ms reported");
    assert!(
        stats_offset < -100.0,
        "expected pictures handed out ahead of sound under overflow, got sync_offset_ms={stats_offset:.2} ms"
    );
}

// ---- Threaded `Presenter` integration tests (using `Surface::empty`, no GPU) -----------------

struct RecordedFrame {
    frame: u64,
    timestamp_us: u64,
    surface_id: u32,
}

struct RecordingOutput {
    presented: Arc<Mutex<Vec<RecordedFrame>>>,
    removed: Arc<Mutex<Vec<SinkId>>>,
    notify: Option<mpsc::Sender<PresentedFrame>>,
}

impl FrameOutput<DecodedFrame> for RecordingOutput {
    fn present(&mut self, frame: PresentedFrame) {
        self.presented.lock().unwrap().push(RecordedFrame {
            frame: frame.frame,
            timestamp_us: frame.timestamp_us,
            surface_id: frame.picture.surface.id(),
        });
        if let Some(tx) = &self.notify {
            let _ = tx.send(frame);
        }
        // Otherwise `frame` drops here, returning its surface lease immediately.
    }

    fn sink_removed(&mut self, sink: SinkId) {
        self.removed.lock().unwrap().push(sink);
    }
}

fn empty_picture(
    sink: SinkId,
    id: u32,
    key: bool,
    rtp_time: u32,
    capture_time: Option<SystemTime>,
    arrival: Instant,
    leases: Option<Arc<AtomicUsize>>,
) -> DecodedFrame {
    DecodedFrame {
        sink,
        surface: Surface::empty(id, 1920, 1088, leases),
        width: 1920,
        height: 1088,
        visible: Rect { x: 0, y: 0, width: 1920, height: 1080 },
        color: ColorDescription { primaries: 1, transfer: 1, matrix: 1, full_range: false },
        key,
        rtp_time,
        capture_time,
        arrival,
        decoded: arrival + Duration::from_millis(2),
        decode_time: Duration::from_millis(2),
    }
}

#[test]
fn presenter_moves_leases_honors_remove_sink_releases_holds_and_reports_stats() {
    let epoch = Instant::now();
    let clocks = PlayedClocks::new(4);
    let reports = SenderReports::default();
    let audio_sink = SinkId(1);
    let video_sink = SinkId(2);
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

    // Publish audio playing at `epoch + 50 ms` with 40 ms delay, and a matching audio SR.
    clocks.publish(0, audio_sink.0, Some(Played { rtp_time: 48_000, plays_at: epoch + Duration::from_millis(50), delay: Duration::from_millis(40) }));
    reports.set(audio_sink, SenderReport { rtp_time: 48_000, ntp_time: origin, clock_rate: 48_000, received: epoch });

    let presented = Arc::new(Mutex::new(Vec::new()));
    let removed = Arc::new(Mutex::new(Vec::new()));
    let output = RecordingOutput { presented: presented.clone(), removed: removed.clone(), notify: None };
    let presenter = Presenter::start(Box::new(output), SyncInputs { played: clocks.clone(), reports: reports.clone() }, epoch).unwrap();

    let tx = presenter.add_sink(video_sink, Follow::Sound { audio: audio_sink });
    let leases = Arc::new(AtomicUsize::new(0));

    // Send 1 picture that is 80 ms later than audio -> presenter writes a hold on `audio_sink`,
    // then 1 picture of the same stream 200 ms later (same 80 ms lag, due 200 ms in the future) so
    // it sits waiting in the presenter holding its lease while the audio hold stays active.
    let now = Instant::now();
    let cap_behind = origin - Duration::from_millis(80);
    tx.try_send(empty_picture(video_sink, 10, true, 90_000, Some(cap_behind), now, Some(leases.clone()))).unwrap();
    let cap_next = cap_behind + Duration::from_millis(200);
    tx.try_send(empty_picture(
        video_sink,
        11,
        false,
        90_000 + 18_000,
        Some(cap_next),
        now + Duration::from_millis(200),
        Some(leases.clone()),
    ))
    .unwrap();

    // Poll `stats()` until picture 10 is presented and picture 11 is waiting.
    let mut st = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        st = presenter.stats();
        if st.len() == 1 && st[0].frames_presented >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(st.len(), 1);
    assert_eq!(st[0].frames_presented, 1);
    assert_eq!((st[0].width, st[0].height), (Some(1920), Some(1080)));
    // Picture 11 is waiting, so 1 lease is out and a hold was set on audio.
    assert_eq!(leases.load(Ordering::Acquire), 1);
    assert!(clocks.held(0) > Duration::from_millis(40), "expected hold on audio, got {:?}", clocks.held(0));

    // Remove the sink: waiting picture 11 is dropped (lease returns to 0), audio hold is released,
    // output is notified, and sending on the removed sink's `PictureSender` gives `Disconnected`.
    presenter.remove_sink(video_sink);
    assert_eq!(leases.load(Ordering::Acquire), 0);
    assert_eq!(clocks.held(0), Duration::ZERO);
    assert_eq!(*removed.lock().unwrap(), vec![video_sink]);
    assert!(presenter.stats().is_empty());
    assert!(matches!(
        tx.try_send(empty_picture(video_sink, 12, false, 90_000 + 20_000, None, Instant::now(), None)),
        Err(mpsc::TrySendError::Disconnected(_))
    ));

    // A live sink's `PictureSender` also returns `Disconnected` once the presenter stops.
    let tx2 = presenter.add_sink(SinkId(3), Follow::Own);
    let _tx2_clone: PictureSender = tx2.clone();
    fn assert_clone_send<T: Clone + Send>() {}
    assert_clone_send::<PictureSender>();
    presenter.stop();
    assert!(matches!(
        tx2.try_send(empty_picture(SinkId(3), 13, true, 0, None, Instant::now(), None)),
        Err(mpsc::TrySendError::Disconnected(_))
    ));
}

#[test]
fn presenter_hands_out_a_scheduled_picture_within_2_ms_of_its_target_time() {
    let epoch = Instant::now();
    let clocks = PlayedClocks::new(4);
    let reports = SenderReports::default();
    let audio_sink = SinkId(10);
    let video_sink = SinkId(11);
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

    let (frame_tx, frame_rx) = mpsc::channel();
    let output = RecordingOutput { presented: Arc::new(Mutex::new(Vec::new())), removed: Arc::new(Mutex::new(Vec::new())), notify: Some(frame_tx) };
    let presenter = Presenter::start(Box::new(output), SyncInputs { played: clocks.clone(), reports: reports.clone() }, epoch).unwrap();
    let tx = presenter.add_sink(video_sink, Follow::Sound { audio: audio_sink });

    // Audio plays `origin - 6.5 ms` at `target_play`; picture captured at `origin - 6.5 ms` is due
    // at `target_play` (~60 ms from now).
    let now = Instant::now();
    let target_play = now + Duration::from_millis(60);
    clocks.publish(0, audio_sink.0, Some(Played { rtp_time: 48_000, plays_at: target_play, delay: Duration::from_millis(40) }));
    reports.set(audio_sink, SenderReport { rtp_time: 48_000, ntp_time: origin, clock_rate: 48_000, received: now });

    let pic_capture = origin - OPUS_DECODE_DELAY;
    tx.try_send(empty_picture(video_sink, 1, true, 90_000, Some(pic_capture), now, None)).unwrap();

    let got = frame_rx.recv_timeout(Duration::from_secs(1)).expect("picture presented");
    let received_at = Instant::now();
    let diff_ms = (got.presentation.saturating_duration_since(target_play).as_secs_f64()
        - target_play.saturating_duration_since(got.presentation).as_secs_f64())
    .abs()
        * 1000.0;
    let wall_diff_ms = (received_at.saturating_duration_since(target_play).as_secs_f64()
        - target_play.saturating_duration_since(received_at).as_secs_f64())
    .abs()
        * 1000.0;
    eprintln!("handout_precision: presentation_diff={diff_ms:.3} ms, wall_diff={wall_diff_ms:.3} ms");
    // Allow slight slack for shared build machines on wall_diff while checking presenter's own stamp.
    assert!(diff_ms <= 2.0, "handed out {diff_ms:.3} ms from target");

    presenter.stop();
}

#[test]
fn presenter_bounds_leases_to_present_surfaces_and_never_drops_on_overflow() {
    let epoch = Instant::now();
    let clocks = PlayedClocks::new(4);
    let reports = SenderReports::default();
    let audio_sink = SinkId(20);
    let video_sink = SinkId(21);
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

    let presented = Arc::new(Mutex::new(Vec::new()));
    let output = RecordingOutput { presented: presented.clone(), removed: Arc::new(Mutex::new(Vec::new())), notify: None };
    let presenter = Presenter::start(Box::new(output), SyncInputs { played: clocks.clone(), reports: reports.clone() }, epoch).unwrap();
    let tx = presenter.add_sink(video_sink, Follow::Sound { audio: audio_sink });

    // Audio plays 500 ms in the future (longer than `MAX_QUEUED` = 24 frames / 400 ms at 60 fps).
    let start = Instant::now();
    clocks.publish(0, audio_sink.0, Some(Played { rtp_time: 0, plays_at: start + Duration::from_millis(500), delay: Duration::from_millis(500) }));
    reports.set(audio_sink, SenderReport { rtp_time: 0, ntp_time: origin, clock_rate: 48_000, received: start });

    let leases = Arc::new(AtomicUsize::new(0));
    let mut peak_leases = 0usize;
    let total = 36u32;
    for i in 0..total {
        let at = start + Duration::from_micros(u64::from(i) * 16_667);
        let cap = origin + Duration::from_micros(u64::from(i) * 16_667);
        let mut pic = empty_picture(video_sink, i, i == 0, i * 1_500, Some(cap), at, Some(leases.clone()));
        let send_deadline = Instant::now() + Duration::from_millis(100);
        loop {
            match tx.try_send(pic) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(returned)) => {
                    assert!(Instant::now() < send_deadline, "picture {i} stuck full");
                    pic = returned;
                    std::thread::sleep(Duration::from_micros(200));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => panic!("disconnected at {i}"),
            }
        }
        // Let the presenter thread ingest each frame so leases reflect presenter-held surfaces.
        let wait_until = Instant::now() + Duration::from_millis(20);
        while leases.load(Ordering::Acquire) > PRESENT_SURFACES && Instant::now() < wait_until {
            std::thread::sleep(Duration::from_millis(1));
        }
        peak_leases = peak_leases.max(leases.load(Ordering::Acquire));
    }
    assert!(peak_leases <= PRESENT_SURFACES, "peak leases {peak_leases} > PRESENT_SURFACES ({PRESENT_SURFACES})");
    assert_eq!(HOST_SURFACES, 4);
    assert_eq!(PRESENT_SURFACES, 26);
    assert_eq!(SINK_SURFACES, 30);
    assert_eq!(MAX_QUEUED, 24);
    assert_eq!(INPUT_QUEUE + MAX_QUEUED, PRESENT_SURFACES);

    // Wait for the oldest pictures evicted on overflow to have been presented; none dropped.
    let st = presenter.stats();
    assert_eq!(st[0].frames_dropped_late, 0);
    assert!(st[0].frames_presented >= u64::from(total) - MAX_QUEUED as u64, "presented={}", st[0].frames_presented);

    // Check strictly increasing frame ids and timestamps.
    let list = presented.lock().unwrap();
    for w in list.windows(2) {
        assert!(w[1].frame > w[0].frame, "frame ids must increase");
        assert!(w[1].timestamp_us > w[0].timestamp_us, "timestamp_us must increase within a sink");
        assert_eq!(w[1].surface_id, w[0].surface_id + 1, "surfaces handed out out of order");
    }
    drop(list);

    presenter.stop();
    assert_eq!(leases.load(Ordering::Acquire), 0);
}

#[test]
fn idle_sinks_do_not_wake_the_presenter_thread() {
    let epoch = Instant::now();
    let sync = SyncInputs { played: PlayedClocks::new(4), reports: SenderReports::default() };
    let output = RecordingOutput { presented: Arc::new(Mutex::new(Vec::new())), removed: Arc::new(Mutex::new(Vec::new())), notify: None };
    let presenter = Presenter::start(Box::new(output), sync, epoch).unwrap();

    let _s1 = presenter.add_sink(SinkId(1), Follow::Own);
    let _s2 = presenter.add_sink(SinkId(2), Follow::Sound { audio: SinkId(10) });
    let _s3 = presenter.add_sink(SinkId(3), Follow::Voice { mic: SinkId(11) });
    // Synchronize so all add_sink commands have been processed, then wait until the presenter
    // thread has drained any trailing wake and parked on `wait_until(None)` before measuring.
    assert_eq!(presenter.stats().len(), 3);
    let settle_deadline = Instant::now() + Duration::from_secs(5);
    while !presenter.is_idle_waiting() {
        assert!(Instant::now() < settle_deadline, "presenter thread never entered idle wait");
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = presenter.wake_count();
    std::thread::sleep(Duration::from_millis(300));
    let after = presenter.wake_count();
    let wakes = after - before;
    eprintln!("idle_sinks_300ms: wakes={wakes}");
    presenter.stop();
    assert_eq!(wakes, 0, "presenter woke {wakes} times over 300 ms with 3 idle sinks");
}

#[test]
fn picture_due_at_once_is_presented_promptly_after_try_send() {
    let epoch = Instant::now();
    let sync = SyncInputs { played: PlayedClocks::new(4), reports: SenderReports::default() };
    let (frame_tx, frame_rx) = mpsc::channel();
    let output = RecordingOutput { presented: Arc::new(Mutex::new(Vec::new())), removed: Arc::new(Mutex::new(Vec::new())), notify: Some(frame_tx) };
    let presenter = Presenter::start(Box::new(output), sync, epoch).unwrap();
    let tx = presenter.add_sink(SinkId(1), Follow::Own);
    assert_eq!(presenter.stats().len(), 1);

    let start = Instant::now();
    let mut delays_ms = Vec::with_capacity(200);
    for i in 0..200u32 {
        // Space pictures by 2.3 ms so they do not lock phase with a periodic 1 ms timer, with
        // RTP timestamps matching the wall clock so each picture is due at once.
        std::thread::sleep(Duration::from_micros(2_300));
        let sent_at = Instant::now();
        let rtp = (sent_at.saturating_duration_since(start).as_micros() * 90 / 1_000) as u32;
        let pic = empty_picture(SinkId(1), i, i == 0, rtp, None, sent_at - Duration::from_millis(5), None);
        tx.try_send(pic).unwrap();
        let got = frame_rx.recv_timeout(Duration::from_secs(1)).expect("picture presented");
        delays_ms.push(got.presentation.saturating_duration_since(sent_at).as_secs_f64() * 1000.0);
    }
    let median = percentile(delays_ms.clone(), 0.50);
    let p95 = percentile(delays_ms, 0.95);
    eprintln!("try_send_to_present: median={median:.3} ms, p95={p95:.3} ms");
    presenter.stop();
    assert!(median < 0.4, "median try_send->present delay {median:.3} ms (p95={p95:.3} ms)");
}

#[test]
fn next_deadline_finds_a_later_picture_due_before_the_front_one() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(1);
    let video_sink = SinkId(2);

    let mut clocks = SimClocks::new(epoch);
    let mut audio = SimAudio::stream_audio(audio_sink, origin);
    audio.natural_delay_ms = 300.0;
    audio.current_delay_ms = 300.0;
    clocks.add_audio(audio);
    clocks.advance(100.0);

    let mut core: Core<u64> = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Picture 1 waits for audio ~300 ms in the future (at the front of `waiting`).
    let mut out = Vec::new();
    let t1 = epoch + Duration::from_millis(100);
    core.push(
        video_sink,
        FrameMeta {
            key: true,
            rtp_time: 9_000,
            capture_time: Some(shift_ms(origin, 80.0)),
            arrival: t1,
            decoded: t1,
            decode_time: Duration::from_millis(2),
            width: 1920,
            height: 1080,
        },
        1,
        &mut clocks,
        t1,
        &mut out,
    );
    let first_deadline = core.next_deadline().expect("picture 1 waiting");
    assert!(first_deadline > t1 + Duration::from_millis(200));

    // Switch to Follow::Own and push a key picture after a gap (due at once, `t2`), while picture
    // 1 is still at the front of `waiting`.
    core.set_follow(video_sink, Follow::Own, &mut clocks);
    let t2 = epoch + Duration::from_millis(400);
    core.push(
        video_sink,
        FrameMeta {
            key: true,
            rtp_time: 36_000,
            capture_time: Some(shift_ms(origin, 380.0)),
            arrival: t2,
            decoded: t2,
            decode_time: Duration::from_millis(2),
            width: 1920,
            height: 1080,
        },
        2,
        &mut clocks,
        t2,
        &mut out,
    );
    let deadline = core.next_deadline().expect("pictures waiting");
    assert!(
        deadline <= t2,
        "next_deadline returned {deadline:?} (first picture's {first_deadline:?}) instead of <= {t2:?}"
    );
}

#[test]
fn frame_ids_increase_across_presenters_in_one_process() {
    let epoch = Instant::now();
    let run_presenter = || {
        let sync = SyncInputs { played: PlayedClocks::new(2), reports: SenderReports::default() };
        let (frame_tx, frame_rx) = mpsc::channel();
        let output = RecordingOutput { presented: Arc::new(Mutex::new(Vec::new())), removed: Arc::new(Mutex::new(Vec::new())), notify: Some(frame_tx) };
        let presenter = Presenter::start(Box::new(output), sync, epoch).unwrap();
        let tx = presenter.add_sink(SinkId(1), Follow::Own);
        let mut ids = Vec::new();
        for i in 0..3u32 {
            let now = Instant::now();
            tx.try_send(empty_picture(SinkId(1), i, i == 0, i * 1_500, None, now - Duration::from_millis(5), None)).unwrap();
            let got = frame_rx.recv_timeout(Duration::from_secs(1)).expect("presented");
            ids.push(got.frame);
        }
        presenter.stop();
        ids
    };

    let first = run_presenter();
    let direct = next_frame_id();
    let second = run_presenter();
    assert!(first.windows(2).all(|w| w[1] > w[0]), "first={first:?}");
    assert!(second.windows(2).all(|w| w[1] > w[0]), "second={second:?}");
    assert!(direct > *first.last().unwrap(), "direct={direct}, first={first:?}");
    assert!(
        second[0] > direct,
        "second presenter reused frame ids: first={first:?}, direct={direct}, second={second:?}"
    );
}

#[test]
fn wrong_first_report_recovers_once_consistent_good_reports_follow() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(110);
    let video_sink = SinkId(111);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video's first 1 s of reports are wrong by -400 ms; from t = 1 s onward reports are accurate.
    let mut frames = make_frames(steady_spec(1_140, 60.0, 200.0, 120.0, origin), |_| 0.0);
    for f in &mut frames {
        if f.capture_ms < 1_000.0 {
            f.capture_time = Some(shift_ms(origin, f.capture_ms - 400.0));
        }
    }

    let trace = drive_against_sound(&mut core, &mut clocks, video_sink, audio_sink, &frames, 19_500.0, &[], |_, _, _| {});

    let recovered_at = trace
        .iter()
        .enumerate()
        .filter(|(_, (t, _))| *t >= 1_000.0)
        .find(|(idx, _)| trace[*idx..].iter().all(|(_, off)| off.abs() <= 30.0))
        .map(|(_, (t, _))| *t);
    let tail_max = trace.iter().filter(|(t, _)| *t >= 17_000.0).map(|(_, off)| off.abs()).fold(0.0_f64, f64::max);
    eprintln!("wrong_first_report: recovered_at={recovered_at:?} ms, tail_max={tail_max:.2} ms");
    assert!(recovered_at.is_some(), "never recovered within 30 ms from wrong first report (tail_max={tail_max:.2} ms)");
    assert!(tail_max <= 10.0, "tail_max={tail_max:.2} ms");
}

#[test]
fn clock_step_on_both_streams_seven_and_a_half_seconds_apart_keeps_hold_and_sync_within_bar() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(120);
    let video_sink = SinkId(121);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Video SR steps by +700 ms at t = 3 s; audio SR steps by +700 ms 7.5 s later at t = 10.5 s.
    let mut frames = make_frames(steady_spec(990, 60.0, 200.0, 120.0, origin), |_| 0.0);
    for f in &mut frames {
        if f.capture_ms >= 3_000.0 {
            f.capture_time = Some(shift_ms(origin, f.capture_ms + 700.0));
        }
    }

    let mut hold_range = (f64::MAX, 0.0_f64);
    let mut stats_offsets: Vec<(f64, Option<f64>)> = Vec::new();
    let mut scripted = every(1_000.0, 2_000.0, 16_000.0);
    scripted.push(10_500.0);
    let trace = drive_against_sound(&mut core, &mut clocks, video_sink, audio_sink, &frames, 16_500.0, &scripted, |now_ms, core, clocks| {
        if now_ms == 10_500.0 {
            clocks.audio.get_mut(&audio_sink).unwrap().sr_jump_ms = 700.0;
        }
        if now_ms >= 2_000.0 {
            let h = clocks.audio[&audio_sink].hold_ms;
            hold_range = (hold_range.0.min(h), hold_range.1.max(h));
            if now_ms % 1_000.0 == 0.0 {
                stats_offsets.push((now_ms, core.stats(at_ms(epoch, now_ms))[0].sync_offset_ms));
            }
        }
    });

    // After the pair adopted +700 ms, a subsequent normal update (+700 ms still on both) must
    // keep sync within bar all the way through t = 13.5 s, AND verify stats sync_offset_ms never
    // leaves the bar during 2 s..13.5 s.
    let stats_at_end = core.stats(epoch + Duration::from_millis(16_500));
    stats_offsets.push((16_500.0, stats_at_end[0].sync_offset_ms));
    let max_abs = trace.iter().filter(|(t, _)| *t >= 2_000.0).map(|(_, off)| off.abs()).fold(0.0_f64, f64::max);
    eprintln!(
        "pair_step_700ms_7_5s: max_abs={max_abs:.2} ms, hold_range=({:.1}, {:.1}) ms, stats_offset={:?}",
        hold_range.0, hold_range.1, stats_at_end[0].sync_offset_ms
    );
    assert!(max_abs <= 30.0, "sync left ±30 ms bar: max_abs={max_abs:.2} ms");
    assert!(hold_range.0 >= 80.0 && hold_range.1 <= 125.0, "hold thrown during pair step: {hold_range:?}");
    assert!(stats_offsets.len() >= 12, "expected 1 s stats samples across 2 s..16.5 s");
    for (at_ms, offset) in &stats_offsets {
        let off = offset.unwrap_or_else(|| panic!("missing stats sync_offset_ms at t={at_ms} ms"));
        assert!(off.abs() <= 30.0, "stats sync_offset_ms left ±30 ms bar at t={at_ms} ms: {off:.2} ms");
    }
    // Direct check at t = 17 s: step video by -50 ms (to +650 ms, which is within 100 ms of +700 ms
    // only if +700 ms was adopted, whereas it would still be +650 ms away from the old 0 ms anchor).
    let mut probe = make_frames(steady_spec(1, 60.0, 16_860.0, 120.0, origin), |_| 0.0);
    probe[0].key = false;
    probe[0].capture_time = Some(shift_ms(origin, probe[0].capture_ms + 650.0));
    let handed_out = drive(&mut core, &mut clocks, video_sink, &probe, 17_300.0, &[], |_, _, _| {});
    assert_eq!(handed_out.len(), 1, "the probe picture was handed out");
    // If +700 ms was adopted on both sides, a video capture_time of +650 ms (relative to +700 ms
    // audio) is -50 ms behind audio -> `sync_offset_ms` reflects ~+50 ms (video later than audio),
    // not 0 ms (which would happen if both sides were still stuck on the old 0 ms anchor).
    let st_after = core.stats(at_ms(epoch, 17_300.0));
    let off = st_after[0].sync_offset_ms.expect("sync_offset_ms");
    eprintln!("pair_step_adoption_check: offset after -50 ms probe = {off:.2} ms");
    assert!(
        (off - 50.0).abs() <= 20.0,
        "pair +700 ms step was not adopted (probe offset {off:.2} ms, expected ~50 ms)"
    );
}

#[test]
fn persistent_report_step_on_one_side_alone_is_adopted_after_waiting_for_the_other() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(130);
    let video_sink = SinkId(131);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // At t = 2.5 s, video's report steps by -200 ms alone (audio never steps).
    // Before the 10 s solo-adoption window elapses (at t = 10 s, 7.5 s after the step), hold must
    // still ignore the step; after adoption (by t = 16 s), hold must reflect the +200 ms shift (~300 ms).
    let mut frames = make_frames(steady_spec(1_080, 60.0, 200.0, 120.0, origin), |_| 0.0);
    for f in &mut frames {
        if f.capture_ms >= 2_500.0 {
            f.capture_time = Some(shift_ms(origin, f.capture_ms - 200.0));
        }
    }

    let mut hold_at_10s = 0.0;
    let mut hold_at_16s = 0.0;
    let mut adopted_hold_at_ms = None;
    let _ = drive(&mut core, &mut clocks, video_sink, &frames, 18_200.0, &[10_000.0, 16_000.0], |now_ms, _, clocks| {
        let h = clocks.audio[&audio_sink].hold_ms;
        if now_ms == 10_000.0 {
            hold_at_10s = h;
        }
        if now_ms == 16_000.0 {
            hold_at_16s = h;
        }
        if now_ms >= 2_500.0 && adopted_hold_at_ms.is_none() && h >= 260.0 {
            adopted_hold_at_ms = Some(now_ms);
        }
    });
    eprintln!(
        "solo_step_one_side: hold_at_10s={hold_at_10s:.1} ms, hold_at_16s={hold_at_16s:.1} ms, reached_260ms_at={adopted_hold_at_ms:?} ms"
    );
    assert!(hold_at_10s <= 130.0, "adopted too early at 7.5 s: hold_at_10s={hold_at_10s:.1}");
    assert!(hold_at_16s >= 260.0, "one-sided persistent step was never adopted: hold_at_16s={hold_at_16s:.1}");
}

#[test]
fn bad_mapping_lasting_seven_and_a_half_seconds_throws_neither_hold_nor_pictures() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(135);
    let video_sink = SinkId(136);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // 16 s at 60 fps = 960 frames. The voice node writes audio reports every 1.25 s.
    // From t = 3.0 s through t = 10.5 s (7.5 s across 7 consistent 1.25 s node reports), one bad
    // sender report shifts audio capture time by +500 ms; then the next real sender report arrives
    // and the mapping returns to normal.
    let frames = make_frames(steady_spec(960, 60.0, 200.0, 120.0, origin), |_| 0.0);
    let bad_report_times_ms = [3_000.0, 4_250.0, 5_500.0, 6_750.0, 8_000.0, 9_250.0, 10_500.0];
    let good_report_times_ms = [0.0, 1_250.0, 2_500.0, 10_550.0, 11_800.0, 13_050.0, 14_300.0, 15_550.0];

    let mut hold_range = (f64::MAX, 0.0_f64);
    let report_times_ms = [&bad_report_times_ms[..], &good_report_times_ms[..]].concat();
    let trace = drive_against_sound(&mut core, &mut clocks, video_sink, audio_sink, &frames, 16_200.0, &report_times_ms, |now_ms, _, clocks| {
        if report_times_ms.contains(&now_ms) {
            let a = clocks.audio.get_mut(&audio_sink).unwrap();
            a.sr_jump_ms = if bad_report_times_ms.contains(&now_ms) { 500.0 } else { 0.0 };
            let sr = a.report(epoch, now_ms);
            clocks.extra_reports.insert(audio_sink, sr);
        }
        if now_ms >= 2_000.0 {
            let h = clocks.audio[&audio_sink].hold_ms;
            hold_range = (hold_range.0.min(h), hold_range.1.max(h));
        }
    });

    let max_abs = trace.iter().filter(|(t, _)| *t >= 2_000.0).map(|(_, off)| off.abs()).fold(0.0_f64, f64::max);
    let st = core.stats(epoch + Duration::from_millis(16_200));
    eprintln!(
        "bad_mapping_7_5s: max_abs={max_abs:.2} ms, hold_range=({:.1}, {:.1}) ms, dropped_late={}",
        hold_range.0, hold_range.1, st[0].frames_dropped_late
    );
    assert!(max_abs <= 30.0, "7.5 s bad mapping threw pictures: max_abs={max_abs:.2} ms");
    assert!(
        hold_range.0 >= 80.0 && hold_range.1 <= 125.0,
        "7.5 s bad mapping threw hold: hold_range={hold_range:?}"
    );
    assert_eq!(st[0].frames_dropped_late, 0, "dropped pictures during 7.5 s bad mapping");
}

#[test]
fn initial_arrival_mapping_offset_recovers_after_first_sender_report() {
    // Before the voice node hears a sender's first report it uses packet arrival time instead of
    // capture time (+60 ms transit). Test 60 ms initial offset for the first 3 s, then the true
    // mapping from t = 3 s onward, for both sides and both decode-slower and decode-faster cases.
    let cases = [
        ("audio_+60ms_decode_120ms", true, 120.0),
        ("video_+60ms_decode_120ms", false, 120.0),
        ("audio_+60ms_decode_20ms", true, 20.0),
        ("video_+60ms_decode_20ms", false, 20.0),
    ];
    for (idx, (label, audio_off, decode_ms)) in cases.into_iter().enumerate() {
        let epoch = Instant::now();
        let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let audio_sink = SinkId(137 + idx as u64 * 2);
        let video_sink = SinkId(138 + idx as u64 * 2);

        let mut clocks = SimClocks::new(epoch);
        let mut audio = SimAudio::stream_audio(audio_sink, origin);
        if audio_off {
            audio.sr_jump_ms = 60.0;
        }
        clocks.add_audio(audio);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

        let mut frames = make_frames(steady_spec(480, 60.0, 200.0, decode_ms, origin), |_| 0.0);
        if !audio_off {
            for f in &mut frames {
                if f.capture_ms < 3_000.0 {
                    f.capture_time = Some(shift_ms(origin, f.capture_ms + 60.0));
                }
            }
        }

        let trace = drive_against_sound(&mut core, &mut clocks, video_sink, audio_sink, &frames, 8_500.0, &[3_000.0], |now_ms, _, clocks| {
            if audio_off && now_ms == 3_000.0 {
                clocks.audio.get_mut(&audio_sink).unwrap().sr_jump_ms = 0.0;
            }
        });

        let max_abs_all = trace.iter().map(|(_, off)| off.abs()).fold(0.0_f64, f64::max);
        let max_abs_post_step = trace
            .iter()
            .filter(|(t, _)| *t >= 3_000.0)
            .map(|(_, off)| off.abs())
            .fold(0.0_f64, f64::max);
        let recovered_at = trace
            .iter()
            .enumerate()
            .filter(|(_, (t, _))| *t >= 3_000.0)
            .find(|(i, _)| trace[*i..].iter().all(|(_, off)| off.abs() <= 30.0))
            .map(|(_, (t, _))| *t);
        let after_step_ms = recovered_at.map(|t| t - 3_000.0);
        let tail_max = trace.iter().filter(|(t, _)| *t >= 6_000.0).map(|(_, off)| off.abs()).fold(0.0_f64, f64::max);
        eprintln!(
            "initial_60ms[{label}]: max_abs_all={max_abs_all:.2} ms, max_abs_post_step={max_abs_post_step:.2} ms, back_within_30ms={recovered_at:?} ms (after_step={after_step_ms:?} ms), tail_max={tail_max:.2} ms"
        );
        assert!(
            after_step_ms.is_some_and(|dt| dt <= 2_000.0),
            "{label}: took longer than 2 s after step to return within 30 ms (after_step={after_step_ms:?} ms)"
        );
        assert!(tail_max <= 10.0, "{label}: tail_max={tail_max:.2} ms");
    }
}

#[test]
fn sync_offset_samples_stay_bounded_when_stats_is_never_called() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(140);
    let video_sink = SinkId(141);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    let frames = make_frames(steady_spec(2_000, 60.0, 200.0, 4.0, origin), |_| 0.0);
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, 34_000.0, &[], |_, _, _| {});
    assert_eq!(presented.len(), 2_000);

    let stored = core.sync_offset_sample_count(video_sink);
    eprintln!("sync_offset_samples_without_stats: stored={stored}");
    assert!(stored <= 512, "sync_offsets_ms grew unboundedly to {stored} samples");
}

#[test]
fn webcam_with_jitter_is_smoothed_while_talking_within_sixty_ms_of_voice() {
    let allowance_ms = DISPLAY_ALLOWANCE.as_secs_f64() * 1000.0;
    // 30 fps webcam (33.33 ms nominal) with 20 ms uniform network jitter and a 40 ms voice delay.
    // Two latency regimes on estimated screen time (hand-out + 33 ms): always later than voice
    // (47 ms decode + 20 ms net + 33 ms display = 100 ms vs 81.5 ms voice) and straddling voice
    // (22 ms decode + 20 ms net + 33 ms display + 0..20 ms jitter = 75..95 ms).
    for (label, decode_ms) in [("later_than_voice", 47.0), ("straddling_voice", 22.0)] {
        let epoch = Instant::now();
        let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mic_sink = SinkId(150);
        let cam_sink = SinkId(151);

        let mut clocks = SimClocks::new(epoch);
        let mut mic = SimAudio::microphone(mic_sink, origin);
        mic.natural_delay_ms = 40.0;
        mic.current_delay_ms = 40.0;
        clocks.add_audio(mic);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

        // 15 s at 30 fps = 450 frames: talking [0..5 s), silent [5..10 s), talking [10..15 s).
        let mut rng = Rng(0x243f_6a88_85a3_08d3);
        let frames = make_frames(steady_spec(450, 30.0, 200.0, decode_ms, origin), |_| rng.unit() * 20.0);
        let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 15_500.0, &[5_000.0, 10_000.0], |now_ms, _, clocks| {
            clocks.audio.get_mut(&mic_sink).unwrap().silent = (5_000.0..10_000.0).contains(&now_ms);
        });

        let mic = &clocks.audio[&mic_sink];
        assert_eq!(mic.hold_calls, 0, "{label}: voice must never be held");
        assert_eq!(mic.current_delay_ms, 40.0, "{label}: voice delay must be unchanged");

        let mut talking_intervals = Vec::new();
        let mut silent_intervals = Vec::new();
        let mut talk_to_silent_step = None;
        let mut silent_to_talk_step = None;
        for w in presented.windows(2) {
            let gap = w[1].2 - w[0].2;
            let t0 = w[0].2;
            let t1 = w[1].2;
            if (t0 >= 1_500.0 && t1 < 4_900.0) || (t0 >= 11_500.0 && t1 < 14_900.0) {
                talking_intervals.push(gap);
            } else if t0 >= 5_200.0 && t1 < 9_900.0 {
                silent_intervals.push(gap);
            }
            if t0 < 5_000.0 && t1 >= 5_000.0 {
                talk_to_silent_step = Some(gap);
            }
            if t0 < 10_000.0 && t1 >= 10_000.0 {
                silent_to_talk_step = Some(gap);
            }
        }
        let max_of = |v: &[f64]| v.iter().copied().fold(0.0_f64, f64::max);
        let min_of = |v: &[f64]| v.iter().copied().fold(f64::MAX, f64::min);
        let talk_p5 = percentile(talking_intervals.clone(), 0.05);
        let talk_med = percentile(talking_intervals.clone(), 0.50);
        let talk_p95 = percentile(talking_intervals.clone(), 0.95);

        let mut max_lag_talking = 0.0_f64;
        for &(id, cap, p) in &presented {
            if (5_000.0..10_000.0).contains(&p) {
                continue;
            }
            let heard = mic.heard_local_ms(cap);
            let lag = (p + allowance_ms) - heard;
            let decoded = frames[id as usize].decoded_ms;
            max_lag_talking = max_lag_talking.max(lag);
            if lag > 60.0 + 0.01 {
                assert!(
                    p - decoded < 1.0,
                    "{label}: frame {id} trailed voice by {lag:.2} ms while decoded {:.2} ms earlier",
                    p - decoded
                );
            }
        }
        eprintln!(
            "webcam_smoothed[{label}]: talking(n={}) min={:.2} p5={:.2} med={:.2} p95={:.2} max={:.2} ms, max_lag={:.2} ms | silent(n={}) med={:.2} p95={:.2} max={:.2} ms | talk->silent={:?} ms, silent->talk={:?} ms",
            talking_intervals.len(),
            min_of(&talking_intervals),
            talk_p5,
            talk_med,
            talk_p95,
            max_of(&talking_intervals),
            max_lag_talking,
            silent_intervals.len(),
            percentile(silent_intervals.clone(), 0.50),
            percentile(silent_intervals.clone(), 0.95),
            max_of(&silent_intervals),
            talk_to_silent_step,
            silent_to_talk_step,
        );
        assert!(
            (talk_p5 - 33.333).abs() <= 5.0 && (talk_p95 - 33.333).abs() <= 5.0,
            "{label}: talking intervals outside 33.3 +/- 5 ms (p5={talk_p5:.2}, p95={talk_p95:.2})"
        );
    }
}

#[test]
fn webcam_silence_and_talk_transitions_stay_smooth_without_drops_or_delay_growth() {
    // 10 consecutive silence <-> talk cycles on a 30 fps webcam with 20 ms uniform jitter and
    // 40 ms voice delay, tested for both slower-than-voice and straddling-voice decode times.
    for (label, decode_ms) in [("later_than_voice", 80.0), ("straddling_voice", 55.0)] {
        let epoch = Instant::now();
        let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mic_sink = SinkId(154);
        let cam_sink = SinkId(155);

        let mut clocks = SimClocks::new(epoch);
        let mut mic = SimAudio::microphone(mic_sink, origin);
        mic.natural_delay_ms = 40.0;
        mic.current_delay_ms = 40.0;
        clocks.add_audio(mic);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

        // 1.5 s warmup talking, then 10 cycles of (1.5 s silent + 1.5 s talking) = 31.5 s (945 frames).
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let frames = make_frames(steady_spec(945, 30.0, 200.0, decode_ms, origin), |_| rng.unit() * 20.0);
        let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 32_500.0, &every(1_500.0, 1_500.0, 31_500.0), |now_ms, _, clocks| {
            let silent = if now_ms < 1_500.0 {
                false
            } else {
                let cycle_pos = (now_ms - 1_500.0) % 3_000.0;
                cycle_pos < 1_500.0
            };
            clocks.audio.get_mut(&mic_sink).unwrap().silent = silent;
        });

        let st = core.stats(epoch + Duration::from_millis(32_500));
        assert_eq!(st[0].frames_dropped_late, 0, "{label}: dropped {} late frames", st[0].frames_dropped_late);
        assert_eq!(presented.len(), frames.len(), "{label}: missing presented frames");

        // Check every interval after initial warmup (including all 20 transitions).
        let max_interval = presented
            .windows(2)
            .filter(|w| w[0].2 >= 1_000.0)
            .map(|w| w[1].2 - w[0].2)
            .fold(0.0_f64, f64::max);

        // Median picture capture-to-presentation delay during each of the 10 talk segments.
        let mut cycle_delays = Vec::new();
        for c in 0..10 {
            let start = 1_500.0 + c as f64 * 3_000.0 + 1_500.0;
            let end = start + 1_500.0;
            let mut ds: Vec<f64> = presented
                .iter()
                .filter(|(_, _, p)| *p >= start + 200.0 && *p < end - 100.0)
                .map(|(_, cap, p)| p - cap)
                .collect();
            cycle_delays.push(percentile(std::mem::take(&mut ds), 0.50));
        }
        let first_delay = cycle_delays[0];
        let last_delay = *cycle_delays.last().unwrap();
        let delay_drift = (last_delay - first_delay).abs();
        let delay_span = cycle_delays.iter().copied().fold(0.0_f64, f64::max)
            - cycle_delays.iter().copied().fold(f64::MAX, f64::min);
        eprintln!(
            "webcam_10_cycles[{label}]: max_interval={max_interval:.2} ms, drops={}, first_delay={first_delay:.2} ms, last_delay={last_delay:.2} ms, span={delay_span:.2} ms",
            st[0].frames_dropped_late
        );
        assert!(max_interval <= 60.0, "{label}: interval exceeded 60 ms ({max_interval:.2} ms)");
        assert!(delay_drift <= 5.0 && delay_span <= 5.0, "{label}: delay grew across cycles: {cycle_delays:?}");
    }
}

#[test]
fn webcam_with_heavy_jitter_caps_smoothing_at_sixty_ms_behind_voice() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mic_sink = SinkId(156);
    let cam_sink = SinkId(157);

    let mut clocks = SimClocks::new(epoch);
    let mut mic = SimAudio::microphone(mic_sink, origin);
    mic.natural_delay_ms = 40.0;
    mic.current_delay_ms = 40.0;
    clocks.add_audio(mic);
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

    // 30 fps webcam with 150 ms uniform network jitter (ordered decoder output) and 20 ms decode:
    // voice heard at 81.5 ms; own smoothed moment is ~40 + 142 = 182 ms (~100 ms behind voice),
    // far beyond the 60 ms lip-sync cap (141.5 ms).
    let mut rng = Rng(0x6a09_e667_f3bc_c908);
    let mut frames = make_frames(steady_spec(360, 30.0, 200.0, 20.0, origin), |_| rng.unit() * 150.0);
    // Keep decoded timestamps monotonic as an in-order decoder produces pictures.
    for i in 1..frames.len() {
        let floor = frames[i - 1].decoded_ms + 0.5;
        if frames[i].decoded_ms < floor {
            frames[i].decoded_ms = floor;
        }
    }

    let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 13_000.0, &[], |_, _, _| {});
    let mic = &clocks.audio[&mic_sink];
    assert_eq!(mic.hold_calls, 0, "voice must never be held");
    assert_eq!(mic.current_delay_ms, 40.0, "voice delay must be unchanged");

    let allowance_ms = DISPLAY_ALLOWANCE.as_secs_f64() * 1000.0;
    let mut capped_count = 0usize;
    let mut immediate_count = 0usize;
    let mut early_lags = Vec::new();
    let mut max_capped_lag = 0.0_f64;
    // A picture handed out the hand-out spacing (12 ms at 30 fps) after the one before waited for
    // the screen beyond its smoothing: by that spacing at most past the cap, or past its decode
    // when it was decoded beyond the cap.
    let mut spaced_count = 0usize;
    let mut previous: Option<f64> = None;
    for &(id, cap, p) in &presented {
        let heard = mic.heard_local_ms(cap);
        let decoded = frames[id as usize].decoded_ms;
        let lag = (p + allowance_ms) - heard;
        let wait = p - decoded;
        let spaced = previous.is_some_and(|before| (p - before - 12.0).abs() < 0.01);
        previous = Some(p);
        if wait < 1.0 {
            immediate_count += 1;
        } else if spaced {
            spaced_count += 1;
            let at_decode = (decoded + allowance_ms) - heard;
            assert!(lag <= at_decode.max(60.0) + 12.0 + 0.05, "frame {id} spaced to {lag:.2} ms behind voice");
        } else {
            capped_count += 1;
            max_capped_lag = max_capped_lag.max(lag);
            assert!(
                lag <= 60.0 + 0.05,
                "frame {id} held to {lag:.2} ms behind voice (> 60 ms cap), wait={wait:.2} ms"
            );
        }
        // After 1.5 s warmup, pictures decoded at least 10 ms before the 60 ms estimated-screen-time
        // cap should be held right up to that cap by smoothing.
        if p >= 1_700.0 && decoded <= heard + 60.0 - allowance_ms - 10.0 {
            early_lags.push(lag);
        }
    }

    let intervals: Vec<f64> = presented
        .windows(2)
        .filter(|w| w[0].2 >= 1_700.0)
        .map(|w| w[1].2 - w[0].2)
        .collect();
    let min_i = intervals.iter().copied().fold(f64::MAX, f64::min);
    let max_i = intervals.iter().copied().fold(0.0_f64, f64::max);
    let p5_i = percentile(intervals.clone(), 0.05);
    let med_i = percentile(intervals.clone(), 0.50);
    let p95_i = percentile(intervals.clone(), 0.95);
    let early_med_lag = percentile(early_lags.clone(), 0.50);
    eprintln!(
        "webcam_150ms_jitter: presented={}, capped={capped_count}, immediate={immediate_count}, spaced={spaced_count}, max_capped_lag={max_capped_lag:.2} ms, early_med_lag={early_med_lag:.2} ms | intervals(n={}) min={min_i:.2} p5={p5_i:.2} med={med_i:.2} p95={p95_i:.2} max={max_i:.2} ms",
        presented.len(),
        intervals.len(),
    );
    assert!(capped_count > 50 && immediate_count > 20, "expected both capped and immediate pictures");
    assert!(
        (55.0..=60.05).contains(&early_med_lag),
        "early pictures were not smoothed up to the 60 ms cap (early_med_lag={early_med_lag:.2} ms)"
    );
}

#[test]
fn webcam_handout_leads_voice_by_display_allowance_and_reports_estimated_screen_offset() {
    assert_eq!(DISPLAY_ALLOWANCE, Duration::from_millis(33));
    let allowance_ms = DISPLAY_ALLOWANCE.as_secs_f64() * 1000.0;
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mic_sink = SinkId(158);
    let cam_sink = SinkId(159);

    let make_voice_42ms = || {
        // 5 ms network + 20.5 ms delay + 10 ms output lead + 6.5 ms Opus = 42.0 ms voice delay.
        let mut mic = SimAudio::microphone(mic_sink, origin);
        mic.network_ms = 5.0;
        mic.natural_delay_ms = 20.5;
        mic.current_delay_ms = 20.5;
        mic.output_lead_ms = 10.0;
        mic
    };

    // Ready early (4 ms after capture, well before voice - 33 ms = 9 ms): handed out 33 ms before
    // the voice plays that capture instant, never before readiness, voice never held.
    {
        let mut clocks = SimClocks::new(epoch);
        clocks.add_audio(make_voice_42ms());
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

        let frames = make_frames(
            FrameSpec { network_ms: 2.0, ..steady_spec(90, 30.0, 200.0, 2.0, origin) },
            |_| 0.0,
        );
        let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 3_500.0, &[], |_, _, _| {});
        let stats = core.stats(epoch + Duration::from_millis(3_500));

        let mic = &clocks.audio[&mic_sink];
        assert_eq!(mic.hold_calls, 0, "voice must never be held");
        assert_eq!(mic.current_delay_ms, 20.5, "voice delay must be unchanged");
        assert_eq!(presented.len(), 90);
        for &(id, cap, p) in &presented {
            let heard = mic.heard_local_ms(cap);
            let decoded = frames[id as usize].decoded_ms;
            let expected_handout = (heard - allowance_ms).max(decoded);
            assert!(
                p >= decoded - 0.05,
                "frame {id} handed out before readiness: p={p:.2}, decoded={decoded:.2}"
            );
            assert!(
                p <= heard - allowance_ms + 0.5,
                "early webcam frame {id} handed out at {p:.2} ms, later than voice ({heard:.2}) - 33 ms ({:.2})",
                heard - allowance_ms
            );
            assert!(
                (p - expected_handout).abs() <= 1.0,
                "early webcam frame {id} handed out at {p:.2} ms, expected {expected_handout:.2} ms"
            );
        }
        let offset = stats[0].sync_offset_ms.expect("webcam sync_offset_ms");
        assert!(
            offset.abs() <= 1.0,
            "webcam sync_offset_ms should be estimated screen time minus voice (~0 ms), got {offset:.2} ms"
        );
    }

    // Ready at 15 ms after capture (after voice - 33 ms = 9 ms, before voice = 42 ms): goes out at
    // once at readiness, and sync_offset_ms reflects estimated screen time (15 + 33 - 42 = +6 ms).
    {
        let mut clocks = SimClocks::new(epoch);
        clocks.add_audio(make_voice_42ms());
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

        let frames = make_frames(
            FrameSpec { network_ms: 5.0, ..steady_spec(90, 30.0, 200.0, 10.0, origin) },
            |_| 0.0,
        );
        let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 3_500.0, &[], |_, _, _| {});
        let stats = core.stats(epoch + Duration::from_millis(3_500));

        let mic = &clocks.audio[&mic_sink];
        assert_eq!(mic.hold_calls, 0, "voice must never be held");
        assert_eq!(presented.len(), 90);
        for &(id, _, p) in &presented {
            let decoded = frames[id as usize].decoded_ms;
            assert!(
                p - decoded < 1.0,
                "frame {id} ready after voice - 33 ms waited {:.2} ms instead of going out at once",
                p - decoded
            );
        }
        let offset = stats[0].sync_offset_ms.expect("webcam sync_offset_ms");
        assert!(
            (offset - 6.0).abs() <= 1.0,
            "webcam sync_offset_ms should be estimated screen minus voice (~+6 ms), got {offset:.2} ms"
        );
    }

    // Ready at 50 ms after capture (after voice = 42 ms): goes out at once, sync_offset_ms ~ +41 ms.
    {
        let mut clocks = SimClocks::new(epoch);
        clocks.add_audio(make_voice_42ms());
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

        let frames = make_frames(
            FrameSpec { network_ms: 10.0, ..steady_spec(90, 30.0, 200.0, 40.0, origin) },
            |_| 0.0,
        );
        let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 3_500.0, &[], |_, _, _| {});
        let stats = core.stats(epoch + Duration::from_millis(3_500));

        let mic = &clocks.audio[&mic_sink];
        assert_eq!(mic.hold_calls, 0, "voice must never be held");
        assert_eq!(presented.len(), 90);
        for &(id, _, p) in &presented {
            let decoded = frames[id as usize].decoded_ms;
            assert!(
                p - decoded < 1.0,
                "late frame {id} waited {:.2} ms after readiness",
                p - decoded
            );
        }
        let offset = stats[0].sync_offset_ms.expect("webcam sync_offset_ms");
        assert!(
            (offset - 41.0).abs() <= 1.0,
            "late webcam sync_offset_ms should be estimated screen minus voice (~+41 ms), got {offset:.2} ms"
        );
    }

    // A stream following its sound (`Follow::Sound`) keeps hand-out at the sound's moment and
    // reports hand-out minus sound, without the webcam display allowance.
    {
        let audio_sink = SinkId(160);
        let share_sink = SinkId(161);
        let mut clocks = SimClocks::new(epoch);
        clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(share_sink, Follow::Sound { audio: audio_sink }, epoch);

        let frames = make_frames(steady_spec(90, 60.0, 200.0, 4.0, origin), |_| 0.0);
        let presented = drive(&mut core, &mut clocks, share_sink, &frames, 2_000.0, &[], |_, _, _| {});
        let stats = core.stats(epoch + Duration::from_millis(2_000));

        let audio = &clocks.audio[&audio_sink];
        let max_err = presented
            .iter()
            .map(|(_, cap, p)| (p - audio.heard_local_ms(*cap)).abs())
            .fold(0.0_f64, f64::max);
        assert!(max_err <= 2.0, "share hand-out must stay at sound moment, max_err={max_err:.2} ms");
        let offset = stats[0].sync_offset_ms.expect("share sync_offset_ms");
        assert!(offset.abs() <= 2.0, "share sync_offset_ms must stay hand-out minus sound (~0 ms), got {offset:.2} ms");
    }
}

#[test]
fn webcam_smoothing_cap_applies_to_estimated_screen_time_against_voice() {
    let allowance_ms = DISPLAY_ALLOWANCE.as_secs_f64() * 1000.0;
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mic_sink = SinkId(162);
    let cam_sink = SinkId(163);

    let mut clocks = SimClocks::new(epoch);
    // 5 ms network + 20.5 ms delay + 10 ms output lead + 6.5 ms Opus = 42.0 ms voice delay.
    let mut mic = SimAudio::microphone(mic_sink, origin);
    mic.network_ms = 5.0;
    mic.natural_delay_ms = 20.5;
    mic.current_delay_ms = 20.5;
    mic.output_lead_ms = 10.0;
    clocks.add_audio(mic);
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);

    // 30 fps webcam with 120 ms jitter and 4 ms decode + 2 ms network: voice heard at 42.0 ms, so
    // the 60 ms estimated-screen-time cap sits at 102.0 ms on screen = 69.0 ms at hand-out.
    let mut rng = Rng(0x6a09_e667_f3bc_c908);
    let mut frames = make_frames(
        FrameSpec { network_ms: 2.0, ..steady_spec(360, 30.0, 200.0, 4.0, origin) },
        |_| rng.unit() * 120.0,
    );
    for i in 1..frames.len() {
        let floor = frames[i - 1].decoded_ms + 0.5;
        if frames[i].decoded_ms < floor {
            frames[i].decoded_ms = floor;
        }
    }

    let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 13_000.0, &[], |_, _, _| {});
    let mic = &clocks.audio[&mic_sink];
    assert_eq!(mic.hold_calls, 0, "voice must never be held");
    assert_eq!(mic.current_delay_ms, 20.5, "voice delay must be unchanged");

    let mut capped_count = 0usize;
    let mut immediate_count = 0usize;
    let mut early_screen_lags = Vec::new();
    // A picture handed out the hand-out spacing (12 ms at 30 fps) after the one before waited for
    // the screen beyond its smoothing: by that spacing at most past the cap, or past its decode
    // when it was decoded beyond the cap.
    let mut spaced_count = 0usize;
    let mut previous: Option<f64> = None;
    for &(id, cap, p) in &presented {
        let heard = mic.heard_local_ms(cap);
        let decoded = frames[id as usize].decoded_ms;
        let screen_lag = (p + allowance_ms) - heard;
        let wait = p - decoded;
        let spaced = previous.is_some_and(|before| (p - before - 12.0).abs() < 0.01);
        previous = Some(p);
        if wait < 1.0 {
            immediate_count += 1;
        } else if spaced {
            spaced_count += 1;
            let at_decode = (decoded + allowance_ms) - heard;
            assert!(screen_lag <= at_decode.max(60.0) + 12.0 + 0.05, "frame {id} spaced to {screen_lag:.2} ms behind voice");
        } else {
            capped_count += 1;
            assert!(
                screen_lag <= 60.05,
                "frame {id} held to estimated screen lag {screen_lag:.2} ms behind voice (> 60 ms cap), wait={wait:.2} ms"
            );
        }
        if p >= 1_700.0 && decoded <= heard + 60.0 - allowance_ms - 10.0 {
            early_screen_lags.push(screen_lag);
        }
    }
    eprintln!("webcam_screen_cap: capped={capped_count}, immediate={immediate_count}, spaced={spaced_count}");
    let early_med_screen_lag = percentile(early_screen_lags, 0.50);
    assert!(capped_count > 50 && immediate_count > 20, "expected both capped and immediate pictures");
    assert!(
        (55.0..=60.05).contains(&early_med_screen_lag),
        "early pictures were not smoothed up to the 60 ms estimated-screen-time cap (early_med_screen_lag={early_med_screen_lag:.2} ms)"
    );
}

#[test]
fn sound_hold_smoother_decays_at_its_time_constant_when_frames_arrive_more_than_100_ms_apart() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let audio_sink = SinkId(150);
    let video_sink = SinkId(151);

    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);

    // Frame 0 decodes slowly (400 ms), establishing an initial audio hold well above the 40 ms
    // floor. Subsequent key frames arrive 1005 ms apart with fast 5 ms decodes (needed hold 0 ms),
    // so 100 ms hold refreshes fire 10 times between each pair of frames.
    let mut frames = Vec::new();
    let push_frame = |frames: &mut Vec<SimFrame>, id: u64, capture_ms: f64, decode_ms: f64| {
        let arrival_ms = capture_ms + 20.0;
        let decoded_ms = arrival_ms + decode_ms;
        let rtp_time = 900_000u32.wrapping_add((capture_ms * 90.0).round() as u32);
        frames.push(SimFrame {
            id,
            capture_ms,
            arrival_ms,
            decoded_ms,
            decode_ms,
            key: true,
            rtp_time,
            capture_time: Some(shift_ms(origin, capture_ms)),
            width: 1920,
            height: 1080,
        });
    };
    push_frame(&mut frames, 0, 200.0, 400.0); // decoded at 620 ms
    for i in 1..=6u64 {
        let decoded_ms = 620.0 + (i as f64) * 1_005.0;
        let capture_ms = decoded_ms - 25.0; // network 20 ms + decode 5 ms
        push_frame(&mut frames, i, capture_ms, 5.0);
    }

    let mut hold_after_frame: Vec<(u64, f64, usize)> = Vec::new();
    let mut next_sample = 0usize;
    let sample_times = [621.0, 1_626.0, 2_631.0, 3_636.0];
    drive(&mut core, &mut clocks, video_sink, &frames, 7_000.0, &sample_times, |now_ms, _, clocks| {
        if next_sample < sample_times.len() && now_ms >= sample_times[next_sample] {
            let audio = &clocks.audio[&audio_sink];
            hold_after_frame.push((next_sample as u64, audio.hold_ms, audio.hold_calls));
            next_sample += 1;
        }
    });

    assert_eq!(hold_after_frame.len(), 4);
    let (initial_hold, initial_calls) = (hold_after_frame[0].1, hold_after_frame[0].2);
    let (after_one_step, calls_after_one) = (hold_after_frame[1].1, hold_after_frame[1].2);
    let after_two_steps = hold_after_frame[2].1;
    let after_three_steps = hold_after_frame[3].1;
    // With HOLD_FALL_TAU_US = 500 ms and dt = 1005 ms, one step toward 0 leaves
    // initial_hold * exp(-1005 / 500), and the second step drops below the 40 ms floor to 0.
    let expected_after_one = initial_hold * (-1_005.0_f64 / 500.0).exp();
    eprintln!(
        "low_fps_hold_decay: initial={initial_hold:.2} ms, after_1005ms={after_one_step:.2} ms (expected ~{expected_after_one:.2} ms), after_2010ms={after_two_steps:.2} ms, after_3015ms={after_three_steps:.2} ms, refreshes={}",
        calls_after_one - initial_calls,
    );
    assert!(initial_hold > 300.0, "expected large initial hold, got {initial_hold:.2} ms");
    assert!(
        calls_after_one - initial_calls >= 9,
        "expected ~10 hold refreshes during the 1005 ms interval, got {}",
        calls_after_one - initial_calls,
    );
    assert!(
        (after_one_step - expected_after_one).abs() <= 5.0,
        "after 1005 ms, hold was {after_one_step:.2} ms; expected ~{expected_after_one:.2} ms at tau=500 ms",
    );
    assert_eq!(
        after_two_steps, 0.0,
        "after 2010 ms, hold should have dropped below the 40 ms floor to 0, got {after_two_steps:.2} ms",
    );
}

#[test]
fn blocked_lease_drop_on_presenter_thread_does_not_hang_stats_remove_sink_or_stop() {
    use std::sync::Condvar;
    use super::{COMMAND_DEADLINE, FramePayload, PayloadOutput, PresenterLoop};

    struct DropGate {
        state: Mutex<(bool, bool)>, // (entered_drop, release)
        cond: Condvar,
    }

    impl DropGate {
        fn new() -> Arc<Self> {
            Arc::new(DropGate { state: Mutex::new((false, false)), cond: Condvar::new() })
        }

        fn wait_entered(&self, timeout: Duration) -> bool {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = self.cond.wait_timeout_while(guard, timeout, |s| !s.0).unwrap_or_else(|e| e.into_inner());
            guard.0
        }

        fn release(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.1 = true;
            self.cond.notify_all();
        }
    }

    struct ReleaseOnDrop(Arc<DropGate>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    struct BlockingPayload {
        meta: FrameMeta,
        gate: Option<Arc<DropGate>>,
    }

    impl FramePayload for BlockingPayload {
        fn meta(&self) -> FrameMeta {
            self.meta
        }
    }

    impl Drop for BlockingPayload {
        fn drop(&mut self) {
            if let Some(gate) = &self.gate {
                let mut guard = gate.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.0 = true;
                gate.cond.notify_all();
                let _ = gate.cond.wait_timeout_while(guard, Duration::from_secs(15), |s| !s.1);
            }
        }
    }

    struct KeepOutput(Vec<BlockingPayload>);
    impl PayloadOutput<BlockingPayload> for KeepOutput {
        fn present(&mut self, handout: Handout<BlockingPayload>) {
            self.0.push(handout.payload);
        }
        fn sink_removed(&mut self, _sink: SinkId) {}
    }

    let gate = DropGate::new();
    let _release_guard = ReleaseOnDrop(gate.clone());
    let epoch = Instant::now();
    let sync = SyncInputs { played: PlayedClocks::new(4), reports: SenderReports::default() };
    let presenter = PresenterLoop::start(Box::new(KeepOutput(Vec::new())), sync, epoch).unwrap();
    let (tx, wake) = presenter.add_sink(SinkId(1), Follow::Own);
    assert_eq!(presenter.stats().len(), 1);

    // Push two already-due pictures in one batch before waking the presenter thread: the newer
    // picture supersedes the older one inside `Core::drain_sink`, dropping the older payload's
    // lease directly on the presenter thread and blocking it inside `Drop::drop`.
    let now = Instant::now();
    let old = BlockingPayload {
        meta: FrameMeta {
            key: true,
            rtp_time: 0,
            capture_time: None,
            arrival: now.checked_sub(Duration::from_millis(50)).unwrap_or(epoch),
            decoded: now.checked_sub(Duration::from_millis(50)).unwrap_or(epoch),
            decode_time: Duration::from_millis(1),
            width: 320,
            height: 180,
        },
        gate: Some(gate.clone()),
    };
    let newer = BlockingPayload {
        meta: FrameMeta {
            key: false,
            rtp_time: 1_800,
            capture_time: None,
            arrival: now.checked_sub(Duration::from_millis(30)).unwrap_or(epoch),
            decoded: now.checked_sub(Duration::from_millis(30)).unwrap_or(epoch),
            decode_time: Duration::from_millis(1),
            width: 320,
            height: 180,
        },
        gate: None,
    };
    tx.try_send(old).unwrap();
    tx.try_send(newer).unwrap();
    wake.wake();
    assert!(gate.wait_entered(Duration::from_secs(5)), "presenter thread never entered the blocking lease drop");

    // While the presenter thread is blocked in the lease's drop, `stats`, `sink_stats`,
    // `remove_sink`, and `stop` must each return well before the 15 s drop block (within 8x the
    // 250 ms command deadline) instead of hanging the caller.
    let call_bound = COMMAND_DEADLINE * 8;

    let (stats_tx, stats_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let began = Instant::now();
        let rows = presenter.stats();
        let _ = stats_tx.send((presenter, rows, began.elapsed()));
    });
    let (presenter, rows, stats_elapsed) = stats_rx
        .recv_timeout(call_bound)
        .expect("Presenter::stats blocked past its deadline bound while presenter thread was stuck in a lease drop");
    assert!(rows.is_empty(), "timed-out stats should omit presenter rows, got {rows:?}");
    assert!(stats_elapsed < call_bound, "stats took {stats_elapsed:?}");

    let (one_tx, one_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let began = Instant::now();
        let row = presenter.sink_stats(SinkId(1));
        let _ = one_tx.send((presenter, row, began.elapsed()));
    });
    let (presenter, row, one_elapsed) = one_rx
        .recv_timeout(call_bound)
        .expect("Presenter::sink_stats blocked past its deadline bound while presenter thread was stuck in a lease drop");
    assert!(row.is_none(), "timed-out sink_stats should return None, got {row:?}");
    assert!(one_elapsed < call_bound, "sink_stats took {one_elapsed:?}");

    let (rm_tx, rm_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let began = Instant::now();
        presenter.remove_sink(SinkId(1));
        let _ = rm_tx.send((presenter, began.elapsed()));
    });
    let (presenter, rm_elapsed) = rm_rx
        .recv_timeout(call_bound)
        .expect("Presenter::remove_sink blocked past its deadline bound while presenter thread was stuck in a lease drop");
    assert!(rm_elapsed < call_bound, "remove_sink took {rm_elapsed:?}");

    let (stop_tx, stop_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let began = Instant::now();
        presenter.stop();
        let _ = stop_tx.send(began.elapsed());
    });
    let stop_elapsed = stop_rx
        .recv_timeout(call_bound)
        .expect("Presenter::stop blocked past its deadline bound while presenter thread was stuck in a lease drop");
    assert!(stop_elapsed < call_bound, "stop took {stop_elapsed:?}");

    // Unblock the drop so the background presenter thread exits cleanly.
    gate.release();
}

#[test]
fn reading_one_sinks_stats_at_failure_leaves_other_sinks_window_unchanged() {
    use super::{FramePayload, PayloadOutput, PresentStats, PresenterLoop};

    // Part 1: driven-clock check on `Core`, covering `presented_fps`, `buffer_delay_ms`, and
    // `Follow::Sound` `sync_offset_ms` with zero dependence on wall-clock speed.
    let run_core = |read_sink_a: bool| -> (Option<PresentStats>, PresentStats) {
        let epoch = Instant::now();
        let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let audio_sink = SinkId(10);
        let sink_a = SinkId(1);
        let sink_b = SinkId(2);

        let mut clocks = SimClocks::new(epoch);
        clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
        let mut core: Core<u64> = Core::new(epoch, MAX_QUEUED);
        core.add_sink(sink_a, Follow::Own, epoch);
        core.add_sink(sink_b, Follow::Sound { audio: audio_sink }, epoch);

        // Both sinks' pictures come at the same moments, the first sink's before the second's.
        let frames = make_frames(steady_spec(6, 30.0, 200.0, 5.0, origin), |_| 0.0);
        let arrivals = frames.iter().flat_map(|f| {
            let meta = f.meta(epoch);
            [
                (sink_a, FrameMeta { capture_time: None, width: 640, height: 360, ..meta }, f.id),
                (sink_b, FrameMeta { width: 1280, height: 720, ..meta }, f.id),
            ]
        });
        run_core(&mut core, &mut clocks, arrivals, &[], 600.0, |_, _, _| {}, |_, _| {});

        let end = epoch + Duration::from_millis(600);
        let a_at_failure = if read_sink_a {
            assert!(core.sink_stats(SinkId(999), end).is_none());
            core.sink_stats(sink_a, end)
        } else {
            None
        };
        let rows = core.stats(end);
        let b_next = rows.into_iter().find(|row| row.sink == sink_b).expect("sink_b row");
        (a_at_failure, b_next)
    };

    let (_, baseline_b) = run_core(false);
    let (a_fail, after_read_b) = run_core(true);
    let a_fail = a_fail.expect("sink_a stats at failure");
    assert_eq!(a_fail.frames_presented, 6);
    assert!(baseline_b.frames_presented >= 3, "baseline_b={baseline_b:?}");
    assert!(baseline_b.presented_fps > 0.0, "baseline_b={baseline_b:?}");
    assert!(baseline_b.buffer_delay_ms.is_some(), "baseline_b={baseline_b:?}");
    assert!(baseline_b.sync_offset_ms.is_some(), "baseline_b={baseline_b:?}");
    assert_eq!(
        after_read_b, baseline_b,
        "reading sink_a altered sink_b's stats window: after={after_read_b:?}, baseline={baseline_b:?}"
    );

    // Part 2: `PresenterLoop::sink_stats` command routing on `Follow::Own` (no real-time
    // `STALE_PLAYED` window dependency).
    struct PlainPayload {
        meta: FrameMeta,
    }
    impl FramePayload for PlainPayload {
        fn meta(&self) -> FrameMeta {
            self.meta
        }
    }

    struct NotifyOutput(mpsc::Sender<u64>);
    impl PayloadOutput<PlainPayload> for NotifyOutput {
        fn present(&mut self, handout: Handout<PlainPayload>) {
            let _ = self.0.send(handout.frame);
        }
        fn sink_removed(&mut self, _sink: SinkId) {}
    }

    let epoch = Instant::now();
    let sink_a = SinkId(1);
    let sink_b = SinkId(2);
    let (presented_tx, presented_rx) = mpsc::channel();
    let sync = SyncInputs { played: PlayedClocks::new(4), reports: SenderReports::default() };
    let presenter = PresenterLoop::start(Box::new(NotifyOutput(presented_tx)), sync, epoch).unwrap();
    let (tx_a, wake_a) = presenter.add_sink(sink_a, Follow::Own);
    let (tx_b, wake_b) = presenter.add_sink(sink_b, Follow::Own);
    assert_eq!(presenter.stats().len(), 2);

    for i in 0..3u32 {
        let now = Instant::now();
        let arrival = now.checked_sub(Duration::from_millis(40)).unwrap_or(epoch);
        let decoded = now.checked_sub(Duration::from_millis(30)).unwrap_or(epoch);
        tx_a.try_send(PlainPayload {
            meta: FrameMeta {
                key: i == 0,
                rtp_time: i * 3_000,
                capture_time: None,
                arrival,
                decoded,
                decode_time: Duration::from_millis(5),
                width: 640,
                height: 360,
            },
        })
        .unwrap();
        wake_a.wake();
        let _ = presented_rx.recv_timeout(Duration::from_secs(2)).expect("sink_a frame presented");

        tx_b.try_send(PlainPayload {
            meta: FrameMeta {
                key: i == 0,
                rtp_time: i * 3_000,
                capture_time: None,
                arrival,
                decoded,
                decode_time: Duration::from_millis(5),
                width: 1280,
                height: 720,
            },
        })
        .unwrap();
        wake_b.wake();
        let _ = presented_rx.recv_timeout(Duration::from_secs(2)).expect("sink_b frame presented");
    }

    assert!(presenter.sink_stats(SinkId(999)).is_none());
    let loop_a = presenter.sink_stats(sink_a).expect("sink_a stats via PresenterLoop");
    assert_eq!(loop_a.frames_presented, 3);
    let rows = presenter.stats();
    let loop_b = rows.into_iter().find(|row| row.sink == sink_b).expect("sink_b row via PresenterLoop");
    presenter.stop();
    assert_eq!(loop_b.frames_presented, 3);
    assert!(loop_b.presented_fps > 0.0, "sink_b lost presented_fps after PresenterLoop::sink_stats: {loop_b:?}");
    assert!(loop_b.buffer_delay_ms.is_some(), "sink_b lost buffer_delay_ms after PresenterLoop::sink_stats: {loop_b:?}");
}

#[test]
fn abandoned_presenter_tells_output_nothing_after_stop_times_out_and_drops_remaining_leases() {
    use std::sync::{
        Condvar,
        atomic::{AtomicUsize, Ordering},
    };
    use super::{FramePayload, PayloadOutput, PresenterLoop};

    struct DropGate {
        state: Mutex<(bool, bool)>,
        cond: Condvar,
    }
    impl DropGate {
        fn new() -> Arc<Self> {
            Arc::new(DropGate { state: Mutex::new((false, false)), cond: Condvar::new() })
        }
        fn wait_entered(&self, timeout: Duration) -> bool {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = self.cond.wait_timeout_while(guard, timeout, |s| !s.0).unwrap_or_else(|e| e.into_inner());
            guard.0
        }
        fn release(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.1 = true;
            self.cond.notify_all();
        }
    }
    struct ReleaseOnDrop(Arc<DropGate>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    struct TrackedPayload {
        meta: FrameMeta,
        gate: Option<Arc<DropGate>>,
        live: Arc<AtomicUsize>,
    }
    impl TrackedPayload {
        fn new(meta: FrameMeta, gate: Option<Arc<DropGate>>, live: &Arc<AtomicUsize>) -> Self {
            live.fetch_add(1, Ordering::AcqRel);
            TrackedPayload { meta, gate, live: live.clone() }
        }
    }
    impl FramePayload for TrackedPayload {
        fn meta(&self) -> FrameMeta {
            self.meta
        }
    }
    impl Drop for TrackedPayload {
        fn drop(&mut self) {
            if let Some(gate) = &self.gate {
                let mut guard = gate.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.0 = true;
                gate.cond.notify_all();
                let _ = gate.cond.wait_timeout_while(guard, Duration::from_secs(15), |s| !s.1);
            }
            self.live.fetch_sub(1, Ordering::AcqRel);
        }
    }

    struct ObservedOutput {
        presented: Arc<AtomicUsize>,
        removed: Arc<Mutex<Vec<SinkId>>>,
        _exited: mpsc::Sender<()>,
    }
    impl PayloadOutput<TrackedPayload> for ObservedOutput {
        fn present(&mut self, _handout: Handout<TrackedPayload>) {
            self.presented.fetch_add(1, Ordering::AcqRel);
        }
        fn sink_removed(&mut self, sink: SinkId) {
            self.removed.lock().unwrap_or_else(|e| e.into_inner()).push(sink);
        }
    }

    let gate = DropGate::new();
    let _release_guard = ReleaseOnDrop(gate.clone());
    let live = Arc::new(AtomicUsize::new(0));
    let presented = Arc::new(AtomicUsize::new(0));
    let removed = Arc::new(Mutex::new(Vec::new()));
    let (exited_tx, exited_rx) = mpsc::channel();

    let epoch = Instant::now();
    let sync = SyncInputs { played: PlayedClocks::new(4), reports: SenderReports::default() };
    let output = ObservedOutput { presented: presented.clone(), removed: removed.clone(), _exited: exited_tx };
    let presenter = PresenterLoop::start(Box::new(output), sync, epoch).unwrap();
    let (tx1, wake1) = presenter.add_sink(SinkId(1), Follow::Own);
    let (tx2, wake2) = presenter.add_sink(SinkId(2), Follow::Own);
    assert_eq!(presenter.stats().len(), 2);

    let now = Instant::now();
    let meta = |rtp_time: u32, ago_ms: u64, key: bool| FrameMeta {
        key,
        rtp_time,
        capture_time: None,
        arrival: now.checked_sub(Duration::from_millis(ago_ms)).unwrap_or(epoch),
        decoded: now.checked_sub(Duration::from_millis(ago_ms)).unwrap_or(epoch),
        decode_time: Duration::from_millis(1),
        width: 320,
        height: 180,
    };

    // Keep one waiting picture in sink 2 so its lease must also be dropped on abandonment,
    // then supersede old with newer on sink 1 so the presenter blocks inside `old`'s Drop
    // while `newer` is poised to be handed to `output.present`.
    tx2.try_send(TrackedPayload::new(meta(0, 10, true), None, &live)).unwrap();
    wake2.wake();
    tx1.try_send(TrackedPayload::new(meta(0, 50, true), Some(gate.clone()), &live)).unwrap();
    tx1.try_send(TrackedPayload::new(meta(1_800, 30, false), None, &live)).unwrap();
    wake1.wake();
    assert!(gate.wait_entered(Duration::from_secs(5)), "presenter thread never entered blocking drop");

    // Queue removals and stop while the presenter thread is stuck; all hit the deadline and stop
    // abandons the presenter thread.
    presenter.remove_sink(SinkId(1));
    presenter.remove_sink(SinkId(2));
    presenter.stop();

    let presented_at_stop = presented.load(Ordering::Acquire);
    let removed_at_stop = removed.lock().unwrap_or_else(|e| e.into_inner()).clone();

    gate.release();
    assert!(
        matches!(exited_rx.recv_timeout(Duration::from_secs(5)), Err(mpsc::RecvTimeoutError::Disconnected)),
        "abandoned presenter thread never exited after unblocking"
    );

    let presented_after = presented.load(Ordering::Acquire);
    let removed_after = removed.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        presented_after, presented_at_stop,
        "abandoned presenter called present() after timed-out stop ({presented_at_stop} -> {presented_after})"
    );
    assert_eq!(
        removed_after, removed_at_stop,
        "abandoned presenter called sink_removed() after timed-out stop ({removed_at_stop:?} -> {removed_after:?})"
    );
    assert_eq!(live.load(Ordering::Acquire), 0, "abandoned presenter leaked payload leases");
}

#[test]
fn abandoned_presenter_releases_audio_holds_without_calling_output() {
    use std::sync::{
        Condvar,
        atomic::{AtomicUsize, Ordering},
    };
    use super::{FramePayload, PayloadOutput, PresenterLoop};

    struct DropGate {
        state: Mutex<(bool, bool)>,
        cond: Condvar,
    }
    impl DropGate {
        fn new() -> Arc<Self> {
            Arc::new(DropGate { state: Mutex::new((false, false)), cond: Condvar::new() })
        }
        fn wait_entered(&self, timeout: Duration) -> bool {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = self.cond.wait_timeout_while(guard, timeout, |s| !s.0).unwrap_or_else(|e| e.into_inner());
            guard.0
        }
        fn release(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.1 = true;
            self.cond.notify_all();
        }
    }
    struct ReleaseOnDrop(Arc<DropGate>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    struct BlockedPayload {
        meta: FrameMeta,
        gate: Option<Arc<DropGate>>,
    }
    impl FramePayload for BlockedPayload {
        fn meta(&self) -> FrameMeta {
            self.meta
        }
    }
    impl Drop for BlockedPayload {
        fn drop(&mut self) {
            if let Some(gate) = &self.gate {
                let mut guard = gate.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.0 = true;
                gate.cond.notify_all();
                let _ = gate.cond.wait_timeout_while(guard, Duration::from_secs(15), |s| !s.1);
            }
        }
    }

    struct SilentOutput {
        presented: Arc<AtomicUsize>,
        removed: Arc<AtomicUsize>,
        _exited: mpsc::Sender<()>,
    }
    impl PayloadOutput<BlockedPayload> for SilentOutput {
        fn present(&mut self, _handout: Handout<BlockedPayload>) {
            self.presented.fetch_add(1, Ordering::AcqRel);
        }
        fn sink_removed(&mut self, _sink: SinkId) {
            self.removed.fetch_add(1, Ordering::AcqRel);
        }
    }

    let gate = DropGate::new();
    let _release_guard = ReleaseOnDrop(gate.clone());
    let presented = Arc::new(AtomicUsize::new(0));
    let removed = Arc::new(AtomicUsize::new(0));
    let (exited_tx, exited_rx) = mpsc::channel();

    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let (audio_sink, video_sink) = (SinkId(711), SinkId(712));
    let clocks = PlayedClocks::new(1);
    let reports = SenderReports::default();
    let output = SilentOutput { presented: presented.clone(), removed: removed.clone(), _exited: exited_tx };
    let presenter = PresenterLoop::start(
        Box::new(output),
        SyncInputs { played: clocks.clone(), reports: reports.clone() },
        epoch,
    )
    .unwrap();
    let (tx, wake) = presenter.add_sink(video_sink, Follow::Sound { audio: audio_sink });
    let now = Instant::now();
    clocks.publish(0, audio_sink.0, Some(Played { rtp_time: 48_000, plays_at: now, delay: Duration::from_millis(40) }));
    reports.set(audio_sink, SenderReport { rtp_time: 48_000, ntp_time: origin, clock_rate: 48_000, received: now });
    let meta = |rtp_time: u32, ago_ms: u64, key: bool| FrameMeta {
        key,
        rtp_time,
        capture_time: Some(origin - Duration::from_millis(80)),
        arrival: now.checked_sub(Duration::from_millis(ago_ms)).unwrap_or(epoch),
        decoded: now.checked_sub(Duration::from_millis(ago_ms)).unwrap_or(epoch),
        decode_time: Duration::from_millis(1),
        width: 320,
        height: 180,
    };
    tx.try_send(BlockedPayload { meta: meta(90_000, 50, true), gate: Some(gate.clone()) }).unwrap();
    tx.try_send(BlockedPayload { meta: meta(91_800, 30, false), gate: None }).unwrap();
    wake.wake();
    assert!(gate.wait_entered(Duration::from_secs(5)), "presenter thread never entered blocking drop");
    assert!(clocks.held(0) > Duration::ZERO, "expected active audio hold before stop: {:?}", clocks.held(0));

    presenter.stop();
    let presented_at_stop = presented.load(Ordering::Acquire);
    let removed_at_stop = removed.load(Ordering::Acquire);

    gate.release();
    assert!(
        matches!(exited_rx.recv_timeout(Duration::from_secs(5)), Err(mpsc::RecvTimeoutError::Disconnected)),
        "abandoned presenter thread never exited"
    );
    assert_eq!(clocks.held(0), Duration::ZERO, "abandoned presenter stranded audio hold");
    assert_eq!(presented.load(Ordering::Acquire), presented_at_stop);
    assert_eq!(removed.load(Ordering::Acquire), removed_at_stop);
}

// ---- Repairs: pictures held behind a repaired one, and a blackout's catch-up -----------------

/// A picture `late_ms` late after a repair, with the pictures behind it waiting for it in the
/// packet buffer and decoded one after another, `decode_step_ms` apart, once it came.
fn repaired_late(frames: &mut [SimFrame], at: usize, late_ms: f64, decode_step_ms: f64) {
    let ready = frames[at].arrival_ms + late_ms;
    let mut k = 0usize;
    while at + k < frames.len() && frames[at + k].arrival_ms < ready {
        frames[at + k].arrival_ms = ready;
        frames[at + k].decoded_ms = ready + decode_step_ms * (k + 1) as f64;
        k += 1;
    }
    let mut j = at + k;
    while j < frames.len() && frames[j].decoded_ms < frames[j - 1].decoded_ms + decode_step_ms {
        frames[j].decoded_ms = frames[j - 1].decoded_ms + decode_step_ms;
        j += 1;
    }
}

#[test]
fn pictures_held_behind_a_repaired_one_are_spaced_by_the_lesser_of_12_ms_and_0_7_of_their_interval_and_the_skipped_count_as_late() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut wrong = Vec::new();
    for fps in [30.0_f64, 60.0, 120.0] {
        let sink = SinkId(301);
        let interval = 1000.0 / fps;
        let spacing = (0.7 * interval).min(12.0);
        let count = (3.0 * fps) as usize;
        // Picture `fps` (1 s in) comes 100 ms late; the pictures behind it were held in the packet
        // buffer and are decoded 1.9 ms apart (one decoder, serially) once it came: the last of
        // them just before the hand-out the spacing leaves it, and no other picture before that.
        let mut frames = make_frames(steady_spec(count, fps, 0.0, 2.0, origin), |_| 0.0);
        let late = fps as usize;
        repaired_late(&mut frames, late, 100.0, 1.9);
        let burst: Vec<u64> = (late..count).take_while(|i| frames[*i].arrival_ms == frames[late].arrival_ms).map(|i| i as u64).collect();

        let mut clocks = SimClocks::new(epoch);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(sink, Follow::Own, epoch);
        let presented = drive(&mut core, &mut clocks, sink, &frames, 3_300.0, &[], |_, _, _| {});
        let stats = core.stats(epoch + Duration::from_millis(3_300));

        let closest = presented.windows(2).map(|w| w[1].2 - w[0].2).fold(f64::MAX, f64::min);
        let newest = *burst.last().unwrap();
        let newest_shown = presented.iter().any(|(id, _, _)| *id == newest);
        // Before the repair, and once the delay it raised has settled (the last 200 ms), the
        // pictures go out one by one at their interval: the spacing holds none of them.
        let steady = presented
            .windows(2)
            .filter(|w| w[1].0 < late as u64 || w[0].1 >= 2_800.0)
            .all(|w| (w[1].2 - w[0].2 - interval).abs() < 0.5 && w[1].0 == w[0].0 + 1);
        println!(
            "{fps} fps: burst {burst:?}, handed out {:?}; dropped late {}; closest two hand-outs {closest:.2} ms (spacing {spacing:.2}); steady before and after: {steady}",
            presented.iter().filter(|(id, _, _)| burst.contains(id)).map(|(id, _, p)| (*id, (p * 10.0).round() / 10.0)).collect::<Vec<_>>(),
            stats[0].frames_dropped_late
        );
        if stats[0].frames_presented + stats[0].frames_dropped_late != count as u64 {
            wrong.push(format!("{fps} fps: presented {} + late {} != {count}", stats[0].frames_presented, stats[0].frames_dropped_late));
        }
        if closest < spacing - 0.01 {
            wrong.push(format!("{fps} fps: two hand-outs {closest:.2} ms apart"));
        }
        if !newest_shown || stats[0].frames_dropped_late == 0 || !steady {
            wrong.push(format!("{fps} fps: newest shown {newest_shown}, late {}, steady {steady}", stats[0].frames_dropped_late));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// When a sink's pictures are current again after `end_ms`, in ms after it: from the first
/// hand-out after which every picture's capture to hand-out is within one 60 Hz refresh of
/// `base_ms`.
fn current_again_after(presented: &[(u64, f64, f64)], base_ms: f64, end_ms: f64) -> Option<f64> {
    let after: Vec<(f64, f64)> =
        presented.iter().filter(|(_, _, p)| *p >= end_ms).map(|(_, cap, p)| (*p, (p - cap) - base_ms)).collect();
    (0..after.len()).find(|&i| after[i..].iter().all(|(_, extra)| *extra <= 1000.0 / 60.0 + 1.0)).map(|i| after[i].0 - end_ms)
}

fn median_latency(presented: &[(u64, f64, f64)], from_ms: f64, to_ms: f64) -> f64 {
    let mut values: Vec<f64> = presented.iter().filter(|(_, cap, _)| (from_ms..to_ms).contains(cap)).map(|(_, cap, p)| p - cap).collect();
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// A 500 ms blackout at `start_ms` (capture time) of a stream at `fps`: nothing arrives during
/// it; then the pictures of the blackout and those behind them complete as the node's
/// retransmissions come, `burst` pictures over 40 to 300 ms after its end (as the recorded
/// blackouts had them: 35 pictures of a 60 fps share).
fn blackout(frames: &mut [SimFrame], start_ms: f64, fps: f64, burst: usize) {
    let end_ms = start_ms + 500.0;
    let first = (start_ms * fps / 1000.0).round() as usize;
    for (k, f) in frames[first..first + burst].iter_mut().enumerate() {
        let ready = end_ms + 40.0 + 260.0 * k as f64 / (burst - 1) as f64;
        f.arrival_ms = ready;
        f.decoded_ms = ready + 3.0;
    }
}

#[test]
fn after_a_500_ms_blackout_the_catch_up_burst_leaves_the_delay_where_it_was_and_each_follow_is_current_within_500_ms() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let (start_ms, end_ms) = (6_000.0, 6_500.0);
    let mut wrong = Vec::new();

    // A 60 fps share held to its sound.
    {
        let audio_sink = SinkId(311);
        let video_sink = SinkId(312);
        let mut frames = make_frames(steady_spec(1_080, 60.0, 0.0, 3.0, origin), |_| 0.0);
        blackout(&mut frames, start_ms, 60.0, 35);
        let mut clocks = SimClocks::new(epoch);
        let mut audio = SimAudio::stream_audio(audio_sink, origin);
        audio.output_lead_ms = 12.0;
        clocks.add_audio(audio);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);
        let mut jitter_before = 0.0;
        let mut jitter_after_1s = 0.0;
        let mut sound_after_1s = 0.0;
        let mut max_hold_after: f64 = 0.0;
        let presented = drive(&mut core, &mut clocks, video_sink, &frames, 17_500.0, &[start_ms - 100.0, end_ms + 1_000.0], |now_ms, core, clocks| {
            let now = epoch + Duration::from_millis(now_ms as u64);
            if now_ms == start_ms - 100.0 {
                jitter_before = core.stats(now)[0].jitter_ms;
            }
            if now_ms == end_ms + 1_000.0 {
                jitter_after_1s = core.stats(now)[0].jitter_ms;
                sound_after_1s = clocks.audio[&audio_sink].current_delay_ms;
            }
            if now_ms >= end_ms {
                max_hold_after = max_hold_after.max(clocks.audio[&audio_sink].hold_ms);
            }
        });
        let base = median_latency(&presented, 4_000.0, start_ms - 100.0);
        let current = current_again_after(&presented, base, end_ms);
        println!(
            "share held to its sound: current again {current:?} ms after the end; jitter {jitter_before:.1} ms before, {jitter_after_1s:.1} ms 1 s after; sound's delay 1 s after {sound_after_1s:.1} ms; largest hold on the sound after the end {max_hold_after:.1} ms"
        );
        if !current.is_some_and(|c| c <= 500.0) {
            wrong.push(format!("share: current again {current:?} ms after the end"));
        }
        if jitter_after_1s > jitter_before + 2.0 {
            wrong.push(format!("share: jitter {jitter_after_1s:.1} ms 1 s after the end, {jitter_before:.1} before"));
        }
        if max_hold_after > 0.0 || sound_after_1s > 40.5 {
            wrong.push(format!("share: its sound held {max_hold_after:.1} ms, its delay {sound_after_1s:.1} ms 1 s after"));
        }
    }

    // A 30 fps webcam following its owner's voice.
    {
        let mic_sink = SinkId(313);
        let cam_sink = SinkId(314);
        let mut frames = make_frames(steady_spec(540, 30.0, 0.0, 5.0, origin), |_| 0.0);
        blackout(&mut frames, start_ms, 30.0, 18);
        let mut clocks = SimClocks::new(epoch);
        clocks.add_audio(SimAudio::microphone(mic_sink, origin));
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(cam_sink, Follow::Voice { mic: mic_sink }, epoch);
        let mut jitter_before = 0.0;
        let mut jitter_after_1s = 0.0;
        let presented = drive(&mut core, &mut clocks, cam_sink, &frames, 17_500.0, &[start_ms - 100.0, end_ms + 1_000.0], |now_ms, core, _| {
            let now = epoch + Duration::from_millis(now_ms as u64);
            if now_ms == start_ms - 100.0 {
                jitter_before = core.stats(now)[0].jitter_ms;
            }
            if now_ms == end_ms + 1_000.0 {
                jitter_after_1s = core.stats(now)[0].jitter_ms;
            }
        });
        let base = median_latency(&presented, 4_000.0, start_ms - 100.0);
        let current = current_again_after(&presented, base, end_ms);
        let hold_calls = clocks.audio[&mic_sink].hold_calls;
        println!(
            "webcam following its owner's voice: current again {current:?} ms after the end; jitter {jitter_before:.1} ms before, {jitter_after_1s:.1} ms 1 s after; holds asked of the voice {hold_calls}"
        );
        if !current.is_some_and(|c| c <= 500.0) {
            wrong.push(format!("webcam: current again {current:?} ms after the end"));
        }
        if jitter_after_1s > jitter_before + 2.0 {
            wrong.push(format!("webcam: jitter {jitter_after_1s:.1} ms 1 s after the end, {jitter_before:.1} before"));
        }
        if hold_calls != 0 {
            wrong.push(format!("webcam: the voice was asked to hold {hold_calls} times"));
        }
    }

    // A stream on its own timing.
    {
        let sink = SinkId(315);
        let mut frames = make_frames(steady_spec(1_080, 60.0, 0.0, 3.0, origin), |_| 0.0);
        blackout(&mut frames, start_ms, 60.0, 35);
        let mut clocks = SimClocks::new(epoch);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(sink, Follow::Own, epoch);
        let mut jitter_after_1s = 0.0;
        let presented = drive(&mut core, &mut clocks, sink, &frames, 17_500.0, &[start_ms - 100.0, end_ms + 1_000.0], |now_ms, core, _| {
            if now_ms == end_ms + 1_000.0 {
                jitter_after_1s = core.stats(epoch + Duration::from_millis(now_ms as u64))[0].jitter_ms;
            }
        });
        let base = median_latency(&presented, 4_000.0, start_ms - 100.0);
        let current = current_again_after(&presented, base, end_ms);
        println!("own timing: current again {current:?} ms after the end; jitter 1 s after {jitter_after_1s:.1} ms");
        if !current.is_some_and(|c| c <= 500.0) {
            wrong.push(format!("own timing: current again {current:?} ms after the end"));
        }
        if jitter_after_1s > 2.0 {
            wrong.push(format!("own timing: jitter {jitter_after_1s:.1} ms 1 s after the end"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A share's sound after its sender stalled 300 ms, as the audio playout plays it (a stereo share,
/// 128 kb/s, 20 ms frames, through a 20 ms path with 1 ms of jitter, pulled every 10 ms): each
/// change of the sound's lag from the sender to the ear, in ms after the stall's end, as how far
/// the lag then is above the lag before the stall; `None` while the stream has run dry and plays
/// nothing of the sender's. The raise is let go 2 s after the stall; the way down takes out pitch
/// periods (at most 15 % faster) and, where the sound has no clean period, a 20 ms frame at a
/// time. Music without clean periods, frames dropped only:
const MUSIC_AFTER_A_STALL: &[(f64, Option<f64>)] = &[
    (-400.0, Some(0.0)), (-230.0, None), (40.0, Some(270.0)), (2_640.0, Some(250.0)), (2_820.0, Some(230.0)),
    (3_120.0, Some(210.0)), (3_260.0, Some(208.6)), (3_270.0, Some(207.4)), (3_330.0, Some(187.4)), (3_590.0, Some(187.1)),
    (3_600.0, Some(185.6)), (3_610.0, Some(184.9)), (3_630.0, Some(164.9)), (3_730.0, Some(159.8)), (3_740.0, Some(154.5)),
    (3_750.0, Some(153.7)), (3_760.0, Some(153.4)), (3_820.0, Some(146.8)), (3_830.0, Some(142.9)), (3_840.0, Some(142.1)),
    (3_850.0, Some(141.9)), (3_910.0, Some(121.9)), (4_170.0, Some(101.9)), (4_470.0, Some(81.9)), (4_670.0, Some(61.9)),
    (4_850.0, Some(60.8)), (4_860.0, Some(59.3)), (4_980.0, Some(39.3)), (5_220.0, Some(19.3)), (5_630.0, Some(17.8)),
    (5_640.0, Some(16.8)), (6_020.0, Some(16.4)), (6_030.0, Some(15.0)), (6_040.0, Some(14.3)), (6_140.0, Some(13.5)),
    (6_150.0, Some(11.9)), (6_160.0, Some(11.6)), (6_260.0, Some(10.2)), (6_270.0, Some(8.6)),
];

/// Music with clean periods (notes): periods taken out and frames dropped, the steepest way down.
const NOTES_AFTER_A_STALL: &[(f64, Option<f64>)] = &[
    (-400.0, Some(0.0)), (-230.0, None), (40.0, Some(270.0)), (2_240.0, Some(265.7)), (2_250.0, Some(263.9)),
    (2_290.0, Some(261.4)), (2_300.0, Some(257.9)), (2_340.0, Some(257.0)), (2_350.0, Some(252.6)), (2_360.0, Some(251.8)),
    (2_400.0, Some(248.3)), (2_410.0, Some(245.8)), (2_450.0, Some(243.9)), (2_460.0, Some(239.7)), (2_500.0, Some(239.6)),
    (2_510.0, Some(235.2)), (2_520.0, Some(233.6)), (2_620.0, Some(213.6)), (2_640.0, Some(210.9)), (2_650.0, Some(207.5)),
    (2_690.0, Some(206.5)), (2_700.0, Some(202.2)), (2_710.0, Some(201.5)), (2_750.0, Some(197.8)), (2_760.0, Some(195.4)),
    (2_800.0, Some(192.4)), (2_810.0, Some(187.3)), (2_890.0, Some(167.3)), (2_930.0, Some(165.5)), (2_940.0, Some(159.2)),
    (3_000.0, Some(158.7)), (3_010.0, Some(151.9)), (3_020.0, Some(151.1)), (3_080.0, Some(145.1)), (3_090.0, Some(143.0)),
    (3_110.0, Some(123.0)), (3_210.0, Some(120.0)), (3_220.0, Some(116.9)), (3_260.0, Some(115.6)), (3_270.0, Some(111.3)),
    (3_280.0, Some(110.9)), (3_320.0, Some(107.0)), (3_330.0, Some(104.8)), (3_370.0, Some(102.6)), (3_380.0, Some(98.8)),
    (3_460.0, Some(78.8)), (3_500.0, Some(77.8)), (3_510.0, Some(69.7)), (3_570.0, Some(69.5)), (3_580.0, Some(61.1)),
    (3_590.0, Some(60.6)), (3_650.0, Some(53.0)), (3_660.0, Some(51.6)), (3_680.0, Some(31.6)), (3_760.0, Some(24.7)),
    (3_770.0, Some(22.5)), (3_830.0, Some(18.7)), (3_840.0, Some(15.7)), (3_880.0, Some(13.5)), (3_890.0, Some(8.9)),
];

/// The course's value `after_ms` after the stall's end.
fn course_at(course: &[(f64, Option<f64>)], after_ms: f64) -> Option<f64> {
    course.iter().rev().find(|(at, _)| *at <= after_ms).map_or(Some(0.0), |(_, excess)| *excess)
}

/// What a 60 fps share held to its sound did while the sound's delay came down after a stall.
struct WayDown {
    /// The longest a picture stayed on screen (between two hand-outs), in ms.
    longest_stay_ms: f64,
    dropped_late: u64,
    /// The offsets of the pictures from their sound when handed out, in ms (positive: the
    /// picture late): the earliest, and the latest with when it was (ms after the stall's end).
    earliest_ms: f64,
    latest_ms: f64,
    latest_at_ms: f64,
    /// The latest offset in each second from the start of the reading.
    latest_each_second_ms: Vec<f64>,
    /// How much faster than real time the picture's content went in its fastest second, and the
    /// sound's in its, in %.
    fastest_percent: f64,
    sound_fastest_percent: f64,
    largest_hold_ms: f64,
    handed_out: usize,
}

/// A 60 fps share held to a sound that follows `course` after a 300 ms sender stall ending at
/// `end_ms`; its pictures stalled too when `pictures_stall` (those due in the stall all come at
/// its end, decoded 2 ms apart, and the ones after them no sooner). Read from `from_ms` to
/// `to_ms` after the stall's end.
fn share_down_a_course(course: &[(f64, Option<f64>)], pictures_stall: bool, from_ms: f64, to_ms: f64) -> WayDown {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let (start_ms, end_ms): (f64, f64) = (6_000.0, 6_300.0);
    let until_ms = end_ms + 8_000.0;
    let audio_sink = SinkId(330);
    let video_sink = SinkId(331);
    let mut frames = make_frames(steady_spec((until_ms * 0.06) as usize, 60.0, 0.0, 3.0, origin), |_| 0.0);
    if pictures_stall {
        repaired_late(&mut frames, (start_ms * 0.06).round() as usize, end_ms - start_ms, 2.0);
    }
    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video_sink, Follow::Sound { audio: audio_sink }, epoch);
    // At each moment the simulation stopped at: the sound's delay, and how many pictures had been
    // dropped late. The sound's delay moves only at the course's own moments unless it is held.
    let mut seen: Vec<(f64, f64, u64)> = Vec::new();
    let mut largest_hold_ms: f64 = 0.0;
    // Whether a hold from the presenter has the sound above its course: it then moves by the
    // simulated playout's own rule until it is back on the course.
    let mut held = false;
    let scripted: Vec<f64> = course.iter().map(|(at, _)| end_ms + at).chain([end_ms + from_ms, end_ms + to_ms]).collect();
    let presented = drive(&mut core, &mut clocks, video_sink, &frames, until_ms, &scripted, |now_ms, core, clocks| {
        let audio = clocks.audio.get_mut(&audio_sink).unwrap();
        let excess = course_at(course, now_ms - end_ms);
        audio.silent = excess.is_none();
        if let Some(excess) = excess {
            audio.natural_delay_ms = 40.0 + excess;
            held = audio.hold_ms > audio.natural_delay_ms || (held && audio.current_delay_ms > audio.natural_delay_ms);
            if !held {
                audio.current_delay_ms = audio.natural_delay_ms;
            }
        }
        // The step to `now_ms` was taken before the course moved: take it again from where it is.
        audio.step_to(clocks.epoch, now_ms);
        let after = now_ms - end_ms;
        if (from_ms..to_ms).contains(&after) {
            largest_hold_ms = largest_hold_ms.max(audio.hold_ms);
        }
        let dropped = core.sink_stats(video_sink, at_ms(epoch, now_ms)).unwrap().frames_dropped_late;
        seen.push((now_ms, audio.current_delay_ms, dropped));
    });
    // What was seen last at `ms` or before.
    let seen_at = |ms: f64| seen[seen.partition_point(|(at, _, _)| *at <= ms).max(1) - 1];
    let audio = &clocks.audio[&audio_sink];
    let heard_ms = |capture_ms: f64, at_ms: f64| {
        let (_, delay, _) = seen_at(at_ms);
        capture_ms + OPUS_DECODE_DELAY.as_secs_f64() * 1000.0 + audio.network_ms + delay + audio.output_lead_ms
    };
    let within: Vec<&(u64, f64, f64)> =
        presented.iter().filter(|(_, _, p)| (end_ms + from_ms..end_ms + to_ms).contains(p)).collect();
    let longest_stay_ms = within.windows(2).map(|w| w[1].2 - w[0].2).fold(0.0, f64::max);
    let offsets: Vec<(f64, f64)> = within.iter().map(|(_, cap, p)| (p - end_ms, p - heard_ms(*cap, *p))).collect();
    let earliest_ms = offsets.iter().map(|(_, o)| *o).fold(f64::MAX, f64::min);
    let (latest_at_ms, latest_ms) = offsets.iter().copied().fold((0.0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
    let seconds = ((to_ms - from_ms) / 1000.0).ceil() as usize;
    let latest_each_second_ms = (0..seconds)
        .map(|s| {
            let from = from_ms + 1000.0 * s as f64;
            let of = offsets.iter().filter(|(at, _)| (from..from + 1000.0).contains(at)).map(|(_, o)| (o * 10.0).round() / 10.0);
            of.fold(f64::MIN, f64::max)
        })
        .collect();
    let fastest_percent = within
        .iter()
        .enumerate()
        .filter_map(|(i, first)| {
            let last = within[i..].iter().take_while(|q| q.2 <= first.2 + 1000.0).last()?;
            (last.2 - first.2 >= 900.0).then(|| ((last.1 - first.1) / (last.2 - first.2) - 1.0) * 100.0)
        })
        .fold(f64::MIN, f64::max);
    let (from, to) = ((end_ms + from_ms) as usize, (end_ms + to_ms) as usize);
    let sound_fastest_percent =
        (from..to - 1000).map(|i| (seen_at(i as f64).1 - seen_at(i as f64 + 1000.0).1) / 10.0).fold(f64::MIN, f64::max);
    let dropped_late = seen_at(end_ms + to_ms).2 - seen_at(end_ms + from_ms).2;
    WayDown {
        longest_stay_ms,
        dropped_late,
        earliest_ms,
        latest_ms,
        latest_at_ms,
        latest_each_second_ms,
        fastest_percent,
        sound_fastest_percent,
        largest_hold_ms,
        handed_out: within.len(),
    }
}

#[test]
fn a_share_held_to_its_sound_is_never_more_than_30_ms_from_it_from_1_s_after_a_sender_stall_until_1_s_after_the_sound_is_back_down() {
    // After a sender's stall the share's sound plays 270 ms later until the raise is let go, then
    // comes down; each picture is due when its sound plays, so the picture comes down with it. A
    // 20 ms frame dropped from the sound moves the dues 20 ms earlier, more than a 60 fps picture's
    // interval, so the picture then due is superseded and dropped as late; no picture stays on
    // screen while the sound goes on, and the picture never holds the sound up. Read from 1 s after
    // the stall (the sound playing again, 270 ms late) until 1 s after it is back down. While the
    // sound is 270 ms late a picture is due 328 ms after it is decoded, within the 24 pictures
    // (400 ms) a sink keeps waiting. On the way down a waiting picture's due is worked out again as
    // the sound drains, so that pictures stay within the 30 ms a share keeps at rest. These bounds
    // hold what the presenter does with this descent.
    let mut wrong = Vec::new();
    for (name, course, back_ms) in [("music", MUSIC_AFTER_A_STALL, 6_300.0), ("notes", NOTES_AFTER_A_STALL, 3_900.0)] {
        for pictures_stall in [false, true] {
            let down = share_down_a_course(course, pictures_stall, 1_000.0, back_ms + 1_000.0);
            let case = format!("{name}, pictures {}", if pictures_stall { "stalled too" } else { "steady" });
            println!(
                "{case}: {} pictures handed out, {} dropped late, the longest stay {:.1} ms; pictures {:.1} to {:.1} ms from their sound (the latest {:.0} ms after the stall's end; the latest of each second {:?}); fastest second {:.1} % fast against the sound's {:.1} %; largest hold on the sound {:.1} ms",
                down.handed_out,
                down.dropped_late,
                down.longest_stay_ms,
                down.earliest_ms,
                down.latest_ms,
                down.latest_at_ms,
                down.latest_each_second_ms,
                down.fastest_percent,
                down.sound_fastest_percent,
                down.largest_hold_ms
            );
            if down.longest_stay_ms > 2_000.0 / 60.0 + 1.0 {
                wrong.push(format!("{case}: a picture stayed {:.1} ms", down.longest_stay_ms));
            }
            if down.largest_hold_ms > 0.0 {
                wrong.push(format!("{case}: the sound held {:.1} ms", down.largest_hold_ms));
            }
            if down.earliest_ms < -30.0 || down.latest_ms > 30.0 {
                wrong.push(format!("{case}: pictures from {:.1} to {:.1} ms from their sound", down.earliest_ms, down.latest_ms));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn follow_sound_recomputes_live_due_when_audio_drains_without_new_video_frames() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let video = SinkId(401);
    let audio = SinkId(402);
    let mut clocks = SimClocks::new(epoch);
    let mut stream = SimAudio::stream_audio(audio, origin);
    stream.rtp_origin = 0;
    stream.last_played = Some(Played { rtp_time: 0, plays_at: epoch + Duration::from_millis(250), delay: Duration::from_millis(250) });
    clocks.add_audio(stream);
    clocks.extra_reports.insert(audio, SenderReport { rtp_time: 0, ntp_time: origin + OPUS_DECODE_DELAY, clock_rate: 48_000, received: epoch });

    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(video, Follow::Sound { audio }, epoch);
    let mut out = Vec::new();
    let meta = FrameMeta {
        key: true,
        rtp_time: 0,
        capture_time: Some(origin),
        arrival: epoch,
        decoded: epoch,
        decode_time: Duration::ZERO,
        width: 1280,
        height: 720,
    };
    core.push(video, meta, 1u64, &mut clocks, epoch, &mut out);
    core.poll(&mut clocks, epoch, &mut out);
    assert!(out.is_empty(), "picture must wait for 250 ms delayed audio");
    // While waiting, next_deadline must wake within 8 ms to track draining audio.
    let deadline = core.next_deadline().expect("waiting sound sink must have a deadline");
    assert!(deadline <= epoch + Duration::from_millis(8), "expected <= 8 ms poll cap, got {:?}", deadline - epoch);

    // No new video arrives; audio drains down so capture 0 plays at 50 ms instead of 250 ms.
    let at_50 = epoch + Duration::from_millis(50);
    clocks.audio.get_mut(&audio).unwrap().last_played = Some(Played { rtp_time: 0, plays_at: at_50, delay: Duration::from_millis(50) });
    core.poll(&mut clocks, at_50, &mut out);
    assert_eq!(out.len(), 1, "queued picture should be handed out immediately when audio drains");
    assert_eq!(out[0].payload, 1u64);
    assert_eq!(core.next_deadline(), None, "drained queue must have no deadline");
}

#[test]
fn glass_latency_defaults_to_33_ms_uses_30_sample_median_clamps_and_ignores_discarded() {
    use pylon_video_output::{DisplaySample, PresentationFeedback, PresentationFlags};

    let epoch = Instant::now();
    let glass = super::core::GlassLatency::new();
    assert_eq!(glass.allowance(), DISPLAY_ALLOWANCE);
    assert_eq!(glass.refresh_period(), None);

    // Discarded sample updates refresh period but does not affect glass allowance.
    glass.report(DisplaySample {
        sink: SinkId(1),
        frame: 1,
        handout: epoch,
        presented: epoch + Duration::from_millis(80),
        refresh_period: Some(Duration::from_micros(6_944)),
        discarded: true,
        flags: PresentationFlags::default(),
    });
    assert_eq!(glass.allowance(), DISPLAY_ALLOWANCE);
    assert_eq!(glass.refresh_period(), Some(Duration::from_micros(6_944)));

    // 30 samples of 18 ms latency replace the 33 ms default.
    for i in 0..30u64 {
        glass.report(DisplaySample {
            sink: SinkId(1),
            frame: i + 2,
            handout: epoch,
            presented: epoch + Duration::from_millis(18),
            refresh_period: None,
            discarded: false,
            flags: PresentationFlags::default(),
        });
    }
    assert_eq!(glass.allowance(), Duration::from_millis(18));

    // Extreme values clamp at 120 ms.
    for i in 0..30u64 {
        glass.report(DisplaySample {
            sink: SinkId(1),
            frame: i + 100,
            handout: epoch,
            presented: epoch + Duration::from_millis(250),
            refresh_period: None,
            discarded: false,
            flags: PresentationFlags::default(),
        });
    }
    assert_eq!(glass.allowance(), Duration::from_millis(120));
}

#[test]
fn glass_latency_rejects_non_positive_samples_clamps_refresh_and_tracks_per_sink() {
    use pylon_video_output::{DisplaySample, PresentationFeedback, PresentationFlags};

    let epoch = Instant::now();
    let glass = super::core::GlassLatency::new();
    let sample = |sink: SinkId, handout: Instant, presented: Instant, refresh_period: Option<Duration>| DisplaySample {
        sink,
        frame: 1,
        handout,
        presented,
        refresh_period,
        discarded: false,
        flags: PresentationFlags::default(),
    };

    // Samples where presented <= handout must be rejected (must not collapse allowance to 0 ms).
    glass.report(sample(SinkId(1), epoch + Duration::from_millis(10), epoch + Duration::from_millis(10), None));
    glass.report(sample(SinkId(1), epoch + Duration::from_millis(20), epoch + Duration::from_millis(5), None));
    assert_eq!(glass.allowance(), DISPLAY_ALLOWANCE);

    // Out-of-range refresh periods (below 1 ms or above 100 ms) must be ignored.
    glass.report(sample(SinkId(1), epoch, epoch + Duration::from_millis(15), Some(Duration::from_nanos(1))));
    assert_eq!(glass.refresh_period(), None);
    glass.report(sample(SinkId(1), epoch, epoch + Duration::from_millis(15), Some(Duration::from_millis(250))));
    assert_eq!(glass.refresh_period(), None);
    glass.report(sample(SinkId(1), epoch, epoch + Duration::from_millis(15), Some(Duration::from_micros(6_944))));
    assert_eq!(glass.refresh_period(), Some(Duration::from_micros(6_944)));

    // Per-sink tracking on mixed-Hz displays: SinkId(1) on 144 Hz / 15 ms and SinkId(2) on 60 Hz / 40 ms.
    glass.report(sample(SinkId(2), epoch, epoch + Duration::from_millis(40), Some(Duration::from_micros(16_667))));
    let mut core: Core<u64> = Core::with_glass(epoch, MAX_QUEUED, glass.clone());
    core.add_sink(SinkId(1), Follow::Own, epoch);
    core.add_sink(SinkId(2), Follow::Own, epoch);
    core.add_sink(SinkId(3), Follow::Own, epoch);
    assert_eq!(glass.allowance_for(SinkId(1)), Duration::from_millis(15));
    assert_eq!(glass.refresh_period_for(SinkId(1)), Some(Duration::from_micros(6_944)));
    assert_eq!(glass.allowance_for(SinkId(2)), Duration::from_millis(40));
    assert_eq!(glass.refresh_period_for(SinkId(2)), Some(Duration::from_micros(16_667)));
    // Sink without its own samples falls back to global.
    assert_eq!(glass.refresh_period_for(SinkId(3)), Some(Duration::from_micros(16_667)));

    // Removing a sink cleans up its per-sink entry.
    let mut clocks = SimClocks::new(epoch);
    assert!(core.remove_sink(SinkId(1), &mut clocks));
    assert_eq!(glass.refresh_period_for(SinkId(1)), Some(Duration::from_micros(16_667)));
}

#[test]
fn follow_voice_uses_measured_glass_allowance_and_ruling_72_caps_spacing_to_refresh() {
    use pylon_video_output::{DisplaySample, PresentationFeedback, PresentationFlags};

    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let glass = super::core::GlassLatency::new();
    // 144 Hz refresh (6944 us) and 10 ms measured glass latency.
    for i in 0..5u64 {
        glass.report(DisplaySample {
            sink: SinkId(1),
            frame: i,
            handout: epoch,
            presented: epoch + Duration::from_millis(10),
            refresh_period: Some(Duration::from_micros(6_944)),
            discarded: false,
            flags: PresentationFlags::default(),
        });
    }

    let video = SinkId(501);
    let mic = SinkId(502);
    let mut clocks = SimClocks::new(epoch);
    let mut stream = SimAudio::microphone(mic, origin);
    stream.rtp_origin = 0;
    stream.last_played = Some(Played { rtp_time: 0, plays_at: epoch + Duration::from_millis(100), delay: Duration::from_millis(25) });
    clocks.add_audio(stream);
    clocks.extra_reports.insert(mic, SenderReport { rtp_time: 0, ntp_time: origin + OPUS_DECODE_DELAY, clock_rate: 48_000, received: epoch });

    let mut core = Core::with_glass(epoch, MAX_QUEUED, glass);
    core.add_sink(video, Follow::Voice { mic }, epoch);
    let mut out = Vec::new();
    let meta = FrameMeta {
        key: true,
        rtp_time: 0,
        capture_time: Some(origin),
        arrival: epoch,
        decoded: epoch,
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(video, meta, 1u64, &mut clocks, epoch, &mut out);
    // With 10 ms glass latency, frame 1 is due at 100 - 10 = 90 ms (not 100 - 33 = 67 ms).
    core.poll(&mut clocks, epoch + Duration::from_millis(85), &mut out);
    assert!(out.is_empty(), "must wait until 90 ms under 10 ms glass allowance");
    core.poll(&mut clocks, epoch + Duration::from_millis(90), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].payload, 1u64);
    // Push frame 2 already due at 90 ms with a 16.667 ms RTP step so Ruling 72's
    // 0.7 * 6.944 ms (~4.86 ms) refresh spacing governs `next_deadline()`.
    let meta2 = FrameMeta {
        key: false,
        rtp_time: 1_500,
        capture_time: Some(origin),
        arrival: epoch + Duration::from_millis(17),
        decoded: epoch + Duration::from_millis(17),
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(video, meta2, 2u64, &mut clocks, epoch + Duration::from_millis(90), &mut out);
    let next = core.next_deadline().expect("frame 2 waiting");
    let spacing = next.saturating_duration_since(epoch + Duration::from_millis(90));
    assert!(spacing <= Duration::from_micros(5_000), "expected ~4.86 ms spacing at 144 Hz, got {spacing:?}");
}

#[test]
fn presenter_catches_output_panic_and_reports_panicked() {
    struct PanickingOutput;
    impl FrameOutput<DecodedFrame> for PanickingOutput {
        fn present(&mut self, _frame: PresentedFrame) {
            panic!("boom from output");
        }
        fn sink_removed(&mut self, _sink: SinkId) {}
    }

    let epoch = Instant::now();
    let presenter = Presenter::start(
        Box::new(PanickingOutput),
        SyncInputs { played: PlayedClocks::new(1), reports: SenderReports::default() },
        epoch,
    )
    .unwrap();
    assert!(!presenter.panicked());
    let sink = SinkId(601);
    let tx = presenter.add_sink(sink, Follow::Own);
    tx.try_send(empty_picture(sink, 1, true, 0, None, epoch, None)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !presenter.panicked() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(presenter.panicked(), "presenter must catch unwind and report panicked()");
    presenter.stop();
}

#[test]
fn a_presenter_that_panicked_holds_no_sound_any_more() {
    /// Notes the hold on the sound as it is when the first picture comes, then panics.
    struct PanickingOutput(PlayedClocks, mpsc::Sender<Duration>);
    impl FrameOutput<DecodedFrame> for PanickingOutput {
        fn present(&mut self, _frame: PresentedFrame) {
            let _ = self.1.send(self.0.held(0));
            panic!("boom from output");
        }
        fn sink_removed(&mut self, _sink: SinkId) {}
    }

    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let (audio_sink, video_sink) = (SinkId(611), SinkId(612));
    let clocks = PlayedClocks::new(1);
    let reports = SenderReports::default();
    let (held_tx, held) = mpsc::channel();
    let presenter = Presenter::start(
        Box::new(PanickingOutput(clocks.clone(), held_tx)),
        SyncInputs { played: clocks.clone(), reports: reports.clone() },
        epoch,
    )
    .unwrap();
    let tx = presenter.add_sink(video_sink, Follow::Sound { audio: audio_sink });
    // The sound of the moment `origin` plays now; the picture was captured 80 ms before it, so the
    // sound is asked to wait for the pictures, and the picture is due at once.
    let now = Instant::now();
    clocks.publish(0, audio_sink.0, Some(Played { rtp_time: 48_000, plays_at: now, delay: Duration::from_millis(40) }));
    reports.set(audio_sink, SenderReport { rtp_time: 48_000, ntp_time: origin, clock_rate: 48_000, received: now });
    tx.try_send(empty_picture(video_sink, 1, true, 90_000, Some(origin - Duration::from_millis(80)), now, None)).unwrap();

    let held_before = held.recv_timeout(Duration::from_secs(2)).expect("the picture reached the output");
    assert!(held_before > Duration::from_millis(40), "the sound was held before the panic: {held_before:?}");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !presenter.panicked() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(presenter.panicked());
    // Whoever learns of the panic finds the sound let go.
    assert_eq!(clocks.held(0), Duration::ZERO);
    presenter.stop();
}

#[test]
fn a_lasting_rise_of_the_paths_latency_freezes_the_picture_once_and_not_again_when_the_lower_latency_is_forgotten() {
    // From picture 180 (3 s in) on, every picture takes `rise_ms` longer to come, and so does a
    // share's sound: one path. The rise itself freezes the picture for its own length. The pictures
    // from before it leave the 5 s window of the delay's estimate 5 s later, which must change
    // nothing on screen: the delay learnt meanwhile is the rise, now part of the path.
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let (audio_sink, video_sink) = (SinkId(340), SinkId(341));
    let interval = 1000.0 / 60.0;
    let rise_at_ms = 3_023.0;
    let mut wrong = Vec::new();
    for with_sound in [false, true] {
        for rise_ms in [40.0, 100.0, 200.0] {
            for noise_ms in [0.0, 8.0] {
                let mut clocks = SimClocks::new(epoch);
                let mut core = Core::new(epoch, MAX_QUEUED);
                let follow = if with_sound { Follow::Sound { audio: audio_sink } } else { Follow::Own };
                clocks.add_audio(SimAudio::stream_audio(audio_sink, origin));
                core.add_sink(video_sink, follow, epoch);
                let mut rng = Rng(0x5eed_cafe_1234_5678);
                let frames = make_frames(steady_spec(900, 60.0, 0.0, 3.0, origin), |i| {
                    (if i >= 180 { rise_ms } else { 0.0 }) + rng.unit() * noise_ms
                });
                let mut largest_hold_ms = 0.0_f64;
                let presented = drive(&mut core, &mut clocks, video_sink, &frames, 15_500.0, &[rise_at_ms], |now_ms, _, clocks| {
                    let audio = clocks.audio.get_mut(&audio_sink).unwrap();
                    if now_ms == rise_at_ms {
                        audio.network_ms += rise_ms;
                    }
                    if now_ms >= rise_at_ms + 1_000.0 {
                        largest_hold_ms = largest_hold_ms.max(audio.hold_ms);
                    }
                });
                let longest = |from_ms: f64| {
                    let stays = presented.windows(2).filter(|w| w[0].2 >= from_ms).map(|w| (w[1].2 - w[0].2, w[0].2));
                    stays.fold((0.0, 0.0), |a: (f64, f64), b| if b.0 > a.0 { b } else { a })
                };
                let (stay_ms, stay_at) = longest(rise_at_ms + 1_000.0);
                // By then every picture in the window came after the rise.
                let (settled_ms, _) = longest(rise_at_ms + 6_000.0);
                let dropped = core.sink_stats(video_sink, at_ms(epoch, 15_500.0)).unwrap().frames_dropped_late;
                let case = format!("{} + {rise_ms} ms, noise {noise_ms} ms", if with_sound { "following its sound" } else { "own timing" });
                println!("{case}: from 1 s after the rise the longest stay {stay_ms:.1} ms (at {stay_at:.0} ms), from 6 s after {settled_ms:.1} ms; largest hold on the sound {largest_hold_ms:.1} ms; {dropped} dropped late");
                if stay_ms > 2.0 * interval {
                    wrong.push(format!("{case}: a picture stayed {stay_ms:.1} ms at {stay_at:.0} ms"));
                }
                // Lowered below what the noise calls for, the delay would let pictures come late.
                if settled_ms > interval + 2.0 {
                    wrong.push(format!("{case}: a picture stayed {settled_ms:.1} ms once settled"));
                }
                if largest_hold_ms > 0.0 {
                    wrong.push(format!("{case}: the sound was held {largest_hold_ms:.1} ms"));
                }
                if dropped > 0 || presented.len() != frames.len() {
                    wrong.push(format!("{case}: {} of {} handed out, {dropped} dropped late", presented.len(), frames.len()));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn jitter_and_repairs_without_a_long_gap_are_answered_as_they_are_today() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    // 30 ms of uniform jitter on each picture, as the measured jitter row (order kept).
    let mut rng = Rng(0x5eed_cafe_1234_5678);
    let jittery = make_frames(FrameSpec { rtp_origin: 10_000, ..steady_spec(600, 60.0, 0.0, 3.0, origin) }, |_| rng.unit() * 30.0);
    // A 100 ms repair every 1.2 s, with the pictures behind each decoded 2 ms apart.
    let mut repaired = make_frames(steady_spec(2_400, 60.0, 0.0, 2.0, origin), |_| 0.0);
    let mut at = 72;
    while at < 2_380 {
        repaired_late(&mut repaired, at, 100.0, 2.0);
        at += 72;
    }
    let mut rows = Vec::new();
    for (name, frames, until) in [("jitter 30 ms", &jittery, 10_500.0), ("100 ms repairs every 1.2 s", &repaired, 40_500.0)] {
        let sink = SinkId(320);
        let mut clocks = SimClocks::new(epoch);
        let mut core = Core::new(epoch, MAX_QUEUED);
        core.add_sink(sink, Follow::Own, epoch);
        let mut max_jitter: f64 = 0.0;
        let mut next_s = 1.0;
        let presented = drive(&mut core, &mut clocks, sink, frames, until, &every(1_000.0, 1_000.0, until), |now_ms, core, _| {
            if now_ms >= next_s * 1000.0 {
                max_jitter = max_jitter.max(core.stats(epoch + Duration::from_millis(now_ms as u64))[0].jitter_ms);
                next_s += 1.0;
            }
        });
        println!("{name}: largest jitter {max_jitter:.1} ms, {} handed out of {}", presented.len(), frames.len());
        rows.push(max_jitter);
    }
    // The figures as the timing core gives them today.
    assert!((24.0..=32.0).contains(&rows[0]), "{rows:?}");
    assert!((50.0..=60.0).contains(&rows[1]), "{rows:?}");
}

// ---- An output written against the interface crate alone, behind the real timing core ---------

/// The core's driven time as the counting output reads it: the wall clock is `origin` at `epoch`.
#[derive(Clone)]
struct CoreClock {
    now: Arc<Mutex<Instant>>,
    epoch: Instant,
    origin: SystemTime,
}

impl pylon_video_count::Clock for CoreClock {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    fn wall(&self) -> SystemTime {
        self.origin + self.now().duration_since(self.epoch)
    }
}

#[test]
fn the_timing_core_drives_the_counting_output_to_the_presenters_own_counts_and_sizes() {
    use super::{FrameOutputAdapter, FramePayload, PayloadOutput};

    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core: Core<DecodedFrame> = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(3);
    core.add_sink(sink, Follow::Own, epoch);
    let clock = CoreClock { now: Arc::new(Mutex::new(epoch)), epoch, origin };
    let (counting, counts) = pylon_video_count::CountingOutput::with_clock(epoch, clock.clone());
    let mut output = FrameOutputAdapter(Box::new(counting));

    // 180 pictures at 60 a second, 60..66 held back by a 110 ms repair and arriving together (the
    // presenter drops the ones superseded as late), and from picture 120 on a smaller size.
    let mut frames = make_frames(steady_spec(180, 60.0, 0.0, 3.0, origin), |_| 0.0);
    let burst_arrival = frames[60].arrival_ms + 110.0;
    for (k, f) in frames[60..66].iter_mut().enumerate() {
        f.arrival_ms = burst_arrival;
        f.decoded_ms = burst_arrival + 2.0 + k as f64 * 0.2;
    }
    let mut handed_out: Vec<Instant> = Vec::new();
    let arrivals = frames.iter().enumerate().map(|(n, f)| {
        let meta = f.meta(epoch);
        let mut picture = empty_picture(sink, n as u32, f.key, f.rtp_time, f.capture_time, meta.arrival, None);
        picture.decoded = meta.decoded;
        picture.decode_time = meta.decode_time;
        if n >= 120 {
            picture.visible = Rect { x: 0, y: 0, width: 1280, height: 720 };
        }
        (sink, picture.meta(), picture)
    });
    run_core(&mut core, &mut clocks, arrivals, &[], 3_300.0, |_, _, _| {}, |handout, _| {
        *clock.now.lock().unwrap() = handout.presentation;
        handed_out.push(handout.presentation);
        PayloadOutput::present(&mut output, handout);
    });
    let stats = core.stats(epoch + Duration::from_millis(3_300));
    let counted = counts.snapshot();

    assert_eq!(counted.len(), 1);
    let c = &counted[0];
    assert!(stats[0].frames_dropped_late >= 4, "the burst's superseded pictures were dropped");
    assert_eq!(c.pictures, stats[0].frames_presented);
    assert_eq!(c.pictures + stats[0].frames_dropped_late, 180);
    let last = c.sizes.last().map(|s| (Some(s.width), Some(s.height)));
    assert_eq!(last, Some((stats[0].width, stats[0].height)));
    assert_eq!(c.sizes.iter().map(|s| (s.width, s.height)).collect::<Vec<_>>(), vec![(1920, 1080), (1280, 720)]);
    assert_eq!(c.out_of_order, 0);
    assert_eq!(c.captured, c.pictures);
    // The stays are the gaps between the core's own hand-outs.
    let gaps: Vec<u64> = handed_out.windows(2).map(|w| w[1].duration_since(w[0]).as_micros() as u64).collect();
    assert_eq!(c.stays, gaps.len() as u64);
    assert_eq!(c.stay_longest_us, gaps.iter().copied().max().unwrap());
    assert_eq!(c.long_stays, gaps.iter().filter(|&&g| g > pylon_video_count::LONG_STAY_US).count() as u64);
    assert_eq!(c.first_handout_us, Some(handed_out[0].duration_since(epoch).as_micros() as u64));
}

#[test]
fn own_timing_solo_report_step_does_not_shift_queued_due_times_earlier() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(401);
    core.add_sink(sink, Follow::Own, epoch);

    let mut out = Vec::new();
    let first = FrameMeta {
        key: true,
        rtp_time: 0,
        capture_time: Some(origin),
        arrival: at_ms(epoch, 0.0),
        decoded: at_ms(epoch, 0.0),
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(sink, first, 0, &mut clocks, at_ms(epoch, 0.0), &mut out);
    core.poll(&mut clocks, at_ms(epoch, 0.0), &mut out);

    // Feed a consistent -200 ms capture-time step from t = 150 ms through t = 9_900 ms,
    // alternating 0 ms and 120 ms arrival delay every 150 ms (< GAP_THRESHOLD_US) so
    // `VideoJitter` builds ~120 ms own delay.
    for step in 1..=66u64 {
        let now_ms = step * 150;
        let rtp_ms = now_ms - if step % 2 == 1 { 120 } else { 0 };
        let now = at_ms(epoch, now_ms as f64);
        let meta = FrameMeta {
            key: false,
            rtp_time: (rtp_ms * 90) as u32,
            capture_time: Some(shift_ms(origin, rtp_ms as f64 - 200.0)),
            arrival: now,
            decoded: now,
            decode_time: Duration::ZERO,
            width: 640,
            height: 360,
        };
        out.clear();
        core.push(sink, meta, step, &mut clocks, now, &mut out);
        core.poll(&mut clocks, now, &mut out);
    }

    // Drain frame 66 once its due time passes, then at t = 10_050 ms (9.9 s after the step began,
    // not adopted yet) queue an on-time frame whose due time is ~120 ms in the future.
    core.poll(&mut clocks, at_ms(epoch, 10_040.0), &mut out);
    let t_queued = at_ms(epoch, 10_050.0);
    let queued_meta = FrameMeta {
        key: false,
        rtp_time: 10_050 * 90,
        capture_time: Some(shift_ms(origin, 10_050.0 - 200.0)),
        arrival: t_queued,
        decoded: t_queued,
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    out.clear();
    core.push(sink, queued_meta, 500, &mut clocks, t_queued, &mut out);
    let deadline_before = core.next_deadline().expect("queued frame deadline");
    assert!(
        deadline_before >= t_queued + Duration::from_millis(80),
        "expected frame queued >= 80 ms out, got {deadline_before:?} (now={t_queued:?})"
    );

    // 100 ms later (at t = 10_150 ms, exact 10 s after the -200 ms step began), trigger solo
    // adoption while frame 500 is still queued. Frame 500's due time must remain unchanged and
    // must NOT emit.
    let t_adopt = at_ms(epoch, 10_150.0);
    let adopt_meta = FrameMeta {
        key: false,
        rtp_time: 10_150 * 90,
        capture_time: Some(shift_ms(origin, 10_150.0 - 200.0)),
        arrival: t_adopt,
        decoded: t_adopt,
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(sink, adopt_meta, 501, &mut clocks, t_adopt, &mut out);
    let deadline_after = core.next_deadline().expect("queued frame deadline after adopt");
    core.poll(&mut clocks, t_adopt, &mut out);
    assert!(
        out.is_empty(),
        "Follow::Own solo negative report step emitted queued frame prematurely: {:?}",
        out.iter().map(|h| h.payload).collect::<Vec<_>>()
    );
    assert_eq!(deadline_after, deadline_before, "Follow::Own solo report step altered queued due time");
}

#[test]
fn queue_overflow_drops_superseded_due_frames_before_emitting() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, 2);
    let sink = SinkId(402);
    core.add_sink(sink, Follow::Own, epoch);

    // Establish a 60 fps RTP step (16.67 ms -> 11.67 ms handout spacing) and emit frame 0 at t=0.
    let mut out = Vec::new();
    let make_meta = |id_ms: u64| {
        let at = at_ms(epoch, id_ms as f64);
        FrameMeta {
            key: id_ms == 0,
            rtp_time: (id_ms * 90) as u32,
            capture_time: Some(shift_ms(origin, id_ms as f64)),
            arrival: at,
            decoded: at,
            decode_time: Duration::ZERO,
            width: 640,
            height: 360,
        }
    };
    core.push(sink, make_meta(0), 0, &mut clocks, at_ms(epoch, 0.0), &mut out);
    core.poll(&mut clocks, at_ms(epoch, 0.0), &mut out);
    core.push(sink, make_meta(16), 1, &mut clocks, at_ms(epoch, 16.0), &mut out);
    core.poll(&mut clocks, at_ms(epoch, 16.0), &mut out);
    out.clear();

    // Now at t = 20 ms (inside the ~11.2 ms handout spacing after t = 16 ms), three frames
    // arrive whose due times are all <= 20 ms (frames 2, 3 are superseded by 4).
    // With max_queued = 2, pushing the 3rd overflows: superseded frames 2 & 3 must be dropped
    // as late, NOT emitted ahead of frame 4.
    let now = at_ms(epoch, 20.0);
    for (payload, rtp_ms) in [(2u64, 17u32), (3, 18), (4, 19)] {
        let meta = FrameMeta {
            key: false,
            rtp_time: rtp_ms * 90,
            capture_time: Some(shift_ms(origin, rtp_ms as f64)),
            arrival: now,
            decoded: now,
            decode_time: Duration::ZERO,
            width: 640,
            height: 360,
        };
        core.push(sink, meta, payload, &mut clocks, now, &mut out);
    }
    let stats = core.stats(now);
    assert!(
        out.is_empty(),
        "overflow emitted already-superseded frame(s) {:?} instead of dropping them",
        out.iter().map(|h| h.payload).collect::<Vec<_>>()
    );
    assert_eq!(stats[0].frames_dropped_late, 2, "frames 2 and 3 should be dropped as superseded");
}

#[test]
fn follow_voice_with_queued_frame_caps_next_deadline_at_poll_interval() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mic = SinkId(403);
    let cam = SinkId(404);
    let mut clocks = SimClocks::new(epoch);
    clocks.add_audio(SimAudio::microphone(mic, origin));
    clocks.advance(100.0);

    let mut core = Core::new(epoch, MAX_QUEUED);
    core.add_sink(cam, Follow::Voice { mic }, epoch);
    let mut out = Vec::new();
    core.poll(&mut clocks, at_ms(epoch, 100.0), &mut out);

    // Queue a camera frame captured 150 ms in the future relative to current voice playout
    // so its due time is far beyond 8 ms.
    let now = at_ms(epoch, 100.0);
    let meta = FrameMeta {
        key: true,
        rtp_time: 100 * 90,
        capture_time: Some(shift_ms(origin, 250.0)),
        arrival: now,
        decoded: now,
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(cam, meta, 1, &mut clocks, now, &mut out);
    let deadline = core.next_deadline().expect("deadline while Follow::Voice frame is queued");
    assert!(
        deadline <= now + Duration::from_millis(8),
        "Follow::Voice deadline {:?} exceeded 8 ms poll cap (now={:?})",
        deadline.duration_since(now),
        Duration::ZERO
    );
}

#[test]
fn isolated_sub_2ms_rtp_step_does_not_collapse_handout_spacing() {
    let epoch = Instant::now();
    let origin = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut clocks = SimClocks::new(epoch);
    let mut core = Core::new(epoch, MAX_QUEUED);
    let sink = SinkId(405);
    core.add_sink(sink, Follow::Own, epoch);
    let mut out = Vec::new();

    // 10 normal 60 fps frames (16.67 ms apart).
    let mut rtp_us = 0u64;
    for i in 0..10u64 {
        let now = at_ms(epoch, rtp_us as f64 / 1000.0);
        let meta = FrameMeta {
            key: i == 0,
            rtp_time: (rtp_us * 90 / 1000) as u32,
            capture_time: Some(shift_ms(origin, rtp_us as f64 / 1000.0)),
            arrival: now,
            decoded: now,
            decode_time: Duration::ZERO,
            width: 640,
            height: 360,
        };
        core.push(sink, meta, i, &mut clocks, now, &mut out);
        core.poll(&mut clocks, now, &mut out);
        rtp_us += 16_667;
    }
    // Single urgent keyframe 1 ms after the last frame.
    let urgent_us = rtp_us - 16_667 + 1_000;
    let urgent_at = at_ms(epoch, urgent_us as f64 / 1000.0);
    let urgent_meta = FrameMeta {
        key: true,
        rtp_time: (urgent_us * 90 / 1000) as u32,
        capture_time: Some(shift_ms(origin, urgent_us as f64 / 1000.0)),
        arrival: urgent_at,
        decoded: urgent_at,
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(sink, urgent_meta, 100, &mut clocks, urgent_at, &mut out);
    core.poll(&mut clocks, urgent_at, &mut out);

    // Queue a normal next frame right after the urgent keyframe: handout spacing must remain
    // ~11.6 ms (0.7 * 16.67 ms), NOT collapse to ~0.7 ms!
    let next_meta = FrameMeta {
        key: false,
        rtp_time: ((urgent_us + 16_667) * 90 / 1000) as u32,
        capture_time: Some(shift_ms(origin, (urgent_us + 16_667) as f64 / 1000.0)),
        arrival: urgent_at,
        decoded: urgent_at,
        decode_time: Duration::ZERO,
        width: 640,
        height: 360,
    };
    core.push(sink, next_meta, 101, &mut clocks, urgent_at, &mut out);
    let deadline = core.next_deadline().expect("next handout deadline");
    let wait = deadline.duration_since(urgent_at);
    assert!(
        wait >= Duration::from_millis(10),
        "single 1 ms RTP step collapsed handout spacing to {wait:?}"
    );
}
