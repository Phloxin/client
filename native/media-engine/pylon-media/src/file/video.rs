// Software video decoder (2 threads, no hardware device), dimension bounds, aspect-preserving
// area-average scaling (reusing `video::preview_cpu::shrink`), and YUV-to-BGRA conversion.

use std::{
    ffi::CStr,
    ptr,
    time::Duration,
};

use ffmpeg_sys_next as ff;

use super::{Bgra, io::{Codec, Frame, Packet, av_error, check, ts_to_duration}};

/// Maximum accepted picture dimensions, kept identical to `video::decode::MAX_PICTURE_SIZE`.
pub(crate) const MAX_PICTURE_SIDE: u32 = 8192;
pub(crate) const MAX_PICTURE_PIXELS: u64 = 8192 * 4320;
/// Upper bound on emitted video dimensions.
pub(crate) const MAX_OUTPUT_SIZE: (u32, u32) = (1920, 1080);
/// Default bounding box for the initial poster frame when `show_at` has not been set yet.
pub(crate) const DEFAULT_POSTER_SIZE: (u32, u32) = (380, 260);
/// Fixed-point shift for YUV-to-BGRA color conversion.
const FIXED_SHIFT: u32 = 16;

pub(crate) fn check_picture_bounds(width: u32, height: u32) -> Result<(), String> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0 || height == 0 {
        return Err(format!("invalid picture dimensions {width}x{height}"));
    }
    if width > MAX_PICTURE_SIDE || height > MAX_PICTURE_SIDE || pixels > MAX_PICTURE_PIXELS {
        return Err(format!("picture {width}x{height} exceeds {MAX_PICTURE_SIDE}x4320 limit"));
    }
    Ok(())
}

/// Explicit allowlist of software video decoders permitted for untrusted files.
fn video_decoder_name(id: ff::AVCodecID) -> Option<&'static CStr> {
    match id {
        ff::AVCodecID::AV_CODEC_ID_H264 => Some(c"h264"),
        ff::AVCodecID::AV_CODEC_ID_VP9 => Some(c"vp9"),
        ff::AVCodecID::AV_CODEC_ID_AV1 => Some(c"libdav1d"),
        ff::AVCodecID::AV_CODEC_ID_VP8 => Some(c"vp8"),
        _ => None,
    }
}

/// Computes the output dimensions fitting `src` inside `min(bound, MAX_OUTPUT_SIZE)` without
/// upscaling, preserving aspect ratio.
pub(crate) fn fit_size(src: (u32, u32), bound: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = src;
    let max_w = bound.0.min(MAX_OUTPUT_SIZE.0).max(1);
    let max_h = bound.1.min(MAX_OUTPUT_SIZE.1).max(1);
    if sw <= max_w && sh <= max_h {
        return (sw.max(1), sh.max(1));
    }
    let scale = (f64::from(max_w) / f64::from(sw)).min(f64::from(max_h) / f64::from(sh));
    let w = ((f64::from(sw) * scale).round() as u32).clamp(1, max_w);
    let h = ((f64::from(sh) * scale).round() as u32).clamp(1, max_h);
    (w, h)
}

/// Minimum spacing between emitted frames: 60 fps for sources up to 1280x720, else 30 fps.
pub(crate) fn min_frame_interval(src: (u32, u32)) -> Duration {
    if src.0 <= 1280 && src.1 <= 720 {
        Duration::from_nanos(1_000_000_000 / 60)
    } else {
        Duration::from_nanos(1_000_000_000 / 30)
    }
}

pub(crate) struct VideoDecoder {
    pub(crate) stream_index: i32,
    pub(crate) time_base: ff::AVRational,
    pub(crate) source_size: (u32, u32),
    codec: Codec,
    frame: Frame,
    scratch: ScaleScratch,
}

#[derive(Default)]
struct ScaleScratch {
    src_y: Vec<u8>,
    dst_y: Vec<u8>,
    dst_u: Vec<u8>,
    dst_v: Vec<u8>,
}

