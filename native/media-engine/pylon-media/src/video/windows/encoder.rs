// libavcodec's Quick Sync (`h264_qsv`) or NVENC (`h264_nvenc`) H264 encoder behind our own D3D11
// video processor. Sizes are limited as on Linux.

use std::{ptr, sync::Arc, time::Instant};

use ffmpeg_sys_next as ff;

use super::{
    D3d11Frame,
    convert::Converter,
    device::{Device, Vendor},
    preview::{D3d11Preview, PreviewFrame},
};
use crate::{
    Error, VideoCodec,
    video::{
        EncoderConfig, FrameEncoder, Packet, Preview,
        ffi::{self, Buffer, Codec, Frame, Options, check},
        preview::PreviewWorker,
        sizing::{EncodeLimits, Resizes, encoded_size},
        stages::StageLog,
    },
};

/// The sizes encoded on Windows: a smaller picture is scaled up to the least, a larger
/// one down to fit the most, as the driver's limits do on Linux.
const LIMITS: EncodeLimits = EncodeLimits { min: (160, 120), max: (4096, 2304) };

/// The stages of a frame that `PYLON_MEDIA_ENCODE_TIMING` times: choosing (or opening) the import
/// and encoder, the video processor's calls, mapping the texture for Quick Sync, handing the frame
/// to the encoder, waiting for its packet.
const STAGES: [&str; 5] = ["open", "convert", "map", "send", "receive"];
const OPEN: usize = 0;
const CONVERT: usize = 1;
const MAP: usize = 2;
const SEND: usize = 3;
const RECEIVE: usize = 4;

/// Which of libavcodec's encoders runs, from the adapter's vendor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    /// `h264_qsv`, fed Quick Sync frames mapped from the D3D11 textures.
    QuickSync,
    /// `h264_nvenc`, fed the D3D11 textures.
    Nvenc,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Backend::QuickSync => "h264_qsv",
            Backend::Nvenc => "h264_nvenc",
        }
    }

    /// Rows of the converted textures for a picture `height` high: Quick Sync reads past a
    /// texture that is not a multiple of 16 rows, NVENC takes the picture's size.
    fn rows(self, height: u32) -> u32 {
        match self {
            Backend::QuickSync => height.div_ceil(16) * 16,
            Backend::Nvenc => height,
        }
    }

    /// The rate control's maximum for a bitrate: VBR with the maximum at the target, which on
    /// Quick Sync means 1 % above it.
    fn max_rate(self, bitrate: u64) -> u64 {
        match self {
            Backend::QuickSync => bitrate + bitrate / 100,
            Backend::Nvenc => bitrate,
        }
    }
}

/// NVENC's rate control buffer, 250 ms of the bitrate, following it (as on Linux).
fn buffer_bits(bitrate: u64) -> i32 {
    (bitrate / 4).min(i32::MAX as u64) as i32
}

/// The least Quick Sync's buffer is opened with.
const QUICK_SYNC_LEAST_BUFFER: u64 = 2_000_000;

/// The least bitrate an encoder opened again at a new size is opened with.
const REOPEN_LEAST_BITRATE: u64 = 100_000;

/// Quick Sync's rate control buffer, fixed at opening: a quarter of the opening bitrate, not
/// less than `QUICK_SYNC_LEAST_BUFFER`. It cannot change on the open encoder.
fn quick_sync_buffer_bits(bitrate: u64) -> i32 {
    (bitrate / 4).max(QUICK_SYNC_LEAST_BUFFER).min(i32::MAX as u64) as i32
}

/// The conversion for one input size and output size.
struct Import {
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    converter: Converter,
    /// Quick Sync's frames context derived from the converter's textures.
    qsv_frames: Option<Buffer>,
}

/// An open encoder.
struct Open {
    codec: Codec,
    /// The size it encodes at.
    size: (u32, u32),
    /// The bitrate in its context: the bitrate asked for times the frame rate divisor.
    bitrate: u64,
    /// Nothing encoded yet: the first frame is a key frame.
    fresh: bool,
}

