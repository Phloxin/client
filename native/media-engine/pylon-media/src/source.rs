// The seam that capture and encode plug into: a source runs on a thread of its own and pushes
// encoded frames into a sink the engine gives it.

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

use crate::{Error, VideoCodec, av1, h264};

/// One H264 access unit in Annex-B, or one AV1 temporal unit (OBUs with their size fields).
#[derive(Clone, Debug)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub key: bool,
    pub capture_time: Instant,
    /// The stream it was made for: 0, then the one each codec change names
    /// (`SourceControl::take_codec_wanted`). The engine sends only the current stream's frames.
    pub stream: u64,
    /// Which of the source's simulcast layers it is of, the lowest first. 0 for a source with
    /// one.
    pub layer: u8,
}

/// Something that produces encoded frames on its own thread.
pub trait Source: Send {
    /// Runs until `control.stopped()` or until the sink is closed.
    fn run(&mut self, sink: FrameSink, control: &SourceControl);
    /// Gives the source the sharer's preview to make pictures for, before it runs. False for a
    /// source that has no picture (the file and synthetic sources).
    fn attach_preview(&mut self, _preview: Arc<crate::video::Preview>) -> bool {
        false
    }
    /// Tells the source what gives way first on a tight link, before it runs.
    /// Sources without an encoder have nothing to give way and ignore it.
    fn set_degrade(&mut self, _degrade: crate::Degrade) {}
}

/// What a source that encodes reports for the engine's statistics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SourceReport {
    /// Frames not encoded because the send queue was too deep, in all.
    pub frames_skipped_backlog: u64,
    /// Frames not encoded because the frame rate gave way (one in N kept), in all.
    pub frames_skipped_rate: u64,
    /// N of that, now.
    pub frame_rate_divisor: Option<u32>,
    /// The bitrate the encoder is configured for now.
    pub encoder_bitrate_bps: Option<u64>,
    /// What the encoder produced over the last second.
    pub encoder_output_bps: Option<u64>,
    /// Key frames made because one was asked for, in all.
    pub key_frames_forced: u64,
    /// Encode time of each frame since the statistics last took them.
    pub encode_ms: Vec<f64>,
    /// Key frames made from the kept frame because nothing new came, in all.
    pub key_frames_repeated: u64,
    /// From a capture's frame arriving to the encoder taking it, each frame since the
    /// statistics last took them.
    pub capture_delay_ms: Vec<f64>,
    /// The time between frames sent, by their capture times (the timeline a viewer plays back),
    /// each frame since the statistics last took them. Not for the first frame.
    pub frame_interval_ms: Vec<f64>,
    /// Of those, intervals over 1.5 times the producer's interval times the frame rate divisor
    /// in force, in all.
    pub frame_gaps_long: u64,
    /// The size the encoder runs at now, `None` before it opened or for an encoder that does
    /// not say.
    pub encoded_size: Option<(u32, u32)>,
    /// Steps of the picture's size down and up on a tight link, in all.
    pub size_steps_down: u64,
    pub size_steps_up: u64,
    /// A screen capture's own counters.
    pub capture: Option<CaptureReport>,
    /// The name of the encoder in use, `None` for a source that does not say.
    pub encoder: Option<&'static str>,
    /// Whether that encoder runs on the GPU, `None` as above.
    pub hardware: Option<bool>,
    /// How many simulcast layers are encoded now, `None` as above.
    pub layers: Option<u8>,
}

impl SourceReport {
    /// Adds what `before` counted in all, a source this one took the place of. What the source is
    /// now (its bitrate, size, encoder) and a capture's own counters stay this one's.
    pub(crate) fn count(&mut self, before: &SourceReport) {
        self.frames_skipped_backlog += before.frames_skipped_backlog;
        self.frames_skipped_rate += before.frames_skipped_rate;
        self.key_frames_forced += before.key_frames_forced;
        self.key_frames_repeated += before.key_frames_repeated;
        self.frame_gaps_long += before.frame_gaps_long;
        self.size_steps_down += before.size_steps_down;
        self.size_steps_up += before.size_steps_up;
    }
}

/// Minimum bitrate worth encoding the large simulcast layer at (half of its 800 kbps floor).
/// Below this, 720p30 software encoding produces oversized minimum-QP frames that fill the send
/// queue and starve the small layer.
pub(crate) const LARGE_MIN_ENCODE_BPS: u64 = 400_000;

