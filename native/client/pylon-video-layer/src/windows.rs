// Windows DirectComposition / D3D11 video layer.
//
// Shares the decoder's unified ID3D11Device (via GpuDevice::d3d11_access()) on the adapter driving
// the window's HMONITOR, creates a lower-slot DirectComposition target (`topmost = false`) beneath
// GPUI's topmost target, and presents decoded NV12 pictures via:
//   Tier 1: NV12 composition surface (CreateSwapChainForCompositionSurfaceHandle + FLIP_SEQUENTIAL
//           + YUV_VIDEO + SetColorSpace1) with atomic size-change swap;
//   Tier 2: BGRA composition swap chain + ID3D11VideoProcessorBlt;
//   Tier 3: BGRA composition swap chain + build-time precompiled HLSL NV12->BGRA pixel shader.
//
// Resize commit synchronization (Ruling 84): grow commits immediately during `place()`; shrink
// defers `dcomp.Commit()` until `commit_deferred()` runs right after GPUI's `window.present()`.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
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
        decode::{D3d11DeviceAccess, DecodeAdapter, GpuDevice, SurfaceLayout},
        present::{DisplaySample, PresentationFeedback, PresentationFlags, PresentedFrame},
    },
};
use pylon_video_output::Rect;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_FAIL, HANDLE, HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_UNKNOWN, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                D3D11_SRV_DIMENSION_TEXTURE2D, D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            },
            Direct3D11::{
                D3D11_BIND_CONSTANT_BUFFER, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
                D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                D3D11_MAP_WRITE, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
                D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_ARRAY_SRV, D3D11_TEX2D_SRV,
                D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE_ADDRESS_CLAMP,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
                D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
                D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
                D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT, D3D11_VPIV_DIMENSION_TEXTURE2D,
                D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Buffer, ID3D11Device,
                ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView,
                ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
                ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
                ID3D11VideoProcessorEnumerator,
            },
            DirectComposition::{
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR, DCompositionCreateDevice,
                DCompositionCreateSurfaceHandle, IDCompositionDevice, IDCompositionRectangleClip,
                IDCompositionTarget, IDCompositionVisual, IDCompositionVisual2,
            },
            Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo},
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    DXGI_COLOR_SPACE_TYPE, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
                    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_RATIONAL,
                    DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
                DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_FRAME_STATISTICS,
                DXGI_PRESENT_DO_NOT_WAIT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
                DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1,
                IDXGIDevice, IDXGIDevice1, IDXGIFactory1, IDXGIFactory2, IDXGIFactoryMedia,
                IDXGIOutput2, IDXGIOutput3, IDXGISwapChain1, IDXGISwapChain3,
            },
            Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
        },
        System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    },
    core::{BOOL, HRESULT, IUnknown, Interface},
};
use windows_numerics::Matrix3x2;

use crate::{
    FaultInjection, PlatformLayer, PresentTier, TileId, TilePlacement, VideoLayerConfig,
    VideoLayerError, VideoLayerStats,
    color::{ColorMatrix, ColorRange, ResolvedColor, resolve_color, yuv_to_rgb_rows},
    layout::{PhysicalRect, clamp_source_crop, fit_picture, is_shrink, snap_physical},
    stats::AtomicStats,
};

const COMPOSITIONOBJECT_ALL_ACCESS: u32 = 0x0003;
const CONTEXT_LOCK_TIMEOUT: Duration = Duration::from_millis(15);
const CONTEXT_STUCK_THRESHOLD: Duration = Duration::from_millis(500);

const VS_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nv12_vs.dxbc"));
const PS_2D_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nv12_ps_2d.dxbc"));
const PS_ARRAY_DXBC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nv12_ps_array.dxbc"));

enum Msg {
    Frame {
        frame: Box<PresentedFrame>,
        handout: Instant,
    },
    SinkRemoved(SinkId),
    InjectFault(FaultInjection),
    Shutdown,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HlslParams {
    uv_rect: [f32; 4],
    row_r: [f32; 4],
    row_g: [f32; 4],
    row_b: [f32; 4],
    slice_info: [f32; 4],
}

struct TileVisual {
    visual: IDCompositionVisual,
    clip: IDCompositionRectangleClip,
    placement: Option<TilePlacement>,
    last_phys: Option<PhysicalRect>,
    content_size: Option<(u32, u32)>,
    last_visible: Option<Rect>,
    has_content: bool,
}

struct Shared {
    dcomp: Option<IDCompositionDevice>,
    root: Option<IDCompositionVisual>,
    target: Option<IDCompositionTarget>,
    tiles: BTreeMap<TileId, TileVisual>,
    sink_to_tile: HashMap<SinkId, TileId>,
    tile_to_sink: HashMap<TileId, SinkId>,
    pending_shrink_commit: bool,
    handles_to_close: Vec<HANDLE>,
}

// SAFETY: DirectComposition COM interfaces are serialized by `Mutex<Shared>`.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Drop for Shared {
    fn drop(&mut self) {
        self.release_composition();
    }
}

impl Shared {
    fn commit(&self) {
        if let Some(dcomp) = &self.dcomp {
            // SAFETY: COM call on our own DirectComposition device.
            unsafe {
                let _ = dcomp.Commit();
            }
        }
    }

