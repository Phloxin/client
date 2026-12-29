// The GPU device of a call's pictures, opened once and shared by every sink's decoder, pool and
// upload: on Linux FFmpeg's VA-API device on the render node, or where that is an NVIDIA GPU's under
// NVIDIA's own driver its CUDA device, whose pictures are copied into memory; on Windows a D3D11
// device on the system's default adapter with FFmpeg's D3D11VA device context on it. In tests also a
// device that is none, whose surfaces are pictures in memory.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::DecodeFailure;
use crate::Error;
#[cfg(target_os = "linux")]
use crate::video::{
    ffi::Buffer,
    linux::nvdec::{self, DecodesOn, NvdecDevice, Opening},
};
#[cfg(target_os = "windows")]
use crate::video::windows::device::{D3d11DeviceAccess, DefaultDevice};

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
    /// On Windows, the exact DXGI adapter LUID (`HighPart`, `LowPart`) driving the window's monitor.
    Luid(i32, u32),
}

impl std::fmt::Display for DecodeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeAdapter::System => f.write_str("the system's adapter"),
            DecodeAdapter::Named(name) => write!(f, "adapter {name:?}"),
            DecodeAdapter::Luid(high, low) => write!(f, "adapter LUID ({high:#x},{low:#x})"),
        }
    }
}

/// What a Windows adapter's name asks for: its index in DXGI's order, the first adapter of a
/// vendor (by its PCI vendor id), or an exact adapter LUID.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterPick {
    Index(u32),
    Vendor(u32),
    Luid(i32, u32),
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

    pub(crate) fn matches(self, index: u32, vendor: u32, luid: Option<(i32, u32)>) -> bool {
        match self {
            AdapterPick::Index(wanted) => index == wanted,
            AdapterPick::Vendor(wanted) => vendor == wanted,
            AdapterPick::Luid(high, low) => luid == Some((high, low)),
        }
    }

    /// Where the first of `adapters` (each its DXGI index and PCI vendor id, in DXGI's order) that
    /// this names is in that order.
    #[cfg(test)]
    pub(crate) fn find(self, adapters: impl Iterator<Item = (u32, u32)>) -> Option<usize> {
        adapters.enumerate().find(|(_, (index, vendor))| self.matches(*index, *vendor, None)).map(|(at, _)| at)
    }
}

#[cfg(any(target_os = "windows", test))]
impl std::fmt::Display for AdapterPick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdapterPick::Index(index) => write!(f, "adapter {index}"),
            AdapterPick::Vendor(vendor) => write!(f, "adapter of vendor {vendor:#06x}"),
            AdapterPick::Luid(high, low) => write!(f, "adapter LUID ({high:#x},{low:#x})"),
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
    /// Set when a timed lock or decode deadline marks this device stuck (whole-call recovery).
    stuck: AtomicBool,
    /// A device that is none, told to be lost.
    #[cfg(test)]
    lost: AtomicBool,
}

