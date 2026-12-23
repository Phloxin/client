// A test tone for sync measurements and tests: a 1 kHz pulse of 50 ms at the start of each whole
// second after an epoch the host chooses, zeros between, encoded in real time with the settings
// its control gives (the share's audio, or a microphone's). Its frequency and the tone's length in
// each second can be set, up to a steady tone.

use std::time::{Duration, Instant};

use super::{AudioControl, AudioFrameSink, AudioSource, EncodedAudioFrame, SAMPLE_RATE, framer::STALE, level_dbov, opus};
use crate::PushError;

const PULSE_HZ: f32 = 1000.0;
const PULSE_AMPLITUDE: f32 = 0.5;
/// 50 ms.
const PULSE_SAMPLES: u64 = SAMPLE_RATE as u64 / 20;
/// One pulse a second.
const PERIOD_SAMPLES: u64 = SAMPLE_RATE as u64;

/// Pulses at its epoch and every whole second after it, so a picture that flashes on the same
/// epoch measures the offset between them. Each packet's capture time is when it is due.
pub struct ToneAudioSource {
    epoch: Instant,
    /// How long after its capture time each packet is pushed.
    delay: Duration,
    hz: f32,
    /// Samples of tone at the start of each second, the rest of it silent.
    on_samples: u64,
}

impl ToneAudioSource {
    pub fn new(epoch: Instant) -> Self {
        ToneAudioSource { epoch, delay: Duration::ZERO, hz: PULSE_HZ, on_samples: PULSE_SAMPLES }
    }

    /// Pushes each packet `delay` after its capture time instead of the moment it is due, as a real
    /// capture's arrive late by what the OS and the framing hold them. The capture times stay.
    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// A tone of `hz` for `on` at the start of each whole second after the epoch, silence for the
    /// rest of it: beeps, between which a microphone's DTX stops sending. `on` of a second or more
    /// is a steady tone.
    pub fn beeps(mut self, hz: f32, on: Duration) -> Self {
        self.hz = hz;
        self.on_samples = (on.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000).min(u128::from(PERIOD_SAMPLES)) as u64;
        self
    }

    /// A steady tone of `hz`.
    pub fn steady(self, hz: f32) -> Self {
        self.beeps(hz, Duration::from_secs(1))
    }

    /// `samples` per channel from sample `first` after the epoch on, interleaved for `channels`.
    fn pcm(&self, first: u64, samples: u32, channels: usize) -> Vec<f32> {
        (first..first + u64::from(samples))
            .flat_map(|n| {
                let into = n % PERIOD_SAMPLES;
                let s = if into < self.on_samples {
                    (std::f32::consts::TAU * self.hz * into as f32 / SAMPLE_RATE as f32).sin() * PULSE_AMPLITUDE
                } else {
                    0.0
                };
                std::iter::repeat_n(s, channels)
            })
            .collect()
    }
}

/// Clock and wait seam so pacing and packet content can be tested without real-time scheduling.
trait ToneClock {
    fn now(&self) -> Instant;
    fn wait_until(&mut self, at: Instant, control: &AudioControl) -> bool;
}

struct RealClock;

impl ToneClock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait_until(&mut self, at: Instant, control: &AudioControl) -> bool {
        wait_until(at, control)
    }
}

