// Zero-copy VA-API Video Processing Pipeline (VPP) NV12 -> BGRX/BGRA conversion for Wayland
// compositors that advertise RGB DMA-BUF formats without NV12.
//
// Probing checks `VAProfileNone` + `VAEntrypointVideoProc` via `vaQueryConfigProfiles` /
// `vaQueryConfigEntrypoints` and queries `vaQuerySurfaceAttributes` on a temporary VPP config
// instead of calling `vaQueryVideoProcPipelineCaps` (Mesa radeonsi leaves those arrays empty).

use std::{
    ffi::{CStr, c_char, c_void},
    mem::{align_of, offset_of, size_of},
    os::fd::{FromRawFd, OwnedFd},
    ptr,
};

use ffmpeg_sys_next as ff;

use crate::{
    Error,
    video::{
        decode::{DmaBufPlaneHandle, GpuDevice, Surface, SurfaceHandle},
        linux::va::{
            vaCreateConfig, vaDestroyConfig, vaMaxNumEntrypoints, vaMaxNumProfiles,
            vaQueryConfigEntrypoints, vaQueryConfigProfiles,
        },
    },
};

const VA_PROFILE_NONE: i32 = -1;
const VA_ENTRYPOINT_VIDEO_PROC: i32 = 10;
const VA_RT_FORMAT_RGB32: u32 = 0x0002_0000;

const VA_FOURCC_NV12: u32 = 0x3231_564e;
const VA_FOURCC_BGRX: u32 = 0x5852_4742;
const VA_FOURCC_BGRA: u32 = 0x4152_4742;

const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

const VA_SURFACE_ATTRIB_PIXEL_FORMAT: i32 = 1;
const VA_SURFACE_ATTRIB_DRM_FORMAT_MODIFIERS: i32 = 9;
const VA_SURFACE_ATTRIB_SETTABLE: u32 = 2;
const VA_GENERIC_VALUE_TYPE_INTEGER: i32 = 1;
const VA_GENERIC_VALUE_TYPE_POINTER: i32 = 3;

const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;
const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;
const VA_EXPORT_SURFACE_COMPOSED_LAYERS: u32 = 0x0008;

const VA_PROC_PIPELINE_PARAMETER_BUFFER_TYPE: i32 = 41;
const VA_PROC_COLOR_STANDARD_BT601: i32 = 1;
const VA_PROC_COLOR_STANDARD_BT709: i32 = 2;
const VA_SOURCE_RANGE_REDUCED: u8 = 1;
const VA_SOURCE_RANGE_FULL: u8 = 2;
const VA_SRC_BT601: u32 = 0x0000_0010;
const VA_SRC_BT709: u32 = 0x0000_0020;

const VA_STATUS_SUCCESS: i32 = 0;
const VA_INVALID_ID: u32 = 0xffff_ffff;

/// RGB target format produced by `VaVppRgb` and exported as a single-plane DRM PRIME DMA-BUF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaRgbFormat {
    /// `VA_FOURCC_BGRX` / DRM `XR24` (`XRGB8888`, little-endian `[B, G, R, X]`).
    Xr24,
    /// `VA_FOURCC_BGRA` / DRM `AR24` (`ARGB8888`, little-endian `[B, G, R, A]`).
    Ar24,
}

impl VaRgbFormat {
    pub fn va_fourcc(self) -> u32 {
        match self {
            VaRgbFormat::Xr24 => VA_FOURCC_BGRX,
            VaRgbFormat::Ar24 => VA_FOURCC_BGRA,
        }
    }

