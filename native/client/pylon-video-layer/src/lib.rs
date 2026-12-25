pub mod color;
#[cfg(any(target_os = "windows", test))]
pub(crate) mod dcomp_placement;
pub mod layout;
pub mod recovery;
pub mod stats;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(any(target_os = "windows", test))]
use std::collections::hash_map::Entry;
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::{Arc, Mutex},
    time::Instant,
};

use pylon_media::{
    SinkId,
    video::{
        decode::{DecodeAdapter, DecodedFrame, GpuDevice, SurfaceLayout},
        present::{FrameOutput, PresentationFeedback, PresentedFrame},
    },
};
#[cfg(any(target_os = "windows", test))]
use pylon_video_output::BufferKey;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

pub use color::{
    ColorMatrix, ColorRange, ResolvedColor, nv12_to_xrgb8888, resolve_color, yuv_to_rgb_rows,
};
pub use layout::{
    LogicalRect, Part, PhysicalRect, ScaleFit, SourceCrop, TileId, TilePlacement,
    clamp_source_crop, fit_logical_contain, fit_logical_part, fit_part, fit_picture, snap_physical,
    uncovers, video_destination, video_destination_of_part,
};
pub use recovery::{
    GPU_OPEN_DEADLINE, MAX_ATTEMPTS_IN_WINDOW, RECOVERY_BACKOFFS, RECOVERY_WINDOW, RecoveryAction,
    RecoveryController, RecoveryState, WINDOWS_RECOVERY_SETTLE,
};
pub use stats::{FaultInjection, PresentTier, VideoLayerStats};

/// Error returned when creating or operating a platform video layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoLayerError {
    /// Current windowing platform is not supported (for example X11 on Linux).
    UnsupportedPlatform(String),
    /// Platform compositor or DirectComposition setup failed.
    InitFailed(String),
    /// Opening the shared GPU decode/present device failed.
    DeviceFailed(String),
}

impl fmt::Display for VideoLayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VideoLayerError::UnsupportedPlatform(msg)
            | VideoLayerError::InitFailed(msg)
            | VideoLayerError::DeviceFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for VideoLayerError {}

/// Configuration passed when creating a `VideoLayerHandle` for a window.
#[derive(Clone, Debug)]
pub struct VideoLayerConfig {
    /// Explicit decode adapter override (`--decode-adapter`), if any.
    pub adapter_override: Option<DecodeAdapter>,
    /// Requested surface layout (Linux VA-API; ignored on Windows).
    pub preferred_layout: SurfaceLayout,
    /// Force software-only decode and CPU upload/SHM path (used when degraded).
    pub force_software: bool,
    /// Wayland logical underlap in pixels under opaque GPUI chrome (default 1).
    pub underlap_logical: i32,
}

impl Default for VideoLayerConfig {
    fn default() -> Self {
        Self {
            adapter_override: None,
            preferred_layout: SurfaceLayout::DriverDefault,
            force_software: false,
            underlap_logical: 1,
        }
    }
}

pub(crate) trait PlatformLayer: Send + Sync {
    fn bind_sink(&self, tile: TileId, sink: SinkId);
    fn unbind_tile(&self, tile: TileId);
    fn place(&self, tile: TileId, placement: TilePlacement);
    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)>;
    fn set_client_inset(&self, x: f32, y: f32);
    fn commit_deferred(&self);
    fn set_feedback(&self, feedback: Arc<dyn PresentationFeedback>);
    fn send_frame(&self, frame: PresentedFrame, handout: Instant);
    fn sink_removed(&self, sink: SinkId);
    fn inject_fault(&self, fault: FaultInjection);
    fn needs_recovery(&self) -> Option<String>;
    fn gpu_device(&self) -> Option<GpuDevice>;
    fn adapter(&self) -> DecodeAdapter;
    fn surface_layout(&self) -> SurfaceLayout;
    fn record_recovered(&self);
    fn stats(&self) -> VideoLayerStats;
    fn shutdown(&self);
}

/// UI-side handle owned by the GPUI window and driven from its `canvas` paint callback.
#[derive(Clone)]
pub struct VideoLayerHandle {
    inner: Arc<dyn PlatformLayer>,
    recovery: Arc<Mutex<RecoveryController>>,
}

impl VideoLayerHandle {
    /// Opens the platform video layer beneath a live window handle.
    ///
    /// # Safety
    /// `window_handle` and `display_handle` must refer to a live native window/display that
    /// outlives this `VideoLayerHandle` (or until `shutdown()` is called before window teardown).
    pub unsafe fn open(
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        config: VideoLayerConfig,
    ) -> Result<Self, VideoLayerError> {
        #[cfg(target_os = "linux")]
        let inner: Arc<dyn PlatformLayer> =
            unsafe { wayland::WaylandVideoLayer::open(window_handle, display_handle, config)? };

        #[cfg(target_os = "windows")]
        let inner: Arc<dyn PlatformLayer> =
            unsafe { windows::WindowsVideoLayer::open(window_handle, display_handle, config)? };

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let inner: Arc<dyn PlatformLayer> = {
            let _ = (window_handle, display_handle, config);
            return Err(VideoLayerError::UnsupportedPlatform(
                "native video layer is supported on Linux Wayland and Windows only".into(),
            ));
        };

        Ok(Self {
            inner,
            recovery: Arc::new(Mutex::new(RecoveryController::new())),
        })
    }

