// Screen capture on Linux: the desktop portal's ScreenCast for the choice, PipeWire for the
// frames, which reach the encoder as the DMA-BUFs the compositor made (or, when that cannot be
// agreed, from memory through an upload).
//
// One thread of its own runs the portal calls (on a small executor that stays in this module)
// and then PipeWire's loop. Frames wait there, newest first, until the pipeline takes one. A
// DMA-BUF taken goes back to the compositor when the pipeline asks for the next.
//
// Two kinds of producer hand the frames on. The protocol's (`CaptureProducer`) takes the newest
// frame out: one at a time on a capture. A share's (`ShareProducer`) looks at the newest and leaves
// it, so that each of several has every frame, and one that begins on a still screen has the frame
// that stands there: a share changes its encoder, its size or its rate by building another source on
// the capture that runs.

mod egl;
mod portal;
mod stream;
mod upload;

use std::{
    os::fd::OwnedFd,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use super::{DmaBufFrame, DmaBufObject, share::ShareFrame};
use crate::{
    Error,
    source::{CaptureReport, SourceControl, check_fps},
    video::{
        FrameProducer, Produced,
        bucket::{Pace, TokenBucket},
        software::picture::{MemoryFrame, PackedFormat, PicturePool},
        timing::CaptureClock,
    },
};

pub use super::fourcc_text;
pub(crate) use upload::Upload;

/// What the capture reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureEvent {
    /// The person chose and frames flow.
    Ready(CaptureInfo),
    /// The person said no in the dialog.
    Cancelled,
    /// The portal or PipeWire is not there or failed.
    Failed(String),
    /// The source changed its size (a resized window).
    Changed { width: u32, height: u32 },
    /// The stream ended by itself (stopped from the compositor, the window closed).
    Ended,
}

/// What was agreed with the compositor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureInfo {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc, `XR24` for BGRx.
    pub fourcc: u32,
    /// The DMA-BUF modifier, `None` on the memory path.
    pub modifier: Option<u64>,
    pub dmabuf: bool,
    /// For the next capture, so the portal may not need to ask again.
    pub restore_token: Option<String>,
    /// `monitor` or `window`.
    pub source: &'static str,
    /// `embedded` or `none`.
    pub cursor: &'static str,
}

/// A frame as PipeWire handed it over.
pub(crate) enum Raw {
    DmaBuf(DmaBufFrame),
    /// A mapped memory buffer: `height` lines of `stride` bytes at address `data`. Valid while
    /// its buffer is held, copied only when the pipeline takes it.
    Memory { width: u32, height: u32, fourcc: u32, stride: usize, data: usize },
}

/// A PipeWire buffer: its address, and the generation it was added in, so that a buffer added
/// later at the same address is not taken for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferId {
    pub address: usize,
    pub generation: u64,
}

/// A frame waiting for the pipeline, with the PipeWire buffer it holds.
pub(crate) struct Held {
    pub buffer: Option<BufferId>,
    pub raw: Raw,
    /// The frame's capture time: when the compositor composed it, or when it arrived when the
    /// compositor gave no usable time.
    pub arrived: Instant,
}

/// What the PipeWire loop is told by other threads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ToLoop {
    /// A buffer the pipeline is done with.
    Release(BufferId),
    Stop,
    /// Ask for memory buffers: the DMA-BUF import failed, or a share is encoded on the CPU.
    Memory,
}

#[derive(Default)]
pub(crate) struct State {
    /// The newest frame, until a newer one comes or the protocol's producer takes it out.
    pub pending: Option<Held>,
    /// Compositor timestamp for `pending`, stamped onto `clock` only when a producer takes it.
    pub pending_composed: Option<Instant>,
    /// Capture clock advanced only for frames taken by a producer.
    clock: CaptureClock,
    /// A share's producer has had `pending`.
    pub shown: bool,
    /// The buffers the shares' producers hold, one entry for each that holds it: such a buffer goes
    /// back to the compositor when the last of them lets go and a newer frame has come.
    pub held: Vec<BufferId>,
    pub ended: bool,
    /// The frames so far, which is the number of the newest.
    pub delivered: u64,
    pub taken: u64,
    pub dropped: u64,
    pub path: &'static str,
    /// Frames timed by their arrival, in all.
    pub untimed: u64,
}

