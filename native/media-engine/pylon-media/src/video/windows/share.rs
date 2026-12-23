// What a share is sent with on Windows: the codecs its encoders make, and the source built from a
// capture with one of them.
//
// Both encoders take the same frames, the capture's textures or pictures in memory: the GPU's
// encoder uploads what is in memory, and for the one on the CPU a texture is read back
// (`readback.rs`). So a capture stays as it is whichever of them its shares use.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use ::windows::Win32::Graphics::{
    Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT},
    Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC},
};

#[cfg(feature = "capture")]
use super::capture::ScreenCapture;
use super::{
    D3d11Encoder, D3d11Frame, PatternProducer,
    device::{self, Amf, Device, Vendor},
    readback::{AlignedBuffer, Mapped, Picture, ReadBack, stream_copy_packed, stream_copy_rows},
};
use crate::{
    Error, VideoCodec,
    video::{
        EncodeCost, EncoderChoice, EncoderConfig, EncoderInfo, FrameEncoder, Packet, PatternKind, Preview, RawFrame,
        software::{
            SoftwareEncoder,
            convert::Converter,
            picture::{I420, MemoryFrame, Packed, PackedFormat, PicturePool},
        },
        stages::StageLog,
    },
};
#[cfg(feature = "capture")]
use crate::{Source, video::VideoPipeline};

/// A frame of a share, as the capture has it.
#[derive(Debug)]
pub enum ShareFrame {
    Texture(D3d11Frame),
    Memory(MemoryFrame),
}

impl RawFrame for ShareFrame {
    fn capture_time(&self) -> Instant {
        match self {
            ShareFrame::Texture(frame) => frame.capture_time,
            ShareFrame::Memory(frame) => frame.capture_time,
        }
    }
}

/// The GPU a share's textures are on: its capture's, or one opened for a test pattern.
#[derive(Clone)]
pub struct ShareDevice(Arc<Device>);

impl ShareDevice {
    /// The first adapter with an encoder, or the first of all where none has one; the one
    /// `PYLON_MEDIA_ADAPTER` names when it is set.
    pub fn open() -> Result<ShareDevice, Error> {
        Ok(ShareDevice(Device::open_any()?))
    }

    /// The adapter as messages name it.
    pub fn adapter(&self) -> &str {
        &self.0.adapter
    }

    /// Whether the adapter shares system memory with the CPU.
    pub fn unified_memory(&self) -> bool {
        self.0.unified_memory
    }

    /// The test pattern as textures on this GPU.
    pub fn pattern(&self, width: u32, height: u32, fps: u32, still: bool, kind: PatternKind) -> Result<PatternProducer, Error> {
        PatternProducer::new(self.0.clone(), width, height, fps, still, kind)
    }
}