    #[cfg(test)]
    pub(crate) fn from_platform(inner: Arc<dyn PlatformLayer>) -> Self {
        Self {
            inner,
            recovery: Arc::new(Mutex::new(RecoveryController::new())),
        }
    }

    /// Associates a UI tile with a decoded video sink.
    pub fn bind_sink(&self, tile: TileId, sink: SinkId) {
        self.inner.bind_sink(tile, sink);
    }

    /// Removes a UI tile and, once the window has drawn its next frame without it, its picture.
    pub fn unbind_tile(&self, tile: TileId) {
        self.inner.unbind_tile(tile);
    }

    /// Updates a tile's logical placement, scale, visibility, z-order, fit mode, and which part of
    /// it is shown. Another part alone, the picture staying where it is, shows at once.
    /// Never blocks on GPU work. On Windows, a tile that covers all it covered commits
    /// immediately, while hiding it or uncovering a part of its place defers `dcomp.Commit()` until
    /// `commit_deferred()` runs after GPUI's `window.present()`.
    /// On Wayland the compositor applies a tile's new place, size or hide with the window's next
    /// commit, whatever thread that comes from.
    pub fn place(&self, tile: TileId, placement: TilePlacement) {
        self.inner.place(tile, placement);
    }

    /// Returns the active visible picture dimensions `(width, height)` for `tile`, or `None`
    /// before the first frame has been presented to it.
    pub fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)> {
        self.inner.tile_content_size(tile)
    }

    /// Sets the client-side decoration inset offset (used on Wayland CSD compositors like Mutter).
    pub fn set_client_inset(&self, x: f32, y: f32) {
        self.inner.set_client_inset(x, y);
    }

    /// Commits the tile changes that waited for it, right after GPUI's `window.present()` (Windows).
    pub fn commit_deferred(&self) {
        self.inner.commit_deferred();
    }

    /// Connects the presenter's `PresentationFeedback` sink so display timestamps flow back to
    /// `GlassLatency` and refresh-rate pacing.
    pub fn set_feedback(&self, feedback: Arc<dyn PresentationFeedback>) {
        self.inner.set_feedback(feedback);
    }

    /// Injects a test fault (`DEVICE_REMOVED`, M20 lock hold, DMA-BUF refusal, etc.).
    pub fn inject_fault(&self, fault: FaultInjection) {
        self.inner.inject_fault(fault);
    }

    /// Returns a snapshot of presentation counters, active tier, and overlay metadata.
    pub fn stats(&self) -> VideoLayerStats {
        self.inner.stats()
    }

    /// Returns the shared GPU decode device opened for this window's adapter.
    pub fn gpu_device(&self) -> Option<GpuDevice> {
        self.inner.gpu_device()
    }

    /// Returns the resolved decode adapter for this window.
    pub fn adapter(&self) -> DecodeAdapter {
        self.inner.adapter()
    }

    /// Returns the surface layout this layer requests from the decoder.
    pub fn surface_layout(&self) -> SurfaceLayout {
        self.inner.surface_layout()
    }

    /// Returns a reason string if the layer's thread panicked or its GPU device became unusable.
    pub fn needs_recovery(&self) -> Option<String> {
        self.inner.needs_recovery()
    }

    /// Returns true when the video layer cannot present further frames without recovery.
    pub fn is_unusable(&self) -> bool {
        self.inner.needs_recovery().is_some()
    }

    /// Returns the current recovery state tracked on this handle.
    pub fn recovery_state(&self) -> RecoveryState {
        self.recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state()
            .clone()
    }

    /// Records a recovery trigger against this handle's `RecoveryController`.
    pub fn record_recovery_trigger(&self, reason: impl Into<String>) -> RecoveryAction {
        self.recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_trigger(Instant::now(), reason)
    }

    /// Marks recovery complete on this handle's `RecoveryController`.
    pub fn record_recovered(&self) {
        self.recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_recovered();
        self.inner.record_recovered();
    }

    /// Creates a `FrameOutput<DecodedFrame>` adapter for `pylon-media`'s `Presenter`.
    pub fn make_output(&self) -> VideoLayerOutput {
        VideoLayerOutput {
            inner: self.inner.clone(),
        }
    }

    /// Tears down background presentation threads and platform composition resources cleanly
    /// before the host window is destroyed.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

/// `FrameOutput<DecodedFrame>` implementation forwarding handed-out pictures to the video layer
/// without blocking the presenter thread.
pub struct VideoLayerOutput {
    inner: Arc<dyn PlatformLayer>,
}

