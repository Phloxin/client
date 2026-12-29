// The video pipeline's D3D11 devices.
//
// The encoder's: one device the pattern producer or the capture, the video processor and the
// encoder share, on an adapter whose vendor has an encoder here: Intel's Quick Sync, NVIDIA's NVENC
// or AMD's AMF. For a capture it is the adapter that drives the captured
// monitor. A share in a call can be encoded on the CPU, so for it any adapter will do.
//
// The decoder's: one device on the system's default adapter, whatever its vendor. Electron's GPU
// process composites on the default adapter, and a texture shared with it must be opened there. A
// D3D11 fence on it tells when the GPU has finished the work a picture waits for.

#[cfg(feature = "decode")]
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};
use std::{
    sync::{Arc, Condvar, Mutex},
    thread::ThreadId,
    time::Duration,
};

#[cfg(feature = "decode")]
use ::windows::{
    Win32::{
        Foundation::{E_FAIL, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Graphics::{
            Direct3D11::{
                D3D11_FEATURE_D3D11_OPTIONS4, D3D11_FEATURE_DATA_D3D11_OPTIONS4, D3D11_FENCE_FLAG_NONE, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence,
                ID3D11VideoDevice,
            },
            Dxgi::Common::DXGI_FORMAT_NV12,
        },
        System::Threading::{CreateEventW, WaitForSingleObject},
    },
    core::{GUID, PCWSTR},
};
#[cfg(feature = "encode")]
use ::windows::Win32::Graphics::Direct3D11::{D3D11_FEATURE_D3D11_OPTIONS2, D3D11_FEATURE_DATA_D3D11_OPTIONS2};
use ::windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
                ID3D11DeviceContext, ID3D11Multithread,
            },
            Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1},
        },
    },
    core::Interface,
};
use ffmpeg_sys_next as ff;

use crate::{
    Error,
    video::ffi::{Buffer, check},
};

/// Names the encoder's adapter, for tests: an index, `intel` or `nvidia`.
#[cfg(feature = "encode")]
const ADAPTER_VARIABLE: &str = "PYLON_MEDIA_ADAPTER";

/// A vendor whose GPUs have an encoder here.
#[cfg(feature = "encode")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Vendor {
    Intel,
    Nvidia,
    Amd,
}

#[cfg(feature = "encode")]
impl Vendor {
    /// The vendor with the PCI id `id`, `None` without an encoder that is used here. AMD's counts
    /// only as far as `amf` lets it.
    fn of(id: u32, amf: Amf) -> Option<Vendor> {
        match id {
            0x8086 => Some(Vendor::Intel),
            0x10de => Some(Vendor::Nvidia),
            0x1002 if amf != Amf::Off => Some(Vendor::Amd),
            _ => None,
        }
    }
}

/// What AMD's encoder may be used for.
#[cfg(feature = "encode")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Amf {
    /// An AMD adapter counts as one without an encoder.
    Off,
    H264,
    /// AV1 as well. Kept opt-in: RDNA 3 codes 1080 lines as 1082 with render height 1082.
    Av1,
}

#[cfg(feature = "encode")]
impl Amf {
    /// H264 is on by default on AMD cards; AV1 stays opt-in because RDNA 3 codes 1080 lines as
    /// 1082 without a 1080-line crop.
    const DEFAULT: Amf = Amf::H264;

    /// From the variable's text, `None` when it is none of `off`, `h264` and `av1`.
    fn from_text(text: Option<&str>) -> Option<Amf> {
        match text {
            None => Some(Amf::DEFAULT),
            Some("off") => Some(Amf::Off),
            Some("h264") => Some(Amf::H264),
            Some("av1") => Some(Amf::Av1),
            Some(_) => None,
        }
    }

    /// `PYLON_MEDIA_AMF`, read once.
    pub(crate) fn get() -> Amf {
        static ASKED: std::sync::OnceLock<Amf> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| {
            let text = std::env::var("PYLON_MEDIA_AMF").ok();
            let asked = Amf::from_text(text.as_deref()).unwrap_or_else(|| {
                tracing::warn!(value = ?text, default = ?Amf::DEFAULT, "PYLON_MEDIA_AMF is off, h264 or av1");
                Amf::DEFAULT
            });
            if text.is_some() {
                tracing::info!(?asked, "AMD's encoder");
            }
            asked
        })
    }
}

/// Which adapters will do for the encoder's device.
#[cfg(feature = "encode")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Need {
    /// One with an encoder here: any other is an error.
    Encoder,
    /// Any, because the pictures can be read back and encoded on the CPU. One with an encoder is
    /// taken first where there is a choice.
    AnyAdapter,
}

/// The encoder's D3D11 device, with FFmpeg's D3D11VA device context on it.
#[cfg(feature = "encode")]
pub(crate) struct Device {
    /// FFmpeg's device context, which holds a reference to `device`. `None` on an adapter without
    /// video support, which only `Need::AnyAdapter` lets through.
    ffmpeg: Option<Buffer>,
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    /// The lock FFmpeg takes around the context too.
    lock: Arc<TimedContextLock>,
    /// Whose encoder there is on the adapter, `None` for none.
    pub(crate) vendor: Option<Vendor>,
    vendor_id: u32,
    /// The adapter as messages name it: its index and description.
    pub(crate) adapter: String,
    /// Whether the adapter shares system memory with the CPU (`D3D11_FEATURE_D3D11_OPTIONS2`).
    pub(crate) unified_memory: bool,
}

// SAFETY: a D3D11 device is free threaded, its immediate context is serialized by the device's
// multithread protection (switched on in `make`), and FFmpeg's device context is only read.
#[cfg(feature = "encode")]
unsafe impl Send for Device {}
#[cfg(feature = "encode")]
unsafe impl Sync for Device {}

fn wide(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

/// One DXGI adapter.
struct Adapter {
    index: u32,
    adapter: IDXGIAdapter1,
    description: String,
    vendor_id: u32,
    software: bool,
}

impl Adapter {
    fn name(&self) -> String {
        format!("adapter {} \"{}\"", self.index, self.description)
    }
}

/// The adapters in DXGI's order, the system's default adapter first.
fn adapters() -> Result<Vec<Adapter>, Error> {
    // SAFETY: plain COM calls, the results are owned.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| Error::Media(format!("CreateDXGIFactory1: {e}")))?;
        let mut list = Vec::new();
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            let desc = adapter.GetDesc1().map_err(|e| Error::Media(format!("adapter {index}: GetDesc1: {e}")))?;
            list.push(Adapter {
                index,
                adapter,
                description: wide(&desc.Description),
                vendor_id: desc.VendorId,
                software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            });
            index += 1;
        }
        Ok(list)
    }
}