/// libavcodec's Quick Sync or NVENC encoder fed with D3D11 textures.
pub struct D3d11Encoder {
    /// The sharer's preview, started on the first offer. It goes first, as
    /// `kept` does: its frames are references into the import's pool.
    preview: Option<PreviewWorker<PreviewFrame>>,
    config: EncoderConfig,
    /// `H264` or `H264High`, the profile the encoder opens with.
    codec: VideoCodec,
    device: Arc<Device>,
    backend: Backend,
    /// Quick Sync's device, derived from the D3D11 device.
    qsv: Option<Buffer>,
    /// The last converted frame, for a key frame when nothing new comes. It goes
    /// before the import whose pool it is from.
    kept: Option<Frame>,
    import: Option<Import>,
    /// The import and encoder `new` opened, for a first frame of the size it was given.
    provisional: bool,
    resizes: Resizes,
    /// The cap on the encoded picture of the size ladder, `None` for the share's own maximum.
    cap: Option<(u32, u32)>,
    /// The newest input frame's size (the first one's from `new`).
    input: Option<(u32, u32)>,
    open: Option<Open>,
    packet: ffi::Packet,
    pts: i64,
    /// The stage times, when they are measured.
    stages: StageLog,
    /// Quick Sync is asked for its fixed-function encoder (`low_power`): for a share that asked for
    /// motion over detail (`prefer_speed`), until an opening with it failed.
    low_power: std::cell::Cell<bool>,
    /// The codec changed: the next opening is at the bitrate asked for then, not the share's
    /// start (Quick Sync's buffer is fixed at opening and is to fit the target).
    codec_changed: bool,
}

// SAFETY: the FFmpeg objects are only touched by the thread that owns the encoder.
unsafe impl Send for D3d11Encoder {}

impl D3d11Encoder {
    /// The encoder for the device's vendor, in `codec` (H264 in either profile). It is opened here
    /// once for an input of `first` (the pattern's size, or the captured item's), so that an encoder
    /// that does not open fails the source; a first frame of that size is encoded with it.
    pub(crate) fn new(config: EncoderConfig, device: Arc<Device>, first: (u32, u32), codec: VideoCodec) -> Result<Self, Error> {
        if config.width < 16 || config.height < 16 || config.width > 4096 || config.height > 4096 {
            return Err(Error::invalid(format!("size {}x{} is not in 16 to 4096", config.width, config.height)));
        }
        super::refuse_other_than_h264(codec)?;
        crate::source::check_fps(config.fps)?;
        ffi::quiet_logs();
        let backend = match device.vendor {
            Vendor::Intel => Backend::QuickSync,
            Vendor::Nvidia => Backend::Nvenc,
        };
        let name = backend.name();
        let adapter = device.adapter.clone();
        let on = move |e: Error| Error::Media(format!("{name} on {adapter}: {e}"));
        let named = std::ffi::CString::new(name).map_err(|_| Error::Media("encoder name".into()))?;
        // SAFETY: a lookup by name.
        if unsafe { ff::avcodec_find_encoder_by_name(named.as_ptr()) }.is_null() {
            return Err(on(Error::Media(format!("this FFmpeg has no {name} encoder"))));
        }
        let qsv = match backend {
            Backend::QuickSync => {
                let mut qsv = ptr::null_mut();
                // SAFETY: qsv receives a new reference on success.
                let code = unsafe { ff::av_hwdevice_ctx_create_derived(&mut qsv, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_QSV, device.ffmpeg.0, 0) };
                check(code, "Quick Sync device from the D3D11 device").map_err(&on)?;
                Some(Buffer(qsv))
            }
            Backend::Nvenc => None,
        };
        // SAFETY: plain allocation.
        let packet = ffi::Packet(unsafe { ff::av_packet_alloc() });
        if packet.0.is_null() {
            return Err(Error::Media("av_packet_alloc failed".into()));
        }
        let mut encoder = D3d11Encoder {
            preview: None,
            config,
            codec,
            device,
            backend,
            qsv,
            kept: None,
            import: None,
            provisional: false,
            resizes: Resizes::default(),
            cap: None,
            input: Some(first),
            open: None,
            packet,
            pts: 0,
            stages: StageLog::new(&STAGES),
            low_power: std::cell::Cell::new(false),
            codec_changed: false,
        };
        if first.0 == 0 || first.1 == 0 {
            return Err(Error::invalid(format!("first input {}x{} is empty", first.0, first.1)));
        }
        let size = encoded_size(first.0, first.1, (config.width, config.height), LIMITS);
        let import = encoder.build_import(first, size).map_err(&on)?;
        let open = encoder.open_encoder(&import, config.start_bitrate).map_err(&on)?;
        encoder.import = Some(import);
        encoder.open = Some(open);
        encoder.provisional = true;
        Ok(encoder)
    }