impl FrameOutput<DecodedFrame> for VideoLayerOutput {
    fn present(&mut self, frame: PresentedFrame) {
        self.inner.send_frame(frame, Instant::now());
    }

    fn sink_removed(&mut self, sink: SinkId) {
        self.inner.sink_removed(sink);
    }
}

#[cfg(any(target_os = "linux", test))]
fn has_wayland_env(display: Option<&std::ffi::OsStr>, socket: Option<&std::ffi::OsStr>) -> bool {
    display.is_some_and(|v| !v.is_empty()) || socket.is_some_and(|v| !v.is_empty())
}

/// Helper checking whether a Linux environment has a Wayland display or socket available.
pub fn check_wayland_env() -> Result<(), VideoLayerError> {
    #[cfg(target_os = "linux")]
    {
        if !has_wayland_env(
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
            std::env::var_os("WAYLAND_SOCKET").as_deref(),
        ) {
            return Err(VideoLayerError::UnsupportedPlatform(
                "Wayland session required; X11 video layer is not yet supported".into(),
            ));
        }
    }
    Ok(())
}

/// How a sink's tile is seen, for what is to be done with the sink's newest picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TileView {
    /// Not visible, not placed yet, or no tile at all.
    Unseen,
    /// Visible, and whether it shows no picture of the sink.
    Seen { empty: bool },
}

/// Why a picture was let go without having been shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unshown {
    /// A newer one came before it was its turn.
    Superseded,
    /// Its tile was not visible.
    Unseen,
}

/// A picture to be shown now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub sink: SinkId,
    /// When the presenter handed it out; `None` when it was kept since then, for its tile to be
    /// seen: the time to its display then says nothing of the way there.
    pub handout: Option<Instant>,
}

struct Newest<P> {
    picture: P,
    handout: Instant,
    state: PictureState,
    not_before: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PictureState {
    New,
    /// Its tile was not visible when it was its turn.
    Kept,
    /// Linux only: on Windows a picture shown is let go, and its swap chain keeps the image.
    #[cfg_attr(all(target_os = "windows", not(test)), expect(dead_code))]
    Shown,
}

/// The newest picture of every sink, for the thread that shows them.
///
/// A tile that is not visible is given nothing: the sink's newest picture is kept for it, each one
/// letting go of the one before, and is due once the tile is seen, whether or not another ever
/// comes (a still share sends none for seconds). The sinks are served in turn, so that where the
/// time does not suffice for all of them each gets its share.
pub(crate) struct NewestPictures<P> {
    sinks: BTreeMap<SinkId, Newest<P>>,
    /// The sink served last: every other one comes before it.
    served: Option<SinkId>,
}

impl<P> NewestPictures<P> {
    pub(crate) fn new() -> Self {
        Self {
            sinks: BTreeMap::new(),
            served: None,
        }
    }

    /// `sink`'s newest picture; tells when the one before it was never shown.
    pub(crate) fn arrived(
        &mut self,
        sink: SinkId,
        picture: P,
        handout: Instant,
    ) -> Option<Unshown> {
        let newest = Newest {
            picture,
            handout,
            state: PictureState::New,
            not_before: None,
        };
        match self.sinks.insert(sink, newest)?.state {
            PictureState::New => Some(Unshown::Superseded),
            PictureState::Kept => Some(Unshown::Unseen),
            PictureState::Shown => None,
        }
    }

    /// What is to be shown now, in the order it is to be served in.
    pub(crate) fn due(&mut self, now: Instant, view: impl Fn(SinkId) -> TileView) -> Vec<Due> {
        let mut due = Vec::new();
        for (&sink, newest) in &mut self.sinks {
            let kept = match (view(sink), newest.state) {
                (TileView::Unseen, PictureState::New) => {
                    newest.state = PictureState::Kept;
                    continue;
                }
                (TileView::Seen { .. }, PictureState::New) => false,
                (TileView::Seen { .. }, PictureState::Kept)
                | (TileView::Seen { empty: true }, PictureState::Shown) => true,
                (TileView::Unseen, _) | (TileView::Seen { empty: false }, _) => continue,
            };
            if newest.not_before.is_none_or(|at| at <= now) {
                due.push(Due {
                    sink,
                    handout: (!kept).then_some(newest.handout),
                });
            }
        }
        let first = due
            .iter()
            .position(|d| self.served.is_none_or(|served| d.sink > served))
            .unwrap_or(0);
        due.rotate_left(first);
        due
    }

    pub(crate) fn picture(&self, sink: SinkId) -> Option<&P> {
        self.sinks.get(&sink).map(|newest| &newest.picture)
    }

    /// `sink` was served; its picture stays, for when its tile is hidden and seen again.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn shown(&mut self, sink: SinkId) {
        self.served = Some(sink);
        if let Some(newest) = self.sinks.get_mut(&sink) {
            newest.state = PictureState::Shown;
        }
    }

