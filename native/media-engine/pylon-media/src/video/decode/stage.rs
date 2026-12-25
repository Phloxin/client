// One video sink's decoding: its pictures in, as the receive session hands them out, decoded
// pictures out to the presenter, each in a surface of the sink's pools.
//
// Two threads. The stage's own ("pylon-media decode <sink>") takes the pictures, keeps the rules
// (wait for a key picture after a failure, ask for one, give hardware up for software, give up
// after three failures in a row), hands the pictures on and tells the host. The decode itself runs
// on a worker thread ("pylon-media decoder <sink>") that owns the decoder and the pools, and the
// stage waits for each picture with a deadline: a decode stuck in a driver cannot time itself out,
// and a stage stuck with it could neither go on in software nor stop.
//
// The policy: hardware first when the policy allows it. A hardware decoder that cannot be opened
// or whose format setup refuses the stream gives way to software at once, which takes the same key
// picture with a deadline of its own: the first software picture of a very large share takes
// longer than a hardware decode may. One that fails three pictures in a row, or is told to fail by
// a test hook, gives way from the next key picture. One that does not return within
// `HARDWARE_DEADLINE` is left behind with its thread, and a new worker goes on in software from
// the next key picture, on a device opened afresh: the stuck one may hold the device's lock. In
// software, three failures in a row end the sink (`Decoder`), and so does a decode that does not
// return within `SOFTWARE_DEADLINE` (`Internal`).
//
// Freeing an NVDEC decoder can take longer than a decode may, and no other is made meanwhile. So such
// a decoder is freed on a thread of its own wherever it is let go of, and a sink's first picture
// waits for a free under way before its deadline begins to run (video/linux/nvdec.rs).

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use super::{
    ColorDescription, DecodeFailure, DecodedFrame, GpuDevice, Rect, Surface,
    convert::{planar_to_nv12, surface_size},
    decoder::{DecodeError, Engine, Output, picture_info, software_decoder},
    surface::{Leases, Nv12Picture, PlaceError, SINK_SURFACES, UploadPool},
};
#[cfg(any(target_os = "linux", target_os = "windows", test))]
use super::decoder::frames_generation;
#[cfg(target_os = "linux")]
use super::surface::VaSurfaceError;
use crate::{ReceivedFrame, RecvCodec, SinkId, video::present::PictureSender};

/// How a sink is decoded.
#[derive(Clone, Copy, Debug)]
pub struct DecodePolicy {
    /// Hardware may be tried (the probe said so for the codec, and the stream has one spatial
    /// layer). Software otherwise, and after hardware fails.
    pub hardware: bool,
}

/// What a sink's decoding tells the host. Rare: pictures go to the presenter, not here.
#[derive(Debug)]
pub enum DecodeNotice {
    /// A decoder decoded the sink's first picture, or took the sink over.
    Opened { sink: SinkId, decoder: DecoderInfo },
    /// Ask the sender for a key frame (`RecvSession::request_key_frame`).
    KeyFrameWanted(SinkId),
    /// The sink cannot be decoded here any more.
    Failed { sink: SinkId, failure: DecodeFailure },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecoderInfo {
    /// As `video_sink_opened.decoder`: `"h264 (vaapi)"`, `"vp9 (d3d11va)"`, `"vp9"`, `"libdav1d"`.
    pub name: String,
    pub hardware: bool,
}

/// What a test hook makes fail (the host's `test_fail_video`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestFailure {
    /// The sink's hardware decoder is treated as failed: software takes over from the next key
    /// picture. Nothing happens to a sink already in software.
    Hardware,
    /// The sink fails (`Failed(Internal)`).
    Sink,
}

/// A stage's counters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DecodeStats {
    /// Pictures that came out of a decoder, handed on or not.
    pub frames_decoded: u64,
    /// Pictures that failed to decode, that gave no picture, and those skipped after a failure
    /// while the sink waited for a key picture.
    pub frames_dropped_decode: u64,
    /// Pictures decoded while every lease of the sink was out.
    pub frames_dropped_no_surface: u64,
    /// Pictures that would be late: decoded, but the presenter's queue had no room for them, or the
    /// GPU device was too busy with others' work to make their surface ready.
    pub frames_dropped_late: u64,
    /// Decode times since the last call (at most the newest 512), an upload into the surface and
    /// the wait for the GPU to finish it included.
    pub decode_ms_median: Option<f64>,
    pub decode_ms_max: Option<f64>,
    /// The sink's surfaces out now, held by the presenter or the host.
    pub surfaces_held: u32,
    /// The decoder in use, once it decoded a picture.
    pub decoder: Option<DecoderInfo>,
}

/// Failures in a row of pictures fed to a decoder that end it.
const FAILURES_IN_A_ROW: u32 = 3;
/// Pictures in a row fed without an error and without a picture out that count as one failure. A
/// hidden frame now and then is no failure (VP9 and AV1 allow them), a decoder that swallows
/// everything is.
const NOTHING_IN_A_ROW: u32 = 30;
/// A hardware decode that has not come back by then gives way to software.
const HARDWARE_DEADLINE: Duration = Duration::from_millis(250);
/// A software decode that has not come back by then ends the sink: from the moment software took the
/// picture over, when hardware gave way at it.
const SOFTWARE_DEADLINE: Duration = Duration::from_secs(1);
/// How long a sink's first picture waits for the free of another sink's decoder, which takes up to
/// about 300 ms with its device: past it the driver hangs, and the sink begins in software.
#[cfg(target_os = "linux")]
const FREE_WAIT: Duration = Duration::from_secs(1);
/// How often the stage looks whether it is to stop, to fail by a test hook, or to tell its wish
/// for a key picture again, while no picture comes. A picture is taken the moment it comes.
const TICK: Duration = Duration::from_millis(100);
/// While the sink waits for a key picture, its wish is told again with a picture skipped once this
/// long has passed: the receive session sends one request every 250 ms per sink at most and
/// merges the rest, so a shorter time would change nothing, and a longer one leaves the sink
/// frozen longer after a lost request.
const WISH_AGAIN_WITH_PICTURES: Duration = Duration::from_millis(250);
/// And while nothing comes at all (a share of a still screen sends nothing for long), this often.
const WISH_AGAIN_WITHOUT: Duration = Duration::from_secs(1);
/// How long `stop` waits for the stage's thread, which itself waits at most `WORKER_WAIT` for a
/// worker stuck in a decode.
const STOP_WAIT: Duration = Duration::from_millis(1500);
const WORKER_WAIT: Duration = Duration::from_secs(1);
/// The decode times kept for the next `stats`: the newest, so that a host that never asks does
/// not make them grow.
const TIMES_KEPT: usize = 512;

/// One sink's decoding, on a thread of its own ("pylon-media decode <sink>"), with its pools.
pub struct DecodeStage {
    sink: SinkId,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnected when the stage's thread has ended.
    ended: Receiver<()>,
}

/// What the stage's thread and its owner share.
struct Shared {
    stop: AtomicBool,
    /// Set by `test_fail`, taken by the stage's thread.
    fail_hardware: AtomicBool,
    fail_sink: AtomicBool,
    tally: Mutex<Tally>,
    leases: Leases,
}