    /// The size the open encoder runs at.
    #[cfg(test)]
    pub(crate) fn running_size(&self) -> Option<(u32, u32)> {
        self.open.as_ref().map(|open| open.size)
    }

    /// The size an input of `input` is encoded at under the smaller of the share's maximum and
    /// `cap`.
    fn wanted_under(&self, cap: Option<(u32, u32)>, input: (u32, u32)) -> (u32, u32) {
        let (width, height) = cap.map_or((self.config.width, self.config.height), |(w, h)| (self.config.width.min(w), self.config.height.min(h)));
        encoded_size(input.0, input.1, (width, height), LIMITS)
    }

    /// The import for frames like `frame` and the size they are encoded at. A new size is taken
    /// up by opening the encoder again only when the sizing rule allows it,
    /// until then frames are scaled to the size the encoder runs at.
    /// It opens again at `bitrate`, the bitrate in force.
    fn import_for(&mut self, frame: &D3d11Frame, bitrate: u64) -> Result<(), Error> {
        self.input = Some((frame.width, frame.height));
        let wanted = self.wanted_under(self.cap, (frame.width, frame.height));
        if std::mem::take(&mut self.provisional) {
            let fits = self
                .import
                .as_ref()
                .is_some_and(|import| (import.width, import.height, import.out_width, import.out_height) == (frame.width, frame.height, wanted.0, wanted.1));
            if fits {
                // The first frame's opening, as the first frame on Linux opens the encoder.
                self.resizes.decide(Instant::now(), wanted, None);
                return Ok(());
            }
            self.preview = None;
            self.kept = None;
            self.open = None;
            self.import = None;
        }
        let running = self.open.as_ref().map(|open| open.size);
        let (mut size, reopen) = self.resizes.decide(Instant::now(), wanted, running);
        if reopen && let Some(running) = running {
            // The preview's worker (with any frame it holds) and the kept frame are from the running
            // import's pool and go before it.
            self.preview = None;
            self.kept = None;
            // The new encoder is opened before the running one goes, which stays if that fails.
            // At the bitrate in force, not the share's start: Quick Sync's buffer is fixed at
            // opening and is to fit the target.
            match self
                .build_import((frame.width, frame.height), size)
                .and_then(|import| Ok((self.open_encoder(&import, bitrate)?, import)))
            {
                Ok((open, import)) => {
                    tracing::info!(encoder = self.backend.name(), from = ?running, to = ?size, "encoder opened again at the new size");
                    self.open = Some(open);
                    self.import = Some(import);
                    return Ok(());
                }
                Err(error) => {
                    tracing::warn!(%error, encoder = self.backend.name(), from = ?running, to = ?size, "the encoder did not open at the new size, it stays at the running one");
                    size = running;
                }
            }
        }
        if let Some(import) = &self.import
            && (import.width, import.height, import.out_width, import.out_height) == (frame.width, frame.height, size.0, size.1)
        {
            return Ok(());
        }
        // A new input size needs a new video processor. The encoder takes its output as long as
        // the output size stays the same.
        self.import = None;
        self.import = Some(self.build_import((frame.width, frame.height), size)?);
        Ok(())
    }

