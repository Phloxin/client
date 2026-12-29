// The VA-API and DRM half of the raw FFmpeg calls of the encoder, the pattern producer and the
// surfaces pictures are handed out in: the render node, surfaces exported as DMA-BUFs, frames
// contexts in the layout asked for, the driver's size limits and the profiles it decodes, DRM
// descriptors. The encoder's limits and the decoder's profiles call libva itself, so `encode` and
// `decode` both link it.

#[cfg(any(feature = "encode", feature = "decode"))]
use std::ffi::{c_char, c_void};
#[cfg(feature = "encode")]
use std::{
    os::fd::{FromRawFd, OwnedFd},
    ptr,
};
use std::ffi::CStr;

use ffmpeg_sys_next as ff;

use crate::{
    Error,
    video::ffi::{Buffer, Frame, check},
};
#[cfg(feature = "encode")]
use crate::{VideoCodec, video::sizing::EncodeLimits};

/// The render node both VA displays and the DRM device are opened on. Fixed to the first
/// render node for now, a choice among several GPUs comes later.
pub(crate) const RENDER_NODE: &CStr = c"/dev/dri/renderD128";

/// DRM fourcc `NV12`.
#[cfg(feature = "decode")]
pub(crate) const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");

/// One plane of an exported surface: its own duplicate of the buffer's descriptor, where the
/// plane starts in it, its line pitch, and the bytes from its start to the next plane of the same
/// buffer (or to the buffer's end).
#[cfg(feature = "decode")]
#[derive(Debug)]
pub(crate) struct ExportedPlane {
    pub(crate) fd: std::os::fd::OwnedFd,
    pub(crate) offset: u32,
    pub(crate) pitch: u32,
    pub(crate) size: u32,
}

/// Waits for the GPU to finish pending work on a VA surface without re-exporting its DMA-BUF.
#[cfg(feature = "decode")]
pub(crate) fn sync_surface(frame: &Frame) -> Result<(), Error> {
    // SAFETY: `frame` owns a reference to `hw_frames_ctx`, whose `device_ctx` keeps the VA display
    // alive for the duration of this call.
    unsafe {
        let frames_ref = (*frame.0).hw_frames_ctx;
        if frames_ref.is_null() {
            return Err(Error::Media("VA frame has no hw_frames_ctx".into()));
        }
        let frames = (*frames_ref).data as *const ff::AVHWFramesContext;
        if frames.is_null() || (*frames).device_ctx.is_null() {
            return Err(Error::Media("VA frames context has no device_ctx".into()));
        }
        let hwctx = (*(*frames).device_ctx).hwctx as *const ff::AVVAAPIDeviceContext;
        if hwctx.is_null() || (*hwctx).display.is_null() {
            return Err(Error::Media("VA device context has no display".into()));
        }
        let surface_id = (*frame.0).data[3] as usize as u32;
        let status = vaSyncSurface((*hwctx).display, surface_id);
        if status != 0 {
            return Err(Error::Media(format!("vaSyncSurface failed ({status})")));
        }
        Ok(())
    }
}

