// Windows Graphics Capture's side: the item made from a window or a monitor without the system's
// picker, a free threaded pool of BGRA textures on the encoder's own device, the session with
// the cursor drawn in and, where Windows allows it, no border.

use std::{
    sync::{
        Arc, Condvar, Mutex, Once,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ::windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, POINT},
        Graphics::{
            Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
            Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, MonitorFromWindow},
        },
        System::{
            Com::CoIncrementMTAUsage,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            WinRT::{
                CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{DispatchMessageW, IsWindow, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage},
        },
    },
    core::{IInspectable, Interface, factory},
};

use super::{CaptureEvent, CaptureInfo, CaptureTarget, Events, Shared, failed, finish};
use crate::video::{
    windows::{D3d11Frame, Hold, device::Device},
    windows_policy::{CallbackGate, capture_frame_size},
};

/// The pool's buffers: headroom for encoding, held/shown frames, waiting, and Windows drawing.
const BUFFERS: i32 = 6;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// Without a first frame this long after the start, `Ready` goes out anyway (as on Linux).
const READY_WITHOUT_FRAME: Duration = Duration::from_secs(3);
/// How often the capture's thread looks at the stop flag between messages.
const STOP_POLL: Duration = Duration::from_millis(50);
/// How long the capture waits at its end for the pipeline to let go of its frames.
const FRAMES_BACK: Duration = Duration::from_secs(1);

/// What `PYLON_MEDIA_MIN_UPDATE_MS` asks of the capture's least update interval.
/// Unset it is one frame time; why, at `SetMinUpdateInterval`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum MinUpdate {
    /// `frame`, and unset: one frame time of the share's rate.
    FrameTime,
    /// This many milliseconds (1 for a monitor above 60 Hz).
    Ms(f64),
    /// `off`: not set, Windows' own (16.0 ms seen).
    Off,
}

impl MinUpdate {
    /// Unset: one frame time, the same as `frame`.
    const DEFAULT: MinUpdate = MinUpdate::FrameTime;

    /// From the variable's text, `None` when it is neither a number of milliseconds, `frame`
    /// nor `off`.
    fn from_text(text: Option<&str>) -> Option<MinUpdate> {
        match text {
            None => Some(MinUpdate::DEFAULT),
            Some("frame") => Some(MinUpdate::FrameTime),
            Some("off") => Some(MinUpdate::Off),
            Some(text) => text.trim().parse::<f64>().ok().filter(|ms| ms.is_finite() && *ms >= 0.0).map(MinUpdate::Ms),
        }
    }

    /// From the variable, once, logged.
    fn get() -> MinUpdate {
        static ASKED: std::sync::OnceLock<MinUpdate> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| {
            let text = std::env::var("PYLON_MEDIA_MIN_UPDATE_MS").ok();
            let asked = MinUpdate::from_text(text.as_deref()).unwrap_or_else(|| {
                tracing::warn!(value = ?text, "PYLON_MEDIA_MIN_UPDATE_MS is a number of milliseconds, frame or off, one frame time it is");
                MinUpdate::DEFAULT
            });
            tracing::info!(?asked, "capture least update interval");
            asked
        })
    }

    /// The interval to set for a share of `max_fps`, in 100 ns units, `None` for none.
    fn interval(self, max_fps: Option<u32>) -> Option<i64> {
        match self {
            MinUpdate::FrameTime => max_fps.map(|fps| 10_000_000 / i64::from(fps)),
            MinUpdate::Ms(ms) => Some((ms * 10_000.0).round() as i64),
            MinUpdate::Off => None,
        }
    }
}
/// A gap between two frames from the pool longer than this is counted.
const LATE_GAP: Duration = Duration::from_millis(25);

/// Makes the process per-monitor DPI aware, so that window and monitor sizes and points are
/// physical pixels. Call it at start, before any window or monitor is looked at.
pub fn make_dpi_aware() {
    // SAFETY: a plain call.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => tracing::debug!("per-monitor DPI aware"),
        // Also when it was set already, by a manifest or an earlier call.
        Err(error) => tracing::info!(%error, "per-monitor DPI awareness not set"),
    }
}