/// Sleeps until `at` in short steps. False if the source was stopped meanwhile.
fn wait_until(at: Instant, control: &AudioControl) -> bool {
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

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

impl ToneAudioSource {
    fn run_with_clock(&mut self, mut sink: AudioFrameSink, control: &AudioControl, clock: &mut impl ToneClock) {
        let samples = control.frame_samples();
        let settings = control.opus_settings();
        let channels = usize::from(settings.channels);
        let mut encoder = match opus::OpusEncoder::with_settings(&settings, control.loss_perc()) {
            Ok(encoder) => encoder,
            Err(error) => {
                control.fail(error);
                return;
            }
        };
        let frame_ns = u64::from(samples) * 1_000_000_000 / u64::from(SAMPLE_RATE);
        tracing::info!(libopus = %opus::version(), bitrate = control.bitrate(), ptime_ms = control.ptime_ms(), channels, dtx = settings.dtx, hz = self.hz, on_ms = self.on_samples * 1000 / u64::from(SAMPLE_RATE), "tone audio source");
        // The source starts once the transport connects, after the epoch: from the frame due then
        // on, so the pulses stay on the epoch's seconds.
        let elapsed = clock.now().saturating_duration_since(self.epoch).as_nanos() as u64;
        let mut after_stale = false;
        for n in elapsed / frame_ns.. {
            let at = self.epoch + Duration::from_nanos(n * frame_ns);
            if !clock.wait_until(at + self.delay, control) {
                return;
            }
            let began = clock.now();
            // A thread that woke too late skips ahead, as the capture's framer does.
            if began.saturating_duration_since(at) > STALE {
                after_stale = true;
                control.update_report(|report| report.frames_dropped_stale += 1);
                continue;
            }
            let pcm = self.pcm(n * u64::from(samples), samples, channels);
            let silence = pcm.iter().all(|s| *s == 0.0);
            let encode_began = Instant::now();
            let data = match encoder.set_loss_perc(control.loss_perc()).and_then(|()| encoder.encode(&pcm)) {
                Ok(data) => data,
                Err(error) => {
                    control.fail(error);
                    return;
                }
            };
            let encode_ms = ms(encode_began.elapsed());
            control.update_report(|report| {
                report.encode_ms.push(encode_ms);
                report.capture_delay_ms.push(ms(began.saturating_duration_since(at)));
            });
            let audio_level = Some(level_dbov(&pcm));
            let frame = EncodedAudioFrame { data, capture_time: at, samples, silence, discontinuity: std::mem::take(&mut after_stale), audio_level };
            if sink.push(frame) == Err(PushError::Closed) {
                return;
            }
        }
    }
}

impl AudioSource for ToneAudioSource {
    fn run(&mut self, sink: AudioFrameSink, control: &AudioControl) {
        self.run_with_clock(sink, control, &mut RealClock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{CHANNELS, OpusApplication, OpusSettings, audio_frame_channel, opus::OpusDecoder};
    use std::sync::Arc;

    fn pulse() -> ToneAudioSource {
        ToneAudioSource::new(Instant::now())
    }

    fn rms(pcm: &[f32]) -> f32 {
        (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32).sqrt()
    }

    #[test]
    fn a_50ms_pulse_starts_each_second() {
        let first = pulse().pcm(0, 960, CHANNELS);
        assert_eq!(first.len(), 960 * CHANNELS);
        assert_eq!(first[0], 0.0);
        // 48 samples a cycle: a quarter in (sample 12), the peak, on both channels.
        assert!((first[24] - 0.5).abs() < 1e-6 && first[24] == first[25]);
        assert!((rms(&first) - 0.5 / 2f32.sqrt()).abs() < 0.01);
        // The pulse ends at 2400 samples, the next starts at 48000, the same as the first.
        assert!(pulse().pcm(2399, 1, CHANNELS)[0] != 0.0);
        assert!(pulse().pcm(2400, 45_600, CHANNELS).iter().all(|s| *s == 0.0));
        assert_eq!(pulse().pcm(48_000, 960, CHANNELS), first);
        assert_eq!(pulse().pcm(5 * 48_000 + 960, 480, CHANNELS), pulse().pcm(960, 480, CHANNELS));
    }

    struct FakeClock {
        now: Instant,
        max_waits: usize,
        waits: usize,
    }

    impl ToneClock for FakeClock {
        fn now(&self) -> Instant {
            self.now
        }

        fn wait_until(&mut self, at: Instant, control: &AudioControl) -> bool {
            if self.waits >= self.max_waits || control.stopped() {
                return false;
            }
            self.waits += 1;
            if at > self.now {
                self.now = at;
            }
            true
        }
    }

    #[test]
    fn the_tone_sends_50_packets_a_second_that_decode_to_the_pulse() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let (sink, frames, dropped) = audio_frame_channel(64);
        let epoch = Instant::now();
        let mut clock = FakeClock { now: epoch, max_waits: 60, waits: 0 };
        ToneAudioSource::new(epoch).run_with_clock(sink, &control, &mut clock);
        let packets: Vec<EncodedAudioFrame> = frames.try_iter().collect();
        assert_eq!(packets.len(), 60);
        let elapsed = clock.now - epoch;
        assert_eq!(dropped.load(std::sync::atomic::Ordering::Relaxed), 0);
        // 60 packets take 1.18 s on virtual time (the first is due at once): 50 a second, on time.
        assert_eq!(elapsed, Duration::from_millis(1180));
        for (n, packet) in packets.iter().enumerate() {
            assert_eq!(packet.capture_time - epoch, Duration::from_millis(20 * n as u64));
            assert_eq!(packet.samples, 960);
            assert!(!packet.discontinuity);
            // Silence is every sample zero: all but the three packets the 50 ms pulse touches.
            assert_eq!(packet.silence, n % 50 >= 3, "packet {n}");
        }
        // Valid Opus: each decodes to 20 ms; the pulse is in the first 50 ms of each second.
        let mut decoder = OpusDecoder::new();
        let levels: Vec<f32> = packets.iter().map(|p| rms(&decoder.decode(&p.data).unwrap())).collect();
        assert!(levels[..2].iter().all(|l| *l > 0.2), "{levels:?}");
        assert!(levels[5..48].iter().all(|l| *l < 0.01), "{levels:?}");
        assert!(levels[50] > 0.2 && levels[51] > 0.2, "{levels:?}");
        let report = control.take_report();
        assert_eq!(report.encode_ms.len(), 60);
        assert_eq!(report.frames_dropped_stale, 0);
    }

    #[test]
    fn started_after_its_epoch_the_tone_keeps_to_the_epochs_frames() {
        let control = Arc::new(AudioControl::new(128_000, 10));
        let (sink, frames, _) = audio_frame_channel(8);
        // The transport connected 1.234 s after the epoch.
        let epoch = Instant::now() - Duration::from_millis(1234);
        let started = Instant::now();
        let running = {
            let control = control.clone();
            std::thread::spawn(move || ToneAudioSource::new(epoch).run(sink, &control))
        };
        let first = frames.recv_timeout(Duration::from_secs(2)).expect("a packet");
        let second = frames.recv_timeout(Duration::from_secs(2)).expect("a packet");
        control.stop();
        running.join().unwrap();
        let offset = first.capture_time - epoch;
        assert_eq!(offset.as_nanos() % 10_000_000, 0, "{offset:?}");
        // The frame due when its thread started, within a frame of the start.
        let frame = Duration::from_millis(10);
        assert!(first.capture_time + frame > started && first.capture_time < started + frame);
        assert_eq!(second.capture_time - first.capture_time, Duration::from_millis(10));
        assert_eq!(first.samples, 480);
    }

    #[test]
    fn a_delayed_tone_pushes_each_packet_that_long_after_its_capture_time_which_stays() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let (sink, frames, _) = audio_frame_channel(64);
        let delay = Duration::from_millis(29);
        let epoch = Instant::now();
        let running = {
            let control = control.clone();
            std::thread::spawn(move || ToneAudioSource::new(epoch).delayed(delay).run(sink, &control))
        };
        let mut arrivals = Vec::new();
        for _ in 0..10 {
            let packet = frames.recv_timeout(Duration::from_secs(2)).expect("a packet");
            arrivals.push((packet, Instant::now()));
        }
        control.stop();
        running.join().unwrap();
        for (n, (packet, arrived)) in arrivals.iter().enumerate() {
            // On the epoch's grid as without the delay.
            assert_eq!(packet.capture_time - epoch, Duration::from_millis(20 * n as u64));
            // Never before its capture time and the delay; after it by no more than a loaded
            // machine's sleep oversleeps (Windows wakes in steps of up to 15.6 ms).
            let late = arrived.saturating_duration_since(packet.capture_time);
            assert!(late >= delay && late < delay + Duration::from_millis(60), "packet {n}: {late:?}");
        }
        // The delay is what the statistics call the capture delay, as for a real capture.
        let report = control.take_report();
        assert_eq!(report.capture_delay_ms.len(), 10);
        assert!(report.capture_delay_ms.iter().all(|ms| (29.0..89.0).contains(ms)), "{:?}", report.capture_delay_ms);
    }

    #[test]
    fn an_encoder_that_does_not_open_fails_the_audio() {
        // A bitrate libopus refuses.
        let control = AudioControl::new(0, 20);
        let (sink, _frames, _) = audio_frame_channel(8);
        ToneAudioSource::new(Instant::now()).run(sink, &control);
        assert!(control.failure().is_some_and(|f| f.contains("opus")), "{:?}", control.failure());
    }

    #[test]
    fn beeps_and_a_steady_tone_take_their_frequency_and_length() {
        let beeps = pulse().beeps(440.0, Duration::from_millis(300));
        // 300 ms of tone a second, mono, then silence to the next second.
        let second = beeps.pcm(0, 48_000, 1);
        assert_eq!(second.len(), 48_000);
        assert!((rms(&second[..14_400]) - 0.5 / 2f32.sqrt()).abs() < 0.01);
        assert!(second[14_400..].iter().all(|s| *s == 0.0));
        assert_eq!(beeps.pcm(48_000, 960, 1), beeps.pcm(0, 960, 1));
        // 440 Hz: a cycle in 109.1 samples, so the first peak is at sample 27.
        assert!((second[27] - 0.5).abs() < 0.001, "{}", second[27]);
        // Stereo carries the same sample on both channels.
        let stereo = beeps.pcm(0, 960, 2);
        assert!(stereo.chunks(2).zip(&second[..960]).all(|(pair, s)| pair == [*s, *s]));
        let steady = pulse().steady(440.0);
        assert!((rms(&steady.pcm(0, 48_000, 1)) - 0.5 / 2f32.sqrt()).abs() < 0.01);
        assert!(steady.pcm(30_000, 960, 1).iter().any(|s| *s != 0.0));
        // The pulse as it always was.
        assert_eq!(pulse().on_samples, 2_400);
        assert_eq!(pulse().hz, 1000.0);
    }

    #[test]
    fn a_microphones_beeps_are_mono_voice_packets_with_their_level_and_dtx_between() {
        let settings = OpusSettings { bitrate: 96_000, ptime_ms: 20, channels: 1, application: OpusApplication::Voip, fec: true, dtx: true, complexity: 9 };
        let control = Arc::new(AudioControl::with_settings(settings));
        let (sink, frames, _) = audio_frame_channel(128);
        let epoch = Instant::now();
        let mut clock = FakeClock { now: epoch, max_waits: 60, waits: 0 };
        ToneAudioSource::new(epoch).beeps(440.0, Duration::from_millis(300)).run_with_clock(sink, &control, &mut clock);
        let packets: Vec<EncodedAudioFrame> = frames.try_iter().collect();
        assert_eq!(packets.len(), 60);
        let mut decoder = OpusDecoder::new();
        for (i, packet) in packets.iter().enumerate() {
            let n = ((packet.capture_time - epoch).as_nanos() / 20_000_000) as usize;
            assert_eq!(n, i);
            assert_eq!(packet.samples, 960);
            let beeping = n % 50 < 15;
            assert_eq!(packet.silence, !beeping, "packet {n}");
            // A sine of 0.5 is -9 dBov; silence the floor.
            assert_eq!(packet.audio_level, Some(if beeping { 9 } else { 127 }), "packet {n}");
            if beeping {
                assert!(packet.data.len() > 2, "packet {n}: {}", packet.data.len());
            }
            assert!(decoder.decode(&packet.data).is_ok());
        }
        // Between the beeps the encoder goes into DTX: packets of its header alone.
        assert!(packets[15..50].iter().filter(|p| p.data.len() <= 2).count() > 15, "{:?}", packets.iter().map(|p| p.data.len()).collect::<Vec<_>>());
    }
}
