// The seam the share's audio plugs into, as `source.rs` is for video: an audio source runs on a
// thread of its own, encodes Opus and pushes the packets into a sink the engine gives it. With the
// `audio` feature also the Opus encoder, the framer, the test tone and the source fed with PCM (a
// microphone captured by the host), and with `capture` the OS's audio.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::Instant,
};

use crate::{PushError, wait::Wake};

// The OS's audio, and the framer it goes through. Only the tests and the tone use them without
// `capture`.
#[cfg(feature = "audio")]
#[cfg_attr(not(feature = "capture"), allow(dead_code))]
mod capture;
#[cfg(feature = "audio")]
#[cfg_attr(not(feature = "capture"), allow(dead_code))]
pub(crate) mod framer;
#[cfg(feature = "audio")]
pub(crate) mod opus;
#[cfg(feature = "audio")]
mod pcm;
#[cfg(feature = "audio")]
mod tone;

#[cfg(feature = "capture")]
pub use audio_capture_core::CaptureMode;
#[cfg(feature = "capture")]
pub use capture::CapturedAudioSource;
#[cfg(feature = "audio")]
pub use pcm::{NoProcessing, PCM_BLOCK_FRAMES, PcmAudioSource, PcmCounts, PcmProcessor, PcmProducer, PcmPushError, PcmQueueCounts, pcm_queue};
#[cfg(feature = "audio")]
pub use tone::ToneAudioSource;

/// The OS audio capture of this build, by the name `hello.audio_backends` gives it: PipeWire on
/// Linux and WASAPI process loopback on Windows with the `capture` feature, none otherwise.
pub const CAPTURE_BACKEND: Option<&str> = if cfg!(all(feature = "capture", target_os = "linux")) {
    Some("pipewire")
} else if cfg!(all(feature = "capture", target_os = "windows")) {
    Some("wasapi-process-loopback")
} else {
    None
};

/// The share's audio is 48 kHz stereo.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

/// The packet loss the encoder protects against before the first receiver report.
const INITIAL_LOSS_PERC: u8 = 5;
/// The loss percentages the receiver reports are held to.
const LOSS_PERC: std::ops::RangeInclusive<u8> = 1..=15;

/// One Opus packet.
#[derive(Clone, Debug)]
pub struct EncodedAudioFrame {
    pub data: Vec<u8>,
    /// The OS capture time of its first sample.
    pub capture_time: Instant,
    /// Samples per channel it holds (960 for 20 ms at 48 kHz).
    pub samples: u32,
    /// Every sample in it was zero, from the OS or filled in (statistics).
    pub silence: bool,
    /// The timeline was restarted before it, or frames before it were dropped: its RTP timestamp
    /// steps by the capture time since the frame sent before it, not by that frame's samples.
    pub discontinuity: bool,
    /// The level of the samples it was encoded from in -dBov, 0 (the loudest) to 127 (silence),
    /// as `level_dbov` measures it, for the `ssrc-audio-level` extension of a microphone. `None`
    /// from a source that does not measure it; the share's audio does not send it.
    pub audio_level: Option<u8>,
}

/// The quietest level: silence, and anything below -127 dBov.
pub const MIN_LEVEL: u8 = 127;

/// The RMS level of `pcm` (interleaved, full scale 1.0) in -dBov, 0 to 127, as WebRTC's
/// `RmsLevel` measures a microphone's audio for the `ssrc-audio-level` extension: the mean square
/// against full scale in dB, negated and rounded.
pub fn level_dbov(pcm: &[f32]) -> u8 {
    if pcm.is_empty() {
        return MIN_LEVEL;
    }
    let mean_square = pcm.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / pcm.len() as f64;
    level_of_mean_square(mean_square)
}

/// A mean square against full scale in -dBov, as `level_dbov`.
pub(crate) fn level_of_mean_square(mean_square: f64) -> u8 {
    // WebRTC's floor, -127 dBov.
    if mean_square <= 1.995_262_314_968_883e-13 {
        return MIN_LEVEL;
    }
    let db = 10.0 * mean_square.log10();
    (-db + 0.5).clamp(0.0, f64::from(MIN_LEVEL)) as u8
}

/// The mean square a level in -dBov stands for, to average the levels of several frames.
pub(crate) fn mean_square_of_level(level: u8) -> f64 {
    10f64.powf(-f64::from(level) / 10.0)
}

/// What libopus is tuned for: `Voip` (speech) or `Audio` (music). libwebrtc encodes a mono
/// microphone as `Voip` and a stereo one as `Audio`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpusApplication {
    Voip,
    Audio,
}

/// How an audio source's Opus encoder is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusSettings {
    /// Bits per second.
    pub bitrate: u32,
    /// 10 or 20.
    pub ptime_ms: u8,
    /// 1 or 2: what the encoder is fed and encodes.
    pub channels: u8,
    pub application: OpusApplication,
    /// In-band forward error correction.
    pub fec: bool,
    /// Discontinuous transmission: for a frame libopus finds silent it makes a packet of its
    /// header alone.
    pub dtx: bool,
    /// libopus's effort, 0 to 10.
    pub complexity: u8,
}

