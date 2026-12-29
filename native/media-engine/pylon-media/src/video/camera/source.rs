// The source of a camera's share of the call: each picture encoded once for each layer, on the CPU.
//
// The small layer is a quarter of the picture each way, the large one the picture itself. A
// receiver changes between the two at a key frame, so both make theirs of the same picture.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::{I420Frame, OpenCamera, Pictures};
use crate::{
    EncodedFrame, Error, FrameSink, PushError, Source, SourceControl, VideoCodec,
    source::check_fps,
    video::{
        EncodeCost, EncoderConfig, FrameEncoder, FrameIntervals, KeyFrames, OutputMeter, Produced, SENT_STEP, backlogged,
        software::{
            SoftwareEncoder,
            picture::I420,
            scale::{Shrinker, quarter_size},
        },
    },
};

/// The layers as `EncodedFrame::layer` numbers them.
const SMALL: usize = 0;
const LARGE: usize = 1;
/// What each layer's encoder is opened at, before its first picture sets the rate.
const START_BPS: [u64; 2] = [300_000, 800_000];

/// One layer's encoder.
struct Layer {
    encoder: SoftwareEncoder,
    meter: OutputMeter,
    /// It encoded the picture before: a receiver can go on from there without a key frame.
    running: bool,
}

impl Layer {
    fn new(layer: usize, fps: u32) -> Result<Layer, Error> {
        // The size is that of the first picture handed over; this one is only the share's bound.
        let config = EncoderConfig { width: 4096, height: 2304, fps, start_bitrate: START_BPS[layer], filler: false };
        Ok(Layer { encoder: SoftwareEncoder::new(config, VideoCodec::H264)?, meter: OutputMeter::default(), running: false })
    }
}

/// Sends an open camera as two layers, those of them `SourceControl::layer_bitrates` gives a rate.
///
/// It holds the camera with everybody else who does (`OpenCamera`), and ends when that is closed or
/// goes.
pub struct CameraSource {
    pictures: Pictures,
    fps: u32,
    layers: [Layer; 2],
    /// The size of the pictures the encoders were made for.
    size: Option<(u32, u32)>,
    shrinker: Shrinker,
    keys: KeyFrames,
    intervals: FrameIntervals,
    sent_last: Option<Instant>,
}

/// Quarter-resolution simulcast layer size, clamped to libopenh264's 16x16 minimum.
fn small_size(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = quarter_size(width, height);
    (w.max(16), h.max(16))
}

impl CameraSource {
    /// Over `camera`, which gives `fps` pictures a second (`CameraEvent::Ready`). An error when the
    /// encoder is not there.
    pub fn new(camera: &OpenCamera, fps: u32) -> Result<CameraSource, Error> {
        check_fps(fps)?;
        Ok(CameraSource {
            layers: [Layer::new(SMALL, fps)?, Layer::new(LARGE, fps)?],
            pictures: camera.pictures(),
            fps,
            size: None,
            shrinker: Shrinker::new(),
            keys: KeyFrames::default(),
            intervals: FrameIntervals::default(),
            sent_last: None,
        })
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(1) / self.fps
    }

    /// One picture, if one comes within the time between two. `Ok(false)` once the source should end.
    fn step(&mut self, sink: &FrameSink, control: &SourceControl) -> Result<bool, Error> {
        let (active, skipped_backlog) = self.active_layers(control);
        if active.iter().all(Option::is_none) {
            if skipped_backlog {
                control.update_report(|r| r.frames_skipped_backlog += 1);
            }
            // Wait without pulling or decoding frames when paused or completely backlogged.
            return Ok(!self.pictures.wait_ended(self.interval())?);
        }
        let picture = match self.pictures.next(Instant::now() + self.interval())? {
            Produced::Frame(picture) => picture,
            Produced::Idle => return Ok(true),
            Produced::End => return Ok(false),
        };
        if skipped_backlog {
            control.update_report(|r| r.frames_skipped_backlog += 1);
        }
        if control.take_key_frame_wanted() {
            self.keys.request();
        }
        self.encode(sink, control, picture, active)
    }