#[derive(Default)]
struct Tally {
    decoded: u64,
    dropped_decode: u64,
    dropped_no_surface: u64,
    dropped_late: u64,
    /// Decode times in ms since the last `stats`, the newest `TIMES_KEPT`.
    times: VecDeque<f64>,
    decoder: Option<DecoderInfo>,
}

impl Tally {
    fn decode_time(&mut self, time: Duration) {
        if self.times.len() >= TIMES_KEPT {
            self.times.pop_front();
        }
        self.times.push_back(time.as_secs_f64() * 1000.0);
    }
}

impl Shared {
    fn tally(&self) -> std::sync::MutexGuard<'_, Tally> {
        self.tally.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl DecodeStage {
    /// Starts decoding `frames` (from `VideoSinkAdded`) for `sink`, handing each picture to
    /// `pictures` (from `Presenter::add_sink`) and telling `notices`.
    pub fn start(
        sink: SinkId,
        codec: RecvCodec,
        policy: DecodePolicy,
        device: GpuDevice,
        frames: Receiver<ReceivedFrame>,
        pictures: PictureSender,
        notices: Sender<DecodeNotice>,
    ) -> Result<DecodeStage, DecodeFailure> {
        Self::start_with_notice_cb(sink, codec, policy, device, frames, pictures, move |notice| {
            let _ = notices.send(notice);
        })
    }

    /// Starts decoding `frames`, delivering notices directly via `on_notice` without a forwarding
    /// thread.
    pub(crate) fn start_with_notice_cb(
        sink: SinkId,
        codec: RecvCodec,
        policy: DecodePolicy,
        device: GpuDevice,
        frames: Receiver<ReceivedFrame>,
        pictures: PictureSender,
        on_notice: impl Fn(DecodeNotice) + Send + 'static,
    ) -> Result<DecodeStage, DecodeFailure> {
        if software_decoder(codec).is_none() {
            return Err(DecodeFailure::Decoder(format!("no decoder for {} here", codec.name())));
        }
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            fail_hardware: AtomicBool::new(false),
            fail_sink: AtomicBool::new(false),
            tally: Mutex::default(),
            leases: Leases::new(SINK_SURFACES),
        });
        let hardware = policy.hardware && !device.hardware_disabled();
        let (ended_tx, ended) = mpsc::channel();
        let run = Run {
            sink,
            codec,
            device,
            frames,
            pictures,
            notices: Box::new(on_notice),
            shared: shared.clone(),
            worker: None,
            hardware,
            worker_hardware: hardware,
            fresh_device: false,
            waiting_key: true,
            wished: None,
            failures: 0,
            nothing: 0,
            _ended: ended_tx,
        };
        let thread = std::thread::Builder::new()
            .name(format!("pylon-media decode {}", sink.0))
            .spawn(move || run.run())
            .map_err(|e| DecodeFailure::Internal(format!("decode thread: {e}")))?;
        Ok(DecodeStage { sink, shared, thread: Some(thread), ended })
    }

    /// Its counters now: decoded, errors, `decode_ms_median` / `max` since the last call,
    /// `no_surface` and `late` drops, surfaces held outside, the decoder in use.
    pub fn stats(&mut self) -> DecodeStats {
        let mut tally = self.shared.tally();
        let mut times: Vec<f64> = std::mem::take(&mut tally.times).into();
        times.sort_by(f64::total_cmp);
        DecodeStats {
            frames_decoded: tally.decoded,
            frames_dropped_decode: tally.dropped_decode,
            frames_dropped_no_surface: tally.dropped_no_surface,
            frames_dropped_late: tally.dropped_late,
            decode_ms_median: (!times.is_empty()).then(|| times[times.len() / 2]),
            decode_ms_max: times.last().copied(),
            surfaces_held: self.shared.leases.held() as u32,
            decoder: tally.decoder.clone(),
        }
    }

    /// For the host's test hooks: makes the sink's hardware decoder count as failed, or the sink
    /// fail, at its next picture (the sink's failure also without one, within a tick).
    pub fn test_fail(&self, part: TestFailure) {
        let flag = match part {
            TestFailure::Hardware => &self.shared.fail_hardware,
            TestFailure::Sink => &self.shared.fail_sink,
        };
        flag.store(true, Ordering::Release);
    }

    /// Stops it. Its thread is joined unless it is stuck in a driver call, which is left behind
    /// (the process exits within 2 s regardless).
    pub fn stop(mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            match self.ended.recv_timeout(STOP_WAIT) {
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = thread.join();
                }
                _ => tracing::warn!(sink = self.sink.0, "the decode thread did not end: left behind"),
            }
        }
    }
}

impl Drop for DecodeStage {
    fn drop(&mut self) {
        // A stage dropped without `stop` still ends its thread, without waiting for it.
        self.shared.stop.store(true, Ordering::Release);
    }
}

/// The stage's thread.
struct Run {
    sink: SinkId,
    codec: RecvCodec,
    device: GpuDevice,
    frames: Receiver<ReceivedFrame>,
    pictures: PictureSender,
    notices: Box<dyn Fn(DecodeNotice) + Send + 'static>,
    shared: Arc<Shared>,
    worker: Option<Worker>,
    /// Hardware may still be tried: the policy allows it and no hardware decoder gave way.
    hardware: bool,
    /// The worker's decoder is (or may become) a hardware one: what its deadline is.
    worker_hardware: bool,
    /// The next worker opens its device afresh: a stuck one was left behind on this one.
    fresh_device: bool,
    /// Pictures are skipped until a key picture: at the start, and after a failure.
    waiting_key: bool,
    /// When the wish for a key picture was last told.
    wished: Option<Instant>,
    /// Failures in a row of pictures fed.
    failures: u32,
    /// Pictures in a row fed that gave nothing.
    nothing: u32,
    /// Dropped when the thread ends, which `stop` waits for.
    _ended: Sender<()>,
}

/// What ends the stage's loop.
enum End {
    /// Stopped, the sink's pictures ended, or the presenter is gone.
    Quiet,
    Failed(DecodeFailure),
}

impl Run {
    fn run(mut self) {
        let end = self.pump();
        if let End::Failed(failure) = end {
            tracing::warn!(sink = self.sink.0, ?failure, "decoding failed");
            (self.notices)(DecodeNotice::Failed { sink: self.sink, failure });
        }
        if let Some(worker) = self.worker.take() {
            worker.finish();
        }
    }

