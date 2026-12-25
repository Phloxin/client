// libavcodec's `h264_nvenc` encoder on Linux: pictures in CPU memory converted to BT.709 limited
// range YUV420P via the AVX2 converter and uploaded by FFmpeg into NVENC.
//
// Enabled by default on NVIDIA Linux; set `PYLON_MEDIA_NVENC=0`/`off`/`false` to disable it and
// force CPU `libopenh264`. Mid-stream bitrate and frame-rate changes update the open codec
// context without reopening, relying on `reconfig_idr=0` from `nvenc-reconfig-no-idr.patch`.

use std::{
    ffi::{CStr, c_void},
    sync::Arc,
    time::Instant,
};

use ffmpeg_sys_next as ff;

use crate::{
    Error, VideoCodec,
    source::check_fps,
    video::{
        EncodeCost, EncoderConfig, EncoderInfo, FLOOR_H264, FrameEncoder, Packet, Preview, buffer_bits,
        ffi::{self, Codec, Frame, Options, check},
        jpeg::{Jpeg, jpeg_for},
        preview::{PreviewMaker, PreviewPicture, PreviewWorker, Stage, StageTimes, fit},
        preview_cpu::bt709_limited_to_jpeg,
        sizing::{EncodeLimits, Resizes, encoded_size},
        software::{
            convert::Converter,
            picture::{I420, MemoryFrame, PicturePool},
            scale::Shrinker,
        },
        stages::StageLog,
    },
};

/// The sizes encoded with `h264_nvenc`: smaller pictures are scaled up to the minimum, larger ones
/// down to fit level 5.2.
pub(crate) const LIMITS: EncodeLimits = EncodeLimits { min: (160, 120), max: (4096, 2304) };
/// Bitrate bounds passed to NVENC so rate control never sees zero or overflows level 5.2.
const BITRATES: std::ops::RangeInclusive<u64> = 10_000..=160_000_000;
/// Floor bitrate when reopening at a new size or codec.
const REOPEN_LEAST_BITRATE: u64 = 100_000;

/// The stages of a frame timed when `PYLON_MEDIA_ENCODE_TIMING=1` is set.
const STAGES: [&str; 4] = ["open", "convert", "send", "receive"];
const OPEN: usize = 0;
const CONVERT: usize = 1;
const SEND: usize = 2;
const RECEIVE: usize = 3;

/// Parses `PYLON_MEDIA_NVENC`: unset, `1`, `on` and `true` enable it (the default); `0`, `off`
/// and `false` disable it. Any other value returns `None`.
pub(crate) fn nvenc_enabled_from(text: Option<&str>) -> Option<bool> {
    let Some(text) = text else {
        return Some(true);
    };
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" => Some(true),
        "0" | "off" | "false" => Some(false),
        _ => None,
    }
}

/// Whether `h264_nvenc` is enabled (on by default on NVIDIA Linux; disabled with
/// `PYLON_MEDIA_NVENC=0`/`off`/`false`), read once per process.
pub(crate) fn nvenc_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let text = std::env::var("PYLON_MEDIA_NVENC").ok();
        let enabled = nvenc_enabled_from(text.as_deref()).unwrap_or_else(|| {
            tracing::warn!(value = ?text, "PYLON_MEDIA_NVENC must be 1/on/true or 0/off/false, defaulting to on");
            true
        });
        if text.is_some() {
            tracing::info!(enabled, "PYLON_MEDIA_NVENC override");
        }
        enabled
    })
}

/// The kernel driver of the device behind the render node `node` ("nvidia", "amdgpu", "i915"), as
/// sysfs names it; `None` where there is no such node.
pub(crate) fn kernel_driver(node: &CStr) -> Option<String> {
    let node = std::fs::canonicalize(node.to_str().ok()?).ok()?;
    let driver = std::fs::read_link(std::path::Path::new("/sys/class/drm").join(node.file_name()?).join("device/driver")).ok()?;
    Some(driver.file_name()?.to_str()?.to_owned())
}

