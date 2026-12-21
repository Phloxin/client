// Linux Wayland direct-buffer video layer (guest mode on GPUI's wl_display).
//
// Each video tile owns a desynchronized wl_subsurface placed below GPUI's wl_surface with an empty
// input region and a wp_viewport. Hardware VA-API surfaces are imported once per BufferKey via
// non-immediate zwp_linux_buffer_params_v1::create() after verifying the compositor's advertised
// format/modifier table; CPU-backed NV12 surfaces (such as software decode on nvidia-vaapi-driver
// or minimal compositors) convert directly into double-buffered wl_shm XRGB8888 memfd pools.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::CString,
    fs,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_media::{
    SinkId,
    video::{
        decode::{DecodeAdapter, DecodedFrame, GpuDevice, SurfaceHandle, SurfaceLayout},
        present::{DisplaySample, PresentationFeedback, PresentationFlags, PresentedFrame},
    },
};
use pylon_video_output::{BufferKey, Rect};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::WlCompositor,
        wl_region::WlRegion,
        wl_registry::WlRegistry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    color_representation::v1::client::{
        wp_color_representation_manager_v1::{self, WpColorRepresentationManagerV1},
        wp_color_representation_surface_v1::{
            Coefficients as WpCoefficients, Range as WpRange, WpColorRepresentationSurfaceV1,
        },
    },
    linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
        zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
    },
    presentation_time::client::{
        wp_presentation::{self, WpPresentation},
        wp_presentation_feedback::{self, WpPresentationFeedback},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

use crate::{
    FaultInjection, PlatformLayer, PresentTier, TileId, TilePlacement, VideoLayerConfig,
    VideoLayerError, VideoLayerStats,
    color::{ColorMatrix, ColorRange, ResolvedColor, nv12_to_xrgb8888, resolve_color},
    layout::{PhysicalRect, clamp_source_crop, fit_picture, snap_logical_with_underlap},
    stats::AtomicStats,
};

const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

enum Msg {
    Frame {
        frame: Box<PresentedFrame>,
        handout: Instant,
    },
    SinkRemoved(SinkId),
    InjectFault(FaultInjection),
    Shutdown,
}

struct TileSurface {
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    color_surface: Option<WpColorRepresentationSurfaceV1>,
    color_applied: Option<ResolvedColor>,
    placement: Option<TilePlacement>,
    applied_dst: Option<PhysicalRect>,
    last_visible: Option<Rect>,
    attached: bool,
    using_shm: bool,
    shm_slots: Vec<ShmSlot>,
}

struct ShmSlot {
    _pool: WlShmPool,
    buffer: WlBuffer,
    ptr: *mut u8,
    len: usize,
    width: u32,
    height: u32,
    busy: bool,
}

// SAFETY: ShmSlot owns its mmap region and is accessed solely under the tile mutex / video thread.
unsafe impl Send for ShmSlot {}

impl Drop for ShmSlot {
    fn drop(&mut self) {
        self.buffer.destroy();
        if !self.ptr.is_null() && self.len > 0 {
            // SAFETY: ptr/len came from libc::mmap in create_shm_slot.
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }
}

struct Shared {
    compositor: WlCompositor,
    subcompositor: WlSubcompositor,
    viewporter: WpViewporter,
    color_mgr: Option<WpColorRepresentationManagerV1>,
    parent: WlSurface,
    qh: QueueHandle<WaylandState>,
    conn: Connection,
    underlap_logical: i32,
    client_inset: (f32, f32),
    tiles: BTreeMap<TileId, TileSurface>,
    sink_to_tile: HashMap<SinkId, TileId>,
    tile_to_sink: HashMap<TileId, SinkId>,
}

// SAFETY: Wayland proxies are thread-safe to marshal under our mutex; the event queue is driven
// exclusively by the dedicated `pylon-video-wayland` thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn ensure_tile(&mut self, tile: TileId) -> &mut TileSurface {
        if !self.tiles.contains_key(&tile) {
            let surface = self.compositor.create_surface(&self.qh, ());
            let subsurface =
                self.subcompositor
                    .get_subsurface(&surface, &self.parent, &self.qh, ());
            subsurface.place_below(&self.parent);
            subsurface.set_desync();
            let empty: WlRegion = self.compositor.create_region(&self.qh, ());
            surface.set_input_region(Some(&empty));
            empty.destroy();
            let viewport = self.viewporter.get_viewport(&surface, &self.qh, ());
            self.tiles.insert(
                tile,
                TileSurface {
                    surface,
                    subsurface,
                    viewport,
                    color_surface: None,
                    color_applied: None,
                    placement: None,
                    applied_dst: None,
                    last_visible: None,
                    attached: false,
                    using_shm: false,
                    shm_slots: Vec::new(),
                },
            );
            let _ = self.conn.flush();
        }
        self.tiles.get_mut(&tile).expect("tile just inserted")
    }

    fn restack_tiles(&self) {
        let mut ordered: Vec<(i32, TileId)> = self
            .tiles
            .iter()
            .map(|(&id, t)| (t.placement.map_or(0, |p| p.z_order), id))
            .collect();
        ordered.sort();
        // Place the lowest z-order tile below parent, then stack higher tiles above it while
        // keeping every video subsurface below GPUI's parent surface.
        let mut prev: Option<&WlSurface> = None;
        for (_, id) in ordered {
            let Some(t) = self.tiles.get(&id) else {
                continue;
            };
            t.subsurface.place_below(&self.parent);
            if let Some(below) = prev {
                t.subsurface.place_above(below);
            }
            prev = Some(&t.surface);
        }
    }

    fn apply_tile_geometry(&mut self, tile: TileId) {
        let inset = self.client_inset;
        let underlap = self.underlap_logical;
        let Some(t) = self.tiles.get_mut(&tile) else {
            return;
        };
        let Some(p) = t.placement else {
            return;
        };
        if !p.visible || p.rect.width <= 0.0 || p.rect.height <= 0.0 {
            if t.attached {
                t.surface.attach(None, 0, 0);
                t.surface.commit();
                t.attached = false;
            }
            t.applied_dst = None;
            return;
        }
        let container = snap_logical_with_underlap(p.rect, p.scale, inset.0, inset.1, 0);
        let fitted = if let Some(vis) = t.last_visible {
            fit_picture(container, vis, p.fit).0
        } else {
            container
        };
        let dst = PhysicalRect {
            x: fitted.x - underlap,
            y: fitted.y - underlap,
            width: fitted.width + 2 * underlap,
            height: fitted.height + 2 * underlap,
        };
        if dst.width <= 0 || dst.height <= 0 {
            return;
        }
        let prev = t.applied_dst;
        let moved = prev.is_none_or(|o| o.x != dst.x || o.y != dst.y);
        let resized = prev.is_none_or(|o| o.width != dst.width || o.height != dst.height);
        if moved {
            t.subsurface.set_position(dst.x, dst.y);
        }
        if resized {
            t.viewport.set_destination(dst.width, dst.height);
            if t.attached {
                t.surface.commit();
            }
        }
        t.applied_dst = Some(dst);
    }

    fn destroy_tile(&mut self, tile: TileId) {
        if let Some(sink) = self.tile_to_sink.remove(&tile)
            && self.sink_to_tile.get(&sink) == Some(&tile)
        {
            self.sink_to_tile.remove(&sink);
        }
        if let Some(mut t) = self.tiles.remove(&tile) {
            t.surface.attach(None, 0, 0);
            t.surface.commit();
            if let Some(cs) = t.color_surface.take() {
                cs.destroy();
            }
            t.viewport.destroy();
            t.subsurface.destroy();
            t.surface.destroy();
            t.shm_slots.clear();
            let _ = self.conn.flush();
        }
    }
}