/// Exports an NV12 VA surface as its DMA-BUF planes, the luma and then the interleaved chroma,
/// each with a duplicated file descriptor, and the buffers' format modifier. FFmpeg exports with
/// separate layers, so an NV12 surface comes as two layers of one plane each (R8 and GR88); a
/// driver that composes them gives one NV12 layer of two planes. Both are taken.
#[cfg(feature = "decode")]
pub(crate) fn export_nv12_planes(surface: &Frame) -> Result<(u64, Vec<ExportedPlane>), Error> {
    use std::os::fd::BorrowedFd;
    // SAFETY: the mapped frame is owned by a guard and its descriptor belongs to it; every file
    // descriptor taken out is a duplicate.
    unsafe {
        let exported = Frame::alloc()?;
        (*exported.0).format = ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
        check(ff::av_hwframe_map(exported.0, surface.0, ff::AV_HWFRAME_MAP_READ as i32), "export the surface")?;
        let descriptor = &*((*exported.0).data[0] as *const ff::AVDRMFrameDescriptor);
        let objects = &descriptor.objects[..descriptor.nb_objects as usize];
        let layers = &descriptor.layers[..descriptor.nb_layers as usize];
        let planes: Vec<&ff::AVDRMPlaneDescriptor> =
            layers.iter().flat_map(|layer| layer.planes[..layer.nb_planes as usize].iter()).collect();
        if planes.len() != 2 {
            return Err(Error::Media(format!("an NV12 surface exported as {} layers with {} planes", layers.len(), planes.len())));
        }
        let modifier = objects.first().map(|o| o.format_modifier).unwrap_or(0);
        if objects.iter().any(|o| o.format_modifier != modifier) {
            return Err(Error::Media("the planes' buffers have different modifiers".into()));
        }
        let mut out = Vec::with_capacity(2);
        for plane in &planes {
            let object = objects
                .get(plane.object_index as usize)
                .ok_or_else(|| Error::Media("a plane names a buffer the export does not have".into()))?;
            // The plane ends where the next plane of the same buffer starts, else at its end.
            let end = planes
                .iter()
                .filter(|other| other.object_index == plane.object_index && other.offset > plane.offset)
                .map(|other| other.offset as usize)
                .min()
                .unwrap_or(object.size);
            let fd = BorrowedFd::borrow_raw(object.fd).try_clone_to_owned().map_err(|e| Error::io("duplicate DMA-BUF", e))?;
            out.push(ExportedPlane {
                fd,
                offset: plane.offset as u32,
                pitch: plane.pitch as u32,
                size: end.saturating_sub(plane.offset as usize) as u32,
            });
        }
        Ok((modifier, out))
    }
}

// libva's surface attributes (va.h and va_drmcommon.h, libva 2.24): FFmpeg's bindings leave them
// opaque.
#[cfg(feature = "decode")]
#[repr(C)]
#[derive(Clone, Copy)]
union VaValue {
    i: i32,
    p: *mut std::ffi::c_void,
}
#[cfg(feature = "decode")]
#[repr(C)]
#[derive(Clone, Copy)]
struct VaGenericValue {
    kind: i32,
    value: VaValue,
}
#[cfg(feature = "decode")]
#[repr(C)]
#[derive(Clone, Copy)]
struct VaSurfaceAttrib {
    kind: i32,
    flags: u32,
    value: VaGenericValue,
}
#[cfg(feature = "decode")]
#[repr(C)]
struct VaDrmFormatModifierList {
    count: u32,
    modifiers: *mut u64,
}
#[cfg(feature = "decode")]
const VA_SURFACE_ATTRIB_DRM_FORMAT_MODIFIERS: i32 = 9;
#[cfg(feature = "decode")]
const VA_SURFACE_ATTRIB_SETTABLE: u32 = 2;
#[cfg(feature = "decode")]
const VA_GENERIC_VALUE_TYPE_POINTER: i32 = 3;

/// A modifier list handed to the driver and the attribute that points at it, in one allocation
/// so that the pointers into it stay where they are. The attribute comes first: a frames context's
/// pointer to it is the pointer to the request.
#[cfg(feature = "decode")]
#[repr(C)]
struct ModifierRequest {
    attribute: [VaSurfaceAttrib; 1],
    list: VaDrmFormatModifierList,
    modifiers: Box<[u64]>,
}

/// Frees a `ModifierRequest` with the frames context it belongs to.
#[cfg(feature = "decode")]
unsafe extern "C" fn free_modifier_request(frames: *mut ff::AVHWFramesContext) {
    // SAFETY: FFmpeg calls this with the context's VA-API part still there, whose attributes are
    // the start of the request `ask_modifiers` gave it, freed once here.
    unsafe {
        let hw = (*frames).hwctx as *mut ff::AVVAAPIFramesContext;
        let request = std::mem::replace(&mut (*hw).attributes, std::ptr::null_mut());
        if !request.is_null() {
            drop(Box::from_raw(request as *mut ModifierRequest));
        }
    }
}

