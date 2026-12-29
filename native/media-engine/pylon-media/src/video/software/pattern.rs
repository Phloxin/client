// The test pattern as pictures in memory, as a capture without a GPU hands them over: for a share
// encoded on the CPU, on any system.

use std::time::{Duration, Instant};

use super::{
    encoder::SoftwareEncoder,
    picture::{MemoryFrame, PackedFormat, PicturePool},
};
use crate::{
    Error, VideoCodec,
    source::{Source, SourceControl, wait_until},
    video::{
        EncoderConfig, FrameProducer, Produced, VideoPipeline,
        pattern::{PatternDrawing, PatternKind, Redraw, check_pattern},
    },
};

/// The test pattern in memory: a screen-like picture (or the stress one), a frame counter and a
/// clock, and a full change of the picture every 10 seconds. `still`: the first frame, unchanged but
/// for the flash, when it is on.
pub struct MemoryPattern {
    width: u32,
    height: u32,
    fps: u32,
    still: bool,
    drawing: PatternDrawing,
    /// The picture as last drawn, BGRx: a still pattern changes only a part of it.
    picture: Vec<u8>,
    pool: PicturePool,
    /// The frame clock: frame `n` is captured at `frame_time(start, first + n, fps)`.
    start: Option<(Instant, u64)>,
    frame: u64,
    /// The flash as the picture shows it.
    shown: Option<bool>,
}

impl MemoryPattern {
    pub fn new(width: u32, height: u32, fps: u32, still: bool, kind: PatternKind) -> Result<Self, Error> {
        check_pattern(width, height, fps)?;
        let (columns, lines) = (width as usize, height as usize);
        Ok(MemoryPattern {
            width,
            height,
            fps,
            still,
            drawing: PatternDrawing::new(columns, lines, fps, kind),
            picture: vec![0; columns * 4 * lines],
            pool: PicturePool::new(),
            start: None,
            frame: 0,
            shown: None,
        })
    }

    /// Flashes a square at the bottom right for the frames captured in the first 50 ms of each
    /// whole second after `epoch`, black otherwise (pattern.rs, `flash_square`).
    pub fn flash_from(&mut self, epoch: Instant) {
        self.drawing.flash_from(epoch);
    }

    /// The next frame, captured at `at`.
    fn draw(&mut self, at: Instant) -> Result<MemoryFrame, Error> {
        let stride = self.width as usize * 4;
        match self.drawing.redraw(self.still, self.frame, at, self.shown) {
            Redraw::All => self.drawing.draw(self.frame, at, &mut self.picture, stride),
            Redraw::Flash => self.drawing.draw_flash(at, &mut self.picture, stride),
            Redraw::Nothing => {}
        }
        self.shown = self.drawing.flash_lit(at);
        self.frame += 1;
        let mut frame = MemoryFrame::new(&self.pool, self.width, self.height, PackedFormat::Bgrx, stride, at)?;
        frame.bytes_mut().copy_from_slice(&self.picture);
        Ok(frame)
    }
}

impl FrameProducer for MemoryPattern {
    type Frame = MemoryFrame;
    // On its own clock: it waits for its next frame whatever `until` says.
    fn next_frame(&mut self, control: &SourceControl, _until: Instant) -> Result<Produced<MemoryFrame>, Error> {
        let now = Instant::now();
        let (start, first) = *self.start.get_or_insert_with(|| self.drawing.frame_clock(now));
        let (frame, at) = self.drawing.advance_slot(start, first, self.frame, now);
        self.frame = frame;
        if !wait_until(at, control) {
            return Ok(Produced::End);
        }
        self.draw(at).map(Produced::Frame)
    }

    fn interval(&self) -> Duration {
        Duration::from_nanos(1_000_000_000 / u64::from(self.fps))
    }

    // A still pattern hands over its first picture again and again, unless it flashes.
    fn repeats_last(&self) -> bool {
        self.still && self.frame > 1 && !self.drawing.flashing()
    }
}

