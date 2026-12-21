// The GPU device of a call's pictures, opened once and shared by every sink's decoder, pool and
// upload: on Linux FFmpeg's VA-API device on the render node, on Windows a D3D11 device on the
// system's default adapter with FFmpeg's D3D11VA device context on it. In tests also a device that
// is none, whose surfaces are pictures in memory.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::DecodeFailure;
use crate::Error;
#[cfg(target_os = "linux")]
use crate::video::ffi::Buffer;
#[cfg(target_os = "windows")]
use crate::video::windows::device::DefaultDevice;

/// How a surface's memory is laid out, as the output that imports the surfaces can read it. On
/// Windows it says nothing: a D3D11 texture shared by an NT handle carries the driver's layout and
/// its importer chooses none, so both values give the driver's layout there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceLayout {
    /// Line after line, untiled: on Linux the DRM format modifier LINEAR. Electron shows an NV12
    /// DMA-BUF's chroma right only in this layout.
    Linear,
    /// Whatever the driver chooses.
    DriverDefault,
}

/// The DRM format modifier of the LINEAR layout.
#[cfg(any(target_os = "linux", test))]
const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// Which GPU a call's pictures are decoded on. A machine with two GPUs decodes on its system's
/// unless told otherwise; a program that measures each of them names the other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DecodeAdapter {
    /// On Linux the first render node (`/dev/dri/renderD128`), on Windows the default adapter
    /// (DXGI's first), whatever its vendor.
    #[default]
    System,
    /// On Linux the path of a render node (`/dev/dri/renderD129`); on Windows an adapter's index
    /// in DXGI's order, or its vendor: `intel`, `nvidia` or `amd` (the first of that vendor).
    Named(String),
}

impl std::fmt::Display for DecodeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeAdapter::System => f.write_str("the system's adapter"),
            DecodeAdapter::Named(name) => write!(f, "adapter {name:?}"),
        }
    }
}

/// What a Windows adapter's name asks for: its index in DXGI's order, or the first adapter of a
/// vendor (by its PCI vendor id).
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterPick {
    Index(u32),
    Vendor(u32),
}

#[cfg(any(target_os = "windows", test))]
impl AdapterPick {
    /// `name`: an index, or `intel`, `nvidia` or `amd`, in any case.
    pub(crate) fn parse(name: &str) -> Result<AdapterPick, String> {
        match name.to_ascii_lowercase().as_str() {
            "intel" => Ok(AdapterPick::Vendor(0x8086)),
            "nvidia" => Ok(AdapterPick::Vendor(0x10de)),
            "amd" => Ok(AdapterPick::Vendor(0x1002)),
            other => other.parse().map(AdapterPick::Index).map_err(|_| format!("a decode adapter is an index, intel, nvidia or amd, not {name:?}")),
        }
    }

    /// Where the first of `adapters` (each its DXGI index and PCI vendor id, in DXGI's order) that
    /// this names is in that order.
    pub(crate) fn find(self, adapters: impl Iterator<Item = (u32, u32)>) -> Option<usize> {
        adapters.enumerate().find(|(_, (index, vendor))| match self {
            AdapterPick::Index(wanted) => *index == wanted,
            AdapterPick::Vendor(wanted) => *vendor == wanted,
        }).map(|(at, _)| at)
    }
}

#[cfg(any(target_os = "windows", test))]
impl std::fmt::Display for AdapterPick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdapterPick::Index(index) => write!(f, "adapter {index}"),
            AdapterPick::Vendor(vendor) => write!(f, "adapter of vendor {vendor:#06x}"),
        }
    }
}

/// The GPU device of a call's pictures: FFmpeg's VA-API device on the render node the encoder
/// uses on Linux, the D3D11 device with FFmpeg's D3D11VA context on Windows. Opened once per call
/// at the first video sink, shared by every sink's decoder, pool and upload. Clone, Send, Sync.
#[derive(Clone)]
pub struct GpuDevice {
    inner: Arc<Inner>,
}

