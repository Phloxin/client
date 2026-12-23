// The OS's audio as the share's audio. What the capture (native/audio-capture-core) delivers goes
// through a channel to the source's own thread, where the framer cuts it into packets on the
// timeline its capture times keep, and each packet is encoded and handed to the engine. The
// capture starts when the source runs, once the transport is connected, never at open.

use std::{
    sync::mpsc::{self, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

use super::{AudioControl, AudioFrameSink, EncodedAudioFrame, framer::Framer, opus};
use crate::PushError;

/// The longest the source waits for the OS before it looks at its stop. It waits less when the
/// framer is due to finish a frame of silence sooner, so a target that renders nothing still sends
/// a frame each frame's length.
const TICK: Duration = Duration::from_millis(10);
/// The longest the source's end waits for the capture to stop. A normal stop takes a few ms; one
/// stuck in the OS (WASAPI's activation waits up to 3 s) is left to finish on its own thread.
const STOP_WAIT: Duration = Duration::from_millis(100);

/// What the capture's thread hands over: audio as the OS delivered it (interleaved stereo, the
/// capture time of its first sample), or why it stopped.
enum Delivered {
    Pcm(Vec<f32>, Instant),
    Failed(String),
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Why the capture's packets stopped.
enum End {
    /// The source was stopped or the engine is gone.
    Stopped,
    /// The capture failed or ended by itself.
    Capture(String),
    /// The encoder failed.
    Encoder(String),
}

/// Clock and delivery wait seam so capture framing rules can be driven on virtual time in tests.
trait CaptureClock {
    fn now(&self) -> Instant;
    fn recv(&mut self, deliveries: &mpsc::Receiver<Delivered>, timeout: Duration) -> Result<Delivered, RecvTimeoutError>;
}

struct RealClock;

impl CaptureClock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn recv(&mut self, deliveries: &mpsc::Receiver<Delivered>, timeout: Duration) -> Result<Delivered, RecvTimeoutError> {
        deliveries.recv_timeout(timeout)
    }
}

/// Starts a capture with `start`, which hands what it delivers to the sender it is given, and runs
/// it until the source is stopped, the engine is gone, or the capture or the encoder fails. A
/// capture that cannot start, fails or ends fails the audio. The capture is stopped on the way
/// out, waited for at most `STOP_WAIT`.
fn run_capture<C: Send + 'static>(start: impl FnOnce(Sender<Delivered>) -> Result<C, String>, sink: AudioFrameSink, control: &AudioControl) {
    run_capture_with_clock(start, sink, control, RealClock);
}

fn run_capture_with_clock<C: Send + 'static>(
    start: impl FnOnce(Sender<Delivered>) -> Result<C, String>,
    mut sink: AudioFrameSink,
    control: &AudioControl,
    mut clock: impl CaptureClock,
) {
    let samples = control.frame_samples();
    let mut encoder = match opus::OpusEncoder::new(control.bitrate(), samples, control.loss_perc()) {
        Ok(encoder) => encoder,
        Err(error) => {
            control.fail(error);
            return;
        }
    };
    let (delivered, deliveries) = mpsc::channel();
    let started = clock.now();
    let capture = match start(delivered) {
        Ok(capture) => capture,
        Err(error) => {
            control.fail(format!("audio capture: {error}"));
            return;
        }
    };
    tracing::info!(libopus = %opus::version(), bitrate = control.bitrate(), ptime_ms = control.ptime_ms(), "audio capture started");
    // The timeline starts with the capture: a target silent from the start still sends.
    let mut framer = Framer::new(started, samples);
    let mut reported_stale = 0;
    let end = loop {
        if control.stopped() {
            break End::Stopped;
        }
        match clock.recv(&deliveries, framer.wait(clock.now(), TICK)) {
            Ok(Delivered::Pcm(pcm, capture_time)) => framer.push(&pcm, capture_time),
            Ok(Delivered::Failed(message)) => break End::Capture(message),
            Err(RecvTimeoutError::Timeout) => framer.tick(clock.now()),
            // The capture's thread is gone without saying why.
            Err(RecvTimeoutError::Disconnected) => break End::Capture("ended".into()),
        }
        if let Err(end) = send_ready(&mut framer, &mut encoder, &mut sink, control, &mut reported_stale, &clock) {
            break end;
        }
    };
    release(capture);
    match end {
        End::Stopped => tracing::info!("audio capture stopped"),
        End::Capture(message) => control.fail(format!("audio capture: {message}")),
        End::Encoder(message) => control.fail(message),
    }
}

