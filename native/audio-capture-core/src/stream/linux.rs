//! PipeWire streams. The stream's own thread runs its main loop: it connects, finds the device,
//! and follows the registry and the default metadata for what happens to it. The audio runs on
//! libpipewire's data loop thread (`RT_PROCESS`), to which the client's module-rt gives
//! real-time priority (directly or through RTKit).
//!
//! A stream on the default has no target: the session manager links it to the default and moves
//! it when the default changes (WirePlumber's `linking.follow-default-target`). A stream on an id
//! targets that node and does not reconnect elsewhere; its node leaving the registry ends it.
//! The node's quantum is asked for with `node.latency`; the graph runs at the smallest any
//! client asks for, so it may run at less.
//!
//! Needs PipeWire 0.3.50 (`pw_stream_get_time_n`, `pw_buffer.requested`), read through the raw
//! bindings.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::{properties::properties, spa};
use spa::pod::Pod;

use super::{
  after_frames, frames_to_duration, monotonic_instant, node_latency, Audio, Device, EventFn, Puller, Shared, Spawn,
  StreamEvent, OUTPUT_CHANNELS,
};
use crate::devices::linux::{sync_by, watch_graph, Change, Graph, OnChange};
use crate::linux::{connect, monotonic_ns};
use crate::{stream_capture_time, StreamTime, SAMPLE_RATE};

/// How long the stream's setup waits for PipeWire: within `open_input`'s and `open_output`'s 10 s,
/// so their caller gets this error rather than their own timeout.
const SETUP_TIMEOUT: Duration = Duration::from_secs(9);
/// How long a stream on an id that failed waits for the registry to say whether its device went.
const LOST_CHECK_TIMEOUT: Duration = Duration::from_secs(1);

pub fn spawn(spawn: Spawn, audio: Audio) -> thread::JoinHandle<()> {
  thread::Builder::new()
    .name("pylon-audio-pw".into())
    .spawn(move || {
      let Spawn { device, os_period_frames, shared, stop_flag, waker, on_event, ready } = spawn;
      let mut ready = Some(ready);
      let on_event = Rc::new(RefCell::new(on_event));
      let result = run(&device, os_period_frames, &shared, &stop_flag, &waker, audio, &on_event, &mut ready);
      waker.clear();
      shared.ended.store(true, Ordering::SeqCst);
      if let Err(e) = result {
        match ready.take() {
          Some(ready) => {
            let _ = ready.send(Err(e));
          }
          None => (on_event.borrow_mut())(StreamEvent::Failed(e)),
        }
      }
    })
    .expect("spawn the audio stream thread")
}

/// What `Audio` becomes on the audio thread.
enum Rt {
  Input { reblock: super::Reblock, on_block: super::BlockFn, channels: u16 },
  Output { puller: Puller },
}

/// The audio thread's state, moved into the process callback.
struct Process {
  rt: Rt,
  shared: Arc<Shared>,
  /// Set by the stream's thread when the stream moved: the next block follows a break.
  moved: Arc<AtomicBool>,
  /// The previous cycle: the graph's ticks and the frames it carried.
  last: Option<(u64, u64)>,
  cycles: u64,
}

