// Screen capture on Windows: Windows Graphics Capture of the monitor or the window the host names
// (no dialog, the client's own picker chose), its frames handed to the encoder as the capture's
// own BGRA textures on the encoder's D3D11 device, with no copy.
//
// One thread of its own makes the item, the device, the frame pool and the session
// (`session.rs`) and then waits for the stop. Frames arrive on the pool's own threads (it is free
// threaded) and wait, newest first, until the pipeline takes one, as on Linux. A frame holds the
// capture's frame object, so its buffer goes back to the pool when the pipeline drops the frame.
//
// Two kinds of producer hand the frames on. The protocol's (`CaptureProducer`) takes the newest
// frame out: one at a time on a capture. A share's (`ShareProducer`) looks at the newest and leaves
// it, so that each of several has every frame, and one that begins on a still screen has the frame
// that stands there: a share changes its encoder, its size or its rate by building another source on
// the capture that runs.

mod session;
pub mod sources;

use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use super::{
    D3d11Encoder, D3d11Frame, Hold,
    device::{self, Device, Need},
    share::ShareFrame,
};
use crate::{
    Error,
    source::{CaptureReport, SourceControl, check_fps},
    video::{
        EncoderConfig, FrameProducer, Produced, VideoPipeline,
        bucket::{Pace, TokenBucket},
    },
};

pub use session::{init_runtime, make_dpi_aware};
pub use sources::{Source, Thumbnail, list_sources};

/// What to capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    /// A window, by its handle.
    Window(u64),
    /// The monitor that holds this point, in physical pixels of the virtual screen.
    Monitor { x: i32, y: i32 },
}

/// What the capture reports.
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    /// Frames flow (or the first did not come within a few seconds).
    Ready(CaptureInfo),
    /// The capture could not start or broke.
    Failed(String),
    /// The captured content changed its size (a resized window).
    Changed { width: u32, height: u32 },
    /// The item went away by itself (the window closed).
    Ended,
}

/// What is captured.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureInfo {
    /// The item's size when the capture started.
    pub width: u32,
    pub height: u32,
    /// `monitor` or `window`.
    pub source: &'static str,
    /// The adapter the capture and the encoder share.
    pub adapter: String,
    /// Whether Windows still draws its border around the captured item, `None` when it
    /// did not say.
    pub border: Option<bool>,
    /// The capture's least time between frames in milliseconds, `None` when Windows has no
    /// such setting.
    pub min_update_ms: Option<f64>,
}

/// The frame waiting for the pipeline, and the counters.
#[derive(Default)]
pub(crate) struct State {
    /// The newest frame, until a pipeline has it.
    pub pending: Option<D3d11Frame>,
    /// The frame a share's producer had last, which stays for the others. A newer one may be
    /// `pending`.
    shown: Option<Shown>,
    pub ended: bool,
    pub delivered: u64,
    pub taken: u64,
    pub dropped: u64,
    /// Frames timed by their arrival, not by the compositor's clock.
    pub untimed: u64,
    /// Gaps between the pool's frames over 25 ms, and the longest gap.
    pub late_gaps: u64,
    pub longest_gap: Duration,
}

/// A frame several producers hand on.
struct Shown {
    /// Which frame of the capture it is, from 1.
    number: u64,
    frame: Arc<D3d11Frame>,
}

impl State {
    /// The number of the newest frame a share's producer can have, `None` before the first.
    fn newest(&self) -> Option<u64> {
        // Every frame that comes is counted as it becomes the pending one.
        self.pending.as_ref().map(|_| self.delivered).or(self.shown.as_ref().map(|shown| shown.number))
    }

    /// Takes the newest frame over as the one that is shown. Returns the one shown before, whose
    /// buffer may go back to the pool with it: to be dropped once the state is unlocked.
    fn show(&mut self) -> Option<Shown> {
        let frame = self.pending.take()?;
        self.taken += 1;
        self.shown.replace(Shown { number: self.delivered, frame: Arc::new(frame) })
    }
}

/// Between the capture's threads and the pipeline.
#[derive(Default)]
pub(crate) struct Shared {
    pub state: Mutex<State>,
    pub changed: Condvar,
    pub stop: AtomicBool,
    /// The device and the item's size, once the capture has started.
    pub started: Mutex<Option<(Arc<Device>, (u32, u32))>>,
}

type Events = Arc<dyn Fn(CaptureEvent) + Send + Sync>;