/// Whether `adapter` drives the monitor `monitor` (an `HMONITOR` as a number): one of its outputs
/// is that monitor.
#[cfg(feature = "capture")]
fn drives(adapter: &IDXGIAdapter1, monitor: isize) -> bool {
    let mut index = 0;
    // SAFETY: plain COM calls, the results are owned.
    while let Ok(output) = unsafe { adapter.EnumOutputs(index) } {
        if unsafe { output.GetDesc() }.is_ok_and(|desc| desc.Monitor.0 as isize == monitor) {
            return true;
        }
        index += 1;
    }
    false
}

#[cfg(feature = "encode")]
#[derive(Clone, Copy, Debug)]
struct AdapterMeta {
    index: u32,
    vendor_id: u32,
    software: bool,
}

#[cfg(feature = "encode")]
fn choose_adapter_index(
    adapters: &[AdapterMeta],
    which: Option<&str>,
    monitor_owner: Option<usize>,
    monitor_id: Option<isize>,
    need: Need,
    amf: Amf,
) -> Result<(usize, Option<Vendor>), &'static str> {
    let _ = monitor_id;
    let check_vendor = |meta: &AdapterMeta| -> Result<Option<Vendor>, &'static str> {
        let vendor = Vendor::of(meta.vendor_id, amf);
        if vendor.is_none() && need == Need::Encoder {
            return Err("no_encoder");
        }
        Ok(vendor)
    };
    #[cfg(feature = "capture")]
    if which.is_none()
        && monitor_id.is_some()
        && let Some(owner_idx) = monitor_owner
        && let Some(owner) = adapters.get(owner_idx)
    {
        let vendor = Vendor::of(owner.vendor_id, amf);
        if need == Need::AnyAdapter || (!owner.software && vendor.is_some()) {
            return Ok((owner_idx, vendor));
        }
    }
    #[cfg(not(feature = "capture"))]
    let _ = monitor_owner;
    if let Some(which) = which {
        let wanted = match which.to_ascii_lowercase().as_str() {
            "intel" => Some(0x8086),
            "nvidia" => Some(0x10de),
            _ => None,
        };
        let index: Option<u32> = which.parse().ok();
        if wanted.is_none() && index.is_none() {
            return Err("bad_adapter_var");
        }
        let Some(pos) = adapters.iter().position(|a| Some(a.vendor_id) == wanted || Some(a.index) == index) else {
            return Err("adapter_var_missing");
        };
        return Ok((pos, check_vendor(&adapters[pos])?));
    }
    let encodes = |a: &AdapterMeta| !a.software && Vendor::of(a.vendor_id, amf).is_some();
    let at = adapters.iter().position(encodes).or_else(|| {
        let any = || adapters.iter().position(|a| !a.software).or((!adapters.is_empty()).then_some(0));
        (need == Need::AnyAdapter).then(any).flatten()
    });
    let Some(pos) = at else {
        return Err("no_hardware_encoder");
    };
    Ok((pos, check_vendor(&adapters[pos])?))
}

/// The adapter `which` names (an index, `intel` or `nvidia`), else the one that drives `monitor`
/// when one is given (the captured screen) and meets `need`, else the first hardware adapter whose
/// vendor has an encoder here. `need` says whether one without an encoder will do.
#[cfg(feature = "encode")]
fn choose(adapters: Vec<Adapter>, which: Option<&str>, monitor: Option<isize>, need: Need, amf: Amf) -> Result<(Adapter, Option<Vendor>), Error> {
    let metas: Vec<AdapterMeta> = adapters
        .iter()
        .map(|a| AdapterMeta { index: a.index, vendor_id: a.vendor_id, software: a.software })
        .collect();
    #[cfg(feature = "capture")]
    let monitor_owner = if which.is_none() {
        monitor.and_then(|m| adapters.iter().position(|a| drives(&a.adapter, m)))
    } else {
        None
    };
    #[cfg(not(feature = "capture"))]
    let monitor_owner = None;
    #[cfg(feature = "capture")]
    if which.is_none() && let Some(m) = monitor {
        match monitor_owner {
            None => tracing::warn!(monitor = format!("{m:#x}"), "no DXGI output matched captured monitor; falling back to best available adapter"),
            Some(idx) if need == Need::Encoder && (adapters[idx].software || Vendor::of(adapters[idx].vendor_id, amf).is_none()) => {
                tracing::warn!(
                    monitor = format!("{m:#x}"),
                    adapter = %adapters[idx].name(),
                    vendor = format!("{:#06x}", adapters[idx].vendor_id),
                    "captured monitor adapter cannot encode; falling back to best available encoding adapter"
                );
            }
            Some(_) => {}
        }
    }
    match choose_adapter_index(&metas, which, monitor_owner, monitor, need, amf) {
        Ok((pos, vendor)) => Ok((adapters.into_iter().nth(pos).expect("index in bounds"), vendor)),
        Err("bad_adapter_var") => Err(Error::invalid(format!("{ADAPTER_VARIABLE}={}: an index, intel or nvidia", which.unwrap_or("")))),
        Err("adapter_var_missing") => Err(Error::Media(format!("{ADAPTER_VARIABLE}={} names no adapter", which.unwrap_or("")))),
        Err("no_encoder") => {
            let pos = if let Some(w) = which {
                let wanted = match w.to_ascii_lowercase().as_str() {
                    "intel" => Some(0x8086),
                    "nvidia" => Some(0x10de),
                    _ => None,
                };
                let index: Option<u32> = w.parse().ok();
                adapters.iter().position(|a| Some(a.vendor_id) == wanted || Some(a.index) == index)
            } else {
                None
            };
            let found = pos.and_then(|i| adapters.get(i));
            match found {
                Some(a) => Err(Error::Media(format!("{} (vendor {:#06x}) has no encoder here", a.name(), a.vendor_id))),
                None => Err(Error::Media("no hardware adapter with an encoder here (Intel, NVIDIA or AMD)".into())),
            }
        }
        Err(_) => Err(Error::Media("no hardware adapter with an encoder here (Intel, NVIDIA or AMD)".into())),
    }
}

/// The vendors whose encoders this machine's adapters have, of the adapter `PYLON_MEDIA_ADAPTER`
/// names alone when it is set. No device is opened.
#[cfg(feature = "encode")]
pub(crate) fn encoding_vendors() -> Result<Vec<Vendor>, Error> {
    let (listed, amf) = (adapters()?, Amf::get());
    if let Ok(which) = std::env::var(ADAPTER_VARIABLE) {
        return Ok(choose(listed, Some(&which), None, Need::AnyAdapter, amf)?.1.into_iter().collect());
    }
    Ok(listed.iter().filter(|a| !a.software).filter_map(|a| Vendor::of(a.vendor_id, amf)).collect())
}