    /// `sink` was served and its picture could not be shown yet: it stays due, from `not_before`.
    pub(crate) fn postpone(&mut self, sink: SinkId, not_before: Option<Instant>) {
        self.served = Some(sink);
        if let Some(newest) = self.sinks.get_mut(&sink) {
            newest.not_before = not_before;
        }
    }

    /// `sink` was served, and its picture is needed no more.
    pub(crate) fn finish(&mut self, sink: SinkId) {
        self.served = Some(sink);
        self.sinks.remove(&sink);
    }

    pub(crate) fn remove_sink(&mut self, sink: SinkId) {
        self.sinks.remove(&sink);
    }
}

/// Inserts `(tile, sink)` into `tile_to_sink` and `sink_to_tile` while preserving a strict
/// 1-to-1 bijection. Returns the previous tile when `sink` moved from another tile.
pub(crate) fn bind_bijection(
    tile_to_sink: &mut HashMap<TileId, SinkId>,
    sink_to_tile: &mut HashMap<SinkId, TileId>,
    tile: TileId,
    sink: SinkId,
) -> Option<TileId> {
    let moved_from = match sink_to_tile.insert(sink, tile) {
        Some(old_tile) if old_tile != tile => {
            if tile_to_sink.get(&old_tile) == Some(&sink) {
                tile_to_sink.remove(&old_tile);
            }
            Some(old_tile)
        }
        _ => None,
    };
    if let Some(old_sink) = tile_to_sink.insert(tile, sink)
        && old_sink != sink
        && sink_to_tile.get(&old_sink) == Some(&tile)
    {
        sink_to_tile.remove(&old_sink);
    }
    moved_from
}

/// Capacity of the per-swap-chain ring matching DXGI `PresentCount` to submitted frames.
#[cfg(any(target_os = "windows", test))]
pub(crate) const DXGI_PRESENT_RING_CAP: usize = 16;

/// One submitted DXGI `Present()` tracked until `GetFrameStatistics` retires its `PresentCount`.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DxgiPresentEntry {
    pub present_count: u32,
    pub frame: u64,
    pub handout: Instant,
}

/// Ring buffer matching retired `DXGI_FRAME_STATISTICS::PresentCount` values to the exact
/// submitted `(frame, handout)` entry so presentation latency never pairs a new frame with a
/// retired frame's QPC timestamp.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Debug, Default)]
pub(crate) struct DxgiPresentRing {
    entries: std::collections::VecDeque<DxgiPresentEntry>,
    last_stat_present_count: u32,
}

#[cfg(any(target_os = "windows", test))]
impl DxgiPresentRing {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn last_stat_present_count(&self) -> u32 {
        self.last_stat_present_count
    }

    /// Records a newly presented frame identified by `GetLastPresentCount()`.
    /// Clears stale history if DXGI's counter resets or wraps backwards.
    pub(crate) fn record(&mut self, present_count: u32, frame: u64, handout: Instant) {
        if present_count == 0 {
            return;
        }
        let reset = self
            .entries
            .back()
            .is_some_and(|back| present_count < back.present_count)
            || (self.entries.is_empty() && present_count < self.last_stat_present_count);
        if reset {
            self.entries.clear();
            self.last_stat_present_count = 0;
        }
        if self
            .entries
            .back()
            .is_some_and(|back| back.present_count == present_count)
        {
            return;
        }
        if self.entries.len() == DXGI_PRESENT_RING_CAP {
            self.entries.pop_front();
        }
        self.entries.push_back(DxgiPresentEntry {
            present_count,
            frame,
            handout,
        });
    }

    /// Matches a retired `PresentCount` from `GetFrameStatistics` to its recorded entry.
    /// Discards older entries, rejects zero/duplicate/out-of-order counts, and only returns a
    /// sample when `presented > entry.handout`.
    pub(crate) fn match_retired(
        &mut self,
        stat_present_count: u32,
        presented: Instant,
    ) -> Option<DxgiPresentEntry> {
        if stat_present_count == 0 || stat_present_count <= self.last_stat_present_count {
            return None;
        }
        while let Some(front) = self.entries.front() {
            if front.present_count < stat_present_count {
                self.entries.pop_front();
            } else {
                break;
            }
        }
        let matched = match self.entries.front() {
            Some(front) if front.present_count == stat_present_count => self.entries.pop_front(),
            _ => None,
        };
        self.last_stat_present_count = stat_present_count;
        matched.filter(|entry| presented > entry.handout)
    }
}

/// Returns whether a Tier 2 video processor input-view failure should retry on Tier 3.
/// When Tier 2 is explicitly forced, retrying would recreate Tier 2 in a busy loop.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn should_retry_after_vpiv_fallback(
    has_hlsl: bool,
    forced_tier: Option<PresentTier>,
) -> bool {
    has_hlsl && forced_tier != Some(PresentTier::WindowsTier2BgraVp)
}

