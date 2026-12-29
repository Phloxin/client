//! Microphone capture and playback on a device of the OS's: PipeWire streams on Linux, WASAPI
//! shared mode on Windows. Always 48kHz f32; the OS converts from and to the device's own format.
//!
//! The audio runs on a thread of the stream's own at the priority the OS gives audio (PipeWire's
//! data loop thread, an MMCSS "Pro Audio" thread on Windows). Once a stream runs, that thread
//! neither allocates, locks nor logs; everything else (opening, following the default, telling
//! of events) happens elsewhere or between runs.
//!
//! No OS processing is asked for: no echo cancellation, noise suppression or gain control, no raw
//! mode, and on Windows the default stream category, not the communications one, with the
//! session opted out of ducking other applications.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::{Waker, SAMPLE_RATE};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod stub;
#[cfg(target_os = "windows")]
mod windows;

/// 10ms at 48kHz.
pub const DEFAULT_PERIOD_FRAMES: u32 = 480;
/// The shortest and longest period that may be asked for: 1ms and 100ms.
pub const MIN_PERIOD_FRAMES: u32 = 48;
pub const MAX_PERIOD_FRAMES: u32 = 4_800;
/// The most frames one pull of a playback stream is asked for. More wanted by the OS at once
/// comes as several pulls. 8192 is PipeWire's default largest quantum (170ms).
pub const MAX_PULL_FRAMES: usize = 8_192;
/// Playback channels: interleaved stereo.
pub const OUTPUT_CHANNELS: u16 = 2;

/// Which device a stream opens.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Device {
  /// The desktop's default for ordinary use, followed when the user changes it.
  Default,
  /// Windows' default communications device, followed the same way. On Linux, `Default`.
  DefaultCommunications,
  /// One device, by its id from the device list. Its going away ends the stream; on Windows, a
  /// client invalidated while the device stays reopens on it (see `StreamEvent::Opened`).
  Id(String),
}

impl Device {
  /// "default", "communications", or a device id.
  pub fn parse(text: &str) -> Device {
    match text {
      "" | "default" => Device::Default,
      "communications" => Device::DefaultCommunications,
      id => Device::Id(id.to_string()),
    }
  }

  pub fn follows_default(&self) -> bool {
    !matches!(self, Device::Id(_))
  }
}

impl std::fmt::Display for Device {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Device::Default => f.write_str("default"),
      Device::DefaultCommunications => f.write_str("communications"),
      Device::Id(id) => f.write_str(id),
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputConfig {
  /// A microphone, or an output device: an input opened on an output records what that output
  /// plays, the tap an echo canceller takes its reference from (PipeWire's sink monitor, WASAPI
  /// loopback). Its blocks are stamped by the same rules as a microphone's.
  pub device: Device,
  /// 1 (mono) or 2 (interleaved stereo).
  pub channels: u16,
  /// Every block holds exactly this many frames. The OS is asked for this period, or the
  /// smallest it gives up to it; what it gives is in `StreamInfo::os_period_frames`.
  pub period_frames: u32,
}

impl Default for InputConfig {
  fn default() -> Self {
    InputConfig { device: Device::Default, channels: 1, period_frames: DEFAULT_PERIOD_FRAMES }
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputConfig {
  pub device: Device,
  /// The period the OS is asked to run at. Pulls are not blocked to it: each asks for what the
  /// OS wants that cycle, up to `MAX_PULL_FRAMES`.
  pub requested_os_period_frames: u32,
}

impl Default for OutputConfig {
  fn default() -> Self {
    OutputConfig { device: Device::Default, requested_os_period_frames: DEFAULT_PERIOD_FRAMES }
  }
}

/// A block of microphone audio.
pub struct InputBlock<'a> {
  /// `period_frames` frames, interleaved when stereo.
  pub samples: &'a [f32],
  pub channels: u16,
  /// When its first frame was captured, from the OS's own timing where it gives one.
  pub capture_time: Instant,
  /// The OS lost audio just before this block (the stream fell behind, or the device moved).
  pub discontinuity: bool,
}

/// A block of playback audio for the caller to fill.
pub struct OutputBlock<'a> {
  /// Interleaved stereo, zeroed before the pull. Any number of frames up to `MAX_PULL_FRAMES`.
  pub samples: &'a mut [f32],
  /// When its first frame reaches the device: now plus the delay the OS states.
  pub play_time: Instant,
}

impl OutputBlock<'_> {
  pub fn frames(&self) -> usize {
    self.samples.len() / OUTPUT_CHANNELS as usize
  }
}

