// What a share is sent with on Linux: the codecs its encoders make, and the source built from a
// capture with one of them.
//
// Both encoders take the same frames, DMA-BUFs or pictures in memory, because a capture can change
// from one to the other under a share that runs: the GPU's encoder uploads what is in memory, and
// for the one on the CPU the capture is changed to memory.

use std::{sync::Arc, time::Instant};

use super::{DmaBufFrame, NvencEncoder, VaapiEncoder, nvenc};
#[cfg(feature = "capture")]
use super::capture::{ScreenCapture, Upload};
use crate::{
    Error, VideoCodec,
    video::{
        EncodeCost, EncoderChoice, EncoderConfig, EncoderInfo, FrameEncoder, Packet, Preview, RawFrame,
        software::{SoftwareEncoder, picture::MemoryFrame},
    },
};
#[cfg(feature = "capture")]
use crate::{
    Source,
    video::{VideoPipeline, software::picture::PackedFormat},
};

/// A frame of a share, as the capture has it.
#[derive(Debug)]
pub enum ShareFrame {
    DmaBuf(DmaBufFrame),
    Memory(MemoryFrame),
}

impl RawFrame for ShareFrame {
    fn capture_time(&self) -> Instant {
        match self {
            ShareFrame::DmaBuf(frame) => frame.capture_time,
            ShareFrame::Memory(frame) => frame.capture_time,
        }
    }
}

/// The methods of `FrameEncoder` that a share's encoder hands on to the one it is made of as they
/// are. All of them but `encode`, `set_codec`, `cost` and `info`: one left out would silently answer
/// what the trait does by itself.
macro_rules! handed_on {
    () => {
        fn encode_kept(&mut self, bitrate: u64, divisor: u32, key: bool) -> Result<Option<Packet>, Error> {
            self.encoder.encode_kept(bitrate, divisor, key)
        }

        fn resize_due(&self) -> Option<Instant> {
            self.encoder.resize_due()
        }

        fn offer_preview(&mut self, preview: &Arc<Preview>) -> bool {
            self.encoder.offer_preview(preview)
        }

        fn set_size_cap(&mut self, cap: Option<(u32, u32)>) {
            self.encoder.set_size_cap(cap);
        }

        fn size_under(&self, cap: Option<(u32, u32)>) -> Option<(u32, u32)> {
            self.encoder.size_under(cap)
        }

        fn size_floor(&self) -> Option<f64> {
            self.encoder.size_floor()
        }

        fn running_size(&self) -> Option<(u32, u32)> {
            FrameEncoder::running_size(&self.encoder)
        }

        fn prefer_speed(&mut self, speed: bool) {
            self.encoder.prefer_speed(speed);
        }
    };
}

/// The hardware encoder backing a `HardwareShare`.
enum HardwareBackend {
    Vaapi {
        encoder: VaapiEncoder,
        codec: VideoCodec,
        /// For pictures in memory, made by the first of them.
        #[cfg(feature = "capture")]
        upload: Option<Upload>,
    },
    Nvenc(NvencEncoder),
}

/// A share's frames through the GPU's encoder: VA-API on AMD/Intel, or `h264_nvenc` on NVIDIA
/// (disable with `PYLON_MEDIA_NVENC=0`).
pub struct HardwareShare {
    backend: HardwareBackend,
}

impl HardwareShare {
    /// An error, which says so, on a machine whose GPU does not encode `codec`.
    pub fn new(config: EncoderConfig, codec: VideoCodec) -> Result<HardwareShare, Error> {
        let wrap = |error: Error| match error {
            Error::Media(message) => Error::Media(format!("no encoder for {} on this machine's GPU: {message}", codec.name())),
            other => other,
        };
        if nvenc::is_nvidia_gpu() {
            if !nvenc::nvenc_enabled() {
                return Err(wrap(Error::Media("h264_nvenc is disabled by PYLON_MEDIA_NVENC".into())));
            }
            return Self::nvenc(config, codec).map_err(wrap);
        }
        let encoder = VaapiEncoder::with_codec(config, codec).map_err(wrap)?;
        Ok(HardwareShare {
            backend: HardwareBackend::Vaapi {
                encoder,
                codec,
                #[cfg(feature = "capture")]
                upload: None,
            },
        })
    }

    /// Constructs a `HardwareShare` backed directly by `h264_nvenc` (pictures in CPU memory only).
    pub fn nvenc(config: EncoderConfig, codec: VideoCodec) -> Result<HardwareShare, Error> {
        Ok(HardwareShare { backend: HardwareBackend::Nvenc(NvencEncoder::new(config, codec)?) })
    }