/// Asks the driver for every surface of `frames` (a VA-API frames context not initialised yet) in
/// one of `modifiers` (DRM format modifiers; 0 is LINEAR). FFmpeg copies the attribute but not the
/// list it points at, and reads it at every surface it makes, as long as anything (a pool, a
/// decoder) can still make one from the context: so the list is the context's own, freed with its
/// last reference. The context's `user_opaque` is left to the caller, who may number it there.
///
/// # Safety
/// `frames` is a VA-API frames context, not initialised, whose attributes and `free` are unset, and
/// whose attributes nothing sets later.
#[cfg(feature = "decode")]
pub(crate) unsafe fn ask_modifiers(frames: *mut ff::AVHWFramesContext, modifiers: &[u64]) {
    let mut request = Box::new(ModifierRequest {
        attribute: [VaSurfaceAttrib {
            kind: VA_SURFACE_ATTRIB_DRM_FORMAT_MODIFIERS,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VaGenericValue { kind: VA_GENERIC_VALUE_TYPE_POINTER, value: VaValue { p: std::ptr::null_mut() } },
        }],
        list: VaDrmFormatModifierList { count: modifiers.len() as u32, modifiers: std::ptr::null_mut() },
        modifiers: modifiers.into(),
    });
    request.list.modifiers = request.modifiers.as_mut_ptr();
    request.attribute[0].value.value.p = (&mut request.list as *mut VaDrmFormatModifierList).cast();
    // SAFETY: as the caller promises; the request lives in its own allocation until the context's
    // free callback takes it back.
    unsafe {
        let hw = (*frames).hwctx as *mut ff::AVVAAPIFramesContext;
        (*hw).attributes = Box::into_raw(request).cast();
        (*hw).nb_attributes = 1;
        (*frames).free = Some(free_modifier_request);
    }
}

/// A VA-API frames context of NV12 surfaces of `width` by `height` on the device `va`, in one of
/// `modifiers` when any is given, else as the driver chooses. Its surfaces are made as they are
/// first asked for and kept for reuse until the context goes: a fixed pool (an initial pool size
/// above 0) would have FFmpeg make every one of them at once.
#[cfg(feature = "decode")]
pub(crate) fn nv12_frames(va: &Buffer, width: u32, height: u32, modifiers: &[u64]) -> Result<Buffer, Error> {
    // SAFETY: the new context is filled in before init; on failure its buffer frees it, the
    // modifier request with it.
    unsafe {
        let frames = ff::av_hwframe_ctx_alloc(va.0);
        if frames.is_null() {
            return Err(Error::Media("av_hwframe_ctx_alloc failed".into()));
        }
        let frames = Buffer(frames);
        let context = (*frames.0).data as *mut ff::AVHWFramesContext;
        (*context).format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
        (*context).sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        (*context).width = width as i32;
        (*context).height = height as i32;
        (*context).initial_pool_size = 0;
        if !modifiers.is_empty() {
            ask_modifiers(context, modifiers);
        }
        check(ff::av_hwframe_ctx_init(frames.0), "frames context")?;
        Ok(frames)
    }
}

/// Exports a VA surface as a DMA-BUF frame with duplicated file descriptors, so the frame
/// outlives the surface going back to its pool.
#[cfg(feature = "encode")]
pub(crate) fn export_surface(surface: &Frame, width: u32, height: u32, capture_time: std::time::Instant) -> Result<super::DmaBufFrame, Error> {
    use std::os::fd::BorrowedFd;
    // SAFETY: the mapped frame is owned by a guard, the descriptor belongs to it.
    unsafe {
        let exported = Frame::alloc()?;
        (*exported.0).format = ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
        check(ff::av_hwframe_map(exported.0, surface.0, ff::AV_HWFRAME_MAP_READ as i32), "export the surface")?;
        let descriptor = &*((*exported.0).data[0] as *const ff::AVDRMFrameDescriptor);
        if descriptor.nb_layers != 1 {
            return Err(Error::Media(format!("exported surface has {} layers", descriptor.nb_layers)));
        }
        let mut objects = Vec::new();
        for object in &descriptor.objects[..descriptor.nb_objects as usize] {
            let fd = BorrowedFd::borrow_raw(object.fd)
                .try_clone_to_owned()
                .map_err(|e| Error::io("duplicate DMA-BUF", e))?;
            objects.push(super::DmaBufObject { fd, size: object.size, modifier: object.format_modifier });
        }
        let layer = &descriptor.layers[0];
        let planes = layer.planes[..layer.nb_planes as usize]
            .iter()
            .map(|p| super::DmaBufPlane { object: p.object_index as usize, offset: p.offset as usize, pitch: p.pitch as usize })
            .collect();
        Ok(super::DmaBufFrame {
            width,
            height,
            fourcc: layer.format,
            objects,
            planes,
            crop: None,
            capture_time,
        })
    }
}