/// Re-entrant mutex backing FFmpeg's `AVD3D11VADeviceContext::{lock, unlock}` callbacks so Rust
/// callers can wait with a timeout (`try_lock_for`) instead of hanging forever if a driver stalls
/// while holding the immediate context lock (M20, Ruling 87).
#[derive(Default)]
pub(crate) struct TimedContextLock {
    state: Mutex<LockState>,
    changed: Condvar,
}

#[derive(Default)]
struct LockState {
    owner: Option<ThreadId>,
    depth: usize,
}

impl TimedContextLock {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn lock(&self) {
        let me = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(owner) = state.owner
            && owner != me
        {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.owner = Some(me);
        state.depth += 1;
    }

    #[cfg(feature = "decode")]
    pub(crate) fn try_lock_for(&self, timeout: Duration) -> bool {
        let me = std::thread::current().id();
        let deadline = std::time::Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(owner) = state.owner
            && owner != me
        {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            let (next, _) = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner());
            state = next;
        }
        state.owner = Some(me);
        state.depth += 1;
        true
    }

    pub(crate) fn unlock(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert_eq!(state.owner, Some(std::thread::current().id()));
        if state.depth > 1 {
            state.depth -= 1;
            return;
        }
        state.depth = 0;
        state.owner = None;
        self.changed.notify_one();
    }
}

unsafe extern "C" fn timed_lock_cb(ctx: *mut std::ffi::c_void) {
    if !ctx.is_null() {
        // SAFETY: `ctx` is an `Arc::into_raw` pointer kept alive until `free_timed_lock`.
        unsafe { (*(ctx as *const TimedContextLock)).lock() };
    }
}

unsafe extern "C" fn timed_unlock_cb(ctx: *mut std::ffi::c_void) {
    if !ctx.is_null() {
        // SAFETY: `ctx` is an `Arc::into_raw` pointer kept alive until `free_timed_lock`.
        unsafe { (*(ctx as *const TimedContextLock)).unlock() };
    }
}

/// Reclaims the `Arc<TimedContextLock>` stored in `AVD3D11VADeviceContext::lock_ctx`.
/// FFmpeg calls `hwdev->free` before `d3d11va_device_uninit`, which releases only COM pointers and
/// closes `lock_ctx` only when `lock == d3d11va_default_lock` (never calling our callbacks).
unsafe extern "C" fn free_timed_lock(hwdev: *mut ff::AVHWDeviceContext) {
    if hwdev.is_null() {
        return;
    }
    // SAFETY: initialized in `ffmpeg_device()` with an `Arc::into_raw` pointer in `hwctx->lock_ctx`.
    unsafe {
        let hw = (*hwdev).hwctx as *mut ff::AVD3D11VADeviceContext;
        if !hw.is_null() && !(*hw).lock_ctx.is_null() {
            let ptr = std::mem::replace(&mut (*hw).lock_ctx, std::ptr::null_mut());
            (*hw).lock = None;
            (*hw).unlock = None;
            drop(Arc::from_raw(ptr as *const TimedContextLock));
        }
    }
}

/// A device just made.
struct Made {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    level: D3D_FEATURE_LEVEL,
}

/// Makes a D3D11 device on `adapter` (`name` in errors) with `video` support or without, and with
/// multithread protection. `prepare` is handed the device first.
fn make(adapter: &IDXGIAdapter1, name: &str, video: bool, prepare: impl FnOnce(&ID3D11Device)) -> Result<Made, Error> {
    let flags = if video { D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT } else { D3D11_CREATE_DEVICE_BGRA_SUPPORT };
    // SAFETY: COM calls on owned interfaces.
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut level = D3D_FEATURE_LEVEL::default();
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            flags,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            None,
        )
        .map_err(|e| Error::Media(format!("D3D11 device on {name}: {e}")))?;
        let device = device.ok_or_else(|| Error::Media(format!("D3D11 device on {name}: none made")))?;
        prepare(&device);
        // As FFmpeg's own D3D11VA device does it. Quick Sync refuses the device without it.
        let multithread: ID3D11Multithread = device.cast().map_err(|e| Error::Media(format!("{name}: ID3D11Multithread: {e}")))?;
        let _ = multithread.SetMultithreadProtected(true);
        let context = device.GetImmediateContext().map_err(|e| Error::Media(format!("{name}: immediate context: {e}")))?;
        Ok(Made { device, context, level })
    }
}

/// FFmpeg's D3D11VA device context on `device`, which must support video (`name` in errors), with
/// `lock` as the lock FFmpeg takes around the immediate context.
fn ffmpeg_device(device: &ID3D11Device, lock: &Arc<TimedContextLock>, name: &str) -> Result<Buffer, Error> {
    // SAFETY: FFmpeg's context is filled in before it is initialised and takes its own references.
    unsafe {
        let ffmpeg = Buffer(ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA));
        if ffmpeg.0.is_null() {
            return Err(Error::Media("av_hwdevice_ctx_alloc failed".into()));
        }
        let dev_ctx = (*ffmpeg.0).data as *mut ff::AVHWDeviceContext;
        let hw = (*dev_ctx).hwctx as *mut ff::AVD3D11VADeviceContext;
        (*hw).lock_ctx = Arc::into_raw(lock.clone()) as *mut std::ffi::c_void;
        (*hw).lock = Some(timed_lock_cb);
        (*hw).unlock = Some(timed_unlock_cb);
        (*dev_ctx).free = Some(free_timed_lock);
        // FFmpeg's context takes this reference and releases it when it goes.
        (*hw).device = device.clone().into_raw() as *mut _;
        check(ff::av_hwdevice_ctx_init(ffmpeg.0), &format!("FFmpeg's D3D11VA device on {name}"))?;
        Ok(ffmpeg)
    }
}