#[derive(Clone, Debug)]
struct FeedbackMeta {
    sink: SinkId,
    frame: u64,
    handout: Instant,
    zero_copy: bool,
}

struct WaylandState {
    stats: Arc<AtomicStats>,
    feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    formats: HashSet<(u32, u64)>,
    format_table: Vec<(u32, u64)>,
    main_device: Option<u64>,
    supported_color_repr: HashSet<(u32, u32)>,
    clock_id: Option<u32>,
    dmabuf_buffers: HashMap<BufferKey, WlBuffer>,
    sink_pool_gen: HashMap<SinkId, u64>,
    retired_buffers: HashSet<BufferKey>,
    buffer_id_to_key: HashMap<u32, BufferKey>,
    shm_buffer_ids: HashMap<u32, (TileId, usize)>,
    shared: Option<Arc<Mutex<Shared>>>,
    held_by_buffer: HashMap<BufferKey, PresentedFrame>,
    created_buffer: Option<Result<WlBuffer, ()>>,
}

impl WaylandState {
    fn new(
        stats: Arc<AtomicStats>,
        feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    ) -> Self {
        Self {
            stats,
            feedback,
            formats: HashSet::new(),
            format_table: Vec::new(),
            main_device: None,
            supported_color_repr: HashSet::new(),
            clock_id: None,
            dmabuf_buffers: HashMap::new(),
            sink_pool_gen: HashMap::new(),
            retired_buffers: HashSet::new(),
            buffer_id_to_key: HashMap::new(),
            shm_buffer_ids: HashMap::new(),
            shared: None,
            held_by_buffer: HashMap::new(),
            created_buffer: None,
        }
    }

    fn supports_color_repr(&self, color: ResolvedColor) -> Option<(WpCoefficients, WpRange)> {
        let coeffs = match color.matrix {
            ColorMatrix::Bt709 => WpCoefficients::Bt709,
            ColorMatrix::Bt601 => WpCoefficients::Bt601,
        };
        let range = match color.range {
            ColorRange::Limited => WpRange::Limited,
            ColorRange::Full => WpRange::Full,
        };
        if self
            .supported_color_repr
            .contains(&(u32::from(coeffs), u32::from(range)))
        {
            Some((coeffs, range))
        } else {
            None
        }
    }

    fn retire_generation(&mut self, old_gen: u64) {
        let stale: Vec<BufferKey> =
            keys_for_generation(self.dmabuf_buffers.keys().copied(), old_gen);
        for key in stale {
            if self.held_by_buffer.contains_key(&key) {
                self.retired_buffers.insert(key);
            } else if let Some(buf) = self.dmabuf_buffers.remove(&key) {
                self.buffer_id_to_key.remove(&buf.id().protocol_id());
                buf.destroy();
            }
        }
    }

    fn note_sink_generation(&mut self, sink: SinkId, pool_generation: u64) {
        if let Some(old_gen) = self.sink_pool_gen.insert(sink, pool_generation)
            && old_gen != pool_generation
        {
            self.retire_generation(old_gen);
        }
    }

    fn retire_sink(&mut self, sink: SinkId) {
        if let Some(old_gen) = self.sink_pool_gen.remove(&sink) {
            self.retire_generation(old_gen);
        }
    }
}