    fn pump(&mut self) -> End {
        loop {
            if self.shared.stop.load(Ordering::Acquire) {
                return End::Quiet;
            }
            if self.shared.fail_sink.swap(false, Ordering::AcqRel) {
                return End::Failed(DecodeFailure::Internal("failed by a test hook".into()));
            }
            if self.shared.fail_hardware.swap(false, Ordering::AcqRel) {
                if self.hardware {
                    self.give_up_hardware("failed by a test hook".into());
                } else {
                    tracing::info!(sink = self.sink.0, "a test hook failed hardware decoding, but the sink decodes in software");
                }
            }
            match self.frames.recv_timeout(TICK) {
                Ok(frame) => {
                    if let Some(end) = self.take(frame) {
                        return end;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    // A wish told once is told again while nothing comes; before any was told the
                    // receive session asks for the sink's first key picture itself.
                    if self.waiting_key && self.wished.is_some_and(|at| at.elapsed() >= WISH_AGAIN_WITHOUT) {
                        self.wish();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return End::Quiet,
            }
        }
    }

    fn wish(&mut self) {
        self.wished = Some(Instant::now());
        (self.notices)(DecodeNotice::KeyFrameWanted(self.sink));
    }

    /// Hardware gives way to software from the next key picture.
    fn give_up_hardware(&mut self, why: String) {
        tracing::warn!(sink = self.sink.0, why, "hardware decoding gives way to software from the next key picture");
        self.hardware = false;
        self.failures = 0;
        self.nothing = 0;
        self.waiting_key = true;
        self.wish();
    }

    /// One picture of the sink: skipped, or decoded and handed on. `Some` ends the stage.
    fn take(&mut self, frame: ReceivedFrame) -> Option<End> {
        if self.waiting_key && !frame.key {
            self.shared.tally().dropped_decode += 1;
            if self.wished.is_none_or(|at| at.elapsed() >= WISH_AGAIN_WITH_PICTURES) {
                self.wish();
            }
            return None;
        }
        let ReceivedFrame { key, rtp_time, capture_time, arrival, layers, data, .. } = frame;
        // Held until the picture is decoded: its decoder is made within that.
        #[cfg(target_os = "linux")]
        let _opening = self.turn_to_open();
        if self.worker.is_none() {
            let fresh = std::mem::take(&mut self.fresh_device);
            match Worker::start(self.sink, self.codec, self.device.clone(), fresh, self.shared.leases.clone(), self.hardware) {
                Ok(worker) => {
                    self.worker = Some(worker);
                    self.worker_hardware = self.hardware;
                }
                Err(failure) => return Some(End::Failed(failure)),
            }
        }
        let hardware_deadline = self.worker_hardware && self.hardware;
        let deadline = if hardware_deadline { HARDWARE_DEADLINE } else { SOFTWARE_DEADLINE };
        let worker = self.worker.as_mut()?;
        let layers = layers.into_iter().map(|layer| layer.range).collect();
        let reply = match worker.decode(Job { data, layers, key, software_only: !self.hardware }, self.worker_hardware, deadline) {
            Ok(reply) => reply,
            Err(lost) => {
                // The worker is stuck or gone: it is left behind with whatever it holds.
                self.worker = None;
                #[cfg(target_os = "windows")]
                if marks_the_device_stuck(&lost, self.device.same_device_direct()) {
                    self.device.mark_stuck();
                    return Some(End::Failed(DecodeFailure::Surfaces("the GPU device is stuck".into())));
                }
                if lost == (Lost::Stuck { in_hardware: true }) && hardware_deadline {
                    self.shared.tally().dropped_decode += 1;
                    self.fresh_device = true;
                    self.give_up_hardware(format!("a hardware decode did not return within {} ms", HARDWARE_DEADLINE.as_millis()));
                    return None;
                }
                return Some(End::Failed(DecodeFailure::Internal(match lost {
                    Lost::Stuck { .. } => format!("a decode did not return within {} s", SOFTWARE_DEADLINE.as_secs()),
                    Lost::Ended => "the decoder thread ended".into(),
                })));
            }
        };
        self.worker_hardware = reply.hardware;
        if let Some(why) = reply.gave_way {
            tracing::warn!(sink = self.sink.0, why, "hardware decoding gave way to software at once");
            self.hardware = false;
            self.failures = 0;
            self.nothing = 0;
        }
        match reply.done {
            Done::Picture(picture) => {
                self.went_through(picture.opened.clone());
                let mut tally = self.shared.tally();
                tally.decoded += 1;
                tally.decode_time(picture.decode_time);
                drop(tally);
                let (width, height) = picture.surface.size();
                let frame = DecodedFrame {
                    sink: self.sink,
                    surface: picture.surface,
                    width,
                    height,
                    visible: picture.visible,
                    color: picture.color,
                    key,
                    rtp_time,
                    capture_time,
                    arrival,
                    decoded: picture.decoded,
                    decode_time: picture.decode_time,
                };
                match self.pictures.try_send(frame) {
                    Ok(()) => None,
                    Err(TrySendError::Full(_)) => {
                        self.shared.tally().dropped_late += 1;
                        None
                    }
                    Err(TrySendError::Disconnected(_)) => Some(End::Quiet),
                }
            }
            Done::NoSurface { opened } => {
                self.went_through(opened);
                let mut tally = self.shared.tally();
                tally.decoded += 1;
                tally.dropped_no_surface += 1;
                None
            }
            #[cfg(any(target_os = "windows", test))]
            Done::StillBusy(why) => {
                // The decoder has the picture, so the ones after it decode on from it: this one alone
                // is not shown, and no key picture is needed.
                tracing::debug!(sink = self.sink.0, why, "a decoded picture is dropped: its surface was not ready in time");
                self.went_through(None);
                let mut tally = self.shared.tally();
                tally.decoded += 1;
                tally.dropped_late += 1;
                None
            }
            Done::Nothing if key => {
                self.shared.tally().dropped_decode += 1;
                self.failed("a key picture gave no picture".into())
            }
            Done::Nothing => {
                self.shared.tally().dropped_decode += 1;
                self.nothing += 1;
                if self.nothing < NOTHING_IN_A_ROW {
                    return None;
                }
                self.nothing = 0;
                self.failed(format!("{NOTHING_IN_A_ROW} pictures in a row gave none"))
            }
            Done::NeedKey => {
                self.shared.tally().dropped_decode += 1;
                self.waiting_key = true;
                self.wish();
                None
            }
            Done::PictureFailed(why) => {
                self.shared.tally().dropped_decode += 1;
                self.failed(why)
            }
            Done::Failed(failure) => Some(End::Failed(failure)),
        }
    }

    /// The sink's turn to make its hardware decoder, which is made with its first picture; none once
    /// that came out, or in software. Where a free goes on for longer than `FREE_WAIT`, the sink
    /// begins in software.
    #[cfg(target_os = "linux")]
    fn turn_to_open(&mut self) -> Option<crate::video::linux::nvdec::Opening> {
        let made = self.shared.tally().decoder.as_ref().is_some_and(|decoder| decoder.hardware);
        if !self.hardware || made {
            return None;
        }
        let began = Instant::now();
        let opening = self.device.opening(FREE_WAIT);
        let waited_ms = began.elapsed().as_secs_f64() * 1000.0;
        if opening.is_none() {
            tracing::warn!(sink = self.sink.0, waited_ms, "a decoder is still being freed: this one is made in software");
            self.hardware = false;
        } else if waited_ms >= 1.0 {
            tracing::debug!(sink = self.sink.0, waited_ms, "waited for the free of another decoder");
        }
        opening
    }

    /// A picture fed failed: after three in a row hardware gives way and software ends the sink;
    /// before, the sink waits for a key picture.
    fn failed(&mut self, why: String) -> Option<End> {
        self.failures += 1;
        tracing::debug!(sink = self.sink.0, failures = self.failures, why, "a picture failed to decode");
        if self.failures < FAILURES_IN_A_ROW {
            self.waiting_key = true;
            self.wish();
            return None;
        }
        if self.worker_hardware && self.hardware {
            self.give_up_hardware(why);
            return None;
        }
        Some(End::Failed(DecodeFailure::Decoder(why)))
    }

    /// A picture fed came out of the decoder; `opened` is the decoder, on its first picture.
    fn went_through(&mut self, opened: Option<DecoderInfo>) {
        self.failures = 0;
        self.nothing = 0;
        self.waiting_key = false;
        self.wished = None;
        if let Some(decoder) = opened {
            tracing::info!(sink = self.sink.0, decoder = decoder.name, hardware = decoder.hardware, "decoding");
            self.shared.tally().decoder = Some(decoder.clone());
            (self.notices)(DecodeNotice::Opened { sink: self.sink, decoder });
        }
    }
}

/// One picture's data for the worker: its layer frames, in the order they are fed.
struct Job {
    data: Vec<u8>,
    layers: Vec<std::ops::Range<usize>>,
    key: bool,
    /// Hardware has given way: a hardware decoder in use is dropped, software decodes from here.
    software_only: bool,
}

/// What the worker tells the stage while it has a picture.
enum Said {
    /// Software decodes from here: no hardware decoder is in use any more.
    InSoftware,
    /// It is done with the picture.
    Reply(Box<Reply>),
}

/// What the worker made of a picture, and with what.
struct Reply {
    done: Done,
    /// The decoder in use after it is a hardware one.
    hardware: bool,
    /// Hardware gave way to software at this picture, and why.
    gave_way: Option<String>,
}

enum Done {
    Picture(Picture),
    /// Decoded, but every lease of the sink is out: dropped.
    NoSurface { opened: Option<DecoderInfo> },
    /// The decoder gave no picture for it.
    Nothing,
    /// Decoded, but the device was busy with others' work for longer than a picture waits for it.
    #[cfg(any(target_os = "windows", test))]
    StillBusy(String),
    /// Hardware handed over on a non-key picture: wait for a key picture without charging software
    /// a failure.
    NeedKey,
    /// This picture failed to decode.
    PictureFailed(String),
    /// The decoder or the pool cannot go on.
    Failed(DecodeFailure),
}

/// A decoded picture in its surface.
struct Picture {
    surface: Surface,
    visible: Rect,
    color: ColorDescription,
    decoded: Instant,
    decode_time: Duration,
    /// The decoder, on the first picture it decoded.
    opened: Option<DecoderInfo>,
}

/// How a worker was lost.
#[derive(Debug, PartialEq, Eq)]
enum Lost {
    /// A decode did not come back by its deadline, in a hardware decoder or in software.
    Stuck { in_hardware: bool },
    /// Its thread ended.
    Ended,
}

/// Whether a worker lost so leaves the GPU device stuck, on a device the video layer draws with too:
/// a hardware decode that does not come back may hold the device's lock for good. A software decode
/// holds nothing of the device, however slow it is.
#[cfg(any(target_os = "windows", test))]
fn marks_the_device_stuck(lost: &Lost, same_device_direct: bool) -> bool {
    same_device_direct && *lost == Lost::Stuck { in_hardware: true }
}

/// What a decoded hardware picture is that could not be fenced on the device: with the context's lock
/// never had (`had_the_lock`), others were busy with the device for as long as a picture waits, and
/// nothing is wrong with the picture or the device. `removed`: why the device is gone, if it is.
#[cfg(any(target_os = "windows", test))]
fn not_fenced(had_the_lock: bool, removed: Option<String>, why: String) -> Done {
    match removed {
        Some(gone) => Done::Failed(DecodeFailure::Surfaces(gone)),
        None if had_the_lock => Done::PictureFailed(why),
        None => Done::StillBusy(why),
    }
}

/// The worker thread, as the stage sees it.
struct Worker {
    sink: SinkId,
    jobs: Sender<Job>,
    said: Receiver<Said>,
    /// `None` once given up on.
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(sink: SinkId, codec: RecvCodec, device: GpuDevice, fresh: bool, leases: Leases, hardware: bool) -> Result<Worker, DecodeFailure> {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (said_tx, said) = mpsc::channel();
        let mut decoding = Decoding {
            said: said_tx.clone(),
            codec,
            device,
            fresh,
            leases,
            #[cfg(target_os = "windows")]
            slice_leases: Leases::new(DIRECT_SLICE_LEASES),
            #[cfg(target_os = "windows")]
            slice_event: std::cell::RefCell::default(),
            hardware,
            engine: None,
            untold: None,
            gave_way: None,
            pool: None,
            nv12: None,
            #[cfg(target_os = "linux")]
            va_exports: VaExportCache::default(),
        };
        let thread = std::thread::Builder::new()
            .name(format!("pylon-media decoder {}", sink.0))
            .spawn(move || {
                for job in job_rx {
                    let reply = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decoding.decode(job))) {
                        Ok(reply) => reply,
                        Err(_) => {
                            let _ = said_tx.send(Said::Reply(Box::new(Reply {
                                done: Done::Failed(DecodeFailure::Internal("decoder thread panicked".into())),
                                hardware: false,
                                gave_way: None,
                            })));
                            return;
                        }
                    };
                    if said_tx.send(Said::Reply(Box::new(reply))).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| DecodeFailure::Internal(format!("decoder thread: {e}")))?;
        Ok(Worker { sink, jobs, said, thread: Some(thread) })
    }

    /// Decodes one picture, waiting for it at most `deadline`; `in_hardware`: its decoder is a
    /// hardware one, or may become one. When hardware gives way to software meanwhile, software has
    /// `SOFTWARE_DEADLINE` from then on.
    fn decode(&mut self, job: Job, mut in_hardware: bool, mut deadline: Duration) -> Result<Reply, Lost> {
        if self.jobs.send(job).is_err() {
            return Err(Lost::Ended);
        }
        let mut until = Instant::now() + deadline;
        loop {
            match self.said.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Said::Reply(reply)) => return Ok(*reply),
                Ok(Said::InSoftware) => {
                    if std::mem::take(&mut in_hardware) {
                        deadline = SOFTWARE_DEADLINE;
                        until = Instant::now() + deadline;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    tracing::error!(sink = self.sink.0, ?deadline, in_hardware, "a decode did not return in time: its thread is left behind");
                    self.thread = None;
                    return Err(Lost::Stuck { in_hardware });
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Lost::Ended),
            }
        }
    }

    /// Ends the worker: its thread ends after the decode it is in, if any, and is joined if it
    /// ends within `WORKER_WAIT`.
    fn finish(self) {
        let Worker { sink, jobs, said, thread } = self;
        drop(jobs);
        let Some(thread) = thread else {
            return;
        };
        // The worker's thread drops its end of `said` when it ends: what is still in it is
        // drained, then the disconnection says it has ended.
        let until = Instant::now() + WORKER_WAIT;
        loop {
            match said.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(_) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = thread.join();
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    tracing::warn!(sink = sink.0, "the decoder thread did not end: left behind");
                    return;
                }
            }
        }
    }
}

