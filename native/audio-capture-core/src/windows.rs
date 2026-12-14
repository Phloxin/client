//! WASAPI process-loopback backend: per-app / system audio capture.
//!
//! Uses `ActivateAudioInterfaceAsync` with
//! `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`:
//!   - window share  -> INCLUDE_TARGET_PROCESS_TREE of the window's process
//!   - system        -> EXCLUDE_TARGET_PROCESS_TREE of this (silent) helper
//!                      process, i.e. capture everything
//!   - exclude-self  -> EXCLUDE_TARGET_PROCESS_TREE of the pid given, else of the
//!                      Electron main process (our parent), silencing the whole app
//!                      tree including Chromium's audio service - no call echo
//!
//! Process loopback is a virtual render device: it has no fixed mix format,
//! so we simply request the pipeline wire format (48kHz f32 stereo) at
//! Initialize. Availability is probed at runtime (documented for
//! Windows 10 20348+ but reported working on 2004+) - never assumed from the
//! OS version.
//!
//! Each packet is handed on as it comes, stamped with the performance counter time the audio
//! engine gives its first frame. Process loopback delivers nothing while the target renders
//! nothing; that is passed on as it is.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{implement, w, IUnknown, Interface, Ref, Result as WinResult, HRESULT};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
  ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
  IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
  IAudioCaptureClient, IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
  AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
  AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
  AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
  PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
  PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, PROCESS_LOOPBACK_MODE,
  VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{
  PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{CoInitializeEx, BLOB, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
  CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
  AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentProcessId,
  SetEvent, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

use crate::{
  qpc_capture_time, AudioApp, Capabilities, CaptureMode, CapturedPcm, ProcessEntry, Waker, CHANNELS, SAMPLE_RATE,
};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// 200ms WASAPI buffer (in 100ns units) - roomy enough that a delayed drain
/// never drops audio. In event-driven shared mode it is capacity, not delay.
const BUFFER_DURATION_HNS: i64 = 2_000_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
  IncludeTree(u32),
  ExcludeTree(u32),
}

impl Mode {
  pub fn resolve(mode: &CaptureMode) -> Result<Mode, String> {
    match mode {
      CaptureMode::App(targets) => {
        let target = targets.first().ok_or("per-app capture needs a target window or pid")?;
        Ok(Mode::IncludeTree(resolve_target_pid(target)?))
      }
      // Exclude the (silent) capture helper itself = capture everything.
      CaptureMode::System => Ok(Mode::ExcludeTree(std::process::id())),
      // Exclude the tree given, else the Electron main process tree = everything except our app.
      CaptureMode::ExcludeTree(root) => {
        Ok(Mode::ExcludeTree(root.or_else(parent_pid).unwrap_or(std::process::id())))
      }
      CaptureMode::Stub => Err("the stub is not a WASAPI capture".into()),
    }
  }
}

/// Accepts an Electron desktopCapturer source id ("window:HWND:instance") or
/// a raw pid string, and resolves it to the owning process id.
fn resolve_target_pid(target: &str) -> Result<u32, String> {
  if let Some(rest) = target.strip_prefix("window:") {
    let hwnd_raw: isize = rest
      .split(':')
      .next()
      .and_then(|h| h.parse().ok())
      .ok_or_else(|| format!("bad window target '{target}'"))?;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd_raw as *mut core::ffi::c_void), Some(&mut pid)) };
    if pid == 0 {
      return Err(format!("window {hwnd_raw} has no owning process (closed?)"));
    }
    Ok(pid)
  } else {
    target.parse().map_err(|_| format!("bad capture target '{target}'"))
  }
}

fn parent_pid() -> Option<u32> {
  let self_pid = std::process::id();
  unsafe {
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
    let mut entry = PROCESSENTRY32W {
      dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
      ..Default::default()
    };
    let mut parent = None;
    if Process32FirstW(snapshot, &mut entry).is_ok() {
      loop {
        if entry.th32ProcessID == self_pid {
          parent = Some(entry.th32ParentProcessID);
          break;
        }
        if Process32NextW(snapshot, &mut entry).is_err() {
          break;
        }
      }
    }
    let _ = CloseHandle(snapshot);
    parent
  }
}

