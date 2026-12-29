// Made-up devices, for tests that must neither record nor play anything on the machine they run
// on: an input that makes a steady tone, one that makes the same tone but is slow to open, one
// that makes digital silence, an output that pulls the mixer as a device would and throws the
// sound away, and one that does the same but is slow to open. Each runs on a thread of its own, paced by the clock in 10 ms periods, and tells the
// same stream events a device of the OS's tells. A host chooses them for every stream of a
// `VoiceAudio` with `VoiceAudio::open_with` and `Devices::Test`; nothing of the OS's audio is
// opened then, its device list included.

use std::{
    f32::consts::TAU,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use audio_capture_core::{
    Device, DeviceInfo, DeviceList, Direction, InputBlock, InputConfig, OUTPUT_CHANNELS,
    OutputBlock, OutputConfig, StreamEvent, StreamInfo,
};

use crate::DeviceLists;

/// The input that makes a steady 440 Hz tone at -20 dBFS: the default input.
pub const TEST_TONE: &str = "test-tone";
/// The input that makes the tone, as `TEST_TONE`, but opens only `SLOW_OPEN` after it is asked:
/// a device whose open keeps the OS busy.
pub const TEST_SLOW_TONE: &str = "test-slow-tone";
/// How long `TEST_SLOW_TONE` takes to open.
pub const SLOW_OPEN: Duration = Duration::from_millis(2_500);
/// The input that makes digital silence.
pub const TEST_SILENCE: &str = "test-silence";
/// The output that throws what it pulls away: the default output.
pub const TEST_OUTPUT: &str = "test-output";
/// An output as `TEST_OUTPUT` that opens only `SLOW_OUTPUT_OPEN` after it is asked, as a Bluetooth
/// one or one that sleeps does. In no list, as an output of another program's may be.
pub const TEST_SLOW_OUTPUT: &str = "test-slow-output";
/// How long `TEST_SLOW_OUTPUT` takes to open.
pub const SLOW_OUTPUT_OPEN: Duration = Duration::from_millis(800);

const TONE_HZ: f32 = 440.0;
/// -20 dBFS of a sine's mean power.
const TONE_AMPLITUDE: f32 = 0.141;
const RATE: f32 = 48_000.0;
/// A thread this far behind its clock skips ahead, as a device that lost audio does.
const BEHIND: Duration = Duration::from_millis(50);

/// Which devices a `VoiceAudio` opens its streams on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Devices {
    /// The OS's: PipeWire on Linux, WASAPI on Windows.
    #[default]
    Os,
    /// The made-up ones of this module, for tests.
    Test,
}

fn info(id: &str, name: &str, direction: Direction, default: bool) -> DeviceInfo {
    DeviceInfo {
        id: id.into(),
        name: name.into(),
        direction,
        is_default: default,
        is_default_communications: default,
        sample_rate: Some(48_000),
        channels: Some(2),
        engine_periods: None,
    }
}

/// The made-up devices, as the OS's list would name them.
pub fn test_device_list() -> DeviceList {
    DeviceList {
        inputs: vec![
            info(TEST_TONE, "Test tone", Direction::Input, true),
            info(TEST_SILENCE, "Test silence", Direction::Input, false),
            info(TEST_SLOW_TONE, "Test slow tone", Direction::Input, false),
        ],
        outputs: vec![info(TEST_OUTPUT, "Test output", Direction::Output, true)],
    }
}

/// The made-up devices, as a host shows them.
pub fn test_device_lists() -> DeviceLists {
    DeviceLists::from(&test_device_list())
}

/// Outputs whose id starts with this keep what they pull, for this crate's own tests: each test
/// names one of its own, and reads it back with `recorded`. In no list.
#[cfg(test)]
pub(crate) const RECORDING_OUTPUT: &str = "test-recording-output-";

#[cfg(test)]
static RECORDED: std::sync::Mutex<std::collections::BTreeMap<String, Vec<f32>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Everything the recording output `device` has pulled, interleaved stereo.
#[cfg(test)]
pub(crate) fn recorded(device: &str) -> Vec<f32> {
    let recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    recorded.get(device).cloned().unwrap_or_default()
}