/// How the target bitrate is divided between a source's layers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LayerSplit {
    /// One layer, 0, gets all of it.
    #[default]
    Only,
    /// Two: the small one, 0, first, up to its cap; the large one, 1, the rest up to its own,
    /// `None` while it is shed or while the remainder is below `LARGE_MIN_ENCODE_BPS`.
    Both { small: u64, large: Option<u64> },
    /// Of two only the large one, 1, is sent.
    LargeAlone,
}

impl LayerSplit {
    fn of(self, target: u64) -> [Option<u64>; 2] {
        match self {
            LayerSplit::Only => [Some(target), None],
            LayerSplit::Both { small, large } => {
                let small = small.min(target);
                let large = large.and_then(|large| {
                    let bps = large.min(target - small);
                    (bps >= LARGE_MIN_ENCODE_BPS).then_some(bps)
                });
                [Some(small), large]
            }
            LayerSplit::LargeAlone => [None, Some(target)],
        }
    }
}

/// What a screen capture counts, in all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureReport {
    /// Frames the compositor delivered.
    pub frames_delivered: u64,
    /// Frames handed to the encoder.
    pub frames_taken: u64,
    /// Frames a newer one replaced before they were taken.
    pub frames_dropped_rate: u64,
    /// `dmabuf` or `memory`.
    pub buffer_path: &'static str,
    /// Frames timed by their arrival, because the compositor gave no usable time.
    pub frames_untimed: u64,
}

/// What the engine tells a running source, and what the source tells it back.
#[derive(Debug, Default)]
pub struct SourceControl {
    target_bps: AtomicU64,
    /// The rate the transport is to sustain with padding, 0 for none.
    sustain_bps: AtomicU64,
    /// The most the share is ever to send, 0 until the engine sets it.
    max_bps: AtomicU64,
    /// The most it may send now, 0 as above.
    cap_bps: AtomicU64,
    split: Mutex<LayerSplit>,
    key_frame_wanted: AtomicBool,
    stop: AtomicBool,
    queued_bytes: AtomicU64,
    /// Per-layer send-queue bytes when reported by a two-layer transport, and whether those
    /// per-layer counts are populated (false when only `set_queued_bytes` was called).
    layer_queued_bytes: [AtomicU64; 2],
    has_layer_queued_bytes: AtomicBool,
    report: Mutex<SourceReport>,
    failed: AtomicBool,
    failure: Mutex<Option<String>>,
    /// A codec the engine asked the source to change to, not yet taken, and the stream its
    /// frames are for from then on.
    codec_change: AtomicBool,
    codec_wanted: Mutex<Option<(VideoCodec, u64)>>,
    /// The stream whose encoder did not open for its codec, and why, not yet reported.
    encoder_failing: AtomicBool,
    encoder_failure: Mutex<Option<(u64, String)>>,
}

impl SourceControl {
    /// The bitrate to encode at, in bits per second.
    pub fn target_bitrate(&self) -> u64 {
        self.target_bps.load(Ordering::Relaxed)
    }

    /// The bitrate to encode each layer at (`EncodedFrame::layer` 0 and 1), `None` for one that is
    /// not to be encoded. Together never over `target_bitrate`; if what remains for the large layer
    /// is below `LARGE_MIN_ENCODE_BPS` it is suppressed (`None`) so the small layer is not starved.
    /// A source with one layer has it all on layer 0.
    pub fn layer_bitrates(&self) -> [Option<u64>; 2] {
        let split = self.split.lock().map(|split| *split).unwrap_or_default();
        split.of(self.target_bitrate())
    }

    pub(crate) fn set_layer_split(&self, split: LayerSplit) {
        if let Ok(mut now) = self.split.lock() {
            *now = split;
        }
    }