#[allow(clippy::too_many_arguments)]
fn run(
  device: &Device,
  os_period_frames: u32,
  shared: &Arc<Shared>,
  stop_flag: &AtomicBool,
  waker: &crate::Waker,
  audio: Audio,
  on_event: &Rc<RefCell<EventFn>>,
  ready: &mut Option<std::sync::mpsc::Sender<Result<(), String>>>,
) -> Result<(), String> {
  let input = matches!(audio, Audio::Input { .. });
  let (mainloop, _context, core) = connect().map_err(|e| format!("pipewire connect: {e}"))?;

  // The first failure ends the loop; it is told once the loop has ended.
  let failure: Rc<RefCell<Option<StreamEvent>>> = Rc::new(RefCell::new(None));
  let end: Rc<dyn Fn(StreamEvent)> = {
    let (mainloop, failure) = (mainloop.clone(), failure.clone());
    Rc::new(move |event| {
      failure.borrow_mut().get_or_insert(event);
      mainloop.quit();
    })
  };

  // The device: its node's global id while it is in the registry, for an id.
  let target: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
  let moved = Arc::new(AtomicBool::new(false));
  let started = Rc::new(Cell::new(false));
  let follows = device.follows_default();
  let default_of = move |graph: &Graph| if input { graph.default_source.clone() } else { graph.default_sink.clone() };
  let on_change: OnChange = {
    let (target, moved, started, shared, on_event, end) = (target.clone(), moved.clone(), started.clone(), shared.clone(), on_event.clone(), end.clone());
    let device_id = match device {
      Device::Id(id) => id.clone(),
      _ => String::new(),
    };
    Rc::new(move |change, graph| {
      if !started.get() {
        return;
      }
      match change {
        Change::Removed(id) if target.get() == Some(id) => {
          target.set(None);
          end(StreamEvent::DeviceLost { device_id: device_id.clone() });
        }
        Change::Default if follows => {
          let now = default_of(graph);
          let was = shared.info().device_id;
          if now == was {
            return;
          }
          shared.set_device(now.clone());
          moved.store(true, Ordering::Relaxed);
          let event = match now {
            Some(device_id) => StreamEvent::DefaultChanged { device_id },
            None => StreamEvent::NoDevice,
          };
          (on_event.borrow_mut())(event);
        }
        _ => {}
      }
    })
  };
  let graph_watch = watch_graph(&core, on_change)?;

  // A stop wakes the loop at once and quits it; during setup the round trips see the flag.
  let (to_loop, from_others) = pw::channel::channel::<()>();
  let _receiver = {
    let quit = mainloop.clone();
    from_others.attach(mainloop.loop_(), move |()| quit.quit())
  };
  waker.set(move || {
    let _ = to_loop.send(());
  });

  let deadline = Instant::now() + SETUP_TIMEOUT;
  for _ in 0..2 {
    sync_by(&mainloop, &core, deadline, stop_flag).map_err(|e| format!("{e} ({} s)", SETUP_TIMEOUT.as_secs()))?;
  }

  // The device as it is now.
  let (target_name, capture_sink) = match device {
    Device::Id(name) => {
      let graph = graph_watch.graph.borrow();
      let (id, node) = graph.by_name(name).ok_or_else(|| format!("no audio device '{name}'"))?;
      let capture_sink = match (input, node.class.records(), node.class.plays()) {
        (true, true, _) | (false, _, true) => false,
        // An output's monitor: what it plays.
        (true, false, true) => true,
        _ => return Err(format!("'{name}' is not an output device")),
      };
      target.set(Some(id));
      shared.set_device(Some(name.clone()));
      (Some(name.clone()), capture_sink)
    }
    Device::Default | Device::DefaultCommunications => {
      shared.set_device(default_of(&graph_watch.graph.borrow()));
      (None, false)
    }
  };

  let mut props = properties! {
    *pw::keys::MEDIA_TYPE => "Audio",
    *pw::keys::MEDIA_CATEGORY => if input { "Capture" } else { "Playback" },
    *pw::keys::NODE_NAME => if input { "pylon-voice-capture" } else { "pylon-voice-playback" },
    *pw::keys::NODE_LATENCY => node_latency(os_period_frames),
    // WirePlumber neither saves nor restores anything for these streams (a volume, a mute, a
    // target picked in a mixer): each opening asks for its device itself, and nothing of ours
    // is left in its saved state.
    "state.restore-props" => "false",
    "state.restore-target" => "false"
  };
  if let Some(name) = &target_name {
    props.insert(*pw::keys::TARGET_OBJECT, name.as_str());
  }
  if capture_sink {
    props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
  }
  let stream = pw::stream::StreamBox::new(&core, if input { "pylon-voice-capture" } else { "pylon-voice-playback" }, props)
    .map_err(|e| format!("stream create: {e}"))?;

  let (channels, rt) = match audio {
    Audio::Input { channels, reblock, on_block } => (channels, Rt::Input { reblock, on_block, channels }),
    Audio::Output { pull } => (OUTPUT_CHANNELS, Rt::Output { puller: Puller::new(pull) }),
  };
  let mut process = Process { rt, shared: shared.clone(), moved: moved.clone(), last: None, cycles: 0 };

  // The daemon gone is an error on the core: the stream would only fall back to unconnected.
  let _core_listener = {
    let end = end.clone();
    core
      .add_listener_local()
      .error(move |id, _seq, res, message| {
        if id == pw::core::PW_ID_CORE && res == -libc::EPIPE {
          end(StreamEvent::Failed(format!("pipewire connection lost: {message}")));
        }
      })
      .register()
  };

  let connected = Rc::new(Cell::new(false));
  let _stream_listener = {
    let (end, on_event, shared, target, connected) = (end.clone(), on_event.clone(), shared.clone(), target.clone(), connected.clone());
    let lost_name = target_name.clone();
    stream
      .add_local_listener_with_user_data(())
      .state_changed(move |_stream, _data, _old, new| {
        let lost = || match (&lost_name, target.get()) {
          // The session manager drops a stream whose device went; the registry may tell of the
          // device after the stream.
          (Some(name), None) => Some(StreamEvent::DeviceLost { device_id: name.clone() }),
          _ => None,
        };
        match new {
          pw::stream::StreamState::Streaming if !connected.replace(true) => {
            let event = match shared.info().device_id {
              Some(device_id) => StreamEvent::Opened { device_id },
              None => StreamEvent::NoDevice,
            };
            (on_event.borrow_mut())(event);
          }
          pw::stream::StreamState::Error(e) => end(lost().unwrap_or(StreamEvent::Failed(format!("stream error: {e}")))),
          pw::stream::StreamState::Unconnected if connected.get() => {
            end(lost().unwrap_or(StreamEvent::Failed("the stream was disconnected".into())))
          }
          _ => {}
        }
      })
      .process(move |stream, _data| process.cycle(stream))
      .register()
      .map_err(|e| format!("stream listener: {e}"))?
  };

  let format = format_pod(channels)?;
  let mut params = [Pod::from_bytes(&format).ok_or("format pod parse")?];
  let mut flags = pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS;
  if target_name.is_some() {
    flags |= pw::stream::StreamFlags::DONT_RECONNECT;
  }
  let direction = if input { spa::utils::Direction::Input } else { spa::utils::Direction::Output };
  stream.connect(direction, None, flags, &mut params).map_err(|e| format!("stream connect: {e}"))?;
  started.set(true);
  if let Some(ready) = ready.take() {
    let _ = ready.send(Ok(()));
  }

  if !stop_flag.load(Ordering::SeqCst) {
    mainloop.run();
  }
  waker.clear();

  let _ = stream.disconnect();
  let mut failure = failure.borrow_mut().take();
  if let (Some(StreamEvent::Failed(_)), Some(name)) = (&failure, &target_name) {
    // The session manager drops a stream whose device went, often before the registry tells of
    // the device: one round trip lets the registry catch up, so a device that went is told as
    // lost and not as a failure.
    let settled = !stop_flag.load(Ordering::SeqCst) && sync_by(&mainloop, &core, Instant::now() + LOST_CHECK_TIMEOUT, stop_flag).is_ok();
    if settled && graph_watch.graph.borrow().by_name(name).is_none() {
      failure = Some(StreamEvent::DeviceLost { device_id: name.clone() });
    }
  }
  if let Some(event) = failure {
    if !stop_flag.load(Ordering::SeqCst) {
      shared.ended.store(true, Ordering::SeqCst);
      (on_event.borrow_mut())(event);
    }
  }
  Ok(())
}