    /// Explicit Phase 0 verified teardown order: detach visuals, detach root from target,
    /// drop root and target, commit and release `IDCompositionDevice` (freeing the HWND's
    /// lower-slot target so recovery `CreateTargetForHwnd(hwnd, false)` succeeds), then
    /// `CloseHandle` all composition surface handles.
    fn release_composition(&mut self) {
        for (_, tv) in std::mem::take(&mut self.tiles) {
            // SAFETY: detach content and visual before releasing root/target.
            unsafe {
                let _ = tv.visual.SetContent(None::<&IUnknown>);
                if let Some(root) = &self.root {
                    let _ = root.RemoveVisual(&tv.visual);
                }
            }
        }
        if let Some(target) = &self.target {
            // SAFETY: detach root from target before releasing target.
            unsafe {
                let _ = target.SetRoot(None::<&IDCompositionVisual>);
            }
        }
        self.root.take();
        self.target.take();
        if let Some(dcomp) = self.dcomp.take() {
            // SAFETY: flush target detachment and release the dcomp device before CloseHandle.
            unsafe {
                let _ = dcomp.Commit();
                let _ = dcomp.WaitForCommitCompletion();
            }
            drop(dcomp);
        }
        for handle in self.handles_to_close.drain(..) {
            if !handle.is_invalid() {
                // SAFETY: owned surface handles from DCompositionCreateSurfaceHandle.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    fn ensure_tile(&mut self, tile: TileId) -> windows::core::Result<&mut TileVisual> {
        if !self.tiles.contains_key(&tile) {
            let Some(dcomp) = self.dcomp.as_ref() else {
                return Err(windows::core::Error::from(E_FAIL));
            };
            // SAFETY: COM calls on our own DirectComposition device and root visual.
            let tv = unsafe {
                let visual = dcomp.CreateVisual()?;
                if let Ok(v2) = visual.cast::<IDCompositionVisual2>() {
                    let _ = v2
                        .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR);
                }
                let clip = dcomp.CreateRectangleClip()?;
                if let Some(root) = &self.root {
                    root.AddVisual(&visual, true, None::<&IDCompositionVisual>)?;
                }
                TileVisual {
                    visual,
                    clip,
                    placement: None,
                    last_phys: None,
                    content_size: None,
                    last_visible: None,
                    has_content: false,
                }
            };
            self.tiles.insert(tile, tv);
        }
        Ok(self.tiles.get_mut(&tile).expect("tile just inserted"))
    }

    fn apply_tile_visual(&mut self, tile: TileId) -> windows::core::Result<bool> {
        let Some(t) = self.tiles.get_mut(&tile) else {
            return Ok(false);
        };
        let Some(p) = t.placement else {
            return Ok(false);
        };
        if !p.visible || p.rect.width <= 0.0 || p.rect.height <= 0.0 {
            let zero_clip = t.last_phys.is_some();
            // SAFETY: collapse clip to empty rectangle so hidden tile shows nothing.
            unsafe {
                let _ = t.clip.SetLeft2(0.0);
                let _ = t.clip.SetTop2(0.0);
                let _ = t.clip.SetRight2(0.0);
                let _ = t.clip.SetBottom2(0.0);
                let _ = t.visual.SetClip(&t.clip);
            }
            t.last_phys = None;
            return Ok(zero_clip);
        }

        let container = snap_physical(p.rect, p.scale);
        let Some((cw, ch)) = t.content_size else {
            return Ok(false);
        };
        let vis = t.last_visible.unwrap_or(Rect {
            x: 0,
            y: 0,
            width: cw,
            height: ch,
        });
        let (dst, raw_crop) = fit_picture(container, vis, p.fit);
        if dst.width <= 0 || dst.height <= 0 {
            return Ok(false);
        }
        let shrunk = t.has_content && is_shrink(t.last_phys, dst);
        t.last_phys = Some(dst);
        let Some(crop) = clamp_source_crop(raw_crop, cw, ch) else {
            return Ok(false);
        };

        let sx = dst.width as f32 / crop.width as f32;
        let sy = dst.height as f32 / crop.height as f32;
        let tx = dst.x as f32 - (crop.x as f32) * sx;
        let ty = dst.y as f32 - (crop.y as f32) * sy;
        let matrix = Matrix3x2 {
            M11: sx,
            M12: 0.0,
            M21: 0.0,
            M22: sy,
            M31: tx,
            M32: ty,
        };
        // SAFETY: COM calls on owned visual and clip objects.
        unsafe {
            t.clip.SetLeft2(crop.x as f32)?;
            t.clip.SetTop2(crop.y as f32)?;
            t.clip.SetRight2((crop.x + crop.width) as f32)?;
            t.clip.SetBottom2((crop.y + crop.height) as f32)?;
            t.visual.SetClip(&t.clip)?;
            t.visual.SetTransform2(&matrix)?;
        }
        Ok(shrunk)
    }

    fn remove_tile(&mut self, tile: TileId) {
        if let Some(sink) = self.tile_to_sink.remove(&tile)
            && self.sink_to_tile.get(&sink) == Some(&tile)
        {
            self.sink_to_tile.remove(&sink);
        }
        if let Some(t) = self.tiles.remove(&tile) {
            // SAFETY: detach visual from root and commit.
            unsafe {
                let _ = t.visual.SetContent(None::<&IUnknown>);
                if let Some(root) = &self.root {
                    let _ = root.RemoveVisual(&t.visual);
                }
            }
            self.commit();
        }
    }
}

/// D3D11 device access used by the presentation thread: either the decoder's unified device
/// (normal path) or a standalone presentation device (when running in software-only degraded mode).
enum PresentDevice {
    Unified(D3d11DeviceAccess),
    Standalone {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        adapter_name: String,
    },
}

// SAFETY: D3D11 devices are free-threaded and immediate context access is serialized.
unsafe impl Send for PresentDevice {}

impl PresentDevice {
    fn device(&self) -> &ID3D11Device {
        match self {
            PresentDevice::Unified(a) => a.device(),
            PresentDevice::Standalone { device, .. } => device,
        }
    }

    fn expected_device_id(&self) -> Option<u64> {
        match self {
            PresentDevice::Unified(a) => Some(a.device_id()),
            PresentDevice::Standalone { .. } => None,
        }
    }

    fn try_with_context<R>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&ID3D11DeviceContext) -> R,
    ) -> Option<R> {
        match self {
            PresentDevice::Unified(a) => a.try_with_context(timeout, f),
            PresentDevice::Standalone { context, .. } => Some(f(context)),
        }
    }

    fn mark_stuck(&self) {
        if let PresentDevice::Unified(a) = self {
            a.mark_stuck();
        }
    }

    fn is_unusable(&self) -> bool {
        match self {
            PresentDevice::Unified(a) => a.is_unusable(),
            PresentDevice::Standalone { device, .. } => {
                // SAFETY: plain COM call.
                unsafe { device.GetDeviceRemovedReason() }.is_err()
            }
        }
    }

    fn adapter_name(&self) -> &str {
        match self {
            PresentDevice::Unified(a) => a.adapter_name(),
            PresentDevice::Standalone { adapter_name, .. } => adapter_name,
        }
    }
}

pub(crate) struct WindowsVideoLayer {
    shared: Arc<Mutex<Shared>>,
    stats: Arc<AtomicStats>,
    feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    recovery_reason: Arc<Mutex<Option<String>>>,
    gpu_device: Option<GpuDevice>,
    adapter: DecodeAdapter,
    tx: Sender<Msg>,
    shutdown_called: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WindowsVideoLayer {
    pub(crate) unsafe fn open(
        window_handle: RawWindowHandle,
        _display_handle: RawDisplayHandle,
        config: VideoLayerConfig,
    ) -> Result<Arc<Self>, VideoLayerError> {
        let RawWindowHandle::Win32(w) = window_handle else {
            return Err(VideoLayerError::UnsupportedPlatform(
                "Win32 HWND required on Windows".into(),
            ));
        };
        let hwnd = HWND(w.hwnd.get() as *mut c_void);

        let stats = Arc::new(AtomicStats::default());
        let feedback = Arc::new(Mutex::new(None));
        let recovery_reason = Arc::new(Mutex::new(None));

        // Resolve HMONITOR -> exact DXGI adapter LUID unless overridden.
        let (monitor_adapter, monitor_hmon) = adapter_for_window(hwnd);
        let adapter = config
            .adapter_override
            .or(monitor_adapter)
            .unwrap_or(DecodeAdapter::System);

        let (gpu_device, present_dev) = if config.force_software {
            let standalone = create_standalone_device(&adapter)
                .map_err(|e| VideoLayerError::DeviceFailed(format!("standalone D3D11: {e}")))?;
            (Some(GpuDevice::software_only()), standalone)
        } else {
            match GpuDevice::open_native(SurfaceLayout::DriverDefault, &adapter) {
                Ok(dev) => match dev.d3d11_access() {
                    Some(access) => (Some(dev), PresentDevice::Unified(access)),
                    None => {
                        let standalone = create_standalone_device(&adapter).map_err(|e| {
                            VideoLayerError::DeviceFailed(format!("standalone D3D11: {e}"))
                        })?;
                        (Some(dev), standalone)
                    }
                },
                Err(err) => {
                    tracing::warn!(%adapter, ?err, "native D3D11 open failed; falling back to software decode");
                    stats.set_last_error(format!("{err:?}"));
                    let standalone = create_standalone_device(&adapter).map_err(|e| {
                        VideoLayerError::DeviceFailed(format!("fallback D3D11: {e}"))
                    })?;
                    (Some(GpuDevice::software_only()), standalone)
                }
            }
        };

        stats.set_adapter(present_dev.adapter_name().to_string());
        let (ov_supported, ov_flags) =
            query_nv12_overlay_support(present_dev.device(), monitor_hmon);
        stats.set_overlay_info(ov_supported, ov_flags);
        tracing::info!(
            adapter = present_dev.adapter_name(),
            ?ov_supported,
            ?ov_flags,
            "Windows video layer initialized"
        );

        // Create DirectComposition lower-slot target beneath GPUI's topmost target.
        // SAFETY: COM calls on our own D3D11 device and GPUI's live HWND.
        let shared = unsafe {
            let dxgi: IDXGIDevice = present_dev
                .device()
                .cast()
                .map_err(|e| VideoLayerError::InitFailed(format!("IDXGIDevice: {e}")))?;
            // DXGI's default maximum frame latency is 3 across the entire device (all swap chains
            // combined). With 4+ concurrent video tiles on one device, raise it to the DXGI max
            // (16) so lockstep tile presents do not trip DXGI_ERROR_WAS_STILL_DRAWING.
            if let Ok(dxgi1) = dxgi.cast::<IDXGIDevice1>() {
                let _ = dxgi1.SetMaximumFrameLatency(16);
            }
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi).map_err(|e| {
                VideoLayerError::InitFailed(format!("DCompositionCreateDevice: {e}"))
            })?;
            let target = dcomp.CreateTargetForHwnd(hwnd, false).map_err(|e| {
                VideoLayerError::InitFailed(format!(
                    "CreateTargetForHwnd(hwnd, false) failed ({:#x}): {e}",
                    e.code().0
                ))
            })?;
            let root = dcomp
                .CreateVisual()
                .map_err(|e| VideoLayerError::InitFailed(format!("CreateVisual: {e}")))?;
            target
                .SetRoot(&root)
                .map_err(|e| VideoLayerError::InitFailed(format!("SetRoot: {e}")))?;
            dcomp
                .Commit()
                .map_err(|e| VideoLayerError::InitFailed(format!("dcomp Commit: {e}")))?;
            Arc::new(Mutex::new(Shared {
                dcomp: Some(dcomp),
                root: Some(root),
                target: Some(target),
                tiles: BTreeMap::new(),
                sink_to_tile: HashMap::new(),
                tile_to_sink: HashMap::new(),
                pending_shrink_commit: false,
                handles_to_close: Vec::new(),
            }))
        };

        let (tx, rx) = mpsc::channel();
        let thread_shared = shared.clone();
        let thread_stats = stats.clone();
        let thread_fb = feedback.clone();
        let thread_recovery = recovery_reason.clone();
        let hwnd_raw = hwnd.0 as isize;

        let thread = std::thread::Builder::new()
            .name("pylon-video-dcomp".into())
            .spawn(move || {
                let loop_stats = thread_stats.clone();
                let loop_recovery = thread_recovery.clone();
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    run_dcomp_loop(
                        present_dev,
                        HWND(hwnd_raw as *mut c_void),
                        thread_shared,
                        rx,
                        loop_stats,
                        thread_fb,
                        loop_recovery,
                    );
                }));
                if res.is_err() {
                    tracing::error!("pylon-video-dcomp thread panicked");
                    thread_stats.panicked.store(true, Ordering::Release);
                    thread_stats.set_last_error("dcomp video thread panicked");
                    let mut guard = thread_recovery.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.is_none() {
                        *guard = Some("dcomp video thread panicked".into());
                    }
                }
            })
            .map_err(|e| VideoLayerError::InitFailed(format!("spawn dcomp thread: {e}")))?;

        Ok(Arc::new(Self {
            shared,
            stats,
            feedback,
            recovery_reason,
            gpu_device,
            adapter,
            tx,
            shutdown_called: AtomicBool::new(false),
            thread: Mutex::new(Some(thread)),
        }))
    }
}