    /// Whether this hardware encoder expects CPU memory frames rather than DMA-BUFs.
    #[cfg(any(feature = "capture", test))]
    pub(crate) fn needs_memory(&self) -> bool {
        matches!(self.backend, HardwareBackend::Nvenc(_))
    }
}

impl FrameEncoder for HardwareShare {
    type Frame = ShareFrame;

    fn encode(&mut self, frame: &ShareFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        match &mut self.backend {
            HardwareBackend::Vaapi {
                encoder,
                #[cfg(feature = "capture")]
                upload,
                ..
            } => match frame {
                ShareFrame::DmaBuf(frame) => encoder.encode(frame, bitrate, divisor, key),
                ShareFrame::Memory(frame) => {
                    #[cfg(feature = "capture")]
                    {
                        let upload = match upload {
                            Some(upload) => upload,
                            None => upload.insert(Upload::new()?),
                        };
                        let fourcc = u32::from_le_bytes(match frame.format {
                            PackedFormat::Bgrx => *b"XR24",
                            PackedFormat::Rgbx => *b"XB24",
                        });
                        let uploaded = upload.frame(frame.width, frame.height, fourcc, frame.stride, frame.bytes(), frame.capture_time)?;
                        encoder.encode(&uploaded, bitrate, divisor, key)
                    }
                    #[cfg(not(feature = "capture"))]
                    {
                        let _ = frame;
                        Err(Error::Media("uploading pictures in memory to VA-API requires the capture feature".into()))
                    }
                }
            },
            HardwareBackend::Nvenc(encoder) => match frame {
                ShareFrame::Memory(frame) => encoder.encode(frame, bitrate, divisor, key),
                ShareFrame::DmaBuf(_) => Err(Error::Media("a DMA-BUF cannot be read by h264_nvenc".into())),
            },
        }
    }

    fn encode_kept(&mut self, bitrate: u64, divisor: u32, key: bool) -> Result<Option<Packet>, Error> {
        match &mut self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.encode_kept(bitrate, divisor, key),
            HardwareBackend::Nvenc(encoder) => encoder.encode_kept(bitrate, divisor, key),
        }
    }

    fn resize_due(&self) -> Option<Instant> {
        match &self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.resize_due(),
            HardwareBackend::Nvenc(encoder) => encoder.resize_due(),
        }
    }

    fn offer_preview(&mut self, preview: &Arc<Preview>) -> bool {
        match &mut self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.offer_preview(preview),
            HardwareBackend::Nvenc(encoder) => encoder.offer_preview(preview),
        }
    }

    fn set_size_cap(&mut self, cap: Option<(u32, u32)>) {
        match &mut self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.set_size_cap(cap),
            HardwareBackend::Nvenc(encoder) => encoder.set_size_cap(cap),
        }
    }

    fn size_under(&self, cap: Option<(u32, u32)>) -> Option<(u32, u32)> {
        match &self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.size_under(cap),
            HardwareBackend::Nvenc(encoder) => encoder.size_under(cap),
        }
    }

    fn size_floor(&self) -> Option<f64> {
        match &self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.size_floor(),
            HardwareBackend::Nvenc(encoder) => encoder.size_floor(),
        }
    }

    fn running_size(&self) -> Option<(u32, u32)> {
        match &self.backend {
            HardwareBackend::Vaapi { encoder, .. } => FrameEncoder::running_size(encoder),
            HardwareBackend::Nvenc(encoder) => encoder.running_size(),
        }
    }

    fn prefer_speed(&mut self, speed: bool) {
        match &mut self.backend {
            HardwareBackend::Vaapi { encoder, .. } => encoder.prefer_speed(speed),
            HardwareBackend::Nvenc(encoder) => encoder.prefer_speed(speed),
        }
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), Error> {
        match &mut self.backend {
            HardwareBackend::Vaapi { encoder, codec: current, .. } => {
                encoder.set_codec(codec)?;
                *current = codec;
                Ok(())
            }
            HardwareBackend::Nvenc(encoder) => encoder.set_codec(codec),
        }
    }

    // The size and the frame rate do not give way to what a frame costs on the GPU.
    fn cost(&self) -> Option<EncodeCost> {
        None
    }

    fn info(&self) -> Option<EncoderInfo> {
        match &self.backend {
            HardwareBackend::Vaapi { codec, .. } => {
                let name = match codec {
                    VideoCodec::H264 | VideoCodec::H264High => "h264_vaapi",
                    VideoCodec::Av1 => "av1_vaapi",
                };
                Some(EncoderInfo { name, hardware: true })
            }
            HardwareBackend::Nvenc(encoder) => encoder.info(),
        }
    }
}