/// The methods of `FrameEncoder` that a share's encoder hands on to the one it is made of as they
/// are. All of them but `encode`, `resize_due`, `cost` and `info`: one left out would silently
/// answer what the trait does by itself.
macro_rules! handed_on {
    () => {
        fn encode_kept(&mut self, bitrate: u64, divisor: u32, key: bool) -> Result<Option<Packet>, Error> {
            self.encoder.encode_kept(bitrate, divisor, key)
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

        fn set_codec(&mut self, codec: VideoCodec) -> Result<(), Error> {
            self.encoder.set_codec(codec)
        }
    };
}

/// A share's frames through the GPU's encoder: Quick Sync, NVENC, or AMD's where it is switched on.
pub struct HardwareShare {
    encoder: D3d11Encoder,
    device: Arc<Device>,
}

impl HardwareShare {
    /// The encoder of the GPU `device`, opened for frames of the size `first`. An error, which says
    /// so, where it has none for `codec`.
    pub fn new(config: EncoderConfig, device: &ShareDevice, first: (u32, u32), codec: VideoCodec) -> Result<HardwareShare, Error> {
        let encoder = D3d11Encoder::new(config, device.0.clone(), first, codec).map_err(|error| match error {
            Error::Media(message) => Error::Media(format!("no encoder for {} on this machine's GPU: {message}", codec.name())),
            other => other,
        })?;
        Ok(HardwareShare { encoder, device: device.0.clone() })
    }
}

impl FrameEncoder for HardwareShare {
    type Frame = ShareFrame;

    fn encode(&mut self, frame: &ShareFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        match frame {
            ShareFrame::Texture(frame) => self.encoder.encode(frame, bitrate, divisor, key),
            ShareFrame::Memory(frame) => self.encoder.encode(&uploaded(&self.device, frame)?, bitrate, divisor, key),
        }
    }

    handed_on!();

    fn resize_due(&self) -> Option<Instant> {
        self.encoder.resize_due()
    }

    // The size and the frame rate do not give way to what a frame costs on the GPU.
    fn cost(&self) -> Option<EncodeCost> {
        None
    }

    fn info(&self) -> Option<EncoderInfo> {
        Some(EncoderInfo { name: self.encoder.name(), hardware: true })
    }
}

/// `frame` in a new texture on `device`.
fn uploaded(device: &Device, frame: &MemoryFrame) -> Result<D3d11Frame, Error> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: frame.width,
        Height: frame.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: match frame.format {
            PackedFormat::Bgrx => DXGI_FORMAT_B8G8R8A8_UNORM,
            PackedFormat::Rgbx => DXGI_FORMAT_R8G8B8A8_UNORM,
        },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: frame.bytes().as_ptr().cast(), SysMemPitch: frame.stride as u32, SysMemSlicePitch: 0 };
    let mut texture = None;
    // SAFETY: the description and the picture, `height` lines of `stride` bytes, live through the
    // call, which copies the picture.
    unsafe { device.device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }.map_err(|e| device.lost_or(format!("texture for a picture in memory: {e}")))?;
    let texture = texture.ok_or_else(|| Error::Media("texture for a picture in memory: none made".into()))?;
    Ok(D3d11Frame { texture, width: frame.width, height: frame.height, capture_time: frame.capture_time, hold: None })
}

/// The stages of a texture encoded on the CPU that `PYLON_MEDIA_ENCODE_TIMING` times: asking the GPU
/// for the picture in memory (the first time, and at a new size, with the opening of what that
/// takes), waiting for it, taking it over as a planar picture, encoding it.
const STAGES: [&str; 4] = ["ask", "wait", "take", "encode"];
const ASK: usize = 0;
const WAIT: usize = 1;
const TAKE: usize = 2;
const ENCODE: usize = 3;

/// How long the GPU gets for a picture before the one before it is encoded again in its place. A game
/// that keeps the GPU busy can hold a copy up for a while.
const READ_WITHIN: Duration = Duration::from_millis(100);
/// How long it gets for a picture that has none before it, or not at this size.
const FIRST_READ_WITHIN: Duration = Duration::from_secs(2);
/// A GPU that hands over no picture for this long ends the share. Longer than Windows' own limit on a
/// GPU that hangs (2 s), after which the device is gone and says so.
const NOTHING_READ_FOR: Duration = Duration::from_secs(3);

/// A share's frames through libopenh264 on the CPU, on any GPU: textures are read back from it.
pub struct SoftwareShare {
    encoder: SoftwareEncoder,
    read_back: ReadBack,
    /// Reusable aligned RAM buffer for streaming packed BGRA/RGBA staging copies before CPU conversion.
    packed_copy: AlignedBuffer,
    /// For pictures read back as they were captured.
    converter: Converter,
    pool: PicturePool,
    /// Since when the GPU has not handed over a picture in time: the one encoded last is older than
    /// the newest.
    late_since: Option<Instant>,
    /// What the frame encoded last cost beside what the encoder says.
    beside: Duration,
    stages: StageLog,
}

impl SoftwareShare {
    /// For textures on `device`. An error for a codec the encoder does not make, and in a build
    /// without it.
    pub fn new(config: EncoderConfig, device: &ShareDevice, codec: VideoCodec) -> Result<SoftwareShare, Error> {
        Ok(SoftwareShare {
            encoder: SoftwareEncoder::new(config, codec)?,
            read_back: ReadBack::new(device.0.clone(), config.fps),
            packed_copy: AlignedBuffer::new(),
            converter: Converter::new(),
            pool: PicturePool::new(),
            late_since: None,
            beside: Duration::ZERO,
            stages: StageLog::new(&STAGES),
        })
    }