impl OpusSettings {
    /// The share's audio: stereo music, FEC on, DTX off (a packet every frame, for lip sync and
    /// the SFU's score), complexity 6 (well under 1 % of a core).
    pub fn share(bitrate: u32, ptime_ms: u8) -> Self {
        OpusSettings { bitrate, ptime_ms, channels: 2, application: OpusApplication::Audio, fec: true, dtx: false, complexity: 6 }
    }
}

/// Something that produces Opus packets on its own thread.
pub trait AudioSource: Send {
    /// Runs until `control.stopped()` or until the sink is closed. Encodes at `control.bitrate()`
    /// in packets of `control.frame_samples()`.
    fn run(&mut self, sink: AudioFrameSink, control: &AudioControl);
}

/// What an audio source reports for the engine's statistics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioReport {
    /// Frames not encoded because they were too far behind when they were finished, in all.
    pub frames_dropped_stale: u64,
    /// From a frame's capture time to the encoder taking it, each frame since the statistics last
    /// took them.
    pub capture_delay_ms: Vec<f64>,
    /// Encode time of each frame since the statistics last took them.
    pub encode_ms: Vec<f64>,
}

/// What the engine tells a running audio source, and what the source tells it back.
#[derive(Debug)]
pub struct AudioControl {
    settings: OpusSettings,
    stop: AtomicBool,
    loss_perc: AtomicU8,
    report: Mutex<AudioReport>,
    failed: AtomicBool,
    failure: Mutex<Option<String>>,
}

impl AudioControl {
    /// For packets of `ptime_ms` at `bitrate`, as signalled.
    pub(crate) fn new(bitrate: u32, ptime_ms: u8) -> Self {
        Self::with_settings(OpusSettings::share(bitrate, ptime_ms))
    }

    /// For a source that encodes with `settings`.
    pub(crate) fn with_settings(settings: OpusSettings) -> Self {
        AudioControl {
            settings,
            stop: AtomicBool::new(false),
            loss_perc: AtomicU8::new(INITIAL_LOSS_PERC),
            report: Mutex::new(AudioReport::default()),
            failed: AtomicBool::new(false),
            failure: Mutex::new(None),
        }
    }

    /// The bitrate to encode at, in bits per second: the `maxaveragebitrate` signalled.
    pub fn bitrate(&self) -> u32 {
        self.settings.bitrate
    }

    /// The length of one packet in milliseconds: the `ptime` signalled.
    pub fn ptime_ms(&self) -> u8 {
        self.settings.ptime_ms
    }

    /// Everything the encoder is set up with: the share's settings for a share's audio, the
    /// microphone's in a microphone session.
    pub fn opus_settings(&self) -> OpusSettings {
        self.settings
    }

