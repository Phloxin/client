// libavcodec's VA-API H264 or AV1 encoder behind a DMA-BUF import and the VA-API video processor.
// AV1 (`av1_vaapi`) uses the same context and rules, with its own settings.

use std::{ffi::CString, ptr, sync::Arc, time::Instant};

use ffmpeg_sys_next as ff;

use super::{
    DmaBufFrame, fourcc_text,
    preview::{PreviewFrame, VaapiPreview},
    va,
};
use crate::{
    Error, VideoCodec,
    video::{
        EncoderConfig, FrameEncoder, Packet, Preview, buffer_bits,
        ffi::{self, Buffer, Codec, Frame, Graph, Options, check},
        preview::PreviewWorker,
        sizing::{EncodeLimits, Resizes, encoded_size},
        stages::StageLog,
    },
};

const BITRATES: std::ops::RangeInclusive<u64> = 10_000..=160_000_000;

fn clamp_bitrate(bitrate: u64) -> u64 {
    bitrate.clamp(*BITRATES.start(), *BITRATES.end())
}

/// Colour range and matrix tags for an imported DMA-BUF frame: NV12 is BT.709 limited range,
/// RGB desktop frames are full range.
fn input_colour(fourcc: u32) -> (ff::AVColorRange, ff::AVColorSpace) {
    if &fourcc.to_le_bytes() == b"NV12" {
        (ff::AVColorRange::AVCOL_RANGE_MPEG, ff::AVColorSpace::AVCOL_SPC_BT709)
    } else {
        (ff::AVColorRange::AVCOL_RANGE_JPEG, ff::AVColorSpace::AVCOL_SPC_RGB)
    }
}

/// Releases any kept frame and import surface pool after a DMA-BUF import probe completes.
fn finish_import_probe<K, I>(kept: &mut Option<K>, import: &mut Option<I>, result: Result<(), Error>) -> Result<(), Error> {
    *kept = None;
    *import = None;
    result
}

fn frame_crop_margins(buf_w: u32, buf_h: u32, crop: super::DmaBufCrop) -> (usize, usize, usize, usize) {
    let left = crop.x.min(buf_w) as usize;
    let top = crop.y.min(buf_h) as usize;
    let right = buf_w.saturating_sub(crop.x.saturating_add(crop.width)) as usize;
    let bottom = buf_h.saturating_sub(crop.y.saturating_add(crop.height)) as usize;
    (left, top, right, bottom)
}

/// The software format FFmpeg uses for a DRM fourcc the video processor takes.
fn sw_format(fourcc: u32) -> Option<ff::AVPixelFormat> {
    use ff::AVPixelFormat::*;
    Some(match &fourcc.to_le_bytes() {
        b"XR24" => AV_PIX_FMT_BGR0,
        b"AR24" => AV_PIX_FMT_BGRA,
        b"XB24" => AV_PIX_FMT_RGB0,
        b"AB24" => AV_PIX_FMT_RGBA,
        b"NV12" => AV_PIX_FMT_NV12,
        _ => return None,
    })
}

/// The stages of a frame that `PYLON_MEDIA_ENCODE_TIMING` times: choosing (or opening) the import
/// and encoder, importing the DMA-BUF, the video processor, handing the frame to the encoder,
/// waiting for its packet.
const STAGES: [&str; 5] = ["open", "import", "convert", "send", "receive"];
const OPEN: usize = 0;
const IMPORT: usize = 1;
const CONVERT: usize = 2;
const SEND: usize = 3;
const RECEIVE: usize = 4;