/// The test pattern as a share encoded in software in `codec`, with the flash from `flash`'s epoch
/// on when it is given.
#[allow(clippy::too_many_arguments)]
pub fn pattern_source(
    width: u32,
    height: u32,
    fps: u32,
    still: bool,
    kind: PatternKind,
    max_bitrate: u64,
    codec: VideoCodec,
    flash: Option<Instant>,
) -> Result<Box<dyn Source>, Error> {
    let mut producer = MemoryPattern::new(width, height, fps, still, kind)?;
    if let Some(epoch) = flash {
        producer.flash_from(epoch);
    }
    let encoder = SoftwareEncoder::new(EncoderConfig { width, height, fps, start_bitrate: max_bitrate, filler: false }, codec)?;
    Ok(Box::new(VideoPipeline::new(producer, encoder)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_pattern_hands_over_the_same_picture_and_a_moving_one_another_each_time() {
        for still in [true, false] {
            let mut pattern = MemoryPattern::new(320, 180, 240, still, PatternKind::Screen).unwrap();
            let control = SourceControl::default();
            let mut frames = Vec::new();
            for _ in 0..3 {
                let Produced::Frame(frame) = pattern.next_frame(&control, Instant::now()).unwrap() else { panic!("no frame") };
                assert_eq!((frame.width, frame.height, frame.format, frame.stride), (320, 180, PackedFormat::Bgrx, 1280));
                frames.push(frame);
            }
            assert_eq!(frames[0].bytes() == frames[1].bytes(), still);
            assert_eq!(pattern.repeats_last(), still);
            // On the clock of its rate, whatever a drawing took.
            assert!(frames.windows(2).all(|w| w[1].capture_time - w[0].capture_time >= Duration::from_micros(4_166)));
            control.stop();
            assert!(matches!(pattern.next_frame(&control, Instant::now()).unwrap(), Produced::End));
        }
        assert!(MemoryPattern::new(321, 180, 30, false, PatternKind::Screen).is_err());
    }

    #[test]
    fn a_still_pattern_that_flashes_changes_only_with_the_flash() {
        let mut pattern = MemoryPattern::new(320, 180, 30, true, PatternKind::Screen).unwrap();
        let epoch = Instant::now();
        pattern.flash_from(epoch);
        let mut at = |ms| pattern.draw(epoch + Duration::from_millis(ms)).unwrap().bytes().to_vec();
        let (lit, still_lit, dark, lit_again) = (at(0), at(20), at(100), at(1_000));
        assert!(lit == still_lit && lit != dark && lit == lit_again);
        assert!(!pattern.repeats_last());
    }

    /// The whole way of a share encoded on the CPU: drawn in memory, converted, encoded, sealed, sent
    /// to a stand-in for the node on loopback, put together there, opened and decoded.
    #[cfg(feature = "decode")]
    #[test]
    fn a_pattern_encoded_in_software_comes_out_of_the_far_end_of_an_engine_and_decodes() {
        use super::super::encoder::tests::decoded;
        use crate::{
            Event,
            engine::tests::{Session, params, router_with_high, stream_e2ee},
            video,
        };

        const FRAMES: usize = 20;
        let mut high = params();
        high.router_rtp_capabilities = router_with_high();
        high.video.codec = VideoCodec::H264High;
        high.e2ee = Some(stream_e2ee());
        let mut session = Session::open(high, &[102]);
        session.engine.start(pattern_source(640, 360, 30, false, PatternKind::Screen, 3_000_000, VideoCodec::H264High, None).unwrap()).unwrap();

        // The packets of the first frames in their order, until none is missing between them (a lost
        // one is sent again).
        let mut packets = vec![session.next()];
        let before = packets[0].seq.wrapping_sub(1_000);
        let deadline = Instant::now() + Duration::from_secs(10);
        while packets.iter().filter(|packet| packet.marker).count() < FRAMES || packets.windows(2).any(|w| w[1].seq != w[0].seq.wrapping_add(1)) {
            assert!(Instant::now() < deadline, "{} packets in 10 s, and not {FRAMES} whole frames", packets.len());
            packets.push(session.next());
            packets.sort_by_key(|packet| packet.seq.wrapping_sub(before));
        }

        let e2ee = stream_e2ee();
        let mut decryptor = pylon_e2ee::Decryptor::new(1024);
        decryptor.set_key(pylon_e2ee::Format::from_id(e2ee.format).unwrap(), e2ee.epoch, &e2ee.key);
        let source = pylon_e2ee::Source::new(e2ee.source.tag, e2ee.source.stream_key.as_deref()).unwrap();
        let mut opened = Vec::new();
        for frame in packets.split_inclusive(|packet| packet.marker).filter(|frame| frame.last().is_some_and(|packet| packet.marker)) {
            assert!(frame.iter().all(|packet| packet.timestamp == frame[0].timestamp));
            let sealed = access_unit(frame.iter().map(|packet| &packet.payload[..]));
            let data = decryptor.decrypt(pylon_e2ee::Codec::H264, &source, &sealed).unwrap();
            opened.push(video::Packet { data, key: false });
        }
        let pictures = decoded(&opened);
        assert_eq!(pictures.len(), opened.len());
        assert!(pictures.len() >= FRAMES);
        // The first three colour bars, grey, yellow and cyan at 75 %: Y, U and V in BT.709 limited range.
        for picture in &pictures {
            assert_eq!(picture.size, (640, 360));
            for (x, wanted) in [(45, [180, 128, 128]), (137, [168, 44, 136]), (228, [145, 147, 44])] {
                let (line, column) = (150, x);
                let at = [picture.planes[0][line * 640 + column], picture.planes[1][line / 2 * 320 + column / 2], picture.planes[2][line / 2 * 320 + column / 2]];
                assert!(at.iter().zip(wanted).all(|(&is, wanted)| is.abs_diff(wanted) <= 4), "{at:?}, not {wanted:?}");
            }
        }
        // And the statistics say what made them: the first after a second.
        let deadline = Instant::now() + Duration::from_secs(5);
        let stats = loop {
            match session.events.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("statistics") {
                Event::Stats(stats) if stats.encoded_width.is_some() => break stats,
                Event::Closed(reason) => panic!("closed: {reason:?}"),
                _ => {}
            }
        };
        assert_eq!((stats.encoder, stats.hardware, stats.layers), (Some("libopenh264"), Some(false), Some(1)));
        session.close();
    }

    /// The access unit in a frame's RTP payloads: single units, aggregated ones and fragments.
    #[cfg(feature = "decode")]
    fn access_unit<'a>(payloads: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
        const START: [u8; 4] = [0, 0, 0, 1];
        let mut data = Vec::new();
        for payload in payloads {
            match payload[0] & 0x1f {
                24 => {
                    let mut rest = &payload[1..];
                    while let [high, low, units @ ..] = rest {
                        let (unit, after) = units.split_at(usize::from(u16::from_be_bytes([*high, *low])));
                        data.extend_from_slice(&START);
                        data.extend_from_slice(unit);
                        rest = after;
                    }
                }
                28 => {
                    if payload[1] & 0x80 != 0 {
                        data.extend_from_slice(&START);
                        data.push(payload[0] & 0xe0 | payload[1] & 0x1f);
                    }
                    data.extend_from_slice(&payload[2..]);
                }
                _ => {
                    data.extend_from_slice(&START);
                    data.extend_from_slice(payload);
                }
            }
        }
        data
    }
}