impl PlatformLayer for WindowsVideoLayer {
    fn bind_sink(&self, tile: TileId, sink: SinkId) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let _ = s.ensure_tile(tile);
        if let Some(old_sink) = s.tile_to_sink.insert(tile, sink) {
            s.sink_to_tile.remove(&old_sink);
        }
        s.sink_to_tile.insert(sink, tile);
    }

    fn unbind_tile(&self, tile: TileId) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.remove_tile(tile);
    }

    fn place(&self, tile: TileId, placement: TilePlacement) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(tv) = s.ensure_tile(tile) else {
            return;
        };
        if tv.placement == Some(placement) {
            return;
        }
        tv.placement = Some(placement);
        match s.apply_tile_visual(tile) {
            Ok(true) => {
                // Shrinking: defer dcomp.Commit() until after GPUI's window.present() (Ruling 84).
                s.pending_shrink_commit = true;
            }
            Ok(false) => {
                // Growing / initial / move-only: commit immediately.
                s.pending_shrink_commit = false;
                s.commit();
            }
            Err(err) => {
                self.stats
                    .set_last_error(format!("tile visual update failed: {err}"));
            }
        }
    }

    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)> {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = s.tiles.get(&tile)?;
        if !t.has_content {
            return None;
        }
        let (w, h) = t
            .last_visible
            .map(|v| (v.width, v.height))
            .or(t.content_size)?;
        if w > 0 && h > 0 { Some((w, h)) } else { None }
    }

    fn set_client_inset(&self, _x: f32, _y: f32) {}

    fn commit_deferred(&self) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !s.pending_shrink_commit {
            return;
        }
        s.pending_shrink_commit = false;
        s.commit();
        self.stats
            .deferred_shrink_commits
            .fetch_add(1, Ordering::Relaxed);
    }

    fn set_feedback(&self, feedback: Arc<dyn PresentationFeedback>) {
        *self.feedback.lock().unwrap_or_else(|e| e.into_inner()) = Some(feedback);
    }

    fn send_frame(&self, frame: PresentedFrame, handout: Instant) {
        let _ = self.tx.send(Msg::Frame {
            frame: Box::new(frame),
            handout,
        });
    }

    fn sink_removed(&self, sink: SinkId) {
        let _ = self.tx.send(Msg::SinkRemoved(sink));
    }

    fn inject_fault(&self, fault: FaultInjection) {
        match &fault {
            FaultInjection::HoldContextLockMs(ms) => {
                if let Some(access) = self.gpu_device.as_ref().and_then(GpuDevice::d3d11_access) {
                    let dur = Duration::from_millis(*ms);
                    std::thread::Builder::new()
                        .name("pylon-m20-fault".into())
                        .spawn(move || {
                            let _ = access.try_with_context(Duration::from_secs(2), |_| {
                                std::thread::sleep(dur);
                            });
                        })
                        .ok();
                }
            }
            FaultInjection::SimulateDeviceStuck => {
                if let Some(dev) = &self.gpu_device {
                    dev.mark_stuck();
                }
            }
            _ => {}
        }
        let _ = self.tx.send(Msg::InjectFault(fault));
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
            return Some("D3D11 device lost or stuck".into());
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
        SurfaceLayout::DriverDefault
    }

    fn stats(&self) -> VideoLayerStats {
        self.stats.snapshot()
    }

    fn shutdown(&self) {
        if self.shutdown_called.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(handle) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_composition();
    }
}

impl Drop for WindowsVideoLayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct HlslResources {
    vs: ID3D11VertexShader,
    ps_2d: ID3D11PixelShader,
    ps_array: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cb: ID3D11Buffer,
}

impl HlslResources {
    fn new(device: &ID3D11Device) -> windows::core::Result<Self> {
        // SAFETY: creating shaders/sampler/cbuffer from build-time precompiled DXBC bytes.
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(VS_DXBC, None, Some(&mut vs))?;
            let mut ps_2d = None;
            device.CreatePixelShader(PS_2D_DXBC, None, Some(&mut ps_2d))?;
            let mut ps_array = None;
            device.CreatePixelShader(PS_ARRAY_DXBC, None, Some(&mut ps_array))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<HlslParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cb = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cb))?;

            Ok(Self {
                vs: vs.unwrap(),
                ps_2d: ps_2d.unwrap(),
                ps_array: ps_array.unwrap(),
                sampler: sampler.unwrap(),
                cb: cb.unwrap(),
            })
        }
    }
}

enum ChainBackend {
    Tier1Nv12 {
        dcomp_surface: IUnknown,
        surface_handle: HANDLE,
        color: ResolvedColor,
    },
    Tier2BgraVp {
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        color: ResolvedColor,
    },
    Tier3BgraHlsl,
}

struct TileChain {
    swap: IDXGISwapChain1,
    size: (u32, u32),
    tier: PresentTier,
    backend: ChainBackend,
    held: Option<PresentedFrame>,
    staging_nv12: Option<(u32, u32, ID3D11Texture2D)>,
    last_stat_present_count: u32,
    last_stat_refresh_count: u32,
    last_stat_sync_qpc: i64,
}