impl State {
    /// `held` is the newest frame now. The buffer of the one before, unless a producer holds it: it
    /// is to go back to the compositor.
    #[cfg(test)]
    pub fn offer(&mut self, held: Held) -> Option<BufferId> {
        self.offer_composed(held, None)
    }

    /// As `offer`, carrying the compositor's timestamp to be stamped when a producer takes it.
    pub fn offer_composed(&mut self, held: Held, composed: Option<Instant>) -> Option<BufferId> {
        self.delivered += 1;
        let shown = std::mem::take(&mut self.shown);
        self.pending_composed = composed;
        let replaced = self.pending.replace(held)?;
        self.dropped += u64::from(!shown);
        replaced.buffer.filter(|buffer| !self.held.contains(buffer))
    }

    /// Stamps `pending` onto the capture clock so dropped frames never advance it.
    fn stamp_pending(&mut self) {
        let composed = self.pending_composed.take();
        if let Some(pending) = self.pending.as_mut() {
            pending.arrived = self.clock.stamp(pending.arrived, composed);
            self.untimed = self.clock.untimed;
        }
    }

    /// A share's producer is done with `buffer`. The buffer, when it is to go back to the
    /// compositor: nobody else holds it and a newer frame has come.
    fn let_go(&mut self, buffer: BufferId) -> Option<BufferId> {
        if let Some(at) = self.held.iter().position(|held| *held == buffer) {
            self.held.swap_remove(at);
        }
        let newest = self.pending.as_ref().and_then(|pending| pending.buffer);
        (newest != Some(buffer) && !self.held.contains(&buffer)).then_some(buffer)
    }
}

/// Between the PipeWire loop and the pipeline.
#[derive(Default)]
pub(crate) struct Shared {
    pub state: Mutex<State>,
    pub changed: Condvar,
    pub to_loop: Mutex<Option<pipewire::channel::Sender<ToLoop>>>,
    pub stop: AtomicBool,
    /// Pictures are wanted in memory: only memory buffers are offered, or asked for once the loop
    /// runs.
    pub memory: AtomicBool,
    /// What was sent toward the loop, for the tests.
    #[cfg(test)]
    pub sent: Mutex<Vec<ToLoop>>,
}

impl Shared {
    pub fn send(&self, message: ToLoop) {
        #[cfg(test)]
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(message);
        }
        if let Ok(to_loop) = self.to_loop.lock()
            && let Some(to_loop) = to_loop.as_ref()
        {
            let _ = to_loop.send(message);
        }
    }

    /// Asks the compositor for memory buffers from now on, once for a capture.
    pub fn ask_for_memory(&self) {
        // Before the loop is there to be told, it finds the flag when it starts.
        if !self.memory.swap(true, Ordering::SeqCst) {
            self.send(ToLoop::Memory);
        }
    }
}

type Events = Arc<dyn Fn(CaptureEvent) + Send + Sync>;

/// A screen capture through the portal. Dropping it stops the capture and closes the portal's
/// session.
pub struct ScreenCapture {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl ScreenCapture {
    /// Starts asking the portal, `restore_token` first, for at most `max_fps` frames a second
    /// from the compositor. `events` hears the outcome and what follows, from the capture's
    /// thread. There is no timeout: a person may take long.
    pub fn start(
        restore_token: Option<String>,
        max_fps: Option<u32>,
        events: impl Fn(CaptureEvent) + Send + Sync + 'static,
    ) -> Result<ScreenCapture, Error> {
        let memory = super::nvenc::is_nvidia_gpu();
        Self::open(restore_token, max_fps, memory, Arc::new(events))
    }

    /// As `start`, for a share that will be encoded on the CPU: the compositor is offered memory
    /// buffers only, and the GPU is not asked anything. `share_source` changes a capture made with
    /// `start` over when it has to; this one is right from its first frame.
    pub fn start_in_memory(
        restore_token: Option<String>,
        max_fps: Option<u32>,
        events: impl Fn(CaptureEvent) + Send + Sync + 'static,
    ) -> Result<ScreenCapture, Error> {
        Self::open(restore_token, max_fps, true, Arc::new(events))
    }