/// A share's frames through libopenh264 on the CPU: pictures in memory only.
pub struct SoftwareShare {
    encoder: SoftwareEncoder,
}

impl SoftwareShare {
    /// An error for a codec it does not encode, and in a build without the encoder.
    pub fn new(config: EncoderConfig, codec: VideoCodec) -> Result<SoftwareShare, Error> {
        Ok(SoftwareShare { encoder: SoftwareEncoder::new(config, codec)? })
    }
}

impl FrameEncoder for SoftwareShare {
    type Frame = ShareFrame;

    fn encode(&mut self, frame: &ShareFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        match frame {
            ShareFrame::Memory(frame) => self.encoder.encode(frame, bitrate, divisor, key),
            // The capture's producer passes these over.
            ShareFrame::DmaBuf(_) => Err(Error::Media("a DMA-BUF cannot be read by an encoder on the CPU".into())),
        }
    }

    handed_on!();

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), Error> {
        self.encoder.set_codec(codec)
    }

    fn cost(&self) -> Option<EncodeCost> {
        self.encoder.cost()
    }

    fn info(&self) -> Option<EncoderInfo> {
        self.encoder.info()
    }
}

/// The codecs this machine encodes a share in with the encoder of `choice`, none where there is no
/// such encoder. For the GPU's the driver is asked, the first time only, which can take a while: not
/// on a thread that must not wait. No encoder is opened.
pub fn share_codecs(choice: EncoderChoice) -> Vec<VideoCodec> {
    let encodes = |codec: VideoCodec| match choice {
        EncoderChoice::Hardware => match codec {
            VideoCodec::H264High => super::h264_high_encode_available(),
            VideoCodec::H264 => h264_encode_available(),
            VideoCodec::Av1 => super::av1_encode_available(),
        },
        EncoderChoice::Software => {
            SoftwareShare::new(EncoderConfig { width: 1920, height: 1080, fps: 60, start_bitrate: 1_000_000, filler: false }, codec).is_ok()
        }
    };
    [VideoCodec::H264High, VideoCodec::H264, VideoCodec::Av1].into_iter().filter(|&codec| encodes(codec)).collect()
}

/// Whether this build on this machine encodes H264 Constrained Baseline on the GPU. Asked once per
/// process.
fn h264_encode_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| super::encode_available(VideoCodec::H264, "H264"))
}

/// The source of a share: the capture's frames through the encoder of `choice` in `codec`, scaled
/// down to fit `max_width` by `max_height`, at most `fps` frames a second.
///
/// An error where the machine does not have that encoder: the other one is the caller's to ask for.
/// `Software` changes a capture that hands out DMA-BUFs to memory, for every source on it and for
/// good; the source fails when that has not happened 3 s after it began to run.
///
/// Several sources can be built from one capture and run beside each other: each has every frame of
/// it, up to its own rate, and one that begins on a still screen has the picture that stands there.
/// Not beside a source of `capture_source`, which takes the frames away from the others.
#[cfg(feature = "capture")]
pub fn share_source(
    capture: &ScreenCapture,
    fps: u32,
    max_width: u32,
    max_height: u32,
    max_bitrate: u64,
    codec: VideoCodec,
    choice: EncoderChoice,
) -> Result<Box<dyn Source>, Error> {
    let config = EncoderConfig { width: max_width, height: max_height, fps, start_bitrate: max_bitrate, filler: false };
    // The encoder first: without one the capture stays as it is.
    match choice {
        EncoderChoice::Hardware => {
            let encoder = HardwareShare::new(config, codec)?;
            let memory = encoder.needs_memory();
            Ok(Box::new(VideoPipeline::new(capture.share_producer(fps, memory)?, encoder)))
        }
        EncoderChoice::Software => {
            let encoder = SoftwareShare::new(config, codec)?;
            Ok(Box::new(VideoPipeline::new(capture.share_producer(fps, true)?, encoder)))
        }
    }
}

#[cfg(all(test, feature = "capture"))]
mod tests {
    use std::{
        os::fd::{AsRawFd, OwnedFd},
        time::Duration,
    };