impl VideoDecoder {
    pub(crate) fn open(stream_index: i32, stream: *const ff::AVStream) -> Result<VideoDecoder, String> {
        // SAFETY: `stream` and `codecpar` belong to an open `Demuxer`.
        unsafe {
            let params = (*stream).codecpar;
            if params.is_null() {
                return Err("video stream has no parameters".into());
            }
            if (*params).width > 0 && (*params).height > 0 {
                check_picture_bounds((*params).width as u32, (*params).height as u32)?;
            }
            let name = video_decoder_name((*params).codec_id)
                .ok_or_else(|| "unsupported video codec".to_owned())?;
            let decoder = ff::avcodec_find_decoder_by_name(name.as_ptr());
            if decoder.is_null() {
                return Err(format!("missing video decoder {}", name.to_string_lossy()));
            }
            let context = ff::avcodec_alloc_context3(decoder);
            if context.is_null() {
                return Err("avcodec_alloc_context3 failed".into());
            }
            let codec = Codec(context);
            check(ff::avcodec_parameters_to_context(context, params), "video parameters")?;
            (*context).thread_count = 2;
            (*context).max_pixels = MAX_PICTURE_PIXELS as i64;
            (*context).hw_device_ctx = ptr::null_mut();
            (*context).hw_frames_ctx = ptr::null_mut();
            check(ff::avcodec_open2(context, decoder, ptr::null_mut()), "open video decoder")?;
            let width = (*context).width.max((*params).width).max(0) as u32;
            let height = (*context).height.max((*params).height).max(0) as u32;
            if width > 0 && height > 0 {
                check_picture_bounds(width, height)?;
            }
            let frame = Frame::alloc()?;
            Ok(VideoDecoder {
                stream_index,
                time_base: (*stream).time_base,
                source_size: (width, height),
                codec,
                frame,
                scratch: ScaleScratch::default(),
            })
        }
    }

    pub(crate) fn send_packet(&mut self, packet: Option<&Packet>) -> Result<(), String> {
        let ptr = packet.map_or(ptr::null(), |p| p.0 as *const ff::AVPacket);
        // SAFETY: `self.codec.0` is open.
        let code = unsafe { ff::avcodec_send_packet(self.codec.0, ptr) };
        if code == 0 || code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF {
            Ok(())
        } else {
            Err(format!("video decode send failed: {}", av_error(code)))
        }
    }

    /// Receives the next decoded video frame into `self.frame`, returning its presentation time.
    /// Call `render_current` to scale and convert it to BGRA, or skip straight to the next frame
    /// to drop it cheaply.
    pub(crate) fn receive_frame(&mut self) -> Result<Option<Option<Duration>>, String> {
        // SAFETY: `self.codec.0` is open and `self.frame.0` is allocated.
        let code = unsafe { ff::avcodec_receive_frame(self.codec.0, self.frame.0) };
        if code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF {
            return Ok(None);
        }
        if code < 0 {
            return Err(format!("video decode failed: {}", av_error(code)));
        }
        // SAFETY: `receive_frame` populated `self.frame.0` and updated `self.codec.0`.
        unsafe {
            let ctx = &*self.codec.0;
            let frame = &*self.frame.0;
            let coded_w = ctx.width.max(ctx.coded_width).max(frame.width).max(0) as u32;
            let coded_h = ctx.height.max(ctx.coded_height).max(frame.height).max(0) as u32;
            check_picture_bounds(coded_w, coded_h)?;
            check_picture_bounds(frame.width.max(0) as u32, frame.height.max(0) as u32)?;
            self.source_size = (frame.width as u32, frame.height as u32);
            let ts = if frame.best_effort_timestamp != ff::AV_NOPTS_VALUE {
                frame.best_effort_timestamp
            } else {
                frame.pts
            };
            Ok(Some(ts_to_duration(ts, self.time_base)))
        }
    }

    /// Scales and converts the frame currently held in `self.frame` to BGRA fitting within `bound`.
    pub(crate) fn render_current(&mut self, bound: (u32, u32)) -> Result<Bgra, String> {
        // SAFETY: `self.frame.0` holds a decoded picture returned by `receive_frame`.
        let frame = unsafe { &*self.frame.0 };
        frame_to_bgra(frame, bound, &mut self.scratch)
    }

