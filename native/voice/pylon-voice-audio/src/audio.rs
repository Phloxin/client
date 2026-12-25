// The OS's audio devices for a voice call (audio-capture-core: PipeWire on Linux, WASAPI on
// Windows): the microphone, captured in 10 ms blocks into the chain's ring (`chain`); the output,
// whose pull callback runs the playback's mixer (`playback`); and, for the `loopback` echo
// reference, an input on the output device.
//
// `VoiceAudio` owns them and a thread of its own that looks after them: each stream's events and
// each change of the OS's device list come to it as notes, and it acts on them at once; once a
// second it tells each stream's figures. What it tells goes out as `AudioEvent`s on one std
// channel. Its methods may be called from any thread.
//
// A device that cannot be opened, or goes, never ends anything. A stream that ended is opened
// again as its `Revival` decides. With `fallback_to_default`, a stream on a device chosen by id
// that cannot be had is stood in for by the default device of its direction until the chosen one
// is listed again, then taken back (`stand_in`). Meanwhile the microphone sends nothing (the chain
// gets no blocks) and the playback discards what comes (the feeder drops packets while the output
// does not run). The ring end each real-time callback held (the capture's raw producer, the
// playback's mixer, the loopback's reference producer) is lent to it and comes back when its
// stream is stopped, so a reopened stream feeds the same chain, mixer and ring. Each open on a
// device after the start restarts the echo reference's alignment (`DeviceChanges`).
//
// The tap of the sounds that are not a call's (`ProgramTap`) belongs to whoever hands it over and
// takes it back, so it is with the callback only while a stream runs (`Program`): an open the OS
// takes its time for keeps the mixer for as long, whatever is stopped meanwhile.
//
// Every open runs on a thread of its own (the OS may take up to 10 s), one per way at a time, and
// so does the start of the device list's watch; what it opened comes back with a note, so nothing
// here waits on a device. `VoiceAudio::open` waits for the first opens; `open_in_background`
// does not. A stream's events carry the generation of its side they were opened in: those of a
// stream opened before the side moved to another device change nothing.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::Ordering,
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use audio_capture_core::{
    Device, DeviceList, DeviceWatch, InputBlock, InputConfig, InputStream, OutputBlock,
    OutputConfig, OutputStream, StreamEvent, StreamInfo, open_input, open_output,
};
use pylon_media::audio::{PcmAudioSource, PcmCounts, PcmQueueCounts, pcm_queue};
use pylon_voice_capture::{BLOCK, InputMode, Profile, Settings};
use pylon_voice_playout::PlayoutConfig;
use rtrb::Producer;
use tracing::{info, warn};

use crate::{
    AudioEvent,
    chain::{
        BlockSink, ChainCommand, ChainHandle, ChainSetup, ChainWorker, RawCounts, RawProducer,
        Speaking,
    },
    cue::{CueClip, CueSender},
    playback::{AudioSide, Feeder, MonitorSwitch, OutputState, ProgramControl, playback},
    program::{ProgramSignal, ProgramTap},
    reference::{
        DeviceChanges, EchoReference, ReferenceBlock, ReferenceDrops, ReferenceTap, reference_ring,
    },
    revival::{ReopenNote, Revival, StandIn, Step, Way, stand_in},
    test_devices::{self, Devices, TestStream},
};

/// The microphone's blocks: 10 ms.
const CAPTURE_PERIOD_FRAMES: u32 = BLOCK as u32;
/// The period the output asks the OS for: 10 ms.
const OUTPUT_PERIOD_FRAMES: u32 = 480;
/// Blocks that wait for the encoder before its queue drops them: 160 ms.
pub const ENCODER_SLOTS: usize = 16;
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

// ─── Devices as a host shows them ────────────────────────────────

/// One device as the lists name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    /// PipeWire's `node.name` on Linux, the WASAPI endpoint id on Windows.
    pub id: String,
    /// The OS's label.
    pub name: String,
    /// The OS's default of its direction (at most one per list).
    pub default: bool,
}

/// The OS's inputs and outputs, each sorted by name then id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceLists {
    pub inputs: Vec<DeviceEntry>,
    pub outputs: Vec<DeviceEntry>,
}

impl From<&DeviceList> for DeviceLists {
    fn from(list: &DeviceList) -> Self {
        let entries = |devices: &[audio_capture_core::DeviceInfo]| {
            let mut entries: Vec<DeviceEntry> = devices
                .iter()
                .map(|d| DeviceEntry {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    default: d.is_default,
                })
                .collect();
            entries.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
            entries
        };
        DeviceLists {
            inputs: entries(&list.inputs),
            outputs: entries(&list.outputs),
        }
    }
}

/// The OS's devices now.
pub fn list_devices() -> Result<DeviceLists, String> {
    audio_capture_core::list_devices().map(|list| DeviceLists::from(&list))
}

/// Follows the OS's device lists with no `VoiceAudio` open: `on_change` gets them once at the
/// start and on each change, on the watch's own thread, until the watch is stopped or dropped.
pub fn watch_devices(
    mut on_change: impl FnMut(DeviceLists) + Send + 'static,
) -> Result<DeviceWatch, String> {
    audio_capture_core::watch_devices(move |list| on_change(DeviceLists::from(&list)))
}

/// Whether the device a side uses is open or lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Open,
    Lost,
}

/// The loopback reference following the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopbackNote {
    /// Recording `device_id` now (it moved from `previous`).
    Reopened {
        device_id: String,
        previous: Option<String>,
    },
    /// Would not open on `device_id`: no loopback until the output moves or reopens.
    ReopenFailed {
        device_id: String,
        previous: Option<String>,
        error: String,
    },
    /// Stopped: the output has no device it can record, or the loopback is no longer wanted.
    Closed { previous: Option<String> },
}

/// One second's figures of a device stream.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamFigures {
    pub way: Way,
    pub info: StreamInfo,
    /// The input only: what became of its blocks on the way to the chain, and on the way from
    /// the chain to the encoder attached (if any).
    pub raw: Option<RawCounts>,
    pub encoder: Option<PcmCounts>,
    /// Times the stream was opened again since the start (lost, a device chosen, a profile
    /// change, back to the chosen device).
    pub reopens: u64,
}

// ─── Lending a ring end to a real-time callback ─────────────────

/// Something a real-time callback holds while its stream runs, handed back to `home` when the
/// callback is dropped (its stream stopped, or failed to open), so the next stream can take it.
/// The callback itself never takes the lock.
pub(crate) struct Lent<T> {
    item: Option<T>,
    home: Arc<Mutex<Option<T>>>,
}

impl<T> Lent<T> {
    /// Takes the item from `home`; `what` names it in the error when an earlier stream still has
    /// it.
    pub(crate) fn take(home: &Arc<Mutex<Option<T>>>, what: &str) -> Result<Lent<T>, String> {
        let item = lock(home)
            .take()
            .ok_or_else(|| format!("{what} is still held by an earlier stream"))?;
        Ok(Lent {
            item: Some(item),
            home: home.clone(),
        })
    }
}

impl<T> Drop for Lent<T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            *lock(&self.home) = Some(item);
        }
    }
}

pub(crate) fn home<T>(item: T) -> Arc<Mutex<Option<T>>> {
    Arc::new(Mutex::new(Some(item)))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tap of the sounds that are not a call's: here while no output runs, one that is opening
/// included, and with the output's callback while one does.
struct Program {
    control: ProgramControl,
    here: Option<ProgramTap>,
    /// Shared signal retained while a tap is installed (including after handover to the audio
    /// callback) so live stream latency changes keep reaching `ProgramSources::output_delay()`.
    signal: Option<ProgramSignal>,
    /// Taps handed to the callback and not yet back.
    out: usize,
}

impl Program {
    /// How long a callback has to give a tap back: an output that runs pulls far sooner.
    const GIVEN_BACK_WITHIN: Duration = Duration::from_millis(200);

    fn new(control: ProgramControl) -> Program {
        Program {
            control,
            here: None,
            signal: None,
            out: 0,
        }
    }

    fn set_output_delay(&self, delay: Duration) {
        if let Some(signal) = &self.signal {
            signal.set_output_delay(delay);
        }
    }

    /// Hands the tap to the callback of an output that runs. While the one before still waits for
    /// a pull it stays here, for the next look.
    fn hand_over(&mut self) {
        if let Some(tap) = self.here.take() {
            match self.control.tx.push(tap) {
                Ok(()) => self.out += 1,
                Err(rtrb::PushError::Full(tap)) => self.here = Some(tap),
            }
        }
    }

    /// Takes in what the callback gave back, off the audio thread: a tap that another took the
    /// place of is freed here, the last one is kept.
    fn collect(&mut self) {
        while let Ok(tap) = self.control.rx.pop() {
            self.out -= 1;
            if self.out == 0 && self.here.is_none() {
                self.here = Some(tap);
            }
        }
    }

    /// Takes the tap out of the mixer that a stopped stream has let go of.
    fn come_home(&mut self, side: &mut AudioSide) {
        self.collect();
        let left = side.take_program();
        if self.here.is_none() {
            self.here = left;
        }
        self.out = 0;
    }

    /// Takes the tap back from the callback of an output that runs. `None` when it does not pull:
    /// the tap then stays with it.
    fn take_back(&mut self) -> Option<ProgramTap> {
        self.collect();
        let until = Instant::now() + Self::GIVEN_BACK_WITHIN;
        while self.out > 0 && Instant::now() < until {
            // Again each time: a pull may have seen this before it saw the tap.
            self.control.take_requested.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(1));
            self.collect();
        }
        // Left standing, it would take away the tap that is handed over next.
        self.control.take_requested.store(false, Ordering::Release);
        let tap = self.here.take();
        if let Some(tap) = &tap {
            tap.set_output_delay(Duration::ZERO);
            self.signal = None;
        }
        tap
    }
}

// ─── Notes to the devices' thread ────────────────────────────────

/// What wakes the devices' thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Note {
    /// Something happened to a device stream opened in that generation of its side.
    Stream(Way, u64, StreamEvent),
    /// The OS's device list changed (and once at the start): the list now.
    Devices(DeviceList),
    /// An open on a thread of its own is done: its stream or its error waits.
    OpenDone,
    /// A method changed something the thread acts on.
    Wake,
    Stop,
}

/// A stream's event callback: the note, with the side's `generation` the stream was opened in,
/// and a bump of the device changes for each open on a device after the stream's first
/// (`first_counts`: the stream's first counts too, as for a reopen).
pub(crate) fn on_stream_event(
    way: Way,
    notes: Sender<Note>,
    changes: DeviceChanges,
    first_counts: bool,
    generation: u64,
) -> impl FnMut(StreamEvent) + Send + 'static {
    let mut skip = !first_counts;
    move |event| {
        if matches!(
            event,
            StreamEvent::Opened { .. } | StreamEvent::DefaultChanged { .. }
        ) {
            if std::mem::take(&mut skip) {
                // The stream's first open, at the start.
            } else {
                changes.bump();
            }
        }
        let _ = notes.send(Note::Stream(way, generation, event));
    }
}

/// An open done on a thread of its own: the stream and the device it opened on (the default when
/// it stood in for the device asked), or why it did not open.
pub(crate) enum Opened {
    /// With the side's generation when the open began: one begun before the side was moved to
    /// another device is stale.
    Input(u64, Result<(InStream, Device), String>),
    Output(u64, Result<(OutStream, Device), String>),
    Reference(Result<InStream, String>),
    /// The OS's device list's watch, started.
    Watch(Result<DeviceWatch, String>),
}

/// Where opens send what came of them, and the note that wakes the devices' thread for it.
#[derive(Clone)]
pub(crate) struct Opener {
    done: Sender<Opened>,
    notes: Sender<Note>,
}

impl Opener {
    /// Runs `open` on a thread of its own; what it opened comes back through `done`, with a note.
    /// An error when the thread could not be started.
    pub(crate) fn spawn(
        &self,
        way: Way,
        open: impl FnOnce() -> Opened + Send + 'static,
    ) -> Result<(), String> {
        let (done, notes) = (self.done.clone(), self.notes.clone());
        std::thread::Builder::new()
            .name(format!("pylon-voice-audio open {}", way.as_str()))
            .spawn(move || {
                // A stream opened after the devices were let go of is dropped here, which stops
                // it.
                if done.send(open()).is_ok() {
                    let _ = notes.send(Note::OpenDone);
                }
            })
            .map(drop)
            .map_err(|error| format!("no thread to open the device on: {error}"))
    }
}

// ─── The loopback reference ──────────────────────────────────────

/// What the loopback does about the output's device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopbackStep {
    Keep,
    /// Record this device: the output runs on it, and the loopback records another or none.
    Open(String),
    /// Stop recording: the output has no device, or the one it moved to would not open.
    Close,
}