/// Whether the primary render node is driven by NVIDIA's proprietary kernel driver.
pub(crate) fn is_nvidia_gpu() -> bool {
    kernel_driver(super::va::RENDER_NODE).as_deref() == Some("nvidia")
}

/// Whether `codec` should be advertised/encoded with `h264_nvenc` given whether NVENC is enabled,
/// the render-node kernel driver, and whether FFmpeg was built with `h264_nvenc`.
pub(crate) fn should_encode(codec: VideoCodec, enabled: bool, driver: Option<&str>, has_encoder: bool) -> bool {
    enabled && driver == Some("nvidia") && has_encoder && matches!(codec, VideoCodec::H264 | VideoCodec::H264High)
}

/// Whether `h264_nvenc` is available for `codec` on this machine.
pub(crate) fn encode_available(codec: VideoCodec) -> bool {
    should_encode(codec, nvenc_enabled(), kernel_driver(super::va::RENDER_NODE).as_deref(), check_encoder(codec).is_ok())
}

/// NVENC's profile option for `codec`, refusing codecs `h264_nvenc` does not encode.
fn profile(codec: VideoCodec) -> Result<&'static str, Error> {
    match codec {
        VideoCodec::H264 => Ok("baseline"),
        VideoCodec::H264High => Ok("high"),
        VideoCodec::Av1 => Err(Error::Media(format!("h264_nvenc does not encode {}", codec.name()))),
    }
}

/// The private options `h264_nvenc` is opened with for `codec`.
pub(crate) fn nvenc_options(codec: VideoCodec) -> Result<Vec<(&'static str, String)>, Error> {
    let profile = profile(codec)?;
    Ok(vec![
        ("preset", "p4".into()),
        ("tune", "ull".into()),
        ("zerolatency", "1".into()),
        ("delay", "0".into()),
        ("rc", "vbr".into()),
        ("profile", profile.into()),
        ("forced-idr", "1".into()),
        ("reconfig_idr", "0".into()),
    ])
}

pub(crate) fn probe_library_symbol(library: &CStr, symbol: &CStr) -> Result<(), String> {
    // SAFETY: `library` and `symbol` are NUL-terminated C strings; the opened handle is closed
    // before returning so probing never leaks a library handle.
    unsafe {
        let handle = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if handle.is_null() {
            let text = libc::dlerror();
            let reason = if text.is_null() { "no reason given".into() } else { CStr::from_ptr(text).to_string_lossy().into_owned() };
            return Err(format!("{} could not be loaded: {reason}", library.to_string_lossy()));
        }
        let found = libc::dlsym(handle, symbol.as_ptr());
        let ok = !found.is_null();
        let _ = libc::dlclose(handle);
        if ok {
            Ok(())
        } else {
            Err(format!("{} has no {}", library.to_string_lossy(), symbol.to_string_lossy()))
        }
    }
}

fn check_nvenc_library() -> Result<(), Error> {
    static AVAILABLE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    AVAILABLE
        .get_or_init(|| probe_library_symbol(c"libnvidia-encode.so.1", c"NvEncodeAPIGetMaxSupportedVersion"))
        .clone()
        .map_err(Error::Media)
}

fn check_ffmpeg_encoder(codec: VideoCodec) -> Result<*const ff::AVCodec, Error> {
    profile(codec)?;
    // SAFETY: a lookup by a terminated name.
    let encoder = unsafe { ff::avcodec_find_encoder_by_name(c"h264_nvenc".as_ptr()) };
    if encoder.is_null() {
        return Err(Error::Media("this FFmpeg has no h264_nvenc encoder".into()));
    }
    Ok(encoder)
}

/// Looks up FFmpeg's `h264_nvenc` encoder, validates `codec`, and verifies `libnvidia-encode.so.1`
/// loads and exposes `NvEncodeAPIGetMaxSupportedVersion`.
pub(crate) fn check_encoder(codec: VideoCodec) -> Result<*const ff::AVCodec, Error> {
    let encoder = check_ffmpeg_encoder(codec)?;
    check_nvenc_library()?;
    Ok(encoder)
}

