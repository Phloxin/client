// The decoders of a sink's pictures. Software: FFmpeg's own H264 and VP9 decoders and libdav1d
// for AV1. Hardware: FFmpeg's H264, VP9 and AV1 decoders through VA-API on Linux, decoding into a
// frames context of our own in the device's layout, and through D3D11VA on Windows, decoding into a
// texture array of a frames context of our own; and its H264 and VP9 decoders through NVDEC on an
// NVIDIA GPU under Linux. Each on one thread and with the low delay flag, so
// a picture comes out as soon as its packet has gone in.

use std::ffi::CStr;

use ffmpeg_sys_next as ff;

#[cfg(target_os = "linux")]
use crate::video::linux::nvdec::{Cuda, FreedElsewhere};
use super::{ColorDescription, DecoderInfo, GpuDevice, MAX_PICTURE_SIZE, Rect, device::Kind};
use crate::{
    RecvCodec,
    video::ffi::{Codec, Frame, Packet, av_error, check},
};

/// FFmpeg's software decoder of `codec`; `None` where none decodes it here.
pub(crate) fn software_decoder(codec: RecvCodec) -> Option<&'static CStr> {
    match codec {
        RecvCodec::H264 | RecvCodec::H264High => Some(c"h264"),
        RecvCodec::Vp9 => Some(c"vp9"),
        RecvCodec::Av1 => Some(c"libdav1d"),
        RecvCodec::H265 => None,
    }
}

/// FFmpeg's decoder of `codec` that decodes through a hardware device; `None` where none does here.
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) fn hardware_decoder(codec: RecvCodec) -> Option<&'static CStr> {
    match codec {
        RecvCodec::H264 | RecvCodec::H264High => Some(c"h264"),
        RecvCodec::Vp9 => Some(c"vp9"),
        RecvCodec::Av1 => Some(c"av1"),
        RecvCodec::H265 => None,
    }
}

/// The VA profile FFmpeg's VA-API decoder of `codec` asks the driver for (it takes the stream's
/// exact profile, with the VLD entrypoint): Constrained Baseline for H264, High for H264High, VP9
/// Profile 0, AV1 Profile 0 (Main). `None` where no VA-API decoder is used.
#[cfg(target_os = "linux")]
pub(crate) fn va_profile(codec: RecvCodec) -> Option<i32> {
    use crate::video::linux::va;
    match codec {
        RecvCodec::H264 => Some(va::VA_PROFILE_H264_CONSTRAINED_BASELINE),
        RecvCodec::H264High => Some(va::VA_PROFILE_H264_HIGH),
        RecvCodec::Vp9 => Some(va::VA_PROFILE_VP9_PROFILE0),
        RecvCodec::Av1 => Some(va::VA_PROFILE_AV1_PROFILE0),
        RecvCodec::H265 => None,
    }
}

/// Whether this build has FFmpeg's decoder `name`.
pub(crate) fn has_decoder(name: &CStr) -> bool {
    // SAFETY: a lookup by a terminated name.
    !unsafe { ff::avcodec_find_decoder_by_name(name.as_ptr()) }.is_null()
}

/// FFmpeg's decoder `name`, when this build has it and it decodes into `format` surfaces through a
/// device of `device` (`api` in errors) given to it.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn device_decoder(name: &CStr, device: ff::AVHWDeviceType, format: ff::AVPixelFormat, api: &str) -> Result<*const ff::AVCodec, String> {
    // SAFETY: a lookup by a terminated name, then reads of the decoder's static hardware configs,
    // whose list ends with a null.
    unsafe {
        let decoder = ff::avcodec_find_decoder_by_name(name.as_ptr());
        if decoder.is_null() {
            return Err(format!("FFmpeg has no {} decoder", name.to_string_lossy()));
        }
        for i in 0.. {
            let config = ff::avcodec_get_hw_config(decoder, i);
            if config.is_null() {
                break;
            }
            if (*config).device_type == device
                && (*config).pix_fmt == format
                && (*config).methods & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
            {
                return Ok(decoder);
            }
        }
        Err(format!("FFmpeg's {} decoder does not decode through {api}", name.to_string_lossy()))
    }
}

/// FFmpeg's decoder `name`, when this build has it and it decodes through a VA-API device.
#[cfg(target_os = "linux")]
fn vaapi_decoder(name: &CStr) -> Result<*const ff::AVCodec, String> {
    device_decoder(name, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, ff::AVPixelFormat::AV_PIX_FMT_VAAPI, "VA-API")
}

/// Whether this build's FFmpeg decodes `codec` through VA-API (not whether the driver does).
#[cfg(target_os = "linux")]
pub(crate) fn decodes_through_vaapi(codec: RecvCodec) -> bool {
    hardware_decoder(codec).is_some_and(|name| vaapi_decoder(name).is_ok())
}

/// FFmpeg's decoder of `codec` that decodes through NVDEC; `None` where none does here. AV1 stays in
/// software: FFmpeg is built without its NVDEC decoder.
#[cfg(target_os = "linux")]
fn nvdec_decoder(codec: RecvCodec) -> Option<&'static CStr> {
    match codec {
        RecvCodec::H264 | RecvCodec::H264High | RecvCodec::Vp9 => hardware_decoder(codec),
        RecvCodec::Av1 | RecvCodec::H265 => None,
    }
}

/// Whether this build's FFmpeg decodes `codec` through NVDEC (not whether the GPU does).
#[cfg(target_os = "linux")]
pub(crate) fn decodes_through_nvdec(codec: RecvCodec) -> bool {
    nvdec_decoder(codec).is_some_and(|name| cuda_decoder(name).is_ok())
}

/// FFmpeg's decoder `name`, when this build has it and it decodes through a CUDA device.
#[cfg(target_os = "linux")]
fn cuda_decoder(name: &CStr) -> Result<*const ff::AVCodec, String> {
    device_decoder(name, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, ff::AVPixelFormat::AV_PIX_FMT_CUDA, "NVDEC")
}

/// FFmpeg's decoder `name`, when this build has it and it decodes into D3D11 textures through a
/// D3D11VA device (FFmpeg's `d3d11va2` hwaccels; the older `d3d11va` ones are never used).
#[cfg(target_os = "windows")]
fn d3d11va_decoder(name: &CStr) -> Result<*const ff::AVCodec, String> {
    device_decoder(name, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA, ff::AVPixelFormat::AV_PIX_FMT_D3D11, "D3D11VA")
}

/// Whether this build's FFmpeg decodes `codec` through D3D11VA (not whether the driver does).
#[cfg(target_os = "windows")]
pub(crate) fn decodes_through_d3d11va(codec: RecvCodec) -> bool {
    hardware_decoder(codec).is_some_and(|name| d3d11va_decoder(name).is_ok())
}

/// Intel's own H264 decoder profile, which FFmpeg also takes.
#[cfg(target_os = "windows")]
const INTEL_H264_VLD: ::windows::core::GUID = ::windows::core::GUID::from_u128(0x604f8e68_4951_4c54_88fe_abd25c15b3d6);

/// The D3D11 decoder profiles FFmpeg's D3D11VA decoder of `codec` takes, in its order: H264's
/// three (with and without film grain, and Intel's own; Constrained Baseline, Main and High go
/// through each), VP9 Profile 0, AV1 Profile 0 (Main). It takes the first the driver lists that
/// decodes into NV12.
#[cfg(target_os = "windows")]
pub(crate) fn d3d11_profiles(codec: RecvCodec) -> &'static [::windows::core::GUID] {
    use ::windows::Win32::Graphics::Direct3D11::{
        D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, D3D11_DECODER_PROFILE_H264_VLD_FGT, D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
        D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0,
    };
    const H264: [::windows::core::GUID; 3] = [D3D11_DECODER_PROFILE_H264_VLD_FGT, D3D11_DECODER_PROFILE_H264_VLD_NOFGT, INTEL_H264_VLD];
    match codec {
        RecvCodec::H264 | RecvCodec::H264High => &H264,
        RecvCodec::Vp9 => &[D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0],
        RecvCodec::Av1 => &[D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0],
        RecvCodec::H265 => &[],
    }
}

/// Why a packet gave no usable picture.
#[derive(Debug)]
pub(crate) enum DecodeError {
    /// This picture failed: the decoder refused its data or marked the picture corrupt.
    Picture(String),
    /// The stream is not one this client decodes (not 8-bit 4:2:0, or larger than `MAX_PICTURE_SIZE`).
    Stream(String),
    /// A hardware decoder cannot take the stream: its format setup refused it (a profile, a size or
    /// a surface format the driver does not decode), or FFmpeg fell back to software by itself.
    Refused(String),
}

/// A decoded picture's description, read from its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PictureInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) color: ColorDescription,
}

/// Heap-allocated callback state owned by a decoder via a raw pointer so no `&mut` or `Box`
/// aliasing the pointee is live while FFmpeg may call back through `AVCodecContext::opaque`.
/// Always declared after `Context` in its owning struct so FFmpeg frees the context first.
struct OwnedSetup<T>(*mut T);

impl<T> OwnedSetup<T> {
    fn new(value: T) -> OwnedSetup<T> {
        OwnedSetup(Box::into_raw(Box::new(value)))
    }

    fn as_ptr(&self) -> *mut T {
        self.0
    }
}

impl<T> Drop for OwnedSetup<T> {
    fn drop(&mut self) {
        // SAFETY: allocated with `Box::into_raw` in `new`, and the codec context pointing at it has
        // already been freed.
        unsafe { drop(Box::from_raw(self.0)) };
    }
}

/// MSB-first bit reader over a byte slice, for reading picture dimensions from headers before the
/// decoder asks for memory.
struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, bit: 0 }
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        let total = self.data.len().checked_mul(8)?;
        let end = self.bit.checked_add(n)?;
        if n > 32 || end > total {
            return None;
        }
        let mut value = 0u32;
        for _ in 0..n {
            let bit = (self.data[self.bit / 8] >> (7 - (self.bit % 8))) & 1;
            value = (value << 1) | bit as u32;
            self.bit += 1;
        }
        Some(value)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        let total = self.data.len().checked_mul(8)?;
        let end = self.bit.checked_add(n)?;
        if end > total {
            return None;
        }
        self.bit = end;
        Some(())
    }

    fn skip_uvlc(&mut self) -> Option<()> {
        let mut zeros = 0usize;
        while self.read(1)? == 0 {
            zeros += 1;
        }
        if zeros >= 32 {
            return Some(());
        }
        self.skip(zeros)
    }
}

/// `(max_frame_width, max_frame_height)` from the last AV1 `OBU_SEQUENCE_HEADER` before the first
/// frame or frame-header OBU in `data`.
fn av1_sequence_size(mut data: &[u8]) -> Option<(u32, u32)> {
    let mut found = None;
    while let Some(&header) = data.first() {
        if header & 0x80 != 0 {
            return None;
        }
        let obu_type = (header >> 3) & 0x0f;
        let has_ext = header & 0x04 != 0;
        let has_size = header & 0x02 != 0;
        data = &data[1..];
        if has_ext {
            data = data.get(1..)?;
        }
        let payload = if has_size {
            let mut size = 0u64;
            let mut read = 0usize;
            let mut terminated = false;
            for i in 0..8 {
                let &byte = data.get(i)?;
                size |= u64::from(byte & 0x7f) << (i * 7);
                read = i + 1;
                if byte & 0x80 == 0 {
                    terminated = true;
                    break;
                }
            }
            if !terminated {
                return None;
            }
            let size = usize::try_from(size).ok()?;
            data = data.get(read..)?;
            let payload = data.get(..size)?;
            data = &data[size..];
            payload
        } else {
            let payload = data;
            data = &[];
            payload
        };
        if matches!(obu_type, 3 | 6 | 7) {
            break;
        }
        if obu_type != 1 {
            continue;
        }
        let mut b = Bits::new(payload);
        b.skip(4)?; // seq_profile (3), still_picture (1)
        let reduced_still = b.read(1)?;
        if reduced_still != 0 {
            b.skip(5)?; // seq_level_idx[0]
        } else {
            let timing_present = b.read(1)?;
            let mut delay_len = 0usize;
            let decoder_model_present = if timing_present != 0 {
                b.skip(64)?;
                if b.read(1)? != 0 {
                    b.skip_uvlc()?;
                }
                let present = b.read(1)?;
                if present != 0 {
                    delay_len = b.read(5)? as usize + 1;
                    b.skip(32 + 5 + 5)?;
                }
                present
            } else {
                0
            };
            let initial_delay_present = b.read(1)?;
            let op_count = b.read(5)? as usize + 1;
            for _ in 0..op_count {
                b.skip(12)?;
                let level = b.read(5)?;
                if level > 7 {
                    b.skip(1)?;
                }
                if decoder_model_present != 0 && b.read(1)? != 0 {
                    b.skip(2 * delay_len + 1)?;
                }
                if initial_delay_present != 0 && b.read(1)? != 0 {
                    b.skip(4)?;
                }
            }
        }
        let w_bits = b.read(4)? as usize + 1;
        let h_bits = b.read(4)? as usize + 1;
        let width = b.read(w_bits)? + 1;
        let height = b.read(h_bits)? + 1;
        found = Some((width, height));
    }
    found
}

/// `(width, height)` from a VP9 key frame's uncompressed header.
fn vp9_keyframe_size(data: &[u8]) -> Option<(u32, u32)> {
    match vp9_frame(data)? {
        Vp9Frame::Key { size } => Some(size),
        _ => None,
    }
}

/// What the start of a VP9 frame's uncompressed header says of the decoder's eight reference
/// slots, up to and including the frame's size (VP9 bitstream specification, 6.2: `frame_marker`,
/// `profile`, `show_existing_frame`, `frame_type`, `show_frame`, `error_resilient_mode`,
/// `intra_only`, `reset_frame_context`, the sync code, the colour config, `refresh_frame_flags`,
/// the three `ref_frame_idx` with their sign bias, `found_ref` and `frame_size`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Vp9Frame {
    /// `show_existing_frame`: a slot's picture is shown again; nothing is decoded and no slot
    /// changes.
    ShowExisting,
    /// A key frame: it names no reference, and every slot takes it.
    Key { size: (u32, u32) },
    /// An intra-only frame: it names no reference, and the slots of `refresh` take it.
    IntraOnly { refresh: u8, size: (u32, u32) },
    /// An inter frame, predicted from the pictures of the slots `refs` (each may be read, whatever
    /// the frame's blocks use); the slots of `refresh` take it.
    Inter { refresh: u8, refs: [usize; 3], size: Vp9Size },
}