/// `output`: the device the output runs on, if it runs. `loopback`: the device the loopback
/// records, if it runs. `failed_on`: the device it last failed to open on.
pub fn loopback_step(
    output: Option<&str>,
    loopback: Option<&str>,
    failed_on: Option<&str>,
) -> LoopbackStep {
    match output {
        Some(output) if loopback == Some(output) => LoopbackStep::Keep,
        // Once a device refused, it is not tried again every second; another device is.
        Some(output) if failed_on == Some(output) => match loopback {
            Some(_) => LoopbackStep::Close,
            None => LoopbackStep::Keep,
        },
        Some(output) => LoopbackStep::Open(output.to_owned()),
        None if loopback.is_some() => LoopbackStep::Close,
        None => LoopbackStep::Keep,
    }
}

/// The echo reference's loopback, following the output's device while it is wanted.
struct Loopback {
    stream: Option<InStream>,
    /// The device it records, while it runs.
    device: Option<String>,
    /// The device it last failed to open on: not tried again until the output moves or reopens.
    failed_on: Option<String>,
    /// An open under way: on which device, and the device it recorded before.
    opening: Option<(String, Option<String>)>,
    ring: Arc<Mutex<Option<Producer<ReferenceBlock>>>>,
    drops: ReferenceDrops,
}

impl Loopback {
    /// The device it records, while its stream runs.
    fn running_on(&self) -> Option<&str> {
        self.stream
            .as_ref()
            .filter(|stream| !stream.info().ended)
            .and(self.device.as_deref())
    }

    fn stop(&mut self) {
        if let Some(mut stream) = self.stream.take() {
            // Joins its thread: the producer is back in `ring` once this returns.
            stream.stop();
        }
        self.device = None;
    }
}

// ─── The streams ─────────────────────────────────────────────────

/// An input stream on one of the OS's devices or on a made-up one.
pub(crate) enum InStream {
    Os(InputStream),
    Test(TestStream),
}

impl InStream {
    fn info(&self) -> StreamInfo {
        match self {
            InStream::Os(stream) => stream.info(),
            InStream::Test(stream) => stream.info(),
        }
    }

    fn stop(&mut self) {
        match self {
            InStream::Os(stream) => stream.stop(),
            InStream::Test(stream) => stream.stop(),
        }
    }
}

/// An output stream on one of the OS's devices or on a made-up one.
pub(crate) enum OutStream {
    Os(OutputStream),
    Test(TestStream),
}

impl OutStream {
    fn info(&self) -> StreamInfo {
        match self {
            OutStream::Os(stream) => stream.info(),
            OutStream::Test(stream) => stream.info(),
        }
    }

    fn stop(&mut self) {
        match self {
            OutStream::Os(stream) => stream.stop(),
            OutStream::Test(stream) => stream.stop(),
        }
    }
}

/// The microphone's capture.
struct Capture {
    stream: Option<InStream>,
    producer: Arc<Mutex<Option<RawProducer>>>,
    counts: crate::chain::RawQueueCounts,
    /// The device the user chose, and the one opened (the default while it stands in).
    chosen: Device,
    revival: Revival,
    channels: u16,
    last: Arc<Mutex<Option<StreamEvent>>>,
    side: SideState,
}

/// The playback's output.
struct Speaker {
    stream: Option<OutStream>,
    chosen: Device,
    revival: Revival,
    last: Arc<Mutex<Option<StreamEvent>>>,
    side: SideState,
}

/// What was told of a side's device.
#[derive(Default)]
struct SideState {
    /// The device id open, as last told.
    in_use: Option<String>,
    /// "Lost" was told since it was last open.
    told_lost: bool,
    reopens: u64,
    /// The list's change count when the chosen device last failed while it stood in: not tried
    /// again until the list changes.
    refused_at: Option<u64>,
    /// Bumped each time the side is moved to another device: an open begun before belongs to the
    /// device before.
    generation: u64,
    /// An open of this side is under way on its thread (for this device or the one before): no
    /// other begins until it is back, as it holds the side's ring end meanwhile.
    in_flight: bool,
    /// The side's first open, at the start, is under way.
    first: bool,
}

/// Why a stream ended, from its last event.
fn end_reason(last: &Mutex<Option<StreamEvent>>) -> String {
    match &*lock(last) {
        Some(StreamEvent::DeviceLost { device_id }) => format!("device {device_id} lost"),
        Some(StreamEvent::Failed(message)) => format!("failed: {message}"),
        _ => "ended".into(),
    }
}

/// The OS's device list as the watch last told it, and how many times it changed.
#[derive(Default)]
struct Listed {
    list: Option<DeviceList>,
    changes: u64,
}

/// The microphone, as `VoiceAudio::open` takes it.
#[derive(Debug, Clone)]
pub struct MicConfig {
    pub device: Device,
    /// The chain's settings; the profile decides the channels captured (Hi-Fi: two).
    pub settings: Settings,
    /// Where the echo canceller's reference comes from; changed later with
    /// `set_echo_reference`.
    pub reference: EchoReference,
    /// Nothing is handed to the encoder while muted.
    pub muted: bool,
}

/// What `VoiceAudio::open` opens.
#[derive(Debug, Clone)]
pub struct AudioConfig {
    /// The microphone and its chain, if any.
    pub input: Option<MicConfig>,
    /// The output device; opened at once when `open_output`, else at `open_output` or the
    /// first monitor.
    pub output: Device,
    pub open_output: bool,
    pub playout: PlayoutConfig,
    /// The output volume, 0 to 2.
    pub volume: f32,
    /// Gains by sender for `Feeder::add`.
    pub gains: HashMap<u64, f32>,
    /// A device chosen by id that cannot be had is stood in for by the default until it is
    /// listed again. Without it, such a stream waits for its device.
    pub fallback_to_default: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig {
            input: None,
            output: Device::Default,
            open_output: false,
            playout: PlayoutConfig::default(),
            volume: 1.0,
            gains: HashMap::new(),
            fallback_to_default: true,
        }
    }
}

fn channels_of(settings: &Settings) -> u16 {
    match settings.profile {
        Profile::Speech => 1,
        Profile::HiFi => 2,
    }
}

/// Everything the devices' thread and the methods share.
struct Inner {
    capture: Option<Capture>,
    speaker: Option<Speaker>,
    /// The output device noted while no output is open.
    output_device: Device,
    /// What of the output's side outlives a close: its generation, so nothing an earlier stream
    /// says or brings is taken for the next one's, whether an open is still under way, and the
    /// reopens.
    closed_side: SideState,
    /// The playback's real-time side, at home while no output holds it.
    side: Arc<Mutex<Option<AudioSide>>>,
    output_state: OutputState,
    monitor: MonitorSwitch,
    cues: Arc<Mutex<CueSender>>,
    program: Program,
    loopback: Option<Loopback>,
    chain: Option<ChainHandle>,
    settings: Settings,
    reference: EchoReference,
    /// The reference the chain takes now: the loopback only once it runs.
    active_reference: EchoReference,
    encoder_counts: Option<PcmQueueCounts>,
    changes: DeviceChanges,
    watch: Option<DeviceWatch>,
    /// The watch is starting on a thread of its own.
    watch_starting: bool,
    listed: Arc<Mutex<Listed>>,
    listed_seen: u64,
    next_report: Instant,
    opener: Opener,
    /// Where opens come back; let go of by `stop`, so an open that ends after it finds nobody to
    /// take its stream and stops it on its own thread.
    opened: Option<Receiver<Opened>>,
    notes: Sender<Note>,
    events: Sender<AudioEvent>,
    fallback: bool,
    devices: Devices,
}

/// The audio of a voice call, or of the microphone alone: the devices, the chain, the speaker.
/// Dropping it stops everything (the playback fading out first).
pub struct VoiceAudio {
    inner: Arc<Mutex<Inner>>,
    notes: Sender<Note>,
    worker: Option<JoinHandle<()>>,
    /// Not under the lock of `inner`, which is held while a device stops: a cue never waits for
    /// one.
    cues: Arc<Mutex<CueSender>>,
}

/// Opens the microphone on `device` with `channels`, its blocks into the raw producer lent from
/// `producer`.
fn open_capture(
    devices: Devices,
    device: &Device,
    channels: u16,
    producer: &Arc<Mutex<Option<RawProducer>>>,
    last: &Arc<Mutex<Option<StreamEvent>>>,
    mut on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<InStream, String> {
    let mut lent = Lent::take(producer, "the microphone's ring")?;
    let config = InputConfig {
        device: device.clone(),
        channels,
        period_frames: CAPTURE_PERIOD_FRAMES,
    };
    let last = last.clone();
    // The capture's real-time thread: the ring's push never blocks, allocates or locks, and
    // counts what it drops.
    let on_block = move |block: &InputBlock<'_>| {
        if let Some(producer) = lent.item.as_mut() {
            producer.push(
                block.samples,
                block.channels,
                block.capture_time,
                block.discontinuity,
            );
        }
    };
    let on_event = move |event: StreamEvent| {
        *lock(&last) = Some(event.clone());
        on_event(event);
    };
    let input = match devices {
        Devices::Os => open_input(config, on_block, on_event).map(InStream::Os),
        Devices::Test => test_devices::open_input(config, on_block, on_event).map(InStream::Test),
    }
    .map_err(|error| format!("the microphone {device} did not open: {error}"))?;
    let info = input.info();
    info!(%device, channels, id = ?info.device_id, period = ?info.os_period_frames, latency = ?info.latency, realtime = ?info.realtime, "microphone capture open");
    Ok(input)
}

/// An input on the output device `device`: what it plays, as the echo canceller's reference,
/// each block stamped with when it was played. It takes the ring's producer from `ring` and
/// gives it back there once the stream is stopped or fails to open.
fn open_loopback(
    devices: Devices,
    device: &str,
    ring: &Arc<Mutex<Option<Producer<ReferenceBlock>>>>,
    drops: ReferenceDrops,
    on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<InStream, String> {
    let mut lent = Lent::take(ring, "the echo reference's ring")?;
    let config = InputConfig {
        device: Device::Id(device.to_owned()),
        channels: 1,
        period_frames: CAPTURE_PERIOD_FRAMES,
    };
    // The loopback's real-time thread: a copy into the preallocated ring, nothing else.
    let on_block = move |block: &InputBlock<'_>| {
        let Ok(samples) = <[f32; BLOCK]>::try_from(block.samples) else {
            return;
        };
        let Some(ring) = lent.item.as_mut() else {
            return;
        };
        if ring
            .push(ReferenceBlock {
                samples,
                play_time: block.capture_time,
            })
            .is_err()
        {
            drops.count();
        }
    };
    let input = match devices {
        Devices::Os => open_input(config, on_block, on_event).map(InStream::Os),
        Devices::Test => test_devices::open_input(config, on_block, on_event).map(InStream::Test),
    }
    .map_err(|error| format!("the echo reference loopback on {device:?} did not open: {error}"))?;
    let info = input.info();
    info!(device, id = ?info.device_id, period = ?info.os_period_frames, latency = ?info.latency, realtime = ?info.realtime, "echo reference loopback open");
    Ok(input)
}

/// Opens the output on `device`, pulling from the mixer lent from `side`.
fn open_speaker(
    devices: Devices,
    device: &Device,
    side: &Arc<Mutex<Option<AudioSide>>>,
    last: &Arc<Mutex<Option<StreamEvent>>>,
    mut on_event: impl FnMut(StreamEvent) + Send + 'static,
) -> Result<OutStream, String> {
    let mut lent = Lent::take(side, "the playback's mixer")?;
    let config = OutputConfig {
        device: device.clone(),
        requested_os_period_frames: OUTPUT_PERIOD_FRAMES,
    };
    let last = last.clone();
    // The output's real-time thread: the mixer and its rings, nothing that locks, allocates,
    // logs or calls the OS (the clock is read from user space).
    let pull = move |block: &mut OutputBlock<'_>| {
        if let Some(side) = lent.item.as_mut() {
            let now = Instant::now();
            side.pull(block.samples, block.play_time, now);
        }
    };
    // Whether the playback feeds its mixer follows these events on the devices' thread, for
    // the stream of the side's generation only.
    let on_event = move |event: StreamEvent| {
        *lock(&last) = Some(event.clone());
        on_event(event);
    };
    let output = match devices {
        Devices::Os => open_output(config, pull, on_event).map(OutStream::Os),
        Devices::Test => test_devices::open_output(config, pull, on_event).map(OutStream::Test),
    }
    .map_err(|error| format!("the speaker {device} did not open: {error}"))?;
    let info = output.info();
    info!(%device, id = ?info.device_id, period = ?info.os_period_frames, latency = ?info.latency, realtime = ?info.realtime, "playback open");
    Ok(output)
}