/// What happens to a stream, told on a thread of its own, never on the audio thread while it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
  /// Running on this device: at the start, again on a new device after a move, and on Windows
  /// again on the same device when a stream on an id reopened on it. When such a stream's client
  /// is invalidated while its device stays (WASAPI does so when the user changes the device's
  /// format, or an exclusive-mode program takes it), the stream reopens on it: a gap of some tens
  /// of ms with no blocks or pulls, the next capture block marked as after a break, then this
  /// event.
  Opened { device_id: String },
  /// The default changed and a stream on the default moved to it.
  DefaultChanged { device_id: String },
  /// A stream on the default has no device for now; it resumes when there is one again. On
  /// Windows also a stream on an id whose device is there but cannot be opened for now (an
  /// exclusive-mode program holds it); it resumes once it can.
  NoDevice,
  /// The device a stream was opened on by its id went away, or is no longer active. The stream
  /// has ended.
  DeviceLost { device_id: String },
  /// The stream has ended on an error.
  Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamInfo {
  /// The device it runs on now.
  pub device_id: Option<String>,
  /// The period the OS runs the stream at: PipeWire's quantum, the WASAPI engine period.
  pub os_period_frames: Option<u32>,
  /// The latency the OS states for the stream: PipeWire's delay to or from the device; on Windows
  /// the stream latency for a capture and, for a playback, what the audio clock says is still to
  /// play ahead of the next pull. Not counting the OS period.
  pub latency: Option<Duration>,
  /// Whether the audio thread got real-time scheduling (Linux) or joined MMCSS (Windows).
  pub realtime: Option<bool>,
  /// Times the OS ran without the stream: a playback buffer that ran dry or a cycle missed, a
  /// capture that lost audio.
  pub xruns: u64,
  /// The stream has ended (device lost, failed, stopped).
  pub ended: bool,
}

/// State the audio thread, the stream's other thread and the caller share. The audio thread
/// only touches the atomics.
#[derive(Default)]
pub(crate) struct Shared {
  os_period: AtomicU32,
  latency_ns: AtomicU64,
  /// 0 not known, 1 no, 2 yes.
  realtime: AtomicU8,
  pub xruns: AtomicU64,
  device_id: Mutex<Option<String>>,
  /// Playback: fade out now.
  pub stopping: AtomicBool,
  /// Playback: faded out and silent.
  pub drained: AtomicBool,
  pub ended: AtomicBool,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
impl Shared {
  pub fn set_os_period(&self, frames: u32) {
    self.os_period.store(frames, Ordering::Relaxed);
  }

  pub fn set_latency(&self, latency: Duration) {
    self.latency_ns.store(u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX - 1).saturating_add(1), Ordering::Relaxed);
  }

  pub fn set_realtime(&self, realtime: bool) {
    self.realtime.store(if realtime { 2 } else { 1 }, Ordering::Relaxed);
  }

  /// Not from the audio thread.
  pub fn set_device(&self, id: Option<String>) {
    if let Ok(mut slot) = self.device_id.lock() {
      *slot = id;
    }
  }

