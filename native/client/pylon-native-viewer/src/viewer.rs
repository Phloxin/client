// GPUI 0.3 native call viewer window.
//
// Draws opaque chrome around transparent `canvas` video holes, updates `VideoLayerHandle::place()`
// inside each hole's paint callback, flushes deferred Windows shrink commits via `cx.defer(...)`
// right after GPUI's `window.present()` (Ruling 84), supports single / 2x2 / spotlight+strip
// layouts with click-to-focus, optional Windows 11 native Acrylic toggle, keyboard shortcuts
// (`M`, `D`, `F`, `S`, `Esc`), and live GPU recovery.
//
// The window is drawn when something it shows changed, never on every refresh. What changes it
// reaches the interface thread through one channel (`Wake`) and three timers: once a second for
// the figures, every `LAYER_CHECK` for what the video layer's thread changed, and one for the
// thread's own heartbeat, which beats whether or not the window can be drawn.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions, canvas, div, fill,
    prelude::*, px, rgb, rgba, size,
};
use gpui_platform::application;
use pylon_call_core::{
    AuthCredential, CallCommand, CallEvent, CallHooks, CustomVideoOutput, DecodeAdapter, GpuDevice,
    MemberSummary, SinkId, VideoDevice, VideoKind, VideoOutputBuilder, WatchedRow,
};
use pylon_client_host::{
    crash::unbiased_now_ms,
    exit::{Asked, Ends, Exit},
    heartbeat::{HEARTBEAT_INTERVAL, HeartbeatWriter, WorkerPulse},
    layer_glue::{Holes, WindowHandles, complement_rects, hole_element, keep_holes_of, output_on},
    parent,
    recovery_driver::{Attempted, Recovered, RecoveryDriver},
    supervisor,
};
use pylon_video_layer::{
    FaultInjection, GPU_OPEN_DEADLINE, LogicalRect, ScaleFit, TileId, TilePlacement,
    VideoLayerConfig, VideoLayerHandle, VideoLayerStats,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::{
    active_call::ActiveCallState,
    banner::Banners,
    cli::{Cli, CommonOpts, JoinOpts, Mode, ProcessRole, to_call_core_join},
    test_source::{TestSourceRun, TestSourceSpec},
};

const HEADER_H: f32 = 44.0;
const TILE_GAP: f32 = 10.0;
const TILE_BORDER: f32 = 2.0;

/// How often the video layer is asked whether it is lost and how large its pictures are. Its
/// thread finds both out and has no way to say so; asking takes no drawing.
const LAYER_CHECK: Duration = Duration::from_millis(50);

/// How often a leave looks whether the call's thread has returned.
const LEAVE_CHECK: Duration = Duration::from_millis(20);

/// How long the last heartbeat may take to reach the disk as the program ends.
const LAST_HEARTBEAT_WAIT: Duration = Duration::from_millis(250);

/// What wakes the interface thread from other threads.
enum Wake {
    Call(CallEvent),
    /// The call core returned: the call is over, with its error if it had one.
    CallOver(Option<String>),
    Layer(Attempted<VideoLayerHandle>),
    SupervisorGone,
}

/// Whether `event` changes anything the window shows. The others come many times a second in a
/// call.
fn changes_the_window(event: &CallEvent) -> bool {
    !matches!(
        event,
        CallEvent::Speaking(_)
            | CallEvent::MicLevel(_)
            | CallEvent::LocalTalking(_)
            | CallEvent::DeviceList(_)
            | CallEvent::DeviceNotice(_)
            | CallEvent::E2eeStatus(_)
            | CallEvent::ChannelCodecs(_)
            | CallEvent::StreamDirectory(_)
            | CallEvent::StreamViewers { .. }
            | CallEvent::SourcePaused { .. }
            | CallEvent::RingEvent(_)
            | CallEvent::SendKeyFramesRequested
            | CallEvent::SessionHeartbeat
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutMode {
    Single,
    Grid2x2,
    SpotlightStrip,
}

#[derive(Clone, Debug)]
struct TileEntry {
    tile_id: TileId,
    sink: SinkId,
    label: String,
    kind_badge: String,
    codec: String,
    row: Option<WatchedRow>,
}

/// Notes the tile `sink` is shown in, a new one unless there is one under its id already: the tile
/// to bind to it.
fn tile_added(
    tiles: &mut Vec<TileEntry>,
    next_tile_id: &mut u64,
    sink: SinkId,
    label: String,
    kind: VideoKind,
    codec: String,
) -> TileId {
    let there = tiles.iter().position(|tile| tile.sink == sink);
    let tile_id = match there {
        Some(at) => tiles[at].tile_id,
        None => {
            let new = TileId(*next_tile_id);
            *next_tile_id += 1;
            new
        }
    };
    let entry = TileEntry {
        tile_id,
        sink,
        label,
        kind_badge: match kind {
            VideoKind::Stream => "Share".into(),
            VideoKind::Webcam => "Cam".into(),
        },
        codec,
        row: None,
    };
    match there {
        Some(at) => tiles[at] = entry,
        None => tiles.push(entry),
    }
    tile_id
}

/// Takes the tile of `sink` out: the tile to unbind.
fn tile_removed(tiles: &mut Vec<TileEntry>, sink: SinkId) -> Option<TileId> {
    let at = tiles.iter().position(|tile| tile.sink == sink)?;
    Some(tiles.remove(at).tile_id)
}

/// The video layer the window starts with, or the banner that says why there is none.
fn open_at_start<L>(open: impl FnOnce() -> Result<L, String>) -> Result<L, String> {
    open().map_err(|reason| {
        tracing::error!(%reason, "the video layer did not open: going on without video");
        video_off_banner(&reason)
    })
}

/// The video layer in use, or none while a lost one is being replaced: what the interface puts in
/// is what the call's thread takes its video output from.
struct CurrentLayer<L>(Arc<Mutex<Option<L>>>);

impl<L> Clone for CurrentLayer<L> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<L: Clone> CurrentLayer<L> {
    fn new(layer: Option<L>) -> Self {
        Self(Arc::new(Mutex::new(layer)))
    }

    fn get(&self) -> Option<L> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, layer: Option<L>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = layer;
    }
}

/// Gives the call core `output_of` the layer in use each time it asks.
fn video_output_builder<L: Clone + Send + 'static>(
    current: CurrentLayer<L>,
    output_of: impl Fn(L) -> CustomVideoOutput + Send + 'static,
) -> VideoOutputBuilder {
    Box::new(move |_probe: &_, _adapter: &_| {
        current
            .get()
            .map(&output_of)
            .ok_or_else(|| "there is no video layer".to_string())
    })
}

/// `layer` replaces the lost one, and the call moves its video there.
fn use_for_call<L: Clone>(
    current: &CurrentLayer<L>,
    commands: Option<&UnboundedSender<CallCommand>>,
    layer: L,
) {
    // First, so that the builder finds it when the call acts on the command.
    current.set(Some(layer));
    if let Some(commands) = commands {
        let _ = commands.send(CallCommand::RestartVideo);
    }
}

/// What the call is told that a layer with `device`, opened for `adapter`, shows video from.
fn video_device(device: Option<&GpuDevice>, adapter: DecodeAdapter) -> VideoDevice {
    match device {
        Some(device) if !device.is_cpu_only() => VideoDevice::Adapter(adapter),
        _ => VideoDevice::SoftwareOnly,
    }
}

/// Whether the join starts muted, and deafened: as the command line says, or in a worker started
/// again as the call was when the worker before it died, which it noted in `state_file`. When that
/// cannot be read it starts muted: the call may have been.
fn starts(join: &JoinOpts, restarted: bool, state_file: Option<&Path>) -> (bool, bool) {
    if !restarted {
        return (join.muted, join.deafened);
    }
    let noted: Option<ActiveCallState> = state_file
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    match noted {
        Some(call) if call.server_url == join.host && call.user == join.user => {
            (call.muted, call.deafened)
        }
        _ => (true, join.deafened),
    }
}

/// Background runtime state shared between GPUI and the call / test-source worker.
struct SharedBridge {
    cmd_tx: Option<UnboundedSender<CallCommand>>,
    /// The call's thread, which ends once the call has left.
    call_thread: Option<JoinHandle<()>>,
    test_run: Option<TestSourceRun>,
    pulse: Arc<WorkerPulse>,
}

struct ViewerView {
    cli: Cli,
    layer: Option<VideoLayerHandle>,
    /// The same layer, for the call's thread.
    current_layer: CurrentLayer<VideoLayerHandle>,
    bridge: SharedBridge,
    focus_handle: FocusHandle,

    tiles: Vec<TileEntry>,
    next_tile_id: u64,
    focused_tile: Option<TileId>,
    layout: LayoutMode,
    muted: bool,
    deafened: bool,
    acrylic: bool,
    show_stats: bool,
    channel_title: String,
    members: Vec<MemberSummary>,
    banners: Banners,
    exit: Exit,
    recovery: RecoveryDriver<VideoLayerHandle>,
    recoveries_completed: u64,
    /// The layer's figures as of the last second: what the header and the stats panel show.
    shown_stats: VideoLayerStats,
    /// The picture sizes the window was last drawn for.
    drawn_sizes: Vec<Option<(u32, u32)>>,

    area_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    hole_bounds: Rc<RefCell<Holes>>,

    started: Instant,
    frame_no: u64,
    render_times_us: Vec<u64>,
    /// Test hook: the next drawing panics.
    panic_on_draw: bool,
    state_file: Option<PathBuf>,
    active_state: Option<ActiveCallState>,
}

impl ViewerView {
    fn compute_tile_rects(&self, area: Bounds<Pixels>) -> Vec<(TileId, f32, f32, f32, f32)> {
        let aw = f32::from(area.size.width).max(1.0);
        let ah = f32::from(area.size.height).max(1.0);
        let n = self.tiles.len();
        if n == 0 {
            return Vec::new();
        }
        let mode = match (self.layout, n) {
            (_, 1) => LayoutMode::Single,
            (LayoutMode::SpotlightStrip, _) => LayoutMode::SpotlightStrip,
            (LayoutMode::Single, _) => LayoutMode::Single,
            (LayoutMode::Grid2x2, _) => LayoutMode::Grid2x2,
        };
        match mode {
            LayoutMode::Single => {
                let target = self
                    .focused_tile
                    .and_then(|id| self.tiles.iter().find(|t| t.tile_id == id))
                    .unwrap_or(&self.tiles[0]);
                vec![(
                    target.tile_id,
                    TILE_GAP,
                    TILE_GAP,
                    (aw - 2.0 * TILE_GAP).max(16.0),
                    (ah - 2.0 * TILE_GAP).max(16.0),
                )]
            }
            LayoutMode::Grid2x2 => {
                let cols = if n <= 2 { n } else { 2 };
                let rows = n.div_ceil(cols);
                let cw = ((aw - TILE_GAP * (cols as f32 + 1.0)) / cols as f32)
                    .floor()
                    .max(16.0);
                let ch = ((ah - TILE_GAP * (rows as f32 + 1.0)) / rows as f32)
                    .floor()
                    .max(16.0);
                self.tiles
                    .iter()
                    .take(4)
                    .enumerate()
                    .map(|(i, t)| {
                        let c = (i % cols) as f32;
                        let r = (i / cols) as f32;
                        let x = TILE_GAP + c * (cw + TILE_GAP);
                        let y = TILE_GAP + r * (ch + TILE_GAP);
                        (t.tile_id, x, y, cw, ch)
                    })
                    .collect()
            }
            LayoutMode::SpotlightStrip => {
                let focus_id = self
                    .focused_tile
                    .filter(|id| self.tiles.iter().any(|t| t.tile_id == *id))
                    .unwrap_or(self.tiles[0].tile_id);
                let strip_h = (ah * 0.24).clamp(110.0, 200.0).floor();
                let main_h = (ah - strip_h - 3.0 * TILE_GAP).max(64.0);
                let mut out = vec![(
                    focus_id,
                    TILE_GAP,
                    TILE_GAP,
                    (aw - 2.0 * TILE_GAP).max(16.0),
                    main_h,
                )];
                let others: Vec<&TileEntry> = self
                    .tiles
                    .iter()
                    .filter(|t| t.tile_id != focus_id)
                    .collect();
                if !others.is_empty() {
                    let count = others.len();
                    let sw = ((aw - TILE_GAP * (count as f32 + 1.0)) / count as f32)
                        .floor()
                        .max(16.0);
                    let sy = TILE_GAP * 2.0 + main_h;
                    for (i, t) in others.iter().enumerate() {
                        let sx = TILE_GAP + i as f32 * (sw + TILE_GAP);
                        out.push((t.tile_id, sx, sy, sw, strip_h));
                    }
                }
                out
            }
        }
    }

    /// Acts on what came from another thread. True when the window shows something else now.
    fn on_wake(&mut self, wake: Wake, cx: &mut Context<Self>) -> bool {
        match wake {
            Wake::Call(event) => {
                let changed = changes_the_window(&event);
                self.on_call_event(event);
                changed
            }
            Wake::CallOver(error) => {
                match error {
                    Some(why) => self.banners.call_over(why),
                    // A call that was asked to leave ended as it should.
                    None if self.exit.asked() => {}
                    None => self.banners.call_over("Call disconnected".into()),
                }
                true
            }
            Wake::Layer(attempted) => {
                self.on_layer_attempted(attempted);
                true
            }
            Wake::SupervisorGone => {
                self.leave_and_quit(Asked::SupervisorGone, cx);
                true
            }
        }
    }

    fn on_call_event(&mut self, ev: CallEvent) {
        match ev {
            CallEvent::Joined {
                channel_id,
                channel_name,
                me: _,
            }
            | CallEvent::ChannelSwitched {
                channel_id,
                channel_name,
            } => {
                self.channel_title = if channel_name.is_empty() {
                    channel_id.clone()
                } else {
                    format!("#{channel_name}")
                };
                if let Some(st) = &mut self.active_state {
                    st.channel_id = channel_id;
                    if let Some(p) = &self.state_file {
                        st.write_atomic(p);
                    }
                }
            }
            CallEvent::Members(members) => {
                self.members = members;
            }
            CallEvent::VideoSinkAdded {
                sink,
                client: _,
                member_name,
                kind,
                stream_key: _,
                codec,
            } => {
                let before = self.tiles.len();
                let tile_id = tile_added(
                    &mut self.tiles,
                    &mut self.next_tile_id,
                    sink,
                    member_name,
                    kind,
                    codec.name().to_string(),
                );
                if let Some(layer) = &self.layer {
                    layer.bind_sink(tile_id, sink);
                }
                if self.tiles.len() > before {
                    if self.tiles.len() == 1 {
                        self.layout = LayoutMode::Single;
                    } else if self.layout == LayoutMode::Single {
                        self.layout = LayoutMode::Grid2x2;
                    }
                }
            }
            CallEvent::VideoSinkRemoved(sink) => {
                if let Some(removed) = tile_removed(&mut self.tiles, sink) {
                    if let Some(layer) = &self.layer {
                        layer.unbind_tile(removed);
                    }
                    if self.focused_tile == Some(removed) {
                        self.focused_tile = None;
                    }
                }
            }
            CallEvent::VideoStats(rows) => {
                for row in rows {
                    if let Some(tile) = self.tiles.iter_mut().find(|t| t.sink == row.sink) {
                        tile.row = Some(row);
                    }
                }
            }
            CallEvent::AudioState {
                muted, deafened, ..
            } => {
                self.muted = muted;
                self.deafened = deafened;
                self.note_mute();
            }
            CallEvent::Speaking(_)
            | CallEvent::MicLevel(_)
            | CallEvent::LocalTalking(_)
            | CallEvent::DeviceList(_)
            | CallEvent::DeviceNotice(_)
            | CallEvent::E2eeStatus(_)
            | CallEvent::ChannelCodecs(_)
            | CallEvent::StreamDirectory(_)
            | CallEvent::StreamViewers { .. }
            | CallEvent::SourcePaused { .. }
            | CallEvent::RingEvent(_)
            | CallEvent::SendKeyFramesRequested
            | CallEvent::SessionHeartbeat => {}
            CallEvent::EventsState { connected, .. } => self.banners.reconnecting(!connected),
            CallEvent::SessionExpired(msg) => {
                self.banners.refused(format!("Session expired: {msg}"));
            }
            CallEvent::UpdateRequired(msg) => {
                self.banners.refused(format!("Update required: {msg}"));
            }
            CallEvent::VideoRecoveryNeeded(reason) => {
                self.trigger_recovery(&reason);
            }
            CallEvent::Share(_)
            | CallEvent::Camera(_)
            | CallEvent::Sending(_)
            | CallEvent::ShareSources(_)
            | CallEvent::SoundApps(_)
            | CallEvent::Cameras(_)
            | CallEvent::Notice(_) => {
                tracing::debug!("an event of sending, which this viewer does not show");
            }
        }
    }

    /// The video layer is lost: its replacement is on its way when this returns, and comes back
    /// as `Wake::Layer`.
    fn trigger_recovery(&mut self, reason: &str) {
        if self.cli.common.no_video || self.exit.asked() || self.recovery.busy() {
            return;
        }
        tracing::warn!(%reason, "video layer recovery triggered");
        let old_run = self.bridge.test_run.take();
        let old_layer = self.layer.take();
        self.current_layer.set(None);
        let close = move || {
            // The source stops first: it hands its pictures to the layer.
            drop(old_run);
            if let Some(layer) = old_layer {
                layer.shutdown();
            }
        };
        let reopen = self.recovery.trigger(Instant::now(), reason, close);
        self.banners.video_down(match reopen {
            Some(reopen) => reopen.banner(),
            None => video_off_banner(reason),
        });
    }

    fn on_layer_attempted(&mut self, attempted: Attempted<VideoLayerHandle>) {
        match self.recovery.finished(Instant::now(), attempted) {
            // It opened while the way out was being taken.
            Recovered::Layer { layer, .. } if self.exit.asked() => layer.shutdown(),
            Recovered::Layer { layer, software } => {
                let shown = layer.stats().frames_presented;
                self.use_new_layer(layer);
                // The software layer stays said: it is not what was lost.
                if !software {
                    self.banners.video_restarting(shown, !self.tiles.is_empty());
                }
            }
            Recovered::Retrying(reopen) => {
                tracing::warn!(reason = %reopen.reason, "the video layer did not open");
                self.banners.video_down(reopen.banner());
            }
            Recovered::Off(reason) => {
                tracing::error!(%reason, "video stays off");
                self.banners.video_down(video_off_banner(&reason));
            }
        }
    }

    fn use_new_layer(&mut self, layer: VideoLayerHandle) {
        for t in &self.tiles {
            layer.bind_sink(t.tile_id, t.sink);
        }
        if let Mode::TestSource(ts) = &self.cli.mode
            && let Some(dev) = layer.gpu_device()
        {
            let layer_cb = layer.clone();
            match TestSourceRun::start(
                dev,
                Box::new(layer.make_output()),
                move |fb| layer_cb.set_feedback(fb),
                TestSourceSpec {
                    tiles: ts.tiles,
                    fps: ts.fps,
                    width: ts.width,
                    height: ts.height,
                    text_pattern: ts.text_pattern,
                },
            ) {
                Ok((run, _)) => self.bridge.test_run = Some(run),
                Err(err) => tracing::error!(%err, "test-source restart failed"),
            }
        }
        layer.record_recovered();
        self.shown_stats = layer.stats();
        self.layer = Some(layer.clone());
        use_for_call(&self.current_layer, self.bridge.cmd_tx.as_ref(), layer);
        self.recoveries_completed += 1;
    }

    /// Looks at what the video layer's thread may have changed. True when the window has to be
    /// drawn for it.
    fn check_layer(&mut self) -> bool {
        let Some(layer) = &self.layer else {
            return false;
        };
        if let Some(reason) = layer.needs_recovery() {
            self.trigger_recovery(&reason);
            return true;
        }
        let shown = layer.stats().frames_presented;
        let tiles = !self.tiles.is_empty();
        let said = self.banners.pictures(Instant::now(), shown, tiles);
        said || self.picture_sizes() != self.drawn_sizes
    }

    fn picture_sizes(&self) -> Vec<Option<(u32, u32)>> {
        let size = |tile: &TileEntry| self.layer.as_ref()?.tile_content_size(tile.tile_id);
        self.tiles.iter().map(size).collect()
    }

    /// Once a second: the figures the window shows and the stats file.
    fn on_second(&mut self) {
        if let Some(layer) = &self.layer {
            self.shown_stats = layer.stats();
        } else if self.exit.asked() {
            // The layer's last figures are in the file.
            return;
        }
        self.write_stats_file();
    }

    fn inject(&self, fault: FaultInjection) {
        tracing::warn!(?fault, "injecting a fault into the video layer");
        if let Some(layer) = &self.layer {
            layer.inject_fault(fault);
        }
    }

    /// One timer for each fault the command line asks for, from now.
    fn arm_test_hooks(&self, cx: &mut Context<Self>) {
        let hooks = self.cli.common.hooks.clone();
        let arm = |at: Duration, fault: Box<dyn FnOnce(&mut Self)>| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(at).await;
                let _ = this.update(cx, |this, cx| {
                    fault(this);
                    cx.notify();
                });
            })
            .detach();
        };
        if let Some(at) = hooks.fail_device_at {
            arm(at, Box::new(|this| this.inject(FaultInjection::FailDevice)));
        }
        if let Some((at, ms)) = hooks.hold_lock_at {
            arm(
                at,
                Box::new(move |this| this.inject(FaultInjection::HoldContextLockMs(ms))),
            );
        }
        if let Some(at) = hooks.fail_dmabuf_at {
            arm(
                at,
                Box::new(|this| this.inject(FaultInjection::FailDmaBufImport)),
            );
        }
        if let Some((at, ms)) = hooks.block_ui_at {
            arm(
                at,
                Box::new(move |_| {
                    tracing::warn!(ms, "blocking GPUI main thread for scorecard test");
                    std::thread::sleep(Duration::from_millis(ms));
                }),
            );
        }
        if let Some(at) = hooks.panic_at {
            arm(at, Box::new(|this| this.panic_on_draw = true));
        }
        if let Some(at) = hooks.remove_tile_at {
            arm(
                at,
                Box::new(|this| {
                    if let Some(sink) = this.tiles.last().map(|tile| tile.sink) {
                        this.on_call_event(CallEvent::VideoSinkRemoved(sink));
                    }
                }),
            );
        }
    }

    /// Starts what wakes the view: the channel from the other threads and the two timers.
    fn start_wakes(&self, mut wakes: UnboundedReceiver<Wake>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(wake) = wakes.recv().await {
                let seen = this.update(cx, |this, cx| {
                    let mut changed = this.on_wake(wake, cx);
                    while let Ok(wake) = wakes.try_recv() {
                        changed |= this.on_wake(wake, cx);
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if seen.is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LAYER_CHECK).await;
                let seen = this.update(cx, |this, cx| {
                    if this.check_layer() {
                        cx.notify();
                    }
                });
                if seen.is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let seen = this.update(cx, |this, cx| {
                    this.on_second();
                    cx.notify();
                });
                if seen.is_err() {
                    return;
                }
            }
        })
        .detach();
        self.arm_test_hooks(cx);
    }

    /// Notes the mute for the worker that takes over should this one die.
    fn note_mute(&mut self) {
        if let Some(st) = &mut self.active_state {
            st.muted = self.muted;
            st.deafened = self.deafened;
            if let Some(p) = &self.state_file {
                st.write_atomic(p);
            }
        }
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        // Before the call has acted on it: it may be joining still.
        self.note_mute();
        if let Some(tx) = &self.bridge.cmd_tx {
            let _ = tx.send(CallCommand::SetMuted(self.muted));
        }
    }

    fn toggle_deafen(&mut self) {
        self.deafened = !self.deafened;
        self.note_mute();
        if let Some(tx) = &self.bridge.cmd_tx {
            let _ = tx.send(CallCommand::SetDeafened(self.deafened));
        }
    }

    fn toggle_acrylic(&mut self, window: &Window) {
        self.acrylic = !self.acrylic;
        let bg = if self.acrylic {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Transparent
        };
        window.set_background_appearance(bg);
    }

    fn toggle_layout(&mut self) {
        self.layout = match self.layout {
            LayoutMode::Single => LayoutMode::Grid2x2,
            LayoutMode::Grid2x2 => LayoutMode::SpotlightStrip,
            LayoutMode::SpotlightStrip => LayoutMode::Single,
        };
    }

    /// Every way out: the call is left, and the program ends once it has or the limit for it
    /// has passed. The window stays until then and says so.
    fn leave_and_quit(&mut self, asked: Asked, cx: &mut Context<Self>) {
        if self.exit.asked() {
            return;
        }
        if self.with_exit(|exit, ends| exit.ask(asked, Instant::now(), ends)) {
            cx.quit();
            return;
        }
        self.banners.leaving();
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LEAVE_CHECK).await;
                let left = this.update(cx, |this, cx| {
                    let left = this.with_exit(|exit, ends| exit.look(Instant::now(), ends));
                    if left {
                        cx.quit();
                    }
                    left || !this.exit.leaving()
                });
                if !matches!(left, Ok(false)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// `act` on the way out, which ends things of this view.
    fn with_exit<T>(&mut self, act: impl FnOnce(&mut Exit, &mut Self) -> T) -> T {
        let mut exit = std::mem::take(&mut self.exit);
        let done = act(&mut exit, self);
        self.exit = exit;
        done
    }

    fn write_stats_file(&self) {
        let Some(path) = &self.cli.common.stats_file else {
            return;
        };
        let st: VideoLayerStats = self
            .layer
            .as_ref()
            .map(VideoLayerHandle::stats)
            .unwrap_or_default();
        let mut sorted = self.render_times_us.clone();
        sorted.sort_unstable();
        let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        let p95 = sorted.get((sorted.len() * 95) / 100).copied().unwrap_or(0);
        let doc = json!({
            "elapsed_s": self.started.elapsed().as_secs_f64(),
            "ui_frames": self.frame_no,
            "render_p50_us": p50,
            "render_p95_us": p95,
            "active_tier": st.active_tier.label(),
            "adapter": st.adapter_name,
            "overlay_supported": st.overlay_supported,
            "nv12_overlay_flags": st.nv12_overlay_flags,
            "frames_presented": st.frames_presented,
            "frames_dropped_superseded": st.frames_dropped_superseded,
            "frames_dropped_busy": st.frames_dropped_busy,
            "frames_dropped_unplaced": st.frames_dropped_unplaced,
            "frames_dropped_lock_busy": st.frames_dropped_lock_busy,
            "frames_dropped_stale_device": st.frames_dropped_stale_device,
            "frames_failed": st.frames_failed,
            "wl_buffer_imports": st.wl_buffer_imports,
            "wl_buffer_releases": st.wl_buffer_releases,
            "deferred_shrink_commits": st.deferred_shrink_commits,
            "recovery_count": self.recoveries_completed.max(st.recovery_count),
            "layer_calls_left_behind": self.recovery.left_behind(),
            "panicked": st.panicked,
            "last_error": st.last_error,
            "tiles": self.tiles.iter().map(|t| json!({
                "tile_id": t.tile_id.0,
                "sink": t.sink.0,
                "label": t.label,
                "codec": t.codec,
                "width": t.row.as_ref().and_then(|r| r.width),
                "height": t.row.as_ref().and_then(|r| r.height),
                "presented_fps": t.row.as_ref().map(|r| r.presented_fps),
                "jitter_ms": t.row.as_ref().map(|r| r.jitter_ms),
                "buffer_delay_ms": t.row.as_ref().and_then(|r| r.buffer_delay_ms),
                "sync_offset_ms": t.row.as_ref().and_then(|r| r.sync_offset_ms),
            })).collect::<Vec<_>>(),
        });
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&doc) {
            let _ = fs::write(path, bytes);
        }
    }
}