#[allow(clippy::too_many_arguments)]
fn run_dcomp_loop(
    dev: PresentDevice,
    hwnd: HWND,
    shared: Arc<Mutex<Shared>>,
    rx: Receiver<Msg>,
    stats: Arc<AtomicStats>,
    feedback: Arc<Mutex<Option<Arc<dyn PresentationFeedback>>>>,
    recovery_reason: Arc<Mutex<Option<String>>>,
) {
    let Ok((factory2, factory_media)) = factories_for_device(dev.device()) else {
        *recovery_reason.lock().unwrap_or_else(|e| e.into_inner()) =
            Some("failed to query DXGI factories from D3D11 device".into());
        return;
    };
    let video_dev: Option<ID3D11VideoDevice> = dev.device().cast().ok();
    let hlsl = HlslResources::new(dev.device()).ok();

    let qpc_freq = query_qpc_freq();
    let mut tier1_disabled = false;
    let mut tier2_disabled = video_dev.is_none();
    let mut forced_tier: Option<PresentTier> = None;
    let mut fail_next_device = false;
    let mut lock_busy_since: Option<Instant> = None;

    let mut chains: HashMap<TileId, TileChain> = HashMap::new();
    let mut pending: BTreeMap<SinkId, (PresentedFrame, Instant)> = BTreeMap::new();

    loop {
        if pending.is_empty() {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Msg::Frame { frame, handout }) => {
                    let frame = *frame;
                    pending.insert(frame.picture.sink, (frame, handout));
                }
                Ok(Msg::SinkRemoved(sink)) => {
                    handle_sink_removed(sink, &shared, &mut chains);
                    continue;
                }
                Ok(Msg::InjectFault(fault)) => {
                    apply_fault(fault, &mut fail_next_device, &mut forced_tier);
                    continue;
                }
                Ok(Msg::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Probe the shared D3D11 context lock while tiles are active so an M20
                    // lock hold triggers recovery after 500 ms even when the hung decoder
                    // itself stops producing new frames.
                    if lock_busy_since.is_some() || !chains.is_empty() {
                        if dev
                            .try_with_context(Duration::from_millis(15), |_| ())
                            .is_some()
                        {
                            lock_busy_since = None;
                        } else {
                            let since = *lock_busy_since.get_or_insert_with(Instant::now);
                            stats
                                .frames_dropped_lock_busy
                                .fetch_add(1, Ordering::Relaxed);
                            if since.elapsed() >= Duration::from_millis(500) {
                                dev.mark_stuck();
                                set_recovery(
                                    &recovery_reason,
                                    &stats,
                                    "D3D11 context lock busy >= 500 ms",
                                );
                                break;
                            }
                        }
                    }
                    if dev.is_unusable() {
                        set_recovery(&recovery_reason, &stats, "D3D11 device lost or stuck");
                        break;
                    }
                    continue;
                }
            }
        }

        let mut shutdown = false;
        for msg in rx.try_iter() {
            match msg {
                Msg::Frame { frame, handout } => {
                    let frame = *frame;
                    if let Some(_old) = pending.insert(frame.picture.sink, (frame, handout)) {
                        stats
                            .frames_dropped_superseded
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                Msg::SinkRemoved(sink) => {
                    pending.remove(&sink);
                    handle_sink_removed(sink, &shared, &mut chains);
                }
                Msg::InjectFault(fault) => {
                    apply_fault(fault, &mut fail_next_device, &mut forced_tier);
                }
                Msg::Shutdown => {
                    shutdown = true;
                    break;
                }
            }
        }
        if shutdown {
            break;
        }

        if fail_next_device {
            set_recovery(
                &recovery_reason,
                &stats,
                "injected DXGI_ERROR_DEVICE_REMOVED",
            );
            break;
        }
        if dev.is_unusable() {
            set_recovery(&recovery_reason, &stats, "D3D11 device lost or stuck");
            break;
        }

        let Some((sink, (frame, handout))) = pending.pop_first() else {
            continue;
        };

        let tile_id = {
            let s = shared.lock().unwrap_or_else(|e| e.into_inner());
            s.sink_to_tile.get(&sink).copied()
        };
        let Some(tile_id) = tile_id else {
            stats
                .frames_dropped_unplaced
                .fetch_add(1, Ordering::Relaxed);
            continue;
        };

        // Reject stale-device frames cleanly during recovery transitions.
        if let Some(expected_id) = dev.expected_device_id()
            && let Some((_, _, frame_dev_id)) = frame.picture.surface.d3d11_texture()
            && frame_dev_id != expected_id
        {
            stats
                .frames_dropped_stale_device
                .fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let (coded_w, coded_h) = frame.picture.surface.size();
        let vis = frame.picture.visible;
        if coded_w == 0 || coded_h == 0 || vis.width == 0 || vis.height == 0 {
            stats.frames_failed.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let out_size = ((coded_w + 1) & !1, (coded_h + 1) & !1);
        let color = resolve_color(frame.picture.color, coded_h);

        let want_recreate = chains.get(&tile_id).is_none_or(|c| {
            c.size != out_size
                || forced_tier.is_some_and(|ft| ft != c.tier)
                || matches!(&c.backend, ChainBackend::Tier1Nv12 { color: cc, .. } if *cc != color)
                || matches!(&c.backend, ChainBackend::Tier2BgraVp { color: cc, .. } if *cc != color)
        });

        // If size/tier/color changed, create the new swap chain, render the FIRST frame into it,
        // and swap visual content atomically before dropping the old chain (zero black flash).
        if want_recreate {
            let Some(dcomp) = ({
                let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                s.dcomp.clone()
            }) else {
                break;
            };
            let new_chain = create_tile_chain(
                dev.device(),
                &dcomp,
                &factory2,
                factory_media.as_ref(),
                video_dev.as_ref(),
                hlsl.as_ref(),
                out_size,
                color,
                forced_tier,
                &mut tier1_disabled,
                &mut tier2_disabled,
            );
            let mut new_chain = match new_chain {
                Ok(c) => c,
                Err(err) => {
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    stats.set_last_error(format!("create swap chain: {err}"));
                    if dev.is_unusable() {
                        set_recovery(
                            &recovery_reason,
                            &stats,
                            "D3D11 device lost during swap-chain creation",
                        );
                        break;
                    }
                    continue;
                }
            };

            let render_res = render_and_present(
                &dev,
                &mut new_chain,
                &frame,
                video_dev.as_ref(),
                hlsl.as_ref(),
                color,
                &mut lock_busy_since,
                &stats,
                &mut tier2_disabled,
            );
            match render_res {
                PresentOutcome::Presented => {
                    // Atomically bind new chain/surface to visual and commit.
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if let Ok(tv) = s.ensure_tile(tile_id) {
                        // SAFETY: COM calls on our visual and swap chain / dcomp surface.
                        let set_res = unsafe {
                            match &new_chain.backend {
                                ChainBackend::Tier1Nv12 { dcomp_surface, .. } => {
                                    tv.visual.SetContent(dcomp_surface)
                                }
                                _ => tv.visual.SetContent(&new_chain.swap),
                            }
                        };
                        if set_res.is_ok() {
                            tv.content_size = Some(out_size);
                            tv.last_visible = Some(vis);
                            tv.has_content = true;
                            let _ = s.apply_tile_visual(tile_id);
                            s.commit();
                        }
                    }
                    if let Some(old_chain) = chains.insert(tile_id, new_chain) {
                        retire_chain(old_chain, &mut s);
                    }
                    drop(s);

                    if let Some(chain) = chains.get_mut(&tile_id) {
                        stats.set_tier(chain.tier);
                        stats.frames_presented.fetch_add(1, Ordering::Relaxed);
                        report_dxgi_feedback(
                            chain,
                            hwnd,
                            sink,
                            frame.frame,
                            handout,
                            qpc_freq,
                            &feedback,
                        );
                        chain.held = Some(frame);
                    }
                }
                PresentOutcome::Busy => {
                    stats.frames_dropped_busy.fetch_add(1, Ordering::Relaxed);
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    retire_chain(new_chain, &mut s);
                }
                PresentOutcome::LockTimeout { stuck } => {
                    stats
                        .frames_dropped_lock_busy
                        .fetch_add(1, Ordering::Relaxed);
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    retire_chain(new_chain, &mut s);
                    if stuck {
                        dev.mark_stuck();
                        set_recovery(
                            &recovery_reason,
                            &stats,
                            "D3D11 context lock busy >= 500 ms",
                        );
                        break;
                    }
                }
                PresentOutcome::DeviceLost(msg) => {
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    retire_chain(new_chain, &mut s);
                    set_recovery(&recovery_reason, &stats, msg);
                    break;
                }
                PresentOutcome::RetryNextTier => {
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    retire_chain(new_chain, &mut s);
                    pending.insert(sink, (frame, handout));
                }
                PresentOutcome::Failed(msg) => {
                    stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                    stats.set_last_error(msg);
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    retire_chain(new_chain, &mut s);
                }
            }
            continue;
        }

        let Some(chain) = chains.get_mut(&tile_id) else {
            continue;
        };
        match render_and_present(
            &dev,
            chain,
            &frame,
            video_dev.as_ref(),
            hlsl.as_ref(),
            color,
            &mut lock_busy_since,
            &stats,
            &mut tier2_disabled,
        ) {
            PresentOutcome::Presented => {
                {
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(tv) = s.tiles.get_mut(&tile_id)
                        && tv.last_visible != Some(vis)
                    {
                        tv.last_visible = Some(vis);
                        let _ = s.apply_tile_visual(tile_id);
                        s.commit();
                    }
                }
                stats.set_tier(chain.tier);
                stats.frames_presented.fetch_add(1, Ordering::Relaxed);
                report_dxgi_feedback(chain, hwnd, sink, frame.frame, handout, qpc_freq, &feedback);
                chain.held = Some(frame);
            }
            PresentOutcome::Busy => {
                stats.frames_dropped_busy.fetch_add(1, Ordering::Relaxed);
            }
            PresentOutcome::LockTimeout { stuck } => {
                stats
                    .frames_dropped_lock_busy
                    .fetch_add(1, Ordering::Relaxed);
                if stuck {
                    dev.mark_stuck();
                    set_recovery(
                        &recovery_reason,
                        &stats,
                        "D3D11 context lock busy >= 500 ms",
                    );
                    break;
                }
            }
            PresentOutcome::DeviceLost(msg) => {
                set_recovery(&recovery_reason, &stats, msg);
                break;
            }
            PresentOutcome::RetryNextTier => {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(old) = chains.remove(&tile_id) {
                    retire_chain(old, &mut s);
                }
                pending.insert(sink, (frame, handout));
            }
            PresentOutcome::Failed(msg) => {
                stats.frames_failed.fetch_add(1, Ordering::Relaxed);
                stats.set_last_error(msg);
            }
        }
    }

    // Teardown: detach all tile content and hand handles to Shared so Shared::drop closes them
    // strictly after dcomp.Commit() and dcomp release.
    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
    for tv in s.tiles.values_mut() {
        // SAFETY: detach content from visual before dropping swap chains.
        unsafe {
            let _ = tv.visual.SetContent(None::<&IUnknown>);
        }
        tv.has_content = false;
    }
    for (_, chain) in chains.drain() {
        retire_chain(chain, &mut s);
    }
    s.commit();
}

fn retire_chain(chain: TileChain, shared: &mut Shared) {
    let handle = match chain.backend {
        ChainBackend::Tier1Nv12 { surface_handle, .. } => Some(surface_handle),
        _ => None,
    };
    drop(chain);
    if let Some(h) = handle {
        shared.handles_to_close.push(h);
    }
}

fn handle_sink_removed(
    sink: SinkId,
    shared: &Arc<Mutex<Shared>>,
    chains: &mut HashMap<TileId, TileChain>,
) {
    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&tile_id) = s.sink_to_tile.get(&sink) {
        if let Some(tv) = s.tiles.get_mut(&tile_id) {
            // SAFETY: detach swap chain so compositor releases tile content.
            unsafe {
                let _ = tv.visual.SetContent(None::<&IUnknown>);
            }
            tv.has_content = false;
            tv.content_size = None;
        }
        if let Some(old) = chains.remove(&tile_id) {
            retire_chain(old, &mut s);
        }
        s.commit();
    }
}

fn apply_fault(
    fault: FaultInjection,
    fail_next_device: &mut bool,
    forced_tier: &mut Option<PresentTier>,
) {
    match fault {
        FaultInjection::FailDevice => *fail_next_device = true,
        FaultInjection::ForceTier(tier) => *forced_tier = Some(tier),
        _ => {}
    }
}

fn set_recovery(recovery: &Mutex<Option<String>>, stats: &AtomicStats, reason: impl Into<String>) {
    let reason = reason.into();
    stats.set_last_error(reason.clone());
    let mut guard = recovery.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(reason);
    }
}