/// A hardware picture that is of no frames context a decoder here made: the video layer would take
/// its surface for another one's.
#[cfg(any(target_os = "linux", target_os = "windows"))]
const NO_GENERATION: &str = "the picture's frames context has no generation";

/// Maximum direct slices leased simultaneously from FFmpeg's D3D11VA decode texture array per
/// sink (matches `D3D11_SPARE_SURFACES = 4 + 4` in `decoder.rs`, Ruling 87).
#[cfg(target_os = "windows")]
const DIRECT_SLICE_LEASES: usize = 4;

/// Caches exported VA-API DMA-BUF descriptors per `(pool_generation, surface_id)` so repeated
/// decoded frames sync with `vaSyncSurface` instead of re-exporting and dup/closing descriptors.
/// Cleared automatically whenever `pool_generation` changes.
#[cfg(any(target_os = "linux", test))]
struct VaExportCache<T> {
    generation: Option<u64>,
    entries: std::collections::HashMap<u32, Arc<T>>,
}

#[cfg(any(target_os = "linux", test))]
impl<T> Default for VaExportCache<T> {
    fn default() -> Self {
        VaExportCache { generation: None, entries: std::collections::HashMap::new() }
    }
}

#[cfg(any(target_os = "linux", test))]
impl<T> VaExportCache<T> {
    fn get(&mut self, generation: u64, surface_id: u32) -> Option<Arc<T>> {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.entries.clear();
            return None;
        }
        self.entries.get(&surface_id).cloned()
    }

    fn insert(&mut self, generation: u64, surface_id: u32, value: Arc<T>) {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.entries.clear();
        }
        self.entries.insert(surface_id, value);
    }

    fn clear(&mut self) {
        self.generation = None;
        self.entries.clear();
    }
}