    use super::*;
    use crate::{
        SourceControl,
        video::{
            DmaBufObject, FrameProducer, Produced,
            capture::{BufferId, Held, Raw, Shared, ToLoop},
            software::{
                convert::Converter,
                picture::{I420, PicturePool},
            },
        },
    };

    const SIZE: (u32, u32) = (320, 180);
    /// Lines longer than the picture is wide, as compositors have them.
    const STRIDE: usize = SIZE.0 as usize * 4 + 64;
    /// Red, green, blue, and a colour with no two parts alike.
    const BARS: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [200, 120, 40]];

    /// The compositor's side of a capture: the buffers it fills and those it has back.
    struct Compositor {
        shared: Arc<Shared>,
        buffers: u64,
        /// The memory of the buffers, which the frames point into.
        memory: Vec<Vec<u8>>,
        /// Given back because a newer frame came.
        replaced: Vec<BufferId>,
    }

    impl Compositor {
        fn new() -> (ScreenCapture, Compositor) {
            let (capture, shared) = ScreenCapture::fake();
            (capture, Compositor { shared, buffers: 0, memory: Vec::new(), replaced: Vec::new() })
        }

        fn offer(&mut self, path: &'static str, raw: Raw) -> BufferId {
            self.buffers += 1;
            let buffer = BufferId { address: 0x1000 * self.buffers as usize, generation: self.buffers };
            let mut state = self.shared.state.lock().unwrap();
            state.path = path;
            self.replaced.extend(state.offer(Held { buffer: Some(buffer), raw, arrived: Instant::now() }));
            drop(state);
            self.shared.changed.notify_all();
            buffer
        }

        fn memory(&mut self, fourcc: &[u8; 4], bytes: Vec<u8>) -> BufferId {
            let raw = Raw::Memory { width: SIZE.0, height: SIZE.1, fourcc: u32::from_le_bytes(*fourcc), stride: STRIDE, data: bytes.as_ptr() as usize };
            self.memory.push(bytes);
            self.offer("memory", raw)
        }

        fn dmabuf(&mut self) -> BufferId {
            let fd = OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
            let frame = DmaBufFrame {
                width: SIZE.0,
                height: SIZE.1,
                fourcc: u32::from_le_bytes(*b"XR24"),
                objects: vec![DmaBufObject { fd, size: 1, modifier: 7 }],
                planes: vec![],
                crop: None,
                capture_time: Instant::now(),
            };
            self.offer("dmabuf", Raw::DmaBuf(frame))
        }

        fn sent(&self) -> Vec<ToLoop> {
            self.shared.sent.lock().unwrap().clone()
        }

        /// The buffers given back so far, in the order of their making.
        fn back(&self) -> Vec<BufferId> {
            let released = self.sent().into_iter().filter_map(|message| match message {
                ToLoop::Release(buffer) => Some(buffer),
                _ => None,
            });
            let mut back: Vec<_> = self.replaced.iter().copied().chain(released).collect();
            back.sort_by_key(|buffer| buffer.generation);
            back
        }
    }

    /// The four colours side by side in the byte order of `fourcc`, everything that is no colour
    /// (the fourth byte, the end of the lines) at `other`.
    fn bars(fourcc: &[u8; 4], other: u8) -> Vec<u8> {
        let mut bytes = vec![other; STRIDE * SIZE.1 as usize];
        for line in bytes.as_chunks_mut::<STRIDE>().0 {
            for (x, pixel) in line[..SIZE.0 as usize * 4].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let [r, g, b] = BARS[x * BARS.len() / SIZE.0 as usize];
                pixel[..3].copy_from_slice(&if matches!(fourcc, b"XR24" | b"AR24") { [b, g, r] } else { [r, g, b] });
            }
        }
        bytes
    }

    /// Y, U and V of a colour in BT.709 limited range.
    fn bt709([r, g, b]: [u8; 3]) -> [f64; 3] {
        let [r, g, b] = [r, g, b].map(|part| f64::from(part) / 255.0);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        [16.0 + 219.0 * y, 128.0 + 224.0 * (b - y) / 1.8556, 128.0 + 224.0 * (r - y) / 1.5748]
    }

    /// Asserts the four colours in the middle of their bars, each within `tolerance`.
    fn assert_bars(sample: impl Fn(usize, usize, usize) -> u8, tolerance: f64, what: &str) {
        for (bar, colour) in BARS.into_iter().enumerate() {
            let x = SIZE.0 as usize * (2 * bar + 1) / (2 * BARS.len());
            for y in [0, 90, SIZE.1 as usize - 1] {
                let is = [sample(0, x, y), sample(1, x / 2, y / 2), sample(2, x / 2, y / 2)];
                let wanted = bt709(colour);
                assert!(is.iter().zip(wanted).all(|(&is, wanted)| (f64::from(is) - wanted).abs() <= tolerance), "{what}, {colour:?} at line {y}: {is:?}, not {wanted:?}");
            }
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_millis(5)
    }

    fn next(producer: &mut impl FrameProducer<Frame = ShareFrame>, control: &SourceControl) -> Option<ShareFrame> {
        // Longer than a token takes to come.
        match producer.next_frame(control, Instant::now() + Duration::from_millis(100)).unwrap() {
            Produced::Frame(frame) => Some(frame),
            Produced::Idle => None,
            Produced::End => panic!("the producer ended"),
        }
    }

    fn memory(frame: Option<ShareFrame>) -> MemoryFrame {
        match frame {
            Some(ShareFrame::Memory(frame)) => frame,
            other => panic!("{other:?}, not a picture in memory"),
        }
    }

    fn config() -> EncoderConfig {
        EncoderConfig { width: SIZE.0, height: SIZE.1, fps: 60, start_bitrate: 3_000_000, filler: false }
    }

    #[test]
    fn pictures_in_memory_reach_the_encoder_with_their_colours_in_every_format_offered() {
        let (capture, mut compositor) = Compositor::new();
        let mut producer = capture.share_producer(240, true).unwrap();
        let control = SourceControl::default();
        for (fourcc, other) in [(b"XR24", 0), (b"AR24", 255), (b"XB24", 77), (b"AB24", 1)] {
            let bytes = bars(fourcc, other);
            compositor.memory(fourcc, bytes.clone());
            let frame = memory(next(&mut producer, &control));
            assert_eq!((frame.width, frame.height, frame.stride), (SIZE.0, SIZE.1, STRIDE));
            assert!(frame.bytes() == bytes);
            // What the encoder makes of it before it encodes.
            let mut planar = I420::new(&PicturePool::new(), SIZE.0, SIZE.1).unwrap();
            Converter::new().convert(&frame.packed(), &mut planar).unwrap();
            let planes = planar.planes();
            assert_bars(|plane, x, y| planes[plane].line(y)[x], 1.0, &String::from_utf8_lossy(fourcc));
        }
    }

    /// The source as an engine runs it: over a capture that changes to memory because of it, out as
    /// H264 that decodes to the colours the compositor drew.
    #[cfg(feature = "decode")]
    #[test]
    fn a_share_encoded_on_the_cpu_takes_the_capture_to_memory_and_decodes_to_its_colours() {
        let (capture, mut compositor) = Compositor::new();
        compositor.dmabuf();
        let mut source = share_source(&capture, 60, SIZE.0, SIZE.1, 3_000_000, VideoCodec::H264High, EncoderChoice::Software).unwrap();
        // Asked for by the source being built, before it runs.
        assert_eq!(compositor.sent(), [ToLoop::Memory]);
        let control = SourceControl::default();
        control.set_target_bitrate(3_000_000);
        let (sink, frames, _) = crate::source::frame_channel(64);
        let encoded: Vec<Vec<u8>> = std::thread::scope(|scope| {
            scope.spawn(|| source.run(sink, &control));
            // The compositor goes on with DMA-BUFs for a while, then changes, in both byte orders.
            compositor.dmabuf();
            assert!(frames.recv_timeout(Duration::from_millis(100)).is_err());
            let encoded = [b"XR24", b"XB24", b"XR24"].map(|fourcc| {
                compositor.memory(fourcc, bars(fourcc, 0));
                frames.recv_timeout(Duration::from_secs(5)).expect("an encoded frame")
            });
            control.stop();
            assert!(encoded[0].key && !encoded[1].key && !encoded[2].key);
            encoded.into_iter().map(|frame| frame.data).collect()
        });
        assert_eq!(control.failure(), None);
        let report = control.take_report();
        assert_eq!((report.encoder, report.hardware, report.encoded_size), (Some("libopenh264"), Some(false), Some(SIZE)));
        assert_eq!(report.capture.unwrap().buffer_path, "memory");
        let pictures = decoded(&encoded);
        assert_eq!(pictures.len(), 3);
        for planes in &pictures {
            let width = SIZE.0 as usize;
            assert_bars(|plane, x, y| planes[plane][y * if plane == 0 { width } else { width / 2 } + x], 4.0, "decoded");
        }
    }

    /// The planes of each picture of an H264 stream, their lines without a gap.
    #[cfg(feature = "decode")]
    fn decoded(units: &[Vec<u8>]) -> Vec<[Vec<u8>; 3]> {
        use crate::video::ffi::{self, Codec, Frame, check};
        use ffmpeg_sys_next as ff;
        let codec = Codec::open_decoder(c"h264").unwrap();
        let (packet, frame) = (ffi::Packet::alloc().unwrap(), Frame::alloc().unwrap());
        let mut pictures = Vec::new();
        for data in units.iter().map(Some).chain([None]) {
            // SAFETY: the packet has room for `data`; without data the decoder is flushed. A picture's
            // planes are copied before the frame is used again.
            unsafe {
                if let Some(data) = data {
                    check(ff::av_new_packet(packet.0, data.len() as i32), "packet").unwrap();
                    std::slice::from_raw_parts_mut((*packet.0).data, data.len()).copy_from_slice(data);
                }
                check(ff::avcodec_send_packet(codec.0, if data.is_some() { packet.0 } else { std::ptr::null() }), "send a packet").unwrap();
                ff::av_packet_unref(packet.0);
                while ff::avcodec_receive_frame(codec.0, frame.0) >= 0 {
                    let f = &*frame.0;
                    assert_eq!((f.width as u32, f.height as u32), SIZE);
                    pictures.push([(0, 1), (1, 2), (2, 2)].map(|(plane, part)| {
                        let line = |y: i32| std::slice::from_raw_parts(f.data[plane].offset(y as isize * f.linesize[plane] as isize), (f.width / part) as usize);
                        (0..f.height / part).flat_map(|y| line(y).to_vec()).collect()
                    }));
                }
            }
        }
        pictures
    }

    #[test]
    fn a_capture_is_asked_for_memory_once_and_only_by_a_share_on_the_cpu() {
        let (capture, compositor) = Compositor::new();
        capture.share_producer(60, false).unwrap();
        assert_eq!(compositor.sent(), []);
        // A codec the encoder does not make: the running capture stays as it is.
        assert!(share_source(&capture, 60, 1280, 720, 1_000_000, VideoCodec::Av1, EncoderChoice::Software).is_err());
        assert_eq!(compositor.sent(), []);
        for _ in 0..2 {
            share_source(&capture, 60, 1280, 720, 1_000_000, VideoCodec::H264, EncoderChoice::Software).unwrap();
        }
        assert_eq!(compositor.sent(), [ToLoop::Memory]);
    }

    #[test]
    fn a_capture_that_stays_with_dma_bufs_fails_the_share_on_the_cpu_after_a_while() {
        let (capture, mut compositor) = Compositor::new();
        let mut producer = capture.share_producer(60, true).unwrap();
        assert_eq!(producer.limit(), Duration::from_secs(3));
        producer.set_limit(Duration::from_millis(60));
        let control = SourceControl::default();
        compositor.dmabuf();
        let began = Instant::now();
        let error = loop {
            assert!(began.elapsed() < Duration::from_secs(5), "no error in 5 s");
            match producer.next_frame(&control, soon()) {
                Ok(Produced::Idle) => {}
                Ok(other) => panic!("{other:?}"),
                Err(error) => break error,
            }
        };
        assert!(began.elapsed() >= Duration::from_millis(60), "{error}");
        // The buffer is still the newest, and stays for the others.
        assert_eq!(compositor.back(), []);
    }

    #[test]
    fn a_capture_that_changed_to_memory_and_stands_still_is_waited_for() {
        let (capture, mut compositor) = Compositor::new();
        let mut producer = capture.share_producer(60, true).unwrap();
        let control = SourceControl::default();
        compositor.dmabuf();
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::Idle));
        // The memory format is agreed, and the screen has not changed since.
        compositor.shared.state.lock().unwrap().path = "memory";
        producer.set_limit(Duration::ZERO);
        for _ in 0..3 {
            assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::Idle));
        }
        compositor.memory(b"XR24", bars(b"XR24", 0));
        memory(next(&mut producer, &control));
    }

    #[test]
    fn two_sources_on_one_capture_have_every_frame() {
        let (capture, mut compositor) = Compositor::new();
        let mut old = capture.share_producer(240, false).unwrap();
        let mut new = capture.share_producer(240, false).unwrap();
        let control = SourceControl::default();
        let first = compositor.dmabuf();
        let frames = [&mut old, &mut new].map(|producer| match next(producer, &control) {
            Some(ShareFrame::DmaBuf(frame)) => frame,
            other => panic!("{other:?}"),
        });
        // Each frame once, with file descriptors of its own.
        assert_ne!(frames[0].objects[0].fd.as_raw_fd(), frames[1].objects[0].fd.as_raw_fd());
        assert!(next(&mut old, &control).is_none() && next(&mut new, &control).is_none());
        assert_eq!(compositor.back(), []);
        let second = compositor.dmabuf();
        assert!(next(&mut old, &control).is_some());
        // The new source may still encode the first one again.
        assert_eq!(compositor.back(), []);
        assert!(next(&mut new, &control).is_some());
        assert_eq!(compositor.back(), [first]);
        // One of them goes, then the capture changes to memory under the other.
        drop(old);
        assert_eq!(compositor.back(), [first]);
        let third = compositor.memory(b"XR24", bars(b"XR24", 0));
        assert_eq!(compositor.back(), [first]);
        memory(next(&mut new, &control));
        assert_eq!(compositor.back(), [first, second]);
        // A copy holds no buffer: it is the compositor's again with the next frame.
        compositor.memory(b"XR24", bars(b"XR24", 0));
        assert_eq!(compositor.back(), [first, second, third]);
        drop(new);
        assert_eq!(compositor.back(), [first, second, third]);
    }

    #[test]
    fn a_buffer_no_source_has_had_goes_back_with_the_next_frame() {
        let (capture, mut compositor) = Compositor::new();
        let first = compositor.dmabuf();
        let second = compositor.dmabuf();
        assert_eq!(compositor.back(), [first]);
        assert_eq!(compositor.shared.state.lock().unwrap().dropped, 1);
        // Handed over and left by its only source, it goes back with the next one.
        let mut producer = capture.share_producer(240, false).unwrap();
        next(&mut producer, &SourceControl::default());
        drop(producer);
        assert_eq!(compositor.back(), [first]);
        compositor.dmabuf();
        assert_eq!(compositor.back(), [first, second]);
        assert_eq!(compositor.shared.state.lock().unwrap().dropped, 1);
    }

    #[test]
    fn a_source_that_begins_on_a_still_screen_has_the_picture_that_stands_there_as_of_now() {
        let (capture, mut compositor) = Compositor::new();
        let control = SourceControl::default();
        let mut old = capture.share_producer(240, true).unwrap();
        assert!(next(&mut old, &control).is_none());
        compositor.memory(b"XR24", bars(b"XR24", 0));
        let drawn = compositor.shared.state.lock().unwrap().pending.as_ref().unwrap().arrived;
        // For the source that waited for it, the time it was composed at.
        assert_eq!(memory(next(&mut old, &control)).capture_time, drawn);
        std::thread::sleep(Duration::from_millis(20));
        let mut new = capture.share_producer(240, true).unwrap();
        let began = Instant::now();
        let standing = memory(next(&mut new, &control));
        assert!(standing.bytes() == bars(b"XR24", 0));
        assert!(standing.capture_time >= began);
        compositor.memory(b"XR24", bars(b"XR24", 0));
        let drawn = compositor.shared.state.lock().unwrap().pending.as_ref().unwrap().arrived;
        assert_eq!(memory(next(&mut new, &control)).capture_time, drawn);
    }

    #[test]
    fn each_source_counts_the_frames_since_it_began() {
        let (capture, mut compositor) = Compositor::new();
        let control = SourceControl::default();
        let count = || {
            let report = control.take_report().capture.unwrap();
            (report.frames_delivered, report.frames_taken, report.frames_dropped_rate)
        };
        for _ in 0..5 {
            compositor.dmabuf();
        }
        let mut producer = capture.share_producer(240, false).unwrap();
        next(&mut producer, &control);
        assert_eq!(count(), (1, 1, 0));
        for _ in 0..3 {
            compositor.dmabuf();
        }
        next(&mut producer, &control);
        assert_eq!(count(), (4, 2, 2));
    }

    #[test]
    fn the_copies_of_the_pictures_use_the_same_memory_again() {
        let (capture, mut compositor) = Compositor::new();
        let control = SourceControl::default();
        let mut producer = capture.share_producer(240, true).unwrap();
        let mut places = std::collections::HashSet::new();
        let mut last = None;
        for _ in 0..6 {
            compositor.memory(b"XR24", bars(b"XR24", 0));
            // The one before is kept while the next is made, as the pipeline does.
            let frame = memory(next(&mut producer, &control));
            places.insert(frame.bytes().as_ptr() as usize);
            last = Some(frame);
        }
        drop(last);
        assert!(places.len() <= 2, "{} places", places.len());
    }

    #[test]
    fn the_end_of_the_capture_ends_its_sources_and_gives_the_last_buffer_back() {
        let (capture, mut compositor) = Compositor::new();
        let control = SourceControl::default();
        let mut producer = capture.share_producer(240, false).unwrap();
        let first = compositor.dmabuf();
        next(&mut producer, &control);
        compositor.dmabuf();
        capture.stop();
        assert!(matches!(producer.next_frame(&control, soon()).unwrap(), Produced::End));
        assert_eq!(compositor.sent(), [ToLoop::Stop, ToLoop::Release(first)]);
    }

    #[test]
    fn the_encoder_on_the_cpu_answers_for_the_share_in_everything() {
        let pool = PicturePool::new();
        let picture = |bytes: &[u8]| {
            let mut frame = MemoryFrame::new(&pool, SIZE.0, SIZE.1, crate::video::software::picture::PackedFormat::Bgrx, STRIDE, Instant::now()).unwrap();
            frame.bytes_mut().copy_from_slice(bytes);
            ShareFrame::Memory(frame)
        };
        let mut share = SoftwareShare::new(config(), VideoCodec::H264).unwrap();
        assert_eq!((share.cost(), share.running_size(), share.size_under(None)), (None, None, None));
        assert!(share.encode_kept(1_000_000, 1, true).unwrap().is_none());
        assert!(share.encode(&picture(&bars(b"XR24", 0)), 1_000_000, 1, false).unwrap().key);
        assert!(share.cost().unwrap().total > Duration::ZERO);
        assert_eq!(share.info(), Some(EncoderInfo { name: "libopenh264", hardware: false }));
        assert_eq!((share.running_size(), share.size_under(Some((160, 90)))), (Some(SIZE), Some((160, 90))));
        assert_eq!(share.size_floor(), Some(crate::video::FLOOR_H264));
        assert_eq!(share.resize_due(), None);
        share.set_size_cap(Some((160, 90)));
        assert!(share.resize_due().is_some());
        assert!(share.encode_kept(1_000_000, 1, true).unwrap().unwrap().key);
        assert!(share.set_codec(VideoCodec::Av1).is_err());
        share.set_codec(VideoCodec::H264High).unwrap();
        assert_eq!(share.running_size(), None);
        let dmabuf = DmaBufFrame { width: 16, height: 16, fourcc: 0, objects: vec![], planes: vec![], crop: None, capture_time: Instant::now() };
        assert!(share.encode(&ShareFrame::DmaBuf(dmabuf), 1_000_000, 1, true).is_err());
    }

    #[test]
    fn the_encoder_on_the_cpu_makes_both_h264_profiles_and_no_av1() {
        assert_eq!(share_codecs(EncoderChoice::Software), [VideoCodec::H264High, VideoCodec::H264]);
    }
}

