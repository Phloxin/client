//! WASAPI shared-mode streams, event driven, on a thread of the stream's own that joins MMCSS as
//! "Pro Audio". The audio engine converts between 48kHz f32 and the device's mix format
//! (AUTOCONVERTPCM with its default-quality resampler). The engine runs at its default period,
//! which shared-mode Initialize cannot change; IAudioClient3's smaller periods are not asked for.
//!
//! The stream opens on the device given or the current default. An endpoint notifier, on the
//! OS's notification thread, decides from the endpoint ids the OS gives whether a change concerns
//! this stream (the default moved off its endpoint, or its endpoint went) and only then signals
//! the stream's thread: a stream on the default reopens on the new one; a stream on an id looks
//! its id up again, and reopens on it while it is there and active, or ends once it is gone.
//! Opening and reopening, and every lookup they need, happen on the stream's thread between runs;
//! while a run lasts, the thread only waits, moves audio and reads clocks. A wait that fails ends
//! the stream (`Failed`).
//!
//! No category is set, so streams have the default one (not Communications), no raw mode is
//! asked for, and the session opts out of ducking others.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{w, Interface};
use windows::Win32::Foundation::{GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR};
use windows::Win32::Media::Audio::{
  eCapture, eCommunications, eConsole, eRender, EDataFlow, ERole, IAudioCaptureClient, IAudioClient, IAudioClock,
  IAudioRenderClient, IAudioSessionControl, IAudioSessionControl2, IMMDevice,
  AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED,
  AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
  AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, WaitForMultipleObjects, WaitForSingleObject};

use super::{after_frames, counter_instant, frames_to_duration, hns_to_frames, FADE_FRAMES, Audio, Device, EventFn, Puller, Reblock, Shared, Spawn, StreamEvent, OUTPUT_CHANNELS};
use crate::devices::windows::{default_device, device_by_id, device_id, enumerator, flow_of, is_active, Notice, OwnedEvent, Registration};
use crate::windows::{counter_now, init_com};
use crate::{qpc_capture_time, SAMPLE_RATE};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// A capture's buffer: room for a late thread, not delay.
const CAPTURE_BUFFER_HNS: i64 = 500_000;
/// How long a wait lasts before the device is looked at anyway: an endpoint that vanishes does
/// not always signal.
const WAIT_MS: u32 = 200;
/// The longest wait between looks while the default endpoint's id cannot be read.
const UNREADABLE_WAIT_MAX_MS: u32 = 8_000;

/// The thread's MMCSS registration (task "Pro Audio"), given back when it goes.
struct ProAudio(Option<HANDLE>);

impl ProAudio {
  fn join() -> ProAudio {
    let mut task = 0u32;
    // SAFETY: registers the calling thread; the task name is a static wide string.
    ProAudio(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.ok())
  }
}

impl Drop for ProAudio {
  fn drop(&mut self) {
    if let Some(handle) = self.0.take() {
      // SAFETY: the handle AvSetMmThreadCharacteristicsW gave this thread.
      let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
    }
  }
}

fn stream_format(channels: u16) -> WAVEFORMATEX {
  let block_align = channels * 4;
  WAVEFORMATEX {
    wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
    nChannels: channels,
    nSamplesPerSec: SAMPLE_RATE,
    nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
    nBlockAlign: block_align,
    wBitsPerSample: 32,
    cbSize: 0,
  }
}

/// What `Audio` becomes on the stream's thread.
enum Rt {
  Input { reblock: Reblock, on_block: super::BlockFn, channels: u16 },
  Output { puller: Puller },
}

/// The handles a run waits on: audio ready, stop, and a change that concerns the stream.
struct Events {
  audio: OwnedEvent,
  stop: Arc<OwnedEvent>,
  change: Arc<OwnedEvent>,
}

#[derive(Debug, PartialEq, Eq)]
enum Waited {
  Audio,
  Stop,
  Change,
  /// The wait itself failed, with the OS's error code.
  Failed(u32),
}

/// What a wait on `[stop, change, audio]` returned. `None` for a failed wait (`WAIT_FAILED`) or
/// anything else a wait on events does not return.
fn waited(woke: u32) -> Option<Waited> {
  match woke.wrapping_sub(WAIT_OBJECT_0.0) {
    0 => Some(Waited::Stop),
    1 => Some(Waited::Change),
    // The audio event, or the timeout: either way the device is read.
    2 => Some(Waited::Audio),
    _ if woke == WAIT_TIMEOUT.0 => Some(Waited::Audio),
    _ => None,
  }
}