  fn info(&self) -> StreamInfo {
    let os_period = self.os_period.load(Ordering::Relaxed);
    let latency_ns = self.latency_ns.load(Ordering::Relaxed);
    StreamInfo {
      device_id: self.device_id.lock().ok().and_then(|id| id.clone()),
      os_period_frames: (os_period > 0).then_some(os_period),
      latency: latency_ns.checked_sub(1).map(Duration::from_nanos),
      realtime: match self.realtime.load(Ordering::Relaxed) {
        0 => None,
        n => Some(n == 2),
      },
      xruns: self.xruns.load(Ordering::Relaxed),
      ended: self.ended.load(Ordering::Relaxed),
    }
  }
}

pub(crate) type BlockFn = Box<dyn for<'a> FnMut(&InputBlock<'a>) + Send>;
pub(crate) type PullFn = Box<dyn for<'a> FnMut(&mut OutputBlock<'a>) + Send>;
pub(crate) type EventFn = Box<dyn FnMut(StreamEvent) + Send>;

/// What a backend thread is handed.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub(crate) struct Spawn {
  pub device: Device,
  /// Only PipeWire is asked: shared-mode WASAPI runs at the engine's period.
  #[cfg_attr(target_os = "windows", allow(dead_code))]
  pub os_period_frames: u32,
  pub shared: Arc<Shared>,
  pub stop_flag: Arc<AtomicBool>,
  pub waker: Waker,
  pub on_event: EventFn,
  /// Told once the stream is open, or why it could not be.
  pub ready: std::sync::mpsc::Sender<Result<(), String>>,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub(crate) enum Audio {
  Input { channels: u16, reblock: Reblock, on_block: BlockFn },
  Output { pull: PullFn },
}

/// A running stream's thread and how to stop it.
struct Running {
  shared: Arc<Shared>,
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  join: Option<thread::JoinHandle<()>>,
  fade_out: bool,
}

impl Running {
  fn start(device: Device, os_period_frames: u32, audio: Audio, on_event: EventFn) -> Result<Running, String> {
    let shared = Arc::new(Shared::default());
    let stop_flag = Arc::new(AtomicBool::new(false));
    let waker = Waker::default();
    let (ready, ready_rx) = std::sync::mpsc::channel();
    let fade_out = matches!(audio, Audio::Output { .. });
    let spawn = Spawn { device, os_period_frames, shared: shared.clone(), stop_flag: stop_flag.clone(), waker: waker.clone(), on_event, ready };
    #[cfg(target_os = "linux")]
    let join = linux::spawn(spawn, audio);
    #[cfg(target_os = "windows")]
    let join = windows::spawn(spawn, audio);
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let join = stub::spawn(spawn, audio);
    let mut running = Running { shared, stop_flag, waker, join: Some(join), fade_out };
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
      Ok(Ok(())) => Ok(running),
      Ok(Err(e)) => {
        running.stop();
        Err(e)
      }
      Err(_) => {
        running.stop();
        Err("the stream did not open in 10s".into())
      }
    }
  }

  fn stop(&mut self) {
    if self.join.is_none() {
      return;
    }
    if self.fade_out && !self.shared.ended.load(Ordering::SeqCst) {
      // The audio thread fades out over its next pull, then gives silence; the stream is cut
      // once that silence has gone out. Bounded for a stream the OS is not running.
      self.shared.stopping.store(true, Ordering::SeqCst);
      let period = Duration::from_nanos(u64::from(self.shared.os_period.load(Ordering::Relaxed).max(DEFAULT_PERIOD_FRAMES)) * 1_000_000_000 / u64::from(SAMPLE_RATE));
      // The fade goes out on the next pull and plays after what is already queued for the device
      // (WASAPI keeps about two periods and more).
      let deadline = Instant::now() + (Duration::from_millis(100) + 3 * period).min(Duration::from_millis(250));
      while !self.shared.drained.load(Ordering::SeqCst) && !self.shared.ended.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
      }
    }
    self.stop_flag.store(true, Ordering::SeqCst);
    self.waker.wake();
    if let Some(join) = self.join.take() {
      let _ = join.join();
    }
    self.shared.ended.store(true, Ordering::SeqCst);
  }
}

