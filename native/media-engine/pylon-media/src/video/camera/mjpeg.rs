// A camera's MJPG pictures decoded to planar ones: each a JPEG of its own, decoded by FFmpeg.
//
// For Linux: there a camera hands out its MJPG as it is. On Windows the system's own camera reader
// decodes it before we see a picture, and the FFmpeg built for Windows carries no MJPG decoder:
// `Mjpeg::new` says so there.

use std::{ptr, time::Instant};

use ffmpeg_sys_next as ff;

use super::{Colour, FrameMaker, I420Frame, Samples};
use crate::{
    Error,
    video::{
        ffi::{self, Codec, Frame, check},
        software::picture::Plane,
    },
};

/// The largest picture decoded, in pixels: far over what a camera is opened at, and a bound for a
/// header that says anything.
const MOST_PIXELS: i64 = 4096 * 2304;

/// Decodes MJPG, 4:2:0 and 4:2:2.
pub struct Mjpeg {
    codec: Codec,
    packet: ffi::Packet,
    frame: Frame,
    maker: FrameMaker,
}

// SAFETY: the FFmpeg objects are only touched by the thread that owns the decoder.
unsafe impl Send for Mjpeg {}

impl Mjpeg {
    /// An error in a build whose FFmpeg has no MJPG decoder (the one for Windows).
    pub fn new() -> Result<Mjpeg, Error> {
        ffi::quiet_logs();
        // SAFETY: the context is checked, owned by a guard and filled in before it is opened; the
        // packet is a plain allocation, checked below.
        let (codec, packet) = unsafe {
            let decoder = ff::avcodec_find_decoder_by_name(c"mjpeg".as_ptr());
            if decoder.is_null() {
                return Err(Error::Media("this FFmpeg has no mjpeg decoder".into()));
            }
            let codec = Codec(ff::avcodec_alloc_context3(decoder));
            if codec.0.is_null() {
                return Err(Error::Media("avcodec_alloc_context3 failed".into()));
            }
            // One thread, which holds no picture back.
            (*codec.0).thread_count = 1;
            (*codec.0).max_pixels = MOST_PIXELS;
            // A picture cut off or damaged is an error, and not one that is black from there on.
            let strict: i32 = ff::AV_EF_EXPLODE as _;
            (*codec.0).err_recognition |= strict;
            check(ff::avcodec_open2(codec.0, decoder, ptr::null_mut()), "open the mjpeg decoder")?;
            (codec, ffi::Packet(ff::av_packet_alloc()))
        };
        if packet.0.is_null() {
            return Err(Error::Media("av_packet_alloc failed".into()));
        }
        Ok(Mjpeg { codec, packet, frame: Frame::alloc()?, maker: FrameMaker::new() })
    }

