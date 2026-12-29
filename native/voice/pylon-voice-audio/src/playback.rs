// Playback of every remote microphone, and of the sound of streams (a share's), through one mixer
// that lives on the output device's real-time thread, inside its pull callback. Everything reaches
// the mixer through preallocated wait-free rings (rtrb) that the callback drains at the start of
// each pull:
//
// - packets: each received packet copied into a fixed slot of `MAX_PACKET` bytes, what one
//   datagram from the node can carry. A longer one, or one that finds the ring full, is dropped
//   and counted on the network's side;
// - commands: add a stream for a sink (made, with its decoder, off the audio thread, carrying the
//   sink's gain, mute and kind), remove one, set a stream's gain or mute, set the master gain, set
//   the stream bus's gain;
// - the monitor: this end's own processed microphone, played as a local stream of the mixer
//   while the monitor is on (Test Mic), under the output volume and not under deafen;
// - the cues: short sounds held in memory (`cue`), added after the mixer's output volume and
//   limiter, so under neither the volume nor deafen, and in the echo canceller's reference.
//
// Back through rings of their own come the streams the mixer let go of (removed and faded out, or
// refused), to be dropped off the audio thread, once a second of audio the statistics of each
// stream and of the callback itself, and each change of a stream's talking decision. In the
// callback nothing locks, allocates, frees, logs or makes a system call: a stream is only added
// while the mixer has room for it without growing, and taken out only while the ring back has
// room for it.
//
// A stream's sound is the stream's, not its owner's: it plays on its own playout configuration,
// on the mixer's bus (the stream attenuation's gain, after its own and before the output volume),
// outside deafen and outside a person's volume (`set_sender`), and no talking detector reads it.
// It is in the mixer's output, so in the echo canceller's reference, as every stream is.
//
// Sync: after each pull the callback writes every present stream's played time (the sender's
// timestamp its pull started with, and when that plays) into its slot of `PlayedClocks`, the table
// the video presenter reads, microphones included; before each pull each stream's sound takes the
// hold its slot was asked for, a floor under its delay so that it waits for its picture. The
// table's slots are the callback's fixed stream table's, and writing them is atomics only.
//
// Talking: each stream's audio as decoded, before its gain and mute (so a person turned down or
// muted for us is still told), goes through the Electron client's speech level reader and its
// "talking" rule (relative to the noise floor, at least 12, 3 of hysteresis, 250 ms hold), read
// every 40 ms of that stream's audio. A change goes back to the feeder, which tells it per
// sender: a sender talks while any of its streams does. While the output does not run nothing
// plays and nobody talks: each sender told talking is told silent when it stops, and each
// stream's detector tells its decision afresh once it runs again.
//
// The feeder (the one thread that feeds the rings) keeps the set of live sinks and knows where
// each one's stream is: waiting in its own queue for room in the command ring, or handed to the
// ring. What it guarantees:
//
// - While the output is not running (not opened yet, no device, or its device lost) it builds no
//   stream and queues no add: it only keeps the live sinks, their gains and mutes, and drops and
//   counts their packets. Adds still waiting when the output stopped are dropped with their
//   streams. When the output runs again it removes the streams of sinks that left meanwhile and
//   adds a stream for exactly the sinks live then.
// - When the session that made the sinks ends, every stream it has in the playback is removed
//   then, whatever the output's state (`end_session`): the next session's sink ids start again at
//   1, and none of them may meet a stream of the session before.
// - A sink's packets go to the ring only once its add has been handed to the ring; until then
//   they are dropped and counted here. The callback takes commands before packets, and before it
//   drops a packet for a sink it does not know it takes the commands once more, so a packet never
//   overtakes its sink's add; a packet that comes after its sink's remove is dropped.
// - Each packet carries the token of the stream it was queued for, and the callback keeps the token
//   of the stream present under each sink id in a fixed table: a packet whose token is not the
//   present stream's (its session ended while it waited, and the next session's sink has the same
//   id) is dropped and counted (`stale_stream`), never played into the new stream.
// - A remove for a sink whose add still waits in the feeder's queue takes the add back: neither
//   reaches the ring.
// - At most `MAX_STREAMS` streams are out at once (waiting, in the ring, in the mixer, or on their
//   way back), of both kinds together, as many as the mixer and the ring back hold, so the
//   feeder's queue is bounded (`PENDING_LIMIT`) and the ring back always has room. Sinks past
//   that wait, live, for a stream to come back. An add the mixer refuses for want of room comes
//   back, and is made again once a removed stream has come back.
// - The stream bus's gain is kept here while the output does not run, and its latest is handed
//   over, over 10 ms, once it runs again.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use audio_capture_core::{MAX_PULL_FRAMES, StreamEvent};
use pylon_media::{Played, PlayedClocks, ReceivedAudio};
use pylon_voice_capture::{BLOCK, SpeakingActivity, SpeechLevelReader};
use pylon_voice_playout::{Mixer, PlayoutConfig, PlayoutStats, PlayoutStream, Received};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{
    chain::{MonitorBlock, monitor_ring},
    cue::{CueCounts, CueMixer, CueSender, cues},
    program::ProgramTap,
    reference::ReferenceTap,
};

/// The most bytes one packet slot holds: a datagram's worth, as the playout takes at most.
pub const MAX_PACKET: usize = 1500;
/// Packets waiting for the callback: 2.5 s of one 20 ms stream, half a second of five.
const PACKET_SLOTS: usize = 128;
const COMMAND_SLOTS: usize = 64;
/// Streams the mixer holds without growing, removed ones that are still fading out included, and
/// the most the feeder has out at once.
pub const MAX_STREAMS: usize = 32;
/// The most commands the feeder's queue holds: an add or a remove for each stream out, a gain and
/// a mute for each, the master gain, the stream bus's gain and a fresh start of the talking. A
/// gain, mute, master gain, bus gain or fresh start replaces one of its kind still waiting for the
/// same thing.
const PENDING_LIMIT: usize = 3 * MAX_STREAMS + 3;
/// The shortest move of the stream bus's gain, so that it never steps.
const MIN_BUS_RAMP: Duration = Duration::from_millis(10);

/// What kind of stream a sink plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    /// A person's voice: under deafen and the person's volume, read for talking.
    Microphone,
    /// A stream's sound: on the stream bus, outside deafen and the person's volume, never read for
    /// talking, held to its picture.
    StreamAudio,
}
/// The statistics go out once per this many frames of audio pulled: a second.
const REPORT_FRAMES: u64 = 48_000;
const REPORT_SLOTS: usize = 2 * (MAX_STREAMS + 1);
/// Talking changes waiting for the feeder: two for each stream.
const TALK_SLOTS: usize = 2 * MAX_STREAMS;
/// Blocks of a stream's audio between two talking decisions: 40 ms.
const TALK_TICK_BLOCKS: u32 = 4;
/// The monitor's own buffer, in stereo frames: 100 ms. It plays once 20 ms are in, and what is
/// past 60 ms is dropped down to 20 ms again, so the microphone's clock against the output's
/// never makes it lag.
const MONITOR_FRAMES: usize = 4_800;
const MONITOR_START_FRAMES: usize = 960;
const MONITOR_MOST_FRAMES: usize = 2_880;
/// The monitor fades in and out over 10 ms, and a drop in its buffer cross-fades over as long.
const MONITOR_RAMP: usize = 480;
const MONITOR_RAMP_FRAMES: f32 = MONITOR_RAMP as f32;

/// One received packet as it crosses to the audio thread.
struct PacketSlot {
    sink: u64,
    /// The token of the stream the packet is for (0: none): a packet that outlived its stream and
    /// finds another under the same sink id is not that stream's.
    token: u64,
    seq: u16,
    extended_seq: u64,
    timestamp: u32,
    marker: bool,
    arrival: Instant,
    len: u16,
    data: [u8; MAX_PACKET],
}

/// What the network's side tells the mixer. A stream crosses by value, not boxed, so the audio
/// thread never frees the box it came in.
#[allow(clippy::large_enum_variant)]
enum Command {
    /// `token` tells this stream from another made for the same sink.
    Add {
        sink: u64,
        token: u64,
        stream: PlayoutStream,
        gain: f32,
        muted: bool,
        kind: StreamKind,
    },
    Remove(u64),
    Gain(u64, f32),
    Mute(u64, bool),
    Master(f32),
    /// The stream bus's gain, reached from where it is over the ramp.
    Bus {
        gain: f32,
        ramp: Duration,
    },
    /// The feeder told every sender silent while the output did not run: each stream's detector
    /// tells its next decision afresh, a talking one included.
    TalkAfresh,
}

/// Why a stream came back from the callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    /// Removed and faded out: its room in the mixer is free again.
    Removed,
    /// The add was refused: the mixer had no room.
    NoRoom,
    /// The add was refused: the sink was already playing.
    Duplicate,
}

/// A stream on its way back, to be dropped off the audio thread.
struct Released {
    sink: u64,
    token: u64,
    stream: PlayoutStream,
    why: Release,
}

/// A stream's talking decision changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TalkChange {
    token: u64,
    talking: bool,
}

/// Whether the output is running, as its stream's events tell: set by the output's event
/// callback, followed by the feeder.
#[derive(Clone, Default)]
pub struct OutputState(Arc<AtomicBool>);

impl OutputState {
    /// Follows one of the output stream's events: running once opened (or moved to a new
    /// default), not while it has no device, after its device is lost, or after it failed.
    pub fn note(&self, event: &StreamEvent) {
        let running = matches!(
            event,
            StreamEvent::Opened { .. } | StreamEvent::DefaultChanged { .. }
        );
        self.0.store(running, Ordering::Release);
    }

    pub fn running(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// The output was stopped (to open it on another device, or for good): it tells no more
    /// events, so it is not running until a stream tells it open again.
    pub fn stopped(&self) {
        self.0.store(false, Ordering::Release);
    }
}

/// What the callback counted in one second of audio.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CallbackCounts {
    pub pulls: u64,
    pub frames: u64,
    pub min_pull_frames: usize,
    pub max_pull_frames: usize,
    /// From the callback to when its first frame reaches the device, as the OS states it.
    pub min_lead_ms: f64,
    pub max_lead_ms: f64,
    pub mean_lead_ms: f64,
    /// Packets inserted, and dropped for a sink the mixer does not have (unknown or removed).
    pub packets: u64,
    pub unknown_sink: u64,
    /// Dropped for a sink whose stream is not the one the packet was queued for: its session
    /// ended, and the next one's sink has the same id.
    pub stale_stream: u64,
    /// Adds refused: no room, or the sink already playing.
    pub refused: u64,
    /// Statistics that found their ring full.
    pub reports_lost: u64,
    /// Pulls in which the monitor was on and had nothing to play.
    pub monitor_underruns: u64,
    pub cues: CueCounts,
}

/// What comes back from the callback, through the feeder.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    /// A stream's playout statistics, once a second.
    Stream { sink: u64, stats: PlayoutStats },
    /// The callback's own figures, once a second.
    Callback(CallbackCounts),
    /// A sender's talking decision changed: it talks while any of its streams does, and stops
    /// when its last talking stream does or goes.
    Talking { sender: u64, talking: bool },
}

/// One stream's talking detector, in a fixed slot of the callback's table.
struct TalkSlot {
    /// The stream it reads (token 0: none), and whether that stream is fading out of the mixer:
    /// the slot stays taken until the stream is handed back, so its token goes back with it.
    token: u64,
    sink: u64,
    leaving: bool,
    reader: SpeechLevelReader,
    activity: SpeakingActivity,
    block: [f32; BLOCK],
    fill: usize,
    blocks: u32,
    /// The stream's own clock: 10 ms per block of its audio.
    now_ms: f64,
    talking: bool,
}

impl TalkSlot {
    fn new() -> Self {
        TalkSlot {
            token: 0,
            sink: 0,
            leaving: false,
            reader: SpeechLevelReader::new(48_000.0),
            activity: SpeakingActivity::default(),
            block: [0.0; BLOCK],
            fill: 0,
            blocks: 0,
            now_ms: 0.0,
            talking: false,
        }
    }

    /// Starts afresh for the stream with `token`. In place: nothing is allocated.
    fn reset(&mut self, sink: u64, token: u64) {
        self.token = token;
        self.sink = sink;
        self.leaving = false;
        self.reader = SpeechLevelReader::new(48_000.0);
        self.activity = SpeakingActivity::default();
        self.fill = 0;
        self.blocks = 0;
        self.now_ms = 0.0;
        self.talking = false;
    }

    /// Takes a stretch of the stream's decoded stereo; a change of the decision into `ring`.
    fn observe(&mut self, stereo: &[f32], ring: &mut Producer<TalkChange>) {
        for pair in stereo.as_chunks::<2>().0 {
            self.block[self.fill] = (pair[0] + pair[1]) * 0.5;
            self.fill += 1;
            if self.fill < BLOCK {
                continue;
            }
            self.fill = 0;
            self.reader.push(&self.block);
            self.blocks += 1;
            if self.blocks.is_multiple_of(TALK_TICK_BLOCKS) {
                self.now_ms += 40.0;
                let reading = self.reader.read(self.now_ms);
                let talking = self
                    .activity
                    .update(reading.level, reading.raw, self.now_ms);
                // A change that finds the ring full is told at the next tick.
                if talking != self.talking
                    && ring
                        .push(TalkChange {
                            token: self.token,
                            talking,
                        })
                        .is_ok()
                {
                    self.talking = talking;
                }
            }
        }
    }
}

/// Whether the monitor plays: set with the chain's own monitor switch, read by the callback, which
/// fades the monitor out when it goes off rather than playing out what it holds.
#[derive(Clone, Default)]
pub(crate) struct MonitorSwitch(Arc<AtomicBool>);

impl MonitorSwitch {
    pub(crate) fn set(&self, on: bool) {
        self.0.store(on, Ordering::Release);
    }

    fn on(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The monitor on the callback's side: the ring from the chain, a buffer, a fade.
struct MonitorPlayer {
    ring: Consumer<MonitorBlock>,
    /// The chain's end, until it is taken.
    input: Option<Producer<MonitorBlock>>,
    switch: MonitorSwitch,
    fifo: Box<[f32]>,
    read: usize,
    len: usize,
    playing: bool,
    gain: f32,
    /// The last frame played, held while the buffer is dry so the fade has something to fade.
    last: [f32; 2],
    /// What is summed into the mix this pull.
    local: Box<[f32]>,
}

impl MonitorPlayer {
    fn new() -> Self {
        let (input, ring) = monitor_ring();
        MonitorPlayer {
            ring,
            input: Some(input),
            switch: MonitorSwitch::default(),
            fifo: vec![0.0; MONITOR_FRAMES * 2].into_boxed_slice(),
            read: 0,
            len: 0,
            playing: false,
            gain: 0.0,
            last: [0.0; 2],
            local: vec![0.0; MAX_PULL_FRAMES * 2].into_boxed_slice(),
        }
    }

    /// Takes what the chain sent into the buffer. What is past the most it keeps is dropped down
    /// to the start's 20 ms, cross-faded from where it was into where it goes on, so the drop is
    /// no jump; the buffer is never written over before that, so what plays next is still there.
    fn take(&mut self) {
        loop {
            let mut took = false;
            while self.len + BLOCK <= MONITOR_FRAMES {
                let Ok(block) = self.ring.pop() else {
                    break;
                };
                took = true;
                for pair in block.samples.as_chunks::<2>().0 {
                    let at = (self.read + self.len) % MONITOR_FRAMES;
                    self.fifo[at * 2] = pair[0];
                    self.fifo[at * 2 + 1] = pair[1];
                    self.len += 1;
                }
            }
            if self.len > MONITOR_MOST_FRAMES {
                self.skip_to(MONITOR_START_FRAMES);
            }
            if !took {
                return;
            }
        }
    }

    /// Drops all but the newest `keep` frames (at least `MONITOR_RAMP`): the first frames kept
    /// become a cross-fade from the frames that would have played next into themselves.
    fn skip_to(&mut self, keep: usize) {
        let drop = self.len - keep;
        let from = self.read;
        let into = (self.read + drop) % MONITOR_FRAMES;
        for i in 0..MONITOR_RAMP {
            let t = i as f32 / MONITOR_RAMP_FRAMES;
            let (old, new) = (
                ((from + i) % MONITOR_FRAMES) * 2,
                ((into + i) % MONITOR_FRAMES) * 2,
            );
            for c in 0..2 {
                self.fifo[new + c] = self.fifo[old + c] * (1.0 - t) + self.fifo[new + c] * t;
            }
        }
        self.read = into;
        self.len = keep;
    }

    /// The monitor's audio for a pull of `frames`, faded; empty while it has nothing.
    fn pull(&mut self, frames: usize, counts: &mut CallbackCounts) -> &[f32] {
        let on = self.switch.on();
        self.take();
        if !on && self.gain == 0.0 {
            // Off and faded out: nothing it held is played when it is on again.
            self.read = (self.read + self.len) % MONITOR_FRAMES;
            self.len = 0;
            self.playing = false;
            return &[];
        }
        // Dry, it plays again only once the fade-out on the frame held is done: what came
        // meanwhile waits for the start's 20 ms and starts with the fade-in.
        let ready = |player: &Self| {
            on && !player.playing && player.gain == 0.0 && player.len >= MONITOR_START_FRAMES
        };
        if ready(self) {
            self.playing = true;
        }
        if !self.playing && self.gain == 0.0 {
            return &[];
        }
        let frames = frames.min(MAX_PULL_FRAMES);
        let step = 1.0 / MONITOR_RAMP_FRAMES;
        for n in 0..frames {
            if self.playing && self.len == 0 {
                // Dry while on: told once, and it waits to fill again.
                self.playing = false;
                if on {
                    counts.monitor_underruns += 1;
                }
            }
            if ready(self) {
                self.playing = true;
            }
            let target = if on && self.playing { 1.0 } else { 0.0 };
            if self.gain < target {
                self.gain = (self.gain + step).min(1.0);
            } else if self.gain > target {
                self.gain = (self.gain - step).max(0.0);
            }
            if self.playing && self.len > 0 {
                let at = self.read * 2;
                self.last = [self.fifo[at], self.fifo[at + 1]];
                self.read = (self.read + 1) % MONITOR_FRAMES;
                self.len -= 1;
            }
            // Dry, it fades on its last frame held.
            self.local[n * 2] = self.last[0] * self.gain;
            self.local[n * 2 + 1] = self.last[1] * self.gain;
        }
        &self.local[..frames * 2]
    }
}

/// The audio thread's end: the mixer and the rings' far ends. Moved into the pull callback.
pub struct AudioSide {
    mixer: Mixer,
    packets: Consumer<PacketSlot>,
    commands: Consumer<Command>,
    released: Producer<Released>,
    reports: Producer<Report>,
    talk: Producer<TalkChange>,
    output: OutputState,
    counts: CallbackCounts,
    lead_sum_ms: f64,
    frames_since_report: u64,
    /// The token of the stream that is present in the mixer under each sink id: a fixed table, as
    /// large as the mixer, so keeping it takes no allocation. Its talking detector sits at the
    /// same index of `talkers`.
    tokens: [Option<(u64, u64)>; MAX_STREAMS],
    talkers: Box<[TalkSlot]>,
    /// The kind of the stream at each index of `tokens`.
    kinds: [StreamKind; MAX_STREAMS],
    /// Each stream's played time, and its hold, at its index of `tokens`.
    clocks: PlayedClocks,
    monitor: MonitorPlayer,
    cues: CueMixer,
    /// The cues' other end, until it is taken.
    cue_sender: Option<CueSender>,
    /// The continuous sounds that are not the call's, mixed after call processing and before AEC ref.
    program: Option<ProgramTap>,
    /// Wait-free slot installing a new `ProgramTap` from outside the audio callback.
    program_in: Consumer<ProgramTap>,
    /// Wait-free slot returning a displaced or removed `ProgramTap` so the callback never frees it.
    program_out: Producer<ProgramTap>,
    /// Signals the audio callback to move `self.program` into `self.program_out`.
    program_take: Arc<AtomicBool>,
    /// Control end for `ProgramTap` handoff, until taken by `VoiceAudio`.
    program_control: Option<ProgramControl>,
    /// Where what the mixer made goes as the echo canceller's reference, if anywhere.
    tap: Option<ReferenceTap>,
}

/// Off-thread handoff end for installing and reclaiming `ProgramTap` without locking the callback.
pub(crate) struct ProgramControl {
    pub(crate) tx: Producer<ProgramTap>,
    pub(crate) rx: Consumer<ProgramTap>,
    pub(crate) take_requested: Arc<AtomicBool>,
}

/// What became of a packet offered to the mixer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Insert {
    Played,
    /// No stream is present under its sink id (yet, or any more).
    Unknown,
    /// A stream is present under its sink id, but not the one the packet was queued for.
    Stale,
}

/// Where a sink's stream is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    /// Its add waits in the feeder's queue.
    Queued,
    /// Its add is in the ring, or the mixer has it.
    Handed,
}

