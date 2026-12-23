// Linux Wayland direct-buffer video layer (guest mode on GPUI's wl_display).
//
// Each video tile owns a desynchronized wl_subsurface placed below GPUI's wl_surface with an empty
// input region and a wp_viewport. Hardware VA-API surfaces are imported once and kept by BufferKey via
// non-immediate zwp_linux_buffer_params_v1::create() after verifying the compositor's advertised
// format/modifier table; CPU-backed NV12 surfaces (such as software decode on nvidia-vaapi-driver
// or minimal compositors) convert directly into double-buffered wl_shm XRGB8888 memfd pools.
//
// A tile that is not visible has no buffer attached and nothing is converted or imported for it;
// its sink's newest picture is kept and attached as soon as the tile is seen again.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::CString,
    fs,
    io::ErrorKind,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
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
        decode::{
            DecodeAdapter, DecodedFrame, GpuDevice, SurfaceHandle, SurfaceLayout, VaRgbFormat,
            VaRgbSurface, VaVppRgb,
        },
        present::{DisplaySample, PresentationFeedback, PresentationFlags, PresentedFrame},
    },
};
use pylon_video_output::{BufferKey, Rect};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum,
    backend::WaylandError,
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
    Due, FaultInjection, NewestPictures, PlatformLayer, PresentTier, TileId, TilePlacement,
    TileView, Unshown, VideoLayerConfig, VideoLayerError, VideoLayerStats,
    color::{ColorMatrix, ColorRange, ResolvedColor, nv12_to_xrgb8888, resolve_color},
    layout::{PhysicalRect, SourceCrop, clamp_source_crop, video_destination},
    stats::AtomicStats,
};

const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

fn env_disables_nv12_dmabuf() -> bool {
    std::env::var("PYLON_VIDEO_NO_NV12_DMABUF")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn dmabuf_modifiers_for(formats: &HashSet<(u32, u64)>, fourcc: u32) -> Vec<u64> {
    let mut mods: Vec<u64> = formats
        .iter()
        .filter(|&&(f, m)| f == fourcc && m != DRM_FORMAT_MOD_INVALID)
        .map(|&(_, m)| m)
        .collect();
    mods.sort_unstable();
    mods.dedup();
    mods
}

/// How long the layer's thread waits at a time for a compositor that has stopped reading.
const SOCKET_FULL_WAIT: Duration = Duration::from_millis(100);

/// A picture held by the thread's `NewestPictures` and, while the compositor has its buffer, by
/// its `BufferCache`. One thread has them all: the lock is what makes the handle one that may be
/// moved to it, and is never waited for.
type SharedPicture = Arc<Mutex<PresentedFrame>>;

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
    /// The sink whose picture is attached.
    showing: Option<SinkId>,
    shm_slots: Vec<ShmSlot>,
    vpp_slots: Vec<VppSlot>,
}

impl TileSurface {
    /// Whether the interface shows the tile.
    fn seen(&self) -> bool {
        self.placement
            .is_some_and(|p| p.visible && p.rect.width > 0.0 && p.rect.height > 0.0)
    }

    fn detach(&mut self) {
        if self.showing.take().is_some() {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
        }
    }

    /// Where a picture whose visible part is `visible` goes, and which part of it is shown.
    fn destination(
        &self,
        visible: Rect,
        inset: (f32, f32),
        underlap: i32,
    ) -> Option<(PhysicalRect, SourceCrop)> {
        let p = self.placement.filter(|_| self.seen())?;
        let (dst, crop) = video_destination(p.rect, p.scale, inset, visible, p.fit, underlap);
        (dst.width > 0 && dst.height > 0).then_some((dst, crop))
    }

    /// Moves and scales the surface to `dst`; true when the surface is to be committed for it.
    fn apply_destination(&mut self, dst: PhysicalRect) -> bool {
        let prev = self.applied_dst.replace(dst);
        if prev.is_none_or(|o| (o.x, o.y) != (dst.x, dst.y)) {
            self.subsurface.set_position(dst.x, dst.y);
        }
        let resized = prev.is_none_or(|o| (o.width, o.height) != (dst.width, dst.height));
        if resized {
            self.viewport.set_destination(dst.width, dst.height);
        }
        resized
    }

    fn shm_slot(&mut self, buffer: &WlBuffer) -> Option<&mut ShmSlot> {
        self.shm_slots.iter_mut().find(|s| s.buffer == *buffer)
    }

    fn vpp_slot(&mut self, buffer: &WlBuffer) -> Option<&mut VppSlot> {
        self.vpp_slots.iter_mut().find(|s| s.buffer == *buffer)
    }
}

struct VppSlot {
    buffer: WlBuffer,
    surface: Arc<VaRgbSurface>,
    width: u32,
    height: u32,
    state: SlotState,
}

impl Drop for VppSlot {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotAction {
    Reuse(usize),
    Replace(usize),
    Grow,
    Full,
}

fn plan_slot_action<T>(
    slots: &[T],
    width: u32,
    height: u32,
    dims: impl Fn(&T) -> (u32, u32),
    state: impl Fn(&T) -> SlotState,
) -> SlotAction {
    let free = |s: &T| state(s) == SlotState::Free;
    if let Some(idx) = slots
        .iter()
        .position(|s| free(s) && dims(s) == (width, height))
    {
        return SlotAction::Reuse(idx);
    }
    if slots.len() >= 2
        && let Some(idx) = slots.iter().position(free)
    {
        return SlotAction::Replace(idx);
    }
    if slots.len() < 3 {
        return SlotAction::Grow;
    }
    SlotAction::Full
}

struct ShmSlot {
    buffer: WlBuffer,
    memory: Arc<ShmMemory>,
    width: u32,
    height: u32,
    state: SlotState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Free,
    /// The video thread writes a picture into its memory.
    Filling,
    /// The compositor has its buffer.
    Shown,
}

impl Drop for ShmSlot {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

/// The mapped memory of a slot. Whoever writes into it holds it: the slot can go meanwhile, with
/// its tile, and the memory stays mapped until the writing is done.
struct ShmMemory {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the memory is written by the video thread alone, and unmapped by the last holder.
unsafe impl Send for ShmMemory {}
unsafe impl Sync for ShmMemory {}

impl Drop for ShmMemory {
    fn drop(&mut self) {
        // SAFETY: ptr/len came from libc::mmap in create_shm_slot.
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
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
                    showing: None,
                    shm_slots: Vec::new(),
                    vpp_slots: Vec::new(),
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
        let Some(t) = self.tiles.get_mut(&tile) else {
            return;
        };
        if t.placement.is_none() {
            return;
        }
        if !t.seen() {
            t.detach();
            t.applied_dst = None;
            return;
        }
        // Before the first picture there is nothing to place.
        if let Some(visible) = t.last_visible
            && let Some((dst, _)) = t.destination(visible, self.client_inset, self.underlap_logical)
            && t.apply_destination(dst)
            && t.showing.is_some()
        {
            t.surface.commit();
        }
    }

    /// `sink`'s tile, if it has one.
    fn tile_of(&mut self, sink: SinkId) -> Option<&mut TileSurface> {
        self.tiles.get_mut(self.sink_to_tile.get(&sink)?)
    }

    fn view(&self, sink: SinkId) -> TileView {
        let tile = self.sink_to_tile.get(&sink);
        match tile.and_then(|tile| self.tiles.get(tile)) {
            Some(t) if t.seen() => TileView::Seen {
                empty: t.showing != Some(sink),
            },
            _ => TileView::Unseen,
        }
    }