    /// True once after a key frame was asked for.
    pub fn take_key_frame_wanted(&self) -> bool {
        self.key_frame_wanted.swap(false, Ordering::Relaxed)
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Bytes waiting in the transport's send queue (media, resends, padding), as last sampled.
    pub fn queued_bytes(&self) -> u64 {
        self.queued_bytes.load(Ordering::Relaxed)
    }

    /// Bytes waiting in the send queue of simulcast `layer` (0 or 1), falling back to total
    /// `queued_bytes()` when per-layer counts are not separately populated.
    pub fn layer_queued_bytes(&self, layer: usize) -> u64 {
        if self.has_layer_queued_bytes.load(Ordering::Relaxed) {
            self.layer_queued_bytes
                .get(layer)
                .map_or(0, |b| b.load(Ordering::Relaxed))
        } else {
            self.queued_bytes()
        }
    }

    /// Asks the transport to sustain `bps` in all, media and padding, 0 for none.
    pub fn set_sustain_bitrate(&self, bps: u64) {
        self.sustain_bps.store(bps, Ordering::Relaxed);
    }

    /// What the source asked the transport to sustain.
    pub(crate) fn sustain_bitrate(&self) -> u64 {
        self.sustain_bps.load(Ordering::Relaxed)
    }

    /// The most the share is ever to send, whatever the link has room for: what the person allows
    /// and its picture is worth. 0 when not set. What it may send now can be less
    /// (`bitrate_cap`).
    pub fn max_bitrate(&self) -> u64 {
        self.max_bps.load(Ordering::Relaxed)
    }

    /// The most the share may send now, 0 when not set. In a call that is its part of the uplink,
    /// which moves with the link; otherwise `max_bitrate`.
    pub fn bitrate_cap(&self) -> u64 {
        self.cap_bps.load(Ordering::Relaxed)
    }

    pub(crate) fn set_max_bitrate(&self, limit: u64, cap: u64) {
        self.max_bps.store(limit, Ordering::Relaxed);
        self.cap_bps.store(cap, Ordering::Relaxed);
    }

    /// Changes what the source reports.
    pub fn update_report(&self, change: impl FnOnce(&mut SourceReport)) {
        if let Ok(mut report) = self.report.lock() {
            change(&mut report);
        }
    }

    /// The source cannot go on. The engine reports `message` as fatal and stops; in a call it tells
    /// `message` and waits for another source.
    pub fn fail(&self, message: impl Into<String>) {
        if let Ok(mut failure) = self.failure.lock() {
            failure.get_or_insert(message.into());
        }
        self.failed.store(true, Ordering::Relaxed);
    }

    pub(crate) fn failure(&self) -> Option<String> {
        if !self.failed.load(Ordering::Relaxed) {
            return None;
        }
        self.failure.lock().ok().and_then(|f| f.clone())
    }

    /// Once, the codec the engine asked for and the stream the frames are for from then on. A
    /// source that changes codec starts that stream with a key frame.
    pub fn take_codec_wanted(&self) -> Option<(VideoCodec, u64)> {
        if !self.codec_change.swap(false, Ordering::Relaxed) {
            return None;
        }
        self.codec_wanted.lock().ok().and_then(|mut wanted| wanted.take())
    }

    /// Asks the source to change to `codec` for `stream`, replacing a change not yet taken.
    pub(crate) fn want_codec(&self, codec: VideoCodec, stream: u64) {
        if let Ok(mut wanted) = self.codec_wanted.lock() {
            *wanted = Some((codec, stream));
        }
        self.codec_change.store(true, Ordering::Relaxed);
    }

    /// The encoder did not open for `stream`'s codec. Not fatal: the engine reports it and the
    /// source sends nothing until it is asked for another codec.
    pub fn encoder_failed(&self, stream: u64, message: impl Into<String>) {
        if let Ok(mut failure) = self.encoder_failure.lock() {
            *failure = Some((stream, message.into()));
        }
        self.encoder_failing.store(true, Ordering::Relaxed);
    }

    pub(crate) fn take_encoder_failure(&self) -> Option<(u64, String)> {
        if !self.encoder_failing.swap(false, Ordering::Relaxed) {
            return None;
        }
        self.encoder_failure.lock().ok().and_then(|mut failure| failure.take())
    }

    /// The report, with the encode times, capture delays and frame intervals taken out.
    pub(crate) fn take_report(&self) -> SourceReport {
        match self.report.lock() {
            Ok(mut report) => {
                let taken = report.clone();
                report.encode_ms.clear();
                report.capture_delay_ms.clear();
                report.frame_interval_ms.clear();
                taken
            }
            Err(_) => SourceReport::default(),
        }
    }

    pub(crate) fn set_queued_bytes(&self, bytes: u64) {
        self.has_layer_queued_bytes.store(false, Ordering::Relaxed);
        self.queued_bytes.store(bytes, Ordering::Relaxed);
    }

    pub(crate) fn set_layer_queued_bytes(&self, layers: [u64; 2]) {
        self.layer_queued_bytes[0].store(layers[0], Ordering::Relaxed);
        self.layer_queued_bytes[1].store(layers[1], Ordering::Relaxed);
        self.has_layer_queued_bytes.store(true, Ordering::Relaxed);
        self.queued_bytes.store(layers[0].saturating_add(layers[1]), Ordering::Relaxed);
    }

    pub(crate) fn set_target_bitrate(&self, bps: u64) {
        self.target_bps.store(bps, Ordering::Relaxed);
    }

    pub(crate) fn want_key_frame(&self) {
        self.key_frame_wanted.store(true, Ordering::Relaxed);
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Why a push failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushError {
    /// The engine is behind. The frame was dropped and counted.
    Full,
    /// The engine has stopped.
    Closed,
}

/// Where a source puts its frames.
pub struct FrameSink {
    frames: SyncSender<EncodedFrame>,
    dropped: Arc<AtomicU64>,
}

impl FrameSink {
    /// Hands a frame to the engine without blocking.
    pub fn push(&self, frame: EncodedFrame) -> Result<(), PushError> {
        match self.frames.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Err(PushError::Full)
            }
            Err(TrySendError::Disconnected(_)) => Err(PushError::Closed),
        }
    }
}

/// A sink and the engine's end of it. `capacity` frames fit before pushes fail.
pub(crate) fn frame_channel(capacity: usize) -> (FrameSink, Receiver<EncodedFrame>, Arc<AtomicU64>) {
    let (frames, receiver) = sync_channel(capacity);
    let dropped = Arc::new(AtomicU64::new(0));
    (
        FrameSink {
            frames,
            dropped: dropped.clone(),
        },
        receiver,
        dropped,
    )
}

/// The capture time of frame `n` at `fps`, counted from `start` without drift.
pub(crate) fn frame_time(start: Instant, n: u64, fps: u32) -> Instant {
    start + Duration::from_nanos((n as u128 * 1_000_000_000 / fps as u128) as u64)
}

/// Sleeps until `at` in short steps. False if the source was stopped meanwhile.
pub(crate) fn wait_until(at: Instant, control: &SourceControl) -> bool {
    loop {
        if control.stopped() {
            return false;
        }
        let now = Instant::now();
        if now >= at {
            return true;
        }
        crate::wait::sleep_for((at - now).min(Duration::from_millis(10)));
    }
}

pub(crate) fn check_fps(fps: u32) -> Result<(), Error> {
    if !(1..=240).contains(&fps) {
        return Err(Error::invalid(format!("fps {fps} is not in 1 to 240")));
    }
    Ok(())
}

/// An Annex-B H264 file, one access unit per frame interval, looping. Or with AV1 an IVF file,
/// one temporal unit per frame interval.
pub struct FileSource {
    units: Vec<Vec<u8>>,
    keys: Vec<bool>,
    fps: u32,
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(|e| Error::io(&path.display().to_string(), e))
}

impl FileSource {
    pub fn open(path: impl AsRef<Path>, fps: u32) -> Result<Self, Error> {
        Self::from_annex_b(&read(path.as_ref())?, fps)
    }

