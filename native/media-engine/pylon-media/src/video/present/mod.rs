// The call's video presenter: one thread ("pylon-media present") serving every video sink.
//
// Each sink gets a bounded input channel (`INPUT_QUEUE` = 2) for its `DecodeStage`; its waiting
// pictures live in the timing core up to `PRESENT_SURFACES - INPUT_QUEUE`, so the presenter holds
// at most `PRESENT_SURFACES` surface leases per sink, its input queue included. The presenter
// never touches the GPU: it only moves `DecodedFrame` leases and hands due pictures to
// `FrameOutput`.

mod core;
#[cfg(test)]
mod tests;

#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub use self::core::next_frame_id;
use self::core::{ClockSource, Core, FrameMeta, GlassLatency, Handout};
pub use pylon_video_output::{BufferKey, DisplaySample, PresentationFeedback, PresentationFlags};
use crate::{
    Error, Played, PlayedClocks, SenderReport, SenderReports, SinkId,
    video::decode::{DecodedFrame, PRESENT_SURFACES},
};

/// Pictures a sink's input channel holds before the decoder drops the next as late.
const INPUT_QUEUE: usize = 2;
/// Pictures the presenter may hold waiting per sink, so input queue + waiting <= `PRESENT_SURFACES`.
const MAX_QUEUED: usize = PRESENT_SURFACES - INPUT_QUEUE;
/// How long `stats`, `remove_sink` and `stop` wait on the presenter thread before returning without
/// it: a surface lease whose drop blocks in a driver must not hold the request loop (or voice).
const COMMAND_DEADLINE: Duration = Duration::from_millis(250);

/// Bounded picture input for one video sink, waking the presenter thread whenever a picture is
/// accepted. Clone and Send; returns `Full` when the sink's 2-picture input queue is full, and
/// `Disconnected` once the sink or presenter is gone.
#[derive(Clone)]
pub struct PictureSender {
    tx: SyncSender<DecodedFrame>,
    wake: waiter::Wake,
}

impl fmt::Debug for PictureSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PictureSender").finish_non_exhaustive()
    }
}

impl PictureSender {
    /// Hands one decoded picture to the presenter without blocking, waking its thread if accepted.
    #[expect(
        clippy::result_large_err,
        reason = "matches SyncSender::try_send; the caller gets the picture back on Full or Disconnected"
    )]
    pub fn try_send(&self, picture: DecodedFrame) -> Result<(), TrySendError<DecodedFrame>> {
        self.tx.try_send(picture)?;
        self.wake.wake();
        Ok(())
    }
}

#[cfg(test)]
impl PictureSender {
    /// A sender with no presenter behind it, for tests of what feeds one: its pictures go into a
    /// plain channel of `capacity` slots, whose receiver the test reads.
    pub(crate) fn detached(capacity: usize) -> (PictureSender, Receiver<DecodedFrame>) {
        let (tx, rx) = mpsc::sync_channel(capacity);
        let (_wait, wake) = waiter::new().expect("a waiter");
        (PictureSender { tx, wake }, rx)
    }
}

/// Where pictures go at their presentation time, and what it may and may not do (the trait's
/// own contract). The Electron host's output sends them down the frame channel; a native UI
/// installs its own, in process.
pub use pylon_video_output::FrameOutput;

/// One picture handed to the output at its time.
pub type PresentedFrame = pylon_video_output::PresentedFrame<DecodedFrame>;

/// What a sink's pictures follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Their own timing: capture time plus the delay the stream's jitter calls for.
    Own,
    /// A stream's sound: one group, each capture instant at the same moment, the later sets the
    /// delay (the sound is held through `PlayedClocks::hold`).
    Sound { audio: SinkId },
    /// A webcam's owner's voice: while the voice plays, due on screen (estimated as
    /// `DISPLAY_ALLOWANCE` after hand-out) at the later of the voice's moment and the stream's own
    /// smoothed moment (capped at 60 ms after the voice), never before the picture is ready; the
    /// voice is never held.
    Voice { mic: SinkId },
}

/// What sync reads.
#[derive(Clone, Debug)]
pub struct SyncInputs {
    pub played: PlayedClocks,
    pub reports: SenderReports,
}

