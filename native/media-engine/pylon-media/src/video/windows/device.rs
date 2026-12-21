// The video pipeline's D3D11 devices.
//
// The encoder's: one device the pattern producer or the capture, the video processor and the
// encoder share, on an adapter whose vendor has an encoder here: Intel's Quick Sync or NVIDIA's
// NVENC. For a capture it is the adapter that drives the captured monitor.
//
// The decoder's: one device on the system's default adapter, whatever its vendor. Electron's GPU
// process composites on the default adapter, and a texture shared with it must be opened there. A
// D3D11 fence on it tells when the GPU has finished the work a picture waits for.

#[cfg(feature = "encode")]
use std::sync::Arc;
#[cfg(feature = "decode")]
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle},
    sync::{
        OnceLock,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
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
}

#[cfg(feature = "encode")]
impl Vendor {
    fn of(id: u32) -> Option<Vendor> {
        match id {
            0x8086 => Some(Vendor::Intel),
            0x10de => Some(Vendor::Nvidia),
            _ => None,
        }
    }
}

/// The encoder's D3D11 device, with FFmpeg's D3D11VA device context on it.
#[cfg(feature = "encode")]
pub(crate) struct Device {
    /// FFmpeg's device context, which holds a reference to `device`.
    pub(crate) ffmpeg: Buffer,
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    pub(crate) vendor: Vendor,
    /// The adapter as messages name it: its index and description.
    pub(crate) adapter: String,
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

/// The adapter `which` names (an index, `intel` or `nvidia`), else the one that drives `monitor`
/// when one is given (the captured screen), else the first hardware adapter whose
/// vendor has an encoder here.
#[cfg(feature = "encode")]
fn choose(adapters: Vec<Adapter>, which: Option<&str>, monitor: Option<isize>) -> Result<(Adapter, Vendor), Error> {
    #[cfg(not(feature = "capture"))]
    let _ = monitor;
    #[cfg(feature = "capture")]
    if which.is_none()
        && let Some(monitor) = monitor
    {
        let found = adapters
            .into_iter()
            .find(|a| drives(&a.adapter, monitor))
            .ok_or_else(|| Error::Media(format!("no adapter drives the monitor {monitor:#x}")))?;
        return match Vendor::of(found.vendor_id) {
            Some(vendor) => Ok((found, vendor)),
            None => Err(Error::Media(format!("{} drives the captured monitor and (vendor {:#06x}) has no encoder here", found.name(), found.vendor_id))),
        };
    }
    let found = match which {
        Some(which) => {
            let wanted = match which.to_ascii_lowercase().as_str() {
                "intel" => Some(0x8086),
                "nvidia" => Some(0x10de),
                _ => None,
            };
            let index: Option<u32> = which.parse().ok();
            if wanted.is_none() && index.is_none() {
                return Err(Error::invalid(format!("{ADAPTER_VARIABLE}={which}: an index, intel or nvidia")));
            }
            adapters
                .into_iter()
                .find(|a| Some(a.vendor_id) == wanted || Some(a.index) == index)
                .ok_or_else(|| Error::Media(format!("{ADAPTER_VARIABLE}={which} names no adapter")))?
        }
        None => adapters
            .into_iter()
            .find(|a| !a.software && Vendor::of(a.vendor_id).is_some())
            .ok_or_else(|| Error::Media("no hardware adapter with an encoder here (Intel or NVIDIA)".into()))?,
    };
    match Vendor::of(found.vendor_id) {
        Some(vendor) => Ok((found, vendor)),
        None => Err(Error::Media(format!("{} (vendor {:#06x}) has no encoder here", found.name(), found.vendor_id))),
    }
}

/// A device just made, with FFmpeg's D3D11VA device context on it.
struct Made {
    /// FFmpeg's device context, which holds a reference to `device`.
    ffmpeg: Buffer,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    level: D3D_FEATURE_LEVEL,
}

/// Makes a D3D11 device on `adapter` (`name` in errors) with video support and multithread
/// protection, and FFmpeg's D3D11VA device context on it. `prepare` is handed the device first.
fn make(adapter: &IDXGIAdapter1, name: &str, prepare: impl FnOnce(&ID3D11Device)) -> Result<Made, Error> {
    // SAFETY: COM calls on owned interfaces; FFmpeg's context takes its own reference.
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut level = D3D_FEATURE_LEVEL::default();
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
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

        let ffmpeg = Buffer(ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA));
        if ffmpeg.0.is_null() {
            return Err(Error::Media("av_hwdevice_ctx_alloc failed".into()));
        }
        let hw = (*((*ffmpeg.0).data as *mut ff::AVHWDeviceContext)).hwctx as *mut ff::AVD3D11VADeviceContext;
        // FFmpeg's context takes this reference and releases it when it goes.
        (*hw).device = device.clone().into_raw() as *mut _;
        check(ff::av_hwdevice_ctx_init(ffmpeg.0), &format!("FFmpeg's D3D11VA device on {name}"))?;
        Ok(Made { ffmpeg, device, context, level })
    }
}