pub(crate) struct WaylandVideoLayer {
    shared: Arc<Mutex<Shared>>,
    stats: Arc<AtomicStats>,
    feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    recovery_reason: Arc<Mutex<Option<String>>>,
    gpu_device: Option<GpuDevice>,
    adapter: DecodeAdapter,
    layout: SurfaceLayout,
    tx: Sender<Msg>,
    wake: Arc<OwnedFd>,
    shutdown_called: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WaylandVideoLayer {
    pub(crate) unsafe fn open(
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        config: VideoLayerConfig,
    ) -> Result<Arc<Self>, VideoLayerError> {
        let (wl_surface_ptr, wl_display_ptr) = match (window_handle, display_handle) {
            (RawWindowHandle::Wayland(w), RawDisplayHandle::Wayland(d)) => {
                (w.surface.as_ptr(), d.display.as_ptr())
            }
            _ => {
                return Err(VideoLayerError::UnsupportedPlatform(
                    "Wayland session required; X11 video layer is not yet supported".into(),
                ));
            }
        };

        let stats = Arc::new(AtomicStats::default());
        let feedback = Arc::new(Mutex::new(None));
        let recovery_reason = Arc::new(Mutex::new(None));

        // SAFETY: `wl_display_ptr` is GPUI's live wl_display on this process.
        let backend = unsafe { Backend::from_foreign_display(wl_display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue): (_, EventQueue<WaylandState>) = registry_queue_init(&conn)
            .map_err(|e| VideoLayerError::InitFailed(format!("wayland registry: {e}")))?;
        let qh = queue.handle();
        let mut state = WaylandState::new(stats.clone(), feedback.clone());

        let compositor: WlCompositor = globals
            .bind(&qh, 4..=6, ())
            .map_err(|e| VideoLayerError::InitFailed(format!("wl_compositor: {e}")))?;
        let subcompositor: WlSubcompositor = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| VideoLayerError::InitFailed(format!("wl_subcompositor: {e}")))?;
        let viewporter: WpViewporter = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| VideoLayerError::InitFailed(format!("wp_viewporter: {e}")))?;
        let shm: WlShm = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| VideoLayerError::InitFailed(format!("wl_shm: {e}")))?;

        let dmabuf: Option<ZwpLinuxDmabufV1> = globals
            .bind(&qh, 4..=4, ())
            .or_else(|_| globals.bind(&qh, 3..=3, ()))
            .ok();
        let dmabuf_feedback: Option<ZwpLinuxDmabufFeedbackV1> = dmabuf
            .as_ref()
            .filter(|d| d.version() >= 4)
            .map(|d| d.get_default_feedback(&qh, ()));
        let presentation: Option<WpPresentation> = globals.bind(&qh, 1..=1, ()).ok();
        let color_mgr: Option<WpColorRepresentationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

        queue
            .roundtrip(&mut state)
            .map_err(|e| VideoLayerError::InitFailed(format!("wayland roundtrip: {e}")))?;
        if dmabuf_feedback.is_some() {
            // One more roundtrip ensures FormatTable + TrancheFormats + Done have arrived.
            let _ = queue.roundtrip(&mut state);
        }
        if let Some(fb) = dmabuf_feedback {
            fb.destroy();
        }

        let adapter = match config.adapter_override {
            Some(explicit) => explicit,
            None => state
                .main_device
                .and_then(resolve_render_node_from_dev_t)
                .map(DecodeAdapter::Named)
                .unwrap_or(DecodeAdapter::System),
        };

        let has_nv12_dmabuf =
            dmabuf.is_some() && state.formats.iter().any(|&(fmt, _)| fmt == DRM_FORMAT_NV12);

        let (gpu_device, layout, initial_tier) = if config.force_software || !has_nv12_dmabuf {
            (
                Some(GpuDevice::software_only()),
                SurfaceLayout::Linear,
                PresentTier::WaylandShm,
            )
        } else {
            match GpuDevice::open_native(config.preferred_layout, &adapter) {
                Ok(dev) => {
                    let tier = if dev.is_cpu_only() {
                        PresentTier::WaylandShm
                    } else {
                        PresentTier::WaylandDmaBuf
                    };
                    let eff_layout = dev.layout();
                    (Some(dev), eff_layout, tier)
                }
                Err(err) => {
                    tracing::warn!(%adapter, ?err, "VA-API open failed; falling back to software decode -> wl_shm");
                    stats.set_last_error(format!("{err:?}"));
                    (
                        Some(GpuDevice::software_only()),
                        SurfaceLayout::Linear,
                        PresentTier::WaylandShm,
                    )
                }
            }
        };

        stats.set_tier(initial_tier);
        stats.set_adapter(format!("{adapter}"));

        // SAFETY: `wl_surface_ptr` is GPUI's live wl_surface on this display.
        let parent_id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), wl_surface_ptr.cast()) }
                .map_err(|e| VideoLayerError::InitFailed(format!("parent wl_surface id: {e}")))?;
        let parent = WlSurface::from_id(&conn, parent_id)
            .map_err(|e| VideoLayerError::InitFailed(format!("parent wl_surface proxy: {e}")))?;

        let shared = Arc::new(Mutex::new(Shared {
            compositor,
            subcompositor,
            viewporter,
            color_mgr,
            parent,
            qh: qh.clone(),
            conn: conn.clone(),
            underlap_logical: config.underlap_logical,
            client_inset: (0.0, 0.0),
            tiles: BTreeMap::new(),
            sink_to_tile: HashMap::new(),
            tile_to_sink: HashMap::new(),
        }));
        state.shared = Some(shared.clone());

        let (tx, rx) = mpsc::channel();
        let wake = Arc::new(make_eventfd()?);
        let thread_shared = shared.clone();
        let thread_stats = stats.clone();
        let thread_recovery = recovery_reason.clone();
        let thread_wake = wake.clone();
        let thread_dev = gpu_device.clone();

        let thread = std::thread::Builder::new()
            .name("pylon-video-wayland".into())
            .spawn(move || {
                let loop_stats = thread_stats.clone();
                let loop_recovery = thread_recovery.clone();
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    run_wayland_loop(
                        conn,
                        queue,
                        state,
                        thread_shared,
                        dmabuf,
                        shm,
                        presentation,
                        qh,
                        rx,
                        thread_wake,
                        loop_stats,
                        loop_recovery,
                        thread_dev,
                    );
                }));
                if res.is_err() {
                    tracing::error!("pylon-video-wayland thread panicked");
                    stats_on_panic(
                        &thread_stats,
                        &thread_recovery,
                        "wayland video thread panicked",
                    );
                }
            })
            .map_err(|e| VideoLayerError::InitFailed(format!("spawn wayland thread: {e}")))?;

        Ok(Arc::new(Self {
            shared,
            stats,
            feedback,
            recovery_reason,
            gpu_device,
            adapter,
            layout,
            tx,
            wake,
            shutdown_called: AtomicBool::new(false),
            thread: Mutex::new(Some(thread)),
        }))
    }
}