impl Events {
  /// Waits up to `timeout_ms`.
  fn wait(&self, timeout_ms: u32) -> Waited {
    // SAFETY: handles these own. Stop first, so a stop is never starved by audio.
    let woke = unsafe { WaitForMultipleObjects(&[self.stop.0, self.change.0, self.audio.0], false, timeout_ms) };
    // SAFETY: reads this thread's last error, set by the failed wait.
    waited(woke.0).unwrap_or_else(|| Waited::Failed(unsafe { GetLastError() }.0))
  }

  /// Forgets a change signalled before now.
  fn clear_change(&self) {
    // SAFETY: a handle this owns; an auto-reset event is reset by a wait that finds it set.
    let _ = unsafe { WaitForSingleObject(self.change.0, 0) };
  }
}

fn wait_failed(code: u32) -> String {
  format!("waiting for audio: {}", windows::core::Error::from(WIN32_ERROR(code)))
}

/// Whether `notice` concerns a stream running on the endpoint `running` (none: between runs, when
/// it waits for a device): for a stream on the default (`follows`, of `flow` and `role`), the
/// default moving off its endpoint; for any stream, its endpoint going or no longer active. Between
/// runs any default change of its flow and role, and any endpoint coming or going, is worth a look.
/// Decided on the OS's notification thread from the ids it gives, so the audio thread never asks.
fn concerns(notice: Notice<'_>, running: Option<&[u16]>, follows: bool, flow: EDataFlow, role: ERole) -> bool {
  match notice {
    Notice::Default(f, r, id) => follows && f == flow && r == role && (running.is_none() || id != running),
    Notice::Device { id, gone } => match running {
      None => true,
      Some(ours) => gone && id == Some(ours),
    },
    Notice::Property => false,
  }
}

/// What a stream does once it has looked its device up and tried to open it.
#[derive(Debug, PartialEq, Eq)]
enum Next {
  Run,
  /// The first open failed: the caller is told so.
  Refuse,
  /// No device for now: wait for a change, telling `NoDevice` once.
  Wait,
  /// The device of a stream on an id is gone or no longer active: tell `DeviceLost` and end.
  Lost,
  /// It opened, but on an endpoint that is no longer the one wanted by the time it looked again
  /// (the default moved meanwhile, or the endpoint went inactive): look again after a change or
  /// the wait's timeout, telling nothing. Looking again at once could spin, opening and dropping
  /// a client as fast as the default flips.
  Recheck,
  /// It opened on the default, but the endpoint's id could not be read, so whether it is still
  /// the default cannot be told: no device for now, told once, and looked at again after a
  /// change or a wait that grows while the id stays unreadable (`unreadable_wait_ms`).
  Unreadable,
}

/// `on_id`: the stream is on one device by its id. `found`: the endpoint is there and active (for
/// the default: there is one). `opened`: it opened. `id_read`: once opened, the endpoint's id
/// could be read. `current`: once opened, it is still the endpoint wanted (the default now, or
/// still active). `ran`: the stream has opened before.
///
/// A stream on an id whose client was invalidated (WASAPI's AUDCLNT_E_DEVICE_INVALIDATED, also
/// when the user changes the endpoint's format, or an exclusive-mode program takes it) looks its
/// id up again: still there and active, it reopens on it; there and active but not to be opened
/// (held exclusively), it waits as one on the default with no device does; gone or not active,
/// the stream ends.
fn next_step(on_id: bool, found: bool, opened: bool, id_read: bool, current: bool, ran: bool) -> Next {
  match (found, opened) {
    (true, true) if !on_id && !id_read => Next::Unreadable,
    (true, true) if current => Next::Run,
    (true, true) => Next::Recheck,
    (false, _) if on_id => {
      if ran {
        Next::Lost
      } else {
        Next::Refuse
      }
    }
    // No default at all: the stream opens without a device and waits for one.
    (false, _) => Next::Wait,
    (true, false) if !ran => Next::Refuse,
    (true, false) => Next::Wait,
  }
}

/// The id a run is on: the endpoint's, as read back from it. A stream on an id that cannot read
/// it back, or reads it back empty, is on the id it asked for, which it opened; one on the default
/// has none (empty).
fn run_id(device: &Device, read: Option<String>) -> String {
  match (device, read.filter(|id| !id.is_empty())) {
    (_, Some(id)) => id,
    (Device::Id(wanted), None) => wanted.clone(),
    (_, None) => String::new(),
  }
}