/// What the presentation thread has made for the tiles, by the number of the content it is: a tile
/// whose content is replaced, or that is made again under its id, never gets what was made before,
/// which may still be on the screen.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct PerTile<T> {
    made: HashMap<u64, T>,
}

#[cfg(any(target_os = "windows", test))]
impl<T> PerTile<T> {
    pub(crate) fn new() -> Self {
        Self {
            made: HashMap::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.made.is_empty()
    }

    pub(crate) fn get_mut(&mut self, content: u64) -> Option<&mut T> {
        self.made.get_mut(&content)
    }

    /// Gives back what it replaces.
    pub(crate) fn insert(&mut self, content: u64, made: T) -> Option<T> {
        self.made.insert(content, made)
    }

    pub(crate) fn remove(&mut self, content: u64) -> Option<T> {
        self.made.remove(&content)
    }

    /// Drops what no visual uses any more.
    pub(crate) fn drop_gone(&mut self, in_use: impl Fn(u64) -> bool) {
        self.made.retain(|&content, _| in_use(content));
    }

    pub(crate) fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
        self.made.drain().map(|(_, made)| made)
    }
}

/// Views of the textures a tile's pictures come in, each made once and used again whenever the
/// decoder puts another picture into its texture.
///
/// A view keeps its texture alive, so the views of a pool are let go once no picture of it has
/// come for a while. Not at the first picture of another pool: a decoder under pressure hands on
/// pictures of two pools in turn.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct ViewCache<V> {
    views: HashMap<BufferKey, V>,
    /// The number of the last picture of each pool generation.
    last_picture: HashMap<u64, u64>,
    pictures: u64,
}

/// How many pictures of other pools a tile gets before it lets go of a pool's views.
#[cfg(any(target_os = "windows", test))]
const POOL_KEPT_FOR_PICTURES: u64 = 120;

#[cfg(any(target_os = "windows", test))]
impl<V> ViewCache<V> {
    pub(crate) fn new() -> Self {
        Self {
            views: HashMap::new(),
            last_picture: HashMap::new(),
            pictures: 0,
        }
    }