/// A running microphone (or output monitor) capture. Stops when stopped or dropped.
pub struct InputStream(Running);

impl InputStream {
  pub fn info(&self) -> StreamInfo {
    self.0.shared.info()
  }

  /// Stops and waits for the stream's threads.
  pub fn stop(&mut self) {
    self.0.stop();
  }
}

impl Drop for InputStream {
  fn drop(&mut self) {
    self.0.stop();
  }
}

/// A running playback. Stops when stopped or dropped, fading out over a few milliseconds.
pub struct OutputStream(Running);

impl OutputStream {
  pub fn info(&self) -> StreamInfo {
    self.0.shared.info()
  }

  /// Fades out, stops, and waits for the stream's threads.
  pub fn stop(&mut self) {
    self.0.stop();
  }
}

impl Drop for OutputStream {
  fn drop(&mut self) {
    self.0.stop();
  }
}

fn check_period(frames: u32) -> Result<(), String> {
  if (MIN_PERIOD_FRAMES..=MAX_PERIOD_FRAMES).contains(&frames) {
    Ok(())
  } else {
    Err(format!("a period of {frames} frames is outside {MIN_PERIOD_FRAMES} to {MAX_PERIOD_FRAMES}"))
  }
}

/// Opens a capture. `on_block` gets every block on the stream's audio thread; `on_event` what
/// happens to the stream, on another. An error here is a device that cannot be opened, or an OS
/// that did not open it within 10 s (a PipeWire that stopped answering included).
pub fn open_input(
  config: InputConfig,
  on_block: impl for<'a> FnMut(&InputBlock<'a>) + Send + 'static,
  on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<InputStream, String> {
  check_period(config.period_frames)?;
  if !matches!(config.channels, 1 | 2) {
    return Err(format!("{} channels: a capture is mono or stereo", config.channels));
  }
  let audio = Audio::Input {
    channels: config.channels,
    reblock: Reblock::new(config.period_frames as usize, config.channels as usize),
    on_block: Box::new(on_block),
  };
  Running::start(config.device, config.period_frames, audio, Box::new(on_event)).map(InputStream)
}

/// Opens a playback. `pull` fills each block on the stream's audio thread; `on_event` tells
/// what happens to the stream, on another. An error here is a device that cannot be opened, or an
/// OS that did not open it within 10 s (a PipeWire that stopped answering included).
pub fn open_output(
  config: OutputConfig,
  pull: impl for<'a> FnMut(&mut OutputBlock<'a>) + Send + 'static,
  on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<OutputStream, String> {
  check_period(config.requested_os_period_frames)?;
  let audio = Audio::Output { pull: Box::new(pull) };
  Running::start(config.device, config.requested_os_period_frames, audio, Box::new(on_event)).map(OutputStream)
}

// ─── Period and time arithmetic ──────────────────────────────────

/// How long `frames` last at 48kHz.
pub(crate) fn frames_to_duration(frames: u64) -> Duration {
  Duration::from_nanos(frames.saturating_mul(1_000_000_000) / u64::from(SAMPLE_RATE))
}

/// `time` moved by `frames` at 48kHz.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub(crate) fn after_frames(time: Instant, frames: usize) -> Instant {
  time + frames_to_duration(frames as u64)
}

/// PipeWire's `node.latency` for a period: frames over the rate.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn node_latency(frames: u32) -> String {
  format!("{frames}/{SAMPLE_RATE}")
}

/// A count of 100ns units (WASAPI's REFERENCE_TIME) as frames at `rate`, rounded to nearest.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn hns_to_frames(hns: i64, rate: u32) -> u32 {
  u32::try_from((i128::from(hns.max(0)) * i128::from(rate) + 5_000_000) / 10_000_000).unwrap_or(u32::MAX)
}