/// Keeps the process's multithreaded apartment, and with it the Windows Runtime, for the life of
/// the process. Once, whoever calls first; never undone. Call it when a process that will capture
/// starts.
///
/// Without it the apartment lived only as long as the threads that had entered it: the capture's
/// own thread and Windows Graphics Capture's frame thread. When the last of them left, COM
/// unloaded GraphicsCapture.dll, and when that happened while the frame thread was still running
/// in the DLL, the process ended with an access violation in `GraphicsCapture.dll_unloaded`: about
/// half the teardowns.
pub fn init_runtime() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: a plain call. The cookie is never given back, so the apartment stays.
        match unsafe { CoIncrementMTAUsage() } {
            Ok(_cookie) => tracing::debug!("the process's multithreaded apartment is kept"),
            Err(error) => tracing::warn!(%error, "CoIncrementMTAUsage, the capture may crash at its end"),
        }
    });
}

/// A target looked up: the window (a handle as a number) or none, and the monitor (an
/// `HMONITOR` as a number) that holds it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Resolved {
    window: Option<isize>,
    monitor: isize,
}

impl Resolved {
    fn source(&self) -> &'static str {
        if self.window.is_some() { "window" } else { "monitor" }
    }
}

/// The window or monitor `target` names, or why there is none.
pub(super) fn resolve(target: Option<CaptureTarget>) -> Result<Resolved, String> {
    // SAFETY: plain calls on values that need not be valid handles.
    unsafe {
        match target {
            Some(CaptureTarget::Window(handle)) => {
                let hwnd = HWND(handle as usize as *mut _);
                if handle == 0 || !IsWindow(Some(hwnd)).as_bool() {
                    return Err(format!("window {handle} does not exist"));
                }
                // The monitor it is mostly on.
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                Ok(Resolved { window: Some(handle as isize), monitor: monitor.0 as isize })
            }
            Some(CaptureTarget::Monitor { x, y }) => {
                let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
                if monitor.is_invalid() {
                    return Err(format!("no monitor at ({x}, {y})"));
                }
                Ok(Resolved { window: None, monitor: monitor.0 as isize })
            }
            None => {
                let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                if monitor.is_invalid() {
                    return Err("no primary monitor".into());
                }
                Ok(Resolved { window: None, monitor: monitor.0 as isize })
            }
        }
    }
}

/// The WinRT device for the pool's threads.
struct Agile(IDirect3DDevice);

// SAFETY: the WinRT device made by CreateDirect3D11DeviceFromDXGIDevice is agile (free threaded),
// and the D3D11 device under it is multithread protected.
unsafe impl Send for Agile {}
unsafe impl Sync for Agile {}

impl Agile {
    // A method, so a closure takes the whole wrapper and not its field.
    fn get(&self) -> &IDirect3DDevice {
        &self.0
    }
}

/// The capture's frame object, given back to the pool when the frame that holds it goes. It is
/// counted, so that the pool is closed only once the pipeline has let go of its frames.
struct Returned(Direct3D11CaptureFrame, Arc<Outstanding>);

impl Returned {
    fn new(frame: Direct3D11CaptureFrame, outstanding: &Arc<Outstanding>) -> Returned {
        if let Ok(mut count) = outstanding.count.lock() {
            *count += 1;
        }
        Returned(frame, outstanding.clone())
    }
}

impl Drop for Returned {
    fn drop(&mut self) {
        let _ = self.0.Close();
        if let Ok(mut count) = self.1.count.lock() {
            *count = count.saturating_sub(1);
        }
        self.1.zero.notify_all();
    }
}

/// The frames out of the pool. The pool is closed only once they are back: closing it while the
/// pipeline still held a frame, or while the encoder was being torn down on the same device, ended
/// the process with an access violation after a resize. The pipeline drops its encoder before its
/// kept frame, so waiting for the frames also waits for the encoder.
#[derive(Default)]
struct Outstanding {
    count: Mutex<usize>,
    zero: Condvar,
}

impl Outstanding {
    /// Waits up to `most` for every frame to come back. False if some did not.
    fn wait_all_back(&self, most: Duration) -> bool {
        let Ok(count) = self.count.lock() else { return false };
        match self.zero.wait_timeout_while(count, most, |count| *count > 0) {
            Ok((count, _)) => *count == 0,
            Err(_) => false,
        }
    }
}