    /// The video processor for `input` sized frames, putting out `size`, and for Quick Sync
    /// the frames context its textures are mapped to.
    fn build_import(&self, input: (u32, u32), size: (u32, u32)) -> Result<Import, Error> {
        let (out_width, out_height) = size;
        let rows = self.backend.rows(out_height);
        let converter = Converter::new(self.device.clone(), input, size, rows, self.config.fps)?;
        let qsv_frames = match &self.qsv {
            Some(qsv) => {
                let mut frames = ptr::null_mut();
                // SAFETY: frames receives a new reference on success.
                let code = unsafe {
                    ff::av_hwframe_ctx_create_derived(&mut frames, ff::AVPixelFormat::AV_PIX_FMT_QSV, qsv.0, converter.frames.0, 0)
                };
                check(code, "Quick Sync frames from the D3D11 textures")?;
                Some(Buffer(frames))
            }
            None => None,
        };
        tracing::info!(width = input.0, height = input.1, out_width, out_height, rows, "D3D11 import");
        Ok(Import { width: input.0, height: input.1, out_width, out_height, converter, qsv_frames })
    }

    /// An encoder for what `import` puts out, at `bitrate` (the level follows it).
    ///
    /// For a share that asked for motion over detail Quick Sync is first asked for its
    /// fixed-function encoder (`low_power`). On a UHD 620 beside a GPU load it took 11.6 ms a frame
    /// where the driver's own choice took 16.2, and the load itself drew 107 frames a second where
    /// it drew 88: the driver's choice does its motion search on the cores the load draws with.
    /// It buys less picture for a bit (at the quantizer's ceiling a sixth more bits at 0.4 to
    /// 0.9 dB less), which is why the other shares keep the driver's choice. A GPU without it
    /// (before Skylake) fails that opening and gets the driver's choice too.
    fn open_encoder(&self, import: &Import, bitrate: u64) -> Result<Open, Error> {
        if self.backend == Backend::QuickSync && self.low_power.get() {
            match self.open_with(import, bitrate, true) {
                Ok(open) => return Ok(open),
                Err(error) => {
                    tracing::info!(%error, "h264_qsv did not open with low_power, the driver's own choice it is");
                    self.low_power.set(false);
                }
            }
        }
        self.open_with(import, bitrate, false)
    }