impl Inner {
    fn new(layout: SurfaceLayout, adapter: DecodeAdapter, kind: Kind) -> Inner {
        let hardware_disabled = matches!(kind, Kind::Cpu);
        Inner {
            layout,
            adapter,
            kind,
            hardware_disabled: AtomicBool::new(hardware_disabled),
            stuck: AtomicBool::new(false),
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
    /// NVDEC on an NVIDIA GPU, its pictures copied into NV12 pools in memory.
    #[cfg(target_os = "linux")]
    Nvdec(NvdecDevice),
    /// CPU-only NV12 pools: everything is decoded in software.
    Cpu,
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
    /// Opens the device whose surfaces are laid out as `layout`, each of which another process can
    /// import (`Surface::export`): on Linux always a VA display, never NVDEC. Touches the GPU (a VA
    /// display on Linux, a D3D11 device on Windows); makes no surface and opens no decoder.
    pub fn open(layout: SurfaceLayout) -> Result<GpuDevice, DecodeFailure> {
        #[cfg(target_os = "linux")]
        {
            let device = GpuDevice::on_node(crate::video::linux::va::RENDER_NODE, layout).map_err(|e| DecodeFailure::Surfaces(e.to_string()))?;
            tracing::info!(render_node = %crate::video::linux::va::RENDER_NODE.to_string_lossy(), ?layout, "VA display for decoding");
            Ok(device)
        }
        #[cfg(not(target_os = "linux"))]
        GpuDevice::open_on(layout, &DecodeAdapter::System)
    }

    /// The device on the GPU `adapter` names, for pictures that stay in this process: as `open`,
    /// but on Linux NVDEC on an NVIDIA GPU, whose pictures are in memory and cannot be exported
    /// (NT-handle mode on Windows for the frozen sidecar).
    pub fn open_on(layout: SurfaceLayout, adapter: &DecodeAdapter) -> Result<GpuDevice, DecodeFailure> {
        let kind = open_kind(layout, adapter, false).map_err(|e| DecodeFailure::Surfaces(e.to_string()))?;
        Ok(GpuDevice { inner: Arc::new(Inner::new(layout, adapter.clone(), kind)) })
    }

    /// CPU-only device decoding everything in software into CPU NV12 pools, which are shown through
    /// `wl_shm`: where hardware is turned off, or there is none.
    pub fn software_only() -> GpuDevice {
        GpuDevice { inner: Arc::new(Inner::new(SurfaceLayout::Linear, DecodeAdapter::System, Kind::Cpu)) }
    }

    /// Opens a device whose decoded pictures live in CPU memory and never require DMA-BUF export:
    /// on Linux, NVDEC when `adapter`'s render node uses NVIDIA's own kernel driver, otherwise
    /// software decoding into CPU NV12 pools; on other platforms, software decoding.
    pub fn open_cpu_backed(adapter: &DecodeAdapter) -> GpuDevice {
        #[cfg(target_os = "linux")]
        {
            if let Ok(node) = render_node(adapter) {
                let kernel_driver = nvdec::kernel_driver(&node);
                if nvdec::cpu_backed_uses_nvdec(kernel_driver.as_deref()) {
                    tracing::info!(render_node = %node.to_string_lossy(), kernel_driver, "NVDEC for decoding with CPU-memory pictures (no DMA-BUF)");
                    return GpuDevice { inner: Arc::new(Inner::new(SurfaceLayout::Linear, adapter.clone(), Kind::Nvdec(NvdecDevice::new()))) };
                }
            }
            GpuDevice::software_only()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = adapter;
            GpuDevice::software_only()
        }
    }

    /// Opens the device for the in-process native video layer:
    /// - Linux: a VA display on the render node, or on an NVIDIA GPU under NVIDIA's own driver
    ///   NVDEC with its pictures in memory: a DMA-BUF of that driver attached to a surface has reset
    ///   the GPU, so none is ever exported. NVDEC is not asked for anything here: where it cannot be
    ///   had, a sink's first picture finds out and is decoded in software.
    /// - Windows: opens D3D11 in `same_device_direct` mode (no NT handles, direct slice leasing).
    pub fn open_native(layout: SurfaceLayout, adapter: &DecodeAdapter) -> Result<GpuDevice, DecodeFailure> {
        #[cfg(target_os = "linux")]
        {
            GpuDevice::open_on(layout, adapter)
        }
        #[cfg(target_os = "windows")]
        {
            let kind = open_kind(layout, adapter, true).map_err(|e| DecodeFailure::Surfaces(e.to_string()))?;
            Ok(GpuDevice { inner: Arc::new(Inner::new(layout, adapter.clone(), kind)) })
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = (layout, adapter);
            Ok(GpuDevice::software_only())
        }
    }

    /// A device on the VA display of the render node `node`, its opening not logged.
    #[cfg(target_os = "linux")]
    pub(crate) fn on_node(node: &std::ffi::CStr, layout: SurfaceLayout) -> Result<GpuDevice, Error> {
        Ok(GpuDevice { inner: Arc::new(Inner::new(layout, DecodeAdapter::System, Kind::Va(va_device(node)?))) })
    }

    /// A device that decodes through NVDEC on the CUDA device `make` makes.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn nvdec_made_by(make: fn() -> Result<Buffer, String>) -> GpuDevice {
        let kind = Kind::Nvdec(NvdecDevice::made_by(make));
        GpuDevice { inner: Arc::new(Inner::new(SurfaceLayout::Linear, DecodeAdapter::System, kind)) }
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
        if let Kind::Cpu = self.kind() {
            return Ok(self.clone());
        }
        // A VA display again: whoever has this device may export its surfaces, which `open_on` does
        // not promise on an NVIDIA GPU.
        #[cfg(target_os = "linux")]
        if let Kind::Va(_) = self.kind() {
            let kind = render_node(&self.inner.adapter).and_then(|node| va_device(&node)).map(Kind::Va);
            let kind = kind.map_err(|e| DecodeFailure::Surfaces(e.to_string()))?;
            return Ok(GpuDevice { inner: Arc::new(Inner::new(self.layout(), self.inner.adapter.clone(), kind)) });
        }
        // Its surfaces are in memory: software, which goes on after a stuck decoder, calls no driver.
        #[cfg(target_os = "linux")]
        if let Kind::Nvdec(_) = self.kind() {
            return Ok(self.clone());
        }
        #[cfg(test)]
        if let Kind::Memory(_) = self.kind() {
            return Ok(self.clone());
        }
        #[cfg(target_os = "windows")]
        if self.same_device_direct() {
            return GpuDevice::open_native(self.layout(), &self.inner.adapter);
        }
        GpuDevice::open_on(self.layout(), &self.inner.adapter)
    }

    /// Everything is decoded in software.
    pub fn is_cpu_only(&self) -> bool {
        matches!(self.kind(), Kind::Cpu)
    }

    /// Whether this device's decoded pictures live in CPU memory (software decode and NVDEC on
    /// Linux) rather than GPU surfaces that require DMA-BUF or D3D11 import.
    pub fn outputs_cpu_frames(&self) -> bool {
        match self.kind() {
            Kind::Cpu => true,
            #[cfg(target_os = "linux")]
            Kind::Nvdec(_) => true,
            #[cfg(target_os = "linux")]
            Kind::Va(_) => false,
            #[cfg(target_os = "windows")]
            Kind::D3d11(_) => false,
            #[cfg(test)]
            Kind::Memory(_) => false,
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn same_device_direct(&self) -> bool {
        self.d3d11().is_some_and(|d| d.same_device_direct)
    }

    #[cfg(target_os = "windows")]
    pub fn d3d11_access(&self) -> Option<D3d11DeviceAccess> {
        self.d3d11().map(DefaultDevice::access)
    }

    pub fn stuck(&self) -> bool {
        #[cfg(target_os = "windows")]
        if self.d3d11().is_some_and(|d| d.is_stuck()) {
            return true;
        }
        self.inner.stuck.load(Ordering::Acquire)
    }

    pub fn mark_stuck(&self) {
        self.inner.stuck.store(true, Ordering::Release);
        #[cfg(target_os = "windows")]
        if let Some(d) = self.d3d11() {
            d.mark_stuck();
        }
    }

    pub fn unusable(&self) -> bool {
        self.lost() || self.stuck()
    }

    /// A turn to make a hardware decoder in, which a free that is under way is waited for at most
    /// `bound` for; `None` when it goes on longer. Only NVDEC's decoders take turns with frees:
    /// for the others there is always one.
    #[cfg(target_os = "linux")]
    pub(crate) fn opening(&self, bound: std::time::Duration) -> Option<Opening> {
        match self.kind() {
            Kind::Nvdec(_) => nvdec::freeing().opening(bound),
            #[cfg(test)]
            Kind::Memory(Some(test)) => test.freeing().opening(bound),
            _ => Some(Opening::at_any_time()),
        }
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
            Kind::Nvdec(_) | Kind::Cpu => None,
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
            Kind::Cpu => None,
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
fn open_kind(layout: SurfaceLayout, adapter: &DecodeAdapter, _same_device_direct: bool) -> Result<Kind, Error> {
    let node = render_node(adapter)?;
    let kernel_driver = nvdec::kernel_driver(&node);
    let found = nvdec::decodes_on(kernel_driver.as_deref(), || {
        let va = va_device(&node)?;
        let vendor = crate::video::linux::va::vendor_string(&va.0);
        Ok((va, vendor))
    })?;
    Ok(match found {
        DecodesOn::Vaapi(va) => {
            tracing::info!(render_node = %node.to_string_lossy(), kernel_driver, ?layout, "VA display for decoding");
            Kind::Va(va)
        }
        DecodesOn::Nvdec => {
            tracing::info!(render_node = %node.to_string_lossy(), kernel_driver, "NVDEC for decoding, its pictures in memory");
            Kind::Nvdec(NvdecDevice::new())
        }
    })
}

/// The render node `adapter` names: the first one for the system's.
#[cfg(target_os = "linux")]
pub(crate) fn render_node(adapter: &DecodeAdapter) -> Result<std::ffi::CString, Error> {
    match adapter {
        DecodeAdapter::System | DecodeAdapter::Luid(..) => Ok(crate::video::linux::va::RENDER_NODE.to_owned()),
        DecodeAdapter::Named(path) => std::ffi::CString::new(path.as_str()).map_err(|_| Error::invalid(format!("a render node's path has no NUL in it: {path:?}"))),
    }
}

/// FFmpeg's VA-API device on the render node `node`.
#[cfg(target_os = "linux")]
fn va_device(node: &std::ffi::CStr) -> Result<VaDevice, Error> {
    use crate::video::ffi;
    use ffmpeg_sys_next as ff;

    ffi::quiet_logs();
    Ok(VaDevice(ffi::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, node)?))
}

/// The D3D11 device on the default adapter. The layout says nothing there: a texture shared by an
/// NT handle has the driver's layout whatever is asked.
#[cfg(target_os = "windows")]
fn open_kind(_layout: SurfaceLayout, adapter: &DecodeAdapter, same_device_direct: bool) -> Result<Kind, Error> {
    let pick = match adapter {
        DecodeAdapter::System => None,
        DecodeAdapter::Named(name) => Some(AdapterPick::parse(name).map_err(Error::invalid)?),
        DecodeAdapter::Luid(high, low) => Some(AdapterPick::Luid(*high, *low)),
    };
    crate::video::ffi::quiet_logs();
    Ok(Kind::D3d11(Arc::new(crate::video::windows::device::open_decoding(pick, same_device_direct)?)))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn open_kind(_layout: SurfaceLayout, _adapter: &DecodeAdapter, _same_device_direct: bool) -> Result<Kind, Error> {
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
        assert!(AdapterPick::Luid(0, 0x11b0f).matches(0, 0x8086, Some((0, 0x11b0f))));
        assert!(!AdapterPick::Luid(0, 0x11b0f).matches(1, 0x10de, Some((0, 0x11f6c))));
        assert!(!AdapterPick::Luid(0, 0x11b0f).matches(0, 0x8086, None));
    }

    #[test]
    fn cpu_only_device_disables_hardware_and_stuck_marks_unusable() {
        let cpu = GpuDevice::software_only();
        assert!(cpu.is_cpu_only());
        assert!(cpu.hardware_disabled());
        assert!(!cpu.unusable());
        cpu.mark_stuck();
        assert!(cpu.stuck() && cpu.unusable());
    }

    #[test]
    fn outputs_cpu_frames_is_true_for_cpu_and_nvdec_and_false_for_gpu_surfaces() {
        let cpu = GpuDevice::software_only();
        assert!(cpu.is_cpu_only());
        assert!(cpu.outputs_cpu_frames());

        let memory = GpuDevice::memory(SurfaceLayout::DriverDefault);
        assert!(!memory.outputs_cpu_frames());

        #[cfg(target_os = "linux")]
        {
            fn unused_cuda() -> Result<Buffer, String> {
                Err("not opened in this test".into())
            }
            let nvdec = GpuDevice::nvdec_made_by(unused_cuda);
            assert!(!nvdec.is_cpu_only());
            assert!(nvdec.outputs_cpu_frames());

            if let Ok(va) = GpuDevice::open(SurfaceLayout::Linear) {
                assert!(!va.is_cpu_only());
                assert!(!va.outputs_cpu_frames());
            }
        }
    }

    #[test]
    fn open_cpu_backed_returns_software_device_for_missing_or_invalid_render_node() {
        for adapter in [
            DecodeAdapter::Named("/dev/dri/no-such-render-node".into()),
            DecodeAdapter::Named("/dev/dri/render\0D128".into()),
        ] {
            let dev = GpuDevice::open_cpu_backed(&adapter);
            assert!(dev.is_cpu_only());
            assert!(dev.outputs_cpu_frames());
            assert_eq!(dev.layout(), SurfaceLayout::Linear);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn on_linux_a_named_adapter_is_a_render_nodes_path_and_the_systems_is_the_first_node() {
        assert_eq!(render_node(&DecodeAdapter::System).unwrap().as_c_str(), c"/dev/dri/renderD128");
        assert_eq!(render_node(&DecodeAdapter::Named("/dev/dri/renderD129".into())).unwrap().as_c_str(), c"/dev/dri/renderD129");
        assert!(render_node(&DecodeAdapter::Named("/dev/dri/render\0D129".into())).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_device_whose_surfaces_can_be_exported_is_opened_afresh_as_one_whatever_the_gpu() {
        let device = match GpuDevice::open(SurfaceLayout::Linear) {
            Ok(device) => device,
            Err(e) => {
                let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped: a_device_whose_surfaces_can_be_exported_is_opened_afresh_as_one_whatever_the_gpu: no VA display here ({e:?})\n"));
                return;
            }
        };
        assert!(device.va().is_some());
        assert!(device.reopen().unwrap().va().is_some());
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