/// Runs `f` with `context` under the lock of FFmpeg's device context `ffmpeg` (the one its own
/// D3D11 code, its decoders' included, takes around the immediate context). FFmpeg's default lock
/// is a Windows mutex, which the thread holding it may take again.
#[cfg(feature = "decode")]
fn locked<R>(ffmpeg: &Buffer, context: &ID3D11DeviceContext, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> R {
    // SAFETY: FFmpeg's device context is initialised (`ffmpeg_device`), which set its lock functions.
    let hw = unsafe { &*((*((*ffmpeg.0).data as *mut ff::AVHWDeviceContext)).hwctx as *const ff::AVD3D11VADeviceContext) };
    struct Unlock(Option<unsafe extern "C" fn(*mut std::ffi::c_void)>, *mut std::ffi::c_void);
    impl Drop for Unlock {
        fn drop(&mut self) {
            if let Some(unlock) = self.0 {
                // SAFETY: the lock taken below, with its own context.
                unsafe { unlock(self.1) };
            }
        }
    }
    if let Some(lock) = hw.lock {
        // SAFETY: FFmpeg's lock function with its own context.
        unsafe { lock(hw.lock_ctx) };
    }
    let _unlock = Unlock(hw.lock.and(hw.unlock), hw.lock_ctx);
    f(context)
}

#[cfg(feature = "capture")]
thread_local! {
    /// What `Device::open_for` needs on this thread.
    static NEEDED: std::cell::Cell<Need> = const { std::cell::Cell::new(Need::Encoder) };
}

/// Runs `f`, in which `Device::open_for` on this thread takes what `need` says. The capture's thread
/// opens its device deep inside its start; this is how whoever makes that thread says for whom.
#[cfg(feature = "capture")]
pub(crate) fn needing<R>(need: Need, f: impl FnOnce() -> R) -> R {
    struct Back(Need);
    impl Drop for Back {
        fn drop(&mut self) {
            NEEDED.set(self.0);
        }
    }
    let _back = Back(NEEDED.replace(need));
    f()
}

struct MultithreadGuard(ID3D11Multithread);

impl Drop for MultithreadGuard {
    fn drop(&mut self) {
        // SAFETY: paired with `Enter()` acquired strictly after `TimedContextLock`.
        unsafe { self.0.Leave() };
    }
}

fn enter_multithread(device: &ID3D11Device) -> Option<MultithreadGuard> {
    let mt: ID3D11Multithread = device.cast().ok()?;
    // SAFETY: caller holds `TimedContextLock`; reverse drop order leaves before unlock.
    unsafe { mt.Enter() };
    Some(MultithreadGuard(mt))
}

#[cfg(feature = "encode")]
impl Device {
    /// Runs `f` with the immediate context under FFmpeg's lock of the device (the one its own
    /// D3D11 code takes around the context), for a call that does not wait for the GPU.
    pub(crate) fn with_context<R>(&self, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> R {
        struct Unlock<'a>(&'a TimedContextLock);
        impl Drop for Unlock<'_> {
            fn drop(&mut self) {
                self.0.unlock();
            }
        }
        self.lock.lock();
        let _unlock = Unlock(&self.lock);
        let _mt = enter_multithread(&self.device);
        f(&self.context)
    }

    /// FFmpeg's device context, an error on an adapter without video support.
    pub(super) fn ffmpeg(&self) -> Result<&Buffer, Error> {
        self.ffmpeg.as_ref().ok_or_else(|| Error::Media(format!("{} has no video support", self.adapter)))
    }

    /// The error for an encoder asked for on an adapter that has none.
    pub(super) fn no_encoder(&self) -> Error {
        Error::Media(format!("{} (vendor {:#06x}) has no encoder here", self.adapter, self.vendor_id))
    }

    /// `why`, or that the device is gone when it is: a driver reset, update or crash.
    pub(super) fn lost_or(&self, why: String) -> Error {
        // SAFETY: a plain COM call on the device.
        let lost = unsafe { self.device.GetDeviceRemovedReason() }.err();
        Error::Media(lost.map_or(why, |e| format!("the GPU device on {} was removed: {e}", self.adapter)))
    }

    /// The device on the chosen adapter, with video support and multithread protection.
    pub(crate) fn open() -> Result<Arc<Device>, Error> {
        Self::open_on(std::env::var(ADAPTER_VARIABLE).ok().as_deref(), None, Need::Encoder)
    }

    /// As `open`, for pictures that may be encoded on the CPU: an adapter without an encoder is no
    /// error.
    pub(super) fn open_any() -> Result<Arc<Device>, Error> {
        Self::open_on(std::env::var(ADAPTER_VARIABLE).ok().as_deref(), None, Need::AnyAdapter)
    }

    /// As `open`, but on the adapter that drives `monitor` (an `HMONITOR` as a number) when one
    /// is given and `PYLON_MEDIA_ADAPTER` is not set. Inside `needing` it takes what that says.
    #[cfg(feature = "capture")]
    pub(crate) fn open_for(monitor: Option<isize>) -> Result<Arc<Device>, Error> {
        Self::open_on(std::env::var(ADAPTER_VARIABLE).ok().as_deref(), monitor, NEEDED.get())
    }

    fn open_on(which: Option<&str>, monitor: Option<isize>, need: Need) -> Result<Arc<Device>, Error> {
        let (adapter, vendor) = choose(adapters()?, which, monitor, need, Amf::get())?;
        let name = adapter.name();
        let lock = TimedContextLock::new();
        // The GPU's priority for the capture's device.
        let with_video = make(&adapter.adapter, &name, true, crate::priority::gpu);
        let (made, ffmpeg) = match with_video.and_then(|made| ffmpeg_device(&made.device, &lock, &name).map(|ffmpeg| (made, Some(ffmpeg)))) {
            Err(error) if need == Need::AnyAdapter => {
                tracing::info!(%error, adapter = %name, "no video support on this adapter, pictures are read back as they were captured");
                (make(&adapter.adapter, &name, false, crate::priority::gpu)?, None)
            }
            made => made?,
        };
        let Made { device, context, level } = made;
        let unified_memory = unified_memory(&device);
        tracing::info!(adapter = %name, ?vendor, unified_memory, level = format!("{:#x}", level.0), "D3D11 device");
        Ok(Arc::new(Device { ffmpeg, device, context, lock, vendor, vendor_id: adapter.vendor_id, adapter: name, unified_memory }))
    }

    /// The device on Windows' own software adapter, which draws on the CPU: for tests that must not
    /// touch the machine's GPU.
    #[cfg(test)]
    pub(crate) fn open_software() -> Arc<Device> {
        let index = adapters().unwrap().into_iter().find(|a| a.software).expect("Windows' software adapter").index;
        Self::open_on(Some(&index.to_string()), None, Need::AnyAdapter).unwrap()
    }
}

/// Whether `device`'s adapter has a unified memory architecture shared with the CPU.
#[cfg(feature = "encode")]
fn unified_memory(device: &ID3D11Device) -> bool {
    let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS2::default();
    // SAFETY: `options` matches `D3D11_FEATURE_D3D11_OPTIONS2` and lives through the call.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D11_FEATURE_D3D11_OPTIONS2,
            (&mut options as *mut D3D11_FEATURE_DATA_D3D11_OPTIONS2).cast(),
            std::mem::size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS2>() as u32,
        )
    };
    ok.is_ok() && options.UnifiedMemoryArchitecture.as_bool()
}