/// The worker thread's own: the device, the decoder, and the pool and picture of the size in force.
struct Decoding {
    /// Where it tells that software decodes from here on.
    said: Sender<Said>,
    codec: RecvCodec,
    device: GpuDevice,
    /// The device is to be opened afresh before anything is made on it.
    fresh: bool,
    leases: Leases,
    #[cfg(target_os = "windows")]
    slice_leases: Leases,
    #[cfg(target_os = "windows")]
    slice_event: std::cell::RefCell<crate::video::windows::device::Event>,
    /// A hardware decoder may be opened.
    hardware: bool,
    engine: Option<Engine>,
    /// The decoder in use, until its first picture tells it.
    untold: Option<DecoderInfo>,
    /// Why hardware gave way at this picture.
    gave_way: Option<String>,
    pool: Option<UploadPool>,
    /// The NV12 picture a decoded one is converted into before its upload, of the pool's size.
    nv12: Option<Nv12Picture>,
    #[cfg(target_os = "linux")]
    va_exports: VaExportCache<super::surface::Exported>,
}

impl Decoding {
    fn decode(&mut self, job: Job) -> Reply {
        let done = self.decode_job(&job);
        let hardware = self.engine.as_ref().is_some_and(Engine::is_hardware);
        Reply { done, hardware, gave_way: self.gave_way.take() }
    }

    /// Hardware gives way: the hardware decoder in use, if any, is dropped and software opened.
    fn open_software(&mut self, why: Option<String>) -> Result<(), DecodeFailure> {
        self.hardware = false;
        self.engine = None;
        #[cfg(target_os = "linux")]
        self.va_exports.clear();
        if let Some(why) = why {
            self.gave_way = Some(why);
        }
        let _ = self.said.send(Said::InSoftware);
        let engine = Engine::software(self.codec).map_err(DecodeFailure::Decoder)?;
        self.untold = Some(engine.info());
        self.engine = Some(engine);
        Ok(())
    }

    fn decode_job(&mut self, job: &Job) -> Done {
        let began = Instant::now();
        if std::mem::take(&mut self.fresh) {
            match self.device.reopen() {
                Ok(device) => self.device = device,
                Err(failure) => return Done::Failed(failure),
            }
        }
        if job.software_only && self.engine.as_ref().is_some_and(Engine::is_hardware) {
            self.engine = None;
            self.hardware = false;
        }
        if self.hardware && self.device.hardware_disabled() {
            self.hardware = false;
        }
        if self.engine.is_none() {
            let opened = if self.hardware {
                match Engine::hardware(self.codec, &self.device) {
                    Ok(engine) => {
                        self.untold = Some(engine.info());
                        self.engine = Some(engine);
                        Ok(())
                    }
                    Err(why) => self.open_software(Some(why)),
                }
            } else {
                self.open_software(None)
            };
            if let Err(failure) = opened {
                return Done::Failed(failure);
            }
        }
        self.run_engine(job, began)
    }

    /// Disables hardware decoding on this call's device and hands over to software at once when a
    /// hardware picture is exported in a layout the device does not accept.
    #[cfg(any(target_os = "linux", test))]
    fn wrong_hardware_layout(&mut self, job: &Job, began: Instant, why: String) -> Done {
        self.device.disable_hardware();
        if let Err(failure) = self.open_software(Some(why)) {
            return Done::Failed(failure);
        }
        if !job.key {
            return Done::NeedKey;
        }
        self.run_engine(job, began)
    }