// The few libva calls the size limits and the decode profiles need. The values are from va.h
// (libva 2.24).
pub(crate) const VA_PROFILE_H264_CONSTRAINED_BASELINE: i32 = 13;
pub(crate) const VA_PROFILE_H264_HIGH: i32 = 7;
#[cfg(feature = "decode")]
pub(crate) const VA_PROFILE_VP9_PROFILE0: i32 = 19;
pub(crate) const VA_PROFILE_AV1_PROFILE0: i32 = 32;
#[cfg(feature = "decode")]
const VA_ENTRYPOINT_VLD: i32 = 1;
#[cfg(feature = "encode")]
const VA_ENTRYPOINT_ENC_SLICE: i32 = 6;
#[cfg(feature = "encode")]
const VA_ENTRYPOINT_ENC_SLICE_LP: i32 = 8;
#[cfg(feature = "encode")]
const VA_CONFIG_ATTRIB_RT_FORMAT: i32 = 0;
#[cfg(feature = "encode")]
const VA_CONFIG_ATTRIB_RATE_CONTROL: i32 = 5;
#[cfg(feature = "encode")]
const VA_RC_CBR: u32 = 0x0000_0002;
#[cfg(feature = "encode")]
const VA_CONFIG_ATTRIB_MAX_PICTURE_WIDTH: i32 = 18;

#[cfg(feature = "encode")]
pub(crate) fn supports_cbr_rate_control(rc_value: u32) -> bool {
    rc_value != VA_ATTRIB_NOT_SUPPORTED && (rc_value & VA_RC_CBR) != 0
}
#[cfg(feature = "encode")]
const VA_CONFIG_ATTRIB_MAX_PICTURE_HEIGHT: i32 = 19;
#[cfg(feature = "encode")]
const VA_RT_FORMAT_YUV420: u32 = 1;
#[cfg(feature = "encode")]
const VA_ATTRIB_NOT_SUPPORTED: u32 = 0x8000_0000;

#[cfg(any(feature = "encode", feature = "decode"))]
#[repr(C)]
pub(crate) struct VaConfigAttrib {
    pub(crate) kind: i32,
    pub(crate) value: u32,
}

#[cfg(any(feature = "encode", feature = "decode"))]
#[link(name = "va")]
unsafe extern "C" {
    fn vaQueryVendorString(display: *mut c_void) -> *const c_char;
    pub(crate) fn vaCreateConfig(
        display: *mut c_void,
        profile: i32,
        entrypoint: i32,
        list: *mut VaConfigAttrib,
        count: i32,
        config: *mut u32,
    ) -> i32;
    pub(crate) fn vaDestroyConfig(display: *mut c_void, config: u32) -> i32;
}

#[cfg(feature = "encode")]
#[link(name = "va")]
unsafe extern "C" {
    fn vaGetConfigAttributes(display: *mut c_void, profile: i32, entrypoint: i32, list: *mut VaConfigAttrib, count: i32) -> i32;
}

#[cfg(feature = "decode")]
#[link(name = "va")]
unsafe extern "C" {
    pub(crate) fn vaMaxNumProfiles(display: *mut std::ffi::c_void) -> i32;
    pub(crate) fn vaQueryConfigProfiles(display: *mut std::ffi::c_void, profiles: *mut i32, count: *mut i32) -> i32;
    pub(crate) fn vaMaxNumEntrypoints(display: *mut std::ffi::c_void) -> i32;
    pub(crate) fn vaQueryConfigEntrypoints(display: *mut std::ffi::c_void, profile: i32, entrypoints: *mut i32, count: *mut i32) -> i32;
    fn vaSyncSurface(display: *mut std::ffi::c_void, render_target: u32) -> i32;
}