/// Whether the notifier is to compare notices with the run's endpoint, and a change signalled
/// before it is forgotten: only when the endpoint's id is known. Without it every notice is worth
/// a look, as between runs.
fn tracks_endpoint(id: &str) -> bool {
  !id.is_empty()
}

/// The wait before the next look after `in_a_row` looks (at least one) found the default's id
/// unreadable: `WAIT_MS`, doubling, at most `UNREADABLE_WAIT_MAX_MS`.
fn unreadable_wait_ms(in_a_row: u32) -> u32 {
  WAIT_MS.saturating_mul(1 << in_a_row.saturating_sub(1).min(16)).min(UNREADABLE_WAIT_MAX_MS)
}

/// Sets the endpoint the notifier compares notices with.
fn set_running(running: &Mutex<Option<Vec<u16>>>, id: Option<&str>) {
  let mut slot = running.lock().unwrap_or_else(PoisonError::into_inner);
  *slot = id.map(|id| id.encode_utf16().collect());
}

pub fn spawn(spawn: Spawn, audio: Audio) -> thread::JoinHandle<()> {
  thread::Builder::new()
    .name("pylon-audio-wasapi".into())
    .spawn(move || {
      init_com();
      let Spawn { device, shared, stop_flag, waker, mut on_event, ready, .. } = spawn;
      let mmcss = ProAudio::join();
      shared.set_realtime(mmcss.0.is_some());
      let mut ready = Some(ready);
      let result = (|| -> Result<(), String> {
        let events = Events { audio: OwnedEvent::new()?, stop: Arc::new(OwnedEvent::new()?), change: Arc::new(OwnedEvent::new()?) };
        let wake = events.stop.clone();
        waker.set(move || wake.set());
        let result = run(&device, &shared, &stop_flag, audio, &events, &mut on_event, &mut ready);
        waker.clear();
        result
      })();
      shared.ended.store(true, Ordering::SeqCst);
      if let Err(e) = result {
        match ready.take() {
          Some(ready) => {
            let _ = ready.send(Err(e));
          }
          None => on_event(StreamEvent::Failed(e)),
        }
      }
      drop(mmcss);
    })
    .expect("spawn the audio stream thread")
}

/// How a run ended.
enum Exit {
  Stop,
  /// The notifier said the default moved off the endpoint, or the endpoint went; or the client
  /// was invalidated. The device is looked up again.
  Reopen,
  Failed(String),
}

