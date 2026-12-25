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

/// Decodes MJPG (4:2:0, 4:2:2, 4:4:4, 4:4:0, and grayscale) to planar BT.709 limited-range 4:2:0.
pub struct Mjpeg {
    codec: Codec,
    packet: ffi::Packet,
    frame: Frame,
    maker: FrameMaker,
    u_buf: Vec<u8>,
    v_buf: Vec<u8>,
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
        Ok(Mjpeg { codec, packet, frame: Frame::alloc()?, maker: FrameMaker::new(), u_buf: Vec::new(), v_buf: Vec::new() })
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
        let is = |formats: &[ff::AVPixelFormat]| formats.iter().any(|format| frame.format == *format as i32);
        let plane = |n: usize, pw: usize, ph: usize| {
            let stride = usize::try_from(frame.linesize[n]).ok().filter(|stride| *stride >= pw && ph > 0);
            let stride = stride.ok_or_else(|| Error::Media("an MJPG picture without lines".into()))?;
            // SAFETY: a decoded frame's plane has `ph` lines `stride` apart, each with `pw`
            // samples, and lives as long as the frame.
            let bytes = unsafe { std::slice::from_raw_parts(frame.data[n], stride * (ph - 1) + pw) };
            Ok::<_, Error>(Plane { width: pw, height: ph, stride, bytes })
        };
        let half = width.div_ceil(2);
        // Full range, unless the JPEG itself says otherwise.
        let colour = Colour { full_range: frame.color_range != ff::AVColorRange::AVCOL_RANGE_MPEG, ..Colour::JPEG };
        if is(&[ff::AVPixelFormat::AV_PIX_FMT_YUVJ420P, ff::AVPixelFormat::AV_PIX_FMT_YUV420P]) {
            let lines = height.div_ceil(2);
            let planes = [plane(0, width, height)?, plane(1, half, lines)?, plane(2, half, lines)?];
            return self.maker.frame(&Samples::I420(planes), colour, capture_time);
        }
        if is(&[ff::AVPixelFormat::AV_PIX_FMT_YUVJ422P, ff::AVPixelFormat::AV_PIX_FMT_YUV422P]) {
            let planes = [plane(0, width, height)?, plane(1, half, height)?, plane(2, half, height)?];
            return self.maker.frame(&Samples::I422(planes), colour, capture_time);
        }
        if is(&[ff::AVPixelFormat::AV_PIX_FMT_YUVJ444P, ff::AVPixelFormat::AV_PIX_FMT_YUV444P]) {
            let y = plane(0, width, height)?;
            downsample_h2(&plane(1, width, height)?, &mut self.u_buf);
            downsample_h2(&plane(2, width, height)?, &mut self.v_buf);
            let u = Plane { width: half, height, stride: half, bytes: &self.u_buf };
            let v = Plane { width: half, height, stride: half, bytes: &self.v_buf };
            return self.maker.frame(&Samples::I422([y, u, v]), colour, capture_time);
        }
        if is(&[ff::AVPixelFormat::AV_PIX_FMT_YUVJ440P, ff::AVPixelFormat::AV_PIX_FMT_YUV440P]) {
            let lines = height.div_ceil(2);
            let y = plane(0, width, height)?;
            downsample_h2(&plane(1, width, lines)?, &mut self.u_buf);
            downsample_h2(&plane(2, width, lines)?, &mut self.v_buf);
            let u = Plane { width: half, height: lines, stride: half, bytes: &self.u_buf };
            let v = Plane { width: half, height: lines, stride: half, bytes: &self.v_buf };
            return self.maker.frame(&Samples::I420([y, u, v]), colour, capture_time);
        }
        if is(&[ff::AVPixelFormat::AV_PIX_FMT_GRAY8]) {
            let lines = height.div_ceil(2);
            let len = half * lines;
            self.u_buf.clear();
            self.u_buf.resize(len, 128);
            self.v_buf.clear();
            self.v_buf.resize(len, 128);
            let y = plane(0, width, height)?;
            let u = Plane { width: half, height: lines, stride: half, bytes: &self.u_buf };
            let v = Plane { width: half, height: lines, stride: half, bytes: &self.v_buf };
            return self.maker.frame(&Samples::I420([y, u, v]), colour, capture_time);
        }
        Err(Error::Media(format!("an MJPG picture in unsupported pixel format {}", frame.format)))
    }
}