fn stats_on_panic(stats: &AtomicStats, recovery: &Mutex<Option<String>>, reason: &str) {
    stats.panicked.store(true, Ordering::Release);
    stats.set_last_error(reason);
    let mut guard = recovery.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(reason.to_string());
    }
}

impl PlatformLayer for WaylandVideoLayer {
    fn bind_sink(&self, tile: TileId, sink: SinkId) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.ensure_tile(tile);
        if let Some(old_sink) = s.tile_to_sink.insert(tile, sink) {
            s.sink_to_tile.remove(&old_sink);
        }
        s.sink_to_tile.insert(sink, tile);
    }

    fn unbind_tile(&self, tile: TileId) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.destroy_tile(tile);
    }

    fn place(&self, tile: TileId, placement: TilePlacement) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let z_changed = {
            let t = s.ensure_tile(tile);
            let z_changed = t.placement.is_none_or(|p| p.z_order != placement.z_order);
            t.placement = Some(placement);
            z_changed
        };
        if z_changed {
            s.restack_tiles();
        }
        s.apply_tile_geometry(tile);
        let _ = s.conn.flush();
    }

    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)> {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = s.tiles.get(&tile)?;
        if !t.attached {
            return None;
        }
        let vis = t.last_visible?;
        if vis.width > 0 && vis.height > 0 {
            Some((vis.width, vis.height))
        } else {
            None
        }
    }

    fn set_client_inset(&self, x: f32, y: f32) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if s.client_inset == (x, y) {
            return;
        }
        s.client_inset = (x, y);
        let ids: Vec<TileId> = s.tiles.keys().copied().collect();
        for id in ids {
            s.apply_tile_geometry(id);
        }
        let _ = s.conn.flush();
    }

    fn commit_deferred(&self) {
        // Wayland commits subsurfaces directly during place(); nothing deferred.
    }

    fn set_feedback(&self, feedback: Arc<dyn PresentationFeedback>) {
        *self.feedback.lock().unwrap_or_else(|e| e.into_inner()) = Some(feedback);
    }

    fn send_frame(&self, frame: PresentedFrame, handout: Instant) {
        if self
            .tx
            .send(Msg::Frame {
                frame: Box::new(frame),
                handout,
            })
            .is_ok()
        {
            wake_eventfd(&self.wake);
        }
    }

    fn sink_removed(&self, sink: SinkId) {
        if self.tx.send(Msg::SinkRemoved(sink)).is_ok() {
            wake_eventfd(&self.wake);
        }
    }

    fn inject_fault(&self, fault: FaultInjection) {
        if let FaultInjection::SimulateDeviceStuck = fault
            && let Some(dev) = &self.gpu_device
        {
            dev.mark_stuck();
        }
        if self.tx.send(Msg::InjectFault(fault)).is_ok() {
            wake_eventfd(&self.wake);
        }
    }

    fn needs_recovery(&self) -> Option<String> {
        if let Some(reason) = self
            .recovery_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(reason);
        }
        if self.gpu_device.as_ref().is_some_and(GpuDevice::unusable) {
            return Some("GPU device stuck or unusable".into());
        }
        None
    }

    fn gpu_device(&self) -> Option<GpuDevice> {
        self.gpu_device.clone()
    }

    fn adapter(&self) -> DecodeAdapter {
        self.adapter.clone()
    }

    fn surface_layout(&self) -> SurfaceLayout {
        self.layout
    }

    fn stats(&self) -> VideoLayerStats {
        self.stats.snapshot()
    }

    fn shutdown(&self) {
        if self.shutdown_called.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(Msg::Shutdown);
        wake_eventfd(&self.wake);
        if let Some(handle) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<TileId> = s.tiles.keys().copied().collect();
        for id in ids {
            s.destroy_tile(id);
        }
    }
}