    /// `open_encoder` with Quick Sync's `low_power` asked for or left to the driver. NVENC has no
    /// such choice.
    fn open_with(&self, import: &Import, bitrate: u64, low_power: bool) -> Result<Open, Error> {
        let (width, height) = (import.out_width, import.out_height);
        let fps = self.config.fps as i32;
        let name = self.backend.name();
        // SAFETY: the context is owned by a guard, the frames context is a new reference.
        unsafe {
            let named = std::ffi::CString::new(name).map_err(|_| Error::Media("encoder name".into()))?;
            let codec = ff::avcodec_find_encoder_by_name(named.as_ptr());
            let context = Codec(ff::avcodec_alloc_context3(codec));
            if context.0.is_null() {
                return Err(Error::Media("avcodec_alloc_context3 failed".into()));
            }
            let c = context.0;
            (*c).width = width as i32;
            (*c).height = height as i32;
            (*c).time_base = ff::AVRational { num: 1, den: fps };
            (*c).framerate = ff::AVRational { num: fps, den: 1 };
            match &import.qsv_frames {
                Some(frames) => {
                    (*c).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_QSV;
                    (*c).hw_frames_ctx = frames.new_ref();
                }
                None => {
                    (*c).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
                    (*c).hw_frames_ctx = import.converter.frames.new_ref();
                }
            }
            // No key frames on a timer, no B frames, one slice.
            (*c).gop_size = i32::MAX;
            (*c).max_b_frames = 0;
            (*c).slices = 1;
            (*c).bit_rate = bitrate as i64;
            (*c).rc_max_rate = self.backend.max_rate(bitrate) as i64;
            // BT.709 limited range in the VUI.
            (*c).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            (*c).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            (*c).color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            (*c).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            let high = self.codec == VideoCodec::H264High;
            let mut options = match self.backend {
                Backend::QuickSync => {
                    // HRD conformance off: the bitrate then changes on the open encoder.
                    (*c).strict_std_compliance = -1; // FF_COMPLIANCE_UNOFFICIAL
                    (*c).rc_buffer_size = quick_sync_buffer_bits(bitrate);
                    Options::new(&[
                        // 578 is MFX_PROFILE_AVC_CONSTRAINED_BASELINE: "baseline" is plain Baseline here.
                        ("profile", if high { "high" } else { "578" }.into()),
                        ("async_depth", "1".into()),
                        ("forced_idr", "1".into()),
                        ("look_ahead", "0".into()),
                        ("max_qp_p", "48".into()),
                        // Target usage 5 in place of the driver's 4: on a UHD 620 a 1080p frame took 7.19 ms
                        // against 8.41 (6.08 against 6.31 with low_power) at the same picture. 6 is faster
                        // still there, but newer Intel drivers run 6 as 7, which was not measured.
                        ("preset", "fast".into()),
                    ])
                }
                Backend::Nvenc => {
                    (*c).rc_buffer_size = buffer_bits(bitrate);
                    Options::new(&[
                        ("preset", "p4".into()),
                        ("tune", "ull".into()),
                        ("zerolatency", "1".into()),
                        ("delay", "0".into()),
                        ("rc", "vbr".into()),
                        ("profile", if high { "high" } else { "baseline" }.into()),
                        ("forced-idr", "1".into()),
                        // From nvenc-reconfig-no-idr.patch: a new bitrate without a key frame.
                        ("reconfig_idr", "0".into()),
                    ])
                }
            };
            if low_power && self.backend == Backend::QuickSync {
                options.set("low_power", "1");
            }
            options.set_extra();
            check(ff::avcodec_open2(c, codec, &mut options.0), &format!("open {name}"))?;
            let left = options.left_over();
            if !left.is_empty() {
                let patch = if left.iter().any(|key| key == "reconfig_idr") { ": FFmpeg without nvenc-reconfig-no-idr.patch?" } else { "" };
                return Err(Error::Media(format!("{name} did not take {left:?}{patch}")));
            }
            match self.backend {
                Backend::QuickSync => tracing::info!(width, height, fps, bitrate, level = (*c).level, low_power, codec = self.codec.name(), "h264_qsv open"),
                Backend::Nvenc => tracing::info!(width, height, fps, bitrate, level = (*c).level, codec = self.codec.name(), "h264_nvenc open"),
            }
            Ok(Open { codec: context, size: (width, height), bitrate, fresh: true })
        }
    }
}

impl FrameEncoder for D3d11Encoder {
    type Frame = D3d11Frame;
    fn encode(&mut self, frame: &D3d11Frame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        self.stages.begin();
        self.import_for(frame, bitrate.max(REOPEN_LEAST_BITRATE))?;
        self.stages.mark(OPEN);
        let Some(import) = &self.import else {
            return Err(Error::Media("no import".into()));
        };
        let converted = import.converter.convert(frame)?;
        self.stages.mark(CONVERT);
        // SAFETY: a new reference to a valid frame.
        let kept = unsafe { ff::av_frame_clone(converted.0) };
        self.kept = (!kept.is_null()).then_some(Frame(kept));
        self.encode_converted(converted, bitrate, divisor, key)
    }

    fn encode_kept(&mut self, bitrate: u64, divisor: u32, key: bool) -> Result<Option<Packet>, Error> {
        let Some(kept) = &self.kept else {
            return Ok(None);
        };
        // SAFETY: a new reference to a valid frame.
        let again = unsafe { ff::av_frame_clone(kept.0) };
        if again.is_null() {
            return Err(Error::Media("av_frame_clone failed".into()));
        }
        self.stages.begin();
        self.encode_converted(Frame(again), bitrate, divisor, key).map(Some)
    }

    fn resize_due(&self) -> Option<Instant> {
        self.open.as_ref().and(self.resizes.due())
    }

    fn set_size_cap(&mut self, cap: Option<(u32, u32)>) {
        self.cap = cap;
        // Asked for now, so a still screen takes it up too (through `resize_due`).
        // Not before the first frame: that one decides on the provisional opening.
        if !self.provisional
            && let (Some(input), Some(open)) = (self.input, &self.open)
        {
            let wanted = self.wanted_under(cap, input);
            self.resizes.want(Instant::now(), wanted, open.size);
        }
    }

