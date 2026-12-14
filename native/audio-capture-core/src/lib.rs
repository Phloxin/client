//! Per-application and system audio capture: WASAPI process loopback on Windows, PipeWire on
//! Linux. Plain Rust: the native/audio-capture addon binds it to N-API for Electron, the native
//! media engine encodes from it.
//!
//! The backends hand on what the OS delivers, as it comes, stamped with the OS's capture time of
//! its first sample. Nothing is filled in here: a target that renders nothing delivers nothing.
//!
//! The same OS interfaces also give the voice client its devices (`devices`), its microphone and
//! its playback (`stream`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod devices;
#[cfg(target_os = "linux")]
mod linux;
mod stream;
mod stub;
#[cfg(target_os = "windows")]
mod windows;

pub use devices::{list_devices, watch_devices, DeviceInfo, DeviceList, DeviceWatch, Direction, EnginePeriods};
pub use stream::{
  open_input, open_output, Device, InputBlock, InputConfig, InputStream, OutputBlock, OutputConfig, OutputStream,
  StreamEvent, StreamInfo, DEFAULT_PERIOD_FRAMES, MAX_PERIOD_FRAMES, MAX_PULL_FRAMES, MIN_PERIOD_FRAMES, OUTPUT_CHANNELS,
};

/// Every backend delivers interleaved f32 stereo at 48kHz, resampling or rechanneling to it.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
  /// Which capture backend is active: 'wasapi-process-loopback' | 'pipewire' | 'none'
  pub backend: String,
  /// Can capture a single application's audio (by PID on Windows, node on Linux)
  pub per_app: bool,
  /// Can capture system audio while excluding this app's own process tree
  pub exclude_self: bool,
  /// Can capture plain system-wide audio
  pub system: bool,
  /// When backend is 'none': why the capability probe failed
  pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioApp {
  /// Backend-specific capture target: Windows = PID, Linux = PipeWire node id
  pub id: String,
  pub name: String,
  pub pid: Option<u32>,
  pub binary: Option<String>,
}

/// One running process, for relating a window back to the application that launched it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessEntry {
  pub pid: u32,
  pub ppid: u32,
  pub exe: String,
}

/// Audio as the OS delivered it.
#[derive(Clone, Debug)]
pub struct CapturedPcm {
  /// Interleaved stereo f32 at 48kHz.
  pub samples: Vec<f32>,
  /// OS capture instant of the first sample in `samples`.
  pub capture_time: Instant,
}

/// What to capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureMode {
  /// A 440Hz test tone, no OS capture.
  Stub,
  /// Only the targets' audio: on Windows the first target, a desktopCapturer window id
  /// ("window:HWND:instance") or a pid; on Linux every pid given.
  App(Vec<String>),
  /// Everything.
  System,
  /// Everything but the process tree rooted at the pid given. Without one, the tree of this
  /// process's parent: the Electron main process when this runs in its utilityProcess.
  ExcludeTree(Option<u32>),
}

impl CaptureMode {
  /// The mode by its name: 'stub' | 'app' | 'system' | 'system-exclude-self'. `targets` are
  /// for 'app', `exclude_pid` for 'system-exclude-self'. Only 'stub' where there is no backend.
  pub fn parse(mode: &str, targets: Option<&[String]>, exclude_pid: Option<u32>) -> Result<Self, String> {
    match mode {
      "stub" => Ok(CaptureMode::Stub),
      "app" if HAS_BACKEND => Ok(CaptureMode::App(targets.unwrap_or(&[]).to_vec())),
      "system" if HAS_BACKEND => Ok(CaptureMode::System),
      "system-exclude-self" if HAS_BACKEND => Ok(CaptureMode::ExcludeTree(exclude_pid)),
      mode => Err(format!("capture mode '{mode}' is not supported by this build")),
    }
  }
}

const HAS_BACKEND: bool = cfg!(any(target_os = "linux", target_os = "windows"));

pub fn capabilities() -> Capabilities {
  #[cfg(target_os = "linux")]
  {
    linux::capabilities()
  }
  #[cfg(target_os = "windows")]
  {
    windows::capabilities()
  }
  #[cfg(not(any(target_os = "linux", target_os = "windows")))]
  {
    Capabilities {
      backend: "none".into(),
      per_app: false,
      exclude_self: false,
      system: false,
      reason: Some("unsupported platform".into()),
    }
  }
}