impl Ends for ViewerView {
    fn say_ended(&mut self) {
        self.bridge.pulse.ended("left");
        self.active_state = None;
        if let Some(p) = &self.state_file {
            ActiveCallState::remove(p);
        }
    }

    fn send_leave(&mut self) {
        self.recovery.close();
        if let Some(tx) = &self.bridge.cmd_tx {
            let _ = tx.send(CallCommand::Leave);
        }
    }

    fn running(&self) -> bool {
        let call = self.bridge.call_thread.as_ref();
        call.is_some_and(|thread| !thread.is_finished()) || self.recovery.unfinished()
    }

    fn shut_layer_down(&mut self) {
        self.recovery.stop(GPU_OPEN_DEADLINE);
        // The source stops first: it hands its pictures to the layer.
        if let Some(run) = self.bridge.test_run.take() {
            run.stop();
        }
        self.write_stats_file();
        self.current_layer.set(None);
        if let Some(layer) = self.layer.take() {
            layer.shutdown();
        }
    }
}

impl Render for ViewerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_t0 = Instant::now();
        self.frame_no += 1;
        // Deliberately uncaught on GPUI's main thread, so the supervisor handles the rejoin.
        assert!(!self.panic_on_draw, "test-injected GPUI main-thread panic");
        self.drawn_sizes = self.picture_sizes();

        // Update Wayland CSD inset if active (Mutter/GNOME).
        if let Some(inset) = window.client_inset()
            && let Some(layer) = &self.layer
        {
            let px_val = f32::from(inset);
            layer.set_client_inset(px_val, px_val);
        }

        // Flush any deferred Windows shrink commits right after GPUI's window.present().
        if let Some(deferred_layer) = self.layer.clone() {
            cx.defer(move |_cx| {
                deferred_layer.commit_deferred();
            });
        }

        let stats = &self.shown_stats;
        let chrome_bg = if self.acrylic {
            rgba(0x181c24b4)
        } else {
            rgba(0x1a1d24ff)
        };
        let area_fill = if self.acrylic {
            rgba(0x111318cc)
        } else {
            rgba(0x12141aff)
        };

        let header = div()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w_full()
            .h(px(HEADER_H))
            .bg(chrome_bg)
            .text_color(rgb(0xe8ecf4))
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_sm().child(self.channel_title.clone()))
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgba(0x2a3344cc))
                            .text_xs()
                            .text_color(rgb(0xa8c7fa))
                            .child(if self.cli.common.no_video {
                                "audio-only safe mode".to_string()
                            } else {
                                format!(
                                    "{} · {} frames · {} tile{}",
                                    stats.active_tier.label(),
                                    stats.frames_presented,
                                    self.tiles.len(),
                                    if self.tiles.len() == 1 { "" } else { "s" }
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ctrl_btn("btn-layout", format!("Layout: {:?}", self.layout), false)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    this.toggle_layout();
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        ctrl_btn(
                            "btn-acrylic",
                            if self.acrylic {
                                "Acrylic: ON"
                            } else {
                                "Acrylic: OFF"
                            }
                            .into(),
                            self.acrylic,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                this.toggle_acrylic(window);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        ctrl_btn(
                            "btn-mute",
                            if self.muted { "Unmute (M)" } else { "Mute (M)" }.into(),
                            self.muted,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.toggle_mute();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        ctrl_btn(
                            "btn-deafen",
                            if self.deafened {
                                "Undeafen (D)"
                            } else {
                                "Deafen (D)"
                            }
                            .into(),
                            self.deafened,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.toggle_deafen();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        ctrl_btn("btn-stats", "Stats (S)".into(), self.show_stats).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.show_stats = !this.show_stats;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .id("btn-leave")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(0xb83232))
                            .text_xs()
                            .text_color(rgb(0xffffff))
                            .child("Leave (Esc)")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    this.leave_and_quit(Asked::LeaveButton, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            );

        // Background canvas fills the entire video area EXCEPT the transparent tile holes.
        let area_cell = self.area_bounds.clone();
        let holes_bg = self.hole_bounds.clone();
        let view = cx.weak_entity();
        let bg_canvas = canvas(
            move |bounds, _, cx| {
                // The tiles are laid out in the area the frame before had: one more frame puts
                // them right when it changed. A notify during the draw itself is ignored.
                if area_cell.borrow_mut().replace(bounds) != Some(bounds) {
                    cx.defer(move |cx| {
                        let _ = view.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            move |bounds, _, window, _| {
                let holes: Vec<Bounds<Pixels>> = holes_bg.borrow().values().copied().collect();
                for r in complement_rects(bounds, &holes) {
                    window.paint_quad(fill(r, area_fill));
                }
            },
        )
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .size_full();

        let area = *self.area_bounds.borrow();
        let mut tile_elements = Vec::new();
        let active_ids: Vec<TileId> = if let Some(area) = area {
            let rects = self.compute_tile_rects(area);
            let ids: Vec<TileId> = rects.iter().map(|r| r.0).collect();
            for (z_idx, (tile_id, x, y, w, h)) in rects.into_iter().enumerate() {
                let Some(entry) = self.tiles.iter().find(|t| t.tile_id == tile_id) else {
                    continue;
                };
                let hole = hole_element(
                    tile_id,
                    z_idx as i32,
                    self.layer.clone(),
                    self.hole_bounds.clone(),
                );

                let badge_text = if let Some(row) = &entry.row {
                    let res = match (row.width, row.height) {
                        (Some(rw), Some(rh)) => format!("{rw}x{rh}"),
                        _ => "...".into(),
                    };
                    let dec = if row.hardware == Some(true) {
                        "HW"
                    } else {
                        "SW"
                    };
                    format!(
                        "{} · {} · {} · {:.0} fps · {} · {}",
                        entry.label,
                        entry.kind_badge,
                        res,
                        row.presented_fps,
                        dec,
                        stats.active_tier.label()
                    )
                } else {
                    format!(
                        "{} · {} · {} · {}",
                        entry.label,
                        entry.kind_badge,
                        entry.codec,
                        stats.active_tier.label()
                    )
                };

                let is_focused = self.focused_tile == Some(tile_id);
                let border_col = if is_focused {
                    rgb(0x4ea1ff)
                } else {
                    rgb(0x2d3544)
                };

                let tile_div = div()
                    .id(("video-tile", tile_id.0))
                    .absolute()
                    .left(px(x - TILE_BORDER))
                    .top(px(y - TILE_BORDER))
                    .w(px(w + 2.0 * TILE_BORDER))
                    .h(px(h + 2.0 * TILE_BORDER))
                    .border(px(TILE_BORDER))
                    .border_color(border_col)
                    .child(div().relative().size_full().child(hole))
                    .child(
                        div()
                            .absolute()
                            .left(px(8.0))
                            .bottom(px(8.0))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgba(0x0b0d12c8))
                            .text_xs()
                            .text_color(rgb(0xf0f4fa))
                            .child(badge_text),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            if this.focused_tile == Some(tile_id)
                                && this.layout == LayoutMode::SpotlightStrip
                            {
                                this.focused_tile = None;
                                this.layout = LayoutMode::Grid2x2;
                            } else {
                                this.focused_tile = Some(tile_id);
                                if this.tiles.len() > 1 {
                                    this.layout = LayoutMode::SpotlightStrip;
                                }
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    );
                tile_elements.push(tile_div);
            }
            ids
        } else {
            Vec::new()
        };

        keep_holes_of(&mut self.hole_bounds.borrow_mut(), &active_ids);

        // Hide any tile not currently laid out (e.g. in Single layout).
        for entry in &self.tiles {
            if !active_ids.contains(&entry.tile_id)
                && let Some(layer) = &self.layer
            {
                layer.place(
                    entry.tile_id,
                    TilePlacement {
                        rect: LogicalRect::default(),
                        scale: window.scale_factor(),
                        visible: false,
                        z_order: 0,
                        fit: ScaleFit::Contain,
                    },
                );
            }
        }

        let mut video_area = div()
            .absolute()
            .left(px(0.0))
            .top(px(HEADER_H))
            .right(px(0.0))
            .bottom(px(0.0))
            .child(bg_canvas)
            .children(tile_elements);

        if self.tiles.is_empty() {
            video_area = video_area.child(
                div()
                    .absolute()
                    .left(px(24.0))
                    .top(px(24.0))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgba(0x1f2532d8))
                    .text_sm()
                    .text_color(rgb(0xc8d2e0))
                    .child(if self.cli.common.no_video {
                        "Audio-only safe mode · video disabled".to_string()
                    } else {
                        format!(
                            "Connected ({} members) · waiting for video streams…",
                            self.members.len()
                        )
                    }),
            );
        }

        if let Some(banner) = self.banners.says(Instant::now()) {
            video_area = video_area.child(
                div()
                    .absolute()
                    .left(px(16.0))
                    .top(px(12.0))
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .bg(rgba(0x7c4a08e0))
                    .text_xs()
                    .text_color(rgb(0xfff4d6))
                    .child(banner.to_string()),
            );
        }

        if self.show_stats {
            let rec = self.recovery.state();
            let hud_lines = format!(
                "Tier: {} | Adapter: {}\nPresented: {} | Superseded: {} | Busy: {} | LockBusy: {} | Failed: {}\nDeferredShrinks: {} | Overlays: {:?} ({:?}) | Recovery: {:?}\nUI frames: {}",
                stats.active_tier.label(),
                stats.adapter_name,
                stats.frames_presented,
                stats.frames_dropped_superseded,
                stats.frames_dropped_busy,
                stats.frames_dropped_lock_busy,
                stats.frames_failed,
                stats.deferred_shrink_commits,
                stats.overlay_supported,
                stats.nv12_overlay_flags,
                rec,
                self.frame_no,
            );
            video_area = video_area.child(
                div()
                    .absolute()
                    .right(px(12.0))
                    .top(px(12.0))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgba(0x0a0d14dc))
                    .text_xs()
                    .text_color(rgb(0xd8e4f5))
                    .child(hud_lines),
            );
        }

        if self.render_times_us.len() < 10_000 {
            self.render_times_us
                .push(render_t0.elapsed().as_micros() as u64);
        }

        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "m" | "M" => this.toggle_mute(),
                    "d" | "D" => this.toggle_deafen(),
                    "f" | "F" => window.toggle_fullscreen(),
                    "s" | "S" => this.show_stats = !this.show_stats,
                    "escape" => this.leave_and_quit(Asked::EscapeKey, cx),
                    _ => return,
                }
                cx.notify();
            }))
            .child(header)
            .child(video_area)
    }
}

fn video_off_banner(reason: &str) -> String {
    format!("Video is off (audio continues): {reason}")
}

fn ctrl_btn(id: &'static str, label: String, active: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_sm()
        .bg(if active { rgb(0x2e64c4) } else { rgb(0x2a3140) })
        .text_xs()
        .text_color(rgb(0xf2f6fc))
        .child(label)
}

fn build_layer_config(common: &CommonOpts) -> VideoLayerConfig {
    let adapter_override = common
        .decode_adapter
        .as_ref()
        .map(|name| DecodeAdapter::Named(name.clone()));
    VideoLayerConfig {
        adapter_override,
        ..VideoLayerConfig::default()
    }
}

/// Opens the video layer as the command line says.
///
/// # Safety
/// The window must stay alive until this returned and the layer it opened was shut down.
unsafe fn open_layer(
    handles: WindowHandles,
    common: &CommonOpts,
    force_software: bool,
) -> Result<VideoLayerHandle, String> {
    let mut cfg = build_layer_config(common);
    cfg.force_software = force_software;
    // SAFETY: the caller keeps the window alive.
    let layer = unsafe { handles.open_layer(cfg) }?;
    if let Some(tier) = common.hooks.force_tier {
        layer.inject_fault(FaultInjection::ForceTier(tier));
    }
    Ok(layer)
}

/// Starts the GPUI 0.3 application and viewer window.
pub fn run_viewer(
    cli: Cli,
    credential: Option<AuthCredential>,
    data_dir: PathBuf,
) -> Result<(), String> {
    let state_file = cli
        .common
        .state_file
        .clone()
        .or_else(|| Some(supervisor::active_call_path(crate::PROGRAM, &data_dir)));
    let pulse = WorkerPulse::new();
    // Only a supervisor names a heartbeat file, and only it reads one.
    let writer = match cli.common.heartbeat_file.clone() {
        Some(path) => Some(
            HeartbeatWriter::start(crate::PROGRAM, Arc::clone(&pulse), path)
                .map_err(|err| format!("heartbeat thread: {err}"))?,
        ),
        None => None,
    };

    application().run(move |cx: &mut App| {
        // From a timer, not from drawing: a window that is minimised or covered is not drawn.
        pulse.beat_window(unbiased_now_ms());
        let beats = Arc::clone(&pulse);
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(HEARTBEAT_INTERVAL).await;
                beats.beat_window(unbiased_now_ms());
            }
        })
        .detach();

        let (w, h) = cli.common.window_size;
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let bg = if cli.common.acrylic {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Transparent
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_background: bg,
            window_decorations: Some(WindowDecorations::Server),
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            ..Default::default()
        };

        let cli_win = cli.clone();
        let cred_win = credential.clone();
        let state_win = state_file.clone();
        let stay = cli.common.stay;
        let wobble = cli.common.hooks.resize_wobble;

        let handle = cx.open_window(options, move |window, cx| {
            let handles = WindowHandles::of(window);

            let mut banners = Banners::default();
            if let Some(why) = cli_win.common.banner.clone() {
                if cli_win.common.no_video {
                    // It says why there is no video, which stays so.
                    banners.video_down(why);
                } else {
                    banners.note(Instant::now(), why);
                }
            }
            let layer = if cli_win.common.no_video {
                tracing::info!("audio-only safe mode: skipping GPU video layer initialization");
                None
            } else {
                // SAFETY: the handles belong to GPUI's live window.
                open_at_start(|| unsafe { open_layer(handles, &cli_win.common, false) })
                    .map_err(|why| banners.video_down(why))
                    .ok()
            };

            #[cfg(windows)]
            if let Some((start_s, stop_s)) = wobble
                && let raw_window_handle::RawWindowHandle::Win32(w32) = handles.window
            {
                spawn_windows_resize_wobble(w32.hwnd.get(), start_s, stop_s);
            }
            #[cfg(not(windows))]
            let _ = wobble;

            let current_layer = CurrentLayer::new(layer.clone());

            let (wake_tx, wake_rx) = unbounded_channel();
            if cli_win.common.role == ProcessRole::Worker {
                let gone = wake_tx.clone();
                parent::when_supervisor_goes(move || {
                    let _ = gone.send(Wake::SupervisorGone);
                });
            }

            let mut tiles = Vec::new();
            let mut next_tile_id = 1u64;
            let mut cmd_tx_opt = None;
            let mut call_thread = None;
            let mut test_run_opt = None;
            let mut active_state = None;
            let mut muted = false;
            let mut deafened = false;

            let title = match &cli_win.mode {
                Mode::Join(join_opts) => {
                    let is_worker = cli_win.common.role == ProcessRole::Worker;
                    // The supervisor says why with a banner, only to a worker it started again.
                    let restarted = is_worker && cli_win.common.banner.is_some();
                    (muted, deafened) = starts(join_opts, restarted, state_win.as_deref());
                    let st = ActiveCallState::of_join(join_opts, muted, deafened);
                    if let Some(p) = &state_win {
                        st.write_atomic(p);
                    }
                    active_state = Some(st);

                    let (ctx_tx, ctx_rx) = unbounded_channel();
                    cmd_tx_opt = Some(ctx_tx);

                    // Without a layer from the start no video is watched.
                    let join_opts = JoinOpts {
                        no_video: join_opts.no_video || layer.is_none(),
                        ..join_opts.clone()
                    };
                    let join_args = to_call_core_join(&join_opts, &cli_win.common)
                        .expect("validated join args");
                    let cred = cred_win
                        .clone()
                        .unwrap_or_else(|| AuthCredential::Password(String::new()));
                    let video_output = layer
                        .is_some()
                        .then(|| video_output_builder(current_layer.clone(), output_on));
                    let video_device = layer
                        .as_ref()
                        .map(|layer| video_device(layer.gpu_device().as_ref(), layer.adapter()));
                    let wake_call = wake_tx.clone();
                    let call_pulse = Arc::clone(&pulse);

                    let thread = std::thread::Builder::new()
                        .name("pylon-call-core".into())
                        .stack_size(pylon_call_core::CALL_STACK)
                        .spawn(move || {
                            call_pulse.call_started(unbiased_now_ms());
                            let rt = tokio::runtime::Builder::new_multi_thread()
                                .worker_threads(2)
                                .enable_all()
                                .build()
                                .expect("tokio runtime");
                            let beats = Arc::clone(&call_pulse);
                            let wake_events = wake_call.clone();
                            let hooks = CallHooks {
                                video_output,
                                video_device,
                                commands: Some(ctx_rx),
                                start_muted: muted,
                                start_deafened: deafened,
                                events: Some(Arc::new(move |event| {
                                    if matches!(event, CallEvent::SessionHeartbeat) {
                                        beats.beat_session(unbiased_now_ms());
                                    } else {
                                        let _ = wake_events.send(Wake::Call(event));
                                    }
                                })),
                                on_refresh_token: is_worker.then(|| {
                                    Arc::new(|tok: String| {
                                        supervisor::emit_refresh_token_to_parent(&tok);
                                    })
                                        as pylon_call_core::RefreshTokenSink
                                }),
                                settings_path: None,
                                quiet_stdout: true,
                            };
                            let error = rt
                                .block_on(pylon_call_core::join_with_credential(
                                    join_args, cred, hooks,
                                ))
                                .err();
                            if let Some(err) = &error {
                                tracing::error!(%err, "call session ended with error");
                            }
                            // The core comes back only when nothing brings the call back: left,
                            // taken out, refused, or given up on. A panic never gets here.
                            call_pulse.ended(error.as_deref().unwrap_or("left"));
                            let _ = wake_call.send(Wake::CallOver(error));
                        })
                        .expect("spawn call thread");
                    call_thread = Some(thread);
                    format!("Joining #{}…", join_opts.channel)
                }
                Mode::TestSource(ts_opts) => {
                    pulse.active();
                    if let Some(layer) = &layer
                        && let Some(dev) = layer.gpu_device()
                    {
                        let layer_fb = layer.clone();
                        match TestSourceRun::start(
                            dev,
                            Box::new(layer.make_output()),
                            move |fb| layer_fb.set_feedback(fb),
                            TestSourceSpec {
                                tiles: ts_opts.tiles,
                                fps: ts_opts.fps,
                                width: ts_opts.width,
                                height: ts_opts.height,
                                text_pattern: ts_opts.text_pattern,
                            },
                        ) {
                            Ok((run, sinks)) => {
                                for (i, sink) in sinks.into_iter().enumerate() {
                                    let tid = TileId(next_tile_id);
                                    next_tile_id += 1;
                                    layer.bind_sink(tid, sink);
                                    tiles.push(TileEntry {
                                        tile_id: tid,
                                        sink,
                                        label: format!("Tile {}", i + 1),
                                        kind_badge: if ts_opts.text_pattern {
                                            "Text".into()
                                        } else {
                                            "Bars".into()
                                        },
                                        codec: "NV12".into(),
                                        row: None,
                                    });
                                }
                                test_run_opt = Some(run);
                            }
                            Err(err) => {
                                tracing::error!(%err, "test-source start failed");
                            }
                        }
                    }
                    if cli_win.common.no_video {
                        "Test Source (audio-only safe mode)".to_string()
                    } else {
                        format!(
                            "Test Source · {}×{} @ {:.0} fps ({} tile{})",
                            ts_opts.width,
                            ts_opts.height,
                            ts_opts.fps,
                            ts_opts.tiles,
                            if ts_opts.tiles == 1 { "" } else { "s" }
                        )
                    }
                }
            };

            let focus_handle = cx.focus_handle();
            window.focus(&focus_handle, cx);
            let initial_layout = if tiles.len() <= 1 {
                LayoutMode::Single
            } else {
                LayoutMode::Grid2x2
            };

            let common = cli_win.common.clone();
            let recovery = RecoveryDriver::new(
                // SAFETY: the view stops the driver before it lets the window go.
                move |software| unsafe { open_layer(handles, &common, software) },
                move |attempted| {
                    let _ = wake_tx.send(Wake::Layer(attempted));
                },
            );
            let view = ViewerView {
                cli: cli_win.clone(),
                shown_stats: layer
                    .as_ref()
                    .map(VideoLayerHandle::stats)
                    .unwrap_or_default(),
                drawn_sizes: Vec::new(),
                layer,
                current_layer,
                bridge: SharedBridge {
                    cmd_tx: cmd_tx_opt,
                    call_thread,
                    test_run: test_run_opt,
                    pulse: Arc::clone(&pulse),
                },
                focus_handle,
                tiles,
                next_tile_id,
                focused_tile: None,
                layout: initial_layout,
                muted,
                deafened,
                acrylic: cli_win.common.acrylic,
                show_stats: false,
                channel_title: title,
                members: Vec::new(),
                banners,
                exit: Exit::default(),
                recovery,
                recoveries_completed: 0,
                area_bounds: Rc::new(RefCell::new(None)),
                hole_bounds: Rc::new(RefCell::new(Holes::new())),
                started: Instant::now(),
                frame_no: 0,
                render_times_us: Vec::with_capacity(4096),
                panic_on_draw: false,
                state_file: state_win,
                active_state,
            };
            let view = cx.new(|cx| {
                view.start_wakes(wake_rx, cx);
                // Where the toolkit ends by itself, before it lets the window and the display go.
                cx.on_app_quit(|view: &mut ViewerView, _| {
                    view.with_exit(|exit, ends| exit.finish(Asked::AppQuits, ends));
                    async {}
                })
                .detach();
                view
            });
            // The window goes with the program, once the call has left.
            let closed = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                closed
                    .update(cx, |view, cx| view.leave_and_quit(Asked::WindowClosed, cx))
                    .is_err()
            });
            view
        });

        cx.activate(true);

        if let Some(stay_dur) = stay {
            cx.spawn(async move |cx| {
                let Ok(window_handle) = handle.await else {
                    cx.update(|cx| cx.quit());
                    return;
                };
                cx.background_executor().timer(stay_dur).await;
                let _ = window_handle.update(cx, |view, _window, cx| {
                    view.leave_and_quit(Asked::TimeUp, cx);
                });
            })
            .detach();
        } else {
            handle.detach_and_log_err(cx);
        }
    });

    if let Some(writer) = writer {
        writer.finish(LAST_HEARTBEAT_WAIT);
    }
    Ok(())
}