impl Drop for WaylandVideoLayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_wayland_loop(
    conn: Connection,
    mut queue: EventQueue<WaylandState>,
    mut state: WaylandState,
    shared: Arc<Mutex<Shared>>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    shm: WlShm,
    presentation: Option<WpPresentation>,
    qh: QueueHandle<WaylandState>,
    rx: Receiver<Msg>,
    wake: Arc<OwnedFd>,
    stats: Arc<AtomicStats>,
    recovery_reason: Arc<Mutex<Option<String>>>,
    gpu_device: Option<GpuDevice>,
) {
    let display_fd = conn.backend().poll_fd().as_raw_fd();
    let mut fail_next_dmabuf = false;
    let mut pending: BTreeMap<SinkId, (PresentedFrame, Instant)> = BTreeMap::new();

    loop {
        let mut shutdown = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Frame { frame, handout }) => {
                    let frame = *frame;
                    if let Some(_old) = pending.insert(frame.picture.sink, (frame, handout)) {
                        stats
                            .frames_dropped_superseded
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                Ok(Msg::SinkRemoved(sink)) => {
                    pending.remove(&sink);
                    state.retire_sink(sink);
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(&tile) = s.sink_to_tile.get(&sink)
                        && let Some(t) = s.tiles.get_mut(&tile)
                        && t.attached
                    {
                        t.surface.attach(None, 0, 0);
                        t.surface.commit();
                        t.attached = false;
                    }
                    let _ = s.conn.flush();
                }
                Ok(Msg::InjectFault(fault)) => match fault {
                    FaultInjection::FailDmaBufImport => {
                        fail_next_dmabuf = true;
                    }
                    FaultInjection::SimulateDeviceStuck => {
                        if let Some(dev) = &gpu_device {
                            dev.mark_stuck();
                        }
                        *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some("simulated VA hang / device stuck".into());
                    }
                    _ => {}
                },
                Ok(Msg::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => {
                    shutdown = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if shutdown {
            break;
        }

        while let Some((sink, (frame, handout))) = pending.pop_first() {
            present_frame(
                &conn,
                &mut queue,
                &mut state,
                &shared,
                dmabuf.as_ref(),
                &shm,
                presentation.as_ref(),
                &qh,
                sink,
                frame,
                handout,
                &stats,
                &recovery_reason,
                &mut fail_next_dmabuf,
            );
        }

        if let Err(err) = conn.flush() {
            tracing::warn!(%err, "wayland flush failed");
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(format!("wayland display disconnected: {err}"));
            break;
        }
        if let Err(err) = queue.dispatch_pending(&mut state) {
            tracing::warn!(%err, "wayland dispatch failed");
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(format!("wayland dispatch failed: {err}"));
            break;
        }

        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut fds = [
            libc::pollfd {
                fd: display_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two valid pollfds.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, 100) };
        if rc > 0 && (fds[0].revents & (libc::POLLERR | libc::POLLHUP)) != 0 {
            drop(guard);
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("wayland display hung up".into());
            break;
        }
        if rc > 0 && (fds[0].revents & libc::POLLIN) != 0 {
            if let Err(err) = guard.read() {
                tracing::warn!(%err, "wayland read failed");
            }
        } else {
            drop(guard);
        }
        if rc > 0 && (fds[1].revents & libc::POLLIN) != 0 {
            let mut val = 0u64;
            // SAFETY: reads 8 bytes from our eventfd.
            unsafe {
                libc::read(wake.as_raw_fd(), (&raw mut val).cast(), 8);
            }
        }
    }

    // Release cached buffers cleanly on shutdown.
    state.held_by_buffer.clear();
    for (_, buf) in state.dmabuf_buffers.drain() {
        buf.destroy();
    }
    let _ = conn.flush();
}

#[allow(clippy::too_many_arguments)]
fn present_frame(
    conn: &Connection,
    queue: &mut EventQueue<WaylandState>,
    state: &mut WaylandState,
    shared: &Arc<Mutex<Shared>>,
    dmabuf: Option<&ZwpLinuxDmabufV1>,
    shm: &WlShm,
    presentation: Option<&WpPresentation>,
    qh: &QueueHandle<WaylandState>,
    sink: SinkId,
    frame: PresentedFrame,
    handout: Instant,
    stats: &AtomicStats,
    recovery_reason: &Mutex<Option<String>>,
    fail_next_dmabuf: &mut bool,
) {
    let picture: &DecodedFrame = &frame.picture;
    let (coded_w, coded_h) = picture.surface.size();
    let visible = picture.visible;
    if coded_w == 0 || coded_h == 0 || visible.width == 0 || visible.height == 0 {
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // Look up tile placement first; drop cleanly if tile is unbound or hidden.
    let (tile_id, placement, inset, underlap) = {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let Some(&tile_id) = s.sink_to_tile.get(&sink) else {
            stats
                .frames_dropped_unplaced
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        let Some(t) = s.tiles.get_mut(&tile_id) else {
            stats
                .frames_dropped_unplaced
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        let prev_vis = t.last_visible;
        t.last_visible = Some(visible);
        if prev_vis != Some(visible) {
            let p_copy = t.placement;
            let _ = p_copy;
            s.apply_tile_geometry(tile_id);
        }
        let Some(t) = s.tiles.get(&tile_id) else {
            return;
        };
        let Some(placement) = t.placement else {
            stats
                .frames_dropped_unplaced
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        if !placement.visible || placement.rect.width <= 0.0 || placement.rect.height <= 0.0 {
            stats
                .frames_dropped_unplaced
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        (tile_id, placement, s.client_inset, s.underlap_logical)
    };

    let container =
        snap_logical_with_underlap(placement.rect, placement.scale, inset.0, inset.1, underlap);
    let (dst, raw_crop) = fit_picture(container, visible, placement.fit);
    if dst.width <= 0 || dst.height <= 0 {
        stats
            .frames_dropped_unplaced
            .fetch_add(1, Ordering::Relaxed);
        return;
    }
    let Some(crop) = clamp_source_crop(raw_crop, coded_w, coded_h) else {
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let color = resolve_color(picture.color, coded_h);

    // Path A: CPU-backed NV12 planes -> wl_shm XRGB8888 (Ruling 82 NVIDIA Linux & software fallback).
    if let Some(planes) = picture.surface.cpu_nv12() {
        let crop_x = (crop.x.floor() as usize).min(coded_w as usize - 1);
        let crop_y = (crop.y.floor() as usize).min(coded_h as usize - 1);
        let crop_w =
            (crop.width.round() as usize).clamp(1, (coded_w as usize).saturating_sub(crop_x));
        let crop_h =
            (crop.height.round() as usize).clamp(1, (coded_h as usize).saturating_sub(crop_y));

        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = s.tiles.get_mut(&tile_id) else {
            return;
        };
        // Destroy any YCbCr color representation object before attaching an RGB buffer so the
        // compositor never raises wp_color_representation_surface_v1::error::pixel_format.
        if let Some(cs) = t.color_surface.take() {
            cs.destroy();
            t.color_applied = None;
        }
        t.using_shm = true;

        let slot_idx = match acquire_shm_slot(
            t,
            tile_id,
            crop_w as u32,
            crop_h as u32,
            shm,
            qh,
            &mut state.shm_buffer_ids,
        ) {
            Ok(idx) => idx,
            Err(err) => {
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(err);
                return;
            }
        };
        let slot = &mut t.shm_slots[slot_idx];
        // SAFETY: `slot.ptr` points to `slot.len >= crop_w * crop_h * 4` writable bytes and is not
        // busy (`wl_buffer.release` already returned).
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(slot.ptr, crop_w * crop_h * 4) };
        nv12_to_xrgb8888(
            planes.y,
            planes.y_stride,
            planes.uv,
            planes.uv_stride,
            crop_x,
            crop_y,
            crop_w,
            crop_h,
            color,
            dst_slice,
        );
        slot.busy = true;
        let buffer = slot.buffer.clone();
        t.surface.attach(Some(&buffer), 0, 0);
        t.surface.damage_buffer(0, 0, crop_w as i32, crop_h as i32);
        t.viewport
            .set_source(0.0, 0.0, crop_w as f64, crop_h as f64);
        t.viewport.set_destination(dst.width, dst.height);
        if let Some(pres) = presentation {
            pres.feedback(
                &t.surface,
                qh,
                FeedbackMeta {
                    sink,
                    frame: frame.frame,
                    handout,
                    zero_copy: false,
                },
            );
        }
        t.surface.commit();
        t.attached = true;
        drop(s);
        let _ = conn.flush();
        stats.set_tier(PresentTier::WaylandShm);
        stats.frames_presented.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // Path B: VA-API NV12 DMA-BUF zero-copy import cached by BufferKey.
    let key = picture.surface.buffer_key();
    state.note_sink_generation(sink, key.pool_generation);

    if *fail_next_dmabuf || !state.dmabuf_buffers.contains_key(&key) {
        if *fail_next_dmabuf {
            *fail_next_dmabuf = false;
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            stats.set_last_error("injected DMA-BUF import failure");
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("injected DMA-BUF import failure".into());
            return;
        }
        let Some(dmabuf) = dmabuf else {
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("compositor lacks zwp_linux_dmabuf_v1".into());
            return;
        };
        let handle = match picture.surface.export() {
            Ok(h) => h,
            Err(err) => {
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(format!("DMA-BUF export failed: {err}"));
                return;
            }
        };
        let SurfaceHandle::DmaBuf {
            fourcc,
            modifier,
            planes,
        } = handle;

        if !dmabuf_format_supported(&state.formats, fourcc, modifier) {
            let msg = format!(
                "compositor does not advertise fourcc {fourcc:#x} with modifier {modifier:#x}"
            );
            tracing::warn!("{msg}");
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            stats.set_last_error(msg.clone());
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
            return;
        }

        let params = dmabuf.create_params(qh, ());
        for (i, plane) in planes.iter().enumerate() {
            params.add(
                plane.fd.as_fd(),
                i as u32,
                plane.offset,
                plane.stride,
                (modifier >> 32) as u32,
                modifier as u32,
            );
        }
        // Always non-immediate create() so a compositor refusal arrives as Failed instead of a
        // fatal protocol error that kills GPUI's shared wl_display.
        params.create(
            coded_w as i32,
            coded_h as i32,
            fourcc,
            zwp_linux_buffer_params_v1::Flags::empty(),
        );
        state.created_buffer = None;
        while state.created_buffer.is_none() {
            if let Err(err) = queue.blocking_dispatch(state) {
                params.destroy();
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(format!("wayland dispatch during import: {err}"));
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("wayland dispatch during import: {err}"));
                return;
            }
        }
        params.destroy();
        match state.created_buffer.take() {
            Some(Ok(buffer)) => {
                stats.wl_buffer_imports.fetch_add(1, Ordering::Relaxed);
                state
                    .buffer_id_to_key
                    .insert(buffer.id().protocol_id(), key);
                state.dmabuf_buffers.insert(key, buffer);
            }
            _ => {
                let msg = format!("compositor refused DMA-BUF import (modifier {modifier:#x})");
                tracing::warn!("{msg}");
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(msg.clone());
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                return;
            }
        }
    }

    let Some(buffer) = state.dmabuf_buffers.get(&key).cloned() else {
        return;
    };
    let color_repr = state.supports_color_repr(color);
    {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let color_mgr = s.color_mgr.clone();
        let Some(t) = s.tiles.get_mut(&tile_id) else {
            return;
        };
        t.using_shm = false;
        if let (Some(mgr), Some((coeffs, range))) = (color_mgr, color_repr)
            && t.color_applied != Some(color)
        {
            let cs = t
                .color_surface
                .get_or_insert_with(|| mgr.get_surface(&t.surface, qh, ()));
            cs.set_coefficients_and_range(coeffs, range);
            t.color_applied = Some(color);
        }
        t.surface.attach(Some(&buffer), 0, 0);
        t.surface
            .damage_buffer(0, 0, coded_w as i32, coded_h as i32);
        t.viewport
            .set_source(crop.x, crop.y, crop.width, crop.height);
        t.viewport.set_destination(dst.width, dst.height);
        if let Some(pres) = presentation {
            pres.feedback(
                &t.surface,
                qh,
                FeedbackMeta {
                    sink,
                    frame: frame.frame,
                    handout,
                    zero_copy: true,
                },
            );
        }
        t.surface.commit();
        t.attached = true;
    }
    let _ = conn.flush();
    state.held_by_buffer.insert(key, frame);
    stats.set_tier(PresentTier::WaylandDmaBuf);
    stats.frames_presented.fetch_add(1, Ordering::Relaxed);
}

fn acquire_shm_slot(
    tile: &mut TileSurface,
    tile_id: TileId,
    width: u32,
    height: u32,
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
    shm_map: &mut HashMap<u32, (TileId, usize)>,
) -> Result<usize, String> {
    if let Some(idx) = tile
        .shm_slots
        .iter()
        .position(|s| !s.busy && s.width == width && s.height == height)
    {
        return Ok(idx);
    }
    // Reclaim any non-busy slot of a different size before creating a new one (double-buffered).
    if tile.shm_slots.len() >= 2
        && let Some(idx) = tile.shm_slots.iter().position(|s| !s.busy)
    {
        let old_id = tile.shm_slots[idx].buffer.id().protocol_id();
        shm_map.remove(&old_id);
        tile.shm_slots[idx] = create_shm_slot(width, height, shm, qh)?;
        shm_map.insert(
            tile.shm_slots[idx].buffer.id().protocol_id(),
            (tile_id, idx),
        );
        return Ok(idx);
    }
    if tile.shm_slots.len() < 3 {
        let idx = tile.shm_slots.len();
        let slot = create_shm_slot(width, height, shm, qh)?;
        shm_map.insert(slot.buffer.id().protocol_id(), (tile_id, idx));
        tile.shm_slots.push(slot);
        return Ok(idx);
    }
    Err("all wl_shm buffers are still busy".into())
}

fn create_shm_slot(
    width: u32,
    height: u32,
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
) -> Result<ShmSlot, String> {
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "wl_shm stride overflow".to_string())?;
    let len = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "wl_shm size overflow".to_string())?;
    let name = CString::new("pylon-video-shm").expect("valid cstr");
    // SAFETY: memfd_create + ftruncate + mmap on our freshly created fd.
    let (fd, ptr) = unsafe {
        let raw_fd = libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC);
        if raw_fd < 0 {
            return Err(format!("memfd_create: {}", std::io::Error::last_os_error()));
        }
        let fd = OwnedFd::from_raw_fd(raw_fd);
        if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) != 0 {
            return Err(format!("ftruncate: {}", std::io::Error::last_os_error()));
        }
        let ptr = libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        );
        if ptr == libc::MAP_FAILED {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()));
        }
        (fd, ptr.cast::<u8>())
    };
    let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride as i32,
        wl_shm::Format::Xrgb8888,
        qh,
        (),
    );
    Ok(ShmSlot {
        _pool: pool,
        buffer,
        ptr,
        len,
        width,
        height,
        busy: false,
    })
}