/// The instant a performance-counter time `at` (100ns units) stands for, given the counter read
/// `counter_now` at `now`. `None` for one more than a minute away, which is no time of ours.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn counter_instant(now: Instant, counter_now: i64, at: i64) -> Option<Instant> {
  let ahead = i128::from(at) - i128::from(counter_now);
  let span = Duration::from_nanos(u64::try_from(ahead.unsigned_abs().checked_mul(100)?).ok()?);
  if span > Duration::from_secs(60) {
    return None;
  }
  if ahead >= 0 { now.checked_add(span) } else { now.checked_sub(span) }
}

/// The instant a CLOCK_MONOTONIC time `at` (ns) stands for, given the clock read `mono_now` at
/// `now`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn monotonic_instant(now: Instant, mono_now: i64, at: i64) -> Instant {
  let ahead = i128::from(at) - i128::from(mono_now);
  let span = Duration::from_nanos(u64::try_from(ahead.unsigned_abs()).unwrap_or(u64::MAX));
  let moved = if ahead >= 0 { now.checked_add(span) } else { now.checked_sub(span) };
  moved.unwrap_or(now)
}

// ─── Capture re-blocking ─────────────────────────────────────────

/// Gathers whatever the OS delivers into blocks of exactly one period, in room allocated once.
pub(crate) struct Reblock {
  block: Vec<f32>,
  filled: usize,
  channels: usize,
  /// The capture time of the block's first frame.
  first: Option<Instant>,
  discontinuity: bool,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
impl Reblock {
  pub fn new(period_frames: usize, channels: usize) -> Reblock {
    Reblock { block: vec![0.0; period_frames * channels], filled: 0, channels, first: None, discontinuity: false }
  }

  /// Takes `bytes` of interleaved f32le (any alignment) captured from `time` on, handing each
  /// block that fills to `emit` with its first frame's capture time. A `gap` before these
  /// frames marks the block they land in.
  pub fn push_bytes(&mut self, bytes: &[u8], time: Instant, gap: bool, emit: &mut dyn FnMut(&[f32], Instant, bool)) {
    self.discontinuity |= gap;
    let frame_bytes = 4 * self.channels;
    let frames = bytes.len() / frame_bytes;
    let mut at = 0;
    while at < frames {
      if self.filled == 0 {
        self.first = Some(after_frames(time, at));
      }
      let room = (self.block.len() - self.filled) / self.channels;
      let take = room.min(frames - at);
      let src = &bytes[at * frame_bytes..(at + take) * frame_bytes];
      for (dst, s) in self.block[self.filled..self.filled + take * self.channels].iter_mut().zip(src.as_chunks::<4>().0) {
        *dst = f32::from_le_bytes(*s);
      }
      self.filled += take * self.channels;
      at += take;
      if self.filled == self.block.len() {
        emit(&self.block, self.first.unwrap_or(time), std::mem::take(&mut self.discontinuity));
        self.filled = 0;
      }
    }
  }

  /// Takes `frames` of silence, as the OS flags a packet silent.
  #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
  pub fn push_silence(&mut self, frames: usize, time: Instant, gap: bool, emit: &mut dyn FnMut(&[f32], Instant, bool)) {
    self.discontinuity |= gap;
    let mut at = 0;
    while at < frames {
      if self.filled == 0 {
        self.first = Some(after_frames(time, at));
      }
      let take = ((self.block.len() - self.filled) / self.channels).min(frames - at);
      self.block[self.filled..self.filled + take * self.channels].fill(0.0);
      self.filled += take * self.channels;
      at += take;
      if self.filled == self.block.len() {
        emit(&self.block, self.first.unwrap_or(time), std::mem::take(&mut self.discontinuity));
        self.filled = 0;
      }
    }
  }