    /// A file of the session's codec: Annex-B for H264 (either profile), IVF for AV1.
    pub fn open_for(path: impl AsRef<Path>, fps: u32, codec: VideoCodec) -> Result<Self, Error> {
        match codec {
            VideoCodec::H264 | VideoCodec::H264High => Self::open(path, fps),
            VideoCodec::Av1 => Self::from_ivf(&read(path.as_ref())?, fps),
        }
    }

    /// An IVF file of AV1. A key frame is a temporal unit with a sequence header.
    pub fn from_ivf(file: &[u8], fps: u32) -> Result<Self, Error> {
        check_fps(fps)?;
        let units: Vec<Vec<u8>> = av1::ivf_frames(file)?.into_iter().map(<[u8]>::to_vec).collect();
        if units.is_empty() {
            return Err(Error::invalid("no AV1 temporal units in the file"));
        }
        if let Some(index) = units.iter().position(|unit| av1::obus(unit).is_err()) {
            return Err(Error::invalid(format!("frame {index} of the file is not AV1 OBUs")));
        }
        let keys: Vec<bool> = units.iter().map(|u| av1::has_sequence_header(u)).collect();
        tracing::info!(
            temporal_units = units.len(),
            key_frames = keys.iter().filter(|k| **k).count(),
            bytes = units.iter().map(Vec::len).sum::<usize>(),
            fps,
            "file source (AV1)"
        );
        Ok(FileSource { units, keys, fps })
    }