/// An inter frame's size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Vp9Size {
    Given(u32, u32),
    /// That of the picture its reference `refs[n]` holds (`found_ref`).
    OfReference(usize),
}

/// Reads the start of a VP9 frame's uncompressed header; `None` when it is not one.
fn vp9_frame(data: &[u8]) -> Option<Vp9Frame> {
    let mut b = Bits::new(data);
    if b.read(2)? != 2 {
        return None;
    }
    let profile_low = b.read(1)?;
    let profile_high = b.read(1)?;
    let profile = profile_low + (profile_high << 1);
    if profile == 3 && b.read(1)? != 0 {
        return None;
    }
    if b.read(1)? != 0 {
        b.skip(3)?; // frame_to_show_map_idx
        return Some(Vp9Frame::ShowExisting);
    }
    let key = b.read(1)? == 0;
    let show_frame = b.read(1)? != 0;
    let error_resilient = b.read(1)? != 0;
    let sync_code = |b: &mut Bits| -> Option<()> { (b.read(8)? == 0x49 && b.read(8)? == 0x83 && b.read(8)? == 0x42).then_some(()) };
    let color_config = |b: &mut Bits| -> Option<()> {
        if profile >= 2 {
            b.skip(1)?; // ten_or_twelve_bit
        }
        let color_space = b.read(3)?;
        if color_space != 7 {
            b.skip(1)?; // color_range
            if profile == 1 || profile == 3 {
                b.skip(3)?; // subsampling_x, subsampling_y, reserved_zero
            }
        } else if profile == 1 || profile == 3 {
            b.skip(1)?; // reserved_zero
        }
        Some(())
    };
    let size = |b: &mut Bits| -> Option<(u32, u32)> { Some((b.read(16)? + 1, b.read(16)? + 1)) };
    if key {
        sync_code(&mut b)?;
        color_config(&mut b)?;
        return Some(Vp9Frame::Key { size: size(&mut b)? });
    }
    let intra_only = !show_frame && b.read(1)? != 0;
    if !error_resilient {
        b.skip(2)?; // reset_frame_context
    }
    if intra_only {
        sync_code(&mut b)?;
        if profile > 0 {
            color_config(&mut b)?;
        }
        let refresh = b.read(8)? as u8;
        return Some(Vp9Frame::IntraOnly { refresh, size: size(&mut b)? });
    }
    let refresh = b.read(8)? as u8;
    let mut refs = [0; 3];
    for slot in &mut refs {
        *slot = b.read(3)? as usize;
        b.skip(1)?; // ref_frame_sign_bias
    }
    for n in 0..3 {
        if b.read(1)? != 0 {
            return Some(Vp9Frame::Inter { refresh, refs, size: Vp9Size::OfReference(n) });
        }
    }
    let (width, height) = size(&mut b)?;
    Some(Vp9Frame::Inter { refresh, refs, size: Vp9Size::Given(width, height) })
}

/// The frames of a VP9 packet in the order they are decoded: those its superframe index lists
/// (VP9 bitstream specification, Annex B), or the packet itself when it has none. `None` for an
/// index whose frame sizes do not fit the packet, which FFmpeg refuses too.
fn vp9_frames(packet: &[u8]) -> Option<Vec<&[u8]>> {
    let Some(&marker) = packet.last() else {
        return Some(vec![packet]);
    };
    if marker & 0xe0 != 0xc0 {
        return Some(vec![packet]);
    }
    let count = usize::from(marker & 0x07) + 1;
    let width = usize::from((marker >> 3) & 0x03) + 1;
    let index = 2 + width * count;
    if packet.len() < index || packet[packet.len() - index] != marker {
        return Some(vec![packet]);
    }
    let sizes = &packet[packet.len() - index + 1..packet.len() - 1];
    let mut frames = Vec::with_capacity(count);
    let mut at = 0usize;
    for size in sizes.chunks(width) {
        let size = size.iter().rev().fold(0usize, |value, &byte| (value << 8) | usize::from(byte));
        let end = at.checked_add(size)?;
        if size == 0 || end > packet.len() - index {
            return None;
        }
        frames.push(&packet[at..end]);
        at = end;
    }
    Some(frames)
}

/// A model of a VP9 decoder's eight reference slots, kept from the frames' clear headers before
/// each is fed, for a hardware decoder that decodes into a set of surfaces made for one picture
/// size and reads its references only from the set in force: FFmpeg asks for the format again at
/// every change of size, and the frames context made then is a new set (on Windows a new texture
/// array, whose slices the driver is told by index; with VA-API the driver also gives wrong
/// pictures, shown on an AMD GPU). A frame that names a reference held in another set would be
/// decoded wrongly with no error: such a frame is refused before the GPU is asked. A key frame and
/// an intra-only frame name no reference and are never refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vp9References {
    /// The size the decoder's surfaces were last made for; `None` before the first frame and after
    /// a header that could not be read.
    size: Option<(u32, u32)>,
    /// Surface sets made so far, one more at each change of size.
    set: u32,
    /// The set and size of the picture each slot holds; `None` for none.
    slots: [Option<(u32, (u32, u32))>; 8],
}

impl Vp9References {
    /// The model after the frames of `packet`, in order, or why one of them names a reference that
    /// is not in the decoder's surfaces of the moment. A packet whose headers cannot be read is let
    /// through (the decoder refuses it if it is broken), and nothing is known of the slots after it.
    pub(crate) fn after(&self, packet: &[u8]) -> Result<Vp9References, String> {
        let mut next = self.clone();
        let Some(frames) = vp9_frames(packet) else {
            next.unknown();
            return Ok(next);
        };
        for frame in frames {
            let Some(header) = vp9_frame(frame) else {
                next.unknown();
                return Ok(next);
            };
            next.take(header)?;
        }
        Ok(next)
    }

    /// The size of the last frame taken.
    #[cfg(test)]
    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        self.size
    }

    /// The decoder was flushed: it holds no reference picture any more.
    pub(crate) fn forget(&mut self) {
        self.slots = [None; 8];
    }

    /// Nothing is known of what the decoder holds: every slot counts as empty, and the next frame
    /// as a change of size.
    fn unknown(&mut self) {
        self.size = None;
        self.forget();
    }

    /// The set a frame of `size` is decoded into.
    fn set_for(&self, size: (u32, u32)) -> u32 {
        if self.size == Some(size) { self.set } else { self.set.wrapping_add(1) }
    }

    fn take(&mut self, frame: Vp9Frame) -> Result<(), String> {
        let (size, refresh) = match frame {
            Vp9Frame::ShowExisting => return Ok(()),
            Vp9Frame::Key { size } => (size, 0xff),
            Vp9Frame::IntraOnly { refresh, size } => (size, refresh),
            Vp9Frame::Inter { refresh, refs, size } => {
                let size = match size {
                    Vp9Size::Given(width, height) => (width, height),
                    Vp9Size::OfReference(n) => match self.slots[refs[n]] {
                        Some((_, held)) => held,
                        None => return Err(format!("a VP9 picture takes its size from reference slot {}, which holds no picture", refs[n])),
                    },
                };
                let set = self.set_for(size);
                for slot in refs {
                    match self.slots[slot] {
                        Some((held_set, _)) if held_set == set => {}
                        Some((_, (width, height))) => {
                            return Err(format!(
                                "a {}x{} VP9 picture names reference slot {slot}, whose {width}x{height} picture is in surfaces made before the \
                                 last change of size: the GPU would read another surface in its place",
                                size.0, size.1
                            ));
                        }
                        None => return Err(format!("a VP9 picture names reference slot {slot}, which holds no picture")),
                    }
                }
                (size, refresh)
            }
        };
        self.set = self.set_for(size);
        self.size = Some(size);
        for (slot, held) in self.slots.iter_mut().enumerate() {
            if refresh & (1 << slot) != 0 {
                *held = Some((self.set, size));
            }
        }
        Ok(())
    }
}

/// Refuses packets whose bitstream header already declares a size over `MAX_PICTURE_SIZE`, before
/// the decoder allocates memory for it.
fn check_packet_size(codec: RecvCodec, data: &[u8]) -> Result<(), DecodeError> {
    let size = match codec {
        RecvCodec::Av1 => av1_sequence_size(data),
        RecvCodec::Vp9 => vp9_keyframe_size(data),
        RecvCodec::H264 | RecvCodec::H264High | RecvCodec::H265 => None,
    };
    if let Some((width, height)) = size {
        MAX_PICTURE_SIZE
            .check(width, height)
            .map_err(|why| DecodeError::Stream(format!("{why} (in bitstream header)")))?;
    }
    Ok(())
}

/// Checks `context`'s visible and coded picture dimensions against `MAX_PICTURE_SIZE`.
/// FFmpeg's H264 decoder puts the cropped size in `width`/`height` and the macroblock size in
/// `coded_width`/`coded_height`, while software `ff_get_buffer` allocates at
/// `max(width, coded_width)` by `max(height, coded_height)` and VA-API / D3D11VA size their
/// frames contexts from `coded_width`/`coded_height`.
fn check_context_size(context: &ff::AVCodecContext) -> Result<(), String> {
    let width = context.width.max(context.coded_width).max(0) as u32;
    let height = context.height.max(context.coded_height).max(0) as u32;
    MAX_PICTURE_SIZE.check(width, height)
}

/// Checks that a hardware picture of `width` by `height` fits within `MAX_PICTURE_SIZE`
/// (`DecodeError::Stream`, fatal) and within the frames context's surfaces (`DecodeError::Refused`,
/// allowing fallback to software).
#[cfg(any(target_os = "linux", target_os = "windows", test))]
fn check_hardware_buffer_size(width: u32, height: u32, surface_width: u32, surface_height: u32) -> Result<(), DecodeError> {
    MAX_PICTURE_SIZE.check(width, height).map_err(DecodeError::Stream)?;
    if width > surface_width || height > surface_height {
        return Err(DecodeError::Refused(format!(
            "a {width}x{height} picture exceeds the hardware frames context's surfaces ({surface_width}x{surface_height})"
        )));
    }
    Ok(())
}

/// Checks the picture size FFmpeg is about to take a hardware buffer for against `MAX_PICTURE_SIZE`
/// and against `context.hw_frames_ctx`'s surface dimensions. Before `get_buffer2` runs,
/// `ff_get_buffer` sets `frame.width`/`frame.height` from `max(context.width, context.coded_width)`
/// and `max(context.height, context.coded_height)` (for AV1, `av1_frame_alloc` first updates
/// `context` with the frame header's upscaled `frame_width_minus_1 + 1` and
/// `frame_height_minus_1 + 1`).
#[cfg(any(target_os = "linux", target_os = "windows", test))]
fn check_hardware_frame_buffer(context: &ff::AVCodecContext, frame: &ff::AVFrame) -> Result<(), DecodeError> {
    let width = context.width.max(context.coded_width).max(frame.width).max(0) as u32;
    let height = context.height.max(context.coded_height).max(frame.height).max(0) as u32;
    if !context.hw_frames_ctx.is_null() {
        // SAFETY: `hw_frames_ctx` is an `AVBufferRef` whose `data` points at `AVHWFramesContext`.
        let data = unsafe { (*context.hw_frames_ctx).data };
        if !data.is_null() {
            let frames = unsafe { &*(data as *const ff::AVHWFramesContext) };
            let surface_width = frames.width.max(0) as u32;
            let surface_height = frames.height.max(0) as u32;
            return check_hardware_buffer_size(width, height, surface_width, surface_height);
        }
    }
    MAX_PICTURE_SIZE.check(width, height).map_err(DecodeError::Stream)
}

/// Gives the frames context `frames` its pool generation, which `frames_generation` reads from each
/// of its pictures. It is a number kept in the context itself (FFmpeg leaves `user_opaque` to its
/// user), not an address: every picture has an `AVBufferRef` of its own to the one context, and
/// after a context is freed another can be made at its address.
///
/// # Safety
/// `frames` refers to an `AVHWFramesContext` no other thread uses yet.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
pub(super) unsafe fn number_frames_context(frames: &crate::video::ffi::Buffer) {
    // SAFETY: the caller's.
    unsafe {
        let context = (*frames.0).data as *mut ff::AVHWFramesContext;
        (*context).user_opaque = super::surface::next_pool_generation() as usize as *mut _;
    }
}

/// The pool generation of the frames context `frame`'s surface is of: the same for every picture of
/// one context, another for every other context. `None` for a picture in memory, and for one of a
/// context that `number_frames_context` was not called for.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
pub(super) fn frames_generation(frame: &ff::AVFrame) -> Option<u64> {
    if frame.hw_frames_ctx.is_null() {
        return None;
    }
    // SAFETY: a frame's `hw_frames_ctx` is a reference it owns, whose data is the frames context.
    let number = unsafe { (*((*frame.hw_frames_ctx).data as *const ff::AVHWFramesContext)).user_opaque } as usize as u64;
    (number != 0).then_some(number)
}

/// Post-decode backstop checking both the codec context's coded/visible dimensions and the
/// received frame's dimensions against `MAX_PICTURE_SIZE`.
fn check_frame_size(context: &ff::AVCodecContext, frame: &ff::AVFrame) -> Result<(), DecodeError> {
    check_context_size(context).map_err(|why| DecodeError::Stream(format!("{why} (after decode)")))?;
    MAX_PICTURE_SIZE
        .check(frame.width.max(0) as u32, frame.height.max(0) as u32)
        .map_err(|why| DecodeError::Stream(format!("{why} (after decode)")))
}