    /// Attaches `buffer`, `size` of whose pixels are new, with a picture of `sink` in the part
    /// `source` of it, and moves and scales the tile to it. False when the tile is not seen any
    /// more.
    fn show(
        &mut self,
        sink: SinkId,
        buffer: &WlBuffer,
        size: (u32, u32),
        source: SourceCrop,
        visible: Rect,
        feedback: Option<(&WpPresentation, FeedbackMeta)>,
    ) -> bool {
        let (inset, underlap, qh) = (self.client_inset, self.underlap_logical, self.qh.clone());
        let Some(t) = self.tile_of(sink) else {
            return false;
        };
        let Some((dst, _)) = t.destination(visible, inset, underlap) else {
            return false;
        };
        t.last_visible = Some(visible);
        t.apply_destination(dst);
        t.surface.attach(Some(buffer), 0, 0);
        t.surface.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        t.viewport
            .set_source(source.x, source.y, source.width, source.height);
        if let Some((presentation, meta)) = feedback {
            presentation.feedback(&t.surface, &qh, meta);
        }
        t.surface.commit();
        t.showing = Some(sink);
        true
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
            drop(t);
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

/// What the cache needs of a `wl_buffer`.
trait ImportedBuffer: Clone {
    /// Its id in the protocol, which no other living object of the connection has.
    fn protocol_id(&self) -> u32;
    fn destroy(&self);
}

impl ImportedBuffer for WlBuffer {
    fn protocol_id(&self) -> u32 {
        self.id().protocol_id()
    }

    fn destroy(&self) {
        WlBuffer::destroy(self);
    }
}

/// The compositor's buffers of the decoded surfaces shown, each imported once and shown again
/// whenever the decoder puts another picture into its surface.
///
/// A buffer is shown once at a time: from `hold` until the compositor's release it keeps its
/// picture, and with it the surface's lease, and is neither shown again nor destroyed. A surface
/// shown again before that (a VP9 or AV1 frame can show an existing picture) gets a second buffer:
/// a release says which buffer is free, not which showing of it, so one on its way for the first
/// showing would free the surface while the second is on the screen.
struct BufferCache<B, P> {
    /// By the buffers' protocol ids.
    buffers: HashMap<u32, CachedBuffer<B, P>>,
    /// The pool generation of each sink's newest picture.
    sink_generation: HashMap<SinkId, u64>,
}

struct CachedBuffer<B, P> {
    buffer: B,
    key: BufferKey,
    /// The picture the compositor shows or may still read.
    shown: Option<P>,
    /// Its generation is over: it is destroyed once released.
    retired: bool,
}

impl<B: ImportedBuffer, P> BufferCache<B, P> {
    fn new() -> Self {
        Self {
            buffers: HashMap::new(),
            sink_generation: HashMap::new(),
        }
    }

    /// `sink`'s next picture is of `generation`: the buffers of the one before are retired.
    fn note_sink_generation(&mut self, sink: SinkId, generation: u64) {
        if let Some(old) = self.sink_generation.insert(sink, generation)
            && old != generation
        {
            self.retire_generation(old);
        }
    }

    fn retire_sink(&mut self, sink: SinkId) {
        if let Some(old) = self.sink_generation.remove(&sink) {
            self.retire_generation(old);
        }
    }

    /// Destroys the buffers of `generation`: now those the compositor does not have, the others
    /// when it releases them.
    fn retire_generation(&mut self, generation: u64) {
        self.buffers.retain(|_, cached| {
            if cached.key.pool_generation != generation {
                return true;
            }
            cached.retired = true;
            if cached.shown.is_none() {
                cached.buffer.destroy();
            }
            cached.shown.is_some()
        });
    }

    /// A buffer of the surface `key` that the compositor does not have.
    fn unused(&self, key: BufferKey) -> Option<B> {
        self.buffers
            .values()
            .find(|cached| cached.key == key && cached.shown.is_none())
            .map(|cached| cached.buffer.clone())
    }

    fn insert(&mut self, key: BufferKey, buffer: B) {
        self.buffers.insert(
            buffer.protocol_id(),
            CachedBuffer {
                buffer,
                key,
                shown: None,
                retired: false,
            },
        );
    }

    /// `buffer` was given to the compositor with `picture` in it.
    fn hold(&mut self, buffer: &B, picture: P) {
        if let Some(cached) = self.buffers.get_mut(&buffer.protocol_id()) {
            cached.shown = Some(picture);
        }
    }

    /// The compositor released the buffer `id`; false when it is none of these.
    fn released(&mut self, id: u32) -> bool {
        let Some(cached) = self.buffers.get_mut(&id) else {
            return false;
        };
        cached.shown = None;
        if cached.retired {
            cached.buffer.destroy();
            self.buffers.remove(&id);
        }
        true
    }

    /// Destroys every buffer, shown or not: for when the surfaces they are shown on go too.
    fn clear(&mut self) {
        for (_, cached) in self.buffers.drain() {
            cached.buffer.destroy();
        }
    }
}

/// What the compositor offers, bound.
struct Globals {
    compositor: WlCompositor,
    subcompositor: WlSubcompositor,
    viewporter: WpViewporter,
    shm: WlShm,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    presentation: Option<WpPresentation>,
    color_mgr: Option<WpColorRepresentationManagerV1>,
}

struct WaylandState {
    stats: Arc<AtomicStats>,
    feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    formats: HashSet<(u32, u64)>,
    format_table: Vec<(u32, u64)>,
    main_device: Option<u64>,
    supported_color_repr: HashSet<(u32, u32)>,
    clock_id: Option<u32>,
    imported: BufferCache<WlBuffer, SharedPicture>,
    shared: Option<Arc<Mutex<Shared>>>,
    wake: Option<Arc<OwnedFd>>,
    created_buffer: Option<Result<WlBuffer, ()>>,
    /// Called while a picture is being converted.
    #[cfg(test)]
    during_conversion: Option<Box<dyn Fn() + Send>>,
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
            imported: BufferCache::new(),
            shared: None,
            wake: None,
            created_buffer: None,
            #[cfg(test)]
            during_conversion: None,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DmaBufMode {
    DirectNv12,
    VppRgb(VaRgbFormat),
    ShmOnly,
}

trait DecodeDevice {
    fn layout(&self) -> SurfaceLayout;
    fn outputs_cpu_frames(&self) -> bool;
    fn supports_va_vpp_rgb(&self, format: VaRgbFormat) -> bool;
}

impl DecodeDevice for GpuDevice {
    fn layout(&self) -> SurfaceLayout {
        GpuDevice::layout(self)
    }

    fn outputs_cpu_frames(&self) -> bool {
        GpuDevice::outputs_cpu_frames(self)
    }

    fn supports_va_vpp_rgb(&self, format: VaRgbFormat) -> bool {
        GpuDevice::supports_va_vpp_rgb(self, format)
    }
}

struct DeviceSelection<D> {
    device: D,
    layout: SurfaceLayout,
    tier: PresentTier,
    mode: DmaBufMode,
    vpp_supported: bool,
    error: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn select_decode_device<D: DecodeDevice>(
    force_software: bool,
    has_nv12_dmabuf: bool,
    has_xr24_dmabuf: bool,
    has_ar24_dmabuf: bool,
    preferred_layout: SurfaceLayout,
    software_only: impl FnOnce() -> D,
    open_cpu_backed: impl FnOnce() -> D,
    open_native: impl FnOnce(SurfaceLayout) -> Result<D, String>,
    init_vpp: impl FnOnce(&D, VaRgbFormat) -> Result<(), String>,
) -> DeviceSelection<D> {
    if force_software {
        return DeviceSelection {
            device: software_only(),
            layout: SurfaceLayout::Linear,
            tier: PresentTier::WaylandShm,
            mode: DmaBufMode::ShmOnly,
            vpp_supported: false,
            error: None,
        };
    }
    if has_nv12_dmabuf {
        return match open_native(preferred_layout) {
            Ok(device) => {
                let (tier, mode) = if device.outputs_cpu_frames() {
                    (PresentTier::WaylandShm, DmaBufMode::ShmOnly)
                } else {
                    (PresentTier::WaylandDmaBuf, DmaBufMode::DirectNv12)
                };
                let layout = device.layout();
                DeviceSelection {
                    device,
                    layout,
                    tier,
                    mode,
                    vpp_supported: false,
                    error: None,
                }
            }
            Err(err) => DeviceSelection {
                device: software_only(),
                layout: SurfaceLayout::Linear,
                tier: PresentTier::WaylandShm,
                mode: DmaBufMode::ShmOnly,
                vpp_supported: false,
                error: Some(err),
            },
        };
    }
    let mut candidates = Vec::with_capacity(2);
    if has_xr24_dmabuf {
        candidates.push(VaRgbFormat::Xr24);
    }
    if has_ar24_dmabuf {
        candidates.push(VaRgbFormat::Ar24);
    }
    if !candidates.is_empty() {
        return match open_native(SurfaceLayout::DriverDefault) {
            Ok(device) => {
                if device.outputs_cpu_frames() {
                    return DeviceSelection {
                        device,
                        layout: SurfaceLayout::Linear,
                        tier: PresentTier::WaylandShm,
                        mode: DmaBufMode::ShmOnly,
                        vpp_supported: false,
                        error: None,
                    };
                }
                if let Some(fmt) = candidates
                    .into_iter()
                    .find(|&fmt| device.supports_va_vpp_rgb(fmt))
                {
                    match init_vpp(&device, fmt) {
                        Ok(()) => {
                            let layout = device.layout();
                            return DeviceSelection {
                                device,
                                layout,
                                tier: PresentTier::WaylandDmaBuf,
                                mode: DmaBufMode::VppRgb(fmt),
                                vpp_supported: true,
                                error: None,
                            };
                        }
                        Err(err) => {
                            return DeviceSelection {
                                device: open_cpu_backed(),
                                layout: SurfaceLayout::Linear,
                                tier: PresentTier::WaylandShm,
                                mode: DmaBufMode::ShmOnly,
                                vpp_supported: true,
                                error: Some(err),
                            };
                        }
                    }
                }
                DeviceSelection {
                    device: open_cpu_backed(),
                    layout: SurfaceLayout::Linear,
                    tier: PresentTier::WaylandShm,
                    mode: DmaBufMode::ShmOnly,
                    vpp_supported: false,
                    error: None,
                }
            }
            Err(err) => DeviceSelection {
                device: software_only(),
                layout: SurfaceLayout::Linear,
                tier: PresentTier::WaylandShm,
                mode: DmaBufMode::ShmOnly,
                vpp_supported: false,
                error: Some(err),
            },
        };
    }
    DeviceSelection {
        device: open_cpu_backed(),
        layout: SurfaceLayout::Linear,
        tier: PresentTier::WaylandShm,
        mode: DmaBufMode::ShmOnly,
        vpp_supported: false,
        error: None,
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

        let mut has_nv12_dmabuf =
            dmabuf.is_some() && state.formats.iter().any(|&(fmt, _)| fmt == DRM_FORMAT_NV12);
        let has_xr24_dmabuf = dmabuf.is_some()
            && state
                .formats
                .iter()
                .any(|&(fmt, _)| fmt == DRM_FORMAT_XRGB8888);
        let has_ar24_dmabuf = dmabuf.is_some()
            && state
                .formats
                .iter()
                .any(|&(fmt, _)| fmt == DRM_FORMAT_ARGB8888);
        if has_nv12_dmabuf && env_disables_nv12_dmabuf() {
            tracing::info!("PYLON_VIDEO_NO_NV12_DMABUF forced has_nv12_dmabuf=false");
            has_nv12_dmabuf = false;
        }

        let mut vpp: Option<VaVppRgb> = None;
        let selection = select_decode_device(
            config.force_software,
            has_nv12_dmabuf,
            has_xr24_dmabuf,
            has_ar24_dmabuf,
            config.preferred_layout,
            GpuDevice::software_only,
            || GpuDevice::open_cpu_backed(&adapter),
            |layout| GpuDevice::open_native(layout, &adapter).map_err(|err| format!("{err:?}")),
            |device, format| {
                VaVppRgb::new(device, format)
                    .map(|ctx| {
                        vpp = Some(ctx);
                    })
                    .map_err(|err| format!("{err}"))
            },
        );
        if let Some(err) = selection.error.as_deref() {
            tracing::warn!(
                %adapter,
                has_nv12_dmabuf,
                has_xr24_dmabuf,
                has_ar24_dmabuf,
                vpp_supported = selection.vpp_supported,
                mode = ?selection.mode,
                tier = ?selection.tier,
                err,
                "hardware DMA-BUF setup failed; falling back to wl_shm"
            );
            stats.set_last_error(err);
        } else if selection.tier == PresentTier::WaylandDmaBuf {
            tracing::info!(
                %adapter,
                has_nv12_dmabuf,
                has_xr24_dmabuf,
                has_ar24_dmabuf,
                vpp_supported = selection.vpp_supported,
                mode = ?selection.mode,
                tier = ?selection.tier,
                layout = ?selection.layout,
                "selected Wayland DMA-BUF presentation"
            );
        } else {
            tracing::warn!(
                %adapter,
                has_nv12_dmabuf,
                has_xr24_dmabuf,
                has_ar24_dmabuf,
                vpp_supported = selection.vpp_supported,
                force_software = config.force_software,
                mode = ?selection.mode,
                tier = ?selection.tier,
                "selected wl_shm presentation"
            );
        }
        let (gpu_device, layout, initial_tier) =
            (Some(selection.device), selection.layout, selection.tier);

        stats.set_tier(initial_tier);
        stats.set_adapter(format!("{adapter}"));

        // SAFETY: `wl_surface_ptr` is GPUI's live wl_surface on this display.
        let parent_id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), wl_surface_ptr.cast()) }
                .map_err(|e| VideoLayerError::InitFailed(format!("parent wl_surface id: {e}")))?;
        let parent = WlSurface::from_id(&conn, parent_id)
            .map_err(|e| VideoLayerError::InitFailed(format!("parent wl_surface proxy: {e}")))?;

        let globals = Globals {
            compositor,
            subcompositor,
            viewporter,
            shm,
            dmabuf,
            presentation,
            color_mgr,
        };
        Self::start(
            conn,
            queue,
            state,
            globals,
            parent,
            config.underlap_logical,
            gpu_device,
            adapter,
            layout,
            vpp,
        )
        .map(Arc::new)
    }

    /// The layer under `parent`, with its thread.
    #[allow(clippy::too_many_arguments)]
    fn start(
        conn: Connection,
        queue: EventQueue<WaylandState>,
        mut state: WaylandState,
        globals: Globals,
        parent: WlSurface,
        underlap_logical: i32,
        gpu_device: Option<GpuDevice>,
        adapter: DecodeAdapter,
        layout: SurfaceLayout,
        vpp: Option<VaVppRgb>,
    ) -> Result<Self, VideoLayerError> {
        let Globals {
            compositor,
            subcompositor,
            viewporter,
            shm,
            dmabuf,
            presentation,
            color_mgr,
        } = globals;
        let qh = queue.handle();
        let stats = state.stats.clone();
        let feedback = state.feedback.clone();
        let recovery_reason = Arc::new(Mutex::new(None));
        let shared = Arc::new(Mutex::new(Shared {
            compositor,
            subcompositor,
            viewporter,
            color_mgr,
            parent,
            qh: qh.clone(),
            conn: conn.clone(),
            underlap_logical,
            client_inset: (0.0, 0.0),
            tiles: BTreeMap::new(),
            sink_to_tile: HashMap::new(),
            tile_to_sink: HashMap::new(),
        }));
        state.shared = Some(shared.clone());

        let (tx, rx) = mpsc::channel();
        let wake = Arc::new(make_eventfd()?);
        state.wake = Some(wake.clone());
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
                        vpp,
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

        Ok(Self {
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
        })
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
        // Its newest picture may have come before its tile.
        wake_eventfd(&self.wake);
    }

    fn unbind_tile(&self, tile: TileId) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.destroy_tile(tile);
    }