    fn size_under(&self, cap: Option<(u32, u32)>) -> Option<(u32, u32)> {
        self.input.map(|input| self.wanted_under(cap, input))
    }

    fn size_floor(&self) -> Option<f64> {
        // H264 only on Windows, in either profile.
        Some(crate::video::FLOOR_H264)
    }

    fn running_size(&self) -> Option<(u32, u32)> {
        self.open.as_ref().map(|open| open.size)
    }

    fn prefer_speed(&mut self, speed: bool) {
        if self.backend != Backend::QuickSync || self.low_power.get() == speed {
            return;
        }
        self.low_power.set(speed);
        // Before the first frame the encoder is the one `new` opened: it is opened again as asked,
        // and stays as it is if that fails. A running encoder keeps its way until it is next opened.
        if !self.provisional {
            return;
        }
        let Some(import) = &self.import else {
            return;
        };
        match self.open_encoder(import, self.config.start_bitrate) {
            Ok(open) => self.open = Some(open),
            Err(error) => tracing::warn!(%error, "the encoder did not open again for a share that asked for motion, it stays as it was opened"),
        }
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), Error> {
        super::refuse_other_than_h264(codec)?;
        // The running encoder goes before the next one opens, at the next frame: one encoder at a
        // time. The import and the kept frame stay, so a still screen's kept frame is the new
        // codec's first. Both H264 profiles have the same sizes.
        self.open = None;
        self.codec = codec;
        self.codec_changed = true;
        tracing::info!(encoder = self.backend.name(), codec = codec.name(), "the encoder opens in another codec at the next frame");
        Ok(())
    }

    fn offer_preview(&mut self, preview: &Arc<Preview>) -> bool {
        let (Some(kept), Some(import)) = (&self.kept, &self.import) else {
            return false;
        };
        // The picture's size in the texture, which may be taller (Quick Sync's rows).
        let (width, height) = (import.out_width, import.out_height);
        if self.preview.is_none() {
            let device = self.device.clone();
            match PreviewWorker::start(preview.clone(), move || Ok(D3d11Preview::new(device.clone()))) {
                Ok(worker) => self.preview = Some(worker),
                Err(error) => {
                    preview.fail(preview.current().0, format!("preview: {error}"));
                    return false;
                }
            }
        }
        // SAFETY: a new reference to a valid frame.
        let frame = unsafe { ff::av_frame_clone(kept.0) };
        if frame.is_null() {
            return false;
        }
        self.preview.as_ref().is_some_and(|worker| worker.offer(PreviewFrame { frame: Frame(frame), width, height }))
    }
}