/// Downsamples a full-width chroma plane 2:1 horizontally with rounded averaging.
fn downsample_h2(src: &Plane<'_>, dst: &mut Vec<u8>) {
    let half = src.width.div_ceil(2);
    dst.clear();
    dst.reserve(half * src.height);
    for row in 0..src.height {
        let line = &src.line(row)[..src.width];
        let (pairs, rem) = line.as_chunks::<2>();
        for &[a, b] in pairs {
            dst.push((u16::from(a) + u16::from(b)).div_ceil(2) as u8);
        }
        if let Some(&last) = rem.first() {
            dst.push(last);
        }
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

    fn encode_mjpeg_format(format: ff::AVPixelFormat, width: usize, height: usize, fill: impl Fn(usize, usize, usize) -> u8) -> Vec<u8> {
        let mut options = Options::new(&[("huffman", "default".into())]);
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
            let planes = if format == ff::AVPixelFormat::AV_PIX_FMT_GRAY8 { 1 } else { 3 };
            for n in 0..planes {
                let (pw, ph) = match (n, format) {
                    (0, _) => (width, height),
                    (_, ff::AVPixelFormat::AV_PIX_FMT_YUV444P) => (width, height),
                    (_, ff::AVPixelFormat::AV_PIX_FMT_YUV422P) => (width / 2, height),
                    (_, ff::AVPixelFormat::AV_PIX_FMT_YUV440P) => (width, height / 2),
                    _ => unreachable!(),
                };
                for y in 0..ph {
                    let line = std::slice::from_raw_parts_mut((*f).data[n].add(y * (*f).linesize[n] as usize), pw);
                    for (x, sample) in line.iter_mut().enumerate() {
                        *sample = fill(n, x, y);
                    }
                }
            }
            let packet = ffi::Packet(ff::av_packet_alloc());
            check(ff::avcodec_send_frame(c, f), "encode").unwrap();
            check(ff::avcodec_receive_packet(c, packet.0), "encoded").unwrap();
            std::slice::from_raw_parts((*packet.0).data, (*packet.0).size as usize).to_vec()
        }
    }

    #[test]
    fn yuv444_yuv440_and_gray8_mjpeg_frames_decode_to_bt709_limited_420() {
        let mut mjpeg = Mjpeg::new().unwrap();
        let at = Instant::now();
        let yuv444 = encode_mjpeg_format(ff::AVPixelFormat::AV_PIX_FMT_YUV444P, 32, 32, |n, _, _| [180, 90, 160][n]);
        let yuv440 = minimal_yuv440_jpeg_180_90_160();
        for (label, jpeg, size) in [("yuv444p", &yuv444, (32, 32)), ("yuv440p", &yuv440, (8, 16))] {
            let frame = mjpeg.decode(jpeg, at).unwrap();
            assert_eq!((frame.picture.width(), frame.picture.height()), size);
            let wanted = exact([180.0, 90.0, 160.0], Colour::JPEG);
            let planes = frame.picture.planes();
            for (plane, w) in planes.iter().zip(wanted) {
                assert!(
                    (f64::from(plane.line(plane.height / 2)[plane.width / 2]) - w).abs() <= 3.0,
                    "{label}: got {}, want {w}",
                    plane.line(plane.height / 2)[plane.width / 2]
                );
            }
        }
        let gray = minimal_gray8_jpeg_180();
        let frame = mjpeg.decode(&gray, at).unwrap();
        assert_eq!((frame.picture.width(), frame.picture.height()), (8, 8));
        let wanted = exact([180.0, 128.0, 128.0], Colour::JPEG);
        let planes = frame.picture.planes();
        assert!((f64::from(planes[0].line(4)[4]) - wanted[0]).abs() <= 3.0, "got {}, want {}", planes[0].line(4)[4], wanted[0]);
        assert_eq!(planes[1].line(2)[2], 128);
        assert_eq!(planes[2].line(2)[2], 128);
    }

    fn append_standard_lum_dht(jpeg: &mut Vec<u8>) {
        jpeg.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x1f, 0x00,
            0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
        ]);
        jpeg.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0xb5, 0x10,
            0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7d,
            0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
            0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
            0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
            0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
            0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
            0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
            0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
            0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
            0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
            0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
            0xf9, 0xfa,
        ]);
    }

    /// Minimal valid 8x16 4:4:0 baseline JPEG of constant (Y=180, Cb=90, Cr=160).
    fn minimal_yuv440_jpeg_180_90_160() -> Vec<u8> {
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xff, 0xd8]); // SOI
        jpeg.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        jpeg.extend_from_slice(&[8u8; 64]);
        // SOF0: 8x16, 8-bit, 3 components: Y=1x2 (0x12), Cb=1x1 (0x11), Cr=1x1 (0x11).
        jpeg.extend_from_slice(&[
            0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x08, 0x03,
            0x01, 0x12, 0x00,
            0x02, 0x11, 0x00,
            0x03, 0x11, 0x00,
        ]);
        append_standard_lum_dht(&mut jpeg);
        // SOS: 3 components, all using DC table 0 and AC table 0.
        jpeg.extend_from_slice(&[0xff, 0xda, 0x00, 0x0c, 0x03, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x3f, 0x00]);
        // Pack 4 DC-only blocks (Y0=+52, Y1=0, Cb=-38, Cr=+32) padded with 1s and byte-stuffed.
        let (mut acc, mut nbits) = (0u32, 0u8);
        let mut push = |bits: u32, len: u8| {
            acc = (acc << len) | bits;
            nbits += len;
            while nbits >= 8 {
                nbits -= 8;
                let byte = (acc >> nbits) as u8;
                jpeg.push(byte);
                if byte == 0xff {
                    jpeg.push(0x00);
                }
            }
        };
        push(0b11_1011_0100_1010, 14); // Y0: DC +52, EOB
        push(0b00_1010, 6); // Y1: DC 0, EOB
        push(0b11_1001_1001_1010, 14); // Cb: DC -38, EOB
        push(0b11_1010_0000_1010, 14); // Cr: DC +32, EOB (total = 48 bits, exact byte boundary)
        jpeg.extend_from_slice(&[0xff, 0xd9]); // EOI
        jpeg
    }

    /// Minimal valid 8x8 1-component baseline grayscale JPEG of constant luma 180 (DC = 52 * 8).
    fn minimal_gray8_jpeg_180() -> Vec<u8> {
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xff, 0xd8]); // SOI
        // DQT: table 0, all entries 8 so DC coeff 52 reconstructs to 128 + 52 = 180.
        jpeg.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        jpeg.extend_from_slice(&[8u8; 64]);
        // SOF0: 8x8, 8-bit, 1 component (id=1, 1x1 sampling, qtable=0).
        jpeg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
        append_standard_lum_dht(&mut jpeg);
        // SOS: 1 component (id=1, DC=0, AC=0).
        jpeg.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00]);
        // DC diff = +52 (cat 6: code 1110 + bits 110100), EOB = 1010 -> 11101101 00101011.
        jpeg.extend_from_slice(&[0xed, 0x2b]);
        jpeg.extend_from_slice(&[0xff, 0xd9]); // EOI
        jpeg
    }
}