/// Process-wide monotonic identifier assigned to each opened `DefaultDevice`.
#[cfg(feature = "decode")]
fn next_device_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Safe handle exposing the decoder's unified D3D11 device and timed immediate-context lock to
/// an in-process Windows DirectComposition video layer.
#[cfg(feature = "decode")]
#[derive(Clone)]
pub struct D3d11DeviceAccess(Arc<DefaultDevice>);

#[cfg(feature = "decode")]
impl D3d11DeviceAccess {
    pub fn device(&self) -> &ID3D11Device {
        &self.0.device
    }

    pub fn device_id(&self) -> u64 {
        self.0.device_id
    }

    pub fn adapter_name(&self) -> &str {
        &self.0.adapter
    }

    pub fn try_with_context<R>(&self, timeout: Duration, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> Option<R> {
        self.0.try_with_context(timeout, f)
    }

    pub fn mark_stuck(&self) {
        self.0.mark_stuck();
    }

    pub fn is_unusable(&self) -> bool {
        self.0.lost().is_some() || self.0.is_stuck()
    }
}

/// The decoder's D3D11 device on the system's default adapter, with FFmpeg's D3D11VA device
/// context on it and the fence its pictures are made ready by.
#[cfg(feature = "decode")]
pub(crate) struct DefaultDevice {
    /// Process-wide unique identifier so a video layer rejects stale-device frames cleanly.
    pub(crate) device_id: u64,
    /// FFmpeg's device context, which holds a reference to `device`.
    pub(crate) ffmpeg: Buffer,
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    lock: Arc<TimedContextLock>,
    /// Set when a timed lock or decode deadline marks this shared device stuck (whole-call recovery).
    stuck: AtomicBool,
    /// Whether this device uses same-device direct slice leasing & `MiscFlags = 0` pool textures
    /// (native viewer) instead of NT-handle shared textures (frozen Electron sidecar).
    pub(crate) same_device_direct: bool,
    /// The adapter as messages name it: its index and description.
    pub(crate) adapter: String,
    /// Whether the shareable textures made on it carry a keyed mutex (`PYLON_MEDIA_KEYED_MUTEX`).
    pub(crate) keyed_mutex: bool,
    /// What the driver says of sharing NV12 textures across processes and devices
    /// (`ExtendedNV12SharedTextureSupported`), or why it could not be asked: for messages, the
    /// textures are made whatever it says.
    pub(crate) nv12_sharing: Result<bool, String>,
    fence: Fence,
    /// The id of the next shareable texture made on the device: ids are never used twice on it, so
    /// a texture of a pool made after a size change never takes the id of one still held.
    next_texture: AtomicU32,
    /// How long the next pool copy finds this device's context lock held by another thread, in ms.
    #[cfg(test)]
    hold_copy_lock_ms: AtomicU64,
    /// How long the next pool upload's unmap-and-copy finds this device's context lock held by
    /// another thread, in ms.
    #[cfg(test)]
    hold_upload_lock_ms: AtomicU64,
}

// SAFETY: as for the encoder's device: a D3D11 device is free threaded, its immediate context is
// serialized by the device's multithread protection (switched on in `make`) and by FFmpeg's lock
// around every sequence of calls, and FFmpeg's device context is only read.
#[cfg(feature = "decode")]
unsafe impl Send for DefaultDevice {}
#[cfg(feature = "decode")]
unsafe impl Sync for DefaultDevice {}

/// What `PYLON_MEDIA_KEYED_MUTEX` asks when it is not set: no keyed mutex. The worker waits for the
/// GPU's copy before it hands a picture on, so another device reads after the copy without one;
/// only an importer that requires one needs it.
#[cfg(feature = "decode")]
const KEYED_MUTEX_DEFAULT: bool = false;

/// Whether the shareable textures carry a keyed mutex: `PYLON_MEDIA_KEYED_MUTEX` `on` or `off`,
/// read once and logged.
#[cfg(feature = "decode")]
fn keyed_mutex_wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| {
        let wanted = match std::env::var("PYLON_MEDIA_KEYED_MUTEX").as_deref() {
            Err(_) => KEYED_MUTEX_DEFAULT,
            Ok("on") => true,
            Ok("off") => false,
            Ok(other) => {
                tracing::warn!(value = other, default = KEYED_MUTEX_DEFAULT, "PYLON_MEDIA_KEYED_MUTEX is on or off");
                KEYED_MUTEX_DEFAULT
            }
        };
        tracing::info!(keyed_mutex = wanted, "shareable textures for decoded pictures");
        wanted
    })
}

/// How long a worker waits for the GPU to finish a picture's work before it calls the picture
/// failed. Longer than Windows' own limit on a GPU that hangs (2 s), after which the device is
/// removed and every wait on it ends: the stage gives up on a worker long before this, so this only
/// lets a thread left behind end.
#[cfg(feature = "decode")]
const READY_WAIT: Duration = Duration::from_secs(3);

/// A D3D11 fence signalled on the immediate context after a picture's work, and the last value
/// signalled.
#[cfg(feature = "decode")]
struct Fence {
    fence: ID3D11Fence,
    context: ID3D11DeviceContext4,
    last: AtomicU64,
}

#[cfg(feature = "decode")]
impl Fence {
    fn new(device: &ID3D11Device, context: &ID3D11DeviceContext) -> ::windows::core::Result<Fence> {
        // SAFETY: COM calls on owned interfaces; the fence is written by the call.
        unsafe {
            let device: ID3D11Device5 = device.cast()?;
            let mut fence: Option<ID3D11Fence> = None;
            device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence)?;
            let fence = fence.ok_or_else(|| ::windows::core::Error::from(E_FAIL))?;
            Ok(Fence { fence, context: context.cast()?, last: AtomicU64::new(0) })
        }
    }
}

/// An event a thread waits on for the GPU, made when first needed.
#[cfg(feature = "decode")]
#[derive(Default)]
pub(crate) struct Event(Option<OwnedHandle>);