impl D3d11Encoder {
    /// Encodes a converted frame, opening the encoder first if needed.
    fn encode_converted(&mut self, converted: Frame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        if self.open.is_none() {
            let Some(import) = &self.import else {
                return Err(Error::Media("no import".into()));
            };
            // After a codec change at the bitrate in force, as an opening at a new size is.
            let at = if self.codec_changed { bitrate.max(REOPEN_LEAST_BITRATE) } else { self.config.start_bitrate };
            self.open = Some(self.open_encoder(import, at)?);
            self.codec_changed = false;
        }
        let (Some(open), Some(import)) = (&mut self.open, &self.import) else {
            return Err(Error::Media("no encoder".into()));
        };
        // A new encoder starts with a key frame whether asked or not.
        let fresh = std::mem::take(&mut open.fresh);
        let key = key || fresh;
        let pts = self.pts;
        self.pts += 1;

        // SAFETY: frames are owned by guards, the codec lives in self.
        unsafe {
            // The frame rate stays: one frame in `divisor` gets `divisor` times the budget.
            let given = bitrate.saturating_mul(u64::from(divisor.max(1)));
            if open.bitrate != given {
                // Changed on the open encoder with the next frame, no key frame.
                (*open.codec.0).bit_rate = given as i64;
                (*open.codec.0).rc_max_rate = self.backend.max_rate(given) as i64;
                open.bitrate = given;
            }
            // NVENC's buffer follows the bitrate asked for, not the one given: with a divisor the
            // encoder's clock runs `divisor` times fast, and a quarter of the asked bitrate is
            // 250 ms of real time. Never run (no NVENC hardware to try it on yet).
            if self.backend == Backend::Nvenc {
                let buffer = buffer_bits(bitrate);
                if (*open.codec.0).rc_buffer_size != buffer {
                    (*open.codec.0).rc_buffer_size = buffer;
                }
            }
            let input = match &import.qsv_frames {
                // Mapped, not copied: the Quick Sync frame refers to the D3D11 texture.
                Some(frames) => {
                    let mapped = Frame::alloc()?;
                    (*mapped.0).format = ff::AVPixelFormat::AV_PIX_FMT_QSV as i32;
                    (*mapped.0).hw_frames_ctx = frames.new_ref();
                    check(ff::av_hwframe_map(mapped.0, converted.0, ff::AV_HWFRAME_MAP_READ as i32), "map to Quick Sync")?;
                    check(ff::av_frame_copy_props(mapped.0, converted.0), "frame properties")?;
                    drop(converted);
                    mapped
                }
                None => converted,
            };
            self.stages.mark(MAP);
            (*input.0).pts = pts;
            (*input.0).pict_type = if key {
                ff::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                ff::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            check(ff::avcodec_send_frame(open.codec.0, input.0), "encode")?;
            drop(input);
            self.stages.mark(SEND);

            let received = ff::avcodec_receive_packet(open.codec.0, self.packet.0);
            if received == ff::AVERROR(ff::EAGAIN) {
                return Err(Error::Media("the encoder held a frame back".into()));
            }
            check(received, "encoded packet")?;
            let packet = &*self.packet.0;
            let data = std::slice::from_raw_parts(packet.data, packet.size as usize).to_vec();
            let is_key = packet.flags & ff::AV_PKT_FLAG_KEY as i32 != 0;
            ff::av_packet_unref(self.packet.0);
            self.stages.mark(RECEIVE);
            self.stages.end();
            Ok(Packet { data, key: is_key })
        }
    }
}

impl Drop for D3d11Encoder {
    fn drop(&mut self) {
        // The preview's worker, the encoder and the kept frame go before the textures and frames
        // contexts they hold.
        self.preview = None;
        self.open = None;
        self.kept = None;
        self.import = None;
        self.qsv = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SourceControl, h264,
        video::{FrameProducer, PatternKind, Produced, windows::PatternProducer},
    };

    /// The pipeline's device, and an encoder on it that may run at up to `width` by `height`.
    fn encoder(width: u32, height: u32, start_bitrate: u64) -> (Arc<Device>, D3d11Encoder) {
        let device = Device::open().unwrap();
        let config = EncoderConfig { width, height, fps: 60, start_bitrate, filler: false };
        let encoder = D3d11Encoder::new(config, device.clone(), (width, height), VideoCodec::H264).unwrap();
        (device, encoder)
    }

    /// The NAL unit types of an access unit.
    fn nal_types(data: &[u8]) -> Vec<u8> {
        h264::nal_units(data).iter().map(|nal| h264::nal_type(nal)).collect()
    }

    /// `count` frames of the 1920x1080 pattern encoded one by one, `at(n)` giving the bitrate,
    /// divisor and key request of frame n.
    fn encode_pattern(encoder: &mut D3d11Encoder, device: Arc<Device>, count: u64, at: impl Fn(u64) -> (u64, u32, bool)) -> Vec<Packet> {
        let mut producer = PatternProducer::new(device, 1920, 1080, 60, false, PatternKind::Screen).unwrap();
        let control = SourceControl::default();
        (0..count)
            .map(|n| {
                let Produced::Frame(frame) = producer.next_frame(&control, Instant::now()).unwrap() else {
                    panic!("no pattern frame");
                };
                let (bitrate, divisor, key) = at(n);
                encoder.encode(&frame, bitrate, divisor, key).unwrap()
            })
            .collect()
    }

    fn write_packets(packets: &[Packet]) {
        if let Ok(path) = std::env::var("PYLON_TEST_H264") {
            let stream: Vec<u8> = packets.iter().flat_map(|p| p.data.iter().copied()).collect();
            std::fs::write(path, stream).unwrap();
        }
    }