/// The stream's format: f32le at 48kHz, mono or FL FR. The stream's adapter converts the
/// device's own format to and from it.
fn format_pod(channels: u16) -> Result<Vec<u8>, String> {
  let mut info = spa::param::audio::AudioInfoRaw::new();
  info.set_format(spa::param::audio::AudioFormat::F32LE);
  info.set_rate(SAMPLE_RATE);
  info.set_channels(u32::from(channels));
  let mut position = [0; spa::param::audio::MAX_CHANNELS];
  if channels == 1 {
    position[0] = libspa_sys::SPA_AUDIO_CHANNEL_MONO;
  } else {
    position[0] = libspa_sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = libspa_sys::SPA_AUDIO_CHANNEL_FR;
  }
  info.set_position(position);
  Ok(
    pw::spa::pod::serialize::PodSerializer::serialize(
      std::io::Cursor::new(Vec::new()),
      &pw::spa::pod::Value::Object(pw::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: pw::spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
      }),
    )
    .map_err(|e| format!("format pod: {e:?}"))?
    .0
    .into_inner(),
  )
}

/// Whether the calling thread runs under a real-time policy.
fn thread_is_realtime() -> bool {
  // SAFETY: reads the calling thread's policy.
  let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
  policy == libc::SCHED_FIFO || policy == libc::SCHED_RR
}