impl ClockSource for SyncInputs {
    fn played(&self, sink: SinkId) -> Option<Played> {
        self.played.get(sink.0)
    }

    fn report(&self, sink: SinkId) -> Option<SenderReport> {
        self.reports.get(sink)
    }

    fn hold(&mut self, sink: SinkId, delay: Duration) {
        self.played.hold(sink.0, delay);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PresentStats {
    pub sink: SinkId,
    pub frames_presented: u64,
    pub frames_dropped_late: u64,
    pub presented_fps: f64,
    pub jitter_ms: f64,
    pub buffer_delay_ms: Option<f64>,
    pub sync_offset_ms: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl Default for PresentStats {
    fn default() -> Self {
        PresentStats {
            sink: SinkId(0),
            frames_presented: 0,
            frames_dropped_late: 0,
            presented_fps: 0.0,
            jitter_ms: 0.0,
            buffer_delay_ms: None,
            sync_offset_ms: None,
            width: None,
            height: None,
        }
    }
}

/// A picture payload carried through `PresenterLoop`: real `DecodedFrame`s in production, and
/// test payloads whose `Drop` can be observed or blocked in unit tests.
trait FramePayload: Send + 'static {
    fn meta(&self) -> FrameMeta;
}

impl FramePayload for DecodedFrame {
    fn meta(&self) -> FrameMeta {
        meta_of(self)
    }
}

/// Output sink of `PresenterLoop<P>`.
trait PayloadOutput<P>: Send + 'static {
    fn present(&mut self, handout: Handout<P>);
    fn sink_removed(&mut self, sink: SinkId);
}

struct FrameOutputAdapter(Box<dyn FrameOutput<DecodedFrame>>);

impl PayloadOutput<DecodedFrame> for FrameOutputAdapter {
    fn present(&mut self, handout: Handout<DecodedFrame>) {
        self.0.present(PresentedFrame {
            frame: handout.frame,
            presentation: handout.presentation,
            timestamp_us: handout.timestamp_us,
            picture: handout.payload,
        });
    }

