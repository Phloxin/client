use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Active presentation backend / tier used by the video layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentTier {
    #[default]
    None,
    WaylandDmaBuf,
    WaylandShm,
    WindowsTier1Nv12,
    WindowsTier2BgraVp,
    WindowsTier3BgraHlsl,
}

impl PresentTier {
    pub fn label(self) -> &'static str {
        match self {
            PresentTier::None => "none",
            PresentTier::WaylandDmaBuf => "wayland-dmabuf",
            PresentTier::WaylandShm => "wayland-shm",
            PresentTier::WindowsTier1Nv12 => "dcomp-nv12",
            PresentTier::WindowsTier2BgraVp => "dcomp-vp-bgra",
            PresentTier::WindowsTier3BgraHlsl => "dcomp-hlsl-bgra",
        }
    }
}

/// Fault-injection triggers for automated resilience testing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultInjection {
    /// Windows: simulate `DXGI_ERROR_DEVICE_REMOVED` on the next present.
    FailDevice,
    /// Windows: hold FFmpeg's D3D11 immediate-context lock on a helper thread for `duration_ms`.
    HoldContextLockMs(u64),
    /// Linux: refuse the next DMA-BUF import to exercise `Linear` / `wl_shm` fallback.
    FailDmaBufImport,
    /// Linux / Windows: mark the shared decode device stuck to trigger recovery.
    SimulateDeviceStuck,
    /// Windows: force a specific presentation tier when creating the next swap chain.
    ForceTier(PresentTier),
}

/// Snapshot of runtime video-layer counters and capabilities.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoLayerStats {
    pub frames_presented: u64,
    pub frames_dropped_superseded: u64,
    pub frames_dropped_busy: u64,
    pub frames_dropped_unplaced: u64,
    pub frames_dropped_lock_busy: u64,
    pub frames_dropped_stale_device: u64,
    pub frames_failed: u64,
    pub wl_buffer_imports: u64,
    pub wl_buffer_releases: u64,
    /// Windows: commits that waited for the window's frame.
    pub deferred_shrink_commits: u64,
    /// Pictures shown because their tile became visible, not because they came (in
    /// `frames_presented` too).
    pub kept_frames_shown: u64,
    /// Linux: how often the compositor was found not to read its socket any more.
    pub socket_full: u64,
    /// How often a tile's hide or new size was shown without the window's frame it belongs to, or
    /// the last picture of a sink that is gone was taken off, as no such frame came in time.
    pub placements_overdue: u64,
    /// Windows: views and textures made to show pictures.
    pub views_created: u64,
    /// Windows: composition surface handles that are open.
    pub surface_handles_open: u64,
    pub recovery_count: u64,
    pub active_tier: PresentTier,
    pub adapter_name: String,
    pub overlay_supported: Option<bool>,
    pub nv12_overlay_flags: Option<u32>,
    pub last_error: Option<String>,
    pub panicked: bool,
}

#[derive(Default)]
pub(crate) struct AtomicStats {
    pub frames_presented: AtomicU64,
    pub frames_dropped_superseded: AtomicU64,
    pub frames_dropped_busy: AtomicU64,
    pub frames_dropped_unplaced: AtomicU64,
    pub frames_dropped_lock_busy: AtomicU64,
    pub frames_dropped_stale_device: AtomicU64,
    pub frames_failed: AtomicU64,
    pub wl_buffer_imports: AtomicU64,
    pub wl_buffer_releases: AtomicU64,
    pub deferred_shrink_commits: AtomicU64,
    pub kept_frames_shown: AtomicU64,
    pub socket_full: AtomicU64,
    pub placements_overdue: AtomicU64,
    pub views_created: AtomicU64,
    pub surface_handles_open: AtomicU64,
    pub recovery_count: AtomicU64,
    pub panicked: AtomicBool,
    pub meta: Mutex<StatsMeta>,
}

#[derive(Default)]
pub(crate) struct StatsMeta {
    pub active_tier: PresentTier,
    pub adapter_name: String,
    pub overlay_supported: Option<bool>,
    pub nv12_overlay_flags: Option<u32>,
    pub last_error: Option<String>,
}

impl AtomicStats {
    pub(crate) fn snapshot(&self) -> VideoLayerStats {
        let meta = self.meta.lock().unwrap_or_else(|e| e.into_inner());
        VideoLayerStats {
            frames_presented: self.frames_presented.load(Ordering::Relaxed),
            frames_dropped_superseded: self.frames_dropped_superseded.load(Ordering::Relaxed),
            frames_dropped_busy: self.frames_dropped_busy.load(Ordering::Relaxed),
            frames_dropped_unplaced: self.frames_dropped_unplaced.load(Ordering::Relaxed),
            frames_dropped_lock_busy: self.frames_dropped_lock_busy.load(Ordering::Relaxed),
            frames_dropped_stale_device: self.frames_dropped_stale_device.load(Ordering::Relaxed),
            frames_failed: self.frames_failed.load(Ordering::Relaxed),
            wl_buffer_imports: self.wl_buffer_imports.load(Ordering::Relaxed),
            wl_buffer_releases: self.wl_buffer_releases.load(Ordering::Relaxed),
            deferred_shrink_commits: self.deferred_shrink_commits.load(Ordering::Relaxed),
            kept_frames_shown: self.kept_frames_shown.load(Ordering::Relaxed),
            socket_full: self.socket_full.load(Ordering::Relaxed),
            placements_overdue: self.placements_overdue.load(Ordering::Relaxed),
            views_created: self.views_created.load(Ordering::Relaxed),
            surface_handles_open: self.surface_handles_open.load(Ordering::Relaxed),
            recovery_count: self.recovery_count.load(Ordering::Relaxed),
            active_tier: meta.active_tier,
            adapter_name: meta.adapter_name.clone(),
            overlay_supported: meta.overlay_supported,
            nv12_overlay_flags: meta.nv12_overlay_flags,
            last_error: meta.last_error.clone(),
            panicked: self.panicked.load(Ordering::Acquire),
        }
    }

    /// A picture was shown; `kept` when its tile had been hidden since it came.
    pub(crate) fn count_shown(&self, kept: bool) {
        self.frames_presented.fetch_add(1, Ordering::Relaxed);
        if kept {
            self.kept_frames_shown.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_tier(&self, tier: PresentTier) {
        self.meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_tier = tier;
    }

    pub(crate) fn set_adapter(&self, name: impl Into<String>) {
        self.meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .adapter_name = name.into();
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn set_overlay_info(&self, supported: Option<bool>, nv12_flags: Option<u32>) {
        let mut meta = self.meta.lock().unwrap_or_else(|e| e.into_inner());
        meta.overlay_supported = supported;
        meta.nv12_overlay_flags = nv12_flags;
    }

    pub(crate) fn set_last_error(&self, err: impl Into<String>) {
        self.meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_error = Some(err.into());
    }

    pub(crate) fn record_recovered(&self) {
        self.recovery_count.fetch_add(1, Ordering::Relaxed);
    }
}