/// A delay of `delay` ticks at `rate` as a duration; none for no rate or a negative delay.
fn ticks_to_duration(ticks: i64, rate: libspa_sys::spa_fraction) -> Duration {
  if rate.denom == 0 || ticks <= 0 {
    return Duration::ZERO;
  }
  Duration::from_nanos(u64::try_from(i128::from(ticks) * i128::from(rate.num) * 1_000_000_000 / i128::from(rate.denom)).unwrap_or(u64::MAX))
}

/// Whether the graph skipped time between two cycles: the ticks moved on by over one and a half
/// times what the earlier cycle carried.
fn skipped(last: Option<(u64, u64)>, ticks: u64, rate: libspa_sys::spa_fraction) -> bool {
  let Some((last_ticks, last_frames)) = last else { return false };
  if rate.denom == 0 || ticks <= last_ticks || last_frames == 0 {
    return false;
  }
  let moved = ticks_to_duration(i64::try_from(ticks - last_ticks).unwrap_or(i64::MAX), rate);
  let carried = frames_to_duration(last_frames);
  moved > carried + carried / 2
}

impl Process {
  /// One graph cycle, on the data loop thread: no allocation, lock or logging.
  fn cycle(&mut self, stream: &pw::stream::Stream) {
    let raw = stream.as_raw_ptr();
    // module-rt raises the thread after it has started (RTKit answers later), so the policy is
    // read again now and then.
    if self.cycles.is_multiple_of(128) {
      self.shared.set_realtime(thread_is_realtime());
    }
    self.cycles = self.cycles.wrapping_add(1);
    // SAFETY: a buffer dequeued here is ours until queued back below; its data is mapped
    // (MAP_BUFFERS) and the chunk's offset and size are kept inside `maxsize`.
    unsafe {
      let buffer = pw::sys::pw_stream_dequeue_buffer(raw);
      if buffer.is_null() {
        return;
      }
      let spa_buffer = (*buffer).buffer;
      if spa_buffer.is_null() || (*spa_buffer).n_datas == 0 || (*spa_buffer).datas.is_null() {
        pw::sys::pw_stream_queue_buffer(raw, buffer);
        return;
      }
      let data = &mut *(*spa_buffer).datas;
      if data.data.is_null() || data.chunk.is_null() {
        pw::sys::pw_stream_queue_buffer(raw, buffer);
        return;
      }
      let mut time: pw::sys::pw_time = std::mem::zeroed();
      let timed = pw::sys::pw_stream_get_time_n(raw, &mut time, std::mem::size_of::<pw::sys::pw_time>()) == 0;
      let arrived = Instant::now();
      let mono = monotonic_ns();
      let maxsize = data.maxsize as usize;
      let delay = if timed { ticks_to_duration(time.delay, time.rate) } else { Duration::ZERO };
      if timed {
        self.shared.set_latency(delay);
      }
      let moved = self.moved.swap(false, Ordering::Relaxed);
      match &mut self.rt {
        Rt::Input { reblock, on_block, channels } => {
          let chunk = &*data.chunk;
          let offset = (chunk.offset as usize).min(maxsize);
          let size = (chunk.size as usize).min(maxsize - offset);
          let bytes = std::slice::from_raw_parts(data.data.cast::<u8>().add(offset), size);
          let frames = (size / (4 * usize::from(*channels))) as u64;
          let gap = timed && skipped(self.last, time.ticks, time.rate);
          if gap {
            self.shared.xruns.fetch_add(1, Ordering::Relaxed);
          }
          if timed {
            self.last = Some((time.ticks, frames));
          }
          if frames > 0 {
            self.shared.set_os_period(frames as u32);
          }
          let report = StreamTime { now: time.now, delay: time.delay, rate_num: time.rate.num, rate_denom: time.rate.denom };
          let first = if timed { stream_capture_time(arrived, mono, report).unwrap_or(arrived) } else { arrived };
          let channels = *channels;
          reblock.push_bytes(bytes, first, gap || moved, &mut |samples, capture_time, discontinuity| {
            on_block(&super::InputBlock { samples, channels, capture_time, discontinuity })
          });
        }
        Rt::Output { puller } => {
          let stride = 4 * OUTPUT_CHANNELS as usize;
          let room = maxsize / stride;
          let requested = (*buffer).requested as usize;
          let frames = if requested == 0 { room.min(super::MAX_PULL_FRAMES) } else { requested.min(room) };
          if timed && skipped(self.last, time.ticks, time.rate) {
            self.shared.xruns.fetch_add(1, Ordering::Relaxed);
          }
          if timed {
            self.last = Some((time.ticks, frames as u64));
          }
          if frames > 0 {
            self.shared.set_os_period(frames as u32);
          }
          // The next frame the stream gives reaches the device `delay` after the cycle began,
          // behind whatever is still queued or buffered in the stream.
          let cycle = if timed && time.now > 0 { monotonic_instant(arrived, mono, time.now) } else { arrived };
          let behind = if timed { time.queued.saturating_add(time.buffered) as usize } else { 0 };
          let play_time = after_frames(cycle + delay, behind);
          let out = std::slice::from_raw_parts_mut(data.data.cast::<u8>(), frames * stride);
          let stopping = self.shared.stopping.load(Ordering::Relaxed);
          if puller.fill_bytes(out, play_time, stopping) && stopping {
            self.shared.drained.store(true, Ordering::Relaxed);
          }
          let chunk = &mut *data.chunk;
          chunk.offset = 0;
          chunk.stride = stride as i32;
          chunk.size = (frames * stride) as u32;
          (*buffer).size = frames as u64;
        }
      }
      pw::sys::pw_stream_queue_buffer(raw, buffer);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const RATE: libspa_sys::spa_fraction = libspa_sys::spa_fraction { num: 1, denom: 48_000 };

  #[test]
  fn a_tick_count_at_the_graph_rate_is_a_duration() {
    assert_eq!(ticks_to_duration(480, RATE), Duration::from_millis(10));
    assert_eq!(ticks_to_duration(-480, RATE), Duration::ZERO);
    assert_eq!(ticks_to_duration(441, libspa_sys::spa_fraction { num: 1, denom: 44_100 }), Duration::from_millis(10));
    assert_eq!(ticks_to_duration(480, libspa_sys::spa_fraction { num: 1, denom: 0 }), Duration::ZERO);
  }

  #[test]
  fn a_cycle_is_skipped_when_the_ticks_jump_past_what_the_last_one_carried() {
    // 480 frames a cycle: 480 ticks on is on time, 960 is a missed cycle.
    assert!(!skipped(Some((1_000, 480)), 1_480, RATE));
    assert!(!skipped(Some((1_000, 480)), 1_700, RATE));
    assert!(skipped(Some((1_000, 480)), 1_960, RATE));
    // A graph at 44.1kHz carrying 480 frames of ours (10ms) a cycle.
    let rate = libspa_sys::spa_fraction { num: 1, denom: 44_100 };
    assert!(!skipped(Some((0, 480)), 441, rate));
    assert!(skipped(Some((0, 480)), 882, rate));
    // Nothing to compare with.
    assert!(!skipped(None, 9_999, RATE));
    assert!(!skipped(Some((1_000, 0)), 9_999, RATE));
    assert!(!skipped(Some((1_000, 480)), 900, RATE));
  }
}