/// A live sink: whose it is and how it plays.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LiveSink {
    sender: u64,
    gain: f32,
    muted: bool,
    kind: StreamKind,
}

/// The network's end, on the thread that drains the receiving session.
pub struct Feeder {
    packets: Producer<PacketSlot>,
    commands: Producer<Command>,
    /// Commands that found their ring full, in order, tried again before anything else. At most
    /// `PENDING_LIMIT`, and no add while the output is not running.
    pending: VecDeque<Command>,
    released: Consumer<Released>,
    reports: Consumer<Report>,
    talk: Consumer<TalkChange>,
    config: PlayoutConfig,
    /// Gains by sender, applied when the sender's stream is added with `add`.
    gains: HashMap<u64, f32>,
    output: OutputState,
    /// Whether the output was running when last looked at.
    running: bool,
    master: f32,
    /// Every microphone sink's stream silent, the monitor and the streams' sound not.
    deafened: bool,
    /// The stream bus's gain, and whether it changed while the output was not running.
    bus: f32,
    bus_moved: bool,
    /// The sinks to play.
    live: BTreeMap<u64, LiveSink>,
    /// The sinks that have a stream, with its token: live ones, and ones that left while the
    /// output was not running, whose streams are removed once it runs again.
    placed: BTreeMap<u64, (Placed, u64)>,
    next_token: u64,
    /// Each stream's sender and kind, by token, until the stream is back.
    senders: BTreeMap<u64, (u64, StreamKind)>,
    /// The table of played times and holds the callback keeps.
    clocks: PlayedClocks,
    /// The streams talking now, by sender.
    talking: BTreeMap<u64, BTreeSet<u64>>,
    /// The senders told silent when the output stopped, for the next `collect`.
    silenced: Vec<Report>,
    /// The output stopped since it last ran: the callback's detectors tell afresh once it runs.
    talk_afresh: bool,
    /// Underruns of the streams there are, by token, as last reported, and of those gone.
    underruns: BTreeMap<u64, u64>,
    underruns_gone: u64,
    /// Streams made and not yet back: at most `MAX_STREAMS`.
    out: usize,
    /// The mixer refused an add for want of room: none is made until a removed stream is back.
    no_room: bool,
    pub counts: FeederCounts,
}

/// Packets the network's side could not hand over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeederCounts {
    pub packets: u64,
    /// The ring was full: the audio thread is far behind.
    pub ring_full: u64,
    /// Longer than a slot.
    pub oversize: u64,
    /// The output was not running (not opened, no device, or its device lost).
    pub not_running: u64,
    /// For a live sink whose add had not reached the ring yet: it waited in the queue, or for
    /// room for one more stream.
    pub before_add: u64,
}

/// The two ends, for a mixer whose master gain starts at `master` and whose senders in `gains`
/// play at their gain when added with `Feeder::add`. Nothing is fed to the mixer until the
/// output runs: tell the output's events to `AudioSide::output_state`.
pub fn playback(
    config: PlayoutConfig,
    master: f32,
    gains: HashMap<u64, f32>,
) -> (Feeder, AudioSide) {
    playback_with(config, master, gains, MAX_STREAMS)
}

/// As `playback`, with a mixer that holds `mixer_streams` without growing.
fn playback_with(
    config: PlayoutConfig,
    master: f32,
    gains: HashMap<u64, f32>,
    mixer_streams: usize,
) -> (Feeder, AudioSide) {
    let (packets, packets_rx) = RingBuffer::new(PACKET_SLOTS);
    let (commands, commands_rx) = RingBuffer::new(COMMAND_SLOTS);
    let (released_tx, released) = RingBuffer::new(MAX_STREAMS);
    let (reports_tx, reports) = RingBuffer::new(REPORT_SLOTS);
    let (talk_tx, talk) = RingBuffer::new(TALK_SLOTS);
    let output = OutputState::default();
    let mut mixer = Mixer::with_capacity(mixer_streams);
    mixer.set_master_gain(master);
    let clocks = PlayedClocks::new(MAX_STREAMS);
    let (cue_sender, cues) = cues();
    let (program_in_tx, program_in_rx) = RingBuffer::new(1);
    let (program_out_tx, program_out_rx) = RingBuffer::new(2);
    let program_take = Arc::new(AtomicBool::new(false));
    let program_control = ProgramControl {
        tx: program_in_tx,
        rx: program_out_rx,
        take_requested: Arc::clone(&program_take),
    };
    let feeder = Feeder {
        packets,
        commands,
        pending: VecDeque::with_capacity(PENDING_LIMIT),
        released,
        reports,
        talk,
        config,
        gains,
        output: output.clone(),
        running: false,
        master,
        deafened: false,
        bus: 1.0,
        bus_moved: false,
        live: BTreeMap::new(),
        placed: BTreeMap::new(),
        next_token: 0,
        senders: BTreeMap::new(),
        clocks: clocks.clone(),
        talking: BTreeMap::new(),
        silenced: Vec::new(),
        talk_afresh: false,
        underruns: BTreeMap::new(),
        underruns_gone: 0,
        out: 0,
        no_room: false,
        counts: FeederCounts::default(),
    };
    (
        feeder,
        AudioSide {
            mixer,
            packets: packets_rx,
            commands: commands_rx,
            released: released_tx,
            reports: reports_tx,
            talk: talk_tx,
            output,
            counts: CallbackCounts::default(),
            lead_sum_ms: 0.0,
            frames_since_report: 0,
            tokens: [None; MAX_STREAMS],
            talkers: (0..MAX_STREAMS).map(|_| TalkSlot::new()).collect(),
            kinds: [StreamKind::Microphone; MAX_STREAMS],
            clocks,
            monitor: MonitorPlayer::new(),
            cues,
            cue_sender: Some(cue_sender),
            program: None,
            program_in: program_in_rx,
            program_out: program_out_tx,
            program_take,
            program_control: Some(program_control),
            tap: None,
        },
    )
}

impl Feeder {
    /// Whether a live sink's stream is silent: muted, or a microphone while deafened.
    fn silent(&self, state: &LiveSink) -> bool {
        state.muted || (self.deafened && state.kind == StreamKind::Microphone)
    }

    /// Follows the output. Stopped: the adds still waiting are dropped with their streams (what
    /// else waits holds nothing and stays in order). Running again: the master gain goes out, and
    /// the stream bus's gain if it changed meanwhile, the streams of sinks that left meanwhile are
    /// removed, those that stayed get their gain and mute again, and the live sinks without a
    /// stream get one.
    fn follow_output(&mut self) {
        let running = self.output.running();
        if running == self.running {
            return;
        }
        self.running = running;
        if !running {
            let (placed, out, senders) = (&mut self.placed, &mut self.out, &mut self.senders);
            self.pending.retain(|command| match command {
                Command::Add { sink, token, .. } => {
                    placed.remove(sink);
                    senders.remove(token);
                    *out -= 1;
                    false
                }
                _ => true,
            });
            // Nothing plays: nobody is told talking meanwhile. What the callback decided before
            // it stopped is not taken.
            while self.talk.pop().is_ok() {}
            self.talk_afresh = true;
            for (sender, _) in std::mem::take(&mut self.talking) {
                self.silenced.push(Report::Talking {
                    sender,
                    talking: false,
                });
            }
            return;
        }
        if std::mem::take(&mut self.talk_afresh) {
            self.push(Command::TalkAfresh);
        }
        self.push(Command::Master(self.master));
        if std::mem::take(&mut self.bus_moved) {
            self.push(Command::Bus {
                gain: self.bus,
                ramp: MIN_BUS_RAMP,
            });
        }
        let left: Vec<u64> = self
            .placed
            .keys()
            .filter(|sink| !self.live.contains_key(sink))
            .copied()
            .collect();
        for sink in left {
            self.placed.remove(&sink);
            self.push(Command::Remove(sink));
        }
        let stayed: Vec<(u64, LiveSink)> = self
            .live
            .iter()
            .filter(|(sink, _)| self.placed.contains_key(sink))
            .map(|(sink, state)| (*sink, *state))
            .collect();
        for (sink, state) in stayed {
            self.push(Command::Gain(sink, state.gain));
            self.push(Command::Mute(sink, self.silent(&state)));
        }
        self.place_waiting();
    }

    /// Queues `command` behind those waiting, then hands over what the ring takes. A gain, mute,
    /// master gain or bus gain replaces one of its kind still waiting for the same thing.
    fn push(&mut self, command: Command) {
        let same = |waiting: &Command| match (waiting, &command) {
            (Command::Gain(a, _), Command::Gain(b, _))
            | (Command::Mute(a, _), Command::Mute(b, _)) => a == b,
            (Command::Master(_), Command::Master(_))
            | (Command::Bus { .. }, Command::Bus { .. })
            | (Command::TalkAfresh, Command::TalkAfresh) => true,
            _ => false,
        };
        match self.pending.iter().position(same) {
            Some(at) => self.pending[at] = command,
            None => self.pending.push_back(command),
        }
        debug_assert!(self.pending.len() <= PENDING_LIMIT);
        self.flush();
    }

    /// Pushes the commands that waited, in order, as far as the ring takes them.
    fn flush(&mut self) {
        while let Some(command) = self.pending.pop_front() {
            let added = match &command {
                Command::Add { sink, token, .. } => Some((*sink, *token)),
                _ => None,
            };
            if let Err(rtrb::PushError::Full(command)) = self.commands.push(command) {
                self.pending.push_front(command);
                return;
            }
            if let Some((sink, token)) = added {
                self.placed.insert(sink, (Placed::Handed, token));
            }
        }
    }

    /// Makes `sink`'s stream, with its decoder, and queues its add. A sink whose stream cannot be
    /// made is no longer live.
    fn make(&mut self, sink: u64) -> Result<(), String> {
        let Some(state) = self.live.get(&sink).copied() else {
            return Ok(());
        };
        let config = match state.kind {
            StreamKind::Microphone => self.config,
            StreamKind::StreamAudio => PlayoutConfig::stream_audio(),
        };
        let stream = match PlayoutStream::new(config) {
            Ok(stream) => stream,
            Err(error) => {
                self.live.remove(&sink);
                return Err(format!("playout stream: {error}"));
            }
        };
        self.out += 1;
        self.next_token += 1;
        let token = self.next_token;
        self.placed.insert(sink, (Placed::Queued, token));
        self.senders.insert(token, (state.sender, state.kind));
        self.push(Command::Add {
            sink,
            token,
            stream,
            gain: state.gain,
            muted: self.silent(&state),
            kind: state.kind,
        });
        Ok(())
    }

    /// Makes streams for the live sinks without one, while the output runs, as many as
    /// `MAX_STREAMS` allows, and none while the mixer is known to be full.
    fn place_waiting(&mut self) {
        if !self.running || self.no_room {
            return;
        }
        let waiting: Vec<u64> = self
            .live
            .keys()
            .filter(|sink| !self.placed.contains_key(sink))
            .copied()
            .collect();
        for sink in waiting {
            if self.out >= MAX_STREAMS {
                return;
            }
            if let Err(error) = self.make(sink) {
                tracing::warn!(sink, "the sink is not played: {error}");
            }
        }
    }

    /// `sink`, which `sender` speaks into, is to be played at the gain given for the sender when
    /// the playback was made (1 if none).
    pub fn add(&mut self, sink: u64, sender: u64) -> Result<(), String> {
        let gain = self.gains.get(&sender).copied().unwrap_or(1.0);
        self.add_with(sink, sender, gain, false)
    }

    /// `sink`, which `sender` speaks into, is to be played at `gain` (0 to 2), silent while
    /// `muted`. While the output runs its stream is made here, with its decoder, and handed to
    /// the mixer, which fades it in; otherwise, or with `MAX_STREAMS` out, once it can be.
    pub fn add_with(
        &mut self,
        sink: u64,
        sender: u64,
        gain: f32,
        muted: bool,
    ) -> Result<(), String> {
        self.add_kind(sink, sender, gain, muted, StreamKind::Microphone)
    }

    /// A stream's sound: played at `gain` (0 to 2) times the bus gain times the master, silent
    /// while `muted`; deafen does not silence it; no talking detector reads it; on its own
    /// playout configuration (`PlayoutConfig::stream_audio()`); held to its picture through the
    /// table. Counts against `MAX_STREAMS` as any stream.
    pub fn add_stream_audio(
        &mut self,
        sink: u64,
        sender: u64,
        gain: f32,
        muted: bool,
    ) -> Result<(), String> {
        self.add_kind(sink, sender, gain, muted, StreamKind::StreamAudio)
    }

    fn add_kind(
        &mut self,
        sink: u64,
        sender: u64,
        gain: f32,
        muted: bool,
        kind: StreamKind,
    ) -> Result<(), String> {
        self.follow_output();
        // A stream's kind is fixed when it is made (its configuration, its place on the bus).
        if let Some((_, token)) = self.placed.get(&sink)
            && self
                .senders
                .get(token)
                .is_some_and(|(_, made)| *made != kind)
        {
            return Err(format!("sink {sink} still has a stream of another kind"));
        }
        let state = LiveSink {
            sender,
            gain,
            muted,
            kind,
        };
        self.live.insert(sink, state);
        // A sink back before its stream was taken out keeps that stream, at its new gain.
        if self.placed.contains_key(&sink) {
            self.restate(sink, Command::Gain(sink, gain));
            self.restate(sink, Command::Mute(sink, self.silent(&state)));
            return Ok(());
        }
        if self.running && !self.no_room && self.out < MAX_STREAMS {
            self.make(sink)?;
        }
        Ok(())
    }

    /// The kind of a live sink.
    pub fn kind_of(&self, sink: u64) -> Option<StreamKind> {
        self.live.get(&sink).map(|state| state.kind)
    }

    /// The stream bus's gain (0 to 1), reached linearly from where it is over `ramp` (at least
    /// 10 ms). Kept while no stream's sound plays; 1 at the start. Only the sound of streams
    /// passes through it.
    pub fn set_stream_bus(&mut self, gain: f32, ramp: Duration) {
        self.follow_output();
        self.bus = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if self.running {
            self.push(Command::Bus {
                gain: self.bus,
                ramp: ramp.max(MIN_BUS_RAMP),
            });
        } else {
            self.bus_moved = true;
        }
    }

    /// The played-time table the callback writes, for the presenter.
    pub fn played_clocks(&self) -> PlayedClocks {
        self.clocks.clone()
    }

    /// The sink's stream fades out; packets for it after this are dropped. One whose add still
    /// waits in the queue is taken back with it.
    pub fn remove(&mut self, sink: u64) {
        self.follow_output();
        self.live.remove(&sink);
        match self.placed.get(&sink).copied() {
            Some((Placed::Queued, token)) => {
                self.pending.retain(
                    |command| !matches!(command, Command::Add { token: t, .. } if *t == token),
                );
                self.placed.remove(&sink);
                self.senders.remove(&token);
                self.out -= 1;
                self.place_waiting();
            }
            Some((Placed::Handed, _)) if self.running => {
                self.placed.remove(&sink);
                self.push(Command::Remove(sink));
            }
            // The output is not running: the stream is removed once it runs again.
            _ => {}
        }
    }

    /// Whether `sink` is live (added and not removed).
    pub fn contains(&self, sink: u64) -> bool {
        self.live.contains_key(&sink)
    }

    /// The sender `sink` was added for, while it is live.
    pub fn sender_of(&self, sink: u64) -> Option<u64> {
        self.live.get(&sink).map(|state| state.sender)
    }

    /// The session whose sinks these are is over. Every stream it has in the playback goes,
    /// whatever the output's state: a new session's sink ids start again at 1, and its sink 1 must
    /// never meet this session's stream for its sink 1 (another sender's decoder and jitter
    /// state). An add still waiting is taken back; a stream handed over is removed by a command
    /// that waits in its ring, even while the output is not running, and is taken before the new
    /// session's adds.
    pub fn end_session(&mut self) {
        self.follow_output();
        self.live.clear();
        for (sink, (placed, token)) in std::mem::take(&mut self.placed) {
            match placed {
                Placed::Queued => {
                    self.pending.retain(
                        |command| !matches!(command, Command::Add { token: t, .. } if *t == token),
                    );
                    self.senders.remove(&token);
                    self.out -= 1;
                }
                Placed::Handed => self.push(Command::Remove(sink)),
            }
        }
    }

    /// Tells the mixer of a live sink's new gain or mute: in its add still waiting, or after it.
    fn restate(&mut self, sink: u64, command: Command) {
        match self.placed.get(&sink).copied() {
            Some((Placed::Queued, token)) => {
                for waiting in &mut self.pending {
                    if let Command::Add {
                        token: t,
                        gain,
                        muted,
                        ..
                    } = waiting
                        && *t == token
                    {
                        match command {
                            Command::Gain(_, value) => *gain = value,
                            Command::Mute(_, value) => *muted = value,
                            _ => {}
                        }
                    }
                }
            }
            Some((Placed::Handed, _)) if self.running => self.push(command),
            _ => {}
        }
    }

    /// A live sink's gain, 0 to 2, reached over 10 ms.
    pub fn set_gain(&mut self, sink: u64, gain: f32) {
        self.follow_output();
        let Some(state) = self.live.get_mut(&sink) else {
            return;
        };
        state.gain = gain;
        self.restate(sink, Command::Gain(sink, gain));
    }

    /// A live sink muted for us, or not, over 10 ms.
    pub fn set_muted(&mut self, sink: u64, muted: bool) {
        self.follow_output();
        let Some(state) = self.live.get_mut(&sink) else {
            return;
        };
        state.muted = muted;
        let state = *state;
        let muted = self.silent(&state);
        self.restate(sink, Command::Mute(sink, muted));
    }

    /// One person's gain and mute for us, applied to every live microphone sink of `sender` (the
    /// fields given; `None` leaves one as it is): the sound of the person's streams is not the
    /// person's. Not kept for sinks added later. How many sinks it reached.
    pub fn set_sender(&mut self, sender: u64, gain: Option<f32>, muted: Option<bool>) -> usize {
        let sinks: Vec<u64> = self
            .live
            .iter()
            .filter(|(_, state)| state.sender == sender && state.kind == StreamKind::Microphone)
            .map(|(sink, _)| *sink)
            .collect();
        for &sink in &sinks {
            if let Some(gain) = gain {
                self.set_gain(sink, gain);
            }
            if let Some(muted) = muted {
                self.set_muted(sink, muted);
            }
        }
        sinks.len()
    }

    /// One person's stream-audio gain and mute for us, applied to every live `StreamAudio` sink
    /// of `sender` (leaving their microphone sinks untouched). Returns how many sinks it reached.
    pub fn set_stream_audio_sender(
        &mut self,
        sender: u64,
        gain: Option<f32>,
        muted: Option<bool>,
    ) -> usize {
        let sinks: Vec<u64> = self
            .live
            .iter()
            .filter(|(_, state)| state.sender == sender && state.kind == StreamKind::StreamAudio)
            .map(|(sink, _)| *sink)
            .collect();
        for &sink in &sinks {
            if let Some(gain) = gain {
                self.set_gain(sink, gain);
            }
            if let Some(muted) = muted {
                self.set_muted(sink, muted);
            }
        }
        sinks.len()
    }

    /// The gain on everything played, the monitor included, 0 to 2, reached over 10 ms.
    pub fn set_master(&mut self, gain: f32) {
        self.follow_output();
        self.master = gain;
        if self.running {
            self.push(Command::Master(gain));
        }
    }

    /// Deafened: every microphone sink's stream goes silent over 10 ms (sinks added meanwhile
    /// start silent); the sound of streams and the monitor still play and the output keeps
    /// running.
    pub fn set_deafened(&mut self, deafened: bool) {
        self.follow_output();
        if deafened == self.deafened {
            return;
        }
        self.deafened = deafened;
        let sinks: Vec<(u64, bool)> = self
            .live
            .iter()
            .filter(|(_, state)| state.kind == StreamKind::Microphone)
            .map(|(sink, state)| (*sink, state.muted || deafened))
            .collect();
        for (sink, muted) in sinks {
            self.restate(sink, Command::Mute(sink, muted));
        }
    }

    /// The output volume and deafen in one.
    pub fn set_output(&mut self, volume: f32, deafened: bool) {
        self.set_master(volume);
        self.set_deafened(deafened);
    }

    /// Times a stream ran dry in speech, every stream's that ever played here, as last reported.
    pub fn underruns(&self) -> u64 {
        self.underruns_gone + self.underruns.values().sum::<u64>()
    }

    /// Copies one received packet into a slot for the audio thread.
    pub fn packet(&mut self, packet: &ReceivedAudio) {
        self.counts.packets += 1;
        self.follow_output();
        self.flush();
        if !self.running {
            self.counts.not_running += 1;
            return;
        }
        let sink = packet.sink.0;
        if self.live.contains_key(&sink)
            && !matches!(self.placed.get(&sink), Some((Placed::Handed, _)))
        {
            // It would overtake its sink's add.
            self.counts.before_add += 1;
            return;
        }
        if packet.data.len() > MAX_PACKET {
            self.counts.oversize += 1;
            return;
        }
        if self.packets.is_full() {
            self.counts.ring_full += 1;
            return;
        }
        let token = self.placed.get(&sink).map_or(0, |(_, token)| *token);
        let mut slot = PacketSlot {
            sink,
            token,
            seq: packet.seq,
            extended_seq: packet.extended_seq,
            timestamp: packet.timestamp,
            marker: packet.marker,
            arrival: packet.arrival,
            len: packet.data.len() as u16,
            data: [0; MAX_PACKET],
        };
        slot.data[..packet.data.len()].copy_from_slice(&packet.data);
        if self.packets.push(slot).is_err() {
            self.counts.ring_full += 1;
        }
    }