#[cfg(windows)]
fn spawn_windows_resize_wobble(hwnd: isize, start_s: f64, stop_s: f64) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos},
    };

    let started = Instant::now();
    std::thread::Builder::new()
        .name("pylon-resize-wobble".into())
        .spawn(move || {
            let h = HWND(hwnd as *mut std::ffi::c_void);
            if start_s > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(start_s));
            }
            let mut step = 0u64;
            while started.elapsed().as_secs_f64() < stop_s {
                let phase = step as f64 * 0.14;
                let s = 0.5 - 0.5 * phase.cos();
                let w = (1040.0 + s * 520.0).round() as i32;
                let ht = (600.0 + s * 280.0).round() as i32;
                // SAFETY: resizes our own live HWND without activation or move.
                if unsafe {
                    SetWindowPos(
                        h,
                        None,
                        0,
                        0,
                        w,
                        ht,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .is_err()
                {
                    break;
                }
                step += 1;
                std::thread::sleep(Duration::from_millis(30));
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use gpui::point;
    use pylon_call_core::{DecodeProbe, DecodedFrame, FrameOutput, SurfaceLayout};

    use super::*;

    #[test]
    fn what_a_call_says_many_times_a_second_does_not_redraw_the_window() {
        for quiet in [
            CallEvent::SessionHeartbeat,
            CallEvent::Speaking(vec!["1".into()]),
            CallEvent::LocalTalking(true),
        ] {
            assert!(!changes_the_window(&quiet), "{quiet:?}");
        }
        for shown in [
            CallEvent::Members(Vec::new()),
            CallEvent::VideoSinkRemoved(SinkId(1)),
            CallEvent::VideoStats(Vec::new()),
            CallEvent::SessionExpired("expired".into()),
            CallEvent::VideoRecoveryNeeded("lost".into()),
        ] {
            assert!(changes_the_window(&shown), "{shown:?}");
        }
    }

    fn add(tiles: &mut Vec<TileEntry>, next: &mut u64, sink: u64, name: &str) -> TileId {
        let codec = "H264".to_string();
        tile_added(
            tiles,
            next,
            SinkId(sink),
            name.into(),
            VideoKind::Webcam,
            codec,
        )
    }

    fn shown(tiles: &[TileEntry]) -> Vec<(TileId, SinkId, &str)> {
        tiles
            .iter()
            .map(|tile| (tile.tile_id, tile.sink, tile.label.as_str()))
            .collect()
    }

    #[test]
    fn a_member_whose_sink_is_removed_and_added_again_has_one_tile_bound_to_the_new_sink() {
        let (mut tiles, mut next) = (Vec::new(), 1);
        let old = add(&mut tiles, &mut next, 2, "Ana");
        let other = add(&mut tiles, &mut next, 3, "Ben");
        assert_eq!(tile_removed(&mut tiles, SinkId(2)), Some(old));
        assert_eq!(shown(&tiles), [(other, SinkId(3), "Ben")]);
        assert_eq!(tile_removed(&mut tiles, SinkId(2)), None);
        let new = add(&mut tiles, &mut next, 5, "Ana");
        assert_ne!(new, old);
        assert_eq!(
            shown(&tiles),
            [(other, SinkId(3), "Ben"), (new, SinkId(5), "Ana")]
        );
    }

    #[test]
    fn a_sink_added_under_an_id_that_has_a_tile_takes_the_tile_over() {
        let (mut tiles, mut next) = (Vec::new(), 1);
        let tile = add(&mut tiles, &mut next, 2, "Ana");
        assert_eq!(add(&mut tiles, &mut next, 2, "Ben"), tile);
        assert_eq!(shown(&tiles), [(tile, SinkId(2), "Ben")]);
    }

    /// An output of `layer`, told by its layout.
    fn output_of(layer: SurfaceLayout) -> CustomVideoOutput {
        struct Nothing;
        impl FrameOutput<DecodedFrame> for Nothing {
            fn present(&mut self, _frame: pylon_media::video::present::PresentedFrame) {}
            fn sink_removed(&mut self, _sink: SinkId) {}
        }
        CustomVideoOutput {
            output: Box::new(Nothing),
            device: None,
            layout: layer,
            on_feedback: None,
        }
    }

    #[test]
    fn after_a_recovery_the_call_is_told_and_gets_the_output_of_the_new_layer() {
        let (first, second) = (SurfaceLayout::Linear, SurfaceLayout::DriverDefault);
        let current = CurrentLayer::new(Some(first));
        let mut builder = video_output_builder(current.clone(), output_of);
        let mut ask = || {
            let probe = DecodeProbe {
                decode: Vec::new(),
                surfaces: true,
            };
            builder(&probe, &DecodeAdapter::System).map(|output| output.layout)
        };
        assert_eq!(ask(), Ok(first));

        let (commands, mut told) = unbounded_channel();
        use_for_call(&current, Some(&commands), second);
        assert_eq!(ask(), Ok(second));
        assert!(matches!(told.try_recv(), Ok(CallCommand::RestartVideo)));

        // While a lost layer has no successor there is no output, rather than a dead one.
        current.set(None);
        assert!(ask().is_err());
    }

    #[test]
    fn a_layer_without_a_gpu_has_video_decoded_in_software() {
        let adapter = || DecodeAdapter::Named("/dev/dri/renderD129".into());
        let cpu = GpuDevice::software_only();
        assert_eq!(
            video_device(Some(&cpu), adapter()),
            VideoDevice::SoftwareOnly
        );
        assert_eq!(video_device(None, adapter()), VideoDevice::SoftwareOnly);
    }

    #[test]
    fn a_worker_started_again_joins_as_muted_and_deafened_as_the_call_was_and_muted_when_that_is_unknown()
     {
        let words = "join --user alice --channel c --host pylon.example";
        let Ok(crate::cli::ParseOutcome::Run(cli)) =
            crate::cli::parse(words.split(' ').map(String::from))
        else {
            panic!("the arguments did not parse");
        };
        let Mode::Join(mut join) = cli.mode else {
            panic!("a join");
        };
        let file = std::env::temp_dir().join(format!(
            "pylon-viewer-start-{}-{}.json",
            std::process::id(),
            unbiased_now_ms()
        ));
        let note = |user: &str, muted, deafened| {
            ActiveCallState {
                server_url: "pylon.example".into(),
                channel_id: "5".into(),
                user: user.into(),
                muted,
                deafened,
                watched_streams: Vec::new(),
                started_at_unix_s: 0,
                pid: 1,
            }
            .write_atomic(&file);
        };
        // Muted in the call, though not on the command line.
        note("alice", true, false);
        assert_eq!(starts(&join, true, Some(&file)), (true, false));
        // What another run left is not this start's.
        assert_eq!(starts(&join, false, Some(&file)), (false, false));
        note("alice", false, true);
        assert_eq!(starts(&join, true, Some(&file)), (false, true));
        // Unmuted in the call, though muted on the command line.
        join.muted = true;
        note("alice", false, false);
        assert_eq!(starts(&join, true, Some(&file)), (false, false));
        assert_eq!(starts(&join, false, Some(&file)), (true, false));
        join.muted = false;
        note("bob", false, false);
        assert_eq!(starts(&join, true, Some(&file)), (true, false));
        fs::remove_file(&file).unwrap();
        assert_eq!(starts(&join, true, Some(&file)), (true, false));
        assert_eq!(starts(&join, true, None), (true, false));
    }

    fn square(at: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(at), px(at)),
            size: size(px(50.0), px(50.0)),
        }
    }

    #[test]
    fn a_frame_has_a_hole_for_each_tile_laid_out_in_it_and_none_for_one_that_is_gone() {
        let (mut tiles, mut next) = (Vec::new(), 1);
        let mut holes = Holes::new();
        let frame = |tiles: &[TileEntry], holes: &mut Holes| {
            let laid_out: Vec<TileId> = tiles.iter().map(|tile| tile.tile_id).collect();
            keep_holes_of(holes, &laid_out);
            for tile in &laid_out {
                holes.insert(*tile, square(tile.0 as f32 * 60.0));
            }
            assert_eq!(holes.keys().copied().collect::<Vec<_>>(), laid_out);
        };
        for sink in 1..=3 {
            add(&mut tiles, &mut next, sink, "Ana");
        }
        frame(&tiles, &mut holes);
        for sink in [2, 1, 3] {
            tile_removed(&mut tiles, SinkId(sink));
            frame(&tiles, &mut holes);
        }
        // One tile to none: the whole area is painted.
        let area = square(0.0);
        let left: Vec<Bounds<Pixels>> = holes.values().copied().collect();
        assert_eq!(complement_rects(area, &left), [area]);

        // Every tile taken away and brought back between two frames, as a new one.
        add(&mut tiles, &mut next, 4, "Ana");
        frame(&tiles, &mut holes);
        tile_removed(&mut tiles, SinkId(4));
        add(&mut tiles, &mut next, 5, "Ana");
        frame(&tiles, &mut holes);
    }

    #[test]
    fn a_layer_that_does_not_open_at_start_leaves_a_banner_with_the_reason() {
        let refused = open_at_start(|| Err::<(), _>("no wp_viewporter".to_string()));
        let expected = "Video is off (audio continues): no wp_viewporter";
        assert_eq!(refused, Err(expected.to_string()));
        assert_eq!(open_at_start(|| Ok(7)), Ok(7));
    }
}