/// A DRM frame descriptor for `frame` with duplicates of its file descriptors, in a buffer that
/// closes them. Nothing is left open when it fails.
fn descriptor_for(frame: &DmaBufFrame) -> Result<(*mut u8, Buffer), Error> {
    if frame.objects.is_empty() || frame.objects.len() > 4 || frame.planes.is_empty() || frame.planes.len() > 4 {
        return Err(Error::Media(format!("DMA-BUF with {} objects and {} planes", frame.objects.len(), frame.planes.len())));
    }
    for (index, plane) in frame.planes.iter().enumerate() {
        if plane.object >= frame.objects.len() {
            return Err(Error::Media(format!(
                "DMA-BUF plane {index} references object {}, but frame has {} objects",
                plane.object,
                frame.objects.len()
            )));
        }
    }
    // Owned until the descriptor's buffer takes them over.
    let fds = frame
        .objects
        .iter()
        .map(|object| object.fd.try_clone().map_err(|e| Error::io("duplicate DMA-BUF", e)))
        .collect::<Result<Vec<_>, _>>()?;
    // SAFETY: a zeroed descriptor is a valid empty one.
    let mut descriptor: Box<ff::AVDRMFrameDescriptor> = Box::new(unsafe { std::mem::zeroed() });
    for ((slot, object), fd) in descriptor.objects.iter_mut().zip(&frame.objects).zip(fds) {
        slot.fd = std::os::fd::IntoRawFd::into_raw_fd(fd);
        slot.size = object.size;
        slot.format_modifier = object.modifier;
        descriptor.nb_objects += 1;
    }
    descriptor.nb_layers = 1;
    let layer = &mut descriptor.layers[0];
    layer.format = frame.fourcc;
    layer.nb_planes = frame.planes.len() as i32;
    for (slot, plane) in layer.planes.iter_mut().zip(&frame.planes) {
        slot.object_index = plane.object as i32;
        slot.offset = plane.offset as isize;
        slot.pitch = plane.pitch as isize;
    }
    // From here the buffer owns the descriptor and closes the duplicates, also on failure.
    let (data, buffer) = va::descriptor_buffer(descriptor)?;
    Ok((data, Buffer(buffer)))
}

/// The import and colour conversion for one kind of input frame.
struct Import {
    fourcc: u32,
    width: u32,
    height: u32,
    drm_frames: Buffer,
    va_frames: Buffer,
    // Owns the filter contexts.
    _graph: Graph,
    source: *mut ff::AVFilterContext,
    sink: *mut ff::AVFilterContext,
    out_width: u32,
    out_height: u32,
}

/// The libavcodec encoder for a codec.
fn encoder_name(codec: VideoCodec) -> &'static std::ffi::CStr {
    match codec {
        VideoCodec::H264 | VideoCodec::H264High => c"h264_vaapi",
        VideoCodec::Av1 => c"av1_vaapi",
    }
}

/// An error when this FFmpeg has no encoder for `codec`.
pub(super) fn check_encoder(codec: VideoCodec) -> Result<(), Error> {
    let name = encoder_name(codec);
    // SAFETY: a lookup by name.
    if unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) }.is_null() {
        return Err(Error::Media(format!("this FFmpeg has no {} encoder", name.to_string_lossy())));
    }
    Ok(())
}

/// AV1's level, 5.1 as `seq_level_idx` 13, the router's `level-idx`. Unset, `av1_vaapi`
/// guesses one from size, rate and bitrate (4.1 at 1080p60).
const AV1_LEVEL: i32 = 13;

/// An open h264_vaapi or av1_vaapi encoder.
struct Open {
    codec: Codec,
    size: (u32, u32),
    bitrate: u64,
    divisor: u32,
    /// Nothing encoded yet: the first frame is a key frame.
    fresh: bool,
}

/// libavcodec's `h264_vaapi` (or `av1_vaapi`) fed with DMA-BUFs.
pub struct VaapiEncoder {
    /// The sharer's preview, started on the first offer. It goes first: its frames are
    /// references into the import's pool.
    preview: Option<PreviewWorker<PreviewFrame>>,
    config: EncoderConfig,
    codec: VideoCodec,
    va: Buffer,
    drm: Buffer,
    limits: EncodeLimits,
    /// The VA driver is Mesa's radeonsi on a chip that encodes with VCN.
    radeonsi_vcn: bool,
    /// The last converted frame, for a key frame when nothing new comes. It goes
    /// before the import whose pool it is from.
    kept: Option<Frame>,
    import: Option<Import>,
    resizes: Resizes,
    /// The cap on the encoded picture of the size ladder, `None` for the share's own maximum.
    cap: Option<(u32, u32)>,
    /// The newest input frame's size.
    input: Option<(u32, u32)>,
    open: Option<Open>,
    packet: ffi::Packet,
    pts: i64,
    stages: StageLog,
    /// The codec changed: the next opening is at the bitrate asked for then, not the share's
    /// start.
    codec_changed: bool,
    /// Current clamped bitrate, used when reopening on resize.
    bitrate: u64,
    /// Makes every opening fail, to test that the running encoder stays.
    #[cfg(test)]
    fail_open: bool,
}

// SAFETY: the FFmpeg objects are only touched by the thread that owns the encoder.
unsafe impl Send for VaapiEncoder {}

impl VaapiEncoder {
    /// Opens the VA display and the DRM device and checks that the H264 encoder exists.
    pub fn new(config: EncoderConfig) -> Result<Self, Error> {
        Self::with_codec(config, VideoCodec::H264)
    }