fn run(
  device: &Device,
  shared: &Arc<Shared>,
  stop_flag: &AtomicBool,
  audio: Audio,
  events: &Events,
  on_event: &mut EventFn,
  ready: &mut Option<std::sync::mpsc::Sender<Result<(), String>>>,
) -> Result<(), String> {
  let input = matches!(audio, Audio::Input { .. });
  let (default_flow, role): (EDataFlow, ERole) = (
    if input { eCapture } else { eRender },
    if matches!(device, Device::DefaultCommunications) { eCommunications } else { eConsole },
  );
  let enumerator = enumerator()?;
  // The endpoint a run is on, for the notifier to compare with; none between runs.
  let running: Arc<Mutex<Option<Vec<u16>>>> = Arc::new(Mutex::new(None));
  let follows = device.follows_default();
  let _registration = {
    let (change, running) = (events.change.clone(), running.clone());
    Registration::new(&enumerator, move |notice| {
      let running = running.lock().unwrap_or_else(PoisonError::into_inner);
      if concerns(notice, running.as_deref(), follows, default_flow, role) {
        change.set();
      }
    })?
  };
  let mut rt = match audio {
    Audio::Input { channels, reblock, on_block } => Rt::Input { reblock, on_block, channels },
    Audio::Output { pull } => Rt::Output { puller: Puller::new(pull) },
  };
  let mut ticks_per_second = 0i64;
  // SAFETY: writes the integer given.
  let frequency = unsafe { QueryPerformanceFrequency(&mut ticks_per_second) }.ok().map(|()| ticks_per_second).filter(|f| *f > 0);

  let mut opened_once = false;
  let mut announced_missing = false;
  // Looks in a row that found the default's id unreadable.
  let mut unreadable = 0u32;
  loop {
    if stop_flag.load(Ordering::SeqCst) {
      return Ok(());
    }
    set_running(&running, None);
    let found = match device {
      Device::Id(id) => device_by_id(&enumerator, id).and_then(|d| if is_active(&d) { Ok(d) } else { Err(format!("audio device '{id}' is not active")) }),
      _ => default_device(&enumerator, default_flow, role).ok_or_else(|| "no default audio device".to_string()),
    };
    let opened = found.as_ref().map_err(Clone::clone).and_then(|d| Session::open(d, input, &rt, events));
    // Once opened, from here the notifier compares with this endpoint. A change it signalled
    // before is forgotten, and whether it still holds is looked at once, here, between runs.
    let (id, current) = match (&found, &opened) {
      (Ok(endpoint), Ok(_)) => {
        let id = run_id(device, device_id(endpoint));
        // An id that is not known gives the notifier nothing to compare with, and a change
        // signalled while the client opened is not forgotten: the wait that follows ends at once
        // for it, instead of sleeping over it.
        if tracks_endpoint(&id) {
          set_running(&running, Some(&id));
          events.clear_change();
        }
        let current = match device {
          Device::Id(_) => is_active(endpoint),
          _ => !id.is_empty() && default_device(&enumerator, default_flow, role).and_then(|d| device_id(&d)).as_deref() == Some(id.as_str()),
        };
        (id, current)
      }
      _ => (String::new(), false),
    };
    let step = next_step(!follows, found.is_ok(), opened.is_ok(), !id.is_empty(), current, opened_once);
    if step != Next::Unreadable {
      unreadable = 0;
    }
    match step {
      Next::Run => {}
      Next::Recheck => {
        if !wait_or_look_again(events, stop_flag, WAIT_MS)? {
          return Ok(());
        }
        continue;
      }
      Next::Unreadable => {
        // As a stream with no device: its client goes, it is told once, and any change of an
        // endpoint or a default ends the wait early.
        drop(opened);
        set_running(&running, None);
        if let Some(ready) = ready.take() {
          let _ = ready.send(Ok(()));
        }
        opened_once = true;
        unreadable = unreadable.saturating_add(1);
        if !wait_for_change(events, stop_flag, on_event, &mut announced_missing, shared, unreadable_wait_ms(unreadable))? {
          return Ok(());
        }
        continue;
      }
      Next::Refuse => return Err(opened.err().unwrap_or_default()),
      Next::Lost => {
        if let Device::Id(id) = device {
          on_event(StreamEvent::DeviceLost { device_id: id.clone() });
        }
        return Ok(());
      }
      Next::Wait => {
        // The first time with no device at all, the stream has opened all the same.
        if let Some(ready) = ready.take() {
          let _ = ready.send(Ok(()));
        }
        opened_once = true;
        if !wait_for_change(events, stop_flag, on_event, &mut announced_missing, shared, WAIT_MS)? {
          return Ok(());
        }
        continue;
      }
    }
    let Ok(session) = opened else { continue };
    shared.set_device(Some(id.clone()));
    shared.set_os_period(session.period_frames);
    shared.set_latency(Duration::from_nanos(u64::try_from(session.latency_hns).unwrap_or(0) * 100));
    if let Some(ready) = ready.take() {
      let _ = ready.send(Ok(()));
    }
    announced_missing = false;
    if opened_once {
      // A part block from the device before does not run on into this one.
      if let Rt::Input { reblock, .. } = &mut rt {
        reblock.reset();
      }
    }
    // A stream on the default that reopens tells of the default it is on now; one on an id that
    // reopens on the same endpoint (after its client was invalidated) tells that it runs again.
    on_event(if opened_once && follows { StreamEvent::DefaultChanged { device_id: id.clone() } } else { StreamEvent::Opened { device_id: id.clone() } });
    opened_once = true;

    match session.run(&mut rt, shared, events, frequency) {
      Exit::Stop => return Ok(()),
      Exit::Failed(e) => return Err(e),
      Exit::Reopen => {}
    }
  }
}

/// Waits for a change or the next look, at most `wait_ms`, telling once that there is no device.
/// False on a stop.
fn wait_for_change(events: &Events, stop_flag: &AtomicBool, on_event: &mut EventFn, announced: &mut bool, shared: &Shared, wait_ms: u32) -> Result<bool, String> {
  if !*announced {
    *announced = true;
    shared.set_device(None);
    on_event(StreamEvent::NoDevice);
  }
  wait_or_look_again(events, stop_flag, wait_ms)
}