/// Owned `Codec` freed on the shared NVIDIA freeing thread when `decode` is enabled so
/// `cuCtxDestroy` never blocks concurrent in-process NVDEC sinks on the driver lock.
struct OpenCodec {
    #[cfg(feature = "decode")]
    inner: super::nvdec::FreedElsewhere<SendCodec>,
    #[cfg(not(feature = "decode"))]
    inner: Codec,
}

#[cfg(feature = "decode")]
struct SendCodec(Codec);

// SAFETY: exclusively owned by `OpenCodec`, then moved to the single freeing thread.
#[cfg(feature = "decode")]
unsafe impl Send for SendCodec {}

impl OpenCodec {
    fn new(codec: Codec) -> OpenCodec {
        OpenCodec {
            #[cfg(feature = "decode")]
            inner: super::nvdec::FreedElsewhere::new(SendCodec(codec), "h264_nvenc encoder", super::nvdec::freeing()),
            #[cfg(not(feature = "decode"))]
            inner: codec,
        }
    }

    fn raw(&self) -> *mut ff::AVCodecContext {
        #[cfg(feature = "decode")]
        {
            self.inner.0.0
        }
        #[cfg(not(feature = "decode"))]
        {
            self.inner.0
        }
    }
}

/// An open `h264_nvenc` encoder context at one output size.
struct Open {
    context: OpenCodec,
    size: (u32, u32),
    bitrate: u64,
    divisor: u32,
    /// Nothing encoded yet: the first frame is a key frame.
    fresh: bool,
}

/// libavcodec's `h264_nvenc` fed with CPU `MemoryFrame`s converted to planar BT.709 limited I420.
pub struct NvencEncoder {
    /// The sharer's preview worker, started lazily on the first offer.
    preview: Option<PreviewWorker<Arc<I420>>>,
    config: EncoderConfig,
    codec: VideoCodec,
    resizes: Resizes,
    /// Cap from the size ladder, `None` for the share's own maximum.
    cap: Option<(u32, u32)>,
    /// Newest input picture size.
    input: Option<(u32, u32)>,
    open: Option<Open>,
    /// Last converted planar picture, for key frames on a still screen and preview offers.
    kept: Option<Arc<I420>>,
    pool: PicturePool,
    converter: Converter,
    packet: ffi::Packet,
    /// Frame timestamp in ticks of `1 / config.fps`.
    pts: i64,
    stages: StageLog,
    /// Set after `set_codec` so the next opening uses the live target bitrate.
    codec_changed: bool,
}