/// The made-up device `device` names in `direction`'s list, or why there is none.
fn resolve(device: &Device, direction: Direction) -> Result<&'static str, String> {
    #[cfg(test)]
    if let (Device::Id(id), Direction::Output) = (device, direction)
        && id.starts_with(RECORDING_OUTPUT)
    {
        return Ok(id.clone().leak());
    }
    let (default, ids): (&'static str, &[&'static str]) = match direction {
        Direction::Input => (TEST_TONE, &[TEST_TONE, TEST_SILENCE, TEST_SLOW_TONE]),
        Direction::Output => (TEST_OUTPUT, &[TEST_OUTPUT, TEST_SLOW_OUTPUT]),
    };
    match device {
        Device::Default | Device::DefaultCommunications => Ok(default),
        Device::Id(id) => ids
            .iter()
            .find(|known| *known == id)
            .copied()
            .ok_or_else(|| "no such test device".to_string()),
    }
}

/// A running made-up stream. Stops when stopped or dropped.
pub(crate) struct TestStream {
    device_id: String,
    period_frames: u32,
    latency_us: AtomicU64,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl TestStream {
    pub fn info(&self) -> StreamInfo {
        let us = self.latency_us.load(Ordering::Acquire);
        StreamInfo {
            device_id: Some(self.device_id.clone()),
            os_period_frames: Some(self.period_frames),
            latency: (us > 0).then(|| Duration::from_micros(us)),
            realtime: Some(false),
            xruns: 0,
            ended: self.ended.load(Ordering::Acquire),
        }
    }

    #[cfg(test)]
    pub fn set_latency(&self, latency: Option<Duration>) {
        let us = latency.map_or(0, |d| d.as_micros().min(u128::from(u64::MAX)) as u64);
        self.latency_us.store(us, Ordering::Release);
    }

    /// Stops and waits for the stream's thread.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        self.ended.store(true, Ordering::Release);
    }
}

impl Drop for TestStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs `period` every `period_frames` by the clock on a thread of its own, after telling the
/// stream open on `device_id`.
fn spawn(
    device_id: &'static str,
    period_frames: u32,
    mut on_event: impl FnMut(StreamEvent) + Send + 'static,
    mut period: impl FnMut(Instant, bool) + Send + 'static,
) -> Result<TestStream, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let length = Duration::from_nanos(u64::from(period_frames) * 1_000_000_000 / 48_000);
    let join = {
        let stop = stop.clone();
        std::thread::Builder::new()
            .name(format!("pylon-voice-audio {device_id}"))
            .spawn(move || {
                // Told once the stream is open, as an OS stream tells it; never from a period.
                on_event(StreamEvent::Opened {
                    device_id: device_id.into(),
                });
                let mut next = Instant::now();
                let mut broken = false;
                while !stop.load(Ordering::Acquire) {
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                        continue;
                    }
                    if now.saturating_duration_since(next) > BEHIND {
                        next = now;
                        broken = true;
                    }
                    period(next, std::mem::take(&mut broken));
                    next += length;
                }
            })
            .map_err(|error| format!("no thread for the test device: {error}"))?
    };
    Ok(TestStream {
        device_id: device_id.into(),
        period_frames,
        latency_us: AtomicU64::new(10_000),
        stop,
        ended,
        join: Some(join),
    })
}

/// A made-up input: the tone or silence, in blocks of the config's period.
pub(crate) fn open_input(
    config: InputConfig,
    mut on_block: impl for<'a> FnMut(&InputBlock<'a>) + Send + 'static,
    on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<TestStream, String> {
    let device = resolve(&config.device, Direction::Input).map_err(|error| {
        if resolve(&config.device, Direction::Output).is_ok() {
            "the test devices have no loopback".to_string()
        } else {
            error
        }
    })?;
    if !matches!(config.channels, 1 | 2) {
        return Err(format!(
            "{} channels: a capture is mono or stereo",
            config.channels
        ));
    }
    let channels = usize::from(config.channels);
    let frames = config.period_frames as usize;
    let tone = device != TEST_SILENCE;
    if device == TEST_SLOW_TONE {
        std::thread::sleep(SLOW_OPEN);
    }
    let mut samples = vec![0.0f32; frames * channels];
    let mut phase = 0.0f32;
    let step = TAU * TONE_HZ / RATE;
    spawn(
        device,
        config.period_frames,
        on_event,
        move |capture_time, discontinuity| {
            if tone {
                for frame in samples.chunks_mut(channels) {
                    let value = TONE_AMPLITUDE * phase.sin();
                    frame.fill(value);
                    phase = (phase + step) % TAU;
                }
            }
            on_block(&InputBlock {
                samples: &samples,
                channels: config.channels,
                capture_time,
                discontinuity,
            });
        },
    )
}