#[cfg(feature = "decode")]
impl Event {
    fn handle(&mut self) -> Result<HANDLE, Error> {
        if self.0.is_none() {
            // SAFETY: an unnamed auto-reset event with default security, owned from here on.
            let made = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| Error::Media(format!("CreateEventW: {e}")))?;
            // SAFETY: the handle was just made and nothing else owns it.
            self.0 = Some(unsafe { OwnedHandle::from_raw_handle(made.0) });
        }
        Ok(HANDLE(self.0.as_ref().map_or(std::ptr::null_mut(), |h| h.as_raw_handle())))
    }

    /// Lets the handle go without closing it: the fence may still set it after a wait that gave up,
    /// and a closed handle's number may by then name another object.
    fn abandon(&mut self) {
        if let Some(handle) = self.0.take() {
            let _ = handle.into_raw_handle();
        }
    }
}

#[cfg(feature = "decode")]
impl DefaultDevice {
    /// Runs `f` with the immediate context under FFmpeg's lock, for calls that do not wait for the
    /// GPU.
    pub(crate) fn with_context<R>(&self, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> R {
        locked(&self.ffmpeg, &self.context, |context| {
            let _mt = enter_multithread(&self.device);
            f(context)
        })
    }

    /// Attempts to run `f` with the immediate context under FFmpeg's lock, returning `None` if the
    /// lock cannot be acquired within `timeout`.
    pub(crate) fn try_with_context<R>(&self, timeout: Duration, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> Option<R> {
        if !self.lock.try_lock_for(timeout) {
            return None;
        }
        struct Unlock<'a>(&'a TimedContextLock);
        impl Drop for Unlock<'_> {
            fn drop(&mut self) {
                self.0.unlock();
            }
        }
        let _unlock = Unlock(&self.lock);
        let _mt = enter_multithread(&self.device);
        Some(f(&self.context))
    }

    pub(crate) fn mark_stuck(&self) {
        self.stuck.store(true, Ordering::Release);
    }

    pub(crate) fn is_stuck(&self) -> bool {
        self.stuck.load(Ordering::Acquire)
    }

    pub(crate) fn access(self: &Arc<Self>) -> D3d11DeviceAccess {
        D3d11DeviceAccess(self.clone())
    }

    /// Runs `f` under FFmpeg's lock and, when it succeeds, signals the fence after the work it
    /// queued and sends the queue to the GPU. Returns the value `wait` waits for.
    pub(crate) fn submit<E: From<Error>>(&self, f: impl FnOnce(&ID3D11DeviceContext) -> Result<(), E>) -> Result<u64, E> {
        self.with_context(|context| {
            f(context)?;
            // Under the lock: values are signalled in the order of the work they follow.
            let value = self.fence.last.fetch_add(1, Ordering::AcqRel) + 1;
            // SAFETY: the fence and the context are the device's own. Flush sends what is queued:
            // without it the GPU may not start the work until something else flushes.
            unsafe {
                self.fence.context.Signal(&self.fence.fence, value).map_err(|e| self.failed("signal the fence", e))?;
                context.Flush();
            }
            Ok(value)
        })
    }

    /// As `submit`, returning `Ok(None)` if FFmpeg's context lock is not acquired within
    /// `timeout`.
    pub(crate) fn try_submit_timeout<E: From<Error>>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&ID3D11DeviceContext) -> Result<(), E>,
    ) -> Result<Option<u64>, E> {
        self.try_with_context(timeout, |context| -> Result<u64, E> {
            f(context)?;
            let value = self.fence.last.fetch_add(1, Ordering::AcqRel) + 1;
            // SAFETY: the fence and the context are the device's own; Flush submits queued work.
            unsafe {
                self.fence.context.Signal(&self.fence.fence, value).map_err(|e| self.failed("signal the fence", e))?;
                context.Flush();
            }
            Ok(value)
        })
        .transpose()
    }

    /// As `submit`, returning an error if FFmpeg's context lock is held past `timeout`.
    pub(crate) fn submit_timeout<E: From<Error>>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&ID3D11DeviceContext) -> Result<(), E>,
    ) -> Result<u64, E> {
        self.try_submit_timeout(timeout, f)?
            .ok_or_else(|| E::from(self.lost_or(format!("the D3D11 context lock was busy for {} ms", timeout.as_millis()))))
    }

    /// Has the next pool copy on this device find its context lock held by another thread for `ms`
    /// milliseconds.
    #[cfg(test)]
    pub(crate) fn hold_next_copy_lock(&self, ms: u64) {
        self.hold_copy_lock_ms.store(ms, Ordering::Release);
    }

    /// Pending duration for `hold_next_copy_lock` (0 once taken).
    #[cfg(test)]
    pub(crate) fn copy_lock_hold_pending(&self) -> u64 {
        self.hold_copy_lock_ms.load(Ordering::Acquire)
    }

    /// Has the next pool upload's unmap-and-copy on this device find its context lock held by
    /// another thread for `ms` milliseconds.
    #[cfg(test)]
    pub(crate) fn hold_next_upload_lock(&self, ms: u64) {
        self.hold_upload_lock_ms.store(ms, Ordering::Release);
    }

    /// Pending duration for `hold_next_upload_lock` (0 once taken).
    #[cfg(test)]
    pub(crate) fn upload_lock_hold_pending(&self) -> u64 {
        self.hold_upload_lock_ms.load(Ordering::Acquire)
    }

    /// Has another thread take this device's context lock for `hold_copy_lock_ms`, once; returns
    /// once the lock is held.
    #[cfg(test)]
    pub(crate) fn hold_copy_lock_as_told(self: &Arc<Self>) {
        self.hold_lock_from(&self.hold_copy_lock_ms);
    }

    /// Has another thread take this device's context lock for `hold_upload_lock_ms`, once; returns
    /// once the lock is held.
    #[cfg(test)]
    pub(crate) fn hold_upload_lock_as_told(self: &Arc<Self>) {
        self.hold_lock_from(&self.hold_upload_lock_ms);
    }

    #[cfg(test)]
    fn hold_lock_from(self: &Arc<Self>, slot: &AtomicU64) {
        let ms = slot.swap(0, Ordering::AcqRel);
        if ms == 0 {
            return;
        }
        let device = self.clone();
        let (taken_tx, taken) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            device.try_with_context(Duration::from_secs(2), |_| {
                let _ = taken_tx.send(());
                std::thread::sleep(Duration::from_millis(ms));
            })
        });
        taken.recv().expect("the context lock was taken");
    }

    /// Waits on `event`, without polling, until the GPU has done the work `submit` gave `value`
    /// for. A device removed meanwhile is an error that says so.
    pub(crate) fn wait(&self, value: u64, event: &mut Event) -> Result<(), Error> {
        // SAFETY: the fence is the device's own; the event is a valid handle owned by `event`.
        unsafe {
            if self.fence.fence.GetCompletedValue() < value {
                let handle = event.handle()?;
                self.fence.fence.SetEventOnCompletion(value, handle).map_err(|e| self.failed("wait for the fence", e))?;
                let waited = WaitForSingleObject(handle, READY_WAIT.as_millis() as u32);
                if waited == WAIT_TIMEOUT {
                    event.abandon();
                    return Err(self.lost_or(format!("the GPU did not finish a picture's work within {} s", READY_WAIT.as_secs())));
                }
                if waited != WAIT_OBJECT_0 {
                    event.abandon();
                    return Err(self.lost_or(format!("waiting for the GPU: wait result {:#x}", waited.0)));
                }
            }
            // A removed device completes every fence value at once.
            if self.fence.fence.GetCompletedValue() == u64::MAX
                && let Some(lost) = self.lost()
            {
                return Err(Error::Media(lost));
            }
        }
        Ok(())
    }

    /// Why the device is gone, if it is (`DXGI_ERROR_DEVICE_REMOVED` and its kin: a driver reset,
    /// update or crash): nothing made on it works any more.
    pub(crate) fn lost(&self) -> Option<String> {
        // SAFETY: a plain COM call on the device.
        unsafe { self.device.GetDeviceRemovedReason() }.err().map(|e| format!("the GPU device on {} was removed: {e}", self.adapter))
    }

    /// `why`, or that the device is gone when it is.
    pub(crate) fn lost_or(&self, why: String) -> Error {
        Error::Media(self.lost().unwrap_or(why))
    }

    /// A failed D3D11 call `what`, or that the device is gone when it is.
    pub(crate) fn failed(&self, what: &str, e: ::windows::core::Error) -> Error {
        self.lost_or(format!("{what}: {e}"))
    }

    /// How the shareable textures are shared, and what the driver says of sharing NV12 textures: for
    /// messages.
    pub(crate) fn sharing(&self) -> String {
        let flags = if self.keyed_mutex { "NT handle and keyed mutex" } else { "NT handle without keyed mutex" };
        match &self.nv12_sharing {
            Ok(supported) => format!("{flags}, ExtendedNV12SharedTextureSupported {supported}"),
            Err(e) => format!("{flags}, ExtendedNV12SharedTextureSupported not answered ({e})"),
        }
    }

    /// An id for a new shareable texture, never given before on this device.
    pub(crate) fn texture_id(&self) -> u32 {
        self.next_texture.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// The profiles the device's video decoder decodes into NV12 textures.
    pub(crate) fn nv12_decoder_profiles(&self) -> Result<Vec<GUID>, Error> {
        // SAFETY: COM calls on the device's own video device, with profiles it listed.
        unsafe {
            let video: ID3D11VideoDevice = self.device.cast().map_err(|e| self.failed("ID3D11VideoDevice", e))?;
            let mut profiles = Vec::new();
            for index in 0..video.GetVideoDecoderProfileCount() {
                let profile = video.GetVideoDecoderProfile(index).map_err(|e| self.failed("GetVideoDecoderProfile", e))?;
                if video.CheckVideoDecoderFormat(&profile, DXGI_FORMAT_NV12).is_ok_and(|nv12| nv12.as_bool()) {
                    profiles.push(profile);
                }
            }
            Ok(profiles)
        }
    }
}