#[allow(clippy::too_many_arguments)]
fn create_tile_chain(
    device: &ID3D11Device,
    dcomp: &IDCompositionDevice,
    factory2: &IDXGIFactory2,
    factory_media: Option<&IDXGIFactoryMedia>,
    video_dev: Option<&ID3D11VideoDevice>,
    hlsl: Option<&HlslResources>,
    size: (u32, u32),
    color: ResolvedColor,
    forced_tier: Option<PresentTier>,
    tier1_disabled: &mut bool,
    tier2_disabled: &mut bool,
) -> Result<TileChain, String> {
    let try_tier1 = match forced_tier {
        Some(PresentTier::WindowsTier1Nv12) => true,
        Some(_) => false,
        None => !*tier1_disabled,
    };
    if try_tier1 && let Some(fm) = factory_media {
        match create_tier1_chain(device, dcomp, fm, size, color) {
            Ok(chain) => return Ok(chain),
            Err(err) => {
                tracing::warn!(%err, "Tier 1 NV12 composition surface unavailable; falling back to Tier 2");
                *tier1_disabled = true;
            }
        }
    }

    let try_tier2 = match forced_tier {
        Some(PresentTier::WindowsTier2BgraVp) => true,
        Some(PresentTier::WindowsTier3BgraHlsl) => false,
        _ => !*tier2_disabled,
    };
    if try_tier2 && let Some(vdev) = video_dev {
        match create_tier2_chain(device, factory2, vdev, size, color) {
            Ok(chain) => return Ok(chain),
            Err(err) => {
                tracing::warn!(%err, "Tier 2 BGRA VideoProcessor unavailable; falling back to Tier 3 HLSL");
                *tier2_disabled = true;
            }
        }
    }

    if hlsl.is_some() {
        return create_tier3_chain(device, factory2, size);
    }
    Err("no Windows presentation tier available".into())
}

fn create_tier1_chain(
    device: &ID3D11Device,
    dcomp: &IDCompositionDevice,
    factory_media: &IDXGIFactoryMedia,
    size: (u32, u32),
    color: ResolvedColor,
) -> Result<TileChain, String> {
    // Exact Phase 0 empirically verified creation combination (Ruling 87).
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: size.0,
        Height: size.1,
        Format: DXGI_FORMAT_NV12,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 3,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: DXGI_SWAP_CHAIN_FLAG_YUV_VIDEO.0 as u32,
    };
    // SAFETY: COM calls on owned device/factory/dcomp; handle closed on any failure path.
    unsafe {
        let handle = DCompositionCreateSurfaceHandle(COMPOSITIONOBJECT_ALL_ACCESS, None)
            .map_err(|e| format!("DCompositionCreateSurfaceHandle: {e}"))?;
        let swap = match factory_media.CreateSwapChainForCompositionSurfaceHandle(
            device,
            Some(handle),
            &desc,
            None,
        ) {
            Ok(s) => s,
            Err(e) => {
                let _ = CloseHandle(handle);
                return Err(format!("CreateSwapChainForCompositionSurfaceHandle: {e}"));
            }
        };
        let dcomp_surface = match dcomp.CreateSurfaceFromHandle(handle) {
            Ok(s) => s,
            Err(e) => {
                drop(swap);
                let _ = CloseHandle(handle);
                return Err(format!("CreateSurfaceFromHandle: {e}"));
            }
        };
        let cs_res = swap
            .cast::<IDXGISwapChain3>()
            .and_then(|s3| s3.SetColorSpace1(dxgi_ycbcr_color_space(color)));
        if let Err(e) = cs_res {
            drop(dcomp_surface);
            drop(swap);
            let _ = CloseHandle(handle);
            return Err(format!("SetColorSpace1(NV12): {e}"));
        }
        Ok(TileChain {
            swap,
            size,
            tier: PresentTier::WindowsTier1Nv12,
            backend: ChainBackend::Tier1Nv12 {
                dcomp_surface,
                surface_handle: handle,
                color,
            },
            held: None,
            staging_nv12: None,
            last_stat_present_count: 0,
            last_stat_refresh_count: 0,
            last_stat_sync_qpc: 0,
        })
    }
}