    fn place(&self, tile: TileId, placement: TilePlacement) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let (z_changed, unhidden) = {
            let t = s.ensure_tile(tile);
            let z_changed = t.placement.is_none_or(|p| p.z_order != placement.z_order);
            let was_seen = t.seen();
            t.placement = Some(placement);
            (z_changed, t.seen() && !was_seen)
        };
        if z_changed {
            s.restack_tiles();
        }
        s.apply_tile_geometry(tile);
        let _ = s.conn.flush();
        if unhidden {
            // The video thread has the picture to show in it.
            wake_eventfd(&self.wake);
        }
    }

    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)> {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = s.tiles.get(&tile)?;
        t.showing?;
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
    vpp: Option<VaVppRgb>,
) {
    let display_fd = conn.backend().poll_fd().as_raw_fd();
    let mut fail_next_dmabuf = false;
    let mut pictures: NewestPictures<SharedPicture> = NewestPictures::new();
    let mut socket_full = false;

    loop {
        let mut shutdown = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Frame { frame, handout }) => {
                    let sink = frame.picture.sink;
                    let picture = Arc::new(Mutex::new(*frame));
                    let dropped = match pictures.arrived(sink, picture, handout) {
                        Some(Unshown::Superseded) => &stats.frames_dropped_superseded,
                        Some(Unshown::Unseen) => &stats.frames_dropped_unplaced,
                        None => continue,
                    };
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
                Ok(Msg::SinkRemoved(sink)) => {
                    pictures.remove_sink(sink);
                    state.imported.retire_sink(sink);
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(t) = s.tile_of(sink) {
                        t.detach();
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

        // While the compositor takes no more, a picture shown would only be one more request in
        // line; the newest ones are shown once it reads again.
        if !socket_full {
            let due = {
                let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                pictures.due(Instant::now(), |sink| s.view(sink))
            };
            for due in due {
                let Some(picture) = pictures.picture(due.sink).cloned() else {
                    continue;
                };
                let outcome = present_frame(
                    &conn,
                    &mut queue,
                    &mut state,
                    &shared,
                    dmabuf.as_ref(),
                    &shm,
                    presentation.as_ref(),
                    &qh,
                    due,
                    &picture,
                    &stats,
                    &recovery_reason,
                    &mut fail_next_dmabuf,
                    vpp.as_ref(),
                );
                match outcome {
                    PresentOutcome::Shown => pictures.shown(due.sink),
                    // Tried again at the event that makes it possible: a buffer's release or the
                    // tile's next placement.
                    PresentOutcome::NotNow => pictures.postpone(due.sink, None),
                    PresentOutcome::Failed => pictures.finish(due.sink),
                }
            }
        }

        let flushed = flush_waiting(
            SOCKET_FULL_WAIT,
            || conn.flush(),
            |most| wait_writable(display_fd, most),
        );
        match flushed {
            Flushed::All => socket_full = false,
            Flushed::SocketFull => {
                if !socket_full {
                    stats.socket_full.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("the compositor reads nothing; the video waits for it");
                }
                socket_full = true;
            }
            Flushed::Lost(err) => {
                tracing::warn!(%err, "wayland flush failed");
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("wayland display disconnected: {err}"));
                break;
            }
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
                events: if socket_full {
                    libc::POLLIN | libc::POLLOUT
                } else {
                    libc::POLLIN
                },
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

    // Release cached buffers and VPP context cleanly on shutdown.
    state.imported.clear();
    drop(vpp);
    let _ = conn.flush();
    tracing::info!(stats = ?stats.snapshot(), "the video layer's thread ends");
}

/// What became of a picture that was due.
enum PresentOutcome {
    Shown,
    /// There is no buffer or no visible tile for it at the moment.
    NotNow,
    Failed,
}

enum Flushed {
    All,
    /// The compositor has not read for as long as was waited.
    SocketFull,
    Lost(WaylandError),
}

/// Writes out what was asked of the compositor. A socket that takes no more is no lost compositor,
/// only one that is not reading: it is waited for, `most` in all. `wait` waits until the socket can
/// be written, at most as long as it is told, and tells how long that took.
fn flush_waiting(
    most: Duration,
    mut flush: impl FnMut() -> Result<(), WaylandError>,
    mut wait: impl FnMut(Duration) -> Duration,
) -> Flushed {
    let mut left = most;
    loop {
        match flush() {
            Ok(()) => return Flushed::All,
            Err(err) if !would_block(&err) => return Flushed::Lost(err),
            Err(_) if left.is_zero() => return Flushed::SocketFull,
            Err(_) => {}
        }
        // A wait that ends at once counts too: this never goes round without end.
        left = left.saturating_sub(wait(left).max(Duration::from_millis(1)));
    }
}

fn would_block(err: &WaylandError) -> bool {
    matches!(err, WaylandError::Io(err) if err.kind() == ErrorKind::WouldBlock)
}

fn wait_writable(display_fd: RawFd, most: Duration) -> Duration {
    let began = Instant::now();
    let mut fd = libc::pollfd {
        fd: display_fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&raw mut fd, 1, most.as_millis().max(1) as libc::c_int) };
    began.elapsed()
}

/// `blocking_dispatch`, going on when it finds the socket full.
fn dispatch_waiting(
    conn: &Connection,
    queue: &mut EventQueue<WaylandState>,
    state: &mut WaylandState,
) -> Result<(), DispatchError> {
    loop {
        match queue.blocking_dispatch(state) {
            Err(DispatchError::Backend(err)) if would_block(&err) => {
                wait_writable(conn.backend().poll_fd().as_raw_fd(), SOCKET_FULL_WAIT);
            }
            done => return done.map(drop),
        }
    }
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
    due: Due,
    shared_picture: &SharedPicture,
    stats: &AtomicStats,
    recovery_reason: &Mutex<Option<String>>,
    fail_next_dmabuf: &mut bool,
    vpp: Option<&VaVppRgb>,
) -> PresentOutcome {
    let Due { sink, handout } = due;
    let frame = shared_picture.lock().unwrap_or_else(|e| e.into_inner());
    let picture: &DecodedFrame = &frame.picture;
    let (coded_w, coded_h) = picture.surface.size();
    let visible = picture.visible;
    if coded_w == 0 || coded_h == 0 || visible.width == 0 || visible.height == 0 {
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        return PresentOutcome::Failed;
    }
    let color = resolve_color(picture.color, coded_h);
    let feedback = |zero_copy| {
        let meta = FeedbackMeta {
            sink,
            frame: frame.frame,
            handout: handout?,
            zero_copy,
        };
        Some((presentation?, meta))
    };

    let raw_crop = {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let (inset, underlap) = (s.client_inset, s.underlap_logical);
        let destination = s
            .tile_of(sink)
            .and_then(|t| t.destination(visible, inset, underlap));
        let Some((_, crop)) = destination else {
            return PresentOutcome::NotNow;
        };
        crop
    };
    let Some(crop) = clamp_source_crop(raw_crop, coded_w, coded_h) else {
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        return PresentOutcome::Failed;
    };

    // Path A: CPU-backed NV12 planes -> wl_shm XRGB8888 (NVIDIA on Linux and software fallback).
    if let Some(planes) = picture.surface.cpu_nv12() {
        let crop_x = (crop.x.floor() as usize).min(coded_w as usize - 1);
        let crop_y = (crop.y.floor() as usize).min(coded_h as usize - 1);
        let crop_w =
            (crop.width.round() as usize).clamp(1, (coded_w as usize).saturating_sub(crop_x));
        let crop_h =
            (crop.height.round() as usize).clamp(1, (coded_h as usize).saturating_sub(crop_y));

        let (buffer, memory) = {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = s.tile_of(sink) else {
                return PresentOutcome::NotNow;
            };
            match acquire_shm_slot(t, crop_w as u32, crop_h as u32, shm, qh) {
                Ok(Some(slot)) => {
                    slot.state = SlotState::Filling;
                    (slot.buffer.clone(), slot.memory.clone())
                }
                Ok(None) => return PresentOutcome::NotNow,
                Err(err) => {
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    stats.set_last_error(err);
                    return PresentOutcome::Failed;
                }
            }
        };
        #[cfg(test)]
        if let Some(hook) = &state.during_conversion {
            hook();
        }
        // Without the lock, which the interface's thread takes at every paint: a large picture
        // takes longer than a paint has.
        // SAFETY: the memory is `crop_w * crop_h * 4` writable bytes, mapped while `memory` is
        // held; only this thread writes into it, and the compositor does not have its buffer.
        let pixels = unsafe { std::slice::from_raw_parts_mut(memory.ptr, memory.len) };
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
            pixels,
        );

        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        // The tile may have gone meanwhile, and another one taken its place.
        let Some(t) = s.tile_of(sink).filter(|t| {
            let mut slots = t.shm_slots.iter();
            slots.any(|slot| slot.buffer == buffer)
        }) else {
            return PresentOutcome::NotNow;
        };
        // Destroy any YCbCr color representation object before attaching an RGB buffer so the
        // compositor never raises wp_color_representation_surface_v1::error::pixel_format.
        if let Some(cs) = t.color_surface.take() {
            cs.destroy();
            t.color_applied = None;
        }
        let source = SourceCrop {
            x: 0.0,
            y: 0.0,
            width: crop_w as f64,
            height: crop_h as f64,
        };
        let size = (crop_w as u32, crop_h as u32);
        let shown = s.show(sink, &buffer, size, source, visible, feedback(false));
        if let Some(slot) = s.tile_of(sink).and_then(|t| t.shm_slot(&buffer)) {
            slot.state = if shown {
                SlotState::Shown
            } else {
                SlotState::Free
            };
        }
        drop(s);
        if !shown {
            return PresentOutcome::NotNow;
        }
        let _ = conn.flush();
        stats.set_tier(PresentTier::WaylandShm);
        stats.count_shown(handout.is_none());
        return PresentOutcome::Shown;
    }

    // Path B1: VA-API VPP NV12 -> XR24/AR24 DMA-BUF zero-copy presentation into a per-tile ring.
    if let Some(vpp) = vpp {
        return present_vpp_rgb(
            conn,
            queue,
            state,
            shared,
            dmabuf,
            qh,
            sink,
            coded_w,
            coded_h,
            crop,
            visible,
            color,
            &picture.surface,
            handout,
            feedback(true),
            stats,
            recovery_reason,
            fail_next_dmabuf,
            vpp,
        );
    }

    // Path B2: VA-API NV12 DMA-BUF zero-copy import cached by BufferKey.
    let key = picture.surface.buffer_key();
    state
        .imported
        .note_sink_generation(sink, key.pool_generation);

    let mut unused = state.imported.unused(key);
    if *fail_next_dmabuf || unused.is_none() {
        if *fail_next_dmabuf {
            *fail_next_dmabuf = false;
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            stats.set_last_error("injected DMA-BUF import failure");
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("injected DMA-BUF import failure".into());
            return PresentOutcome::Failed;
        }
        let Some(dmabuf) = dmabuf else {
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("compositor lacks zwp_linux_dmabuf_v1".into());
            return PresentOutcome::Failed;
        };
        let handle = match picture.surface.export() {
            Ok(h) => h,
            Err(err) => {
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(format!("DMA-BUF export failed: {err}"));
                return PresentOutcome::Failed;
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
            return PresentOutcome::Failed;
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
            if let Err(err) = dispatch_waiting(conn, queue, state) {
                params.destroy();
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(format!("wayland dispatch during import: {err}"));
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("wayland dispatch during import: {err}"));
                return PresentOutcome::Failed;
            }
        }
        params.destroy();
        match state.created_buffer.take() {
            Some(Ok(buffer)) => {
                stats.wl_buffer_imports.fetch_add(1, Ordering::Relaxed);
                state.imported.insert(key, buffer.clone());
                unused = Some(buffer);
            }
            _ => {
                let msg = format!("compositor refused DMA-BUF import (modifier {modifier:#x})");
                tracing::warn!("{msg}");
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(msg.clone());
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                return PresentOutcome::Failed;
            }
        }
    }

    let Some(buffer) = unused else {
        return PresentOutcome::Failed;
    };
    let color_repr = state.supports_color_repr(color);
    {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let color_mgr = s.color_mgr.clone();
        let Some(t) = s.tile_of(sink).filter(|t| t.seen()) else {
            return PresentOutcome::NotNow;
        };
        if let (Some(mgr), Some((coeffs, range))) = (color_mgr, color_repr)
            && t.color_applied != Some(color)
        {
            let cs = t
                .color_surface
                .get_or_insert_with(|| mgr.get_surface(&t.surface, qh, ()));
            cs.set_coefficients_and_range(coeffs, range);
            t.color_applied = Some(color);
        }
        let size = (coded_w, coded_h);
        if !s.show(sink, &buffer, size, crop, visible, feedback(true)) {
            return PresentOutcome::NotNow;
        }
    }
    let _ = conn.flush();
    state.imported.hold(&buffer, shared_picture.clone());
    stats.set_tier(PresentTier::WaylandDmaBuf);
    stats.count_shown(handout.is_none());
    PresentOutcome::Shown
}

/// Converts a decoded NV12 VA surface to an exported RGB DMA-BUF slot via VA-API VPP and
/// attaches it to `sink`'s tile without holding the `Shared` lock during surface allocation,
/// compositor buffer import, or GPU blit.
#[allow(clippy::too_many_arguments)]
fn present_vpp_rgb(
    conn: &Connection,
    queue: &mut EventQueue<WaylandState>,
    state: &mut WaylandState,
    shared: &Arc<Mutex<Shared>>,
    dmabuf: Option<&ZwpLinuxDmabufV1>,
    qh: &QueueHandle<WaylandState>,
    sink: SinkId,
    coded_w: u32,
    coded_h: u32,
    crop: SourceCrop,
    visible: Rect,
    color: ResolvedColor,
    src_surface: &pylon_media::video::decode::Surface,
    handout: Option<Instant>,
    feedback: Option<(&WpPresentation, FeedbackMeta)>,
    stats: &AtomicStats,
    recovery_reason: &Mutex<Option<String>>,
    fail_next_dmabuf: &mut bool,
    vpp: &VaVppRgb,
) -> PresentOutcome {
    let action = {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = s.tile_of(sink).filter(|t| t.seen()) else {
            return PresentOutcome::NotNow;
        };
        let planned = plan_slot_action(
            &t.vpp_slots,
            coded_w,
            coded_h,
            |slot| (slot.width, slot.height),
            |slot| slot.state,
        );
        match planned {
            SlotAction::Reuse(idx) => {
                let slot = &mut t.vpp_slots[idx];
                slot.state = SlotState::Filling;
                Ok((slot.buffer.clone(), slot.surface.clone()))
            }
            SlotAction::Replace(idx) => Err(Some(idx)),
            SlotAction::Grow => Err(None),
            SlotAction::Full => return PresentOutcome::NotNow,
        }
    };

    let (buffer, surface) = match action {
        Ok(pair) => pair,
        Err(replace_idx) => {
            if *fail_next_dmabuf {
                *fail_next_dmabuf = false;
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error("injected DMA-BUF import failure");
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some("injected DMA-BUF import failure".into());
                return PresentOutcome::Failed;
            }
            let Some(dmabuf) = dmabuf else {
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some("compositor lacks zwp_linux_dmabuf_v1".into());
                return PresentOutcome::Failed;
            };
            let drm_fourcc = vpp.format().drm_fourcc();
            let modifiers = dmabuf_modifiers_for(&state.formats, drm_fourcc);
            let surface = match vpp.alloc_surface(coded_w, coded_h, &modifiers) {
                Ok(s) => Arc::new(s),
                Err(err) => {
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    let msg = format!("VPP RGB surface allocation failed: {err}");
                    stats.set_last_error(msg.clone());
                    *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    return PresentOutcome::Failed;
                }
            };
            let handle = match surface.export() {
                Ok(h) => h,
                Err(err) => {
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    let msg = format!("VPP RGB DMA-BUF export failed: {err}");
                    stats.set_last_error(msg.clone());
                    *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    return PresentOutcome::Failed;
                }
            };
            let SurfaceHandle::DmaBuf {
                fourcc,
                modifier,
                planes,
            } = handle;
            if !dmabuf_format_supported(&state.formats, fourcc, modifier) {
                let msg = format!(
                    "compositor does not advertise VPP RGB fourcc {fourcc:#x} with modifier {modifier:#x}"
                );
                tracing::warn!("{msg}");
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(msg.clone());
                *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                return PresentOutcome::Failed;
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
            params.create(
                coded_w as i32,
                coded_h as i32,
                fourcc,
                zwp_linux_buffer_params_v1::Flags::empty(),
            );
            state.created_buffer = None;
            while state.created_buffer.is_none() {
                if let Err(err) = dispatch_waiting(conn, queue, state) {
                    params.destroy();
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    let msg = format!("wayland dispatch during VPP import: {err}");
                    stats.set_last_error(msg.clone());
                    *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    return PresentOutcome::Failed;
                }
            }
            params.destroy();
            let buffer = match state.created_buffer.take() {
                Some(Ok(buffer)) => {
                    stats.wl_buffer_imports.fetch_add(1, Ordering::Relaxed);
                    buffer
                }
                _ => {
                    let msg = format!(
                        "compositor refused VPP RGB DMA-BUF import (fourcc {fourcc:#x}, modifier {modifier:#x})"
                    );
                    tracing::warn!("{msg}");
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    stats.set_last_error(msg.clone());
                    *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    return PresentOutcome::Failed;
                }
            };
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = s.tile_of(sink).filter(|t| t.seen()) else {
                buffer.destroy();
                return PresentOutcome::NotNow;
            };
            let slot = VppSlot {
                buffer: buffer.clone(),
                surface: surface.clone(),
                width: coded_w,
                height: coded_h,
                state: SlotState::Filling,
            };
            if let Some(idx) = replace_idx
                && idx < t.vpp_slots.len()
                && t.vpp_slots[idx].state == SlotState::Free
            {
                t.vpp_slots[idx] = slot;
            } else if t.vpp_slots.len() < 3 {
                t.vpp_slots.push(slot);
            } else {
                drop(slot);
                return PresentOutcome::NotNow;
            }
            (buffer, surface)
        }
    };

    let bt709 = color.matrix == ColorMatrix::Bt709;
    let full_range = color.range == ColorRange::Full;
    if let Err(err) = vpp.blit(src_surface, &surface, bt709, full_range) {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = s.tile_of(sink).and_then(|t| t.vpp_slot(&buffer)) {
            slot.state = SlotState::Free;
        }
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        stats.set_last_error(format!("VPP RGB blit failed: {err}"));
        return PresentOutcome::Failed;
    }

    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
    let Some(t) = s
        .tile_of(sink)
        .filter(|t| t.vpp_slots.iter().any(|slot| slot.buffer == buffer))
    else {
        return PresentOutcome::NotNow;
    };
    if let Some(cs) = t.color_surface.take() {
        cs.destroy();
        t.color_applied = None;
    }
    let shown = s.show(sink, &buffer, (coded_w, coded_h), crop, visible, feedback);
    if let Some(slot) = s.tile_of(sink).and_then(|t| t.vpp_slot(&buffer)) {
        slot.state = if shown {
            SlotState::Shown
        } else {
            SlotState::Free
        };
    }
    drop(s);
    if !shown {
        return PresentOutcome::NotNow;
    }
    let _ = conn.flush();
    stats.set_tier(PresentTier::WaylandDmaBuf);
    stats.count_shown(handout.is_none());
    PresentOutcome::Shown
}

/// A slot of `width` by `height` that the compositor does not have; none while it has them all.
fn acquire_shm_slot<'a>(
    tile: &'a mut TileSurface,
    width: u32,
    height: u32,
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
) -> Result<Option<&'a mut ShmSlot>, String> {
    let action = plan_slot_action(
        &tile.shm_slots,
        width,
        height,
        |s| (s.width, s.height),
        |s| s.state,
    );
    let slots = &mut tile.shm_slots;
    let idx = match action {
        SlotAction::Reuse(idx) => idx,
        SlotAction::Replace(idx) => {
            slots[idx] = create_shm_slot(width, height, shm, qh)?;
            idx
        }
        SlotAction::Grow => {
            slots.push(create_shm_slot(width, height, shm, qh)?);
            slots.len() - 1
        }
        SlotAction::Full => return Ok(None),
    };
    Ok(Some(&mut slots[idx]))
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
    // The buffer keeps what it needs of the pool; nothing else would ever tell the compositor to
    // let go of the pool's own hold on the memory.
    pool.destroy();
    Ok(ShmSlot {
        buffer,
        memory: Arc::new(ShmMemory { ptr, len }),
        width,
        height,
        state: SlotState::Free,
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
        if state.imported.released(buffer.id().protocol_id()) {
            return;
        }
        if let Some(shared) = &state.shared {
            let mut freed = false;
            {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                for t in s.tiles.values_mut() {
                    if let Some(slot) = t.shm_slot(buffer) {
                        if slot.state == SlotState::Shown {
                            slot.state = SlotState::Free;
                            freed = true;
                        }
                        break;
                    }
                    if let Some(slot) = t.vpp_slot(buffer) {
                        if slot.state == SlotState::Shown {
                            slot.state = SlotState::Free;
                            freed = true;
                        }
                        break;
                    }
                }
            }
            if freed && let Some(wake) = &state.wake {
                wake_eventfd(wake);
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
    use std::{
        cell::RefCell,
        io::{Read, Write},
        os::unix::net::UnixStream,
        rc::Rc,
    };

    use pylon_media::video::decode::{ColorDescription, Nv12Picture, UploadPool};
    use wayland_backend::protocol::{ArgumentType, Interface};
    use wayland_client::protocol::wl_display::WlDisplay;

    use super::*;
    use crate::{LogicalRect, ScaleFit};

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

    /// A buffer of a compositor that is not there: it says when it is destroyed.
    #[derive(Clone)]
    struct FakeBuffer {
        id: u32,
        destroyed: Rc<RefCell<Vec<u32>>>,
    }

    impl ImportedBuffer for FakeBuffer {
        fn protocol_id(&self) -> u32 {
            self.id
        }

        fn destroy(&self) {
            self.destroyed.borrow_mut().push(self.id);
        }
    }

    /// The cache as the present path uses it, with the buffers the compositor was given.
    struct Screen {
        cache: BufferCache<FakeBuffer, Rc<()>>,
        imports: u32,
        destroyed: Rc<RefCell<Vec<u32>>>,
    }

    impl Screen {
        fn new() -> Screen {
            Screen {
                cache: BufferCache::new(),
                imports: 0,
                destroyed: Rc::default(),
            }
        }

        /// Shows a picture in the surface `key` of `sink`: the id of the buffer it is shown in, and
        /// the picture's lease, whose count says whether the cache still holds it.
        fn show(&mut self, sink: u64, key: BufferKey) -> (u32, Rc<()>) {
            let sink = SinkId(sink);
            self.cache.note_sink_generation(sink, key.pool_generation);
            let buffer = self.cache.unused(key).unwrap_or_else(|| {
                self.imports += 1;
                let buffer = FakeBuffer {
                    id: self.imports,
                    destroyed: self.destroyed.clone(),
                };
                self.cache.insert(key, buffer.clone());
                buffer
            });
            let picture = Rc::new(());
            self.cache.hold(&buffer, picture.clone());
            (buffer.id, picture)
        }

        fn destroyed(&self) -> Vec<u32> {
            self.destroyed.borrow().clone()
        }
    }

    fn key(pool_generation: u64, surface_id: u32) -> BufferKey {
        BufferKey {
            pool_generation,
            surface_id,
            coded_width: 1280,
            coded_height: 720,
        }
    }

    fn held(picture: &Rc<()>) -> bool {
        Rc::strong_count(picture) > 1
    }

    #[test]
    fn pictures_cycling_through_a_pool_are_imported_once_per_surface() {
        const POOL: u32 = 7;
        let mut screen = Screen::new();
        let mut on_screen: Option<u32> = None;
        for n in 0..300 {
            let (id, picture) = screen.show(1, key(1, n % POOL));
            assert!(held(&picture));
            // The compositor lets a picture go once the next one is on the screen.
            if let Some(before) = on_screen.replace(id) {
                assert!(screen.cache.released(before));
            }
        }
        assert_eq!(screen.imports, POOL);
        assert_eq!(screen.destroyed(), Vec::<u32>::new());
    }

    #[test]
    fn a_new_generation_destroys_the_old_ones_buffers_each_only_once_released() {
        let mut screen = Screen::new();
        let (free, _) = screen.show(1, key(1, 0));
        let (shown, picture) = screen.show(1, key(1, 1));
        screen.cache.released(free);

        screen.show(1, key(2, 0));
        assert_eq!(screen.destroyed(), vec![free], "the one shown is kept");
        assert!(held(&picture));

        screen.show(1, key(2, 1));
        assert_eq!(screen.destroyed(), vec![free]);

        assert!(screen.cache.released(shown));
        assert_eq!(screen.destroyed(), vec![free, shown]);
        assert!(!held(&picture));
        assert!(!screen.cache.released(shown), "it is forgotten");
    }

    #[test]
    fn a_removed_sink_destroys_its_buffers_each_only_once_released_and_no_other_sinks() {
        let mut screen = Screen::new();
        let (free, _) = screen.show(1, key(1, 0));
        let (shown, _) = screen.show(1, key(1, 1));
        let (other, _) = screen.show(2, key(2, 0));
        screen.cache.released(free);
        screen.cache.released(other);

        screen.cache.retire_sink(SinkId(1));
        assert_eq!(screen.destroyed(), vec![free]);
        screen.cache.released(shown);
        assert_eq!(screen.destroyed(), vec![free, shown]);
        assert_eq!(screen.show(2, key(2, 0)).0, other, "still cached");
    }

    #[test]
    fn a_surface_shown_again_before_its_release_stays_held_until_its_last_showing_is_released() {
        let mut screen = Screen::new();
        // The release of the first showing is on its way when the surface is shown again.
        let (first, _) = screen.show(1, key(1, 0));
        let (between, _) = screen.show(1, key(1, 1));
        let (again, picture) = screen.show(1, key(1, 0));
        screen.cache.released(first);
        screen.cache.released(between);
        assert!(
            held(&picture),
            "the picture on the screen gave its surface back"
        );

        screen.show(1, key(2, 0));
        assert!(
            !screen.destroyed().contains(&again),
            "destroyed on the screen"
        );
        screen.cache.released(again);
        assert!(screen.destroyed().contains(&again));
        assert!(!held(&picture));
        assert_eq!(screen.imports, 4);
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

    /// The other end of the layer's socket: a compositor that shows nothing, and tells what it was
    /// asked for by reading the requests off the wire.
    struct Compositor {
        socket: UnixStream,
        unread: Vec<u8>,
        objects: HashMap<u32, &'static Interface>,
        requests: Vec<Request>,
    }

    /// One request: whose, which, and its arguments that are numbers (an object's or a new object's
    /// id among them), in their order.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Request {
        object: u32,
        interface: &'static str,
        name: &'static str,
        numbers: Vec<i32>,
    }

    impl Compositor {
        fn new(socket: UnixStream) -> Compositor {
            socket.set_nonblocking(true).unwrap();
            Compositor {
                socket,
                unread: Vec::new(),
                objects: HashMap::from([(1, WlDisplay::interface())]),
                requests: Vec::new(),
            }
        }

        /// Reads what the layer has written so far.
        fn read(&mut self) {
            let mut chunk = [0u8; 65536];
            while let Ok(n) = self.socket.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                self.unread.extend_from_slice(&chunk[..n]);
            }
            let mut at = 0;
            while self.unread.len() >= at + 8 {
                let word = |i: usize| {
                    u32::from_ne_bytes(self.unread[at + 4 * i..at + 4 * i + 4].try_into().unwrap())
                };
                let (object, size, opcode) = (word(0), (word(1) >> 16) as usize, word(1) & 0xffff);
                if self.unread.len() < at + size {
                    break;
                }
                let body: Vec<u32> = (2..size / 4).map(word).collect();
                at += size;
                self.request(object, opcode as usize, &body);
            }
            self.unread.drain(..at);
        }

        fn request(&mut self, object: u32, opcode: usize, body: &[u32]) {
            let interface = self.objects[&object];
            let desc = &interface.requests[opcode];
            let mut numbers = Vec::new();
            if interface.name == "wl_registry" {
                // name, interface (its length, then its bytes padded to words), version, new id.
                let bytes: Vec<u8> = body[2..].iter().flat_map(|w| w.to_ne_bytes()).collect();
                let bound = &bytes[..body[1] as usize - 1];
                let known: [&'static Interface; 6] = [
                    WlCompositor::interface(),
                    WlSubcompositor::interface(),
                    WpViewporter::interface(),
                    WlShm::interface(),
                    WpPresentation::interface(),
                    ZwpLinuxDmabufV1::interface(),
                ];
                let bound = known.into_iter().find(|i| i.name.as_bytes() == bound);
                self.objects.insert(
                    *body.last().unwrap(),
                    bound.expect("an interface bound here"),
                );
            } else {
                let mut words = body.iter();
                for argument in desc.signature {
                    match argument {
                        // It comes beside the bytes.
                        ArgumentType::Fd => continue,
                        ArgumentType::NewId => {
                            let id = *words.next().unwrap();
                            self.objects.insert(id, desc.child_interface.unwrap());
                            numbers.push(id as i32);
                        }
                        ArgumentType::Str(_) | ArgumentType::Array => unreachable!("none is sent"),
                        _ => numbers.push(*words.next().unwrap() as i32),
                    }
                }
            }
            self.requests.push(Request {
                object,
                interface: interface.name,
                name: desc.name,
                numbers,
            });
        }

        /// The requests named `name` to objects of `interface`, of those from the `from`th on.
        fn asked(&mut self, from: usize, interface: &str, name: &str) -> Vec<Request> {
            self.read();
            self.requests[from..]
                .iter()
                .filter(|r| r.interface == interface && r.name == name)
                .cloned()
                .collect()
        }

        /// The buffers attached from the `from`th request on; 0 is none.
        fn attached(&mut self, from: usize) -> Vec<i32> {
            let attaches = self.asked(from, "wl_surface", "attach");
            attaches.iter().map(|r| r.numbers[0]).collect()
        }

        fn release(&mut self, buffer: i32) {
            let message = [buffer as u32, 8 << 16];
            let bytes: Vec<u8> = message.iter().flat_map(|w| w.to_ne_bytes()).collect();
            self.socket.write_all(&bytes).unwrap();
        }

        fn seen(&mut self) -> usize {
            self.read();
            self.requests.len()
        }
    }

    /// Waits until `happened` says so, at most five seconds.
    fn until(what: &str, mut happened: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !happened() {
            assert!(Instant::now() < end, "not within 5 s: {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    impl Dispatch<WlRegistry, ()> for WaylandState {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    /// The layer on the software path (pictures in memory, shown in `wl_shm` buffers), with its
    /// thread, on the socket of a `Compositor`.
    fn software_layer(prepare: impl FnOnce(&mut WaylandState)) -> (WaylandVideoLayer, Compositor) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(ours).unwrap();
        let queue: EventQueue<WaylandState> = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let compositor: WlCompositor = registry.bind(1, 4, &qh, ());
        let subcompositor: WlSubcompositor = registry.bind(2, 1, &qh, ());
        let viewporter: WpViewporter = registry.bind(3, 1, &qh, ());
        let shm: WlShm = registry.bind(4, 1, &qh, ());
        let stats = Arc::new(AtomicStats::default());
        let feedback = Arc::new(Mutex::new(None));
        let mut state = WaylandState::new(stats.clone(), feedback.clone());
        prepare(&mut state);
        let parent = compositor.create_surface(&qh, ());
        let globals = Globals {
            compositor,
            subcompositor,
            viewporter,
            shm,
            dmabuf: None,
            presentation: None,
            color_mgr: None,
        };
        let layer = WaylandVideoLayer::start(
            conn,
            queue,
            state,
            globals,
            parent,
            1,
            Some(GpuDevice::software_only()),
            DecodeAdapter::System,
            SurfaceLayout::Linear,
            None,
        )
        .unwrap();
        (layer, Compositor::new(theirs))
    }

    /// Pictures in memory as a decoder hands them on, each in a surface of the pool whose leases
    /// it counts.
    struct Source {
        pool: UploadPool,
        size: (u32, u32),
        sent: u64,
    }

    impl Source {
        fn new(width: u32, height: u32) -> Source {
            let device = GpuDevice::software_only();
            Source {
                pool: UploadPool::new(&device, width, height, 30).unwrap(),
                size: (width, height),
                sent: 0,
            }
        }

        fn picture(&mut self, sink: SinkId) -> PresentedFrame {
            let (width, height) = self.size;
            let now = Instant::now();
            self.sent += 1;
            let picture = Nv12Picture::new(width, height).unwrap();
            PresentedFrame {
                frame: self.sent,
                presentation: now,
                timestamp_us: self.sent,
                picture: DecodedFrame {
                    sink,
                    surface: self.pool.upload(&picture).unwrap().unwrap(),
                    width,
                    height,
                    visible: Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    },
                    color: ColorDescription {
                        primaries: 1,
                        transfer: 1,
                        matrix: 1,
                        full_range: false,
                    },
                    key: true,
                    rtp_time: 0,
                    capture_time: None,
                    arrival: now,
                    decoded: now,
                    decode_time: Duration::ZERO,
                },
            }
        }
    }

    const TILE: TileId = TileId(1);
    const SINK: SinkId = SinkId(7);

    fn placed(visible: bool) -> TilePlacement {
        TilePlacement {
            rect: LogicalRect {
                x: 10.0,
                y: 54.0,
                width: 1260.0,
                height: 656.0,
            },
            scale: 1.0,
            visible,
            z_order: 0,
            fit: ScaleFit::Contain,
        }
    }

    /// A tile of `SINK` that shows the first picture of `source`: the buffer it is in.
    fn shown_tile(
        layer: &WaylandVideoLayer,
        compositor: &mut Compositor,
        source: &mut Source,
    ) -> i32 {
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the first picture is attached", || {
            !compositor.attached(0).is_empty()
        });
        compositor.attached(0)[0]
    }

    #[test]
    fn a_tile_shown_again_shows_the_picture_it_had_without_a_new_one() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let buffer = shown_tile(&layer, &mut compositor, &mut source);

        layer.place(TILE, placed(false));
        until("the hidden tile has no buffer", || {
            compositor.attached(0).last() == Some(&0)
        });
        compositor.release(buffer);
        until("the release is read", || {
            layer.stats().wl_buffer_releases == 1
        });
        let hidden = compositor.seen();

        layer.place(TILE, placed(true));
        until("a picture is attached again", || {
            !compositor.attached(hidden).is_empty()
        });
        assert!(layer.tile_content_size(TILE).is_some());
        until("it is counted", || layer.stats().frames_presented == 2);
        // Once: nothing more is attached while no picture comes.
        std::thread::sleep(Duration::from_millis(250));
        let attached = compositor.attached(hidden);
        assert!(attached.len() == 1 && attached[0] != 0, "{attached:?}");
    }

    #[test]
    fn a_hidden_tile_is_given_nothing_and_shows_the_newest_picture_once_shown() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        shown_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, placed(false));
        let hidden = compositor.seen();

        let mut newer = Source::new(96, 64);
        for _ in 0..5 {
            layer.send_frame(newer.picture(SINK), Instant::now());
        }
        until("only the newest picture is kept", || {
            source.pool.held() == 0 && newer.pool.held() == 1
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            compositor.attached(hidden).is_empty(),
            "nothing for a hidden tile"
        );
        assert_eq!(compositor.asked(hidden, "wl_shm", "create_pool"), []);
        assert_eq!(layer.stats().frames_presented, 1);

        layer.place(TILE, placed(true));
        until("a picture is attached again", || {
            !compositor.attached(hidden).is_empty()
        });
        let created = compositor.asked(hidden, "wl_shm_pool", "create_buffer");
        assert_eq!(created[0].numbers[2..4], [96, 64], "the newest one's size");
        assert_eq!(layer.tile_content_size(TILE), Some((96, 64)));
        until("it is counted", || layer.stats().frames_presented == 2);
        assert_eq!(newer.pool.held(), 1);
    }

    #[test]
    fn a_removed_sink_gives_back_the_picture_kept_for_its_hidden_tile() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        shown_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, placed(false));
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the newest picture is kept", || source.pool.held() == 1);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(source.pool.held(), 1);
        let hidden = compositor.seen();

