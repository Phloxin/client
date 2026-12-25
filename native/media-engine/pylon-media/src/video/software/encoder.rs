// libopenh264 through FFmpeg: H264 encoded on the CPU, for a machine without an encoder on its GPU.
//
// One packet a frame and no frame held back. Key frames only where one is asked for and at an
// encoder's first frame: a changed bitrate or frame rate goes into the open encoder, which
// ffmpeg-openh264-reconfig.patch makes it take without one (the build must carry it; opening fails
// otherwise).

use std::{ffi::c_void, sync::Arc, time::Instant};

use ffmpeg_sys_next as ff;

use super::{
    convert::Converter,
    picture::{I420, MemoryFrame, PicturePool},
};
use crate::{
    Error, VideoCodec,
    source::check_fps,
    video::{
        EncodeCost, EncoderConfig, EncoderInfo, FLOOR_H264, FrameEncoder, Packet,
        ffi::{self, Codec, Frame, Options, check},
        sizing::{EncodeLimits, Resizes, encoded_size},
        stages::StageLog,
    },
};

/// What libopenh264 encodes: from one macroblock up to H264's largest picture (level 5.2).
const LIMITS: EncodeLimits = EncodeLimits { min: (16, 16), max: (4096, 2304) };
/// It takes no rate of 0 (FFmpeg would put its own 2 Mbps in that place), and none so high that the
/// peak over it passes the highest level's.
const BITRATES: std::ops::RangeInclusive<u64> = 10_000..=160_000_000;
/// More threads than this did not make it faster on the machines measured.
const MOST_THREADS: usize = 4;
/// Up to this many pixels (320x180, a camera's small layer) one thread is enough.
const ONE_THREAD_PIXELS: u64 = 320 * 180;
/// Each thread encodes a slice, and libopenh264's rate control wants four rows of macroblocks in one:
/// it does not open with less.
const LINES_PER_THREAD: usize = 4 * 16;

/// The stages of a frame that `PYLON_MEDIA_ENCODE_TIMING` times: opening the encoder, converting
/// the picture, encoding it.
const STAGES: [&str; 3] = ["open", "convert", "encode"];
const OPEN: usize = 0;
const CONVERT: usize = 1;
const ENCODE: usize = 2;

/// Threads to encode a picture of `size` with on a machine with `cores`: half of them, so that the
/// rest of the call keeps some.
fn threads(size: (u32, u32), cores: usize) -> usize {
    if u64::from(size.0) * u64::from(size.1) <= ONE_THREAD_PIXELS {
        return 1;
    }
    (cores / 2).min(size.1.next_multiple_of(16) as usize / LINES_PER_THREAD).clamp(1, MOST_THREADS)
}

/// libopenh264's name for `codec`'s profile, an error for a codec it does not encode.
fn profile(codec: VideoCodec) -> Result<&'static str, Error> {
    match codec {
        VideoCodec::H264 => Ok("constrained_baseline"),
        VideoCodec::H264High => Ok("high"),
        VideoCodec::Av1 => Err(Error::Media(format!("the encoder in software does not encode {}", codec.name()))),
    }
}

/// An open encoder, for pictures of one size.
struct Open {
    context: Codec,
    size: (u32, u32),
    bitrate: u64,
    divisor: u32,
    /// Nothing encoded yet: the first frame is a key frame.
    fresh: bool,
}

/// H264 on the CPU with libopenh264: `H264High`, or `H264` for Constrained Baseline.
///
/// As a `FrameEncoder` it takes packed pictures and converts them. A picture that is planar already
/// goes in through `encode_planar`, at the size `size_for` says.
pub struct SoftwareEncoder {
    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
    preview: Option<crate::video::preview::PreviewWorker<Arc<I420>>>,
    config: EncoderConfig,
    codec: VideoCodec,
    resizes: Resizes,
    /// The cap on the encoded picture, `None` for the share's own maximum.
    cap: Option<(u32, u32)>,
    /// The newest input picture's size.
    input: Option<(u32, u32)>,
    open: Option<Open>,
    /// The last picture encoded, for a key frame when nothing new comes.
    kept: Option<Arc<I420>>,
    pool: PicturePool,
    converter: Converter,
    packet: ffi::Packet,
    /// Counted in frames of the full rate, so that the encoder sees the time between those it gets.
    pts: i64,
    cost: Option<EncodeCost>,
    stages: StageLog,
    /// Makes every opening fail, to test that the running encoder stays.
    #[cfg(test)]
    fail_open: bool,
}

// SAFETY: the FFmpeg objects are only touched by the thread that owns the encoder.
unsafe impl Send for SoftwareEncoder {}

impl SoftwareEncoder {
    /// Checks that this FFmpeg has the encoder. It is opened by the first picture.
    pub fn new(config: EncoderConfig, codec: VideoCodec) -> Result<Self, Error> {
        if config.width < 16 || config.height < 16 || config.width > 4096 || config.height > 4096 {
            return Err(Error::invalid(format!("size {}x{} is not in 16 to 4096", config.width, config.height)));
        }
        check_fps(config.fps)?;
        profile(codec)?;
        ffi::quiet_logs();
        encoder()?;
        // SAFETY: plain allocation.
        let packet = ffi::Packet(unsafe { ff::av_packet_alloc() });
        if packet.0.is_null() {
            return Err(Error::Media("av_packet_alloc failed".into()));
        }
        Ok(SoftwareEncoder {
            #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
            preview: None,
            config,
            codec,
            resizes: Resizes::default(),
            cap: None,
            input: None,
            open: None,
            kept: None,
            pool: PicturePool::new(),
            converter: Converter::new(),
            packet,
            pts: 0,
            cost: None,
            stages: StageLog::new(&STAGES),
            #[cfg(test)]
            fail_open: false,
        })
    }