    fn sink_removed(&mut self, sink: SinkId) {
        self.0.sink_removed(sink);
    }
}

enum Command<P> {
    AddSink { sink: SinkId, follow: Follow, pictures: Receiver<P> },
    SetFollow { sink: SinkId, follow: Follow },
    RemoveSink { sink: SinkId, done: Sender<()> },
    Stats { reply: Sender<Vec<PresentStats>> },
    SinkStats { sink: SinkId, reply: Sender<Option<PresentStats>> },
    Stop,
}

/// Test-only observation of presenter thread wakes and idle waits.
#[cfg(test)]
#[derive(Default)]
struct ThreadProbe {
    wakes: AtomicUsize,
    idle_waiting: AtomicBool,
}

/// Generic presenter thread loop shared by `Presenter` (`DecodedFrame`) and unit tests with custom
/// payloads.
struct PresenterLoop<P: FramePayload> {
    commands: Sender<Command<P>>,
    wake: waiter::Wake,
    thread: Option<JoinHandle<()>>,
    /// Disconnected when the presenter thread returns or unwinds, so `shutdown` can bound its wait.
    ended: Receiver<()>,
    /// Set while the presenter thread has missed `COMMAND_DEADLINE`, so one warning is logged per
    /// stuck wait rather than one per stats tick.
    stuck: AtomicBool,
    /// Set once `shutdown` passes `COMMAND_DEADLINE` and leaves the presenter thread behind: when
    /// the thread unblocks it tells its output nothing more and exits, dropping its leases in place.
    abandoned: Arc<AtomicBool>,
    /// Shared display-latency feedback receiver wired into `Core`.
    glass: Arc<GlassLatency>,
    /// Set if the presenter thread unwound out of `run` (Ruling 85: restarts the call's video).
    panicked: Arc<AtomicBool>,
    #[cfg(test)]
    probe: Arc<ThreadProbe>,
}

impl<P: FramePayload> PresenterLoop<P> {
    fn start(output: Box<dyn PayloadOutput<P>>, sync: SyncInputs, epoch: Instant) -> Result<PresenterLoop<P>, Error> {
        let (wait, wake) = waiter::new().map_err(|e| Error::Media(format!("presenter wait: {e}")))?;
        let (commands, commands_rx) = mpsc::channel();
        let (ended_tx, ended) = mpsc::channel();
        let abandoned = Arc::new(AtomicBool::new(false));
        let thread_abandoned = abandoned.clone();
        let glass = GlassLatency::new();
        let thread_glass = glass.clone();
        let panicked = Arc::new(AtomicBool::new(false));
        let thread_panicked = panicked.clone();
        #[cfg(test)]
        let probe = Arc::new(ThreadProbe::default());
        #[cfg(test)]
        let thread_probe = probe.clone();
        let thread = std::thread::Builder::new()
            .name("pylon-media present".into())
            .spawn(move || {
                let _ended = ended_tx;
                let mut sync = sync;
                let mut core = Core::with_glass(epoch, MAX_QUEUED, thread_glass);
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(
                        output,
                        &mut sync,
                        &mut core,
                        commands_rx,
                        wait,
                        &thread_abandoned,
                        #[cfg(test)]
                        thread_probe,
                    )
                }));
                if res.is_err() {
                    tracing::error!("presenter thread panicked");
                    // The sound goes on without its pictures: nothing else would ever let it go.
                    // Before the panic is told, and before the waiting pictures' leases are given
                    // back, whose drop may block.
                    if !thread_abandoned.load(Ordering::Acquire) {
                        core.release_all_holds(&mut sync);
                    }
                    drop(core);
                    thread_panicked.store(true, Ordering::Release);
                }
            })
            .map_err(|e| Error::Media(format!("presenter thread: {e}")))?;
        Ok(PresenterLoop {
            commands,
            wake,
            thread: Some(thread),
            ended,
            stuck: AtomicBool::new(false),
            abandoned,
            glass,
            panicked,
            #[cfg(test)]
            probe,
        })
    }

    #[cfg(test)]
    fn wake_count(&self) -> usize {
        self.probe.wakes.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn is_idle_waiting(&self) -> bool {
        self.probe.idle_waiting.load(Ordering::Acquire)
    }

    fn note_stuck(&self, what: &'static str) {
        if !self.stuck.swap(true, Ordering::AcqRel) {
            tracing::warn!(ms = COMMAND_DEADLINE.as_millis() as u64, what, "the presenter thread did not answer within its deadline");
        }
    }

    fn add_sink(&self, sink: SinkId, follow: Follow) -> (SyncSender<P>, waiter::Wake) {
        let (tx, rx) = mpsc::sync_channel(INPUT_QUEUE);
        let _ = self.commands.send(Command::AddSink { sink, follow, pictures: rx });
        self.wake.wake();
        (tx, self.wake.clone())
    }

    fn set_follow(&self, sink: SinkId, follow: Follow) {
        let _ = self.commands.send(Command::SetFollow { sink, follow });
        self.wake.wake();
    }

    fn remove_sink(&self, sink: SinkId) {
        let (done_tx, done_rx) = mpsc::channel();
        if self.commands.send(Command::RemoveSink { sink, done: done_tx }).is_ok() {
            self.wake.wake();
            match done_rx.recv_timeout(COMMAND_DEADLINE) {
                Ok(()) => self.stuck.store(false, Ordering::Release),
                Err(RecvTimeoutError::Timeout) => self.note_stuck("remove_sink"),
                Err(RecvTimeoutError::Disconnected) => {}
            }
        }
    }

    fn stats(&self) -> Vec<PresentStats> {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.commands.send(Command::Stats { reply: reply_tx }).is_err() {
            return Vec::new();
        }
        self.wake.wake();
        match reply_rx.recv_timeout(COMMAND_DEADLINE) {
            Ok(rows) => {
                self.stuck.store(false, Ordering::Release);
                rows
            }
            Err(RecvTimeoutError::Timeout) => {
                self.note_stuck("stats");
                Vec::new()
            }
            Err(RecvTimeoutError::Disconnected) => Vec::new(),
        }
    }

    fn sink_stats(&self, sink: SinkId) -> Option<PresentStats> {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.commands.send(Command::SinkStats { sink, reply: reply_tx }).is_err() {
            return None;
        }
        self.wake.wake();
        match reply_rx.recv_timeout(COMMAND_DEADLINE) {
            Ok(row) => {
                self.stuck.store(false, Ordering::Release);
                row
            }
            Err(RecvTimeoutError::Timeout) => {
                self.note_stuck("sink_stats");
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.commands.send(Command::Stop);
            self.wake.wake();
            match self.ended.recv_timeout(COMMAND_DEADLINE) {
                Err(RecvTimeoutError::Disconnected) => {
                    self.stuck.store(false, Ordering::Release);
                    let _ = thread.join();
                }
                _ => {
                    self.abandoned.store(true, Ordering::Release);
                    self.note_stuck("stop");
                }
            }
        }
    }
}

impl<P: FramePayload> Drop for PresenterLoop<P> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The call's presenter: one thread ("pylon-media present"), every video sink.
pub struct Presenter(PresenterLoop<DecodedFrame>);

impl Presenter {
    /// `epoch`: the process's start, the clock `timestamp_us` counts from.
    pub fn start(output: Box<dyn FrameOutput<DecodedFrame>>, sync: SyncInputs, epoch: Instant) -> Result<Presenter, Error> {
        Ok(Presenter(PresenterLoop::start(Box::new(FrameOutputAdapter(output)), sync, epoch)?))
    }

    #[cfg(test)]
    pub(crate) fn wake_count(&self) -> usize {
        self.0.wake_count()
    }

    #[cfg(test)]
    pub(crate) fn is_idle_waiting(&self) -> bool {
        self.0.is_idle_waiting()
    }

    /// The sink's picture input, for its `DecodeStage`. Bounded (2): a picture that finds it full
    /// is dropped by the decoder (it would be late); a picture accepted wakes the presenter thread.
    pub fn add_sink(&self, sink: SinkId, follow: Follow) -> PictureSender {
        let (tx, wake) = self.0.add_sink(sink, follow);
        PictureSender { tx, wake }
    }

    /// What the sink follows changed (its sound added or removed, its owner's microphone sink
    /// replaced). The host keeps it right; the presenter keeps no ids of its own.
    pub fn set_follow(&self, sink: SinkId, follow: Follow) {
        self.0.set_follow(sink, follow);
    }

    /// Drops its waiting pictures, releases any hold it set, and tells the output.
    pub fn remove_sink(&self, sink: SinkId) {
        self.0.remove_sink(sink);
    }

    /// Each sink's presentation figures since the last call: presented, `late` drops, fps,
    /// jitter, buffer delay, sync offset, size of the last picture.
    pub fn stats(&self) -> Vec<PresentStats> {
        self.0.stats()
    }

    /// One sink's current presentation figures without resetting any sink's stats window (used at a
    /// sink's failure so live sinks keep their full reporting interval).
    pub fn sink_stats(&self, sink: SinkId) -> Option<PresentStats> {
        self.0.sink_stats(sink)
    }

    /// Display presentation feedback receiver feeding measured glass latency and refresh period.
    pub fn feedback(&self) -> Arc<dyn PresentationFeedback> {
        self.0.glass.clone()
    }

    /// Whether the presenter thread caught a panic and exited (Ruling 85).
    pub fn panicked(&self) -> bool {
        self.0.panicked.load(Ordering::Acquire)
    }

    pub fn stop(self) {
        self.0.stop();
    }
}

fn meta_of(picture: &DecodedFrame) -> FrameMeta {
    FrameMeta {
        key: picture.key,
        rtp_time: picture.rtp_time,
        capture_time: picture.capture_time,
        arrival: picture.arrival,
        decoded: picture.decoded,
        decode_time: picture.decode_time,
        width: picture.visible.width,
        height: picture.visible.height,
    }
}

fn deliver<P: 'static>(output: &mut dyn PayloadOutput<P>, out: &mut Vec<Handout<P>>, abandoned: &AtomicBool) -> bool {
    for handout in out.drain(..) {
        if abandoned.load(Ordering::Acquire) {
            return false;
        }
        output.present(handout);
    }
    !abandoned.load(Ordering::Acquire)
}