// SAFETY: the FFmpeg objects are only touched by the thread that owns the encoder.
unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
    /// Validates `config` and `codec` and checks that FFmpeg has `h264_nvenc`. The NVENC session is
    /// opened on the first frame so constructing the encoder touches no GPU.
    pub fn new(config: EncoderConfig, codec: VideoCodec) -> Result<Self, Error> {
        if config.width < 16 || config.height < 16 || config.width > 4096 || config.height > 4096 {
            return Err(Error::invalid(format!("size {}x{} is not in 16 to 4096", config.width, config.height)));
        }
        check_fps(config.fps)?;
        ffi::quiet_logs();
        check_ffmpeg_encoder(codec)?;
        // SAFETY: plain allocation.
        let packet = ffi::Packet(unsafe { ff::av_packet_alloc() });
        if packet.0.is_null() {
            return Err(Error::Media("av_packet_alloc failed".into()));
        }
        Ok(NvencEncoder {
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
            stages: StageLog::new(&STAGES),
            codec_changed: false,
        })
    }

    /// Output size for `input` under the smaller of `config`'s maximum and `cap`.
    fn wanted_under(&self, cap: Option<(u32, u32)>, input: (u32, u32)) -> (u32, u32) {
        let (width, height) = cap.map_or((self.config.width, self.config.height), |(w, h)| (self.config.width.min(w), self.config.height.min(h)));
        encoded_size(input.0, input.1, (width, height), LIMITS)
    }

    /// Picks the size for an input of `width` by `height`, reopening at the new size once the
    /// resize rule allows it. Keeps the running encoder if reopening fails.
    fn size_for(&mut self, width: u32, height: u32, bitrate: u64, divisor: u32) -> (u32, u32) {
        self.input = Some((width, height));
        let wanted = self.wanted_under(self.cap, (width, height));
        let running = self.open.as_ref().map(|open| open.size);
        let (size, reopen) = self.resizes.decide(Instant::now(), wanted, running);
        let Some(running) = running.filter(|_| reopen) else {
            return size;
        };
        // Open the new encoder before dropping the running one so a failure keeps the stream alive.
        match self.open_at(size, bitrate.max(REOPEN_LEAST_BITRATE), divisor) {
            Ok(open) => {
                tracing::info!(encoder = "h264_nvenc", from = ?running, to = ?size, "encoder opened again at the new size");
                self.open = Some(open);
                self.kept = None;
                size
            }
            Err(error) => {
                tracing::warn!(%error, encoder = "h264_nvenc", from = ?running, to = ?size, "the encoder did not open at the new size, it stays at the running one");
                running
            }
        }
    }

    /// Converts `frame` to a BT.709 limited planar picture of `size`.
    fn convert(&mut self, frame: &MemoryFrame, size: (u32, u32)) -> Result<I420, Error> {
        let mut picture = I420::new(&self.pool, size.0, size.1)?;
        // `Converter` only shrinks; smaller windows are converted at their own size and enlarged.
        let fits = (size.0.min(frame.width & !1), size.1.min(frame.height & !1));
        if fits == size {
            self.converter.convert(&frame.packed(), &mut picture)?;
        } else if fits.0 == 0 || fits.1 == 0 {
            for (mut plane, value) in picture.planes_mut().into_iter().zip([16, 128, 128]) {
                (0..plane.height).for_each(|y| plane.line(y).fill(value));
            }
        } else {
            let mut smaller = I420::new(&self.pool, fits.0, fits.1)?;
            self.converter.convert(&frame.packed(), &mut smaller)?;
            enlarge(&smaller, &mut picture);
        }
        Ok(picture)
    }

    /// Opens `h264_nvenc` for `size` at `bitrate` and `divisor`.
    fn open_at(&self, size: (u32, u32), bitrate: u64, divisor: u32) -> Result<Open, Error> {
        let fps = self.config.fps as i32;
        let divisor = divisor.max(1);
        let bitrate = bitrate.clamp(*BITRATES.start(), *BITRATES.end());
        let codec = check_encoder(self.codec)?;
        let mut options = Options::new(&nvenc_options(self.codec)?);
        options.set_extra();
        // SAFETY: the context is checked, owned by a guard, and configured before opening.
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
            (*c).framerate = ff::AVRational { num: fps, den: divisor as i32 };
            // No key frames on a timer, no B frames, one slice.
            (*c).gop_size = i32::MAX;
            (*c).max_b_frames = 0;
            (*c).slices = 1;
            (*c).bit_rate = bitrate as i64;
            (*c).rc_max_rate = bitrate as i64;
            (*c).rc_buffer_size = buffer_bits(bitrate);
            // BT.709 limited range in the VUI, matching our AVX2 converter.
            (*c).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            (*c).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            (*c).color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            (*c).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            check(ff::avcodec_open2(c, codec, &mut options.0), "open h264_nvenc")?;
            let left = options.left_over();
            if !left.is_empty() {
                let patch = if left.iter().any(|key| key == "reconfig_idr") { ": FFmpeg without nvenc-reconfig-no-idr.patch?" } else { "" };
                return Err(Error::Media(format!("h264_nvenc did not take {left:?}{patch}")));
            }
            tracing::info!(width = size.0, height = size.1, fps, divisor, bitrate, level = (*c).level, codec = self.codec.name(), "h264_nvenc open");
            context
        };
        Ok(Open { context: OpenCodec::new(context), size, bitrate, divisor, fresh: true })
    }

    /// Sends `picture` to the open `h264_nvenc` context (opening it lazily if needed) and receives
    /// its single encoded packet.
    fn encode_picture(&mut self, picture: &Arc<I420>, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        let size = (picture.width(), picture.height());
        let divisor = divisor.max(1);
        let bitrate = bitrate.clamp(*BITRATES.start(), *BITRATES.end());
        if self.open.is_none() {
            let at = if self.codec_changed { bitrate.max(REOPEN_LEAST_BITRATE) } else { self.config.start_bitrate };
            self.open = Some(self.open_at(size, at, divisor)?);
            self.codec_changed = false;
        }
        let Some(open) = self.open.as_mut().filter(|open| open.size == size) else {
            return Err(Error::Media(format!("a picture of {}x{} for an encoder of another size", size.0, size.1)));
        };
        let fresh = std::mem::take(&mut open.fresh);
        let key = key || fresh;
        let pts = self.pts;
        self.pts += i64::from(divisor);

        let frame = frame_of(picture)?;
        // SAFETY: frame and packet are owned by guards, the codec lives in self.
        unsafe {
            let c = open.context.raw();
            if open.bitrate != bitrate {
                (*c).bit_rate = bitrate as i64;
                (*c).rc_max_rate = bitrate as i64;
                (*c).rc_buffer_size = buffer_bits(bitrate);
                open.bitrate = bitrate;
            }
            if open.divisor != divisor {
                (*c).framerate = ff::AVRational { num: self.config.fps as i32, den: divisor as i32 };
                open.divisor = divisor;
            }
            (*frame.0).pts = pts;
            (*frame.0).pict_type = if key {
                ff::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                ff::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            check(ff::avcodec_send_frame(c, frame.0), "encode")?;
            drop(frame);
            self.stages.mark(SEND);

            let received = ff::avcodec_receive_packet(c, self.packet.0);
            if received == ff::AVERROR(ff::EAGAIN) {
                return Err(Error::Media("the encoder held a frame back".into()));
            }
            check(received, "encoded packet")?;
            let packet = &*self.packet.0;
            let data = std::slice::from_raw_parts(packet.data, packet.size as usize).to_vec();
            let is_key = packet.flags & ff::AV_PKT_FLAG_KEY != 0;
            ff::av_packet_unref(self.packet.0);
            self.stages.mark(RECEIVE);
            self.stages.end();
            Ok(Packet { data, key: is_key })
        }
    }
}