// ─── Async activation ────────────────────────────────────────────

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivateHandler {
  tx: mpsc::Sender<WinResult<IAudioClient>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivateHandler_Impl {
  fn ActivateCompleted(&self, op: Ref<IActivateAudioInterfaceAsyncOperation>) -> WinResult<()> {
    let result = (|| -> WinResult<IAudioClient> {
      let op = op.ok()?;
      let mut hr = HRESULT::default();
      let mut interface: Option<IUnknown> = None;
      unsafe { op.GetActivateResult(&mut hr, &mut interface)? };
      hr.ok()?;
      interface.ok_or_else(windows::core::Error::empty)?.cast()
    })();
    let _ = self.tx.send(result);
    Ok(())
  }
}

/// Activate a process-loopback IAudioClient for `pid`. Must be called from a
/// COM-initialized thread.
fn activate_process_loopback(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient, String> {
  let params = AUDIOCLIENT_ACTIVATION_PARAMS {
    ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
      ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
        TargetProcessId: pid,
        ProcessLoopbackMode: mode,
      },
    },
  };
  // ManuallyDrop: PROPVARIANT's Drop calls PropVariantClear, which for VT_BLOB
  // does CoTaskMemFree(pBlobData). pBlobData borrows the stack local `params`,
  // not COM-allocated memory, so letting it clear would free a stack pointer
  // (access violation). This variant just borrows params to marshal the call.
  let prop = std::mem::ManuallyDrop::new(PROPVARIANT {
    Anonymous: PROPVARIANT_0 {
      Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
        vt: VT_BLOB,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: PROPVARIANT_0_0_0 {
          blob: BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &params as *const _ as *mut u8,
          },
        },
      }),
    },
  });

  let (tx, rx) = mpsc::channel();
  let handler: IActivateAudioInterfaceCompletionHandler = ActivateHandler { tx }.into();
  // Keep the async operation alive until completion fires.
  let _op = unsafe {
    ActivateAudioInterfaceAsync(
      VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
      &IAudioClient::IID,
      Some(&*prop),
      &handler,
    )
  }
  .map_err(|e| format!("process loopback activation: {e}"))?;

  rx.recv_timeout(Duration::from_secs(3))
    .map_err(|_| "process loopback activation timed out".to_string())?
    .map_err(|e| format!("process loopback unavailable: {e}"))
}

fn wire_format() -> WAVEFORMATEX {
  let block_align = (CHANNELS * 4) as u16;
  WAVEFORMATEX {
    wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
    nChannels: CHANNELS as u16,
    nSamplesPerSec: SAMPLE_RATE,
    nAvgBytesPerSec: SAMPLE_RATE * block_align as u32,
    nBlockAlign: block_align,
    wBitsPerSample: 32,
    cbSize: 0,
  }
}

pub(crate) fn init_com() {
  // S_FALSE (already initialized) is fine; ignore the result.
  unsafe {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
  }
}

/// The capture thread's MMCSS registration (task "Audio"), given back when it goes. A thread
/// that may not join runs at its normal priority.
struct Mmcss(Option<HANDLE>);

impl Mmcss {
  fn join() -> Mmcss {
    let mut task = 0u32;
    match unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task) } {
      Ok(handle) => Mmcss(Some(handle)),
      Err(e) => {
        eprintln!("[audio-capture] MMCSS Audio refused, normal priority: {e}");
        Mmcss(None)
      }
    }
  }
}

impl Drop for Mmcss {
  fn drop(&mut self) {
    if let Some(handle) = self.0.take() {
      let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
    }
  }
}

/// The performance counter now, in 100ns units, as the audio engine stamps packets.
pub(crate) fn counter_now(frequency: i64) -> Option<i64> {
  let mut counter = 0i64;
  unsafe { QueryPerformanceCounter(&mut counter) }.ok()?;
  i64::try_from(i128::from(counter) * 10_000_000 / i128::from(frequency)).ok()
}

// ─── Capabilities / app enumeration ──────────────────────────────

pub fn capabilities() -> Capabilities {
  // Throwaway activation against our own (silent) process: proves the
  // process-loopback virtual device exists on this Windows build.
  let probe = thread::spawn(|| {
    init_com();
    activate_process_loopback(
      unsafe { GetCurrentProcessId() },
      PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    )
    .map(|_| ())
  })
  .join()
  .unwrap_or_else(|_| Err("capability probe thread panicked".into()));

  let reason = probe.err();
  let available = reason.is_none();
  Capabilities {
    backend: if available { "wasapi-process-loopback".into() } else { "none".into() },
    per_app: available,
    exclude_self: available,
    system: available,
    reason,
  }
}

pub fn list_apps() -> Result<Vec<AudioApp>, String> {
  // The Windows picker targets the shared window's process directly
  // (targets: [source id]), so no separate app list is needed.
  Ok(Vec::new())
}

// ─── Window ownership (screen-share window following) ────────────
// desktopCapturer hands out window ids but no process information, so the
// main process can't tell that a game window belongs to the launcher it was
// started from. These two expose just enough to work that out in JS.

/// Owning process id for each desktopCapturer source id, 0 when the window is
/// gone or the id isn't a window (a "screen:" id, for instance).
pub fn window_pids(ids: &[String]) -> Vec<u32> {
  ids.iter().map(|id| resolve_target_pid(id).unwrap_or(0)).collect()
}