    /// Computes active layer bitrates before fetching a frame so paused/backlogged sources skip
    /// MJPEG decode and YUV conversion as well as encoding.
    fn active_layers(&mut self, control: &SourceControl) -> ([Option<u64>; 2], bool) {
        let rates = control.layer_bitrates();
        let target = control.target_bitrate();
        let total_backlogged = backlogged(control.queued_bytes(), target);
        let mut active = [None; 2];
        let mut skipped_backlog = false;
        for (n, rate) in rates.into_iter().enumerate() {
            let Some(rate) = rate.filter(|&bps| bps > 0) else {
                self.layers[n].running = false;
                continue;
            };
            let layer_backlogged = backlogged(control.layer_queued_bytes(n), rate)
                || (n == LARGE && total_backlogged);
            if layer_backlogged {
                skipped_backlog = true;
                continue;
            }
            active[n] = Some(rate);
        }
        (active, skipped_backlog)
    }

    /// Encodes `picture` for each layer that has a rate and is not backlogged, and hands the
    /// frames on. Layer 0 is isolated from layer 1's send-queue backlog so congestion on the large
    /// layer never stalls the small layer.
    fn encode(&mut self, sink: &FrameSink, control: &SourceControl, picture: Arc<I420Frame>, active: [Option<u64>; 2]) -> Result<bool, Error> {
        let size = (picture.picture.width(), picture.picture.height());
        if self.size.is_some_and(|before| before != size) {
            tracing::info!(from = ?self.size, to = ?size, "the camera's pictures have another size");
            self.layers = [Layer::new(SMALL, self.fps)?, Layer::new(LARGE, self.fps)?];
        }
        self.size = Some(size);

        let began = Instant::now();
        // A layer that starts or comes back has nothing to go on from, and does not wait for the
        // time between two key frames.
        let starts = self.layers.iter().zip(active).any(|(layer, rate)| rate.is_some() && !layer.running);
        let (key, forced) = if starts {
            let asked = self.keys.pending();
            self.keys.made(began);
            (true, asked)
        } else {
            self.keys.decide(began)
        };
        if key {
            // A layer that sat out this key frame due to backlog must emit a key frame when it returns.
            for (layer, _) in self.layers.iter_mut().zip(active).filter(|(_, rate)| rate.is_none()) {
                layer.running = false;
            }
        }
        // Capture times never go back; both layers have the same one.
        let capture_time = self.sent_last.map_or(picture.capture_time, |last| picture.capture_time.max(last + SENT_STEP));

        let small = small_size(size.0, size.1);
        let mut whole = Some(picture);
        let (mut asked, mut full, mut pushed) = (0, false, false);
        for (n, rate) in active.into_iter().enumerate() {
            let layer = &mut self.layers[n];
            let Some(rate) = rate else {
                continue;
            };
            if !layer.running {
                layer.meter = OutputMeter::default();
            }
            let input = if n == SMALL {
                let mut picture = layer.encoder.picture(small)?;
                if let Some(whole) = &whole {
                    self.shrinker.shrink(&whole.picture, &mut picture)?;
                }
                picture
            } else {
                // The last use of it: its bytes themselves, unless another source reads them too.
                let Some(whole) = whole.take() else { break };
                match Arc::try_unwrap(whole) {
                    Ok(own) => own.picture,
                    Err(shared) => copied(&shared.picture, layer.encoder.picture(size)?),
                }
            };
            let bitrate = layer.meter.bitrate_for(Instant::now(), rate);
            let packet = layer.encoder.encode_planar(input, EncodeCost::default(), bitrate, 1, key)?;
            if packet.key != key {
                tracing::warn!(layer = n, asked = key, made = packet.key, "a layer's key frame out of step");
            }
            layer.running = true;
            layer.meter.record(Instant::now(), packet.data.len() as u64, bitrate);
            asked += bitrate;
            match sink.push(EncodedFrame { data: packet.data, key: packet.key, capture_time, stream: 0, layer: n as u8 }) {
                Ok(()) => pushed = true,
                Err(PushError::Full) => full = true,
                Err(PushError::Closed) => return Ok(false),
            }
        }
        if full {
            // The encoder refers to the dropped frame from now on, a key frame repairs it.
            self.keys.request();
        }
        self.report(control, active, size, asked, forced, began.elapsed());
        if pushed {
            self.sent_last = Some(capture_time);
            if let Some((ms, long)) = self.intervals.sent(capture_time, self.interval(), 1) {
                control.update_report(|r| {
                    r.frame_interval_ms.push(ms);
                    r.frame_gaps_long += u64::from(long);
                });
            }
        }
        Ok(true)
    }