/// What the event handlers share.
struct Live {
    info: CaptureInfo,
    events: Events,
    ready_sent: AtomicBool,
    outstanding: Arc<Outstanding>,
    callback_gate: CallbackGate,
}

impl Live {
    /// `Ready`, once.
    fn ready(&self, with_frame: bool) {
        if self.ready_sent.swap(true, Ordering::Relaxed) {
            return;
        }
        let info = &self.info;
        tracing::info!(
            width = info.width,
            height = info.height,
            source = info.source,
            adapter = %info.adapter,
            border = ?info.border,
            min_update_ms = ?info.min_update_ms,
            with_frame,
            "capture ready"
        );
        (self.events)(CaptureEvent::Ready(info.clone()));
    }
}

/// The running capture's objects.
struct Started {
    device: Arc<Device>,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived: i64,
    closed: i64,
    live: Arc<Live>,
}

impl Started {
    /// The first half of the end: the handlers are removed and the session is closed, so
    /// nothing more is delivered. The pool stays open for the frames the pipeline still holds.
    fn stop_delivering(&self) {
        let removed = (self.pool.RemoveFrameArrived(self.arrived), self.item.RemoveClosed(self.closed));
        // Wait for any in-flight free-threaded callback to exit and prevent new ones from entering
        // before closing the session or waiting on outstanding frames and closing the pool.
        self.live.callback_gate.stop();
        let session = self.session.Close();
        tracing::debug!(?removed, ?session, "capture stopped delivering");
    }

    /// The second half, once every frame is back: the pool is closed, then the item, the pool
    /// and the session are released.
    fn close_pool(self) {
        let pool = self.pool.Close();
        tracing::debug!(?pool, "capture pool closed");
    }
}

/// The capture's thread: starts it, then waits until it is stopped or the item went away.
pub(super) fn run(resolved: Resolved, max_fps: Option<u32>, shared: Arc<Shared>, events: Events) {
    // No apartment of its own: the thread is in the process's multithreaded apartment, which
    // `init_runtime` keeps for the life of the process. This thread ending must not end it, or
    // Windows unloads GraphicsCapture.dll while the capture's frame thread still runs in it.
    init_runtime();
    // The item's closed event comes through the thread that made the item, which needs a
    // dispatcher queue and must pump its messages: without them it never came. Frames come on the
    // pool's own threads either way.
    let options = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    // SAFETY: a plain call for this thread.
    let queue = match unsafe { CreateDispatcherQueueController(options) } {
        Ok(queue) => Some(queue),
        Err(error) => {
            tracing::warn!(%error, "no dispatcher queue for the capture's thread, a closed window may not end the capture");
            None
        }
    };
    let started = match start(resolved, max_fps, &shared, &events) {
        Ok(started) => started,
        Err(message) => {
            failed(&shared, &events, message);
            return finish(&shared);
        }
    };
    let began = Instant::now();
    while !shared.stop.load(Ordering::Relaxed) && !shared.state.lock().map_or(true, |state| state.ended) {
        // SAFETY: plain COM call on the live D3D11 device.
        if let Err(error) = unsafe { started.device.device.GetDeviceRemovedReason() } {
            let message = format!("the GPU device on {} was removed during capture: {error}", started.device.adapter);
            failed(&shared, &events, message);
            break;
        }
        if began.elapsed() >= READY_WITHOUT_FRAME && !started.live.ready_sent.load(Ordering::Relaxed) {
            tracing::warn!("no frame since the capture started, ready without one");
            started.live.ready(false);
        }
        pump(STOP_POLL);
    }
    // An orderly end: nothing more is delivered (the waiting frame goes back and no new
    // one is kept), the handlers go and the session closes, then the pool closes once every frame
    // the pipeline held is back. The pipeline lets go of its own when it stops.
    finish(&shared);
    started.stop_delivering();
    if !started.live.outstanding.wait_all_back(FRAMES_BACK) {
        tracing::warn!(after_ms = FRAMES_BACK.as_millis() as u64, "capture frames still held, the pool closes anyway");
    }
    started.close_pool();
    if let Ok(state) = shared.state.lock() {
        tracing::info!(
            delivered = state.delivered,
            taken = state.taken,
            dropped = state.dropped,
            untimed = state.untimed,
            gaps_over_25ms = state.late_gaps,
            longest_gap_ms = state.longest_gap.as_secs_f64() * 1000.0,
            "capture ended"
        );
    }
    drop(queue);
}