  /// Drops a part-filled block, as when the stream moves to another device.
  #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
  pub fn reset(&mut self) {
    self.filled = 0;
    self.discontinuity = true;
  }
}

// ─── Playback pulls and the fade on stop ─────────────────────────

/// Frames the fade on stop lasts: 5ms.
pub(crate) const FADE_FRAMES: usize = 240;

/// The playback side of the audio thread: pulls the caller's audio into the room it is given
/// (allocated once), fading it out once a stop asks.
pub(crate) struct Puller {
  pull: PullFn,
  scratch: Vec<f32>,
  /// Frames of the fade done; `None` while not stopping.
  faded: Option<usize>,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
impl Puller {
  pub fn new(pull: PullFn) -> Puller {
    Puller { pull, scratch: vec![0.0; MAX_PULL_FRAMES * OUTPUT_CHANNELS as usize], faded: None }
  }

  /// Fills `out` (interleaved stereo f32le, any alignment, whole frames) whose first frame plays
  /// at `play_time`, in pulls of up to `MAX_PULL_FRAMES`. With `stopping` the audio fades to
  /// silence; the answer is true once a fill was silent from its start, the fade gone out
  /// before it.
  pub fn fill_bytes(&mut self, out: &mut [u8], play_time: Instant, stopping: bool) -> bool {
    let channels = OUTPUT_CHANNELS as usize;
    let frames = out.len() / (4 * channels);
    if stopping && self.faded.is_none() {
      self.faded = Some(0);
    }
    let silent_before = self.faded.is_some_and(|done| done >= FADE_FRAMES);
    let mut at = 0;
    while at < frames {
      let take = (frames - at).min(MAX_PULL_FRAMES);
      let block = &mut self.scratch[..take * channels];
      block.fill(0.0);
      if !silent_before {
        (self.pull)(&mut OutputBlock { samples: block, play_time: after_frames(play_time, at) });
      }
      if let Some(done) = self.faded.as_mut() {
        for frame in block.chunks_exact_mut(channels) {
          let gain = if *done >= FADE_FRAMES { 0.0 } else { 1.0 - *done as f32 / FADE_FRAMES as f32 };
          for s in frame {
            *s *= gain;
          }
          *done = (*done + 1).min(FADE_FRAMES);
        }
      }
      for (dst, s) in out[at * channels * 4..(at + take) * channels * 4].as_chunks_mut::<4>().0.iter_mut().zip(block.iter()) {
        *dst = s.to_le_bytes();
      }
      at += take;
    }
    silent_before
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const MS: Duration = Duration::from_millis(1);

  fn bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
  }

  #[test]
  fn a_device_is_the_default_the_communications_default_or_an_id() {
    assert_eq!(Device::parse("default"), Device::Default);
    assert_eq!(Device::parse(""), Device::Default);
    assert_eq!(Device::parse("communications"), Device::DefaultCommunications);
    let id = "{0.0.1.00000000}.{6c1a5f9e-1d7b-4f5e-9c49-8a3a2b7d1e11}";
    assert_eq!(Device::parse(id), Device::Id(id.into()));
    assert_eq!(Device::parse("alsa_input.usb-x.analog-stereo").to_string(), "alsa_input.usb-x.analog-stereo");
    for text in ["default", "communications", id] {
      assert_eq!(Device::parse(text).to_string(), text);
    }
    assert!(Device::Default.follows_default() && Device::DefaultCommunications.follows_default());
    assert!(!Device::Id("x".into()).follows_default());
  }

  #[test]
  fn periods_from_1ms_to_100ms_are_accepted() {
    assert!(check_period(48).is_ok() && check_period(480).is_ok() && check_period(4_800).is_ok());
    assert!(check_period(47).is_err() && check_period(4_801).is_err() && check_period(0).is_err());
  }