fn make_eventfd() -> Result<OwnedFd, VideoLayerError> {
    // SAFETY: plain eventfd syscall; fd is owned immediately.
    unsafe {
        let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
        if fd < 0 {
            return Err(VideoLayerError::InitFailed(format!(
                "eventfd: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

fn wake_eventfd(fd: &OwnedFd) {
    let one: u64 = 1;
    // SAFETY: writes 8 bytes to our eventfd.
    unsafe {
        let _ = libc::write(fd.as_raw_fd(), (&raw const one).cast(), 8);
    }
}

pub(crate) fn keys_for_generation(
    keys: impl IntoIterator<Item = BufferKey>,
    old_gen: u64,
) -> Vec<BufferKey> {
    keys.into_iter()
        .filter(|k| k.pool_generation == old_gen)
        .collect()
}

/// Checks whether `(fourcc, modifier)` is advertised in the compositor's format/modifier table.
pub(crate) fn dmabuf_format_supported(
    formats: &HashSet<(u32, u64)>,
    fourcc: u32,
    modifier: u64,
) -> bool {
    formats.contains(&(fourcc, modifier)) || formats.contains(&(fourcc, DRM_FORMAT_MOD_INVALID))
}

/// Parses a `zwp_linux_dmabuf_feedback_v1` format table (16 bytes per entry: `u32 format`,
/// `u32 padding`, `u64 modifier`).
pub(crate) fn parse_dmabuf_format_table(bytes: &[u8]) -> Vec<(u32, u64)> {
    bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|chunk| {
            let format = u32::from_ne_bytes(chunk[0..4].try_into().unwrap());
            let modifier = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
            (format, modifier)
        })
        .collect()
}

/// Resolves a DRM `dev_t` from `zwp_linux_dmabuf_feedback_v1::main_device` into a `/dev/dri/renderD*`
/// path by inspecting `/sys/dev/char/<major>:<minor>/device/drm/`.
pub(crate) fn resolve_render_node_from_dev_t(dev: u64) -> Option<String> {
    let major = libc::major(dev);
    let minor = libc::minor(dev);
    let sys_drm = Path::new("/sys/dev/char")
        .join(format!("{major}:{minor}"))
        .join("device")
        .join("drm");
    if let Some(node) = find_render_node_in_dir(&sys_drm) {
        return Some(node);
    }
    if minor >= 128 {
        let direct = format!("/dev/dri/renderD{minor}");
        if Path::new(&direct).exists() {
            return Some(direct);
        }
    }
    None
}

pub(crate) fn find_render_node_in_dir(dir: &Path) -> Option<String> {
    let mut entries: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("renderD"))
        .collect();
    entries.sort();
    entries.into_iter().next().map(|n| format!("/dev/dri/{n}"))
}

fn instant_from_mono_ns(tv_sec: u64, tv_nsec: u32) -> Instant {
    let now = Instant::now();
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes to local timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) } != 0 {
        return now;
    }
    let now_ns = (ts.tv_sec as i128) * 1_000_000_000 + (ts.tv_nsec as i128);
    let target_ns = (tv_sec as i128) * 1_000_000_000 + (tv_nsec as i128);
    let delta = target_ns - now_ns;
    if delta >= 0 {
        now.checked_add(Duration::from_nanos(delta.min(u64::MAX as i128) as u64))
            .unwrap_or(now)
    } else {
        now.checked_sub(Duration::from_nanos((-delta).min(u64::MAX as i128) as u64))
            .unwrap_or(now)
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for WaylandState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for WaylandState {
            fn event(
                _: &mut Self,
                _: &$t,
                _: <$t as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {}
        }
    )*};
}
no_events!(
    WlCompositor,
    WlSubcompositor,
    WlSubsurface,
    WlRegion,
    WlShm,
    WlShmPool,
    WpViewporter,
    WpViewport,
    WlSurface,
    WpColorRepresentationSurfaceV1
);

impl Dispatch<WpColorRepresentationManagerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &WpColorRepresentationManagerV1,
        event: wp_color_representation_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_color_representation_manager_v1::Event::SupportedCoefficientsAndRanges {
            coefficients,
            range,
        } = event
        {
            let c = match coefficients {
                WEnum::Value(v) => u32::from(v),
                WEnum::Unknown(u) => u,
            };
            let r = match range {
                WEnum::Value(v) => u32::from(v),
                WEnum::Unknown(u) => u,
            };
            state.supported_color_repr.insert((c, r));
        }
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                state
                    .formats
                    .insert((format, ((modifier_hi as u64) << 32) | (modifier_lo as u64)));
            }
            zwp_linux_dmabuf_v1::Event::Format { format } => {
                state.formats.insert((format, DRM_FORMAT_MOD_INVALID));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                if device.len() >= 8 {
                    state.main_device = Some(u64::from_ne_bytes(device[..8].try_into().unwrap()));
                } else if device.len() == 4 {
                    state.main_device =
                        Some(u32::from_ne_bytes(device[..4].try_into().unwrap()) as u64);
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                let len = size as usize;
                if len > 0 {
                    // SAFETY: read-only mmap of the compositor's format table fd.
                    let ptr = unsafe {
                        libc::mmap(
                            ptr::null_mut(),
                            len,
                            libc::PROT_READ,
                            libc::MAP_PRIVATE,
                            fd.as_raw_fd(),
                            0,
                        )
                    };
                    if ptr != libc::MAP_FAILED {
                        // SAFETY: mapped region is `len` readable bytes.
                        let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
                        state.format_table = parse_dmabuf_format_table(slice);
                        // SAFETY: matching munmap.
                        unsafe {
                            libc::munmap(ptr, len);
                        }
                    }
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                for &chunk in indices.as_chunks::<2>().0 {
                    let idx = u16::from_ne_bytes(chunk) as usize;
                    if let Some(&pair) = state.format_table.get(idx) {
                        state.formats.insert(pair);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                state.created_buffer = Some(Ok(buffer));
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                state.created_buffer = Some(Err(()));
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WaylandState, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<WlBuffer, ()> for WaylandState {
    fn event(
        state: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_buffer::Event::Release = event else {
            return;
        };
        state
            .stats
            .wl_buffer_releases
            .fetch_add(1, Ordering::Relaxed);
        let id = buffer.id().protocol_id();
        if let Some(&key) = state.buffer_id_to_key.get(&id) {
            state.held_by_buffer.remove(&key);
            if state.retired_buffers.remove(&key)
                && let Some(buf) = state.dmabuf_buffers.remove(&key)
            {
                state.buffer_id_to_key.remove(&id);
                buf.destroy();
            }
            return;
        }
        if let Some(&(tile_id, slot_idx)) = state.shm_buffer_ids.get(&id)
            && let Some(shared) = &state.shared
        {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = s.tiles.get_mut(&tile_id)
                && let Some(slot) = t.shm_slots.get_mut(slot_idx)
            {
                slot.busy = false;
            }
        }
    }
}

impl Dispatch<WpPresentation, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, FeedbackMeta> for WaylandState {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        meta: &FeedbackMeta,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let fb = state
            .feedback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(fb) = fb else {
            return;
        };
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                flags,
                ..
            } => {
                let tv_sec = ((tv_sec_hi as u64) << 32) | (tv_sec_lo as u64);
                let presented = if state.clock_id == Some(libc::CLOCK_MONOTONIC as u32) {
                    instant_from_mono_ns(tv_sec, tv_nsec)
                } else {
                    Instant::now()
                };
                let kind_bits = match flags {
                    WEnum::Value(k) => k.bits(),
                    WEnum::Unknown(u) => u,
                };
                let pres_flags = PresentationFlags {
                    vsync: (kind_bits & wp_presentation_feedback::Kind::Vsync.bits()) != 0,
                    hw_clock: (kind_bits & wp_presentation_feedback::Kind::HwClock.bits()) != 0,
                    zero_copy: meta.zero_copy
                        || (kind_bits & wp_presentation_feedback::Kind::ZeroCopy.bits()) != 0,
                };
                fb.report(DisplaySample {
                    sink: meta.sink,
                    frame: meta.frame,
                    handout: meta.handout,
                    presented,
                    refresh_period: (refresh > 0).then(|| Duration::from_nanos(refresh as u64)),
                    discarded: false,
                    flags: pres_flags,
                });
            }
            wp_presentation_feedback::Event::Discarded => {
                fb.report(DisplaySample {
                    sink: meta.sink,
                    frame: meta.frame,
                    handout: meta.handout,
                    presented: Instant::now(),
                    refresh_period: None,
                    discarded: true,
                    flags: PresentationFlags::default(),
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_format_table_parser_decodes_sixteen_byte_entries() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&DRM_FORMAT_NV12.to_ne_bytes());
        raw.extend_from_slice(&0u32.to_ne_bytes());
        raw.extend_from_slice(&0x0200_0000_0000_0001u64.to_ne_bytes());
        raw.extend_from_slice(&DRM_FORMAT_NV12.to_ne_bytes());
        raw.extend_from_slice(&0u32.to_ne_bytes());
        raw.extend_from_slice(&0u64.to_ne_bytes());

        let table = parse_dmabuf_format_table(&raw);
        assert_eq!(
            table,
            vec![
                (DRM_FORMAT_NV12, 0x0200_0000_0000_0001),
                (DRM_FORMAT_NV12, 0)
            ]
        );
        let set: HashSet<_> = table.into_iter().collect();
        assert!(dmabuf_format_supported(&set, DRM_FORMAT_NV12, 0));
        assert!(!dmabuf_format_supported(&set, DRM_FORMAT_NV12, 999));
    }

    #[test]
    fn multi_sink_same_size_generations_do_not_evict_each_other() {
        let k1 = BufferKey {
            pool_generation: 1,
            surface_id: 0,
            coded_width: 1280,
            coded_height: 720,
        };
        let k2 = BufferKey {
            pool_generation: 2,
            surface_id: 0,
            coded_width: 1280,
            coded_height: 720,
        };
        let k3 = BufferKey {
            pool_generation: 3,
            surface_id: 1,
            coded_width: 1280,
            coded_height: 720,
        };
        // Only the explicitly retired old generation is returned; sibling sinks stay cached.
        assert_eq!(keys_for_generation([k1, k2, k3], 1), vec![k1]);
        assert!(keys_for_generation([k2, k3], 1).is_empty());
    }

    #[test]
    fn find_render_node_in_dir_picks_lowest_render_node() {
        let dir = std::env::temp_dir().join(format!("pylon-vl-drm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("card0")).unwrap();
        fs::create_dir_all(dir.join("renderD129")).unwrap();
        fs::create_dir_all(dir.join("renderD128")).unwrap();

        assert_eq!(
            find_render_node_in_dir(&dir).as_deref(),
            Some("/dev/dri/renderD128")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