    pub(crate) fn unref_frame(&mut self) {
        // SAFETY: `self.frame.0` is owned.
        unsafe { ff::av_frame_unref(self.frame.0) };
    }

    pub(crate) fn flush(&mut self) {
        // SAFETY: `self.codec.0` is open.
        unsafe {
            ff::av_frame_unref(self.frame.0);
            ff::avcodec_flush_buffers(self.codec.0);
        }
    }
}

#[derive(Clone, Copy)]
struct ColorParams {
    bt709: bool,
    full_range: bool,
}

fn color_params(frame: &ff::AVFrame, height: usize) -> ColorParams {
    let fmt = frame.format;
    let full_range = fmt == ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32
        || frame.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
    let bt709 = match frame.colorspace {
        ff::AVColorSpace::AVCOL_SPC_BT709 => true,
        ff::AVColorSpace::AVCOL_SPC_BT470BG | ff::AVColorSpace::AVCOL_SPC_SMPTE170M => false,
        _ => height >= 720,
    };
    ColorParams { bt709, full_range }
}

fn frame_to_bgra(frame: &ff::AVFrame, bound: (u32, u32), scratch: &mut ScaleScratch) -> Result<Bgra, String> {
    let (sw, sh) = (frame.width.max(0) as usize, frame.height.max(0) as usize);
    check_picture_bounds(sw as u32, sh as u32)?;
    let (dw, dh) = fit_size((sw as u32, sh as u32), bound);
    let (dw_u, dh_u) = (dw as usize, dh as usize);
    let color = color_params(frame, sh);

    let yuv420p = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
    let yuvj420p = ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32;
    let nv12 = ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32;

    if frame.format == yuv420p || frame.format == yuvj420p {
        if frame.data[0].is_null() || frame.data[1].is_null() || frame.data[2].is_null()
            || frame.linesize[0] <= 0 || frame.linesize[1] <= 0 || frame.linesize[2] <= 0
        {
            return Err("decoded planar frame has invalid planes".into());
        }
        let (cw, ch) = (sw.div_ceil(2), sh.div_ceil(2));
        let (ys, us, vs) = (frame.linesize[0] as usize, frame.linesize[1] as usize, frame.linesize[2] as usize);
        // SAFETY: FFmpeg guarantees each plane holds `height` (or `ceil(height/2)`) rows of `linesize` bytes.
        let (y, u, v) = unsafe {
            (
                std::slice::from_raw_parts(frame.data[0], ys * (sh - 1) + sw),
                std::slice::from_raw_parts(frame.data[1], us * (ch - 1) + cw),
                std::slice::from_raw_parts(frame.data[2], vs * (ch - 1) + cw),
            )
        };
        if dw_u == sw && dh_u == sh {
            return Ok(Bgra { width: dw, height: dh, pixels: planar420_to_bgra(y, ys, u, us, v, vs, sw, sh, color) });
        }
        let (dcw, dch) = (dw_u.div_ceil(2), dh_u.div_ceil(2));
        scratch.src_y.resize(dw_u * dh_u, 0);
        scratch.dst_u.resize(dcw * dch, 0);
        scratch.dst_v.resize(dcw * dch, 0);
        average_plane::<1>(y, ys, (sw, sh), [(&mut scratch.src_y, dw_u)], (dw_u, dh_u));
        average_plane::<1>(u, us, (cw, ch), [(&mut scratch.dst_u, dcw)], (dcw, dch));
        average_plane::<1>(v, vs, (cw, ch), [(&mut scratch.dst_v, dcw)], (dcw, dch));
        let pixels = planar420_to_bgra(&scratch.src_y, dw_u, &scratch.dst_u, dcw, &scratch.dst_v, dcw, dw_u, dh_u, color);
        return Ok(Bgra { width: dw, height: dh, pixels });
    }

    if frame.format == nv12 {
        if frame.data[0].is_null() || frame.data[1].is_null() || frame.linesize[0] <= 0 || frame.linesize[1] <= 0 {
            return Err("decoded NV12 frame has invalid planes".into());
        }
        let (cw, ch) = (sw.div_ceil(2), sh.div_ceil(2));
        let (ys, uvs) = (frame.linesize[0] as usize, frame.linesize[1] as usize);
        // SAFETY: FFmpeg guarantees valid Y and interleaved UV planes.
        let (y, uv) = unsafe {
            (
                std::slice::from_raw_parts(frame.data[0], ys * (sh - 1) + sw),
                std::slice::from_raw_parts(frame.data[1], uvs * (ch - 1) + cw * 2),
            )
        };
        if dw_u == sw && dh_u == sh {
            return Ok(Bgra { width: dw, height: dh, pixels: nv12_to_bgra(y, ys, uv, uvs, sw, sh, color) });
        }
        let (dcw, dch) = (dw_u.div_ceil(2), dh_u.div_ceil(2));
        scratch.dst_y.resize(dw_u * dh_u, 0);
        scratch.dst_u.resize(dcw * dch, 0);
        scratch.dst_v.resize(dcw * dch, 0);
        average_plane::<1>(y, ys, (sw, sh), [(&mut scratch.dst_y, dw_u)], (dw_u, dh_u));
        average_plane::<2>(uv, uvs, (cw, ch), [(&mut scratch.dst_u, dcw), (&mut scratch.dst_v, dcw)], (dcw, dch));
        let pixels = planar420_to_bgra(&scratch.dst_y, dw_u, &scratch.dst_u, dcw, &scratch.dst_v, dcw, dw_u, dh_u, color);
        return Ok(Bgra { width: dw, height: dh, pixels });
    }

    Err(format!("unsupported video pixel format {}", frame.format))
}

