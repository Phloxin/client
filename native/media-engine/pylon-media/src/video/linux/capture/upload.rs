// The memory path: a frame copied out of a PipeWire memory buffer is uploaded to a VA
// surface and handed on as that surface's DMA-BUF, the way the pattern producer does it.

use std::{ffi::c_void, time::Instant};

use ffmpeg_sys_next as ff;

use super::super::va;
use crate::{
    Error,
    video::{
        DmaBufFrame,
        ffi::{self, Buffer, Frame, check},
    },
};

const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const VA_SURFACE_ATTRIB_DRM_FORMAT_MODIFIERS: i32 = 9;
const VA_SURFACE_ATTRIB_SETTABLE: u32 = 2;
const VA_GENERIC_VALUE_TYPE_POINTER: i32 = 3;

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

#[repr(C)]
struct VaDrmFormatModifierList {
    count: u32,
    modifiers: *mut u64,
}

#[repr(C)]
struct ModifierRequest {
    attribute: [VaSurfaceAttrib; 1],
    list: VaDrmFormatModifierList,
    modifiers: Box<[u64]>,
}

unsafe extern "C" fn free_modifier_request(frames: *mut ff::AVHWFramesContext) {
    // SAFETY: `attributes` points to the `ModifierRequest` installed by `linear_frames_context`.
    unsafe {
        let hw = (*frames).hwctx as *mut ff::AVVAAPIFramesContext;
        let request = std::mem::replace(&mut (*hw).attributes, std::ptr::null_mut());
        if !request.is_null() {
            drop(Box::from_raw(request as *mut ModifierRequest));
        }
    }
}

/// Allocates a VA-API frames context requesting `DRM_FORMAT_MOD_LINEAR` so Mesa `vaDeriveImage`
/// avoids per-frame staging GEM buffer objects.
fn linear_frames_context(display: &Buffer, sw_format: ff::AVPixelFormat, width: i32, height: i32, pool: i32) -> Result<Buffer, Error> {
    // SAFETY: context fields and modifier attribute request are initialized before `av_hwframe_ctx_init`,
    // and freed by `free_modifier_request` when the buffer refcount drops to zero.
    unsafe {
        let frames = ff::av_hwframe_ctx_alloc(display.0);
        if frames.is_null() {
            return Err(Error::Media("av_hwframe_ctx_alloc failed".into()));
        }
        let frames = Buffer(frames);
        let context = (*frames.0).data as *mut ff::AVHWFramesContext;
        (*context).format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
        (*context).sw_format = sw_format;
        (*context).width = width;
        (*context).height = height;
        (*context).initial_pool_size = pool;
        let mut request = Box::new(ModifierRequest {
            attribute: [VaSurfaceAttrib {
                kind: VA_SURFACE_ATTRIB_DRM_FORMAT_MODIFIERS,
                flags: VA_SURFACE_ATTRIB_SETTABLE,
                value: VaGenericValue { kind: VA_GENERIC_VALUE_TYPE_POINTER, value: VaValue { p: std::ptr::null_mut() } },
            }],
            list: VaDrmFormatModifierList { count: 1, modifiers: std::ptr::null_mut() },
            modifiers: Box::new([DRM_FORMAT_MOD_LINEAR]),
        });
        request.list.modifiers = request.modifiers.as_mut_ptr();
        request.attribute[0].value.value.p = (&mut request.list as *mut VaDrmFormatModifierList).cast();
        let hw = (*context).hwctx as *mut ff::AVVAAPIFramesContext;
        (*hw).attributes = Box::into_raw(request).cast();
        (*hw).nb_attributes = 1;
        (*context).free = Some(free_modifier_request);
        check(ff::av_hwframe_ctx_init(frames.0), "linear VA frames context")?;
        Ok(frames)
    }
}

/// Allocates upload VA surfaces requesting linear layout first, falling back to driver default.
fn upload_frames_context(display: &Buffer, sw_format: ff::AVPixelFormat, width: i32, height: i32, pool: i32) -> Result<Buffer, Error> {
    match linear_frames_context(display, sw_format, width, height, pool) {
        Ok(frames) => Ok(frames),
        Err(error) => {
            tracing::debug!(%error, width, height, "linear VA upload surfaces unsupported, falling back to driver default");
            ffi::frames_context(display, ff::AVPixelFormat::AV_PIX_FMT_VAAPI, sw_format, width, height, pool)
        }
    }
}

/// The software format FFmpeg uses for a DRM fourcc of a memory frame.
fn sw_format(fourcc: u32) -> Option<ff::AVPixelFormat> {
    use ff::AVPixelFormat::*;
    Some(match &fourcc.to_le_bytes() {
        b"XR24" => AV_PIX_FMT_BGR0,
        b"AR24" => AV_PIX_FMT_BGRA,
        b"XB24" => AV_PIX_FMT_RGB0,
        b"AB24" => AV_PIX_FMT_RGBA,
        _ => return None,
    })
}

pub(crate) struct Upload {
    /// The surfaces for the current kind of frame. They go before the display.
    surfaces: Option<((u32, u32, u32), Buffer)>,
    display: Buffer,
}

// SAFETY: only touched by the pipeline's thread.
unsafe impl Send for Upload {}

impl Upload {
    pub fn new() -> Result<Upload, Error> {
        ffi::quiet_logs();
        Ok(Upload { surfaces: None, display: ffi::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, va::RENDER_NODE)? })
    }

    pub fn frame(&mut self, width: u32, height: u32, fourcc: u32, stride: usize, bytes: &[u8], arrived: Instant) -> Result<DmaBufFrame, Error> {
        let format = sw_format(fourcc)
            .ok_or_else(|| Error::Media(format!("memory format {} is not supported", super::fourcc_text(fourcc))))?;
        if bytes.len() < stride * height as usize || stride < width as usize * 4 {
            return Err(Error::Media(format!("memory frame of {} bytes for {width}x{height} at stride {stride}", bytes.len())));
        }
        let kind = (width, height, fourcc);
        if self.surfaces.as_ref().is_none_or(|(k, _)| *k != kind) {
            self.surfaces = None;
            let surfaces = upload_frames_context(&self.display, format, width as i32, height as i32, 4)?;
            tracing::warn!(width, height, format = %super::fourcc_text(fourcc), "capture uploads from memory, no DMA-BUF");
            self.surfaces = Some((kind, surfaces));
        }
        let Some((_, surfaces)) = &self.surfaces else {
            return Err(Error::Media("no surfaces".into()));
        };
        // SAFETY: the picture points into `bytes`, which outlives the transfer, frames are guarded.
        unsafe {
            let picture = Frame::alloc()?;
            (*picture.0).format = format as i32;
            (*picture.0).width = width as i32;
            (*picture.0).height = height as i32;
            (*picture.0).data[0] = bytes.as_ptr() as *mut u8;
            (*picture.0).linesize[0] = stride as i32;
            let surface = Frame::alloc()?;
            check(ff::av_hwframe_get_buffer(surfaces.0, surface.0, 0), "capture surface")?;
            check(ff::av_hwframe_transfer_data(surface.0, picture.0, 0), "capture upload")?;
            // The picture does not own its data.
            (*picture.0).data[0] = std::ptr::null_mut();
            va::export_surface(&surface, width, height, arrived)
        }
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.surfaces = None;
    }
}