    /// The size a picture of `input` is encoded at under the smaller of the share's maximum and
    /// `cap`.
    fn wanted_under(&self, cap: Option<(u32, u32)>, input: (u32, u32)) -> (u32, u32) {
        let (width, height) = cap.map_or((self.config.width, self.config.height), |(w, h)| (self.config.width.min(w), self.config.height.min(h)));
        encoded_size(input.0, input.1, (width, height), LIMITS)
    }

    /// The size the next picture, captured at `width` by `height`, is to be encoded at. A new size
    /// is taken up here, by opening the encoder again, once it has settled; until then, and when
    /// the encoder does not open at it, pictures are scaled to the size it runs at. That can be
    /// larger than the picture captured.
    pub fn size_for(&mut self, width: u32, height: u32) -> (u32, u32) {
        self.input = Some((width, height));
        let wanted = self.wanted_under(self.cap, (width, height));
        let running = self.open.as_ref().map(|open| open.size);
        let (size, reopen) = self.resizes.decide(Instant::now(), wanted, running);
        let Some(running) = running.filter(|_| reopen) else {
            return size;
        };
        // The new encoder is opened before the running one goes, which stays if that fails.
        match self.open_at(size) {
            Ok(open) => {
                tracing::info!(from = ?running, to = ?size, "encoder opened again at the new size");
                self.open = Some(open);
                // Of the old size.
                self.kept = None;
                size
            }
            Err(error) => {
                tracing::warn!(%error, from = ?running, to = ?size, "the encoder did not open at the new size, it stays at the running one");
                self.resizes.rearm(size, Instant::now());
                running
            }
        }
    }

    /// A picture of `size` to write and hand to `encode_planar`. It holds whatever an earlier one
    /// left in it.
    pub fn picture(&self, size: (u32, u32)) -> Result<I420, Error> {
        I420::new(&self.pool, size.0, size.1)
    }

    /// Encodes `picture`, of the size `size_for` said, as a key frame when `key`. `before` is what
    /// the picture has cost until here; the encoding is added to it for `cost`.
    pub fn encode_planar(&mut self, picture: I420, before: EncodeCost, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        let picture = Arc::new(picture);
        self.kept = Some(picture.clone());
        self.encode_picture(&picture, before, bitrate, divisor, key)
    }

    fn encode_picture(&mut self, picture: &Arc<I420>, before: EncodeCost, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        let size = (picture.width(), picture.height());
        if self.open.is_none() {
            self.open = Some(self.open_at(size)?);
        }
        let Some(open) = self.open.as_mut().filter(|open| open.size == size) else {
            return Err(Error::Media(format!("a picture of {}x{} for an encoder of another size", size.0, size.1)));
        };
        self.stages.mark(OPEN);
        // A new encoder starts with a key frame whether asked or not.
        let fresh = std::mem::take(&mut open.fresh);
        let key = key || fresh;
        let divisor = divisor.max(1);
        let pts = self.pts;
        self.pts += i64::from(divisor);

        let began = Instant::now();
        let frame = frame_of(picture)?;
        // SAFETY: the frame and the packet are owned by guards, the codec lives in self.
        let packet = unsafe {
            let context = open.context.0;
            // With the patch the open encoder takes a new rate with this frame.
            if open.bitrate != bitrate {
                set_bitrate(context, bitrate);
                open.bitrate = bitrate;
            }
            if open.divisor != divisor {
                (*context).framerate = ff::AVRational { num: self.config.fps as i32, den: divisor as i32 };
                open.divisor = divisor;
            }
            (*frame.0).pts = pts;
            (*frame.0).pict_type = if key {
                ff::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                ff::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            check(ff::avcodec_send_frame(context, frame.0), "encode")?;
            let received = ff::avcodec_receive_packet(context, self.packet.0);
            if received == ff::AVERROR(ff::EAGAIN) {
                return Err(Error::Media("the encoder held a frame back".into()));
            }
            check(received, "encoded packet")?;
            let packet = &*self.packet.0;
            let data = std::slice::from_raw_parts(packet.data, packet.size as usize).to_vec();
            let key_flag: i32 = ff::AV_PKT_FLAG_KEY as _;
            let key = packet.flags & key_flag != 0;
            ff::av_packet_unref(self.packet.0);
            Packet { data, key }
        };
        self.cost = Some(EncodeCost { total: before.total + began.elapsed(), fixed: before.fixed });
        self.stages.mark(ENCODE);
        self.stages.end();
        Ok(packet)
    }

    /// Converts `frame` to a planar picture of `size`.
    fn convert(&mut self, frame: &MemoryFrame, size: (u32, u32)) -> Result<I420, Error> {
        let mut picture = self.picture(size)?;
        // Not larger than the frame: the converter only makes pictures smaller.
        let fits = (size.0.min(frame.width & !1), size.1.min(frame.height & !1));
        if fits == size {
            self.converter.convert(&frame.packed(), &mut picture)?;
        } else if fits.0 == 0 || fits.1 == 0 {
            // One pixel wide or high, which has no planar picture: black.
            for (mut plane, value) in picture.planes_mut().into_iter().zip([16, 128, 128]) {
                (0..plane.height).for_each(|y| plane.line(y).fill(value));
            }
        } else {
            // A window made smaller, until its size is taken up, or one under the smallest size.
            let mut smaller = self.picture(fits)?;
            self.converter.convert(&frame.packed(), &mut smaller)?;
            enlarge(&smaller, &mut picture);
        }
        Ok(picture)
    }

    /// An encoder for pictures of `size`, at the share's start bitrate until a frame sets its own.
    fn open_at(&self, size: (u32, u32)) -> Result<Open, Error> {
        #[cfg(test)]
        if self.fail_open {
            return Err(Error::Media("opening fails in this test".into()));
        }
        let fps = self.config.fps as i32;
        let bitrate = self.config.start_bitrate;
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let threads = threads(size, cores) as i32;
        let codec = encoder()?;
        let mut options = Options::new(&[
            ("profile", profile(self.codec)?.into()),
            ("rc_mode", "bitrate".into()),
            ("allow_skip_frames", "0".into()),
            ("loopfilter", "1".into()),
            // From the patch. The other usage type, for screens, was five times slower and did not
            // follow the bitrate; the scene change detection makes key frames nobody asked for.
            ("usage_type", "camera".into()),
            ("scene_change_detect", "0".into()),
        ]);
        // SAFETY: the context is checked, owned by a guard and filled in before it is opened.
        let context = unsafe {
            let context = Codec(ff::avcodec_alloc_context3(codec));
            if context.0.is_null() {
                return Err(Error::Media("avcodec_alloc_context3 failed".into()));
            }
            let c = context.0;
            (*c).width = size.0 as i32;
            (*c).height = size.1 as i32;
            (*c).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_YUV420P;
            (*c).time_base = ff::AVRational { num: 1, den: fps };
            (*c).framerate = ff::AVRational { num: fps, den: 1 };
            // No key frames on a timer, no B frames.
            (*c).gop_size = i32::MAX;
            (*c).max_b_frames = 0;
            // Its threads each encode slices of their own.
            (*c).thread_count = threads;
            (*c).slices = threads;
            set_bitrate(c, bitrate);
            // BT.709 limited range in the VUI, what the conversion makes.
            (*c).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            (*c).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            (*c).color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            (*c).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            check(ff::avcodec_open2(c, codec, &mut options.0), "open libopenh264")?;
            context
        };
        let left = options.left_over();
        if !left.is_empty() {
            return Err(Error::Media(format!("libopenh264 did not take {left:?}: FFmpeg without ffmpeg-openh264-reconfig.patch?")));
        }
        tracing::info!(width = size.0, height = size.1, fps, bitrate, threads, codec = self.codec.name(), "libopenh264 open");
        Ok(Open { context, size, bitrate, divisor: 1, fresh: true })
    }
}

impl FrameEncoder for SoftwareEncoder {
    type Frame = MemoryFrame;