fn drain_inputs<P: FramePayload>(
    inputs: &mut [(SinkId, Receiver<P>)],
    core: &mut Core<P>,
    sync: &mut SyncInputs,
    output: &mut dyn PayloadOutput<P>,
    out: &mut Vec<Handout<P>>,
    abandoned: &AtomicBool,
) -> bool {
    let now = Instant::now();
    for (sink, rx) in inputs.iter_mut() {
        for _ in 0..PRESENT_SURFACES {
            if abandoned.load(Ordering::Acquire) {
                out.clear();
                return false;
            }
            match rx.try_recv() {
                Ok(picture) => {
                    let meta = picture.meta();
                    core.push(*sink, meta, picture, sync, now, out);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
    }
    deliver(output, out, abandoned)
}

fn run<P: FramePayload>(
    mut output: Box<dyn PayloadOutput<P>>,
    sync: &mut SyncInputs,
    core: &mut Core<P>,
    commands: Receiver<Command<P>>,
    wait: waiter::Wait,
    abandoned: &AtomicBool,
    #[cfg(test)] probe: Arc<ThreadProbe>,
) {
    let mut inputs: Vec<(SinkId, Receiver<P>)> = Vec::new();
    let mut out: Vec<Handout<P>> = Vec::with_capacity(8);

    loop {
        loop {
            if abandoned.load(Ordering::Acquire) {
                return;
            }
            match commands.try_recv() {
                Ok(Command::AddSink { sink, follow, pictures }) => {
                    let now = Instant::now();
                    if let Some((_, existing)) = inputs.iter_mut().find(|(id, _)| *id == sink) {
                        *existing = pictures;
                        core.set_follow(sink, follow, sync);
                    } else {
                        inputs.push((sink, pictures));
                        core.add_sink(sink, follow, now);
                    }
                }
                Ok(Command::SetFollow { sink, follow }) => {
                    core.set_follow(sink, follow, sync);
                }
                Ok(Command::RemoveSink { sink, done }) => {
                    inputs.retain(|(id, _)| *id != sink);
                    core.remove_sink(sink, sync);
                    if abandoned.load(Ordering::Acquire) {
                        return;
                    }
                    output.sink_removed(sink);
                    let _ = done.send(());
                }
                Ok(Command::Stats { reply }) => {
                    if !drain_inputs(&mut inputs, core, sync, output.as_mut(), &mut out, abandoned) {
                        return;
                    }
                    let now = Instant::now();
                    core.poll(sync, now, &mut out);
                    if !deliver(output.as_mut(), &mut out, abandoned) {
                        return;
                    }
                    let _ = reply.send(core.stats(now));
                }
                Ok(Command::SinkStats { sink, reply }) => {
                    if !drain_inputs(&mut inputs, core, sync, output.as_mut(), &mut out, abandoned) {
                        return;
                    }
                    let now = Instant::now();
                    core.poll(sync, now, &mut out);
                    if !deliver(output.as_mut(), &mut out, abandoned) {
                        return;
                    }
                    let _ = reply.send(core.sink_stats(sink, now));
                }
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => {
                    if !abandoned.load(Ordering::Acquire) {
                        core.release_all_holds(sync);
                    }
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }

        if !drain_inputs(&mut inputs, core, sync, output.as_mut(), &mut out, abandoned) {
            return;
        }
        core.poll(sync, Instant::now(), &mut out);
        if !deliver(output.as_mut(), &mut out, abandoned) {
            return;
        }

        // Sleep until a picture arrives, a command arrives, a waiting picture is due, or an active
        // (> 0) hold needs refreshing. With sinks present and nothing due, sleep without a deadline.
        wait.wait_until(
            core.next_deadline(),
            #[cfg(test)]
            &probe.idle_waiting,
        );
        #[cfg(test)]
        probe.wakes.fetch_add(1, Ordering::AcqRel);
    }
}

/// High-precision sleep that wakes on a command or at an exact deadline. On Unix a `Condvar`
/// gives sub-millisecond wakes with no unsafe code; on Windows a high-resolution waitable timer
/// paired with an event avoids the default 15.6 ms system timer granularity.
#[cfg(not(windows))]
mod waiter {
    use std::{
        io,
        sync::{Arc, Condvar, Mutex},
        time::Instant,
    };

    #[derive(Clone)]
    pub(super) struct Wake(Arc<(Mutex<bool>, Condvar)>);

    impl Wake {
        pub(super) fn wake(&self) {
            let mut woken = self.0.0.lock().unwrap_or_else(|p| p.into_inner());
            *woken = true;
            self.0.1.notify_one();
        }
    }

    pub(super) struct Wait(Arc<(Mutex<bool>, Condvar)>);

    pub(super) fn new() -> io::Result<(Wait, Wake)> {
        let shared = Arc::new((Mutex::new(false), Condvar::new()));
        Ok((Wait(shared.clone()), Wake(shared)))
    }

    impl Wait {
        pub(super) fn wait_until(
            &self,
            deadline: Option<Instant>,
            #[cfg(test)] idle: &std::sync::atomic::AtomicBool,
        ) {
            let mut woken = self.0.0.lock().unwrap_or_else(|p| p.into_inner());
            if *woken {
                *woken = false;
                return;
            }
            match deadline {
                None => {
                    #[cfg(test)]
                    idle.store(true, std::sync::atomic::Ordering::Release);
                    woken = self.0.1.wait_while(woken, |w| !*w).unwrap_or_else(|p| p.into_inner());
                    #[cfg(test)]
                    idle.store(false, std::sync::atomic::Ordering::Release);
                    *woken = false;
                }
                Some(until) => {
                    let wait = until.saturating_duration_since(Instant::now());
                    if !wait.is_zero() {
                        let (mut guard, _) = self.0.1.wait_timeout(woken, wait).unwrap_or_else(|p| p.into_inner());
                        *guard = false;
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
mod waiter {
    use std::{
        io,
        ptr::{null, null_mut},
        sync::Arc,
        time::Instant,
    };

    #[cfg(test)]
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer,
            TIMER_ALL_ACCESS, WaitForMultipleObjects,
        },
    };

    struct Event(HANDLE);

    // SAFETY: a Win32 event handle can be signaled and waited on from any thread.
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: owned handle.
            unsafe { CloseHandle(self.0) };
        }
    }

    #[derive(Clone)]
    pub(super) struct Wake(Arc<Event>);

    impl Wake {
        pub(super) fn wake(&self) {
            // SAFETY: event handle kept open by the Arc.
            unsafe { SetEvent(self.0.0) };
        }
    }

    pub(super) struct Wait {
        event: Arc<Event>,
        timer: Option<HANDLE>,
    }

    // SAFETY: the timer handle belongs solely to the presenter thread.
    unsafe impl Send for Wait {}

    impl Drop for Wait {
        fn drop(&mut self) {
            if let Some(timer) = self.timer {
                // SAFETY: owned timer handle.
                unsafe { CloseHandle(timer) };
            }
        }
    }

    pub(super) fn new() -> io::Result<(Wait, Wake)> {
        // SAFETY: plain Win32 handle creation; owned handles are closed on Drop.
        unsafe {
            let event = CreateEventW(null(), 0, 0, null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let event = Arc::new(Event(event));
            let timer = CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
            Ok((Wait { event: event.clone(), timer: (!timer.is_null()).then_some(timer) }, Wake(event)))
        }
    }

    impl Wait {
        pub(super) fn wait_until(
            &self,
            deadline: Option<Instant>,
            #[cfg(test)] idle: &std::sync::atomic::AtomicBool,
        ) {
            // SAFETY: event and optional timer handles are valid for the lifetime of `self`.
            unsafe {
                let Some(until) = deadline else {
                    let handles = [self.event.0];
                    #[cfg(test)]
                    {
                        if WaitForMultipleObjects(1, handles.as_ptr(), 0, 0) == WAIT_OBJECT_0 {
                            return;
                        }
                        idle.store(true, std::sync::atomic::Ordering::Release);
                    }
                    WaitForMultipleObjects(1, handles.as_ptr(), 0, u32::MAX);
                    #[cfg(test)]
                    idle.store(false, std::sync::atomic::Ordering::Release);
                    return;
                };
                let wait = until.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    return;
                }
                let ms = wait.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 3)) as u32;
                let handles = [self.event.0, self.timer.unwrap_or(null_mut())];
                let due = -((wait.as_nanos() / 100).max(1) as i64);
                let timed = self.timer.is_some_and(|t| SetWaitableTimer(t, &due, 0, None, null(), 0) != 0);
                let (count, bound) = if timed { (2, ms + 2) } else { (1, ms) };
                WaitForMultipleObjects(count, handles.as_ptr(), 0, bound);
            }
        }
    }
}