fn create_tier2_chain(
    device: &ID3D11Device,
    factory2: &IDXGIFactory2,
    video_dev: &ID3D11VideoDevice,
    size: (u32, u32),
    color: ResolvedColor,
) -> Result<TileChain, String> {
    let desc = bgra_swap_desc(size);
    // SAFETY: COM calls on owned objects.
    unsafe {
        let swap = factory2
            .CreateSwapChainForComposition(device, &desc, None)
            .map_err(|e| format!("CreateSwapChainForComposition(BGRA): {e}"))?;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size.0,
            InputHeight: size.1,
            OutputFrameRate: rate,
            OutputWidth: size.0,
            OutputHeight: size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = video_dev
            .CreateVideoProcessorEnumerator(&content)
            .map_err(|e| format!("CreateVideoProcessorEnumerator: {e}"))?;
        let processor = video_dev
            .CreateVideoProcessor(&enumerator, 0)
            .map_err(|e| format!("CreateVideoProcessor: {e}"))?;
        Ok(TileChain {
            swap,
            size,
            tier: PresentTier::WindowsTier2BgraVp,
            backend: ChainBackend::Tier2BgraVp {
                enumerator,
                processor,
                color,
            },
            held: None,
            staging_nv12: None,
            last_stat_present_count: 0,
            last_stat_refresh_count: 0,
            last_stat_sync_qpc: 0,
        })
    }
}

fn create_tier3_chain(
    device: &ID3D11Device,
    factory2: &IDXGIFactory2,
    size: (u32, u32),
) -> Result<TileChain, String> {
    let desc = bgra_swap_desc(size);
    // SAFETY: COM call on owned objects.
    let swap = unsafe { factory2.CreateSwapChainForComposition(device, &desc, None) }
        .map_err(|e| format!("CreateSwapChainForComposition(HLSL): {e}"))?;
    Ok(TileChain {
        swap,
        size,
        tier: PresentTier::WindowsTier3BgraHlsl,
        backend: ChainBackend::Tier3BgraHlsl,
        held: None,
        staging_nv12: None,
        last_stat_present_count: 0,
        last_stat_refresh_count: 0,
        last_stat_sync_qpc: 0,
    })
}

fn bgra_swap_desc(size: (u32, u32)) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: size.0,
        Height: size.1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 3,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    }
}

enum PresentOutcome {
    Presented,
    Busy,
    LockTimeout { stuck: bool },
    DeviceLost(String),
    RetryNextTier,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
fn render_and_present(
    dev: &PresentDevice,
    chain: &mut TileChain,
    frame: &PresentedFrame,
    video_dev: Option<&ID3D11VideoDevice>,
    hlsl: Option<&HlslResources>,
    color: ResolvedColor,
    lock_busy_since: &mut Option<Instant>,
    _stats: &AtomicStats,
    tier2_disabled: &mut bool,
) -> PresentOutcome {
    let picture = &frame.picture;
    let (coded_w, coded_h) = picture.surface.size();
    let d3d_src = picture.surface.d3d11_texture();
    let cpu_src = picture.surface.cpu_nv12();

    let locked = dev.try_with_context(CONTEXT_LOCK_TIMEOUT, |ctx| -> Result<(), String> {
        // SAFETY: COM calls executed under the timed immediate-context lock.
        unsafe {
            let back: ID3D11Texture2D = chain
                .swap
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer: {e}"))?;

            // Prepare source (texture, slice) — either direct same-device D3D11 surface or CPU
            // upload into a reusable NV12 texture for degraded software mode.
            let owned_upload: Option<ID3D11Texture2D>;
            let (src_tex, src_slice) = if let Some((tex, slice, _)) = d3d_src {
                (tex, slice)
            } else if let Some(planes) = cpu_src {
                let uploaded = upload_cpu_nv12(dev.device(), ctx, chain, coded_w, coded_h, planes)?;
                owned_upload = Some(uploaded);
                (owned_upload.as_ref().unwrap(), 0)
            } else {
                return Err("frame has neither D3D11 texture nor CPU planes".into());
            };

            match &chain.backend {
                ChainBackend::Tier1Nv12 { .. } => {
                    let src_box = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: chain.size.0.min(coded_w),
                        bottom: chain.size.1.min(coded_h),
                        back: 1,
                    };
                    ctx.CopySubresourceRegion(
                        &back,
                        0,
                        0,
                        0,
                        0,
                        src_tex,
                        src_slice,
                        Some(&src_box),
                    );
                    Ok(())
                }
                ChainBackend::Tier2BgraVp {
                    enumerator,
                    processor,
                    color,
                } => {
                    let vdev = video_dev.ok_or_else(|| "missing ID3D11VideoDevice".to_string())?;
                    let vctx: ID3D11VideoContext1 = ctx
                        .cast()
                        .map_err(|e| format!("ID3D11VideoContext1: {e}"))?;
                    vctx.VideoProcessorSetStreamColorSpace1(
                        processor,
                        0,
                        dxgi_ycbcr_color_space(*color),
                    );
                    vctx.VideoProcessorSetOutputColorSpace1(
                        processor,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    );
                    vctx.VideoProcessorSetStreamAutoProcessingMode(processor, 0, false);
                    vctx.VideoProcessorSetStreamFrameFormat(
                        processor,
                        0,
                        D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    );
                    let src_rect = RECT {
                        left: 0,
                        top: 0,
                        right: coded_w as i32,
                        bottom: coded_h as i32,
                    };
                    vctx.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src_rect));

                    let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                        FourCC: 0,
                        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPIV {
                                MipSlice: 0,
                                ArraySlice: src_slice,
                            },
                        },
                    };
                    let mut in_view = None;
                    vdev.CreateVideoProcessorInputView(
                        src_tex,
                        enumerator,
                        &in_desc,
                        Some(&mut in_view),
                    )
                    .map_err(|e| format!("VPIV_FALLBACK:{e}"))?;

                    let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                        },
                    };
                    let mut out_view = None;
                    vdev.CreateVideoProcessorOutputView(
                        &back,
                        enumerator,
                        &out_desc,
                        Some(&mut out_view),
                    )
                    .map_err(|e| format!("VPOV: {e}"))?;
                    let out_view = out_view.unwrap();

                    let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                        Enable: BOOL::from(true),
                        pInputSurface: std::mem::ManuallyDrop::new(in_view),
                        ..Default::default()
                    }];
                    let blt = vctx.VideoProcessorBlt(processor, &out_view, 0, &streams);
                    std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
                    blt.map_err(|e| format!("VideoProcessorBlt: {e}"))
                }
                ChainBackend::Tier3BgraHlsl => {
                    let hlsl = hlsl.ok_or_else(|| "missing HLSL resources".to_string())?;
                    draw_hlsl_nv12(
                        dev.device(),
                        ctx,
                        hlsl,
                        src_tex,
                        src_slice,
                        &back,
                        chain.size,
                        color,
                    )
                }
            }
        }
    });

    let Some(render_res) = locked else {
        let now = Instant::now();
        let since = lock_busy_since.get_or_insert(now);
        let stuck = now.saturating_duration_since(*since) >= CONTEXT_STUCK_THRESHOLD;
        return PresentOutcome::LockTimeout { stuck };
    };
    *lock_busy_since = None;

    if let Err(err) = render_res {
        if err.starts_with("VPIV_FALLBACK:") && hlsl.is_some() {
            *tier2_disabled = true;
            return PresentOutcome::RetryNextTier;
        }
        if dev.is_unusable() {
            return PresentOutcome::DeviceLost(format!("D3D11 device lost during render: {err}"));
        }
        return PresentOutcome::Failed(err);
    }

    // SAFETY: Present on our own swap chain.
    let hr = unsafe { chain.swap.Present(0, DXGI_PRESENT_DO_NOT_WAIT) };
    if hr == DXGI_ERROR_WAS_STILL_DRAWING {
        return PresentOutcome::Busy;
    }
    if is_device_removed_hr(hr) {
        return PresentOutcome::DeviceLost(format!(
            "Present returned device removed ({:#x})",
            hr.0
        ));
    }
    if hr.is_err() {
        return PresentOutcome::Failed(format!("Present failed ({:#x})", hr.0));
    }
    PresentOutcome::Presented
}