/// A decoder context, with the last picture it gave.
struct Context {
    kind: RecvCodec,
    codec: Codec,
    packet: Packet,
    /// What `avcodec_receive_frame` writes into: it empties its frame first, even when it then has
    /// nothing to give.
    scratch: Frame,
    /// The last picture received.
    picture: Frame,
    has_picture: bool,
    /// For a VP9 decoder that reads its references only from the surfaces of its current size:
    /// what each reference slot holds, so that a frame naming one held elsewhere is refused.
    references: Option<Vp9References>,
    /// For an AV1 decoder on a GPU, which would keep the surfaces of its first picture: it is told
    /// to make them again for each new size.
    follows_sizes: bool,
    /// The size such a decoder's surfaces were last asked for: the largest a picture may have, as
    /// the stream's last sequence header gives it.
    sequence_size: Option<(u32, u32)>,
    /// The decoder was told to make its surfaces again: for a fake one to see.
    #[cfg(test)]
    told_to_make_surfaces: bool,
}

impl Context {
    fn new(kind: RecvCodec, codec: Codec) -> Result<Context, String> {
        let alloc = || -> Result<(Packet, Frame, Frame), crate::Error> { Ok((Packet::alloc()?, Frame::alloc()?, Frame::alloc()?)) };
        let (packet, scratch, picture) = alloc().map_err(|e| e.to_string())?;
        Ok(Context {
            kind,
            codec,
            packet,
            scratch,
            picture,
            has_picture: false,
            references: None,
            follows_sizes: false,
            sequence_size: None,
            #[cfg(test)]
            told_to_make_surfaces: false,
        })
    }

    /// For a hardware decoder whose references must be in the surfaces of its current size: a VP9
    /// frame naming a reference held in surfaces made for another size is refused, as a failed
    /// picture, before it is fed. Nothing changes for another codec.
    fn refuse_references_of_other_sizes(&mut self) {
        if self.kind == RecvCodec::Vp9 {
            self.references = Some(Vp9References::default());
        }
    }

    /// For a hardware decoder: FFmpeg's AV1 decoder asks for the format, and so for the surfaces,
    /// at its first picture only. At a later sequence header it finds the pixel format it already
    /// has among those it would offer and goes on with the surfaces it has, whatever size the
    /// header gives, where its H264 and VP9 decoders ask at every change of size. So each time a
    /// sequence header gives another size than the last, the decoder is told to ask again. Nothing
    /// changes for another codec.
    fn make_surfaces_at_each_size(&mut self) {
        self.follows_sizes = self.kind == RecvCodec::Av1;
    }

    /// Has the decoder make its surfaces again when `packet`, which it is fed next, begins a
    /// sequence of another size. The pictures still held of the old surfaces keep them.
    fn follow_size(&mut self, packet: &[u8]) {
        if !self.follows_sizes {
            return;
        }
        let Some(size) = av1_sequence_size(packet) else {
            return;
        };
        if self.sequence_size.replace(size) == Some(size) {
            return;
        }
        // SAFETY: the codec context is valid, and no FFmpeg call is running on it: every picture of
        // the packets before was received. FFmpeg sets the field anew from the sequence header.
        unsafe { (*self.codec.0).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NONE };
        #[cfg(test)]
        {
            self.told_to_make_surfaces = true;
        }
    }

    /// Feeds the packets of one picture in order and keeps the last picture that passes `accept`.
    /// `callback_error` returns the error recorded by `get_format`, if any, when a decode call
    /// fails. On any error the decoder is flushed so no buffered packet, split superframe
    /// remainder, or delayed frame can wedge the next key picture in `EAGAIN`; but not one that
    /// refused the stream, which is let go: a flush would free what its last pictures hold here,
    /// NVDEC's whole decoder with them.
    fn decode<'a>(
        &mut self,
        packets: impl IntoIterator<Item = &'a [u8]>,
        accept: impl Fn(&ff::AVFrame) -> Result<(), DecodeError>,
        callback_error: impl FnMut() -> Option<DecodeError>,
    ) -> Result<bool, DecodeError> {
        let result = self.decode_packets(packets, accept, callback_error);
        if result.as_ref().is_err_and(|e| !matches!(e, DecodeError::Refused(_))) {
            // SAFETY: the codec context is valid; flushing clears internal buffers and bitstream
            // filters without freeing hardware contexts or parameter sets.
            unsafe { ff::avcodec_flush_buffers(self.codec.0) };
            // FFmpeg's VP9 decoder lets every reference picture go at a flush.
            if let Some(references) = &mut self.references {
                references.forget();
            }
        }
        result
    }

    fn decode_packets<'a>(
        &mut self,
        packets: impl IntoIterator<Item = &'a [u8]>,
        accept: impl Fn(&ff::AVFrame) -> Result<(), DecodeError>,
        mut callback_error: impl FnMut() -> Option<DecodeError>,
    ) -> Result<bool, DecodeError> {
        // SAFETY: the picture is the decoder's own.
        unsafe { ff::av_frame_unref(self.picture.0) };
        self.has_picture = false;
        for data in packets {
            check_packet_size(self.kind, data)?;
            let references = match &self.references {
                Some(references) => Some(references.after(data).map_err(DecodeError::Picture)?),
                None => None,
            };
            self.follow_size(data);
            let mut failed = |what: &str, code: i32| match callback_error() {
                Some(err) => err,
                None => DecodeError::Picture(format!("{what}: {} ({code})", av_error(code))),
            };
            let len = packet_len(data.len())?;
            // SAFETY: the packet is allocated with room for `data` and its padding, copied into,
            // sent and released; the frames are the decoder's own.
            unsafe {
                check(ff::av_new_packet(self.packet.0, len), "packet").map_err(|e| DecodeError::Picture(e.to_string()))?;
                std::slice::from_raw_parts_mut((*self.packet.0).data, data.len()).copy_from_slice(data);
                let code = ff::avcodec_send_packet(self.codec.0, self.packet.0);
                ff::av_packet_unref(self.packet.0);
                if code < 0 {
                    return Err(failed("send a packet", code));
                }
                // The decoder has taken the frames: its slots are as the model has them now.
                if references.is_some() {
                    self.references = references;
                }
                loop {
                    let code = ff::avcodec_receive_frame(self.codec.0, self.scratch.0);
                    if code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF {
                        break;
                    }
                    if code < 0 {
                        return Err(failed("receive a picture", code));
                    }
                    let frame = &*self.scratch.0;
                    let corrupt = frame.flags & ff::AV_FRAME_FLAG_CORRUPT != 0 || frame.decode_error_flags != 0;
                    let accepted = if corrupt {
                        Err(DecodeError::Picture("the decoder marked the picture corrupt".into()))
                    } else {
                        check_frame_size(&*self.codec.0, frame).and_then(|()| accept(frame))
                    };
                    if let Err(e) = accepted {
                        ff::av_frame_unref(self.scratch.0);
                        return Err(e);
                    }
                    ff::av_frame_unref(self.picture.0);
                    ff::av_frame_move_ref(self.picture.0, self.scratch.0);
                    self.has_picture = true;
                }
            }
            if let Some(err) = callback_error() {
                return Err(err);
            }
        }
        Ok(self.has_picture)
    }

    fn picture(&self) -> Option<&ff::AVFrame> {
        // SAFETY: the frame is the decoder's own and holds a picture while `has_picture` is set.
        self.has_picture.then(|| unsafe { &*self.picture.0 })
    }
}

/// Converts a packet byte length to FFmpeg's signed `i32` packet size without truncation.
fn packet_len(len: usize) -> Result<i32, DecodeError> {
    i32::try_from(len).map_err(|_| DecodeError::Stream(format!("packet of {len} bytes exceeds i32::MAX")))
}

/// Only 8-bit 4:2:0 pictures, limited or full range, go into a surface.
fn planar_8bit(frame: &ff::AVFrame) -> Result<(), DecodeError> {
    let format = frame.format;
    if format == ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32 || format == ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32 {
        Ok(())
    } else {
        Err(DecodeError::Stream(format!("{} pictures are not decoded here", format_name(format))))
    }
}

/// Size refusal recorded by `software_get_format` before FFmpeg allocates frame buffers.
#[derive(Default)]
struct SoftwareSetup {
    oversized: Option<String>,
}

/// FFmpeg's `get_format` for software decoders: refuses a picture over `MAX_PICTURE_SIZE` before
/// frame buffers are allocated, and otherwise delegates to FFmpeg's default picker.
unsafe extern "C" fn software_get_format(context: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `SoftwareSetup`, and a list ended by AV_PIX_FMT_NONE.
    unsafe {
        if let Err(why) = check_context_size(&*context) {
            let setup = &mut *((*context).opaque as *mut SoftwareSetup);
            setup.oversized = Some(format!("{why} (at format setup)"));
            return ff::AVPixelFormat::AV_PIX_FMT_NONE;
        }
        ff::avcodec_default_get_format(context, formats)
    }
}

/// A software decoder.
pub(crate) struct Software {
    // Before `setup`: the context points at it until it is freed.
    context: Context,
    setup: OwnedSetup<SoftwareSetup>,
    name: &'static CStr,
}

// SAFETY: the decoder's context, packet, frames and setup are owned by it alone and used from one
// thread at a time.
unsafe impl Send for Software {}

impl Software {
    pub(crate) fn open(codec: RecvCodec) -> Result<Software, String> {
        let name = software_decoder(codec).ok_or_else(|| format!("no decoder for {} here", codec.name()))?;
        let setup = OwnedSetup::new(SoftwareSetup::default());
        let context = Codec::open_decoder(name).map_err(|e| e.to_string())?;
        // SAFETY: `setup` outlives `context` (freed after it on every path); `get_format` runs on
        // the decoding thread during packet decode.
        unsafe {
            (*context.0).opaque = setup.as_ptr().cast();
            (*context.0).get_format = Some(software_get_format);
        }
        Ok(Software { context: Context::new(codec, context)?, setup, name })
    }

    pub(crate) fn info(&self) -> DecoderInfo {
        DecoderInfo { name: self.name.to_string_lossy().into_owned(), hardware: false }
    }

    /// Decodes the packets of one picture in order (a layered picture's layer frames) and keeps
    /// the last picture they give. `Ok(false)` when none gave one.
    pub(crate) fn decode<'a>(&mut self, packets: impl IntoIterator<Item = &'a [u8]>) -> Result<bool, DecodeError> {
        let setup = self.setup.as_ptr();
        // SAFETY: no FFmpeg call is running on this thread.
        unsafe { (*setup).oversized = None };
        self.context.decode(packets, planar_8bit, || {
            // SAFETY: called only after FFmpeg returned from send/receive, so `software_get_format`
            // is not running.
            unsafe { (*setup).oversized.take().map(DecodeError::Stream) }
        })
    }

    /// The last picture `decode` gave, 8-bit 4:2:0 planar.
    pub(crate) fn picture(&self) -> Option<&ff::AVFrame> {
        self.context.picture()
    }
}

/// FFmpeg's name of a pixel format, e.g. `yuv420p10le`.
pub(crate) fn format_name(format: i32) -> String {
    // SAFETY: the format of a decoded frame is a value of FFmpeg's enum, and the bindings' enum is
    // generated from the headers of the FFmpeg linked, so it has that value; the name is a static
    // string, or null for an unknown format.
    unsafe {
        let name = ff::av_get_pix_fmt_name(std::mem::transmute::<i32, ff::AVPixelFormat>(format));
        if name.is_null() { format!("pixel format {format}") } else { CStr::from_ptr(name).to_string_lossy().into_owned() }
    }
}

/// What a decoded 8-bit 4:2:0 frame says of itself: its size and its colour, as H.273 code points
/// (FFmpeg's values are those), 2 (unspecified) where the bitstream says nothing.
pub(crate) fn picture_info(frame: &ff::AVFrame) -> PictureInfo {
    let point = |value: i32| u8::try_from(value).unwrap_or(2);
    let full_range =
        frame.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG || frame.format == ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32;
    PictureInfo {
        width: frame.width as u32,
        height: frame.height as u32,
        color: ColorDescription {
            primaries: point(frame.color_primaries as i32),
            transfer: point(frame.color_trc as i32),
            matrix: point(frame.colorspace as i32),
            full_range,
        },
    }
}

/// The part of a frame's surface that is the picture. FFmpeg crops a hardware frame on the right
/// and at the bottom only, by its size, and leaves the left and top in `crop_*`.
pub(crate) fn visible_part(frame: &ff::AVFrame) -> Rect {
    let (left, top) = (frame.crop_left as u32, frame.crop_top as u32);
    Rect { x: left, y: top, width: (frame.width as u32).saturating_sub(left), height: (frame.height as u32).saturating_sub(top) }
}

/// A decoder: in software, or through the device.
pub(crate) enum Engine {
    Software(Software),
    #[cfg(target_os = "linux")]
    Vaapi(Vaapi),
    #[cfg(target_os = "linux")]
    Nvdec(Nvdec),
    #[cfg(target_os = "windows")]
    D3d11va(D3d11va),
    #[cfg(all(test, target_os = "linux"))]
    Fake(FreedElsewhere<Fake>),
    #[cfg(all(test, not(target_os = "linux")))]
    Fake(Fake),
}