  #[test]
  fn period_arithmetic() {
    assert_eq!(frames_to_duration(480), 10 * MS);
    assert_eq!(frames_to_duration(1), Duration::from_nanos(20_833));
    assert_eq!(frames_to_duration(48_000), Duration::from_secs(1));
    assert_eq!(node_latency(480), "480/48000");
    // WASAPI's 10ms default period at 48kHz and 44.1kHz, and 3ms.
    assert_eq!(hns_to_frames(100_000, 48_000), 480);
    assert_eq!(hns_to_frames(100_000, 44_100), 441);
    assert_eq!(hns_to_frames(30_000, 48_000), 144);
    assert_eq!(hns_to_frames(-5, 48_000), 0);
    // 2.6667ms at 48kHz rounds to 128.
    assert_eq!(hns_to_frames(26_667, 48_000), 128);
  }

  #[test]
  fn counter_and_monotonic_times_become_instants() {
    let now = Instant::now() + Duration::from_secs(100);
    let counter = 9_000_000_000i64;
    assert_eq!(counter_instant(now, counter, counter + 250_000), Some(now + 25 * MS));
    assert_eq!(counter_instant(now, counter, counter - 30_000), Some(now - 3 * MS));
    assert_eq!(counter_instant(now, counter, counter + 600_000_001), None);
    assert_eq!(counter_instant(now, counter, i64::MIN), None);
    let mono = 5_000_000_000i64;
    assert_eq!(monotonic_instant(now, mono, mono + 7_000_000), now + 7 * MS);
    assert_eq!(monotonic_instant(now, mono, mono - 2_000_000), now - 2 * MS);
  }

  #[test]
  fn capture_comes_out_in_whole_periods_stamped_by_their_first_frame() {
    // Stereo, a period of 4 frames; the OS delivers 3, then 6, then 3 frames.
    let mut reblock = Reblock::new(4, 2);
    let t0 = Instant::now() + Duration::from_secs(10);
    let out: std::cell::RefCell<Vec<(Vec<f32>, Instant, bool)>> = Default::default();
    let mut emit = |block: &[f32], time: Instant, gap: bool| out.borrow_mut().push((block.to_vec(), time, gap));
    let frames = |from: usize, n: usize| (from..from + n).flat_map(|f| [f as f32, -(f as f32)]).collect::<Vec<f32>>();
    reblock.push_bytes(&bytes(&frames(0, 3)), t0, false, &mut emit);
    reblock.push_bytes(&bytes(&frames(3, 6)), after_frames(t0, 3), false, &mut emit);
    reblock.push_bytes(&bytes(&frames(9, 3)), after_frames(t0, 9), true, &mut emit);
    assert_eq!(out.borrow().len(), 3);
    for (n, (block, time, _)) in out.borrow().iter().enumerate() {
      assert_eq!(*block, frames(n * 4, 4));
      assert_eq!(*time, after_frames(t0, n * 4));
    }
    // The gap marks the block the frames after it land in, once.
    assert_eq!(out.borrow().iter().map(|o| o.2).collect::<Vec<_>>(), [false, false, true]);
    // A part block is held back.
    reblock.push_bytes(&bytes(&frames(12, 1)), after_frames(t0, 12), false, &mut emit);
    assert_eq!(out.borrow().len(), 3);
  }

  #[test]
  fn capture_bytes_need_no_alignment_and_silence_counts_as_frames() {
    let mut reblock = Reblock::new(2, 1);
    let t0 = Instant::now();
    let mut out: Vec<(Vec<f32>, Instant)> = Vec::new();
    let mut emit = |block: &[f32], time: Instant, _gap: bool| out.push((block.to_vec(), time));
    let mut raw = vec![0u8];
    raw.extend(bytes(&[0.5, -0.5, 0.25]));
    reblock.push_bytes(&raw[1..], t0, false, &mut emit);
    reblock.push_silence(3, after_frames(t0, 3), false, &mut emit);
    assert_eq!(out.iter().map(|o| o.0.clone()).collect::<Vec<_>>(), [vec![0.5, -0.5], vec![0.25, 0.0], vec![0.0, 0.0]]);
    assert_eq!(out[1].1, after_frames(t0, 2));
    assert_eq!(out[2].1, after_frames(t0, 4));
    // A reset drops the part block and marks the next.
    let mut gaps = Vec::new();
    let mut emit = |_: &[f32], _: Instant, gap: bool| gaps.push(gap);
    reblock.push_silence(1, t0, false, &mut emit);
    reblock.reset();
    reblock.push_silence(2, t0, false, &mut emit);
    assert_eq!(gaps, [true]);
  }