    fn open(restore_token: Option<String>, max_fps: Option<u32>, memory: bool, events: Events) -> Result<ScreenCapture, Error> {
        if let Some(fps) = max_fps {
            check_fps(fps)?;
        }
        let shared = Arc::new(Shared { memory: AtomicBool::new(memory), ..Shared::default() });
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("pylon-media capture".into())
            .spawn(move || run(restore_token, max_fps, thread_shared, events))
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
            taken: None,
            upload: None,
            scratch: Vec::new(),
        })
    }

    /// The frames for a share's pipeline at `fps`: no more than that many a second, the newest
    /// first, and all of them whatever other producers of shares take. With `memory` only pictures
    /// in memory, which the compositor is asked for now if it was not before.
    pub(crate) fn share_producer(&self, fps: u32, memory: bool) -> Result<ShareProducer, Error> {
        check_fps(fps)?;
        if memory {
            self.shared.ask_for_memory();
        }
        Ok(ShareProducer::new(self.shared.clone(), fps, memory))
    }
}

impl ScreenCapture {
    /// Tells the capture to stop without waiting for it. Its producers end at their next call.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.send(ToLoop::Stop);
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
impl ScreenCapture {
    /// A capture without its thread, and what it shares with it: a test stands in for the compositor.
    pub(crate) fn fake() -> (ScreenCapture, Arc<Shared>) {
        let shared = Arc::new(Shared::default());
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

/// How often the portal phase looks at the stop flag.
const STOP_POLL: Duration = Duration::from_millis(100);

fn run(restore_token: Option<String>, max_fps: Option<u32>, shared: Arc<Shared>, events: Events) {
    use futures_util::future::{Either, select};
    let stop = shared.clone();
    let stopped = async move {
        while !stop.stop.load(Ordering::Relaxed) {
            async_io::Timer::after(STOP_POLL).await;
        }
    };
    let outcome = async_io::block_on(async {
        match select(Box::pin(portal::start(restore_token)), Box::pin(stopped)).await {
            Either::Left((outcome, _)) => Some(outcome),
            Either::Right(_) => None,
        }
    });
    let started = match outcome {
        // Stopped while the person was choosing. Dropping the request's connection ends it.
        None => return finish(&shared),
        Some(Ok(portal::Outcome::Cancelled)) => {
            tracing::info!("screen capture cancelled in the portal");
            events(CaptureEvent::Cancelled);
            return finish(&shared);
        }
        Some(Err(message)) => {
            failed(&shared, &events, message);
            return finish(&shared);
        }
        Some(Ok(portal::Outcome::Started(started))) => started,
    };
    let portal::Started { screencast, session, remote, node_id, restore_token, size, source, cursor } = *started;
    let remote: OwnedFd = remote;
    let context = stream::Context { restore_token, source, cursor, portal_size: size, max_fps };
    if let Err(message) = stream::run(remote, node_id, context, shared.clone(), events.clone()) {
        failed(&shared, &events, message);
    }
    finish(&shared);
    if let Err(error) = async_io::block_on(session.close()) {
        tracing::debug!(%error, "portal session close");
    }
    drop(screencast);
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

/// Marks the capture over for the pipeline.
fn finish(shared: &Shared) {
    if let Ok(mut state) = shared.state.lock() {
        state.ended = true;
        state.pending = None;
        state.pending_composed = None;
    }
    shared.changed.notify_all();
}

/// The capture's frames for one pipeline: the newest wins, no more than `fps` a second.
pub struct CaptureProducer {
    shared: Arc<Shared>,
    interval: Duration,
    bucket: TokenBucket,
    /// The DMA-BUF the pipeline has last been given. It is held until a newer frame is handed
    /// over, because the pipeline may encode that frame again while nothing new comes.
    taken: Option<BufferId>,
    upload: Option<upload::Upload>,
    /// Reusable buffer for copying mapped memory frames without allocating per frame.
    scratch: Vec<u8>,
}

impl CaptureProducer {
    fn release(&mut self) {
        if let Some(buffer) = self.taken.take() {
            self.shared.send(ToLoop::Release(buffer));
        }
    }

    fn stopped(&self, control: &SourceControl, state: &State) -> bool {
        control.stopped() || state.ended || self.shared.stop.load(Ordering::Relaxed)
    }

    /// The report's capture counters from `state`.
    fn report(state: &State, control: &SourceControl) {
        let report = CaptureReport {
            frames_delivered: state.delivered,
            frames_taken: state.taken,
            frames_dropped_rate: state.dropped,
            buffer_path: state.path,
            frames_untimed: state.untimed,
        };
        control.update_report(|r| r.capture = Some(report));
    }

    /// The frame for the pipeline from `held`, with `copied` indicating a memory frame copied into
    /// `self.scratch`. The buffer of the frame before goes back now that there is a newer one.
    fn frame(&mut self, held: Held, copied: bool) -> Result<DmaBufFrame, Error> {
        self.release();
        match (held.raw, copied) {
            (Raw::DmaBuf(mut frame), _) => {
                self.taken = held.buffer;
                frame.capture_time = held.arrived;
                Ok(frame)
            }
            (Raw::Memory { width, height, fourcc, stride, .. }, true) => {
                // Copied already, the buffer goes back at once.
                if let Some(buffer) = held.buffer {
                    self.shared.send(ToLoop::Release(buffer));
                }
                let upload = match &mut self.upload {
                    Some(upload) => upload,
                    None => self.upload.insert(upload::Upload::new()?),
                };
                upload.frame(width, height, fourcc, stride, &self.scratch, held.arrived)
            }
            (Raw::Memory { .. }, false) => Err(Error::Media("memory frame without its copy".into())),
        }
    }
}

/// Copies the memory frame `raw` points to into `scratch`, returning `false` for a DMA-BUF.
///
/// # Safety
/// `raw` is pending in the capture's state and its lock is held, so its buffer is neither given
/// back nor removed meanwhile (`remove_buffer` takes the lock to drop it).
unsafe fn copy_memory_into(raw: &Raw, scratch: &mut Vec<u8>) -> bool {
    match raw {
        Raw::DmaBuf(_) => false,
        // SAFETY: the stream checked that `height` lines of `stride` bytes fit the mapped buffer.
        Raw::Memory { height, stride, data, .. } => {
            let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, stride * *height as usize) };
            scratch.clear();
            scratch.extend_from_slice(bytes);
            true
        }
    }
}

#[cfg(test)]
unsafe fn copy_memory(raw: &Raw) -> Option<Vec<u8>> {
    let mut scratch = Vec::new();
    // SAFETY: forwarded from caller.
    unsafe { copy_memory_into(raw, &mut scratch) }.then_some(scratch)
}

impl FrameProducer for CaptureProducer {
    type Frame = DmaBufFrame;
    fn next_frame(&mut self, control: &SourceControl, until: Instant) -> Result<Produced<DmaBufFrame>, Error> {
        let shared = self.shared.clone();
        let mut state = shared.state.lock().map_err(|_| Error::Media("capture state poisoned".into()))?;
        loop {
            Self::report(&state, control);
            if self.stopped(control, &state) {
                drop(state);
                self.release();
                return Ok(Produced::End);
            }
            let wait = match self.bucket.pace(Instant::now(), state.pending.is_some(), until) {
                Pace::Take => {
                    state.stamp_pending();
                    let held = state.pending.take().expect("checked above");
                    // Only a frame that has its token is copied, never one a newer frame replaces.
                    // SAFETY: just taken out of the state, whose lock is still held.
                    let copied = unsafe { copy_memory_into(&held.raw, &mut self.scratch) };
                    state.taken += 1;
                    Self::report(&state, control);
                    drop(state);
                    return self.frame(held, copied).map(Produced::Frame);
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

impl Drop for CaptureProducer {
    fn drop(&mut self) {
        self.release();
    }
}

/// How long the compositor may go on with DMA-BUFs after it was asked for memory buffers, counted
/// from when a share on the CPU first wants a picture.
const MEMORY_WITHIN: Duration = Duration::from_secs(3);

/// The capture's frames for a share's pipeline: the newest wins, no more than `fps` a second. The
/// frames stay for the other producers on the capture.
pub(crate) struct ShareProducer {
    shared: Arc<Shared>,
    interval: Duration,
    bucket: TokenBucket,
    /// DMA-BUFs are passed over: the encoder reads pictures in memory only.
    memory: bool,
    memory_within: Duration,
    /// Since when a picture is wanted and the capture runs with DMA-BUFs, with `memory`.
    waiting: Option<Instant>,
    /// When the first frame was asked for, and the number of the frame before those it could have.
    began: Option<(Instant, u64)>,
    /// The number of the frame handed over last.
    last: Option<u64>,
    taken: u64,
    /// The DMA-BUF handed over last, held until a newer frame is: the pipeline may encode it again.
    held: Option<BufferId>,
    /// The memory of the copies.
    pool: PicturePool,
}

impl ShareProducer {
    fn new(shared: Arc<Shared>, fps: u32, memory: bool) -> ShareProducer {
        ShareProducer {
            shared,
            interval: Duration::from_nanos(1_000_000_000 / u64::from(fps)),
            bucket: TokenBucket::new(fps),
            memory,
            memory_within: MEMORY_WITHIN,
            waiting: None,
            began: None,
            last: None,
            taken: 0,
            held: None,
            pool: PicturePool::new(),
        }
    }

    /// Whether the newest frame is one to hand over: not had yet, and readable here.
    fn has_new(&self, state: &State) -> bool {
        self.last != Some(state.delivered)
            && state.pending.as_ref().is_some_and(|pending| !self.memory || matches!(pending.raw, Raw::Memory { .. }))
    }

    /// The capture's counters as this producer sees them: the frames since it began.
    fn report(&self, state: &State, control: &SourceControl) {
        let delivered = state.delivered - self.began.map_or(0, |(_, before)| before);
        let report = CaptureReport {
            frames_delivered: delivered,
            frames_taken: self.taken,
            frames_dropped_rate: delivered.saturating_sub(self.taken + u64::from(self.last != Some(state.delivered))),
            buffer_path: state.path,
            frames_untimed: state.untimed,
        };
        control.update_report(|r| r.capture = Some(report));
    }

    /// An error once a picture in memory has been waited for too long. A capture that has changed to
    /// memory and has no new picture is a still screen, which may take its time.
    fn check_memory(&mut self, state: &State, now: Instant) -> Result<(), Error> {
        if !self.memory || state.path != "dmabuf" {
            self.waiting = None;
            return Ok(());
        }
        let waited = now.saturating_duration_since(*self.waiting.get_or_insert(now));
        if waited < self.memory_within {
            return Ok(());
        }
        Err(Error::Media(format!("the desktop gave no pictures in memory within {:.0} s, which an encoder on the CPU needs", waited.as_secs_f64())))
    }

    /// The newest frame, which stays in `state`: a DMA-BUF with file descriptors of its own, a
    /// memory frame copied.
    fn frame(&mut self, state: &mut State) -> Result<ShareFrame, Error> {
        if !state.shown {
            state.stamp_pending();
        }
        let Some(newest) = &state.pending else {
            return Err(Error::Media("no frame to take".into()));
        };
        // A frame from before this producer began has stood on the screen until now, and another
        // source may have sent it with a later time already.
        let now = Instant::now();
        let captured = match self.began {
            Some((began, _)) if newest.arrived < began => now,
            _ => newest.arrived,
        };
        let frame = match &newest.raw {
            Raw::DmaBuf(frame) => ShareFrame::DmaBuf(shared_dmabuf(frame, captured)?),
            // SAFETY: pending in the state, which is borrowed from its lock.
            raw @ Raw::Memory { .. } => ShareFrame::Memory(unsafe { memory_picture(raw, &self.pool, captured) }?),
        };
        // A copy needs its buffer no longer; it stays for the other producers until a newer frame
        // comes.
        let buffer = newest.buffer.filter(|_| matches!(frame, ShareFrame::DmaBuf(_)));
        state.held.extend(buffer);
        state.shown = true;
        self.last = Some(state.delivered);
        self.taken += 1;
        // The one before goes now that there is a newer one.
        if let Some(before) = std::mem::replace(&mut self.held, buffer)
            && let Some(back) = state.let_go(before)
        {
            self.shared.send(ToLoop::Release(back));
        }
        Ok(frame)
    }

    fn release(&mut self) {
        let Some(buffer) = self.held.take() else { return };
        let back = self.shared.state.lock().ok().and_then(|mut state| state.let_go(buffer));
        if let Some(back) = back {
            self.shared.send(ToLoop::Release(back));
        }
    }
}

#[cfg(test)]
impl ShareProducer {
    pub(crate) fn limit(&self) -> Duration {
        self.memory_within
    }

    pub(crate) fn set_limit(&mut self, limit: Duration) {
        self.memory_within = limit;
    }
}

/// `frame` with file descriptors of its own for the same buffers.
fn shared_dmabuf(frame: &DmaBufFrame, capture_time: Instant) -> Result<DmaBufFrame, Error> {
    let objects = frame.objects.iter().map(|object| {
        let fd = object.fd.try_clone().map_err(|e| Error::io("duplicate DMA-BUF", e))?;
        Ok(DmaBufObject { fd, size: object.size, modifier: object.modifier })
    });
    Ok(DmaBufFrame {
        width: frame.width,
        height: frame.height,
        fourcc: frame.fourcc,
        objects: objects.collect::<Result<_, Error>>()?,
        planes: frame.planes.clone(),
        crop: frame.crop,
        capture_time,
    })
}

/// A copy of the memory frame `raw` points to, in memory from `pool`.
///
/// # Safety
/// As for `copy_memory`.
unsafe fn memory_picture(raw: &Raw, pool: &PicturePool, capture_time: Instant) -> Result<MemoryFrame, Error> {
    let &Raw::Memory { width, height, fourcc, stride, data } = raw else {
        return Err(Error::Media("a DMA-BUF is not in memory".into()));
    };
    let format = match &fourcc.to_le_bytes() {
        b"XR24" | b"AR24" => PackedFormat::Bgrx,
        b"XB24" | b"AB24" => PackedFormat::Rgbx,
        _ => return Err(Error::Media(format!("memory format {} is not supported", fourcc_text(fourcc)))),
    };
    let mut picture = MemoryFrame::new(pool, width, height, format, stride, capture_time)?;
    // SAFETY: the stream checked that `height` lines of `stride` bytes fit the mapped buffer.
    let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, stride * height as usize) };
    picture.bytes_mut().copy_from_slice(bytes);
    Ok(picture)
}

impl FrameProducer for ShareProducer {
    type Frame = ShareFrame;
    fn next_frame(&mut self, control: &SourceControl, until: Instant) -> Result<Produced<ShareFrame>, Error> {
        let shared = self.shared.clone();
        let mut state = shared.state.lock().map_err(|_| Error::Media("capture state poisoned".into()))?;
        self.began.get_or_insert_with(|| (Instant::now(), state.delivered.saturating_sub(u64::from(state.pending.is_some()))));
        loop {
            self.report(&state, control);
            if control.stopped() || state.ended || shared.stop.load(Ordering::Relaxed) {
                drop(state);
                self.release();
                return Ok(Produced::End);
            }
            let now = Instant::now();
            self.check_memory(&state, now)?;
            let wait = match self.bucket.pace(now, self.has_new(&state), until) {
                Pace::Take => {
                    let frame = self.frame(&mut state)?;
                    self.report(&state, control);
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

impl Drop for ShareProducer {
    fn drop(&mut self) {
        self.release();
    }
}

/// The screen source of the protocol: the capture through the hardware encoder, scaled down to
/// fit `max_width` by `max_height`, at most `fps` frames a second, in `codec`.
pub fn capture_source(
    capture: &ScreenCapture,
    fps: u32,
    max_width: u32,
    max_height: u32,
    max_bitrate: u64,
    codec: crate::VideoCodec,
) -> Result<Box<dyn crate::Source>, Error> {
    let config = super::EncoderConfig {
        width: max_width,
        height: max_height,
        fps,
        start_bitrate: max_bitrate,
        filler: false,
    };
    let encoder = super::share::HardwareShare::new(config, codec)?;
    let memory = encoder.needs_memory();
    let producer = capture.share_producer(fps, memory)?;
    Ok(Box::new(super::VideoPipeline::new(producer, encoder)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn producer(fps: u32) -> (CaptureProducer, Arc<Shared>) {
        let shared = Arc::new(Shared::default());
        let producer = CaptureProducer {
            shared: shared.clone(),
            interval: Duration::from_nanos(1_000_000_000 / fps as u64),
            bucket: TokenBucket::new(fps),
            taken: None,
            upload: None,
            scratch: Vec::new(),
        };
        (producer, shared)
    }

    fn offer(shared: &Shared, n: u32) {
        offer_buffer(shared, n, None);
    }

    fn offer_buffer(shared: &Shared, n: u32, buffer: Option<BufferId>) {
        let frame = DmaBufFrame {
            width: n,
            height: 16,
            fourcc: u32::from_le_bytes(*b"XR24"),
            objects: vec![],
            planes: vec![],
            crop: None,
            capture_time: Instant::now(),
        };
        let mut state = shared.state.lock().unwrap();
        state.delivered += 1;
        if state.pending.replace(Held { buffer, raw: Raw::DmaBuf(frame), arrived: Instant::now() }).is_some() {
            state.dropped += 1;
        }
        drop(state);
        shared.changed.notify_all();
    }

    fn sent(shared: &Shared) -> Vec<ToLoop> {
        shared.sent.lock().unwrap().clone()
    }

    #[test]
    fn a_taken_buffer_is_held_until_a_newer_frame() {
        let (mut producer, shared) = producer(50);
        let control = SourceControl::default();
        let soon = || Instant::now() + Duration::from_millis(5);
        let (a, b) = (BufferId { address: 0x1000, generation: 1 }, BufferId { address: 0x1000, generation: 2 });
        offer_buffer(&shared, 1, Some(a));
        assert_eq!(width(producer.next_frame(&control, soon()).unwrap()), Some(1));
        // Nothing new: the pipeline may still encode frame 1 again, its buffer stays.
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::Idle));
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::Idle));
        assert_eq!(sent(&shared), vec![]);
        offer_buffer(&shared, 2, Some(b));
        assert_eq!(width(producer.next_frame(&control, soon()).unwrap()), Some(2));
        assert_eq!(sent(&shared), vec![ToLoop::Release(a)]);
        // The end gives the last one back.
        finish(&shared);
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::End));
        assert_eq!(sent(&shared), vec![ToLoop::Release(a), ToLoop::Release(b)]);
    }

    #[test]
    fn stop_ends_the_producer_without_the_capture_thread() {
        let (mut producer, shared) = producer(50);
        let capture = ScreenCapture { shared: shared.clone(), thread: None };
        let control = SourceControl::default();
        offer(&shared, 1);
        capture.stop();
        assert!(matches!(producer.next_frame(&control, Instant::now() + Duration::from_secs(5)).unwrap(), Produced::End));
        assert_eq!(sent(&shared), vec![ToLoop::Stop]);
    }

    #[test]
    fn a_failure_while_stopping_is_not_reported() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let events: Events = Arc::new(move |event| record.lock().unwrap().push(event));
        let shared = Shared::default();
        failed(&shared, &events, "PipeWire: gone".into());
        shared.stop.store(true, Ordering::Relaxed);
        failed(&shared, &events, "PipeWire: gone while stopping".into());
        assert_eq!(*seen.lock().unwrap(), vec![CaptureEvent::Failed("PipeWire: gone".into())]);
    }

    /// On the GPU: run with `--ignored`. A memory frame is copied when taken, its buffer goes
    /// back at once, and the upload encodes.
    #[test]
    #[ignore]
    fn gpu_a_memory_frame_is_uploaded_and_its_buffer_given_back() {
        let (mut producer, shared) = producer(60);
        let control = SourceControl::default();
        let (width, height, stride) = (640u32, 360u32, 640 * 4 + 64);
        let picture: Vec<u8> = (0..stride * height as usize).map(|i| (i % 251) as u8).collect();
        let id = BufferId { address: 0x5000, generation: 4 };
        let raw = Raw::Memory { width, height, fourcc: u32::from_le_bytes(*b"XR24"), stride, data: picture.as_ptr() as usize };
        shared.state.lock().unwrap().pending = Some(Held { buffer: Some(id), raw, arrived: Instant::now() });
        let Produced::Frame(frame) = producer.next_frame(&control, Instant::now()).unwrap() else {
            panic!("no frame");
        };
        assert_eq!((frame.width, frame.height), (width, height));
        assert_eq!(sent(&shared), vec![ToLoop::Release(id)]);
        let mut encoder =
            super::super::VaapiEncoder::new(super::super::EncoderConfig { width: 1920, height: 1080, fps: 60, start_bitrate: 2_000_000, filler: false })
                .unwrap();
        let packet = crate::video::FrameEncoder::encode(&mut encoder, &frame, 2_000_000, 1, true).unwrap();
        assert!(packet.key && !packet.data.is_empty());
        // Nothing is held for a memory frame, so the end gives nothing more back.
        finish(&shared);
        assert!(matches!(producer.next_frame(&control, Instant::now()).unwrap(), Produced::End));
        assert_eq!(sent(&shared), vec![ToLoop::Release(id)]);
    }

    #[test]
    fn memory_frames_are_copied_when_taken() {
        let shared = Shared::default();
        let mut bytes = vec![1u8; 64 * 2];
        let raw = Raw::Memory { width: 16, height: 2, fourcc: u32::from_le_bytes(*b"XR24"), stride: 64, data: bytes.as_ptr() as usize };
        shared.state.lock().unwrap().pending = Some(Held { buffer: None, raw, arrived: Instant::now() });
        // Changed after it was offered: the copy has what is there when it is taken.
        bytes[3] = 9;
        let state = shared.state.lock().unwrap();
        // SAFETY: pending, under the lock, `bytes` outlives the copy.
        let copied = unsafe { copy_memory(&state.pending.as_ref().unwrap().raw) }.unwrap();
        assert_eq!(copied.len(), 128);
        assert_eq!(copied[3], 9);
    }

    fn width(produced: Produced<DmaBufFrame>) -> Option<u32> {
        match produced {
            Produced::Frame(frame) => Some(frame.width),
            _ => None,
        }
    }

    #[test]
    fn newest_wins_and_the_rate_holds() {
        let (mut producer, shared) = producer(50);
        let control = SourceControl::default();
        let soon = || Instant::now() + Duration::from_millis(5);
        // Nothing yet: idle by the time asked for.
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::Idle));
        offer(&shared, 1);
        offer(&shared, 2);
        assert_eq!(width(producer.next_frame(&control, soon()).unwrap()), Some(2));
        // Half a token left: the next frame waits about 10 ms for its token.
        offer(&shared, 3);
        let began = Instant::now();
        assert_eq!(width(producer.next_frame(&control, soon()).unwrap()), Some(3));
        let waited = began.elapsed();
        assert!(waited >= Duration::from_millis(8), "{waited:?}");
        // Ten frames before every call for 0.4 s: about 20 go at 50 a second, the rest are
        // replaced by newer ones.
        let began = Instant::now();
        let mut taken = 0;
        while began.elapsed() < Duration::from_millis(400) {
            for _ in 0..10 {
                offer(&shared, 4);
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
        assert!(report.frames_dropped_rate >= 100);
        // The end of the capture ends the producer.
        finish(&shared);
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::End));
    }

    #[test]
    fn deferred_capture_clock_does_not_drift_under_high_rate_delivery() {
        let shared = Arc::new(Shared::default());
        let start = Instant::now();
        let make_held = |arrived| {
            let frame = DmaBufFrame {
                width: 16,
                height: 16,
                fourcc: u32::from_le_bytes(*b"XR24"),
                objects: vec![],
                planes: vec![],
                crop: None,
                capture_time: arrived,
            };
            Held { buffer: None, raw: Raw::DmaBuf(frame), arrived }
        };
        let mut last_stamped = None;
        // 2000 delivered frames at 0.5 ms spacing (2000 Hz) over 1 s, taking one every 33rd (~60 fps).
        for i in 0..2000u64 {
            let arrived = start + Duration::from_micros(i * 500);
            let mut state = shared.state.lock().unwrap();
            state.offer_composed(make_held(arrived), Some(arrived));
            if i % 33 == 32 {
                state.stamp_pending();
                let taken = state.pending.take().unwrap();
                state.taken += 1;
                last_stamped = Some((arrived, taken.arrived));
            }
        }
        let (last_arrived, stamped) = last_stamped.unwrap();
        assert!(
            stamped <= last_arrived + Duration::from_millis(1),
            "stamped time {stamped:?} drifted past arrival {last_arrived:?}"
        );
        let state = shared.state.lock().unwrap();
        assert!(state.dropped > 1900, "expected excess frames dropped, got {}", state.dropped);
        assert_eq!(state.untimed, 0);
    }

    #[test]
    fn copy_memory_into_reuses_scratch_buffer_across_frames() {
        let mut scratch = Vec::new();
        let first_bytes = vec![7u8; 4096];
        let second_bytes = vec![9u8; 4096];
        let raw_first = Raw::Memory { width: 32, height: 32, fourcc: u32::from_le_bytes(*b"XR24"), stride: 128, data: first_bytes.as_ptr() as usize };
        let raw_second = Raw::Memory { width: 32, height: 32, fourcc: u32::from_le_bytes(*b"XR24"), stride: 128, data: second_bytes.as_ptr() as usize };
        // SAFETY: local vectors outlive the copy.
        assert!(unsafe { copy_memory_into(&raw_first, &mut scratch) });
        let (ptr_first, cap_first) = (scratch.as_ptr(), scratch.capacity());
        assert_eq!(scratch[0], 7);
        // SAFETY: local vectors outlive the copy.
        assert!(unsafe { copy_memory_into(&raw_second, &mut scratch) });
        assert_eq!(scratch.as_ptr(), ptr_first, "scratch buffer must not reallocate on steady-state frames");
        assert_eq!(scratch.capacity(), cap_first);
        assert_eq!(scratch[0], 9);
    }
}