/// Encodes and hands over every frame the framer has finished, reading the loss to protect
/// against for each. Frames too late to send are dropped by the framer and counted; `reported` is
/// the count the report has.
fn send_ready(
    framer: &mut Framer,
    encoder: &mut opus::OpusEncoder,
    sink: &mut AudioFrameSink,
    control: &AudioControl,
    reported: &mut u64,
    clock: &impl CaptureClock,
) -> Result<(), End> {
    let now = clock.now();
    while let Some(frame) = framer.pop(now) {
        let began = clock.now();
        let encode_began = Instant::now();
        let data = encoder.set_loss_perc(control.loss_perc()).and_then(|()| encoder.encode(&frame.samples)).map_err(End::Encoder)?;
        let encode_ms = ms(encode_began.elapsed());
        let stale = framer.frames_dropped_stale();
        control.update_report(|report| {
            report.encode_ms.push(encode_ms);
            report.capture_delay_ms.push(ms(began.saturating_duration_since(frame.capture_time)));
            report.frames_dropped_stale = stale;
        });
        *reported = stale;
        let packet = EncodedAudioFrame {
            data,
            capture_time: frame.capture_time,
            samples: control.frame_samples(),
            silence: frame.silence,
            discontinuity: frame.discontinuity,
            audio_level: None,
        };
        // A packet the engine had no room for is counted by the sink.
        if sink.push(packet) == Err(PushError::Closed) {
            return Err(End::Stopped);
        }
    }
    let stale = framer.frames_dropped_stale();
    if stale != *reported {
        control.update_report(|report| report.frames_dropped_stale = stale);
        *reported = stale;
    }
    Ok(())
}

/// Stops `capture` on a thread of its own and waits up to `STOP_WAIT` for it: a normal stop is
/// over before the source ends (so a process that exits after the engine's close does not cut the
/// OS's teardown short), and a capture stuck in the OS does not hold up the source's end, and with
/// it the engine's close.
fn release<C: Send + 'static>(capture: C) {
    let (stopped, stop) = mpsc::channel::<()>();
    let stopping = std::thread::Builder::new().name("pylon-media audio stop".into()).spawn(move || {
        drop(capture);
        let _ = stopped.send(());
    });
    match stopping {
        // Stopped, or its thread ended without saying so: either way over.
        Ok(_) => {
            if stop.recv_timeout(STOP_WAIT) == Err(RecvTimeoutError::Timeout) {
                tracing::warn!(wait_ms = STOP_WAIT.as_millis() as u64, "audio capture still stopping, left to finish");
            }
        }
        // When no thread can be made, the closure and the capture in it are dropped here instead.
        Err(error) => tracing::warn!(%error, "audio capture stopped on the source's thread"),
    }
}

#[cfg(feature = "capture")]
pub use os::CapturedAudioSource;

#[cfg(feature = "capture")]
mod os {
    use std::sync::mpsc::Sender;

    use audio_capture_core::{Capture, CaptureMode};

    use super::{Delivered, run_capture};
    use crate::audio::{AudioControl, AudioFrameSink, AudioSource};

    /// The OS's audio in `mode`: one application's (by its window or process), the system's, or
    /// the system's but a process tree's. PipeWire on Linux, WASAPI process loopback on Windows.
    pub struct CapturedAudioSource {
        mode: CaptureMode,
    }

    impl CapturedAudioSource {
        pub fn new(mode: CaptureMode) -> Self {
            CapturedAudioSource { mode }
        }
    }

    fn start(mode: CaptureMode, delivered: Sender<Delivered>) -> Result<Capture, String> {
        let failed = delivered.clone();
        audio_capture_core::start(
            mode,
            move |pcm| {
                let _ = delivered.send(Delivered::Pcm(pcm.samples, pcm.capture_time));
            },
            move |message| {
                let _ = failed.send(Delivered::Failed(message));
            },
        )
    }