impl FrameEncoder for NvencEncoder {
    type Frame = MemoryFrame;

    fn encode(&mut self, frame: &MemoryFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        self.stages.begin();
        let size = self.size_for(frame.width, frame.height, bitrate, divisor);
        self.stages.mark(OPEN);
        let picture = Arc::new(self.convert(frame, size)?);
        self.kept = Some(picture.clone());
        self.stages.mark(CONVERT);
        self.encode_picture(&picture, bitrate, divisor, key)
    }

    fn encode_kept(&mut self, bitrate: u64, divisor: u32, key: bool) -> Result<Option<Packet>, Error> {
        let Some(kept) = self.kept.clone() else {
            return Ok(None);
        };
        self.stages.begin();
        self.stages.mark(OPEN);
        self.stages.mark(CONVERT);
        self.encode_picture(&kept, bitrate, divisor, key).map(Some)
    }

    fn resize_due(&self) -> Option<Instant> {
        self.open.as_ref().and(self.resizes.due())
    }

    fn offer_preview(&mut self, preview: &Arc<Preview>) -> bool {
        let Some(kept) = &self.kept else {
            return false;
        };
        if self.preview.is_none() {
            match PreviewWorker::start(preview.clone(), || Ok(I420Preview::default())) {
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
        if let (Some(input), Some(open)) = (self.input, &self.open) {
            let wanted = self.wanted_under(cap, input);
            self.resizes.want(Instant::now(), wanted, open.size);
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
        check_ffmpeg_encoder(codec)?;
        // Drop the running session first so the next frame (or kept frame) opens in the new profile.
        self.open = None;
        self.codec = codec;
        self.codec_changed = true;
        tracing::info!(encoder = "h264_nvenc", codec = codec.name(), "the encoder opens in another codec at the next frame");
        Ok(())
    }

    fn cost(&self) -> Option<EncodeCost> {
        None
    }

    fn info(&self) -> Option<EncoderInfo> {
        Some(EncoderInfo { name: "h264_nvenc", hardware: true })
    }
}

/// Preview maker for CPU I420 frames (BT.709 limited range -> shrunk BT.601 full range JPEG).
#[derive(Default)]
struct I420Preview {
    pool: PicturePool,
    shrinker: Shrinker,
    jpeg: Option<Jpeg>,
}

impl PreviewMaker for I420Preview {
    type Frame = Arc<I420>;

    fn make(&mut self, frame: &Arc<I420>, max: (u32, u32), times: &mut StageTimes) -> Result<Option<PreviewPicture>, Error> {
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

/// Wraps `picture`'s planar buffers in a read-only `AVFrame` keeping the `Arc<I420>` alive until
/// FFmpeg releases the frame buffers.
fn frame_of(picture: &Arc<I420>) -> Result<Frame, Error> {
    unsafe extern "C" fn release(picture: *mut c_void, _bytes: *mut u8) {
        // SAFETY: pointer created with `Arc::into_raw` below; FFmpeg calls this once.
        drop(unsafe { Arc::from_raw(picture.cast_const().cast::<I420>()) });
    }

    let frame = Frame::alloc()?;
    let read_only: i32 = ff::AV_BUFFER_FLAG_READONLY as _;
    for (n, plane) in picture.planes().into_iter().enumerate() {
        let owner = Arc::into_raw(picture.clone());
        // SAFETY: fresh frame with 3 plane slots; bytes live for the `Arc` lifetime and are read-only.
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
    // SAFETY: frame is freshly allocated and owned here.
    unsafe {
        (*frame.0).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
        (*frame.0).width = picture.width() as i32;
        (*frame.0).height = picture.height() as i32;
        (*frame.0).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        (*frame.0).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
    }
    Ok(frame)
}

/// Nearest-neighbour upscale for the brief window before a smaller frame's new size settles or when
/// an input is below `LIMITS.min`.
fn enlarge(from: &I420, to: &mut I420) {
    for (from, mut to) in from.planes().into_iter().zip(to.planes_mut()) {
        for y in 0..to.height {
            let line = from.line(y * from.height / to.height);
            let width = to.width;
            for (x, sample) in to.line(y).iter_mut().enumerate() {
                *sample = line[x * from.width / width];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvenc_library_probe_rejects_missing_library_or_symbol() {
        assert!(probe_library_symbol(c"libnvidia-encode-does-not-exist.so.1", c"NvEncodeAPIGetMaxSupportedVersion").is_err());
        assert!(probe_library_symbol(c"libc.so.6", c"NvEncodeAPIGetMaxSupportedVersion").is_err());
        assert!(probe_library_symbol(c"libc.so.6", c"malloc").is_ok());
    }

    fn config(width: u32, height: u32) -> EncoderConfig {
        EncoderConfig { width, height, fps: 60, start_bitrate: 8_000_000, filler: false }
    }

    #[test]
    fn env_var_defaults_to_on_and_parses_explicit_values() {
        assert_eq!(nvenc_enabled_from(None), Some(true));
        for off in ["0", "off", "OFF", "false", " false "] {
            assert_eq!(nvenc_enabled_from(Some(off)), Some(false), "{off:?}");
        }
        for on in ["1", "on", "ON", "true", " True\n"] {
            assert_eq!(nvenc_enabled_from(Some(on)), Some(true), "{on:?}");
        }
        for bad in ["", "yes", "2", "nvenc", "h264"] {
            assert_eq!(nvenc_enabled_from(Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn nvenc_selection_requires_enabled_nvidia_driver_and_h264_codec() {
        assert!(should_encode(VideoCodec::H264High, true, Some("nvidia"), true));
        assert!(should_encode(VideoCodec::H264, true, Some("nvidia"), true));
        // AV1 is never advertised by h264_nvenc.
        assert!(!should_encode(VideoCodec::Av1, true, Some("nvidia"), true));
        // Explicit opt-out disables NVENC even on NVIDIA GPUs.
        assert!(!should_encode(VideoCodec::H264High, false, Some("nvidia"), true));
        assert!(!should_encode(VideoCodec::H264, false, Some("nvidia"), true));
        // Non-NVIDIA drivers (including nouveau) never select NVENC.
        for driver in [Some("amdgpu"), Some("i915"), Some("xe"), Some("nouveau"), None] {
            assert!(!should_encode(VideoCodec::H264High, true, driver, true), "{driver:?}");
        }
        // Missing FFmpeg encoder disables NVENC.
        assert!(!should_encode(VideoCodec::H264High, true, Some("nvidia"), false));
        assert_eq!(kernel_driver(c"/dev/dri/no-such-render-node"), None);
    }

    #[test]
    fn nvenc_options_match_low_latency_vbr_and_refuse_av1() {
        let high = nvenc_options(VideoCodec::H264High).unwrap();
        assert_eq!(
            high,
            vec![
                ("preset", "p4".into()),
                ("tune", "ull".into()),
                ("zerolatency", "1".into()),
                ("delay", "0".into()),
                ("rc", "vbr".into()),
                ("profile", "high".into()),
                ("forced-idr", "1".into()),
                ("reconfig_idr", "0".into()),
            ]
        );
        let base = nvenc_options(VideoCodec::H264).unwrap();
        assert!(base.contains(&("profile", "baseline".into())));
        assert!(base.contains(&("reconfig_idr", "0".into())));
        assert!(nvenc_options(VideoCodec::Av1).is_err());
    }

    #[test]
    fn size_limits_and_metadata_work_without_opening_a_gpu() {
        assert!(NvencEncoder::new(config(1920, 1080), VideoCodec::Av1).is_err());
        assert!(NvencEncoder::new(config(8, 8), VideoCodec::H264High).is_err());
        let mut encoder = NvencEncoder::new(config(1920, 1080), VideoCodec::H264High).unwrap();
        assert_eq!(encoder.info(), Some(EncoderInfo { name: "h264_nvenc", hardware: true }));
        assert_eq!(encoder.cost(), None);
        assert_eq!(encoder.size_floor(), Some(FLOOR_H264));
        assert_eq!(encoder.running_size(), None);
        assert_eq!(encoder.resize_due(), None);
        assert_eq!(encoder.size_under(None), None);
        assert!(encoder.encode_kept(8_000_000, 1, true).unwrap().is_none());

        // Size calculation clamps to LIMITS.min..=LIMITS.max and fits within share max and cap.
        assert_eq!(encoder.wanted_under(None, (2560, 1440)), (1920, 1080));
        assert_eq!(encoder.wanted_under(Some((1280, 720)), (1920, 1080)), (1280, 720));
        assert_eq!(encoder.wanted_under(None, (64, 64)), (160, 120));
        encoder.input = Some((1920, 1080));
        assert_eq!(encoder.size_under(Some((1280, 720))), Some((1280, 720)));
        assert_eq!(encoder.size_under(None), Some((1920, 1080)));

        // Codec switching allows H264 <-> H264High and refuses Av1.
        assert!(encoder.set_codec(VideoCodec::Av1).is_err());
        encoder.set_codec(VideoCodec::H264).unwrap();
        assert_eq!(encoder.codec, VideoCodec::H264);
        encoder.set_codec(VideoCodec::H264High).unwrap();
        assert_eq!(encoder.codec, VideoCodec::H264High);
    }

    #[test]
    fn i420_preview_produces_a_valid_jpeg_at_the_fitted_size() {
        let pool = PicturePool::new();
        let mut frame = I420::new(&pool, 640, 360).unwrap();
        for (mut plane, value) in frame.planes_mut().into_iter().zip([180u8, 128, 128]) {
            for y in 0..plane.height {
                plane.line(y).fill(value);
            }
        }
        let frame = Arc::new(frame);
        let mut maker = I420Preview::default();
        let mut times = StageTimes::new(false);
        let picture = maker.make(&frame, (320, 320), &mut times).unwrap().expect("preview picture");
        assert_eq!((picture.width, picture.height), (320, 180));
        assert_eq!(&picture.jpeg[..2], &[0xff, 0xd8]);
        assert_eq!(&picture.jpeg[picture.jpeg.len() - 2..], &[0xff, 0xd9]);
    }
}