/// Waits up to `most` for messages to this thread and dispatches them.
fn pump(most: Duration) {
    // SAFETY: plain calls on this thread's own message queue.
    unsafe {
        MsgWaitForMultipleObjects(None, false, most.as_millis() as u32, QS_ALLINPUT);
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn start(resolved: Resolved, max_fps: Option<u32>, shared: &Arc<Shared>, events: &Events) -> Result<Started, String> {
    let source = resolved.source();
    let device = Device::open_for(Some(resolved.monitor)).map_err(|e| e.to_string())?;
    let winrt = |what: &str, e: ::windows::core::Error| format!("Windows Graphics Capture: {what}: {e}");
    // SAFETY: WinRT and COM calls on owned objects; the handles were checked by `resolve` and a
    // window that went since then is an error of the call.
    unsafe {
        if !GraphicsCaptureSession::IsSupported().map_err(|e| winrt("IsSupported", e))? {
            return Err("Windows Graphics Capture is not supported on this system".into());
        }
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|e| winrt("item factory", e))?;
        let item: GraphicsCaptureItem = match resolved.window {
            Some(window) => interop
                .CreateForWindow(HWND(window as *mut _))
                .map_err(|e| format!("Windows Graphics Capture: window {window}: {e}"))?,
            None => interop
                .CreateForMonitor(HMONITOR(resolved.monitor as *mut _))
                .map_err(|e| format!("Windows Graphics Capture: monitor {:#x}: {e}", resolved.monitor))?,
        };
        let size = item.Size().map_err(|e| winrt("item size", e))?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(format!("the {source} has no size ({}x{})", size.Width, size.Height));
        }
        let dxgi: IDXGIDevice = device.device.cast().map_err(|e| winrt("IDXGIDevice", e))?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).map_err(|e| winrt("WinRT device", e))?;
        let winrt_device: IDirect3DDevice = inspectable.cast().map_err(|e| winrt("IDirect3DDevice", e))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt_device, FORMAT, BUFFERS, size).map_err(|e| winrt("frame pool", e))?;
        let session = pool.CreateCaptureSession(&item).map_err(|e| winrt("session", e))?;
        // The cursor in the picture, no border where Windows allows it.
        if let Err(error) = session.SetIsCursorCaptureEnabled(true) {
            tracing::warn!(%error, "the cursor could not be drawn in");
        }
        if let Err(error) = session.SetIsBorderRequired(false) {
            tracing::info!(%error, "the capture border could not be turned off");
        }
        let border = session.IsBorderRequired().ok();
        // At most `max_fps` from Windows where it has the setting, or what
        // PYLON_MEDIA_MIN_UPDATE_MS asks. The token bucket limits either way.
        // One frame time pushes a frame that comes a little early to the next refresh on a
        // monitor above 60 Hz: on a 240 Hz monitor 41 to 55 sent a second of 60, in a game at
        // 144 Hz 48 to 58 (45 to 51 with `off`, where Windows applies 16.0 ms). A shorter
        // interval gives them back there (1 ms: 60.0 sent of 169.5 captured, 52.0 to 55.6 in
        // the game), but on a 60 Hz laptop with an integrated GPU any interval under a frame time
        // took about 9 frames a second from the shared content (53 to 54 a second down to 42 to
        // 45 with 1 ms, 45.5 with 10 ms) while the viewer gained 3. So one frame time stays the
        // default, and PYLON_MEDIA_MIN_UPDATE_MS=1 is there for a fast monitor.
        if let Some(interval) = MinUpdate::get().interval(max_fps)
            && let Err(error) = session.SetMinUpdateInterval(TimeSpan { Duration: interval })
        {
            tracing::info!(%error, ?max_fps, interval_100ns = interval, "the capture's least update interval could not be set");
        }
        let min_update_ms = session.MinUpdateInterval().ok().map(|t| t.Duration as f64 / 10_000.0);
        let info = CaptureInfo {
            width: size.Width as u32,
            height: size.Height as u32,
            source,
            adapter: device.adapter.clone(),
            border,
            min_update_ms,
        };
        if let Ok(mut started) = shared.started.lock() {
            *started = Some((device.clone(), (info.width, info.height)));
        }
        let live = Arc::new(Live {
            info,
            events: events.clone(),
            ready_sent: AtomicBool::new(false),
            outstanding: Arc::default(),
            callback_gate: CallbackGate::default(),
        });

        let arrived = {
            let shared = shared.clone();
            let live = live.clone();
            let pool_size = Mutex::new(size);
            // One clock per capture.
            let clock = Mutex::new(Clock::default());
            let device = Agile(winrt_device);
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
                if let Some(pool) = pool.as_ref() {
                    frames(pool, device.get(), &pool_size, &clock, &shared, &live);
                }
                Ok(())
            })
        };
        let arrived = pool.FrameArrived(&arrived).map_err(|e| winrt("FrameArrived", e))?;
        let closed = {
            let shared = shared.clone();
            let live = live.clone();
            TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                item_closed(&shared, &live);
                Ok(())
            })
        };
        let closed = item.Closed(&closed).map_err(|e| winrt("Closed", e))?;
        session.StartCapture().map_err(|e| winrt("StartCapture", e))?;
        tracing::info!(source, width = size.Width, height = size.Height, buffers = BUFFERS, "capture started");
        Ok(Started { device, item, pool, session, arrived, closed, live })
    }
}