    /// Reports a picture encoded at `rates`, together at `asked` bits per second, in `took`.
    fn report(&self, control: &SourceControl, rates: [Option<u64>; 2], size: (u32, u32), asked: u64, forced: bool, took: Duration) {
        let layers = rates.iter().flatten().count();
        if layers == 0 {
            return;
        }
        let now = Instant::now();
        let running = self.layers.iter().filter(|layer| layer.running);
        let output = running.filter_map(|layer| layer.meter.output_bps(now)).reduce(|a, b| a + b);
        let info = self.layers[SMALL].encoder.info();
        control.update_report(|r| {
            r.encoder_bitrate_bps = Some(asked);
            r.encoder_output_bps = output;
            r.frame_rate_divisor = Some(1);
            r.encoded_size = Some(if rates[LARGE].is_some() { size } else { small_size(size.0, size.1) });
            r.key_frames_forced += u64::from(forced);
            r.encode_ms.push(took.as_secs_f64() * 1000.0);
            r.encoder = info.map(|info| info.name);
            r.hardware = info.map(|info| info.hardware);
            r.layers = Some(layers as u8);
        });
    }
}

/// `from` in `to`, a picture of the same size.
fn copied(from: &I420, mut to: I420) -> I420 {
    for (from, mut to) in from.planes().into_iter().zip(to.planes_mut()) {
        (0..to.height).for_each(|y| to.line(y).copy_from_slice(from.line(y)));
    }
    to
}

impl Source for CameraSource {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        while !control.stopped() {
            match self.step(&sink, control) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::error!(%error, "the camera's source stopped");
                    control.fail(error.to_string());
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use super::{
        super::tests::{Fed, Feeder, grey, soon},
        *,
    };
    use crate::{
        h264::{nal_type, nal_units},
        source::{LayerSplit, SourceReport, frame_channel},
        video::{KEY_FRAME_SPACING, software::picture::PicturePool},
    };

    const BOTH: LayerSplit = LayerSplit::Both { small: 300_000, large: Some(2_500_000) };
    const SHED: LayerSplit = LayerSplit::Both { small: 300_000, large: None };

    /// A source over a device the test feeds, stepped by the test itself.
    struct Bench {
        feeder: Feeder,
        source: CameraSource,
        control: SourceControl,
        sink: FrameSink,
        frames: Receiver<EncodedFrame>,
        given: u8,
    }

    /// The frames of one picture: each one's layer, and whether it is a key frame.
    type Made = Vec<(u8, bool)>;

    impl Bench {
        fn new(split: LayerSplit, capacity: usize) -> Bench {
            let (feeder, camera) = Fed::open();
            let control = SourceControl::default();
            control.set_target_bitrate(2_800_000);
            control.set_layer_split(split);
            let (sink, frames, _) = frame_channel(capacity);
            Bench { feeder, source: CameraSource::new(&camera, 30).unwrap(), control, sink, frames, given: 0 }
        }

        /// Hands over a picture of `size` and lets the source take it.
        fn step(&mut self, size: (u32, u32)) {
            self.given += 1;
            self.feeder.give(grey(size, 40 + self.given));
            assert!(self.source.step(&self.sink, &self.control).unwrap());
        }

        /// What came out since. The frame types are read from the streams.
        fn made(&self) -> Made {
            let frames: Vec<EncodedFrame> = self.frames.try_iter().collect();
            frames
                .iter()
                .map(|frame| {
                    let key = nal_units(&frame.data).iter().any(|nal| nal_type(nal) == 5);
                    assert_eq!(frame.key, key);
                    assert_eq!((frame.stream, frame.capture_time), (0, frames[0].capture_time));
                    (frame.layer, key)
                })
                .collect()
        }

        fn one(&mut self) -> Made {
            self.step((640, 360));
            self.made()
        }

        /// The last key frame was made only now.
        fn just_made(&mut self) {
            self.source.keys.last = Some(Instant::now());
        }

        /// The time between two key frames is over.
        fn spaced(&mut self) {
            self.source.keys.last = Some(Instant::now() - KEY_FRAME_SPACING);
        }

        fn report(&self) -> SourceReport {
            self.control.take_report()
        }
    }

    const KEYS: [(u8, bool); 2] = [(0, true), (1, true)];
    const DELTAS: [(u8, bool); 2] = [(0, false), (1, false)];