/// What the driver says of sharing NV12 textures across processes and devices: Direct3D 11.4's
/// `ExtendedNV12SharedTextureSupported`, an optional feature.
#[cfg(feature = "decode")]
fn nv12_sharing(device: &ID3D11Device) -> Result<bool, String> {
    let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS4::default();
    // SAFETY: the structure is the one the feature asks for, of its size, written by the call.
    unsafe {
        device.CheckFeatureSupport(
            D3D11_FEATURE_D3D11_OPTIONS4,
            (&mut options as *mut D3D11_FEATURE_DATA_D3D11_OPTIONS4).cast(),
            std::mem::size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS4>() as u32,
        )
    }
    .map_err(|e| e.to_string())?;
    Ok(options.ExtendedNV12SharedTextureSupported.as_bool())
}

/// Opens the decoder's device on the system's default adapter (DXGI's first), whatever its vendor,
/// a software adapter included, or on the adapter `pick` names. `PYLON_MEDIA_ADAPTER` does not move
/// it. A device without D3D11 fences (Windows 10 before 1703, or a driver older than WDDM 2) is
/// refused: its pictures could not be made ready without polling the GPU.
#[cfg(feature = "decode")]
pub(crate) fn open_decoding(pick: Option<crate::video::decode::AdapterPick>, same_device_direct: bool) -> Result<DefaultDevice, Error> {
    let listed = adapters()?;
    let adapter = match pick {
        None => listed.into_iter().next().ok_or_else(|| Error::Media("DXGI lists no adapter".into()))?,
        Some(pick) => {
            let at = listed
                .iter()
                .position(|a| {
                    let desc = unsafe { a.adapter.GetDesc1() }.ok();
                    pick.matches(a.index, a.vendor_id, desc.map(|d| (d.AdapterLuid.HighPart, d.AdapterLuid.LowPart)))
                })
                .ok_or_else(|| Error::Media(format!("DXGI lists no {pick}: it lists {}", listed.iter().map(Adapter::name).collect::<Vec<_>>().join(", "))))?;
            listed.into_iter().nth(at).ok_or_else(|| Error::Media("DXGI lists no adapter".into()))?
        }
    };
    let name = adapter.name();
    let Made { device, context, level } = make(&adapter.adapter, &name, true, |_| ())?;
    let lock = TimedContextLock::new();
    let ffmpeg = ffmpeg_device(&device, &lock, &name)?;
    let fence =
        Fence::new(&device, &context).map_err(|e| Error::Media(format!("{name}: no D3D11 fence (Windows 10 1703 and a WDDM 2 driver): {e}")))?;
    let keyed_mutex = if same_device_direct { false } else { keyed_mutex_wanted() };
    let nv12_sharing = nv12_sharing(&device);
    let opened = DefaultDevice {
        device_id: next_device_id(),
        ffmpeg,
        device,
        context,
        lock,
        stuck: AtomicBool::new(false),
        same_device_direct,
        adapter: name,
        keyed_mutex,
        nv12_sharing,
        fence,
        next_texture: AtomicU32::new(0),
        #[cfg(test)]
        hold_copy_lock_ms: AtomicU64::new(0),
        #[cfg(test)]
        hold_upload_lock_ms: AtomicU64::new(0),
    };
    tracing::info!(
        device_id = opened.device_id,
        adapter = %opened.adapter,
        vendor = format!("{:#06x}", adapter.vendor_id),
        software = adapter.software,
        same_device_direct,
        level = format!("{:#x}", level.0),
        sharing = opened.sharing(),
        "D3D11 device for decoding"
    );
    Ok(opened)
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;

    #[test]
    fn timed_context_lock_is_reentrant_times_out_across_threads_and_reacquires() {
        let lock = TimedContextLock::new();
        assert!(lock.try_lock_for(Duration::from_millis(10)));
        assert!(lock.try_lock_for(Duration::from_millis(10)), "same thread must re-enter");

        let other = lock.clone();
        let blocked = std::thread::spawn(move || other.try_lock_for(Duration::from_millis(25)));
        assert!(!blocked.join().unwrap(), "other thread must time out while held");

        lock.unlock();
        let other = lock.clone();
        let still_blocked = std::thread::spawn(move || other.try_lock_for(Duration::from_millis(25)));
        assert!(!still_blocked.join().unwrap(), "must remain held until depth reaches zero");

        lock.unlock();
        let other = lock.clone();
        let acquired = std::thread::spawn(move || {
            let ok = other.try_lock_for(Duration::from_millis(100));
            if ok {
                other.unlock();
            }
            ok
        });
        assert!(acquired.join().unwrap(), "other thread must acquire after release");
    }
}