    fn encode_texture(&mut self, frame: &D3d11Frame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        self.stages.begin();
        let size = self.encoder.size_for(frame.width, frame.height);
        let began = Instant::now();
        self.read_back.start(frame, size)?;
        self.stages.mark(ASK);
        let mapped = match self.read_back.wait(READ_WITHIN)? {
            Some(mapped) => mapped,
            None => {
                let late_since = *self.late_since.get_or_insert(began);
                if late_since.elapsed() >= NOTHING_READ_FOR {
                    return Err(Error::Media(format!("the GPU handed over no picture for {} s", NOTHING_READ_FOR.as_secs())));
                }
                if let Some(packet) = self.encoder.encode_kept(bitrate, divisor, key)? {
                    tracing::debug!(late_ms = late_since.elapsed().as_millis() as u64, "the GPU did not hand over the picture in time, the one before it was encoded again");
                    self.beside = began.elapsed().saturating_sub(self.encoder.cost().unwrap_or_default().total);
                    return Ok(packet);
                }
                let within = FIRST_READ_WITHIN.as_secs();
                self.read_back.wait(FIRST_READ_WITHIN)?.ok_or_else(|| Error::Media(format!("the GPU handed over no first picture within {within} s")))?
            }
        };
        self.late_since = None;
        self.stages.mark(WAIT);
        let packet = self.encode_mapped(mapped, frame, size, began, (bitrate, divisor, key))?;
        self.stages.mark(ENCODE);
        self.stages.end();
        Ok(packet)
    }

    /// Encodes what was read back of `frame`, asked for at `began`, at `size`.
    fn encode_mapped(&mut self, mapped: Mapped, frame: &D3d11Frame, size: (u32, u32), began: Instant, (bitrate, divisor, key): (u64, u32, bool)) -> Result<Packet, Error> {
        // The wait is for the GPU, which has the whole captured picture to go through and maybe a
        // game to draw: a smaller encoded picture does not shorten it.
        let mut fixed = began.elapsed();
        enum Taken {
            Planar(I420),
            CopiedPacked { width: usize, height: usize, format: PackedFormat, stride: usize },
            Upscale(MemoryFrame),
        }
        let taken = match mapped.picture() {
            Picture::Nv12(nv12) => {
                let mut picture = self.encoder.picture(size)?;
                nv12.split(&mut picture);
                Taken::Planar(picture)
            }
            Picture::Packed(packed) if size.0 as usize <= packed.width && size.1 as usize <= packed.height => {
                let stride = stream_copy_packed(&packed, &mut self.packed_copy);
                Taken::CopiedPacked { width: packed.width, height: packed.height, format: packed.format, stride }
            }
            // A window made smaller, until its size is taken up: the encoder makes it larger.
            Picture::Packed(packed) => {
                let mut copy = MemoryFrame::new(&self.pool, frame.width, frame.height, packed.format, packed.stride, frame.capture_time)?;
                stream_copy_rows(packed.bytes, packed.stride, packed.width * 4, packed.height, copy.bytes_mut(), packed.stride);
                Taken::Upscale(copy)
            }
        };
        // Unmap the staging texture before running CPU colour conversion or encoding.
        drop(mapped);
        let picture = match taken {
            Taken::Planar(picture) => picture,
            Taken::CopiedPacked { width, height, format, stride } => {
                let packed = Packed { width, height, format, stride, bytes: self.packed_copy.as_slice() };
                let mut picture = self.encoder.picture(size)?;
                self.converter.convert(&packed, &mut picture)?;
                // Its time is in the pixels captured.
                fixed = began.elapsed();
                picture
            }
            Taken::Upscale(copy) => {
                self.beside = began.elapsed();
                self.stages.mark(TAKE);
                return self.encoder.encode(&copy, bitrate, divisor, key);
            }
        };
        self.stages.mark(TAKE);
        self.encoder.encode_planar(picture, EncodeCost { total: began.elapsed(), fixed }, bitrate, divisor, key)
    }
}