    #[test]
    fn a_key_frame_asked_for_is_made_of_both_layers_from_the_same_picture() {
        let mut bench = Bench::new(BOTH, 8);
        assert_eq!(bench.one(), KEYS);
        assert_eq!(bench.one(), DELTAS);
        bench.control.want_key_frame();
        // Not sooner after the last than two key frames are apart, and then of both.
        bench.just_made();
        assert_eq!(bench.one(), DELTAS);
        bench.spaced();
        assert_eq!(bench.one(), KEYS);
        bench.spaced();
        assert_eq!(bench.one(), DELTAS);
        let report = bench.report();
        assert_eq!((report.key_frames_forced, report.encode_ms.len(), report.frame_interval_ms.len()), (1, 5, 4));
        assert_eq!((report.encoder, report.hardware, report.layers), (Some("libopenh264"), Some(false), Some(2)));
        assert_eq!((report.encoder_bitrate_bps, report.encoded_size), (Some(2_800_000), Some((640, 360))));
    }

    #[test]
    fn a_shed_layer_is_not_encoded_and_comes_back_with_a_key_frame_of_both_at_once() {
        let mut bench = Bench::new(BOTH, 8);
        assert_eq!(bench.one(), KEYS);
        bench.control.set_layer_split(SHED);
        assert_eq!(bench.one(), [(0, false)]);
        let report = bench.report();
        assert_eq!((report.layers, report.encoded_size, report.encoder_bitrate_bps), (Some(1), Some((160, 90)), Some(300_000)));
        // Shed, the small layer's key frames are its own.
        bench.control.want_key_frame();
        bench.spaced();
        assert_eq!(bench.one(), [(0, true)]);
        bench.control.set_layer_split(BOTH);
        assert_eq!(bench.one(), KEYS);
        assert_eq!(bench.one(), DELTAS);
        assert_eq!((bench.report().layers, bench.report().encoded_size), (Some(2), Some((640, 360))));
    }

    #[test]
    fn a_camera_opened_with_its_large_layer_shed_starts_with_the_small_one() {
        let mut bench = Bench::new(SHED, 8);
        assert_eq!(bench.one(), [(0, true)]);
        assert_eq!(bench.one(), [(0, false)]);
        bench.control.set_layer_split(BOTH);
        assert_eq!(bench.one(), KEYS);
    }

    #[test]
    fn the_large_layer_alone_is_encoded_as_layer_1() {
        let mut bench = Bench::new(LayerSplit::LargeAlone, 8);
        assert_eq!(bench.one(), [(1, true)]);
        assert_eq!(bench.one(), [(1, false)]);
        let report = bench.report();
        assert_eq!((report.layers, report.encoded_size), (Some(1), Some((640, 360))));
        // A camera too small for a small layer of its own, sent so.
        let mut bench = Bench::new(LayerSplit::LargeAlone, 8);
        bench.step((32, 24));
        assert_eq!(bench.made(), [(1, true)]);
    }

    #[test]
    fn a_camera_smaller_than_64x64_clamps_its_small_layer_to_16x16() {
        let mut bench = Bench::new(SHED, 8);
        bench.step((32, 24));
        assert_eq!(bench.made(), [(0, true)]);
        assert_eq!(bench.report().encoded_size, Some((16, 16)));
    }

    #[test]
    fn a_paused_camera_source_does_not_fetch_or_decode_frames() {
        let mut bench = Bench::new(BOTH, 8);
        bench.control.set_target_bitrate(0);
        let before = bench.feeder.asked.load(std::sync::atomic::Ordering::SeqCst);
        bench.feeder.give(grey((640, 360), 80));
        assert!(bench.source.step(&bench.sink, &bench.control).unwrap());
        let after = bench.feeder.asked.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(after, before, "paused source must not pull from the camera device");
        assert_eq!(bench.made(), []);
    }

    #[test]
    fn a_frame_the_queue_has_no_room_for_asks_for_a_key_frame_of_both() {
        // Room for the first pair and the small frame of the second.
        let mut bench = Bench::new(BOTH, 3);
        bench.step((640, 360));
        bench.step((640, 360));
        assert_eq!(bench.frames.try_iter().map(|frame| frame.layer).collect::<Vec<_>>(), [0, 1, 0]);
        bench.just_made();
        assert_eq!(bench.one(), DELTAS);
        bench.spaced();
        assert_eq!(bench.one(), KEYS);
    }