/// Waits for a change, a stop, or the wait's timeout (`wait_ms`), whichever comes first. False on
/// a stop.
fn wait_or_look_again(events: &Events, stop_flag: &AtomicBool, wait_ms: u32) -> Result<bool, String> {
  if stop_flag.load(Ordering::SeqCst) {
    return Ok(false);
  }
  // A timeout looks again too, in case a notification was missed.
  match events.wait(wait_ms) {
    Waited::Stop => Ok(false),
    Waited::Failed(code) => Err(wait_failed(code)),
    Waited::Audio | Waited::Change => Ok(true),
  }
}

/// An initialized audio client on one endpoint, started by `run`, stopped and released when it
/// goes.
struct Session {
  client: IAudioClient,
  capture: Option<IAudioCaptureClient>,
  render: Option<IAudioRenderClient>,
  clock: Option<IAudioClock>,
  buffer_frames: u32,
  period_frames: u32,
  latency_hns: i64,
}

fn win_error(what: &str, e: windows::core::Error) -> String {
  format!("{what}: {e}")
}

impl Session {
  fn open(device: &IMMDevice, input: bool, rt: &Rt, events: &Events) -> Result<Session, String> {
    let flow = flow_of(device);
    let loopback = input && flow == Some(eRender);
    if !input && flow == Some(eCapture) {
      return Err("not an output device".into());
    }
    let channels = match rt {
      Rt::Input { channels, .. } => *channels,
      Rt::Output { .. } => OUTPUT_CHANNELS,
    };
    // SAFETY: plain COM calls on an endpoint and the client it activates.
    unsafe {
      let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| win_error("audio client", e))?;
      let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
      if loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
      }
      // A render buffer of 0 is the engine's smallest, which is all the delay it adds.
      let buffer = if input { CAPTURE_BUFFER_HNS } else { 0 };
      let format = stream_format(channels);
      client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer, 0, &format, None).map_err(|e| win_error("audio client init", e))?;
      client.SetEventHandle(events.audio.0).map_err(|e| win_error("event handle", e))?;
      let buffer_frames = client.GetBufferSize().map_err(|e| win_error("buffer size", e))?;
      let latency_hns = client.GetStreamLatency().unwrap_or(0);
      let mut default_period = 0i64;
      let _ = client.GetDevicePeriod(Some(&mut default_period), None);
      // Opting out keeps the system from ducking other applications for this stream.
      if let Ok(session) = client.GetService::<IAudioSessionControl>() {
        if let Ok(session) = session.cast::<IAudioSessionControl2>() {
          let _ = session.SetDuckingPreference(true);
        }
      }
      let (capture, render, clock) = if input {
        (Some(client.GetService::<IAudioCaptureClient>().map_err(|e| win_error("capture client", e))?), None, None)
      } else {
        (
          None,
          Some(client.GetService::<IAudioRenderClient>().map_err(|e| win_error("render client", e))?),
          client.GetService::<IAudioClock>().ok(),
        )
      };
      Ok(Session { client, capture, render, clock, buffer_frames, period_frames: hns_to_frames(default_period, SAMPLE_RATE), latency_hns })
    }
  }

  /// Runs until a stop, a change the notifier decided concerns this endpoint, or a failure. The
  /// thread only waits, moves audio and reads clocks meanwhile.
  fn run(&self, rt: &mut Rt, shared: &Shared, events: &Events, frequency: Option<i64>) -> Exit {
    // SAFETY: plain COM calls on the session's own client and services; every buffer taken is
    // released before the next is asked for, and is accessed only within the frames granted.
    unsafe {
      let mut written: u64 = 0;
      if let Some(render) = &self.render {
        // Silence to start on, so the first wake-up finds a buffer to top up.
        if render.GetBuffer(self.buffer_frames).is_ok() {
          let _ = render.ReleaseBuffer(self.buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
          written = u64::from(self.buffer_frames);
        }
      }
      if let Err(e) = self.client.Start() {
        return Exit::Failed(win_error("start", e));
      }
      let clock_frequency = self.clock.as_ref().and_then(|c| c.GetFrequency().ok()).filter(|f| *f > 0);
      let mut first_packet = true;
      // The frame count at which the fade ends; drained once the device has played that far.
      let mut fade_end: Option<u64> = None;
      let exit = loop {
        match events.wait(WAIT_MS) {
          Waited::Stop => break Exit::Stop,
          Waited::Change => break Exit::Reopen,
          // A wait that fails would fail again at once: the stream ends rather than spin.
          Waited::Failed(code) => break Exit::Failed(wait_failed(code)),
          Waited::Audio => {}
        }
        let result = match rt {
          Rt::Input { reblock, on_block, channels } => {
            self.drain_capture(reblock, on_block, *channels, shared, frequency, &mut first_packet)
          }
          Rt::Output { puller } => self.top_up(puller, shared, frequency, clock_frequency, &mut written, &mut fade_end),
        };
        match result {
          Ok(()) => {}
          Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => break Exit::Reopen,
          Err(e) => break Exit::Failed(win_error("audio", e)),
        }
      };
      let _ = self.client.Stop();
      exit
    }
  }

  /// Hands on every packet waiting.
  fn drain_capture(
    &self,
    reblock: &mut Reblock,
    on_block: &mut super::BlockFn,
    channels: u16,
    shared: &Shared,
    frequency: Option<i64>,
    first_packet: &mut bool,
  ) -> windows::core::Result<()> {
    let Some(capture) = &self.capture else { return Ok(()) };
    loop {
      // SAFETY: as `run`.
      unsafe {
        if capture.GetNextPacketSize()? == 0 {
          return Ok(());
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        let mut position = 0u64;
        capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&raw mut position))?;
        let arrived = Instant::now();
        let time = frequency.and_then(counter_now).and_then(|now| qpc_capture_time(arrived, position, now)).unwrap_or(arrived);
        // The first packet after a start is flagged as a break as a matter of course.
        let gap = flags & (AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0 && !std::mem::take(first_packet);
        *first_packet = false;
        if gap {
          shared.xruns.fetch_add(1, Ordering::Relaxed);
        }
        let mut emit = |samples: &[f32], capture_time: Instant, discontinuity: bool| {
          on_block(&super::InputBlock { samples, channels, capture_time, discontinuity })
        };
        if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
          reblock.push_silence(frames as usize, time, gap, &mut emit);
        } else {
          let bytes = std::slice::from_raw_parts(data, frames as usize * usize::from(channels) * 4);
          reblock.push_bytes(bytes, time, gap, &mut emit);
        }
        capture.ReleaseBuffer(frames)?;
      }
    }
  }

  /// Fills what the engine has played since the last time.
  fn top_up(
    &self,
    puller: &mut Puller,
    shared: &Shared,
    frequency: Option<i64>,
    clock_frequency: Option<u64>,
    written: &mut u64,
    fade_end: &mut Option<u64>,
  ) -> windows::core::Result<()> {
    let Some(render) = &self.render else { return Ok(()) };
    // SAFETY: as `run`.
    unsafe {
      let padding = self.client.GetCurrentPadding()?;
      if padding == 0 {
        // The engine has played everything given: it ran dry.
        shared.xruns.fetch_add(1, Ordering::Relaxed);
      }
      let arrived = Instant::now();
      // Where the device is: frames played, and the counter time of that reading.
      let played = self.clock.as_ref().zip(clock_frequency).and_then(|(clock, f)| {
        let (mut position, mut at) = (0u64, 0u64);
        clock.GetPosition(&mut position, Some(&mut at)).ok()?;
        Some(((u128::from(position) * u128::from(SAMPLE_RATE) / u128::from(f)) as u64, at))
      });
      if let (Some(end), Some((played, _))) = (*fade_end, played) {
        if played >= end {
          shared.drained.store(true, Ordering::Relaxed);
        }
      }
      let room = self.buffer_frames.saturating_sub(padding);
      if room == 0 {
        return Ok(());
      }
      // The next frame written plays once everything before it has: the frames in flight after
      // the device's position, counted from when that position was read.
      let play_time = played
        .and_then(|(played, at)| {
          let in_flight = written.saturating_sub(played);
          // What the clock states is still to play before this fill: the stream's delay.
          shared.set_latency(frames_to_duration(in_flight));
          let at = i64::try_from(at).ok()?.checked_add(i64::try_from(in_flight * 10_000_000 / u64::from(SAMPLE_RATE)).ok()?)?;
          counter_instant(arrived, frequency.and_then(counter_now)?, at)
        })
        .unwrap_or_else(|| after_frames(arrived, padding as usize));
      let data = render.GetBuffer(room)?;
      let stopping = shared.stopping.load(Ordering::Relaxed);
      // The fade starts at the first frame of the first fill after the stop asked.
      if stopping && fade_end.is_none() {
        *fade_end = Some(*written + FADE_FRAMES as u64);
      }
      let bytes = std::slice::from_raw_parts_mut(data, room as usize * usize::from(OUTPUT_CHANNELS) * 4);
      puller.fill_bytes(bytes, play_time, stopping);
      render.ReleaseBuffer(room, 0)?;
      *written += u64::from(room);
      Ok(())
    }
  }
}