/// The VA profiles the driver of the VA display of `va` decodes (a VLD entrypoint), as va.h numbers
/// them; empty when it cannot be asked. Opens no decoder and makes no config: FFmpeg's VA-API
/// decoders ask for the stream's exact profile with the VLD entrypoint, and the driver's profile
/// list alone also holds profiles it only encodes.
#[cfg(feature = "decode")]
pub(crate) fn decode_profiles(va: &Buffer) -> Vec<i32> {
    // SAFETY: `va` is a VA-API device context; each list is as long as libva says it may be and
    // only its filled part is read.
    unsafe {
        let device = (*va.0).data as *mut ff::AVHWDeviceContext;
        let display = (*((*device).hwctx as *mut ff::AVVAAPIDeviceContext)).display;
        let mut profiles = vec![0i32; vaMaxNumProfiles(display).max(0) as usize];
        let mut count = 0;
        if profiles.is_empty() || vaQueryConfigProfiles(display, profiles.as_mut_ptr(), &mut count) != 0 {
            return Vec::new();
        }
        profiles.truncate(count.clamp(0, profiles.len() as i32) as usize);
        let mut entrypoints = vec![0i32; vaMaxNumEntrypoints(display).max(0) as usize];
        if entrypoints.is_empty() {
            return Vec::new();
        }
        profiles.retain(|&profile| {
            let mut count = 0;
            vaQueryConfigEntrypoints(display, profile, entrypoints.as_mut_ptr(), &mut count) == 0
                && entrypoints[..count.clamp(0, entrypoints.len() as i32) as usize].contains(&VA_ENTRYPOINT_VLD)
        });
        profiles
    }
}

/// The VA driver's vendor string for the VA display of `va`, empty when it gives none.
#[cfg(any(feature = "encode", feature = "decode"))]
pub(crate) fn vendor_string(va: &Buffer) -> String {
    // SAFETY: `va` is a VA-API device context, the string belongs to the display and is copied.
    unsafe {
        let device = (*va.0).data as *mut ff::AVHWDeviceContext;
        let display = (*((*device).hwctx as *mut ff::AVVAAPIDeviceContext)).display;
        let vendor = vaQueryVendorString(display);
        if vendor.is_null() { String::new() } else { CStr::from_ptr(vendor).to_string_lossy().into_owned() }
    }
}

/// Whether a VA vendor string names `nvidia-vaapi-driver` (Ruling 82: never export its DMA-BUFs).
#[cfg(any(feature = "decode", test))]
pub(crate) fn is_nvidia_vaapi_driver(vendor: &str) -> bool {
    let lower = vendor.to_ascii_lowercase();
    lower.contains("nvdec") || lower.contains("nvidia")
}

/// The chip families radeonsi encodes on with the older VCE block, as its vendor string names them.
#[cfg(feature = "encode")]
const VCE_FAMILIES: [&str; 22] = [
    "tahiti", "pitcairn", "verde", "oland", "hainan", "bonaire", "kaveri", "kabini", "hawaii", "mullins", "tonga", "iceland",
    "carrizo", "fiji", "stoney", "polaris10", "polaris11", "polaris12", "vegam", "vega10", "vega12", "vega20",
];

/// Whether a VA vendor string names Mesa's radeonsi driver on a chip that encodes with VCN
/// ("... (radeonsi, navi31, ...)"): radeonsi, and not one of the VCE families.
#[cfg(feature = "encode")]
pub(crate) fn is_radeonsi_vcn(vendor: &str) -> bool {
    let vendor = vendor.to_ascii_lowercase();
    let Some((_, after)) = vendor.split_once("radeonsi") else {
        return false;
    };
    let family = after.trim_start_matches([',', ' ']).split([',', ')', ' ']).next().unwrap_or("");
    !VCE_FAMILIES.contains(&family)
}