    #[test]
    fn a_deep_send_queue_skips_the_picture_for_both_layers() {
        let mut bench = Bench::new(BOTH, 8);
        assert_eq!(bench.one(), KEYS);
        bench.control.set_queued_bytes(1_000_000);
        bench.control.want_key_frame();
        bench.spaced();
        assert_eq!(bench.one(), []);
        assert_eq!(bench.report().frames_skipped_backlog, 1);
        bench.control.set_queued_bytes(0);
        assert_eq!(bench.one(), KEYS);
    }

    #[test]
    fn large_layer_backlog_skips_only_large_layer_and_keeps_small_layer_flowing() {
        let mut bench = Bench::new(BOTH, 8);
        assert_eq!(bench.one(), KEYS);
        // Layer 1 has 1 MB queued while layer 0's queue is empty: layer 0 keeps encoding.
        bench.control.set_layer_queued_bytes([0, 1_000_000]);
        assert_eq!(bench.one(), [(0, false)]);
        assert_eq!(bench.report().frames_skipped_backlog, 1);
        // Once layer 1 drains, both layers encode without forcing an unnecessary key frame
        // because layer 1 kept its encoder state intact across the skipped picture.
        bench.control.set_layer_queued_bytes([0, 0]);
        assert_eq!(bench.one(), DELTAS);
    }

    #[test]
    fn layer_that_sat_out_requested_key_frame_emits_one_on_return() {
        let mut bench = Bench::new(BOTH, 8);
        assert_eq!(bench.one(), KEYS);
        // The large layer is backlogged while a key frame is requested; only the small layer encodes it.
        bench.control.set_layer_queued_bytes([0, 1_000_000]);
        bench.control.want_key_frame();
        bench.spaced();
        assert_eq!(bench.one(), [(0, true)]);
        bench.control.set_layer_queued_bytes([0, 0]);
        let mut large = Vec::new();
        for _ in 0..90 {
            bench.spaced();
            large.extend(bench.one().into_iter().filter(|(layer, _)| *layer == 1).map(|(_, key)| key));
        }
        assert!(large.contains(&true), "no key frame on the large layer in {} pictures after draining backlog", large.len());
    }

    /// A dropped large frame triggers a key frame request; if the large layer is backlogged when
    /// that request is served by the small layer, the large layer must still emit a key frame once
    /// its backlog clears.
    #[test]
    fn dropped_large_frame_is_repaired_after_layer_drains_backlog() {
        // Room for the first pair and the small frame of the second.
        let mut bench = Bench::new(BOTH, 3);
        let pool = PicturePool::new();
        let step = |bench: &mut Bench, seed: u32| {
            bench.feeder.give(noise(&pool, seed));
            assert!(bench.source.step(&bench.sink, &bench.control).unwrap());
        };
        step(&mut bench, 1);
        step(&mut bench, 1);
        let mut large: Vec<EncodedFrame> = bench.frames.try_iter().filter(|f| f.layer == 1).collect();
        assert_eq!(large.len(), 1, "the second large frame was dropped");
        bench.control.set_layer_queued_bytes([0, 1_000_000]);
        bench.spaced();
        step(&mut bench, 2);
        bench.control.set_layer_queued_bytes([0, 0]);
        for _ in 0..30 {
            bench.spaced();
            let _ = bench.frames.try_iter().count();
            step(&mut bench, 2);
            large.extend(bench.frames.try_iter().filter(|f| f.layer == 1));
        }
        assert!(large[1..].iter().any(|f| f.key), "no key frame repaired the dropped large frame after backlog drained");
    }

    #[test]
    fn pictures_of_another_size_start_both_layers_again_in_it() {
        let mut bench = Bench::new(BOTH, 8);
        assert_eq!(bench.one(), KEYS);
        bench.step((854, 480));
        assert_eq!(bench.made(), KEYS);
        assert_eq!(bench.report().encoded_size, Some((854, 480)));
        bench.control.set_layer_split(SHED);
        bench.step((854, 480));
        assert_eq!(bench.report().encoded_size, Some((212, 120)));
    }