    /// A stream's talking changed: the report for its sender, if the sender's own value changed.
    fn talk(&mut self, token: u64, talking: bool) -> Option<Report> {
        let (sender, _) = *self.senders.get(&token)?;
        let streams = self.talking.entry(sender).or_default();
        let before = !streams.is_empty();
        if talking {
            streams.insert(token);
        } else {
            streams.remove(&token);
        }
        let now = !streams.is_empty();
        if streams.is_empty() {
            self.talking.remove(&sender);
        }
        (before != now).then_some(Report::Talking {
            sender,
            talking: now,
        })
    }

    /// Drops the streams the mixer let go of, makes streams for the sinks that waited for one,
    /// and returns what came back: talking changes first, then the statistics. Call it at least
    /// every 40 ms for talking changes to be told on time.
    pub fn collect(&mut self) -> Vec<Report> {
        self.follow_output();
        self.flush();
        let mut reports = std::mem::take(&mut self.silenced);
        while let Ok(change) = self.talk.pop() {
            // A last decision of a callback that was stopping is not taken.
            if self.running {
                reports.extend(self.talk(change.token, change.talking));
            }
        }
        while let Ok(Released {
            sink,
            token,
            stream,
            why,
        }) = self.released.pop()
        {
            tracing::debug!(sink, ?why, "playout stream released");
            // A stream that goes while talking stops talking.
            reports.extend(self.talk(token, false));
            self.senders.remove(&token);
            self.underruns.remove(&token);
            self.underruns_gone += stream.stats().underruns;
            drop(stream);
            self.out -= 1;
            match why {
                Release::Removed => self.no_room = false,
                // Made again once a removed stream is back.
                Release::NoRoom => {
                    if self.placed.get(&sink) == Some(&(Placed::Handed, token)) {
                        self.placed.remove(&sink);
                    }
                    self.no_room = true;
                }
                Release::Duplicate => {}
            }
        }
        self.place_waiting();
        while let Ok(report) = self.reports.pop() {
            if let Report::Stream { sink, stats } = &report
                && let Some((_, token)) = self.placed.get(sink)
            {
                self.underruns.insert(*token, stats.underruns);
            }
            reports.push(report);
        }
        reports
    }
}

impl AudioSide {
    /// What the output's events are to be told to, before this side is moved into the callback:
    /// the feeder feeds the mixer only while the output runs.
    pub fn output_state(&self) -> OutputState {
        self.output.clone()
    }

    /// Hands what the mixer makes, each pull, to `tap` (the echo canceller's reference). Before this
    /// side is moved into the callback.
    pub fn set_reference_tap(&mut self, tap: ReferenceTap) {
        self.tap = Some(tap);
    }

    /// The monitor's input, for the microphone chain, once. Before this side is moved into the
    /// callback.
    pub fn take_monitor_input(&mut self) -> Option<Producer<MonitorBlock>> {
        self.monitor.input.take()
    }

    /// The monitor's switch, set together with the chain's. Before this side is moved into the
    /// callback.
    pub(crate) fn monitor_switch(&self) -> MonitorSwitch {
        self.monitor.switch.clone()
    }

    /// The end that asks for cues, once. Before this side is moved into the callback.
    pub(crate) fn take_cue_sender(&mut self) -> Option<CueSender> {
        self.cue_sender.take()
    }

    /// The control end that hands `ProgramTap` into and back from the callback, once.
    pub(crate) fn take_program_control(&mut self) -> Option<ProgramControl> {
        self.program_control.take()
    }

    /// Takes the newest `ProgramTap` out, installed or on its way in. Called off the audio thread
    /// while no callback holds this side.
    pub(crate) fn take_program(&mut self) -> Option<ProgramTap> {
        // The way in holds one.
        let installed = self.program.take();
        self.program_in.pop().ok().or(installed)
    }

    /// Installs a `ProgramTap` directly for tests driving `AudioSide::pull`.
    #[cfg(test)]
    pub(crate) fn set_program_for_test(&mut self, tap: ProgramTap) {
        self.program = Some(tap);
    }

    /// Hands back every cue, waiting or playing. Called off the audio thread while no callback
    /// holds this side.
    pub(crate) fn drop_cues(&mut self) {
        self.cues.clear();
    }

    /// Drops the packets waiting in the ring, the commands left as they are. Called off the audio
    /// thread while no callback holds this side: what reached the ring while the output was
    /// going would only play late once it runs again. How many were dropped.
    pub fn drop_waiting_packets(&mut self) -> usize {
        let mut dropped = 0;
        while self.packets.pop().is_ok() {
            dropped += 1;
        }
        dropped
    }

    /// Hands a stream back to the feeder, never freeing it here.
    fn release(&mut self, released: Released) {
        if let Err(rtrb::PushError::Full(released)) = self.released.push(released) {
            // Never freed here: kept from being dropped at the cost of its memory.
            std::mem::forget(released);
        }
    }

    /// Takes every command waiting.
    fn take_commands(&mut self) {
        while let Ok(command) = self.commands.pop() {
            match command {
                Command::Add {
                    sink,
                    token,
                    stream,
                    gain,
                    muted,
                    kind,
                } => {
                    let refused = if self.mixer.contains(sink) {
                        Some(Release::Duplicate)
                    } else if !self.mixer.has_room() {
                        Some(Release::NoRoom)
                    } else {
                        None
                    };
                    if let Some(why) = refused {
                        self.counts.refused += 1;
                        // Back to be dropped off this thread, and told why. The feeder never has
                        // more streams out than the ring back holds, so it has room.
                        self.release(Released {
                            sink,
                            token,
                            stream,
                            why,
                        });
                        continue;
                    }
                    // Its id is free and the mixer has room, so it is taken; were it handed back,
                    // its box would be freed here, so it is forgotten instead. It starts at its
                    // gain and mute, under its fade in; a stream's sound on the bus.
                    let added = match kind {
                        StreamKind::Microphone => self.mixer.add_at(sink, stream, gain, muted),
                        StreamKind::StreamAudio => self.mixer.add_on_bus(sink, stream, gain, muted),
                    };
                    match added {
                        Ok(()) => self.note_added(sink, token, kind),
                        Err(stream) => std::mem::forget(stream),
                    }
                }
                Command::TalkAfresh => {
                    // What each detector heard and held from before the output stopped is not
                    // decided on again: each starts as for a new stream, in place.
                    for slot in self.talkers.iter_mut() {
                        let leaving = slot.leaving;
                        slot.reset(slot.sink, slot.token);
                        slot.leaving = leaving;
                    }
                }
                Command::Remove(sink) => {
                    self.mixer.remove(sink);
                    self.note_removed(sink);
                }
                Command::Gain(sink, gain) => {
                    self.mixer.set_gain(sink, gain);
                }
                Command::Mute(sink, muted) => {
                    self.mixer.set_muted(sink, muted);
                }
                Command::Master(gain) => self.mixer.set_master_gain(gain),
                Command::Bus { gain, ramp } => self.mixer.set_bus_gain(gain, ramp),
            }
        }
    }

    /// Records the stream added under `sink`, its talking detector started afresh in a slot no
    /// stream holds, a leaving one included.
    fn note_added(&mut self, sink: u64, token: u64, kind: StreamKind) {
        let free =
            (0..MAX_STREAMS).find(|&at| self.tokens[at].is_none() && !self.talkers[at].leaving);
        if let Some(at) = free {
            self.tokens[at] = Some((sink, token));
            self.kinds[at] = kind;
            self.talkers[at].reset(sink, token);
        }
    }

    /// Forgets the stream under `sink`: it is leaving. Its detector's slot keeps its token until
    /// the stream is handed back. Its played time goes from the table, and with it any hold.
    fn note_removed(&mut self, sink: u64) {
        for (at, (entry, slot)) in self
            .tokens
            .iter_mut()
            .zip(self.talkers.iter_mut())
            .enumerate()
        {
            if matches!(entry, Some((id, _)) if *id == sink) {
                *entry = None;
                slot.leaving = true;
                self.clocks.clear(at);
            }
        }
    }

    /// The token of the stream under `sink` that has faded out, its detector's slot freed.
    fn leaving_token(&mut self, sink: u64) -> u64 {
        match self
            .talkers
            .iter_mut()
            .find(|slot| slot.leaving && slot.sink == sink)
        {
            Some(slot) => {
                slot.leaving = false;
                std::mem::replace(&mut slot.token, 0)
            }
            None => 0,
        }
    }

    /// Puts the packet into its sink's stream, if the stream there is the one it was queued for.
    fn insert(&mut self, slot: &PacketSlot) -> Insert {
        let present = self
            .tokens
            .iter()
            .flatten()
            .find(|(sink, _)| *sink == slot.sink);
        match present {
            Some((_, token)) if *token != slot.token => return Insert::Stale,
            Some(_) => {}
            None => return Insert::Unknown,
        }
        let received = Received {
            sink: slot.sink,
            seq: slot.seq,
            extended_seq: Some(slot.extended_seq),
            timestamp: slot.timestamp,
            marker: slot.marker,
            audio_level: None,
            arrival: slot.arrival,
            data: &slot.data[..usize::from(slot.len)],
        };
        if self.mixer.insert_received(&received).is_some() {
            Insert::Played
        } else {
            Insert::Unknown
        }
    }