impl FrameEncoder for SoftwareShare {
    type Frame = ShareFrame;

    fn encode(&mut self, frame: &ShareFrame, bitrate: u64, divisor: u32, key: bool) -> Result<Packet, Error> {
        self.beside = Duration::ZERO;
        match frame {
            ShareFrame::Texture(frame) => self.encode_texture(frame, bitrate, divisor, key),
            ShareFrame::Memory(frame) => self.encoder.encode(frame, bitrate, divisor, key),
        }
    }

    handed_on!();

    // A picture that did not come in time is due at once: nothing newer may come, and what was sent
    // in its place is not what the screen shows.
    fn resize_due(&self) -> Option<Instant> {
        self.late_since.or(self.encoder.resize_due())
    }

    fn cost(&self) -> Option<EncodeCost> {
        self.encoder.cost().map(|cost| EncodeCost { total: cost.total + self.beside, fixed: cost.fixed + self.beside })
    }

    fn info(&self) -> Option<EncoderInfo> {
        self.encoder.info()
    }
}

/// The codecs this machine encodes a share in with the encoder of `choice`, none where there is no
/// such encoder. For the GPU's the adapters are asked for their vendors, and no encoder is opened: a
/// card of a vendor that encodes can still be one that does not, which `share_source` finds out.
pub fn share_codecs(choice: EncoderChoice) -> Vec<VideoCodec> {
    match choice {
        EncoderChoice::Hardware => {
            let vendors = device::encoding_vendors().unwrap_or_else(|error| {
                tracing::warn!(%error, "the GPUs could not be asked, none is taken to encode");
                Vec::new()
            });
            hardware_codecs(&vendors, Amf::get())
        }
        EncoderChoice::Software => {
            let config = EncoderConfig { width: 1920, height: 1080, fps: 60, start_bitrate: 1_000_000, filler: false };
            let encodes = |codec: &VideoCodec| SoftwareEncoder::new(config, *codec).is_ok();
            [VideoCodec::H264High, VideoCodec::H264, VideoCodec::Av1].into_iter().filter(encodes).collect()
        }
    }
}

/// The codecs the encoders of `vendors` make.
fn hardware_codecs(vendors: &[Vendor], amf: Amf) -> Vec<VideoCodec> {
    let mut codecs = Vec::new();
    if !vendors.is_empty() {
        codecs.extend([VideoCodec::H264High, VideoCodec::H264]);
    }
    if vendors.contains(&Vendor::Amd) && amf == Amf::Av1 {
        codecs.push(VideoCodec::Av1);
    }
    codecs
}

/// The source of a share: the capture's frames through the encoder of `choice` in `codec`, scaled
/// down to fit `max_width` by `max_height`, at most `fps` frames a second. Only once the capture has
/// started.
///
/// An error where the capture's GPU does not have that encoder: the other one is the caller's to ask
/// for. A capture that may run on such a GPU is one made with `ScreenCapture::start_on_any_adapter`.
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
    let (device, size) = capture.on()?;
    let device = ShareDevice(device);
    match choice {
        EncoderChoice::Hardware => {
            let encoder = HardwareShare::new(config, &device, size, codec)?;
            Ok(Box::new(VideoPipeline::new(capture.share_producer(fps)?, encoder)))
        }
        EncoderChoice::Software => {
            let encoder = SoftwareShare::new(config, &device, codec)?;
            Ok(Box::new(VideoPipeline::new(capture.share_producer(fps)?, encoder)))
        }
    }
}

// On Windows' own software adapter, which draws on the CPU and has no encoder: what a share does on a
// machine without a usable GPU, and nothing of the machine's own GPU is touched.
#[cfg(all(test, feature = "capture"))]
mod tests {
    use super::*;
    use crate::{
        SourceControl,
        video::{
            FrameProducer, Produced,
            capture::Shared,
            windows::Hold,
        },
    };