    fn run_engine(&mut self, job: &Job, began: Instant) -> Done {
        let packets = || job.layers.iter().filter_map(|range| job.data.get(range.clone()));
        let Some(engine) = self.engine.as_mut() else {
            return Done::Failed(DecodeFailure::Internal("no decoder".into()));
        };
        let mut decoded = engine.decode(packets());
        if let Err(DecodeError::Refused(why)) = &decoded {
            // The format setup refused the stream: software takes the same picture when it is a
            // key picture, the next key picture otherwise.
            let why = why.clone();
            if let Err(failure) = self.open_software(Some(why.clone())) {
                return Done::Failed(failure);
            }
            if !job.key {
                return Done::NeedKey;
            }
            let Some(engine) = self.engine.as_mut() else {
                return Done::Failed(DecodeFailure::Internal("no decoder".into()));
            };
            decoded = engine.decode(packets());
        }
        // In the decoder that took the picture, not in one that refused it.
        #[cfg(test)]
        super::decoder::test_stall(&self.device);
        // When the decoder returned: on the GPU the picture may still be decoding.
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        let out_of_decoder = Instant::now();
        // A device that is gone (a D3D11 device removed) ends the sink at once: no decoder and no
        // surface works on it any more, and waiting for key pictures would only repeat the failure.
        let device = &self.device;
        let gone = || device.removed().map(|why| Done::Failed(DecodeFailure::Surfaces(why)));
        match decoded {
            Ok(true) => {}
            Ok(false) => return Done::Nothing,
            Err(DecodeError::Picture(why) | DecodeError::Refused(why)) => return gone().unwrap_or(Done::PictureFailed(why)),
            Err(DecodeError::Stream(why)) => return Done::Failed(DecodeFailure::Stream(why)),
        }
        let in_hardware = self.engine.as_ref().is_some_and(Engine::is_hardware);
        let Some(output) = self.engine.as_ref().and_then(Engine::picture) else {
            return Done::Nothing;
        };
        // A hardware picture whose surface cannot be made ready (synced, exported, copied) is a
        // failed picture: a driver may report a broken picture only there. A software picture's
        // surface is our own upload, and one that fails means the device cannot make surfaces.
        let surface_failed = |why: String| {
            gone().unwrap_or_else(|| if in_hardware { Done::PictureFailed(why) } else { Done::Failed(DecodeFailure::Surfaces(why)) })
        };
        // A picture put into a surface: an importer that kept the surface's keyed mutex fails this
        // picture alone, in hardware as in software. An upload texture the GPU still used past the
        // bound of the tries to map it costs the picture alone too, and says nothing against it.
        let place_failed = |e: PlaceError| match e {
            #[cfg(target_os = "windows")]
            PlaceError::KeyHeld(why) => gone().unwrap_or(Done::PictureFailed(why)),
            #[cfg(target_os = "windows")]
            PlaceError::StillBusy(why) => gone().unwrap_or(Done::StillBusy(why)),
            PlaceError::Surfaces(e) => surface_failed(e.to_string()),
        };
        match output {
            Output::Planar(frame) => {
                #[cfg(test)]
                if in_hardware
                    && let Some(modifier) = super::decoder::test_export_modifier(&self.device)
                    && let Err(why) = super::surface::check_exported_layout(self.device.layout(), modifier)
                {
                    return self.wrong_hardware_layout(job, began, why);
                }
                let info = picture_info(frame);
                if self.leases.held() >= self.leases.limit() {
                    return Done::NoSurface { opened: self.untold.take() };
                }
                let size = surface_size(info.width, info.height);
                if self.pool.as_ref().is_none_or(|pool| pool.dimensions() != size) {
                    self.pool = None;
                    self.nv12 = None;
                    match UploadPool::sharing(&self.device, size.0, size.1, self.leases.clone()) {
                        Ok(pool) => self.pool = Some(pool),
                        Err(e) => return Done::Failed(DecodeFailure::Surfaces(e.to_string())),
                    }
                }
                let Some(pool) = &self.pool else {
                    return Done::Failed(DecodeFailure::Internal("no pool".into()));
                };
                #[cfg(test)]
                if super::decoder::test_surface_fails(&self.device) {
                    return surface_failed("the fake surface fails as told".into());
                }
                let surface = if pool.is_cpu() {
                    let mut convert_err = None;
                    let placed = pool.place_in_memory(|dst| {
                        planar_to_nv12(frame, dst).inspect_err(|e| convert_err = Some(e.to_string()))
                    });
                    if let Some(why) = convert_err {
                        return Done::Failed(DecodeFailure::Decoder(why));
                    }
                    match placed {
                        Ok(Some(surface)) => surface,
                        Ok(None) => return Done::NoSurface { opened: self.untold.take() },
                        Err(e) => return place_failed(e),
                    }
                } else {
                    if self.nv12.is_none() {
                        match Nv12Picture::new(size.0, size.1) {
                            Ok(picture) => self.nv12 = Some(picture),
                            Err(e) => return Done::Failed(DecodeFailure::Surfaces(e.to_string())),
                        }
                    }
                    let Some(nv12) = self.nv12.as_mut() else {
                        return Done::Failed(DecodeFailure::Internal("no pool".into()));
                    };
                    if let Err(e) = planar_to_nv12(frame, nv12) {
                        return Done::Failed(DecodeFailure::Decoder(e.to_string()));
                    }
                    match pool.place(nv12) {
                        Ok(Some(surface)) => surface,
                        Ok(None) => return Done::NoSurface { opened: self.untold.take() },
                        Err(e) => return place_failed(e),
                    }
                };
                // A fake hardware picture that refers to a frames context is told apart by it, as a
                // hardware picture is.
                #[cfg(test)]
                let surface = match frames_generation(frame) {
                    Some(generation) => surface.of_generation(generation),
                    None => surface,
                };
                let decoded = Instant::now();
                Done::Picture(Picture {
                    surface,
                    visible: super::decoder::visible_part(frame),
                    color: info.color,
                    decoded,
                    decode_time: decoded - began,
                    opened: self.untold.take(),
                })
            }
            #[cfg(target_os = "linux")]
            Output::Vaapi(frame) => {
                let Some(counted) = self.leases.take() else {
                    return Done::NoSurface { opened: self.untold.take() };
                };
                let info = picture_info(frame);
                let visible = super::decoder::visible_part(frame);
                let Some(generation) = frames_generation(frame) else {
                    return surface_failed(NO_GENERATION.into());
                };
                // The lease holds a reference of its own to the decoder's frame.
                let leased = match crate::video::ffi::Frame::alloc() {
                    Ok(leased) => leased,
                    Err(e) => return Done::Failed(DecodeFailure::Surfaces(e.to_string())),
                };
                // SAFETY: both frames are valid; the new one takes a reference to the picture.
                if let Err(e) = crate::video::ffi::check(unsafe { ffmpeg_sys_next::av_frame_ref(leased.0, frame) }, "lease the picture") {
                    return Done::Failed(DecodeFailure::Surfaces(e.to_string()));
                }
                // Reuse exported DMA-BUF descriptors per `(pool_generation, surface_id)`, syncing
                // on cache hits so `decoded` still reflects completed GPU work.
                let (surface_id, _, _) = Surface::va_frame_info(&leased);
                let surface = if let Some(exported) = self.va_exports.get(generation, surface_id) {
                    if let Err(e) = crate::video::linux::va::sync_surface(&leased) {
                        return surface_failed(format!("the picture's surface: {e}"));
                    }
                    Surface::from_va_cached(leased, generation, counted, exported)
                } else {
                    match Surface::export_va(&leased, self.device.layout()) {
                        Ok(exported) => {
                            self.va_exports.insert(generation, surface_id, exported.clone());
                            Surface::from_va_cached(leased, generation, counted, exported)
                        }
                        Err(VaSurfaceError::WrongLayout(why)) => return self.wrong_hardware_layout(job, began, why),
                        Err(VaSurfaceError::Export(e)) => return surface_failed(format!("the picture's surface: {e}")),
                    }
                };
                let decoded = Instant::now();
                tracing::trace!(
                    decoder_ms = (out_of_decoder - began).as_secs_f64() * 1000.0,
                    gpu_wait_ms = (decoded - out_of_decoder).as_secs_f64() * 1000.0,
                    surface = surface.id(),
                    "hardware picture"
                );
                Done::Picture(Picture { surface, visible, color: info.color, decoded, decode_time: decoded - began, opened: self.untold.take() })
            }
            #[cfg(target_os = "linux")]
            Output::Nvdec(frame) => {
                if self.leases.held() >= self.leases.limit() {
                    return Done::NoSurface { opened: self.untold.take() };
                }
                let info = picture_info(frame);
                let visible = super::decoder::visible_part(frame);
                let size = surface_size(frame.width as u32, frame.height as u32);
                if self.pool.as_ref().is_none_or(|pool| pool.dimensions() != size) {
                    self.pool = None;
                    self.nv12 = None;
                    match UploadPool::sharing(&self.device, size.0, size.1, self.leases.clone()) {
                        Ok(pool) => self.pool = Some(pool),
                        Err(e) => return Done::Failed(DecodeFailure::Surfaces(e.to_string())),
                    }
                }
                let Some(pool) = &self.pool else {
                    return Done::Failed(DecodeFailure::Internal("no pool".into()));
                };
                // The copy waits for the decode to finish on the GPU: `decoded` is when the picture
                // is in memory, ready to be shown.
                let surface = match pool.copy_out(frame) {
                    Ok(Some(surface)) => surface,
                    Ok(None) => return Done::NoSurface { opened: self.untold.take() },
                    Err(e) => return place_failed(e),
                };
                let decoded = Instant::now();
                tracing::trace!(
                    decoder_ms = (out_of_decoder - began).as_secs_f64() * 1000.0,
                    copy_ms = (decoded - out_of_decoder).as_secs_f64() * 1000.0,
                    surface = surface.id(),
                    "hardware picture"
                );
                Done::Picture(Picture { surface, visible, color: info.color, decoded, decode_time: decoded - began, opened: self.untold.take() })
            }
            #[cfg(target_os = "windows")]
            Output::D3d11(frame) => {
                if self.leases.held() >= self.leases.limit() {
                    return Done::NoSurface { opened: self.untold.take() };
                }
                let info = picture_info(frame);
                let visible = super::decoder::visible_part(frame);
                // Native same-device path: lease up to `DIRECT_SLICE_LEASES` (4) slices directly
                // from FFmpeg's decode array with zero pool copies; spill excess frames into the
                // same-device pool (`MiscFlags = 0`).
                if self.device.same_device_direct()
                    && let Some(d3d11) = self.device.d3d11()
                    && let Some(slice_counted) = self.slice_leases.take()
                {
                    let Some(counted) = self.leases.take() else {
                        return Done::NoSurface { opened: self.untold.take() };
                    };
                    let Some(generation) = frames_generation(frame) else {
                        return surface_failed(NO_GENERATION.into());
                    };
                    #[cfg(test)]
                    hold_the_context_lock_as_told(d3d11);
                    // Run only under the context's lock: whether it was had.
                    let mut had_the_lock = false;
                    let fenced = d3d11
                        .submit_timeout(Duration::from_millis(100), |_| {
                            had_the_lock = true;
                            Ok::<(), crate::Error>(())
                        })
                        .and_then(|val| d3d11.wait(val, &mut self.slice_event.borrow_mut()));
                    if let Err(e) = fenced {
                        return not_fenced(had_the_lock, device.removed(), e.to_string());
                    }
                    let leased = match crate::video::ffi::Frame::alloc() {
                        Ok(leased) => leased,
                        Err(e) => return Done::Failed(DecodeFailure::Surfaces(e.to_string())),
                    };
                    // SAFETY: both frames are valid; the new one takes a reference to the picture.
                    if let Err(e) = crate::video::ffi::check(unsafe { ffmpeg_sys_next::av_frame_ref(leased.0, frame) }, "lease direct D3D11 slice") {
                        return Done::Failed(DecodeFailure::Surfaces(e.to_string()));
                    }
                    let device_id = d3d11.device_id;
                    let size = hw_frame_coded_size(frame);
                    let surface = match Surface::from_d3d11_slice(leased, slice_counted, counted, device_id, generation, size.0, size.1) {
                        Ok(surface) => surface,
                        Err(e) => return surface_failed(e.to_string()),
                    };
                    let decoded = Instant::now();
                    tracing::trace!(
                        decoder_ms = (out_of_decoder - began).as_secs_f64() * 1000.0,
                        gpu_wait_ms = (decoded - out_of_decoder).as_secs_f64() * 1000.0,
                        slice = surface.id(),
                        "direct hardware D3D11 slice"
                    );
                    return Done::Picture(Picture { surface, visible, color: info.color, decoded, decode_time: decoded - began, opened: self.untold.take() });
                }
                // The picture is copied out of its slice from the top left, at its size rounded up
                // to even (the slice is larger: aligned for the driver).
                let size = surface_size(frame.width as u32, frame.height as u32);
                if self.pool.as_ref().is_none_or(|pool| pool.dimensions() != size) {
                    self.pool = None;
                    self.nv12 = None;
                    match UploadPool::sharing(&self.device, size.0, size.1, self.leases.clone()) {
                        Ok(pool) => self.pool = Some(pool),
                        Err(e) => return Done::Failed(DecodeFailure::Surfaces(e.to_string())),
                    }
                }
                let Some(pool) = &self.pool else {
                    return Done::Failed(DecodeFailure::Internal("no pool".into()));
                };
                // The copy is waited for, and it comes after the decode on the GPU: `decoded` is
                // when the surface is ready to be shown.
                let surface = match pool.copy_in(frame) {
                    Ok(Some(surface)) => surface,
                    Ok(None) => return Done::NoSurface { opened: self.untold.take() },
                    Err(e) => return place_failed(e),
                };
                let decoded = Instant::now();
                tracing::trace!(
                    decoder_ms = (out_of_decoder - began).as_secs_f64() * 1000.0,
                    gpu_wait_ms = (decoded - out_of_decoder).as_secs_f64() * 1000.0,
                    surface = surface.id(),
                    "hardware picture"
                );
                Done::Picture(Picture { surface, visible, color: info.color, decoded, decode_time: decoded - began, opened: self.untold.take() })
            }
        }
    }
}

