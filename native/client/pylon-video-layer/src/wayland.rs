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
//
// A tile's hide and its new size are asked for before the window's frame that goes with them is
// even painted. What a desynchronized subsurface is given shows at once, so for these the
// subsurface is synchronized: the compositor then holds them and applies them together with the
// next commit of the window, which is that frame (a position is held that way in either mode).
// Once the compositor has shown the frame, which a frame callback of the window tells, the
// subsurface is desynchronized again. So pictures wait for the window only from a change of their
// tile's place to the frame that shows it, and never otherwise.
//
// A sink goes before the window has heard of it, and until it has, it leaves the hole open: so the
// sink's last picture stays on its tile until the window hides the tile or takes it away, or the
// tile's next sink has a picture, but only for a short time, as it is a surface of the decoder's.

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
        wl_callback::{self, WlCallback},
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
    TileView, Unshown, VideoLayerConfig, VideoLayerError, VideoLayerStats, bind_bijection,
    color::{ColorMatrix, ColorRange, ResolvedColor, nv12_to_xrgb8888_strided, resolve_color},
    layout::{
        PhysicalRect, SourceCrop, clamp_source_crop, video_destination, video_destination_of_part,
    },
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

/// Maximum duration waited for a single synchronous Wayland import round-trip before giving up
/// so a stalled compositor can never deadlock shutdown.
const DISPATCH_DEADLINE: Duration = Duration::from_millis(500);

/// How long a tile's change waits for the window's frame, and how long the last picture of a sink
/// that is gone stays, both together when the one follows the other. A window that is not seen
/// draws no frame, and is not told of any it drew.
const WINDOW_FRAME_LIMIT: Duration = Duration::from_millis(250);

/// How long the layer's thread sleeps when nothing happens.
const MOST_SLEEP: Duration = Duration::from_millis(100);

/// Delay before re-attaching a kept picture after a viewport-only destination resize.
/// Live streams (30/60 fps) attach a fresh frame before this elapses and cancel it; frozen or
/// still streams re-attach a buffer so compositors such as Hyprland update the subsurface extent
/// when `wp_viewport.set_destination` changes without a new buffer.
const RESIZE_REATTACH_DELAY: Duration = Duration::from_millis(35);

/// A primed tile's initial probe box is at most a few pixels; jumping from that to a real tile
/// re-attaches immediately instead of waiting for `RESIZE_REATTACH_DELAY`.
const PRIMED_EXTENT_MAX: i32 = 8;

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

/// The first frame the window commits after it was asked for, by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowFrame(u64);

/// Since when a tile is synchronized, and until which frame of the window.
#[derive(Clone, Copy)]
struct Held {
    until: WindowFrame,
    since: Instant,
}

/// Whether the window has had its time since `since`.
fn overdue(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= WINDOW_FRAME_LIMIT
}

/// How long the layer's thread may sleep when something waits for the window since `oldest`.
fn longest_sleep(oldest: Option<Instant>, now: Instant) -> Duration {
    let left = oldest.map(|since| {
        (since + WINDOW_FRAME_LIMIT).saturating_duration_since(now) + Duration::from_millis(1)
    });
    left.unwrap_or(MOST_SLEEP).min(MOST_SLEEP)
}

/// What of a picture its buffer has.
#[derive(Clone, Copy)]
struct Attached {
    /// The picture's pixel that is the buffer's first.
    origin: (f64, f64),
    /// The buffer's.
    size: (u32, u32),
    /// What of it is shown when all of the tile is.
    whole: SourceCrop,
}

impl Attached {
    /// Whether this buffer covers the requested `crop` in picture coordinates.
    fn covers(&self, crop: SourceCrop) -> bool {
        const EPS: f64 = 0.5;
        let x0 = crop.x - self.origin.0;
        let y0 = crop.y - self.origin.1;
        let x1 = x0 + crop.width;
        let y1 = y0 + crop.height;
        x0 >= -EPS && y0 >= -EPS && x1 <= self.size.0 as f64 + EPS && y1 <= self.size.1 as f64 + EPS
    }
}