/// A made-up output: pulls a period of stereo each period and throws it away.
pub(crate) fn open_output(
    config: OutputConfig,
    mut pull: impl for<'a> FnMut(&mut OutputBlock<'a>) + Send + 'static,
    on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<TestStream, String> {
    let device = resolve(&config.device, Direction::Output)?;
    if device == TEST_SLOW_OUTPUT {
        std::thread::sleep(SLOW_OUTPUT_OPEN);
    }
    let frames = config.requested_os_period_frames as usize;
    let mut samples = vec![0.0f32; frames * usize::from(OUTPUT_CHANNELS)];
    let latency = Duration::from_millis(10);
    spawn(
        device,
        config.requested_os_period_frames,
        on_event,
        move |due, _| {
            samples.fill(0.0);
            pull(&mut OutputBlock {
                samples: &mut samples,
                play_time: due + latency,
            });
            #[cfg(test)]
            if device.starts_with(RECORDING_OUTPUT) {
                let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
                recorded
                    .entry(device.to_owned())
                    .or_default()
                    .extend_from_slice(&samples);
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn the_default_input_is_the_tone_and_an_unknown_id_is_not_there() {
        assert_eq!(resolve(&Device::Default, Direction::Input), Ok(TEST_TONE));
        assert_eq!(
            resolve(&Device::Id(TEST_SILENCE.into()), Direction::Input),
            Ok(TEST_SILENCE)
        );
        assert_eq!(
            resolve(&Device::Default, Direction::Output),
            Ok(TEST_OUTPUT)
        );
        assert!(resolve(&Device::Id("alsa_input.usb".into()), Direction::Input).is_err());
        // An output's id is no input.
        assert!(resolve(&Device::Id(TEST_OUTPUT.into()), Direction::Input).is_err());
        let lists = test_device_lists();
        assert_eq!(lists.inputs.len(), 3);
        assert!(lists.inputs.iter().any(|d| d.id == TEST_TONE && d.default));
        assert!(
            lists
                .outputs
                .iter()
                .any(|d| d.id == TEST_OUTPUT && d.default)
        );
    }

    #[test]
    fn the_tone_input_tells_its_open_then_delivers_paced_blocks_of_the_tone() {
        let (events, events_rx) = channel();
        let (blocks, blocks_rx) = channel();
        let config = InputConfig {
            device: Device::Default,
            channels: 1,
            period_frames: 480,
        };
        let mut stream = open_input(
            config,
            move |block| {
                let peak = block.samples.iter().fold(0.0f32, |a, s| a.max(s.abs()));
                let _ = blocks.send((block.samples.len(), block.capture_time, peak));
            },
            move |event| {
                let _ = events.send(event);
            },
        )
        .unwrap();
        assert_eq!(
            events_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            StreamEvent::Opened {
                device_id: TEST_TONE.into()
            }
        );
        let got: Vec<_> = (0..10)
            .map(|_| blocks_rx.recv_timeout(Duration::from_secs(1)).unwrap())
            .collect();
        stream.stop();
        assert!(stream.info().ended);
        for pair in got.windows(2) {
            assert_eq!(pair[1].1 - pair[0].1, Duration::from_millis(10));
        }
        assert!(
            got.iter()
                .all(|(len, _, peak)| *len == 480 && (0.13..0.15).contains(peak))
        );
    }

    #[test]
    fn the_output_pulls_a_period_of_stereo_and_refuses_an_unknown_device() {
        let (pulls, pulls_rx) = channel();
        let mut stream = open_output(
            OutputConfig {
                device: Device::Default,
                requested_os_period_frames: 480,
            },
            move |block| {
                let _ = pulls.send(block.samples.len());
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(pulls_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 960);
        stream.stop();
        assert!(
            open_output(
                OutputConfig {
                    device: Device::Id("hdmi".into()),
                    requested_os_period_frames: 480
                },
                |_| {},
                |_| {}
            )
            .is_err()
        );
    }
}