    fn encode(&mut self, frame: &MemoryFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        self.stages.begin();
        let size = self.size_for(frame.width, frame.height);
        self.stages.mark(OPEN);
        let began = Instant::now();
        let picture = self.convert(frame, size)?;
        self.stages.mark(CONVERT);
        // The conversion's time is in the pixels captured, whatever the size encoded at.
        let conversion = began.elapsed();
        self.encode_planar(picture, EncodeCost { total: conversion, fixed: conversion }, bitrate, divisor, key)
    }

    fn encode_kept(&mut self, bitrate: u64, divisor: u32, key: bool) -> Result<Option<Packet>, Error> {
        let Some(kept) = self.kept.clone() else {
            return Ok(None);
        };
        self.stages.begin();
        self.encode_picture(&kept, EncodeCost::default(), bitrate, divisor, key).map(Some)
    }

    fn resize_due(&self) -> Option<Instant> {
        self.open.as_ref().and(self.resizes.due())
    }

    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
    fn offer_preview(&mut self, preview: &Arc<crate::video::preview::Preview>) -> bool {
        let Some(kept) = &self.kept else {
            return false;
        };
        if self.preview.is_none() {
            match crate::video::preview::PreviewWorker::start(preview.clone(), || Ok(I420Preview::default())) {
                Ok(worker) => self.preview = Some(worker),
                Err(error) => {
                    preview.fail(preview.current().0, format!("preview: {error}"));
                    return false;
                }
            }
        }
        self.preview.as_ref().is_some_and(|worker| worker.offer(kept.clone()))
    }

    fn set_size_cap(&mut self, cap: Option<(u32, u32)>) {
        self.cap = cap;
        // Asked for now, so a still screen takes it up too (through `resize_due`).
        if let Some(input) = self.input {
            let wanted = self.wanted_under(cap, input);
            if let Some(open) = &self.open {
                self.resizes.want(Instant::now(), wanted, open.size);
            } else if self.kept.as_ref().is_some_and(|kept| (kept.width(), kept.height()) != wanted) {
                self.kept = None;
            }
        }
    }

    fn size_under(&self, cap: Option<(u32, u32)>) -> Option<(u32, u32)> {
        self.input.map(|input| self.wanted_under(cap, input))
    }

    fn size_floor(&self) -> Option<f64> {
        Some(FLOOR_H264)
    }

    fn running_size(&self) -> Option<(u32, u32)> {
        self.open.as_ref().map(|open| open.size)
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), Error> {
        profile(codec)?;
        // The next picture opens the encoder, the kept one too: on a still screen that is the new
        // codec's first, unless a pending size cap already made the kept picture's size stale.
        self.open = None;
        self.codec = codec;
        if let (Some(input), Some(kept)) = (self.input, &self.kept)
            && (kept.width(), kept.height()) != self.wanted_under(self.cap, input)
        {
            self.kept = None;
        }
        tracing::info!(codec = codec.name(), "the encoder opens in another codec at the next frame");
        Ok(())
    }

    fn cost(&self) -> Option<EncodeCost> {
        self.cost
    }

    fn info(&self) -> Option<EncoderInfo> {
        Some(EncoderInfo { name: "libopenh264", hardware: false })
    }
}

/// Preview maker for CPU I420 frames (BT.709 limited range -> shrunk BT.601 full range JPEG).
#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
#[derive(Default)]
struct I420Preview {
    pool: PicturePool,
    shrinker: super::scale::Shrinker,
    jpeg: Option<crate::video::jpeg::Jpeg>,
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
impl crate::video::preview::PreviewMaker for I420Preview {
    type Frame = Arc<I420>;