struct Inner {
    layout: SurfaceLayout,
    /// The GPU it was opened on, which a device opened afresh is opened on too.
    adapter: DecodeAdapter,
    kind: Kind,
    /// Set once hardware decoding on this device produced a surface in a layout it cannot export
    /// (for example a tiled surface on a LINEAR device), so later sinks start in software.
    hardware_disabled: AtomicBool,
    /// A device that is none, told to be lost.
    #[cfg(test)]
    lost: AtomicBool,
}

impl Inner {
    fn new(layout: SurfaceLayout, adapter: DecodeAdapter, kind: Kind) -> Inner {
        Inner {
            layout,
            adapter,
            kind,
            hardware_disabled: AtomicBool::new(false),
            #[cfg(test)]
            lost: AtomicBool::new(false),
        }
    }
}

/// What a device is.
pub(crate) enum Kind {
    /// FFmpeg's VA-API device context on the render node.
    #[cfg(target_os = "linux")]
    Va(VaDevice),
    /// The D3D11 device on the default adapter, with FFmpeg's D3D11VA device context.
    #[cfg(target_os = "windows")]
    D3d11(Arc<DefaultDevice>),
    /// No GPU: surfaces are pictures in memory, with the same pools, leases and limits as on a
    /// GPU, so that a test sees the bytes a picture was handed on with; with a fake hardware
    /// decoder when given one.
    #[cfg(test)]
    Memory(Option<Arc<super::decoder::TestHardware>>),
}

/// FFmpeg's VA-API device context.
#[cfg(target_os = "linux")]
pub(crate) struct VaDevice(pub(crate) Buffer);

// SAFETY: FFmpeg's device context is reference counted with atomic counts and only read once
// made; the VA display serialises the driver calls made through it.
#[cfg(target_os = "linux")]
unsafe impl Send for VaDevice {}
#[cfg(target_os = "linux")]
unsafe impl Sync for VaDevice {}

impl GpuDevice {
    /// Opens the device whose surfaces are laid out as `layout`. Touches the GPU (a VA display on
    /// Linux, a D3D11 device on Windows); makes no surface and opens no decoder.
    pub fn open(layout: SurfaceLayout) -> Result<GpuDevice, DecodeFailure> {
        GpuDevice::open_on(layout, &DecodeAdapter::System)
    }

    /// As `open`, on the GPU `adapter` names.
    pub fn open_on(layout: SurfaceLayout, adapter: &DecodeAdapter) -> Result<GpuDevice, DecodeFailure> {
        let kind = open_kind(layout, adapter).map_err(|e| DecodeFailure::Surfaces(e.to_string()))?;
        Ok(GpuDevice { inner: Arc::new(Inner::new(layout, adapter.clone(), kind)) })
    }

    /// A device on the VA display of the render node `node`, its opening not logged: for the probe,
    /// which opens one of its own, and whose tests name a node that does not exist.
    #[cfg(target_os = "linux")]
    pub(crate) fn on_node(node: &std::ffi::CStr, layout: SurfaceLayout) -> Result<GpuDevice, Error> {
        Ok(GpuDevice { inner: Arc::new(Inner::new(layout, DecodeAdapter::System, va_kind(node)?)) })
    }

    /// A device that is none: its surfaces are pictures in memory.
    #[cfg(test)]
    pub(crate) fn memory(layout: SurfaceLayout) -> GpuDevice {
        GpuDevice { inner: Arc::new(Inner::new(layout, DecodeAdapter::System, Kind::Memory(None))) }
    }

    /// The same, with a fake hardware decoder that fails as `test` says.
    #[cfg(test)]
    pub(crate) fn memory_with_hardware(layout: SurfaceLayout, test: Arc<super::decoder::TestHardware>) -> GpuDevice {
        GpuDevice { inner: Arc::new(Inner::new(layout, DecodeAdapter::System, Kind::Memory(Some(test)))) }
    }

    /// Makes a device that is none lost, as a driver reset makes a D3D11 device.
    #[cfg(test)]
    pub(crate) fn make_lost(&self) {
        self.inner.lost.store(true, Ordering::Release);
    }