/// Opens with `open` on `chosen`, and on the default when that fails and a stand-in is allowed:
/// the stream and the device it opened on, or the device to try again and why it failed.
fn open_first<S>(
    chosen: &Device,
    fallback: bool,
    mut open: impl FnMut(&Device) -> Result<S, String>,
) -> (Result<S, String>, Device) {
    match open(chosen) {
        Ok(stream) => (Ok(stream), chosen.clone()),
        Err(error) if fallback && matches!(chosen, Device::Id(_)) => {
            warn!(%chosen, "{error}: the default stands in for it");
            match open(&Device::Default) {
                Ok(stream) => (Ok(stream), Device::Default),
                Err(default_error) => (Err(format!("{error}; {default_error}")), chosen.clone()),
            }
        }
        Err(error) => (Err(error), chosen.clone()),
    }
}

impl VoiceAudio {
    /// Opens the microphone with its chain (`config.input`) and, with `config.open_output`, the
    /// output; starts the devices' thread. A device that cannot be opened is not an error: it is
    /// told as lost and tried again. Returns once each device's first open is done: the audio,
    /// the playback's network end (to feed the receiving session's packets into, and to collect
    /// its reports from), and the events.
    pub fn open(config: AudioConfig) -> Result<(VoiceAudio, Feeder, Receiver<AudioEvent>), String> {
        Self::open_with(config, Devices::Os)
    }