struct TileSurface {
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    color_surface: Option<WpColorRepresentationSurfaceV1>,
    color_applied: Option<ResolvedColor>,
    placement: Option<TilePlacement>,
    applied_dst: Option<PhysicalRect>,
    /// What of the attached buffer is shown.
    applied_source: Option<SourceCrop>,
    /// Of the buffer that is attached.
    attached: Option<Attached>,
    /// Destination `(width, height)` when the currently attached buffer was last attached.
    buffer_dst: Option<(i32, i32)>,
    /// True when the requested crop fell outside the attached pre-cropped buffer and the video
    /// thread should re-convert the retained picture.
    crop_dirty: bool,
    /// When to re-attach the kept picture if no new frame arrived after a destination resize.
    resize_reattach_at: Option<Instant>,
    last_visible: Option<Rect>,
    /// The sink whose picture is attached.
    showing: Option<SinkId>,
    /// Since when that sink is gone.
    ended: Option<Instant>,
    /// While the subsurface is synchronized.
    held: Option<Held>,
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
        self.ended = None;
        self.attached = None;
        self.buffer_dst = None;
        self.crop_dirty = false;
        self.resize_reattach_at = None;
        if self.showing.take().is_some() {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
        }
    }

    /// From here on what is committed to the surface shows with the window's next frame.
    fn hold(&mut self, until: WindowFrame, since: Instant) {
        if self.held.is_none() {
            self.subsurface.set_sync();
        }
        self.held = Some(Held { until, since });
    }

    /// What is committed shows at once again.
    fn let_go(&mut self) {
        if self.held.take().is_some() {
            self.subsurface.set_desync();
        }
    }

    fn destroy(mut self) {
        self.detach();
        if let Some(cs) = self.color_surface.take() {
            cs.destroy();
        }
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
    }

    /// Where a picture whose visible part is `visible` goes, and which part of it is shown.
    fn destination(
        &self,
        visible: Rect,
        inset: (f32, f32),
        underlap: i32,
    ) -> Option<(PhysicalRect, SourceCrop)> {
        let p = self.placement.filter(|_| self.seen())?;
        let (dst, crop) =
            video_destination_of_part(p.rect, p.scale, inset, visible, p.fit, underlap, p.part);
        (dst.width > 0 && dst.height > 0).then_some((dst, crop))
    }

    /// Which part of a picture whose visible part is `visible` is shown when all of the tile is:
    /// what a buffer needs to have for any part of the tile to be shown of it later.
    fn whole_crop(&self, visible: Rect, inset: (f32, f32), underlap: i32) -> Option<SourceCrop> {
        let p = self.placement.filter(|_| self.seen())?;
        let (dst, crop) = video_destination(p.rect, p.scale, inset, visible, p.fit, underlap);
        (dst.width > 0 && dst.height > 0).then_some(crop)
    }

    /// The part `crop` of the picture in the pixels of the buffer attached, inside of it.
    fn source_of(&self, crop: SourceCrop) -> Option<SourceCrop> {
        let attached = self.attached?;
        let moved = SourceCrop {
            x: crop.x - attached.origin.0,
            y: crop.y - attached.origin.1,
            ..crop
        };
        let (width, height) = attached.size;
        Some(clamp_source_crop(moved, width, height).unwrap_or(attached.whole))
    }

    fn set_source(&mut self, source: SourceCrop) {
        self.applied_source = Some(source);
        self.viewport
            .set_source(source.x, source.y, source.width, source.height);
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

    /// Drops free SHM and VPP buffer slots while the tile is hidden to reclaim memory.
    fn reclaim_hidden_slots(&mut self) {
        self.shm_slots.retain(|s| s.state != SlotState::Free);
        self.vpp_slots.retain(|s| s.state != SlotState::Free);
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

fn plan_shm_slot_action(slots: &[ShmSlot], width: u32, height: u32) -> SlotAction {
    let fits = |s: &ShmSlot| s.state == SlotState::Free && s.cap_w >= width && s.cap_h >= height;
    if let Some((idx, _)) = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| fits(s))
        .min_by_key(|(_, s)| u64::from(s.cap_w) * u64::from(s.cap_h))
    {
        return SlotAction::Reuse(idx);
    }
    if slots.len() >= 2
        && let Some(idx) = slots.iter().position(|s| s.state == SlotState::Free)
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
    /// Active written sub-rectangle dimensions.
    width: u32,
    height: u32,
    /// High-water backing capacity of the `wl_buffer` and `mmap` region.
    cap_w: u32,
    cap_h: u32,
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
    subcompositor: Option<WlSubcompositor>,
    viewporter: Option<WpViewporter>,
    color_mgr: Option<WpColorRepresentationManagerV1>,
    parent: WlSurface,
    qh: QueueHandle<WaylandState>,
    conn: Connection,
    underlap_logical: i32,
    client_inset: (f32, f32),
    tiles: BTreeMap<TileId, TileSurface>,
    /// Tiles that are gone and were on the screen: destroying a subsurface takes it off at once,
    /// so each stays until the window's frame without it is shown.
    leaving: Vec<TileSurface>,
    sink_to_tile: HashMap<SinkId, TileId>,
    tile_to_sink: HashMap<TileId, SinkId>,
    window_frames: u64,
}

// SAFETY: Wayland proxies are thread-safe to marshal under our mutex; the event queue is driven
// exclusively by the dedicated `pylon-video-wayland` thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn ensure_tile(&mut self, tile: TileId) -> Option<&mut TileSurface> {
        if !self.tiles.contains_key(&tile) {
            let (Some(subcompositor), Some(viewporter)) =
                (self.subcompositor.as_ref(), self.viewporter.as_ref())
            else {
                return None;
            };
            let surface = self.compositor.create_surface(&self.qh, ());
            let subsurface = subcompositor.get_subsurface(&surface, &self.parent, &self.qh, ());
            subsurface.place_below(&self.parent);
            subsurface.set_desync();
            let empty: WlRegion = self.compositor.create_region(&self.qh, ());
            surface.set_input_region(Some(&empty));
            empty.destroy();
            let viewport = viewporter.get_viewport(&surface, &self.qh, ());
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
                    applied_source: None,
                    attached: None,
                    buffer_dst: None,
                    crop_dirty: false,
                    resize_reattach_at: None,
                    last_visible: None,
                    showing: None,
                    ended: None,
                    held: None,
                    shm_slots: Vec::new(),
                    vpp_slots: Vec::new(),
                },
            );
            let _ = self.conn.flush();
        }
        self.tiles.get_mut(&tile)
    }

    /// Destroys bound extension globals owned by `Shared` so GPUI's shared `wl_display` does not
    /// accumulate zombie compositor objects across recoveries.
    fn destroy_globals(&mut self) {
        if let Some(sub) = self.subcompositor.take() {
            sub.destroy();
        }
        if let Some(vp) = self.viewporter.take() {
            vp.destroy();
        }
        if let Some(cm) = self.color_mgr.take() {
            cm.destroy();
        }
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

    /// Asks to be told when the compositor has shown the window's next frame.
    fn next_window_frame(&mut self) -> WindowFrame {
        self.window_frames += 1;
        let frame = WindowFrame(self.window_frames);
        self.parent.frame(&self.qh, frame);
        frame
    }

    /// The compositor has shown the window's frame `frame`: what was held for it is on the screen.
    /// A tile changed again since then waits for a later one.
    fn window_frame_shown(&mut self, frame: WindowFrame) {
        self.let_go_where(|held| held.until == frame);
    }

    /// Lets go of what has waited too long for the window; how many tiles that were.
    fn let_go_overdue(&mut self, now: Instant) -> u64 {
        let mut tiles = 0;
        for t in self.tiles.values_mut() {
            if t.ended.is_some_and(|since| overdue(since, now)) {
                t.let_go();
                t.detach();
                tiles += 1;
            }
        }
        if tiles > 0 {
            let _ = self.conn.flush();
        }
        tiles + self.let_go_where(|held| overdue(held.since, now))
    }

    /// Since when the one that has waited longest for the window waits.
    fn oldest_waiting(&self) -> Option<Instant> {
        let tiles = self.tiles.values().chain(&self.leaving);
        let waiting = tiles.flat_map(|t| [t.ended, t.held.map(|held| held.since)]);
        waiting.flatten().min()
    }

    /// Earliest pending resize re-attach deadline across visible tiles.
    fn next_reattach(&self) -> Option<Instant> {
        self.tiles
            .values()
            .filter(|t| t.seen())
            .filter_map(|t| t.resize_reattach_at)
            .min()
    }

    /// `sink` is gone. The picture of it on the screen stays until the window has the tile without
    /// it, for which it has the usual time.
    fn sink_gone(&mut self, sink: SinkId, now: Instant) {
        for t in self.tiles.values_mut() {
            if t.showing == Some(sink) {
                t.ended = Some(now);
            }
        }
    }

    fn let_go_where(&mut self, over: impl Fn(&Held) -> bool) -> u64 {
        let over = |t: &TileSurface| t.held.as_ref().is_some_and(&over);
        let mut tiles = 0;
        for t in self.tiles.values_mut().filter(|t| over(t)) {
            t.let_go();
            tiles += 1;
        }
        for t in self.leaving.extract_if(.., |t| over(t)) {
            t.destroy();
            tiles += 1;
        }
        if tiles > 0 {
            let _ = self.conn.flush();
        }
        tiles
    }

    /// Binds `tile` and `sink` with a strict 1-to-1 bijection. If `sink` moved from another tile
    /// while live, hides that old tile with the window and clears its live content association so
    /// stale geometry or content sizes never linger.
    fn bind_sink(&mut self, tile: TileId, sink: SinkId) {
        if self.ensure_tile(tile).is_none() {
            return;
        }
        if let Some(old_tile) =
            bind_bijection(&mut self.tile_to_sink, &mut self.sink_to_tile, tile, sink)
        {
            let clear_live = self
                .tiles
                .get(&old_tile)
                .is_some_and(|t| t.showing == Some(sink) && t.ended.is_none());
            if clear_live {
                self.hide_with_window(old_tile);
                if let Some(t) = self.tiles.get_mut(&old_tile) {
                    t.last_visible = None;
                }
            }
        }
    }

    /// Has the surface follow the tile's placement: at the window's next frame where that changes
    /// what is on the screen. Returns true when a pre-cropped buffer no longer covers the new crop
    /// and the video thread should be woken to re-convert the retained picture.
    fn apply_tile_geometry(&mut self, tile: TileId) -> bool {
        let (inset, underlap) = (self.client_inset, self.underlap_logical);
        let Some(t) = self.tiles.get_mut(&tile) else {
            return false;
        };
        if t.placement.is_none() {
            return false;
        }
        if !t.seen() {
            t.applied_dst = None;
            t.reclaim_hidden_slots();
            self.hide_with_window(tile);
            return false;
        }
        // Before the first picture there is nothing to scale, but pre-position the subsurface so
        // its initial commit lands at the tile origin rather than (0, 0).
        let Some(visible) = t.last_visible else {
            if let Some(p) = t.placement {
                t.subsurface.set_position(p.rect.x as i32, p.rect.y as i32);
            }
            return false;
        };
        let Some((dst, crop)) = t.destination(visible, inset, underlap) else {
            return false;
        };
        let moved = t.applied_dst != Some(dst);
        let resized = t.apply_destination(dst);
        if t.showing.is_none() {
            return false;
        }
        let crop_dirty = t.attached.is_some_and(|a| !a.covers(crop));
        if crop_dirty {
            t.crop_dirty = true;
        }
        let mut wake_reattach = false;
        let dst_size = (dst.width, dst.height);
        if t.buffer_dst != Some(dst_size) {
            let now = Instant::now();
            let from_primed = t
                .buffer_dst
                .is_some_and(|(w, h)| w <= PRIMED_EXTENT_MAX || h <= PRIMED_EXTENT_MAX);
            if from_primed {
                t.resize_reattach_at = Some(now);
                wake_reattach = true;
            } else if t.resize_reattach_at.is_none() {
                t.resize_reattach_at = Some(now + RESIZE_REATTACH_DELAY);
                wake_reattach = true;
            }
        } else {
            t.resize_reattach_at = None;
        }
        let source = t
            .source_of(crop)
            .filter(|source| t.applied_source != Some(*source));
        if let Some(source) = source {
            t.set_source(source);
        }
        if !resized && source.is_none() {
            return crop_dirty || wake_reattach;
        }
        // Another part of the picture where it already is leaves the window's hole as it is, and
        // waits for nothing.
        let frame = moved.then(|| self.next_window_frame());
        if let Some(t) = self.tiles.get_mut(&tile) {
            if let Some(frame) = frame {
                t.hold(frame, Instant::now());
            }
            t.surface.damage(0, 0, dst.width, dst.height);
            t.surface.commit();
        }
        crop_dirty || wake_reattach
    }

    /// Takes the picture off `tile`, if it has one, at the window's next frame.
    fn hide_with_window(&mut self, tile: TileId) {
        if self.tiles.get(&tile).is_none_or(|t| t.showing.is_none()) {
            return;
        }
        let frame = self.next_window_frame();
        if let Some(t) = self.tiles.get_mut(&tile) {
            // The picture of a sink that is gone has no more time for being hidden.
            t.hold(frame, t.ended.unwrap_or_else(Instant::now));
            t.detach();
        }
    }

    /// `sink`'s tile, if it has one.
    fn tile_of(&mut self, sink: SinkId) -> Option<&mut TileSurface> {
        self.tiles.get_mut(self.sink_to_tile.get(&sink)?)
    }

    fn view(&self, sink: SinkId, now: Instant) -> TileView {
        let tile = self.sink_to_tile.get(&sink);
        match tile.and_then(|tile| self.tiles.get(tile)) {
            Some(t) if t.seen() => TileView::Seen {
                empty: t.showing != Some(sink)
                    || t.crop_dirty
                    || t.resize_reattach_at.is_some_and(|at| at <= now),
            },
            _ => TileView::Unseen,
        }
    }

    /// Attaches `buffer`, all of whose pixels are new, with a picture of `sink`, and moves and scales
    /// the tile to it. False when the tile is not seen any more.
    fn show(
        &mut self,
        sink: SinkId,
        buffer: &WlBuffer,
        attached: Attached,
        visible: Rect,
        feedback: Option<(&WpPresentation, FeedbackMeta)>,
    ) -> bool {
        let Some(tile_id) = self.sink_to_tile.get(&sink).copied() else {
            return false;
        };
        let (inset, underlap, qh) = (self.client_inset, self.underlap_logical, self.qh.clone());
        let hold = {
            let Some(t) = self.tiles.get_mut(&tile_id) else {
                return false;
            };
            let Some((dst, crop)) = t.destination(visible, inset, underlap) else {
                return false;
            };
            let was_showing = t.showing.is_some();
            let resized = t.apply_destination(dst);
            // Re-send `set_destination` alongside `attach` when re-attaching after a viewport-only
            // resize so compositors like Hyprland update the subsurface bounding box atomically.
            if !resized && t.buffer_dst != Some((dst.width, dst.height)) {
                t.viewport.set_destination(dst.width, dst.height);
            }
            t.last_visible = Some(visible);
            t.surface.attach(Some(buffer), 0, 0);
            t.surface
                .damage_buffer(0, 0, attached.size.0 as i32, attached.size.1 as i32);
            t.attached = Some(attached);
            t.buffer_dst = Some((dst.width, dst.height));
            t.crop_dirty = false;
            t.resize_reattach_at = None;
            t.set_source(t.source_of(crop).unwrap_or(attached.whole));
            if let Some((presentation, meta)) = feedback {
                presentation.feedback(&t.surface, &qh, meta);
            }
            t.showing = Some(sink);
            t.ended = None;
            was_showing && resized
        };
        // Hold mid-stream destination resizes until the window's next commit so letterbox or
        // pillarbox bands repaint before the shrunk subsurface becomes visible.
        let frame = hold.then(|| self.next_window_frame());
        if let Some(t) = self.tiles.get_mut(&tile_id) {
            if let Some(frame) = frame {
                t.hold(frame, Instant::now());
            }
            t.surface.commit();
        }
        true
    }

    /// Forgets `tile`; what it shows goes with the window's next frame.
    fn remove_tile(&mut self, tile: TileId) {
        if let Some(sink) = self.tile_to_sink.remove(&tile)
            && self.sink_to_tile.get(&sink) == Some(&tile)
        {
            self.sink_to_tile.remove(&sink);
        }
        self.hide_with_window(tile);
        if let Some(t) = self.tiles.remove(&tile) {
            if t.held.is_some() {
                self.leaving.push(t);
            } else {
                t.destroy();
            }
            let _ = self.conn.flush();
        }
    }

    fn destroy_all(&mut self) {
        self.sink_to_tile.clear();
        self.tile_to_sink.clear();
        let tiles = std::mem::take(&mut self.tiles).into_values();
        for t in tiles.chain(self.leaving.drain(..)) {
            t.destroy();
        }
        let _ = self.conn.flush();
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
const MAX_INFLIGHT_BUFFERS_PER_SINK: usize = 3;

struct BufferCache<B, P> {
    /// By the buffers' protocol ids.
    buffers: HashMap<u32, CachedBuffer<B, P>>,
    /// The pool generation of each sink's newest picture.
    sink_generation: HashMap<SinkId, u64>,
}

struct CachedBuffer<B, P> {
    buffer: B,
    sink: SinkId,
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

    fn inflight_for_sink(&self, sink: SinkId) -> usize {
        self.buffers
            .values()
            .filter(|cached| cached.sink == sink && cached.shown.is_some())
            .count()
    }

    fn can_hold(&self, sink: SinkId) -> bool {
        self.inflight_for_sink(sink) < MAX_INFLIGHT_BUFFERS_PER_SINK
    }

    fn prune_duplicate_idle(&mut self, key: BufferKey, keep_max: usize) {
        let mut kept = 0usize;
        self.buffers.retain(|_, cached| {
            if cached.key != key || cached.shown.is_some() || cached.retired {
                return true;
            }
            if kept < keep_max {
                kept += 1;
                true
            } else {
                cached.buffer.destroy();
                false
            }
        });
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

    fn insert(&mut self, sink: SinkId, key: BufferKey, buffer: B) {
        self.prune_duplicate_idle(key, 0);
        self.buffers.insert(
            buffer.protocol_id(),
            CachedBuffer {
                buffer,
                sink,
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
        let key = cached.key;
        let retired = cached.retired;
        cached.shown = None;
        if retired {
            cached.buffer.destroy();
            self.buffers.remove(&id);
        } else {
            self.prune_duplicate_idle(key, 1);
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

#[derive(Clone, Debug, Default)]
struct DmabufTranche {
    target_device: Option<u64>,
    formats: Vec<(u32, u64)>,
}

/// Selects advertised DMA-BUF `(fourcc, modifier)` pairs for `active_dev`, falling back to
/// `main_device` when no tranche matches `active_dev`, and to legacy v3 formats when no v4
/// tranches are present.
fn filter_tranche_formats(
    tranches: &[DmabufTranche],
    active_dev: Option<u64>,
    main_device: Option<u64>,
    legacy_formats: &HashSet<(u32, u64)>,
) -> HashSet<(u32, u64)> {
    if tranches.is_empty() {
        return legacy_formats.clone();
    }
    let collect_for = |dev: u64| -> HashSet<(u32, u64)> {
        tranches
            .iter()
            .filter(|t| t.target_device == Some(dev))
            .flat_map(|t| t.formats.iter().copied())
            .collect()
    };
    if let Some(dev) = active_dev {
        let matched = collect_for(dev);
        if !matched.is_empty() {
            return matched;
        }
    }
    if let Some(dev) = main_device {
        let matched = collect_for(dev);
        if !matched.is_empty() {
            return matched;
        }
    }
    if active_dev.is_none() && main_device.is_none() {
        return tranches
            .iter()
            .flat_map(|t| t.formats.iter().copied())
            .collect();
    }
    HashSet::new()
}

struct WaylandState {
    stats: Arc<AtomicStats>,
    feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    formats: HashSet<(u32, u64)>,
    legacy_formats: HashSet<(u32, u64)>,
    format_table: Vec<(u32, u64)>,
    current_tranche: DmabufTranche,
    tranches: Vec<DmabufTranche>,
    main_device: Option<u64>,
    active_dev_t: Option<u64>,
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
            legacy_formats: HashSet::new(),
            format_table: Vec::new(),
            current_tranche: DmabufTranche::default(),
            tranches: Vec::new(),
            main_device: None,
            active_dev_t: None,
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

    fn finalize_dmabuf_formats(&mut self) {
        self.formats = filter_tranche_formats(
            &self.tranches,
            self.active_dev_t,
            self.main_device,
            &self.legacy_formats,
        );
    }

    fn supports_color_repr(&self, color: ResolvedColor) -> Option<(WpCoefficients, WpRange)> {
        let coeffs = match color.matrix {
            ColorMatrix::Bt709 => WpCoefficients::Bt709,
            ColorMatrix::Bt601 => WpCoefficients::Bt601,
            ColorMatrix::Bt2020 => WpCoefficients::Bt2020,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepDownOutcome {
    /// Switch presentation mode in place on the live layer without recovery backoff.
    SwitchTo(DmaBufMode),
    /// No further hardware DMA-BUF path remains; trigger immediate fallback to software decode.
    FallbackToSoftware,
}

fn step_down_on_import_refusal(
    current: DmaBufMode,
    vpp_candidate: Option<VaRgbFormat>,
    frame_has_cpu_nv12: bool,
) -> StepDownOutcome {
    match current {
        DmaBufMode::DirectNv12 => {
            if let Some(fmt) = vpp_candidate {
                StepDownOutcome::SwitchTo(DmaBufMode::VppRgb(fmt))
            } else if frame_has_cpu_nv12 {
                StepDownOutcome::SwitchTo(DmaBufMode::ShmOnly)
            } else {
                StepDownOutcome::FallbackToSoftware
            }
        }
        DmaBufMode::VppRgb(_) => {
            if frame_has_cpu_nv12 {
                StepDownOutcome::SwitchTo(DmaBufMode::ShmOnly)
            } else {
                StepDownOutcome::FallbackToSoftware
            }
        }
        DmaBufMode::ShmOnly => StepDownOutcome::FallbackToSoftware,
    }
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
    shutdown_requested: Arc<AtomicBool>,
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

        // SAFETY: `wl_surface_ptr` is GPUI's live wl_surface on this display.
        let parent_id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), wl_surface_ptr.cast()) }
                .map_err(|e| VideoLayerError::InitFailed(format!("parent wl_surface id: {e}")))?;
        let parent = WlSurface::from_id(&conn, parent_id)
            .map_err(|e| VideoLayerError::InitFailed(format!("parent wl_surface proxy: {e}")))?;

        let dmabuf: Option<ZwpLinuxDmabufV1> = globals
            .bind(&qh, 4..=4, ())
            .or_else(|_| globals.bind(&qh, 3..=3, ()))
            .ok();
        let dmabuf_feedback: Option<ZwpLinuxDmabufFeedbackV1> = dmabuf
            .as_ref()
            .filter(|d| d.version() >= 4)
            .map(|d| d.get_surface_feedback(&parent, &qh, ()));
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
        state.active_dev_t = match &adapter {
            DecodeAdapter::Named(path) => {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(path).ok().map(|m| m.rdev())
            }
            _ => None,
        };
        state.finalize_dmabuf_formats();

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
        let (gpu_device, layout, initial_tier, initial_mode) = (
            Some(selection.device),
            selection.layout,
            selection.tier,
            selection.mode,
        );

        stats.set_tier(initial_tier);
        stats.set_adapter(format!("{adapter}"));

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
            initial_mode,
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
        initial_mode: DmaBufMode,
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
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared {
            compositor,
            subcompositor: Some(subcompositor),
            viewporter: Some(viewporter),
            color_mgr,
            parent,
            qh: qh.clone(),
            conn: conn.clone(),
            underlap_logical,
            client_inset: (0.0, 0.0),
            tiles: BTreeMap::new(),
            leaving: Vec::new(),
            sink_to_tile: HashMap::new(),
            tile_to_sink: HashMap::new(),
            window_frames: 0,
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
        let thread_shutdown = shutdown_requested.clone();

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
                        initial_mode,
                        vpp,
                        thread_shutdown,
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
            shutdown_requested,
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
        s.bind_sink(tile, sink);
        // Its newest picture may have come before its tile.
        wake_eventfd(&self.wake);
    }

    fn unbind_tile(&self, tile: TileId) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.remove_tile(tile);
    }

    fn place(&self, tile: TileId, placement: TilePlacement) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let (z_changed, unhidden) = {
            let Some(t) = s.ensure_tile(tile) else {
                return;
            };
            let z_changed = t.placement.is_none_or(|p| p.z_order != placement.z_order);
            let was_seen = t.seen();
            t.placement = Some(placement);
            (z_changed, t.seen() && !was_seen)
        };
        if z_changed {
            s.restack_tiles();
        }
        let crop_dirty = s.apply_tile_geometry(tile);
        let _ = s.conn.flush();
        if unhidden || crop_dirty {
            // The video thread has the picture to show or re-convert for it.
            wake_eventfd(&self.wake);
        }
    }

    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)> {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = s.tiles.get(&tile)?;
        let shown = t.showing?;
        if s.tile_to_sink.get(&tile) != Some(&shown) {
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
        let mut wake = false;
        for id in ids {
            wake |= s.apply_tile_geometry(id);
        }
        let _ = s.conn.flush();
        if wake {
            wake_eventfd(&self.wake);
        }
    }

    fn commit_deferred(&self) {
        // The compositor itself applies what place() asked for with the window's commit. This call
        // says only that the window was drawn, not that its picture has reached the compositor.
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

    fn record_recovered(&self) {
        self.stats.record_recovered();
    }

    fn stats(&self) -> VideoLayerStats {
        self.stats.snapshot()
    }

    fn shutdown(&self) {
        if self.shutdown_called.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shutdown_requested.store(true, Ordering::Release);
        let _ = self.tx.send(Msg::Shutdown);
        wake_eventfd(&self.wake);
        if let Some(handle) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.destroy_all();
        s.destroy_globals();
        let _ = s.conn.flush();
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
    mut mode: DmaBufMode,
    mut vpp: Option<VaVppRgb>,
    shutdown_requested: Arc<AtomicBool>,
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
                    s.sink_gone(sink, Instant::now());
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

        let overdue = {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            s.let_go_overdue(Instant::now())
        };
        stats
            .placements_overdue
            .fetch_add(overdue, Ordering::Relaxed);

        // While the compositor takes no more, a picture shown would only be one more request in
        // line; the newest ones are shown once it reads again.
        if !socket_full {
            let due = {
                let now = Instant::now();
                let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                pictures.due(now, |sink| s.view(sink, now))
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
                    gpu_device.as_ref(),
                    &mut mode,
                    &mut vpp,
                    &wake,
                    &shutdown_requested,
                );
                match outcome {
                    PresentOutcome::Shown => pictures.shown(due.sink),
                    // Tried again at the event that makes it possible: a buffer's release or the
                    // tile's next placement.
                    PresentOutcome::NotNow => pictures.postpone(due.sink, None),
                    // Mode stepped down in place: keep this frame due for immediate retry.
                    PresentOutcome::RetryInPlace => {
                        pictures.postpone(due.sink, Some(Instant::now()))
                    }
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

        let sleep = {
            let now = Instant::now();
            let s = shared.lock().unwrap_or_else(|e| e.into_inner());
            let mut sleep = longest_sleep(s.oldest_waiting(), now);
            if let Some(at) = s.next_reattach() {
                let wait = at.saturating_duration_since(now) + Duration::from_millis(1);
                sleep = sleep.min(wait);
            }
            sleep
        };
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
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, sleep.as_millis() as libc::c_int) };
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

    // Unmap subsurfaces BEFORE returning VA surface leases via `state.imported.clear()`, then
    // destroy all bound extension globals before the final flush.
    {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.destroy_all();
    }
    state.imported.clear();
    drop(vpp);
    {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.destroy_globals();
    }
    if let Some(d) = dmabuf {
        d.destroy();
    }
    if let Some(p) = presentation {
        p.destroy();
    }
    let _ = conn.flush();
    tracing::info!(stats = ?stats.snapshot(), "the video layer's thread ends");
}

/// What became of a picture that was due.
enum PresentOutcome {
    Shown,
    /// There is no buffer or no visible tile for it at the moment.
    NotNow,
    /// Presentation stepped down in place (for example DirectNv12 -> VaVppRgb); retry now.
    RetryInPlace,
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

/// Dispatches Wayland events with a bounded poll deadline watching both `display_fd` and `wake`
/// so a stalled compositor can never deadlock `shutdown()`'s thread join.
fn dispatch_waiting(
    conn: &Connection,
    queue: &mut EventQueue<WaylandState>,
    state: &mut WaylandState,
    wake: &OwnedFd,
    shutdown_requested: &AtomicBool,
    deadline: Instant,
) -> Result<(), DispatchError> {
    let display_fd = conn.backend().poll_fd().as_raw_fd();
    loop {
        if shutdown_requested.load(Ordering::Acquire) {
            return Err(DispatchError::Backend(WaylandError::Io(
                std::io::Error::new(ErrorKind::Interrupted, "shutdown requested"),
            )));
        }
        let mut need_pollout = false;
        if let Err(err) = conn.flush() {
            if would_block(&err) {
                need_pollout = true;
            } else {
                return Err(DispatchError::Backend(err));
            }
        }
        let dispatched = queue.dispatch_pending(state)?;
        if dispatched > 0 {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(DispatchError::Backend(WaylandError::Io(
                std::io::Error::new(ErrorKind::TimedOut, "wayland dispatch deadline exceeded"),
            )));
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let remaining_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, i32::MAX as u128) as libc::c_int;
        let mut fds = [
            libc::pollfd {
                fd: display_fd,
                events: if need_pollout {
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
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, remaining_ms) };
        if rc < 0 {
            drop(guard);
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(DispatchError::Backend(WaylandError::Io(err)));
        }
        if rc == 0 {
            drop(guard);
            return Err(DispatchError::Backend(WaylandError::Io(
                std::io::Error::new(ErrorKind::TimedOut, "wayland dispatch deadline exceeded"),
            )));
        }
        if (fds[0].revents & (libc::POLLERR | libc::POLLHUP)) != 0 {
            drop(guard);
            return Err(DispatchError::Backend(WaylandError::Io(
                std::io::Error::new(ErrorKind::BrokenPipe, "wayland display hung up"),
            )));
        }
        if (fds[0].revents & libc::POLLIN) != 0 {
            guard.read().map_err(DispatchError::Backend)?;
            queue.dispatch_pending(state)?;
            return Ok(());
        }
        drop(guard);
        if (fds[1].revents & libc::POLLIN) != 0 {
            let mut val = 0u64;
            // SAFETY: reads 8 bytes from our eventfd.
            unsafe {
                libc::read(wake.as_raw_fd(), (&raw mut val).cast(), 8);
            }
            if shutdown_requested.load(Ordering::Acquire) {
                return Err(DispatchError::Backend(WaylandError::Io(
                    std::io::Error::new(ErrorKind::Interrupted, "shutdown requested"),
                )));
            }
        }
    }
}

/// Attempts to step down in place when a compositor refuses a DMA-BUF import (or a modifier is
/// unsupported). Returns `PresentOutcome::RetryInPlace` if `VaVppRgb` or CPU `wl_shm` can handle
/// the frame immediately, or `PresentOutcome::Failed` after setting `recovery_reason` to trigger
/// immediate software fallback.
#[allow(clippy::too_many_arguments)]
fn handle_import_refusal(
    state: &mut WaylandState,
    shared: &Arc<Mutex<Shared>>,
    gpu_device: Option<&GpuDevice>,
    mode: &mut DmaBufMode,
    vpp: &mut Option<VaVppRgb>,
    frame_has_cpu_nv12: bool,
    stats: &AtomicStats,
    recovery_reason: &Mutex<Option<String>>,
    msg: String,
) -> PresentOutcome {
    let vpp_candidate = gpu_device.and_then(|dev| {
        if dev.outputs_cpu_frames() {
            return None;
        }
        let has_xr24 = state
            .formats
            .iter()
            .any(|&(fmt, _)| fmt == DRM_FORMAT_XRGB8888);
        let has_ar24 = state
            .formats
            .iter()
            .any(|&(fmt, _)| fmt == DRM_FORMAT_ARGB8888);
        [
            has_xr24.then_some(VaRgbFormat::Xr24),
            has_ar24.then_some(VaRgbFormat::Ar24),
        ]
        .into_iter()
        .flatten()
        .find(|&fmt| dev.supports_va_vpp_rgb(fmt))
    });

    match step_down_on_import_refusal(*mode, vpp_candidate, frame_has_cpu_nv12) {
        StepDownOutcome::SwitchTo(DmaBufMode::VppRgb(fmt)) => {
            if let Some(dev) = gpu_device {
                match VaVppRgb::new(dev, fmt) {
                    Ok(ctx) => {
                        tracing::warn!(
                            ?fmt,
                            reason = %msg,
                            "DMA-BUF NV12 import refused; stepping down to VA-API VPP RGB in place"
                        );
                        state.imported.clear();
                        *vpp = Some(ctx);
                        *mode = DmaBufMode::VppRgb(fmt);
                        stats.set_last_error(msg);
                        return PresentOutcome::RetryInPlace;
                    }
                    Err(err) => {
                        tracing::warn!(%err, ?fmt, "VA-API VPP RGB step-down init failed");
                    }
                }
            }
            // Fall through to software / SHM fallback when VPP initialization fails.
            state.imported.clear();
            *vpp = None;
            *mode = DmaBufMode::ShmOnly;
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            stats.set_last_error(msg.clone());
            if frame_has_cpu_nv12 {
                return PresentOutcome::RetryInPlace;
            }
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
            PresentOutcome::Failed
        }
        StepDownOutcome::SwitchTo(DmaBufMode::ShmOnly) => {
            tracing::warn!(
                reason = %msg,
                "DMA-BUF import refused; stepping down to wl_shm in place"
            );
            state.imported.clear();
            *vpp = None;
            {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                for t in s.tiles.values_mut() {
                    t.vpp_slots.clear();
                }
            }
            *mode = DmaBufMode::ShmOnly;
            stats.set_last_error(msg);
            PresentOutcome::RetryInPlace
        }
        StepDownOutcome::SwitchTo(DmaBufMode::DirectNv12) | StepDownOutcome::FallbackToSoftware => {
            tracing::warn!(reason = %msg, "DMA-BUF import refused with no hardware fallback");
            state.imported.clear();
            *vpp = None;
            *mode = DmaBufMode::ShmOnly;
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            stats.set_last_error(msg.clone());
            *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
            PresentOutcome::Failed
        }
    }
}

/// Applies or clears `wp_color_representation_surface_v1` metadata on `t` so unsupported
/// `(matrix, range)` pairs never leave stale color metadata attached to a surface.
fn apply_or_clear_color_surface(
    t: &mut TileSurface,
    color_mgr: Option<&WpColorRepresentationManagerV1>,
    color: ResolvedColor,
    color_repr: Option<(WpCoefficients, WpRange)>,
    qh: &QueueHandle<WaylandState>,
) {
    if let (Some(mgr), Some((coeffs, range))) = (color_mgr, color_repr) {
        if t.color_applied != Some(color) {
            let cs = t
                .color_surface
                .get_or_insert_with(|| mgr.get_surface(&t.surface, qh, ()));
            cs.set_coefficients_and_range(coeffs, range);
            t.color_applied = Some(color);
        }
    } else if let Some(cs) = t.color_surface.take() {
        cs.destroy();
        t.color_applied = None;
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
    gpu_device: Option<&GpuDevice>,
    mode: &mut DmaBufMode,
    vpp: &mut Option<VaVppRgb>,
    wake: &OwnedFd,
    shutdown_requested: &AtomicBool,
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
    let color = resolve_color(picture.color, coded_w, coded_h);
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
        let whole = s
            .tile_of(sink)
            .and_then(|t| t.whole_crop(visible, inset, underlap));
        let Some(crop) = whole else {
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

        let (buffer, memory, cap_w) = {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = s.tile_of(sink) else {
                return PresentOutcome::NotNow;
            };
            match acquire_shm_slot(t, crop_w as u32, crop_h as u32, shm, qh) {
                Ok(Some(slot)) => {
                    slot.state = SlotState::Filling;
                    (slot.buffer.clone(), slot.memory.clone(), slot.cap_w)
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
        // SAFETY: the memory is `cap_w * cap_h * 4` writable bytes, mapped while `memory` is
        // held; only this thread writes into it, and the compositor does not have its buffer.
        let pixels = unsafe { std::slice::from_raw_parts_mut(memory.ptr, memory.len) };
        nv12_to_xrgb8888_strided(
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
            (cap_w as usize) * 4,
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
        let attached = Attached {
            origin: (crop_x as f64, crop_y as f64),
            size: (crop_w as u32, crop_h as u32),
            whole: SourceCrop {
                x: 0.0,
                y: 0.0,
                width: crop_w as f64,
                height: crop_h as f64,
            },
        };
        let shown = s.show(sink, &buffer, attached, visible, feedback(false));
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
        stats.set_tier(PresentTier::WaylandShm);
        stats.count_shown(handout.is_none());
        return PresentOutcome::Shown;
    }

    // Path B1: VA-API VPP NV12 -> XR24/AR24 DMA-BUF zero-copy presentation into a per-tile ring.
    if let Some(vpp_ctx) = vpp.as_ref() {
        let outcome = present_vpp_rgb(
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
            vpp_ctx,
            wake,
            shutdown_requested,
        );
        if matches!(outcome, PresentOutcome::Failed)
            && recovery_reason
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                .is_some_and(|r| r.contains("refused") || r.contains("does not advertise"))
        {
            let msg = recovery_reason
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_default();
            return handle_import_refusal(
                state,
                shared,
                gpu_device,
                mode,
                vpp,
                false,
                stats,
                recovery_reason,
                msg,
            );
        }
        return outcome;
    }

    // Path B2: VA-API NV12 DMA-BUF zero-copy import cached by BufferKey.
    let key = picture.surface.buffer_key();
    state
        .imported
        .note_sink_generation(sink, key.pool_generation);

    if !state.imported.can_hold(sink) {
        return PresentOutcome::NotNow;
    }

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
            return handle_import_refusal(
                state,
                shared,
                gpu_device,
                mode,
                vpp,
                false,
                stats,
                recovery_reason,
                msg,
            );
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
        let deadline = Instant::now() + DISPATCH_DEADLINE;
        while state.created_buffer.is_none() {
            if let Err(err) =
                dispatch_waiting(conn, queue, state, wake, shutdown_requested, deadline)
            {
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
                state.imported.insert(sink, key, buffer.clone());
                unused = Some(buffer);
            }
            _ => {
                let msg = format!("compositor refused DMA-BUF import (modifier {modifier:#x})");
                return handle_import_refusal(
                    state,
                    shared,
                    gpu_device,
                    mode,
                    vpp,
                    false,
                    stats,
                    recovery_reason,
                    msg,
                );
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
        apply_or_clear_color_surface(t, color_mgr.as_ref(), color, color_repr, qh);
        let full_visible = SourceCrop {
            x: visible.x as f64,
            y: visible.y as f64,
            width: visible.width as f64,
            height: visible.height as f64,
        };
        let attached = Attached {
            origin: (0.0, 0.0),
            size: (coded_w, coded_h),
            whole: clamp_source_crop(full_visible, coded_w, coded_h).unwrap_or(crop),
        };
        if !s.show(sink, &buffer, attached, visible, feedback(true)) {
            return PresentOutcome::NotNow;
        }
    }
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
    wake: &OwnedFd,
    shutdown_requested: &AtomicBool,
) -> PresentOutcome {
    let vis_w = visible.width.min(coded_w.saturating_sub(visible.x));
    let vis_h = visible.height.min(coded_h.saturating_sub(visible.y));
    if vis_w == 0 || vis_h == 0 {
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        return PresentOutcome::Failed;
    }
    let clipped_visible = Rect {
        x: visible.x,
        y: visible.y,
        width: vis_w,
        height: vis_h,
    };

    let action = {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = s.tile_of(sink).filter(|t| t.seen()) else {
            return PresentOutcome::NotNow;
        };
        let planned = plan_slot_action(
            &t.vpp_slots,
            vis_w,
            vis_h,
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
            let surface = match vpp.alloc_surface(vis_w, vis_h, &modifiers) {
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
                vis_w as i32,
                vis_h as i32,
                fourcc,
                zwp_linux_buffer_params_v1::Flags::empty(),
            );
            state.created_buffer = None;
            let deadline = Instant::now() + DISPATCH_DEADLINE;
            while state.created_buffer.is_none() {
                if let Err(err) =
                    dispatch_waiting(conn, queue, state, wake, shutdown_requested, deadline)
                {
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
                width: vis_w,
                height: vis_h,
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

    let bt709 = color.matrix != ColorMatrix::Bt601;
    let full_range = color.range == ColorRange::Full;
    if let Err(err) = vpp.blit_rect(src_surface, clipped_visible, &surface, bt709, full_range) {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = s.tile_of(sink).and_then(|t| t.vpp_slot(&buffer)) {
            slot.state = SlotState::Free;
        }
        stats.frames_failed.fetch_add(1, Ordering::Relaxed);
        let msg = format!("VPP RGB blit failed: {err}");
        stats.set_last_error(msg.clone());
        *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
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
    let attached_whole = SourceCrop {
        x: 0.0,
        y: 0.0,
        width: vis_w as f64,
        height: vis_h as f64,
    };
    let attached = Attached {
        origin: (clipped_visible.x as f64, clipped_visible.y as f64),
        size: (vis_w, vis_h),
        whole: clamp_source_crop(attached_whole, vis_w, vis_h).unwrap_or(crop),
    };
    let shown = s.show(sink, &buffer, attached, clipped_visible, feedback);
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
    stats.set_tier(PresentTier::WaylandDmaBuf);
    stats.count_shown(handout.is_none());
    PresentOutcome::Shown
}

/// A slot able to hold `width` by `height` that the compositor does not have; none while it has
/// them all. Smaller resizes reuse existing high-water backing memory without reallocating.
fn acquire_shm_slot<'a>(
    tile: &'a mut TileSurface,
    width: u32,
    height: u32,
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
) -> Result<Option<&'a mut ShmSlot>, String> {
    let action = plan_shm_slot_action(&tile.shm_slots, width, height);
    let slots = &mut tile.shm_slots;
    let idx = match action {
        SlotAction::Reuse(idx) => {
            slots[idx].width = width;
            slots[idx].height = height;
            idx
        }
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

/// Validates dimensions and computes `(width, height, stride, pool_size, len_bytes)` for a
/// `wl_shm` `XRGB8888` buffer before allocating a memfd or calling `wl_shm.create_pool`.
fn shm_buffer_layout(width: u32, height: u32) -> Result<(i32, i32, i32, i32, usize), String> {
    if width == 0 || height == 0 {
        return Err("wl_shm dimensions must be positive".to_string());
    }
    let width_i32 =
        i32::try_from(width).map_err(|_| "wl_shm width exceeds i32::MAX".to_string())?;
    let height_i32 =
        i32::try_from(height).map_err(|_| "wl_shm height exceeds i32::MAX".to_string())?;
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "wl_shm stride overflow".to_string())?;
    let stride_i32 =
        i32::try_from(stride).map_err(|_| "wl_shm stride exceeds i32::MAX".to_string())?;
    let len = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "wl_shm size overflow".to_string())?;
    let pool_len_i32 =
        i32::try_from(len).map_err(|_| "wl_shm size exceeds i32::MAX".to_string())?;
    Ok((width_i32, height_i32, stride_i32, pool_len_i32, len))
}

fn create_shm_slot(
    width: u32,
    height: u32,
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
) -> Result<ShmSlot, String> {
    let (width_i32, height_i32, stride_i32, pool_len_i32, len) = shm_buffer_layout(width, height)?;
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
    let pool = shm.create_pool(fd.as_fd(), pool_len_i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width_i32,
        height_i32,
        stride_i32,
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
        cap_w: width,
        cap_h: height,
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

fn instant_from_clock_ns(clk_id: u32, tv_sec: u64, tv_nsec: u32) -> Instant {
    let now = Instant::now();
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes to local timespec.
    if unsafe { libc::clock_gettime(clk_id as libc::clockid_t, &raw mut ts) } != 0 {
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
                let entry = (format, ((modifier_hi as u64) << 32) | (modifier_lo as u64));
                state.legacy_formats.insert(entry);
                state.formats.insert(entry);
            }
            zwp_linux_dmabuf_v1::Event::Format { format } => {
                let entry = (format, DRM_FORMAT_MOD_INVALID);
                state.legacy_formats.insert(entry);
                state.formats.insert(entry);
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
            zwp_linux_dmabuf_feedback_v1::Event::TrancheTargetDevice { device } => {
                if device.len() >= 8 {
                    state.current_tranche.target_device =
                        Some(u64::from_ne_bytes(device[..8].try_into().unwrap()));
                } else if device.len() == 4 {
                    state.current_tranche.target_device =
                        Some(u32::from_ne_bytes(device[..4].try_into().unwrap()) as u64);
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                for &chunk in indices.as_chunks::<2>().0 {
                    let idx = u16::from_ne_bytes(chunk) as usize;
                    if let Some(&pair) = state.format_table.get(idx) {
                        state.current_tranche.formats.push(pair);
                    }
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone => {
                let tranche = std::mem::take(&mut state.current_tranche);
                state.tranches.push(tranche);
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => {
                state.finalize_dmabuf_formats();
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
            if let Some(wake) = &state.wake {
                wake_eventfd(wake);
            }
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
                        if !t.seen() {
                            t.reclaim_hidden_slots();
                        }
                        break;
                    }
                    if let Some(slot) = t.vpp_slot(buffer) {
                        if slot.state == SlotState::Shown {
                            slot.state = SlotState::Free;
                            freed = true;
                        }
                        if !t.seen() {
                            t.reclaim_hidden_slots();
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

impl Dispatch<WlCallback, WindowFrame> for WaylandState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        frame: &WindowFrame,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(shared) = &state.shared
        {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            s.window_frame_shown(*frame);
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
                let presented = match state.clock_id {
                    Some(clk_id) => instant_from_clock_ns(clk_id, tv_sec, tv_nsec),
                    None => Instant::now(),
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
    use crate::{LogicalRect, Part, ScaleFit};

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
                self.cache.insert(sink, key, buffer.clone());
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
        /// How many of the window's frame callbacks were answered.
        frames_told: usize,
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
                frames_told: 0,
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

        /// Tells that the window's frames committed so far were shown, each asked-for one once.
        fn frames_shown(&mut self) {
            self.read();
            let window = self.window();
            let mut asked = Vec::new();
            let mut committed = 0;
            for r in self.requests.iter().filter(|r| r.object == window) {
                match r.name {
                    "frame" => asked.push(r.numbers[0]),
                    "commit" => committed = asked.len(),
                    _ => {}
                }
            }
            for &callback in &asked[self.frames_told.min(committed)..committed] {
                let message = [callback as u32, 12 << 16, 0];
                let bytes: Vec<u8> = message.iter().flat_map(|w| w.to_ne_bytes()).collect();
                self.socket.write_all(&bytes).unwrap();
            }
            self.frames_told = self.frames_told.max(committed);
        }

        /// The window's surface: the first one made.
        fn window(&self) -> u32 {
            let mut made = self.requests.iter().filter(|r| r.name == "create_surface");
            made.next().unwrap().numbers[0] as u32
        }

        /// What the screen shows of the `n`th tile made, by the protocol's rules for a surface
        /// under another: a synchronized one's commits, and in either mode its position, are
        /// applied with the parent's next commit.
        fn on_screen(&mut self, n: usize) -> OnScreen {
            let made = self.asked(0, "wl_subcompositor", "get_subsurface");
            let ids: Vec<u32> = made[n].numbers.iter().map(|&id| id as u32).collect();
            let (subsurface, surface, parent) = (ids[0], ids[1], ids[2]);
            let viewports = self.asked(0, "wp_viewporter", "get_viewport");
            let of_surface = viewports.iter().find(|r| r.numbers[1] as u32 == surface);
            let viewport = of_surface.unwrap().numbers[0] as u32;

            let mut shown = OnScreen::default();
            let (mut pending, mut committed, mut position) = (shown, shown, shown.at);
            let mut synchronized = true;
            for r in &self.requests {
                let apply = match (r.object, r.name) {
                    (o, "attach") if o == surface => {
                        pending.buffer = r.numbers[0];
                        false
                    }
                    (o, "set_destination") if o == viewport => {
                        pending.size = (r.numbers[0], r.numbers[1]);
                        false
                    }
                    (o, "commit") if o == surface => {
                        committed = pending;
                        !synchronized
                    }
                    (o, "set_position") if o == subsurface => {
                        position = (r.numbers[0], r.numbers[1]);
                        false
                    }
                    (o, "set_sync") if o == subsurface => {
                        synchronized = true;
                        false
                    }
                    (o, "set_desync") if o == subsurface => {
                        synchronized = false;
                        true
                    }
                    (o, "commit") if o == parent => {
                        shown.at = position;
                        true
                    }
                    (o, "destroy") if o == subsurface => return OnScreen::default(),
                    _ => false,
                };
                if apply {
                    (shown.buffer, shown.size) = (committed.buffer, committed.size);
                }
            }
            shown
        }
    }

    /// A tile as it is seen: `buffer` is 0 where there is no picture.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct OnScreen {
        buffer: i32,
        size: (i32, i32),
        at: (i32, i32),
    }

    /// The window's own frame is committed, as the interface does once it has painted it.
    fn window_draws(layer: &WaylandVideoLayer) {
        let s = layer.shared.lock().unwrap();
        s.parent.commit();
        s.conn.flush().unwrap();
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
            DmaBufMode::ShmOnly,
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
            part: Part::WHOLE,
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

    /// `shown_tile` with the window drawn since and nothing held any more.
    fn settled_tile(
        layer: &WaylandVideoLayer,
        compositor: &mut Compositor,
        source: &mut Source,
    ) -> OnScreen {
        let buffer = shown_tile(layer, compositor, source);
        window_draws(layer);
        let shown = compositor.on_screen(0);
        assert_eq!(shown.buffer, buffer);
        assert_eq!(compositor.asked(0, "wl_subsurface", "set_sync"), []);
        shown
    }

    /// Another place and another size.
    fn placed_elsewhere(by: f32) -> TilePlacement {
        let mut placement = placed(true);
        placement.rect.x += by;
        placement.rect.width -= by;
        placement.rect.height -= by;
        placement
    }

    #[test]
    fn a_hidden_tiles_picture_stays_on_the_screen_until_the_window_draws_its_next_frame() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let shown = settled_tile(&layer, &mut compositor, &mut source);

        layer.place(TILE, placed(false));
        layer.commit_deferred();
        assert_eq!(compositor.attached(0).last(), Some(&0), "it is asked for");
        assert_eq!(compositor.on_screen(0), shown);
        window_draws(&layer);
        assert_eq!(compositor.on_screen(0).buffer, 0);
    }

    #[test]
    fn a_tiles_new_size_and_place_show_with_the_windows_next_frame_and_so_does_a_picture_between() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let mut shown = settled_tile(&layer, &mut compositor, &mut source);
        for by in [200.0, 40.0, 350.0] {
            let from = compositor.seen();
            layer.place(TILE, placed_elsewhere(by));
            assert_eq!(compositor.on_screen(0), shown);
            layer.send_frame(source.picture(SINK), Instant::now());
            until("the picture is attached", || {
                !compositor.attached(from).is_empty()
            });
            assert_eq!(compositor.on_screen(0), shown);

            window_draws(&layer);
            let now = compositor.on_screen(0);
            assert_eq!(now.buffer, compositor.attached(from)[0]);
            assert_ne!(now.size, shown.size);
            assert_ne!(now.at, shown.at);
            compositor.release(shown.buffer);
            shown = now;
        }
        assert_eq!(layer.stats().placements_overdue, 0);
    }

    #[test]
    fn pictures_show_without_the_window_while_their_tile_stays_where_it_is() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let mut shown = settled_tile(&layer, &mut compositor, &mut source);
        for _ in 0..20 {
            // Every frame of the window places its tiles anew.
            layer.place(TILE, placed(true));
            layer.send_frame(source.picture(SINK), Instant::now());
            until("the picture is on the screen", || {
                compositor.on_screen(0).buffer != shown.buffer
            });
            compositor.release(shown.buffer);
            shown = compositor.on_screen(0);
        }
        assert_eq!(compositor.asked(0, "wl_subsurface", "set_sync"), []);
    }

    #[test]
    fn a_tile_that_only_moves_does_not_make_its_pictures_wait() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        let mut placement = placed(true);
        placement.rect.x += 100.0;
        layer.place(TILE, placement);
        assert_eq!(compositor.on_screen(0), shown);
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the picture is on the screen", || {
            compositor.on_screen(0).buffer != shown.buffer
        });
        assert_eq!(compositor.on_screen(0).at, shown.at);
        window_draws(&layer);
        assert_eq!(compositor.on_screen(0).at, (shown.at.0 + 100, shown.at.1));
        assert_eq!(compositor.asked(0, "wl_subsurface", "set_sync"), []);
    }

    #[test]
    fn once_the_windows_frame_is_shown_pictures_need_no_window_again() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        settled_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, placed_elsewhere(100.0));
        window_draws(&layer);
        let shown = compositor.on_screen(0);
        let from = compositor.seen();
        compositor.frames_shown();
        until("the tile is let go of", || {
            compositor.asked(from, "wl_subsurface", "set_desync").len() == 1
        });
        assert_eq!(compositor.on_screen(0), shown);
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the picture is on the screen", || {
            compositor.on_screen(0).buffer != shown.buffer
        });
        assert_eq!(layer.stats().placements_overdue, 0);
    }

    #[test]
    fn a_tile_changed_again_waits_for_the_frame_of_its_last_change() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        settled_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, placed_elsewhere(100.0));
        window_draws(&layer);
        let first = compositor.on_screen(0);
        // The word that the first frame was shown comes when the tile has changed once more.
        layer.place(TILE, placed(false));
        compositor.frames_shown();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(compositor.on_screen(0), first);
        window_draws(&layer);
        assert_eq!(compositor.on_screen(0).buffer, 0);
        assert_eq!(layer.stats().placements_overdue, 0);
    }

    #[test]
    fn a_window_that_draws_nothing_does_not_hold_up_its_tiles_for_ever() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, placed_elsewhere(100.0));
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the picture is on the screen", || {
            compositor.on_screen(0).buffer != shown.buffer
        });
        assert_ne!(compositor.on_screen(0).size, shown.size);
        until("it is counted", || layer.stats().placements_overdue == 1);
    }

    #[test]
    fn a_tile_taken_away_is_destroyed_once_the_window_is_shown_without_it() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        layer.unbind_tile(TILE);
        assert_eq!(compositor.on_screen(0), shown);
        window_draws(&layer);
        assert_eq!(compositor.on_screen(0).buffer, 0);
        assert_eq!(compositor.asked(0, "wl_subsurface", "destroy"), []);
        compositor.frames_shown();
        until("the tile is destroyed", || {
            compositor.asked(0, "wl_subsurface", "destroy").len() == 1
        });

        // One that shows nothing goes at once.
        layer.bind_sink(TILE, SINK);
        layer.unbind_tile(TILE);
        assert_eq!(compositor.asked(0, "wl_subsurface", "destroy").len(), 2);
        assert_eq!(layer.stats().placements_overdue, 0);
    }

    fn oldest_waiting(layer: &WaylandVideoLayer) -> Option<Instant> {
        layer.shared.lock().unwrap().oldest_waiting()
    }

    /// `SINK` goes; since when its last picture waits for the window.
    fn sink_ends(layer: &WaylandVideoLayer) -> Instant {
        layer.sink_removed(SINK);
        until("the layer has heard of it", || {
            oldest_waiting(layer).is_some()
        });
        oldest_waiting(layer).unwrap()
    }

    #[test]
    fn the_last_picture_of_a_sink_that_is_gone_stays_until_the_window_draws_without_its_tile() {
        for taken_away in [false, true] {
            let (layer, mut compositor) = software_layer(|_| {});
            let mut source = Source::new(64, 48);
            let shown = settled_tile(&layer, &mut compositor, &mut source);
            sink_ends(&layer);
            // A frame the window draws before it has heard of it still has the hole.
            window_draws(&layer);
            assert_eq!(compositor.on_screen(0), shown);
            assert!(layer.tile_content_size(TILE).is_some());

            if taken_away {
                layer.unbind_tile(TILE);
            } else {
                layer.place(TILE, placed(false));
            }
            assert_eq!(compositor.on_screen(0), shown);
            window_draws(&layer);
            assert_eq!(compositor.on_screen(0).buffer, 0);
            assert_eq!(layer.stats().placements_overdue, 0);
        }
    }

    #[test]
    fn the_last_picture_of_a_sink_that_is_gone_is_taken_off_when_the_window_leaves_it_there() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        let ended = sink_ends(&layer);
        assert_eq!(compositor.on_screen(0), shown);
        until("it is taken off", || compositor.on_screen(0).buffer == 0);
        assert!(ended.elapsed() >= WINDOW_FRAME_LIMIT);
        assert_eq!(layer.tile_content_size(TILE), None);
        until("it is counted", || layer.stats().placements_overdue == 1);
        assert_eq!(oldest_waiting(&layer), None);
    }

    #[test]
    fn hiding_the_tile_of_a_sink_that_is_gone_gives_its_picture_no_more_time() {
        for taken_away in [false, true] {
            let (layer, mut compositor) = software_layer(|_| {});
            let mut source = Source::new(64, 48);
            settled_tile(&layer, &mut compositor, &mut source);
            let ended = sink_ends(&layer);
            std::thread::sleep(Duration::from_millis(20));
            if taken_away {
                layer.unbind_tile(TILE);
            } else {
                layer.place(TILE, placed(false));
            }
            assert_eq!(oldest_waiting(&layer), Some(ended));
            until("it is taken off", || compositor.on_screen(0).buffer == 0);
        }
    }

    #[test]
    fn a_new_sinks_picture_shows_at_once_in_the_place_of_the_last_one_of_a_sink_that_is_gone() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        sink_ends(&layer);
        let next = SinkId(8);
        layer.bind_sink(TILE, next);
        assert_eq!(compositor.on_screen(0), shown);
        assert_eq!(
            layer.tile_content_size(TILE),
            None,
            "the window leaves no hole for what may go any time"
        );

        layer.send_frame(source.picture(next), Instant::now());
        until("the new picture is on the screen", || {
            let now = compositor.on_screen(0).buffer;
            now != shown.buffer && now != 0
        });
        assert_eq!(layer.tile_content_size(TILE), Some((64, 48)));
        assert_eq!(oldest_waiting(&layer), None);
        let now = compositor.on_screen(0);
        std::thread::sleep(WINDOW_FRAME_LIMIT + MOST_SLEEP);
        assert_eq!(compositor.on_screen(0), now);
        assert_eq!(layer.stats().placements_overdue, 0);
    }

    #[test]
    fn nothing_is_kept_of_a_sink_that_goes_while_its_tile_is_hidden() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        settled_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, placed(false));
        window_draws(&layer);
        compositor.frames_shown();
        until("the tile is let go of", || oldest_waiting(&layer).is_none());
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the newest picture is kept", || source.pool.held() == 1);
        let hidden = compositor.seen();
        layer.sink_removed(SINK);
        until("it is given back", || source.pool.held() == 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(oldest_waiting(&layer), None);
        assert_eq!(compositor.seen(), hidden, "nothing is asked for");
    }

    #[test]
    fn the_thread_wakes_when_the_windows_time_is_over() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(longest_sleep(None, now), MOST_SLEEP);
        assert_eq!(longest_sleep(Some(now), now), MOST_SLEEP);
        let since = now - (WINDOW_FRAME_LIMIT - ms(30));
        assert_eq!(longest_sleep(Some(since), now), ms(31));
        assert_eq!(longest_sleep(Some(now - ms(900)), now), ms(1));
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

    /// The tile where it was, showing a part of itself that is `size` as wide and high.
    fn zoomed(x: f32, y: f32, size: f32) -> TilePlacement {
        TilePlacement {
            part: Part {
                x,
                y,
                w: size,
                h: size,
            },
            ..placed(true)
        }
    }

    impl Compositor {
        /// The sources asked for from the `from`th request on, in 256ths of a pixel. Each must lie
        /// inside the last buffer attached, or the connection would end with it.
        fn sources(&mut self, from: usize) -> Vec<[i32; 4]> {
            self.read();
            let mut sizes = HashMap::new();
            let (mut buffer, mut source) = ((0, 0), None);
            let mut asked = Vec::new();
            for (n, r) in self.requests.iter().enumerate() {
                match (r.interface, r.name) {
                    ("wl_shm_pool", "create_buffer") => {
                        sizes.insert(r.numbers[0], (r.numbers[2], r.numbers[3]));
                    }
                    ("wl_surface", "attach") if r.numbers[0] != 0 => buffer = sizes[&r.numbers[0]],
                    ("wp_viewport", "set_source") => {
                        let crop: [i32; 4] = r.numbers[..4].try_into().unwrap();
                        source = Some(crop);
                        if n >= from {
                            asked.push(crop);
                        }
                    }
                    ("wl_surface", "commit") => {
                        if let Some([x, y, width, height]) = source {
                            assert!(x >= 0 && y >= 0 && width > 0 && height > 0, "{source:?}");
                            assert!(x + width <= buffer.0 * 256, "{source:?} of {buffer:?}");
                            assert!(y + height <= buffer.1 * 256, "{source:?} of {buffer:?}");
                        }
                    }
                    _ => {}
                }
            }
            asked
        }
    }

    #[test]
    fn a_part_of_a_tile_shows_at_once_and_without_a_new_picture() {
        let (layer, mut compositor) = software_layer(|_| {});
        // As wide for its height as the tile: there is no black edge.
        let mut source = Source::new(1260, 656);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        let from = compositor.seen();
        layer.place(TILE, zoomed(0.5, 0.25, 0.5));
        assert_eq!(
            compositor.sources(from),
            [[630 * 256, 164 * 256, 630 * 256, 328 * 256]]
        );
        assert_eq!(compositor.asked(from, "wl_surface", "commit").len(), 1);
        assert_eq!(compositor.on_screen(0), shown, "in the same place");
        for (interface, name) in [
            ("wl_subsurface", "set_sync"),
            ("wl_surface", "frame"),
            ("wl_surface", "attach"),
            ("wp_viewport", "set_destination"),
        ] {
            assert_eq!(compositor.asked(from, interface, name), [], "{name}");
        }

        // The next picture shows the same part, and the whole comes back without one.
        layer.send_frame(source.picture(SINK), Instant::now());
        until("the picture is attached", || {
            !compositor.attached(from).is_empty()
        });
        let sources = compositor.sources(from);
        assert_eq!(sources.last(), sources.first());
        layer.place(TILE, placed(true));
        assert_eq!(
            compositor.sources(from).last(),
            Some(&[0, 0, 1260 * 256, 656 * 256])
        );
        assert_eq!(layer.stats().placements_overdue, 0);
    }

    #[test]
    fn a_part_that_moves_the_pictures_edge_shows_with_the_windows_next_frame() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 64);
        let shown = settled_tile(&layer, &mut compositor, &mut source);
        layer.place(TILE, zoomed(0.0, 0.0, 0.5));
        assert_eq!(compositor.on_screen(0), shown);
        window_draws(&layer);
        let now = compositor.on_screen(0);
        assert_ne!((now.at, now.size), (shown.at, shown.size));
        compositor.sources(0);
    }

    #[test]
    fn a_tile_shown_whole_asks_for_nothing_when_it_is_placed_again() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        settled_tile(&layer, &mut compositor, &mut source);
        let from = compositor.seen();
        for _ in 0..3 {
            layer.place(TILE, placed(true));
        }
        assert_eq!(compositor.seen(), from);
    }

    #[test]
    fn no_zoom_pan_size_or_picture_asks_for_a_source_outside_the_buffer() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut sources = [
            Source::new(64, 48),
            Source::new(126, 66),
            Source::new(30, 90),
        ];
        settled_tile(&layer, &mut compositor, &mut sources[0]);
        let from = compositor.seen();
        let mut random = 0x2545_f491_u32;
        let mut below = |n: u32| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 8) % n
        };
        for _ in 0..400 {
            let size = 0.8_f32.powi(below(10) as i32);
            let (x, y) = (below(100) as f32 / 99.0, below(100) as f32 / 99.0);
            let mut placement = zoomed(x, y, size);
            placement.fit = [ScaleFit::Contain, ScaleFit::Cover][below(2) as usize];
            placement.rect.width -= below(300) as f32 * 1.3;
            placement.visible = below(12) > 0;
            layer.place(TILE, placement);
            window_draws(&layer);
            if below(4) == 0 {
                let picture = sources[below(3) as usize].picture(SINK);
                layer.send_frame(picture, Instant::now());
                std::thread::sleep(Duration::from_millis(1));
                for buffer in compositor.attached(from).iter().rev().skip(1).take(2) {
                    if *buffer != 0 {
                        compositor.release(*buffer);
                    }
                }
            }
            compositor.frames_shown();
        }
        assert!(compositor.sources(from).len() > 100);
    }

    #[test]
    fn shm_buffer_layout_rejects_zero_and_i32_overflowing_dimensions() {
        assert!(shm_buffer_layout(0, 100).is_err());
        assert!(shm_buffer_layout(100, 0).is_err());
        // stride fits i32, total byte length exceeds i32::MAX.
        assert!(shm_buffer_layout(24_000, 24_000).is_err());
        // width itself exceeds i32::MAX.
        assert!(shm_buffer_layout((i32::MAX as u32) + 1, 1).is_err());
        // height itself exceeds i32::MAX.
        assert!(shm_buffer_layout(1, (i32::MAX as u32) + 1).is_err());
        // stride overflows i32 while fitting u32.
        assert!(shm_buffer_layout(1 << 29, 1).is_err());
        // Normal HD frame succeeds with exact byte counts.
        assert_eq!(
            shm_buffer_layout(1920, 1080),
            Ok((1920, 1080, 7680, 1920 * 1080 * 4, 1920 * 1080 * 4))
        );
    }

    #[test]
    fn rebinding_a_sink_to_another_tile_preserves_bijection_and_clears_old_live_size() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(64, 48);
        let t1 = TileId(1);
        let t2 = TileId(2);
        let s7 = SinkId(7);
        let s8 = SinkId(8);

        layer.bind_sink(t1, s7);
        layer.place(t1, placed(true));
        layer.send_frame(source.picture(s7), Instant::now());
        until("t1 shows s7", || !compositor.attached(0).is_empty());
        assert_eq!(layer.tile_content_size(t1), Some((64, 48)));

        // Move live sink s7 to t2, then bind new sink s8 onto t1.
        layer.bind_sink(t2, s7);
        assert_eq!(
            layer.tile_content_size(t1),
            None,
            "moved live sink must not keep reporting content size on old tile"
        );
        layer.bind_sink(t1, s8);

        let s = layer.shared.lock().unwrap();
        assert_eq!(s.sink_to_tile.get(&s7), Some(&t2));
        assert_eq!(s.tile_to_sink.get(&t2), Some(&s7));
        assert_eq!(s.sink_to_tile.get(&s8), Some(&t1));
        assert_eq!(s.tile_to_sink.get(&t1), Some(&s8));
    }

    #[test]
    fn mid_stream_aspect_ratio_resize_in_show_waits_for_window_frame() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut wide = Source::new(160, 90);
        let mut tall = Source::new(90, 160);
        let shown = settled_tile(&layer, &mut compositor, &mut wide);
        let from = compositor.seen();

        layer.send_frame(tall.picture(SINK), Instant::now());
        until("tall picture is attached", || {
            !compositor.attached(from).is_empty()
        });
        assert_eq!(
            compositor.on_screen(0),
            shown,
            "aspect-ratio resize must stay synchronized until the next window frame"
        );
        window_draws(&layer);
        let now = compositor.on_screen(0);
        assert_ne!(now.size, shown.size);
    }

    #[test]
    fn buffer_cache_caps_inflight_at_three_per_sink_and_prunes_duplicate_idle_buffers() {
        let mut screen = Screen::new();
        let (b1, _) = screen.show(1, key(1, 0));
        let (b2, _) = screen.show(1, key(1, 1));
        let (b3, _) = screen.show(1, key(1, 0));
        assert!(!screen.cache.can_hold(SinkId(1)));
        assert_eq!(screen.cache.inflight_for_sink(SinkId(1)), 3);
        // Another sink has its own independent 3-buffer allowance.
        assert!(screen.cache.can_hold(SinkId(2)));

        // Releasing both buffers of key(1, 0) keeps only one idle buffer and destroys the duplicate.
        assert!(screen.cache.released(b1));
        assert!(screen.cache.can_hold(SinkId(1)));
        assert_eq!(screen.destroyed(), Vec::<u32>::new());
        assert!(screen.cache.released(b3));
        assert_eq!(screen.destroyed().len(), 1);
        assert!(screen.destroyed().contains(&b1) || screen.destroyed().contains(&b3));
        let remaining_idle = screen
            .cache
            .buffers
            .values()
            .filter(|c| c.key == key(1, 0) && c.shown.is_none())
            .count();
        assert_eq!(remaining_idle, 1);
        assert!(screen.cache.released(b2));
    }

    #[test]
    fn source_of_computes_crop_from_full_buffer_even_for_whole_part() {
        let (layer, _compositor) = software_layer(|_| {});
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, placed(true));
        let mut s = layer.shared.lock().unwrap();
        let t = s.tiles.get_mut(&TILE).unwrap();
        t.attached = Some(Attached {
            origin: (0.0, 0.0),
            size: (160, 90),
            whole: SourceCrop {
                x: 35.0,
                y: 0.0,
                width: 90.0,
                height: 90.0,
            },
        });
        let contain_crop = SourceCrop {
            x: 0.0,
            y: 0.0,
            width: 160.0,
            height: 90.0,
        };
        assert_eq!(t.source_of(contain_crop), Some(contain_crop));
    }

    #[test]
    fn switching_cover_to_contain_replaces_crop_with_full_visible_region() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(160, 90);
        // Narrow strip tile in Cover mode crops horizontally to the center.
        let strip = TilePlacement {
            rect: LogicalRect {
                x: 10.0,
                y: 54.0,
                width: 90.0,
                height: 90.0,
            },
            scale: 1.0,
            visible: true,
            z_order: 0,
            fit: ScaleFit::Cover,
            part: Part::WHOLE,
        };
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, strip);
        layer.send_frame(source.picture(SINK), Instant::now());
        until("cover picture is attached", || {
            !compositor.attached(0).is_empty()
        });
        window_draws(&layer);
        let from = compositor.seen();
        let cover_src = *compositor.sources(0).last().unwrap();
        assert!(
            cover_src[2] < 160 * 256,
            "expected cropped cover width: {cover_src:?}"
        );

        // Promote tile to wide Contain stage without sending a new frame.
        let stage = TilePlacement {
            rect: LogicalRect {
                x: 10.0,
                y: 54.0,
                width: 320.0,
                height: 180.0,
            },
            scale: 1.0,
            visible: true,
            z_order: 0,
            fit: ScaleFit::Contain,
            part: Part::WHOLE,
        };
        layer.place(TILE, stage);
        until("re-converted full-frame buffer is attached", || {
            !compositor.attached(from).is_empty()
        });
        let latest = *compositor.sources(from).last().unwrap();
        assert_eq!(
            latest,
            [0, 0, 160 * 256, 90 * 256],
            "expected full visible region after Cover -> Contain promotion"
        );
    }

    #[test]
    fn primed_frozen_tile_reattaches_buffer_immediately_when_moved_to_stage_size() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(160, 90);
        let primed = TilePlacement {
            rect: LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 2.0,
                height: 2.0,
            },
            scale: 1.0,
            visible: true,
            z_order: -1,
            fit: ScaleFit::Contain,
            part: Part::WHOLE,
        };
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, primed);
        layer.send_frame(source.picture(SINK), Instant::now());
        until("primed picture is attached", || {
            !compositor.attached(0).is_empty()
        });
        window_draws(&layer);
        let from = compositor.seen();

        // Move the frozen tile from the 2x2 primed rect to a full stage tile without sending a new
        // frame: it must immediately re-attach a buffer alongside set_destination so compositors
        // like Hyprland update the subsurface extent.
        layer.place(TILE, placed(true));
        until("buffer re-attached at full stage size", || {
            !compositor.attached(from).is_empty()
        });
        window_draws(&layer);
        let on_screen = compositor.on_screen(0);
        assert!(
            on_screen.size.0 >= 1000 && on_screen.size.1 >= 600,
            "{on_screen:?}"
        );
    }

    #[test]
    fn frozen_tile_reattaches_buffer_after_growing_from_grid_to_focused() {
        let (layer, mut compositor) = software_layer(|_| {});
        let mut source = Source::new(160, 90);
        let grid = TilePlacement {
            rect: LogicalRect {
                x: 16.0,
                y: 16.0,
                width: 480.0,
                height: 270.0,
            },
            scale: 1.0,
            visible: true,
            z_order: 0,
            fit: ScaleFit::Contain,
            part: Part::WHOLE,
        };
        layer.bind_sink(TILE, SINK);
        layer.place(TILE, grid);
        layer.send_frame(source.picture(SINK), Instant::now());
        until("grid picture is attached", || {
            !compositor.attached(0).is_empty()
        });
        window_draws(&layer);
        compositor.frames_shown();
        let from = compositor.seen();

        // Grow to focused size without sending a new video frame.
        layer.place(TILE, placed(true));
        window_draws(&layer);
        compositor.frames_shown();
        until("kept buffer re-attached after resize delay", || {
            !compositor.attached(from).is_empty()
        });
        let on_screen = compositor.on_screen(0);
        assert!(
            on_screen.size.0 >= 1000 && on_screen.size.1 >= 600,
            "{on_screen:?}"
        );
    }

    #[test]
    fn shutdown_destroys_bound_globals_on_the_wire() {
        let (layer, mut compositor) = software_layer(|_| {});
        layer.shutdown();
        let sub_destroy = compositor.asked(0, "wl_subcompositor", "destroy");
        let vp_destroy = compositor.asked(0, "wp_viewporter", "destroy");
        assert_eq!(sub_destroy.len(), 1, "wl_subcompositor must be destroyed");
        assert_eq!(vp_destroy.len(), 1, "wp_viewporter must be destroyed");
    }

    #[test]
    fn shm_shrink_reuses_high_water_backing_without_creating_another_pool() {
        let (layer, mut compositor) = software_layer(|_| {});
        shown_tile(&layer, &mut compositor, &mut Source::new(96, 64));
        let first_buf = compositor.attached(0)[0];
        compositor.release(first_buf);
        until("first buffer released", || {
            layer.stats().wl_buffer_releases >= 1
        });
        layer.send_frame(Source::new(64, 48).picture(SINK), Instant::now());
        until("second frame attached", || {
            compositor.attached(0).len() == 2
        });
        let pools = compositor.asked(0, "wl_shm", "create_pool");
        assert_eq!(
            pools.len(),
            1,
            "shrinking within existing ShmSlot capacity must not allocate a new wl_shm_pool"
        );
    }

    #[test]
    fn hiding_tile_reclaims_free_shm_slots() {
        let (layer, mut compositor) = software_layer(|_| {});
        shown_tile(&layer, &mut compositor, &mut Source::new(64, 48));
        let first_buf = compositor.attached(0)[0];
        compositor.release(first_buf);
        until("first buffer released", || {
            layer.stats().wl_buffer_releases >= 1
        });
        layer.place(TILE, placed(false));
        let remaining = layer.shared.lock().unwrap().tiles[&TILE].shm_slots.len();
        assert_eq!(
            remaining, 0,
            "free shm_slots must be dropped when tile becomes hidden"
        );
    }

    #[test]
    fn dmabuf_feedback_tranche_filtering_excludes_foreign_gpu_modifiers() {
        let stats = Arc::new(AtomicStats::default());
        let feedback = Arc::new(Mutex::new(None));
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(ours).unwrap();
        let queue: EventQueue<WaylandState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = WaylandState::new(stats, feedback);
        let dmabuf: ZwpLinuxDmabufV1 = conn.display().get_registry(&qh, ()).bind(1, 4, &qh, ());
        let fb: ZwpLinuxDmabufFeedbackV1 = dmabuf.get_default_feedback(&qh, ());

        let active_dev: u64 = 0xE280;
        let foreign_dev: u64 = 0xE281;
        state.format_table = vec![
            (DRM_FORMAT_NV12, 0x0100_0000_0000_0001),
            (DRM_FORMAT_NV12, 0x0200_0000_0000_0002),
        ];

        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice {
                device: active_dev.to_ne_bytes().to_vec(),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::TrancheTargetDevice {
                device: foreign_dev.to_ne_bytes().to_vec(),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats {
                indices: 1u16.to_ne_bytes().to_vec(),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone,
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::TrancheTargetDevice {
                device: active_dev.to_ne_bytes().to_vec(),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats {
                indices: 0u16.to_ne_bytes().to_vec(),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone,
            &(),
            &conn,
            &qh,
        );
        <WaylandState as Dispatch<ZwpLinuxDmabufFeedbackV1, ()>>::event(
            &mut state,
            &fb,
            zwp_linux_dmabuf_feedback_v1::Event::Done,
            &(),
            &conn,
            &qh,
        );

        assert!(dmabuf_format_supported(
            &state.formats,
            DRM_FORMAT_NV12,
            0x0100_0000_0000_0001
        ));
        assert!(
            !dmabuf_format_supported(&state.formats, DRM_FORMAT_NV12, 0x0200_0000_0000_0002),
            "modifiers belonging only to a foreign GPU tranche must be excluded"
        );
        drop(queue);
    }

    #[test]
    fn active_dev_tranche_overrides_main_device_and_falls_back_when_absent() {
        let main_dev = 0xE280u64;
        let decode_dev = 0xE281u64;
        let missing_dev = 0xE299u64;
        let tranches = vec![
            DmabufTranche {
                target_device: Some(main_dev),
                formats: vec![(DRM_FORMAT_NV12, 1)],
            },
            DmabufTranche {
                target_device: Some(decode_dev),
                formats: vec![(DRM_FORMAT_NV12, 2)],
            },
        ];
        let legacy = HashSet::from([(DRM_FORMAT_NV12, 99)]);

        let on_decode =
            filter_tranche_formats(&tranches, Some(decode_dev), Some(main_dev), &legacy);
        assert_eq!(on_decode, HashSet::from([(DRM_FORMAT_NV12, 2)]));

        let fallback_main =
            filter_tranche_formats(&tranches, Some(missing_dev), Some(main_dev), &legacy);
        assert_eq!(fallback_main, HashSet::from([(DRM_FORMAT_NV12, 1)]));

        let fallback_legacy =
            filter_tranche_formats(&[], Some(decode_dev), Some(main_dev), &legacy);
        assert_eq!(fallback_legacy, legacy);
    }

    #[test]
    fn step_down_on_import_refusal_prefers_vpp_before_shm_or_software() {
        assert_eq!(
            step_down_on_import_refusal(DmaBufMode::DirectNv12, Some(VaRgbFormat::Xr24), false),
            StepDownOutcome::SwitchTo(DmaBufMode::VppRgb(VaRgbFormat::Xr24))
        );
        assert_eq!(
            step_down_on_import_refusal(DmaBufMode::DirectNv12, None, true),
            StepDownOutcome::SwitchTo(DmaBufMode::ShmOnly)
        );
        assert_eq!(
            step_down_on_import_refusal(DmaBufMode::DirectNv12, None, false),
            StepDownOutcome::FallbackToSoftware
        );
        assert_eq!(
            step_down_on_import_refusal(
                DmaBufMode::VppRgb(VaRgbFormat::Xr24),
                Some(VaRgbFormat::Ar24),
                true
            ),
            StepDownOutcome::SwitchTo(DmaBufMode::ShmOnly)
        );
        assert_eq!(
            step_down_on_import_refusal(
                DmaBufMode::VppRgb(VaRgbFormat::Xr24),
                Some(VaRgbFormat::Ar24),
                false
            ),
            StepDownOutcome::FallbackToSoftware
        );
        assert_eq!(
            step_down_on_import_refusal(DmaBufMode::ShmOnly, Some(VaRgbFormat::Xr24), true),
            StepDownOutcome::FallbackToSoftware
        );
    }

    #[test]
    fn dispatch_waiting_returns_on_deadline_and_on_shutdown_signal() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(ours).unwrap();
        let mut queue: EventQueue<WaylandState> = conn.new_event_queue();
        let stats = Arc::new(AtomicStats::default());
        let feedback = Arc::new(Mutex::new(None));
        let mut state = WaylandState::new(stats, feedback);
        let wake = make_eventfd().unwrap();
        let shutdown = AtomicBool::new(false);

        let started = Instant::now();
        let err = dispatch_waiting(
            &conn,
            &mut queue,
            &mut state,
            &wake,
            &shutdown,
            started + Duration::from_millis(40),
        )
        .expect_err("stalled compositor must time out");
        assert!(started.elapsed() >= Duration::from_millis(30));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(matches!(
            err,
            DispatchError::Backend(WaylandError::Io(e)) if e.kind() == ErrorKind::TimedOut
        ));

        let wake2 = Arc::new(make_eventfd().unwrap());
        let shutdown2 = Arc::new(AtomicBool::new(false));
        let wake_trigger = wake2.clone();
        let shutdown_trigger = shutdown2.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            shutdown_trigger.store(true, Ordering::Release);
            wake_eventfd(&wake_trigger);
        });
        let started2 = Instant::now();
        let err2 = dispatch_waiting(
            &conn,
            &mut queue,
            &mut state,
            &wake2,
            &shutdown2,
            started2 + Duration::from_secs(5),
        )
        .expect_err("shutdown signal must wake dispatch_waiting");
        assert!(started2.elapsed() < Duration::from_millis(500));
        assert!(matches!(
            err2,
            DispatchError::Backend(WaylandError::Io(e)) if e.kind() == ErrorKind::Interrupted
        ));
    }

    #[test]
    fn instant_from_clock_ns_converts_non_monotonic_realtime_clock() {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: writes to local timespec.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut ts) },
            0
        );
        let past_sec = (ts.tv_sec as u64).saturating_sub(1);
        let before = Instant::now();
        let converted =
            instant_from_clock_ns(libc::CLOCK_REALTIME as u32, past_sec, ts.tv_nsec as u32);
        let delta = before.saturating_duration_since(converted);
        assert!(
            delta >= Duration::from_millis(900) && delta <= Duration::from_millis(1200),
            "expected ~1s ago from CLOCK_REALTIME, got {delta:?}"
        );
    }

    #[test]
    fn path_b2_clears_stale_color_surface_when_next_frame_is_unsupported() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(ours).unwrap();
        let queue: EventQueue<WaylandState> = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let compositor: WlCompositor = registry.bind(1, 4, &qh, ());
        let subcompositor: WlSubcompositor = registry.bind(2, 1, &qh, ());
        let viewporter: WpViewporter = registry.bind(3, 1, &qh, ());
        let color_mgr: WpColorRepresentationManagerV1 = registry.bind(4, 1, &qh, ());
        let parent = compositor.create_surface(&qh, ());
        let surface = compositor.create_surface(&qh, ());
        let subsurface = subcompositor.get_subsurface(&surface, &parent, &qh, ());
        let viewport = viewporter.get_viewport(&surface, &qh, ());

        let mut tile = TileSurface {
            surface,
            subsurface,
            viewport,
            color_surface: None,
            color_applied: None,
            placement: None,
            applied_dst: None,
            applied_source: None,
            attached: None,
            buffer_dst: None,
            crop_dirty: false,
            resize_reattach_at: None,
            last_visible: None,
            showing: None,
            ended: None,
            held: None,
            shm_slots: Vec::new(),
            vpp_slots: Vec::new(),
        };
        let bt709 = ResolvedColor {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        };
        apply_or_clear_color_surface(
            &mut tile,
            Some(&color_mgr),
            bt709,
            Some((WpCoefficients::Bt709, WpRange::Limited)),
            &qh,
        );
        assert!(tile.color_surface.is_some());
        assert_eq!(tile.color_applied, Some(bt709));

        let bt2020 = ResolvedColor {
            matrix: ColorMatrix::Bt2020,
            range: ColorRange::Limited,
        };
        apply_or_clear_color_surface(&mut tile, Some(&color_mgr), bt2020, None, &qh);
        assert!(tile.color_surface.is_none());
        assert_eq!(tile.color_applied, None);
    }

    #[test]
    fn teardown_destroys_subsurfaces_and_globals_in_order_on_shutdown() {
        let (layer, mut compositor) = software_layer(|_| {});
        shown_tile(&layer, &mut compositor, &mut Source::new(64, 48));
        layer.shutdown();
        compositor.read();
        let pos = |iface: &str, name: &str| {
            compositor
                .requests
                .iter()
                .position(|r| r.interface == iface && r.name == name)
        };
        let subsurface_destroy = pos("wl_subsurface", "destroy").expect("subsurface destroyed");
        let subcompositor_destroy =
            pos("wl_subcompositor", "destroy").expect("subcompositor destroyed");
        let viewporter_destroy = pos("wp_viewporter", "destroy").expect("viewporter destroyed");
        assert!(subsurface_destroy < subcompositor_destroy);
        assert!(subsurface_destroy < viewporter_destroy);
    }
}