    /// The picture in `jpeg`, captured at `capture_time`. An error is that picture's alone: a camera
    /// sends a broken one now and then, and the next decodes again.
    pub fn decode(&mut self, jpeg: &[u8], capture_time: Instant) -> Result<I420Frame, Error> {
        let length = i32::try_from(jpeg.len()).map_err(|_| Error::Media(format!("an MJPG picture of {} bytes", jpeg.len())))?;
        // SAFETY: the packet has room for the bytes copied into it and is released once sent; all
        // three objects are owned.
        unsafe {
            check(ff::av_new_packet(self.packet.0, length), "MJPG packet")?;
            ptr::copy_nonoverlapping(jpeg.as_ptr(), (*self.packet.0).data, jpeg.len());
            let sent = ff::avcodec_send_packet(self.codec.0, self.packet.0);
            ff::av_packet_unref(self.packet.0);
            check(sent, "MJPG")?;
            check(ff::avcodec_receive_frame(self.codec.0, self.frame.0), "MJPG picture")?;
        }
        // SAFETY: the decoder just filled the frame in, and it stays as it is while borrowed.
        let frame = unsafe { &*self.frame.0 };
        let (width, height) = (frame.width as usize, frame.height as usize);
        let is = |formats: [ff::AVPixelFormat; 2]| formats.iter().any(|format| frame.format == *format as i32);
        let tall = is([ff::AVPixelFormat::AV_PIX_FMT_YUVJ422P, ff::AVPixelFormat::AV_PIX_FMT_YUV422P]);
        if !tall && !is([ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P, ff::AVPixelFormat::AV_PIX_FMT_YUV420P]) {
            return Err(Error::Media(format!("an MJPG picture that is neither 4:2:0 nor 4:2:2 (FFmpeg's pixel format {})", frame.format)));
        }
        let plane = |n: usize, width: usize, height: usize| {
            let stride = usize::try_from(frame.linesize[n]).ok().filter(|stride| *stride >= width && height > 0);
            let stride = stride.ok_or_else(|| Error::Media("an MJPG picture without lines".into()))?;
            // SAFETY: a decoded frame's plane has `height` lines `stride` apart, each with `width`
            // samples, and lives as long as the frame.
            let bytes = unsafe { std::slice::from_raw_parts(frame.data[n], stride * (height - 1) + width) };
            Ok::<_, Error>(Plane { width, height, stride, bytes })
        };
        let (half, lines) = (width.div_ceil(2), if tall { height } else { height.div_ceil(2) });
        let planes = [plane(0, width, height)?, plane(1, half, lines)?, plane(2, half, lines)?];
        let samples = if tall { Samples::I422(planes) } else { Samples::I420(planes) };
        // Full range, unless the JPEG itself says otherwise.
        let colour = Colour { full_range: frame.color_range != ff::AVColorRange::AVCOL_RANGE_MPEG, ..Colour::JPEG };
        self.maker.frame(&samples, colour, capture_time)
    }
}

/// The FFmpeg built for Windows has no MJPG decoder, and none is needed there: that is said, not
/// found out at a camera's first picture.
#[cfg(all(test, windows))]
mod tests_without_a_decoder {
    use super::Mjpeg;