    /// Coarse noise, which the small layer has too, with fine noise on it. The picture before does
    /// not predict either: the rate is what limits the frames.
    fn noise(pool: &PicturePool, seed: u32) -> I420Frame {
        let mut frame = I420Frame { picture: I420::new(pool, 640, 360).unwrap(), capture_time: Instant::now() };
        let hash = |n: usize| (n as u32 ^ seed.wrapping_mul(0x9e37_79b1)).wrapping_mul(0x85eb_ca77).rotate_left(15).wrapping_mul(0xc2b2_ae3d) >> 24;
        let [mut luma, u, v] = frame.picture.planes_mut();
        for y in 0..luma.height {
            for (x, sample) in luma.line(y).iter_mut().enumerate() {
                *sample = (64 + hash(y / 4 * 160 + x / 4) / 4 + hash(1 << 20 | (y * 640 + x)) / 4) as u8;
            }
        }
        for mut plane in [u, v] {
            (0..plane.height).for_each(|y| plane.line(y).fill(128));
        }
        frame
    }

    #[test]
    fn each_layer_is_encoded_at_its_own_rate() {
        let mut bench = Bench::new(BOTH, 8);
        let pool = PicturePool::new();
        let mut seed = 0;
        for [small, large] in [[150_000, 3_000_000], [300_000, 2_000_000]] {
            bench.control.set_target_bitrate(small + large);
            bench.control.set_layer_split(LayerSplit::Both { small, large: Some(large) });
            let mut bytes = [0; 2];
            // The third second: the encoder makes up for a large key frame first.
            for n in 0..90 {
                seed += 1;
                // The pictures come much faster than 30 a second, which the meters would take for too
                // high an output.
                bench.source.layers.iter_mut().for_each(|layer| layer.meter = OutputMeter::default());
                bench.feeder.give(noise(&pool, seed));
                assert!(bench.source.step(&bench.sink, &bench.control).unwrap());
                for frame in bench.frames.try_iter().filter(|_| n >= 60) {
                    bytes[usize::from(frame.layer)] += frame.data.len() as u64;
                }
            }
            for (bytes, wanted) in bytes.into_iter().zip([small, large]) {
                let rate = bytes as f64 * 8.0;
                assert!((rate / wanted as f64 - 1.0).abs() < 0.2, "{rate} bits in a second, not {wanted}");
            }
        }
    }

    /// Runs `source` on a thread as the engine does, until it returns: what it said of a failure.
    fn run(mut source: CameraSource, control: Arc<SourceControl>, sink: FrameSink) -> std::thread::JoinHandle<Option<String>> {
        std::thread::spawn(move || {
            source.run(sink, &control);
            drop(source);
            control.failure()
        })
    }

    /// What `run` said, once the source has ended.
    fn ended(thread: std::thread::JoinHandle<Option<String>>) -> Option<String> {
        let deadline = soon();
        while !thread.is_finished() {
            assert!(Instant::now() < deadline, "the source goes on");
            std::thread::sleep(Duration::from_millis(1));
        }
        thread.join().unwrap()
    }

    fn running() -> Arc<SourceControl> {
        let control = Arc::new(SourceControl::default());
        control.set_target_bitrate(2_800_000);
        control.set_layer_split(BOTH);
        control
    }

    #[test]
    fn a_camera_closed_or_gone_ends_its_source_without_a_failure_and_one_that_failed_with_its_reason() {
        for (how, failure) in [("closed", None), ("gone", None), ("failed", Some("the device failed"))] {
            let (feeder, camera) = Fed::open();
            let (sink, frames, _) = frame_channel(8);
            let thread = run(CameraSource::new(&camera, 30).unwrap(), running(), sink);
            feeder.give(grey((640, 360), 90));
            assert!(frames.recv_timeout(Duration::from_secs(5)).unwrap().key);
            match how {
                "closed" => {
                    camera.close();
                    assert!(!feeder.is_open());
                }
                "gone" => feeder.pictures.send(Ok(Produced::End)).unwrap(),
                _ => feeder.pictures.send(Err(Error::Media("the device failed".into()))).unwrap(),
            }
            assert_eq!(ended(thread).as_deref(), failure, "{how}");
            assert!(!feeder.is_open(), "{how}");
        }
    }