/// pid/parent/executable for every running process, for walking a window's
/// process back to the application that launched it.
pub fn list_processes() -> Result<Vec<ProcessEntry>, String> {
  unsafe {
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
      .map_err(|e| format!("process snapshot: {e}"))?;
    let mut entry = PROCESSENTRY32W {
      dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
      ..Default::default()
    };
    let mut processes = Vec::new();
    if Process32FirstW(snapshot, &mut entry).is_ok() {
      loop {
        // szExeFile is a fixed-size, null-terminated UTF-16 buffer.
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        processes.push(ProcessEntry {
          pid: entry.th32ProcessID,
          ppid: entry.th32ParentProcessID,
          exe: String::from_utf16_lossy(&entry.szExeFile[..len]),
        });
        if Process32NextW(snapshot, &mut entry).is_err() {
          break;
        }
      }
    }
    let _ = CloseHandle(snapshot);
    Ok(processes)
  }
}

// ─── Capture session ─────────────────────────────────────────────

/// An event handle, closed when the last owner lets it go.
struct Event(HANDLE);

// SAFETY: an event handle may be signalled and waited on from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Drop for Event {
  fn drop(&mut self) {
    unsafe {
      let _ = CloseHandle(self.0);
    }
  }
}

/// The audio client while it runs: stopped when it goes, on every way out of the capture loop.
struct Started<'a>(&'a IAudioClient);

impl Drop for Started<'_> {
  fn drop(&mut self) {
    unsafe {
      let _ = self.0.Stop();
    }
  }
}

pub fn spawn(
  mode: Mode,
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  emit: impl FnMut(CapturedPcm) + Send + 'static,
  emit_error: impl Fn(String) + Send + 'static,
) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    init_com();
    // A game holding every core must not starve the drain.
    let _mmcss = Mmcss::join();
    // The event WASAPI signals when a packet is ready, also signalled by a stop. Shared with the
    // waker, it is closed only once both have let it go, after the audio client is gone.
    let result = match unsafe { CreateEventW(None, false, false, None) } {
      Ok(handle) => {
        let event = Arc::new(Event(handle));
        let wake = event.clone();
        waker.set(move || unsafe {
          let _ = SetEvent(wake.0);
        });
        let result = run_capture(mode, &stop_flag, &event, emit);
        waker.clear();
        result
      }
      Err(e) => Err(format!("capture event: {e}")),
    };
    if let Err(err) = result {
      emit_error(err);
    }
  })
}

/// The samples of a WASAPI packet: `frames` of interleaved f32 stereo at `data`, copied byte by
/// byte since the buffer has no promised alignment for f32. `None` for no frames or no buffer.
///
/// # Safety
/// `data` is null or points to `frames * CHANNELS * 4` readable bytes.
unsafe fn packet_samples(data: *const u8, frames: u32) -> Option<Vec<f32>> {
  let samples = frames as usize * CHANNELS;
  if samples == 0 || data.is_null() {
    return None;
  }
  let mut pcm = vec![0.0f32; samples];
  // SAFETY: the caller's promise for `data`; `pcm` holds as many bytes, and a byte copy needs
  // no alignment.
  unsafe { std::ptr::copy_nonoverlapping(data, pcm.as_mut_ptr().cast::<u8>(), samples * 4) };
  Some(pcm)
}

