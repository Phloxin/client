#[macro_use]
extern crate napi_derive;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};

use audio_capture_core::{CaptureMode, CapturedPcm, CHANNELS, SAMPLE_RATE};

/// Fixed wire format between the addon and the JS pipeline: every frame is
/// 10ms of interleaved f32le stereo at 48kHz (3840 bytes). The capture hands
/// over audio as the OS delivers it; the frames are cut from that here.
pub const FRAME_MS: usize = 10;
pub const FRAME_SAMPLES_PER_CH: usize = (SAMPLE_RATE as usize / 1000) * FRAME_MS;
pub const FRAME_BYTES: usize = FRAME_SAMPLES_PER_CH * CHANNELS * 4;

#[napi(object)]
#[derive(Clone)]
pub struct Capabilities {
  /// Which capture backend is active: 'wasapi-process-loopback' | 'pipewire' | 'none'
  pub backend: String,
  /// Can capture a single application's audio (by PID on Windows, node on Linux)
  pub per_app: bool,
  /// Can capture system audio while excluding this app's own process tree
  pub exclude_self: bool,
  /// Can capture plain system-wide audio through this addon
  pub system: bool,
  /// When backend is 'none': why the capability probe failed
  pub reason: Option<String>,
}

impl From<audio_capture_core::Capabilities> for Capabilities {
  fn from(c: audio_capture_core::Capabilities) -> Self {
    Capabilities {
      backend: c.backend,
      per_app: c.per_app,
      exclude_self: c.exclude_self,
      system: c.system,
      reason: c.reason,
    }
  }
}

#[napi(object)]
#[derive(Clone)]
pub struct AudioApp {
  /// Backend-specific capture target: Windows = PID, Linux = PipeWire node id
  pub id: String,
  pub name: String,
  pub pid: Option<u32>,
  pub binary: Option<String>,
}

impl From<audio_capture_core::AudioApp> for AudioApp {
  fn from(a: audio_capture_core::AudioApp) -> Self {
    AudioApp {
      id: a.id,
      name: a.name,
      pid: a.pid,
      binary: a.binary,
    }
  }
}

#[napi(object)]
pub struct CaptureOptions {
  /// 'stub' | 'app' | 'system' | 'system-exclude-self'
  pub mode: String,
  /// Capture targets for 'app' mode (AudioApp.id values)
  pub targets: Option<Vec<String>>,
}

#[napi]
pub fn capabilities() -> Capabilities {
  audio_capture_core::capabilities().into()
}

#[napi]
pub fn list_apps() -> Result<Vec<AudioApp>> {
  audio_capture_core::list_apps()
    .map(|apps| apps.into_iter().map(AudioApp::from).collect())
    .map_err(|e| Error::new(Status::GenericFailure, e))
}

/// One running process, for relating a window back to the application that
/// launched it (see windowFollow.js in the main process).
#[napi(object)]
pub struct ProcessEntry {
  pub pid: u32,
  pub ppid: u32,
  pub exe: String,
}

/// Owning process id for each desktopCapturer source id, in the same order.
/// 0 means the window is gone or the id isn't a capturable window. Empty on
/// platforms with no window-following support.
#[napi]
pub fn window_pids(ids: Vec<String>) -> Vec<u32> {
  audio_capture_core::window_pids(&ids)
}

/// Every running process as { pid, ppid, exe }. Empty where unsupported.
#[napi]
pub fn list_processes() -> Result<Vec<ProcessEntry>> {
  audio_capture_core::list_processes()
    .map(|processes| {
      processes
        .into_iter()
        .map(|p| ProcessEntry { pid: p.pid, ppid: p.ppid, exe: p.exe })
        .collect()
    })
    .map_err(|e| Error::new(Status::GenericFailure, e))
}

/// A running capture. Frames arrive on `on_frame` as Buffers of FRAME_BYTES
/// (10ms interleaved f32le stereo @ 48kHz), called from a capture thread via
/// a threadsafe function. Fatal capture errors arrive on `on_error`, after
/// which no more frames are delivered.
#[napi]
pub struct CaptureSession {
  capture: Option<audio_capture_core::Capture>,
  backend: String,
}

#[napi]
impl CaptureSession {
  #[napi(getter)]
  pub fn backend(&self) -> String {
    self.backend.clone()
  }

  #[napi]
  pub fn stop(&mut self) {
    if let Some(mut capture) = self.capture.take() {
      capture.stop();
    }
  }
}

impl Drop for CaptureSession {
  fn drop(&mut self) {
    self.stop();
  }
}

/// Cuts the capture's audio into the wire format's 10ms frames, keeping the
/// remainder for the next delivery.
#[derive(Default)]
struct Frames {
  pending: Vec<f32>,
}

impl Frames {
  fn push(&mut self, pcm: CapturedPcm, mut emit: impl FnMut(Vec<u8>)) {
    self.pending.extend_from_slice(&pcm.samples);
    let frame_len = FRAME_SAMPLES_PER_CH * CHANNELS;
    while self.pending.len() >= frame_len {
      let frame: Vec<u8> = self.pending[..frame_len].iter().flat_map(|s| s.to_le_bytes()).collect();
      self.pending.drain(..frame_len);
      emit(frame);
    }
  }
}

#[napi]
pub fn start_capture(
  options: CaptureOptions,
  on_frame: ThreadsafeFunction<Buffer>,
  on_error: ThreadsafeFunction<String>,
) -> Result<CaptureSession> {
  let mode = CaptureMode::parse(&options.mode, options.targets.as_deref(), None)
    .map_err(|e| Error::new(Status::InvalidArg, e))?;

  let mut frames = Frames::default();
  let emit = move |pcm: CapturedPcm| {
    frames.push(pcm, |bytes| {
      on_frame.call(Ok(bytes.into()), ThreadsafeFunctionCallMode::NonBlocking);
    });
  };
  let emit_error = move |msg: String| {
    on_error.call(Ok(msg), ThreadsafeFunctionCallMode::Blocking);
  };

  let capture =
    audio_capture_core::start(mode, emit, emit_error).map_err(|e| Error::new(Status::InvalidArg, e))?;
  Ok(CaptureSession {
    backend: capture.backend().into(),
    capture: Some(capture),
  })
}