    /// As `new`, for `codec`. The size limits are the driver's for that codec.
    pub fn with_codec(config: EncoderConfig, codec: VideoCodec) -> Result<Self, Error> {
        if config.width < 16 || config.height < 16 || config.width > 4096 || config.height > 4096 {
            return Err(Error::invalid(format!("size {}x{} is not in 16 to 4096", config.width, config.height)));
        }
        crate::source::check_fps(config.fps)?;
        ffi::quiet_logs();
        let va = ffi::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, va::RENDER_NODE)?;
        let drm = ffi::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_DRM, va::RENDER_NODE)?;
        check_encoder(codec)?;
        let limits = va::encode_limits(&va, codec)?;
        tracing::debug!(min = ?limits.min, max = ?limits.max, codec = codec.name(), "encode sizes of the driver");
        let vendor = va::vendor_string(&va);
        tracing::debug!(%vendor, "VA driver");
        let radeonsi_vcn = va::is_radeonsi_vcn(&vendor);
        // SAFETY: plain allocation.
        let packet = ffi::Packet(unsafe { ff::av_packet_alloc() });
        if packet.0.is_null() {
            return Err(Error::Media("av_packet_alloc failed".into()));
        }
        Ok(VaapiEncoder {
            preview: None,
            config,
            codec,
            va,
            drm,
            limits,
            radeonsi_vcn,
            kept: None,
            import: None,
            resizes: Resizes::default(),
            cap: None,
            input: None,
            open: None,
            packet,
            pts: 0,
            stages: StageLog::new(&STAGES),
            codec_changed: false,
            bitrate: clamp_bitrate(config.start_bitrate),
            #[cfg(test)]
            fail_open: false,
        })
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
        encoded_size(input.0, input.1, (width, height), self.limits)
    }

    /// The import for frames like `frame` and the size they are encoded at. A new size is taken
    /// up by opening the encoder again only when the sizing rule allows it,
    /// until then frames are scaled to the size the encoder runs at.
    fn import_for(&mut self, frame: &DmaBufFrame) -> Result<(), Error> {
        self.input = Some((frame.width, frame.height));
        let wanted = self.wanted_under(self.cap, (frame.width, frame.height));
        let running = self.open.as_ref().map(|open| open.size);
        let (mut size, reopen) = self.resizes.decide(Instant::now(), wanted, running);
        if reopen && let Some(running) = running {
            // The kept frame is from the running import's pool and goes before it.
            self.kept = None;
            // The new encoder is opened before the running one goes, which stays if that fails.
            match self.build_import(frame, size).and_then(|import| Ok((self.open_encoder(&import, self.bitrate)?, import))) {
                Ok((open, import)) => {
                    tracing::info!(from = ?running, to = ?size, "encoder opened again at the new size");
                    self.open = Some(open);
                    self.import = Some(import);
                    return Ok(());
                }
                Err(error) => {
                    tracing::warn!(%error, from = ?running, to = ?size, "the encoder did not open at the new size, it stays at the running one");
                    size = running;
                }
            }
        }
        if let Some(import) = &self.import
            && (import.fourcc, import.width, import.height, import.out_width, import.out_height)
                == (frame.fourcc, frame.width, frame.height, size.0, size.1)
        {
            return Ok(());
        }
        // A new kind of input needs new frames contexts and a new graph. The encoder takes the
        // graph's output as long as its size stays the same.
        if self.open.is_none() {
            self.kept = None;
        }
        self.import = None;
        self.import = Some(self.build_import(frame, size)?);
        Ok(())
    }

    /// The DMA-BUF import and the video processor for frames like `frame`, putting out `size`.
    fn build_import(&self, frame: &DmaBufFrame, size: (u32, u32)) -> Result<Import, Error> {
        let format = sw_format(frame.fourcc)
            .ok_or_else(|| Error::Media(format!("DMA-BUF format {} is not supported", fourcc_text(frame.fourcc))))?;
        let (width, height) = (frame.width as i32, frame.height as i32);
        let (out_width, out_height) = size;

        // SAFETY: every pointer below is checked or owned by a guard that frees it.
        unsafe {
            let drm_frames = ffi::frames_context(&self.drm, ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME, format, width, height, 0)?;
            let mut va_frames = ptr::null_mut();
            check(
                ff::av_hwframe_ctx_create_derived(
                    &mut va_frames,
                    ff::AVPixelFormat::AV_PIX_FMT_VAAPI,
                    self.va.0,
                    drm_frames.0,
                    ff::AV_HWFRAME_MAP_DIRECT as i32,
                ),
                "VA frames for the DMA-BUF import",
            )?;
            let va_frames = Buffer(va_frames);

            let graph = Graph(ff::avfilter_graph_alloc());
            if graph.0.is_null() {
                return Err(Error::Media("avfilter_graph_alloc failed".into()));
            }
            let source = ff::avfilter_graph_alloc_filter(graph.0, ff::avfilter_get_by_name(c"buffer".as_ptr()), c"in".as_ptr());
            if source.is_null() {
                return Err(Error::Media("no buffer filter".into()));
            }
            let parameters = ff::av_buffersrc_parameters_alloc();
            if parameters.is_null() {
                return Err(Error::Media("av_buffersrc_parameters_alloc failed".into()));
            }
            (*parameters).format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI as i32;
            (*parameters).width = width;
            (*parameters).height = height;
            (*parameters).time_base = ff::AVRational { num: 1, den: self.config.fps as i32 };
            (*parameters).hw_frames_ctx = va_frames.0;
            let (color_range, color_space) = input_colour(frame.fourcc);
            (*parameters).color_range = color_range;
            (*parameters).color_space = color_space;
            let set = ff::av_buffersrc_parameters_set(source, parameters);
            ff::av_free(parameters as *mut _);
            check(set, "buffer source parameters")?;
            check(ff::avfilter_init_str(source, ptr::null()), "buffer source")?;

            let mut sink = ptr::null_mut();
            check(
                ff::avfilter_graph_create_filter(
                    &mut sink,
                    ff::avfilter_get_by_name(c"buffersink".as_ptr()),
                    c"out".as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    graph.0,
                ),
                "buffer sink",
            )?;

            // NV12, BT.709 limited range, set explicitly.
            let spec = format!(
                "scale_vaapi=w={out_width}:h={out_height}:format=nv12:out_color_matrix=bt709:out_range=limited:out_color_primaries=bt709:out_color_transfer=bt709"
            );
            let spec = CString::new(spec).map_err(|_| Error::Media("filter text".into()))?;
            let mut outputs = ff::avfilter_inout_alloc();
            let mut inputs = ff::avfilter_inout_alloc();
            if outputs.is_null() || inputs.is_null() {
                ff::avfilter_inout_free(&mut outputs);
                ff::avfilter_inout_free(&mut inputs);
                return Err(Error::Media("avfilter_inout_alloc failed".into()));
            }
            (*outputs).name = ff::av_strdup(c"in".as_ptr());
            (*outputs).filter_ctx = source;
            (*inputs).name = ff::av_strdup(c"out".as_ptr());
            (*inputs).filter_ctx = sink;
            let parsed = ff::avfilter_graph_parse_ptr(graph.0, spec.as_ptr(), &mut inputs, &mut outputs, ptr::null_mut());
            ff::avfilter_inout_free(&mut outputs);
            ff::avfilter_inout_free(&mut inputs);
            check(parsed, "video processor graph")?;
            check(ff::avfilter_graph_config(graph.0, ptr::null_mut()), "video processor graph config")?;

            tracing::info!(
                format = %fourcc_text(frame.fourcc),
                width = frame.width,
                height = frame.height,
                out_width,
                out_height,
                "DMA-BUF import"
            );
            Ok(Import {
                fourcc: frame.fourcc,
                width: frame.width,
                height: frame.height,
                drm_frames,
                va_frames,
                _graph: graph,
                source,
                sink,
                out_width,
                out_height,
            })
        }
    }

    /// An encoder for what `import` puts out, at `bitrate` (the level follows it).
    fn open_encoder(&self, import: &Import, bitrate: u64) -> Result<Open, Error> {
        #[cfg(test)]
        if self.fail_open {
            return Err(Error::Media("opening fails in this test".into()));
        }
        let (width, height) = (import.out_width, import.out_height);
        let fps = self.config.fps as i32;
        let bitrate = clamp_bitrate(bitrate);
        let name = encoder_name(self.codec);
        let name_text = name.to_string_lossy();
        // SAFETY: the context is owned by a guard, the frames context is a new reference.
        unsafe {
            let codec = ff::avcodec_find_encoder_by_name(name.as_ptr());
            let context = Codec(ff::avcodec_alloc_context3(codec));
            if context.0.is_null() {
                return Err(Error::Media("avcodec_alloc_context3 failed".into()));
            }
            let c = context.0;
            (*c).width = width as i32;
            (*c).height = height as i32;
            (*c).time_base = ff::AVRational { num: 1, den: fps };
            (*c).framerate = ff::AVRational { num: fps, den: 1 };
            (*c).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
            let frames = ff::av_buffersink_get_hw_frames_ctx(import.sink);
            if frames.is_null() {
                return Err(Error::Media("the video processor has no frames context".into()));
            }
            (*c).hw_frames_ctx = ff::av_buffer_ref(frames);
            // No key frames on a timer, no B frames.
            (*c).gop_size = i32::MAX;
            (*c).max_b_frames = 0;
            (*c).bit_rate = bitrate as i64;
            (*c).rc_max_rate = bitrate as i64;
            (*c).rc_buffer_size = buffer_bits(bitrate);
            // BT.709 limited range in the VUI.
            (*c).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            (*c).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            (*c).color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            (*c).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            let mut options = match self.codec {
                VideoCodec::H264 | VideoCodec::H264High => Options::new(&[
                    ("profile", if self.codec == VideoCodec::H264High { "high" } else { "constrained_baseline" }.into()),
                    ("rc_mode", "CBR".into()),
                    ("async_depth", "1".into()),
                    ("slices", "1".into()),
                    // From ffmpeg-vaapi-rate-change.patch: no filler NAL units.
                    ("filler", u8::from(self.config.filler).to_string()),
                ]),
                // The settings for AV1: one packet per frame needs async_depth 1, and the
                // patch's filler 0 keeps padding OBUs out.
                VideoCodec::Av1 => {
                    (*c).level = AV1_LEVEL;
                    Options::new(&[
                        ("rc_mode", "CBR".into()),
                        ("async_depth", "1".into()),
                        ("filler", u8::from(self.config.filler).to_string()),
                    ])
                }
            };
            // radeonsi reads the quality level as bit fields: 3 is "valid" and the balance preset
            // (unset it is the speed preset). On VCN 4 it took no more time a frame and gave more picture
            // for the bits. Other drivers read the number as a scale and the older VCE block was not
            // measured, so it goes to radeonsi with VCN only.
            if matches!(self.codec, VideoCodec::H264 | VideoCodec::H264High) && self.radeonsi_vcn {
                options.set("compression_level", "3");
            }
            options.set_extra();
            check(ff::avcodec_open2(c, codec, &mut options.0), &format!("open {name_text}"))?;
            let left = options.left_over();
            if !left.is_empty() {
                return Err(Error::Media(format!(
                    "{name_text} did not take {left:?}: FFmpeg without ffmpeg-vaapi-rate-change.patch?"
                )));
            }
            tracing::info!(width, height, fps, bitrate, level = (*c).level, codec = self.codec.name(), "{name_text} open");
            Ok(Open { codec: context, size: (width, height), bitrate, divisor: 1, fresh: true })
        }
    }

    /// A DRM PRIME frame for `frame`, with duplicates of its file descriptors.
    fn drm_frame(&self, frame: &DmaBufFrame) -> Result<Frame, Error> {
        let Some(import) = &self.import else {
            return Err(Error::Media("no import".into()));
        };
        let (data, buffer) = descriptor_for(frame)?;
        let drm = Frame::alloc()?;
        // SAFETY: the frame is fresh, data stays alive as long as buffer, which it takes over.
        unsafe {
            (*drm.0).format = ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
            (*drm.0).width = frame.width as i32;
            (*drm.0).height = frame.height as i32;
            (*drm.0).hw_frames_ctx = import.drm_frames.new_ref();
            (*drm.0).data[0] = data;
            (*drm.0).buf[0] = buffer.into_raw();
        }
        Ok(drm)
    }
}