/// Runs `f` with `context` under the lock of FFmpeg's device context `ffmpeg` (the one its own
/// D3D11 code, its decoders' included, takes around the immediate context). FFmpeg's default lock
/// is a Windows mutex, which the thread holding it may take again.
fn locked<R>(ffmpeg: &Buffer, context: &ID3D11DeviceContext, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> R {
    // SAFETY: FFmpeg's device context is initialised (`make`), which set its lock functions.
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

#[cfg(feature = "encode")]
impl Device {
    /// Runs `f` with the immediate context under FFmpeg's lock of the device (the one its own
    /// D3D11 code takes around the context), for a call that does not wait for the GPU.
    pub(crate) fn with_context<R>(&self, f: impl FnOnce(&ID3D11DeviceContext) -> R) -> R {
        locked(&self.ffmpeg, &self.context, f)
    }

    /// The device on the chosen adapter, with video support and multithread protection.
    pub(crate) fn open() -> Result<Arc<Device>, Error> {
        Self::open_for(None)
    }

    /// As `open`, but on the adapter that drives `monitor` (an `HMONITOR` as a number) when one
    /// is given and `PYLON_MEDIA_ADAPTER` is not set.
    pub(crate) fn open_for(monitor: Option<isize>) -> Result<Arc<Device>, Error> {
        let which = std::env::var(ADAPTER_VARIABLE).ok();
        let (adapter, vendor) = choose(adapters()?, which.as_deref(), monitor)?;
        let name = adapter.name();
        // The GPU's priority for the capture's device.
        let Made { ffmpeg, device, context, level } = make(&adapter.adapter, &name, crate::priority::gpu)?;
        tracing::info!(adapter = %name, ?vendor, level = format!("{:#x}", level.0), "D3D11 device");
        Ok(Arc::new(Device { ffmpeg, device, context, vendor, adapter: name }))
    }
}

/// The decoder's D3D11 device on the system's default adapter, with FFmpeg's D3D11VA device
/// context on it and the fence its pictures are made ready by.
#[cfg(feature = "decode")]
pub(crate) struct DefaultDevice {
    /// FFmpeg's device context, which holds a reference to `device`.
    pub(crate) ffmpeg: Buffer,
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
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
        locked(&self.ffmpeg, &self.context, f)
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
pub(crate) fn open_decoding(pick: Option<crate::video::decode::AdapterPick>) -> Result<DefaultDevice, Error> {
    let listed = adapters()?;
    let adapter = match pick {
        None => listed.into_iter().next().ok_or_else(|| Error::Media("DXGI lists no adapter".into()))?,
        Some(pick) => {
            let at = pick
                .find(listed.iter().map(|a| (a.index, a.vendor_id)))
                .ok_or_else(|| Error::Media(format!("DXGI lists no {pick}: it lists {}", listed.iter().map(Adapter::name).collect::<Vec<_>>().join(", "))))?;
            listed.into_iter().nth(at).ok_or_else(|| Error::Media("DXGI lists no adapter".into()))?
        }
    };
    let name = adapter.name();
    let Made { ffmpeg, device, context, level } = make(&adapter.adapter, &name, |_| ())?;
    let fence =
        Fence::new(&device, &context).map_err(|e| Error::Media(format!("{name}: no D3D11 fence (Windows 10 1703 and a WDDM 2 driver): {e}")))?;
    let keyed_mutex = keyed_mutex_wanted();
    let nv12_sharing = nv12_sharing(&device);
    let opened = DefaultDevice {
        ffmpeg,
        device,
        context,
        adapter: name,
        keyed_mutex,
        nv12_sharing,
        fence,
        next_texture: AtomicU32::new(0),
    };
    tracing::info!(
        adapter = %opened.adapter,
        vendor = format!("{:#06x}", adapter.vendor_id),
        software = adapter.software,
        level = format!("{:#x}", level.0),
        sharing = opened.sharing(),
        "D3D11 device for decoding"
    );
    Ok(opened)
}