/// A picture as the engine gives it.
pub(crate) enum Output<'a> {
    /// 8-bit 4:2:0 planes in memory, to be converted and uploaded.
    Planar(&'a ff::AVFrame),
    /// A frame of a VA surface of the decoder's frames context.
    #[cfg(target_os = "linux")]
    Vaapi(&'a ff::AVFrame),
    /// A frame in the GPU's memory, to be copied into memory.
    #[cfg(target_os = "linux")]
    Nvdec(&'a ff::AVFrame),
    /// A frame of a slice of the decoder's D3D11 texture array, to be copied into a shareable
    /// texture.
    #[cfg(target_os = "windows")]
    D3d11(&'a ff::AVFrame),
}

impl Engine {
    /// The hardware decoder of `codec` on `device`, if there is one and it opens.
    pub(crate) fn hardware(codec: RecvCodec, device: &GpuDevice) -> Result<Engine, String> {
        match device.kind() {
            #[cfg(target_os = "linux")]
            Kind::Va(va) => Ok(Engine::Vaapi(Vaapi::open(codec, &va.0, device.modifiers())?)),
            #[cfg(target_os = "linux")]
            Kind::Nvdec(nvdec) => Ok(Engine::Nvdec(Nvdec::open(codec, nvdec)?)),
            #[cfg(target_os = "windows")]
            Kind::D3d11(d3d11) => Ok(Engine::D3d11va(D3d11va::open(codec, &d3d11.ffmpeg)?)),
            Kind::Cpu => Err("a CPU-only device decodes in software only".into()),
            #[cfg(all(test, target_os = "linux"))]
            Kind::Memory(Some(test)) => Ok(Engine::Fake(FreedElsewhere::new(Fake::open(codec, test.clone())?, "fake decoder", test.freeing()))),
            #[cfg(all(test, not(target_os = "linux")))]
            Kind::Memory(Some(test)) => Ok(Engine::Fake(Fake::open(codec, test.clone())?)),
            #[cfg(test)]
            Kind::Memory(None) => Err("a device in memory decodes in software only".into()),
        }
    }

    pub(crate) fn software(codec: RecvCodec) -> Result<Engine, String> {
        Software::open(codec).map(Engine::Software)
    }

    pub(crate) fn info(&self) -> DecoderInfo {
        match self {
            Engine::Software(software) => software.info(),
            #[cfg(target_os = "linux")]
            Engine::Vaapi(vaapi) => vaapi.info(),
            #[cfg(target_os = "linux")]
            Engine::Nvdec(nvdec) => nvdec.info(),
            #[cfg(target_os = "windows")]
            Engine::D3d11va(d3d11va) => d3d11va.info(),
            #[cfg(test)]
            Engine::Fake(fake) => fake.info(),
        }
    }

    pub(crate) fn is_hardware(&self) -> bool {
        !matches!(self, Engine::Software(_))
    }

    pub(crate) fn decode<'a>(&mut self, packets: impl IntoIterator<Item = &'a [u8]>) -> Result<bool, DecodeError> {
        match self {
            Engine::Software(software) => software.decode(packets),
            #[cfg(target_os = "linux")]
            Engine::Vaapi(vaapi) => vaapi.decode(packets),
            #[cfg(target_os = "linux")]
            Engine::Nvdec(nvdec) => nvdec.decode(packets),
            #[cfg(target_os = "windows")]
            Engine::D3d11va(d3d11va) => d3d11va.decode(packets),
            #[cfg(test)]
            Engine::Fake(fake) => fake.decode(packets),
        }
    }

    pub(crate) fn picture(&self) -> Option<Output<'_>> {
        match self {
            Engine::Software(software) => software.picture().map(Output::Planar),
            #[cfg(target_os = "linux")]
            Engine::Vaapi(vaapi) => vaapi.context.picture().map(Output::Vaapi),
            #[cfg(target_os = "linux")]
            Engine::Nvdec(nvdec) => nvdec.decoder.context.picture().map(Output::Nvdec),
            #[cfg(target_os = "windows")]
            Engine::D3d11va(d3d11va) => d3d11va.context.picture().map(Output::D3d11),
            #[cfg(test)]
            Engine::Fake(fake) => fake.software.picture().map(Output::Planar),
        }
    }
}

/// What the format and buffer setup of a hardware decoder need, and what they found: read and
/// written by FFmpeg's `get_format` and `get_buffer2` callbacks, on the decoding thread.
#[cfg(target_os = "linux")]
struct FormatSetup {
    /// The DRM format modifiers the decoder's surfaces are asked in; none for the driver's choice.
    modifiers: &'static [u64],
    /// Why the setup refused the stream for hardware, until the decode call that failed takes it.
    refused: Option<String>,
    /// Why the picture exceeded `MAX_PICTURE_SIZE` or its frames context's surfaces, until the
    /// decode call that failed takes it.
    oversized: Option<String>,
}

/// A decoder through VA-API: FFmpeg's decoder with the device's VA display, decoding into a frames
/// context of our own, in the device's layout, whose surfaces are made as they are first needed.
#[cfg(target_os = "linux")]
pub(crate) struct Vaapi {
    // Before `setup`: the context points at it until it is freed.
    context: Context,
    setup: OwnedSetup<FormatSetup>,
    name: String,
}

// SAFETY: the decoder's context, its frames and the setup it points at are owned by it alone and
// used from one thread at a time; the VA display serialises the driver calls made through it.
#[cfg(target_os = "linux")]
unsafe impl Send for Vaapi {}

#[cfg(target_os = "linux")]
impl Vaapi {
    fn open(codec: RecvCodec, va: &crate::video::ffi::Buffer, modifiers: &'static [u64]) -> Result<Vaapi, String> {
        let name = hardware_decoder(codec).ok_or_else(|| format!("no hardware decoder for {} here", codec.name()))?;
        let setup = OwnedSetup::new(FormatSetup { modifiers, refused: None, oversized: None });
        let decoder = vaapi_decoder(name)?;
        // SAFETY: the decoder's context is set up before it is opened, and freed by `Codec`'s drop
        // on every path, before `setup`, which it points at.
        let context = unsafe {
            let context = ff::avcodec_alloc_context3(decoder);
            if context.is_null() {
                return Err("avcodec_alloc_context3 failed".into());
            }
            let context = Codec(context);
            (*context.0).thread_count = 1;
            (*context.0).max_pixels = MAX_PICTURE_SIZE.pixels as i64;
            let low_delay: i32 = ff::AV_CODEC_FLAG_LOW_DELAY as _;
            (*context.0).flags |= low_delay;
            (*context.0).opaque = setup.as_ptr().cast();
            (*context.0).get_format = Some(get_format);
            (*context.0).get_buffer2 = Some(vaapi_get_buffer2);
            (*context.0).hw_device_ctx = va.new_ref();
            if (*context.0).hw_device_ctx.is_null() {
                return Err("av_buffer_ref failed".into());
            }
            check(ff::avcodec_open2(context.0, decoder, std::ptr::null_mut()), &format!("open decoder {}", name.to_string_lossy()))
                .map_err(|e| e.to_string())?;
            context
        };
        // A VP9 picture that names a reference of the size before a change is decoded wrongly, with
        // no error, by Mesa's VA driver on an AMD RX 7900 XTX, and so is every picture predicted
        // from it until the next key picture.
        let mut context = Context::new(codec, context)?;
        context.refuse_references_of_other_sizes();
        context.make_surfaces_at_each_size();
        Ok(Vaapi { context, setup, name: format!("{} (vaapi)", name.to_string_lossy()) })
    }

    fn info(&self) -> DecoderInfo {
        DecoderInfo { name: self.name.clone(), hardware: true }
    }

    fn decode<'a>(&mut self, packets: impl IntoIterator<Item = &'a [u8]>) -> Result<bool, DecodeError> {
        let setup = self.setup.as_ptr();
        // SAFETY: no FFmpeg call is running on this thread.
        unsafe {
            (*setup).refused = None;
            (*setup).oversized = None;
        }
        self.context.decode(
            packets,
            |frame| {
                if frame.format == ff::AVPixelFormat::AV_PIX_FMT_VAAPI as i32 {
                    Ok(())
                } else {
                    Err(DecodeError::Refused(format!("FFmpeg gave a {} picture in memory: it fell back to software", format_name(frame.format))))
                }
            },
            || {
                // SAFETY: called only after FFmpeg returned from send/receive, so `get_format` and
                // `get_buffer2` are not running; no `&mut` to the setup is live across the FFI
                // call.
                let setup = unsafe { &mut *setup };
                setup.oversized.take().map(DecodeError::Stream).or_else(|| setup.refused.take().map(DecodeError::Refused))
            },
        )
    }
}

/// FFmpeg's `get_format` of a VA-API decoder: VA-API surfaces from a frames context of our own,
/// made as they are first needed (FFmpeg makes a fixed pool's surfaces all at once) and asked in
/// the device's layout. Anything else is refused with `AV_PIX_FMT_NONE`, which fails the decode
/// call, never handed to FFmpeg's own software fallback: a picture over `MAX_PICTURE_SIZE`, a
/// stream the device cannot take, a surface format that is not 8-bit 4:2:0, a frames context that
/// cannot be made.
#[cfg(target_os = "linux")]
unsafe extern "C" fn get_format(context: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    use ff::AVPixelFormat::{AV_PIX_FMT_NONE, AV_PIX_FMT_NV12, AV_PIX_FMT_VAAPI};
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `FormatSetup`, and a list ended by AV_PIX_FMT_NONE.
    unsafe {
        let setup = &mut *((*context).opaque as *mut FormatSetup);
        if let Err(why) = check_context_size(&*context) {
            setup.oversized = Some(format!("{why} (at format setup)"));
            return AV_PIX_FMT_NONE;
        }
        let mut offered = false;
        let mut at = formats;
        while *at != AV_PIX_FMT_NONE {
            offered |= *at == AV_PIX_FMT_VAAPI;
            at = at.add(1);
        }
        let refuse = |setup: &mut FormatSetup, why: String| {
            setup.refused = Some(why);
            AV_PIX_FMT_NONE
        };
        if !offered {
            return refuse(setup, "the decoder offers no VA-API surfaces for the stream".into());
        }
        let mut frames = std::ptr::null_mut();
        let code = ff::avcodec_get_hw_frames_parameters(context, (*context).hw_device_ctx, AV_PIX_FMT_VAAPI, &mut frames);
        if code < 0 {
            return refuse(setup, format!("the driver does not decode the stream: {} ({code})", av_error(code)));
        }
        let frames = crate::video::ffi::Buffer(frames);
        let parameters = (*frames.0).data as *mut ff::AVHWFramesContext;
        if (*parameters).sw_format != AV_PIX_FMT_NV12 {
            return refuse(setup, format!("{} surfaces are not decoded here", format_name((*parameters).sw_format as i32)));
        }
        (*parameters).initial_pool_size = 0;
        // NV12 surfaces have even sizes; FFmpeg sizes them at the coded size, which VP9 and AV1
        // allow to be odd. The picture keeps its own size, and the surface is a pixel larger.
        (*parameters).width = ((*parameters).width + 1) & !1;
        (*parameters).height = ((*parameters).height + 1) & !1;
        if !setup.modifiers.is_empty() {
            crate::video::linux::va::ask_modifiers(parameters, setup.modifiers);
        }
        let code = ff::av_hwframe_ctx_init(frames.0);
        if code < 0 {
            return refuse(setup, format!("the decoder's surfaces cannot be made: {} ({code})", av_error(code)));
        }
        number_frames_context(&frames);
        ff::av_buffer_unref(&mut (*context).hw_frames_ctx);
        (*context).hw_frames_ctx = frames.into_raw();
        AV_PIX_FMT_VAAPI
    }
}

/// FFmpeg's `get_buffer2` of a VA-API decoder: refuses a picture larger than `MAX_PICTURE_SIZE` or
/// larger than the frames context's surfaces before the GPU is asked to decode it, and otherwise
/// delegates to `avcodec_default_get_buffer2`.
#[cfg(target_os = "linux")]
unsafe extern "C" fn vaapi_get_buffer2(
    context: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    flags: std::ffi::c_int,
) -> std::ffi::c_int {
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `FormatSetup`, and the frame it is about to take a buffer for.
    unsafe {
        match check_hardware_frame_buffer(&*context, &*frame) {
            Ok(()) => ff::avcodec_default_get_buffer2(context, frame, flags),
            Err(DecodeError::Stream(why)) => {
                let setup = &mut *((*context).opaque as *mut FormatSetup);
                setup.oversized = Some(format!("{why} (at buffer setup)"));
                ff::AVERROR_INVALIDDATA
            }
            Err(DecodeError::Refused(why) | DecodeError::Picture(why)) => {
                let setup = &mut *((*context).opaque as *mut FormatSetup);
                setup.refused = Some(format!("{why} (at buffer setup)"));
                ff::AVERROR_INVALIDDATA
            }
        }
    }
}

/// What the format and buffer setup of an NVDEC decoder found: read and written by FFmpeg's
/// `get_format` and `get_buffer2` callbacks, on the decoding thread.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct NvdecSetup {
    /// Why the setup refused the stream for hardware, until the decode call that failed takes it.
    refused: Option<String>,
    /// Why the picture exceeded `MAX_PICTURE_SIZE` or its frames context's surfaces, until the
    /// decode call that failed takes it.
    oversized: Option<String>,
    /// NVDEC was chosen: when FFmpeg asks again without it, its decoder could not be made.
    chosen: bool,
}

/// A decoder through NVDEC: FFmpeg's decoder with the CUDA device. Each picture comes out in memory
/// of the GPU's of its own, which the caller copies out of it.
#[cfg(target_os = "linux")]
pub(crate) struct Nvdec {
    // Before `_cuda`: the device goes to the thread that frees after its decoder.
    decoder: FreedElsewhere<NvdecDecoder>,
    _cuda: std::sync::Arc<Cuda>,
    name: String,
}

#[cfg(target_os = "linux")]
struct NvdecDecoder {
    // Before `setup`: the context points at it until it is freed.
    context: Context,
    setup: OwnedSetup<NvdecSetup>,
}

// SAFETY: the decoder's context, its frames and the setup it points at are owned by it alone and
// used from one thread at a time; FFmpeg makes the CUDA context current on the thread of each call.
#[cfg(target_os = "linux")]
unsafe impl Send for NvdecDecoder {}

#[cfg(target_os = "linux")]
impl Nvdec {
    fn open(codec: RecvCodec, device: &crate::video::linux::nvdec::NvdecDevice) -> Result<Nvdec, String> {
        let name = nvdec_decoder(codec).ok_or_else(|| format!("{} is not decoded through NVDEC here", codec.name()))?;
        let decoder = cuda_decoder(name)?;
        let cuda = device.cuda()?;
        let setup = OwnedSetup::new(NvdecSetup::default());
        // SAFETY: the decoder's context is set up before it is opened, and freed by `Codec`'s drop
        // on every path, before `setup`, which it points at.
        let context = unsafe {
            let context = ff::avcodec_alloc_context3(decoder);
            if context.is_null() {
                return Err("avcodec_alloc_context3 failed".into());
            }
            let context = Codec(context);
            (*context.0).thread_count = 1;
            (*context.0).max_pixels = MAX_PICTURE_SIZE.pixels as i64;
            let low_delay: i32 = ff::AV_CODEC_FLAG_LOW_DELAY as _;
            (*context.0).flags |= low_delay;
            (*context.0).opaque = setup.as_ptr().cast();
            (*context.0).get_format = Some(nvdec_get_format);
            (*context.0).get_buffer2 = Some(nvdec_get_buffer2);
            (*context.0).hw_device_ctx = cuda.context().new_ref();
            if (*context.0).hw_device_ctx.is_null() {
                return Err("av_buffer_ref failed".into());
            }
            check(ff::avcodec_open2(context.0, decoder, std::ptr::null_mut()), &format!("open decoder {}", name.to_string_lossy()))
                .map_err(|e| e.to_string())?;
            context
        };
        // FFmpeg names a VP9 reference to the driver by its index among the decoder's surfaces, and
        // makes a new decoder at every change of size: a reference left in the older one would be
        // read from the surface of that index in the new one.
        let mut context = Context::new(codec, context)?;
        context.refuse_references_of_other_sizes();
        let decoder = FreedElsewhere::new(NvdecDecoder { context, setup }, "NVDEC decoder", crate::video::linux::nvdec::freeing());
        Ok(Nvdec { decoder, _cuda: cuda, name: format!("{} (nvdec)", name.to_string_lossy()) })
    }