/// The driver's `EncodeLimits` for `codec` on the VA display of `va`: Constrained Baseline for
/// H264, High for H264High, Profile 0 for AV1.
#[cfg(feature = "encode")]
pub(crate) fn encode_limits(va: &Buffer, codec: VideoCodec) -> Result<EncodeLimits, Error> {
    let (profile, name) = match codec {
        VideoCodec::H264 => (VA_PROFILE_H264_CONSTRAINED_BASELINE, "H264"),
        VideoCodec::H264High => (VA_PROFILE_H264_HIGH, "H264 High"),
        VideoCodec::Av1 => (VA_PROFILE_AV1_PROFILE0, "AV1"),
    };
    // SAFETY: `va` is a VA-API device context, the config is destroyed before returning.
    unsafe {
        let device = (*va.0).data as *mut ff::AVHWDeviceContext;
        let display = (*((*device).hwctx as *mut ff::AVVAAPIDeviceContext)).display;
        let mut config = 0u32;
        let mut entrypoint = 0;
        for candidate in [VA_ENTRYPOINT_ENC_SLICE, VA_ENTRYPOINT_ENC_SLICE_LP] {
            let mut format = VaConfigAttrib { kind: VA_CONFIG_ATTRIB_RT_FORMAT, value: VA_RT_FORMAT_YUV420 };
            if vaCreateConfig(display, profile, candidate, &mut format, 1, &mut config) == 0 {
                entrypoint = candidate;
                break;
            }
        }
        if entrypoint == 0 {
            return Err(Error::Media(format!("the driver has no {name} encode config")));
        }
        let mut hwconfig = ff::AVVAAPIHWConfig { config_id: config };
        let constraints = ff::av_hwdevice_get_hwframe_constraints(va.0, &mut hwconfig as *mut _ as *const c_void);
        let mut attributes = [
            VaConfigAttrib { kind: VA_CONFIG_ATTRIB_MAX_PICTURE_WIDTH, value: 0 },
            VaConfigAttrib { kind: VA_CONFIG_ATTRIB_MAX_PICTURE_HEIGHT, value: 0 },
            VaConfigAttrib { kind: VA_CONFIG_ATTRIB_RATE_CONTROL, value: 0 },
        ];
        let attributes_read =
            vaGetConfigAttributes(display, profile, entrypoint, attributes.as_mut_ptr(), attributes.len() as i32) == 0;
        vaDestroyConfig(display, config);
        if attributes_read && !supports_cbr_rate_control(attributes[2].value) {
            return Err(Error::Media(format!("the driver does not support CBR rate control for {name} encode")));
        }
        if constraints.is_null() {
            return Err(Error::Media(format!("the driver gave no surface limits for {name} encode")));
        }
        let c = &*constraints;
        let mut limits = EncodeLimits {
            min: (c.min_width.max(1) as u32, c.min_height.max(1) as u32),
            max: (c.max_width.max(0) as u32, c.max_height.max(0) as u32),
        };
        let mut constraints = constraints;
        ff::av_hwframe_constraints_free(&mut constraints);
        // A config maximum, where the driver has one, can only lower the surface maximum.
        let config_max = |value: u32| (attributes_read && value != 0 && value != VA_ATTRIB_NOT_SUPPORTED).then_some(value);
        if let Some(width) = config_max(attributes[0].value) {
            limits.max.0 = if limits.max.0 == 0 { width } else { limits.max.0.min(width) };
        }
        if let Some(height) = config_max(attributes[1].value) {
            limits.max.1 = if limits.max.1 == 0 { height } else { limits.max.1.min(height) };
        }
        if limits.max.0 == 0 || limits.max.1 == 0 {
            return Err(Error::Media(format!("the driver gave no maximum size for {name} encode")));
        }
        Ok(limits)
    }
}

/// Frees a DRM frame descriptor made by `drm_descriptor` and closes its file descriptors.
#[cfg(feature = "encode")]
unsafe extern "C" fn free_descriptor(_opaque: *mut c_void, data: *mut u8) {
    // SAFETY: data came from Box::into_raw in drm_descriptor.
    let descriptor = unsafe { Box::from_raw(data as *mut ff::AVDRMFrameDescriptor) };
    for object in &descriptor.objects[..descriptor.nb_objects as usize] {
        // SAFETY: the descriptor owns these duplicates.
        drop(unsafe { OwnedFd::from_raw_fd(object.fd) });
    }
}