/// Applications playing audio now, for a picker. Empty where targets are not listed
/// (Windows takes the shared window's process).
pub fn list_apps() -> Result<Vec<AudioApp>, String> {
  #[cfg(target_os = "linux")]
  {
    linux::list_apps()
  }
  #[cfg(target_os = "windows")]
  {
    windows::list_apps()
  }
  #[cfg(not(any(target_os = "linux", target_os = "windows")))]
  {
    Ok(Vec::new())
  }
}

/// Owning process id for each desktopCapturer source id, in the same order. 0 means the window
/// is gone or the id isn't a capturable window. All 0 where windows are not followed.
pub fn window_pids(ids: &[String]) -> Vec<u32> {
  #[cfg(target_os = "windows")]
  {
    windows::window_pids(ids)
  }
  #[cfg(not(target_os = "windows"))]
  {
    vec![0; ids.len()]
  }
}

/// Every running process as { pid, ppid, exe }. Empty where unsupported.
pub fn list_processes() -> Result<Vec<ProcessEntry>, String> {
  #[cfg(target_os = "windows")]
  {
    windows::list_processes()
  }
  #[cfg(not(target_os = "windows"))]
  {
    Ok(Vec::new())
  }
}

/// How a stop reaches a capture thread waiting on the OS: the thread sets what wakes it while it
/// waits and clears it before it goes. A stop sets the stop flag first, so a thread that sets its
/// wake-up after the stop still finds the flag set.
#[derive(Clone, Default)]
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
struct Waker(Arc<Mutex<Option<Box<dyn Fn() + Send>>>>);

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
impl Waker {
  fn set(&self, wake: impl Fn() + Send + 'static) {
    if let Ok(mut slot) = self.0.lock() {
      *slot = Some(Box::new(wake));
    }
  }

  fn clear(&self) {
    // Dropped outside the lock.
    let wake = self.0.lock().ok().and_then(|mut slot| slot.take());
    drop(wake);
  }

  fn wake(&self) {
    if let Ok(slot) = self.0.lock() {
      if let Some(wake) = slot.as_ref() {
        wake();
      }
    }
  }
}

/// A running capture. Audio arrives on the callback `start` was given, on the capture's own
/// thread. Stops when stopped or dropped.
pub struct Capture {
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  join: Option<thread::JoinHandle<()>>,
  backend: &'static str,
}

impl Capture {
  /// 'stub' | 'pipewire' | 'wasapi-process-loopback'
  pub fn backend(&self) -> &'static str {
    self.backend
  }

  /// Stops the capture and waits for its thread. A capture waiting on the OS for audio is woken
  /// at once.
  pub fn stop(&mut self) {
    self.stop_flag.store(true, Ordering::SeqCst);
    self.waker.wake();
    if let Some(join) = self.join.take() {
      let _ = join.join();
    }
  }
}

impl Drop for Capture {
  fn drop(&mut self) {
    self.stop();
  }
}