    pub fn from_annex_b(stream: &[u8], fps: u32) -> Result<Self, Error> {
        check_fps(fps)?;
        let units: Vec<Vec<u8>> = h264::access_units(stream).into_iter().map(<[u8]>::to_vec).collect();
        if units.is_empty() {
            return Err(Error::invalid("no H264 access units in the file"));
        }
        let keys: Vec<bool> = units
            .iter()
            .map(|u| h264::nal_units(u).iter().any(|n| h264::nal_type(n) == 5))
            .collect();
        tracing::info!(
            access_units = units.len(),
            key_frames = keys.iter().filter(|k| **k).count(),
            bytes = units.iter().map(Vec::len).sum::<usize>(),
            fps,
            "file source"
        );
        Ok(FileSource { units, keys, fps })
    }
}

impl Source for FileSource {
    // The target bitrate and key frame requests are ignored, the file is what it is. So is a
    // codec change: the host allows only one the file fits (H264 and H264High are both Annex-B),
    // and the new stream starts at the file's first key frame.
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        let start = Instant::now();
        let len = self.units.len() as u64;
        let first_key = self.keys.iter().position(|key| *key).unwrap_or(0) as u64;
        // The stream, and the frame number and unit it began at.
        let (mut stream, mut began, mut from) = (0, 0u64, 0u64);
        for n in 0u64.. {
            let at = frame_time(start, n, self.fps);
            if !wait_until(at, control) {
                return;
            }
            if let Some((_, next)) = control.take_codec_wanted() {
                (stream, began, from) = (next, n, first_key);
            }
            let index = ((from + n - began) % len) as usize;
            let frame = EncodedFrame {
                data: self.units[index].clone(),
                key: self.keys[index],
                capture_time: at,
                stream,
                layer: 0,
            };
            if sink.push(frame) == Err(PushError::Closed) {
                return;
            }
        }
    }
}

/// Made-up H264 for transport tests, sized to follow the target bitrate. Never encrypted.
pub struct SyntheticSource {
    fps: u32,
    fill: u32,
}

impl SyntheticSource {
    pub fn new(fps: u32) -> Result<Self, Error> {
        check_fps(fps)?;
        Ok(SyntheticSource { fps, fill: 0x9e37_79b9 })
    }

    /// One access unit: SPS, PPS and an IDR slice for a key frame, a single slice otherwise.
    fn frame(&mut self, key: bool, bytes: usize) -> Vec<u8> {
        const START: [u8; 4] = [0, 0, 0, 1];
        const SPS: [u8; 10] = [0x67, 0x42, 0x00, 0x34, 0x95, 0xa8, 0x14, 0x01, 0x6e, 0x40];
        const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];
        // At least two full packets a frame.
        let slice = bytes.max(2 * h264::PAYLOAD_LIMIT);

        let mut data = Vec::with_capacity(slice + 32);
        if key {
            for nal in [&SPS[..], &PPS[..]] {
                data.extend_from_slice(&START);
                data.extend_from_slice(nal);
            }
        }
        data.extend_from_slice(&START);
        data.push(if key { 0x65 } else { 0x41 });
        for _ in 1..slice {
            self.fill ^= self.fill << 13;
            self.fill ^= self.fill >> 17;
            self.fill ^= self.fill << 5;
            // No zero bytes, so no start code can appear inside the slice.
            data.push((self.fill as u8).max(1));
        }
        data
    }
}