/// The capture's clock and the gaps between the pool's frames, owned by the frame handler.
/// Maintains a committed clock and a tentative next state so frames replaced before being taken
/// never advance capture timestamps into the future.
#[derive(Default)]
struct Clock {
    committed_last: Option<Instant>,
    committed_untimed: u64,
    tentative_last: Option<Instant>,
    tentative_untimed: u64,
    /// Whether the first frame's clock was logged.
    logged: bool,
    last_arrival: Option<Instant>,
}

impl Clock {
    fn record_arrival(&mut self, arrived: Instant, composed: &Result<(Instant, f64), String>) -> (bool, Duration) {
        if !self.logged {
            self.logged = true;
            let clock = if composed.is_ok() { "SystemRelativeTime" } else { "arrival" };
            match composed {
                Ok((_, ahead_ms)) => tracing::info!(clock, ahead_ms, "capture clock"),
                Err(why) => tracing::info!(clock, %why, "capture clock"),
            }
        }
        let gap = self.last_arrival.map_or(Duration::ZERO, |last| arrived.saturating_duration_since(last));
        self.last_arrival = Some(arrived);
        (gap > LATE_GAP, gap)
    }

    /// Stamps a pending frame against the committed clock. When `previous_taken` is true, the
    /// prior tentative state is committed first; when false, the prior pending frame was dropped
    /// and its tentative advance is discarded.
    fn stamp_pending(
        &mut self,
        arrived: Instant,
        composed: Option<Instant>,
        previous_taken: bool,
    ) -> (Instant, u64) {
        const MAX_BEFORE: Duration = Duration::from_secs(1);
        const MAX_AFTER: Duration = Duration::from_millis(50);
        const STEP: Duration = Duration::from_millis(1);
        if previous_taken {
            if let Some(last) = self.tentative_last.take() {
                self.committed_last = Some(last);
            }
            self.committed_untimed = self.tentative_untimed;
        }
        let mut untimed = self.committed_untimed;
        let mut at = match composed {
            Some(c) if c + MAX_BEFORE >= arrived && c <= arrived + MAX_AFTER => c,
            _ => {
                untimed += 1;
                arrived
            }
        };
        if let Some(last) = self.committed_last
            && at < last + STEP
        {
            at = last + STEP;
        }
        self.tentative_last = Some(at);
        self.tentative_untimed = untimed;
        (at, untimed)
    }
}