/// Starts capturing `mode` on a thread of its own. Audio goes to `on_pcm` as the OS delivers
/// it; a fatal error goes to `on_error`, after which nothing more is delivered. An error here
/// is a mode or target that cannot be used.
pub fn start(
  mode: CaptureMode,
  on_pcm: impl FnMut(CapturedPcm) + Send + 'static,
  on_error: impl Fn(String) + Send + 'static,
) -> Result<Capture, String> {
  let stop_flag = Arc::new(AtomicBool::new(false));
  let waker = Waker::default();
  let (join, backend) = match mode {
    CaptureMode::Stub => {
      let _ = &on_error;
      (stub::spawn(stop_flag.clone(), on_pcm), "stub")
    }
    #[cfg(target_os = "linux")]
    mode => {
      let mode = linux::Mode::resolve(&mode)?;
      (linux::spawn(mode, stop_flag.clone(), waker.clone(), on_pcm, on_error), "pipewire")
    }
    #[cfg(target_os = "windows")]
    mode => {
      let mode = windows::Mode::resolve(&mode)?;
      (windows::spawn(mode, stop_flag.clone(), waker.clone(), on_pcm, on_error), "wasapi-process-loopback")
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    _ => {
      let _ = (&on_pcm, &on_error);
      return Err("this build captures only the stub".into());
    }
  };
  Ok(Capture {
    stop_flag,
    waker,
    join: Some(join),
    backend,
  })
}

// ─── Capture times ───────────────────────────────────────────────

/// An OS capture time this long before the arrival is still trusted.
const MAX_BEFORE: Duration = Duration::from_secs(1);
/// An OS capture time this long after the arrival is still trusted (the window the video
/// capture trusts a compositor's time in).
const MAX_AFTER: Duration = Duration::from_millis(50);

/// `at` when it lies from 1s before `arrived` to 50ms after it.
fn trusted(arrived: Instant, at: Instant) -> Option<Instant> {
  (at + MAX_BEFORE >= arrived && at <= arrived + MAX_AFTER).then_some(at)
}

/// The capture time of a WASAPI packet that arrived at `arrived`: the audio engine stamped its
/// first frame `position` while the performance counter read `counter_now` at the arrival, both
/// in 100ns units of the counter. `None` for no stamp or one outside the trusted window.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn qpc_capture_time(arrived: Instant, position: u64, counter_now: i64) -> Option<Instant> {
  if position == 0 {
    return None;
  }
  let ahead = i128::from(position) - i128::from(counter_now);
  let span = Duration::from_nanos(u64::try_from(ahead.unsigned_abs().saturating_mul(100)).ok()?);
  let at = if ahead >= 0 { arrived.checked_add(span) } else { arrived.checked_sub(span) }?;
  trusted(arrived, at)
}

/// A PipeWire stream's time report: the graph's time `now` (CLOCK_MONOTONIC, ns) and the delay
/// from the capture device, in units of `rate_num / rate_denom` seconds.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StreamTime {
  now: i64,
  delay: i64,
  rate_num: u32,
  rate_denom: u32,
}

/// The capture time of a PipeWire buffer that arrived at `arrived`, when CLOCK_MONOTONIC read
/// `monotonic_now` (ns): the report's `now` less its delay. A negative delay counts as none.
/// `None` when the stream reports no time (a rate or `now` of 0) or one outside the trusted
/// window.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn stream_capture_time(arrived: Instant, monotonic_now: i64, time: StreamTime) -> Option<Instant> {
  if time.now <= 0 || time.rate_num == 0 || time.rate_denom == 0 {
    return None;
  }
  let delay_ns = i128::from(time.delay.max(0)) * i128::from(time.rate_num) * 1_000_000_000 / i128::from(time.rate_denom);
  let age = i128::from(monotonic_now) - (i128::from(time.now) - delay_ns);
  let span = Duration::from_nanos(u64::try_from(age.unsigned_abs()).ok()?);
  let at = if age >= 0 { arrived.checked_sub(span) } else { arrived.checked_add(span) }?;
  trusted(arrived, at)
}

#[cfg(test)]
mod tests {
  use super::*;

  const MS: Duration = Duration::from_millis(1);

  #[test]
  fn a_qpc_stamp_is_the_capture_time_within_a_second_before_and_50ms_after_the_arrival() {
    let arrived = Instant::now() + Duration::from_secs(10);
    let counter = 5_000_000_000i64;
    // 3ms before the arrival, 100ns units.
    assert_eq!(qpc_capture_time(arrived, (counter - 30_000) as u64, counter), Some(arrived - 3 * MS));
    assert_eq!(qpc_capture_time(arrived, counter as u64, counter), Some(arrived));
    // The edges of the window are still trusted.
    assert_eq!(qpc_capture_time(arrived, (counter - 10_000_000) as u64, counter), Some(arrived - 1000 * MS));
    assert_eq!(qpc_capture_time(arrived, (counter + 500_000) as u64, counter), Some(arrived + 50 * MS));
    // Just outside, no stamp, and nonsense are not.
    assert_eq!(qpc_capture_time(arrived, (counter - 10_000_001) as u64, counter), None);
    assert_eq!(qpc_capture_time(arrived, (counter + 500_001) as u64, counter), None);
    assert_eq!(qpc_capture_time(arrived, 0, counter), None);
    assert_eq!(qpc_capture_time(arrived, u64::MAX, counter), None);
    assert_eq!(qpc_capture_time(arrived, 1, i64::MAX), None);
  }