#[cfg(test)]
mod nvenc_share_tests {
    use super::*;

    #[test]
    fn nvenc_hardware_share_reports_info_refuses_av1_and_rejects_dmabuf() {
        let config = EncoderConfig { width: 1920, height: 1080, fps: 60, start_bitrate: 8_000_000, filler: false };
        assert!(HardwareShare::nvenc(config, VideoCodec::Av1).is_err());
        let mut share = HardwareShare::nvenc(config, VideoCodec::H264High).unwrap();
        assert!(share.needs_memory());
        assert_eq!(share.info(), Some(EncoderInfo { name: "h264_nvenc", hardware: true }));
        assert_eq!(share.cost(), None);
        assert_eq!(share.size_floor(), Some(crate::video::FLOOR_H264));
        assert_eq!(share.running_size(), None);
        assert!(share.encode_kept(8_000_000, 1, true).unwrap().is_none());
        assert!(share.set_codec(VideoCodec::Av1).is_err());
        share.set_codec(VideoCodec::H264).unwrap();
        let dmabuf = DmaBufFrame { width: 16, height: 16, fourcc: 0, objects: vec![], planes: vec![], crop: None, capture_time: Instant::now() };
        let err = share.encode(&ShareFrame::DmaBuf(dmabuf), 8_000_000, 1, true).unwrap_err();
        assert!(err.to_string().contains("DMA-BUF"), "{err}");
    }
}