#[cfg(test)]
mod tests {
  use windows::Win32::Foundation::{WAIT_ABANDONED_0, WAIT_FAILED};

  use super::*;

  fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
  }

  #[test]
  fn a_failed_wait_is_told_apart_from_audio_a_stop_a_change_and_the_timeout() {
    assert_eq!(waited(WAIT_OBJECT_0.0), Some(Waited::Stop));
    assert_eq!(waited(WAIT_OBJECT_0.0 + 1), Some(Waited::Change));
    assert_eq!(waited(WAIT_OBJECT_0.0 + 2), Some(Waited::Audio));
    assert_eq!(waited(WAIT_TIMEOUT.0), Some(Waited::Audio));
    assert_eq!(waited(WAIT_FAILED.0), None);
    assert_eq!(waited(WAIT_ABANDONED_0.0), None);
    assert_eq!(waited(WAIT_OBJECT_0.0 + 3), None);
  }

  #[test]
  fn a_running_stream_hears_only_of_its_own_endpoint_moving_or_going() {
    let (ours, other) = (wide("{0.0.0.00000000}.{ours}"), wide("{0.0.0.00000000}.{other}"));
    let running = |follows: bool, notice: Notice<'_>| concerns(notice, Some(&ours), follows, eRender, eConsole);
    let on_default = |notice: Notice<'_>| running(true, notice);
    // The default of its flow and role moved to another endpoint, or to none.
    assert!(on_default(Notice::Default(eRender, eConsole, Some(&other))));
    assert!(on_default(Notice::Default(eRender, eConsole, None)));
    // The default named again as it is, or another flow's or role's: nothing to do.
    assert!(!on_default(Notice::Default(eRender, eConsole, Some(&ours))));
    assert!(!on_default(Notice::Default(eCapture, eConsole, Some(&other))));
    assert!(!on_default(Notice::Default(eRender, eCommunications, Some(&other))));
    // Its endpoint went, or is no longer active; any other endpoint coming or going is not its.
    for follows in [true, false] {
      assert!(running(follows, Notice::Device { id: Some(&ours), gone: true }));
      assert!(!running(follows, Notice::Device { id: Some(&ours), gone: false }));
      assert!(!running(follows, Notice::Device { id: Some(&other), gone: true }));
      assert!(!running(follows, Notice::Device { id: None, gone: true }));
      assert!(!running(follows, Notice::Property));
    }
    // A stream on an id does not follow the default.
    assert!(!running(false, Notice::Default(eRender, eConsole, Some(&other))));
  }

  #[test]
  fn between_runs_a_stream_looks_again_at_any_endpoint_or_default_change() {
    let other = wide("{other}");
    assert!(concerns(Notice::Device { id: Some(&other), gone: false }, None, true, eCapture, eConsole));
    assert!(concerns(Notice::Device { id: Some(&other), gone: true }, None, false, eCapture, eConsole));
    assert!(concerns(Notice::Default(eCapture, eConsole, Some(&other)), None, true, eCapture, eConsole));
    assert!(!concerns(Notice::Default(eRender, eConsole, Some(&other)), None, true, eCapture, eConsole));
    assert!(!concerns(Notice::Property, None, true, eCapture, eConsole));
  }

  #[test]
  fn a_stream_on_an_id_reopens_while_its_endpoint_is_there_and_active_and_ends_once_it_is_not() {
    // Invalidated and looked up again: still there and active, it runs on it again.
    assert_eq!(next_step(true, true, true, true, true, true), Next::Run);
    // There and active, but it would not open (an exclusive-mode program holds it): it waits.
    assert_eq!(next_step(true, true, false, true, false, true), Next::Wait);
    // Gone, or not active: the stream ends with DeviceLost.
    assert_eq!(next_step(true, false, false, true, false, true), Next::Lost);
    // Before it ever opened, either failure goes to the caller.
    assert_eq!(next_step(true, false, false, true, false, false), Next::Refuse);
    assert_eq!(next_step(true, true, false, true, false, false), Next::Refuse);
  }

  #[test]
  fn a_stream_on_the_default_waits_for_one_and_reopens_on_each() {
    assert_eq!(next_step(false, true, true, true, true, false), Next::Run);
    assert_eq!(next_step(false, true, true, true, true, true), Next::Run);
    // No default at all, even at the start: it opens without one and waits.
    assert_eq!(next_step(false, false, false, true, false, false), Next::Wait);
    assert_eq!(next_step(false, false, false, true, false, true), Next::Wait);
    // A default that will not open: refused at the start, waited out later.
    assert_eq!(next_step(false, true, false, true, false, false), Next::Refuse);
    assert_eq!(next_step(false, true, false, true, false, true), Next::Wait);
  }

  #[test]
  fn an_endpoint_that_is_no_longer_the_one_wanted_once_opened_is_looked_at_again_after_a_wait() {
    // The default moved (or flips back and forth) between the lookup and the check after
    // opening: the stream waits for a change or the wait's timeout before it looks again, at
    // start and later alike, instead of reopening at once.
    for ran in [false, true] {
      assert_eq!(next_step(false, true, true, true, false, ran), Next::Recheck);
      // A stream on an id whose endpoint went inactive meanwhile does the same; the next lookup
      // finds it gone and ends the stream.
      assert_eq!(next_step(true, true, true, true, false, ran), Next::Recheck);
    }
  }

  #[test]
  fn a_default_whose_id_cannot_be_read_is_no_device_looked_at_again_after_a_growing_wait() {
    // Opened on the default, whose id could not be read: whether it is still the default cannot
    // be told, so the stream waits as one with no device, at start and later alike.
    for ran in [false, true] {
      assert_eq!(next_step(false, true, true, false, false, ran), Next::Unreadable);
    }
    // A stream on an id knows its endpoint without reading it back.
    assert_eq!(next_step(true, true, true, false, true, true), Next::Run);
    // Not opened, or no default: as before, whatever the id.
    assert_eq!(next_step(false, true, false, false, false, true), Next::Wait);
    assert_eq!(next_step(false, false, false, false, false, true), Next::Wait);
    // The waits: 200 ms, doubling, held at 8 s however long the id stays unreadable.
    let waits: Vec<u32> = (1..=9).map(unreadable_wait_ms).collect();
    assert_eq!(waits, [200, 400, 800, 1_600, 3_200, 6_400, 8_000, 8_000, 8_000]);
    assert_eq!(unreadable_wait_ms(u32::MAX), UNREADABLE_WAIT_MAX_MS);
    assert_eq!(unreadable_wait_ms(0), WAIT_MS);
  }

  #[test]
  fn an_endpoint_whose_id_cannot_be_read_is_followed_by_no_id_unless_the_stream_asked_for_one() {
    let wanted = || Device::Id("{0.0.0.00000000}.{wanted}".into());
    // Read back: that id, whatever was asked for.
    assert_eq!(run_id(&Device::Default, Some("{read}".into())), "{read}");
    assert_eq!(run_id(&wanted(), Some("{read}".into())), "{read}");
    // Not read back: a stream on an id is on the id it asked for, so its events, its removal
    // notices and its state carry that; one on the default has none.
    assert_eq!(run_id(&wanted(), None), "{0.0.0.00000000}.{wanted}");
    assert_eq!(run_id(&Device::Default, None), "");
    assert_eq!(run_id(&Device::DefaultCommunications, None), "");
    // An id read back empty is not read: the same fallbacks as for none.
    assert_eq!(run_id(&wanted(), Some(String::new())), "{0.0.0.00000000}.{wanted}");
    assert_eq!(run_id(&Device::Default, Some(String::new())), "");
    assert_eq!(run_id(&Device::DefaultCommunications, Some(String::new())), "");
    assert!(tracks_endpoint(&run_id(&wanted(), Some(String::new()))));
    // Only a known id is compared with notices (and forgets a change signalled before): the
    // default with an unreadable id leaves the notifier as between runs, where any notice wakes
    // the wait at once.
    assert!(tracks_endpoint(&run_id(&wanted(), None)));
    assert!(!tracks_endpoint(&run_id(&Device::Default, None)));
    let other = wide("{other}");
    assert!(concerns(Notice::Device { id: Some(&other), gone: false }, None, true, eRender, eConsole));
  }
}