    impl AudioSource for CapturedAudioSource {
        fn run(&mut self, sink: AudioFrameSink, control: &AudioControl) {
            tracing::info!(mode = ?self.mode, "audio capture");
            let mode = self.mode.clone();
            run_capture(move |delivered| start(mode, delivered), sink, control);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{CHANNELS, audio_frame_channel, framer::STALE, opus::OpusDecoder};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    const MS: Duration = Duration::from_millis(1);
    /// One sample's length at 48 kHz, to the microsecond above.
    const SAMPLE: Duration = Duration::from_micros(21);

    /// A capture on a thread of its own, as the OS's: `deliver` runs there with the sender, and the
    /// capture's stop takes `stop_takes` (a capture stuck in the OS).
    struct FakeCapture {
        stop: Arc<AtomicBool>,
        stop_takes: Duration,
        stopped: Arc<Mutex<Option<Instant>>>,
    }

    impl Drop for FakeCapture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            std::thread::sleep(self.stop_takes);
            *self.stopped.lock().unwrap() = Some(Instant::now());
        }
    }

    /// Starts a fake capture whose thread runs `deliver` until it returns or the capture stops.
    fn fake(
        stop_takes: Duration,
        stopped: Arc<Mutex<Option<Instant>>>,
        deliver: impl FnOnce(Sender<Delivered>, Arc<AtomicBool>) + Send + 'static,
    ) -> impl FnOnce(Sender<Delivered>) -> Result<FakeCapture, String> {
        move |sender| {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            std::thread::spawn(move || deliver(sender, flag));
            Ok(FakeCapture { stop, stop_takes, stopped })
        }
    }

    /// 10 ms of a 1 kHz sine at 0.5 from sample `first` on, both channels.
    fn sine(first: usize) -> Vec<f32> {
        (first..first + 480)
            .flat_map(|n| [(std::f32::consts::TAU * 1000.0 * n as f32 / 48_000.0).sin() * 0.5; CHANNELS])
            .collect()
    }

    fn rms(pcm: &[f32]) -> f32 {
        (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32).sqrt()
    }