    /// A device of the same kind and layout opened afresh: what a decoder works on after one on
    /// this device got stuck in a driver call, which may hold the device's lock (Mesa's VA driver
    /// keeps one per display, held through a picture's submission).
    pub(crate) fn reopen(&self) -> Result<GpuDevice, DecodeFailure> {
        #[cfg(test)]
        if let Kind::Memory(_) = self.kind() {
            return Ok(self.clone());
        }
        GpuDevice::open_on(self.layout(), &self.inner.adapter)
    }

    /// The layout its surfaces are made in.
    pub fn layout(&self) -> SurfaceLayout {
        self.inner.layout
    }

    /// Whether hardware decoding has been disabled on this call's device so later sinks start in
    /// software directly.
    pub(crate) fn hardware_disabled(&self) -> bool {
        self.inner.hardware_disabled.load(Ordering::Acquire)
    }

    /// Remembers that hardware decoding on this call's device cannot deliver the required surface
    /// layout, so later sinks start in software.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn disable_hardware(&self) {
        self.inner.hardware_disabled.store(true, Ordering::Release);
    }

    pub(crate) fn kind(&self) -> &Kind {
        &self.inner.kind
    }

    /// FFmpeg's VA-API device context, on a VA display.
    #[cfg(target_os = "linux")]
    pub(crate) fn va(&self) -> Option<&Buffer> {
        match self.kind() {
            Kind::Va(va) => Some(&va.0),
            #[cfg(test)]
            Kind::Memory(_) => None,
        }
    }

    /// The DRM format modifiers its surfaces are asked in: LINEAR, or none for the driver's choice.
    #[cfg(target_os = "linux")]
    pub(crate) fn modifiers(&self) -> &'static [u64] {
        self.inner.layout.modifiers()
    }

    /// The D3D11 device on the default adapter.
    #[cfg(target_os = "windows")]
    pub(crate) fn d3d11(&self) -> Option<&Arc<DefaultDevice>> {
        match self.kind() {
            Kind::D3d11(device) => Some(device),
            #[cfg(test)]
            Kind::Memory(_) => None,
        }
    }

    /// Whether the device is gone: true from the moment it is, and from then on. On Windows a D3D11
    /// device is removed by a driver reset, update or crash: nothing made on it works any more and
    /// every sink on it fails (`Surfaces`), so the host drops it and opens a new device for the
    /// sinks it starts after. Always false on Linux (a VA display is not lost this way).
    pub fn lost(&self) -> bool {
        self.removed().is_some()
    }

    /// Why the device is gone, if it is (see `lost`).
    pub(crate) fn removed(&self) -> Option<String> {
        #[cfg(test)]
        if self.inner.lost.load(Ordering::Acquire) {
            return Some("the device was made lost".into());
        }
        #[cfg(target_os = "windows")]
        if let Some(device) = self.d3d11() {
            return device.lost();
        }
        None
    }
}

#[cfg(target_os = "linux")]
impl SurfaceLayout {
    /// The DRM format modifiers surfaces in this layout are asked in: LINEAR, or none for the
    /// driver's choice.
    pub(crate) fn modifiers(self) -> &'static [u64] {
        match self {
            SurfaceLayout::Linear => &[DRM_FORMAT_MOD_LINEAR],
            SurfaceLayout::DriverDefault => &[],
        }
    }
}

#[cfg(any(target_os = "linux", test))]
impl SurfaceLayout {
    /// Whether a surface exported with `modifier` is in this layout.
    pub(crate) fn holds(self, modifier: u64) -> bool {
        match self {
            SurfaceLayout::Linear => modifier == DRM_FORMAT_MOD_LINEAR,
            SurfaceLayout::DriverDefault => true,
        }
    }
}

#[cfg(target_os = "linux")]
fn open_kind(layout: SurfaceLayout, adapter: &DecodeAdapter) -> Result<Kind, Error> {
    let node = render_node(adapter)?;
    let kind = va_kind(&node)?;
    tracing::info!(render_node = %node.to_string_lossy(), ?layout, "VA display for decoding");
    Ok(kind)
}