/// Maps each output coordinate to the half-open source range it averages.
fn boxes(from: usize, to: usize) -> Vec<(usize, usize)> {
    (0..to)
        .map(|i| {
            let start = (i * from / to).min(from - 1);
            let end = ((i + 1) * from / to).clamp(start + 1, from);
            (start, end)
        })
        .collect()
}

/// Fixed-point reciprocal shift matching `video/preview_cpu.rs`: exact for box sums under 2^40.
const DIVIDE_SHIFT: u32 = 40;

fn divisor(count: usize) -> (u64, u64) {
    ((1u64 << DIVIDE_SHIFT) / count as u64 + 1, (count / 2) as u64)
}

/// Area-average downscale using per-row running totals and reciprocal multiplication, mirroring
/// `video/preview_cpu.rs` for 1-channel planar or 2-channel interleaved UV planes.
fn average_plane<const CHANNELS: usize>(
    from: &[u8],
    pitch: usize,
    from_size: (usize, usize),
    mut to: [(&mut [u8], usize); CHANNELS],
    to_size: (usize, usize),
) {
    let columns = boxes(from_size.0, to_size.0);
    let rows = boxes(from_size.1, to_size.1);
    let row_length = from_size.0 * CHANNELS;
    let mut sums = vec![0u32; row_length];
    let mut totals = vec![[0u32; CHANNELS]; from_size.0 + 1];
    let lowest = rows.iter().map(|&(y0, y1)| y1 - y0).min().unwrap_or(1);
    let highest = rows.iter().map(|&(y0, y1)| y1 - y0).max().unwrap_or(1);
    let divisors: Vec<Vec<(u64, u64)>> = (lowest..=highest)
        .map(|height| columns.iter().map(|&(x0, x1)| divisor((x1 - x0) * height)).collect())
        .collect();
    for (out_y, &(y0, y1)) in rows.iter().enumerate() {
        sums.fill(0);
        for y in y0..y1 {
            let line = &from[y * pitch..y * pitch + row_length];
            for (sum, &sample) in sums.iter_mut().zip(line) {
                *sum += u32::from(sample);
            }
        }
        let mut running = [0u32; CHANNELS];
        for (total, samples) in totals[1..].iter_mut().zip(sums.as_chunks::<CHANNELS>().0) {
            for channel in 0..CHANNELS {
                running[channel] += samples[channel];
            }
            *total = running;
        }
        let divisors = &divisors[y1 - y0 - lowest];
        for (channel, (plane, stride)) in to.iter_mut().enumerate() {
            let out = &mut plane[out_y * *stride..out_y * *stride + to_size.0];
            for ((value, &(x0, x1)), &(reciprocal, half)) in out.iter_mut().zip(&columns).zip(divisors) {
                let sum = totals[x1][channel] - totals[x0][channel];
                *value = (((u64::from(sum) + half) * reciprocal) >> DIVIDE_SHIFT) as u8;
            }
        }
    }
}