    /// Runs the source on a thread of its own, as the engine does.
    fn running<C: Send + 'static>(
        start: impl FnOnce(Sender<Delivered>) -> Result<C, String> + Send + 'static,
        control: &Arc<AudioControl>,
        capacity: usize,
    ) -> (std::thread::JoinHandle<()>, mpsc::Receiver<EncodedAudioFrame>, Arc<std::sync::atomic::AtomicU64>) {
        let (sink, frames, dropped) = audio_frame_channel(capacity);
        let control = control.clone();
        (std::thread::spawn(move || run_capture(start, sink, &control)), frames, dropped)
    }

    /// What the OS delivers in real time: 10 ms chunks of the sine, each captured over the 12 to
    /// 2 ms before it arrives, `chunks` of them (without end for `None`), then nothing, as from a
    /// target that renders nothing.
    fn real_time(chunks: Option<u32>) -> impl FnOnce(Sender<Delivered>, Arc<AtomicBool>) + Send + 'static {
        move |sender, stop| {
            let first = Instant::now();
            for n in 0..chunks.unwrap_or(u32::MAX) {
                let due = first + n * 10 * MS + 10 * MS;
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                if stop.load(Ordering::Relaxed) || sender.send(Delivered::Pcm(sine(n as usize * 480), due - 12 * MS)).is_err() {
                    return;
                }
            }
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(5 * MS);
            }
        }
    }

    struct FakeClock {
        now: Instant,
        schedule: std::collections::VecDeque<(Instant, Delivered)>,
        stop_at: Instant,
        control: Arc<AudioControl>,
    }

    impl CaptureClock for FakeClock {
        fn now(&self) -> Instant {
            self.now
        }

        fn recv(&mut self, _deliveries: &mpsc::Receiver<Delivered>, timeout: Duration) -> Result<Delivered, RecvTimeoutError> {
            if self.now >= self.stop_at {
                self.control.stop();
                return Err(RecvTimeoutError::Timeout);
            }
            if let Some((due, _)) = self.schedule.front()
                && *due <= self.now + timeout
            {
                let (due, item) = self.schedule.pop_front().unwrap();
                if due > self.now {
                    self.now = due;
                }
                return Ok(item);
            }
            self.now += timeout;
            Err(RecvTimeoutError::Timeout)
        }
    }

    #[test]
    fn delivered_audio_goes_out_as_opus_on_its_capture_times_and_silence_fills_the_quiet() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let stopped = Arc::new(Mutex::new(None));
        let (sink, frames, dropped) = audio_frame_channel(64);
        // 400 ms of audio (chunks arriving 12 ms after their first sample was captured), then
        // nothing until 50 frames (20 sine + 30 silence) have been emitted on virtual time.
        let epoch = Instant::now();
        let schedule = (0..40u32)
            .map(|n| {
                let due = epoch + n * 10 * MS + 10 * MS;
                (due, Delivered::Pcm(sine(n as usize * 480), due - 12 * MS))
            })
            .collect();
        let clock = FakeClock { now: epoch, schedule, stop_at: epoch + 1018 * MS, control: control.clone() };
        let stopped_flag = stopped.clone();
        let start = move |_sender: Sender<Delivered>| {
            Ok::<_, String>(FakeCapture { stop: Arc::new(AtomicBool::new(false)), stop_takes: Duration::ZERO, stopped: stopped_flag })
        };
        run_capture_with_clock(start, sink, &control, clock);
        let packets: Vec<EncodedAudioFrame> = frames.try_iter().collect();
        assert_eq!(packets.len(), 50);
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        assert_eq!(control.failure(), None);

        // Every packet 20 ms, valid Opus. The OS's audio first: 20 packets of the sine, captured
        // 20 ms apart. Then the framer's zeros, flagged as silence, on the same timeline.
        let mut decoder = OpusDecoder::new();
        let levels: Vec<f32> = packets.iter().map(|p| rms(&decoder.decode(&p.data).unwrap())).collect();
        assert!(packets.iter().all(|p| p.samples == 960 && !p.discontinuity), "{packets:?}");
        let audible = packets.iter().take_while(|p| !p.silence).count();
        assert_eq!(audible, 20, "{audible} packets before the silence");
        assert!(levels[5..audible - 1].iter().all(|l| (0.3..0.4).contains(l)), "{levels:?}");
        assert!(packets[audible..].iter().all(|p| p.silence), "{packets:?}");
        assert!(levels[audible + 2..].iter().all(|l| *l < 0.01), "{levels:?}");
        // Within a sample: the silence is filled up to a time, in whole samples.
        for pair in packets.windows(2) {
            let step = pair[1].capture_time - pair[0].capture_time;
            assert!(step.abs_diff(20 * MS) < SAMPLE, "{step:?}");
        }

        // The report: a capture delay and an encode time for every packet, nothing stale.
        let report = control.take_report();
        assert_eq!(report.encode_ms.len(), report.capture_delay_ms.len());
        assert_eq!(report.encode_ms.len(), 50);
        assert_eq!(report.frames_dropped_stale, 0);
        // A frame of the OS's audio is finished when its last chunk arrives: 20 ms after its
        // first sample was captured plus the 2 ms arrival lag.
        let mut delays = report.capture_delay_ms[..audible].to_vec();
        delays.sort_by(f64::total_cmp);
        assert!((20.0..40.0).contains(&delays[delays.len() / 2]), "{delays:?}");
        // The capture was stopped on the release thread (allow extra time if the OS delays it).
        let deadline = Instant::now() + Duration::from_secs(2);
        while stopped.lock().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(MS);
        }
        assert!(stopped.lock().unwrap().is_some(), "the capture was not stopped");
    }

    #[test]
    fn a_capture_that_delivers_nothing_from_the_start_sends_silence_at_50_packets_a_second() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let start = fake(Duration::ZERO, Arc::default(), |_sender, stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(5 * MS);
            }
        });
        let began = Instant::now();
        let (source, frames, _) = running(start, &control, 64);
        let (packets, arrivals): (Vec<EncodedAudioFrame>, Vec<Instant>) =
            (0..25).map(|_| (frames.recv_timeout(Duration::from_secs(2)).expect("a packet"), Instant::now())).unzip();
        let elapsed = began.elapsed();
        control.stop();
        source.join().unwrap();
        // 25 packets of 20 ms from the start, the last finished 20 ms after its end and a little.
        assert!(elapsed >= 520 * MS && elapsed < 700 * MS, "{elapsed:?}");
        // One at a time, 20 ms apart, not in pairs (a thread the OS holds up may yet send two).
        let pairs = arrivals.windows(2).filter(|w| w[1] - w[0] < 5 * MS).count();
        assert!(pairs <= 2, "{:?}", arrivals.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>());
        assert!(packets.iter().all(|p| p.silence && !p.discontinuity));
        // The first packet is stamped with when its audio began, not when it was sent, which is
        // only after its 20 ms are over; the next one's stamp is 20 ms later.
        let age = arrivals[0].saturating_duration_since(packets[0].capture_time);
        assert!(age >= 15 * MS, "{age:?}");
        let step = packets[1].capture_time.saturating_duration_since(packets[0].capture_time);
        assert!(step.abs_diff(20 * MS) < MS, "{step:?}");
    }

    #[test]
    fn a_capture_that_fails_or_ends_fails_the_audio_and_the_capture_is_stopped() {
        for (deliver, message) in [
            (Some("stream error: connection lost"), "audio capture: stream error: connection lost"),
            (None, "audio capture: ended"),
        ] {
            let control = Arc::new(AudioControl::new(128_000, 20));
            let stopped = Arc::new(Mutex::new(None));
            let start = fake(Duration::ZERO, stopped.clone(), move |sender, _stop| {
                for n in 0..10u32 {
                    let _ = sender.send(Delivered::Pcm(sine(n as usize * 480), Instant::now()));
                    std::thread::sleep(10 * MS);
                }
                if let Some(message) = deliver {
                    let _ = sender.send(Delivered::Failed(message.into()));
                }
                // The capture's thread ends: its sender goes.
            });
            let (source, frames, _) = running(start, &control, 64);
            source.join().unwrap();
            assert_eq!(control.failure().as_deref(), Some(message));
            // What came before was sent.
            assert!(frames.try_iter().count() >= 3);
            for _ in 0..100 {
                if stopped.lock().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(MS);
            }
            assert!(stopped.lock().unwrap().is_some(), "{message}: the capture was not stopped");
        }
    }

    #[test]
    fn a_capture_that_cannot_start_fails_the_audio_at_once() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let (source, frames, _) = running(|_sender| Err::<(), _>("pipewire connect: Creation failed".to_string()), &control, 8);
        source.join().unwrap();
        assert_eq!(control.failure().as_deref(), Some("audio capture: pipewire connect: Creation failed"));
        assert!(frames.try_recv().is_err());
        // An encoder that does not open fails the audio before any capture starts.
        let control = Arc::new(AudioControl::new(0, 20));
        let started = Arc::new(AtomicBool::new(false));
        let was_started = started.clone();
        let (source, _frames, _) = running(
            move |_sender| {
                was_started.store(true, Ordering::Relaxed);
                Ok(())
            },
            &control,
            8,
        );
        source.join().unwrap();
        assert!(control.failure().is_some_and(|f| f.contains("opus")), "{:?}", control.failure());
        assert!(!started.load(Ordering::Relaxed));
    }

    #[test]
    fn stopping_is_prompt_even_while_the_capture_is_stuck_in_the_os() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let stopped = Arc::new(Mutex::new(None));
        // A capture whose stop takes 3 s, as a WASAPI activation that never answers.
        let start = fake(Duration::from_secs(3), stopped.clone(), |_sender, stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(5 * MS);
            }
        });
        let (source, frames, _) = running(start, &control, 64);
        frames.recv_timeout(Duration::from_secs(2)).expect("a packet");
        let stopping = Instant::now();
        control.stop();
        source.join().unwrap();
        // The source waits for the stop 100 ms, then leaves it to finish.
        let took = stopping.elapsed();
        assert!(took >= STOP_WAIT && took < STOP_WAIT + 100 * MS, "{took:?}");
        assert!(stopped.lock().unwrap().is_none());
        assert_eq!(control.failure(), None);
    }

    #[test]
    fn a_capture_that_stops_promptly_has_stopped_when_the_source_ends() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let stopped = Arc::new(Mutex::new(None));
        // A capture whose stop takes 5 ms, as one woken at once.
        let start = fake(5 * MS, stopped.clone(), |_sender, stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(MS);
            }
        });
        let (source, frames, _) = running(start, &control, 64);
        frames.recv_timeout(Duration::from_secs(2)).expect("a packet");
        let stopping = Instant::now();
        control.stop();
        source.join().unwrap();
        let ended = Instant::now();
        assert!(ended - stopping < STOP_WAIT, "{:?}", ended - stopping);
        // Its teardown is over before the source returns, not cut off by what follows.
        assert!(stopped.lock().unwrap().is_some_and(|at| at >= stopping && at <= ended));
        assert_eq!(control.failure(), None);
    }

    #[test]
    fn the_engine_gone_ends_the_source_and_a_full_queue_is_counted_not_waited_for() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let start = fake(Duration::ZERO, Arc::default(), |_sender, stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(5 * MS);
            }
        });
        // Room for 2 packets that nobody takes: the rest are refused and counted.
        let (source, frames, dropped) = running(start, &control, 2);
        std::thread::sleep(200 * MS);
        assert!(dropped.load(Ordering::Relaxed) >= 3, "{}", dropped.load(Ordering::Relaxed));
        // The engine's end goes: the source returns by itself, without a failure.
        drop(frames);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !source.is_finished() {
            assert!(Instant::now() < deadline, "the source did not end");
            std::thread::sleep(5 * MS);
        }
        source.join().unwrap();
        assert_eq!(control.failure(), None);
    }

    #[test]
    fn a_source_that_falls_behind_drops_stale_frames_and_flags_the_next() {
        let control = Arc::new(AudioControl::new(128_000, 20));
        let start = fake(Duration::ZERO, Arc::default(), real_time(None));
        let (source, frames, _) = running(start, &control, 64);
        let before: Vec<EncodedAudioFrame> = (0..5).map(|_| frames.recv_timeout(Duration::from_secs(2)).expect("a packet")).collect();
        // The source's thread is held up for 300 ms (here on the report's lock, which it takes
        // after each frame) while the OS goes on delivering.
        control.update_report(|_| std::thread::sleep(300 * MS));
        let after: Vec<EncodedAudioFrame> = (0..10).map(|_| frames.recv_timeout(Duration::from_secs(2)).expect("a packet")).collect();
        control.stop();
        source.join().unwrap();
        assert!(before.iter().all(|p| !p.discontinuity && !p.silence));
        // Frames captured over 120 ms before they were finished are not sent. The next sent is
        // flagged, its capture time that much on from the one before; the rest follow on.
        let report = control.take_report();
        assert!((5..=12).contains(&report.frames_dropped_stale), "{}", report.frames_dropped_stale);
        let packets = [before, after].concat();
        let flagged: Vec<usize> = packets.iter().enumerate().filter(|(_, p)| p.discontinuity).map(|(n, _)| n).collect();
        assert_eq!(flagged.len(), 1, "{packets:?}");
        assert!(flagged[0] >= 5);
        let jump = packets[flagged[0]].capture_time - packets[flagged[0] - 1].capture_time;
        assert!(jump.abs_diff(20 * MS * (report.frames_dropped_stale as u32 + 1)) < SAMPLE, "{jump:?}");
        assert!(packets.iter().all(|p| !p.silence));
        // Nothing sent was captured more than 120 ms (and the encoding of the frames before it in
        // the same turn) before the encoder took it.
        assert!(report.capture_delay_ms.iter().all(|d| *d <= ms(STALE) + 5.0), "{:?}", report.capture_delay_ms);
    }
}