/// The compositor's time for `frame`, its `SystemRelativeTime`, and the performance counter now,
/// both in 100 ns units of the counter.
fn clock_of(frame: &Direct3D11CaptureFrame) -> Result<(i64, i64), String> {
    let composed = frame.SystemRelativeTime().map_err(|e| format!("SystemRelativeTime: {e}"))?.Duration;
    let (mut counter, mut frequency) = (0i64, 0i64);
    // SAFETY: plain calls that write the integers given.
    unsafe {
        QueryPerformanceCounter(&mut counter).map_err(|e| format!("QueryPerformanceCounter: {e}"))?;
        QueryPerformanceFrequency(&mut frequency).map_err(|e| format!("QueryPerformanceFrequency: {e}"))?;
    }
    if frequency <= 0 {
        return Err(format!("performance counter frequency {frequency}"));
    }
    let now = i64::try_from(i128::from(counter) * 10_000_000 / i128::from(frequency)).map_err(|e| e.to_string())?;
    Ok((composed, now))
}

/// The compositor's time for the frame as an `Instant`: `arrived` plus how far the compositor's
/// time is ahead of the counter now (it can be the time the frame is shown, 5 to 12 ms ahead), or
/// minus how far it is behind, with that difference in ms.
fn composed_at(arrived: Instant, composed: i64, now: i64) -> Result<(Instant, f64), String> {
    let ahead = composed - now;
    let span = Duration::from_nanos(ahead.unsigned_abs().saturating_mul(100));
    let at = if ahead >= 0 { arrived.checked_add(span) } else { arrived.checked_sub(span) };
    at.map(|at| (at, ahead as f64 / 10_000.0)).ok_or_else(|| format!("composed at {composed} (100 ns), the counter at {now}"))
}

/// Takes every frame the pool has: the newest waits for the pipeline, an older one waiting is
/// replaced and counted as dropped. Every frame is stamped by the compositor's clock, also
/// one replaced later.
fn frames(pool: &Direct3D11CaptureFramePool, device: &IDirect3DDevice, pool_size: &Mutex<SizeInt32>, clock: &Mutex<Clock>, shared: &Shared, live: &Live) {
    let Some(_gate) = live.callback_gate.enter() else {
        return;
    };
    while let Ok(frame) = pool.TryGetNextFrame() {
        let arrived = Instant::now();
        let times = clock_of(&frame);
        if let Ok((composed, now)) = times {
            // For measuring the compositor's clock against the arrival.
            tracing::trace!(composed, ahead_us = (composed - now) / 10, "capture frame");
        }
        let composed = times.and_then(|(composed, now)| composed_at(arrived, composed, now));
        let composed_instant = composed.as_ref().ok().map(|(at, _)| *at);
        let Ok((late_gap, gap)) = clock.lock().map(|mut clock| clock.record_arrival(arrived, &composed)) else {
            return;
        };
        match frame_of(frame, arrived, pool, device, pool_size, live) {
            Ok(Some(mut frame)) => {
                live.ready(true);
                let replaced = match shared.state.lock() {
                    Ok(mut state) if !state.ended => {
                        let previous_taken = state.pending.is_none();
                        if let Ok(mut clock) = clock.lock() {
                            let (capture_time, untimed) = clock.stamp_pending(arrived, composed_instant, previous_taken);
                            frame.capture_time = capture_time;
                            state.untimed = untimed;
                        }
                        state.late_gaps += u64::from(late_gap);
                        state.longest_gap = state.longest_gap.max(gap);
                        state.delivered += 1;
                        let replaced = state.pending.replace(frame);
                        state.dropped += u64::from(replaced.is_some());
                        replaced
                    }
                    _ => None,
                };
                shared.changed.notify_all();
                // Its buffer goes back to the pool, outside the lock.
                drop(replaced);
            }
            other => {
                if let Ok(mut state) = shared.state.lock() {
                    state.late_gaps += u64::from(late_gap);
                    state.longest_gap = state.longest_gap.max(gap);
                }
                if let Err(error) = other {
                    tracing::warn!(%error, "capture frame skipped");
                }
            }
        }
    }
}