    fn info(&self) -> DecoderInfo {
        DecoderInfo { name: self.name.clone(), hardware: true }
    }

    fn decode<'a>(&mut self, packets: impl IntoIterator<Item = &'a [u8]>) -> Result<bool, DecodeError> {
        let setup = self.decoder.setup.as_ptr();
        // SAFETY: no FFmpeg call is running on this thread.
        unsafe {
            (*setup).refused = None;
            (*setup).oversized = None;
        }
        self.decoder.context.decode(
            packets,
            |frame| {
                if frame.format == ff::AVPixelFormat::AV_PIX_FMT_CUDA as i32 {
                    Ok(())
                } else {
                    Err(DecodeError::Refused(format!("FFmpeg gave a {} picture in memory: it fell back to software", format_name(frame.format))))
                }
            },
            || {
                // SAFETY: called only after FFmpeg returned from send/receive, so
                // `nvdec_get_format` and `nvdec_get_buffer2` are not running; no `&mut` to the setup
                // is live across the FFI call.
                let setup = unsafe { &mut *setup };
                setup.oversized.take().map(DecodeError::Stream).or_else(|| setup.refused.take().map(DecodeError::Refused))
            },
        )
    }
}

/// Whether NVDEC gives the pictures of the stream `context` describes as they were coded: 8-bit
/// 4:2:0 ones of an even size. An odd one, which VP9 allows, comes out wrong with no error (seen on
/// a GTX 1080 Ti): a last column a little off, and at an odd height a wrong last line and the chroma
/// off everywhere, which FFmpeg looks for right after an odd number of luma lines.
#[cfg(target_os = "linux")]
fn nvdec_takes(context: &ff::AVCodecContext) -> Result<(), String> {
    use ff::AVPixelFormat::{AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUVJ420P};
    let pictures = context.sw_pix_fmt;
    if pictures != AV_PIX_FMT_YUV420P && pictures != AV_PIX_FMT_YUVJ420P {
        return Err(format!("{} pictures are not decoded here", format_name(pictures as i32)));
    }
    let (width, height) = (context.coded_width, context.coded_height);
    if width % 2 != 0 || height % 2 != 0 {
        return Err(format!("{width}x{height} pictures, of an odd size, do not come out of NVDEC as they were coded"));
    }
    Ok(())
}

/// FFmpeg's `get_format` of an NVDEC decoder: pictures in the GPU's memory, whose frames contexts
/// FFmpeg makes itself. Anything else is refused with `AV_PIX_FMT_NONE`, which fails the decode call,
/// never handed to FFmpeg's own software fallback: a picture over `MAX_PICTURE_SIZE`, a stream NVDEC
/// is not offered for, one `nvdec_takes` refuses.
///
/// The driver's decoder is made by FFmpeg after this returns; when that fails (a codec or a size the
/// GPU does not decode), FFmpeg asks again without NVDEC, and the refusal says why.
#[cfg(target_os = "linux")]
unsafe extern "C" fn nvdec_get_format(context: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    use ff::AVPixelFormat::{AV_PIX_FMT_CUDA, AV_PIX_FMT_NONE};
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `NvdecSetup`, and a list ended by AV_PIX_FMT_NONE.
    unsafe {
        let setup = &mut *((*context).opaque as *mut NvdecSetup);
        if let Err(why) = check_context_size(&*context) {
            setup.oversized = Some(format!("{why} (at format setup)"));
            return AV_PIX_FMT_NONE;
        }
        let mut offered = false;
        let mut at = formats;
        while *at != AV_PIX_FMT_NONE {
            offered |= *at == AV_PIX_FMT_CUDA;
            at = at.add(1);
        }
        let chosen = std::mem::take(&mut setup.chosen);
        if !offered {
            let why = if chosen {
                "NVIDIA's driver made no decoder for the stream (its codec, profile or size)"
            } else {
                "NVDEC is not offered for the stream"
            };
            setup.refused = Some(why.into());
            return AV_PIX_FMT_NONE;
        }
        if let Err(why) = nvdec_takes(&*context) {
            setup.refused = Some(why);
            return AV_PIX_FMT_NONE;
        }
        setup.chosen = true;
        AV_PIX_FMT_CUDA
    }
}

/// FFmpeg's `get_buffer2` of an NVDEC decoder: refuses a picture larger than `MAX_PICTURE_SIZE` or
/// larger than the decoder's surfaces before the GPU is asked to decode it, and otherwise delegates
/// to `avcodec_default_get_buffer2`.
#[cfg(target_os = "linux")]
unsafe extern "C" fn nvdec_get_buffer2(
    context: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    flags: std::ffi::c_int,
) -> std::ffi::c_int {
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `NvdecSetup`, and the frame it is about to take a buffer for.
    unsafe {
        match check_hardware_frame_buffer(&*context, &*frame) {
            Ok(()) => ff::avcodec_default_get_buffer2(context, frame, flags),
            Err(DecodeError::Stream(why)) => {
                let setup = &mut *((*context).opaque as *mut NvdecSetup);
                setup.oversized = Some(format!("{why} (at buffer setup)"));
                ff::AVERROR_INVALIDDATA
            }
            Err(DecodeError::Refused(why) | DecodeError::Picture(why)) => {
                let setup = &mut *((*context).opaque as *mut NvdecSetup);
                setup.refused = Some(format!("{why} (at buffer setup)"));
                ff::AVERROR_INVALIDDATA
            }
        }
    }
}

/// Surfaces of a D3D11VA decoder's texture array beyond what FFmpeg asks for the codec's references
/// (1 + 16 for H264, 1 + 8 for VP9 and AV1): FFmpeg's own 3 base work surfaces, the picture the
/// decoder keeps until the next one is fed, and up to `DIRECT_SLICE_LEASES` (4) direct slices
/// leased straight to the same-device native video layer (Ruling 87).
#[cfg(target_os = "windows")]
const D3D11_SPARE_SURFACES: i32 = 4 + 4;

/// What the format and buffer setup of a D3D11VA decoder found: read and written by FFmpeg's
/// `get_format` and `get_buffer2` callbacks, on the decoding thread.
#[cfg(target_os = "windows")]
#[derive(Default)]
struct D3d11Setup {
    /// Why the setup refused the stream for hardware, until the decode call that failed takes it.
    refused: Option<String>,
    /// Why the picture exceeded `MAX_PICTURE_SIZE` or its frames context's surfaces, until the
    /// decode call that failed takes it.
    oversized: Option<String>,
    /// D3D11 textures were chosen and the frames context made: when FFmpeg asks again without
    /// them, the driver's decoder for the stream could not be made.
    chosen: bool,
}

/// A decoder through D3D11VA: FFmpeg's decoder with the device's D3D11VA context, decoding into a
/// texture array of a frames context of our own.
#[cfg(target_os = "windows")]
pub(crate) struct D3d11va {
    // Before `setup`: the context points at it until it is freed.
    context: Context,
    setup: OwnedSetup<D3d11Setup>,
    name: String,
}

// SAFETY: the decoder's context, its frames and the setup it points at are owned by it alone and
// used from one thread at a time; FFmpeg's lock of the device serialises its D3D11 calls with every
// other user of the immediate context.
#[cfg(target_os = "windows")]
unsafe impl Send for D3d11va {}

#[cfg(target_os = "windows")]
impl D3d11va {
    fn open(codec: RecvCodec, device: &crate::video::ffi::Buffer) -> Result<D3d11va, String> {
        let name = hardware_decoder(codec).ok_or_else(|| format!("no hardware decoder for {} here", codec.name()))?;
        let setup = OwnedSetup::new(D3d11Setup::default());
        let decoder = d3d11va_decoder(name)?;
        // SAFETY: the decoder's context is set up before it is opened, and freed by `Codec`'s drop
        // on every path, before `setup`, which it points at.
        let context = unsafe {
            let context = ff::avcodec_alloc_context3(decoder);
            if context.is_null() {
                return Err("avcodec_alloc_context3 failed".into());
            }
            let context = Codec(context);
            (*context.0).thread_count = 1;
            (*context.0).max_pixels = MAX_PICTURE_SIZE.pixels as i64;
            let low_delay: i32 = ff::AV_CODEC_FLAG_LOW_DELAY as _;
            (*context.0).flags |= low_delay;
            (*context.0).opaque = setup.as_ptr().cast();
            (*context.0).get_format = Some(d3d11_get_format);
            (*context.0).get_buffer2 = Some(d3d11_get_buffer2);
            (*context.0).hw_device_ctx = device.new_ref();
            if (*context.0).hw_device_ctx.is_null() {
                return Err("av_buffer_ref failed".into());
            }
            check(ff::avcodec_open2(context.0, decoder, std::ptr::null_mut()), &format!("open decoder {}", name.to_string_lossy()))
                .map_err(|e| e.to_string())?;
            context
        };
        // FFmpeg names a VP9 reference to the driver by its slice index in the texture array in
        // force, and makes a new array at every change of size: a reference left in an older array
        // would be read from the slice of that index in the new one.
        let mut context = Context::new(codec, context)?;
        context.refuse_references_of_other_sizes();
        context.make_surfaces_at_each_size();
        Ok(D3d11va { context, setup, name: format!("{} (d3d11va)", name.to_string_lossy()) })
    }

    fn info(&self) -> DecoderInfo {
        DecoderInfo { name: self.name.clone(), hardware: true }
    }

    fn decode<'a>(&mut self, packets: impl IntoIterator<Item = &'a [u8]>) -> Result<bool, DecodeError> {
        let setup = self.setup.as_ptr();
        // SAFETY: no FFmpeg call is running on this thread.
        unsafe {
            (*setup).refused = None;
            (*setup).oversized = None;
        }
        self.context.decode(
            packets,
            |frame| {
                if frame.format == ff::AVPixelFormat::AV_PIX_FMT_D3D11 as i32 {
                    Ok(())
                } else {
                    Err(DecodeError::Refused(format!("FFmpeg gave a {} picture in memory: it fell back to software", format_name(frame.format))))
                }
            },
            || {
                // SAFETY: called only after FFmpeg returned from send/receive, so
                // `d3d11_get_format` and `d3d11_get_buffer2` are not running; no `&mut` to the
                // setup is live across the FFI call.
                let setup = unsafe { &mut *setup };
                setup.oversized.take().map(DecodeError::Stream).or_else(|| setup.refused.take().map(DecodeError::Refused))
            },
        )
    }
}

/// FFmpeg's `get_format` of a D3D11VA decoder: D3D11 textures (FFmpeg's `AV_PIX_FMT_D3D11`, never
/// the older `AV_PIX_FMT_D3D11VA_VLD`) from a frames context of our own. FFmpeg's D3D11VA decoder
/// decodes into one texture array whose slices it makes all at once and makes an output view of
/// each when the decoder is made, so the array is fixed in size: as large as the codec's references
/// need, with `D3D11_SPARE_SURFACES` more. Anything else is refused with `AV_PIX_FMT_NONE`, which
/// fails the decode call, never handed to FFmpeg's own software fallback: a picture over
/// `MAX_PICTURE_SIZE`, a stream the driver cannot take, a surface format that is not 8-bit 4:2:0,
/// a frames context that cannot be made.
///
/// The driver's decoder is made by FFmpeg after this returns; when that fails (no profile for the
/// stream, a size the driver refuses), FFmpeg asks again without D3D11, and the refusal says why.
#[cfg(target_os = "windows")]
unsafe extern "C" fn d3d11_get_format(context: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    use ff::AVPixelFormat::{AV_PIX_FMT_D3D11, AV_PIX_FMT_NONE, AV_PIX_FMT_NV12};
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `D3d11Setup`, and a list ended by AV_PIX_FMT_NONE.
    unsafe {
        let setup = &mut *((*context).opaque as *mut D3d11Setup);
        if let Err(why) = check_context_size(&*context) {
            setup.oversized = Some(format!("{why} (at format setup)"));
            return AV_PIX_FMT_NONE;
        }
        let mut offered = false;
        let mut at = formats;
        while *at != AV_PIX_FMT_NONE {
            offered |= *at == AV_PIX_FMT_D3D11;
            at = at.add(1);
        }
        let chosen = std::mem::take(&mut setup.chosen);
        let refuse = |setup: &mut D3d11Setup, why: String| {
            setup.refused = Some(why);
            AV_PIX_FMT_NONE
        };
        if !offered {
            let why = if chosen {
                "the driver has no decoder for the stream (its profile, size or output format)"
            } else {
                "the decoder offers no D3D11 textures for the stream"
            };
            return refuse(setup, why.into());
        }
        // FFmpeg's parameters align the size for the driver (16, AV1 128), so the texture is even,
        // and give the decoder's binding. Try adding `D3D11_BIND_SHADER_RESOURCE` for Tier 3 SRV
        // sampling (Phase 0 confirmed both Intel UHD 620 and Quadro P500 accept the combo), and
        // fall back to a fresh frames context with default `D3D11_BIND_DECODER` alone if rejected.
        let init_frames = |with_srv: bool| -> Result<(crate::video::ffi::Buffer, i32, i32, i32), String> {
            let mut frames = std::ptr::null_mut();
            let code = ff::avcodec_get_hw_frames_parameters(context, (*context).hw_device_ctx, AV_PIX_FMT_D3D11, &mut frames);
            if code < 0 {
                return Err(format!("the driver does not decode the stream: {} ({code})", av_error(code)));
            }
            let frames = crate::video::ffi::Buffer(frames);
            let parameters = (*frames.0).data as *mut ff::AVHWFramesContext;
            if (*parameters).sw_format != AV_PIX_FMT_NV12 {
                return Err(format!("{} surfaces are not decoded here", format_name((*parameters).sw_format as i32)));
            }
            (*parameters).initial_pool_size += D3D11_SPARE_SURFACES;
            let slices = (*parameters).initial_pool_size;
            let (width, height) = ((*parameters).width, (*parameters).height);
            if with_srv {
                let d3d11_frames = (*parameters).hwctx as *mut ff::AVD3D11VAFramesContext;
                (*d3d11_frames).BindFlags |= ::windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32;
            }
            let code = ff::av_hwframe_ctx_init(frames.0);
            if code < 0 {
                return Err(format!("the decoder's {slices} textures cannot be made: {} ({code})", av_error(code)));
            }
            Ok((frames, slices, width, height))
        };
        let (frames, slices, width, height) = match init_frames(true) {
            Ok(ok) => ok,
            Err(first) => {
                tracing::debug!(error = %first, "D3D11VA frames with DECODER|SHADER_RESOURCE failed; retrying DECODER alone");
                match init_frames(false) {
                    Ok(ok) => ok,
                    Err(why) => return refuse(setup, why),
                }
            }
        };
        tracing::debug!(
            slices,
            width,
            height,
            "the D3D11VA decoder's texture array"
        );
        number_frames_context(&frames);
        ff::av_buffer_unref(&mut (*context).hw_frames_ctx);
        (*context).hw_frames_ctx = frames.into_raw();
        setup.chosen = true;
        AV_PIX_FMT_D3D11
    }
}