    fn make(
        &mut self,
        frame: &Arc<I420>,
        max: (u32, u32),
        times: &mut crate::video::preview::StageTimes,
    ) -> Result<Option<crate::video::preview::PreviewPicture>, Error> {
        use crate::video::{
            jpeg::jpeg_for,
            preview::{PreviewPicture, Stage, fit},
            preview_cpu::bt709_limited_to_jpeg,
        };
        let input_size = (frame.width(), frame.height());
        let output = fit(input_size.0, input_size.1, max.0, max.1);
        let shrink_start = times.start();
        let shrunk = if output == input_size {
            None
        } else {
            let mut small = I420::new(&self.pool, output.0, output.1)?;
            self.shrinker.shrink(frame, &mut small)?;
            Some(small)
        };
        times.done(Stage::Shrink, shrink_start);

        let src = shrunk.as_ref().unwrap_or(frame.as_ref());
        let [src_y, src_u, src_v] = src.planes();
        let jpeg = jpeg_for(&mut self.jpeg, output)?;
        {
            let mut planes = jpeg.planes()?;
            let colour_start = times.start();
            for y in 0..planes.height {
                planes.y[y * planes.y_stride..][..planes.width].copy_from_slice(src_y.line(y));
            }
            let chroma_h = planes.height.div_ceil(2);
            let chroma_w = planes.width.div_ceil(2);
            for y in 0..chroma_h {
                planes.u[y * planes.u_stride..][..chroma_w].copy_from_slice(src_u.line(y));
                planes.v[y * planes.v_stride..][..chroma_w].copy_from_slice(src_v.line(y));
            }
            bt709_limited_to_jpeg(&mut planes);
            times.done(Stage::Colour, colour_start);
        }
        let jpeg_start = times.start();
        let data = jpeg.encode()?;
        times.done(Stage::Jpeg, jpeg_start);
        Ok(Some(PreviewPicture { width: output.0, height: output.1, jpeg: data }))
    }
}

/// FFmpeg's libopenh264 encoder, an error when this build has none.
fn encoder() -> Result<*const ff::AVCodec, Error> {
    // SAFETY: a lookup by a terminated name.
    let codec = unsafe { ff::avcodec_find_encoder_by_name(c"libopenh264".as_ptr()) };
    if codec.is_null() {
        return Err(Error::Media("this FFmpeg has no libopenh264 encoder".into()));
    }
    Ok(codec)
}

/// The target and the peak over it, which must not be the same: libopenh264 then stays under the
/// target.
///
/// # Safety
/// `context` is a valid codec context.
unsafe fn set_bitrate(context: *mut ff::AVCodecContext, bitrate: u64) {
    let bitrate = bitrate.clamp(*BITRATES.start(), *BITRATES.end()) as i64;
    // SAFETY: as the caller promises.
    unsafe {
        (*context).bit_rate = bitrate;
        (*context).rc_max_rate = bitrate * 3 / 2;
    }
}

/// An FFmpeg frame of `picture`'s own bytes, which it keeps alive: without buffers of its own FFmpeg
/// would copy them for every frame.
fn frame_of(picture: &Arc<I420>) -> Result<Frame, Error> {
    /// Gives back the reference to the picture that a buffer was made with.
    unsafe extern "C" fn release(picture: *mut c_void, _bytes: *mut u8) {
        // SAFETY: the pointer `Arc::into_raw` gave when the buffer was made; FFmpeg calls this once.
        drop(unsafe { Arc::from_raw(picture.cast_const().cast::<I420>()) });
    }

    let frame = Frame::alloc()?;
    let read_only: i32 = ff::AV_BUFFER_FLAG_READONLY as _;
    for (n, plane) in picture.planes().into_iter().enumerate() {
        let owner = Arc::into_raw(picture.clone());
        // SAFETY: the frame is fresh and has room for three planes. The bytes live as long as the
        // picture, of which the buffer holds a reference, and nobody writes to them: the buffer is
        // read-only, and the picture is shared.
        unsafe {
            let bytes = plane.bytes.as_ptr().cast_mut();
            let buffer = ff::av_buffer_create(bytes, plane.bytes.len(), Some(release), owner.cast_mut().cast(), read_only);
            if buffer.is_null() {
                drop(Arc::from_raw(owner));
                return Err(Error::Media("av_buffer_create failed".into()));
            }
            (*frame.0).buf[n] = buffer;
            (*frame.0).data[n] = bytes;
            (*frame.0).linesize[n] = plane.stride as i32;
        }
    }
    // SAFETY: the frame is ours.
    unsafe {
        (*frame.0).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
        (*frame.0).width = picture.width() as i32;
        (*frame.0).height = picture.height() as i32;
        (*frame.0).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        (*frame.0).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
    }
    Ok(frame)
}

/// Writes `from` into the larger `to`, each sample repeated: for the second at most in which a
/// smaller window's size settles.
fn enlarge(from: &I420, to: &mut I420) {
    let mut xs = Vec::new();
    for (from, to) in from.planes().into_iter().zip(to.planes_mut()) {
        let (from_w, from_h, to_w, to_h, to_stride) = (from.width, from.height, to.width, to.height, to.stride);
        xs.clear();
        xs.extend((0..to_w).map(|x| x * from_w / to_w));
        let mut prev_src_y: Option<usize> = None;
        for y in 0..to_h {
            let src_y = y * from_h / to_h;
            let dst_off = y * to_stride;
            if prev_src_y == Some(src_y) {
                let prev_off = (y - 1) * to_stride;
                to.bytes.copy_within(prev_off..prev_off + to_w, dst_off);
                continue;
            }
            let src_line = from.line(src_y);
            let dst_line = &mut to.bytes[dst_off..dst_off + to_w];
            for (sample, &src_x) in dst_line.iter_mut().zip(&xs) {
                *sample = src_line[src_x];
            }
            prev_src_y = Some(src_y);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{
        h264::{nal_type, nal_units},
        video::{
            pattern::{PatternDrawing, PatternKind},
            software::picture::{PackedFormat, testing::noise},
        },
    };

    fn config(width: u32, height: u32, fps: u32, start_bitrate: u64) -> EncoderConfig {
        EncoderConfig { width, height, fps, start_bitrate, filler: false }
    }

    /// The pictures of a pattern as a capture hands them over.
    struct Pictures {
        width: u32,
        height: u32,
        drawing: PatternDrawing,
        pool: PicturePool,
    }

    impl Pictures {
        fn new(width: u32, height: u32, kind: PatternKind) -> Pictures {
            Pictures { width, height, drawing: PatternDrawing::new(width as usize, height as usize, 30, kind), pool: PicturePool::new() }
        }

        fn frame(&self, n: u64) -> MemoryFrame {
            let now = Instant::now();
            let stride = self.width as usize * 4;
            let mut frame = MemoryFrame::new(&self.pool, self.width, self.height, PackedFormat::Bgrx, stride, now).unwrap();
            self.drawing.draw(n, now, frame.bytes_mut(), stride);
            frame
        }
    }

    /// Grey pictures of 480x272 with noise that the one before does not predict: the bitrate is what
    /// limits them.
    struct Noise(Vec<Vec<u8>>);

    impl Noise {
        fn new() -> Noise {
            Noise((1..=5).map(|seed| noise(480 * 272, seed).iter().map(|b| 96 + b / 4).collect()).collect())
        }

        fn picture(&self, encoder: &SoftwareEncoder, n: usize) -> I420 {
            let mut picture = encoder.picture((480, 272)).unwrap();
            let [mut y, mut u, mut v] = picture.planes_mut();
            (0..272).for_each(|line| y.line(line).copy_from_slice(&self.0[n % self.0.len()][480 * line..][..480]));
            (0..136).for_each(|line| [&mut u, &mut v].into_iter().for_each(|plane| plane.line(line).fill(128)));
            picture
        }
    }

    fn blank(width: u32, height: u32) -> MemoryFrame {
        let mut frame = MemoryFrame::new(&PicturePool::new(), width, height, PackedFormat::Bgrx, width as usize * 4, Instant::now()).unwrap();
        frame.bytes_mut().fill(191);
        frame
    }

    /// The types of a packet's NAL units.
    fn types(packet: &Packet) -> Vec<u8> {
        nal_units(&packet.data).into_iter().map(nal_type).collect()
    }

    /// A picture as FFmpeg's own decoder gives it: its size, its planes without padding, and what the
    /// stream says of its colours (range, matrix, primaries, transfer).
    #[cfg(feature = "decode")]
    pub(crate) struct Decoded {
        pub(crate) size: (u32, u32),
        pub(crate) planes: [Vec<u8>; 3],
        colour: (ff::AVColorRange, ff::AVColorSpace, ff::AVColorPrimaries, ff::AVColorTransferCharacteristic),
    }

    /// Every picture FFmpeg's H264 decoder makes of `packets`.
    #[cfg(feature = "decode")]
    pub(crate) fn decoded(packets: &[Packet]) -> Vec<Decoded> {
        let codec = Codec::open_decoder(c"h264").unwrap();
        let (packet, frame) = (ffi::Packet::alloc().unwrap(), Frame::alloc().unwrap());
        let mut pictures = Vec::new();
        for data in packets.iter().map(|packet| Some(&packet.data)).chain([None]) {
            // SAFETY: the packet is allocated with room for `data`, sent and released; without data
            // the decoder is flushed. Each decoded picture's planes are read before the frame is
            // used again.
            unsafe {
                if let Some(data) = data {
                    check(ff::av_new_packet(packet.0, data.len() as i32), "packet").unwrap();
                    std::slice::from_raw_parts_mut((*packet.0).data, data.len()).copy_from_slice(data);
                }
                check(ff::avcodec_send_packet(codec.0, if data.is_some() { packet.0 } else { std::ptr::null() }), "send a packet").unwrap();
                ff::av_packet_unref(packet.0);
                while ff::avcodec_receive_frame(codec.0, frame.0) >= 0 {
                    let f = &*frame.0;
                    let plane = |n: usize, width: i32, height: i32| {
                        (0..height as usize).flat_map(|y| std::slice::from_raw_parts(f.data[n].add(y * f.linesize[n] as usize), width as usize).to_vec()).collect()
                    };
                    pictures.push(Decoded {
                        size: (f.width as u32, f.height as u32),
                        planes: [plane(0, f.width, f.height), plane(1, f.width / 2, f.height / 2), plane(2, f.width / 2, f.height / 2)],
                        colour: (f.color_range, f.colorspace, f.color_primaries, f.color_trc),
                    });
                }
            }
        }
        pictures
    }

    /// The peak signal to noise ratio of each plane against the picture encoded, in dB.
    #[cfg(feature = "decode")]
    fn psnr(source: &I420, decoded: &Decoded) -> [f64; 3] {
        assert_eq!((source.width(), source.height()), decoded.size);
        let mut planes = source.planes().into_iter().zip(&decoded.planes).map(|(source, decoded)| {
            let source = (0..source.height).flat_map(|y| source.line(y).iter());
            let squares: u64 = source.zip(decoded).map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2)).sum();
            10.0 * (255.0 * 255.0 / (squares.max(1) as f64 / decoded.len() as f64)).log10()
        });
        std::array::from_fn(|_| planes.next().unwrap())
    }

    #[cfg(feature = "decode")]
    #[test]
    fn a_screen_decodes_to_what_was_encoded_in_the_profile_and_colours_the_stream_states() {
        for (codec, profile, constrained) in [(VideoCodec::H264, 66, true), (VideoCodec::H264High, 100, false)] {
            let mut encoder = SoftwareEncoder::new(config(640, 360, 30, 3_000_000), codec).unwrap();
            let pictures = Pictures::new(640, 360, PatternKind::Screen);
            let (mut packets, mut sources) = (Vec::new(), Vec::new());
            for n in 0..20 {
                packets.push(encoder.encode(&pictures.frame(n), 3_000_000, 1, false).unwrap());
                sources.push(encoder.kept.clone().unwrap());
            }
            // SPS: profile_idc, then the constraint flags, set 1 of them for the Constrained Baseline.
            let sps = nal_units(&packets[0].data).into_iter().find(|nal| nal_type(nal) == 7).unwrap();
            assert_eq!(sps[1], profile, "{codec:?}");
            assert_eq!(sps[2] & 0x40 != 0, constrained, "{codec:?}: {:#x}", sps[2]);
            // One picture a packet.
            let decoded = decoded(&packets);
            assert_eq!(decoded.len(), packets.len());
            for (n, (source, picture)) in sources.iter().zip(&decoded).enumerate() {
                let psnr = psnr(source, picture);
                assert!(psnr.iter().all(|&db| db >= 35.0), "{codec:?} frame {n}: {psnr:?} dB");
                let bt709 = (
                    ff::AVColorRange::AVCOL_RANGE_MPEG,
                    ff::AVColorSpace::AVCOL_SPC_BT709,
                    ff::AVColorPrimaries::AVCOL_PRI_BT709,
                    ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709,
                );
                assert!(picture.colour == bt709, "{:?}", picture.colour);
            }
        }
    }

    #[test]
    fn two_thousand_frames_have_one_key_frame_and_one_packet_each() {
        // No timer of the encoder's own, and no frame held back or skipped.
        let mut encoder = SoftwareEncoder::new(config(64, 64, 30, 200_000), VideoCodec::H264High).unwrap();
        let mut keys = Vec::new();
        for n in 0..2_000u32 {
            let mut picture = encoder.picture((64, 64)).unwrap();
            for mut plane in picture.planes_mut() {
                for y in 0..plane.height {
                    plane.line(y).iter_mut().enumerate().for_each(|(x, sample)| *sample = (3 * x as u32 + 5 * y as u32 + n) as u8);
                }
            }
            let packet = encoder.encode_planar(picture, EncodeCost::default(), 200_000, 1, false).unwrap();
            let slices = types(&packet).into_iter().filter(|kind| matches!(kind, 1 | 5)).count();
            assert_eq!(slices, 1, "frame {n}");
            if packet.key || types(&packet).contains(&5) {
                keys.push(n);
            }
        }
        assert_eq!(keys, [0]);
    }

    #[test]
    fn a_changed_bitrate_or_frame_rate_is_followed_without_a_key_frame() {
        let noise = Noise::new();
        let mut encoder = SoftwareEncoder::new(config(480, 272, 30, 3_000_000), VideoCodec::H264High).unwrap();
        let (mut frame, mut keys) = (0, Vec::new());
        // Bytes a frame over the second of two seconds at a rate.
        let mut run = |bitrate: u64, divisor: u32| {
            let frames = 30 / divisor as usize;
            let mut bytes = 0;
            for n in 0..2 * frames {
                let picture = noise.picture(&encoder, frame);
                let packet = encoder.encode_planar(picture, EncodeCost::default(), bitrate, divisor, false).unwrap();
                if packet.key || types(&packet).contains(&5) {
                    keys.push(frame);
                }
                frame += 1;
                bytes += if n < frames { 0 } else { packet.data.len() };
            }
            bytes as f64 / frames as f64
        };
        for (bitrate, divisor) in [(3_000_000, 1), (1_500_000, 1), (4_000_000, 1), (1_500_000, 2)] {
            let (bytes, wanted) = (run(bitrate, divisor), bitrate as f64 / 8.0 / 30.0 * f64::from(divisor));
            assert!((bytes / wanted - 1.0).abs() < 0.2, "{bitrate} bps, one in {divisor}: {bytes} bytes a frame, not {wanted}");
        }
        assert_eq!(keys, [0]);
    }

    #[test]
    fn a_key_frame_asked_for_is_one_with_its_parameter_sets_of_the_kept_picture_too() {
        let pictures = Pictures::new(480, 270, PatternKind::Screen);
        let mut encoder = SoftwareEncoder::new(config(480, 270, 30, 1_000_000), VideoCodec::H264).unwrap();
        assert!(encoder.encode_kept(1_000_000, 1, true).unwrap().is_none());
        assert_eq!(encoder.cost(), None);
        let mut keys = Vec::new();
        for n in 0..6 {
            let packet = encoder.encode(&pictures.frame(n), 1_000_000, 1, n == 0 || n == 3).unwrap();
            keys.push(packet.key);
            let types = types(&packet);
            assert_eq!(types.contains(&7) && types.contains(&8) && types.contains(&5), packet.key, "{types:?}");
        }
        assert_eq!(keys, [true, false, false, true, false, false]);
        // Its cost has the conversion in it, which no smaller picture saves.
        let cost = encoder.cost().unwrap();
        assert!(cost.fixed > Duration::ZERO && cost.total > cost.fixed, "{cost:?}");
        let packet = encoder.encode_kept(1_000_000, 1, true).unwrap().unwrap();
        assert!(packet.key && types(&packet).contains(&5));
        assert_eq!(encoder.cost().unwrap().fixed, Duration::ZERO);
        // FFmpeg gave back what it held of the picture.
        assert_eq!(Arc::strong_count(encoder.kept.as_ref().unwrap()), 1);
    }

    /// Lets a size asked for be taken up now, the time it waits for that behind it.
    fn settled(encoder: &mut SoftwareEncoder) {
        let long_ago = Instant::now() - Duration::from_secs(2);
        encoder.resizes.opened = Some(long_ago);
        encoder.resizes.wanted = encoder.resizes.wanted.map(|(size, _)| (size, long_ago));
    }

    #[test]
    fn a_new_size_waits_until_it_has_settled_and_opens_the_encoder_with_a_key_frame() {
        let mut encoder = SoftwareEncoder::new(config(640, 360, 30, 1_000_000), VideoCodec::H264).unwrap();
        let mut packets = Vec::new();
        let mut encode = |encoder: &mut SoftwareEncoder, width, height| {
            packets.push(encoder.encode(&blank(width, height), 1_000_000, 1, false).unwrap());
            (encoder.running_size().unwrap(), packets.last().unwrap().key)
        };
        assert_eq!(encode(&mut encoder, 640, 360), ((640, 360), true));
        // A window made smaller, narrower only, then larger than the share's maximum: until a size
        // has settled the picture is scaled to the one before, up too.
        assert_eq!(encode(&mut encoder, 402, 300), ((640, 360), false));
        assert!(encoder.resize_due().is_some());
        settled(&mut encoder);
        assert_eq!(encode(&mut encoder, 402, 300), ((402, 300), true));
        assert_eq!(encode(&mut encoder, 401, 300), ((402, 300), false));
        settled(&mut encoder);
        assert_eq!(encode(&mut encoder, 401, 300), ((400, 300), true));
        assert_eq!(encode(&mut encoder, 1280, 720), ((400, 300), false));
        // The encoder does not open at the new size: the running one goes on.
        settled(&mut encoder);
        encoder.fail_open = true;
        assert_eq!(encode(&mut encoder, 1280, 720), ((400, 300), false));
        encoder.fail_open = false;
        assert_eq!(encode(&mut encoder, 1280, 720), ((400, 300), false));
        settled(&mut encoder);
        assert_eq!(encode(&mut encoder, 1280, 720), ((640, 360), true));
        // A cap, taken up without waiting for a frame to ask for it.
        encoder.set_size_cap(Some((320, 180)));
        assert!(encoder.resize_due().is_some());
        settled(&mut encoder);
        assert_eq!(encode(&mut encoder, 1280, 720), ((320, 180), true));
        assert_eq!(encoder.size_under(None), Some((640, 360)));
        // Whatever it was scaled from, the picture is all grey.
        #[cfg(feature = "decode")]
        for picture in decoded(&packets) {
            assert!(picture.planes[0].iter().all(|y| y.abs_diff(180) <= 2), "{:?}", picture.size);
            assert!(picture.planes[1..].iter().flatten().all(|c| c.abs_diff(128) <= 2), "{:?}", picture.size);
        }
    }

    #[cfg(feature = "decode")]
    #[test]
    fn small_long_and_the_largest_pictures_are_encoded_and_decode_at_their_size() {
        for (captured, encoded) in [((1, 1), (16, 16)), ((2, 300), (16, 300)), ((16, 16), (16, 16)), ((18, 20), (18, 20)), ((4096, 18), (4096, 18)), ((854, 480), (854, 480)), ((4096, 2304), (4096, 2304))] {
            let mut encoder = SoftwareEncoder::new(config(4096, 4096, 30, 1_000_000), VideoCodec::H264High).unwrap();
            let packets: Vec<Packet> = (0..2).map(|_| encoder.encode(&blank(captured.0, captured.1), 1_000_000, 1, false).unwrap()).collect();
            let sizes: Vec<_> = decoded(&packets).iter().map(|picture| picture.size).collect();
            assert_eq!(sizes, [encoded; 2], "{captured:?}");
        }
    }

    #[test]
    fn another_codec_opens_at_the_next_picture_and_av1_is_refused() {
        let profile_of = |packet: &Packet| nal_units(&packet.data).into_iter().find(|nal| nal_type(nal) == 7).map(|sps| sps[1]);
        let mut encoder = SoftwareEncoder::new(config(320, 180, 30, 500_000), VideoCodec::H264High).unwrap();
        assert_eq!(profile_of(&encoder.encode(&blank(320, 180), 500_000, 1, true).unwrap()), Some(100));
        assert!(encoder.set_codec(VideoCodec::Av1).is_err());
        assert_eq!(profile_of(&encoder.encode(&blank(320, 180), 500_000, 1, false).unwrap()), None);
        encoder.set_codec(VideoCodec::H264).unwrap();
        // The kept picture, on a still screen.
        assert_eq!(profile_of(&encoder.encode_kept(500_000, 1, false).unwrap().unwrap()), Some(66));
        assert!(SoftwareEncoder::new(config(320, 180, 30, 500_000), VideoCodec::Av1).is_err());
    }

    #[test]
    fn a_target_of_nothing_is_encoded_at_the_least_there_is() {
        // Given 0, FFmpeg would take 2 Mbps.
        let noise = Noise::new();
        let mut encoder = SoftwareEncoder::new(config(480, 272, 30, 1_000_000), VideoCodec::H264).unwrap();
        let bytes: Vec<usize> = (0..60).map(|n| encoder.encode_planar(noise.picture(&encoder, n), EncodeCost::default(), 0, 1, false).unwrap().data.len()).collect();
        // As coarse as it gets: far under the 8 333 bytes a frame of 2 Mbps.
        assert!(bytes[30..].iter().sum::<usize>() / 30 < 4_000, "{bytes:?}");
    }

    #[test]
    fn a_wide_picture_of_any_height_opens_with_the_threads_it_gets() {
        // More slices than its rows of macroblocks allow, and the encoder does not open.
        for rows in 1..=20 {
            let size = (1280, 16 * rows);
            let mut encoder = SoftwareEncoder::new(config(size.0, size.1, 30, 1_000_000), VideoCodec::H264).unwrap();
            let picture = encoder.picture(size).unwrap();
            let packet = encoder.encode_planar(picture, EncodeCost::default(), 1_000_000, 1, false).unwrap();
            let slices = types(&packet).into_iter().filter(|&kind| kind == 5).count();
            let cores = std::thread::available_parallelism().unwrap().get();
            assert_eq!(slices, threads(size, cores), "{size:?}");
        }
    }

    #[test]
    fn half_the_cores_encode_four_at_most_and_one_a_small_picture() {
        let threads_on = |cores| threads((1920, 1080), cores);
        assert_eq!([1, 2, 3, 4, 6, 8, 32].map(threads_on), [1, 1, 1, 2, 3, 4, 4]);
        assert_eq!((threads((320, 180), 32), threads((180, 320), 32), threads((640, 360), 32)), (1, 1, 4));
        // As many as it has four rows of macroblocks for.
        assert_eq!([18, 64, 113, 180, 270].map(|height| threads((1920, height), 32)), [1, 1, 2, 3, 4]);
    }

    #[test]
    fn stale_kept_picture_is_cleared_when_size_cap_or_codec_invalidates_its_size() {
        let mut encoder = SoftwareEncoder::new(config(640, 360, 30, 1_000_000), VideoCodec::H264High).unwrap();
        let _ = encoder.encode(&blank(640, 360), 1_000_000, 1, true).unwrap();
        assert_eq!(encoder.running_size(), Some((640, 360)));
        assert!(encoder.kept.is_some());
        // Change cap while open, then switch codec before resize settles: the old 640x360 kept
        // picture must not be used to reopen the new codec at the uncapped size.
        encoder.set_size_cap(Some((320, 180)));
        encoder.set_codec(VideoCodec::H264).unwrap();
        assert!(encoder.kept.is_none(), "kept picture with stale uncapped size survived set_codec");
    }

    #[test]
    fn failed_reopen_keeps_resize_due_armed_for_retry() {
        let mut encoder = SoftwareEncoder::new(config(640, 360, 30, 1_000_000), VideoCodec::H264).unwrap();
        let _ = encoder.encode(&blank(640, 360), 1_000_000, 1, true).unwrap();
        assert_eq!(encoder.running_size(), Some((640, 360)));
        encoder.set_size_cap(Some((320, 180)));
        settled(&mut encoder);
        encoder.fail_open = true;
        let _ = encoder.encode(&blank(640, 360), 1_000_000, 1, false).unwrap();
        assert_eq!(encoder.running_size(), Some((640, 360)));
        assert!(encoder.resize_due().is_some(), "reopen failure dropped the pending resize");
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn software_encoder_delivers_preview_picture_from_kept_frame() {
        use crate::video::preview::{Preview, PreviewEvent, PreviewRequest};
        use std::sync::mpsc;

        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let preview = Preview::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        preview.request(PreviewRequest { fps: 5, max_width: 320, max_height: 180 }).unwrap();
        let mut encoder = SoftwareEncoder::new(config(640, 360, 30, 1_000_000), VideoCodec::H264).unwrap();
        assert!(!encoder.offer_preview(&preview), "no frame encoded yet");
        let _ = encoder.encode(&blank(640, 360), 1_000_000, 1, true).unwrap();
        assert!(encoder.offer_preview(&preview), "software encoder must offer its kept frame");
        match rx.recv_timeout(Duration::from_secs(2)).expect("preview event") {
            PreviewEvent::Picture(pic) => {
                assert_eq!((pic.width, pic.height), (320, 180));
                assert!(pic.jpeg.starts_with(&[0xff, 0xd8]));
            }
            PreviewEvent::Failed(msg) => panic!("preview failed: {msg}"),
        }
    }

    #[test]
    fn enlarge_matches_pixel_by_pixel_reference_across_sizes() {
        let pool = PicturePool::new();
        for (src_size, dst_size) in [((32, 18), (64, 36)), ((46, 28), (100, 62)), ((128, 72), (192, 108)), ((16, 16), (16, 16)), ((18, 14), (54, 42))] {
            let mut src = I420::new(&pool, src_size.0, src_size.1).unwrap();
            for (i, mut p) in src.planes_mut().into_iter().enumerate() {
                for y in 0..p.height {
                    p.line(y).iter_mut().enumerate().for_each(|(x, v)| *v = ((x * 7 + y * 13 + i * 53) & 0xff) as u8);
                }
            }
            let mut got = I420::new(&pool, dst_size.0, dst_size.1).unwrap();
            let mut want = I420::new(&pool, dst_size.0, dst_size.1).unwrap();
            enlarge(&src, &mut got);
            for (from, mut to) in src.planes().into_iter().zip(want.planes_mut()) {
                for y in 0..to.height {
                    let line = from.line(y * from.height / to.height);
                    let width = to.width;
                    for (x, sample) in to.line(y).iter_mut().enumerate() {
                        *sample = line[x * from.width / width];
                    }
                }
            }
            for (g, w) in got.planes().iter().zip(want.planes()) {
                for y in 0..g.height {
                    assert_eq!(g.line(y), w.line(y), "{src_size:?} -> {dst_size:?} row {y}");
                }
            }
        }
    }
}