  #[test]
  fn a_pull_is_asked_for_what_the_os_wants_up_to_the_most_and_stamped_per_pull() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let mut puller = Puller::new(Box::new(move |block: &mut OutputBlock| {
      seen.lock().unwrap().push((block.frames(), block.play_time));
      block.samples.fill(0.5);
    }));
    let t0 = Instant::now() + Duration::from_secs(10);
    let mut out = vec![0u8; 441 * 8];
    assert!(!puller.fill_bytes(&mut out, t0, false));
    let mut big = vec![0u8; (MAX_PULL_FRAMES + 100) * 8];
    puller.fill_bytes(&mut big, t0, false);
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked, [(441, t0), (MAX_PULL_FRAMES, t0), (100, after_frames(t0, MAX_PULL_FRAMES))]);
    assert!(out.as_chunks::<4>().0.iter().all(|s| f32::from_le_bytes(*s) == 0.5));
  }

  #[test]
  fn a_stop_fades_out_over_5ms_then_gives_silence_without_pulling() {
    let pulls = Arc::new(AtomicU64::new(0));
    let counted = pulls.clone();
    let mut puller = Puller::new(Box::new(move |block: &mut OutputBlock| {
      counted.fetch_add(1, Ordering::Relaxed);
      block.samples.fill(1.0);
    }));
    let t0 = Instant::now();
    let samples = |out: &[u8]| out.as_chunks::<4>().0.iter().map(|s| f32::from_le_bytes(*s)).collect::<Vec<f32>>();
    // 160 frames a cycle: the fade spans the first cycle and half the second.
    let mut cycles = Vec::new();
    for _ in 0..4 {
      let mut out = vec![0u8; 160 * 8];
      let silent = puller.fill_bytes(&mut out, t0, true);
      cycles.push((samples(&out), silent));
    }
    let left: Vec<f32> = cycles.iter().flat_map(|(s, _)| s.iter().step_by(2).copied()).collect();
    assert_eq!(left[0], 1.0);
    // Falling all the way, never rising, silent from frame 240 on.
    assert!(left.windows(2).all(|w| w[1] <= w[0]));
    assert!(left[239] > 0.0 && left[239] < 0.01);
    assert!(left[240..].iter().all(|s| *s == 0.0));
    // Left and right fade alike.
    assert!(cycles[0].0.chunks(2).all(|f| f[0] == f[1]));
    // Drained once a whole fill came after the fade; nothing pulled then.
    assert_eq!(cycles.iter().map(|c| c.1).collect::<Vec<_>>(), [false, false, true, true]);
    assert_eq!(pulls.load(Ordering::Relaxed), 2);
  }

  #[test]
  fn info_reads_what_the_audio_thread_set() {
    let shared = Shared::default();
    assert_eq!(shared.info(), StreamInfo::default());
    shared.set_os_period(256);
    shared.set_latency(Duration::ZERO);
    shared.set_realtime(true);
    shared.set_device(Some("dev".into()));
    shared.xruns.fetch_add(2, Ordering::Relaxed);
    let info = shared.info();
    assert_eq!(info.os_period_frames, Some(256));
    assert_eq!(info.latency, Some(Duration::ZERO));
    assert_eq!(info.realtime, Some(true));
    assert_eq!(info.device_id.as_deref(), Some("dev"));
    assert_eq!(info.xruns, 2);
    shared.set_latency(21 * MS);
    assert_eq!(shared.info().latency, Some(21 * MS));
  }
}