    /// One pull of the device: `out` (interleaved stereo, zeroed) to fill, its first frame
    /// reaching the device at `play_time`, the callback running at `now`.
    pub fn pull(&mut self, out: &mut [f32], play_time: Instant, now: Instant) {
        self.take_commands();
        while let Ok(slot) = self.packets.pop() {
            let mut inserted = self.insert(&slot);
            if inserted != Insert::Played {
                // Its sink's add, or the remove of the stream before it, may have come after the
                // commands were taken.
                self.take_commands();
                inserted = self.insert(&slot);
            }
            match inserted {
                Insert::Played => self.counts.packets += 1,
                Insert::Unknown => self.counts.unknown_sink += 1,
                Insert::Stale => self.counts.stale_stream += 1,
            }
        }
        let AudioSide {
            mixer,
            monitor,
            counts,
            tokens,
            talkers,
            talk,
            kinds,
            clocks,
            ..
        } = self;
        // Each stream's sound takes the hold its picture asked for before it is pulled.
        for (at, entry) in tokens.iter().enumerate() {
            if let Some((sink, _)) = entry
                && kinds[at] == StreamKind::StreamAudio
                && let Some(stream) = mixer.stream_mut(*sink)
            {
                stream.set_hold(clocks.held(at));
            }
        }
        let local = monitor.pull(out.len() / 2, counts);
        mixer.pull_with(out, play_time, now, local, &mut |id, samples| {
            // Only voices are read for talking: a stream's sound is not its owner talking.
            if let Some(at) = tokens
                .iter()
                .position(|entry| matches!(entry, Some((sink, _)) if *sink == id))
                && kinds[at] == StreamKind::Microphone
            {
                talkers[at].observe(samples, talk);
            }
        });
        // What each stream plays now, for the pictures that follow it.
        for (at, entry) in tokens.iter().enumerate() {
            if let Some((sink, _)) = entry {
                let played = mixer.stream(*sink).and_then(|stream| {
                    let played = stream.played()?;
                    let delay_ms = stream.stats().current_delay_ms;
                    let delay = if delay_ms.is_finite() && delay_ms > 0.0 {
                        Duration::from_micros((f64::from(delay_ms) * 1000.0).round() as u64)
                    } else {
                        Duration::ZERO
                    };
                    Some(Played {
                        rtp_time: played.timestamp,
                        plays_at: played.plays_at,
                        delay,
                    })
                });
                clocks.publish(at, *sink, played);
            }
        }
        // After the output volume, before the reference is taken.
        let cues_play = self.cues.mix(out, now, &mut self.counts.cues);
        if let Ok(new_tap) = self.program_in.pop()
            && let Some(old_tap) = self.program.replace(new_tap)
            && let Err(rtrb::PushError::Full(old_tap)) = self.program_out.push(old_tap)
        {
            // Never drop a tap on the audio thread; leak instead if the return ring is full.
            std::mem::forget(old_tap);
        }
        if self.program_take.swap(false, Ordering::AcqRel)
            && let Some(old_tap) = self.program.take()
            && let Err(rtrb::PushError::Full(old_tap)) = self.program_out.push(old_tap)
        {
            std::mem::forget(old_tap);
        }
        if let Some(program) = &mut self.program {
            program.mix_into(out);
        }
        if cues_play {
            // The limiter has done its work before: what the device would cut off is cut here, so
            // the echo canceller's reference is what is heard. Only now that all is added: what is
            // past full scale by the cues alone may not be with a source on top.
            for sample in out.iter_mut() {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
        if let Some(tap) = &mut self.tap {
            tap.take(out, play_time);
        }
        while !self.released.is_full() {
            let Some((sink, stream)) = self.mixer.take_removed() else {
                break;
            };
            let token = self.leaving_token(sink);
            self.release(Released {
                sink,
                token,
                stream,
                why: Release::Removed,
            });
        }
        self.count(out.len() / 2, play_time.saturating_duration_since(now));
    }

    fn count(&mut self, frames: usize, lead: Duration) {
        let lead_ms = lead.as_secs_f64() * 1000.0;
        let counts = &mut self.counts;
        if counts.pulls == 0 {
            counts.min_pull_frames = frames;
            counts.min_lead_ms = lead_ms;
        }
        counts.pulls += 1;
        counts.frames += frames as u64;
        counts.min_pull_frames = counts.min_pull_frames.min(frames);
        counts.max_pull_frames = counts.max_pull_frames.max(frames);
        counts.min_lead_ms = counts.min_lead_ms.min(lead_ms);
        counts.max_lead_ms = counts.max_lead_ms.max(lead_ms);
        self.lead_sum_ms += lead_ms;
        self.frames_since_report += frames as u64;
        if self.frames_since_report >= REPORT_FRAMES {
            self.frames_since_report = 0;
            self.report();
        }
    }

    /// The second's statistics into their ring; what does not fit is counted as lost.
    fn report(&mut self) {
        for sink in self.mixer.ids() {
            let Some(stream) = self.mixer.stream(sink) else {
                continue;
            };
            if self
                .reports
                .push(Report::Stream {
                    sink,
                    stats: stream.stats(),
                })
                .is_err()
            {
                self.counts.reports_lost += 1;
            }
        }
        let mut counts = self.counts;
        counts.mean_lead_ms = self.lead_sum_ms / counts.pulls.max(1) as f64;
        if self.reports.push(Report::Callback(counts)).is_ok() {
            self.counts = CallbackCounts {
                reports_lost: 0,
                ..CallbackCounts::default()
            };
        } else {
            self.counts = CallbackCounts {
                reports_lost: counts.reports_lost + 1,
                ..CallbackCounts::default()
            };
        }
        self.lead_sum_ms = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
        ffi::c_int,
        ptr::NonNull,
        sync::atomic::Ordering,
    };

    use opusic_sys as sys;
    use pylon_media::SinkId;

    use super::*;
    use crate::cue::CueClip;

    // ─── A counting allocator, for the callback's path ─────────────

    struct Counting;

    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
        /// By thread: another test's, running beside it, are not counted.
        static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    }

    fn note() {
        if WATCHING.with(Cell::get) {
            ALLOCATIONS.with(|count| count.set(count.get() + 1));
        }
    }

    // SAFETY: every call goes on to the system allocator unchanged.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note();
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            note();
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            note();
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            note();
            unsafe { System.realloc(ptr, layout, size) }
        }
    }

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    /// Runs `f` and counts what this thread allocated or freed meanwhile.
    fn watched<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = ALLOCATIONS.with(Cell::get);
        WATCHING.with(|w| w.set(true));
        let result = f();
        WATCHING.with(|w| w.set(false));
        (result, ALLOCATIONS.with(Cell::get) - before)
    }

    // ─── Opus packets ──────────────────────────────────────────────

    /// A mono voice encoder as a microphone's, 20 ms frames.
    struct Encoder(NonNull<sys::OpusEncoder>);

    impl Encoder {
        fn new(dtx: bool) -> Self {
            let mut error: c_int = 0;
            // SAFETY: libopus allocates the state and writes `error`.
            let raw = unsafe {
                sys::opus_encoder_create(48_000, 1, sys::OPUS_APPLICATION_VOIP, &mut error)
            };
            assert_eq!(error, sys::OPUS_OK);
            let raw = NonNull::new(raw).unwrap();
            // SAFETY: setter requests with their integer argument on a live encoder.
            unsafe {
                sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_BITRATE_REQUEST, 64_000 as c_int);
                sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_INBAND_FEC_REQUEST, 1 as c_int);
                sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_DTX_REQUEST, c_int::from(dtx));
            }
            Encoder(raw)
        }

        fn encode(&mut self, pcm: &[f32]) -> Vec<u8> {
            let mut out = vec![0u8; 1500];
            // SAFETY: one 960 sample frame in, room for 1500 bytes out.
            let len = unsafe {
                sys::opus_encode_float(self.0.as_ptr(), pcm.as_ptr(), 960, out.as_mut_ptr(), 1500)
            };
            assert!(len > 0);
            out.truncate(len as usize);
            out
        }
    }

    impl Drop for Encoder {
        fn drop(&mut self) {
            // SAFETY: made by opus_encoder_create, destroyed once.
            unsafe { sys::opus_encoder_destroy(self.0.as_ptr()) };
        }
    }

    /// A tone of `hz` at `amplitude`, `seconds` long, as one packet per 20 ms; silent for the
    /// stretches in `quiet` (in frames), where DTX sends only its first packet.
    fn tone_packets(
        hz: f32,
        amplitude: f32,
        frames: usize,
        quiet: impl Fn(usize) -> bool,
    ) -> Vec<Option<Vec<u8>>> {
        let mut encoder = Encoder::new(true);
        let mut in_dtx = false;
        (0..frames)
            .map(|n| {
                let pcm: Vec<f32> = (n * 960..(n + 1) * 960)
                    .map(|i| {
                        if quiet(n) {
                            0.0
                        } else {
                            (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin() * amplitude
                        }
                    })
                    .collect();
                let packet = encoder.encode(&pcm);
                // Only the first header-only packet of a silence is sent, as a microphone's.
                let dtx = packet.len() <= 2;
                let sent = !(dtx && in_dtx);
                in_dtx = dtx;
                sent.then_some(packet)
            })
            .collect()
    }

    fn received(sink: u64, frame: usize, data: Vec<u8>, arrival: Instant) -> ReceivedAudio {
        ReceivedAudio {
            sink: SinkId(sink),
            seq: frame as u16,
            extended_seq: 70_000 + frame as u64,
            timestamp: (frame * 960) as u32,
            marker: false,
            audio_level: None,
            arrival,
            data,
        }
    }

    /// The two ends with the output running, as once its stream has opened.
    fn playing(master: f32, gains: HashMap<u64, f32>) -> (Feeder, AudioSide) {
        playing_with(master, gains, MAX_STREAMS)
    }

    /// As `playing`, with a mixer that holds `mixer_streams` without growing.
    fn playing_with(
        master: f32,
        gains: HashMap<u64, f32>,
        mixer_streams: usize,
    ) -> (Feeder, AudioSide) {
        let (feeder, side) = playback_with(PlayoutConfig::default(), master, gains, mixer_streams);
        side.output_state().note(&opened());
        (feeder, side)
    }

    fn opened() -> StreamEvent {
        StreamEvent::Opened {
            device_id: "speaker".into(),
        }
    }

    /// Pulls `n` 10 ms blocks of silence-filled output, collecting on the feeder's side after
    /// each, from `*at` ms on.
    fn run(feeder: &mut Feeder, side: &mut AudioSide, clock: &Clock, at: &mut f64, n: usize) {
        let mut out = vec![0f32; 960];
        for _ in 0..n {
            out.fill(0.0);
            side.pull(&mut out, clock.at(*at + 20.0), clock.at(*at));
            feeder.collect();
            *at += 10.0;
        }
    }

    fn mixer_ids(side: &AudioSide) -> Vec<u64> {
        let mut ids: Vec<u64> = side.mixer.ids().collect();
        ids.sort_unstable();
        ids
    }

    /// A clock that moves only when told: the packets' arrivals and the pulls' play times.
    struct Clock(Instant);

    impl Clock {
        fn at(&self, ms: f64) -> Instant {
            self.0 + Duration::from_secs_f64(ms / 1000.0)
        }
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    /// The amplitude of `hz` in `samples` (one channel), by the Goertzel sum.
    fn tone_level(samples: &[f32], hz: f32) -> f32 {
        let w = std::f64::consts::TAU * f64::from(hz) / 48_000.0;
        let (mut s1, mut s2) = (0f64, 0f64);
        for x in samples {
            let s = f64::from(*x) + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        let power = s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
        (2.0 * power.max(0.0).sqrt() / samples.len() as f64) as f32
    }

    // ─── The tests ─────────────────────────────────────────────────

    #[test]
    fn two_streams_play_mixed_each_at_its_gain_and_a_removed_one_fades_and_comes_back() {
        let gains = HashMap::from([(200, 0.5)]);
        let (mut feeder, mut side) = playing(1.0, gains);
        let clock = Clock(Instant::now());
        // Two senders: 440 Hz at 0.4 from sender 100, 1000 Hz at 0.4 from sender 200 (played at
        // half gain).
        let a = tone_packets(440.0, 0.4, 200, |_| false);
        let b = tone_packets(1000.0, 0.4, 200, |_| false);
        feeder.add(1, 100).unwrap();
        feeder.add(2, 200).unwrap();
        let mut out = vec![0f32; 480 * 2];
        let mut played = Vec::new();
        // 4 s of 10 ms pulls; packets come 20 ms after they are due, every 20 ms.
        for pull in 0..400 {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 && pull / 2 < 200 {
                let frame = pull / 2;
                for (sink, packets) in [(1, &a), (2, &b)] {
                    if let Some(data) = &packets[frame] {
                        feeder.packet(&received(sink, frame, data.clone(), clock.at(now)));
                    }
                }
            }
            if pull == 300 {
                feeder.remove(2);
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            played.extend(out.chunks(2).map(|pair| pair[0]));
        }
        // Between 1 s and 2.9 s both tones play at once: 440 Hz at 0.4, 1 kHz at 0.2.
        let both = &played[48_000..139_200];
        let (low, high) = (tone_level(both, 440.0), tone_level(both, 1000.0));
        assert!((low - 0.4).abs() < 0.04, "440 Hz at {low}");
        assert!((high - 0.2).abs() < 0.03, "1 kHz at {high}");
        // After the remove and its fade only the first remains.
        let after = &played[150_000..190_000];
        assert!(
            tone_level(after, 1000.0) < 0.01,
            "{}",
            tone_level(after, 1000.0)
        );
        assert!((tone_level(after, 440.0) - 0.4).abs() < 0.04);
        // The removed stream came back to be dropped here, with the statistics.
        let reports = feeder.collect();
        let callbacks: Vec<&CallbackCounts> = reports
            .iter()
            .filter_map(|r| {
                if let Report::Callback(c) = r {
                    Some(c)
                } else {
                    None
                }
            })
            .collect();
        assert!(callbacks.len() >= 3, "{}", callbacks.len());
        assert!(callbacks.iter().all(|c| c.pulls == 100
            && c.frames == 48_000
            && c.max_pull_frames == 480
            && (c.mean_lead_ms - 20.0).abs() < 0.01));
        // The second sender's packets after its remove (frames 150 to 199) were dropped and counted.
        assert_eq!(callbacks.iter().map(|c| c.unknown_sink).sum::<u64>(), 50);
        let streams: Vec<u64> = reports
            .iter()
            .filter_map(|r| {
                if let Report::Stream { sink, .. } = r {
                    Some(*sink)
                } else {
                    None
                }
            })
            .collect();
        assert!(streams.contains(&1) && streams.contains(&2));
        assert!(!side.mixer.contains(2));
        assert_eq!(
            feeder.counts,
            FeederCounts {
                packets: 400,
                ..FeederCounts::default()
            }
        );
    }

    #[test]
    fn the_master_gain_given_at_the_start_applies_from_the_first_pull() {
        let (mut feeder, mut side) = playing(0.05, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.5, 150, |_| false);
        feeder.add(1, 100).unwrap();
        let mut out = vec![0f32; 960];
        let mut played = Vec::new();
        for pull in 0..300 {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 {
                let frame = pull / 2;
                if let Some(data) = &packets[frame] {
                    feeder.packet(&received(1, frame, data.clone(), clock.at(now)));
                }
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            played.extend(out.chunks(2).map(|pair| pair[0]));
        }
        let level = tone_level(&played[48_000..120_000], 440.0);
        assert!((level - 0.025).abs() < 0.004, "{level}");
    }

    #[test]
    fn packets_for_a_sink_never_added_or_already_removed_are_dropped_and_counted() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.4, 10, |_| false);
        let mut out = vec![0f32; 960];
        feeder.packet(&received(9, 0, packets[0].clone().unwrap(), clock.at(0.0)));
        feeder.add(1, 100).unwrap();
        feeder.packet(&received(1, 0, packets[0].clone().unwrap(), clock.at(0.0)));
        side.pull(&mut out, clock.at(20.0), clock.at(0.0));
        feeder.remove(1);
        feeder.packet(&received(1, 1, packets[1].clone().unwrap(), clock.at(20.0)));
        side.pull(&mut out, clock.at(30.0), clock.at(10.0));
        assert_eq!(side.counts.packets, 1);
        assert_eq!(side.counts.unknown_sink, 2);
        // A packet longer than a slot never crosses.
        feeder.packet(&received(1, 2, vec![0xf8; MAX_PACKET + 1], clock.at(40.0)));
        assert_eq!(feeder.counts.oversize, 1);
    }

    #[test]
    fn a_packet_that_comes_after_the_callback_took_the_commands_finds_its_add_on_a_second_look() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.4, 2, |_| false);
        // The callback takes the commands (none yet), then the add and a packet arrive before it
        // takes the packets: the packet finds the add on the second look.
        side.take_commands();
        feeder.add(1, 100).unwrap();
        feeder.packet(&received(1, 0, packets[0].clone().unwrap(), clock.at(0.0)));
        let slot = side.packets.pop().unwrap();
        assert_eq!(side.insert(&slot), Insert::Unknown);
        side.take_commands();
        assert_eq!(side.insert(&slot), Insert::Played);
        // Through `pull` the same: counted as played.
        feeder.packet(&received(1, 1, packets[1].clone().unwrap(), clock.at(20.0)));
        let mut out = vec![0f32; 960];
        side.pull(&mut out, clock.at(40.0), clock.at(20.0));
        assert_eq!((side.counts.packets, side.counts.unknown_sink), (1, 0));
    }

    #[test]
    fn the_callback_hands_back_an_add_it_refuses_saying_why() {
        let (mut feeder, mut side) = playing_with(1.0, HashMap::new(), 1);
        let clock = Clock(Instant::now());
        let mut out = vec![0f32; 960];
        feeder.add(1, 1).unwrap();
        side.pull(&mut out, clock.at(20.0), clock.at(0.0));
        assert!(side.mixer.contains(1));
        // No room for another; the same sink twice. The feeder never sends the second, so it is
        // put in the ring here, a stream it counts as out.
        feeder.add(2, 2).unwrap();
        let stream = PlayoutStream::new(PlayoutConfig::default()).unwrap();
        feeder.out += 1;
        assert!(
            feeder
                .commands
                .push(Command::Add {
                    sink: 1,
                    token: 99,
                    stream,
                    gain: 1.0,
                    muted: false,
                    kind: StreamKind::Microphone,
                })
                .is_ok()
        );
        side.pull(&mut out, clock.at(30.0), clock.at(10.0));
        assert_eq!(side.counts.refused, 2);
        let mut why = Vec::new();
        while let Ok(released) = feeder.released.pop() {
            why.push((released.sink, released.token, released.why));
        }
        assert!(matches!(
            why[..],
            [(2, _, Release::NoRoom), (1, 99, Release::Duplicate)]
        ));
    }

    #[test]
    fn commands_that_find_their_ring_full_wait_in_their_order_and_all_reach_the_mixer() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        feeder.add(1, 100).unwrap();
        // The ring fills with the add and gains; one more gain waits, and later ones replace it.
        for n in 0..COMMAND_SLOTS * 2 {
            feeder.set_gain(1, (n % 3) as f32 * 0.5);
        }
        feeder.set_muted(1, true);
        // The sink leaves and comes back: its new stream's add must come after the remove, or
        // the mixer would refuse it as a sink already playing. Its gain goes in its add.
        feeder.remove(1);
        feeder.add(1, 100).unwrap();
        feeder.set_gain(1, 0.25);
        let kinds: Vec<&str> = feeder
            .pending
            .iter()
            .map(|command| match command {
                Command::Add { gain, .. } => {
                    assert_eq!(*gain, 0.25);
                    "add"
                }
                Command::Remove(_) => "remove",
                Command::Gain(..) => "gain",
                Command::Mute(..) => "mute",
                Command::Master(_) => "master",
                Command::Bus { .. } => "bus",
                Command::TalkAfresh => "talk",
            })
            .collect();
        assert_eq!(kinds, ["gain", "mute", "remove", "add"]);
        let mut at = 0.0;
        run(&mut feeder, &mut side, &clock, &mut at, 4);
        assert!(feeder.pending.is_empty());
        assert_eq!(side.counts.refused, 0);
        assert_eq!(mixer_ids(&side), [1]);
        // The first stream came back once faded out: one stream out.
        assert_eq!(feeder.out, 1);
    }

    #[test]
    fn packets_for_a_sink_whose_add_waits_for_the_ring_are_held_back_not_lost_as_unknown() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.4, 6, |_| false);
        // The command ring fills before the callback runs: sink 1's add and its gains.
        feeder.add(1, 100).unwrap();
        for n in 0..COMMAND_SLOTS {
            feeder.set_gain(1, 0.5 + n as f32 * 0.001);
        }
        assert!(feeder.commands.is_full());
        // Sink 2's add waits in the feeder's queue, and its first packets come meanwhile.
        feeder.add(2, 200).unwrap();
        assert!(matches!(feeder.placed.get(&2), Some((Placed::Queued, _))));
        let packet = |frame: usize| {
            received(
                2,
                frame,
                packets[frame].clone().unwrap(),
                clock.at(frame as f64 * 20.0),
            )
        };
        for frame in 0..3 {
            feeder.packet(&packet(frame));
        }
        assert_eq!(feeder.counts.before_add, 3);
        let mut at = 0.0;
        run(&mut feeder, &mut side, &clock, &mut at, 1);
        assert_eq!(side.counts.unknown_sink, 0);
        // Its add has gone over: from now on its packets play.
        for frame in 3..6 {
            feeder.packet(&packet(frame));
        }
        run(&mut feeder, &mut side, &clock, &mut at, 1);
        assert!(side.mixer.contains(2));
        assert_eq!((side.counts.packets, side.counts.unknown_sink), (3, 0));
        assert_eq!(feeder.counts.before_add, 3);
    }

    #[test]
    fn a_remove_while_its_sinks_add_waits_in_the_queue_takes_the_add_back() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        feeder.add(1, 100).unwrap();
        for n in 0..COMMAND_SLOTS {
            feeder.set_gain(1, 0.5 + n as f32 * 0.001);
        }
        feeder.add(2, 200).unwrap();
        assert_eq!(feeder.out, 2);
        feeder.remove(2);
        // Neither its add nor a remove is left to reach the ring.
        assert!(
            !feeder.pending.iter().any(|command| matches!(
                command,
                Command::Add { sink: 2, .. } | Command::Remove(2)
            ))
        );
        assert_eq!(feeder.out, 1);
        assert!(!feeder.placed.contains_key(&2));
        let mut at = 0.0;
        run(&mut feeder, &mut side, &clock, &mut at, 3);
        assert_eq!(mixer_ids(&side), [1]);
        assert_eq!(side.counts.refused, 0);
        assert!(feeder.pending.is_empty());
    }

    #[test]
    fn while_the_output_is_not_running_no_stream_is_made_and_nothing_queued() {
        let (mut feeder, side) = playback(PlayoutConfig::default(), 1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.4, 1, |_| false);
        // Not opened yet: sinks come with their packets, gains and the master gain change.
        for sink in 0..200 {
            feeder.add(sink, sink).unwrap();
            feeder.packet(&received(
                sink,
                0,
                packets[0].clone().unwrap(),
                clock.at(0.0),
            ));
            feeder.set_gain(sink, 0.5);
        }
        feeder.set_master(0.7);
        feeder.collect();
        assert!(feeder.pending.is_empty());
        assert!(feeder.commands.slots() == COMMAND_SLOTS && feeder.packets.slots() == PACKET_SLOTS);
        assert_eq!(feeder.out, 0);
        assert_eq!(feeder.counts.not_running, 200);
        assert_eq!(feeder.live.len(), 200);
        for sink in 10..200 {
            feeder.remove(sink);
        }
        assert!(feeder.pending.is_empty() && feeder.commands.slots() == COMMAND_SLOTS);
        // It opens: the master gain and a stream for each of the ten live sinks go over.
        side.output_state().note(&opened());
        feeder.collect();
        assert_eq!(feeder.out, 10);
        assert_eq!(feeder.commands.slots(), COMMAND_SLOTS - 11);
        // Before the callback ever runs the ring fills, five more sinks' adds wait, and the
        // device is lost: the waiting adds go with their streams.
        while !feeder.commands.is_full() {
            feeder.set_gain(0, 0.4);
        }
        for sink in 300..305 {
            feeder.add(sink, sink).unwrap();
        }
        assert_eq!(feeder.out, 15);
        side.output_state().note(&StreamEvent::DeviceLost {
            device_id: "speaker".into(),
        });
        feeder.collect();
        assert_eq!(feeder.out, 10);
        assert!(
            !feeder
                .pending
                .iter()
                .any(|command| matches!(command, Command::Add { .. }))
        );
        // Lost, nothing more is made or queued, whatever comes and goes.
        let waiting = feeder.pending.len();
        for sink in 400..600 {
            feeder.add(sink, sink).unwrap();
            feeder.set_gain(sink, 0.3);
            feeder.remove(sink);
        }
        for sink in 0..10 {
            feeder.remove(sink);
        }
        feeder.set_master(0.2);
        feeder.collect();
        assert_eq!(feeder.pending.len(), waiting);
        assert_eq!(feeder.out, 10);
    }

    #[test]
    fn a_new_sessions_sink_never_meets_the_stream_of_the_session_before_even_with_the_output_down()
    {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let mut at = 0.0;
        let packets = tone_packets(440.0, 0.4, 5, |_| false);
        // The first session's sink 1 plays its sender's packets.
        feeder.add(1, 200).unwrap();
        for (frame, packet) in packets.into_iter().enumerate() {
            feeder.packet(&received(1, frame, packet.unwrap(), clock.at(at)));
            run(&mut feeder, &mut side, &clock, &mut at, 2);
        }
        let played = |side: &AudioSide| side.mixer.stream(1).unwrap().stats().packets_received;
        assert_eq!(played(&side), 5);
        // The output goes; the session ends meanwhile, and the next one's sink 1, another
        // sender's, comes before the output is back.
        side.output_state().note(&StreamEvent::NoDevice);
        feeder.collect();
        feeder.end_session();
        feeder.add(1, 300).unwrap();
        side.output_state().note(&opened());
        feeder.collect();
        run(&mut feeder, &mut side, &clock, &mut at, 2);
        // Sink 1 is a new stream, which has had none of the old one's packets.
        assert_eq!(mixer_ids(&side), [1]);
        assert_eq!(played(&side), 0);
        assert_eq!(side.counts.refused, 0);
        // The old one faded out and came back to be dropped: one stream out.
        run(&mut feeder, &mut side, &clock, &mut at, 5);
        assert_eq!(feeder.out, 1);
        // A session ending while an add still waits in the queue takes the add back.
        while !feeder.commands.is_full() {
            feeder.set_gain(1, 0.4);
        }
        feeder.add(2, 400).unwrap();
        assert_eq!(feeder.out, 2);
        feeder.end_session();
        assert_eq!(feeder.out, 1);
        assert!(
            !feeder
                .pending
                .iter()
                .any(|command| matches!(command, Command::Add { .. }))
        );
    }

    #[test]
    fn packets_of_an_ended_session_still_waiting_for_the_callback_do_not_reach_the_next_sessions_stream()
     {
        // The output is up, but the callback has not pulled since: the first session's packets
        // wait in their ring while its sink is removed and the next session's sink 1 is added.
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.4, 6, |_| false);
        feeder.add(1, 100).unwrap();
        for (frame, packet) in packets.iter().take(3).enumerate() {
            feeder.packet(&received(
                1,
                frame,
                packet.clone().unwrap(),
                clock.at(frame as f64 * 20.0),
            ));
        }
        feeder.end_session();
        feeder.add(1, 200).unwrap();
        feeder.packet(&received(1, 3, packets[3].clone().unwrap(), clock.at(60.0)));
        let mut out = vec![0f32; 960];
        side.pull(&mut out, clock.at(80.0), clock.at(60.0));
        // Only the second session's packet reached its stream; the others are counted.
        assert_eq!(side.mixer.stream(1).unwrap().stats().packets_received, 1);
        assert_eq!(side.counts.stale_stream, 3);
        assert_eq!((side.counts.packets, side.counts.unknown_sink), (1, 0));
        // The stream goes on taking its own packets.
        feeder.packet(&received(1, 4, packets[4].clone().unwrap(), clock.at(80.0)));
        side.pull(&mut out, clock.at(100.0), clock.at(80.0));
        assert_eq!(side.mixer.stream(1).unwrap().stats().packets_received, 2);
        assert_eq!(side.counts.stale_stream, 3);
    }

    #[test]
    fn when_the_output_runs_its_mixer_gets_exactly_the_sinks_live_then() {
        let (mut feeder, mut side) = playback(PlayoutConfig::default(), 1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let mut at = 0.0;
        // While there is no output, 30 sinks come and all go, then three come and stay. Were the
        // departed sinks' adds and removes queued, they would reach the mixer in one batch ahead
        // of the live ones and fill it with streams fading out.
        for sink in 0..30 {
            feeder.add(sink, sink).unwrap();
        }
        for sink in 0..30 {
            feeder.remove(sink);
        }
        for sink in [100, 101, 102] {
            feeder.add(sink, sink).unwrap();
        }
        side.output_state().note(&opened());
        feeder.collect();
        run(&mut feeder, &mut side, &clock, &mut at, 3);
        assert_eq!(mixer_ids(&side), [100, 101, 102]);
        assert_eq!(side.counts.refused, 0);
        // The device goes away and another becomes the default: what changed meanwhile is caught
        // up, and nothing waited for it.
        side.output_state().note(&StreamEvent::NoDevice);
        feeder.remove(100);
        feeder.add(103, 103).unwrap();
        feeder.set_gain(101, 0.5);
        feeder.collect();
        assert!(feeder.pending.is_empty());
        side.output_state().note(&StreamEvent::DefaultChanged {
            device_id: "other".into(),
        });
        feeder.collect();
        run(&mut feeder, &mut side, &clock, &mut at, 5);
        assert_eq!(mixer_ids(&side), [101, 102, 103]);
        assert_eq!(side.counts.refused, 0);
        // The left sink's stream came back: three streams out.
        assert_eq!(feeder.out, 3);
    }

    #[test]
    fn an_add_the_mixer_refuses_for_want_of_room_is_made_again_once_a_removed_stream_is_back() {
        let (mut feeder, mut side) = playing_with(1.0, HashMap::new(), 2);
        let clock = Clock(Instant::now());
        let mut at = 0.0;
        for sink in 1..=3 {
            feeder.add(sink, sink).unwrap();
        }
        run(&mut feeder, &mut side, &clock, &mut at, 1);
        assert_eq!(mixer_ids(&side), [1, 2]);
        assert_eq!(side.counts.refused, 1);
        // Back, and not made again while the mixer is full.
        assert!(feeder.no_room && feeder.live.contains_key(&3) && !feeder.placed.contains_key(&3));
        run(&mut feeder, &mut side, &clock, &mut at, 3);
        assert_eq!(side.counts.refused, 1);
        feeder.remove(1);
        run(&mut feeder, &mut side, &clock, &mut at, 4);
        assert_eq!(mixer_ids(&side), [2, 3]);
        assert_eq!(side.counts.refused, 1);
        assert!(!feeder.no_room);
    }

    #[test]
    fn the_queue_and_the_streams_out_stay_within_their_bounds_however_long_nothing_is_pulled() {
        let (mut feeder, _side) = playing(1.0, HashMap::new());
        for n in 0..3_000u64 {
            let sink = n % 150;
            if n % 3 == 0 {
                feeder.remove(sink);
            } else {
                feeder.add(sink, sink).unwrap();
            }
            feeder.set_gain(sink, 0.5);
            feeder.set_muted(sink, n % 2 == 0);
            feeder.set_master(0.9);
            assert!(
                feeder.pending.len() <= PENDING_LIMIT,
                "{}",
                feeder.pending.len()
            );
            assert!(feeder.out <= MAX_STREAMS, "{}", feeder.out);
        }
        assert!(!feeder.pending.is_empty());
    }

    #[test]
    fn the_callback_path_never_allocates_or_frees() {
        // Five senders over 30 s: talk spurts with DTX between, loss, reordering, a sink removed
        // and another added mid-call, gains, mutes and the master changed, packets for unknown
        // sinks, statistics every second, removed streams handed back, each stream's talking
        // detector (and every detector started afresh, as when the output plays again) and the
        // monitor playing.
        let (mut feeder, mut side) = playing(1.0, HashMap::from([(102, 1.5)]));
        let mut monitor = side.take_monitor_input().unwrap();
        side.monitor_switch().set(true);
        // With the echo canceller's reference taken after the mixer, as `--mic` with `--speaker` does.
        let (reference, mut references) = crate::reference::reference_ring();
        let reference_drops = crate::reference::ReferenceDrops::default();
        side.set_reference_tap(crate::reference::ReferenceTap::new(
            reference,
            reference_drops.clone(),
        ));
        let clock = Clock(Instant::now());
        let frames = 1_500;
        let senders: Vec<Vec<Option<Vec<u8>>>> = (0..5)
            .map(|n| {
                tone_packets(300.0 + 150.0 * n as f32, 0.3, frames, move |f| {
                    (f / (40 + 7 * n)) % 3 == 2
                })
            })
            .collect();
        for sink in 0..4 {
            feeder.add(sink, 100 + sink).unwrap();
        }
        let mut out = vec![0f32; 2 * 4_096];
        let mut allocations = 0;
        let mut pulls = 0;
        let mut taken = 0usize;
        let mut stale = 0;
        let mut now = 0.0;
        // Pulls of varied sizes, as an OS asks: 256, 480, 1024 frames.
        let sizes = [256usize, 480, 1_024, 480];
        let mut next_frame = 0;
        while next_frame < frames {
            // Every packet due by now, a little late, with a loss and a swap now and then.
            while (next_frame as f64) * 20.0 <= now {
                let f = next_frame;
                for (sink, packets) in senders.iter().enumerate() {
                    if (f + sink) % 37 == 0 {
                        continue;
                    }
                    if let Some(data) = &packets[f] {
                        feeder.packet(&received(sink as u64, f, data.clone(), clock.at(now)));
                    }
                }
                if f == 400 {
                    feeder.remove(1);
                    feeder.add(4, 104).unwrap();
                }
                if f == 600 {
                    feeder.set_gain(0, 0.3);
                    feeder.set_muted(2, true);
                    feeder.set_master(1.8);
                }
                if f == 500 {
                    // Packets of a stream that is gone, for a sink another stream now has.
                    for _ in 0..3 {
                        let slot = PacketSlot {
                            sink: 0,
                            token: u64::MAX,
                            seq: 0,
                            extended_seq: 70_000,
                            timestamp: 0,
                            marker: false,
                            arrival: clock.at(now),
                            len: 3,
                            data: [0; MAX_PACKET],
                        };
                        assert!(feeder.packets.push(slot).is_ok());
                    }
                }
                if f == 800 {
                    feeder.set_muted(2, false);
                    feeder.packet(&received(
                        77,
                        f,
                        senders[0][0].clone().unwrap(),
                        clock.at(now),
                    ));
                }
                if f == 700 {
                    assert!(feeder.commands.push(Command::TalkAfresh).is_ok());
                }
                next_frame += 1;
            }
            let size = sizes[pulls % sizes.len()];
            let block = &mut out[..size * 2];
            block.fill(0.0);
            // The monitor on, as Test Mic in a call: a processed microphone block every pull.
            let _ = monitor.push(MonitorBlock {
                samples: [0.05; 2 * BLOCK],
            });
            let ((), counted) = watched(|| side.pull(block, clock.at(now + 25.0), clock.at(now)));
            allocations += counted;
            pulls += 1;
            now += size as f64 / 48.0;
            for report in feeder.collect() {
                if let Report::Callback(counts) = report {
                    stale += counts.stale_stream;
                }
            }
            while references.pop().is_ok() {
                taken += 1;
            }
        }
        assert!(pulls > 2_000, "{pulls}");
        // The reference came out whole: one 10 ms block per 480 frames pulled, none dropped.
        assert!(
            taken * 480 + 480 >= (now * 48.0) as usize && taken > 2_000,
            "{taken}"
        );
        assert_eq!(reference_drops.get(), 0);
        assert_eq!(
            stale, 3,
            "the packets of a gone stream were counted, not played"
        );
        assert_eq!(
            allocations, 0,
            "the callback allocated or freed {allocations} times"
        );
        // It did play, and the bookkeeping held.
        assert!(rms(&out) >= 0.0);
        assert!(side.counts.unknown_sink + side.counts.packets > 0);
        assert!(!side.mixer.contains(1) && side.mixer.contains(4));

        // Adds the callback refuses (no room, a sink already playing), more than the ring back
        // holds: each stream goes back, or once that ring is full is kept at the cost of its
        // memory, never freed there. Put in the ring directly, as the feeder never sends them.
        let (mut small, mut tight) = playing_with(1.0, HashMap::new(), 1);
        let refused = MAX_STREAMS + 2;
        for n in 0..refused + 1 {
            let stream = PlayoutStream::new(PlayoutConfig::default()).unwrap();
            let sink = if n == 1 { 0 } else { n as u64 };
            let add = Command::Add {
                sink,
                token: n as u64,
                stream,
                gain: 0.5,
                muted: true,
                kind: StreamKind::Microphone,
            };
            assert!(small.commands.push(add).is_ok());
        }
        let block = &mut out[..960];
        block.fill(0.0);
        let ((), counted) = watched(|| tight.pull(block, clock.at(25.0), clock.at(0.0)));
        assert_eq!(
            counted, 0,
            "refusing adds allocated or freed {counted} times"
        );
        assert_eq!(tight.counts.refused, refused as u64);
        assert_eq!(mixer_ids(&tight), [0]);
        assert_eq!(small.released.slots(), MAX_STREAMS);
    }

    /// Three senders' tones of 0.1 at 300, 500 and 700 Hz, sinks 1 to 3, played for `pulls` 10 ms
    /// pulls with `change(pull, feeder)` called before each; the left channel played.
    fn three_tones(pulls: usize, mut change: impl FnMut(usize, &mut Feeder)) -> (Vec<f32>, Feeder) {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let frames = pulls / 2 + 1;
        let senders: Vec<Vec<Option<Vec<u8>>>> = [300.0, 500.0, 700.0]
            .into_iter()
            .map(|hz| tone_packets(hz, 0.1, frames, |_| false))
            .collect();
        for sink in 1..=3 {
            feeder.add_with(sink, 100 + sink, 1.0, false).unwrap();
        }
        let mut out = vec![0f32; 960];
        let mut played = Vec::new();
        for pull in 0..pulls {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 {
                let frame = pull / 2;
                for (sink, packets) in senders.iter().enumerate() {
                    if let Some(data) = &packets[frame] {
                        feeder.packet(&received(
                            sink as u64 + 1,
                            frame,
                            data.clone(),
                            clock.at(now),
                        ));
                    }
                }
            }
            change(pull, &mut feeder);
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            feeder.collect();
            played.extend(out.chunks(2).map(|pair| pair[0]));
        }
        (played, feeder)
    }

    /// The largest step from one sample to the next in `samples`.
    fn largest_step(samples: &[f32]) -> f32 {
        samples
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn three_streams_mix_and_each_ones_gain_0_1_2_and_mute_act_within_50_ms_without_a_step() {
        // At 1 s: the first to 2, the second to 0, the third muted. At 2 s: all back to 1.
        let (played, _) = three_tones(300, |pull, feeder| match pull {
            100 => {
                feeder.set_sender(101, Some(2.0), None);
                feeder.set_sender(102, Some(0.0), None);
                feeder.set_sender(103, None, Some(true));
            }
            200 => {
                feeder.set_sender(101, Some(1.0), None);
                feeder.set_sender(102, Some(1.0), None);
                feeder.set_sender(103, None, Some(false));
            }
            _ => {}
        });
        let ms = |t: usize| t * 48;
        let levels = |window: &[f32]| {
            [300.0, 500.0, 700.0].map(|hz| (tone_level(window, hz) * 100.0).round() / 100.0)
        };
        // Before: all three at 0.1.
        assert_eq!(levels(&played[ms(700)..ms(1000)]), [0.1, 0.1, 0.1]);
        // From 50 ms after the change: 0.2, nothing, nothing.
        assert_eq!(levels(&played[ms(1050)..ms(1350)]), [0.2, 0.0, 0.0]);
        assert_eq!(levels(&played[ms(2050)..ms(2350)]), [0.1, 0.1, 0.1]);
        // Ramped: across each change no step larger than the tones' own sample-to-sample
        // movement allows (a jump of a 0.1 tone cut at once would be up to 0.1 by itself).
        let steady = largest_step(&played[ms(700)..ms(1000)]);
        for at in [1000, 2000] {
            let around = largest_step(&played[ms(at - 10)..ms(at + 40)]);
            assert!(
                around < steady * 1.6,
                "at {at} ms: {around} against {steady}"
            );
        }
    }

    #[test]
    fn output_volume_and_deafen_act_on_every_stream_within_50_ms_without_a_step() {
        let (played, _) = three_tones(400, |pull, feeder| match pull {
            100 => feeder.set_master(2.0),
            200 => feeder.set_output(2.0, true),
            300 => feeder.set_output(1.0, false),
            _ => {}
        });
        let ms = |t: usize| t * 48;
        let level = |window: &[f32]| (tone_level(window, 500.0) * 100.0).round() / 100.0;
        assert_eq!(level(&played[ms(700)..ms(1000)]), 0.1);
        assert_eq!(level(&played[ms(1050)..ms(1350)]), 0.2);
        // Deafened: silence.
        assert!(rms(&played[ms(2050)..ms(2950)]) < 1e-4);
        assert_eq!(level(&played[ms(3050)..ms(3350)]), 0.1);
        let steady = largest_step(&played[ms(700)..ms(1000)]);
        for at in [1000, 2000, 3000] {
            let around = largest_step(&played[ms(at - 10)..ms(at + 40)]);
            assert!(
                around < steady * 2.4,
                "at {at} ms: {around} against {steady}"
            );
        }
    }

    #[test]
    fn a_senders_talking_turns_on_and_off_with_its_streams_audio_and_ignores_its_gain_and_mute() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        // Sender 100 talks for a second, then is silent (DTX) for a second, over and over; sender
        // 200 is silent throughout. Sender 100 is muted for us and turned to 0 from the start.
        let frames = 500;
        let talker = tone_packets(400.0, 0.2, frames, |f| (f / 50) % 2 == 1);
        let silent = tone_packets(400.0, 0.2, frames, |_| true);
        feeder.add_with(1, 100, 0.0, true).unwrap();
        feeder.add_with(2, 200, 1.0, false).unwrap();
        let mut out = vec![0f32; 960];
        let mut changes = Vec::new();
        for pull in 0..2 * frames {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 {
                let frame = pull / 2;
                for (sink, packets) in [(1, &talker), (2, &silent)] {
                    if let Some(data) = &packets[frame] {
                        feeder.packet(&received(sink, frame, data.clone(), clock.at(now)));
                    }
                }
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            for report in feeder.collect() {
                if let Report::Talking { sender, talking } = report {
                    changes.push((pull, sender, talking));
                }
            }
        }
        // Only sender 100, on and off in turn, starting with on.
        assert!(
            changes.iter().all(|(_, sender, _)| *sender == 100),
            "{changes:?}"
        );
        assert!(changes.len() >= 8, "{changes:?}");
        for (i, (_, _, talking)) in changes.iter().enumerate() {
            assert_eq!(*talking, i % 2 == 0, "{changes:?}");
        }
        // On within 200 ms of each talk spurt (every 2 s, after the jitter buffer's 40 ms), off
        // within 800 ms of its end (the 250 ms hold, the level's release and the decoder's tail).
        for (pull, _, talking) in &changes {
            let into = pull % 200;
            if *talking {
                assert!(into < 20, "on at {pull}0 ms");
            } else {
                assert!((100..180).contains(&into), "off at {pull}0 ms");
            }
        }
        // A talking stream that goes stops its sender talking.
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        feeder.add(1, 100).unwrap();
        let mut talking = None;
        for pull in 0..200 {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 && pull < 100 {
                let frame = pull / 2;
                feeder.packet(&received(
                    1,
                    frame,
                    talker[frame].clone().unwrap(),
                    clock.at(now),
                ));
            }
            if pull == 60 {
                feeder.remove(1);
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            for report in feeder.collect() {
                if let Report::Talking { talking: t, .. } = report {
                    talking = Some((pull, t));
                }
            }
        }
        let (at, last) = talking.unwrap();
        assert!(!last && at < 70, "{at}");
    }

    #[test]
    fn underruns_count_every_stream_that_played_here_removed_ones_included() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let packets = tone_packets(400.0, 0.2, 100, |_| false);
        feeder.add(1, 100).unwrap();
        let mut out = vec![0f32; 960];
        let mut at = 0.0;
        // Half a second of speech, then the rest 300 ms late: the stream runs dry in speech.
        for pull in 0..300 {
            let late = if pull >= 130 { pull - 30 } else { pull };
            if pull % 2 == 0 && !(100..130).contains(&pull) && late < 200 {
                let frame = late / 2;
                feeder.packet(&received(
                    1,
                    frame,
                    packets[frame].clone().unwrap(),
                    clock.at(at),
                ));
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(at + 20.0), clock.at(at));
            feeder.collect();
            at += 10.0;
        }
        let before = feeder.underruns();
        assert!(before >= 1, "{before}");
        feeder.remove(1);
        run(&mut feeder, &mut side, &clock, &mut at, 5);
        assert_eq!(feeder.underruns(), before);
    }

    /// One 10 ms monitor block of a 437 Hz tone at 0.2 on both channels, carrying on from
    /// `*phase` frames (a block is no whole number of its periods, so blocks end anywhere in one).
    fn monitor_tone(phase: &mut usize) -> MonitorBlock {
        let mut block = MonitorBlock {
            samples: [0.0; 2 * BLOCK],
        };
        for (n, pair) in block.samples.chunks_mut(2).enumerate() {
            let t = (*phase + n) as f32 / 48_000.0;
            let v = 0.2 * (std::f32::consts::TAU * 437.0 * t).sin();
            pair[0] = v;
            pair[1] = v;
        }
        *phase += BLOCK;
        block
    }

    #[test]
    fn the_monitor_running_dry_dropping_what_it_holds_past_60_ms_or_going_off_makes_no_step() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let mut input = side.take_monitor_input().unwrap();
        let switch = side.monitor_switch();
        switch.set(true);
        let clock = Clock(Instant::now());
        let mut phase = 0;
        let mut played = Vec::new();
        let mut underruns = 0;
        let mut out = vec![0f32; 2 * BLOCK];
        // `blocks` from the microphone before each of `pulls` pulls of `frames`, `lost` frames of
        // the tone gone before the first block.
        let mut pull = |side: &mut AudioSide,
                        blocks: usize,
                        pulls: usize,
                        (frames, lost): (usize, usize),
                        played: &mut Vec<f32>| {
            phase += lost;
            for _ in 0..pulls {
                for _ in 0..blocks {
                    assert!(input.push(monitor_tone(&mut phase)).is_ok());
                }
                let out = &mut out[..2 * frames];
                out.fill(0.0);
                side.pull(out, clock.at(20.0), clock.at(0.0));
                played.extend(out.chunks(2).map(|pair| pair[0]));
                for report in feeder.collect() {
                    if let Report::Callback(counts) = report {
                        underruns += counts.monitor_underruns;
                    }
                }
            }
        };
        const PULL: (usize, usize) = (BLOCK, 0);
        // Steady: one block a pull.
        pull(&mut side, 1, 40, PULL, &mut played);
        let own = largest_step(&played[20 * BLOCK..]);
        // A burst past 60 ms: what is past it is dropped down to 20 ms.
        let burst = played.len();
        pull(&mut side, 7, 1, PULL, &mut played);
        pull(&mut side, 1, 20, PULL, &mut played);
        // Dry: the microphone stops for 50 ms.
        let dry = played.len();
        pull(&mut side, 0, 5, PULL, &mut played);
        pull(&mut side, 1, 30, PULL, &mut played);
        // Dry for a moment: the buffer runs out, the fade-out on the frame held is half done when
        // one block comes (one that does not carry on from that frame: what was between is lost),
        // and the blocks after it are steady again.
        let short = played.len();
        pull(&mut side, 0, 1, PULL, &mut played);
        pull(&mut side, 0, 1, (BLOCK / 2, 0), &mut played);
        // Half a period of the tone lost.
        pull(&mut side, 1, 1, (BLOCK / 2, 55), &mut played);
        let mid_fade = played.len();
        pull(&mut side, 1, 30, PULL, &mut played);
        // Off: nothing more comes from the chain, and the monitor fades out.
        switch.set(false);
        let off = played.len();
        pull(&mut side, 0, 10, PULL, &mut played);
        let underruns = underruns + side.counts.monitor_underruns;

        // No step at the drop, at the dry spells or at the off, larger than the tone's own
        // movement from one sample to the next.
        for (what, at) in [
            ("drop", burst),
            ("dry", dry),
            ("short dry", short),
            ("off", off),
        ] {
            let around = largest_step(&played[at - BLOCK..at + 5 * BLOCK]);
            assert!(around < own * 1.2, "{what}: {around} against {own}");
        }
        // The tone went on through the drop, and faded once dry, to silence.
        assert!(rms(&played[burst + 10 * BLOCK..burst + 20 * BLOCK]) > 0.1);
        assert!(
            played[dry + 4 * BLOCK..dry + 5 * BLOCK]
                .iter()
                .all(|s| *s == 0.0)
        );
        // The short dry spell faded out on the frame held, to silence, and played again.
        let held = played[short + BLOCK - 1];
        assert!(held.abs() > 0.01, "{held}");
        assert!(
            played[short + BLOCK..mid_fade]
                .iter()
                .all(|s| s * held >= 0.0 && s.abs() <= held.abs())
        );
        assert!(played[mid_fade - 1].abs() < 1e-4);
        assert!(rms(&played[mid_fade + 10 * BLOCK..mid_fade + 20 * BLOCK]) > 0.1);
        // Going off is no underrun; running dry is one, each time.
        assert_eq!(underruns, 2);
        assert!(played[off + BLOCK..].iter().all(|s| *s == 0.0));
        assert!(played[off..off + 10].iter().any(|s| s.abs() > 0.01));
    }

    #[test]
    fn a_senders_talking_goes_off_while_the_output_is_lost_and_is_told_afresh_once_it_is_back() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let talker = tone_packets(400.0, 0.2, 400, |_| false);
        feeder.add(1, 100).unwrap();
        let mut out = vec![0f32; 960];
        let mut pull = 0;
        let mut told = Vec::new();
        let mut run = |feeder: &mut Feeder, side: &mut AudioSide, pulls: usize| {
            for _ in 0..pulls {
                let now = pull as f64 * 10.0;
                if pull % 2 == 0 {
                    let frame = pull / 2;
                    feeder.packet(&received(
                        1,
                        frame,
                        talker[frame].clone().unwrap(),
                        clock.at(now),
                    ));
                }
                out.fill(0.0);
                side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
                for report in feeder.collect() {
                    if let Report::Talking { sender, talking } = report {
                        told.push((pull, sender, talking));
                    }
                }
                pull += 1;
            }
        };
        run(&mut feeder, &mut side, 50);
        // The device goes while the sender talks: told silent at once.
        side.output_state().note(&StreamEvent::DeviceLost {
            device_id: "speaker".into(),
        });
        let lost = feeder.collect();
        assert_eq!(
            lost,
            [Report::Talking {
                sender: 100,
                talking: false
            }]
        );
        // Back, the sender still talking: told talking again.
        side.output_state().note(&opened());
        run(&mut feeder, &mut side, 50);
        // Lost once more, and the sink removed meanwhile: told silent once, nothing after.
        side.output_state().note(&StreamEvent::NoDevice);
        run(&mut feeder, &mut side, 2);
        feeder.remove(1);
        run(&mut feeder, &mut side, 10);
        side.output_state().note(&opened());
        run(&mut feeder, &mut side, 10);
        let talking: Vec<bool> = told.iter().map(|(_, _, talking)| *talking).collect();
        assert_eq!(talking, [true, true, false], "{told:?}");
        assert!(told.iter().all(|(_, sender, _)| *sender == 100));
        assert!((50..70).contains(&told[1].0), "{told:?}");
    }

    #[test]
    fn a_sender_silent_once_the_output_plays_again_is_not_told_talking_from_before_it_stopped() {
        for still_talking in [false, true] {
            let (mut feeder, mut side) = playing(1.0, HashMap::new());
            let clock = Clock(Instant::now());
            let talker = tone_packets(400.0, 0.2, 400, |_| false);
            feeder.add(1, 100).unwrap();
            let mut out = vec![0f32; 960];
            // Pulls `pulls`, the sender's packets fed while `talks`: what it was told, and the
            // pulls that played nothing.
            let mut run = |feeder: &mut Feeder,
                           side: &mut AudioSide,
                           pulls: std::ops::Range<usize>,
                           talks: bool| {
                let (mut told, mut quiet) = (Vec::new(), Vec::new());
                for pull in pulls {
                    let now = pull as f64 * 10.0;
                    if talks && pull % 2 == 0 {
                        let frame = pull / 2;
                        feeder.packet(&received(
                            1,
                            frame,
                            talker[frame].clone().unwrap(),
                            clock.at(now),
                        ));
                    }
                    out.fill(0.0);
                    side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
                    if out.iter().all(|s| *s == 0.0) {
                        quiet.push(pull);
                    }
                    for report in feeder.collect() {
                        if let Report::Talking { talking, .. } = report {
                            told.push((pull, talking));
                        }
                    }
                }
                (told, quiet)
            };
            // Talking, then 300 ms without a packet: what the stream held has played out, and
            // the sender is still told talking (the hold, the level's release) when the device
            // goes.
            let (told, _) = run(&mut feeder, &mut side, 0..50, true);
            assert_eq!(told.len(), 1, "{told:?}");
            assert!(told[0].1);
            let (told, quiet) = run(&mut feeder, &mut side, 50..80, false);
            assert!(told.is_empty(), "{told:?}");
            assert!((65..80).all(|pull| quiet.contains(&pull)), "{quiet:?}");
            side.output_state().note(&StreamEvent::DeviceLost {
                device_id: "speaker".into(),
            });
            feeder.collect();
            // A second later it plays again; the sender talks again, or stays silent.
            side.output_state().note(&opened());
            let (told, quiet) = run(&mut feeder, &mut side, 170..270, still_talking);
            if still_talking {
                assert_eq!(told.first().map(|t| t.1), Some(true), "{told:?}");
                assert!(told[0].0 < 190, "{told:?}");
            } else {
                assert_eq!(quiet.len(), 100, "{quiet:?}");
                assert!(told.is_empty(), "{told:?}");
            }
        }
    }

    #[test]
    fn a_sink_added_muted_at_gain_0_or_while_deafened_plays_nothing_from_its_first_sample() {
        for case in ["muted", "gain 0", "deafened"] {
            let (mut feeder, mut side) = playing(1.0, HashMap::new());
            let clock = Clock(Instant::now());
            let packets = tone_packets(440.0, 0.4, 20, |_| false);
            let (gain, muted) = match case {
                "muted" => (1.0, true),
                "gain 0" => (0.0, false),
                _ => {
                    feeder.set_deafened(true);
                    (1.0, false)
                }
            };
            feeder.add_with(1, 100, gain, muted).unwrap();
            // Its packets came long before the callback first runs: due at once.
            for (frame, packet) in packets.iter().enumerate().take(10) {
                feeder.packet(&received(
                    1,
                    frame,
                    packet.clone().unwrap(),
                    clock.at(frame as f64 * 20.0),
                ));
            }
            let mut played = Vec::new();
            let mut out = vec![0f32; 960];
            for pull in 0..10 {
                let now = 300.0 + pull as f64 * 10.0;
                out.fill(0.0);
                side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
                played.extend_from_slice(&out);
            }
            assert!(side.mixer.contains(1));
            assert!(played.iter().all(|s| *s == 0.0), "{case}: {}", rms(&played));
        }
    }

    // ─── The sound of streams ──────────────────────────────────────

    /// Plays each of `sinks` (sink, sender, kind, tone in Hz) as a steady tone of 0.1, each added
    /// at gain 1 after `setup(feeder)` and before the first pull, for `pulls` 10 ms pulls with
    /// `change(pull, feeder)` before each: the left channel played, and every report.
    fn kinds_of_tones(
        sinks: &[(u64, u64, StreamKind, f32)],
        pulls: usize,
        setup: impl FnOnce(&mut Feeder),
        mut change: impl FnMut(usize, &mut Feeder),
    ) -> (Vec<f32>, Vec<Report>) {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        setup(&mut feeder);
        let clock = Clock(Instant::now());
        let frames = pulls / 2 + 1;
        let packets: Vec<Vec<Option<Vec<u8>>>> = sinks
            .iter()
            .map(|(_, _, _, hz)| tone_packets(*hz, 0.1, frames, |_| false))
            .collect();
        for (sink, sender, kind, _) in sinks {
            match kind {
                StreamKind::Microphone => feeder.add_with(*sink, *sender, 1.0, false),
                StreamKind::StreamAudio => feeder.add_stream_audio(*sink, *sender, 1.0, false),
            }
            .unwrap();
        }
        let mut out = vec![0f32; 960];
        let (mut played, mut reports) = (Vec::new(), Vec::new());
        for pull in 0..pulls {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 {
                let frame = pull / 2;
                for ((sink, ..), packets) in sinks.iter().zip(&packets) {
                    if let Some(data) = &packets[frame] {
                        feeder.packet(&received(*sink, frame, data.clone(), clock.at(now)));
                    }
                }
            }
            change(pull, &mut feeder);
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            reports.extend(feeder.collect());
            played.extend(out.chunks(2).map(|pair| pair[0]));
        }
        (played, reports)
    }

    /// A voice at 300 Hz and the same person's stream's sound at 700 Hz.
    const VOICE_AND_STREAM: [(u64, u64, StreamKind, f32); 2] = [
        (1, 100, StreamKind::Microphone, 300.0),
        (2, 100, StreamKind::StreamAudio, 700.0),
    ];

    /// The levels of the voice (300 Hz) and the stream's sound (700 Hz) from `from` to `to` ms.
    fn voice_and_stream(played: &[f32], from: usize, to: usize) -> [f32; 2] {
        let window = &played[from * 48..to * 48];
        [300.0, 700.0].map(|hz| (tone_level(window, hz) * 100.0).round() / 100.0)
    }

    #[test]
    fn a_streams_sound_plays_on_while_deafened_and_its_owners_voice_does_not() {
        // Deafened at 1 s, and again from 2 s with another stream's sound added meanwhile.
        let mut sinks = VOICE_AND_STREAM.to_vec();
        sinks.push((3, 200, StreamKind::StreamAudio, 1100.0));
        let (played, _) = kinds_of_tones(
            &sinks[..2],
            300,
            |_| {},
            |pull, feeder| match pull {
                100 => feeder.set_deafened(true),
                200 => feeder.set_deafened(false),
                _ => {}
            },
        );
        assert_eq!(voice_and_stream(&played, 700, 1000), [0.1, 0.1]);
        assert_eq!(voice_and_stream(&played, 1050, 1950), [0.0, 0.1]);
        assert_eq!(voice_and_stream(&played, 2050, 2950), [0.1, 0.1]);
        let steady = largest_step(&played[700 * 48..1000 * 48]);
        for at in [1000, 2000] {
            let around = largest_step(&played[(at - 10) * 48..(at + 40) * 48]);
            assert!(
                around < steady * 1.6,
                "at {at} ms: {around} against {steady}"
            );
        }
        // A stream's sound added while deafened plays from its start; a voice added so does not.
        let (played, _) =
            kinds_of_tones(&sinks, 200, |feeder| feeder.set_deafened(true), |_, _| {});
        let window = &played[500 * 48..1900 * 48];
        assert_eq!((tone_level(window, 1100.0) * 100.0).round() / 100.0, 0.1);
        assert_eq!(voice_and_stream(&played, 500, 1900), [0.0, 0.1]);
    }

    #[test]
    fn a_persons_volume_and_mute_reach_their_voice_and_not_their_streams_sound() {
        let mut reached = Vec::new();
        let (played, _) = kinds_of_tones(
            &VOICE_AND_STREAM,
            300,
            |_| {},
            |pull, feeder| match pull {
                100 => reached.push(feeder.set_sender(100, Some(2.0), None)),
                200 => reached.push(feeder.set_sender(100, None, Some(true))),
                _ => {}
            },
        );
        // Only the voice's sink was reached, each time.
        assert_eq!(reached, [1, 1]);
        assert_eq!(voice_and_stream(&played, 700, 1000), [0.1, 0.1]);
        assert_eq!(voice_and_stream(&played, 1050, 1950), [0.2, 0.1]);
        assert_eq!(voice_and_stream(&played, 2050, 2950), [0.0, 0.1]);
    }

    #[test]
    fn a_streams_sound_has_a_gain_and_a_mute_of_its_own() {
        let (played, _) = kinds_of_tones(
            &VOICE_AND_STREAM,
            400,
            |_| {},
            |pull, feeder| match pull {
                100 => feeder.set_gain(2, 0.5),
                200 => feeder.set_muted(2, true),
                300 => {
                    feeder.set_muted(2, false);
                    feeder.set_gain(2, 2.0);
                }
                _ => {}
            },
        );
        assert_eq!(voice_and_stream(&played, 700, 1000), [0.1, 0.1]);
        assert_eq!(voice_and_stream(&played, 1050, 1950), [0.1, 0.05]);
        assert_eq!(voice_and_stream(&played, 2050, 2950), [0.1, 0.0]);
        assert_eq!(voice_and_stream(&played, 3050, 3950), [0.1, 0.2]);
        let steady = largest_step(&played[700 * 48..1000 * 48]);
        for at in [1000, 2000, 3000] {
            let around = largest_step(&played[(at - 10) * 48..(at + 40) * 48]);
            assert!(
                around < steady * 2.4,
                "at {at} ms: {around} against {steady}"
            );
        }
    }

    #[test]
    fn a_loud_streams_sound_never_tells_its_owner_talking_and_their_voice_still_does() {
        // Sender 100's stream's sound, loud, on for a second and off for a second over and over;
        // from 5 s the same sound comes through sender 100's microphone sink too.
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let frames = 500;
        let loud = tone_packets(400.0, 0.5, frames, |f| (f / 50) % 2 == 1);
        feeder.add_stream_audio(2, 100, 1.0, false).unwrap();
        let mut out = vec![0f32; 960];
        let mut told = Vec::new();
        for pull in 0..2 * frames {
            let now = pull as f64 * 10.0;
            if pull == 500 {
                feeder.add_with(1, 100, 1.0, false).unwrap();
            }
            if pull % 2 == 0 {
                let frame = pull / 2;
                if let Some(data) = &loud[frame] {
                    feeder.packet(&received(2, frame, data.clone(), clock.at(now)));
                    if pull >= 500 {
                        feeder.packet(&received(1, frame, data.clone(), clock.at(now)));
                    }
                }
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            for report in feeder.collect() {
                if let Report::Talking { sender, talking } = report {
                    told.push((pull, sender, talking));
                }
            }
        }
        // It played, loud.
        assert!(side.mixer.stream(2).unwrap().stats().packets_received > 200);
        // Nothing was told before the microphone came; after it, its talk spurts were.
        assert!(told.iter().all(|(pull, ..)| *pull >= 500), "{told:?}");
        assert!(told.len() >= 4, "{told:?}");
        assert!(told.iter().all(|(_, sender, _)| *sender == 100));
    }

    #[test]
    fn the_stream_bus_turns_down_the_sound_of_streams_alone_and_keeps_its_gain_with_none_playing_or_no_output()
     {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let voice = tone_packets(300.0, 0.1, 400, |_| false);
        let stream = tone_packets(700.0, 0.1, 400, |_| false);
        feeder.add_with(1, 100, 1.0, false).unwrap();
        feeder.add_stream_audio(2, 100, 1.0, false).unwrap();
        let mut out = vec![0f32; 960];
        let mut played = Vec::new();
        let mut pull = |feeder: &mut Feeder, side: &mut AudioSide, at: usize, sinks: &[u64]| {
            let now = at as f64 * 10.0;
            if at.is_multiple_of(2) {
                let frame = at / 2;
                feeder.packet(&received(
                    1,
                    frame,
                    voice[frame].clone().unwrap(),
                    clock.at(now),
                ));
                for sink in sinks {
                    let data = stream[frame].clone().unwrap();
                    feeder.packet(&received(*sink, frame, data, clock.at(now)));
                }
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            feeder.collect();
            played.extend(out.chunks(2).map(|pair| pair[0]));
        };
        for at in 0..100 {
            pull(&mut feeder, &mut side, at, &[2]);
        }
        // Down to a quarter over 200 ms: the stream's sound only.
        feeder.set_stream_bus(0.25, Duration::from_millis(200));
        for at in 100..150 {
            pull(&mut feeder, &mut side, at, &[2]);
        }
        // The stream goes; with no stream's sound playing the bus is set to a half, and a stream's
        // sound added a second later starts there.
        feeder.remove(2);
        feeder.set_stream_bus(0.5, Duration::from_millis(50));
        for at in 150..250 {
            pull(&mut feeder, &mut side, at, &[]);
        }
        feeder.add_stream_audio(3, 100, 1.0, false).unwrap();
        for at in 250..300 {
            pull(&mut feeder, &mut side, at, &[3]);
        }
        // The output goes; the bus is set back to 1 meanwhile, over 10 s; once the output is back
        // the bus is there within 10 ms.
        side.output_state().note(&StreamEvent::NoDevice);
        feeder.collect();
        feeder.set_stream_bus(1.0, Duration::from_secs(10));
        side.output_state().note(&opened());
        feeder.collect();
        for at in 300..400 {
            pull(&mut feeder, &mut side, at, &[3]);
        }
        assert_eq!(voice_and_stream(&played, 700, 1000), [0.1, 0.1]);
        // A quarter of 0.1 after the ramp, the voice untouched.
        assert_eq!(voice_and_stream(&played, 1250, 1500)[0], 0.1);
        let quarter = tone_level(&played[1250 * 48..1500 * 48], 700.0);
        assert!((quarter - 0.025).abs() < 0.003, "{quarter}");
        assert_eq!(voice_and_stream(&played, 1550, 2500), [0.1, 0.0]);
        // The stream's sound added at 2.5 s, from its first frame played (40 ms on, and its fade).
        assert_eq!(voice_and_stream(&played, 2600, 3000), [0.1, 0.05]);
        assert_eq!(voice_and_stream(&played, 3050, 4000), [0.1, 0.1]);
        let steady = largest_step(&played[700 * 48..1000 * 48]);
        for at in [1000, 2500, 3000] {
            let around = largest_step(&played[(at - 10) * 48..(at + 40) * 48]);
            assert!(
                around < steady * 1.6,
                "at {at} ms: {around} against {steady}"
            );
        }
    }

    #[test]
    fn a_hold_written_to_the_table_lifts_a_streams_sound_and_never_a_microphone() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clocks = feeder.played_clocks();
        let clock = Clock(Instant::now());
        let tone = tone_packets(440.0, 0.1, 400, |_| false);
        feeder.add_with(1, 100, 1.0, false).unwrap();
        feeder.add_stream_audio(2, 100, 1.0, false).unwrap();
        let mut out = vec![0f32; 960];
        let stats = |side: &AudioSide, sink: u64| side.mixer.stream(sink).unwrap().stats();
        for pull in 0..800 {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 {
                let frame = pull / 2;
                for sink in [1, 2] {
                    let data = tone[frame].clone().unwrap();
                    feeder.packet(&received(sink, frame, data, clock.at(now)));
                }
            }
            match pull {
                100 => {
                    clocks.hold(1, Duration::from_millis(100));
                    clocks.hold(2, Duration::from_millis(100));
                }
                300 => {
                    let (voice, stream) = (stats(&side, 1), stats(&side, 2));
                    println!("voice {voice:?}\nstream {stream:?}");
                    assert_eq!(stream.target_delay_ms, 100.0);
                    assert_eq!(stream.hold_ms, 60.0);
                    assert!(stream.current_delay_ms >= 98.0, "{stream:?}");
                    assert!(stream.periods_repeated > 0, "{stream:?}");
                    assert_eq!(voice.hold_ms, 0.0);
                    assert!(voice.target_delay_ms < 50.0, "{voice:?}");
                    let played = clocks.get(2).unwrap();
                    assert!(
                        (played.delay.as_secs_f64() * 1000.0 - f64::from(stream.current_delay_ms))
                            .abs()
                            < 0.5,
                        "published delay {:?} against {:?}",
                        played.delay,
                        stream.current_delay_ms
                    );
                    assert!(played.delay >= Duration::from_millis(98), "{played:?}");
                    clocks.hold(2, Duration::ZERO);
                }
                _ => {}
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            feeder.collect();
        }
        let stream = stats(&side, 2);
        let played = clocks.get(2).unwrap();
        println!("let go: {stream:?}, {played:?}");
        assert_eq!((stream.target_delay_ms, stream.hold_ms), (40.0, 0.0));
        assert!(stream.current_delay_ms <= 40.0 + 15.0, "{stream:?}");
        assert!(
            (played.delay.as_secs_f64() * 1000.0 - f64::from(stream.current_delay_ms)).abs() < 0.5,
            "published delay {:?} against {:?}",
            played.delay,
            stream.current_delay_ms
        );
    }

    /// A 300 Hz tone of 0.05 with a 4 ms burst of 3 kHz at 0.5 every 250 ms (12 000 samples, the
    /// first at sample 0), as 20 ms packets without DTX.
    fn marked_packets(frames: usize) -> Vec<Vec<u8>> {
        let mut encoder = Encoder::new(false);
        (0..frames)
            .map(|n| {
                let pcm: Vec<f32> = (n * 960..(n + 1) * 960)
                    .map(|i| {
                        let t = i as f32 / 48_000.0;
                        let burst = if i % 12_000 < 192 {
                            0.5 * (std::f32::consts::TAU * 3_000.0 * t).sin()
                        } else {
                            0.0
                        };
                        0.05 * (std::f32::consts::TAU * 300.0 * t).sin() + burst
                    })
                    .collect();
                encoder.encode(&pcm)
            })
            .collect()
    }

    #[test]
    fn the_played_time_published_for_a_pull_maps_to_the_samples_it_played_within_a_frame() {
        // A stream's sound held by 100 ms from 2 s to 5 s, so periods are repeated and then taken
        // out along the way. Each burst heard is placed by the played time of the pull it was heard
        // in: its sender's sample less the pull's first, against where in the pull it came.
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clocks = feeder.played_clocks();
        let clock = Clock(Instant::now());
        let packets = marked_packets(400);
        feeder.add_stream_audio(5, 100, 1.0, false).unwrap();
        let mut out = vec![0f32; 960];
        let mut played = Vec::new();
        let mut published = Vec::new();
        for pull in 0..790 {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0 {
                let frame = pull / 2;
                feeder.packet(&received(5, frame, packets[frame].clone(), clock.at(now)));
            }
            match pull {
                200 => clocks.hold(5, Duration::from_millis(100)),
                500 => clocks.hold(5, Duration::ZERO),
                _ => {}
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            feeder.collect();
            played.extend(out.chunks(2).map(|pair| pair[0]));
            let at = clocks.get(5);
            if let Some(at) = at {
                assert_eq!(at.plays_at, clock.at(now + 20.0));
            }
            published.push(at);
        }
        let stats = side.mixer.stream(5).unwrap().stats();
        println!("{stats:?}");
        assert!(
            stats.periods_repeated > 0 && stats.periods_removed > 0,
            "{stats:?}"
        );
        // Burst onsets: a millisecond whose 3 kHz is loud after two that were quiet.
        let level: Vec<f32> = played
            .chunks(48)
            .map(|ms| tone_level(ms, 3_000.0))
            .collect();
        let mut errors = Vec::new();
        for ms in 2..level.len() {
            if level[ms] < 0.15 || level[ms - 1] > 0.05 || level[ms - 2] > 0.05 {
                continue;
            }
            let heard = ms * 48;
            let (pull, into) = (heard / 480, (heard % 480) as i64);
            let Some(at) = published[pull] else {
                continue;
            };
            // The nearest burst to where the played time puts this place.
            let sample = i64::from(at.rtp_time) + into;
            let burst = (sample as f64 / 12_000.0).round() as i64 * 12_000;
            errors.push(sample - burst);
        }
        errors.sort_unstable();
        println!("{} bursts, off by {errors:?} samples", errors.len());
        assert!(errors.len() >= 25, "{errors:?}");
        // Within a frame: a burst heard where the played time says its sample plays, give or take
        // 960 samples (the codec's own delay and the millisecond the onset is found in included).
        assert!(errors.iter().all(|e| e.abs() <= 960), "{errors:?}");
    }

    #[test]
    fn a_microphones_played_time_is_published_while_it_talks_and_none_in_its_dtx_silence() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clocks = feeder.played_clocks();
        let clock = Clock(Instant::now());
        // A second of talk, a second of silence, twice. The encoder codes the first 200 ms of a
        // silence before it falls into DTX, and sends a refresh packet every 400 ms in it: those
        // are the sender's frames, played as such.
        let talk = tone_packets(400.0, 0.2, 200, |f| (f / 50) % 2 == 1);
        feeder.add(1, 100).unwrap();
        let mut out = vec![0f32; 960];
        let mut published = Vec::new();
        for pull in 0..400 {
            let now = pull as f64 * 10.0;
            if pull % 2 == 0
                && let Some(data) = &talk[pull / 2]
            {
                feeder.packet(&received(1, pull / 2, data.clone(), clock.at(now)));
            }
            out.fill(0.0);
            side.pull(&mut out, clock.at(now + 20.0), clock.at(now));
            feeder.collect();
            published.push(clocks.get(1));
        }
        // In the talk (away from its edges): each pull's played time, 480 samples after the
        // last one's; in the DTX silence before its first refresh packet: none.
        for (from, to) in [(20, 90), (220, 290)] {
            for pull in from..to {
                let (a, b) = (published[pull].unwrap(), published[pull + 1].unwrap());
                assert_eq!(b.rtp_time.wrapping_sub(a.rtp_time), 480, "pull {pull}");
                assert_eq!(b.plays_at, clock.at((pull + 1) as f64 * 10.0 + 20.0));
            }
        }
        for pull in (130..160).chain(330..358) {
            assert_eq!(published[pull], None, "pull {pull}");
        }
        // Gone with its stream.
        feeder.remove(1);
        let mut at = 4_000.0;
        run(&mut feeder, &mut side, &clock, &mut at, 3);
        assert_eq!(clocks.get(1), None);
    }

    #[test]
    fn the_stream_table_holds_at_most_max_streams_of_both_kinds_together() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let mut at = 0.0;
        // 20 voices, then 20 streams' sound.
        for sink in 1..=20 {
            feeder.add(sink, sink).unwrap();
        }
        for sink in 21..=40 {
            feeder
                .add_stream_audio(sink, sink - 20, 1.0, false)
                .unwrap();
        }
        run(&mut feeder, &mut side, &clock, &mut at, 2);
        let on_bus = |side: &AudioSide| {
            mixer_ids(side)
                .iter()
                .filter(|id| side.mixer.on_bus(**id) == Some(true))
                .count()
        };
        assert_eq!(feeder.out, MAX_STREAMS);
        assert_eq!(mixer_ids(&side).len(), MAX_STREAMS);
        assert_eq!(on_bus(&side), MAX_STREAMS - 20);
        assert_eq!(side.counts.refused, 0);
        // Five voices go: five more streams' sound take their places once theirs are back.
        for sink in 1..=5 {
            feeder.remove(sink);
        }
        run(&mut feeder, &mut side, &clock, &mut at, 4);
        assert_eq!(feeder.out, MAX_STREAMS);
        assert_eq!(mixer_ids(&side).len(), MAX_STREAMS);
        assert_eq!(on_bus(&side), MAX_STREAMS - 15);
        assert_eq!(side.counts.refused, 0);
    }

    #[test]
    fn a_sinks_kind_is_told_and_a_sink_with_a_stream_of_one_kind_is_not_added_as_the_other() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clock = Clock(Instant::now());
        let mut at = 0.0;
        feeder.add(1, 100).unwrap();
        feeder.add_stream_audio(2, 100, 0.5, false).unwrap();
        assert_eq!(feeder.kind_of(1), Some(StreamKind::Microphone));
        assert_eq!(feeder.kind_of(2), Some(StreamKind::StreamAudio));
        assert_eq!(feeder.kind_of(3), None);
        run(&mut feeder, &mut side, &clock, &mut at, 2);
        assert!(feeder.add_stream_audio(1, 100, 1.0, false).is_err());
        assert!(feeder.add_with(2, 100, 1.0, false).is_err());
        assert_eq!(feeder.kind_of(1), Some(StreamKind::Microphone));
        assert_eq!(feeder.kind_of(2), Some(StreamKind::StreamAudio));
        // Added again as what it is, it keeps its stream.
        feeder.add_stream_audio(2, 100, 1.0, false).unwrap();
        run(&mut feeder, &mut side, &clock, &mut at, 2);
        assert_eq!(mixer_ids(&side), [1, 2]);
        assert_eq!(feeder.out, 2);
        // Once a sink and its stream are gone, its id may come back as the other kind.
        feeder.remove(1);
        run(&mut feeder, &mut side, &clock, &mut at, 4);
        feeder.add_stream_audio(1, 100, 1.0, false).unwrap();
        run(&mut feeder, &mut side, &clock, &mut at, 2);
        assert_eq!(side.mixer.on_bus(1), Some(true));
    }

    #[test]
    fn the_callback_path_with_streams_sound_the_bus_holds_and_played_times_never_allocates_or_frees()
     {
        // Two voices with DTX and two streams' sound for 20 s, a third stream's sound coming as
        // one goes, while another thread reads every played time and writes holds all along (as
        // the presenter does): holds reached and let go, the bus moved, deafen and a person's
        // volume and mute changed, a stream's sound's own gain and mute changed, pulls of varied
        // sizes.
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let clocks = feeder.played_clocks();
        let stop = Arc::new(AtomicBool::new(false));
        let presenter = {
            let (clocks, stop) = (clocks.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut read = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    for sink in 0..6 {
                        // Held while the sender's 5th to 12th second plays, let go otherwise.
                        let played = clocks.get(sink);
                        read += u64::from(played.is_some());
                        let second = played.map_or(0, |played| played.rtp_time / 48_000);
                        let hold = if (5..12).contains(&second) {
                            90 + sink * 10
                        } else {
                            0
                        };
                        clocks.hold(sink, Duration::from_millis(hold));
                    }
                }
                read
            })
        };
        let clock = Clock(Instant::now());
        let frames = 1_000;
        let voices: Vec<Vec<Option<Vec<u8>>>> = (0..2)
            .map(|n| {
                tone_packets(300.0 + 200.0 * n as f32, 0.2, frames, move |f| {
                    (f / (35 + 9 * n)) % 3 == 2
                })
            })
            .collect();
        let sounds: Vec<Vec<u8>> = marked_packets(frames);
        feeder.add(0, 100).unwrap();
        feeder.add(1, 101).unwrap();
        feeder.add_stream_audio(2, 100, 1.0, false).unwrap();
        feeder.add_stream_audio(3, 101, 0.7, false).unwrap();
        let mut out = vec![0f32; 2 * 4_096];
        let (mut allocations, mut pulls, mut now) = (0, 0usize, 0.0);
        let sizes = [256usize, 480, 1_024, 480];
        let mut next_frame = 0;
        while next_frame < frames {
            while (next_frame as f64) * 20.0 <= now && next_frame < frames {
                let f = next_frame;
                for (sink, packets) in voices.iter().enumerate() {
                    if let Some(data) = &packets[f] {
                        feeder.packet(&received(sink as u64, f, data.clone(), clock.at(now)));
                    }
                }
                for sink in [2, 3, 4] {
                    if f % 41 != sink as usize {
                        feeder.packet(&received(sink, f, sounds[f].clone(), clock.at(now)));
                    }
                }
                match f {
                    200 => feeder.set_stream_bus(0.3, Duration::from_millis(400)),
                    300 => feeder.set_deafened(true),
                    350 => {
                        feeder.set_sender(100, Some(0.4), Some(true));
                        feeder.set_gain(2, 1.6);
                    }
                    450 => {
                        feeder.set_deafened(false);
                        feeder.set_muted(3, true);
                    }
                    500 => {
                        feeder.remove(3);
                        feeder.add_stream_audio(4, 101, 1.0, false).unwrap();
                    }
                    700 => feeder.set_stream_bus(1.0, Duration::from_millis(10)),
                    _ => {}
                }
                next_frame += 1;
            }
            let size = sizes[pulls % sizes.len()];
            let block = &mut out[..size * 2];
            block.fill(0.0);
            let ((), counted) = watched(|| side.pull(block, clock.at(now + 25.0), clock.at(now)));
            allocations += counted;
            pulls += 1;
            now += size as f64 / 48.0;
            feeder.collect();
        }
        stop.store(true, Ordering::Relaxed);
        let read = presenter.join().unwrap();
        assert_eq!(
            allocations, 0,
            "the callback allocated or freed {allocations} times"
        );
        // It went through what it was meant to: played times read, holds reached and let go.
        let stream = side.mixer.stream(2).unwrap().stats();
        println!("{pulls} pulls, {read} played times read; {stream:?}");
        assert!(pulls > 1_500 && read > 1_000, "{pulls} {read}");
        assert!(
            stream.periods_repeated > 0 && stream.periods_removed > 0,
            "{stream:?}"
        );
        assert!(!side.mixer.contains(3) && side.mixer.on_bus(4) == Some(true));
    }

    #[test]
    fn set_stream_audio_sender_updates_only_stream_audio_sinks() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        feeder.add_with(1, 77, 1.0, false).unwrap();
        feeder.add_stream_audio(2, 77, 1.0, false).unwrap();
        let mut out = [0.0f32; 960];
        let now = Instant::now();
        side.pull(&mut out, now + Duration::from_millis(20), now);

        assert_eq!(feeder.set_stream_audio_sender(77, Some(0.5), Some(true)), 1);
        assert_eq!(feeder.live.get(&1).unwrap().gain, 1.0);
        assert!(!feeder.live.get(&1).unwrap().muted);
        assert_eq!(feeder.live.get(&2).unwrap().gain, 0.5);
        assert!(feeder.live.get(&2).unwrap().muted);

        assert_eq!(feeder.set_sender(77, Some(1.5), Some(true)), 1);
        assert_eq!(feeder.live.get(&1).unwrap().gain, 1.5);
        assert!(feeder.live.get(&1).unwrap().muted);
        assert_eq!(feeder.live.get(&2).unwrap().gain, 0.5);
        assert!(feeder.live.get(&2).unwrap().muted);
    }

    // ─── Cues ──────────────────────────────────────────────────────

    /// A clip of `samples` between -0.2 and 0.2, no two neighbours alike, so that a sample lost,
    /// doubled or moved shows.
    fn noise(samples: usize, seed: u32) -> CueClip {
        let mut x = seed;
        (0..samples)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 8) as f32 / (1 << 24) as f32 * 0.4 - 0.2
            })
            .collect()
    }

    /// Both sides of what `frames` frames play of `clip` at `gain` from its sample `from` on, with
    /// silence after its end.
    fn heard(clip: &CueClip, gain: f32, from: usize, frames: usize) -> Vec<f32> {
        (from..from + frames)
            .flat_map(|n| [clip.get(n).map_or(0.0, |sample| sample * gain); 2])
            .collect()
    }

    /// One pull of `frames` at `at` ms.
    fn pulled(side: &mut AudioSide, clock: &Clock, at: f64, frames: usize) -> Vec<f32> {
        let mut out = vec![0f32; 2 * frames];
        side.pull(&mut out, clock.at(at + 20.0), clock.at(at));
        out
    }

    #[test]
    fn a_cue_plays_its_samples_times_its_gain_from_the_first_frame_of_the_next_pull() {
        for frames in [256, 480, 1_024] {
            let (_feeder, mut side) = playing(1.0, HashMap::new());
            let mut cues = side.take_cue_sender().unwrap();
            let clock = Clock(Instant::now());
            assert!(
                pulled(&mut side, &clock, 0.0, frames)
                    .iter()
                    .all(|s| *s == 0.0)
            );
            let clip = noise(1_500, 7);
            assert!(cues.play(clip.clone(), 0.5, clock.at(0.0)));
            let played: Vec<f32> = (1..=8)
                .flat_map(|n| pulled(&mut side, &clock, n as f64 * 20.0, frames))
                .collect();
            assert_eq!(
                played,
                heard(&clip, 0.5, 0, 8 * frames),
                "{frames} frames a pull"
            );
        }
    }

    #[test]
    fn deafened_or_with_the_output_volume_at_0_a_cue_plays_as_it_is_and_the_voices_do_not() {
        for (volume, deafened) in [(1.0, true), (0.0, false), (0.0, true)] {
            let (mut feeder, mut side) = playing(1.0, HashMap::new());
            let mut cues = side.take_cue_sender().unwrap();
            let clock = Clock(Instant::now());
            let packets = tone_packets(440.0, 0.4, 100, |_| false);
            let clip = noise(48_000, 11);
            feeder.add(1, 100).unwrap();
            let mut played = Vec::new();
            for pull in 0..200 {
                let at = pull as f64 * 10.0;
                if pull % 2 == 0
                    && let Some(data) = &packets[pull / 2]
                {
                    feeder.packet(&received(1, pull / 2, data.clone(), clock.at(at)));
                }
                if pull == 60 {
                    assert!(rms(&played[80 * BLOCK..]) > 0.2, "the voice plays before");
                    feeder.set_output(volume, deafened);
                }
                if pull == 80 {
                    assert!(cues.play(clip.clone(), 0.8, clock.at(at)));
                }
                played.extend(pulled(&mut side, &clock, at, BLOCK));
            }
            assert!(side.mixer.contains(1));
            assert!(
                played[2 * 70 * BLOCK..2 * 80 * BLOCK]
                    .iter()
                    .all(|s| *s == 0.0)
            );
            assert_eq!(
                played[2 * 80 * BLOCK..],
                heard(&clip, 0.8, 0, 120 * BLOCK),
                "volume {volume}, deafened {deafened}"
            );
        }
    }

    #[test]
    fn a_cue_in_a_running_call_adds_to_the_mix_and_to_the_echo_cancellers_reference() {
        let packets = tone_packets(440.0, 0.3, 100, |_| false);
        let clip = noise(20_000, 3);
        let clock = Clock(Instant::now());
        // The same call twice, without the cue and with it.
        let call = |cue: bool| {
            let (mut feeder, mut side) = playing(0.7, HashMap::new());
            let mut cues = side.take_cue_sender().unwrap();
            let (reference, mut blocks) = crate::reference::reference_ring();
            side.set_reference_tap(ReferenceTap::new(
                reference,
                crate::reference::ReferenceDrops::default(),
            ));
            feeder.add(1, 100).unwrap();
            let (mut played, mut referred) = (Vec::new(), Vec::new());
            for pull in 0..200 {
                let at = pull as f64 * 10.0;
                if pull % 2 == 0
                    && let Some(data) = &packets[pull / 2]
                {
                    feeder.packet(&received(1, pull / 2, data.clone(), clock.at(at)));
                }
                if cue && pull == 100 {
                    assert!(cues.play(clip.clone(), 0.5, clock.at(at)));
                }
                played.extend(pulled(&mut side, &clock, at, BLOCK));
                while let Ok(block) = blocks.pop() {
                    referred.extend(block.samples);
                }
            }
            (played, referred)
        };
        let (played, referred) = call(false);
        let (played_with, referred_with) = call(true);
        assert!(rms(&played[2 * 100 * BLOCK..2 * 140 * BLOCK]) > 0.1);
        assert_eq!(referred.len(), 200 * BLOCK);
        let expected = heard(&clip, 0.5, 0, 100 * BLOCK);
        assert_eq!(played[..2 * 100 * BLOCK], played_with[..2 * 100 * BLOCK]);
        for (n, sample) in expected.iter().enumerate() {
            let at = 2 * 100 * BLOCK + n;
            let added = played_with[at] - played[at];
            assert!(
                (added - sample).abs() < 1e-6,
                "sample {n}: {added}, not {sample}"
            );
        }
        for (n, pair) in expected.chunks(2).enumerate() {
            let at = 100 * BLOCK + n;
            let added = referred_with[at] - referred[at];
            assert!(
                (added - pair[0]).abs() < 1e-6,
                "frame {n}: {added}, not {}",
                pair[0]
            );
        }
    }

    #[test]
    fn four_cues_play_at_once_a_fifth_cuts_the_one_played_longest_and_the_same_one_again_starts_again()
     {
        let (_feeder, mut side) = playing(1.0, HashMap::new());
        let mut cues = side.take_cue_sender().unwrap();
        let clock = Clock(Instant::now());
        let clips: Vec<CueClip> = (1..=5).map(|seed| noise(4 * BLOCK, seed)).collect();
        let sum = |parts: &[(usize, usize)], fading: Option<(usize, usize)>| {
            let mut sum = vec![0f32; 2 * BLOCK];
            for (clip, from) in parts {
                let part = heard(&clips[*clip], 1.0, from * BLOCK, BLOCK);
                sum.iter_mut().zip(part).for_each(|(sum, s)| *sum += s);
            }
            if let Some((clip, from)) = fading {
                let start = from * BLOCK;
                let len = crate::cue::CUT_FADE_SAMPLES.min(clips[clip].len() - start);
                for i in 0..len {
                    let sample = clips[clip][start + i] * ((len - i) as f32 / len as f32);
                    sum[2 * i] += sample;
                    sum[2 * i + 1] += sample;
                }
            }
            sum
        };
        // Which clips are asked for before each pull, what plays (each clip with how many pulls of
        // it went before), and any interrupted clip fading out over `CUT_FADE_SAMPLES`.
        type Pull<'a> = (&'a [usize], &'a [(usize, usize)], Option<(usize, usize)>);
        let pulls: [Pull; 6] = [
            (&[0], &[(0, 0)], None),
            (&[1, 2, 3], &[(0, 1), (1, 0), (2, 0), (3, 0)], None),
            // With four playing, one of them can start again and cuts none; its old playback fades.
            (&[0], &[(0, 0), (1, 1), (2, 1), (3, 1)], Some((0, 2))),
            // The fifth: the first was started over since, so the second has played longest, asked
            // for before the two that began in the same pull, and its tail fades out.
            (&[4], &[(0, 1), (2, 2), (3, 2), (4, 0)], Some((1, 2))),
            (&[], &[(0, 2), (2, 3), (3, 3), (4, 1)], None),
            // Those that ended made room: the one that was cut plays again, and cuts none.
            (&[1], &[(0, 3), (4, 2), (1, 0)], None),
        ];
        for (n, (asked, expected, fading)) in pulls.into_iter().enumerate() {
            let at = n as f64 * 10.0;
            for clip in asked {
                assert!(cues.play(clips[*clip].clone(), 1.0, clock.at(at)));
            }
            let played = pulled(&mut side, &clock, at, BLOCK);
            for (n_sample, (played, sum)) in played.iter().zip(sum(expected, fading)).enumerate() {
                // The clips are summed in another order here.
                assert!(
                    (played - sum).abs() < 1e-6,
                    "pull {n}, sample {n_sample}: {played}, not {sum}"
                );
            }
        }
        let counted = side.counts.cues;
        let expected = CueCounts {
            started: 7,
            cut: 1,
            ..CueCounts::default()
        };
        assert_eq!(counted, expected);
        cues.collect();
        assert_eq!(Arc::strong_count(&clips[2]), 1, "it has ended");
        assert_eq!(
            Arc::strong_count(&clips[1]),
            2,
            "it plays, and what was cut came back"
        );
    }

    #[test]
    fn cues_starting_playing_ending_cut_and_too_late_never_allocate_or_free_in_the_callback() {
        let (mut feeder, mut side) = playing(1.0, HashMap::new());
        let mut cues = side.take_cue_sender().unwrap();
        let (reference, mut references) = crate::reference::reference_ring();
        side.set_reference_tap(ReferenceTap::new(
            reference,
            crate::reference::ReferenceDrops::default(),
        ));
        let clock = Clock(Instant::now());
        let packets = tone_packets(440.0, 0.3, 300, |_| false);
        feeder.add(1, 100).unwrap();
        let mut out = vec![0f32; 2 * 1_024];
        let mut allocations = 0;
        // Well past the clock's start, so that a cue can have been asked for long ago.
        let from = 3_000.0;
        let mut now = from;
        let mut sent = 0;
        let mut total = CueCounts::default();
        let add = |total: &mut CueCounts, counts: &CueCounts| {
            total.started += counts.started;
            total.cut += counts.cut;
            total.refused += counts.refused;
            total.late += counts.late;
        };
        let kept = noise(3_000, 1);
        let mut gone = Vec::new();
        for n in 0..600usize {
            while sent < packets.len() && from + sent as f64 * 20.0 <= now {
                if let Some(data) = &packets[sent] {
                    feeder.packet(&received(1, sent, data.clone(), clock.at(now)));
                }
                sent += 1;
            }
            if n % 5 == 0 {
                // One held here too, which starts again while it plays.
                assert!(cues.play(kept.clone(), 0.3, clock.at(now)));
            }
            if n % 20 == 0 {
                // Six nobody holds once they are handed over: they cut others and each other, and
                // the last was asked for too long ago.
                for seed in 0..6 {
                    let clip = noise(700 + 400 * seed, seed as u32 + 2);
                    gone.push(Arc::downgrade(&clip));
                    let asked = if seed == 5 { now - from } else { now };
                    assert!(cues.play(clip, 0.2, clock.at(asked)));
                }
            }
            let frames = [256, 480, 1_024][n % 3];
            let block = &mut out[..2 * frames];
            block.fill(0.0);
            let ((), counted) = watched(|| side.pull(block, clock.at(now + 20.0), clock.at(now)));
            allocations += counted;
            now += frames as f64 / 48.0;
            for report in feeder.collect() {
                if let Report::Callback(counts) = report {
                    add(&mut total, &counts.cues);
                }
            }
            while references.pop().is_ok() {}
        }
        add(&mut total, &side.counts.cues);
        assert_eq!(allocations, 0, "allocated or freed {allocations} times");
        // 30 rounds of six, one of each too late, and 120 times the one that is held here.
        assert!(total.cut > 30, "{total:?}");
        let expected = CueCounts {
            started: 270,
            cut: total.cut,
            refused: 0,
            late: 30,
        };
        assert_eq!(total, expected);
        // Every clip came back, and was freed as it was collected here.
        cues.collect();
        for _ in 0..20 {
            now += 10.0;
            pulled(&mut side, &clock, now, BLOCK);
        }
        cues.collect();
        assert_eq!(gone.len(), 180);
        assert!(gone.iter().all(|clip| clip.strong_count() == 0));
        assert_eq!(Arc::strong_count(&kept), 1);
    }

    #[test]
    fn a_cue_whose_last_outside_reference_goes_while_it_plays_is_freed_by_who_asked_for_it() {
        let (_feeder, mut side) = playing(1.0, HashMap::new());
        let mut cues = side.take_cue_sender().unwrap();
        let clock = Clock(Instant::now());
        let clip = noise(2 * BLOCK, 5);
        let left = Arc::downgrade(&clip);
        assert!(cues.play(clip.clone(), 1.0, clock.at(0.0)));
        let mut out = vec![0f32; 2 * BLOCK];
        let pull = |side: &mut AudioSide, out: &mut [f32], at: f64| {
            out.fill(0.0);
            watched(|| side.pull(out, clock.at(at + 20.0), clock.at(at))).1
        };
        assert_eq!(pull(&mut side, &mut out, 0.0), 0);
        let second = heard(&clip, 1.0, BLOCK, BLOCK);
        drop(clip);
        // It plays on to its end, and the pull it ends in frees nothing.
        assert_eq!(pull(&mut side, &mut out, 10.0), 0);
        assert_eq!(out, second);
        assert_eq!(left.strong_count(), 1);
        let ((), freed) = watched(|| cues.collect());
        assert_eq!(
            (left.strong_count(), freed),
            (0, 0),
            "its memory waits for the weak count"
        );
        drop(left);
        // The same without a weak count: the memory itself goes where it is collected.
        assert!(cues.play(noise(BLOCK, 6), 1.0, clock.at(20.0)));
        assert_eq!(pull(&mut side, &mut out, 20.0), 0);
        let ((), freed) = watched(|| cues.collect());
        assert_eq!(freed, 1);
    }

    // ─── Program stream ────────────────────────────────────────────

    #[test]
    fn idle_program_tap_leaves_call_mix_bit_for_bit_identical_and_allocates_nothing() {
        let packets = tone_packets(440.0, 0.35, 30, |_| false);
        let call = |with_idle_tap: bool| {
            let (mut feeder, mut side) = playing(0.65, HashMap::new());
            let mut feed_guard = None;
            if with_idle_tap {
                let (feed, tap) = crate::program::program();
                side.set_program_for_test(tap);
                feed_guard = Some(feed);
            }
            let clock = Clock(Instant::now());
            let mut captured = Vec::new();
            let mut out = vec![0f32; 2 * BLOCK];
            feeder.add(1, 100).unwrap();
            for pull in 0..40usize {
                let at = pull as f64 * 10.0;
                if pull % 2 == 0
                    && let Some(data) = &packets[pull / 2]
                {
                    feeder.packet(&received(1, pull / 2, data.clone(), clock.at(at)));
                }
                out.fill(0.0);
                let ((), allocs) =
                    watched(|| side.pull(&mut out, clock.at(at + 20.0), clock.at(at)));
                if with_idle_tap && pull >= 10 {
                    assert_eq!(allocs, 0);
                }
                captured.extend(out.iter().map(|s| s.to_bits()));
            }
            assert_eq!(feed_guard.as_ref().map(|f| f.heard()).unwrap_or(0), 0);
            captured
        };
        assert_eq!(call(false), call(true));
    }

    #[test]
    fn program_plays_through_deafen_and_zero_volume_and_feeds_echo_reference() {
        let packets = tone_packets(440.0, 0.4, 10, |_| false);
        let (mut feeder, mut side) = playing(0.0, HashMap::new());
        let (own_in, mut own_out) = crate::reference::reference_ring();
        let drops = crate::reference::ReferenceDrops::default();
        side.set_reference_tap(ReferenceTap::new(own_in, drops));
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        feed.set_gain(0.5);
        let samples: Vec<f32> = (0..BLOCK)
            .flat_map(|i| {
                let l = 0.4 + (i as f32) * 1e-4;
                let r = -0.3 - (i as f32) * 1e-4;
                [l, r]
            })
            .collect();
        assert_eq!(feed.push(&samples), samples.len());
        side.set_program_for_test(tap);

        let clock = Clock(Instant::now());
        feeder.set_deafened(true);
        feeder.add(1, 100).unwrap();
        if let Some(data) = &packets[0] {
            feeder.packet(&received(1, 0, data.clone(), clock.at(0.0)));
        }

        let mut out = vec![0f32; 2 * BLOCK];
        let ((), allocs) = watched(|| side.pull(&mut out, clock.at(20.0), clock.at(0.0)));
        assert_eq!(allocs, 0);
        assert_eq!(feed.heard(), BLOCK as u64);

        for (i, pair) in out.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(pair[0], samples[i * 2] * 0.5);
            assert_eq!(pair[1], samples[i * 2 + 1] * 0.5);
        }

        // The echo canceller's reference captures the mixed mono average of the program signal.
        let ref_block = own_out.pop().expect("reference block emitted");
        for i in 0..BLOCK {
            let expected_mono = (samples[i * 2] * 0.5 + samples[i * 2 + 1] * 0.5) * 0.5;
            assert!((ref_block.samples[i] - expected_mono).abs() < 1e-6);
        }
    }

    #[test]
    fn program_callback_active_and_muted_perform_zero_allocations() {
        let (_feeder, mut side) = playing(1.0, HashMap::new());
        let (mut feed, tap) = crate::program::program();
        feed.set_running(true);
        side.set_program_for_test(tap);
        let clock = Clock(Instant::now());
        let block = vec![0.25_f32; 2 * BLOCK];
        let mut out = vec![0.0_f32; 2 * BLOCK];

        for i in 0..200 {
            if i == 100 {
                feed.set_gain(0.0);
            }
            assert_eq!(feed.push(&block), block.len());
            out.fill(0.0);
            let at = f64::from(i) * 10.0;
            let ((), allocs) = watched(|| side.pull(&mut out, clock.at(at + 20.0), clock.at(at)));
            assert_eq!(allocs, 0);
        }
        assert_eq!(feed.heard(), (200 * BLOCK) as u64);
    }

    #[test]
    fn program_callback_timing_over_10000_pulls() {
        const ITERS: usize = 10_000;
        let run = |active: bool| -> (f64, f64) {
            let (_feeder, mut side) = playing(1.0, HashMap::new());
            let mut feed_opt = None;
            if active {
                let (mut feed, tap) = crate::program::program();
                feed.set_running(true);
                feed.set_gain(0.75);
                let init = vec![0.25_f32; 2 * BLOCK];
                assert_eq!(feed.push(&init), init.len());
                side.set_program_for_test(tap);
                feed_opt = Some(feed);
            }
            let clock = Clock(Instant::now());
            let block = vec![0.25_f32; 2 * BLOCK];
            let mut out = vec![0.0_f32; 2 * BLOCK];
            let mut times_ns = Vec::with_capacity(ITERS);
            for i in 0..ITERS {
                if let Some(feed) = feed_opt.as_mut() {
                    let _ = feed.push(&block);
                }
                out.fill(0.0);
                let at = i as f64 * 10.0;
                let t0 = Instant::now();
                side.pull(&mut out, clock.at(at + 20.0), clock.at(at));
                times_ns.push(t0.elapsed().as_nanos() as u64);
            }
            times_ns.sort_unstable();
            let p99 = times_ns[(ITERS * 99) / 100] as f64 / 1000.0;
            let max = times_ns[ITERS - 1] as f64 / 1000.0;
            (p99, max)
        };
        let (base_p99, base_max) = run(false);
        let (prog_p99, prog_max) = run(true);
        eprintln!(
            "callback timing ({ITERS} pulls): without_program p99={base_p99:.2}us max={base_max:.2}us; with_program p99={prog_p99:.2}us max={prog_max:.2}us"
        );
    }

    #[test]
    fn the_call_mix_is_bit_for_bit_the_same_once_the_sources_beside_it_have_stopped_or_gone() {
        let packets = tone_packets(440.0, 0.35, 30, |_| false);
        let call = |beside: bool| {
            let (mut feeder, mut side) = playing(0.65, HashMap::new());
            let clock = Clock(Instant::now());
            let mut out = vec![0f32; 2 * BLOCK];
            let mut kept = Vec::new();
            if beside {
                let (first, tap) = crate::program::program();
                let sources = tap.sources();
                side.set_program_for_test(tap);
                kept.push(first);
                kept.extend(std::iter::from_fn(|| sources.add()));
                for feed in &mut kept {
                    feed.set_running(true);
                    assert_eq!(feed.push(&[0.3; 2 * BLOCK]), 2 * BLOCK);
                }
                side.pull(&mut out, clock.at(20.0), clock.at(0.0));
                assert!(out.iter().all(|s| *s == 1.0), "they were heard before");
                kept.iter().for_each(|feed| feed.set_running(false));
                kept.truncate(2);
            } else {
                side.pull(&mut out, clock.at(20.0), clock.at(0.0));
            }
            let mut captured = Vec::new();
            feeder.add(1, 100).unwrap();
            for pull in 0..40usize {
                let at = 10.0 + pull as f64 * 10.0;
                if pull % 2 == 0
                    && let Some(data) = &packets[pull / 2]
                {
                    feeder.packet(&received(1, pull / 2, data.clone(), clock.at(at)));
                }
                out.fill(0.0);
                side.pull(&mut out, clock.at(at + 20.0), clock.at(at));
                captured.extend(out.iter().map(|s| s.to_bits()));
            }
            assert!(captured.iter().any(|s| f32::from_bits(*s) != 0.0));
            captured
        };
        assert_eq!(call(false), call(true));
    }

    #[test]
    fn deafen_attenuation_and_the_output_volume_at_nothing_leave_every_source_as_it_was_pushed() {
        let packets = tone_packets(440.0, 0.4, 30, |_| false);
        // What two sources add to a call, which is silenced or not; and the canceller's reference.
        let call = |silenced: bool, sources: bool| {
            let (mut feeder, mut side) = playing(1.0, HashMap::new());
            let (own_in, mut own_out) = crate::reference::reference_ring();
            side.set_reference_tap(ReferenceTap::new(
                own_in,
                crate::reference::ReferenceDrops::default(),
            ));
            let (first, tap) = crate::program::program();
            let mut feeds = [first, tap.sources().add().unwrap()];
            side.set_program_for_test(tap);
            feeder.add(1, 100).unwrap();
            feeder.add_stream_audio(2, 100, 1.0, false).unwrap();
            if silenced {
                feeder.set_deafened(true);
                feeder.set_stream_bus(0.0, Duration::ZERO);
                feeder.set_master(0.0);
            }
            let clock = Clock(Instant::now());
            let mut heard = Vec::new();
            let mut reference = Vec::new();
            let mut out = vec![0f32; 2 * BLOCK];
            for pull in 0..40usize {
                let at = pull as f64 * 10.0;
                if pull % 2 == 0
                    && let Some(data) = &packets[pull / 2]
                {
                    for sink in [1, 2] {
                        feeder.packet(&received(sink, pull / 2, data.clone(), clock.at(at)));
                    }
                }
                if sources {
                    for (feed, value) in feeds.iter_mut().zip([0.125f32, 0.0625]) {
                        assert_eq!(feed.push(&[value; 2 * BLOCK]), 2 * BLOCK);
                    }
                }
                out.fill(0.0);
                side.pull(&mut out, clock.at(at + 20.0), clock.at(at));
                heard.extend_from_slice(&out);
                while let Ok(block) = own_out.pop() {
                    reference.extend_from_slice(&block.samples);
                }
            }
            (heard, reference)
        };
        // Both the voice and the stream's sound are there to be silenced.
        let (loud, _) = call(false, false);
        assert!(loud.iter().any(|s| s.abs() > 0.1));
        let (silent, _) = call(true, false);
        let settled = 20 * 2 * BLOCK;
        assert!(silent[settled..].iter().all(|s| *s == 0.0));

        let (heard, reference) = call(true, true);
        assert!(heard[settled..].iter().all(|s| *s == 0.1875), "unscaled");
        assert_eq!(reference.len(), heard.len() / 2);
        assert!(reference[settled / 2..].iter().all(|s| *s == 0.1875));
        // Over a call that is heard they are the same on top of it.
        let (heard, reference) = call(false, true);
        for (at, (with, without)) in heard.iter().zip(&loud).enumerate() {
            let sum = without + 0.125 + 0.0625;
            assert_eq!(*with, sum.clamp(-1.0, 1.0), "sample {at}");
        }
        for (block, frame) in reference.iter().zip(heard.as_chunks::<2>().0) {
            assert_eq!(*block, (frame[0] + frame[1]) * 0.5);
        }
    }

    #[test]
    fn sources_come_and_go_under_a_running_callback_without_a_trace_in_the_one_that_stays() {
        use std::sync::atomic::{AtomicBool, AtomicU32};

        const SCALE: f32 = (1u32 << 20) as f32;
        const ROUNDS: u32 = 20_000;
        // Two of the others can be heard in one pull, one from its place just before it went, and
        // what is played is their sum. So each sounds in every `APART`th frame only, by its number,
        // and there it is its number times 4 and 1: the lowest bits tell how many were added up,
        // in the rare case that their frames are the same. A muted one would add far more than all.
        const OTHERS_SCALE: f32 = (1u32 << 22) as f32;
        const APART: usize = 32;
        const MUTED: u32 = 1 << 20;
        // Every so many rounds one stays until it is heard, however little of the machine the
        // callback gets.
        const WAITED_FOR: u32 = 100;
        let (_feeder, mut side) = playing(1.0, HashMap::new());
        let (mut stays, tap) = crate::program::program();
        let sources = tap.sources();
        side.set_program_for_test(tap);
        stays.set_running(true);
        let done = Arc::new(AtomicBool::new(false));
        // Every source up to this one has been removed.
        let gone = Arc::new(AtomicU32::new(0));

        // The one that stays: numbered frames on the left.
        let staying = std::thread::spawn({
            let done = Arc::clone(&done);
            move || {
                let (mut next, mut block) = (1u32, [0f32; 2 * BLOCK]);
                while !done.load(Ordering::Acquire) {
                    // Short of what 32-bit samples can number the numbers go round.
                    for (n, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        frame[0] = ((next + n as u32) % (1 << 19)) as f32 / SCALE;
                    }
                    next += stays.push(&block) as u32 / 2;
                }
            }
        });
        // The others, one after another, on the right: every second one muted.
        let changing = std::thread::spawn({
            let (done, gone) = (Arc::clone(&done), Arc::clone(&gone));
            move || {
                for round in 1..=ROUNDS {
                    let mut feed = sources.add().expect("the one before is gone");
                    let muted = round % 2 == 0;
                    feed.set_gain(if muted { 0.0 } else { 1.0 });
                    let value = if muted { MUTED } else { 4 * round + 1 };
                    let mut block = vec![0f32; 2 * (64 + round as usize % 700)];
                    let frames = block.as_chunks_mut::<2>().0;
                    for frame in frames
                        .iter_mut()
                        .skip(round as usize / 2 % APART)
                        .step_by(APART)
                    {
                        frame[1] = value as f32 / OTHERS_SCALE;
                    }
                    let mut pushed = feed.push(&block);
                    feed.set_running(round % 3 == 0);
                    for _ in 0..round % 50 {
                        std::hint::spin_loop();
                    }
                    let until = Instant::now() + Duration::from_secs(10);
                    while round % WAITED_FOR == 1 && feed.heard() == 0 && Instant::now() < until {
                        if pushed == 0 {
                            // Every place is full of what was flushed, for want of a pull.
                            pushed = feed.push(&block);
                        }
                        std::thread::yield_now();
                    }
                    drop(feed);
                    gone.store(round, Ordering::Release);
                }
                done.store(true, Ordering::Release);
            }
        });

        let clock = Clock(Instant::now());
        let mut out = vec![0f32; 2 * BLOCK];
        let (mut last, mut frames, mut heard, mut pulls) = (None, 0u64, BTreeSet::new(), 0u32);
        while !done.load(Ordering::Acquire) {
            let before = gone.load(Ordering::Acquire);
            let at = f64::from(pulls) * 10.0;
            pulls += 1;
            out.fill(0.0);
            let ((), touched) = watched(|| side.pull(&mut out, clock.at(at + 20.0), clock.at(at)));
            assert_eq!(touched, 0, "allocated or freed in the callback");
            for (at, frame) in out.as_chunks::<2>().0.iter().enumerate() {
                let others = (frame[1] * OTHERS_SCALE) as u32;
                assert!(others < MUTED, "a muted source is heard");
                let (sum, count) = (others / 4, others % 4);
                assert!(
                    sum >= count * (before + 1),
                    "source {sum}, or {count} of that sum, heard after {before} was removed"
                );
                if count == 1 {
                    assert!(sum % 2 == 1 && sum as usize / 2 % APART == at % APART);
                    heard.insert(sum);
                }
                let number = (frame[0] * SCALE) as u32;
                // Dry, or the number 0 as they go round.
                if number != 0 {
                    if let Some(last) = last {
                        let on = (number + (1 << 19) - last) % (1 << 19);
                        assert!(
                            on == 1 || last == (1 << 19) - 1 && on == 2,
                            "{last}, {number}"
                        );
                    }
                    last = Some(number);
                    frames += 1;
                }
            }
        }
        changing.join().unwrap();
        staying.join().unwrap();
        println!(
            "{pulls} pulls, {frames} frames in order, {} of {ROUNDS} sources heard",
            heard.len()
        );
        // Not all that were waited for: one that found room for a few frames only may have had none
        // that sound.
        assert!(frames > 0 && heard.len() as u32 >= ROUNDS / WAITED_FOR / 2);
    }

    #[test]
    fn cues_and_sources_are_held_to_full_scale_once_and_only_when_all_are_added_up() {
        // Past full scale before the last of them is added, on whichever side of the cues it is.
        let same: CueClip = vec![0.75; 2 * BLOCK].into();
        for (cues_at, sources_at, sum) in [
            (&[0.75, 0.5][..], &[-0.5][..], 0.75),
            (&[-0.5][..], &[0.75, 0.5][..], 0.75),
            (&[0.75, 0.5][..], &[][..], 1.0),
            (&[-0.75][..], &[-0.75][..], -1.0),
        ] {
            let (_feeder, mut side) = playing(1.0, HashMap::new());
            let (reference, mut references) = crate::reference::reference_ring();
            side.set_reference_tap(ReferenceTap::new(
                reference,
                crate::reference::ReferenceDrops::default(),
            ));
            let mut cues = side.take_cue_sender().unwrap();
            let (first, tap) = crate::program::program();
            let mut feeds = [first, tap.sources().add().unwrap()];
            side.set_program_for_test(tap);
            let clock = Clock(Instant::now());
            for value in cues_at {
                let clip: CueClip = vec![*value; BLOCK].into();
                assert!(cues.play(clip, 1.0, clock.at(0.0)));
            }
            for (feed, value) in feeds.iter_mut().zip(sources_at) {
                feed.push(&[*value; 2 * BLOCK]);
            }
            let out = pulled(&mut side, &clock, 0.0, BLOCK);
            assert!(out.iter().all(|s| *s == sum), "{}, not {sum}", out[0]);
            let reference = references.pop().unwrap();
            assert!(reference.samples.iter().all(|s| *s == sum));
        }
        // The tail of a cue that was cut or started over is held to it as well.
        let (_feeder, mut side) = playing(1.0, HashMap::new());
        let mut cues = side.take_cue_sender().unwrap();
        let clock = Clock(Instant::now());
        for at in [0.0, 10.0] {
            assert!(cues.play(same.clone(), 1.0, clock.at(at)));
            let out = pulled(&mut side, &clock, at, BLOCK);
            assert!(out.iter().all(|s| (0.75..=1.0).contains(s)));
        }
    }

    #[test]
    fn neither_the_output_nor_the_echo_reference_gets_a_sample_that_is_no_number() {
        let (_feeder, mut side) = playing(1.0, HashMap::new());
        let (reference, mut references) = crate::reference::reference_ring();
        side.set_reference_tap(ReferenceTap::new(
            reference,
            crate::reference::ReferenceDrops::default(),
        ));
        let (mut feed, tap) = crate::program::program();
        side.set_program_for_test(tap);
        feed.push(&[f32::NAN, f32::INFINITY, 0.25, f32::NEG_INFINITY].repeat(BLOCK / 2));
        let out = pulled(&mut side, &Clock(Instant::now()), 0.0, BLOCK);
        assert!(
            out == [0.0, 0.0, 0.25, 0.0].repeat(BLOCK / 2),
            "{:?}",
            &out[..4]
        );
        let reference = references.pop().unwrap();
        assert_eq!(reference.samples[..4], [0.0, 0.125, 0.0, 0.125]);
        assert!(reference.samples.iter().all(|s| s.is_finite()));
    }
}