/// Coded dimensions of a hardware picture: the `AVHWFramesContext` pool dimensions when present
/// and positive, falling back to `surface_size` of the frame's visible dimensions.
#[cfg(any(target_os = "windows", test))]
pub(super) fn hw_frame_coded_size(frame: &ffmpeg_sys_next::AVFrame) -> (u32, u32) {
    if !frame.hw_frames_ctx.is_null() {
        // SAFETY: `hw_frames_ctx` is a valid buffer reference owned by `frame`; when `data` is
        // non-null it points to an initialized `AVHWFramesContext`.
        let data = unsafe { (*frame.hw_frames_ctx).data };
        if !data.is_null() {
            // SAFETY: checked non-null above.
            let frames = unsafe { &*(data as *const ffmpeg_sys_next::AVHWFramesContext) };
            if frames.width > 0 && frames.height > 0 {
                return (frames.width as u32, frames.height as u32);
            }
        }
    }
    surface_size(frame.width.max(0) as u32, frame.height.max(0) as u32)
}

/// How long the next direct hardware picture finds the device's context lock held by another thread,
/// in ms: as the video layer holds it while it draws.
#[cfg(all(test, target_os = "windows"))]
pub(super) static HOLD_THE_CONTEXT_LOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Has another thread take the context lock for `HOLD_THE_CONTEXT_LOCK_MS`, once; returns once it is
/// taken.
#[cfg(all(test, target_os = "windows"))]
fn hold_the_context_lock_as_told(device: &Arc<crate::video::windows::device::DefaultDevice>) {
    let ms = HOLD_THE_CONTEXT_LOCK_MS.swap(0, Ordering::AcqRel);
    if ms == 0 {
        return;
    }
    let device = device.clone();
    let (taken_tx, taken) = mpsc::channel();
    std::thread::spawn(move || {
        device.try_with_context(Duration::from_secs(2), |_| {
            let _ = taken_tx.send(());
            std::thread::sleep(Duration::from_millis(ms));
        })
    });
    taken.recv().expect("the context lock was taken");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        LayerSpan,
        video::decode::{
            SurfaceLayout,
            decoder::TestHardware,
            tests::{clip, ivf_frames},
        },
    };

    const SINK: SinkId = SinkId(9);

    /// A worker on a device in memory with a fake hardware decoder told by `test`.
    fn worker(test: &Arc<TestHardware>, hardware: bool) -> Worker {
        let device = GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone());
        Worker::start(SINK, RecvCodec::Vp9, device, false, Leases::new(SINK_SURFACES), hardware).unwrap()
    }

    fn key_picture() -> Job {
        let data = ivf_frames(&clip("vp9-profile0-320x180.ivf")).1.swap_remove(0);
        Job { layers: std::iter::once(0..data.len()).collect(), data, key: true, software_only: false }
    }

    #[test]
    fn only_a_decode_that_does_not_come_back_from_a_hardware_decoder_marks_the_device_stuck() {
        let marked = |hardware: bool, refuse_stream: bool, stall_ms: u64, deadline: Duration| {
            let test = Arc::new(TestHardware::default());
            test.refuse_stream.store(refuse_stream, Ordering::Release);
            test.stall_ms.store(stall_ms, Ordering::Release);
            let lost = worker(&test, hardware).decode(key_picture(), hardware, deadline).err().expect("the decode takes longer than its deadline");
            assert!(!marks_the_device_stuck(&lost, false), "{lost:?} on a device the video layer does not draw with");
            marks_the_device_stuck(&lost, true)
        };
        let short = Duration::from_millis(100);
        assert!(marked(true, false, 1500, short), "a hardware decode");
        assert!(!marked(false, false, 1500, short), "a software decode");
        // Past the software deadline, which begins when software takes the picture over.
        assert!(!marked(true, true, 1500, short), "a software decode of a picture hardware refused");
        assert!(!marks_the_device_stuck(&Lost::Ended, true));
    }

    #[test]
    fn a_picture_not_fenced_because_others_kept_the_device_busy_is_no_failed_picture_and_only_a_device_that_is_gone_fails() {
        let not_fenced = |had_the_lock, removed: Option<&str>| super::not_fenced(had_the_lock, removed.map(String::from), "why".into());
        assert!(matches!(not_fenced(false, None), Done::StillBusy(why) if why == "why"));
        assert!(matches!(not_fenced(true, None), Done::PictureFailed(why) if why == "why"));
        for had_the_lock in [false, true] {
            assert!(matches!(not_fenced(had_the_lock, Some("removed")), Done::Failed(DecodeFailure::Surfaces(why)) if why == "removed"));
        }
    }

    #[test]
    fn a_picture_whose_surface_was_still_busy_is_dropped_alone_and_no_key_picture_is_asked_for() {
        // The worker's part played by hand: the second picture's surface is still busy.
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (said_tx, said) = mpsc::channel();
        std::thread::spawn(move || {
            for (n, _) in job_rx.iter().enumerate() {
                let now = Instant::now();
                let done = if n == 1 {
                    Done::StillBusy("the lock was busy".into())
                } else {
                    Done::Picture(Picture {
                        surface: Surface::empty(n as u32, 320, 180, None),
                        visible: Rect { x: 0, y: 0, width: 320, height: 180 },
                        color: ColorDescription { primaries: 1, transfer: 1, matrix: 1, full_range: false },
                        decoded: now,
                        decode_time: Duration::ZERO,
                        opened: None,
                    })
                };
                let _ = said_tx.send(Said::Reply(Box::new(Reply { done, hardware: true, gave_way: None })));
            }
        });
        let (_frames, frames) = mpsc::channel();
        let (pictures, handed_on) = PictureSender::detached(4);
        let (notices, told) = mpsc::channel();
        let (ended, _) = mpsc::channel();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            fail_hardware: AtomicBool::new(false),
            fail_sink: AtomicBool::new(false),
            tally: Mutex::default(),
            leases: Leases::new(SINK_SURFACES),
        });
        let mut run = Run {
            sink: SINK,
            codec: RecvCodec::Vp9,
            device: GpuDevice::memory(SurfaceLayout::Linear),
            frames,
            pictures,
            notices: Box::new(move |notice| {
                let _ = notices.send(notice);
            }),
            shared: shared.clone(),
            worker: Some(Worker { sink: SINK, jobs, said, thread: None }),
            hardware: true,
            worker_hardware: true,
            fresh_device: false,
            waiting_key: true,
            wished: None,
            failures: 0,
            nothing: 0,
            _ended: ended,
        };
        for n in 0..4u32 {
            let now = Instant::now();
            let layers = vec![LayerSpan { spatial: 0, range: 0..1 }];
            let frame = ReceivedFrame { sink: SINK, codec: RecvCodec::Vp9, key: n == 0, rtp_time: n, capture_time: None, arrival: now, complete: now, layers, data: vec![0] };
            assert!(run.take(frame).is_none(), "picture {n} ended the sink");
        }
        assert_eq!(handed_on.try_iter().map(|picture| picture.rtp_time).collect::<Vec<_>>(), vec![0, 2, 3]);
        let told: Vec<DecodeNotice> = told.try_iter().collect();
        assert!(told.is_empty(), "{told:?}");
        let tally = shared.tally();
        assert_eq!((tally.decoded, tally.dropped_late, tally.dropped_decode, run.failures), (4, 1, 0, 0));
    }

    #[test]
    fn the_decode_times_kept_for_the_next_stats_are_the_newest_few_hundred() {
        let mut tally = Tally::default();
        for ms in 0..(TIMES_KEPT as u64 + 100) {
            tally.decode_time(Duration::from_millis(ms));
        }
        assert_eq!(tally.times.len(), TIMES_KEPT);
        assert_eq!(tally.times.front().copied(), Some(100.0));
        assert_eq!(tally.times.back().copied(), Some((TIMES_KEPT as u64 + 99) as f64));
    }

    #[test]
    fn va_export_cache_reuses_same_generation_and_clears_on_generation_change() {
        let mut cache = VaExportCache::default();
        assert!(cache.get(1, 10).is_none());
        let first = Arc::new("gen1-surf10");
        cache.insert(1, 10, first.clone());
        assert!(Arc::ptr_eq(&cache.get(1, 10).unwrap(), &first));
        assert!(cache.get(1, 11).is_none());

        // Switching pool_generation invalidates prior entries.
        assert!(cache.get(2, 10).is_none());
        assert!(cache.entries.is_empty());
        let second = Arc::new("gen2-surf10");
        cache.insert(2, 10, second.clone());
        assert!(Arc::ptr_eq(&cache.get(2, 10).unwrap(), &second));

        cache.clear();
        assert!(cache.get(2, 10).is_none());
    }

    #[test]
    fn direct_cpu_pool_planar_to_nv12_matches_scratch_upload() {
        use ffmpeg_sys_next as ff;
        let frame = crate::video::ffi::Frame::alloc().unwrap();
        unsafe {
            (*frame.0).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            (*frame.0).width = 64;
            (*frame.0).height = 36;
            crate::video::ffi::check(ff::av_frame_get_buffer(frame.0, 0), "alloc").unwrap();
            let f = &*frame.0;
            for y in 0..36usize {
                std::slice::from_raw_parts_mut(f.data[0].add(y * f.linesize[0] as usize), 64).fill((y & 0xff) as u8);
            }
            for y in 0..18usize {
                std::slice::from_raw_parts_mut(f.data[1].add(y * f.linesize[1] as usize), 32).fill((y.wrapping_mul(3) & 0xff) as u8);
                std::slice::from_raw_parts_mut(f.data[2].add(y * f.linesize[2] as usize), 32).fill((y.wrapping_mul(5) & 0xff) as u8);
            }
        }
        let device = GpuDevice::memory(SurfaceLayout::Linear);
        let pool = UploadPool::new(&device, 64, 36, 2).unwrap();
        let mut scratch = Nv12Picture::new(64, 36).unwrap();
        planar_to_nv12(unsafe { &*frame.0 }, &mut scratch).unwrap();
        let old_bytes = pool.place(&scratch).map_err(crate::Error::from).unwrap().unwrap().download().unwrap().packed();
        let new_bytes = pool.place_in_memory(|dst| planar_to_nv12(unsafe { &*frame.0 }, dst)).map_err(crate::Error::from).unwrap().unwrap().download().unwrap().packed();
        assert_eq!(old_bytes, new_bytes);
    }
}