/// FFmpeg's `get_buffer2` of a D3D11VA decoder: refuses a picture larger than `MAX_PICTURE_SIZE` or
/// larger than the frames context's surfaces before the GPU is asked to decode it, and otherwise
/// delegates to `avcodec_default_get_buffer2`.
#[cfg(target_os = "windows")]
unsafe extern "C" fn d3d11_get_buffer2(
    context: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    flags: std::ffi::c_int,
) -> std::ffi::c_int {
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the
    // decoder's `D3d11Setup`, and the frame it is about to take a buffer for.
    unsafe {
        match check_hardware_frame_buffer(&*context, &*frame) {
            Ok(()) => ff::avcodec_default_get_buffer2(context, frame, flags),
            Err(DecodeError::Stream(why)) => {
                let setup = &mut *((*context).opaque as *mut D3d11Setup);
                setup.oversized = Some(format!("{why} (at buffer setup)"));
                ff::AVERROR_INVALIDDATA
            }
            Err(DecodeError::Refused(why) | DecodeError::Picture(why)) => {
                let setup = &mut *((*context).opaque as *mut D3d11Setup);
                setup.refused = Some(format!("{why} (at buffer setup)"));
                ff::AVERROR_INVALIDDATA
            }
        }
    }
}

/// What a fake hardware decoder does, for tests of the policy without a GPU: a software decoder
/// underneath, which says it is hardware and fails as it is told.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct TestHardware {
    /// It cannot be opened.
    pub(crate) refuse_open: std::sync::atomic::AtomicBool,
    /// Its format setup refuses the stream, at the next picture.
    pub(crate) refuse_stream: std::sync::atomic::AtomicBool,
    /// Every picture fed fails.
    pub(crate) fail: std::sync::atomic::AtomicBool,
    /// The next picture fed, in hardware or in software, waits this many ms first.
    pub(crate) stall_ms: std::sync::atomic::AtomicU64,
    /// The next picture fed panics inside the decoder worker thread (tests `catch_unwind`).
    pub(crate) panic_once: std::sync::atomic::AtomicBool,
    /// Every picture fed gives none.
    pub(crate) swallow: std::sync::atomic::AtomicBool,
    /// Every picture's surface fails to be made ready, in hardware or in software.
    pub(crate) fail_surface: std::sync::atomic::AtomicBool,
    /// The DRM format modifier reported for exported fake hardware surfaces (0 = LINEAR).
    pub(crate) export_modifier: std::sync::atomic::AtomicU64,
    /// How many times a fake hardware decoder was asked to open.
    pub(crate) open_attempts: std::sync::atomic::AtomicUsize,
    /// A decoder opened while this is set behaves as FFmpeg's D3D11VA decoder is read to: each new
    /// picture size makes a new set of surfaces, and the pictures still held as references, left
    /// in the old set, read as blank (a new texture's slices before anything is decoded into them),
    /// with no error.
    pub(crate) lose_references_on_size_change: std::sync::atomic::AtomicBool,
    /// The pictures of a decoder opened while this is set refer to a frames context, a new one
    /// each time FFmpeg asks for the format, as a hardware decoder's pictures do.
    pub(crate) frames_contexts: std::sync::atomic::AtomicBool,
    /// A decoder opened while this is set behaves as FFmpeg's AV1 decoder does on a GPU: its
    /// surfaces are made at its first picture, of the size the stream's sequence header gives, and
    /// made again only when it is told to; a picture larger than they are is refused.
    pub(crate) keep_surfaces: std::sync::atomic::AtomicBool,
    /// How many times such decoders made their surfaces.
    pub(crate) surfaces_made: std::sync::atomic::AtomicUsize,
    /// Freeing a decoder takes this many ms, and none is opened meanwhile, as NVIDIA's driver has
    /// it: the free holds `driver`, which an open takes.
    pub(crate) free_ms: std::sync::atomic::AtomicU64,
    pub(crate) driver: std::sync::Mutex<()>,
    /// The name of the thread each free ended on.
    pub(crate) freed_on: std::sync::Mutex<Vec<String>>,
    /// Where the decoders are freed, as NVDEC's are.
    #[cfg(target_os = "linux")]
    freeing: std::sync::OnceLock<crate::video::linux::nvdec::Freeing>,
}

#[cfg(all(test, target_os = "linux"))]
impl TestHardware {
    pub(crate) fn freeing(&self) -> &crate::video::linux::nvdec::Freeing {
        self.freeing.get_or_init(crate::video::linux::nvdec::Freeing::start)
    }
}

#[cfg(test)]
pub(crate) struct Fake {
    // Before `_surfaces`: the context points at them until it is freed.
    software: Software,
    _surfaces: Option<OwnedSetup<FakeSurfaces>>,
    /// It keeps its surfaces (`TestHardware::keep_surfaces`), and their size once they are made.
    keeps_surfaces: bool,
    kept: Option<(u32, u32)>,
    test: std::sync::Arc<TestHardware>,
}

// SAFETY: the decoder, its context and the surface sets it points at are owned by it alone and used
// from one thread at a time.
#[cfg(test)]
unsafe impl Send for Fake {}

#[cfg(test)]
impl Drop for Fake {
    fn drop(&mut self) {
        let driver = self.test.driver.lock().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(self.test.free_ms.load(std::sync::atomic::Ordering::Acquire)));
        drop(driver);
        self.test.freed_on.lock().unwrap().push(std::thread::current().name().unwrap_or_default().to_owned());
    }
}

/// The surface sets of a fake hardware decoder that loses its references at a size change, or whose
/// pictures refer to a frames context: read and written by its `get_format` and `get_buffer2`, on
/// the decoding thread.
#[cfg(test)]
struct FakeSurfaces {
    /// The software decoder's own setup, where a picture over `MAX_PICTURE_SIZE` is recorded.
    software: *mut SoftwareSetup,
    /// The pictures of the sets before are blanked at a size change.
    loses_references: bool,
    /// The pictures refer to a frames context, `frames` once there is one.
    frames_contexts: bool,
    frames: Option<crate::video::ffi::Buffer>,
    /// Sets made so far: one at the first picture, one more at each change of size.
    sets: u32,
    /// A reference of our own to each buffer of a picture made, with the set it was made in, for
    /// as long as the decoder may still read it.
    held: Vec<(u32, *mut ff::AVBufferRef)>,
}

#[cfg(test)]
impl Drop for FakeSurfaces {
    fn drop(&mut self) {
        for (_, mut buffer) in self.held.drain(..) {
            // SAFETY: each is a reference of our own, taken in `fake_get_buffer2`.
            unsafe { ff::av_buffer_unref(&mut buffer) };
        }
    }
}

/// A frames context with nothing behind it, for pictures that only say which one they are of: its
/// memory is FFmpeg's, all zero but for its number.
#[cfg(test)]
fn fake_frames_context() -> Option<crate::video::ffi::Buffer> {
    // SAFETY: plain allocation; the buffer is large enough for the context, which is valid when
    // all zero.
    unsafe {
        let buffer = ff::av_buffer_allocz(std::mem::size_of::<ff::AVHWFramesContext>());
        if buffer.is_null() {
            return None;
        }
        let frames = crate::video::ffi::Buffer(buffer);
        number_frames_context(&frames);
        Some(frames)
    }
}

/// `get_format` of a fake hardware decoder: FFmpeg asks for the format again at each new picture
/// size, and a hardware decoder then makes a new frames context. For one that loses its references
/// at a size change the pictures held from the sets before are blanked, as the slices a D3D11VA
/// driver reads them from in the new texture array would be.
#[cfg(test)]
unsafe extern "C" fn fake_get_format(context: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the fake's
    // `FakeSurfaces`, and a list ended by AV_PIX_FMT_NONE; the buffers held are our own references.
    unsafe {
        let surfaces = &mut *((*context).opaque as *mut FakeSurfaces);
        if let Err(why) = check_context_size(&*context) {
            (*surfaces.software).oversized = Some(format!("{why} (at format setup)"));
            return ff::AVPixelFormat::AV_PIX_FMT_NONE;
        }
        if surfaces.frames_contexts {
            surfaces.frames = fake_frames_context();
            if surfaces.frames.is_none() {
                return ff::AVPixelFormat::AV_PIX_FMT_NONE;
            }
        }
        surfaces.sets += 1;
        let newest = surfaces.sets;
        surfaces.held.retain_mut(|(set, buffer)| {
            if *set == newest {
                return true;
            }
            std::ptr::write_bytes((**buffer).data, 0, (**buffer).size);
            ff::av_buffer_unref(buffer);
            false
        });
        ff::avcodec_default_get_format(context, formats)
    }
}

/// `get_buffer2` of a fake hardware decoder: FFmpeg's own buffer, with a new reference to the
/// frames context when there is one, as `av_hwframe_get_buffer` gives each picture. For a decoder
/// that loses its references at a size change a reference to the buffer is kept with the set it was
/// made in; those the decoder no longer holds are let go.
#[cfg(test)]
unsafe extern "C" fn fake_get_buffer2(context: *mut ff::AVCodecContext, frame: *mut ff::AVFrame, flags: std::ffi::c_int) -> std::ffi::c_int {
    // SAFETY: FFmpeg calls this on the decoding thread with its context, whose opaque is the fake's
    // `FakeSurfaces`, and the frame it is about to take a buffer for; the buffers held are our own
    // references.
    unsafe {
        let code = ff::avcodec_default_get_buffer2(context, frame, flags);
        if code < 0 {
            return code;
        }
        let surfaces = &mut *((*context).opaque as *mut FakeSurfaces);
        if let Some(frames) = &surfaces.frames {
            (*frame).hw_frames_ctx = frames.new_ref();
        }
        if !surfaces.loses_references {
            return code;
        }
        surfaces.held.retain_mut(|(_, buffer)| {
            if ff::av_buffer_get_ref_count(*buffer) > 1 {
                return true;
            }
            ff::av_buffer_unref(buffer);
            false
        });
        for &buffer in (*frame).buf.iter().filter(|b| !b.is_null()) {
            let own = ff::av_buffer_ref(buffer);
            if own.is_null() {
                ff::av_frame_unref(frame);
                return ff::AVERROR(ff::ENOMEM);
            }
            surfaces.held.push((surfaces.sets, own));
        }
        code
    }
}

#[cfg(test)]
impl Fake {
    fn open(codec: RecvCodec, test: std::sync::Arc<TestHardware>) -> Result<Fake, String> {
        test.open_attempts.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if test.refuse_open.load(std::sync::atomic::Ordering::Acquire) {
            return Err("the fake hardware decoder refuses to open".into());
        }
        drop(test.driver.lock().unwrap());
        let mut software = Software::open(codec)?;
        let loses_references = test.lose_references_on_size_change.load(std::sync::atomic::Ordering::Acquire);
        if loses_references {
            // As the hardware decoders that lose their references at a change of size do.
            software.context.refuse_references_of_other_sizes();
        }
        let frames_contexts = test.frames_contexts.load(std::sync::atomic::Ordering::Acquire);
        let surfaces = (loses_references || frames_contexts).then(|| {
            let surfaces = OwnedSetup::new(FakeSurfaces {
                software: software.setup.as_ptr(),
                loses_references,
                frames_contexts,
                frames: None,
                sets: 0,
                held: Vec::new(),
            });
            let context = software.context.codec.0;
            // SAFETY: no picture has been fed; `surfaces` outlives the context (declared after
            // `software` in `Fake`), and its `software` points at the decoder's own setup, freed
            // after the context too.
            unsafe {
                (*context).opaque = surfaces.as_ptr().cast();
                (*context).get_format = Some(fake_get_format);
                (*context).get_buffer2 = Some(fake_get_buffer2);
            }
            surfaces
        });
        let keeps_surfaces = test.keep_surfaces.load(std::sync::atomic::Ordering::Acquire);
        if keeps_surfaces {
            // As the hardware decoders that keep their surfaces do.
            software.context.make_surfaces_at_each_size();
        }
        Ok(Fake { software, _surfaces: surfaces, keeps_surfaces, kept: None, test })
    }

    fn info(&self) -> DecoderInfo {
        DecoderInfo { name: format!("{} (fake)", self.software.name.to_string_lossy()), hardware: true }
    }