unsafe fn upload_cpu_nv12(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    chain: &mut TileChain,
    w: u32,
    h: u32,
    planes: pylon_media::video::decode::Nv12PlanesRef<'_>,
) -> Result<ID3D11Texture2D, String> {
    let reuse = chain
        .staging_nv12
        .as_ref()
        .is_some_and(|(sw, sh, _)| *sw == w && *sh == h);
    if !reuse {
        let st_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&st_desc, None, Some(&mut staging)) }
            .map_err(|e| format!("staging NV12: {e}"))?;
        chain.staging_nv12 = Some((w, h, staging.unwrap()));
    }
    let staging = &chain.staging_nv12.as_ref().unwrap().2;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { ctx.Map(staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped)) }
        .map_err(|e| format!("Map staging NV12: {e}"))?;
    let pitch = mapped.RowPitch as usize;
    let total = pitch * (h as usize + h as usize / 2);
    // SAFETY: mapped staging buffer is `total` writable bytes.
    let buf = unsafe { std::slice::from_raw_parts_mut(mapped.pData.cast::<u8>(), total) };
    let (dst_y, dst_uv) = buf.split_at_mut(pitch * h as usize);
    let w_us = w as usize;
    for row in 0..h as usize {
        dst_y[row * pitch..row * pitch + w_us]
            .copy_from_slice(&planes.y[row * planes.y_stride..row * planes.y_stride + w_us]);
    }
    for row in 0..(h as usize / 2) {
        dst_uv[row * pitch..row * pitch + w_us]
            .copy_from_slice(&planes.uv[row * planes.uv_stride..row * planes.uv_stride + w_us]);
    }
    unsafe { ctx.Unmap(staging, 0) };

    // Copy into a DEFAULT texture with SHADER_RESOURCE bind flag so Tier 1/2/3 all accept it.
    let def_desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut gpu_tex = None;
    unsafe { device.CreateTexture2D(&def_desc, None, Some(&mut gpu_tex)) }
        .map_err(|e| format!("upload NV12 tex: {e}"))?;
    let gpu_tex = gpu_tex.unwrap();
    unsafe { ctx.CopyResource(&gpu_tex, staging) };
    Ok(gpu_tex)
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_hlsl_nv12(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    hlsl: &HlslResources,
    src_tex: &ID3D11Texture2D,
    src_slice: u32,
    back: &ID3D11Texture2D,
    out_size: (u32, u32),
    color: ResolvedColor,
) -> Result<(), String> {
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { src_tex.GetDesc(&mut src_desc) };
    let is_array = src_desc.ArraySize > 1;

    let (y_desc, uv_desc) = if is_array {
        (
            D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        FirstArraySlice: 0,
                        ArraySize: src_desc.ArraySize,
                    },
                },
            },
            D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        FirstArraySlice: 0,
                        ArraySize: src_desc.ArraySize,
                    },
                },
            },
        )
    } else {
        (
            D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            },
            D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            },
        )
    };

    let mut srv_y: Option<ID3D11ShaderResourceView> = None;
    let mut srv_uv: Option<ID3D11ShaderResourceView> = None;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    unsafe {
        device
            .CreateShaderResourceView(src_tex, Some(&y_desc), Some(&mut srv_y))
            .map_err(|e| format!("SRV Y: {e}"))?;
        device
            .CreateShaderResourceView(src_tex, Some(&uv_desc), Some(&mut srv_uv))
            .map_err(|e| format!("SRV UV: {e}"))?;
        device
            .CreateRenderTargetView(back, None, Some(&mut rtv))
            .map_err(|e| format!("RTV: {e}"))?;
    }

    let rows = yuv_to_rgb_rows(color);
    let params = HlslParams {
        uv_rect: [0.0, 0.0, 1.0, 1.0],
        row_r: rows[0],
        row_g: rows[1],
        row_b: rows[2],
        slice_info: [src_slice as f32, 0.0, 0.0, 0.0],
    };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        ctx.Map(&hlsl.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .map_err(|e| format!("Map CB: {e}"))?;
        std::ptr::copy_nonoverlapping(&raw const params, mapped.pData.cast::<HlslParams>(), 1);
        ctx.Unmap(&hlsl.cb, 0);

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: out_size.0 as f32,
            Height: out_size.1 as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        ctx.RSSetViewports(Some(&[vp]));
        ctx.OMSetRenderTargets(Some(&[rtv.clone()]), None);
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(&hlsl.vs, None);
        ctx.VSSetConstantBuffers(0, Some(&[Some(hlsl.cb.clone())]));
        ctx.PSSetShader(
            if is_array {
                &hlsl.ps_array
            } else {
                &hlsl.ps_2d
            },
            None,
        );
        ctx.PSSetConstantBuffers(0, Some(&[Some(hlsl.cb.clone())]));
        ctx.PSSetSamplers(0, Some(&[Some(hlsl.sampler.clone())]));
        ctx.PSSetShaderResources(0, Some(&[srv_y, srv_uv]));
        ctx.Draw(3, 0);
        // Unbind SRVs and RTV so FFmpeg's decoder never sees lingering bindings.
        ctx.PSSetShaderResources(0, Some(&[None, None]));
        ctx.OMSetRenderTargets(Some(&[None]), None);
    }
    Ok(())
}

fn report_dxgi_feedback(
    chain: &mut TileChain,
    hwnd: HWND,
    sink: SinkId,
    frame: u64,
    handout: Instant,
    qpc_freq: i64,
    feedback: &Mutex<Option<Arc<dyn PresentationFeedback>>>,
) {
    let fb = feedback.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(fb) = fb else {
        return;
    };
    let mut st = DXGI_FRAME_STATISTICS::default();
    // SAFETY: queries DXGI presentation stats for our swap chain.
    if unsafe { chain.swap.GetFrameStatistics(&mut st) }.is_err() {
        return;
    }
    if st.PresentCount == 0 || st.PresentCount == chain.last_stat_present_count {
        return;
    }
    let refresh_period = if chain.last_stat_sync_qpc > 0
        && st.PresentRefreshCount > chain.last_stat_refresh_count
        && st.SyncQPCTime > chain.last_stat_sync_qpc
        && qpc_freq > 0
    {
        let dq = (st.SyncQPCTime - chain.last_stat_sync_qpc) as f64;
        let dr = (st.PresentRefreshCount - chain.last_stat_refresh_count) as f64;
        let secs = dq / (qpc_freq as f64 * dr);
        if secs > 0.001 && secs < 0.1 {
            Some(Duration::from_secs_f64(secs))
        } else {
            dwm_refresh_period(hwnd, qpc_freq)
        }
    } else {
        dwm_refresh_period(hwnd, qpc_freq)
    };
    chain.last_stat_present_count = st.PresentCount;
    chain.last_stat_refresh_count = st.PresentRefreshCount;
    chain.last_stat_sync_qpc = st.SyncQPCTime;

    let presented = instant_from_qpc(st.SyncQPCTime, qpc_freq);
    fb.report(DisplaySample {
        sink,
        frame,
        handout,
        presented,
        refresh_period,
        discarded: false,
        flags: PresentationFlags {
            vsync: true,
            hw_clock: true,
            zero_copy: chain.tier == PresentTier::WindowsTier1Nv12,
        },
    });
}