impl Source for SyntheticSource {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        let start = Instant::now();
        let mut first = true;
        let mut stream = 0;
        for n in 0u64.. {
            let at = frame_time(start, n, self.fps);
            if !wait_until(at, control) {
                return;
            }
            // The same made-up stream in either H264 profile, from a key frame.
            if let Some((_, next)) = control.take_codec_wanted() {
                stream = next;
                first = true;
            }
            let key = std::mem::take(&mut first) | control.take_key_frame_wanted();
            let bytes = (control.target_bitrate() / 8 / self.fps as u64) as usize * if key { 4 } else { 1 };
            let frame = EncodedFrame {
                data: self.frame(key, bytes),
                key,
                capture_time: at,
                stream,
                layer: 0,
            };
            if sink.push(frame) == Err(PushError::Closed) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_frames_packetize() {
        let mut source = SyntheticSource::new(30).unwrap();
        let key = source.frame(true, 20_000);
        let nals = h264::nal_units(&key);
        assert_eq!(nals.iter().map(|n| h264::nal_type(n)).collect::<Vec<_>>(), vec![7, 8, 5]);
        assert_eq!(nals[2].len(), 20_000);
        let packets = h264::packetize(&key, h264::PAYLOAD_LIMIT);
        assert_eq!(h264::packet_kind(&packets[0]), "STAP-A");
        assert!(packets[1..].iter().all(|p| h264::packet_kind(p) == "FU-A"));

        let delta = source.frame(false, 10);
        let nals = h264::nal_units(&delta);
        assert_eq!(nals.len(), 1);
        assert_eq!(h264::nal_type(nals[0]), 1);
        assert_eq!(nals[0].len(), 2 * h264::PAYLOAD_LIMIT);
    }

    #[test]
    fn full_sink_counts_drops() {
        let (sink, receiver, dropped) = frame_channel(1);
        let frame = EncodedFrame { data: vec![], key: false, capture_time: Instant::now(), stream: 0, layer: 0 };
        assert_eq!(sink.push(frame.clone()), Ok(()));
        assert_eq!(sink.push(frame.clone()), Err(PushError::Full));
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        drop(receiver);
        assert_eq!(sink.push(frame), Err(PushError::Closed));
    }

    #[test]
    fn the_target_goes_to_the_small_layer_first_and_the_rest_to_the_large_one_within_their_caps() {
        let control = SourceControl::default();
        control.set_target_bitrate(5_000_000);
        // One layer has it all.
        assert_eq!(control.layer_bitrates(), [Some(5_000_000), None]);
        control.set_layer_split(LayerSplit::Both { small: 300_000, large: Some(2_500_000) });
        for (target, split) in [
            (5_000_000, [Some(300_000), Some(2_500_000)]),
            (2_800_000, [Some(300_000), Some(2_500_000)]),
            (1_100_000, [Some(300_000), Some(800_000)]),
            (700_000, [Some(300_000), Some(400_000)]),
            (699_999, [Some(300_000), None]),
            (530_000, [Some(300_000), None]),
            (300_000, [Some(300_000), None]),
            (120_000, [Some(120_000), None]),
            (0, [Some(0), None]),
        ] {
            control.set_target_bitrate(target);
            assert_eq!(control.layer_bitrates(), split, "{target}");
        }
        // The large one shed: its share is not the small one's.
        control.set_target_bitrate(1_100_000);
        control.set_layer_split(LayerSplit::Both { small: 300_000, large: None });
        assert_eq!(control.layer_bitrates(), [Some(300_000), None]);
        control.set_layer_split(LayerSplit::LargeAlone);
        assert_eq!(control.layer_bitrates(), [None, Some(1_100_000)]);
    }

    #[test]
    fn a_report_goes_on_from_what_the_source_before_counted_in_all() {
        let before = SourceReport {
            frames_skipped_backlog: 1,
            frames_skipped_rate: 2,
            key_frames_forced: 3,
            key_frames_repeated: 4,
            frame_gaps_long: 5,
            size_steps_down: 6,
            size_steps_up: 7,
            encoder: Some("the one before"),
            encode_ms: vec![1.0],
            ..SourceReport::default()
        };
        let mut report = SourceReport { frames_skipped_backlog: 10, encoder: Some("this one"), encoded_size: Some((640, 360)), ..SourceReport::default() };
        report.count(&before);
        let expected = SourceReport { frames_skipped_backlog: 11, encoder: Some("this one"), encoded_size: Some((640, 360)), encode_ms: vec![], ..before };
        assert_eq!(report, expected);
    }

    #[test]
    fn frame_times_do_not_drift() {
        let start = Instant::now();
        assert_eq!(frame_time(start, 30, 30) - start, Duration::from_secs(1));
        assert_eq!(frame_time(start, 3, 30) - start, Duration::from_nanos(100_000_000));
    }

    #[test]
    fn file_source_needs_access_units() {
        assert!(FileSource::from_annex_b(&[1, 2, 3], 30).is_err());
        assert!(FileSource::from_annex_b(&[0, 0, 1, 0x65, 1], 0).is_err());
        let source = FileSource::from_annex_b(&[0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 1, 0, 0, 1, 0x41, 2], 30).unwrap();
        assert_eq!(source.keys, vec![true, false]);
        assert!(FileSource::open("/nonexistent/file.h264", 30).is_err());
    }

    #[test]
    fn a_file_source_starts_the_stream_of_a_codec_change_at_its_first_key_frame() {
        // A delta frame, the key frame (SPS and IDR), two delta frames, looping.
        let stream = [0, 0, 1, 0x41, 1, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 1, 0, 0, 1, 0x41, 2, 0, 0, 1, 0x41, 3];
        let mut source = FileSource::from_annex_b(&stream, 240).unwrap();
        assert_eq!(source.keys, vec![false, true, false, false]);
        let control = Arc::new(SourceControl::default());
        let (sink, frames, _) = frame_channel(64);
        let running = {
            let control = control.clone();
            std::thread::spawn(move || source.run(sink, &control))
        };
        let before: Vec<EncodedFrame> = (0..5).map(|_| frames.recv().unwrap()).collect();
        assert!(before.iter().all(|f| f.stream == 0));
        assert_eq!(before.iter().map(|f| f.key).collect::<Vec<_>>(), vec![false, true, false, false, false]);
        control.want_codec(VideoCodec::H264, 1);
        // Frames made before the change are of stream 0; stream 1 begins with the key frame.
        let after: Vec<EncodedFrame> = frames.iter().skip_while(|f| f.stream == 0).take(5).collect();
        assert!(after.iter().all(|f| f.stream == 1));
        assert_eq!(after.iter().map(|f| f.key).collect::<Vec<_>>(), vec![true, false, false, false, true]);
        control.stop();
        drop(frames);
        running.join().unwrap();
    }

    #[test]
    fn a_codec_change_is_taken_once_and_the_latest_wins() {
        let control = SourceControl::default();
        assert_eq!(control.take_codec_wanted(), None);
        control.want_codec(VideoCodec::H264High, 1);
        control.want_codec(VideoCodec::H264, 2);
        assert_eq!(control.take_codec_wanted(), Some((VideoCodec::H264, 2)));
        assert_eq!(control.take_codec_wanted(), None);
        assert_eq!(control.take_encoder_failure(), None);
        control.encoder_failed(2, "no encoder");
        assert_eq!(control.take_encoder_failure(), Some((2, "no encoder".to_string())));
        assert_eq!(control.take_encoder_failure(), None);
        // An encoder that did not open is not a failure of the source.
        assert_eq!(control.failure(), None);
    }

    #[test]
    fn file_source_reads_ivf_for_av1() {
        // DKIF, version 0, header 32, AV01, 16x16, 30/1, 2 frames, then the frames.
        let mut file = b"DKIF\0\0\x20\0AV01\x10\0\x10\0\x1e\0\0\0\x01\0\0\0\x02\0\0\0\0\0\0\0".to_vec();
        // TD SEQ(2 bytes) FRAME(3 bytes), then TD FRAME(1 byte).
        let key = [0x12, 0x00, 0x0a, 0x02, 1, 2, 0x32, 0x03, 7, 8, 9];
        let delta = [0x12, 0x00, 0x32, 0x01, 5];
        for (pts, frame) in [&key[..], &delta[..]].into_iter().enumerate() {
            file.extend((frame.len() as u32).to_le_bytes());
            file.extend((pts as u64).to_le_bytes());
            file.extend_from_slice(frame);
        }
        let source = FileSource::from_ivf(&file, 30).unwrap();
        assert_eq!(source.keys, vec![true, false]);
        assert_eq!(source.units, vec![key.to_vec(), delta.to_vec()]);
        assert!(FileSource::from_ivf(&file, 0).is_err());
        // An Annex-B file is no IVF, an IVF no Annex-B.
        assert!(FileSource::from_ivf(&[0, 0, 1, 0x65, 1], 30).is_err());
        assert!(FileSource::from_annex_b(&file, 30).is_err());
        // A frame that is not OBUs.
        let mut bad = file.clone();
        let at = bad.len() - delta.len();
        bad[at] = 0x80;
        assert!(FileSource::from_ivf(&bad, 30).is_err());
        assert!(FileSource::open_for("/nonexistent/file.ivf", 30, VideoCodec::Av1).is_err());
    }
}