/// A screen capture through Windows Graphics Capture. Dropping it stops the capture.
pub struct ScreenCapture {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl ScreenCapture {
    /// Starts capturing `target` (the primary monitor when `None`), at most `max_fps` frames a
    /// second where Windows can limit it. A target that does not exist is an error here.
    /// `events` hears the outcome and what follows, from the capture's threads.
    ///
    /// On an adapter without an encoder it fails: its frames are for the GPU's encoder.
    pub fn start(
        target: Option<CaptureTarget>,
        max_fps: Option<u32>,
        events: impl Fn(CaptureEvent) + Send + Sync + 'static,
    ) -> Result<ScreenCapture, Error> {
        Self::open(target, max_fps, Need::Encoder, Arc::new(events))
    }

    /// As `start`, for `share_source`, which can encode on the CPU what any adapter captured.
    pub fn start_on_any_adapter(
        target: Option<CaptureTarget>,
        max_fps: Option<u32>,
        events: impl Fn(CaptureEvent) + Send + Sync + 'static,
    ) -> Result<ScreenCapture, Error> {
        Self::open(target, max_fps, Need::AnyAdapter, Arc::new(events))
    }

    fn open(target: Option<CaptureTarget>, max_fps: Option<u32>, need: Need, events: Events) -> Result<ScreenCapture, Error> {
        if let Some(fps) = max_fps {
            check_fps(fps)?;
        }
        // Kept for the process from here on, if the process did not do it at its start.
        init_runtime();
        let resolved = session::resolve(target).map_err(Error::invalid)?;
        let shared = Arc::new(Shared::default());
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("pylon-media capture".into())
            .spawn(move || device::needing(need, || session::run(resolved, max_fps, thread_shared, events)))
            .map_err(|e| Error::io("capture thread", e))?;
        Ok(ScreenCapture { shared, thread: Some(thread) })
    }

    /// The frames for a pipeline at `fps`: no more than that many a second, the newest first.
    pub fn producer(&self, fps: u32) -> Result<CaptureProducer, Error> {
        check_fps(fps)?;
        Ok(CaptureProducer {
            shared: self.shared.clone(),
            interval: Duration::from_nanos(1_000_000_000 / fps as u64),
            bucket: TokenBucket::new(fps),
        })
    }

    /// The hardware encoder on the capture's device in `codec`, for frames up to `max_width` by
    /// `max_height`, opened for the item's size. Only once the capture has started.
    pub fn encoder(&self, fps: u32, max_width: u32, max_height: u32, max_bitrate: u64, codec: crate::VideoCodec) -> Result<D3d11Encoder, Error> {
        let (device, size) = self.on()?;
        let config = EncoderConfig { width: max_width, height: max_height, fps, start_bitrate: max_bitrate, filler: false };
        D3d11Encoder::new(config, device, size, codec)
    }

    /// The device the capture's textures are on, and the item's size when it started. Only once it has
    /// started.
    pub(super) fn on(&self) -> Result<(Arc<Device>, (u32, u32)), Error> {
        let started = self.shared.started.lock().map_err(|_| Error::Media("capture state poisoned".into()))?.clone();
        started.ok_or_else(|| Error::Media("the capture has not started".into()))
    }

    /// The frames for a share's pipeline at `fps`: no more than that many a second, the newest
    /// first, and all of them whatever other producers of shares take.
    pub(super) fn share_producer(&self, fps: u32) -> Result<ShareProducer, Error> {
        check_fps(fps)?;
        Ok(ShareProducer {
            shared: self.shared.clone(),
            interval: Duration::from_nanos(1_000_000_000 / u64::from(fps)),
            bucket: TokenBucket::new(fps),
            began: None,
            last: None,
            taken: 0,
        })
    }