    #[test]
    fn a_source_stopped_leaves_the_camera_open_for_the_next_and_the_last_one_closes_it() {
        let (feeder, camera) = Fed::open();
        let (first_sink, first_frames, _) = frame_channel(8);
        let first_control = running();
        let first = run(CameraSource::new(&camera, 30).unwrap(), first_control.clone(), first_sink);
        let key = |frames: &Receiver<EncodedFrame>| frames.recv_timeout(Duration::from_secs(5)).unwrap().key;
        feeder.give(grey((640, 360), 90));
        assert_eq!((key(&first_frames), key(&first_frames)), (true, true));

        // Another engine's source beside the one of an engine that is closing: both get the picture.
        let (sink, frames, _) = frame_channel(8);
        let control = running();
        let second = run(CameraSource::new(&camera, 30).unwrap(), control.clone(), sink);
        feeder.give(grey((640, 360), 91));
        assert_eq!((key(&first_frames), key(&first_frames)), (false, false));
        assert_eq!((key(&frames), key(&frames)), (true, true));

        first_control.stop();
        assert_eq!(ended(first), None);
        feeder.give(grey((640, 360), 92));
        assert_eq!((key(&frames), key(&frames)), (false, false));
        drop(camera);
        assert!(feeder.is_open());
        control.stop();
        assert_eq!(ended(second), None);
        assert!(!feeder.is_open());
    }

    /// A picture's size, and its planes without padding.
    #[cfg(feature = "decode")]
    type Decoded = ((u32, u32), [Vec<u8>; 3]);

    /// What FFmpeg's H264 decoder makes of `frames`: picture.
    #[cfg(feature = "decode")]
    fn decoded(frames: &[EncodedFrame]) -> Vec<Decoded> {
        use crate::video::ffi::{self, Codec, Frame, check};
        use ffmpeg_sys_next as ff;

        let codec = Codec::open_decoder(c"h264").unwrap();
        let (packet, frame) = (ffi::Packet::alloc().unwrap(), Frame::alloc().unwrap());
        let mut pictures = Vec::new();
        for data in frames.iter().map(|frame| Some(&frame.data)).chain([None]) {
            // SAFETY: the packet has room for the data copied into it and is released once sent;
            // without data the decoder is flushed. A picture's lines are read before the next one.
            unsafe {
                if let Some(data) = data {
                    check(ff::av_new_packet(packet.0, data.len() as i32), "packet").unwrap();
                    std::ptr::copy_nonoverlapping(data.as_ptr(), (*packet.0).data, data.len());
                }
                check(ff::avcodec_send_packet(codec.0, if data.is_some() { packet.0 } else { std::ptr::null() }), "send").unwrap();
                ff::av_packet_unref(packet.0);
                while ff::avcodec_receive_frame(codec.0, frame.0) >= 0 {
                    let f = &*frame.0;
                    let plane = |n: usize, width: usize, height: usize| {
                        (0..height).flat_map(|y| std::slice::from_raw_parts(f.data[n].add(y * f.linesize[n] as usize), width)).copied().collect()
                    };
                    let (width, height) = (f.width as usize, f.height as usize);
                    let planes = [plane(0, width, height), plane(1, width / 2, height / 2), plane(2, width / 2, height / 2)];
                    pictures.push(((width as u32, height as u32), planes));
                }
            }
        }
        pictures
    }

    #[cfg(feature = "decode")]
    #[test]
    fn a_synthetic_cameras_layers_decode_to_its_picture_and_a_quarter_of_it_in_the_same_colours() {
        use super::super::SyntheticCamera;

        let camera = OpenCamera::new(Box::new(SyntheticCamera::new(1280, 720, 30).unwrap()));
        let (sink, frames, _) = frame_channel(64);
        let control = running();
        let thread = run(CameraSource::new(&camera, 30).unwrap(), control.clone(), sink);
        let mut layers = [Vec::new(), Vec::new()];
        let deadline = soon();
        while layers[1].len() < 12 {
            let frame = frames.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            layers[usize::from(frame.layer)].push(frame);
        }
        control.stop();
        assert_eq!(ended(thread), None);
        // The same pictures in both.
        assert!(layers[0].iter().zip(&layers[1]).all(|(small, large)| (small.capture_time, small.key) == (large.capture_time, large.key)));
        for (frames, (scale, size)) in layers.into_iter().zip([(4, (320, 180)), (1, (1280, 720))]) {
            // Constrained Baseline.
            let sps = nal_units(&frames[0].data).into_iter().find(|nal| nal_type(nal) == 7).unwrap().to_vec();
            assert_eq!((sps[1], sps[2] & 0x40), (66, 0x40));
            let pictures = decoded(&frames);
            assert_eq!(pictures.len(), frames.len());
            for (is_size, planes) in &pictures {
                assert_eq!(*is_size, size);
                // Three colour bars: grey, yellow and cyan at 75 %, BT.709 in limited range.
                let width = size.0 as usize;
                for (x, wanted) in [(90, [180, 128, 128]), (274, [168, 44, 136]), (456, [145, 147, 44])] {
                    let (x, y) = (x / scale, 300 / scale);
                    let is = [planes[0][y * width + x], planes[1][y / 2 * (width / 2) + x / 2], planes[2][y / 2 * (width / 2) + x / 2]];
                    assert!(is.iter().zip(wanted).all(|(&is, wanted)| is.abs_diff(wanted) <= 4), "{size:?}: {is:?}, not {wanted:?}");
                }
            }
        }
    }