fn run_capture(
  mode: Mode,
  stop_flag: &AtomicBool,
  event: &Event,
  mut emit: impl FnMut(CapturedPcm) + Send + 'static,
) -> Result<(), String> {
  let (pid, loopback_mode) = match mode {
    Mode::IncludeTree(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
    Mode::ExcludeTree(pid) => (pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE),
  };
  let client = activate_process_loopback(pid, loopback_mode)?;

  let mut ticks_per_second = 0i64;
  // Without a usable counter every packet is stamped with its arrival.
  let frequency = unsafe { QueryPerformanceFrequency(&mut ticks_per_second) }
    .ok()
    .map(|()| ticks_per_second)
    .filter(|f| *f > 0);

  let format = wire_format();
  unsafe {
    client
      .Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        BUFFER_DURATION_HNS,
        0,
        &format,
        None,
      )
      .map_err(|e| format!("audio client init: {e}"))?;
    client.SetEventHandle(event.0).map_err(|e| format!("event handle: {e}"))?;
  }
  let capture: IAudioCaptureClient =
    unsafe { client.GetService() }.map_err(|e| format!("capture client: {e}"))?;
  unsafe { client.Start() }.map_err(|e| format!("capture start: {e}"))?;
  // Dropped in reverse order of their making: the client stopped, then the capture client and
  // the client released, all before the event, which the caller owns, is closed.
  let _started = Started(&client);

  while !stop_flag.load(Ordering::SeqCst) {
    // Event-driven with a timeout fallback: process loopback events can be
    // sparse while the target is silent. A stop signals the event too.
    unsafe {
      let _ = WaitForSingleObject(event.0, 20) == WAIT_OBJECT_0;
    }
    loop {
      let packet =
        unsafe { capture.GetNextPacketSize() }.map_err(|e| format!("packet size: {e}"))?;
      if packet == 0 {
        break;
      }
      let mut data: *mut u8 = std::ptr::null_mut();
      let mut frames = 0u32;
      let mut flags = 0u32;
      let mut position = 0u64;
      unsafe {
        capture
          .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&raw mut position))
          .map_err(|e| format!("get buffer: {e}"))?;
      }
      let arrived = Instant::now();
      let capture_time = frequency
        .and_then(counter_now)
        .and_then(|now| qpc_capture_time(arrived, position, now))
        .unwrap_or(arrived);
      let pcm = if frames == 0 {
        None
      } else if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
        Some(vec![0.0f32; frames as usize * CHANNELS])
      } else {
        // SAFETY: GetBuffer hands `frames` frames of the format initialized, 8 bytes each.
        unsafe { packet_samples(data, frames) }
      };
      unsafe {
        capture.ReleaseBuffer(frames).map_err(|e| format!("release buffer: {e}"))?;
      }
      if let Some(samples) = pcm {
        emit(CapturedPcm { samples, capture_time });
      }
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn app(targets: &[&str]) -> CaptureMode {
    CaptureMode::App(targets.iter().map(|t| t.to_string()).collect())
  }

  #[test]
  fn per_app_takes_the_first_target_as_a_pid_or_a_window() {
    assert_eq!(Mode::resolve(&app(&["1234", "99"])), Ok(Mode::IncludeTree(1234)));
    assert_eq!(Mode::resolve(&app(&[])), Err("per-app capture needs a target window or pid".into()));
    assert_eq!(Mode::resolve(&app(&["notepad"])), Err("bad capture target 'notepad'".into()));
    assert_eq!(Mode::resolve(&app(&["window:abc:0"])), Err("bad window target 'window:abc:0'".into()));
    // No window has handle 0.
    assert_eq!(Mode::resolve(&app(&["window:0:0"])), Err("window 0 has no owning process (closed?)".into()));
    assert_eq!(window_pids(&["window:0:0".into(), "screen:0:0".into()]), vec![0, 0]);
  }

  #[test]
  fn system_excludes_this_process_and_exclude_self_the_tree_given_else_the_parent() {
    let me = std::process::id();
    assert_eq!(Mode::resolve(&CaptureMode::System), Ok(Mode::ExcludeTree(me)));
    assert_eq!(Mode::resolve(&CaptureMode::ExcludeTree(Some(4210))), Ok(Mode::ExcludeTree(4210)));
    let parent = parent_pid().expect("the test runner has a parent");
    assert_ne!(parent, me);
    assert_eq!(Mode::resolve(&CaptureMode::ExcludeTree(None)), Ok(Mode::ExcludeTree(parent)));
    assert!(Mode::resolve(&CaptureMode::Stub).is_err());
  }

  #[test]
  fn the_process_list_has_this_process_under_its_parent() {
    let me = std::process::id();
    let processes = list_processes().unwrap();
    let entry = processes.iter().find(|p| p.pid == me).expect("this process is listed");
    assert_eq!(Some(entry.ppid), parent_pid());
    assert!(!entry.exe.is_empty());
  }

  #[test]
  fn a_packet_is_copied_from_any_byte_address_and_an_empty_one_is_none() {
    let samples = [0.5f32, -0.25, 1.0, -1.0];
    // The samples' bytes one byte into a buffer: no f32 alignment.
    let mut bytes = vec![0u8; 1 + samples.len() * 4];
    for (n, s) in samples.iter().enumerate() {
      bytes[1 + n * 4..1 + n * 4 + 4].copy_from_slice(&s.to_le_bytes());
    }
    let at = unsafe { bytes.as_ptr().add(1) };
    assert_eq!(unsafe { packet_samples(at, 2) }, Some(samples.to_vec()));
    assert_eq!(unsafe { packet_samples(at, 0) }, None);
    assert_eq!(unsafe { packet_samples(std::ptr::null(), 2) }, None);
  }

  #[test]
  fn the_counter_is_in_100ns_units() {
    let mut frequency = 0i64;
    unsafe { QueryPerformanceFrequency(&mut frequency) }.unwrap();
    let a = counter_now(frequency).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let b = counter_now(frequency).unwrap();
    // 20ms is 200_000 units; a sleep overshoots, never undershoots.
    assert!((200_000..2_000_000).contains(&(b - a)), "{}", b - a);
  }
}