        layer.sink_removed(SINK);
        until("it is given back", || source.pool.held() == 0);
        layer.place(TILE, placed(true));
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            compositor.attached(hidden).is_empty(),
            "there is nothing to show"
        );
    }

    #[test]
    fn every_shm_pool_is_destroyed_right_after_its_buffer_is_made() {
        let (layer, mut compositor) = software_layer(|_| {});
        shown_tile(&layer, &mut compositor, &mut Source::new(64, 48));
        layer.send_frame(Source::new(96, 64).picture(SINK), Instant::now());
        until("the second size is attached", || {
            compositor.attached(0).len() == 2
        });
        let pools = compositor.asked(0, "wl_shm", "create_pool");
        assert_eq!(pools.len(), 2);
        for pool in pools {
            let of_pool: Vec<&str> = compositor
                .requests
                .iter()
                .filter(|r| r.object == pool.numbers[0] as u32)
                .map(|r| r.name)
                .collect();
            assert_eq!(of_pool, ["create_buffer", "destroy"]);
        }
    }

    #[test]
    fn a_compositor_that_reads_nothing_for_a_while_is_not_taken_for_lost() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        shown_tile(&layer, &mut compositor, &mut source);
        // Moved until the socket takes no more: then the layer's thread finds it full too.
        let mut x = 0;
        until("the socket is full", || {
            for _ in 0..50 {
                x += 1;
                let mut placement = placed(true);
                placement.rect.x = (x % 200) as f32;
                placement.rect.width = 1000.0 + (x % 3) as f32;
                layer.place(TILE, placement);
            }
            let s = layer.shared.lock().unwrap();
            s.conn.flush().is_err()
        });
        layer.send_frame(source.picture(SINK), Instant::now());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(layer.needs_recovery(), None);

        let before = compositor.seen();
        until("the picture sent meanwhile is attached", || {
            !compositor.attached(before).is_empty() || compositor.attached(0).len() == 2
        });
        assert_eq!(layer.needs_recovery(), None);
    }

    #[test]
    fn a_conversion_under_way_holds_up_neither_place_nor_tile_content_size() {
        let (begun_tx, begun) = mpsc::channel();
        let (go_on, go_on_rx) = mpsc::channel::<()>();
        let (layer, mut compositor) = software_layer(|state| {
            state.during_conversion = Some(Box::new(move || {
                let _ = begun_tx.send(());
                // Not for ever: were the lock held, the calls below would wait for this.
                let _ = go_on_rx.recv_timeout(Duration::from_secs(2));
            }));
        });
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        layer.send_frame(Source::new(3840, 2160).picture(SINK), Instant::now());
        begun.recv_timeout(Duration::from_secs(5)).unwrap();

        // The quickest of several, so that a busy machine does not fail it: a held lock would
        // make every one of them wait.
        let mut quickest = Duration::MAX;
        let mut sizes = Vec::new();
        for n in 0..20 {
            let mut placement = placed(true);
            placement.rect.x = n as f32;
            let began = Instant::now();
            layer.place(TILE, placement);
            sizes.push(layer.tile_content_size(TILE));
            quickest = quickest.min(began.elapsed());
        }
        assert!(
            compositor.attached(0).is_empty(),
            "the conversion is still held"
        );
        assert!(quickest < Duration::from_millis(1), "{quickest:?}");
        assert_eq!(sizes, [None; 20], "nothing is shown yet");
        go_on.send(()).unwrap();
        until("the picture is attached", || {
            !compositor.attached(0).is_empty()
        });
    }

    #[test]
    fn a_tile_destroyed_during_its_conversion_takes_nothing_with_it() {
        let (begun_tx, begun) = mpsc::channel();
        let (go_on, go_on_rx) = mpsc::channel::<()>();
        let (layer, mut compositor) = software_layer(|state| {
            state.during_conversion = Some(Box::new(move || {
                let _ = begun_tx.send(());
                let _ = go_on_rx.recv_timeout(Duration::from_secs(2));
            }));
        });
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        let mut source = Source::new(640, 480);
        layer.send_frame(source.picture(SINK), Instant::now());
        begun.recv_timeout(Duration::from_secs(5)).unwrap();

        layer.unbind_tile(TILE);
        go_on.send(()).unwrap();
        let from = compositor.seen();
        // The same ids again: a tile of its own, which shows the sink's newest picture.
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        go_on.send(()).unwrap();
        until("the new tile has the picture", || {
            compositor.attached(from).iter().any(|&b| b != 0)
        });
        assert_eq!(layer.needs_recovery(), None);
        assert!(!layer.stats().panicked);
    }

    #[test]
    fn the_shown_picture_covers_the_hole_the_interface_leaves_for_it() {
        let (layer, mut compositor) = software_layer(|_| {});
        layer.bind_sink(TILE, SINK);
        let mut uncovered = Vec::new();
        for scale in [1.0f32, 1.25, 1.5, 1.67, 1.75, 2.0] {
            for n in 0..12u32 {
                let rect = LogicalRect {
                    x: 10.0 + n as f32 * 7.3,
                    y: 54.0 + n as f32 * 3.7,
                    width: 401.0 + n as f32 * 61.7,
                    height: 233.0 + n as f32 * 37.1,
                };
                layer.place(
                    TILE,
                    TilePlacement {
                        rect,
                        scale,
                        ..placed(true)
                    },
                );
                let from = compositor.seen();
                let (width, height) = [(64, 36), (36, 64), (64, 48)][n as usize % 3];
                layer.send_frame(Source::new(width, height).picture(SINK), Instant::now());
                until("the picture is attached", || {
                    !compositor.attached(from).is_empty()
                });
                let shown = *compositor.attached(from).last().unwrap();
                compositor.release(shown);
                let at = compositor.asked(0, "wl_subsurface", "set_position");
                let size = compositor.asked(0, "wp_viewport", "set_destination");
                let (at, size) = (&at.last().unwrap().numbers, &size.last().unwrap().numbers);
                let hole = crate::fit_logical_contain(rect, (width, height), scale);
                let most = [
                    at[0] as f32 - hole.x,
                    at[1] as f32 - hole.y,
                    hole.x + hole.width - (at[0] + size[0]) as f32,
                    hole.y + hole.height - (at[1] + size[1]) as f32,
                ]
                .into_iter()
                .fold(0.0, f32::max);
                if most > 0.0 {
                    uncovered.push((scale, n, most));
                }
            }
        }
        assert!(uncovered.is_empty(), "(scale, case, px): {uncovered:?}");
    }

    #[test]
    fn a_tile_hidden_during_its_conversion_is_given_the_picture_only_once_seen() {
        let (begun_tx, begun) = mpsc::channel();
        let (go_on, go_on_rx) = mpsc::channel::<()>();
        let (layer, mut compositor) = software_layer(|state| {
            state.during_conversion = Some(Box::new(move || {
                let _ = begun_tx.send(());
                let _ = go_on_rx.recv_timeout(Duration::from_secs(2));
            }));
        });
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        layer.send_frame(Source::new(640, 480).picture(SINK), Instant::now());
        begun.recv_timeout(Duration::from_secs(5)).unwrap();
        layer.place(TILE, placed(false));
        go_on.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(compositor.attached(0).is_empty());

        go_on.send(()).unwrap();
        layer.place(TILE, placed(true));
        until("the picture is attached", || {
            !compositor.attached(0).is_empty()
        });
        assert_eq!(compositor.asked(0, "wl_shm", "create_pool").len(), 1);
    }

    #[test]
    fn a_picture_that_came_before_its_tile_is_shown_in_it() {
        let (layer, mut compositor) = software_layer(|_| {});
        layer.send_frame(Source::new(64, 48).picture(SINK), Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        until("the picture is attached", || {
            !compositor.attached(0).is_empty()
        });
    }

    #[test]
    fn a_picture_that_finds_every_shm_buffer_taken_is_shown_at_the_first_release() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        shown_tile(&layer, &mut compositor, &mut source);
        for shown in 2..=3 {
            layer.send_frame(source.picture(SINK), Instant::now());
            until("the next picture is attached", || {
                compositor.attached(0).len() == shown
            });
        }
        layer.send_frame(source.picture(SINK), Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        let attached = compositor.attached(0);
        assert_eq!(attached.len(), 3, "the compositor has all three");

        compositor.release(attached[0]);
        until("the fourth is attached", || {
            compositor.attached(0).len() == 4
        });
        assert_eq!(compositor.attached(0)[3], attached[0]);
        assert_eq!(layer.stats().frames_failed, 0);
    }

    #[test]
    fn a_full_socket_is_waited_for_until_the_bound_and_only_another_error_is_a_lost_compositor() {
        let io = |kind: ErrorKind| Err(WaylandError::Io(kind.into()));
        let bound = Duration::from_millis(100);
        // What became of a flush that finds the socket full `full` times and then ends in `then`,
        // with 30 ms until the socket is told to be writable; and how long was waited.
        let flushed = |full: u32, then: ErrorKind| {
            let mut tries = 0;
            let mut waited = Duration::ZERO;
            let outcome = flush_waiting(
                bound,
                || {
                    tries += 1;
                    if tries <= full {
                        return io(ErrorKind::WouldBlock);
                    }
                    if then == ErrorKind::Other {
                        return Ok(());
                    }
                    io(then)
                },
                |most| {
                    let wait = most.min(Duration::from_millis(30));
                    waited += wait;
                    wait
                },
            );
            (outcome, waited.as_millis())
        };
        let succeeds = ErrorKind::Other;
        assert!(matches!(flushed(0, succeeds), (Flushed::All, 0)));
        assert!(matches!(flushed(3, succeeds), (Flushed::All, 90)));
        assert!(matches!(flushed(4, succeeds), (Flushed::All, 100)));
        assert!(matches!(flushed(5, succeeds), (Flushed::SocketFull, 100)));
        assert!(matches!(
            flushed(1000, succeeds),
            (Flushed::SocketFull, 100)
        ));
        assert!(matches!(
            flushed(2, ErrorKind::BrokenPipe),
            (Flushed::Lost(_), 60)
        ));
    }

    #[test]
    fn a_full_socket_whose_waits_end_at_once_is_not_tried_for_ever() {
        let mut tries = 0;
        let outcome = flush_waiting(
            Duration::from_millis(100),
            || {
                tries += 1;
                Err(WaylandError::Io(ErrorKind::WouldBlock.into()))
            },
            |_| Duration::ZERO,
        );
        assert!(matches!(outcome, Flushed::SocketFull));
        assert_eq!(tries, 101);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FakeDevice {
        Software,
        NvdecCpuBacked,
        Vaapi {
            layout: SurfaceLayout,
            vpp_xr24: bool,
            vpp_ar24: bool,
        },
    }

    impl FakeDevice {
        fn vaapi(layout: SurfaceLayout) -> Self {
            Self::Vaapi {
                layout,
                vpp_xr24: false,
                vpp_ar24: false,
            }
        }

        fn vaapi_vpp(layout: SurfaceLayout, vpp_xr24: bool, vpp_ar24: bool) -> Self {
            Self::Vaapi {
                layout,
                vpp_xr24,
                vpp_ar24,
            }
        }
    }

    impl DecodeDevice for FakeDevice {
        fn layout(&self) -> SurfaceLayout {
            match self {
                FakeDevice::Software | FakeDevice::NvdecCpuBacked => SurfaceLayout::Linear,
                FakeDevice::Vaapi { layout, .. } => *layout,
            }
        }

        fn outputs_cpu_frames(&self) -> bool {
            matches!(self, FakeDevice::Software | FakeDevice::NvdecCpuBacked)
        }

        fn supports_va_vpp_rgb(&self, format: VaRgbFormat) -> bool {
            match self {
                FakeDevice::Vaapi {
                    vpp_xr24, vpp_ar24, ..
                } => match format {
                    VaRgbFormat::Xr24 => *vpp_xr24,
                    VaRgbFormat::Ar24 => *vpp_ar24,
                },
                _ => false,
            }
        }
    }

    #[test]
    fn select_decode_device_honors_force_software_regardless_of_dmabuf_support() {
        for (has_nv12, has_xr24, has_ar24) in [
            (false, false, false),
            (true, true, true),
            (false, true, true),
        ] {
            let sel = select_decode_device(
                true,
                has_nv12,
                has_xr24,
                has_ar24,
                SurfaceLayout::DriverDefault,
                || FakeDevice::Software,
                || panic!("open_cpu_backed called when force_software is true"),
                |_| panic!("open_native called when force_software is true"),
                |_, _| panic!("init_vpp called when force_software is true"),
            );
            assert_eq!(sel.device, FakeDevice::Software);
            assert_eq!(sel.layout, SurfaceLayout::Linear);
            assert_eq!(sel.tier, PresentTier::WaylandShm);
            assert_eq!(sel.mode, DmaBufMode::ShmOnly);
            assert_eq!(sel.error, None);
        }
    }

    #[test]
    fn select_decode_device_uses_cpu_backed_device_when_compositor_lacks_any_dmabuf_format() {
        for expected in [FakeDevice::NvdecCpuBacked, FakeDevice::Software] {
            let sel = select_decode_device(
                false,
                false,
                false,
                false,
                SurfaceLayout::DriverDefault,
                || panic!("software_only called instead of open_cpu_backed"),
                || expected,
                |_| panic!("open_native called when compositor lacks DMA-BUF formats"),
                |_, _| panic!("init_vpp called when compositor lacks DMA-BUF formats"),
            );
            assert_eq!(sel.device, expected);
            assert_eq!(sel.layout, SurfaceLayout::Linear);
            assert_eq!(sel.tier, PresentTier::WaylandShm);
            assert_eq!(sel.mode, DmaBufMode::ShmOnly);
            assert_eq!(sel.error, None);
        }
    }

    #[test]
    fn select_decode_device_picks_shm_tier_for_cpu_frame_devices_and_dmabuf_tier_for_vaapi() {
        let nvdec = select_decode_device(
            false,
            true,
            true,
            true,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called on open_native Ok"),
            || panic!("open_cpu_backed called when compositor advertises NV12 DMA-BUF"),
            |_| Ok(FakeDevice::NvdecCpuBacked),
            |_, _| panic!("init_vpp called for direct NV12"),
        );
        assert_eq!(nvdec.device, FakeDevice::NvdecCpuBacked);
        assert_eq!(nvdec.layout, SurfaceLayout::Linear);
        assert_eq!(nvdec.tier, PresentTier::WaylandShm);
        assert_eq!(nvdec.mode, DmaBufMode::ShmOnly);
        assert_eq!(nvdec.error, None);

        let vaapi = select_decode_device(
            false,
            true,
            true,
            true,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called on open_native Ok"),
            || panic!("open_cpu_backed called when compositor advertises NV12 DMA-BUF"),
            |layout| Ok(FakeDevice::vaapi(layout)),
            |_, _| panic!("init_vpp called for direct NV12"),
        );
        assert_eq!(
            vaapi.device,
            FakeDevice::vaapi(SurfaceLayout::DriverDefault)
        );
        assert_eq!(vaapi.layout, SurfaceLayout::DriverDefault);
        assert_eq!(vaapi.tier, PresentTier::WaylandDmaBuf);
        assert_eq!(vaapi.mode, DmaBufMode::DirectNv12);
        assert_eq!(vaapi.error, None);

        let software = select_decode_device(
            false,
            true,
            false,
            false,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called on open_native Ok"),
            || panic!("open_cpu_backed called when compositor advertises NV12 DMA-BUF"),
            |_| Ok(FakeDevice::Software),
            |_, _| panic!("init_vpp called for direct NV12"),
        );
        assert_eq!(software.device, FakeDevice::Software);
        assert_eq!(software.layout, SurfaceLayout::Linear);
        assert_eq!(software.tier, PresentTier::WaylandShm);
        assert_eq!(software.mode, DmaBufMode::ShmOnly);
        assert_eq!(software.error, None);
    }

    #[test]
    fn select_decode_device_selects_vpp_xr24_or_ar24_when_nv12_is_absent() {
        let mut init_fmt = None;
        let xr24 = select_decode_device(
            false,
            false,
            true,
            true,
            SurfaceLayout::Linear,
            || panic!("software_only called"),
            || panic!("open_cpu_backed called"),
            |layout| Ok(FakeDevice::vaapi_vpp(layout, true, true)),
            |_, fmt| {
                init_fmt = Some(fmt);
                Ok(())
            },
        );
        assert_eq!(xr24.mode, DmaBufMode::VppRgb(VaRgbFormat::Xr24));
        assert_eq!(xr24.tier, PresentTier::WaylandDmaBuf);
        assert_eq!(xr24.layout, SurfaceLayout::DriverDefault);
        assert!(xr24.vpp_supported);
        assert_eq!(init_fmt, Some(VaRgbFormat::Xr24));

        let mut init_fmt = None;
        let ar24 = select_decode_device(
            false,
            false,
            false,
            true,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called"),
            || panic!("open_cpu_backed called"),
            |layout| Ok(FakeDevice::vaapi_vpp(layout, false, true)),
            |_, fmt| {
                init_fmt = Some(fmt);
                Ok(())
            },
        );
        assert_eq!(ar24.mode, DmaBufMode::VppRgb(VaRgbFormat::Ar24));
        assert_eq!(ar24.tier, PresentTier::WaylandDmaBuf);
        assert!(ar24.vpp_supported);
        assert_eq!(init_fmt, Some(VaRgbFormat::Ar24));
    }

    #[test]
    fn select_decode_device_falls_back_to_shm_when_vpp_unavailable_or_cpu_backed_or_init_fails() {
        let no_vpp = select_decode_device(
            false,
            false,
            true,
            false,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called instead of open_cpu_backed"),
            || FakeDevice::Software,
            |layout| Ok(FakeDevice::vaapi_vpp(layout, false, false)),
            |_, _| panic!("init_vpp called when unsupported"),
        );
        assert_eq!(no_vpp.mode, DmaBufMode::ShmOnly);
        assert_eq!(no_vpp.tier, PresentTier::WaylandShm);
        assert!(!no_vpp.vpp_supported);
        assert_eq!(no_vpp.error, None);

        let nvdec = select_decode_device(
            false,
            false,
            true,
            false,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called"),
            || panic!("open_cpu_backed called when open_native returned NVDEC"),
            |_| Ok(FakeDevice::NvdecCpuBacked),
            |_, _| panic!("init_vpp called for NVDEC"),
        );
        assert_eq!(nvdec.device, FakeDevice::NvdecCpuBacked);
        assert_eq!(nvdec.mode, DmaBufMode::ShmOnly);
        assert_eq!(nvdec.tier, PresentTier::WaylandShm);

        let init_err = select_decode_device(
            false,
            false,
            true,
            false,
            SurfaceLayout::DriverDefault,
            || panic!("software_only called instead of open_cpu_backed"),
            || FakeDevice::Software,
            |layout| Ok(FakeDevice::vaapi_vpp(layout, true, false)),
            |_, _| Err("vpp init failed".into()),
        );
        assert_eq!(init_err.mode, DmaBufMode::ShmOnly);
        assert_eq!(init_err.tier, PresentTier::WaylandShm);
        assert!(init_err.vpp_supported);
        assert_eq!(init_err.error.as_deref(), Some("vpp init failed"));
    }

    #[test]
    fn select_decode_device_falls_back_to_software_when_native_open_fails() {
        let sel = select_decode_device(
            false,
            true,
            false,
            false,
            SurfaceLayout::DriverDefault,
            || FakeDevice::Software,
            || panic!("open_cpu_backed called when compositor advertises NV12 DMA-BUF"),
            |_| Err("no VA display".into()),
            |_, _| panic!("init_vpp called when open_native failed"),
        );
        assert_eq!(sel.device, FakeDevice::Software);
        assert_eq!(sel.layout, SurfaceLayout::Linear);
        assert_eq!(sel.tier, PresentTier::WaylandShm);
        assert_eq!(sel.mode, DmaBufMode::ShmOnly);
        assert_eq!(sel.error.as_deref(), Some("no VA display"));
    }

    #[test]
    fn select_decode_device_with_real_gpu_device_without_dmabuf_uses_shm_tier() {
        let missing = DecodeAdapter::Named("/dev/dri/no-such-render-node".into());
        let sel = select_decode_device(
            false,
            false,
            false,
            false,
            SurfaceLayout::DriverDefault,
            GpuDevice::software_only,
            || GpuDevice::open_cpu_backed(&missing),
            |_| panic!("open_native called without DMA-BUF formats"),
            |_, _| panic!("init_vpp called without DMA-BUF formats"),
        );
        assert!(sel.device.is_cpu_only());
        assert!(sel.device.outputs_cpu_frames());
        assert_eq!(sel.layout, SurfaceLayout::Linear);
        assert_eq!(sel.tier, PresentTier::WaylandShm);
        assert_eq!(sel.mode, DmaBufMode::ShmOnly);
        assert_eq!(sel.error, None);
    }

    #[test]
    fn dmabuf_modifiers_for_filters_invalid_and_deduplicates() {
        let set: HashSet<(u32, u64)> = [
            (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_INVALID),
            (DRM_FORMAT_XRGB8888, 0x0200_0000_0000_0001),
            (DRM_FORMAT_XRGB8888, 0),
            (DRM_FORMAT_ARGB8888, 0),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            dmabuf_modifiers_for(&set, DRM_FORMAT_XRGB8888),
            vec![0, 0x0200_0000_0000_0001]
        );
        assert_eq!(
            dmabuf_modifiers_for(&set, DRM_FORMAT_NV12),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn plan_slot_action_reuses_recycles_resizes_and_waits_when_full() {
        #[derive(Clone, Copy)]
        struct FakeSlot {
            dims: (u32, u32),
            state: SlotState,
        }
        let plan =
            |slots: &[FakeSlot], w, h| plan_slot_action(slots, w, h, |s| s.dims, |s| s.state);

        let empty: Vec<FakeSlot> = Vec::new();
        assert_eq!(plan(&empty, 1280, 720), SlotAction::Grow);

        let one_shown = [FakeSlot {
            dims: (1280, 720),
            state: SlotState::Shown,
        }];
        assert_eq!(plan(&one_shown, 1280, 720), SlotAction::Grow);

        let one_free = [FakeSlot {
            dims: (1280, 720),
            state: SlotState::Free,
        }];
        assert_eq!(plan(&one_free, 1280, 720), SlotAction::Reuse(0));
        assert_eq!(plan(&one_free, 1920, 1080), SlotAction::Grow);

        let two_resized = [
            FakeSlot {
                dims: (1280, 720),
                state: SlotState::Shown,
            },
            FakeSlot {
                dims: (1280, 720),
                state: SlotState::Free,
            },
        ];
        assert_eq!(plan(&two_resized, 1920, 1080), SlotAction::Replace(1));

        let three_shown = [
            FakeSlot {
                dims: (1280, 720),
                state: SlotState::Shown,
            },
            FakeSlot {
                dims: (1280, 720),
                state: SlotState::Shown,
            },
            FakeSlot {
                dims: (1280, 720),
                state: SlotState::Shown,
            },
        ];
        assert_eq!(plan(&three_shown, 1280, 720), SlotAction::Full);
    }
}