/// The pipeline's frame for `frame`, `None` when it has no picture. Remakes the pool when the
/// content's size changed.
fn frame_of(
    frame: Direct3D11CaptureFrame,
    capture_time: Instant,
    pool: &Direct3D11CaptureFramePool,
    device: &IDirect3DDevice,
    pool_size: &Mutex<SizeInt32>,
    live: &Live,
) -> Result<Option<D3d11Frame>, ::windows::core::Error> {
    let content = frame.ContentSize()?;
    if content.Width <= 0 || content.Height <= 0 {
        return Ok(None);
    }
    if let Ok(mut size) = pool_size.lock()
        && (content.Width, content.Height) != (size.Width, size.Height)
    {
        match pool.Recreate(device, FORMAT, BUFFERS, content) {
            Ok(()) => {
                tracing::info!(from = ?(size.Width, size.Height), to = ?(content.Width, content.Height), "capture pool remade at the content's size");
                *size = content;
                live.ready(true);
                (live.events)(CaptureEvent::Changed { width: content.Width as u32, height: content.Height as u32 });
            }
            Err(error) => tracing::warn!(%error, "the capture pool could not be remade"),
        }
    }
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    // SAFETY: the surface is a D3D11 texture on our device.
    let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: a valid texture and description.
    unsafe { texture.GetDesc(&mut desc) };
    // Drop pre-recreate frames smaller than ContentSize so upward resizes never emit a clipped
    // corner frame; down-resizes (content <= texture) continue without dropping.
    let Some((width, height)) = capture_frame_size((content.Width, content.Height), (desc.Width, desc.Height)) else {
        return Ok(None);
    };
    Ok(Some(D3d11Frame { texture, width, height, capture_time, hold: Some(Hold(Box::new(Returned::new(frame, &live.outstanding)))) }))
}

/// The item went away by itself: the share ends.
fn item_closed(shared: &Shared, live: &Live) {
    if shared.stop.load(Ordering::Relaxed) {
        return;
    }
    tracing::info!(source = live.info.source, "the captured item closed, screen capture ended");
    finish(shared);
    (live.events)(CaptureEvent::Ended);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_update_interval_follows_the_variable() {
        // Unset and `frame` are one frame time, a number is milliseconds, `off` sets nothing.
        assert_eq!(MinUpdate::from_text(None), Some(MinUpdate::FrameTime));
        assert_eq!(MinUpdate::from_text(None).and_then(|m| m.interval(Some(60))), Some(166_666));
        assert_eq!(MinUpdate::from_text(Some("frame")), Some(MinUpdate::FrameTime));
        assert_eq!(MinUpdate::from_text(Some("frame")).and_then(|m| m.interval(Some(60))), Some(166_666));
        assert_eq!(MinUpdate::FrameTime.interval(Some(60)), Some(166_666));
        assert_eq!(MinUpdate::FrameTime.interval(None), None);
        assert_eq!(MinUpdate::from_text(Some("off")), Some(MinUpdate::Off));
        assert_eq!(MinUpdate::Off.interval(Some(60)), None);
        assert_eq!(MinUpdate::from_text(Some("5")), Some(MinUpdate::Ms(5.0)));
        assert_eq!(MinUpdate::Ms(5.0).interval(Some(60)), Some(50_000));
        assert_eq!(MinUpdate::from_text(Some(" 6.9 ")).and_then(|m| m.interval(None)), Some(69_000));
        assert_eq!(MinUpdate::from_text(Some("0")), Some(MinUpdate::Ms(0.0)));
        for bad in ["", "-1", "fast", "inf", "NaN"] {
            assert_eq!(MinUpdate::from_text(Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn dropped_high_rate_frames_do_not_advance_the_capture_clock() {
        let mut clock = Clock::default();
        let start = Instant::now();
        let mut pending_taken = true;
        let mut last_stamped = start;
        for i in 0..2000u64 {
            let arrived = start + Duration::from_micros(i * 500);
            let (at, _) = clock.stamp_pending(arrived, Some(arrived), pending_taken);
            last_stamped = at;
            pending_taken = i % 33 == 32;
        }
        let last_arrived = start + Duration::from_micros(1999 * 500);
        assert!(last_stamped <= last_arrived + Duration::from_millis(1), "stamped {last_stamped:?} drifted past {last_arrived:?}");
    }
}