/// Wraps a heap descriptor whose file descriptors it owns in a buffer that frees both.
#[cfg(feature = "encode")]
pub(crate) fn descriptor_buffer(descriptor: Box<ff::AVDRMFrameDescriptor>) -> Result<(*mut u8, *mut ff::AVBufferRef), Error> {
    let raw = Box::into_raw(descriptor) as *mut u8;
    // SAFETY: the buffer takes the box and frees it through free_descriptor.
    let buffer = unsafe {
        ff::av_buffer_create(raw, size_of::<ff::AVDRMFrameDescriptor>(), Some(free_descriptor), ptr::null_mut(), 0)
    };
    if buffer.is_null() {
        // SAFETY: the buffer was not made, the box is still ours.
        unsafe { free_descriptor(ptr::null_mut(), raw) };
        return Err(Error::Media("av_buffer_create failed".into()));
    }
    Ok((raw, buffer))
}

#[cfg(all(test, feature = "encode"))]
mod tests {
    use super::*;

    #[test]
    fn cbr_rate_control_filter_requires_cbr_bit() {
        assert!(!supports_cbr_rate_control(VA_ATTRIB_NOT_SUPPORTED));
        assert!(!supports_cbr_rate_control(0));
        assert!(!supports_cbr_rate_control(0x0000_0004)); // VA_RC_VBR only
        assert!(!supports_cbr_rate_control(0x0000_0010)); // VA_RC_CQP only
        assert!(supports_cbr_rate_control(VA_RC_CBR));
        assert!(supports_cbr_rate_control(VA_RC_CBR | 0x0000_0004));
    }

    #[test]
    fn radeonsi_with_vcn_is_told_from_its_vendor_string() {
        assert!(is_radeonsi_vcn("Mesa Gallium driver 26.3.1 for AMD Radeon RX 7900 XTX (radeonsi, navi31, ACO, DRM 3.64, 7.3.6)"));
        assert!(is_radeonsi_vcn("MESA GALLIUM DRIVER FOR AMD RADEON (RADEONSI, NAVI31)"));
        assert!(is_radeonsi_vcn("Mesa Gallium driver 25.0.1 for AMD Ryzen 5 5600G with Radeon Graphics (radeonsi, renoir, LLVM 19.1.7, DRM 3.59, 6.12.9)"));
        assert!(!is_radeonsi_vcn("Mesa Gallium driver 25.0.1 for AMD Radeon RX 580 Series (radeonsi, polaris10, LLVM 19.1.7, DRM 3.59, 6.12.9)"));
        assert!(!is_radeonsi_vcn("Mesa Gallium driver 25.0.1 for AMD Radeon RX Vega (radeonsi, vega10, LLVM 19.1.7, DRM 3.59, 6.12.9)"));
        assert!(!is_radeonsi_vcn("Intel iHD driver for Intel(R) Gen Graphics - 25.2.6"));
        assert!(!is_radeonsi_vcn("VA-API NVDEC driver [direct backend]"));
        assert!(!is_radeonsi_vcn(""));
    }
}

#[cfg(test)]
mod nvidia_tests {
    use super::*;

    #[test]
    fn nvidia_vaapi_driver_is_detected_from_its_vendor_string() {
        assert!(is_nvidia_vaapi_driver("VA-API NVDEC driver [direct backend]"));
        assert!(is_nvidia_vaapi_driver("nvidia-vaapi-driver 0.0.13"));
        assert!(!is_nvidia_vaapi_driver("Mesa Gallium driver 25.0.0 for AMD Radeon RX 7900 XTX (radeonsi, navi31, ACO)"));
        assert!(!is_nvidia_vaapi_driver("Intel iHD driver for Intel(R) Gen Graphics - 25.2.6"));
        assert!(!is_nvidia_vaapi_driver(""));
    }
}