#[cfg(all(test, feature = "encode"))]
mod encoder_tests {
    use super::*;

    /// The index of Windows' own software adapter, which has no encoder on any machine.
    fn software() -> u32 {
        adapters().unwrap().into_iter().find(|a| a.software).expect("Windows' software adapter").index
    }

    #[test]
    fn an_adapter_without_an_encoder_is_taken_only_where_the_cpu_can_encode() {
        let index = software().to_string();
        let choose = |need| choose(adapters().unwrap(), Some(&index), None, need, Amf::Off);
        let error = choose(Need::Encoder).err().expect("no encoder").to_string();
        assert!(error.ends_with("(vendor 0x1414) has no encoder here"), "{error}");
        let (adapter, vendor) = choose(Need::AnyAdapter).unwrap();
        assert!(adapter.software && vendor.is_none());
    }

    #[test]
    fn a_machine_with_no_other_adapter_gets_the_software_one_where_the_cpu_can_encode() {
        let only = || adapters().unwrap().into_iter().filter(|a| a.software).collect::<Vec<_>>();
        let error = choose(only(), None, None, Need::Encoder, Amf::Av1).err().expect("no encoder").to_string();
        assert!(error.contains("no hardware adapter with an encoder here"), "{error}");
        assert!(choose(only(), None, None, Need::AnyAdapter, Amf::Av1).unwrap().1.is_none());
        assert!(choose(Vec::new(), None, None, Need::AnyAdapter, Amf::Av1).is_err());
    }

    #[test]
    fn an_adapter_with_an_encoder_goes_before_one_without() {
        // The software adapter twice, the second standing in for a card by its vendor's id.
        let list = |vendor_id| {
            let two = adapters().unwrap().into_iter().chain(adapters().unwrap()).filter(|a| a.software).take(2);
            let mut two: Vec<_> = two.enumerate().map(|(index, a)| Adapter { index: index as u32, ..a }).collect();
            two[0].vendor_id = 0x5143;
            two[1].vendor_id = vendor_id;
            two.iter_mut().for_each(|a| a.software = false);
            two
        };
        for (vendor_id, amf, wanted) in [
            (0x8086, Amf::Off, (1, Some(Vendor::Intel))),
            (0x10de, Amf::Off, (1, Some(Vendor::Nvidia))),
            (0x1002, Amf::H264, (1, Some(Vendor::Amd))),
            // AMD's encoder is switched off: the first adapter, as if neither had one.
            (0x1002, Amf::Off, (0, None)),
        ] {
            let (adapter, vendor) = choose(list(vendor_id), None, None, Need::AnyAdapter, amf).unwrap();
            assert_eq!((adapter.index, vendor), wanted, "{vendor_id:#x} {amf:?}");
        }
        assert!(choose(list(0x1002), None, None, Need::Encoder, Amf::Off).is_err());
    }

    #[test]
    fn amds_encoder_is_used_only_as_far_as_the_variable_says() {
        assert_eq!(Amf::from_text(None), Some(Amf::H264));
        assert_eq!(Amf::from_text(Some("off")), Some(Amf::Off));
        assert_eq!(Amf::from_text(Some("h264")), Some(Amf::H264));
        assert_eq!(Amf::from_text(Some("av1")), Some(Amf::Av1));
        assert_eq!(Amf::from_text(Some("on")), None);
    }

    #[cfg(feature = "capture")]
    #[test]
    fn choose_adapter_falls_back_when_monitor_has_no_output_or_non_encoding_adapter() {
        let adapters = [
            AdapterMeta { index: 0, vendor_id: 0x17e9, software: false }, // DisplayLink
            AdapterMeta { index: 1, vendor_id: 0x8086, software: false }, // Intel
            AdapterMeta { index: 2, vendor_id: 0x10de, software: false }, // NVIDIA
        ];
        // No matching DXGI output (RDP/virtual monitor) falls back to best encoding adapter.
        assert_eq!(choose_adapter_index(&adapters, None, None, Some(0x100), Need::Encoder, Amf::H264), Ok((1, Some(Vendor::Intel))));
        // DisplayLink driving captured monitor cannot encode: falls back to Intel.
        assert_eq!(choose_adapter_index(&adapters, None, Some(0), Some(0x100), Need::Encoder, Amf::H264), Ok((1, Some(Vendor::Intel))));
        // DisplayLink is accepted when CPU encoding is allowed (`Need::AnyAdapter`).
        assert_eq!(choose_adapter_index(&adapters, None, Some(0), Some(0x100), Need::AnyAdapter, Amf::H264), Ok((0, None)));
        // An encoding adapter driving the captured monitor is still preferred.
        assert_eq!(choose_adapter_index(&adapters, None, Some(2), Some(0x100), Need::Encoder, Amf::H264), Ok((2, Some(Vendor::Nvidia))));
    }

    #[cfg(feature = "capture")]
    #[test]
    fn what_a_thread_needs_of_an_adapter_holds_inside_the_call_only() {
        assert_eq!(NEEDED.get(), Need::Encoder);
        needing(Need::AnyAdapter, || {
            assert_eq!(NEEDED.get(), Need::AnyAdapter);
            needing(Need::Encoder, || assert_eq!(NEEDED.get(), Need::Encoder));
            assert_eq!(NEEDED.get(), Need::AnyAdapter);
            assert_eq!(std::thread::spawn(|| NEEDED.get()).join().unwrap(), Need::Encoder);
        });
        assert_eq!(NEEDED.get(), Need::Encoder);
    }
}