    /// As `open`, on `devices`: the OS's, or the made-up ones of `test_devices`, which open
    /// nothing of the OS's, its device list included.
    pub fn open_with(
        config: AudioConfig,
        devices: Devices,
    ) -> Result<(VoiceAudio, Feeder, Receiver<AudioEvent>), String> {
        let opened = Self::open_in_background(config, devices)?;
        while opened.0.first_opens() {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(opened)
    }

    /// As `open_with`, without waiting for a device: each opens on a thread of its own (the OS
    /// may take up to 10 s, and the default is tried at once when a chosen device will not open),
    /// and is told as it opens (`AudioEvent::Device`); `opening` says whether one is still under
    /// way. The device list's watch starts on a thread of its own too.
    pub fn open_in_background(
        config: AudioConfig,
        devices: Devices,
    ) -> Result<(VoiceAudio, Feeder, Receiver<AudioEvent>), String> {
        let (events, events_rx) = channel();
        let (notes, notes_rx) = channel();
        let (done, opened) = channel();
        let opener = Opener {
            done,
            notes: notes.clone(),
        };
        let changes = DeviceChanges::default();
        let (feeder, mut side) = playback(config.playout, config.volume, config.gains.clone());
        let output_state = side.output_state();
        let monitor = side.monitor_switch();
        let cues = side.take_cue_sender().ok_or("the cues are taken")?;
        let cues = Arc::new(Mutex::new(cues));
        let program = side
            .take_program_control()
            .ok_or("the program control is taken")?;

        let mut chain = None;
        let mut loopback = None;
        let mut capture = None;
        let settings = config
            .input
            .as_ref()
            .map_or_else(Settings::default, |mic| mic.settings);
        let reference = config
            .input
            .as_ref()
            .map_or(EchoReference::Own, |mic| mic.reference);
        if let Some(mic) = &config.input {
            let drops = ReferenceDrops::default();
            let (own_in, own_out) = reference_ring();
            side.set_reference_tap(ReferenceTap::new(own_in, drops.clone()));
            let (loop_in, loop_out) = reference_ring();
            loopback = Some(Loopback {
                stream: None,
                device: None,
                failed_on: None,
                opening: None,
                ring: home(loop_in),
                drops: drops.clone(),
            });
            let (handle, producer) = ChainWorker::spawn(ChainSetup {
                settings: mic.settings,
                own_reference: Some(own_out),
                loopback_reference: Some(loop_out),
                // Until the loopback runs, what this end plays.
                reference: EchoReference::Own,
                reference_drops: drops,
                changes: changes.clone(),
                monitor: side.take_monitor_input(),
                muted: mic.muted,
                events: events.clone(),
            })?;
            capture = Some(Capture {
                stream: None,
                producer: home(producer),
                counts: handle.raw_counts.clone(),
                chosen: mic.device.clone(),
                revival: Revival::new(mic.device.clone(), Way::Input),
                channels: channels_of(&mic.settings),
                last: Arc::new(Mutex::new(None)),
                side: SideState::default(),
            });
            chain = Some(handle);
        }
        let speaker = config.open_output.then(|| Speaker {
            stream: None,
            chosen: config.output.clone(),
            revival: Revival::new(config.output.clone(), Way::Output),
            last: Arc::new(Mutex::new(None)),
            side: SideState::default(),
        });

        let inner = Arc::new(Mutex::new(Inner {
            capture,
            speaker,
            output_device: config.output,
            closed_side: SideState::default(),
            side: home(side),
            output_state,
            monitor,
            cues: cues.clone(),
            program: Program::new(program),
            loopback,
            chain,
            settings,
            reference,
            active_reference: EchoReference::Own,
            encoder_counts: None,
            changes,
            watch: None,
            watch_starting: false,
            listed: Arc::new(Mutex::new(Listed::default())),
            listed_seen: 0,
            next_report: Instant::now() + REPORT_INTERVAL,
            opener,
            opened: Some(opened),
            notes: notes.clone(),
            events,
            fallback: config.fallback_to_default,
            devices,
        }));
        {
            let mut inner = lock(&inner);
            let now = Instant::now();
            inner.open_first(Way::Input, now);
            inner.open_first(Way::Output, now);
            if inner.capture.is_some() || inner.speaker.is_some() {
                inner.start_watch();
            }
        }
        let worker = {
            let inner = inner.clone();
            std::thread::Builder::new()
                .name("pylon-voice-audio devices".into())
                .spawn(move || run(&inner, &notes_rx))
                .map_err(|error| format!("no thread for the devices: {error}"))?
        };
        Ok((
            VoiceAudio {
                inner,
                notes,
                worker: Some(worker),
                cues,
            },
            feeder,
            events_rx,
        ))
    }

    /// Whether an open of the input or the output is under way, or the device list's watch is
    /// starting.
    pub fn opening(&self) -> bool {
        let inner = self.inner();
        let sides = [
            inner.capture.as_ref().map(|c| &c.side),
            inner.speaker.as_ref().map(|s| &s.side),
        ];
        inner.watch_starting || sides.into_iter().flatten().any(|side| side.in_flight)
    }

    /// Whether a side's first open, or the device list's watch, is still under way.
    fn first_opens(&self) -> bool {
        let inner = self.inner();
        let sides = [
            inner.capture.as_ref().map(|c| &c.side),
            inner.speaker.as_ref().map(|s| &s.side),
        ];
        inner.watch_starting || sides.into_iter().flatten().any(|side| side.first)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    fn wake(&self) {
        let _ = self.notes.send(Note::Wake);
    }

    /// The chain's settings from its next block, without a gap. A change of profile that
    /// captures another number of channels also reopens the input with them (a gap of one
    /// reopen).
    pub fn set_settings(&self, settings: Settings) {
        let mut inner = self.inner();
        inner.settings = settings;
        if let Some(chain) = &inner.chain {
            chain.send(ChainCommand::Settings(settings));
        }
        let channels = channels_of(&settings);
        let reopen = match &mut inner.capture {
            Some(capture) if capture.channels != channels => {
                capture.channels = channels;
                true
            }
            _ => false,
        };
        if reopen {
            inner.restart(
                Way::Input,
                Instant::now(),
                "the profile captures another number of channels",
            );
        }
        drop(inner);
        self.wake();
    }

    pub fn settings(&self) -> Settings {
        self.inner().settings
    }

    /// The echo canceller's reference: `Own` from the next block; `Loopback` once the loopback
    /// of the output device runs (the reference before stays until then).
    pub fn set_echo_reference(&self, reference: EchoReference) {
        let mut inner = self.inner();
        inner.reference = reference;
        inner.follow_output();
        drop(inner);
        self.wake();
    }

    /// Muted, the chain runs and reports and nothing is handed to the encoder; unmuted, the next
    /// block is.
    pub fn set_muted(&self, muted: bool) {
        if let Some(chain) = &self.inner().chain {
            chain.switches.muted.store(muted, Ordering::Release);
        }
    }

    /// Selects whether the microphone transmits via voice activity or Push-to-Talk.
    pub fn set_input_mode(&self, mode: InputMode) {
        if let Some(chain) = &self.inner().chain {
            chain.switches.set_input_mode(mode);
        }
    }

    /// Sets whether the Push-to-Talk key is currently held (`InputMode::PushToTalk`).
    pub fn set_ptt_active(&self, active: bool) {
        if let Some(chain) = &self.inner().chain {
            chain.switches.ptt_active.store(active, Ordering::Release);
        }
    }

    /// The monitor (Test Mic): the processed microphone into the mixer as a local stream, and
    /// nothing handed to the encoder while it is on. On opens the output if it is not open.
    pub fn set_monitor(&self, on: bool) {
        let mut inner = self.inner();
        if let Some(chain) = &inner.chain {
            chain.switches.monitor.store(on, Ordering::Release);
        }
        // Off, the speaker's callback fades out what the monitor still holds.
        inner.monitor.set(on);
        if on {
            inner.ensure_output(Instant::now(), "opened for the monitor");
        }
        drop(inner);
        self.wake();
    }

    /// Hands each block the chain sends to `sink` from the next block on, in place of any sink
    /// before (in a call: the microphone session's PCM queue). The first block it gets is marked
    /// as after a break.
    pub fn attach_encoder(&self, sink: Box<dyn BlockSink>) {
        if let Some(chain) = &self.inner().chain {
            chain.send(ChainCommand::Encoder(Some(sink)));
        }
    }

    /// The chain hands nothing more to an encoder.
    pub fn detach_encoder(&self) {
        let mut inner = self.inner();
        inner.encoder_counts = None;
        if let Some(chain) = &inner.chain {
            chain.send(ChainCommand::Encoder(None));
        }
    }

    /// A PCM source of `channels` (1 or 2: the microphone session's encoder's, 1 for
    /// `MicOpus::SPEECH`, 2 for `HIFI`) for a microphone session to encode (`MicSession::start`),
    /// fed by the chain from the next block on, in place of any encoder before. Blocks captured
    /// with the other number of channels (before a profile change's reopen) are folded or doubled
    /// on the way.
    pub fn encoder_source(&self, channels: u16) -> Result<PcmAudioSource, String> {
        let mut inner = self.inner();
        if inner.chain.is_none() {
            return Err("no microphone".into());
        }
        let (producer, source) = pcm_queue(channels, ENCODER_SLOTS)?;
        inner.encoder_counts = Some(source.counts());
        let Some(chain) = &inner.chain else {
            return Err("no microphone".into());
        };
        chain.send(ChainCommand::Encoder(Some(Box::new(producer))));
        Ok(source)
    }

    /// The speaking state the chain decides ("sound"), read at any time.
    pub fn speaking(&self) -> Option<Speaking> {
        self.inner()
            .chain
            .as_ref()
            .map(|chain| chain.speaking.clone())
    }

    /// Moves the microphone to `device` (the default stands in while it is not there): a gap of
    /// one reopen. Naming the device already in use reopens nothing and tells it at once.
    pub fn set_input_device(&self, device: Device) {
        self.inner().set_device(Way::Input, device, Instant::now());
        self.wake();
    }

    /// Moves the output to `device`, as `set_input_device`; with no output open it is noted and
    /// used when the output opens.
    pub fn set_output_device(&self, device: Device) {
        self.inner().set_device(Way::Output, device, Instant::now());
        self.wake();
    }

    /// Opens the output, if it is not open, on the device noted.
    pub fn open_output(&self) {
        self.inner()
            .ensure_output(Instant::now(), "opened when asked for");
        self.wake();
    }

    /// Closes the output, which fades out first, and gives up the cues still waiting or playing;
    /// the device stays noted, and `open_output` opens it again. The sound of others is discarded
    /// and a monitor that is on plays nothing meanwhile. Nothing is told: a device the host lets go
    /// of is not lost. Returns once the stream has stopped.
    pub fn close_output(&self) {
        self.inner().close_output();
        self.wake();
    }

    /// Follows the OS's device list with no device open, as an open device makes it be followed:
    /// `AudioEvent::DeviceList` once at the start and on each change.
    pub fn follow_devices(&self) {
        self.inner().start_watch();
        self.wake();
    }

    /// Plays `clip` at `gain` (0 to 1) from the output's next pull on, mixed into what else plays,
    /// after the output volume and outside deafen. The same clip (the same `Arc`) played again while
    /// it plays starts again; at most `cue::MAX_CUES` play at once, and one more takes the place of
    /// the one that has played longest. It opens no output: with none running the clip waits, and is
    /// not played once it is 2 s late.
    /// False when so many wait already that this one was not taken, or the clip is empty.
    pub fn play_cue(&self, clip: CueClip, gain: f32) -> bool {
        lock(&self.cues).play(clip, gain, Instant::now())
    }

    /// Installs the tap of the sounds that are not a call's (`ProgramTap`) on this output: its
    /// sources, those added later too, play here until it is taken back, whenever an output runs.
    /// Never waits for a device to open.
    pub fn set_program(&self, tap: ProgramTap) {
        let mut inner = self.inner();
        inner.program.set_output_delay(Duration::ZERO);
        inner.program.signal = Some(tap.signal());
        inner.program.here = Some(tap);
        inner.play_program();
    }

    /// Reclaims the installed `ProgramTap`: at once when no output runs, one that the OS is still
    /// opening included, and after `stop()`; from an output that runs with its next pull. `None`
    /// when none is installed, or when the output running does not pull: it then stays installed.
    pub fn take_program(&self) -> Option<ProgramTap> {
        self.inner().program.take_back()
    }

    /// Whether an output stream is open now.
    pub fn output_open(&self) -> bool {
        self.inner()
            .speaker
            .as_ref()
            .is_some_and(|speaker| speaker.stream.is_some())
    }

    /// The input device open now, as the lists name it (the name when a list knows it).
    pub fn input_device(&self) -> Option<DeviceEntry> {
        let inner = self.inner();
        let info = inner.capture.as_ref()?.stream.as_ref()?.info();
        inner.entry(Way::Input, info.device_id?)
    }

    /// The output device open now.
    pub fn output_device(&self) -> Option<DeviceEntry> {
        let inner = self.inner();
        let info = inner.speaker.as_ref()?.stream.as_ref()?.info();
        inner.entry(Way::Output, info.device_id?)
    }

    /// The output stream's figures, if one is open: its `xruns` are the OS's.
    pub fn output_info(&self) -> Option<StreamInfo> {
        let inner = self.inner();
        Some(inner.speaker.as_ref()?.stream.as_ref()?.info())
    }

    /// Stops the capture, the chain, the loopback, then the playback, which fades out first;
    /// then the device list's watch and the devices' thread.
    pub fn stop(&mut self) {
        let _ = self.notes.send(Note::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.inner().stop();
    }
}

impl Drop for VoiceAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The devices' thread: each note acted on as it comes, the streams looked after when one is
/// due, the figures once a second.
fn run(inner: &Mutex<Inner>, notes: &Receiver<Note>) {
    loop {
        let wait = {
            let inner = lock(inner);
            let now = Instant::now();
            inner.deadline(now).saturating_duration_since(now)
        };
        match notes.recv_timeout(wait) {
            Ok(Note::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(note) => lock(inner).on_note(note, Instant::now()),
            Err(RecvTimeoutError::Timeout) => lock(inner).report(Instant::now()),
        }
    }
}

impl Inner {
    /// Follows the OS's device list into `listed`, each change also a note, from a watch started
    /// on a thread of its own (the OS may take up to 5 s). Without one (the OS would not watch),
    /// streams that are down are tried on their backoff alone.
    fn start_watch(&mut self) {
        if self.watch.is_some() || self.watch_starting {
            return;
        }
        if self.devices == Devices::Test {
            // The made-up devices never change: their list, once.
            let list = test_devices::test_device_list();
            let mut listed = lock(&self.listed);
            if listed.list.is_none() {
                listed.list = Some(list.clone());
                listed.changes += 1;
                let _ = self.notes.send(Note::Devices(list));
            }
            return;
        }
        let (listed, notes) = (self.listed.clone(), self.notes.clone());
        let watch = move || {
            Opened::Watch(audio_capture_core::watch_devices(move |list| {
                {
                    let mut listed = lock(&listed);
                    listed.list = Some(list.clone());
                    listed.changes += 1;
                }
                let _ = notes.send(Note::Devices(list));
            }))
        };
        match self.opener.spawn(Way::Devices, watch) {
            Ok(()) => self.watch_starting = true,
            Err(error) => warn!(
                "the device list cannot be followed ({error}): a lost device is tried again on a timer alone"
            ),
        }
    }

    /// The side's first open, on a thread of its own: on its chosen device, and on the default
    /// at once when that fails and a stand-in is allowed.
    fn open_first(&mut self, way: Way, now: Instant) {
        let (devices, fallback) = (self.devices, self.fallback);
        let (notes, changes) = (self.notes.clone(), self.changes.clone());
        let spawned = match way {
            Way::Input => {
                let Some(capture) = &self.capture else { return };
                let (chosen, channels, generation) = (
                    capture.chosen.clone(),
                    capture.channels,
                    capture.side.generation,
                );
                let (producer, last) = (capture.producer.clone(), capture.last.clone());
                self.opener.spawn(way, move || {
                    let (result, device) = open_first(&chosen, fallback, |device| {
                        let events =
                            on_stream_event(way, notes.clone(), changes.clone(), false, generation);
                        open_capture(devices, device, channels, &producer, &last, events)
                    });
                    Opened::Input(generation, result.map(|stream| (stream, device)))
                })
            }
            Way::Output => {
                let Some(speaker) = &self.speaker else { return };
                let (chosen, generation) = (speaker.chosen.clone(), speaker.side.generation);
                let (side, last) = (self.side.clone(), speaker.last.clone());
                self.opener.spawn(way, move || {
                    let (result, device) = open_first(&chosen, fallback, |device| {
                        let events =
                            on_stream_event(way, notes.clone(), changes.clone(), false, generation);
                        open_speaker(devices, device, &side, &last, events)
                    });
                    Opened::Output(generation, result.map(|stream| (stream, device)))
                })
            }
            _ => return,
        };
        match spawned {
            Ok(()) => {
                if let Some((_, side)) = self.side_mut(way) {
                    side.in_flight = true;
                    side.first = true;
                }
            }
            Err(error) => self.open_failed(way, now, error),
        }
    }
    fn event(&self, event: AudioEvent) {
        let _ = self.events.send(event);
    }

    fn reopen_note(&self, note: Option<ReopenNote>) {
        if let Some(note) = note {
            self.event(AudioEvent::Reopen(note));
        }
    }

    fn list(&self) -> Option<DeviceList> {
        lock(&self.listed).list.clone()
    }

    /// A device as the lists name it; the id alone when no list has it.
    fn entry(&self, way: Way, id: String) -> Option<DeviceEntry> {
        let listed = lock(&self.listed);
        let found = listed.list.as_ref().and_then(|list| {
            let devices = match way {
                Way::Input => &list.inputs,
                _ => &list.outputs,
            };
            devices.iter().find(|d| d.id == id).cloned()
        });
        Some(match found {
            Some(d) => DeviceEntry {
                id: d.id,
                name: d.name,
                default: d.is_default,
            },
            None => DeviceEntry {
                name: String::new(),
                id,
                default: false,
            },
        })
    }

    fn name_of(&self, way: Way, id: &str) -> Option<String> {
        self.entry(way, id.to_owned())
            .map(|entry| entry.name)
            .filter(|name| !name.is_empty())
    }

    /// When the devices next need looking at: the figures once a second, and a stream that is
    /// down tried again.
    fn deadline(&self, now: Instant) -> Instant {
        let list = self.list();
        // A side whose open is under way is woken by its note.
        [
            self.capture.as_ref().map(|c| (&c.revival, &c.side)),
            self.speaker.as_ref().map(|s| (&s.revival, &s.side)),
        ]
        .into_iter()
        .flatten()
        .filter(|(_, side)| !side.in_flight)
        .map(|(revival, _)| revival)
        .filter_map(|revival| revival.retry_at(list.as_ref(), now))
        .chain([self.next_report])
        .min()
        .unwrap_or(self.next_report)
    }

    fn on_note(&mut self, note: Note, now: Instant) {
        match note {
            Note::Stream(way, generation, event) => self.on_stream(way, generation, event),
            Note::Devices(list) => self.event(AudioEvent::DeviceList(list)),
            Note::OpenDone | Note::Wake | Note::Stop => {}
        }
        // Seen to at once rather than at the next figures, which are told here too when due, so
        // notes coming often never hold them back.
        self.report(now);
    }

    /// A stream's event: told as it is, and as the side's device open or lost. One of a stream
    /// opened before its side moved to another device is about a device no longer in use, and
    /// changes nothing.
    fn on_stream(&mut self, way: Way, generation: u64, event: StreamEvent) {
        let current = match way {
            Way::Input => self.capture.as_ref().map(|c| c.side.generation),
            Way::Output => self.speaker.as_ref().map(|s| s.side.generation),
            _ => Some(generation),
        };
        if current != Some(generation) {
            tracing::debug!(
                way = way.as_str(),
                ?event,
                "an event of a stream no longer in use"
            );
            return;
        }
        if way == Way::Output {
            // The playback feeds its mixer only while the output runs.
            self.output_state.note(&event);
            match &event {
                StreamEvent::Opened { .. } | StreamEvent::DefaultChanged { .. } => {
                    if let Some(stream) = self.speaker.as_ref().and_then(|s| s.stream.as_ref()) {
                        self.program
                            .set_output_delay(stream.info().latency.unwrap_or_default());
                    }
                }
                StreamEvent::DeviceLost { .. } | StreamEvent::NoDevice | StreamEvent::Failed(_) => {
                    self.program.set_output_delay(Duration::ZERO);
                }
            }
        }
        let id = match &event {
            StreamEvent::Opened { device_id }
            | StreamEvent::DefaultChanged { device_id }
            | StreamEvent::DeviceLost { device_id } => Some(device_id.clone()),
            StreamEvent::NoDevice | StreamEvent::Failed(_) => None,
        };
        let name = id.as_deref().and_then(|id| self.name_of(way, id));
        self.event(AudioEvent::Stream {
            way,
            event: event.clone(),
            name,
        });
        let open = matches!(
            event,
            StreamEvent::Opened { .. } | StreamEvent::DefaultChanged { .. }
        );
        let told = match way {
            Way::Input => self.capture.as_mut().map(|c| &mut c.side),
            Way::Output => self.speaker.as_mut().map(|s| &mut s.side),
            _ => None,
        };
        let Some(side) = told else { return };
        let device = if open {
            side.in_use = id;
            side.told_lost = false;
            Some((DeviceState::Open, side.in_use.clone()))
        } else if !side.told_lost {
            side.told_lost = true;
            Some((DeviceState::Lost, side.in_use.take().or(id)))
        } else {
            None
        };
        if let Some((state, id)) = device {
            self.tell_device(way, state, id);
        }
    }

    fn tell_device(&self, way: Way, state: DeviceState, id: Option<String>) {
        if way == Way::Input
            && state == DeviceState::Lost
            && let Some(chain) = &self.chain
        {
            // No block comes to decide on: the speaking decisions go off now.
            chain.send(ChainCommand::InputLost);
        }
        self.tell_device_as(way, state, id, false);
    }

    fn tell_device_as(&self, way: Way, state: DeviceState, id: Option<String>, again: bool) {
        let name = id.as_deref().and_then(|id| self.name_of(way, id));
        self.event(AudioEvent::Device {
            way,
            state,
            id,
            name,
            again,
        });
    }

    /// An attempt to open a side failed: told as lost, once. After the first open, the side is
    /// down from now and tried again.
    fn open_failed(&mut self, way: Way, now: Instant, error: String) {
        let (note, lost) = {
            let Some((revival, side)) = self.side_mut(way) else {
                return;
            };
            let note = if revival.down.is_some() {
                revival.failed(now, error)
            } else {
                warn!(way = way.as_str(), "{error}: tried again");
                revival.ended(now, error)
            };
            let lost = (!std::mem::replace(&mut side.told_lost, true)).then(|| {
                side.in_use.take().or(match &revival.device {
                    Device::Id(id) => Some(id.clone()),
                    _ => None,
                })
            });
            (note, lost)
        };
        self.reopen_note(note);
        if let Some(id) = lost {
            self.tell_device(way, DeviceState::Lost, id);
        }
    }

    fn side_mut(&mut self, way: Way) -> Option<(&mut Revival, &mut SideState)> {
        match way {
            Way::Input => self.capture.as_mut().map(|c| (&mut c.revival, &mut c.side)),
            Way::Output => self.speaker.as_mut().map(|s| (&mut s.revival, &mut s.side)),
            _ => None,
        }
    }

    /// Stops `way`'s stream and opens it again on `device` from the next look, for `reason`.
    fn restart_on(&mut self, way: Way, device: Device, now: Instant, reason: &str) {
        let list = self.list();
        match way {
            Way::Input => {
                let Some(capture) = &mut self.capture else {
                    return;
                };
                if let Some(mut stream) = capture.stream.take() {
                    // Joins its thread: the raw producer is home again.
                    stream.stop();
                }
                capture.revival = Revival::new(device, Way::Input);
                capture.side.generation += 1;
            }
            Way::Output => {
                let Some(speaker) = &mut self.speaker else {
                    return;
                };
                if let Some(mut stream) = speaker.stream.take() {
                    // Joins its thread: the mixer is home again.
                    stream.stop();
                }
                speaker.revival = Revival::new(device, Way::Output);
                speaker.side.generation += 1;
                // A stream stopped tells nothing more: the playback discards what comes until
                // the next one tells it open, and stays so if none does.
                self.output_stopped();
            }
            _ => return,
        }
        let note = self.side_mut(way).and_then(|(revival, _)| {
            if let Some(list) = &list {
                revival.listed(list, now);
            }
            revival.ended(now, reason.into())
        });
        self.reopen_note(note);
    }

    /// Opens `way` again on its chosen device.
    fn restart(&mut self, way: Way, now: Instant, reason: &str) {
        let chosen = match way {
            Way::Input => self.capture.as_ref().map(|c| c.chosen.clone()),
            Way::Output => self.speaker.as_ref().map(|s| s.chosen.clone()),
            _ => None,
        };
        if let Some(chosen) = chosen {
            self.restart_on(way, chosen, now, reason);
        }
        self.maintain(now);
    }

    fn set_device(&mut self, way: Way, device: Device, now: Instant) {
        // Whether the stream open is on the device chosen, not on the default standing in.
        let current = match way {
            Way::Input => self.capture.as_mut().map(|c| {
                (
                    std::mem::replace(&mut c.chosen, device.clone()),
                    c.stream.is_some() && c.revival.device == device,
                    c.side.in_use.clone(),
                )
            }),
            Way::Output => match &mut self.speaker {
                Some(s) => Some((
                    std::mem::replace(&mut s.chosen, device.clone()),
                    s.stream.is_some() && s.revival.device == device,
                    s.side.in_use.clone(),
                )),
                None => {
                    self.output_device = device;
                    return;
                }
            },
            _ => None,
        };
        let Some((before, open, in_use)) = current else {
            return;
        };
        if before == device && open {
            // Nothing reopened: what is in use is told again at once.
            self.tell_device_as(way, DeviceState::Open, in_use, true);
            return;
        }
        // A chosen device refused before, chosen again, is tried again.
        if let Some((_, side)) = self.side_mut(way) {
            side.refused_at = None;
        }
        self.restart(way, now, "another device chosen");
    }

    /// The output opened on the device noted, if it is not open.
    fn ensure_output(&mut self, now: Instant, reason: &str) {
        if self.speaker.is_some() {
            return;
        }
        let mut revival = Revival::new(self.output_device.clone(), Way::Output);
        if let Some(list) = self.list() {
            revival.listed(&list, now);
        }
        revival.ended(now, reason.into());
        self.speaker = Some(Speaker {
            stream: None,
            chosen: self.output_device.clone(),
            revival,
            last: Arc::new(Mutex::new(None)),
            side: std::mem::take(&mut self.closed_side),
        });
        self.start_watch();
        self.maintain(now);
    }

    /// The output's stream has been stopped, if one ran: the mixer is home, unless an open that is
    /// under way has it.
    fn output_stopped(&mut self) {
        self.output_state.stopped();
        if let Some(side) = lock(&self.side).as_mut() {
            // What reached the mixer's ring while the output was going is not played late.
            side.drop_waiting_packets();
            self.program.come_home(side);
        }
        self.program.set_output_delay(Duration::ZERO);
    }

    /// Hands the tap to the output if one runs, and refreshes its reported output latency.
    fn play_program(&mut self) {
        if let Some(stream) = self.speaker.as_ref().and_then(|s| s.stream.as_ref()) {
            self.program
                .set_output_delay(stream.info().latency.unwrap_or_default());
            self.program.hand_over();
        }
    }

    /// Lets go of the output. An open still under way is not waited for: what it brings belongs to
    /// a generation gone by and is stopped as it comes.
    fn close_output(&mut self) {
        let Some(mut speaker) = self.speaker.take() else {
            return;
        };
        if let Some(mut stream) = speaker.stream.take() {
            // Joins its thread: the mixer is home again.
            stream.stop();
            info!("playback closed");
        }
        self.output_stopped();
        if let Some(side) = lock(&self.side).as_mut() {
            side.drop_cues();
        }
        self.output_device = speaker.chosen;
        self.closed_side = SideState {
            generation: speaker.side.generation + 1,
            in_flight: speaker.side.in_flight,
            reopens: speaker.side.reopens,
            ..SideState::default()
        };
        self.follow_output();
    }

    /// Keeps the loopback on the device the output plays on while it is wanted, and the chain
    /// on the reference that runs.
    fn follow_output(&mut self) {
        let output = self
            .speaker
            .as_ref()
            .and_then(|speaker| speaker.stream.as_ref())
            .map(OutStream::info)
            .filter(|info| !info.ended)
            .and_then(|info| info.device_id);
        let wanted = self.reference == EchoReference::Loopback;
        if let Some(loopback) = &mut self.loopback
            && loopback.opening.is_none()
        {
            let previous = loopback.device.clone();
            let target = if wanted { output.as_deref() } else { None };
            let failed = if wanted {
                loopback.failed_on.as_deref()
            } else {
                None
            };
            match loopback_step(target, loopback.running_on(), failed) {
                LoopbackStep::Keep => {}
                LoopbackStep::Close => {
                    loopback.stop();
                    let _ = self
                        .events
                        .send(AudioEvent::EchoReference(LoopbackNote::Closed { previous }));
                }
                LoopbackStep::Open(device) => {
                    // Stopped first, here: its ring end is home again for the new stream to take.
                    loopback.stop();
                    let (ring, drops) = (loopback.ring.clone(), loopback.drops.clone());
                    let events = on_stream_event(
                        Way::Reference,
                        self.notes.clone(),
                        self.changes.clone(),
                        true,
                        0,
                    );
                    let on = device.clone();
                    let devices = self.devices;
                    let open = move || {
                        Opened::Reference(open_loopback(devices, &on, &ring, drops, events))
                    };
                    match self.opener.spawn(Way::Reference, open) {
                        Ok(()) => loopback.opening = Some((device, previous)),
                        Err(error) => {
                            loopback.failed_on = Some(device.clone());
                            let _ = self.events.send(AudioEvent::EchoReference(
                                LoopbackNote::ReopenFailed {
                                    device_id: device,
                                    previous,
                                    error,
                                },
                            ));
                        }
                    }
                }
            }
        }
        let running = self
            .loopback
            .as_ref()
            .is_some_and(|loopback| loopback.running_on().is_some());
        let active = if wanted && running {
            EchoReference::Loopback
        } else {
            EchoReference::Own
        };
        if active != self.active_reference {
            self.active_reference = active;
            if let Some(chain) = &self.chain {
                chain.send(ChainCommand::Reference(active));
            }
        }
    }

    /// Sees to the streams: what the opens on their own threads brought is taken in, one that
    /// ended is stopped and told as down, the default stands in for a chosen device that cannot
    /// be had (and gives it back), one that is down is handed to a thread to open again when its
    /// step says so. Nothing here waits on the OS but the stop of a stream.
    fn maintain(&mut self, now: Instant) {
        if self.opened.is_none() {
            return;
        }
        let output_reopened = self.take_opened(now);
        let (list, list_changed, list_changes) = {
            let listed = lock(&self.listed);
            let changed = listed.changes != self.listed_seen;
            self.listed_seen = listed.changes;
            (listed.list.clone(), changed, listed.changes)
        };
        for way in [Way::Input, Way::Output] {
            self.maintain_side(way, now, list.as_ref(), list_changed, list_changes);
        }
        if output_reopened {
            if let Some(loopback) = &mut self.loopback {
                // The device it refused before may take it now.
                loopback.failed_on = None;
            }
            self.follow_output();
        }
    }

    fn maintain_side(
        &mut self,
        way: Way,
        now: Instant,
        list: Option<&DeviceList>,
        list_changed: bool,
        list_changes: u64,
    ) {
        // The list, and a stream that ended.
        let mut notes = Vec::new();
        let ended = {
            let (revival, stream_ended, last) = match way {
                Way::Input => match &mut self.capture {
                    Some(c) => (
                        &mut c.revival,
                        c.stream.as_ref().is_some_and(|s| s.info().ended),
                        c.last.clone(),
                    ),
                    None => return,
                },
                _ => match &mut self.speaker {
                    Some(s) => (
                        &mut s.revival,
                        s.stream.as_ref().is_some_and(|s| s.info().ended),
                        s.last.clone(),
                    ),
                    None => return,
                },
            };
            if list_changed && let Some(list) = list {
                notes.push(revival.listed(list, now));
            }
            stream_ended.then(|| end_reason(&last))
        };
        if let Some(reason) = ended {
            match way {
                Way::Input => {
                    if let Some(mut stream) = self.capture.as_mut().and_then(|c| c.stream.take()) {
                        // Joins its thread: the raw producer is home again.
                        stream.stop();
                    }
                    warn!("the microphone's stream ended: sending nothing until it is back");
                }
                _ => {
                    if let Some(mut stream) = self.speaker.as_mut().and_then(|s| s.stream.take()) {
                        // Joins its thread: the mixer is home again.
                        stream.stop();
                    }
                    self.output_stopped();
                    warn!("the output's stream ended: discarding what comes until it is back");
                }
            }
            if let Some((revival, _)) = self.side_mut(way) {
                notes.push(revival.ended(now, reason));
            }
        }
        if let Some((revival, _)) = self.side_mut(way) {
            notes.push(revival.settled(now));
        }
        for note in notes {
            self.reopen_note(note);
        }

        // The default standing in for a chosen device, and giving it back.
        if self.fallback {
            let decision = {
                let (chosen, revival, side) = match way {
                    Way::Input => match &self.capture {
                        Some(c) => (&c.chosen, &c.revival, &c.side),
                        None => return,
                    },
                    _ => match &self.speaker {
                        Some(s) => (&s.chosen, &s.revival, &s.side),
                        None => return,
                    },
                };
                let refused = side.refused_at == Some(list_changes);
                (
                    stand_in(chosen, revival, list, now, refused),
                    chosen.clone(),
                )
            };
            match decision {
                (StandIn::ToDefault, chosen) => {
                    info!(%chosen, way = way.as_str(), "the default stands in for the chosen device");
                    if let Some((_, side)) = self.side_mut(way) {
                        side.refused_at = Some(list_changes);
                    }
                    self.restart_on(way, Device::Default, now, "the chosen device cannot be had");
                }
                (StandIn::ToChosen, chosen) => {
                    info!(%chosen, way = way.as_str(), "back to the chosen device");
                    self.restart_on(way, chosen, now, "the chosen device is listed again");
                }
                (StandIn::Keep, _) => {}
            }
        }

        // An open, when the step says so.
        let step = match self.side_mut(way) {
            Some((revival, _)) => revival.step(list, now),
            None => return,
        };
        if step != Step::Open {
            return;
        }
        if self.side_mut(way).is_some_and(|(_, side)| side.in_flight) {
            return;
        }
        let first_counts = true;
        let (notes, changes) = (self.notes.clone(), self.changes.clone());
        let spawned = match way {
            Way::Input => {
                let Some(capture) = &self.capture else { return };
                let device = capture.revival.device.clone();
                let channels = capture.channels;
                let generation = capture.side.generation;
                let events = on_stream_event(way, notes, changes, first_counts, generation);
                let (producer, last) = (capture.producer.clone(), capture.last.clone());
                let devices = self.devices;
                self.opener.spawn(way, move || {
                    let opened = open_capture(devices, &device, channels, &producer, &last, events);
                    Opened::Input(generation, opened.map(|stream| (stream, device)))
                })
            }
            _ => {
                let Some(speaker) = &self.speaker else { return };
                let device = speaker.revival.device.clone();
                let generation = speaker.side.generation;
                let events = on_stream_event(way, notes, changes, first_counts, generation);
                let (side, last) = (self.side.clone(), speaker.last.clone());
                let devices = self.devices;
                self.opener.spawn(way, move || {
                    let opened = open_speaker(devices, &device, &side, &last, events);
                    Opened::Output(generation, opened.map(|stream| (stream, device)))
                })
            }
        };
        match spawned {
            Ok(()) => {
                if let Some((revival, side)) = self.side_mut(way) {
                    revival.opening();
                    side.in_flight = true;
                }
            }
            Err(error) => self.open_failed(way, now, error),
        }
    }

    /// Takes in what the opens on their own threads brought: a stream back, or an attempt that
    /// failed. Whether the output is back.
    fn take_opened(&mut self, now: Instant) -> bool {
        let mut output_reopened = false;
        let mut taken = Vec::new();
        if let Some(opens) = &self.opened {
            while let Ok(opened) = opens.try_recv() {
                taken.push(opened);
            }
        }
        for opened in taken {
            match &opened {
                Opened::Input(..) => {
                    if let Some(capture) = &mut self.capture {
                        capture.side.in_flight = false;
                        capture.side.first = false;
                    }
                }
                Opened::Output(..) => {
                    let side = match &mut self.speaker {
                        Some(speaker) => &mut speaker.side,
                        None => &mut self.closed_side,
                    };
                    side.in_flight = false;
                    side.first = false;
                }
                Opened::Reference(_) | Opened::Watch(_) => {}
            }
            // An open begun before its side moved to another device: what it opened is stopped
            // (its ring end goes home), and what it says is not about the device now.
            let stale = match &opened {
                Opened::Input(generation, _) => self
                    .capture
                    .as_ref()
                    .is_none_or(|c| c.side.generation != *generation),
                Opened::Output(generation, _) => self
                    .speaker
                    .as_ref()
                    .is_none_or(|s| s.side.generation != *generation),
                Opened::Reference(_) | Opened::Watch(_) => false,
            };
            if stale {
                match opened {
                    Opened::Input(_, Ok((mut stream, _))) => stream.stop(),
                    Opened::Output(_, Ok((mut stream, _))) => stream.stop(),
                    _ => {}
                }
                continue;
            }
            // A side's first open is no reopen; it opened on the default when that stood in.
            match opened {
                Opened::Input(_, Ok((stream, device))) => {
                    let Some(capture) = &mut self.capture else {
                        continue;
                    };
                    let id = stream.info().device_id;
                    capture.stream = Some(stream);
                    if capture.revival.down.is_some() {
                        capture.side.reopens += 1;
                    } else {
                        capture.revival = Revival::new(device, Way::Input);
                    }
                    let note = capture.revival.opened(now, id);
                    self.reopen_note(note);
                }
                Opened::Output(_, Ok((stream, device))) => {
                    let Some(speaker) = &mut self.speaker else {
                        continue;
                    };
                    let info = stream.info();
                    let id = info.device_id;
                    let latency = info.latency.unwrap_or_default();
                    speaker.stream = Some(stream);
                    self.program.set_output_delay(latency);
                    self.program.hand_over();
                    if speaker.revival.down.is_some() {
                        speaker.side.reopens += 1;
                    } else {
                        speaker.revival = Revival::new(device, Way::Output);
                    }
                    output_reopened = true;
                    let note = speaker.revival.opened(now, id);
                    self.reopen_note(note);
                }
                Opened::Watch(result) => {
                    self.watch_starting = false;
                    match result {
                        Ok(watch) => self.watch = Some(watch),
                        Err(error) => warn!(
                            "the device list cannot be followed ({error}): a lost device is tried again on a timer alone"
                        ),
                    }
                }
                Opened::Input(_, Err(error)) => self.open_failed(Way::Input, now, error),
                Opened::Output(_, Err(error)) => self.open_failed(Way::Output, now, error),
                Opened::Reference(result) => {
                    let Some(loopback) = &mut self.loopback else {
                        continue;
                    };
                    let Some((device, previous)) = loopback.opening.take() else {
                        continue;
                    };
                    let note = match result {
                        Ok(stream) => {
                            loopback.stream = Some(stream);
                            loopback.device = Some(device.clone());
                            loopback.failed_on = None;
                            info!(device, previous = ?previous, "echo reference loopback follows the output");
                            LoopbackNote::Reopened {
                                device_id: device,
                                previous,
                            }
                        }
                        Err(error) => {
                            warn!(device, previous = ?previous, "{error}: the canceller takes what this end plays until the output moves again");
                            loopback.failed_on = Some(device.clone());
                            LoopbackNote::ReopenFailed {
                                device_id: device,
                                previous,
                                error,
                            }
                        }
                    };
                    self.event(AudioEvent::EchoReference(note));
                }
            }
        }
        output_reopened
    }

    /// Sees to the streams, then tells each stream's figures if they are due.
    fn report(&mut self, now: Instant) {
        self.maintain(now);
        self.follow_output();
        // The clips that have played are let go of here, off the audio thread.
        lock(&self.cues).collect();
        self.program.collect();
        self.play_program();
        if now < self.next_report {
            return;
        }
        self.next_report = crate::next_report(self.next_report, now, REPORT_INTERVAL);
        if let Some(capture) = &self.capture
            && let Some(stream) = &capture.stream
        {
            self.event(AudioEvent::Figures(StreamFigures {
                way: Way::Input,
                info: stream.info(),
                raw: Some(capture.counts.get()),
                encoder: self.encoder_counts.as_ref().map(PcmQueueCounts::get),
                reopens: capture.side.reopens,
            }));
        }
        if let Some(speaker) = &self.speaker
            && let Some(stream) = &speaker.stream
        {
            let info = stream.info();
            self.program
                .set_output_delay(info.latency.unwrap_or_default());
            self.event(AudioEvent::Figures(StreamFigures {
                way: Way::Output,
                info,
                raw: None,
                encoder: None,
                reopens: speaker.side.reopens,
            }));
        }
        if let Some(stream) = self.loopback.as_ref().and_then(|l| l.stream.as_ref()) {
            self.event(AudioEvent::Figures(StreamFigures {
                way: Way::Reference,
                info: stream.info(),
                raw: None,
                encoder: None,
                reopens: 0,
            }));
        }
    }

    fn stop(&mut self) {
        if let Some(mut capture) = self.capture.take()
            && let Some(mut stream) = capture.stream.take()
        {
            stream.stop();
            info!("microphone capture stopped");
        }
        if let Some(mut chain) = self.chain.take() {
            chain.stop();
        }
        if let Some(mut loopback) = self.loopback.take() {
            loopback.stop();
        }
        if let Some(mut speaker) = self.speaker.take()
            && let Some(mut stream) = speaker.stream.take()
        {
            stream.stop();
            info!("playback stopped");
        }
        self.output_stopped();
        if let Some(mut watch) = self.watch.take() {
            watch.stop();
        }
        // Opens still under way finish into nothing: nothing is opened for stopped devices.
        self.opened = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_microphone_and_no_output_nothing_is_opened_and_it_stops_cleanly() {
        let (mut audio, mut feeder, _events) = VoiceAudio::open(AudioConfig::default()).unwrap();
        assert!(audio.encoder_source(1).is_err());
        assert!(audio.speaking().is_none());
        assert!(!audio.output_open());
        assert!(audio.input_device().is_none());
        // Calls with nothing open change nothing and open nothing.
        audio.set_muted(true);
        audio.set_settings(Settings::default());
        audio.set_echo_reference(EchoReference::Loopback);
        audio.set_input_device(Device::Id("mic".into()));
        assert!(feeder.collect().is_empty());
        audio.stop();
        assert!(
            lock(&audio.inner).opened.is_none(),
            "nothing reads what an open brings"
        );
    }

    #[test]
    fn the_lists_are_sorted_by_name_then_id_with_the_default_marked() {
        use audio_capture_core::{DeviceInfo, Direction};
        let device = |id: &str, name: &str, default| DeviceInfo {
            id: id.into(),
            name: name.into(),
            direction: Direction::Input,
            is_default: default,
            is_default_communications: default,
            sample_rate: None,
            channels: None,
            engine_periods: None,
        };
        let list = DeviceList {
            inputs: vec![
                device("b", "Yeti", false),
                device("c", "Built-in", true),
                device("a", "Yeti", false),
            ],
            outputs: vec![],
        };
        let lists = DeviceLists::from(&list);
        let ids: Vec<(&str, bool)> = lists
            .inputs
            .iter()
            .map(|d| (d.id.as_str(), d.default))
            .collect();
        assert_eq!(ids, [("c", true), ("a", false), ("b", false)]);
    }

    #[test]
    fn a_lent_ring_end_comes_home_when_the_callback_that_held_it_is_dropped() {
        let (producer, _consumer) = reference_ring();
        let ring = home(producer);
        let lent = Lent::take(&ring, "the ring").unwrap();
        // While a callback holds it, a second stream cannot take it.
        assert!(
            Lent::take(&ring, "the ring")
                .err()
                .unwrap()
                .contains("still held")
        );
        let callback = move || lent.item.is_some();
        assert!(lock(&ring).is_none());
        drop(callback);
        assert!(lock(&ring).is_some());
        assert!(Lent::take(&ring, "the ring").is_ok());
    }

    #[test]
    fn the_loopback_follows_the_output_to_each_device_and_stops_when_it_has_none() {
        use LoopbackStep::{Close, Keep, Open};
        // At the start, and while the output stays: nothing to do.
        assert_eq!(loopback_step(Some("hdmi"), Some("hdmi"), None), Keep);
        // An output that follows the default moved: the loopback goes with it.
        assert_eq!(
            loopback_step(Some("usb"), Some("hdmi"), None),
            Open("usb".into())
        );
        // A loopback that lost its device, or never opened: tried on the output's device.
        assert_eq!(loopback_step(Some("usb"), None, None), Open("usb".into()));
        // The output has no device (or its stream ended): no loopback.
        assert_eq!(loopback_step(None, Some("hdmi"), None), Close);
        assert_eq!(loopback_step(None, None, None), Keep);
        // A device that refused is not tried again each second, and the old device is not
        // recorded meanwhile; the next move is tried.
        assert_eq!(loopback_step(Some("usb"), None, Some("usb")), Keep);
        assert_eq!(loopback_step(Some("usb"), Some("hdmi"), Some("usb")), Close);
        assert_eq!(
            loopback_step(Some("speakers"), None, Some("usb")),
            Open("speakers".into())
        );
    }

    #[test]
    fn an_open_on_a_device_after_the_start_counts_as_a_device_change() {
        let (notes, noted) = channel();
        let changes = DeviceChanges::default();
        let opened = || StreamEvent::Opened {
            device_id: "x".into(),
        };
        // A stream opened at the start: its first open is no change, a move is.
        let mut at_start = on_stream_event(Way::Input, notes.clone(), changes.clone(), false, 0);
        at_start(opened());
        assert_eq!(changes.get(), 0);
        at_start(StreamEvent::NoDevice);
        at_start(StreamEvent::DefaultChanged {
            device_id: "y".into(),
        });
        assert_eq!(changes.get(), 1);
        // Windows reopens a stream on an id on its endpoint after an invalidation.
        at_start(opened());
        assert_eq!(changes.get(), 2);
        // A stream opened again after a loss: its first open is a change.
        let mut reopened = on_stream_event(Way::Output, notes, changes.clone(), true, 0);
        reopened(opened());
        assert_eq!(changes.get(), 3);
        reopened(StreamEvent::DeviceLost {
            device_id: "x".into(),
        });
        assert_eq!(changes.get(), 3);
        let ways: Vec<Way> = noted
            .try_iter()
            .map(|note| match note {
                Note::Stream(way, _, _) => way,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            ways,
            [
                Way::Input,
                Way::Input,
                Way::Input,
                Way::Input,
                Way::Output,
                Way::Output
            ]
        );
    }

    #[test]
    fn an_open_that_ends_after_its_taker_is_gone_makes_no_note() {
        let (notes, noted) = channel();
        let (done, opened) = channel();
        drop(opened);
        let opener = Opener { done, notes };
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ran.clone();
        opener
            .spawn(Way::Input, move || {
                flag.store(true, Ordering::SeqCst);
                Opened::Input(0, Err("late".into()))
            })
            .unwrap();
        drop(opener);
        // Closed once the thread has ended and let go of its sender: nothing was noted.
        assert!(noted.recv().is_err());
        assert!(ran.load(Ordering::SeqCst));

        // With a taker the same open is noted.
        let (notes, noted) = channel();
        let (done, opened) = channel();
        let opener = Opener { done, notes };
        opener
            .spawn(Way::Input, || Opened::Input(0, Err("early".into())))
            .unwrap();
        drop(opener);
        assert_eq!(noted.recv().unwrap(), Note::OpenDone);
        assert!(matches!(opened.try_recv(), Ok(Opened::Input(0, Err(_)))));
    }
}

#[cfg(test)]
mod test_device_tests {
    use super::*;
    use crate::{
        ProgramFeed, SLOW_OPEN, SLOW_OUTPUT_OPEN, TEST_OUTPUT, TEST_SLOW_OUTPUT, TEST_SLOW_TONE,
        TEST_TONE,
    };

    fn mic(muted: bool) -> AudioConfig {
        AudioConfig {
            input: Some(MicConfig {
                device: Device::Default,
                settings: Settings::default(),
                reference: EchoReference::Own,
                muted,
            }),
            ..AudioConfig::default()
        }
    }

    /// The events within `ms`, in order.
    fn events_for(events: &Receiver<AudioEvent>, ms: u64) -> Vec<AudioEvent> {
        let until = Instant::now() + Duration::from_millis(ms);
        let mut got = Vec::new();
        while let Ok(event) = events.recv_timeout(until.saturating_duration_since(Instant::now())) {
            got.push(event);
        }
        got
    }

    #[test]
    fn on_the_test_devices_the_chain_runs_and_feeds_the_encoder_with_nothing_of_the_os_opened() {
        let (mut audio, _feeder, events) =
            VoiceAudio::open_with(mic(false), Devices::Test).unwrap();
        assert_eq!(audio.input_device().map(|d| d.id), Some(TEST_TONE.into()));
        let _source = audio.encoder_source(1).unwrap();
        audio.open_output();
        let got = events_for(&events, 1_300);
        let levels = got
            .iter()
            .filter(|e| matches!(e, AudioEvent::MicLevel(_)))
            .count();
        // 40 ms each over 1.3 s.
        assert!((25..=34).contains(&levels), "{levels} levels");
        let opened = |way: Way, id: &str| {
            got.iter().any(|e| {
                matches!(e, AudioEvent::Device { way: w, state: DeviceState::Open, id: Some(i), name: Some(_), .. }
                    if *w == way && i == id)
            })
        };
        assert!(opened(Way::Input, TEST_TONE));
        assert!(opened(Way::Output, TEST_OUTPUT));
        // The tone reaches the encoder's queue, about 100 blocks a second (dropped there, as no
        // session runs its source).
        let offered = got
            .iter()
            .filter_map(|e| match e {
                AudioEvent::Figures(StreamFigures {
                    way: Way::Input,
                    encoder: Some(counts),
                    ..
                }) => Some(counts.pushed + counts.dropped_idle),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert!(offered >= 50, "{offered} blocks offered");
        assert!(audio.output_open());
        audio.stop();
    }

    #[test]
    fn a_test_device_that_is_not_listed_is_stood_in_for_by_the_default() {
        let mut config = mic(true);
        if let Some(mic) = &mut config.input {
            mic.device = Device::Id("alsa_input.usb-Blue_Yeti".into());
        }
        let (mut audio, _feeder, _events) = VoiceAudio::open_with(config, Devices::Test).unwrap();
        assert_eq!(audio.input_device().map(|d| d.id), Some(TEST_TONE.into()));
        audio.stop();
    }

    /// The events until the first that `wanted` takes, within `ms`; that one last.
    fn events_until(
        events: &Receiver<AudioEvent>,
        ms: u64,
        wanted: impl Fn(&AudioEvent) -> bool,
    ) -> Vec<AudioEvent> {
        let until = Instant::now() + Duration::from_millis(ms);
        let mut got = Vec::new();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match events.recv_timeout(left) {
                Ok(event) => {
                    let done = wanted(&event);
                    got.push(event);
                    if done {
                        return got;
                    }
                }
                Err(_) => panic!("not within {ms} ms: {got:?}"),
            }
        }
    }

    /// Waits up to a second for `done`.
    fn soon(mut done: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(1);
        while !done() {
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    #[test]
    fn an_open_in_the_background_returns_at_once_and_tells_a_slow_input_once_it_opens() {
        let mut config = AudioConfig {
            open_output: true,
            ..mic(true)
        };
        if let Some(mic) = &mut config.input {
            mic.device = Device::Id(TEST_SLOW_TONE.into());
        }
        let asked = Instant::now();
        let (mut audio, _feeder, events) =
            VoiceAudio::open_in_background(config, Devices::Test).unwrap();
        assert!(asked.elapsed() < Duration::from_millis(500), "{asked:?}");
        // The output opens at once; the input is still opening meanwhile.
        assert!(soon(|| audio.output_open()));
        assert!(audio.opening() && audio.input_device().is_none());
        let got = events_until(&events, 2 * SLOW_OPEN.as_millis() as u64, |e| {
            matches!(
                e,
                AudioEvent::Device {
                    way: Way::Input,
                    ..
                }
            )
        });
        match got.last() {
            Some(AudioEvent::Device {
                state: DeviceState::Open,
                id: Some(id),
                again: false,
                ..
            }) => assert_eq!(id, TEST_SLOW_TONE),
            other => panic!("{other:?}"),
        }
        assert!(asked.elapsed() >= SLOW_OPEN);
        assert!(!audio.opening());
        assert_eq!(
            audio.input_device().map(|d| d.id),
            Some(TEST_SLOW_TONE.into())
        );
        audio.stop();
    }

    #[test]
    fn an_input_lost_while_it_has_sound_turns_the_speaking_decisions_off() {
        let (mut audio, _feeder, events) = VoiceAudio::open_with(mic(true), Devices::Test).unwrap();
        events_until(&events, 2_000, |e| {
            matches!(e, AudioEvent::MicSpeaking { sound: true, .. })
        });
        {
            let mut inner = lock(&audio.inner);
            let capture = inner.capture.as_mut().unwrap();
            let generation = capture.side.generation;
            if let Some(mut stream) = capture.stream.take() {
                stream.stop();
            }
            inner.on_stream(
                Way::Input,
                generation,
                StreamEvent::DeviceLost {
                    device_id: TEST_TONE.into(),
                },
            );
        }
        events_until(&events, 1_000, |e| {
            matches!(
                e,
                AudioEvent::MicSpeaking {
                    sound: false,
                    talking: false
                }
            )
        });
        assert!(!audio.speaking().unwrap().get());
        audio.stop();
    }

    #[test]
    fn an_output_moved_to_a_device_that_will_not_open_feeds_nothing_and_its_old_stream_tells_nothing()
     {
        let config = AudioConfig {
            open_output: true,
            fallback_to_default: false,
            ..mic(true)
        };
        let (mut audio, mut feeder, events) = VoiceAudio::open_with(config, Devices::Test).unwrap();
        // Wait for both streams' initial open events before draining the channel.
        assert!(soon(|| {
            let inner = lock(&audio.inner);
            inner.output_state.running() && inner.capture.as_ref().unwrap().side.in_use.is_some()
        }));
        let generation = lock(&audio.inner).speaker.as_ref().unwrap().side.generation;
        while events.try_recv().is_ok() {}
        audio.set_output_device(Device::Id("hdmi".into()));
        // The device is not there and nothing stands in: the playback takes nothing meanwhile,
        // and never believes the output runs.
        std::thread::sleep(Duration::from_millis(300));
        assert!(!lock(&audio.inner).output_state.running());
        feeder.packet(&pylon_media::ReceivedAudio {
            sink: pylon_media::SinkId(1),
            seq: 0,
            extended_seq: 0,
            timestamp: 0,
            marker: false,
            audio_level: None,
            arrival: Instant::now(),
            data: vec![0; 3],
        });
        assert_eq!(feeder.counts.not_running, 1);
        // An event of the stream before the move, late: neither the playback nor the host hears
        // of it.
        lock(&audio.inner).on_stream(
            Way::Output,
            generation,
            StreamEvent::Opened {
                device_id: TEST_OUTPUT.into(),
            },
        );
        assert!(!lock(&audio.inner).output_state.running());
        let told: Vec<AudioEvent> = events_for(&events, 200)
            .into_iter()
            .filter(|e| {
                matches!(
                    e,
                    AudioEvent::Device {
                        way: Way::Output,
                        state: DeviceState::Open,
                        ..
                    }
                )
            })
            .collect();
        assert!(told.is_empty(), "{told:?}");
        audio.stop();
    }

    #[test]
    fn a_device_chosen_again_is_told_again_when_in_use_and_tried_again_when_the_default_stands_in()
    {
        let (mut audio, _feeder, events) = VoiceAudio::open_with(mic(true), Devices::Test).unwrap();
        // The devices thread learns which device the stream opened on from the stream's own
        // event, a moment after the open returns.
        assert!(soon(|| {
            let inner = lock(&audio.inner);
            inner.capture.as_ref().unwrap().side.in_use.is_some()
        }));
        while events.try_recv().is_ok() {}
        // The device in use, chosen again: told again at once, nothing reopened.
        audio.set_input_device(Device::Default);
        let got = events_for(&events, 200);
        assert!(got.iter().any(|e| matches!(
            e,
            AudioEvent::Device { way: Way::Input, state: DeviceState::Open, id: Some(id), again: true, .. }
                if id == TEST_TONE
        )));
        assert!(!got.iter().any(|e| matches!(e, AudioEvent::Reopen(_))));
        // A device that is not there: the default stands in for it.
        let usb = Device::Id("alsa_input.usb-Blue_Yeti".into());
        audio.set_input_device(usb.clone());
        assert!(soon(|| {
            let inner = lock(&audio.inner);
            let capture = inner.capture.as_ref().unwrap();
            capture.revival.device == Device::Default && capture.stream.is_some()
        }));
        std::thread::sleep(Duration::from_millis(100));
        while events.try_recv().is_ok() {}
        // Chosen again (it may have come back): tried again, not told as in use.
        audio.set_input_device(usb.clone());
        let got = events_for(&events, 300);
        assert!(
            got.iter().any(|e| matches!(
                e,
                AudioEvent::Reopen(ReopenNote { device, .. }) if *device == usb
            )),
            "{got:?}"
        );
        audio.stop();
    }

    fn no_mic() -> VoiceAudio {
        let (audio, _feeder, _events) =
            VoiceAudio::open_with(AudioConfig::default(), Devices::Test).unwrap();
        audio
    }

    #[test]
    fn an_output_closed_and_opened_again_while_its_first_open_is_under_way_ends_up_open() {
        let mut audio = no_mic();
        {
            let mut inner = lock(&audio.inner);
            // Nothing takes in what the first open brings before this lock is let go of.
            inner.ensure_output(Instant::now(), "first");
            assert!(inner.speaker.as_ref().unwrap().side.in_flight);
            inner.close_output();
            assert!(inner.speaker.is_none() && inner.closed_side.in_flight);
            inner.ensure_output(Instant::now(), "second");
            let side = &inner.speaker.as_ref().unwrap().side;
            assert!(side.in_flight && side.generation == 1);
        }
        audio.wake();
        assert!(soon(|| audio.output_open()));
        assert!(soon(|| lock(&audio.inner).output_state.running()));
        // The first open's word that it runs, come late, is not this stream's.
        {
            let mut inner = lock(&audio.inner);
            inner.output_state.stopped();
            let event = StreamEvent::Opened {
                device_id: TEST_OUTPUT.into(),
            };
            inner.on_stream(Way::Output, 0, event.clone());
            assert!(!inner.output_state.running());
            inner.on_stream(Way::Output, 1, event);
            assert!(inner.output_state.running());
        }
        audio.stop();
    }

    #[test]
    fn a_closed_output_is_gone_until_it_is_opened_again_on_the_device_noted() {
        let mut audio = no_mic();
        audio.set_output_device(Device::Id(TEST_OUTPUT.into()));
        audio.open_output();
        assert!(soon(|| audio.output_open()));
        audio.close_output();
        assert!(!audio.output_open() && audio.output_device().is_none());
        assert!(!lock(&audio.inner).output_state.running());
        assert!(
            lock(&lock(&audio.inner).side).is_some(),
            "no callback holds the mixer"
        );
        assert_eq!(
            lock(&audio.inner).output_device,
            Device::Id(TEST_OUTPUT.into())
        );
        audio.close_output();
        audio.open_output();
        assert!(soon(|| audio.output_open()));
        audio.stop();
    }

    #[test]
    fn a_cue_asked_for_before_the_output_opens_plays_once_it_does_and_its_clip_is_let_go_of() {
        let mut audio = no_mic();
        let clip: CueClip = vec![0.1; 480].into();
        assert!(audio.play_cue(clip.clone(), 1.0));
        assert_eq!(Arc::strong_count(&clip), 2);
        audio.open_output();
        // The devices' thread lets go of it, a second later at most.
        assert!(soon(|| Arc::strong_count(&clip) == 1) || soon(|| Arc::strong_count(&clip) == 1));
        // Closed, what waits is given up.
        audio.close_output();
        assert!(audio.play_cue(clip.clone(), 1.0));
        assert!(!audio.output_open());
        audio.stop();
    }

    #[test]
    fn the_device_list_is_told_with_no_device_open() {
        let (mut audio, _feeder, events) =
            VoiceAudio::open_with(AudioConfig::default(), Devices::Test).unwrap();
        assert!(events_for(&events, 50).is_empty());
        audio.follow_devices();
        let told = events_for(&events, 200);
        assert!(
            matches!(&told[..], [AudioEvent::DeviceList(list)] if *list == test_devices::test_device_list())
        );
        audio.stop();
    }

    #[test]
    fn program_tap_survives_close_reopen_and_handoff_between_voice_audio_instances() {
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        let chunk = vec![0.2_f32; 480 * 2 * 10];
        assert_eq!(feed.push(&chunk), chunk.len());

        let (mut first, _feeder1, _events1) =
            VoiceAudio::open_with(AudioConfig::default(), Devices::Test).unwrap();
        first.set_program(tap);
        first.open_output();
        assert!(soon(|| first.output_open()));
        assert!(soon(|| feed.heard() > 0));

        // Closing and reopening output preserves the tap and advances heard monotonically.
        first.close_output();
        let at_close = feed.heard();
        assert!(at_close > 0);
        first.open_output();
        assert!(soon(|| first.output_open()));
        std::thread::sleep(Duration::from_millis(20));
        first.stop();

        let after_first = feed.heard();
        assert!(after_first >= at_close);
        let tap = first.take_program().expect("tap returned after stop");

        // While no VoiceAudio owns the tap, heard stands still.
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(feed.heard(), after_first);

        // Push more samples and hand the same tap to a second VoiceAudio.
        assert_eq!(feed.push(&chunk), chunk.len());
        let (mut second, _feeder2, _events2) =
            VoiceAudio::open_with(AudioConfig::default(), Devices::Test).unwrap();
        second.set_program(tap);
        second.open_output();
        assert!(soon(|| second.output_open()));
        assert!(soon(|| feed.heard() > after_first));
        second.stop();
        assert!(second.take_program().is_some());
    }

    /// The `n`th frame of a numbered sound: 1/2^20 each, which 32-bit samples hold and add exactly.
    fn numbered(n: u64) -> f32 {
        n as f32 / (1u32 << 20) as f32
    }

    #[test]
    fn two_sources_go_on_frame_after_frame_as_their_tap_goes_from_one_output_to_the_next_and_back()
    {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (first, tap) = crate::program::program();
        let sources = tap.sources();
        let stop = Arc::new(AtomicBool::new(false));
        // Each on a channel of its own, kept full.
        let feed = |mut feed: crate::ProgramFeed, side: usize| {
            feed.set_running(true);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut next = 1;
                while !stop.load(Ordering::Relaxed) {
                    let mut frames = [0.0; 960];
                    for (n, frame) in frames.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        frame[side] = numbered(next + n as u64);
                    }
                    next += feed.push(&frames) as u64 / 2;
                    std::thread::sleep(Duration::from_millis(2));
                }
                feed.heard()
            })
        };
        let mut feeding = vec![feed(first, 0)];
        let mut tap = Some(tap);
        let mut played = [Vec::new(), Vec::new()];
        // As a call that is joined and left: one output stops before the next opens.
        for part in 0..5 {
            let device = format!("{}handed-{part}", test_devices::RECORDING_OUTPUT);
            let config = AudioConfig {
                output: Device::Id(device.clone()),
                ..AudioConfig::default()
            };
            let (mut audio, _feeder, _events) =
                VoiceAudio::open_with(config, Devices::Test).unwrap();
            audio.set_program(tap.take().expect("it came back"));
            audio.open_output();
            let pulled = |frames: usize| test_devices::recorded(&device).len() >= frames * 2;
            assert!(soon(|| pulled(4_800)));
            if part == 0 {
                // Added while the output runs.
                feeding.push(feed(sources.add().unwrap(), 1));
                assert!(soon(|| pulled(14_400)));
            }
            audio.stop();
            tap = audio.take_program();
            let all = test_devices::recorded(&device);
            for (side, played) in played.iter_mut().enumerate() {
                let own = all.as_chunks::<2>().0.iter().map(|frame| frame[side]);
                played.extend(own.filter(|sample| *sample != 0.0));
            }
        }
        stop.store(true, Ordering::Relaxed);
        for (at, (feeding, played)) in feeding.into_iter().zip(&played).enumerate() {
            let heard = feeding.join().unwrap();
            let number = |sample: f32| (sample * (1u32 << 20) as f32) as u64;
            let pairs = played
                .windows(2)
                .map(|pair| (number(pair[0]), number(pair[1])));
            let (mut lost, mut repeated) = (0, 0);
            for (before, after) in pairs {
                lost += after.saturating_sub(before + 1);
                repeated += (before + 1).saturating_sub(after);
            }
            println!("source {at}: {heard} frames, {lost} lost, {repeated} repeated");
            assert_eq!((played[0], lost, repeated), (numbered(1), 0, 0));
            assert_eq!(
                played.len() as u64,
                heard,
                "nothing is counted that was not played"
            );
        }
    }

    /// On the output `device`, with no other device, still opening as this returns.
    fn on_output(device: &str) -> VoiceAudio {
        let config = AudioConfig {
            output: Device::Id(device.into()),
            open_output: true,
            fallback_to_default: false,
            ..AudioConfig::default()
        };
        VoiceAudio::open_in_background(config, Devices::Test)
            .unwrap()
            .0
    }

    fn mixer_is_out(audio: &VoiceAudio) -> bool {
        lock(&lock(&audio.inner).side).is_none()
    }

    /// Whether an output is opening on a thread that has the mixer.
    fn opening_with_the_mixer(audio: &VoiceAudio) -> bool {
        audio.opening() && !audio.output_open() && mixer_is_out(audio)
    }

    /// Feeds `feed` until 100 ms more of it have been heard: false when that takes 3 s.
    fn plays_on(feed: &mut ProgramFeed) -> bool {
        let from = feed.heard();
        let until = Instant::now() + Duration::from_secs(3);
        while feed.heard() < from + 4_800 {
            if Instant::now() > until {
                return false;
            }
            feed.push(&[0.1; 960]);
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// Stops `audio`, whose output is still opening, and plays the tap it gives back on another.
    fn stops_and_plays_on(mut audio: VoiceAudio, feed: &mut ProgramFeed) {
        assert!(opening_with_the_mixer(&audio));
        audio.stop();
        let tap = audio.take_program().expect("it is not lost");
        assert!(mixer_is_out(&audio), "the output is still opening");
        std::thread::sleep(SLOW_OUTPUT_OPEN);
        let mut next = on_output(TEST_OUTPUT);
        next.set_program(tap);
        assert!(plays_on(feed));
        next.stop();
    }

    #[test]
    fn an_output_stopped_while_the_os_opens_it_gives_the_tap_back_and_the_next_one_plays_it() {
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        let audio = on_output(TEST_SLOW_OUTPUT);
        audio.set_program(tap);
        assert!(soon(|| opening_with_the_mixer(&audio)));
        stops_and_plays_on(audio, &mut feed);
    }

    #[test]
    fn an_output_stopped_while_the_os_opens_it_again_after_a_loss_gives_the_tap_back() {
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        let audio = on_output(TEST_OUTPUT);
        audio.set_program(tap);
        audio.set_output_device(Device::Id(TEST_SLOW_OUTPUT.into()));
        assert!(soon(|| opening_with_the_mixer(&audio)));
        assert!(plays_on(&mut feed));
        // The device goes.
        if let Some(speaker) = &mut lock(&audio.inner).speaker
            && let Some(stream) = &mut speaker.stream
        {
            stream.stop();
        }
        audio.wake();
        assert!(soon(|| opening_with_the_mixer(&audio)));
        stops_and_plays_on(audio, &mut feed);
    }

    #[test]
    fn a_tap_plays_on_as_its_output_is_moved_lost_or_closed_and_opened_again() {
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        let mut audio = on_output(TEST_OUTPUT);
        audio.set_program(tap);
        assert!(plays_on(&mut feed));
        audio.set_output_device(Device::Id(TEST_SLOW_OUTPUT.into()));
        assert!(plays_on(&mut feed), "moved");
        if let Some(speaker) = &mut lock(&audio.inner).speaker
            && let Some(stream) = &mut speaker.stream
        {
            stream.stop();
        }
        audio.wake();
        assert!(plays_on(&mut feed), "lost");
        audio.close_output();
        audio.open_output();
        // Once more while that open is under way.
        assert!(soon(|| opening_with_the_mixer(&audio)));
        audio.close_output();
        audio.open_output();
        assert!(plays_on(&mut feed), "closed");
        audio.stop();
        assert!(audio.take_program().is_some());
    }

    #[test]
    fn a_tap_is_taken_from_an_output_that_opens_and_from_one_that_plays_as_from_a_stopped_one() {
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        let mut audio = on_output(TEST_SLOW_OUTPUT);
        audio.set_program(tap);
        assert!(soon(|| opening_with_the_mixer(&audio)));
        let tap = audio.take_program().expect("while it opens");
        assert!(audio.take_program().is_none());
        audio.set_program(tap);
        assert!(plays_on(&mut feed));
        let tap = audio.take_program().expect("while it plays");
        let heard = feed.heard();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(feed.heard(), heard, "it is not there any more");
        assert!(audio.take_program().is_none());
        audio.set_program(tap);
        assert!(plays_on(&mut feed));
        audio.stop();
        assert!(audio.take_program().is_some());
    }

    #[test]
    fn a_tap_that_was_asked_back_with_no_pull_coming_plays_on_and_is_not_taken_away_later() {
        let (_feeder, mut side) = playback(PlayoutConfig::default(), 1.0, HashMap::new());
        let mut program = Program::new(side.take_program_control().unwrap());
        let (mut feed, tap) = crate::program::program();
        let mut pull = |side: &mut AudioSide| {
            feed.push(&[0.25; 960]);
            let mut out = [0.0; 960];
            side.pull(&mut out, Instant::now(), Instant::now());
            out == [0.25; 960]
        };
        program.here = Some(tap);
        program.hand_over();
        assert!(pull(&mut side));
        assert!(program.take_back().is_none());
        assert!(pull(&mut side) && pull(&mut side));

        // Another takes its place: the one before is freed here, and the newer one comes back.
        let (other, newer) = crate::program::program();
        other.set_running(true);
        program.here = Some(newer);
        program.hand_over();
        assert!(!pull(&mut side));
        program.collect();
        assert!(program.here.is_none() && program.out == 1);
        program.come_home(&mut side);
        assert!(program.take_back().is_some_and(|tap| tap.is_running()));
    }

    #[test]
    fn output_delay_updates_live_after_program_tap_handover_and_resets_on_stop_or_take() {
        let (_feed, tap) = crate::program::program();
        let sources = tap.sources();
        assert_eq!(sources.output_delay(), Duration::ZERO);

        let mut audio = no_mic();
        audio.set_program(tap);
        audio.open_output();
        assert!(soon(|| audio.output_open()));
        assert!(soon(|| {
            let inner = lock(&audio.inner);
            inner.program.here.is_none() && sources.output_delay() == Duration::from_millis(10)
        }));

        // Latency updated after open (as PipeWire populates latency in on_process or WASAPI
        // changes buffers) propagates through ProgramSignal even while the tap is on the callback.
        {
            let mut inner = lock(&audio.inner);
            assert!(inner.program.here.is_none());
            if let Some(OutStream::Test(stream)) =
                inner.speaker.as_ref().and_then(|s| s.stream.as_ref())
            {
                stream.set_latency(Some(Duration::from_millis(35)));
            }
            let due = inner.next_report;
            inner.report(due);
        }
        assert_eq!(sources.output_delay(), Duration::from_millis(35));

        // DefaultChanged refreshes latency immediately too.
        {
            let mut inner = lock(&audio.inner);
            let generation = inner.speaker.as_ref().unwrap().side.generation;
            if let Some(OutStream::Test(stream)) =
                inner.speaker.as_ref().and_then(|s| s.stream.as_ref())
            {
                stream.set_latency(Some(Duration::from_millis(24)));
            }
            inner.on_stream(
                Way::Output,
                generation,
                StreamEvent::DefaultChanged {
                    device_id: TEST_OUTPUT.into(),
                },
            );
        }
        assert_eq!(sources.output_delay(), Duration::from_millis(24));

        // Closing the output zeroes the reported delay while keeping the tap installed for reopen.
        audio.close_output();
        assert_eq!(sources.output_delay(), Duration::ZERO);

        audio.open_output();
        assert!(soon(|| sources.output_delay() == Duration::from_millis(10)));

        // Taking the tap back zeroes the reported delay and clears the retained signal.
        let _tap = audio.take_program().expect("tap returned");
        assert_eq!(sources.output_delay(), Duration::ZERO);
        assert!(lock(&audio.inner).program.signal.is_none());
        audio.stop();
    }
}