impl VaapiEncoder {
    /// Imports `frame` and converts it to NV12 at the output size.
    fn convert(&mut self, frame: &DmaBufFrame, pts: i64) -> Result<Frame, Error> {
        let drm = self.drm_frame(frame)?;
        let Some(import) = &self.import else {
            return Err(Error::Media("no import".into()));
        };
        // SAFETY: frames are owned by guards, the graph lives in self.
        unsafe {
            let imported = Frame::alloc()?;
            (*imported.0).format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI as i32;
            (*imported.0).hw_frames_ctx = import.va_frames.new_ref();
            check(ff::av_hwframe_map(imported.0, drm.0, ff::AV_HWFRAME_MAP_READ as i32), "import the DMA-BUF")?;
            drop(drm);
            self.stages.mark(IMPORT);
            (*imported.0).pts = pts;
            let (color_range, color_space) = input_colour(frame.fourcc);
            (*imported.0).color_range = color_range;
            (*imported.0).colorspace = color_space;
            // The desktop's R'G'B' is already display-referred: the frame says its transfer and primaries
            // are the output's, so the driver converts only the matrix and the range (untagged, radeonsi
            // lifts the mid-tones).
            (*imported.0).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            (*imported.0).color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            if let Some(crop) = frame.crop {
                let (left, top, right, bottom) = frame_crop_margins(frame.width, frame.height, crop);
                (*imported.0).crop_left = left;
                (*imported.0).crop_top = top;
                (*imported.0).crop_right = right;
                (*imported.0).crop_bottom = bottom;
            }
            check(ff::av_buffersrc_add_frame_flags(import.source, imported.0, 0), "video processor in")?;
            drop(imported);
            let converted = Frame::alloc()?;
            check(ff::av_buffersink_get_frame(import.sink, converted.0), "video processor out")?;
            self.stages.mark(CONVERT);
            Ok(converted)
        }
    }

