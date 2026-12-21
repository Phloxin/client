pub mod color;
pub mod layout;
pub mod recovery;
pub mod stats;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "windows")]
mod windows;

use std::{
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
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

pub use color::{
    ColorMatrix, ColorRange, ResolvedColor, nv12_to_xrgb8888, resolve_color, yuv_to_rgb_rows,
};
pub use layout::{
    LogicalRect, PhysicalRect, ScaleFit, SourceCrop, TileId, TilePlacement, clamp_source_crop,
    fit_logical_contain, fit_picture, is_shrink, snap_logical_with_underlap, snap_physical,
};
pub use recovery::{
    GPU_OPEN_DEADLINE, HEALTHY_RESET_DURATION, MAX_ATTEMPTS_IN_WINDOW, RECOVERY_BACKOFFS,
    RECOVERY_WINDOW, RecoveryAction, RecoveryController, RecoveryState, WINDOWS_RECOVERY_SETTLE,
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

    /// Removes a UI tile and detaches its video surface so held buffers are released.
    pub fn unbind_tile(&self, tile: TileId) {
        self.inner.unbind_tile(tile);
    }

    /// Updates a tile's logical placement, scale, visibility, z-order, and fit mode.
    /// Never blocks on GPU work. On Windows, growing tiles commit immediately while shrinking
    /// tiles defer `dcomp.Commit()` until `commit_deferred()` runs after GPUI's `window.present()`.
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

    /// Commits pending shrink visual updates right after GPUI's `window.present()`.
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
            .on_recovered(Instant::now());
    }

    /// Advances the 60 s healthy reset timer on this handle's `RecoveryController`.
    pub fn tick_healthy(&self) {
        self.recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tick_healthy(Instant::now());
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

/// Helper checking whether a Linux environment has a Wayland display available.
pub fn check_wayland_env() -> Result<(), VideoLayerError> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()) {
            return Err(VideoLayerError::UnsupportedPlatform(
                "Wayland session required; X11 video layer is not yet supported".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakePlatform {
        deferred: AtomicUsize,
        removed: Mutex<Vec<SinkId>>,
        bindings: Mutex<Vec<(TileId, SinkId)>>,
    }

    impl FakePlatform {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                deferred: AtomicUsize::new(0),
                removed: Mutex::new(Vec::new()),
                bindings: Mutex::new(Vec::new()),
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
        fn stats(&self) -> VideoLayerStats {
            VideoLayerStats::default()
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
}