    /// Tells the capture to stop without waiting for it. Its producers end at their next call.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
impl ScreenCapture {
    /// A capture of an item of `size` without its thread, and what it shares with it: a test stands in
    /// for Windows.
    pub(crate) fn fake(device: Arc<Device>, size: (u32, u32)) -> (ScreenCapture, Arc<Shared>) {
        let shared = Arc::new(Shared { started: Mutex::new(Some((device, size))), ..Shared::default() });
        (ScreenCapture { shared: shared.clone(), thread: None }, shared)
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Reports a failure, unless the capture was stopped on purpose and this is its teardown.
fn failed(shared: &Shared, events: &Events, message: String) {
    if shared.stop.load(Ordering::Relaxed) {
        tracing::info!(%message, "screen capture stopped with an error");
        return;
    }
    tracing::error!(%message, "screen capture failed");
    events(CaptureEvent::Failed(message));
}

/// Marks the capture over for the pipeline. The waiting frame goes back, and the one kept for the
/// shares.
pub(super) fn finish(shared: &Shared) {
    let frames = match shared.state.lock() {
        Ok(mut state) => {
            state.ended = true;
            (state.pending.take(), state.shown.take())
        }
        Err(_) => (None, None),
    };
    drop(frames);
    shared.changed.notify_all();
}

/// The capture's frames for one pipeline: the newest wins, no more than `fps` a second (as on
/// Linux).
pub struct CaptureProducer {
    shared: Arc<Shared>,
    interval: Duration,
    bucket: TokenBucket,
}

impl CaptureProducer {
    fn stopped(&self, control: &SourceControl, state: &State) -> bool {
        control.stopped() || state.ended || self.shared.stop.load(Ordering::Relaxed)
    }

    /// The report's capture counters from `state`.
    fn report(state: &State, control: &SourceControl) {
        let report = CaptureReport {
            frames_delivered: state.delivered,
            frames_taken: state.taken,
            frames_dropped_rate: state.dropped,
            buffer_path: "d3d11",
            frames_untimed: state.untimed,
        };
        control.update_report(|r| r.capture = Some(report));
    }
}

impl FrameProducer for CaptureProducer {
    type Frame = D3d11Frame;
    fn next_frame(&mut self, control: &SourceControl, until: Instant) -> Result<Produced<D3d11Frame>, Error> {
        let shared = self.shared.clone();
        let mut state = shared.state.lock().map_err(|_| Error::Media("capture state poisoned".into()))?;
        loop {
            Self::report(&state, control);
            if self.stopped(control, &state) {
                return Ok(Produced::End);
            }
            let wait = match self.bucket.pace(Instant::now(), state.pending.is_some(), until) {
                Pace::Take => {
                    let frame = state.pending.take().expect("checked above");
                    state.taken += 1;
                    Self::report(&state, control);
                    drop(state);
                    return Ok(Produced::Frame(frame));
                }
                Pace::Idle => return Ok(Produced::Idle),
                Pace::Wait(wait) => wait,
            };
            state = shared
                .changed
                .wait_timeout(state, wait)
                .map_err(|_| Error::Media("capture state poisoned".into()))?
                .0;
        }
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn captures(&self) -> bool {
        true
    }
}

/// The capture's frames for a share's pipeline: the newest wins, no more than `fps` a second. The
/// frames stay for the other producers on the capture.
pub(super) struct ShareProducer {
    shared: Arc<Shared>,
    interval: Duration,
    bucket: TokenBucket,
    /// The capture's count of frames when the first one was asked for: a frame up to that number
    /// stood on the screen already.
    began: Option<Began>,
    /// The number of the frame handed over last.
    last: Option<u64>,
    taken: u64,
}

/// Where a producer came in.
#[derive(Clone, Copy)]
struct Began {
    /// The newest frame then, 0 for none.
    newest: u64,
    /// The frames before those the producer could have.
    before: u64,
}

impl ShareProducer {
    /// The capture's counters as this producer sees them: the frames since it began.
    fn report(&self, state: &State, control: &SourceControl) {
        let delivered = state.delivered - self.began.map_or(0, |began| began.before);
        let waiting = u64::from(self.last != state.newest());
        let report = CaptureReport {
            frames_delivered: delivered,
            frames_taken: self.taken,
            frames_dropped_rate: delivered.saturating_sub(self.taken + waiting),
            buffer_path: "d3d11",
            frames_untimed: state.untimed,
        };
        control.update_report(|r| r.capture = Some(report));
    }

    /// The frame shown, which stays in `state`: the same texture, whose buffer goes back to the pool
    /// once every producer and the state have let go of it.
    fn frame(&mut self, state: &State) -> Result<D3d11Frame, Error> {
        let Some(Shown { number, frame }) = &state.shown else {
            return Err(Error::Media("no frame to take".into()));
        };
        // A frame from before this producer began has stood on the screen until now, and another
        // source may have sent it with a later time already.
        let stood = self.began.is_some_and(|began| *number <= began.newest);
        let capture_time = if stood { frame.capture_time.max(Instant::now()) } else { frame.capture_time };
        self.last = Some(*number);
        self.taken += 1;
        Ok(D3d11Frame { texture: frame.texture.clone(), width: frame.width, height: frame.height, capture_time, hold: Some(Hold(Box::new(frame.clone()))) })
    }
}

impl FrameProducer for ShareProducer {
    type Frame = ShareFrame;
    fn next_frame(&mut self, control: &SourceControl, until: Instant) -> Result<Produced<ShareFrame>, Error> {
        let shared = self.shared.clone();
        let mut state = shared.state.lock().map_err(|_| Error::Media("capture state poisoned".into()))?;
        self.began.get_or_insert_with(|| {
            let newest = state.newest();
            Began { newest: newest.unwrap_or(0), before: state.delivered - u64::from(newest.is_some()) }
        });
        loop {
            self.report(&state, control);
            if control.stopped() || state.ended || shared.stop.load(Ordering::Relaxed) {
                return Ok(Produced::End);
            }
            let has_new = state.newest().is_some_and(|newest| self.last != Some(newest));
            let wait = match self.bucket.pace(Instant::now(), has_new, until) {
                Pace::Take => {
                    let before = state.show();
                    let frame = self.frame(&state);
                    self.report(&state, control);
                    drop(state);
                    drop(before);
                    return frame.map(|frame| Produced::Frame(ShareFrame::Texture(frame)));
                }
                Pace::Idle => return Ok(Produced::Idle),
                Pace::Wait(wait) => wait,
            };
            state = shared
                .changed
                .wait_timeout(state, wait)
                .map_err(|_| Error::Media("capture state poisoned".into()))?
                .0;
        }
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn captures(&self) -> bool {
        true
    }
}

/// The screen source of the protocol: the capture through the hardware encoder, scaled down to
/// fit `max_width` by `max_height` (and up to the least size), at most `fps` frames a second.
/// H264 only, in either profile.
pub fn capture_source(
    capture: &ScreenCapture,
    fps: u32,
    max_width: u32,
    max_height: u32,
    max_bitrate: u64,
    codec: crate::VideoCodec,
) -> Result<Box<dyn crate::Source>, Error> {
    super::refuse_other_than_h264(codec)?;
    let producer = capture.producer(fps)?;
    let encoder = capture.encoder(fps, max_width, max_height, max_bitrate, codec)?;
    Ok(Box::new(VideoPipeline::new(producer, encoder)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::frame_channel;

    #[test]
    fn a_target_that_does_not_exist_is_an_error() {
        // Window handles are multiples of 2 well below this, and nothing is this far out.
        for (target, wanted) in [
            (CaptureTarget::Window(0x7fff_fff1), "window 2147483633 does not exist"),
            (CaptureTarget::Window(0), "window 0 does not exist"),
            (CaptureTarget::Monitor { x: -1_000_000, y: -1_000_000 }, "no monitor at (-1000000, -1000000)"),
        ] {
            let Err(error) = ScreenCapture::start(Some(target), Some(60), |_| {}) else {
                panic!("{target:?} started");
            };
            assert!(error.to_string().contains(wanted), "{error}");
        }
        assert!(ScreenCapture::start(None, Some(0), |_| {}).is_err());
    }

    /// A small texture on `device` as a frame `n` wide.
    fn texture_frame(device: &Device, n: u32) -> D3d11Frame {
        use ::windows::Win32::Graphics::{
            Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT},
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 64,
            Height: 16,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: the description lives through the call.
        unsafe { device.device.CreateTexture2D(&desc, None, Some(&mut texture)) }.unwrap();
        D3d11Frame { texture: texture.unwrap(), width: n, height: 16, capture_time: Instant::now(), hold: None }
    }

    fn offer(shared: &Shared, frame: D3d11Frame) {
        let mut state = shared.state.lock().unwrap();
        state.delivered += 1;
        if state.pending.replace(frame).is_some() {
            state.dropped += 1;
        }
        drop(state);
        shared.changed.notify_all();
    }

    fn width(produced: Produced<D3d11Frame>) -> Option<u32> {
        match produced {
            Produced::Frame(frame) => Some(frame.width),
            _ => None,
        }
    }

    /// On the GPU (any session): run with `--ignored`. The Linux producer's test, with textures.
    #[test]
    #[ignore]
    fn gpu_newest_wins_and_the_rate_holds() {
        let device = Device::open().unwrap();
        let capture = ScreenCapture { shared: Arc::new(Shared::default()), thread: None };
        let shared = capture.shared.clone();
        let mut producer = capture.producer(50).unwrap();
        let control = SourceControl::default();
        let soon = || Instant::now() + Duration::from_millis(5);
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::Idle));
        offer(&shared, texture_frame(&device, 1));
        offer(&shared, texture_frame(&device, 2));
        assert_eq!(width(producer.next_frame(&control, soon()).unwrap()), Some(2));
        offer(&shared, texture_frame(&device, 3));
        let began = Instant::now();
        assert_eq!(width(producer.next_frame(&control, soon()).unwrap()), Some(3));
        assert!(began.elapsed() >= Duration::from_millis(8), "{:?}", began.elapsed());
        let began = Instant::now();
        let mut taken = 0;
        while began.elapsed() < Duration::from_millis(400) {
            for _ in 0..10 {
                offer(&shared, texture_frame(&device, 4));
            }
            if width(producer.next_frame(&control, Instant::now()).unwrap()).is_some() {
                taken += 1;
            }
        }
        assert!((18..=23).contains(&taken), "{taken} taken");
        let mut report = None;
        control.update_report(|r| report = r.capture.clone());
        let report = report.unwrap();
        assert_eq!(report.frames_taken, taken + 2);
        assert_eq!(report.buffer_path, "d3d11");
        assert!(report.frames_dropped_rate >= 100);
        capture.stop();
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::End));
    }

    /// In the desktop session, on the GPU: run with `--ignored`, capturing a
    /// still window of the test's own (its handle in PYLON_TEST_CAPTURE_WINDOW), else the primary
    /// monitor with nothing moving on it. Frames stop coming, and a key frame asked for then is
    /// made from the kept frame. With PYLON_TEST_H264 set, the stream is written there.
    #[test]
    #[ignore]
    fn gpu_desktop_a_still_screen_answers_a_key_frame_from_the_kept_frame() {
        let target = std::env::var("PYLON_TEST_CAPTURE_WINDOW").ok().map(|w| CaptureTarget::Window(w.parse().unwrap()));
        eprintln!("target {target:?}");
        let (tx, events) = std::sync::mpsc::channel();
        let capture = ScreenCapture::start(target, Some(60), move |event| {
            let _ = tx.send(event);
        })
        .unwrap();
        let info = match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            CaptureEvent::Ready(info) => info,
            other => panic!("{other:?}"),
        };
        eprintln!("ready: {info:?}");
        let source = capture.producer(60).unwrap();
        let encoder = capture.encoder(60, 1920, 1080, 4_000_000, crate::VideoCodec::H264).unwrap();
        let mut pipeline = VideoPipeline::new(source, encoder);
        let control = SourceControl::default();
        control.set_target_bitrate(4_000_000);
        let (sink, frames, _) = frame_channel(1024);
        let run_for = |pipeline: &mut VideoPipeline<CaptureProducer, D3d11Encoder>, ms: u64| {
            let began = Instant::now();
            while began.elapsed() < Duration::from_millis(ms) {
                assert!(pipeline.step(&sink, &control).unwrap());
            }
        };
        // The first frame, then a still screen.
        run_for(&mut pipeline, 1500);
        let delivered = |control: &SourceControl| {
            let mut report = None;
            control.update_report(|r| report = r.capture.clone());
            report.unwrap().frames_delivered
        };
        let before = delivered(&control);
        let sent_before = frames.try_iter().count();
        run_for(&mut pipeline, 3000);
        let still = delivered(&control) - before;
        let sent_still = frames.try_iter().count();
        eprintln!("first 1.5 s: {before} delivered, {sent_before} sent; next 3 s: {still} delivered, {sent_still} sent");
        let repeated_before = control.take_report().key_frames_repeated;
        control.want_key_frame();
        run_for(&mut pipeline, 1000);
        let report = control.take_report();
        let after: Vec<_> = frames.try_iter().collect();
        let keys = after.iter().filter(|f| f.key).count();
        eprintln!(
            "after the request: {} frames, {keys} key, forced {}, repeated {} (before {repeated_before}), delivered {}",
            after.len(),
            report.key_frames_forced,
            report.key_frames_repeated,
            report.capture.as_ref().map_or(0, |c| c.frames_delivered)
        );
        if let Ok(path) = std::env::var("PYLON_TEST_H264") {
            std::fs::write(path, after.iter().flat_map(|f| f.data.iter().copied()).collect::<Vec<u8>>()).unwrap();
        }
        // Still: at most a few frames (a clock, a cursor) in 3 s.
        assert!(still <= 10, "{still} frames on a still screen");
        assert!(keys >= 1, "no key frame after the request");
        assert_eq!(report.key_frames_repeated - repeated_before, 1, "the key frame was not made from the kept frame");
        drop(pipeline);
        drop(capture);
    }
}