    /// Whether frames like `frame` can be imported and converted, by doing it once without
    /// encoding (the compositor's buffers are checked before they are relied on).
    pub fn try_import(&mut self, frame: &DmaBufFrame) -> Result<(), Error> {
        let result = self.import_for(frame).and_then(|()| self.convert(frame, 0).map(drop));
        finish_import_probe(&mut self.kept, &mut self.import, result)
    }
}

impl FrameEncoder for VaapiEncoder {
    type Frame = DmaBufFrame;
    fn encode(&mut self, frame: &DmaBufFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        let bitrate = clamp_bitrate(bitrate);
        self.bitrate = bitrate;
        self.stages.begin();
        self.import_for(frame)?;
        self.stages.mark(OPEN);
        let pts = self.pts;
        let converted = self.convert(frame, pts)?;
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
        if let (Some(input), Some(open)) = (self.input, &self.open) {
            let wanted = self.wanted_under(cap, input);
            self.resizes.want(Instant::now(), wanted, open.size);
        }
    }

    fn size_under(&self, cap: Option<(u32, u32)>) -> Option<(u32, u32)> {
        self.input.map(|input| self.wanted_under(cap, input))
    }

    fn size_floor(&self) -> Option<f64> {
        Some(match self.codec {
            VideoCodec::H264 | VideoCodec::H264High => crate::video::FLOOR_H264,
            VideoCodec::Av1 => crate::video::FLOOR_AV1,
        })
    }