fn dwm_refresh_period(hwnd: HWND, qpc_freq: i64) -> Option<Duration> {
    if qpc_freq <= 0 {
        return None;
    }
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain DWM timing query.
    if unsafe { DwmGetCompositionTimingInfo(hwnd, &mut info) }.is_ok() && info.qpcRefreshPeriod > 0
    {
        let secs = info.qpcRefreshPeriod as f64 / qpc_freq as f64;
        if secs > 0.001 && secs < 0.1 {
            return Some(Duration::from_secs_f64(secs));
        }
    }
    None
}

fn query_qpc_freq() -> i64 {
    let mut freq = 0i64;
    // SAFETY: writes to local i64.
    unsafe {
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    freq
}

fn instant_from_qpc(sync_qpc: i64, qpc_freq: i64) -> Instant {
    let now = Instant::now();
    if sync_qpc <= 0 || qpc_freq <= 0 {
        return now;
    }
    let mut cur = 0i64;
    // SAFETY: writes to local i64.
    if unsafe { QueryPerformanceCounter(&mut cur) }.is_err() {
        return now;
    }
    let delta_qpc = sync_qpc - cur;
    let delta_ns = ((delta_qpc as i128) * 1_000_000_000) / (qpc_freq as i128);
    if delta_ns >= 0 {
        now.checked_add(Duration::from_nanos(delta_ns.min(u64::MAX as i128) as u64))
            .unwrap_or(now)
    } else {
        now.checked_sub(Duration::from_nanos(
            (-delta_ns).min(u64::MAX as i128) as u64
        ))
        .unwrap_or(now)
    }
}

pub(crate) fn dxgi_ycbcr_color_space(color: ResolvedColor) -> DXGI_COLOR_SPACE_TYPE {
    match (color.matrix, color.range) {
        (ColorMatrix::Bt709, ColorRange::Limited) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        (ColorMatrix::Bt709, ColorRange::Full) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
        (ColorMatrix::Bt601, ColorRange::Limited) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
        (ColorMatrix::Bt601, ColorRange::Full) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
    }
}

fn is_device_removed_hr(hr: HRESULT) -> bool {
    hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET || hr == DXGI_ERROR_DEVICE_HUNG
}

fn adapter_for_window(hwnd: HWND) -> (Option<DecodeAdapter>, HMONITOR) {
    // SAFETY: Win32 + DXGI enumeration queries.
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return (None, hmon);
        };
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            let mut out_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(out_idx) {
                if let Ok(desc) = output.GetDesc()
                    && desc.Monitor == hmon
                    && let Ok(ad) = adapter.GetDesc1()
                {
                    return (
                        Some(DecodeAdapter::Luid(
                            ad.AdapterLuid.HighPart,
                            ad.AdapterLuid.LowPart,
                        )),
                        hmon,
                    );
                }
                out_idx += 1;
            }
            idx += 1;
        }
        (None, hmon)
    }
}

fn query_nv12_overlay_support(
    device: &ID3D11Device,
    hmon: HMONITOR,
) -> (Option<bool>, Option<u32>) {
    // SAFETY: DXGI adapter/output overlay queries.
    unsafe {
        let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() else {
            return (None, None);
        };
        let Ok(adapter) = dxgi_dev.GetAdapter() else {
            return (None, None);
        };
        let mut out_idx = 0u32;
        while let Ok(output) = adapter.EnumOutputs(out_idx) {
            let matches = output
                .GetDesc()
                .is_ok_and(|d| hmon.is_invalid() || d.Monitor == hmon);
            if matches {
                let supported = output
                    .cast::<IDXGIOutput2>()
                    .ok()
                    .map(|o2| o2.SupportsOverlays().as_bool());
                let nv12_flags = output
                    .cast::<IDXGIOutput3>()
                    .ok()
                    .and_then(|o3| o3.CheckOverlaySupport(DXGI_FORMAT_NV12, device).ok());
                return (supported, nv12_flags);
            }
            out_idx += 1;
        }
        (None, None)
    }
}

fn factories_for_device(
    device: &ID3D11Device,
) -> windows::core::Result<(IDXGIFactory2, Option<IDXGIFactoryMedia>)> {
    // SAFETY: COM parent chain on our own D3D11 device.
    unsafe {
        let dxgi_dev: IDXGIDevice = device.cast()?;
        let adapter = dxgi_dev.GetAdapter()?;
        let factory2: IDXGIFactory2 = adapter.GetParent()?;
        let factory_media = factory2.cast::<IDXGIFactoryMedia>().ok();
        Ok((factory2, factory_media))
    }
}

fn create_standalone_device(adapter: &DecodeAdapter) -> windows::core::Result<PresentDevice> {
    // SAFETY: standard DXGI + D3D11 creation.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut chosen: Option<IDXGIAdapter1> = None;
        let mut idx = 0u32;
        while let Ok(a) = factory.EnumAdapters1(idx) {
            let desc = a.GetDesc1()?;
            let matched = match adapter {
                DecodeAdapter::System => idx == 0,
                DecodeAdapter::Luid(h, l) => {
                    desc.AdapterLuid.HighPart == *h && desc.AdapterLuid.LowPart == *l
                }
                DecodeAdapter::Named(name) => match name.to_ascii_lowercase().as_str() {
                    "intel" => desc.VendorId == 0x8086,
                    "nvidia" => desc.VendorId == 0x10de,
                    "amd" => desc.VendorId == 0x1002,
                    other => other.parse::<u32>().ok() == Some(idx),
                },
            };
            if matched {
                chosen = Some(a);
                break;
            }
            idx += 1;
        }
        let chosen = match chosen {
            Some(a) => a,
            None => factory.EnumAdapters1(0)?,
        };
        let desc = chosen.GetDesc1()?;
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let adapter_name = String::from_utf16_lossy(&desc.Description[..end]);

        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            &chosen,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 | D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0,
            ),
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.expect("D3D11CreateDevice returned no device");
        let context = context.expect("D3D11CreateDevice returned no context");
        let _ = device
            .cast::<ID3D11Multithread>()
            .map(|m| m.SetMultithreadProtected(true));
        Ok(PresentDevice::Standalone {
            device,
            context,
            adapter_name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dxgi_color_space_mapping_covers_bt709_and_bt601_ranges() {
        assert_eq!(
            dxgi_ycbcr_color_space(ResolvedColor {
                matrix: ColorMatrix::Bt709,
                range: ColorRange::Limited,
            }),
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
        );
        assert_eq!(
            dxgi_ycbcr_color_space(ResolvedColor {
                matrix: ColorMatrix::Bt709,
                range: ColorRange::Full,
            }),
            DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
        );
        assert_eq!(
            dxgi_ycbcr_color_space(ResolvedColor {
                matrix: ColorMatrix::Bt601,
                range: ColorRange::Limited,
            }),
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601
        );
        assert_eq!(
            dxgi_ycbcr_color_space(ResolvedColor {
                matrix: ColorMatrix::Bt601,
                range: ColorRange::Full,
            }),
            DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601
        );
    }

    #[test]
    fn precompiled_hlsl_dxbc_blobs_are_non_empty() {
        assert!(
            VS_DXBC.starts_with(b"DXBC"),
            "VS bytecode must be valid DXBC"
        );
        assert!(
            PS_2D_DXBC.starts_with(b"DXBC"),
            "PS 2D bytecode must be valid DXBC"
        );
        assert!(
            PS_ARRAY_DXBC.starts_with(b"DXBC"),
            "PS array bytecode must be valid DXBC"
        );
    }
}