/// The render node `adapter` names: the first one for the system's.
#[cfg(target_os = "linux")]
pub(crate) fn render_node(adapter: &DecodeAdapter) -> Result<std::ffi::CString, Error> {
    match adapter {
        DecodeAdapter::System => Ok(crate::video::linux::va::RENDER_NODE.to_owned()),
        DecodeAdapter::Named(path) => std::ffi::CString::new(path.as_str()).map_err(|_| Error::invalid(format!("a render node's path has no NUL in it: {path:?}"))),
    }
}

/// FFmpeg's VA-API device on the render node `node`.
#[cfg(target_os = "linux")]
fn va_kind(node: &std::ffi::CStr) -> Result<Kind, Error> {
    use crate::video::ffi;
    use ffmpeg_sys_next as ff;

    ffi::quiet_logs();
    Ok(Kind::Va(VaDevice(ffi::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, node)?)))
}

/// The D3D11 device on the default adapter. The layout says nothing there: a texture shared by an
/// NT handle has the driver's layout whatever is asked.
#[cfg(target_os = "windows")]
fn open_kind(_layout: SurfaceLayout, adapter: &DecodeAdapter) -> Result<Kind, Error> {
    let pick = match adapter {
        DecodeAdapter::System => None,
        DecodeAdapter::Named(name) => Some(AdapterPick::parse(name).map_err(Error::invalid)?),
    };
    crate::video::ffi::quiet_logs();
    Ok(Kind::D3d11(Arc::new(crate::video::windows::device::open_decoding(pick)?)))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn open_kind(_layout: SurfaceLayout, _adapter: &DecodeAdapter) -> Result<Kind, Error> {
    Err(Error::Media("no GPU surfaces on this system".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_can_be_shared_by_the_sinks_threads() {
        fn shared<T: Clone + Send + Sync>() {}
        shared::<GpuDevice>();
    }

    #[test]
    fn a_windows_adapter_is_named_by_its_index_or_vendor_and_the_first_of_that_vendor_is_taken() {
        assert_eq!(AdapterPick::parse("1"), Ok(AdapterPick::Index(1)));
        assert_eq!(AdapterPick::parse("NVIDIA"), Ok(AdapterPick::Vendor(0x10de)));
        assert_eq!(AdapterPick::parse("intel"), Ok(AdapterPick::Vendor(0x8086)));
        assert_eq!(AdapterPick::parse("amd"), Ok(AdapterPick::Vendor(0x1002)));
        assert!(AdapterPick::parse("quadro").unwrap_err().contains("intel, nvidia or amd"));
        // A laptop's Intel graphics first, its NVIDIA GPU second, then the software adapter.
        let laptop = [(0, 0x8086), (1, 0x10de), (2, 0x1414)];
        assert_eq!(AdapterPick::Vendor(0x10de).find(laptop.into_iter()), Some(1));
        assert_eq!(AdapterPick::Vendor(0x8086).find(laptop.into_iter()), Some(0));
        assert_eq!(AdapterPick::Index(2).find(laptop.into_iter()), Some(2));
        assert_eq!(AdapterPick::Index(3).find(laptop.into_iter()), None);
        assert_eq!(AdapterPick::Vendor(0x1002).find(laptop.into_iter()), None);
        assert_eq!(AdapterPick::Vendor(0x10de).find([(0, 0x10de), (1, 0x10de)].into_iter()), Some(0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn on_linux_a_named_adapter_is_a_render_nodes_path_and_the_systems_is_the_first_node() {
        assert_eq!(render_node(&DecodeAdapter::System).unwrap().as_c_str(), c"/dev/dri/renderD128");
        assert_eq!(render_node(&DecodeAdapter::Named("/dev/dri/renderD129".into())).unwrap().as_c_str(), c"/dev/dri/renderD129");
        assert!(render_node(&DecodeAdapter::Named("/dev/dri/render\0D129".into())).is_err());
    }

    #[test]
    fn a_device_that_is_none_reports_lost_only_once_made_lost_and_from_then_on() {
        let device = GpuDevice::memory(SurfaceLayout::DriverDefault);
        let shared = device.clone();
        assert!(!device.lost());
        shared.make_lost();
        assert!(device.lost() && shared.lost());
    }
}