    fn running_size(&self) -> Option<(u32, u32)> {
        self.open.as_ref().map(|open| open.size)
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), Error> {
        check_encoder(codec)?;
        let limits = va::encode_limits(&self.va, codec)?;
        // The running encoder goes before the next one opens, at the next frame: one encoder at
        // a time. The import and the kept frame stay, so a still screen's kept frame is the new
        // codec's first; a size the new codec's limits change is taken up by that frame.
        self.open = None;
        self.codec = codec;
        self.limits = limits;
        self.codec_changed = true;
        tracing::info!(codec = codec.name(), "the encoder opens in another codec at the next frame");
        Ok(())
    }

    fn offer_preview(&mut self, preview: &Arc<Preview>) -> bool {
        let Some(kept) = &self.kept else {
            return false;
        };
        if self.preview.is_none() {
            match PreviewWorker::start(preview.clone(), || Ok(VaapiPreview::default())) {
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
        self.preview.as_ref().is_some_and(|worker| worker.offer(PreviewFrame(Frame(frame))))
    }
}

impl VaapiEncoder {
    /// Encodes a converted frame, opening the encoder first if needed.
    fn encode_converted(&mut self, converted: Frame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        let bitrate = clamp_bitrate(bitrate);
        self.bitrate = bitrate;
        if self.open.is_none() {
            let Some(import) = &self.import else {
                return Err(Error::Media("no import".into()));
            };
            // After a codec change at the bitrate in force, as a share's first frame at its start.
            let at = if self.codec_changed { bitrate } else { clamp_bitrate(self.config.start_bitrate) };
            self.open = Some(self.open_encoder(import, at)?);
            self.codec_changed = false;
        }
        let Some(open) = &mut self.open else {
            return Err(Error::Media("no encoder".into()));
        };
        // A new encoder starts with a key frame whether asked or not.
        let fresh = std::mem::take(&mut open.fresh);
        let key = key || fresh;
        let pts = self.pts;
        self.pts += 1;

        // SAFETY: frames are owned by guards, the codec lives in self.
        unsafe {
            if open.bitrate != bitrate {
                // With the patch the open encoder sends the new rate control with this frame.
                (*open.codec.0).bit_rate = bitrate as i64;
                (*open.codec.0).rc_max_rate = bitrate as i64;
                (*open.codec.0).rc_buffer_size = buffer_bits(bitrate);
                open.bitrate = bitrate;
            }
            if open.divisor != divisor {
                // The patch sends the frame rate with this frame, the per frame budget follows.
                (*open.codec.0).framerate = ff::AVRational { num: self.config.fps as i32, den: divisor.max(1) as i32 };
                open.divisor = divisor;
            }
            (*converted.0).pts = pts;
            (*converted.0).pict_type = if key {
                ff::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                ff::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            check(ff::avcodec_send_frame(open.codec.0, converted.0), "encode")?;
            drop(converted);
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

impl Drop for VaapiEncoder {
    fn drop(&mut self) {
        // The preview's worker, the encoder and the kept frame go before the graph whose frames
        // they hold.
        self.preview = None;
        self.open = None;
        self.kept = None;
        self.import = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Open file descriptors of this process on `path`.
    fn open_on(path: &std::path::Path) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .filter(|target| target == path)
            .count()
    }

    #[test]
    fn frame_crop_margins_computes_left_top_right_bottom() {
        let crop = super::super::DmaBufCrop { x: 16, y: 8, width: 1280, height: 720 };
        assert_eq!(frame_crop_margins(1920, 1080, crop), (16, 8, 624, 352));
        let full = super::super::DmaBufCrop { x: 0, y: 0, width: 1920, height: 1080 };
        assert_eq!(frame_crop_margins(1920, 1080, full), (0, 0, 0, 0));
    }

    #[test]
    fn descriptors_close_their_duplicates() {
        let path = std::env::temp_dir().join(format!("pylon-media-descriptor-{}", std::process::id()));
        std::fs::write(&path, [0u8; 16]).unwrap();
        let path = path.canonicalize().unwrap();
        let object = || super::super::DmaBufObject {
            fd: std::fs::File::open(&path).unwrap().into(),
            size: 16,
            modifier: 0,
        };
        let frame = |objects: usize| DmaBufFrame {
            width: 16,
            height: 16,
            fourcc: u32::from_le_bytes(*b"XR24"),
            objects: (0..objects).map(|_| object()).collect(),
            planes: vec![super::super::DmaBufPlane { object: 0, offset: 0, pitch: 64 }],
            crop: None,
            capture_time: Instant::now(),
        };
        let two = frame(2);
        assert_eq!(open_on(&path), 2);
        let (_, buffer) = descriptor_for(&two).unwrap();
        assert_eq!(open_on(&path), 4);
        drop(buffer);
        assert_eq!(open_on(&path), 2);
        // Too many objects: refused before anything is duplicated.
        let five = frame(5);
        assert!(descriptor_for(&five).is_err());
        assert_eq!(open_on(&path), 7);
        drop((two, five));
        assert_eq!(open_on(&path), 0);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn descriptor_rejects_out_of_range_plane_object_index() {
        let path = std::env::temp_dir().join(format!("pylon-media-descriptor-oob-{}", std::process::id()));
        std::fs::write(&path, [0u8; 16]).unwrap();
        let path = path.canonicalize().unwrap();
        for bad_object in [1usize, 4usize] {
            let frame = DmaBufFrame {
                width: 16,
                height: 16,
                fourcc: u32::from_le_bytes(*b"XR24"),
                objects: vec![super::super::DmaBufObject {
                    fd: std::fs::File::open(&path).unwrap().into(),
                    size: 16,
                    modifier: 0,
                }],
                planes: vec![super::super::DmaBufPlane { object: bad_object, offset: 0, pitch: 64 }],
                crop: None,
                capture_time: Instant::now(),
            };
            assert_eq!(open_on(&path), 1);
            assert!(
                descriptor_for(&frame).is_err(),
                "plane.object = {bad_object} must be rejected for {} objects",
                frame.objects.len()
            );
            assert_eq!(open_on(&path), 1, "rejected descriptor must not duplicate fds");
            drop(frame);
            assert_eq!(open_on(&path), 0);
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// On the GPU: run with `--ignored`.
    #[test]
    #[ignore]
    fn gpu_limits_tiny_inputs_and_a_failed_reopen() {
        use crate::{
            SourceControl,
            video::{FrameProducer, PatternKind, PatternProducer, Produced},
        };
        let mut encoder =
            VaapiEncoder::new(EncoderConfig { width: 1920, height: 1080, fps: 60, start_bitrate: 4_000_000, filler: false }).unwrap();
        eprintln!("driver limits for H264 encode: {:?}", encoder.limits);
        assert!(encoder.limits.max.0 >= 1920 && encoder.limits.max.1 >= 1080);
        let control = SourceControl::default();
        let frame = |w, h| {
            let Produced::Frame(frame) = PatternProducer::new(w, h, 60, false, PatternKind::Screen).unwrap().next_frame(&control, Instant::now()).unwrap() else {
                panic!("no pattern frame");
            };
            frame
        };
        // The smallest input the pattern makes is encoded at no less than the driver's minimum.
        let tiny = encoder.encode(&frame(16, 16), 4_000_000, 1, true).unwrap();
        assert!(!tiny.data.is_empty() && tiny.key);
        let size = encoder.open.as_ref().unwrap().size;
        eprintln!("16x16 encoded at {size:?}");
        assert!(size.0 >= encoder.limits.min.0 && size.1 >= encoder.limits.min.1);

        drop(encoder);

        let mut encoder =
            VaapiEncoder::new(EncoderConfig { width: 1920, height: 1080, fps: 60, start_bitrate: 4_000_000, filler: false }).unwrap();
        let (a, b) = (frame(1280, 720), frame(1000, 600));
        encoder.encode(&a, 4_000_000, 1, false).unwrap();
        assert_eq!(encoder.open.as_ref().unwrap().size, (1280, 720));
        let settle = |encoder: &mut VaapiEncoder| {
            let now = Instant::now();
            encoder.resizes.opened = Some(now - Duration::from_secs(2));
            encoder.resizes.wanted = Some(((1000, 600), now - Duration::from_secs(1)));
        };
        // Opening at the new size fails: the running encoder stays and goes on.
        settle(&mut encoder);
        encoder.fail_open = true;
        let kept = encoder.encode(&b, 4_000_000, 1, false).unwrap();
        assert!(!kept.data.is_empty() && !kept.key);
        assert_eq!(encoder.open.as_ref().unwrap().size, (1280, 720));
        // It opens when it can, with a key frame.
        encoder.fail_open = false;
        settle(&mut encoder);
        let reopened = encoder.encode(&b, 4_000_000, 1, false).unwrap();
        assert!(reopened.key);
        assert_eq!(encoder.open.as_ref().unwrap().size, (1000, 600));
    }

    #[test]
    fn formats() {
        assert_eq!(sw_format(u32::from_le_bytes(*b"XR24")), Some(ff::AVPixelFormat::AV_PIX_FMT_BGR0));
        assert_eq!(sw_format(u32::from_le_bytes(*b"YUYV")), None);
    }

    #[test]
    fn bitrate_clamping_bounds_to_encoder_range() {
        assert_eq!(clamp_bitrate(0), 10_000);
        assert_eq!(clamp_bitrate(9_999), 10_000);
        assert_eq!(clamp_bitrate(10_000), 10_000);
        assert_eq!(clamp_bitrate(4_000_000), 4_000_000);
        assert_eq!(clamp_bitrate(160_000_000), 160_000_000);
        assert_eq!(clamp_bitrate(u64::MAX), 160_000_000);
    }

    #[test]
    fn nv12_input_colour_uses_bt709_limited_range() {
        assert_eq!(
            input_colour(u32::from_le_bytes(*b"NV12")),
            (ff::AVColorRange::AVCOL_RANGE_MPEG, ff::AVColorSpace::AVCOL_SPC_BT709)
        );
        for fourcc in [b"XR24", b"AR24", b"XB24", b"AB24"] {
            assert_eq!(
                input_colour(u32::from_le_bytes(*fourcc)),
                (ff::AVColorRange::AVCOL_RANGE_JPEG, ff::AVColorSpace::AVCOL_SPC_RGB)
            );
        }
    }

    #[test]
    fn finish_import_probe_clears_kept_and_import_on_ok_and_err() {
        let (mut kept, mut import) = (Some(1u8), Some(2u8));
        assert!(finish_import_probe(&mut kept, &mut import, Ok(())).is_ok());
        assert!(kept.is_none() && import.is_none());
        let (mut kept, mut import) = (Some(1u8), Some(2u8));
        assert!(finish_import_probe(&mut kept, &mut import, Err(Error::Media("probe failed".into()))).is_err());
        assert!(kept.is_none() && import.is_none());
    }
}