    /// On the GPU: run with `--ignored`. A key frame asked for is an IDR with SPS and PPS, and
    /// no other key frame comes.
    #[test]
    #[ignore]
    fn gpu_a_forced_key_frame_is_an_idr_with_sps_and_pps() {
        let (device, mut encoder) = encoder(1920, 1080, 8_000_000);
        let packets = encode_pattern(&mut encoder, device, 180, |n| (8_000_000, 1, n == 90));
        write_packets(&packets);
        let keys: Vec<(usize, Vec<u8>)> = packets
            .iter()
            .enumerate()
            .filter(|(_, p)| p.key || nal_types(&p.data).iter().any(|t| matches!(t, 5 | 7 | 8)))
            .map(|(n, p)| (n, nal_types(&p.data)))
            .collect();
        eprintln!("key frames and their NAL units: {keys:?}");
        assert_eq!(keys.iter().map(|(n, _)| *n).collect::<Vec<_>>(), vec![0, 90]);
        for (n, types) in &keys {
            assert!(packets[*n].key, "frame {n}");
            for wanted in [7, 8, 5] {
                assert!(types.contains(&wanted), "frame {n}: {types:?}");
            }
        }
    }

    /// On the GPU: run with `--ignored`. The bitrate changed on the open encoder, and one frame
    /// in two with twice the bitrate, bring no key frame and no new encoder.
    #[test]
    #[ignore]
    fn gpu_a_bitrate_change_in_place_brings_no_key_frame() {
        let (device, mut encoder) = encoder(1920, 1080, 8_000_000);
        let first = encode_pattern(&mut encoder, device.clone(), 1, |_| (8_000_000, 1, false));
        let codec = encoder.open.as_ref().unwrap().codec.0;
        let schedule = |n: u64| match n {
            0..60 => (8_000_000, 1, false),
            60..120 => (3_000_000, 1, false),
            120..180 => (12_000_000, 1, false),
            _ => (3_000_000, 2, false),
        };
        let packets = encode_pattern(&mut encoder, device, 240, schedule);
        let all: Vec<Packet> = first.into_iter().chain(packets).collect();
        write_packets(&all);
        let sizes = |from: usize, to: usize| all[from..to].iter().map(|p| p.data.len() as u64).sum::<u64>() * 8 * 60 / (to - from) as u64;
        eprintln!(
            "bits per second at 60 frames a second: {} {} {} {}",
            sizes(1, 61),
            sizes(61, 121),
            sizes(121, 181),
            sizes(181, 241)
        );
        let keys: Vec<usize> = all
            .iter()
            .enumerate()
            .filter(|(_, p)| p.key || nal_types(&p.data).iter().any(|t| matches!(t, 5 | 7 | 8)))
            .map(|(n, _)| n)
            .collect();
        assert_eq!(keys, vec![0], "key frames at {keys:?}");
        let open = encoder.open.as_ref().unwrap();
        assert_eq!(open.codec.0, codec, "the encoder was opened again");
        assert_eq!(open.bitrate, 6_000_000);
    }

    #[test]
    fn rows_and_rates() {
        assert_eq!(Backend::QuickSync.rows(1080), 1088);
        assert_eq!(Backend::QuickSync.rows(720), 720);
        assert_eq!(Backend::QuickSync.rows(2), 16);
        assert_eq!(Backend::Nvenc.rows(1080), 1080);
        assert_eq!(Backend::QuickSync.max_rate(8_000_000), 8_080_000);
        assert_eq!(Backend::Nvenc.max_rate(8_000_000), 8_000_000);
        assert_eq!(quick_sync_buffer_bits(25_000_000), 6_250_000);
        assert_eq!(quick_sync_buffer_bits(4_000_000), 2_000_000);
        assert_eq!(buffer_bits(4_000_000), 1_000_000);
        assert_eq!(encoded_size(100, 50, (1920, 1080), LIMITS), (160, 120));
        assert_eq!(encoded_size(5120, 2880, (8192, 8192), LIMITS), (4096, 2304));
        assert_eq!(encoded_size(1920, 1080, (1920, 1080), LIMITS), (1920, 1080));
    }
}