    fn decode<'a>(&mut self, packets: impl IntoIterator<Item = &'a [u8]>) -> Result<bool, DecodeError> {
        use std::sync::atomic::Ordering;
        if self.test.refuse_stream.swap(false, Ordering::AcqRel) {
            return Err(DecodeError::Refused("the fake hardware decoder refuses the stream".into()));
        }
        if self.test.fail.load(Ordering::Acquire) {
            return Err(DecodeError::Picture("the fake hardware decoder fails as told".into()));
        }
        if self.test.swallow.load(Ordering::Acquire) {
            return Ok(false);
        }
        if !self.keeps_surfaces {
            return self.software.decode(packets);
        }
        let packets: Vec<&[u8]> = packets.into_iter().collect();
        let decoded = self.software.decode(packets.iter().copied())?;
        let told = std::mem::take(&mut self.software.context.told_to_make_surfaces);
        if (told || self.kept.is_none())
            && let Some(size) = packets.iter().find_map(|packet| av1_sequence_size(packet))
        {
            self.kept = Some(size);
            self.test.surfaces_made.fetch_add(1, Ordering::AcqRel);
        }
        if let (Some(picture), Some((width, height))) = (self.software.picture(), self.kept) {
            check_hardware_buffer_size(picture.width as u32, picture.height as u32, width, height)?;
        }
        Ok(decoded)
    }
}

/// Whether a test asks every picture's surface to fail.
#[cfg(test)]
pub(crate) fn test_surface_fails(device: &GpuDevice) -> bool {
    matches!(device.kind(), Kind::Memory(Some(test)) if test.fail_surface.load(std::sync::atomic::Ordering::Acquire))
}

/// The exported layout modifier reported for a fake hardware picture, when the test device has a
/// fake hardware decoder.
#[cfg(test)]
pub(crate) fn test_export_modifier(device: &GpuDevice) -> Option<u64> {
    match device.kind() {
        Kind::Memory(Some(test)) => Some(test.export_modifier.load(std::sync::atomic::Ordering::Acquire)),
        _ => None,
    }
}