  #[test]
  fn a_stream_time_less_its_delay_is_the_capture_time() {
    let arrived = Instant::now() + Duration::from_secs(10);
    let mono = 7_000_000_000i64;
    let at_rate = |now: i64, delay: i64| StreamTime { now, delay, rate_num: 1, rate_denom: 48_000 };
    // The cycle 2ms before the arrival, a device delay of 480 samples (10ms).
    assert_eq!(stream_capture_time(arrived, mono, at_rate(mono - 2_000_000, 480)), Some(arrived - 12 * MS));
    // No delay, and a negative one taken as none.
    assert_eq!(stream_capture_time(arrived, mono, at_rate(mono - 2_000_000, 0)), Some(arrived - 2 * MS));
    assert_eq!(stream_capture_time(arrived, mono, at_rate(mono - 2_000_000, -960)), Some(arrived - 2 * MS));
    // A report from just after the arrival's clock reading.
    assert_eq!(stream_capture_time(arrived, mono, at_rate(mono + 4_000_000, 0)), Some(arrived + 4 * MS));
    // Another rate: 1/1000 s units.
    let ms_rate = StreamTime { now: mono, delay: 5, rate_num: 1, rate_denom: 1000 };
    assert_eq!(stream_capture_time(arrived, mono, ms_rate), Some(arrived - 5 * MS));
  }

  #[test]
  fn a_stream_without_time_or_with_one_outside_the_window_is_untimed() {
    let arrived = Instant::now() + Duration::from_secs(10);
    let mono = 7_000_000_000i64;
    let ok = StreamTime { now: mono, delay: 0, rate_num: 1, rate_denom: 48_000 };
    assert!(stream_capture_time(arrived, mono, ok).is_some());
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { now: 0, ..ok }), None);
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { rate_num: 0, ..ok }), None);
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { rate_denom: 0, ..ok }), None);
    assert_eq!(stream_capture_time(arrived, mono, StreamTime::default()), None);
    // Over a second old, more than 50ms ahead.
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { delay: 48_001, ..ok }), None);
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { delay: 48_000, ..ok }), Some(arrived - 1000 * MS));
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { now: mono + 50_000_001, ..ok }), None);
    assert_eq!(stream_capture_time(arrived, mono, StreamTime { delay: i64::MAX, ..ok }), None);
  }

  #[test]
  fn modes_by_name() {
    let targets = ["window:1311922:0".to_string()];
    assert_eq!(CaptureMode::parse("stub", None, None), Ok(CaptureMode::Stub));
    let unsupported = |mode: &str| Err(format!("capture mode '{mode}' is not supported by this build"));
    assert_eq!(CaptureMode::parse("mic", None, None), unsupported("mic"));
    if HAS_BACKEND {
      assert_eq!(CaptureMode::parse("app", Some(&targets), None), Ok(CaptureMode::App(targets.to_vec())));
      assert_eq!(CaptureMode::parse("app", None, None), Ok(CaptureMode::App(Vec::new())));
      assert_eq!(CaptureMode::parse("system", Some(&targets), Some(9)), Ok(CaptureMode::System));
      assert_eq!(CaptureMode::parse("system-exclude-self", None, Some(4210)), Ok(CaptureMode::ExcludeTree(Some(4210))));
      assert_eq!(CaptureMode::parse("system-exclude-self", None, None), Ok(CaptureMode::ExcludeTree(None)));
    } else {
      assert_eq!(CaptureMode::parse("system", None, None), unsupported("system"));
    }
  }

  #[test]
  fn the_stub_delivers_10ms_of_tone_stamped_on_its_schedule() {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut capture = start(CaptureMode::Stub, move |pcm| { let _ = tx.send(pcm); }, |_| {}).unwrap();
    assert_eq!(capture.backend(), "stub");
    let chunks: Vec<CapturedPcm> = (0..5).map(|_| rx.recv_timeout(Duration::from_secs(2)).unwrap()).collect();
    capture.stop();
    for pair in chunks.windows(2) {
      assert_eq!(pair[1].capture_time - pair[0].capture_time, 10 * MS);
    }
    assert!(chunks.iter().all(|c| c.samples.len() == 480 * CHANNELS));
    assert!(chunks[0].samples.iter().any(|s| *s != 0.0));
    // Both channels carry the same tone.
    assert!(chunks[0].samples.chunks(2).all(|frame| frame[0] == frame[1]));
  }
}