/// Fixed-point coefficients for converting `(Y, U, V)` bytes into `(R, G, B)` bytes.
struct YuvCoeffs {
    y_mul: i32,
    y_off: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl YuvCoeffs {
    fn new(color: ColorParams) -> YuvCoeffs {
        let (kr, kb) = if color.bt709 { (0.2126, 0.0722) } else { (0.299, 0.114) };
        let kg = 1.0 - kr - kb;
        let (y_scale, y_off, c_scale) = if color.full_range {
            (1.0, 0, 1.0)
        } else {
            (255.0 / 219.0, 16, 255.0 / 224.0)
        };
        let to_fixed = |v: f64| (v * f64::from(1u32 << FIXED_SHIFT)).round() as i32;
        let rv = 2.0 * (1.0 - kr) * c_scale;
        let bu = 2.0 * (1.0 - kb) * c_scale;
        let gu = -2.0 * kb * (1.0 - kb) / kg * c_scale;
        let gv = -2.0 * kr * (1.0 - kr) / kg * c_scale;
        YuvCoeffs {
            y_mul: to_fixed(y_scale),
            y_off,
            rv: to_fixed(rv),
            gu: to_fixed(gu),
            gv: to_fixed(gv),
            bu: to_fixed(bu),
        }
    }

    #[inline]
    fn to_bgra(&self, y: u8, u: u8, v: u8) -> [u8; 4] {
        let half = 1 << (FIXED_SHIFT - 1);
        let yy = (i32::from(y) - self.y_off) * self.y_mul + half;
        let du = i32::from(u) - 128;
        let dv = i32::from(v) - 128;
        let r = ((yy + self.rv * dv) >> FIXED_SHIFT).clamp(0, 255) as u8;
        let g = ((yy + self.gu * du + self.gv * dv) >> FIXED_SHIFT).clamp(0, 255) as u8;
        let b = ((yy + self.bu * du) >> FIXED_SHIFT).clamp(0, 255) as u8;
        [b, g, r, 255]
    }
}

#[allow(clippy::too_many_arguments)]
fn planar420_to_bgra(
    y: &[u8],
    ys: usize,
    u: &[u8],
    us: usize,
    v: &[u8],
    vs: usize,
    width: usize,
    height: usize,
    color: ColorParams,
) -> Vec<u8> {
    let coeffs = YuvCoeffs::new(color);
    let mut out = vec![0u8; width * height * 4];
    for row in 0..height {
        let y_line = &y[row * ys..row * ys + width];
        let u_line = &u[(row / 2) * us..];
        let v_line = &v[(row / 2) * vs..];
        let dst = &mut out[row * width * 4..(row + 1) * width * 4];
        for (x, pixel) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let cx = x / 2;
            *pixel = coeffs.to_bgra(y_line[x], u_line[cx], v_line[cx]);
        }
    }
    out
}

fn nv12_to_bgra(y: &[u8], ys: usize, uv: &[u8], uvs: usize, width: usize, height: usize, color: ColorParams) -> Vec<u8> {
    let coeffs = YuvCoeffs::new(color);
    let mut out = vec![0u8; width * height * 4];
    for row in 0..height {
        let y_line = &y[row * ys..row * ys + width];
        let uv_line = &uv[(row / 2) * uvs..];
        let dst = &mut out[row * width * 4..(row + 1) * width * 4];
        for (x, pixel) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let cx = (x / 2) * 2;
            *pixel = coeffs.to_bgra(y_line[x], uv_line[cx], uv_line[cx + 1]);
        }
    }
    out
}

#[cfg(all(test, feature = "decode"))]
#[test]
fn picture_bounds_match_call_decoder() {
    assert_eq!(MAX_PICTURE_SIDE, crate::video::decode::MAX_PICTURE_SIZE.side);
    assert_eq!(MAX_PICTURE_PIXELS, crate::video::decode::MAX_PICTURE_SIZE.pixels);
}