    #[cfg(feature = "decode")]
    #[test]
    fn a_synthetic_cameras_layers_come_out_of_the_far_end_of_an_engine_and_decode() {
        use super::super::SyntheticCamera;
        use crate::{
            LayerCaps, Layers,
            engine::tests::in_call::{Call, camera, open},
        };
        use str0m::media::KeyframeRequestKind;

        const CAPS: LayerCaps = LayerCaps { small_bps: 300_000, large_bps: Some(2_500_000), seek_bps: 0 };
        let mut call = Call::open(camera(), Layers::Two);
        call.engine.set_layers(CAPS).unwrap();
        let (small, large) = (call.ssrc(SMALL), call.ssrc(LARGE));
        let device = OpenCamera::new(Box::new(SyntheticCamera::new(1280, 720, 30).unwrap()));
        call.engine.start(Box::new(CameraSource::new(&device, 30).unwrap())).unwrap();
        call.until("both layers", |seen| seen.ends(small) >= 5 && seen.ends(large) >= 5);

        // Shed and back, as the statistics say.
        call.engine.set_layers(LayerCaps { large_bps: None, ..CAPS }).unwrap();
        let stats = call.stats(|stats| stats.layers == Some(1));
        assert_eq!((stats.encoded_width, stats.encoded_height), (Some(320), Some(180)));
        call.engine.set_layers(CAPS).unwrap();
        let stats = call.stats(|stats| stats.layers == Some(2));
        assert_eq!((stats.encoded_width, stats.encoded_height, stats.encoder), (Some(1280), Some(720), Some("libopenh264")));

        // A receiver of the small layer asks for a key frame.
        let forced = stats.key_frames_forced;
        call.on_node(move |rtc| rtc.direct_api().stream_rx(&small.into()).unwrap().request_keyframe(KeyframeRequestKind::Pli));
        call.stats(|stats| stats.key_frames_forced > forced);
        let (seen, _) = call.close();

        let mut keys = Vec::new();
        for (ssrc, scale, size) in [(small, 4, (320, 180)), (large, 1, (1280, 720))] {
            let whole = seen.frames(ssrc);
            let start = whole[0].timestamp;
            let mut frames = Vec::new();
            for frame in &whole {
                let data = open(pylon_e2ee::Codec::H264, &pylon_e2ee::Source::webcam(), &frame.data).0;
                let key = nal_units(&data).iter().any(|nal| nal_type(nal) == 5);
                if key {
                    keys.push((ssrc, frame.timestamp.wrapping_sub(start)));
                }
                frames.push(EncodedFrame { data, key, capture_time: Instant::now(), stream: 0, layer: 0 });
            }
            let pictures = decoded(&frames);
            assert_eq!(pictures.len(), frames.len());
            // The first colour bar, grey at 75 %.
            let at = 300 / scale * size.0 as usize + 90 / scale;
            assert!(pictures.iter().all(|(is_size, planes)| *is_size == size && planes[0][at].abs_diff(180) <= 4));
        }
        // The first, the one at the large layer's return and the one asked for are of both layers
        // from the same picture; shedding the large layer also forces a key frame on the small
        // layer so receivers can switch down immediately.
        let of = |ssrc| keys.iter().filter(|key| key.0 == ssrc).map(|key| key.1).collect::<Vec<_>>();
        let (small_keys, large_keys) = (of(small), of(large));
        assert!(large_keys.len() >= 3, "{keys:?}");
        assert!(large_keys.iter().all(|ts| small_keys.contains(ts)), "{small_keys:?} vs {large_keys:?}");
        assert!(small_keys.len() > large_keys.len(), "shedding large layer should force a small-layer key frame: {keys:?}");
    }
}