/// A stall a test asked for, taken once, in whichever decoder is in use.
#[cfg(test)]
pub(crate) fn test_stall(device: &GpuDevice) {
    if let Kind::Memory(Some(test)) = device.kind() {
        if test.panic_once.swap(false, std::sync::atomic::Ordering::AcqRel) {
            panic!("boom from test decoder worker");
        }
        let ms = test.stall_ms.swap(0, std::sync::atomic::Ordering::AcqRel);
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::decode::tests::{clip, ivf_frames};

    /// Hand-built AV1 `OBU_SEQUENCE_HEADER` with `reduced_still_picture_header = 1` and a non-zero
    /// `seq_level_idx[0]` (0b10101), declaring `width` by `height` in 16-bit size fields.
    fn av1_reduced_still_seq_obu(width: u32, height: u32) -> Vec<u8> {
        let mut bits = Vec::new();
        let mut push = |value: u32, count: usize| {
            for shift in (0..count).rev() {
                bits.push(((value >> shift) & 1) as u8);
            }
        };
        push(0, 3); // seq_profile
        push(1, 1); // still_picture
        push(1, 1); // reduced_still_picture_header
        push(0b10101, 5); // seq_level_idx[0]
        push(15, 4); // frame_width_bits_minus_1 -> 16 bits
        push(15, 4); // frame_height_bits_minus_1 -> 16 bits
        push(width - 1, 16); // max_frame_width_minus_1
        push(height - 1, 16); // max_frame_height_minus_1
        let mut payload = vec![0u8; bits.len().div_ceil(8)];
        for (i, bit) in bits.into_iter().enumerate() {
            payload[i / 8] |= bit << (7 - (i % 8));
        }
        // OBU header: forbidden=0, type=1 (OBU_SEQUENCE_HEADER), extension=0, has_size=1, reserved=0.
        let mut obu = vec![0x0a, payload.len() as u8];
        obu.extend_from_slice(&payload);
        obu
    }

    /// The start of a VP9 frame's uncompressed header, written bit by bit (profile 0), with a few
    /// bytes after it as the rest of a frame would have.
    struct Vp9Header(Vec<u8>);

    impl Vp9Header {
        /// `frame_marker`, profile 0, `show_existing_frame` 0, then `frame_type`, `show_frame`,
        /// `error_resilient_mode`.
        fn new(key: bool, show_frame: bool, error_resilient: bool) -> Vp9Header {
            Vp9Header(Vec::new()).put(2, 2).put(0, 2).put(0, 1).put(u32::from(!key), 1).put(u32::from(show_frame), 1).put(u32::from(error_resilient), 1)
        }

        fn put(mut self, value: u32, bits: usize) -> Vp9Header {
            for shift in (0..bits).rev() {
                self.0.push(((value >> shift) & 1) as u8);
            }
            self
        }

        fn sync_code(self) -> Vp9Header {
            self.put(0x49, 8).put(0x83, 8).put(0x42, 8)
        }

        fn size(self, (width, height): (u32, u32)) -> Vp9Header {
            self.put(width - 1, 16).put(height - 1, 16)
        }

        fn bytes(&self) -> Vec<u8> {
            let mut out = vec![0u8; self.0.len().div_ceil(8) + 8];
            for (i, &bit) in self.0.iter().enumerate() {
                out[i / 8] |= bit << (7 - (i % 8));
            }
            out
        }
    }

    /// A shown key frame of `size` (colour space BT.709, limited range).
    fn vp9_key(size: (u32, u32)) -> Vec<u8> {
        Vp9Header::new(true, true, false).sync_code().put(2, 3).put(0, 1).size(size).bytes()
    }

    /// A hidden intra-only frame of `size` that the slots of `refresh` take.
    fn vp9_intra_only(refresh: u8, size: (u32, u32)) -> Vec<u8> {
        Vp9Header::new(false, false, false).put(1, 1).put(0, 2).sync_code().put(u32::from(refresh), 8).size(size).bytes()
    }

    /// A shown inter frame predicted from the slots `refs`, its size given or that of `refs[n]`,
    /// that the slots of `refresh` take.
    fn vp9_inter(refresh: u8, refs: [u32; 3], size: Result<(u32, u32), usize>) -> Vec<u8> {
        let mut header = Vp9Header::new(false, true, false).put(0, 2).put(u32::from(refresh), 8);
        for slot in refs {
            header = header.put(slot, 3).put(0, 1);
        }
        header = match size {
            Ok(size) => header.put(0, 3).size(size),
            Err(n) => (0..=n).fold(header, |header, at| header.put(u32::from(at == n), 1)),
        };
        header.bytes()
    }

    /// A frame that shows the picture of `slot` again.
    fn vp9_show_existing(slot: u32) -> Vec<u8> {
        Vp9Header(Vec::new()).put(2, 2).put(0, 2).put(1, 1).put(slot, 3).bytes()
    }

    /// The model after `frames`, each fed as a packet of its own; panics at a refusal.
    fn vp9_model(frames: &[Vec<u8>]) -> Vp9References {
        frames.iter().fold(Vp9References::default(), |model, frame| model.after(frame).expect("no refusal"))
    }

    const SMALL: (u32, u32) = (320, 180);
    const LARGE: (u32, u32) = (640, 360);

    #[test]
    fn the_vp9_header_reader_takes_each_kind_of_frame_and_what_it_says_of_the_slots() {
        assert_eq!(vp9_frame(&vp9_key(SMALL)), Some(Vp9Frame::Key { size: SMALL }));
        assert_eq!(vp9_keyframe_size(&vp9_key(SMALL)), Some(SMALL));
        assert_eq!(vp9_frame(&vp9_intra_only(0b0000_0110, LARGE)), Some(Vp9Frame::IntraOnly { refresh: 0b0000_0110, size: LARGE }));
        assert_eq!(vp9_keyframe_size(&vp9_intra_only(0b0000_0110, LARGE)), None);
        assert_eq!(
            vp9_frame(&vp9_inter(0b1000_0001, [0, 3, 7], Ok(LARGE))),
            Some(Vp9Frame::Inter { refresh: 0b1000_0001, refs: [0, 3, 7], size: Vp9Size::Given(640, 360) })
        );
        for n in 0..3 {
            assert_eq!(
                vp9_frame(&vp9_inter(1, [5, 6, 7], Err(n))),
                Some(Vp9Frame::Inter { refresh: 1, refs: [5, 6, 7], size: Vp9Size::OfReference(n) })
            );
        }
        assert_eq!(vp9_frame(&vp9_show_existing(4)), Some(Vp9Frame::ShowExisting));
        assert_eq!(vp9_frame(&[0x00, 0x00]), None, "no frame marker");
        assert_eq!(vp9_frame(&vp9_key(SMALL)[..4]), None, "cut short before the size");
    }

    #[test]
    fn a_vp9_key_picture_fills_every_slot_and_names_none_even_at_a_new_size() {
        let model = vp9_model(&[vp9_key(SMALL), vp9_inter(0xff, [0, 0, 0], Ok(SMALL)), vp9_key(LARGE)]);
        assert_eq!(model.size, Some(LARGE));
        assert!(model.slots.iter().all(|slot| *slot == Some((model.set, LARGE))), "{model:?}");
        // Each slot can be named after it, none could before the first key picture.
        assert!(model.after(&vp9_inter(0, [1, 4, 7], Ok(LARGE))).is_ok());
        assert!(Vp9References::default().after(&vp9_inter(0, [0, 0, 0], Ok(SMALL))).is_err());
    }

    #[test]
    fn a_vp9_picture_naming_any_of_its_three_references_from_before_a_change_of_size_is_refused() {
        // Slots 0 to 3 hold the small key picture, 4 to 7 a large intra-only picture after it.
        let model = vp9_model(&[vp9_key(SMALL), vp9_intra_only(0xf0, LARGE)]);
        assert!(model.after(&vp9_inter(1, [4, 5, 6], Ok(LARGE))).is_ok());
        for refs in [[0, 5, 6], [4, 1, 6], [4, 5, 2]] {
            let why = model.after(&vp9_inter(1, refs, Ok(LARGE))).unwrap_err();
            assert!(why.contains("320x180 picture is in surfaces made before the last change of size"), "{why}");
        }
        // Back at the small size, the small pictures are still of an older set of surfaces than
        // the one made for this frame.
        let why = model.after(&vp9_inter(1, [0, 1, 2], Ok(SMALL))).unwrap_err();
        assert!(why.contains("a 320x180 VP9 picture names reference slot 0"), "{why}");
    }

    #[test]
    fn a_vp9_picture_of_an_unchanged_size_naming_a_reference_from_an_older_set_of_surfaces_is_refused() {
        // A small key picture in every slot, a large intra-only one in slot 1, then a small
        // intra-only one in slot 2: three sets of surfaces, two of them for the small size.
        let model = vp9_model(&[vp9_key(SMALL), vp9_intra_only(0b0000_0010, LARGE), vp9_intra_only(0b0000_0100, SMALL)]);
        assert!(model.after(&vp9_inter(0, [2, 2, 2], Ok(SMALL))).is_ok());
        let why = model.after(&vp9_inter(0, [2, 0, 2], Ok(SMALL))).unwrap_err();
        assert!(why.contains("names reference slot 0, whose 320x180 picture"), "{why}");
    }

    #[test]
    fn only_the_slots_of_refresh_frame_flags_take_a_vp9_picture() {
        let model = vp9_model(&[vp9_key(SMALL), vp9_intra_only(0b0000_0001, LARGE), vp9_inter(0b1000_0000, [0, 0, 0], Ok(LARGE))]);
        let large = Some((model.set, LARGE));
        assert_eq!(model.slots[0], large);
        assert_eq!(model.slots[7], large);
        assert!(model.slots[1..7].iter().all(|slot| slot.is_some_and(|(set, size)| set != model.set && size == SMALL)), "{model:?}");
        // An inter picture that refreshes nothing changes no slot.
        assert_eq!(model.after(&vp9_inter(0, [0, 7, 0], Ok(LARGE))).unwrap().slots, model.slots);
    }

    #[test]
    fn a_vp9_picture_that_takes_its_size_from_a_reference_is_of_that_references_size() {
        // Slot 3 holds a large picture: a picture of its size after it is no change of size.
        let model = vp9_model(&[vp9_key(SMALL), vp9_intra_only(0b0000_1000, LARGE)]);
        let after = model.after(&vp9_inter(0b0000_1000, [3, 3, 3], Err(0))).unwrap();
        assert_eq!((after.size, after.set), (Some(LARGE), model.set));
        // Taking the small size from slot 0 is a change of size, and slot 3 is then of the old set.
        assert!(model.after(&vp9_inter(0, [0, 3, 0], Err(0))).is_err());
        assert!(model.after(&vp9_inter(0, [0, 0, 0], Err(2))).is_err());
    }

    #[test]
    fn showing_an_existing_vp9_picture_again_changes_no_slot_and_names_no_reference() {
        let model = vp9_model(&[vp9_key(SMALL), vp9_intra_only(0b0000_0001, LARGE)]);
        assert_eq!(model.after(&vp9_show_existing(5)).unwrap(), model);
    }

    #[test]
    fn a_hidden_frame_and_the_frame_after_it_in_one_vp9_superframe_are_taken_in_order() {
        let superframe = |frames: &[&[u8]]| {
            let marker = 0xc0 | (1 << 3) | (frames.len() as u8 - 1);
            let mut out: Vec<u8> = frames.concat();
            out.push(marker);
            for frame in frames {
                out.extend_from_slice(&(frame.len() as u16).to_le_bytes());
            }
            out.push(marker);
            out
        };
        let model = vp9_model(&[vp9_key(SMALL)]);
        // A large intra-only frame into slot 1, then a picture predicted from it alone: fine.
        let good = superframe(&[&vp9_intra_only(0b0000_0010, LARGE), &vp9_inter(0, [1, 1, 1], Ok(LARGE))]);
        assert_eq!(vp9_frames(&good).unwrap().len(), 2);
        assert_eq!(model.after(&good).unwrap().size, Some(LARGE));
        // The same with the second frame naming slot 0 too: refused.
        let bad = superframe(&[&vp9_intra_only(0b0000_0010, LARGE), &vp9_inter(0, [1, 0, 1], Ok(LARGE))]);
        assert!(model.after(&bad).is_err());
        // An index whose sizes run past the packet is not read as frames.
        let mut broken = good.clone();
        let at = broken.len() - 5;
        broken[at] = 0xff;
        assert_eq!(vp9_frames(&broken), None);
    }

    #[test]
    fn after_a_flush_or_an_unreadable_vp9_header_no_reference_is_trusted_until_a_key_picture() {
        let mut model = vp9_model(&[vp9_key(SMALL)]);
        let unreadable = model.after(&[0x00, 0x01, 0x02]).unwrap();
        assert!(unreadable.after(&vp9_inter(0, [0, 0, 0], Ok(SMALL))).is_err());
        assert!(unreadable.after(&vp9_key(SMALL)).unwrap().after(&vp9_inter(0, [0, 0, 0], Ok(SMALL))).is_ok());
        model.forget();
        assert!(model.after(&vp9_inter(0, [0, 0, 0], Ok(SMALL))).unwrap_err().contains("holds no picture"));
        assert!(model.after(&vp9_key(SMALL)).unwrap().after(&vp9_inter(0, [0, 0, 0], Ok(SMALL))).is_ok());
    }

    #[test]
    fn av1_reduced_still_picture_sequence_header_reports_its_size_and_refuses_oversized() {
        let ok = av1_reduced_still_seq_obu(1920, 1080);
        assert_eq!(av1_sequence_size(&ok), Some((1920, 1080)));
        assert!(check_packet_size(RecvCodec::Av1, &ok).is_ok());

        let wide = av1_reduced_still_seq_obu(8208, 64);
        assert_eq!(av1_sequence_size(&wide), Some((8208, 64)));
        assert!(matches!(check_packet_size(RecvCodec::Av1, &wide), Err(DecodeError::Stream(_))));

        let big = av1_reduced_still_seq_obu(8192, 4336);
        assert_eq!(av1_sequence_size(&big), Some((8192, 4336)));
        assert!(matches!(check_packet_size(RecvCodec::Av1, &big), Err(DecodeError::Stream(_))));
    }

    fn exercise_parsers(buf: &[u8]) {
        let _ = av1_sequence_size(buf);
        let _ = vp9_keyframe_size(buf);
        let _ = check_packet_size(RecvCodec::Av1, buf);
        let _ = check_packet_size(RecvCodec::Vp9, buf);

        let mut b = Bits::new(buf);
        let _ = b.read(0);
        let _ = b.read(1);
        let _ = b.read(32);
        let _ = b.read(33);
        let _ = b.skip(usize::MAX);

        let mut b = Bits::new(buf);
        let _ = b.skip_uvlc();
    }

    #[test]
    fn header_parsers_and_bit_reader_never_panic_on_truncated_mutated_or_random_bytes() {
        let clips = [
            "av1-profile0-320x180.ivf",
            "av1-10bit-64x36.ivf",
            "vp9-profile0-320x180.ivf",
            "vp9-profile0-97x55.ivf",
        ];
        let mut keys = Vec::new();
        for name in clips {
            let file = clip(name);
            let (_, frames) = ivf_frames(&file);
            for (n, frame) in frames.into_iter().enumerate() {
                if n.is_multiple_of(30) {
                    keys.push(frame);
                }
            }
        }
        assert!(!keys.is_empty());

        // Every prefix of each key frame.
        for key in &keys {
            for len in 0..=key.len() {
                exercise_parsers(&key[..len]);
            }
        }

        // Every single byte of the first 64 set to 0x00 and to 0xff in turn.
        for key in &keys {
            let mut mutated = key.clone();
            let limit = mutated.len().min(64);
            for i in 0..limit {
                let original = mutated[i];
                mutated[i] = 0x00;
                exercise_parsers(&mutated);
                mutated[i] = 0xff;
                exercise_parsers(&mutated);
                mutated[i] = original;
            }
        }

        // 200 000 fixed-seed pseudo-random buffers of lengths 0..=64.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut buf = [0u8; 64];
        for _ in 0..200_000 {
            let len = (next() % 65) as usize;
            let mut at = 0;
            while at < len {
                let bytes = next().to_le_bytes();
                let take = (len - at).min(8);
                buf[at..at + take].copy_from_slice(&bytes[..take]);
                at += take;
            }
            exercise_parsers(&buf[..len]);
        }
    }

    #[test]
    fn context_and_frame_size_checks_enforce_coded_and_visible_dimensions() {
        // SAFETY: zero-initialized FFmpeg structs are valid for reading integer dimension fields.
        let mut ctx: ff::AVCodecContext = unsafe { std::mem::zeroed() };
        let mut frame: ff::AVFrame = unsafe { std::mem::zeroed() };

        // Legal maximum (8192x4320): accepted.
        ctx.width = 8192;
        ctx.height = 4320;
        ctx.coded_width = 8192;
        ctx.coded_height = 4320;
        frame.width = 8192;
        frame.height = 4320;
        assert!(check_context_size(&ctx).is_ok());
        assert!(check_frame_size(&ctx, &frame).is_ok());

        // Cropped visible size within limit, coded width over 8192: refused.
        ctx.width = 8192;
        ctx.height = 64;
        ctx.coded_width = 8208;
        ctx.coded_height = 64;
        frame.width = 8192;
        frame.height = 64;
        assert!(check_context_size(&ctx).is_err());
        assert!(matches!(check_frame_size(&ctx, &frame), Err(DecodeError::Stream(_))));

        // Cropped visible size within limit, coded area over 8192x4320: refused.
        ctx.width = 1920;
        ctx.height = 1080;
        ctx.coded_width = 8192;
        ctx.coded_height = 4336;
        frame.width = 1920;
        frame.height = 1080;
        assert!(check_context_size(&ctx).is_err());
        assert!(matches!(check_frame_size(&ctx, &frame), Err(DecodeError::Stream(_))));

        // Context within limit, frame visible dimensions over limit: refused by backstop.
        ctx.width = 1920;
        ctx.height = 1080;
        ctx.coded_width = 1920;
        ctx.coded_height = 1088;
        frame.width = 8208;
        frame.height = 64;
        assert!(check_context_size(&ctx).is_ok());
        assert!(matches!(check_frame_size(&ctx, &frame), Err(DecodeError::Stream(_))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nvdec_takes_8_bit_420_pictures_of_an_even_size_only() {
        use ff::AVPixelFormat::{AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUV420P10LE, AV_PIX_FMT_YUV444P, AV_PIX_FMT_YUVJ420P};
        let takes = |format, width, height| {
            // SAFETY: a zero-initialized context is valid for reading its format and size.
            let mut context: ff::AVCodecContext = unsafe { std::mem::zeroed() };
            (context.sw_pix_fmt, context.coded_width, context.coded_height) = (format, width, height);
            nvdec_takes(&context)
        };
        assert_eq!(takes(AV_PIX_FMT_YUV420P, 1920, 1088), Ok(()));
        assert_eq!(takes(AV_PIX_FMT_YUVJ420P, 642, 362), Ok(()));
        for (width, height) in [(641, 361), (641, 360), (640, 361)] {
            assert!(takes(AV_PIX_FMT_YUV420P, width, height).unwrap_err().contains("odd size"), "{width}x{height}");
        }
        for format in [AV_PIX_FMT_YUV420P10LE, AV_PIX_FMT_YUV444P] {
            assert!(takes(format, 1920, 1088).unwrap_err().contains("pictures are not decoded here"), "{format:?}");
        }
    }

    #[test]
    fn hardware_buffer_size_check_refuses_pictures_larger_than_surfaces_or_limit() {
        // Equal sizes pass, including at the maximum picture size.
        assert!(check_hardware_buffer_size(1920, 1080, 1920, 1080).is_ok());
        assert!(check_hardware_buffer_size(64, 64, 64, 64).is_ok());
        assert!(check_hardware_buffer_size(8192, 4320, 8192, 4320).is_ok());

        // Smaller picture inside larger (or aligned) surfaces passes.
        assert!(check_hardware_buffer_size(640, 360, 1920, 1080).is_ok());
        assert!(check_hardware_buffer_size(1920, 1080, 1920, 1088).is_ok());
        assert!(check_hardware_buffer_size(63, 64, 64, 64).is_ok());
        assert!(check_hardware_buffer_size(64, 63, 64, 64).is_ok());

        // One pixel wider or taller than the surfaces is refused (hardware fallback, not fatal).
        assert!(matches!(check_hardware_buffer_size(1921, 1080, 1920, 1080), Err(DecodeError::Refused(_))));
        assert!(matches!(check_hardware_buffer_size(1920, 1081, 1920, 1080), Err(DecodeError::Refused(_))));
        assert!(matches!(check_hardware_buffer_size(65, 64, 64, 64), Err(DecodeError::Refused(_))));
        assert!(matches!(check_hardware_buffer_size(64, 65, 64, 64), Err(DecodeError::Refused(_))));

        // Over MAX_PICTURE_SIZE is fatal (`DecodeError::Stream`) even when surfaces would hold it.
        assert!(matches!(check_hardware_buffer_size(8193, 64, 8193, 64), Err(DecodeError::Stream(_))));
        assert!(matches!(check_hardware_buffer_size(8192, 4321, 8192, 4321), Err(DecodeError::Stream(_))));

        // Through AVCodecContext + AVHWFramesContext + AVFrame (as FFmpeg passes to get_buffer2).
        // SAFETY: zero-initialized FFmpeg structs are valid for reading dimension fields and
        // pointers we initialize below.
        let mut frames_ctx: ff::AVHWFramesContext = unsafe { std::mem::zeroed() };
        frames_ctx.width = 64;
        frames_ctx.height = 64;
        let mut buf_ref: ff::AVBufferRef = unsafe { std::mem::zeroed() };
        buf_ref.data = (&mut frames_ctx as *mut ff::AVHWFramesContext).cast();
        let mut ctx: ff::AVCodecContext = unsafe { std::mem::zeroed() };
        ctx.hw_frames_ctx = &mut buf_ref;
        let mut frame: ff::AVFrame = unsafe { std::mem::zeroed() };

        // Equal to surfaces: passes.
        ctx.width = 64;
        ctx.height = 64;
        ctx.coded_width = 64;
        ctx.coded_height = 64;
        frame.width = 64;
        frame.height = 64;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_ok());

        // Smaller than surfaces: passes.
        ctx.width = 32;
        ctx.height = 48;
        ctx.coded_width = 32;
        ctx.coded_height = 48;
        frame.width = 32;
        frame.height = 48;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_ok());

        // One pixel wider in context (AV1 frame-size override): refused.
        ctx.width = 65;
        ctx.height = 64;
        ctx.coded_width = 65;
        ctx.coded_height = 64;
        frame.width = 65;
        frame.height = 64;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_err());

        // One pixel taller in context: refused.
        ctx.width = 64;
        ctx.height = 65;
        ctx.coded_width = 64;
        ctx.coded_height = 65;
        frame.width = 64;
        frame.height = 65;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_err());

        // Coded dimension larger than surfaces while visible fits: refused.
        ctx.width = 64;
        ctx.height = 64;
        ctx.coded_width = 65;
        ctx.coded_height = 64;
        frame.width = 64;
        frame.height = 64;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_err());

        // Frame dimension larger than surfaces while context fits: refused.
        ctx.width = 64;
        ctx.height = 64;
        ctx.coded_width = 64;
        ctx.coded_height = 64;
        frame.width = 64;
        frame.height = 65;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_err());

        // Without hw_frames_ctx, MAX_PICTURE_SIZE is still enforced.
        ctx.hw_frames_ctx = std::ptr::null_mut();
        ctx.width = 8208;
        ctx.height = 64;
        ctx.coded_width = 8208;
        ctx.coded_height = 64;
        frame.width = 8208;
        frame.height = 64;
        assert!(check_hardware_frame_buffer(&ctx, &frame).is_err());
    }

    #[test]
    fn skip_uvlc_consumes_terminating_one_bit_after_32_zeros() {
        // 32 zero bits, terminating 1 bit, then a trailing 1 bit as sentinel (byte 4 = 0b1100_0000).
        let bytes = [0x00, 0x00, 0x00, 0x00, 0xc0];
        let mut bits = Bits::new(&bytes);
        assert_eq!(bits.skip_uvlc(), Some(()));
        assert_eq!(bits.bit, 33, "terminating 1 bit must be consumed after 32 leading zeros");
        // Next bit is the sentinel bit at index 33.
        assert_eq!(bits.read(1), Some(1));
        // Missing terminating 1 bit after 32 zeros returns None.
        let truncated = [0x00, 0x00, 0x00, 0x00];
        assert_eq!(Bits::new(&truncated).skip_uvlc(), None);
    }

    #[test]
    fn av1_sequence_size_returns_last_sequence_header_before_first_frame_header() {
        let mut data = Vec::new();
        data.extend_from_slice(&av1_reduced_still_seq_obu(640, 360));
        data.extend_from_slice(&av1_reduced_still_seq_obu(1280, 720));
        // OBU_FRAME_HEADER (type=3, has_size=1, size=0) stops scanning.
        data.extend_from_slice(&[0x1a, 0x00]);
        // A sequence header after the frame header must be ignored.
        data.extend_from_slice(&av1_reduced_still_seq_obu(1920, 1080));
        assert_eq!(av1_sequence_size(&data), Some((1280, 720)));
    }

    #[test]
    fn packet_len_rejects_lengths_overflowing_i32() {
        assert_eq!(packet_len(0).unwrap(), 0);
        assert_eq!(packet_len(i32::MAX as usize).unwrap(), i32::MAX);
        assert!(matches!(packet_len(i32::MAX as usize + 1), Err(DecodeError::Stream(_))));
        assert!(matches!(packet_len(usize::MAX), Err(DecodeError::Stream(_))));
    }

    #[test]
    fn visible_part_preserves_crop_left_and_crop_top() {
        // SAFETY: zero-initialized frame is valid for reading crop and dimension fields.
        let mut frame: ff::AVFrame = unsafe { std::mem::zeroed() };
        frame.width = 640;
        frame.height = 360;
        frame.crop_left = 12;
        frame.crop_top = 8;
        assert_eq!(visible_part(&frame), Rect { x: 12, y: 8, width: 628, height: 352 });
    }
}
