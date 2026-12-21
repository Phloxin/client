// GPUI 0.3 native call viewer window.
//
// Draws opaque chrome around transparent `canvas` video holes, updates `VideoLayerHandle::place()`
// inside each hole's paint callback, flushes deferred Windows shrink commits via `cx.defer(...)`
// right after GPUI's `window.present()` (Ruling 84), supports single / 2x2 / spotlight+strip
// layouts with click-to-focus, optional Windows 11 native Acrylic toggle, keyboard shortcuts
// (`M`, `D`, `F`, `S`, `Esc`), and live GPU recovery + dual heartbeats.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions, canvas, div, fill,
    point, prelude::*, px, rgb, rgba, size,
};
use gpui_platform::application;
use pylon_call_core::{
    CallCommand, CallEvent, CallHooks, CustomVideoOutput, DecodeAdapter, MemberSummary, SinkId,
    VideoKind, WatchedRow,
};
#[cfg(target_os = "windows")]
use pylon_video_layer::WINDOWS_RECOVERY_SETTLE;
use pylon_video_layer::{
    FaultInjection, LogicalRect, RecoveryAction, RecoveryController, RecoveryState, ScaleFit,
    TileId, TilePlacement, VideoLayerConfig, VideoLayerHandle, VideoLayerStats,
    fit_logical_contain,
};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use serde_json::json;

use crate::{
    cli::{Cli, CommonOpts, Mode, to_call_core_join},
    crash::{unbiased_now_ms, wall_now_ms},
    supervisor::{ActiveCallState, HeartbeatSnapshot},
    test_source::{TestSourceRun, TestSourceSpec},
};

const HEADER_H: f32 = 44.0;
const TILE_GAP: f32 = 10.0;
const TILE_BORDER: f32 = 2.0;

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

/// Background runtime state shared between GPUI and the call / test-source worker.
struct SharedBridge {
    events_rx: mpsc::Receiver<CallEvent>,
    cmd_tx: Option<tokio::sync::mpsc::UnboundedSender<CallCommand>>,
    test_run: Option<TestSourceRun>,
    call_ended: Arc<AtomicBool>,
    call_error: Arc<Mutex<Option<String>>>,
    session_hb_ms: Arc<std::sync::atomic::AtomicU64>,
}

struct ViewerView {
    cli: Cli,
    raw_window: RawWindowHandle,
    raw_display: RawDisplayHandle,
    layer: Option<VideoLayerHandle>,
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
    banner: Option<String>,
    recovery: RecoveryController,
    recovery_in_progress: bool,
    recoveries_completed: u64,

    area_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    hole_bounds: Rc<RefCell<BTreeMap<TileId, Bounds<Pixels>>>>,

    started: Instant,
    frame_no: u64,
    render_times_us: Vec<u64>,
    last_hb_write: Instant,
    last_stats_write: Instant,
    fault_device_fired: bool,
    fault_lock_fired: bool,
    fault_dmabuf_fired: bool,
    fault_panic_fired: bool,
    fault_block_fired: bool,
    state_file: Option<PathBuf>,
    hb_file: Option<PathBuf>,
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