    pub fn drm_fourcc(self) -> u32 {
        match self {
            VaRgbFormat::Xr24 => DRM_FORMAT_XRGB8888,
            VaRgbFormat::Ar24 => DRM_FORMAT_ARGB8888,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
union VaValue {
    i: i32,
    p: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaGenericValue {
    kind: i32,
    value: VaValue,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSurfaceAttrib {
    kind: i32,
    flags: u32,
    value: VaGenericValue,
}

impl Default for VaSurfaceAttrib {
    fn default() -> Self {
        Self {
            kind: 0,
            flags: 0,
            value: VaGenericValue { kind: 0, value: VaValue { p: ptr::null_mut() } },
        }
    }
}

#[repr(C)]
struct VaDrmFormatModifierList {
    num_modifiers: u32,
    modifiers: *mut u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaRect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaProcColorProperties {
    chroma_sample_location: u8,
    color_range: u8,
    colour_primaries: u8,
    transfer_characteristics: u8,
    matrix_coefficients: u8,
    reserved: [u8; 3],
}

#[repr(C)]
struct VaProcPipelineParameterBuffer {
    surface: u32,
    surface_region: *const VaRect,
    surface_color_standard: i32,
    output_region: *const VaRect,
    output_background_color: u32,
    output_color_standard: i32,
    pipeline_flags: u32,
    filter_flags: u32,
    filters: *mut u32,
    num_filters: u32,
    forward_references: *mut u32,
    num_forward_references: u32,
    backward_references: *mut u32,
    num_backward_references: u32,
    rotation_state: u32,
    blend_state: *const c_void,
    mirror_state: u32,
    additional_outputs: *mut u32,
    num_additional_outputs: u32,
    input_surface_flag: u32,
    output_surface_flag: u32,
    input_color_properties: VaProcColorProperties,
    output_color_properties: VaProcColorProperties,
    processing_mode: u32,
    output_hdr_metadata: *mut c_void,
    va_reserved: [u32; 16],
}

impl Default for VaProcPipelineParameterBuffer {
    fn default() -> Self {
        // SAFETY: all-zero is a valid initial state for every field (null pointers, 0 scalars).
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaDrmPrimeObject {
    fd: i32,
    size: u32,
    drm_format_modifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaDrmPrimeLayer {
    drm_format: u32,
    num_planes: u32,
    object_index: [u32; 4],
    offset: [u32; 4],
    pitch: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct VaDrmPrimeSurfaceDescriptor {
    fourcc: u32,
    width: u32,
    height: u32,
    num_objects: u32,
    objects: [VaDrmPrimeObject; 4],
    num_layers: u32,
    layers: [VaDrmPrimeLayer; 4],
}

// Compile-time ABI checks verified against libva 2.24.1 (`va.h`, `va_vpp.h`, `va_drmcommon.h`).
const _: () = {
    assert!(size_of::<VaSurfaceAttrib>() == 24);
    assert!(align_of::<VaSurfaceAttrib>() == 8);
    assert!(offset_of!(VaSurfaceAttrib, value) == 8);
    assert!(size_of::<VaGenericValue>() == 16);
    assert!(size_of::<VaDrmFormatModifierList>() == 16);
    assert!(offset_of!(VaDrmFormatModifierList, modifiers) == 8);
    assert!(size_of::<VaRect>() == 8);
    assert!(size_of::<VaProcColorProperties>() == 8);
    assert!(offset_of!(VaProcColorProperties, color_range) == 1);
    assert!(size_of::<VaProcPipelineParameterBuffer>() == 224);
    assert!(align_of::<VaProcPipelineParameterBuffer>() == 8);
    assert!(offset_of!(VaProcPipelineParameterBuffer, surface) == 0);
    assert!(offset_of!(VaProcPipelineParameterBuffer, surface_region) == 8);
    assert!(offset_of!(VaProcPipelineParameterBuffer, surface_color_standard) == 16);
    assert!(offset_of!(VaProcPipelineParameterBuffer, output_region) == 24);
    assert!(offset_of!(VaProcPipelineParameterBuffer, output_background_color) == 32);
    assert!(offset_of!(VaProcPipelineParameterBuffer, output_color_standard) == 36);
    assert!(offset_of!(VaProcPipelineParameterBuffer, filter_flags) == 44);
    assert!(offset_of!(VaProcPipelineParameterBuffer, input_color_properties) == 132);
    assert!(offset_of!(VaProcPipelineParameterBuffer, output_color_properties) == 140);
    assert!(offset_of!(VaProcPipelineParameterBuffer, va_reserved) == 160);
    assert!(size_of::<VaDrmPrimeObject>() == 16);
    assert!(size_of::<VaDrmPrimeLayer>() == 56);
    assert!(offset_of!(VaDrmPrimeLayer, offset) == 24);
    assert!(offset_of!(VaDrmPrimeLayer, pitch) == 40);
    assert!(size_of::<VaDrmPrimeSurfaceDescriptor>() == 312);
    assert!(offset_of!(VaDrmPrimeSurfaceDescriptor, objects) == 16);
    assert!(offset_of!(VaDrmPrimeSurfaceDescriptor, num_layers) == 80);
    assert!(offset_of!(VaDrmPrimeSurfaceDescriptor, layers) == 84);
};

#[link(name = "va")]
unsafe extern "C" {
    fn vaErrorStr(error_status: i32) -> *const c_char;
    fn vaQuerySurfaceAttributes(
        display: *mut c_void,
        config: u32,
        attrib_list: *mut VaSurfaceAttrib,
        num_attribs: *mut u32,
    ) -> i32;
    fn vaCreateSurfaces(
        display: *mut c_void,
        format: u32,
        width: u32,
        height: u32,
        surfaces: *mut u32,
        num_surfaces: u32,
        attrib_list: *mut VaSurfaceAttrib,
        num_attribs: u32,
    ) -> i32;
    fn vaDestroySurfaces(display: *mut c_void, surfaces: *mut u32, num_surfaces: i32) -> i32;
    fn vaCreateContext(
        display: *mut c_void,
        config_id: u32,
        picture_width: i32,
        picture_height: i32,
        flag: i32,
        render_targets: *mut u32,
        num_render_targets: i32,
        context: *mut u32,
    ) -> i32;
    fn vaDestroyContext(display: *mut c_void, context: u32) -> i32;
    fn vaCreateBuffer(
        display: *mut c_void,
        context: u32,
        kind: i32,
        size: u32,
        num_elements: u32,
        data: *mut c_void,
        buf_id: *mut u32,
    ) -> i32;
    fn vaDestroyBuffer(display: *mut c_void, buf_id: u32) -> i32;
    fn vaBeginPicture(display: *mut c_void, context: u32, render_target: u32) -> i32;
    fn vaRenderPicture(display: *mut c_void, context: u32, buffers: *mut u32, num_buffers: i32) -> i32;
    fn vaEndPicture(display: *mut c_void, context: u32) -> i32;
    fn vaSyncSurface(display: *mut c_void, render_target: u32) -> i32;
    fn vaExportSurfaceHandle(
        display: *mut c_void,
        surface_id: u32,
        mem_type: u32,
        flags: u32,
        descriptor: *mut c_void,
    ) -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PrimePlaneLayout {
    object_index: usize,
    offset: u32,
    stride: u32,
    size: u32,
}

fn parse_prime_layout(desc: &VaDrmPrimeSurfaceDescriptor) -> Result<(u32, u64, Vec<PrimePlaneLayout>), Error> {
    let num_objects = desc.num_objects as usize;
    if num_objects == 0 || num_objects > desc.objects.len() {
        return Err(Error::Media(format!("VPP RGB surface exported invalid num_objects {num_objects}")));
    }
    if desc.num_layers != 1 {
        return Err(Error::Media(format!("VPP RGB surface exported as {} layers", desc.num_layers)));
    }
    let layer = &desc.layers[0];
    let num_planes = layer.num_planes as usize;
    if !(1..=4).contains(&num_planes) {
        return Err(Error::Media(format!("VPP RGB surface exported unsupported plane count {num_planes}")));
    }
    let mut planes = Vec::with_capacity(num_planes);
    for plane in 0..num_planes {
        let obj_idx = layer.object_index[plane] as usize;
        if obj_idx >= num_objects {
            return Err(Error::Media(format!(
                "VPP RGB plane {plane} references object {obj_idx} out of {num_objects}"
            )));
        }
        let obj = &desc.objects[obj_idx];
        if obj.fd < 0 {
            return Err(Error::Media(format!("VPP RGB plane {plane} references negative fd slot {obj_idx}")));
        }
        let offset = layer.offset[plane];
        let stride = layer.pitch[plane];
        let size = obj.size.saturating_sub(offset);
        planes.push(PrimePlaneLayout { object_index: obj_idx, offset, stride, size });
    }
    let modifier = desc.objects[planes[0].object_index].drm_format_modifier;
    Ok((layer.drm_format, modifier, planes))
}

fn check_same_va_display(vpp_display: *mut c_void, src_display: Option<*mut c_void>) -> Result<(), Error> {
    match src_display {
        Some(display) if display == vpp_display => Ok(()),
        Some(_) => Err(Error::Media("source surface belongs to a different VA-API display".into())),
        None => Err(Error::Media("source surface has no VA-API display".into())),
    }
}

fn clamp_src_rect(src_rect: pylon_video_output::Rect, src_size: (u32, u32)) -> Result<VaRect, Error> {
    let (src_w, src_h) = src_size;
    if src_rect.width == 0 || src_rect.height == 0 || src_rect.x >= src_w || src_rect.y >= src_h {
        return Err(Error::Media(format!(
            "empty VPP source rect ({}, {} {}x{}) for surface {src_w}x{src_h}",
            src_rect.x, src_rect.y, src_rect.width, src_rect.height
        )));
    }
    let end_x = src_rect.x.saturating_add(src_rect.width).min(src_w);
    let end_y = src_rect.y.saturating_add(src_rect.height).min(src_h);
    let width = end_x.saturating_sub(src_rect.x);
    let height = end_y.saturating_sub(src_rect.y);
    if width == 0 || height == 0 {
        return Err(Error::Media(format!(
            "clamped VPP source rect is empty for surface {src_w}x{src_h}"
        )));
    }
    Ok(VaRect {
        x: i16::try_from(src_rect.x).map_err(|_| Error::Media(format!("source x {} exceeds VARectangle", src_rect.x)))?,
        y: i16::try_from(src_rect.y).map_err(|_| Error::Media(format!("source y {} exceeds VARectangle", src_rect.y)))?,
        width: u16::try_from(width).map_err(|_| Error::Media(format!("source width {width} exceeds VARectangle")))?,
        height: u16::try_from(height).map_err(|_| Error::Media(format!("source height {height} exceeds VARectangle")))?,
    })
}

/// Runs a VA-API picture submission ensuring `end` runs whenever `begin` succeeded, including on
/// `render` error or unwind.
fn run_vpp_picture(
    begin: impl FnOnce() -> Result<(), Error>,
    render: impl FnOnce() -> Result<(), Error>,
    end: impl FnOnce() -> Result<(), Error>,
    sync: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    struct EndGuard<F: FnOnce() -> Result<(), Error>>(Option<F>);
    impl<F: FnOnce() -> Result<(), Error>> Drop for EndGuard<F> {
        fn drop(&mut self) {
            if let Some(end) = self.0.take() {
                let _ = end();
            }
        }
    }
    begin()?;
    let mut guard = EndGuard(Some(end));
    let render_res = render();
    let end_res = guard.0.take().map(|f| f()).unwrap_or(Ok(()));
    render_res?;
    end_res?;
    sync()
}

fn va_display(device: &GpuDevice) -> Option<*mut c_void> {
    let va = device.va()?;
    // SAFETY: `va` is a live VA-API `AVHWDeviceContext` kept alive by `device`.
    unsafe {
        let dev = (*va.0).data as *mut ff::AVHWDeviceContext;
        let display = (*((*dev).hwctx as *mut ff::AVVAAPIDeviceContext)).display;
        (!display.is_null()).then_some(display)
    }
}

fn va_error(status: i32) -> String {
    // SAFETY: `vaErrorStr` returns a static NUL-terminated string for every status code.
    unsafe {
        let ptr = vaErrorStr(status);
        if ptr.is_null() {
            format!("VA status {status:#x}")
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

fn va_check(status: i32, what: &str) -> Result<(), Error> {
    if status == VA_STATUS_SUCCESS {
        Ok(())
    } else {
        Err(Error::Media(format!("{what}: {} ({status:#x})", va_error(status))))
    }
}

fn has_video_proc_entrypoint(display: *mut c_void) -> bool {
    // SAFETY: `display` is valid and each buffer is sized from libva's reported maximum.
    unsafe {
        let max_profiles = vaMaxNumProfiles(display);
        if max_profiles <= 0 {
            return false;
        }
        let mut profiles = vec![0i32; max_profiles as usize];
        let mut count = 0i32;
        if vaQueryConfigProfiles(display, profiles.as_mut_ptr(), &mut count) != VA_STATUS_SUCCESS {
            return false;
        }
        let count = count.clamp(0, profiles.len() as i32) as usize;
        if !profiles[..count].contains(&VA_PROFILE_NONE) {
            return false;
        }
        let max_entrypoints = vaMaxNumEntrypoints(display);
        if max_entrypoints <= 0 {
            return false;
        }
        let mut entrypoints = vec![0i32; max_entrypoints as usize];
        let mut ep_count = 0i32;
        if vaQueryConfigEntrypoints(display, VA_PROFILE_NONE, entrypoints.as_mut_ptr(), &mut ep_count)
            != VA_STATUS_SUCCESS
        {
            return false;
        }
        let ep_count = ep_count.clamp(0, entrypoints.len() as i32) as usize;
        entrypoints[..ep_count].contains(&VA_ENTRYPOINT_VIDEO_PROC)
    }
}

fn query_vpp_pixel_formats(display: *mut c_void, config: u32) -> Vec<u32> {
    // SAFETY: two-call libva query pattern; only filled entries are inspected.
    unsafe {
        let mut count = 0u32;
        let _ = vaQuerySurfaceAttributes(display, config, ptr::null_mut(), &mut count);
        if count == 0 {
            return Vec::new();
        }
        let mut attribs = vec![VaSurfaceAttrib::default(); count as usize];
        if vaQuerySurfaceAttributes(display, config, attribs.as_mut_ptr(), &mut count) != VA_STATUS_SUCCESS {
            return Vec::new();
        }
        let filled = (count as usize).min(attribs.len());
        attribs[..filled]
            .iter()
            .filter(|a| a.kind == VA_SURFACE_ATTRIB_PIXEL_FORMAT && a.value.kind == VA_GENERIC_VALUE_TYPE_INTEGER)
            .map(|a| a.value.value.i as u32)
            .collect()
    }
}

fn create_rgb_surface(
    display: *mut c_void,
    width: u32,
    height: u32,
    format: VaRgbFormat,
    modifiers: &[u64],
) -> Result<u32, Error> {
    let mut pixel_attrib = VaSurfaceAttrib {
        kind: VA_SURFACE_ATTRIB_PIXEL_FORMAT,
        flags: VA_SURFACE_ATTRIB_SETTABLE,
        value: VaGenericValue {
            kind: VA_GENERIC_VALUE_TYPE_INTEGER,
            value: VaValue { i: format.va_fourcc() as i32 },
        },
    };
    let mut surface_id = VA_INVALID_ID;
    let status = if modifiers.is_empty() {
        // SAFETY: `pixel_attrib` stays alive across the call; libva writes `surface_id`.
        unsafe {
            vaCreateSurfaces(display, VA_RT_FORMAT_RGB32, width, height, &mut surface_id, 1, &mut pixel_attrib, 1)
        }
    } else {
        let mut mods = modifiers.to_vec();
        let mut mod_list = VaDrmFormatModifierList {
            num_modifiers: mods.len() as u32,
            modifiers: mods.as_mut_ptr(),
        };
        let mut attribs = [
            pixel_attrib,
            VaSurfaceAttrib {
                kind: VA_SURFACE_ATTRIB_DRM_FORMAT_MODIFIERS,
                flags: VA_SURFACE_ATTRIB_SETTABLE,
                value: VaGenericValue {
                    kind: VA_GENERIC_VALUE_TYPE_POINTER,
                    value: VaValue { p: (&raw mut mod_list).cast() },
                },
            },
        ];
        // SAFETY: `attribs`, `mod_list`, and `mods` all remain live for the duration of the call.
        unsafe {
            vaCreateSurfaces(
                display,
                VA_RT_FORMAT_RGB32,
                width,
                height,
                &mut surface_id,
                1,
                attribs.as_mut_ptr(),
                attribs.len() as u32,
            )
        }
    };
    va_check(status, "vaCreateSurfaces (VPP RGB)")?;
    if surface_id == VA_INVALID_ID {
        return Err(Error::Media("vaCreateSurfaces returned VA_INVALID_ID".into()));
    }
    Ok(surface_id)
}

impl GpuDevice {
    /// Returns true when this device is a VA-API display supporting `VAProfileNone` +
    /// `VAEntrypointVideoProc` with both `NV12` and `format` reported by `vaQuerySurfaceAttributes`.
    pub fn supports_va_vpp_rgb(&self, format: VaRgbFormat) -> bool {
        let Some(display) = va_display(self) else {
            return false;
        };
        if !has_video_proc_entrypoint(display) {
            return false;
        }
        let mut config = VA_INVALID_ID;
        // SAFETY: creates and destroys a temporary VPP config on the live VA display.
        unsafe {
            if vaCreateConfig(display, VA_PROFILE_NONE, VA_ENTRYPOINT_VIDEO_PROC, ptr::null_mut(), 0, &mut config)
                != VA_STATUS_SUCCESS
            {
                return false;
            }
            let formats = query_vpp_pixel_formats(display, config);
            let _ = vaDestroyConfig(display, config);
            formats.contains(&VA_FOURCC_NV12) && formats.contains(&format.va_fourcc())
        }
    }
}

/// VA-API VPP context converting decoded NV12 surfaces into exportable BGRX (`XR24`) or BGRA
/// (`AR24`) surfaces on the GPU.
pub struct VaVppRgb {
    device: GpuDevice,
    config: u32,
    context: u32,
    format: VaRgbFormat,
}

// SAFETY: owned by the Wayland video thread; `GpuDevice` keeps the `VADisplay` alive and thread-safe.
unsafe impl Send for VaVppRgb {}

impl VaVppRgb {
    /// Creates a VA-API VPP config and context targeting `format` on `device`.
    pub fn new(device: &GpuDevice, format: VaRgbFormat) -> Result<Self, Error> {
        let display = va_display(device).ok_or_else(|| Error::Media("device is not a VA-API display".into()))?;
        if !device.supports_va_vpp_rgb(format) {
            return Err(Error::Media(format!("VA-API driver does not support VPP NV12 -> {format:?}")));
        }
        let mut config = VA_INVALID_ID;
        // SAFETY: `display` is live; on failure nothing is retained, on success `Drop` destroys both.
        unsafe {
            va_check(
                vaCreateConfig(display, VA_PROFILE_NONE, VA_ENTRYPOINT_VIDEO_PROC, ptr::null_mut(), 0, &mut config),
                "vaCreateConfig (VPP)",
            )?;
            let mut context = VA_INVALID_ID;
            let status = vaCreateContext(display, config, 0, 0, 0, ptr::null_mut(), 0, &mut context);
            if status != VA_STATUS_SUCCESS {
                let _ = vaDestroyConfig(display, config);
                return Err(Error::Media(format!("vaCreateContext (VPP): {} ({status:#x})", va_error(status))));
            }
            Ok(Self { device: device.clone(), config, context, format })
        }
    }

    pub fn format(&self) -> VaRgbFormat {
        self.format
    }

    /// Allocates a single RGB target surface of `width` x `height`, honoring compositor-advertised
    /// DRM format `modifiers` (dropping `DRM_FORMAT_MOD_INVALID`) when accepted by the driver.
    pub fn alloc_surface(&self, width: u32, height: u32, modifiers: &[u64]) -> Result<VaRgbSurface, Error> {
        if width == 0 || height == 0 {
            return Err(Error::Media(format!("invalid VPP surface size {width}x{height}")));
        }
        let display = va_display(&self.device).ok_or_else(|| Error::Media("VA-API display unavailable".into()))?;
        let filtered: Vec<u64> = modifiers.iter().copied().filter(|&m| m != DRM_FORMAT_MOD_INVALID).collect();
        let surface_id = if filtered.is_empty() {
            create_rgb_surface(display, width, height, self.format, &[])?
        } else {
            match create_rgb_surface(display, width, height, self.format, &filtered) {
                Ok(id) => id,
                Err(first_err) => {
                    if filtered.contains(&DRM_FORMAT_MOD_LINEAR) && filtered.as_slice() != [DRM_FORMAT_MOD_LINEAR] {
                        tracing::debug!(?first_err, "modifier-constrained VPP surface failed; retrying LINEAR");
                        match create_rgb_surface(display, width, height, self.format, &[DRM_FORMAT_MOD_LINEAR]) {
                            Ok(id) => id,
                            Err(lin_err) => {
                                tracing::debug!(?lin_err, "LINEAR VPP surface failed; retrying driver default");
                                create_rgb_surface(display, width, height, self.format, &[])?
                            }
                        }
                    } else {
                        tracing::debug!(?first_err, "modifier-constrained VPP surface failed; retrying driver default");
                        create_rgb_surface(display, width, height, self.format, &[])?
                    }
                }
            }
        };
        Ok(VaRgbSurface {
            device: self.device.clone(),
            surface_id,
            width,
            height,
            format: self.format,
        })
    }

    /// Converts `src` (NV12 VA surface) into `dst` (RGB VA surface) and waits for completion via
    /// `vaSyncSurface` so the caller can release `src`'s lease immediately on return.
    ///
    /// Both `surface_color_standard` and `output_color_standard` are set to the same standard
    /// (BT.709 or BT.601) so Mesa performs pure YCbCr->RGB matrix and range conversion without
    /// altering transfer function or gamut. `filter_flags` carries `VA_SRC_BT709`/`VA_SRC_BT601`
    /// for drivers such as Intel iHD that inspect it.
    pub fn blit(&self, src: &Surface, dst: &VaRgbSurface, bt709: bool, full_range: bool) -> Result<(), Error> {
        let (src_w, src_h) = src.size();
        self.blit_rect(src, pylon_video_output::Rect { x: 0, y: 0, width: src_w, height: src_h }, dst, bt709, full_range)
    }

    /// Converts `src_rect` within `src` (NV12 VA surface) into `dst` (RGB VA surface), verifying
    /// `src` belongs to the same `VADisplay` before calling `vaBeginPicture` and guaranteeing
    /// `vaEndPicture` runs whenever `vaBeginPicture` succeeds.
    pub fn blit_rect(
        &self,
        src: &Surface,
        src_rect: pylon_video_output::Rect,
        dst: &VaRgbSurface,
        bt709: bool,
        full_range: bool,
    ) -> Result<(), Error> {
        let display = va_display(&self.device).ok_or_else(|| Error::Media("VA-API display unavailable".into()))?;
        check_same_va_display(display, src.va_display_ptr())?;
        let src_id = src.va_surface_id().ok_or_else(|| Error::Media("source surface is not a VA surface".into()))?;
        let src_rect = clamp_src_rect(src_rect, src.size())?;
        let dst_rect = VaRect {
            x: 0,
            y: 0,
            width: u16::try_from(dst.width).map_err(|_| Error::Media(format!("target width {} exceeds VARectangle", dst.width)))?,
            height: u16::try_from(dst.height).map_err(|_| Error::Media(format!("target height {} exceeds VARectangle", dst.height)))?,
        };
        let (color_std, src_flag) = if bt709 {
            (VA_PROC_COLOR_STANDARD_BT709, VA_SRC_BT709)
        } else {
            (VA_PROC_COLOR_STANDARD_BT601, VA_SRC_BT601)
        };
        let input_range = if full_range { VA_SOURCE_RANGE_FULL } else { VA_SOURCE_RANGE_REDUCED };
        let mut params = VaProcPipelineParameterBuffer {
            surface: src_id,
            surface_region: &raw const src_rect,
            surface_color_standard: color_std,
            output_region: &raw const dst_rect,
            output_background_color: 0xff00_0000,
            output_color_standard: color_std,
            filter_flags: src_flag,
            input_color_properties: VaProcColorProperties { color_range: input_range, ..Default::default() },
            output_color_properties: VaProcColorProperties { color_range: VA_SOURCE_RANGE_FULL, ..Default::default() },
            ..Default::default()
        };

        // SAFETY: `params`, `src_rect`, and `dst_rect` outlive `vaCreateBuffer`; the created
        // parameter buffer is always destroyed before returning.
        unsafe {
            let mut buf_id = VA_INVALID_ID;
            va_check(
                vaCreateBuffer(
                    display,
                    self.context,
                    VA_PROC_PIPELINE_PARAMETER_BUFFER_TYPE,
                    size_of::<VaProcPipelineParameterBuffer>() as u32,
                    1,
                    (&raw mut params).cast(),
                    &mut buf_id,
                ),
                "vaCreateBuffer (VPP)",
            )?;
            let result = run_vpp_picture(
                || va_check(vaBeginPicture(display, self.context, dst.surface_id), "vaBeginPicture (VPP)"),
                || va_check(vaRenderPicture(display, self.context, &mut buf_id, 1), "vaRenderPicture (VPP)"),
                || va_check(vaEndPicture(display, self.context), "vaEndPicture (VPP)"),
                || va_check(vaSyncSurface(display, dst.surface_id), "vaSyncSurface (VPP)"),
            );
            let _ = vaDestroyBuffer(display, buf_id);
            result
        }
    }
}

impl Drop for VaVppRgb {
    fn drop(&mut self) {
        if let Some(display) = va_display(&self.device) {
            // SAFETY: `self.context` and `self.config` are owned solely by this struct.
            unsafe {
                let _ = vaDestroyContext(display, self.context);
                let _ = vaDestroyConfig(display, self.config);
            }
        }
    }
}

/// Owned VA-API RGB target surface (`BGRX` / `BGRA`) that can be exported once as a DMA-BUF and
/// reused across repeated VPP blits.
pub struct VaRgbSurface {
    device: GpuDevice,
    surface_id: u32,
    width: u32,
    height: u32,
    format: VaRgbFormat,
}

// SAFETY: holds a ref-counted `GpuDevice` and an owned `VASurfaceID` destroyed on drop.
unsafe impl Send for VaRgbSurface {}
unsafe impl Sync for VaRgbSurface {}

impl VaRgbSurface {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn format(&self) -> VaRgbFormat {
        self.format
    }

    /// Exports this surface as a single-layer (1..=4 plane) DRM PRIME 2 DMA-BUF handle, preferring
    /// `VA_EXPORT_SURFACE_COMPOSED_LAYERS` and preserving exact `objects` indices.
    pub fn export(&self) -> Result<SurfaceHandle, Error> {
        let display = va_display(&self.device).ok_or_else(|| Error::Media("VA-API display unavailable".into()))?;
        let mut desc = VaDrmPrimeSurfaceDescriptor::default();
        // SAFETY: libva writes `desc` and transfers ownership of every returned fd to us.
        let mut status = unsafe {
            vaExportSurfaceHandle(
                display,
                self.surface_id,
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS,
                (&raw mut desc).cast(),
            )
        };
        if status != VA_STATUS_SUCCESS {
            desc = VaDrmPrimeSurfaceDescriptor::default();
            // SAFETY: fallback to separate layers for drivers that do not support composed export.
            status = unsafe {
                vaExportSurfaceHandle(
                    display,
                    self.surface_id,
                    VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                    VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
                    (&raw mut desc).cast(),
                )
            };
        }
        va_check(status, "vaExportSurfaceHandle (VPP RGB)")?;
        // Take ownership of every returned object fd immediately at its exact slot so error paths
        // never leak fds and `object_index` references never shift.
        let num_objects = (desc.num_objects as usize).min(desc.objects.len());
        let objects: Vec<Option<OwnedFd>> = desc.objects[..num_objects]
            .iter()
            // SAFETY: libva transferred ownership of each non-negative fd to us.
            .map(|o| (o.fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(o.fd) }))
            .collect();
        let (fourcc, modifier, plane_layouts) = parse_prime_layout(&desc)?;
        let mut planes = Vec::with_capacity(plane_layouts.len());
        for layout in plane_layouts {
            let obj_fd = objects
                .get(layout.object_index)
                .and_then(Option::as_ref)
                .ok_or_else(|| Error::Media("VPP RGB plane names missing DMA-BUF object".into()))?;
            let fd = obj_fd.try_clone().map_err(|e| Error::io("duplicate VPP RGB DMA-BUF", e))?;
            planes.push(DmaBufPlaneHandle { fd, offset: layout.offset, stride: layout.stride, size: layout.size });
        }
        Ok(SurfaceHandle::DmaBuf { fourcc, modifier, planes })
    }
}

impl Drop for VaRgbSurface {
    fn drop(&mut self) {
        if let Some(display) = va_display(&self.device) {
            let mut id = self.surface_id;
            // SAFETY: `id` is owned solely by this struct.
            unsafe {
                let _ = vaDestroySurfaces(display, &mut id, 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::decode::{Nv12Picture, SurfaceLayout, UploadPool};

    fn dummy_desc() -> VaDrmPrimeSurfaceDescriptor {
        VaDrmPrimeSurfaceDescriptor {
            fourcc: VA_FOURCC_BGRX,
            width: 64,
            height: 64,
            num_objects: 3,
            objects: [
                VaDrmPrimeObject { fd: -1, size: 0, drm_format_modifier: 0 },
                VaDrmPrimeObject { fd: 11, size: 65536, drm_format_modifier: 0x0200_0000_0000_1234 },
                VaDrmPrimeObject { fd: 12, size: 4096, drm_format_modifier: 0x0200_0000_0000_1234 },
                VaDrmPrimeObject::default(),
            ],
            num_layers: 1,
            layers: [
                VaDrmPrimeLayer {
                    drm_format: DRM_FORMAT_XRGB8888,
                    num_planes: 3,
                    object_index: [1, 2, 1, 0],
                    offset: [0, 0, 32768, 0],
                    pitch: [256, 64, 128, 0],
                },
                VaDrmPrimeLayer::default(),
                VaDrmPrimeLayer::default(),
                VaDrmPrimeLayer::default(),
            ],
        }
    }

    #[test]
    fn parse_prime_layout_preserves_object_indices_for_multi_plane_composed_descriptor() {
        let desc = dummy_desc();
        let (fourcc, modifier, planes) = parse_prime_layout(&desc).expect("3-plane composed descriptor");
        assert_eq!(fourcc, DRM_FORMAT_XRGB8888);
        assert_eq!(modifier, 0x0200_0000_0000_1234);
        assert_eq!(
            planes,
            vec![
                PrimePlaneLayout { object_index: 1, offset: 0, stride: 256, size: 65536 },
                PrimePlaneLayout { object_index: 2, offset: 0, stride: 64, size: 4096 },
                PrimePlaneLayout { object_index: 1, offset: 32768, stride: 128, size: 32768 },
            ]
        );
    }

    #[test]
    fn parse_prime_layout_rejects_invalid_descriptors() {
        let mut neg_fd = dummy_desc();
        neg_fd.layers[0].object_index[1] = 0; // points at fd == -1
        assert!(parse_prime_layout(&neg_fd).is_err());

        let mut oob = dummy_desc();
        oob.layers[0].object_index[0] = 3; // num_objects == 3
        assert!(parse_prime_layout(&oob).is_err());

        let mut zero_planes = dummy_desc();
        zero_planes.layers[0].num_planes = 0;
        assert!(parse_prime_layout(&zero_planes).is_err());

        let mut too_many_planes = dummy_desc();
        too_many_planes.layers[0].num_planes = 5;
        assert!(parse_prime_layout(&too_many_planes).is_err());

        let mut zero_layers = dummy_desc();
        zero_layers.num_layers = 0;
        assert!(parse_prime_layout(&zero_layers).is_err());
    }

    #[test]
    fn check_same_va_display_rejects_mismatch_or_missing_display() {
        let a = 0x1000usize as *mut c_void;
        let b = 0x2000usize as *mut c_void;
        assert!(check_same_va_display(a, Some(a)).is_ok());
        assert!(check_same_va_display(a, Some(b)).is_err());
        assert!(check_same_va_display(a, None).is_err());
    }

    #[test]
    fn clamp_src_rect_clamps_bounds_and_rejects_empty() {
        let r = clamp_src_rect(pylon_video_output::Rect { x: 10, y: 20, width: 100, height: 80 }, (64, 64)).unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (10, 20, 54, 44));
        assert!(clamp_src_rect(pylon_video_output::Rect { x: 0, y: 0, width: 0, height: 10 }, (64, 64)).is_err());
        assert!(clamp_src_rect(pylon_video_output::Rect { x: 0, y: 0, width: 10, height: 0 }, (64, 64)).is_err());
        assert!(clamp_src_rect(pylon_video_output::Rect { x: 64, y: 0, width: 10, height: 10 }, (64, 64)).is_err());
        assert!(clamp_src_rect(pylon_video_output::Rect { x: 0, y: 64, width: 10, height: 10 }, (64, 64)).is_err());
    }

    #[test]
    fn run_vpp_picture_always_ends_after_begin_and_never_before() {
        use std::cell::Cell;
        // begin fails -> end and sync must not run
        let ended = Cell::new(false);
        let synced = Cell::new(false);
        let res = run_vpp_picture(
            || Err(Error::Media("begin failed".into())),
            || Ok(()),
            || {
                ended.set(true);
                Ok(())
            },
            || {
                synced.set(true);
                Ok(())
            },
        );
        assert!(res.is_err());
        assert!(!ended.get());
        assert!(!synced.get());

        // render fails -> end MUST run, sync must not run, render error preserved
        let ended = Cell::new(false);
        let synced = Cell::new(false);
        let res = run_vpp_picture(
            || Ok(()),
            || Err(Error::Media("render failed".into())),
            || {
                ended.set(true);
                Err(Error::Media("end failed".into()))
            },
            || {
                synced.set(true);
                Ok(())
            },
        );
        assert_eq!(res.unwrap_err().to_string(), Error::Media("render failed".into()).to_string());
        assert!(ended.get(), "vaEndPicture must run when vaRenderPicture fails after vaBeginPicture");
        assert!(!synced.get(), "vaSyncSurface must not run when render failed");

        // all succeed -> end and sync both run
        let ended = Cell::new(false);
        let synced = Cell::new(false);
        run_vpp_picture(
            || Ok(()),
            || Ok(()),
            || {
                ended.set(true);
                Ok(())
            },
            || {
                synced.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert!(ended.get());
        assert!(synced.get());
    }

    #[repr(C)]
    #[derive(Default)]
    struct VaImageFormat {
        fourcc: u32,
        byte_order: u32,
        bits_per_pixel: u32,
        depth: u32,
        red_mask: u32,
        green_mask: u32,
        blue_mask: u32,
        alpha_mask: u32,
        va_reserved: [u32; 4],
    }

    #[repr(C)]
    #[derive(Default)]
    struct VaImage {
        image_id: u32,
        format: VaImageFormat,
        buf: u32,
        width: u16,
        height: u16,
        data_size: u32,
        num_planes: u32,
        pitches: [u32; 3],
        offsets: [u32; 3],
        num_palette_entries: i32,
        entry_bytes: i32,
        component_order: [i8; 4],
        va_reserved: [u32; 4],
    }

    const _: () = {
        assert!(size_of::<VaImageFormat>() == 48);
        assert!(size_of::<VaImage>() == 120);
        assert!(offset_of!(VaImage, pitches) == 68);
        assert!(offset_of!(VaImage, offsets) == 80);
    };

    const VA_LSB_FIRST: u32 = 1;

    #[link(name = "va")]
    unsafe extern "C" {
        fn vaCreateImage(display: *mut c_void, format: *mut VaImageFormat, width: i32, height: i32, image: *mut VaImage) -> i32;
        fn vaDestroyImage(display: *mut c_void, image: u32) -> i32;
        fn vaGetImage(display: *mut c_void, surface: u32, x: i32, y: i32, width: u32, height: u32, image: u32) -> i32;
        fn vaMapBuffer(display: *mut c_void, buf_id: u32, pbuf: *mut *mut c_void) -> i32;
        fn vaUnmapBuffer(display: *mut c_void, buf_id: u32) -> i32;
    }

    fn download_bgrx(surface: &VaRgbSurface) -> Result<(Vec<u8>, u32), Error> {
        let display = va_display(&surface.device).ok_or_else(|| Error::Media("no VA display".into()))?;
        let mut fmt = VaImageFormat {
            fourcc: surface.format.va_fourcc(),
            byte_order: VA_LSB_FIRST,
            bits_per_pixel: 32,
            depth: if surface.format == VaRgbFormat::Ar24 { 32 } else { 24 },
            red_mask: 0x00ff_0000,
            green_mask: 0x0000_ff00,
            blue_mask: 0x0000_00ff,
            alpha_mask: if surface.format == VaRgbFormat::Ar24 { 0xff00_0000 } else { 0 },
            va_reserved: [0; 4],
        };
        let mut image = VaImage::default();
        // SAFETY: allocates, reads back, maps, copies, unmaps, and destroys a VAImage.
        unsafe {
            va_check(vaCreateImage(display, &mut fmt, surface.width as i32, surface.height as i32, &mut image), "vaCreateImage")?;
            let result = (|| {
                va_check(vaGetImage(display, surface.surface_id, 0, 0, surface.width, surface.height, image.image_id), "vaGetImage")?;
                let mut ptr = ptr::null_mut();
                va_check(vaMapBuffer(display, image.buf, &mut ptr), "vaMapBuffer")?;
                let mapped = std::slice::from_raw_parts(ptr.cast::<u8>(), image.data_size as usize);
                let pitch = image.pitches[0];
                let off = image.offsets[0] as usize;
                let row_bytes = surface.width as usize * 4;
                let mut out = vec![0u8; row_bytes * surface.height as usize];
                for y in 0..surface.height as usize {
                    out[y * row_bytes..(y + 1) * row_bytes]
                        .copy_from_slice(&mapped[off + y * pitch as usize..off + y * pitch as usize + row_bytes]);
                }
                va_check(vaUnmapBuffer(display, image.buf), "vaUnmapBuffer")?;
                Ok((out, surface.width * 4))
            })();
            let _ = vaDestroyImage(display, image.image_id);
            result
        }
    }

    fn expected_rgb(y: u8, u: u8, v: u8, bt709: bool, full_range: bool) -> [u8; 3] {
        let (kr, kb) = if bt709 { (0.2126_f64, 0.0722_f64) } else { (0.2990_f64, 0.1140_f64) };
        let kg = 1.0 - kr - kb;
        let (yf, uf, vf) = if full_range {
            (y as f64 / 255.0, (u as f64 - 128.0) / 255.0, (v as f64 - 128.0) / 255.0)
        } else {
            ((y as f64 - 16.0) / 219.0, (u as f64 - 128.0) / 224.0, (v as f64 - 128.0) / 224.0)
        };
        let r = yf + 2.0 * (1.0 - kr) * vf;
        let g = yf - 2.0 * kb * (1.0 - kb) / kg * uf - 2.0 * kr * (1.0 - kr) / kg * vf;
        let b = yf + 2.0 * (1.0 - kb) * uf;
        let clamp = |x: f64| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        [clamp(r), clamp(g), clamp(b)]
    }

    fn open_vpp_or_skip(test: &str, format: VaRgbFormat) -> Option<(GpuDevice, VaVppRgb)> {
        let device = match GpuDevice::open(SurfaceLayout::DriverDefault) {
            Ok(dev) => dev,
            Err(e) => {
                eprintln!("skipped: {test}: no VA display here ({e:?})");
                return None;
            }
        };
        if !device.supports_va_vpp_rgb(format) {
            eprintln!("skipped: {test}: driver lacks VPP NV12 -> {format:?}");
            return None;
        }
        match VaVppRgb::new(&device, format) {
            Ok(vpp) => Some((device, vpp)),
            Err(e) => {
                eprintln!("skipped: {test}: VaVppRgb::new failed ({e})");
                None
            }
        }
    }

    #[test]
    fn vpp_nv12_to_xr24_preserves_matrix_and_range_across_all_four_combinations_and_reuses_export() {
        let Some((device, vpp)) = open_vpp_or_skip(
            "vpp_nv12_to_xr24_preserves_matrix_and_range_across_all_four_combinations_and_reuses_export",
            VaRgbFormat::Xr24,
        ) else {
            return;
        };
        let (w, h) = (64u32, 64u32);
        let pool = UploadPool::new(&device, w, h, 2).unwrap();
        let dst = vpp.alloc_surface(w, h, &[DRM_FORMAT_MOD_LINEAR]).unwrap();
        let SurfaceHandle::DmaBuf { fourcc, modifier, planes } = dst.export().unwrap();
        assert_eq!(fourcc, DRM_FORMAT_XRGB8888);
        assert_eq!(planes.len(), 1);
        assert!(planes[0].stride >= w * 4);
        eprintln!("VPP XR24 export: fourcc={fourcc:#x} modifier={modifier:#x} stride={} size={}", planes[0].stride, planes[0].size);

        // Reuse the same exported target surface across all 4 matrix/range combinations.
        let samples: [(u8, u8, u8); 4] = [
            (235, 128, 128),
            (16, 128, 128),
            (81, 90, 240),
            (145, 54, 34),
        ];
        for (bt709, full_range) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut max_err = 0i32;
            for (y_val, u_val, v_val) in samples {
                let mut pic = Nv12Picture::new(w, h).unwrap();
                let p = pic.planes().unwrap();
                p.y.fill(y_val);
                for row in p.uv.chunks_mut(p.uv_stride) {
                    for px in row.as_chunks_mut::<2>().0 {
                        px[0] = u_val;
                        px[1] = v_val;
                    }
                }
                let src = pool.upload(&pic).unwrap().unwrap();
                vpp.blit(&src, &dst, bt709, full_range).unwrap();
                drop(src);
                let (rgb_bytes, stride) = download_bgrx(&dst).unwrap();
                let px = &rgb_bytes[(h as usize / 2) * stride as usize + (w as usize / 2) * 4..];
                let got = [px[2], px[1], px[0]];
                let exp = expected_rgb(y_val, u_val, v_val, bt709, full_range);
                let err = (0..3).map(|i| (got[i] as i32 - exp[i] as i32).abs()).max().unwrap();
                max_err = max_err.max(err);
                eprintln!(
                    "vpp bt709={bt709} full={full_range} yuv=({y_val},{u_val},{v_val}) got={got:?} exp={exp:?} err={err}"
                );
            }
            assert!(max_err <= 1, "bt709={bt709} full={full_range} max_err={max_err}");
        }
        // Re-exporting the same surface still yields XR24 with the same modifier and stride.
        let SurfaceHandle::DmaBuf { fourcc: f2, modifier: m2, planes: p2 } = dst.export().unwrap();
        assert_eq!((f2, m2, p2.len(), p2[0].stride), (fourcc, modifier, 1, planes[0].stride));
    }

    #[test]
    fn vpp_nv12_to_ar24_allocates_and_exports_single_plane_dmabuf() {
        let Some((device, vpp)) = open_vpp_or_skip(
            "vpp_nv12_to_ar24_allocates_and_exports_single_plane_dmabuf",
            VaRgbFormat::Ar24,
        ) else {
            return;
        };
        let dst = vpp.alloc_surface(64, 64, &[DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR]).unwrap();
        let SurfaceHandle::DmaBuf { fourcc, planes, .. } = dst.export().unwrap();
        assert_eq!(fourcc, DRM_FORMAT_ARGB8888);
        assert_eq!(planes.len(), 1);
        let pool = UploadPool::new(&device, 64, 64, 1).unwrap();
        let src = pool.upload(&Nv12Picture::new(64, 64).unwrap()).unwrap().unwrap();
        vpp.blit(&src, &dst, true, false).unwrap();
    }
}