    const SIZE: (u32, u32) = (320, 180);
    /// Red, green, blue, and a colour with no two parts alike.
    const BARS: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [200, 120, 40]];

    fn device() -> ShareDevice {
        ShareDevice(Device::open_software())
    }

    fn config() -> EncoderConfig {
        EncoderConfig { width: SIZE.0, height: SIZE.1, fps: 60, start_bitrate: 3_000_000, filler: false }
    }

    /// The colours side by side, in memory.
    fn bars(size: (u32, u32), format: PackedFormat) -> MemoryFrame {
        let stride = size.0 as usize * 4 + 64;
        let mut frame = MemoryFrame::new(&PicturePool::new(), size.0, size.1, format, stride, Instant::now()).unwrap();
        for line in frame.bytes_mut().chunks_exact_mut(stride) {
            for (x, pixel) in line[..size.0 as usize * 4].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let [r, g, b] = BARS[x * BARS.len() / size.0 as usize];
                *pixel = if format == PackedFormat::Bgrx { [b, g, r, 0] } else { [r, g, b, 0] };
            }
        }
        frame
    }

    fn texture(device: &ShareDevice, size: (u32, u32)) -> D3d11Frame {
        uploaded(&device.0, &bars(size, PackedFormat::Bgrx)).unwrap()
    }

    /// Asserts the colours in the middle of their bars in BT.709 limited range, each within
    /// `tolerance`.
    fn assert_bars(sample: impl Fn(usize, usize, usize) -> u8, size: (u32, u32), tolerance: f64, what: &str) {
        for (bar, colour) in BARS.into_iter().enumerate() {
            let [r, g, b] = colour.map(|part| f64::from(part) / 255.0);
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let wanted = [16.0 + 219.0 * luma, 128.0 + 224.0 * (b - luma) / 1.8556, 128.0 + 224.0 * (r - luma) / 1.5748];
            let x = size.0 as usize * (2 * bar + 1) / (2 * BARS.len());
            for y in [0, size.1 as usize / 2, size.1 as usize - 1] {
                let is = [sample(0, x, y), sample(1, x / 2, y / 2), sample(2, x / 2, y / 2)];
                assert!(is.iter().zip(wanted).all(|(&is, wanted)| (f64::from(is) - wanted).abs() <= tolerance), "{what}, {colour:?} at line {y}: {is:?}, not {wanted:?}");
            }
        }
    }

    #[test]
    fn a_picture_read_back_has_the_colours_of_the_texture() {
        let device = device();
        // Read back as captured, and by the video processor where this adapter has one.
        for as_captured in [true, false] {
            let mut read_back = ReadBack::new(device.0.clone(), 60);
            if as_captured {
                read_back.without_processor();
            }
            for (format, captured, encoded) in [
                (PackedFormat::Bgrx, SIZE, SIZE),
                (PackedFormat::Rgbx, SIZE, SIZE),
                (PackedFormat::Bgrx, (640, 360), SIZE),
                (PackedFormat::Bgrx, (482, 271), (240, 134)),
            ] {
                let frame = uploaded(&device.0, &bars(captured, format)).unwrap();
                read_back.start(&frame, encoded).unwrap();
                let mapped = read_back.wait(Duration::from_secs(5)).unwrap().expect("a picture within 5 s");
                let mut picture = I420::new(&PicturePool::new(), encoded.0, encoded.1).unwrap();
                let (what, tolerance) = match mapped.picture() {
                    Picture::Packed(packed) => {
                        assert_eq!((packed.width, packed.height, packed.format), (captured.0 as usize, captured.1 as usize, format));
                        Converter::new().convert(&packed, &mut picture).unwrap();
                        ("as captured", 1.0)
                    }
                    Picture::Nv12(nv12) => {
                        assert!(!as_captured);
                        nv12.split(&mut picture);
                        ("by the video processor", 3.0)
                    }
                };
                eprintln!("{captured:?} to {encoded:?}: read back {what}");
                let planes = picture.planes();
                assert_bars(|plane, x, y| planes[plane].line(y)[x], encoded, tolerance, what);
            }
        }
    }

    #[test]
    fn only_the_picture_of_a_larger_texture_is_read_back() {
        // A window that shrank: the texture is still as large as it was.
        let device = device();
        let mut read_back = ReadBack::new(device.0.clone(), 60);
        read_back.without_processor();
        let frame = D3d11Frame { width: 80, height: 60, ..texture(&device, SIZE) };
        read_back.start(&frame, (80, 60)).unwrap();
        let mapped = read_back.wait(Duration::from_secs(5)).unwrap().expect("a picture within 5 s");
        let Picture::Packed(packed) = mapped.picture() else { panic!("converted") };
        assert_eq!((packed.width, packed.height), (80, 60));
        assert!((0..60).all(|y| packed.bytes[y * packed.stride..][..80 * 4].as_chunks::<4>().0.iter().all(|pixel| pixel[..3] == [0, 0, 255])));
    }

    /// Windows' side of a capture: the frames it gives, and how many of them are still held.
    struct Windows {
        device: ShareDevice,
        shared: Arc<Shared>,
        frames: Vec<std::sync::Weak<()>>,
    }

    impl Windows {
        fn new() -> (ScreenCapture, Windows) {
            let device = device();
            let (capture, shared) = ScreenCapture::fake(device.0.clone(), SIZE);
            (capture, Windows { device, shared, frames: Vec::new() })
        }

        /// A new frame, as the capture's session gives it. Returns when it was drawn.
        fn offer(&mut self) -> Instant {
            let held = Arc::new(());
            self.frames.push(Arc::downgrade(&held));
            let frame = D3d11Frame { hold: Some(Hold(Box::new(held))), ..texture(&self.device, SIZE) };
            let drawn = frame.capture_time;
            let mut state = self.shared.state.lock().unwrap();
            state.delivered += 1;
            let replaced = state.pending.replace(frame);
            state.dropped += u64::from(replaced.is_some());
            drop(state);
            drop(replaced);
            self.shared.changed.notify_all();
            drawn
        }

        /// The frames whose buffer Windows has not back, in the order they were given, from 0.
        fn held(&self) -> Vec<usize> {
            self.frames.iter().enumerate().filter(|(_, frame)| frame.strong_count() > 0).map(|(n, _)| n).collect()
        }
    }

    fn next(producer: &mut impl FrameProducer<Frame = ShareFrame>, control: &SourceControl) -> Option<D3d11Frame> {
        // Longer than a token takes to come.
        match producer.next_frame(control, Instant::now() + Duration::from_millis(100)).unwrap() {
            Produced::Frame(ShareFrame::Texture(frame)) => Some(frame),
            Produced::Idle => None,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn two_sources_on_one_capture_have_every_frame_and_its_buffer_goes_back_after_both() {
        let (capture, mut windows) = Windows::new();
        let control = SourceControl::default();
        let (mut old, mut new) = (capture.share_producer(240).unwrap(), capture.share_producer(240).unwrap());
        windows.offer();
        let (of_old, of_new) = (next(&mut old, &control).unwrap(), next(&mut new, &control).unwrap());
        assert_eq!(of_old.texture, of_new.texture);
        assert!(next(&mut old, &control).is_none() && next(&mut new, &control).is_none());
        drop(of_old);
        windows.offer();
        let of_old = next(&mut old, &control).unwrap();
        // The new source still encodes the first.
        assert_eq!(windows.held(), [0, 1]);
        drop(of_new);
        assert_eq!(windows.held(), [1]);
        let of_new = next(&mut new, &control).unwrap();
        assert_eq!(of_old.texture, of_new.texture);
        drop((of_old, of_new, old));
        // Kept for whoever comes, until there is a newer one.
        assert_eq!(windows.held(), [1]);
        windows.offer();
        next(&mut new, &control).unwrap();
        assert_eq!(windows.held(), [2]);
        assert_eq!(windows.shared.state.lock().unwrap().dropped, 0);
    }

    #[test]
    fn a_source_that_begins_on_a_still_screen_has_the_picture_that_stands_there_as_of_now() {
        let (capture, mut windows) = Windows::new();
        let control = SourceControl::default();
        let mut old = capture.share_producer(240).unwrap();
        assert!(next(&mut old, &control).is_none());
        let drawn = windows.offer();
        // For the source that waited for it, the time it was composed at.
        assert_eq!(next(&mut old, &control).unwrap().capture_time, drawn);
        std::thread::sleep(Duration::from_millis(20));
        let mut new = capture.share_producer(240).unwrap();
        let began = Instant::now();
        assert!(next(&mut new, &control).unwrap().capture_time >= began);
        let drawn = windows.offer();
        assert_eq!(next(&mut new, &control).unwrap().capture_time, drawn);
    }

    #[test]
    fn each_source_counts_the_frames_since_it_began() {
        let (capture, mut windows) = Windows::new();
        let control = SourceControl::default();
        let count = || {
            let report = control.take_report().capture.unwrap();
            (report.frames_delivered, report.frames_taken, report.frames_dropped_rate)
        };
        for _ in 0..5 {
            windows.offer();
        }
        let mut producer = capture.share_producer(240).unwrap();
        next(&mut producer, &control).unwrap();
        assert_eq!(count(), (1, 1, 0));
        for _ in 0..3 {
            windows.offer();
        }
        next(&mut producer, &control).unwrap();
        assert_eq!(count(), (4, 2, 2));
        assert_eq!(windows.held(), [7]);
    }

    /// The source as an engine runs it, out as H264 that decodes to the colours Windows drew.
    #[cfg(feature = "decode")]
    #[test]
    fn a_share_on_an_adapter_without_an_encoder_is_encoded_on_the_cpu_and_decodes_to_its_colours() {
        let (capture, mut windows) = Windows::new();
        let error = share_source(&capture, 60, SIZE.0, SIZE.1, 3_000_000, VideoCodec::H264High, EncoderChoice::Hardware).err().expect("no encoder").to_string();
        assert!(error.contains("no encoder for H264High on this machine's GPU: ") && error.ends_with("(vendor 0x1414) has no encoder here"), "{error}");
        let mut source = share_source(&capture, 60, SIZE.0, SIZE.1, 3_000_000, VideoCodec::H264High, EncoderChoice::Software).unwrap();
        let control = SourceControl::default();
        control.set_target_bitrate(3_000_000);
        let (sink, frames, _) = crate::source::frame_channel(64);
        let encoded: Vec<Vec<u8>> = std::thread::scope(|scope| {
            scope.spawn(|| source.run(sink, &control));
            let encoded = [0, 1, 2].map(|_| {
                windows.offer();
                frames.recv_timeout(Duration::from_secs(10)).expect("an encoded frame")
            });
            control.stop();
            assert!(encoded[0].key && !encoded[1].key && !encoded[2].key);
            encoded.into_iter().map(|frame| frame.data).collect()
        });
        assert_eq!(control.failure(), None);
        let report = control.take_report();
        assert_eq!((report.encoder, report.hardware, report.encoded_size), (Some("libopenh264"), Some(false), Some(SIZE)));
        let pictures = decoded(&encoded);
        assert_eq!(pictures.len(), 3);
        for planes in &pictures {
            let width = SIZE.0 as usize;
            assert_bars(|plane, x, y| planes[plane][y * if plane == 0 { width } else { width / 2 } + x], SIZE, 5.0, "decoded");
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
    fn a_picture_the_gpu_is_late_with_is_the_one_before_it_again_and_due_at_once() {
        let device = device();
        let mut share = SoftwareShare::new(config(), &device, VideoCodec::H264).unwrap();
        let encode = |share: &mut SoftwareShare| share.encode(&ShareFrame::Texture(texture(&device, SIZE)), 3_000_000, 1, false);
        // The first has none before it, and is waited for.
        share.read_back.late = 1;
        assert!(encode(&mut share).unwrap().key);
        assert_eq!(share.resize_due(), None);
        share.read_back.late = 1;
        let repeated = encode(&mut share).unwrap();
        assert!(!repeated.key && !repeated.data.is_empty());
        assert!(share.resize_due().is_some_and(|due| due <= Instant::now()));
        encode(&mut share).unwrap();
        assert_eq!(share.resize_due(), None);
        // For too long: an error, so that the share does not go on with an old picture.
        share.read_back.late = 1;
        share.late_since = Instant::now().checked_sub(NOTHING_READ_FOR);
        let error = encode(&mut share).unwrap_err().to_string();
        assert!(error.contains("the GPU handed over no picture for 3 s"), "{error}");
    }

    #[test]
    fn what_reading_back_took_counts_as_the_cost_of_the_frame() {
        let device = device();
        let mut share = SoftwareShare::new(config(), &device, VideoCodec::H264).unwrap();
        for size in [SIZE, (640, 360), SIZE] {
            let began = Instant::now();
            share.encode(&ShareFrame::Texture(texture(&device, size)), 3_000_000, 1, false).unwrap();
            let (took, cost) = (began.elapsed(), share.cost().unwrap());
            assert!(Duration::ZERO < cost.fixed && cost.fixed < cost.total && cost.total <= took, "{cost:?} of {took:?}");
        }
    }

    #[test]
    fn a_window_made_smaller_is_encoded_at_the_running_size_until_its_own_is_taken_up() {
        let device = device();
        let mut share = SoftwareShare::new(config(), &device, VideoCodec::H264).unwrap();
        share.read_back.without_processor();
        let mut encode = |size| share.encode(&ShareFrame::Texture(texture(&device, size)), 3_000_000, 1, false).map(|packet| (packet.key, share.running_size()));
        assert_eq!(encode(SIZE).unwrap(), (true, Some(SIZE)));
        assert_eq!(encode((160, 90)).unwrap(), (false, Some(SIZE)));
        std::thread::sleep(Duration::from_millis(1_050));
        assert_eq!(encode((160, 90)).unwrap(), (true, Some((160, 90))));
    }

    #[test]
    fn the_encoder_on_the_cpu_answers_for_the_share_in_everything() {
        let device = device();
        let mut share = SoftwareShare::new(config(), &device, VideoCodec::H264).unwrap();
        assert_eq!((share.cost(), share.running_size(), share.size_under(None)), (None, None, None));
        assert!(share.encode_kept(1_000_000, 1, true).unwrap().is_none());
        for frame in [ShareFrame::Memory(bars(SIZE, PackedFormat::Bgrx)), ShareFrame::Texture(texture(&device, SIZE))] {
            share.encode(&frame, 1_000_000, 1, false).unwrap();
            assert!(share.cost().unwrap().total > Duration::ZERO);
        }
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
    }

    #[test]
    fn the_end_of_the_capture_ends_its_sources_and_the_last_buffer_goes_back() {
        let (capture, mut windows) = Windows::new();
        let control = SourceControl::default();
        let mut producer = capture.share_producer(240).unwrap();
        windows.offer();
        drop(next(&mut producer, &control));
        windows.offer();
        crate::video::capture::finish(&windows.shared);
        assert!(matches!(producer.next_frame(&control, Instant::now()).unwrap(), Produced::End));
        assert!(windows.held().is_empty());
    }

    #[test]
    fn a_share_is_encoded_in_the_codecs_of_the_encoders_there_are() {
        assert_eq!(share_codecs(EncoderChoice::Software), [VideoCodec::H264High, VideoCodec::H264]);
        let h264 = vec![VideoCodec::H264High, VideoCodec::H264];
        assert_eq!(hardware_codecs(&[], Amf::Av1), []);
        assert_eq!(hardware_codecs(&[Vendor::Intel, Vendor::Nvidia], Amf::Av1), h264);
        assert_eq!(hardware_codecs(&[Vendor::Amd], Amf::H264), h264);
        assert_eq!(hardware_codecs(&[Vendor::Intel, Vendor::Amd], Amf::Av1), [h264, vec![VideoCodec::Av1]].concat());
    }
}