    fn drain_call_events(&mut self) {
        while let Ok(ev) = self.bridge.events_rx.try_recv() {
            match ev {
                CallEvent::Joined {
                    channel_id,
                    channel_name,
                    me: _,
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
                    if !self.tiles.iter().any(|t| t.sink == sink) {
                        let tile_id = TileId(self.next_tile_id);
                        self.next_tile_id += 1;
                        if let Some(layer) = &self.layer {
                            layer.bind_sink(tile_id, sink);
                        }
                        self.tiles.push(TileEntry {
                            tile_id,
                            sink,
                            label: member_name,
                            kind_badge: match kind {
                                VideoKind::Stream => "Share".into(),
                                VideoKind::Webcam => "Cam".into(),
                            },
                            codec: codec.name().to_string(),
                            row: None,
                        });
                        if self.tiles.len() == 1 {
                            self.layout = LayoutMode::Single;
                        } else if self.layout == LayoutMode::Single {
                            self.layout = LayoutMode::Grid2x2;
                        }
                    }
                }
                CallEvent::VideoSinkRemoved(sink) => {
                    if let Some(pos) = self.tiles.iter().position(|t| t.sink == sink) {
                        let removed = self.tiles.remove(pos);
                        if let Some(layer) = &self.layer {
                            layer.unbind_tile(removed.tile_id);
                        }
                        if self.focused_tile == Some(removed.tile_id) {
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
                CallEvent::AudioState { muted, deafened } => {
                    self.muted = muted;
                    self.deafened = deafened;
                    if let Some(st) = &mut self.active_state {
                        st.muted = muted;
                        st.deafened = deafened;
                        if let Some(p) = &self.state_file {
                            st.write_atomic(p);
                        }
                    }
                }
                CallEvent::VideoRecoveryNeeded(reason) => {
                    self.trigger_recovery(reason);
                }
                CallEvent::SessionHeartbeat => {
                    self.bridge
                        .session_hb_ms
                        .store(unbiased_now_ms(), Ordering::Release);
                }
            }
        }
    }

    fn check_test_hooks(&mut self) {
        let elapsed = self.started.elapsed();
        if !self.fault_device_fired
            && let Some(at) = self.cli.common.hooks.fail_device_at
            && elapsed >= at
        {
            self.fault_device_fired = true;
            tracing::warn!("injecting Windows DEVICE_REMOVED fault");
            if let Some(layer) = &self.layer {
                layer.inject_fault(FaultInjection::FailDevice);
            }
        }
        if !self.fault_lock_fired
            && let Some((at, ms)) = self.cli.common.hooks.hold_lock_at
            && elapsed >= at
        {
            self.fault_lock_fired = true;
            tracing::warn!(ms, "injecting M20 D3D11 context lock hold fault");
            if let Some(layer) = &self.layer {
                layer.inject_fault(FaultInjection::HoldContextLockMs(ms));
            }
        }
        if !self.fault_dmabuf_fired
            && let Some(at) = self.cli.common.hooks.fail_dmabuf_at
            && elapsed >= at
        {
            self.fault_dmabuf_fired = true;
            tracing::warn!("injecting Linux DMA-BUF refusal fault");
            if let Some(layer) = &self.layer {
                layer.inject_fault(FaultInjection::FailDmaBufImport);
            }
        }
        if !self.fault_block_fired
            && let Some((at, ms)) = self.cli.common.hooks.block_ui_at
            && elapsed >= at
        {
            self.fault_block_fired = true;
            tracing::warn!(ms, "blocking GPUI main thread for scorecard test");
            std::thread::sleep(Duration::from_millis(ms));
        }
        if !self.fault_panic_fired
            && let Some(at) = self.cli.common.hooks.panic_at
            && elapsed >= at
        {
            self.fault_panic_fired = true;
            // Deliberately uncaught GPUI main-thread panic so supervisor handles rejoin (Ruling 85).
            panic!("test-injected GPUI main-thread panic");
        }
    }

    fn trigger_recovery(&mut self, reason: String) {
        if self.recovery_in_progress || self.cli.common.no_video {
            return;
        }
        self.recovery_in_progress = true;
        tracing::warn!(%reason, "video layer recovery triggered");
        let action = self.recovery.on_trigger(Instant::now(), reason.clone());
        let (force_sw, delay) = match action {
            RecoveryAction::Retry { attempt, delay } => {
                self.banner = Some(format!(
                    "Recovering video device (attempt {attempt}): {reason}"
                ));
                (false, delay)
            }
            RecoveryAction::Degrade { reason: deg } => {
                self.banner = Some(format!("Video degraded to software mode: {deg}"));
                (true, Duration::from_millis(100))
            }
        };

        // Tear down old test source (if any) and video layer cleanly before reopening.
        if let Some(old_run) = self.bridge.test_run.take() {
            old_run.stop();
        }
        if let Some(old_layer) = self.layer.take() {
            old_layer.shutdown();
        }

        #[cfg(target_os = "windows")]
        let settle = delay.max(WINDOWS_RECOVERY_SETTLE);
        #[cfg(not(target_os = "windows"))]
        let settle = delay;
        std::thread::sleep(settle);

        let mut cfg = build_layer_config(&self.cli.common);
        if force_sw {
            cfg.force_software = true;
        }
        // SAFETY: window handles remain live on GPUI's main thread.
        match unsafe { VideoLayerHandle::open(self.raw_window, self.raw_display, cfg) } {
            Ok(new_layer) => {
                if let Some(tier) = self.cli.common.hooks.force_tier {
                    new_layer.inject_fault(FaultInjection::ForceTier(tier));
                }
                for t in &self.tiles {
                    new_layer.bind_sink(t.tile_id, t.sink);
                }
                if let Mode::TestSource(ts) = &self.cli.mode
                    && let Some(dev) = new_layer.gpu_device()
                {
                    let layer_cb = new_layer.clone();
                    if let Ok((run, _)) = TestSourceRun::start(
                        dev,
                        Box::new(new_layer.make_output()),
                        move |fb| layer_cb.set_feedback(fb),
                        TestSourceSpec {
                            tiles: ts.tiles,
                            fps: ts.fps,
                            width: ts.width,
                            height: ts.height,
                            text_pattern: ts.text_pattern,
                            clip: ts.clip.as_deref(),
                        },
                    ) {
                        self.bridge.test_run = Some(run);
                    }
                }
                self.recovery.on_recovered(Instant::now());
                new_layer.record_recovered();
                self.layer = Some(new_layer);
                self.recoveries_completed += 1;
                if !force_sw {
                    self.banner = Some("Video recovered cleanly".into());
                }
            }
            Err(err) => {
                self.banner = Some(format!("Video recovery failed (audio continues): {err}"));
            }
        }
        self.recovery_in_progress = false;
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(tx) = &self.bridge.cmd_tx {
            let _ = tx.send(CallCommand::SetMuted(self.muted));
        }
    }

    fn toggle_deafen(&mut self) {
        self.deafened = !self.deafened;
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

    fn leave_and_quit(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = &self.bridge.cmd_tx {
            let _ = tx.send(CallCommand::Leave);
        }
        if let Some(run) = self.bridge.test_run.take() {
            run.stop();
        }
        self.write_stats_file();
        if let Some(layer) = &self.layer {
            layer.shutdown();
        }
        if let Some(p) = &self.state_file {
            ActiveCallState::remove(p);
        }
        cx.quit();
    }

    fn write_heartbeats_if_due(&mut self) {
        if self.last_hb_write.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_hb_write = Instant::now();
        let now_u = unbiased_now_ms();
        if matches!(self.cli.mode, Mode::TestSource(_)) {
            self.bridge.session_hb_ms.store(now_u, Ordering::Release);
        }
        if let Some(hb_path) = &self.hb_file {
            let snap = HeartbeatSnapshot {
                session_unbiased_ms: self.bridge.session_hb_ms.load(Ordering::Acquire),
                window_unbiased_ms: now_u,
                wall_unix_ms: wall_now_ms(),
            };
            snap.write_atomic(hb_path);
        }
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

impl Render for ViewerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_t0 = Instant::now();
        self.frame_no += 1;
        window.request_animation_frame();

        self.drain_call_events();
        if self.bridge.call_ended.load(Ordering::Acquire) && self.banner.is_none() {
            let msg = self
                .bridge
                .call_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_else(|| "Call disconnected".into());
            self.banner = Some(msg);
        }
        self.check_test_hooks();
        self.write_heartbeats_if_due();

        if let Some(reason) = self
            .layer
            .as_ref()
            .and_then(VideoLayerHandle::needs_recovery)
        {
            self.trigger_recovery(reason);
        } else {
            self.recovery.tick_healthy(Instant::now());
            if let Some(layer) = &self.layer {
                layer.tick_healthy();
            }
        }

        if self.last_stats_write.elapsed() >= Duration::from_secs(1) {
            self.last_stats_write = Instant::now();
            self.write_stats_file();
        }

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

        let stats = self
            .layer
            .as_ref()
            .map(VideoLayerHandle::stats)
            .unwrap_or_default();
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
                                    this.leave_and_quit(cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            );

        // Background canvas fills the entire video area EXCEPT the transparent tile holes.
        let area_cell = self.area_bounds.clone();
        let holes_bg = self.hole_bounds.clone();
        let bg_canvas = canvas(
            move |bounds, _, _| {
                *area_cell.borrow_mut() = Some(bounds);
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
                let holes = self.hole_bounds.clone();
                let layer = self.layer.clone();
                let fallback_size = entry.row.as_ref().and_then(|r| r.width.zip(r.height));
                let hole = canvas(
                    move |bounds, _, _| {
                        holes.borrow_mut().insert(tile_id, bounds);
                        bounds
                    },
                    move |_, bounds, window, _| {
                        let scale = window.scale_factor();
                        let rect = LogicalRect {
                            x: f32::from(bounds.origin.x),
                            y: f32::from(bounds.origin.y),
                            width: f32::from(bounds.size.width),
                            height: f32::from(bounds.size.height),
                        };
                        if let Some(layer) = &layer {
                            layer.place(
                                tile_id,
                                TilePlacement {
                                    rect,
                                    scale,
                                    visible: true,
                                    z_order: z_idx as i32,
                                    fit: ScaleFit::Contain,
                                },
                            );
                        }
                        let content = layer
                            .as_ref()
                            .and_then(|l| l.tile_content_size(tile_id))
                            .or(fallback_size);
                        for band in tile_letterbox_bands(bounds, content, scale) {
                            window.paint_quad(fill(band, rgba(0x000000ff)));
                        }
                    },
                )
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .size_full();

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

        // Hide any tile not currently laid out (e.g. in Single layout).
        for entry in &self.tiles {
            if !active_ids.contains(&entry.tile_id) {
                self.hole_bounds.borrow_mut().remove(&entry.tile_id);
                if let Some(layer) = &self.layer {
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

        if let Some(banner) = &self.banner {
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
                    .child(banner.clone()),
            );
        }

        if self.show_stats {
            let rec = self
                .layer
                .as_ref()
                .map(VideoLayerHandle::recovery_state)
                .unwrap_or(RecoveryState::Healthy);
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
                    "escape" => this.leave_and_quit(cx),
                    _ => return,
                }
                cx.notify();
            }))
            .child(header)
            .child(video_area)
    }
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

fn tile_letterbox_bands(
    bounds: Bounds<Pixels>,
    content: Option<(u32, u32)>,
    scale: f32,
) -> Vec<Bounds<Pixels>> {
    let Some((cw, ch)) = content.filter(|&(w, h)| w > 0 && h > 0) else {
        return vec![bounds];
    };
    let rect = LogicalRect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    };
    let fitted = fit_logical_contain(rect, (cw, ch), scale);
    let fitted_bounds = Bounds {
        origin: point(px(fitted.x), px(fitted.y)),
        size: size(px(fitted.width), px(fitted.height)),
    };
    complement_rects(bounds, &[fitted_bounds])
}

/// Computes opaque fill rectangles covering `area` minus transparent video `holes`.
fn complement_rects(area: Bounds<Pixels>, holes: &[Bounds<Pixels>]) -> Vec<Bounds<Pixels>> {
    let (ax0, ay0) = (f32::from(area.origin.x), f32::from(area.origin.y));
    let (ax1, ay1) = (
        ax0 + f32::from(area.size.width),
        ay0 + f32::from(area.size.height),
    );
    let rects: Vec<(f32, f32, f32, f32)> = holes
        .iter()
        .map(|h| {
            let (x0, y0) = (f32::from(h.origin.x), f32::from(h.origin.y));
            (
                x0.max(ax0),
                y0.max(ay0),
                (x0 + f32::from(h.size.width)).min(ax1),
                (y0 + f32::from(h.size.height)).min(ay1),
            )
        })
        .filter(|r| r.0 < r.2 && r.1 < r.3)
        .collect();
    let mut ys = vec![ay0, ay1];
    for r in &rects {
        ys.push(r.1);
        ys.push(r.3);
    }
    ys.sort_by(f32::total_cmp);
    ys.dedup();
    let mut out = Vec::new();
    for band in ys.windows(2) {
        let (y0, y1) = (band[0], band[1]);
        let mut covered: Vec<(f32, f32)> = rects
            .iter()
            .filter(|r| r.1 <= y0 && r.3 >= y1)
            .map(|r| (r.0, r.2))
            .collect();
        covered.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut x = ax0;
        for (c0, c1) in covered {
            if c0 > x {
                out.push(Bounds {
                    origin: point(px(x), px(y0)),
                    size: size(px(c0 - x), px(y1 - y0)),
                });
            }
            x = x.max(c1);
        }
        if x < ax1 {
            out.push(Bounds {
                origin: point(px(x), px(y0)),
                size: size(px(ax1 - x), px(y1 - y0)),
            });
        }
    }
    out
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

/// Starts the GPUI 0.3 application and viewer window.
pub fn run_viewer(cli: Cli, password: Option<String>, data_dir: PathBuf) -> Result<(), String> {
    let (default_state, default_hb) = crate::supervisor::default_state_paths(&data_dir);
    let state_file = cli.common.state_file.clone().or(Some(default_state));
    let hb_file = cli.common.heartbeat_file.clone().or(Some(default_hb));

    application().run(move |cx: &mut App| {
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
        let password_win = password.clone();
        let state_win = state_file.clone();
        let hb_win = hb_file.clone();
        let stay = cli.common.stay;
        let wobble = cli.common.hooks.resize_wobble;

        let handle = cx.open_window(options, move |window, cx| {
            let raw_window = HasWindowHandle::window_handle(window)
                .expect("window handle")
                .as_raw();
            let raw_display = HasDisplayHandle::display_handle(window)
                .expect("display handle")
                .as_raw();

            let layer = if cli_win.common.no_video {
                tracing::info!("audio-only safe mode: skipping GPU video layer initialization");
                None
            } else {
                let cfg = build_layer_config(&cli_win.common);
                // SAFETY: raw_window and raw_display belong to GPUI's live window.
                let opened = unsafe { VideoLayerHandle::open(raw_window, raw_display, cfg) }
                    .expect("video layer failed to open");
                if let Some(tier) = cli_win.common.hooks.force_tier {
                    opened.inject_fault(FaultInjection::ForceTier(tier));
                }
                Some(opened)
            };

            #[cfg(windows)]
            if let Some((start_s, stop_s)) = wobble
                && let RawWindowHandle::Win32(w32) = raw_window
            {
                spawn_windows_resize_wobble(w32.hwnd.get(), start_s, stop_s);
            }
            #[cfg(not(windows))]
            let _ = wobble;

            let (ev_tx, ev_rx) = mpsc::channel();
            let call_ended = Arc::new(AtomicBool::new(false));
            let call_error = Arc::new(Mutex::new(None));
            let session_hb_ms = Arc::new(std::sync::atomic::AtomicU64::new(unbiased_now_ms()));

            let mut tiles = Vec::new();
            let mut next_tile_id = 1u64;
            let mut cmd_tx_opt = None;
            let mut test_run_opt = None;
            let mut active_state = None;
            let mut muted = false;
            let mut deafened = false;

            let title = match &cli_win.mode {
                Mode::Join(join_opts) => {
                    muted = join_opts.muted;
                    deafened = join_opts.deafened;
                    let st = ActiveCallState {
                        server_url: join_opts.host.clone(),
                        channel_id: join_opts.channel.clone(),
                        user: join_opts.user.clone(),
                        muted,
                        deafened,
                        watched_streams: Vec::new(),
                        started_at_unix_s: wall_now_ms() / 1_000,
                        pid: std::process::id(),
                    };
                    if let Some(p) = &state_win {
                        st.write_atomic(p);
                    }
                    active_state = Some(st);

                    let (ctx_tx, ctx_rx) = tokio::sync::mpsc::unbounded_channel();
                    if muted {
                        let _ = ctx_tx.send(CallCommand::SetMuted(true));
                    }
                    if deafened {
                        let _ = ctx_tx.send(CallCommand::SetDeafened(true));
                    }
                    cmd_tx_opt = Some(ctx_tx);

                    let join_args =
                        to_call_core_join(join_opts, &cli_win.common).expect("validated join args");
                    let pw = password_win.clone().unwrap_or_default();
                    let layer_builder = layer.clone();
                    let ev_tx_cb = ev_tx.clone();
                    let ended_cb = call_ended.clone();
                    let err_cb = call_error.clone();
                    let hb_cb = session_hb_ms.clone();

                    std::thread::Builder::new()
                        .name("pylon-call-core".into())
                        .spawn(move || {
                            let rt = tokio::runtime::Builder::new_multi_thread()
                                .worker_threads(2)
                                .enable_all()
                                .build()
                                .expect("tokio runtime");
                            let hooks = CallHooks {
                                video_output: layer_builder.map(|lb| {
                                    Box::new(move |_probe: &_, _adapter: &_| {
                                        let lb_fb = lb.clone();
                                        Ok(CustomVideoOutput {
                                            output: Box::new(lb.make_output()),
                                            device: lb.gpu_device(),
                                            layout: lb.surface_layout(),
                                            on_feedback: Some(Box::new(move |fb| {
                                                lb_fb.set_feedback(fb);
                                            })),
                                        })
                                    })
                                        as pylon_call_core::VideoOutputBuilder
                                }),
                                commands: Some(ctx_rx),
                                events: Some(Arc::new(move |event| {
                                    if matches!(event, CallEvent::SessionHeartbeat) {
                                        hb_cb.store(unbiased_now_ms(), Ordering::Release);
                                    }
                                    let _ = ev_tx_cb.send(event);
                                })),
                                quiet_stdout: true,
                            };
                            if let Err(err) =
                                rt.block_on(pylon_call_core::join_with_hooks(join_args, pw, hooks))
                            {
                                tracing::error!(%err, "call session ended with error");
                                *err_cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
                            }
                            ended_cb.store(true, Ordering::Release);
                        })
                        .expect("spawn call thread");
                    format!("Joining #{}…", join_opts.channel)
                }
                Mode::TestSource(ts_opts) => {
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
                                clip: ts_opts.clip.as_deref(),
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

            cx.new(|_| ViewerView {
                cli: cli_win.clone(),
                raw_window,
                raw_display,
                layer,
                bridge: SharedBridge {
                    events_rx: ev_rx,
                    cmd_tx: cmd_tx_opt,
                    test_run: test_run_opt,
                    call_ended,
                    call_error,
                    session_hb_ms,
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
                banner: cli_win.common.banner.clone(),
                recovery: RecoveryController::new(),
                recovery_in_progress: false,
                recoveries_completed: 0,
                area_bounds: Rc::new(RefCell::new(None)),
                hole_bounds: Rc::new(RefCell::new(BTreeMap::new())),
                started: Instant::now(),
                frame_no: 0,
                render_times_us: Vec::with_capacity(4096),
                last_hb_write: Instant::now() - Duration::from_secs(2),
                last_stats_write: Instant::now(),
                fault_device_fired: false,
                fault_lock_fired: false,
                fault_dmabuf_fired: false,
                fault_panic_fired: false,
                fault_block_fired: false,
                state_file: state_win,
                hb_file: hb_win,
                active_state,
            })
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
                    view.leave_and_quit(cx);
                });
            })
            .detach();
        } else {
            handle.detach_and_log_err(cx);
        }
    });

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
    use super::*;

    #[test]
    fn complement_rects_punches_single_hole_into_four_bands() {
        let area = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1000.0), px(600.0)),
        };
        let hole = Bounds {
            origin: point(px(100.0), px(50.0)),
            size: size(px(800.0), px(500.0)),
        };
        let rects = complement_rects(area, &[hole]);
        assert_eq!(rects.len(), 4);
        let total_area: f32 = rects
            .iter()
            .map(|r| f32::from(r.size.width) * f32::from(r.size.height))
            .sum();
        assert!((total_area - (1000.0 * 600.0 - 800.0 * 500.0)).abs() < 1e-3);
    }

    #[test]
    fn tile_letterbox_bands_fill_full_tile_until_first_frame_and_margins_after() {
        let tile = Bounds {
            origin: point(px(10.0), px(54.0)),
            size: size(px(1260.0), px(656.0)),
        };
        // No frame yet -> entire tile is opaque black.
        assert_eq!(tile_letterbox_bands(tile, None, 1.0), vec![tile]);

        // 16:9 video in wider tile -> left and right pillarbox bands only.
        let bands = tile_letterbox_bands(tile, Some((1920, 1080)), 1.0);
        assert_eq!(bands.len(), 2);
        let band_area: f32 = bands
            .iter()
            .map(|b| f32::from(b.size.width) * f32::from(b.size.height))
            .sum();
        let expected_video_w = (656.0_f64 * 16.0 / 9.0).round() as f32;
        assert!((band_area - (1260.0 - expected_video_w) * 656.0).abs() < 1.0);

        // 16:9 video in taller tile -> top and bottom letterbox bands only.
        let tall = Bounds {
            origin: point(px(10.0), px(54.0)),
            size: size(px(640.0), px(720.0)),
        };
        let tall_bands = tile_letterbox_bands(tall, Some((1920, 1080)), 1.0);
        assert_eq!(tall_bands.len(), 2);
        let tall_area: f32 = tall_bands
            .iter()
            .map(|b| f32::from(b.size.width) * f32::from(b.size.height))
            .sum();
        assert!((tall_area - 640.0 * (720.0 - 360.0)).abs() < 1.0);

        // Exact 16:9 tile -> zero letterbox bands.
        let exact = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(720.0)),
        };
        assert!(tile_letterbox_bands(exact, Some((1920, 1080)), 1.0).is_empty());
    }
}