    /// Samples per channel in one packet.
    pub fn frame_samples(&self) -> u32 {
        SAMPLE_RATE / 1000 * u32::from(self.settings.ptime_ms)
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// The packet loss to protect against with in-band FEC, in percent: the receiver's report held
    /// to 1 to 15, 5 before the first.
    pub fn loss_perc(&self) -> u8 {
        self.loss_perc.load(Ordering::Relaxed)
    }

    /// The fraction of packets the receiver reports lost.
    pub(crate) fn set_loss_fraction(&self, fraction: f32) {
        if !fraction.is_finite() {
            return;
        }
        let perc = (fraction * 100.0).round().clamp(f32::from(*LOSS_PERC.start()), f32::from(*LOSS_PERC.end()));
        self.loss_perc.store(perc as u8, Ordering::Relaxed);
    }

    /// Changes what the source reports.
    pub fn update_report(&self, change: impl FnOnce(&mut AudioReport)) {
        if let Ok(mut report) = self.report.lock() {
            change(&mut report);
        }
    }

    /// The source cannot go on. Not fatal: the engine ends the audio with `message` and the video
    /// goes on.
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

    /// The report, with the capture delays and encode times taken out.
    pub(crate) fn take_report(&self) -> AudioReport {
        match self.report.lock() {
            Ok(mut report) => {
                let taken = report.clone();
                report.capture_delay_ms.clear();
                report.encode_ms.clear();
                taken
            }
            Err(_) => AudioReport::default(),
        }
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Where an audio source puts its packets. A packet it refuses because the engine is behind is
/// counted, and the next one it takes is flagged `discontinuity`.
pub struct AudioFrameSink {
    frames: SyncSender<EncodedAudioFrame>,
    dropped: Arc<AtomicU64>,
    after_drop: bool,
    /// Wakes a session's thread that blocks between packets, for each packet taken.
    wake: Option<Wake>,
}

impl AudioFrameSink {
    /// Hands a packet to the engine without blocking.
    pub fn push(&mut self, mut frame: EncodedAudioFrame) -> Result<(), PushError> {
        frame.discontinuity |= self.after_drop;
        match self.frames.try_send(frame) {
            Ok(()) => {
                self.after_drop = false;
                if let Some(wake) = &self.wake {
                    wake.wake();
                }
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.after_drop = true;
                Err(PushError::Full)
            }
            Err(TrySendError::Disconnected(_)) => Err(PushError::Closed),
        }
    }
}

/// A sink and the engine's end of it. `capacity` packets fit before pushes fail.
pub(crate) fn audio_frame_channel(capacity: usize) -> (AudioFrameSink, Receiver<EncodedAudioFrame>, Arc<AtomicU64>) {
    waking_audio_frame_channel(capacity, None)
}

/// `audio_frame_channel` whose sink also wakes `wake` for each packet it takes.
#[allow(clippy::type_complexity)]
pub(crate) fn waking_audio_frame_channel(capacity: usize, wake: Option<Wake>) -> (AudioFrameSink, Receiver<EncodedAudioFrame>, Arc<AtomicU64>) {
    let (frames, receiver) = sync_channel(capacity);
    let dropped = Arc::new(AtomicU64::new(0));
    (
        AudioFrameSink {
            frames,
            dropped: dropped.clone(),
            after_drop: false,
            wake,
        },
        receiver,
        dropped,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(n: u8) -> EncodedAudioFrame {
        EncodedAudioFrame { data: vec![n], capture_time: Instant::now(), samples: 960, silence: false, discontinuity: false, audio_level: None }
    }

    #[test]
    fn levels_are_measured_as_webrtc_measures_a_microphones() {
        assert_eq!(level_dbov(&[]), MIN_LEVEL);
        assert_eq!(level_dbov(&[0.0; 960]), MIN_LEVEL);
        // A full scale square wave is 0 dBov; half of it -6 dBov (6.02, rounded).
        assert_eq!(level_dbov(&[1.0, -1.0, 1.0, -1.0]), 0);
        assert_eq!(level_dbov(&[0.5, -0.5]), 6);
        // A sine of 0.5: mean square 0.125, -9.03 dBov.
        let sine: Vec<f32> = (0..960).map(|n| (std::f32::consts::TAU * 440.0 * n as f32 / 48_000.0).sin() * 0.5).collect();
        assert_eq!(level_dbov(&sine), 9);
        // Too quiet to tell from silence.
        assert_eq!(level_dbov(&[1e-7; 10]), MIN_LEVEL);
        for level in [0, 9, 40, 100, 126] {
            assert_eq!(level_of_mean_square(mean_square_of_level(level)), level);
        }
    }

    #[test]
    fn a_full_sink_refuses_the_newest_and_flags_the_next_it_takes() {
        let (mut sink, frames, dropped) = audio_frame_channel(2);
        assert_eq!(sink.push(frame(1)), Ok(()));
        assert_eq!(sink.push(frame(2)), Ok(()));
        assert_eq!(sink.push(frame(3)), Err(PushError::Full));
        assert_eq!(sink.push(frame(4)), Err(PushError::Full));
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
        let taken: Vec<(u8, bool)> = frames.try_iter().map(|f| (f.data[0], f.discontinuity)).collect();
        assert_eq!(taken, vec![(1, false), (2, false)]);
        // The first taken after the refusals is flagged, the one after it not.
        assert_eq!(sink.push(frame(5)), Ok(()));
        assert_eq!(sink.push(frame(6)), Ok(()));
        let taken: Vec<(u8, bool)> = frames.try_iter().map(|f| (f.data[0], f.discontinuity)).collect();
        assert_eq!(taken, vec![(5, true), (6, false)]);
        drop(frames);
        assert_eq!(sink.push(frame(7)), Err(PushError::Closed));
    }

    #[test]
    fn the_loss_the_encoder_protects_against_follows_the_reports_within_1_to_15_percent() {
        let control = AudioControl::new(128_000, 20);
        assert_eq!(control.loss_perc(), 5);
        assert_eq!(control.frame_samples(), 960);
        assert_eq!(AudioControl::new(128_000, 10).frame_samples(), 480);
        for (fraction, perc) in [(0.0, 1), (0.004, 1), (0.026, 3), (0.08, 8), (0.15, 15), (0.5, 15), (1.0, 15)] {
            control.set_loss_fraction(fraction);
            assert_eq!(control.loss_perc(), perc, "{fraction}");
        }
        control.set_loss_fraction(f32::NAN);
        assert!(LOSS_PERC.contains(&control.loss_perc()));
    }

    #[test]
    fn an_audio_failure_is_the_first_reason_given() {
        let control = AudioControl::new(128_000, 20);
        assert_eq!(control.failure(), None);
        control.fail("target process exited");
        control.fail("later");
        assert_eq!(control.failure().as_deref(), Some("target process exited"));
        control.update_report(|r| {
            r.encode_ms.push(0.3);
            r.frames_dropped_stale = 2;
        });
        assert_eq!(control.take_report().encode_ms, vec![0.3]);
        let again = control.take_report();
        assert!(again.encode_ms.is_empty());
        assert_eq!(again.frames_dropped_stale, 2);
    }
}