    /// The view of the texture `key`, which the tile's next picture is in.
    pub(crate) fn of_picture<E>(
        &mut self,
        key: BufferKey,
        make: impl FnOnce() -> Result<V, E>,
    ) -> Result<&V, E> {
        self.pictures += 1;
        let now = self.pictures;
        self.last_picture.insert(key.pool_generation, now);
        self.last_picture
            .retain(|_, last| now - *last <= POOL_KEPT_FOR_PICTURES);
        let pools = &self.last_picture;
        self.views
            .retain(|key, _| pools.contains_key(&key.pool_generation));
        match self.views.entry(key) {
            Entry::Occupied(view) => Ok(view.into_mut()),
            Entry::Vacant(place) => Ok(place.insert(make()?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        rc::Rc,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    struct FakePlatform {
        deferred: AtomicUsize,
        removed: Mutex<Vec<SinkId>>,
        bindings: Mutex<Vec<(TileId, SinkId)>>,
        stats: stats::AtomicStats,
    }

    impl FakePlatform {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                deferred: AtomicUsize::new(0),
                removed: Mutex::new(Vec::new()),
                bindings: Mutex::new(Vec::new()),
                stats: stats::AtomicStats::default(),
            })
        }
    }

    impl PlatformLayer for FakePlatform {
        fn bind_sink(&self, tile: TileId, sink: SinkId) {
            self.bindings.lock().unwrap().push((tile, sink));
        }
        fn unbind_tile(&self, _tile: TileId) {}
        fn place(&self, _tile: TileId, _placement: TilePlacement) {}
        fn tile_content_size(&self, _tile: TileId) -> Option<(u32, u32)> {
            None
        }
        fn set_client_inset(&self, _x: f32, _y: f32) {}
        fn commit_deferred(&self) {
            self.deferred.fetch_add(1, Ordering::AcqRel);
        }
        fn set_feedback(&self, _feedback: Arc<dyn PresentationFeedback>) {}
        fn send_frame(&self, _frame: PresentedFrame, _handout: Instant) {}
        fn sink_removed(&self, sink: SinkId) {
            self.removed.lock().unwrap().push(sink);
        }
        fn inject_fault(&self, _fault: FaultInjection) {}
        fn needs_recovery(&self) -> Option<String> {
            None
        }
        fn gpu_device(&self) -> Option<GpuDevice> {
            Some(GpuDevice::software_only())
        }
        fn adapter(&self) -> DecodeAdapter {
            DecodeAdapter::System
        }
        fn surface_layout(&self) -> SurfaceLayout {
            SurfaceLayout::DriverDefault
        }
        fn record_recovered(&self) {
            self.stats.record_recovered();
        }
        fn stats(&self) -> VideoLayerStats {
            self.stats.snapshot()
        }
        fn shutdown(&self) {}
    }

    #[test]
    fn handle_forwards_binding_deferred_commit_and_sink_removal() {
        let fake = FakePlatform::new();
        let handle = VideoLayerHandle::from_platform(fake.clone());
        handle.bind_sink(TileId(1), SinkId(42));
        handle.commit_deferred();
        let mut out = handle.make_output();
        out.sink_removed(SinkId(42));

        assert_eq!(
            *fake.bindings.lock().unwrap(),
            vec![(TileId(1), SinkId(42))]
        );
        assert_eq!(fake.deferred.load(Ordering::Acquire), 1);
        assert_eq!(*fake.removed.lock().unwrap(), vec![SinkId(42)]);
        assert!(!handle.is_unusable());
    }

    #[test]
    fn record_recovered_increments_stats_recovery_count() {
        let fake = FakePlatform::new();
        let handle = VideoLayerHandle::from_platform(fake);
        assert_eq!(handle.stats().recovery_count, 0);
        handle.record_recovered();
        handle.record_recovered();
        assert_eq!(handle.stats().recovery_count, 2);
    }

    #[test]
    fn has_wayland_env_accepts_display_or_socket_and_rejects_empty() {
        use std::ffi::OsStr;
        assert!(!has_wayland_env(None, None));
        assert!(!has_wayland_env(Some(OsStr::new("")), Some(OsStr::new(""))));
        assert!(has_wayland_env(Some(OsStr::new("wayland-0")), None));
        assert!(has_wayland_env(None, Some(OsStr::new("12"))));
        assert!(has_wayland_env(
            Some(OsStr::new("")),
            Some(OsStr::new("12"))
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_window_handle_is_refused_cleanly_on_linux() {
        use raw_window_handle::{XcbDisplayHandle, XcbWindowHandle};
        use std::num::NonZeroU32;

        let win = RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::new(1).unwrap()));
        let disp = RawDisplayHandle::Xcb(XcbDisplayHandle::new(None, 0));
        // SAFETY: fake XCB handles are rejected before any dereference.
        let err = unsafe { VideoLayerHandle::open(win, disp, VideoLayerConfig::default()) }
            .err()
            .expect("X11 handle must be rejected");
        assert!(
            matches!(err, VideoLayerError::UnsupportedPlatform(ref s) if s.contains("Wayland session required")),
            "unexpected error: {err:?}"
        );
    }

    /// A picture whose lease is counted by the `Rc`.
    type Lease = Rc<()>;

    fn given_back(lease: &Lease) -> bool {
        Rc::strong_count(lease) == 1
    }

    const SEEN: TileView = TileView::Seen { empty: false };
    const EMPTY: TileView = TileView::Seen { empty: true };

    fn sinks_due(pictures: &mut NewestPictures<Lease>, view: TileView) -> Vec<u64> {
        let due = pictures.due(Instant::now(), |_| view);
        due.into_iter().map(|d| d.sink.0).collect()
    }

    #[test]
    fn the_newest_picture_of_a_hidden_tile_is_kept_and_due_once_when_it_is_seen() {
        let mut pictures = NewestPictures::new();
        let sink = SinkId(1);
        let (first, second) = (Lease::default(), Lease::default());
        let now = Instant::now();
        assert_eq!(pictures.arrived(sink, first.clone(), now), None);
        assert_eq!(pictures.due(now, |_| TileView::Unseen), []);
        assert_eq!(
            pictures.arrived(sink, second.clone(), now),
            Some(Unshown::Unseen)
        );
        assert!(given_back(&first), "a newer picture took its place");
        assert_eq!(pictures.due(now, |_| TileView::Unseen), []);
        assert!(!given_back(&second));

        let kept = Due {
            sink,
            handout: None,
        };
        assert_eq!(pictures.due(now, |_| SEEN), [kept]);
        assert!(Rc::ptr_eq(pictures.picture(sink).unwrap(), &second));
        pictures.shown(sink);
        assert_eq!(pictures.due(now, |_| SEEN), []);
    }

    #[test]
    fn a_shown_picture_is_due_again_when_its_tile_comes_back_empty() {
        let mut pictures = NewestPictures::new();
        let sink = SinkId(1);
        let picture = Lease::default();
        let now = Instant::now();
        pictures.arrived(sink, picture.clone(), now);
        let new = Due {
            sink,
            handout: Some(now),
        };
        assert_eq!(pictures.due(now, |_| EMPTY), [new]);
        pictures.shown(sink);
        assert!(sinks_due(&mut pictures, SEEN).is_empty());
        assert!(sinks_due(&mut pictures, TileView::Unseen).is_empty());
        assert!(!given_back(&picture));
        assert_eq!(sinks_due(&mut pictures, EMPTY), [1]);
        // A picture shown is no picture lost when the next one comes.
        assert_eq!(pictures.arrived(sink, Lease::default(), now), None);
        assert!(given_back(&picture));
    }

    #[test]
    fn a_finished_picture_and_a_removed_sinks_are_given_back() {
        let mut pictures = NewestPictures::new();
        let (finished, removed) = (Lease::default(), Lease::default());
        pictures.arrived(SinkId(1), finished.clone(), Instant::now());
        pictures.arrived(SinkId(2), removed.clone(), Instant::now());
        assert_eq!(sinks_due(&mut pictures, SEEN), [1, 2]);
        pictures.finish(SinkId(1));
        assert!(given_back(&finished));
        assert!(sinks_due(&mut pictures, TileView::Unseen).is_empty());
        pictures.remove_sink(SinkId(2));
        assert!(given_back(&removed));
        assert!(sinks_due(&mut pictures, EMPTY).is_empty());
    }

    #[test]
    fn a_postponed_picture_is_due_again_from_its_time_on() {
        let mut pictures = NewestPictures::new();
        let sink = SinkId(1);
        let now = Instant::now();
        let later = now + Duration::from_millis(5);
        pictures.arrived(sink, Lease::default(), now);
        pictures.due(now, |_| TileView::Unseen);
        pictures.postpone(sink, Some(later));
        assert_eq!(pictures.due(now, |_| SEEN), []);
        assert_eq!(pictures.due(later, |_| SEEN).len(), 1);
    }

    #[test]
    fn four_sinks_too_many_for_the_time_there_is_are_shown_equally_often() {
        // A picture of each sink every 16 ms for 10 s, and 8 ms to show one.
        let mut pictures = NewestPictures::new();
        let mut shown = [0u32; 4];
        for step in 0..1250 {
            if step % 2 == 0 {
                for sink in 0..4 {
                    pictures.arrived(SinkId(sink), Lease::default(), Instant::now());
                }
            }
            if let Some(&next) = sinks_due(&mut pictures, SEEN).first() {
                shown[next as usize] += 1;
                pictures.finish(SinkId(next));
            }
        }
        assert_eq!(shown.iter().sum::<u32>(), 1250);
        let (least, most) = (shown.iter().min().unwrap(), shown.iter().max().unwrap());
        assert!(most - least <= 1, "{shown:?}");
    }

    #[test]
    fn what_was_made_for_a_content_stays_until_no_visual_uses_it_and_is_never_anothers() {
        let mut per_tile = PerTile::new();
        let (first, second, kept) = (Lease::default(), Lease::default(), Lease::default());
        assert!(per_tile.insert(10, first.clone()).is_none());
        assert!(per_tile.insert(11, kept.clone()).is_none());

        // Replaced by another before the thread has looked.
        assert!(per_tile.get_mut(12).is_none());
        assert!(per_tile.insert(12, second.clone()).is_none());
        assert!(!given_back(&first), "it may still be on the screen");
        assert!(per_tile.get_mut(12).is_some());
        per_tile.drop_gone(|instance| instance != 10);
        assert!(given_back(&first));
        assert!(!given_back(&second));

        per_tile.drop_gone(|instance| instance == 11);
        assert!(given_back(&second));
        assert!(!given_back(&kept));
        drop(per_tile.remove(11));
        assert!(given_back(&kept));
        assert!(per_tile.is_empty());
        per_tile.insert(13, first.clone());
        assert_eq!(per_tile.drain().count(), 1);
        assert!(given_back(&first));
    }

    fn texture(pool_generation: u64, surface_id: u32) -> BufferKey {
        BufferKey {
            pool_generation,
            surface_id,
            coded_width: 1280,
            coded_height: 720,
        }
    }

    #[test]
    fn a_view_is_made_once_per_texture_with_pictures_of_two_pools_in_turn() {
        let mut views = ViewCache::new();
        let mut made = 0;
        for n in 0..600u32 {
            let key = texture(1 + u64::from(n % 5 == 4), n % 7);
            let view = views.of_picture(key, || {
                made += 1;
                Ok::<_, ()>(key)
            });
            assert_eq!(view, Ok(&key));
        }
        assert_eq!(made, 14);
    }

    #[test]
    fn the_views_of_a_pool_no_picture_comes_of_any_more_are_let_go() {
        let mut views = ViewCache::new();
        let old = Lease::default();
        let _ = views.of_picture(texture(1, 0), || Ok::<_, ()>(old.clone()));
        for n in 0..POOL_KEPT_FOR_PICTURES as u32 {
            assert!(!given_back(&old));
            let _ = views.of_picture(texture(2, n % 7), || Ok::<_, ()>(Lease::default()));
        }
        let _ = views.of_picture(texture(2, 0), || Ok::<_, ()>(Lease::default()));
        assert!(given_back(&old));
    }

    #[test]
    fn a_view_that_cannot_be_made_is_tried_again() {
        let mut views = ViewCache::new();
        assert_eq!(views.of_picture(texture(1, 0), || Err("no")), Err("no"));
        assert_eq!(views.of_picture(texture(1, 0), || Ok::<_, &str>(5)), Ok(&5));
    }

    #[test]
    fn bind_bijection_keeps_one_to_one_mapping_when_reusing_sink_and_tile() {
        let mut tile_to_sink = HashMap::new();
        let mut sink_to_tile = HashMap::new();
        let (t1, t2) = (TileId(1), TileId(2));
        let (s7, s8) = (SinkId(7), SinkId(8));

        assert_eq!(
            bind_bijection(&mut tile_to_sink, &mut sink_to_tile, t1, s7),
            None
        );
        assert_eq!(
            bind_bijection(&mut tile_to_sink, &mut sink_to_tile, t2, s7),
            Some(t1)
        );
        assert_eq!(tile_to_sink.get(&t1), None);
        assert_eq!(tile_to_sink.get(&t2), Some(&s7));
        assert_eq!(sink_to_tile.get(&s7), Some(&t2));

        assert_eq!(
            bind_bijection(&mut tile_to_sink, &mut sink_to_tile, t1, s8),
            None
        );
        assert_eq!(sink_to_tile.get(&s7), Some(&t2));
        assert_eq!(tile_to_sink.get(&t2), Some(&s7));
        assert_eq!(sink_to_tile.get(&s8), Some(&t1));
        assert_eq!(tile_to_sink.get(&t1), Some(&s8));
    }

    #[test]
    fn dxgi_present_ring_matches_normal_and_multi_frame_lag() {
        let t0 = Instant::now();
        let mut ring = DxgiPresentRing::new();
        // Normal 1-frame lag: frame 1 submitted, frame 2 submitted, stats retire frame 1.
        ring.record(10, 1, t0);
        ring.record(11, 2, t0 + Duration::from_millis(16));
        let retired1 = ring.match_retired(10, t0 + Duration::from_millis(20));
        assert_eq!(
            retired1,
            Some(DxgiPresentEntry {
                present_count: 10,
                frame: 1,
                handout: t0,
            })
        );
        // Multi-frame lag: frames 3 and 4 submitted before stats jump to 13 (discarding 11, 12).
        ring.record(12, 3, t0 + Duration::from_millis(32));
        ring.record(13, 4, t0 + Duration::from_millis(48));
        let retired4 = ring.match_retired(13, t0 + Duration::from_millis(60));
        assert_eq!(
            retired4,
            Some(DxgiPresentEntry {
                present_count: 13,
                frame: 4,
                handout: t0 + Duration::from_millis(48),
            })
        );
    }

    #[test]
    fn dxgi_present_ring_handles_reset_gap_duplicate_out_of_order_and_non_positive_latency() {
        let t0 = Instant::now();
        let mut ring = DxgiPresentRing::new();
        ring.record(5, 1, t0);
        ring.record(7, 2, t0 + Duration::from_millis(16));
        // Gap: present_count 6 was never recorded.
        assert_eq!(ring.match_retired(6, t0 + Duration::from_millis(25)), None);
        // Out-of-order: older count 5 after 6 is rejected.
        assert_eq!(ring.match_retired(5, t0 + Duration::from_millis(30)), None);
        // Duplicate: 6 again is rejected.
        assert_eq!(ring.match_retired(6, t0 + Duration::from_millis(30)), None);
        // Non-positive latency (presented <= handout) is rejected even on exact match.
        assert_eq!(ring.match_retired(7, t0 + Duration::from_millis(16)), None);
        // Counter reset clears stale history and accepts fresh counts.
        assert_eq!(ring.last_stat_present_count(), 7);
        ring.record(1, 3, t0 + Duration::from_millis(40));
        assert_eq!(ring.last_stat_present_count(), 0);
        assert_eq!(
            ring.match_retired(1, t0 + Duration::from_millis(55)),
            Some(DxgiPresentEntry {
                present_count: 1,
                frame: 3,
                handout: t0 + Duration::from_millis(40),
            })
        );
        // Capacity is bounded to DXGI_PRESENT_RING_CAP.
        for i in 0..(DXGI_PRESENT_RING_CAP as u32 + 4) {
            ring.record(10 + i, 100 + i as u64, t0 + Duration::from_millis(100));
        }
        assert_eq!(
            ring.match_retired(10, t0 + Duration::from_millis(200)),
            None
        );
        assert_eq!(
            ring.match_retired(14, t0 + Duration::from_millis(200))
                .map(|e| e.frame),
            Some(104)
        );
    }

    #[test]
    fn vpiv_fallback_does_not_retry_when_tier2_is_forced() {
        assert!(should_retry_after_vpiv_fallback(true, None));
        assert!(should_retry_after_vpiv_fallback(
            true,
            Some(PresentTier::WindowsTier1Nv12)
        ));
        assert!(!should_retry_after_vpiv_fallback(
            true,
            Some(PresentTier::WindowsTier2BgraVp)
        ));
        assert!(!should_retry_after_vpiv_fallback(false, None));
    }
}