    #[test]
    fn without_a_decoder_in_the_build_that_is_the_error() {
        let refused = Mjpeg::new().err().map(|error| error.to_string());
        assert!(refused.is_some_and(|text| text.contains("no mjpeg decoder")));
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::{
        super::tests::exact,
        *,
    };
    use crate::video::ffi::Options;

    /// The side of the patches of one colour, in pixels: a whole block of either chroma.
    const PATCH: usize = 16;

    /// A JPEG in FFmpeg's best quality of patches of `colours` in JPEG's own Y, U and V, `across`
    /// beside each other, as a camera's: with the standard's code tables left out.
    fn camera_jpeg(colours: &[[u8; 3]], across: usize, tall: bool) -> Vec<u8> {
        let (width, height) = (across * PATCH, colours.len().div_ceil(across) * PATCH);
        let format = if tall { ff::AVPixelFormat::AV_PIX_FMT_YUV422P } else { ff::AVPixelFormat::AV_PIX_FMT_YUV420P };
        let mut options = Options::new(&[("huffman", "default".into())]);
        // SAFETY: the objects are owned by guards and checked; the frame has buffers of its own of the
        // size and format set, whose lines are written within their length.
        unsafe {
            let encoder = ff::avcodec_find_encoder_by_name(c"mjpeg".as_ptr());
            assert!(!encoder.is_null());
            let codec = Codec(ff::avcodec_alloc_context3(encoder));
            let c = codec.0;
            (*c).width = width as i32;
            (*c).height = height as i32;
            (*c).time_base = ff::AVRational { num: 1, den: 30 };
            (*c).pix_fmt = format;
            (*c).color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
            let fixed_quality: i32 = ff::AV_CODEC_FLAG_QSCALE as _;
            (*c).flags |= fixed_quality;
            (*c).global_quality = ff::FF_QP2LAMBDA * 2;
            (*c).thread_count = 1;
            check(ff::avcodec_open2(c, encoder, &mut options.0), "open").unwrap();
            let frame = Frame::alloc().unwrap();
            let f = frame.0;
            (*f).format = format as i32;
            (*f).width = width as i32;
            (*f).height = height as i32;
            (*f).color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
            (*f).quality = (*c).global_quality;
            check(ff::av_frame_get_buffer(f, 0), "buffers").unwrap();
            let colour = |patch: usize| &colours[patch % colours.len()];
            for n in 0..3 {
                let (across_chroma, down_chroma) = if n == 0 { (1, 1) } else { (2, if tall { 1 } else { 2 }) };
                for y in 0..height / down_chroma {
                    let line = std::slice::from_raw_parts_mut((*f).data[n].add(y * (*f).linesize[n] as usize), width / across_chroma);
                    for (x, sample) in line.iter_mut().enumerate() {
                        let patch = y * down_chroma / PATCH * across + x * across_chroma / PATCH;
                        *sample = colour(patch)[n];
                    }
                }
            }
            let packet = ffi::Packet(ff::av_packet_alloc());
            check(ff::avcodec_send_frame(c, f), "encode").unwrap();
            check(ff::avcodec_receive_packet(c, packet.0), "encoded").unwrap();
            let jpeg = std::slice::from_raw_parts((*packet.0).data, (*packet.0).size as usize);
            without_tables(jpeg)
        }
    }

    /// `jpeg` without its segments of Huffman tables.
    fn without_tables(jpeg: &[u8]) -> Vec<u8> {
        let (mut kept, mut at, mut left_out) = (jpeg[..2].to_vec(), 2, 0);
        while jpeg[at + 1] != 0xda {
            let end = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
            if jpeg[at + 1] == 0xc4 {
                left_out += 1;
            } else {
                kept.extend_from_slice(&jpeg[at..end]);
            }
            at = end;
        }
        assert!(left_out > 0);
        kept.extend_from_slice(&jpeg[at..]);
        kept
    }

    fn colours() -> Vec<[u8; 3]> {
        let steps = || [0, 40, 90, 128, 170, 220, 255];
        steps().into_iter().flat_map(|y| steps().into_iter().flat_map(move |u| steps().map(|v| [y, u, v]))).collect()
    }

    #[test]
    fn both_kinds_of_chroma_decode_to_bt_709_in_limited_range_within_two_units() {
        let colours = colours();
        let mut mjpeg = Mjpeg::new().unwrap();
        for tall in [false, true, false] {
            let at = Instant::now();
            let frame = mjpeg.decode(&camera_jpeg(&colours, 20, tall), at).unwrap();
            assert_eq!((frame.picture.width(), frame.picture.height(), frame.capture_time), (320, 288, at));
            let planes = frame.picture.planes();
            for (n, yuv) in colours.iter().enumerate() {
                let (left, top) = (n % 20 * PATCH, n / 20 * PATCH);
                let wanted = exact(yuv.map(f64::from), Colour::JPEG);
                for ((plane, wanted), scale) in planes.iter().zip(wanted).zip([1, 2, 2]) {
                    for y in top / scale..(top + PATCH) / scale {
                        for is in &plane.line(y)[left / scale..(left + PATCH) / scale] {
                            assert!((f64::from(*is) - wanted).abs() <= 2.0, "4:2:2 {tall}, {yuv:?}: {is}, not {wanted}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_broken_picture_is_an_error_and_the_next_one_decodes() {
        let jpeg = camera_jpeg(&colours(), 20, true);
        let mut mjpeg = Mjpeg::new().unwrap();
        let mut damaged = jpeg.clone();
        damaged[jpeg.len() / 2..][..40].fill(0x5a);
        for broken in [&[][..], &[0; 100], &jpeg[..2], &jpeg[..100], &jpeg[..jpeg.len() / 2], &jpeg[..jpeg.len() - 200], &damaged] {
            assert!(mjpeg.decode(broken, Instant::now()).is_err(), "{} bytes", broken.len());
            assert!(mjpeg.decode(&jpeg, Instant::now()).is_ok());
        }
        // Without its last marker, as some cameras send every one.
        assert!(mjpeg.decode(&jpeg[..jpeg.len() - 2], Instant::now()).is_ok());
    }
}
