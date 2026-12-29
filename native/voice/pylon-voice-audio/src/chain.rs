// The microphone chain (pylon-voice-capture) on a thread of its own, between the capture and the
// encoder.
//
// The capture's real-time callback copies each 10 ms block into a preallocated wait-free ring
// (rtrb) and wakes the chain's thread; that is all it does. The chain's thread runs every block
// through the chain whatever else is going on: with no call, before the microphone's transport
// has connected, while muted, while the session is paused for want of a key, between two
// sessions. So the levels (`MicLevel`, every 40 ms of audio), the speaking decisions
// (`MicSpeaking`, on each change) and the chain's figures (once a second) never stop while the
// microphone captures, and a setting changed at any time reaches the chain at the next block
// boundary: no block is dropped or processed twice for it.
//
// What leaves the chain goes, block by block, to:
// - the encoder (a `BlockSink`, in a call the microphone session's PCM queue), unless muted or
//   monitored: muted, the block is not handed over at all, and the first block after an unmute
//   is handed over as it comes;
// - the monitor (the speaker's mixer, as a local stream), while the monitor is on: the user
//   hears their own processed microphone, and nothing is sent meanwhile.
//
// Mono blocks run the whole chain; stereo blocks (Hi-Fi Voice) run it as Hi-Fi does, with no
// speech processing and the gain and the gate linked across the channels. The encoder takes
// whichever channels it was made for: a block of the other kind is folded or doubled on the way.
//
// The thread takes media priority as the encoder's does. Before each microphone block it drains
// the echo reference's ring into the chain, which aligns it by the time stamps, and restarts the
// alignment when a device changed.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{Receiver, Sender, TryRecvError},
    },
    thread::{JoinHandle, Thread},
    time::{Duration, Instant},
};

use pylon_media::audio::PcmProducer;
use pylon_voice_capture::{
    BLOCK, ChainCounts, InputMode, MicChain, PttGate, ReferenceCounts, Settings, StageStates,
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{
    AudioEvent,
    reference::{DeviceChanges, EchoReference, ReferenceBlock, ReferenceDrops},
};

/// Raw blocks between the capture and the chain: 160 ms.
pub const RAW_SLOTS: usize = 16;
/// Processed blocks between the chain and the monitor's player: 320 ms.
pub const MONITOR_SLOTS: usize = 32;
/// Blocks per report: one second.
const REPORT_BLOCKS: u32 = 100;
/// How long the chain's thread stays parked without a block before it looks at its stop flag.
const IDLE_WAIT: Duration = Duration::from_millis(100);
const MAX_SAMPLES: usize = 2 * BLOCK;

/// One captured block as it waits for the chain.
pub(crate) struct RawBlock {
    samples: [f32; MAX_SAMPLES],
    channels: u16,
    capture_time: Instant,
    discontinuity: bool,
}

/// What became of the captured blocks, since the ring was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawCounts {
    /// Taken into the ring.
    pub pushed: u64,
    /// Dropped because the ring was full: the chain's thread fell behind.
    pub dropped_full: u64,
    /// Refused for their length or channels.
    pub refused: u64,
}

#[derive(Default)]
struct RawCounters {
    pushed: AtomicU64,
    dropped_full: AtomicU64,
    refused: AtomicU64,
}

/// Reads what the capture's pushes came to, from anywhere.
#[derive(Clone, Default)]
pub struct RawQueueCounts(Arc<RawCounters>);

impl RawQueueCounts {
    pub fn get(&self) -> RawCounts {
        RawCounts {
            pushed: self.0.pushed.load(Ordering::Relaxed),
            dropped_full: self.0.dropped_full.load(Ordering::Relaxed),
            refused: self.0.refused.load(Ordering::Relaxed),
        }
    }
}

/// The capture's end of the ring. Made to be moved into the capture's real-time callback: a push
/// never blocks, allocates or locks; it wakes the chain's thread (an atomic, and a call to the OS
/// only when the thread is parked).
pub struct RawProducer {
    ring: Producer<RawBlock>,
    chain: Thread,
    counts: RawQueueCounts,
    after_drop: bool,
}

impl RawProducer {
    pub(crate) fn new(ring: Producer<RawBlock>, chain: Thread, counts: RawQueueCounts) -> Self {
        RawProducer {
            ring,
            chain,
            counts,
            after_drop: false,
        }
    }

    /// Hands over one block of 480 frames of `channels` (1 or 2, interleaved), its first frame
    /// captured at `capture_time`. False when it was dropped (counted).
    pub fn push(
        &mut self,
        samples: &[f32],
        channels: u16,
        capture_time: Instant,
        discontinuity: bool,
    ) -> bool {
        let counters = &self.counts.0;
        if !matches!(channels, 1 | 2) || samples.len() != BLOCK * usize::from(channels) {
            counters.refused.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if self.ring.is_full() {
            counters.dropped_full.fetch_add(1, Ordering::Relaxed);
            self.after_drop = true;
            return false;
        }
        let mut block = RawBlock {
            samples: [0.0; MAX_SAMPLES],
            channels,
            capture_time,
            discontinuity: discontinuity || self.after_drop,
        };
        block.samples[..samples.len()].copy_from_slice(samples);
        if self.ring.push(block).is_err() {
            counters.dropped_full.fetch_add(1, Ordering::Relaxed);
            self.after_drop = true;
            return false;
        }
        self.after_drop = false;
        counters.pushed.fetch_add(1, Ordering::Relaxed);
        self.chain.unpark();
        true
    }
}

/// One processed block for the monitor: 480 interleaved stereo frames.
pub struct MonitorBlock {
    pub samples: [f32; MAX_SAMPLES],
}

/// The monitor's ring.
pub fn monitor_ring() -> (Producer<MonitorBlock>, Consumer<MonitorBlock>) {
    RingBuffer::new(MONITOR_SLOTS)
}

/// Where the chain hands the blocks it sends: in a call the microphone session's PCM queue.
pub trait BlockSink: Send {
    /// One processed block: 480 frames of `channels` (1 or 2, interleaved), its first frame
    /// captured at `capture_time`, `discontinuity` when blocks before it were not handed over.
    fn push(&mut self, samples: &[f32], channels: u16, capture_time: Instant, discontinuity: bool);
}

/// Copies a block of `from` channels into `to` as `into` channels: stereo folded to mono by the
/// mean of its two channels, mono doubled to stereo. The length written.
fn convert(samples: &[f32], from: u16, into: u16, to: &mut [f32; MAX_SAMPLES]) -> usize {
    match (from, into) {
        (2, 1) => {
            for (m, pair) in to.iter_mut().zip(samples.as_chunks::<2>().0) {
                *m = (pair[0] + pair[1]) * 0.5;
            }
            BLOCK
        }
        (1, 2) => {
            for (pair, s) in to.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
                *pair = [*s, *s];
            }
            MAX_SAMPLES
        }
        _ => {
            to[..samples.len()].copy_from_slice(samples);
            samples.len()
        }
    }
}

impl BlockSink for PcmProducer {
    fn push(&mut self, samples: &[f32], channels: u16, capture_time: Instant, discontinuity: bool) {
        let mut block = [0.0; MAX_SAMPLES];
        let len = convert(samples, channels, self.channels(), &mut block);
        // Dropped and counted by the queue when no session runs it (before the transport is
        // connected, while paused) or when the encoder is behind.
        let _ = PcmProducer::push(self, &block[..len], capture_time, discontinuity);
    }
}

/// The speaking state the chain decides ("sound": the ring shown to others and SetSpeaking).
#[derive(Clone, Default)]
pub struct Speaking(Arc<AtomicBool>);

impl Speaking {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::Release);
    }
}

/// The microphone's levels over one tick (40 ms of audio): what the settings meter, its gate
/// marker and the connection panel show.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MicLevel {
    /// The speech-band level before the gate, smoothed, 0 to 100 (−60 to −5 dBFS): what the gate
    /// decides on and the settings bar shows.
    pub level: f32,
    /// The same reading at the capture's input, and of what is sent.
    pub input_level: f32,
    pub output_level: f32,
    pub gate_open: bool,
    /// The gate's gain at the tick's end, 0 to 1 (1 with the gate off).
    pub gate_gain: f32,
    /// The gate's threshold, on the same scale as `level`.
    pub threshold: f32,
    /// Mean power over the tick, dBFS (−inf for digital silence): as captured, and as sent.
    pub input_dbfs: f32,
    pub output_dbfs: f32,
}

/// One second of the chain.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChainReport {
    pub stages: Option<StageStates>,
    pub blocks: u32,
    pub gate_open: bool,
    pub gate_open_blocks: u32,
    /// Mean power over the second, dBFS: as captured and as sent.
    pub input_dbfs: f32,
    pub output_dbfs: f32,
    /// The speech-band readings at the end of the second, 0…100 and dBFS.
    pub input_level: f32,
    pub level: f32,
    pub output_level: f32,
    pub output_level_dbfs: f32,
    pub sound: bool,
    pub talking: bool,
    pub voice_probability: Option<f32>,
    /// Echo return loss and its enhancement as AEC3 reports them, while it runs, dB.
    pub erl_db: Option<f32>,
    pub erle_db: Option<f32>,
    pub reported_delay_ms: Option<i32>,
    pub reported_delay_min_ms: Option<i32>,
    pub reported_delay_max_ms: Option<i32>,
    pub estimated_delay_ms: Option<i32>,
    /// The output's clock against the microphone's, ppm, as of the end of the second.
    pub drift_ppm: Option<f32>,
    /// Since the chain was made.
    pub reference: ReferenceCounts,
    pub reference_queued: usize,
    /// Reference blocks the output side or the loopback could not hand over, since the start.
    pub reference_ring_drops: u64,
    /// Captured blocks the chain's ring could not take, since the start.
    pub capture_dropped: u64,
    /// What the chain cleaned and its stages' failures, since it was made.
    pub counts: ChainCounts,
    /// The gate's threshold as the Electron app stores it: 0 to 100 on the speech level scale.
    pub gate_threshold: f32,
    /// Blocks handed to the encoder over the second, and blocks not handed over (muted,
    /// monitored, or no encoder).
    pub blocks_sent: u32,
    pub blocks_held: u32,
    /// Microseconds per block on the chain's thread: mean and worst over the second.
    pub process_mean_us: f32,
    pub process_max_us: f32,
}

fn db(power: f64) -> Option<f64> {
    (power > 0.0).then(|| 10.0 * power.log10())
}

fn db_or_silence(power: f64) -> f32 {
    db(power).map_or(f32::NEG_INFINITY, |v| v as f32)
}

fn power_of(dbfs: f32) -> f64 {
    f64::from(10f32.powf(dbfs / 10.0))
}

/// What the chain's owner tells it, taken at the next block boundary.
pub(crate) enum ChainCommand {
    Settings(Settings),
    Reference(EchoReference),
    Encoder(Option<Box<dyn BlockSink>>),
    /// The input was lost: no block comes to decide on, so both decisions go off now.
    InputLost,
}

/// What the chain's owner flips at any time; read before each block.
#[derive(Default)]
pub(crate) struct MicSwitches {
    pub muted: AtomicBool,
    pub monitor: AtomicBool,
    /// `0` = `InputMode::VoiceActivity`, `1` = `InputMode::PushToTalk`.
    pub ptt_mode: AtomicU8,
    pub ptt_active: AtomicBool,
    pub stop: AtomicBool,
}

impl MicSwitches {
    pub fn input_mode(&self) -> InputMode {
        if self.ptt_mode.load(Ordering::Acquire) == 1 {
            InputMode::PushToTalk
        } else {
            InputMode::VoiceActivity
        }
    }

    pub fn set_input_mode(&self, mode: InputMode) {
        self.ptt_mode.store(
            match mode {
                InputMode::VoiceActivity => 0,
                InputMode::PushToTalk => 1,
            },
            Ordering::Release,
        );
    }
}

/// The chain and what feeds it: the two references' rings (what this end plays, and the
/// loopback of the output device), the one in use, and the device changes.
pub(crate) struct ChainProcessor {
    pub chain: MicChain,
    own: Option<Consumer<ReferenceBlock>>,
    loopback: Option<Consumer<ReferenceBlock>>,
    active: EchoReference,
    /// The device changes, and how many of them the chain has restarted its alignment for.
    changes: DeviceChanges,
    changes_seen: u64,
}

impl ChainProcessor {
    pub fn new(
        chain: MicChain,
        own: Option<Consumer<ReferenceBlock>>,
        loopback: Option<Consumer<ReferenceBlock>>,
        active: EchoReference,
        changes: DeviceChanges,
    ) -> Self {
        let changes_seen = changes.get();
        ChainProcessor {
            chain,
            own,
            loopback,
            active,
            changes,
            changes_seen,
        }
    }

    /// Takes the reference from `active` from the next block on: the alignment starts afresh.
    pub fn set_reference(&mut self, active: EchoReference) {
        if active != self.active {
            self.active = active;
            self.restart();
        }
    }

    /// What waits in the rings was stamped for the devices before: thrown away, and the chain's
    /// alignment starts afresh.
    fn restart(&mut self) {
        for ring in [&mut self.own, &mut self.loopback].into_iter().flatten() {
            while ring.pop().is_ok() {}
        }
        self.chain.restart_alignment();
    }

    /// Feeds the reference waiting, then processes one block of `channels` in place.
    fn run(
        &mut self,
        block: &mut [f32; MAX_SAMPLES],
        channels: u16,
        capture_time: Instant,
    ) -> pylon_voice_capture::BlockFacts {
        let changes = self.changes.get();
        if changes != self.changes_seen {
            self.changes_seen = changes;
            // Stamped for the devices before (a few of the new device's may go with them, which
            // costs the canceller a block or two of reference).
            self.restart();
        }
        let (active, idle) = match self.active {
            EchoReference::Own => (&mut self.own, &mut self.loopback),
            EchoReference::Loopback => (&mut self.loopback, &mut self.own),
        };
        // The reference not in use is thrown away as it comes, so its ring never fills.
        if let Some(ring) = idle {
            while ring.pop().is_ok() {}
        }
        if let Some(ring) = active {
            while let Ok(reference) = ring.pop() {
                self.chain
                    .push_reference(&reference.samples, reference.play_time);
            }
        }
        if channels == 2 {
            self.chain.process_stereo(block, capture_time)
        } else {
            let mono: &mut [f32; BLOCK] = block
                .first_chunk_mut::<BLOCK>()
                .expect("a block holds at least one channel");
            self.chain.process(mono, capture_time)
        }
    }
}

/// The chain's thread: everything it owns.
pub(crate) struct ChainWorker {
    processor: ChainProcessor,
    raw: Consumer<RawBlock>,
    commands: Receiver<ChainCommand>,
    switches: Arc<MicSwitches>,
    encoder: Option<Box<dyn BlockSink>>,
    /// Blocks were not handed to the encoder since the last one that was.
    held_since_sent: bool,
    ptt: PttGate,
    monitor: Option<Producer<MonitorBlock>>,
    events: Sender<AudioEvent>,
    speaking: Speaking,
    /// The last decisions told.
    told: (bool, bool),
    reference_drops: ReferenceDrops,
    raw_counts: RawQueueCounts,
    // The tick's sums.
    tick_blocks: u32,
    tick_input_power: f64,
    tick_output_power: f64,
    // The second's sums.
    report: ChainReport,
    input_power: f64,
    output_power: f64,
    vad_sum: f32,
    vad_blocks: u32,
    process_ns: u64,
}

/// The owner's handle on a running chain.
pub(crate) struct ChainHandle {
    pub commands: Sender<ChainCommand>,
    pub switches: Arc<MicSwitches>,
    pub speaking: Speaking,
    pub raw_counts: RawQueueCounts,
    thread: Option<JoinHandle<()>>,
}

impl ChainHandle {
    /// Tells the chain `command`, taken at its next block.
    pub fn send(&self, command: ChainCommand) {
        let _ = self.commands.send(command);
        self.wake();
    }

    pub fn wake(&self) {
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    /// Stops the thread and waits for it.
    pub fn stop(&mut self) {
        self.switches.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Drop for ChainHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Everything a chain is made with.
pub(crate) struct ChainSetup {
    pub settings: Settings,
    /// What this end plays, from the speaker's callback, and the output device's loopback.
    pub own_reference: Option<Consumer<ReferenceBlock>>,
    pub loopback_reference: Option<Consumer<ReferenceBlock>>,
    /// The one taken.
    pub reference: EchoReference,
    pub reference_drops: ReferenceDrops,
    pub changes: DeviceChanges,
    pub monitor: Option<Producer<MonitorBlock>>,
    pub muted: bool,
    pub events: Sender<AudioEvent>,
}

impl ChainWorker {
    fn new_parts(
        setup: ChainSetup,
        raw: Consumer<RawBlock>,
        commands: Receiver<ChainCommand>,
        switches: Arc<MicSwitches>,
        speaking: Speaking,
        raw_counts: RawQueueCounts,
    ) -> Box<ChainWorker> {
        Box::new(ChainWorker {
            processor: ChainProcessor::new(
                MicChain::new(setup.settings),
                setup.own_reference,
                setup.loopback_reference,
                setup.reference,
                setup.changes,
            ),
            raw,
            commands,
            switches,
            encoder: None,
            held_since_sent: false,
            ptt: PttGate::new(),
            monitor: setup.monitor,
            events: setup.events,
            speaking,
            told: (false, false),
            reference_drops: setup.reference_drops,
            raw_counts,
            tick_blocks: 0,
            tick_input_power: 0.0,
            tick_output_power: 0.0,
            report: ChainReport::default(),
            input_power: 0.0,
            output_power: 0.0,
            vad_sum: 0.0,
            vad_blocks: 0,
            process_ns: 0,
        })
    }

    /// The worker, the capture's end of its ring and where its commands go, without a thread:
    /// `spawn` runs it on one, the tests step it by hand.
    #[cfg(test)]
    pub fn new(setup: ChainSetup) -> (ChainWorker, Producer<RawBlock>, Sender<ChainCommand>) {
        let (raw_tx, raw_rx) = RingBuffer::new(RAW_SLOTS);
        let (commands_tx, commands) = std::sync::mpsc::channel();
        let switches = Arc::new(MicSwitches::default());
        switches.muted.store(setup.muted, Ordering::Release);
        let worker = ChainWorker::new_parts(
            setup,
            raw_rx,
            commands,
            switches,
            Speaking::default(),
            RawQueueCounts::default(),
        );
        (*worker, raw_tx, commands_tx)
    }

    /// Starts the chain on a thread of its own: its handle and the capture's end of its ring.
    /// The microphone chain itself is constructed inside the spawned thread so callers on small
    /// stacks (such as Windows' 1 MB main thread) only move the setup handles.
    pub fn spawn(setup: ChainSetup) -> Result<(ChainHandle, RawProducer), String> {
        let (raw_tx, raw_rx) = RingBuffer::new(RAW_SLOTS);
        let (commands_tx, commands_rx) = std::sync::mpsc::channel();
        let switches = Arc::new(MicSwitches::default());
        switches.muted.store(setup.muted, Ordering::Release);
        let speaking = Speaking::default();
        let raw_counts = RawQueueCounts::default();
        let worker_switches = switches.clone();
        let worker_speaking = speaking.clone();
        let worker_raw_counts = raw_counts.clone();
        let thread = std::thread::Builder::new()
            .name("pylon-voice-audio chain".into())
            .spawn(move || {
                let mut worker = ChainWorker::new_parts(
                    setup,
                    raw_rx,
                    commands_rx,
                    worker_switches,
                    worker_speaking,
                    worker_raw_counts,
                );
                worker.run();
            })
            .map_err(|error| format!("no thread for the microphone chain: {error}"))?;
        let producer = RawProducer::new(raw_tx, thread.thread().clone(), raw_counts.clone());
        Ok((
            ChainHandle {
                commands: commands_tx,
                switches,
                speaking,
                raw_counts,
                thread: Some(thread),
            },
            producer,
        ))
    }

    fn run(&mut self) {
        let _priority = pylon_media::priority::media_thread();
        while !self.switches.stop.load(Ordering::Acquire) {
            if !self.step() {
                self.take_commands();
                std::thread::park_timeout(IDLE_WAIT);
            }
        }
    }

    /// Takes the owner's commands. True when the input was lost: the block taken with them was
    /// captured before the loss and is not processed either.
    fn take_commands(&mut self) -> bool {
        let mut lost = false;
        loop {
            match self.commands.try_recv() {
                Ok(ChainCommand::Settings(settings)) => self.processor.chain.set_settings(settings),
                Ok(ChainCommand::Reference(active)) => self.processor.set_reference(active),
                Ok(ChainCommand::Encoder(encoder)) => {
                    self.encoder = encoder;
                    self.held_since_sent = true;
                }
                Ok(ChainCommand::InputLost) => {
                    // What waits was captured before the loss: decided on now, it would tell
                    // speaking or a level after the decisions went off.
                    while self.raw.pop().is_ok() {}
                    self.held_since_sent = true;
                    self.tick_blocks = 0;
                    self.tick_input_power = 0.0;
                    self.tick_output_power = 0.0;
                    self.processor.chain.restart_readings();
                    self.tell_speaking(false, false);
                    lost = true;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return lost,
            }
        }
    }

    /// The decisions `sound` and `talking`, told when either changed.
    fn tell_speaking(&mut self, sound: bool, talking: bool) {
        if (sound, talking) != self.told {
            self.told = (sound, talking);
            self.speaking.set(sound);
            let _ = self.events.send(AudioEvent::MicSpeaking { sound, talking });
        }
    }

    /// Processes the next block waiting, if there is one.
    pub fn step(&mut self) -> bool {
        let Ok(mut raw) = self.raw.pop() else {
            return false;
        };
        if !self.take_commands() {
            self.block(&mut raw);
        }
        true
    }

    fn block(&mut self, raw: &mut RawBlock) {
        let began = Instant::now();
        let channels = raw.channels;
        let facts = self
            .processor
            .run(&mut raw.samples, channels, raw.capture_time);
        let samples = &mut raw.samples[..BLOCK * usize::from(channels)];

        let muted = self.switches.muted.load(Ordering::Acquire);
        let monitored = self.switches.monitor.load(Ordering::Acquire);
        let input_mode = self.switches.input_mode();
        let ptt_active = self.switches.ptt_active.load(Ordering::Acquire);
        if monitored && let Some(monitor) = &mut self.monitor {
            let mut block = MonitorBlock {
                samples: [0.0; MAX_SAMPLES],
            };
            convert(samples, channels, 2, &mut block.samples);
            // A full ring: the speaker is not pulling, and nothing waits for it.
            let _ = monitor.push(block);
        }
        let ptt_open = self.ptt.process(samples, channels, input_mode, ptt_active);
        match &mut self.encoder {
            Some(encoder) if !muted && !monitored && ptt_open => {
                let discontinuity = raw.discontinuity || std::mem::take(&mut self.held_since_sent);
                encoder.push(samples, channels, raw.capture_time, discontinuity);
                self.report.blocks_sent += 1;
            }
            _ => {
                self.held_since_sent = true;
                self.report.blocks_held += 1;
            }
        }

        self.tell_speaking(facts.sound && ptt_open, facts.talking);

        // The levels on the chain's own tick, so the readings and the gate's decision are of the
        // same block as the powers, which are over the blocks since the tick before.
        self.tick_blocks += 1;
        self.tick_input_power += power_of(facts.input_dbfs);
        self.tick_output_power += power_of(facts.output_dbfs);
        if facts.tick {
            let blocks = f64::from(self.tick_blocks);
            let level = MicLevel {
                level: facts.level.level,
                input_level: facts.input.level,
                output_level: facts.output.level,
                gate_open: facts.gate_open,
                gate_gain: facts.gate_gain,
                threshold: self.processor.chain.settings().gate_threshold,
                input_dbfs: db_or_silence(self.tick_input_power / blocks),
                output_dbfs: db_or_silence(self.tick_output_power / blocks),
            };
            let _ = self.events.send(AudioEvent::MicLevel(level));
            self.tick_blocks = 0;
            self.tick_input_power = 0.0;
            self.tick_output_power = 0.0;
        }

        let ns = began.elapsed().as_nanos() as u64;
        self.account(&facts, ns);
    }

    /// The second's figures, sent once a second of audio.
    fn account(&mut self, facts: &pylon_voice_capture::BlockFacts, ns: u64) {
        let r = &mut self.report;
        r.blocks += 1;
        r.gate_open = facts.gate_open;
        r.gate_open_blocks += u32::from(facts.gate_open);
        self.input_power += power_of(facts.input_dbfs);
        self.output_power += power_of(facts.output_dbfs);
        r.input_level = facts.input.level;
        r.level = facts.level.level;
        r.output_level = facts.output.level;
        r.output_level_dbfs = facts.output.wide_dbfs();
        r.sound = facts.sound;
        r.talking = facts.talking;
        r.drift_ppm = facts.drift_ppm;
        if let Some(vad) = facts.voice_probability {
            self.vad_sum += vad;
            self.vad_blocks += 1;
        }
        if let Some(echo) = facts.echo {
            r.erl_db = echo.erl_db;
            r.erle_db = echo.erle_db;
            r.estimated_delay_ms = echo.estimated_delay_ms;
            r.reported_delay_ms = Some(echo.reported_delay_ms);
            r.reported_delay_min_ms = Some(
                r.reported_delay_min_ms
                    .map_or(echo.reported_delay_ms, |m| m.min(echo.reported_delay_ms)),
            );
            r.reported_delay_max_ms = Some(
                r.reported_delay_max_ms
                    .map_or(echo.reported_delay_ms, |m| m.max(echo.reported_delay_ms)),
            );
        }
        self.process_ns += ns;
        r.process_max_us = r.process_max_us.max(ns as f32 / 1000.0);
        if r.blocks >= REPORT_BLOCKS {
            let chain = &self.processor.chain;
            r.stages = Some(chain.stage_states());
            r.reference = chain.reference_counts();
            r.reference_queued = chain.reference_queued();
            r.counts = chain.counts();
            r.gate_threshold = chain.settings().gate_threshold;
            r.reference_ring_drops = self.reference_drops.get();
            r.capture_dropped = self.raw_counts.get().dropped_full;
            r.input_dbfs = db_or_silence(self.input_power / f64::from(r.blocks));
            r.output_dbfs = db_or_silence(self.output_power / f64::from(r.blocks));
            r.voice_probability =
                (self.vad_blocks > 0).then(|| self.vad_sum / self.vad_blocks as f32);
            r.process_mean_us = self.process_ns as f32 / 1000.0 / r.blocks as f32;
            let _ = self.events.send(AudioEvent::Chain(*r));
            *r = ChainReport::default();
            self.input_power = 0.0;
            self.output_power = 0.0;
            self.vad_sum = 0.0;
            self.vad_blocks = 0;
            self.process_ns = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc::Receiver};

    use pylon_voice_capture::{NoiseSuppression, Profile, StageState};

    use super::*;
    use crate::reference::reference_ring;

    /// What a sink was handed, block by block.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<Handed>>>);

    #[derive(Clone)]
    struct Handed {
        samples: Vec<f32>,
        channels: u16,
        capture_time: Instant,
        discontinuity: bool,
    }

    impl BlockSink for Recorder {
        fn push(
            &mut self,
            samples: &[f32],
            channels: u16,
            capture_time: Instant,
            discontinuity: bool,
        ) {
            self.0.lock().unwrap().push(Handed {
                samples: samples.to_vec(),
                channels,
                capture_time,
                discontinuity,
            });
        }
    }

    impl Recorder {
        fn take(&self) -> Vec<Handed> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    /// A chain stepped by hand: its worker, the capture's end of its ring, its commands, its
    /// events, its reference rings' far ends and its encoder's recording.
    struct Rig {
        worker: ChainWorker,
        raw: Producer<RawBlock>,
        commands: Sender<ChainCommand>,
        events: Receiver<AudioEvent>,
        own: Producer<ReferenceBlock>,
        loopback: Producer<ReferenceBlock>,
        changes: DeviceChanges,
        sent: Recorder,
        t0: Instant,
        n: u64,
    }

    fn rig(settings: Settings, monitor: Option<Producer<MonitorBlock>>) -> Rig {
        let (events_tx, events) = std::sync::mpsc::channel();
        let (own, own_out) = reference_ring();
        let (loopback, loopback_out) = reference_ring();
        let changes = DeviceChanges::default();
        let (worker, raw, commands) = ChainWorker::new(ChainSetup {
            settings,
            own_reference: Some(own_out),
            loopback_reference: Some(loopback_out),
            reference: EchoReference::Own,
            reference_drops: ReferenceDrops::default(),
            changes: changes.clone(),
            monitor,
            muted: false,
            events: events_tx,
        });
        let sent = Recorder::default();
        commands
            .send(ChainCommand::Encoder(Some(Box::new(sent.clone()))))
            .unwrap();
        Rig {
            worker,
            raw,
            commands,
            events,
            own,
            loopback,
            changes,
            sent,
            t0: Instant::now(),
            n: 0,
        }
    }

    impl Rig {
        fn at(&self, n: u64) -> Instant {
            self.t0 + Duration::from_millis(10 * n)
        }

        /// One block of `channels` through the chain, captured at the next 10 ms.
        fn block(&mut self, samples: &[f32], channels: u16) {
            let mut block = RawBlock {
                samples: [0.0; MAX_SAMPLES],
                channels,
                capture_time: self.at(self.n),
                discontinuity: false,
            };
            block.samples[..samples.len()].copy_from_slice(samples);
            assert!(self.raw.push(block).is_ok());
            assert!(self.worker.step());
            self.n += 1;
        }

        fn events(&self) -> Vec<AudioEvent> {
            self.events.try_iter().collect()
        }
    }

    fn tone(n: u64, hz: f32, amplitude: f32) -> Vec<f32> {
        (0..BLOCK)
            .map(|i| {
                let t = (n as usize * BLOCK + i) as f32 / 48_000.0;
                amplitude * (std::f32::consts::TAU * hz * t).sin()
            })
            .collect()
    }

    /// White noise, the same every run.
    struct Noise(u64);

    impl Noise {
        fn block(&mut self, amplitude: f32) -> Vec<f32> {
            (0..BLOCK)
                .map(|_| {
                    self.0 = self
                        .0
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    let unit = (self.0 >> 40) as f32 / (1u64 << 24) as f32;
                    (unit * 2.0 - 1.0) * amplitude
                })
                .collect()
        }
    }

    fn power(blocks: &[Handed]) -> f64 {
        let (sum, n) = blocks.iter().fold((0f64, 0usize), |(sum, n), b| {
            (
                sum + b
                    .samples
                    .iter()
                    .map(|s| f64::from(*s) * f64::from(*s))
                    .sum::<f64>(),
                n + b.samples.len(),
            )
        });
        10.0 * (sum / n.max(1) as f64).log10()
    }

    fn quiet() -> Settings {
        Settings {
            noise_suppression: false,
            ..Settings::default()
        }
    }

    #[test]
    fn every_setting_changed_on_a_running_chain_takes_effect_with_no_block_dropped_or_repeated() {
        let mut rig = rig(quiet(), None);
        let mut noise = Noise(7);
        type Change<'a> = (u64, &'a dyn Fn(&mut Settings));
        let changes: [Change; 12] = [
            (40, &|s| s.echo_cancellation = true),
            (80, &|s| s.set_noise_suppression(NoiseSuppression::Rnnoise)),
            (120, &|s| {
                s.set_noise_suppression(NoiseSuppression::Standard)
            }),
            (160, &|s| s.gain_control = true),
            (200, &|s| s.mic_gain_db = 6.0),
            (240, &|s| s.gain_control = false),
            (280, &|s| s.set_noise_suppression(NoiseSuppression::Off)),
            (320, &|s| s.echo_cancellation = false),
            (360, &|s| s.mic_gain_db = 0.0),
            (400, &|s| s.gate = true),
            (440, &|s| s.gate_threshold = 100.0),
            (480, &|s| s.gate = false),
        ];
        let mut settings = quiet();
        let mut states = Vec::new();
        for n in 0..520u64 {
            if let Some((_, change)) = changes.iter().find(|(at, _)| *at == n) {
                change(&mut settings);
                rig.commands.send(ChainCommand::Settings(settings)).unwrap();
            }
            let mut block = tone(n, 440.0, 0.1);
            for (s, v) in block.iter_mut().zip(noise.block(0.01)) {
                *s += v;
            }
            let _ = rig.own.push(ReferenceBlock {
                samples: [0.0; BLOCK],
                play_time: rig.at(n) + Duration::from_millis(20),
            });
            rig.block(&block, 1);
            states.push(rig.worker.processor.chain.stage_states());
        }
        let sent = rig.sent.take();
        // Every block handed over once, in order, with no break after the first.
        assert_eq!(sent.len(), 520);
        for (n, handed) in sent.iter().enumerate() {
            assert_eq!(handed.capture_time, rig.at(n as u64), "block {n}");
            assert_eq!(handed.discontinuity, n == 0, "block {n}");
            assert_eq!(handed.channels, 1);
        }
        assert_eq!(rig.worker.processor.chain.settings(), settings);
        // Each stage switched from the block after its command: starting at once.
        assert_eq!(states[39].echo_cancellation, StageState::Off);
        assert_eq!(states[40].echo_cancellation, StageState::Starting);
        assert_eq!(states[80].noise_suppression, StageState::Starting);
        assert_eq!(states[120].noise_suppression, StageState::Stopping);
        assert_eq!(states[120].standard_noise_suppression, StageState::Starting);
        assert_eq!(states[130].standard_noise_suppression, StageState::On);
        assert_eq!(states[160].gain_control, StageState::Starting);
        assert_eq!(states[280].standard_noise_suppression, StageState::Stopping);
        assert_eq!(states[300].standard_noise_suppression, StageState::Off);
        assert_eq!(states[400].gate, StageState::On);
        assert_eq!(states[480].gate, StageState::Off);
        // The threshold out of reach is taken at the next tick: the gate closes once its 200 ms
        // hold is over, along its 30 ms ramp.
        let rms = |h: &Handed| power(std::slice::from_ref(h));
        assert!(rms(&sent[439]) > -40.0, "{}", rms(&sent[439]));
        assert!(
            rms(&sent[455]) > -40.0,
            "held 200 ms after the level last reached it"
        );
        assert!(sent[470].samples.iter().all(|s| *s == 0.0));
        // Switched off, the gate lets the audio back within its 30 ms release.
        assert!(rms(&sent[484]) > -40.0, "{}", rms(&sent[484]));
    }

    #[test]
    fn muted_levels_and_talking_keep_coming_nothing_reaches_the_encoder_and_unmute_resumes_at_the_next_block()
     {
        let mut rig = rig(quiet(), None);
        let mut levels = 0;
        let mut talking_while_muted = false;
        for n in 0..300u64 {
            if n == 100 {
                rig.worker.switches.muted.store(true, Ordering::Release);
            }
            if n == 200 {
                rig.worker.switches.muted.store(false, Ordering::Release);
            }
            // Talking all along, with a pause in the middle of the muted stretch.
            let amplitude = if (105..160).contains(&n) { 0.0 } else { 0.2 };
            rig.block(&tone(n, 300.0, amplitude), 1);
            for event in rig.events() {
                match event {
                    AudioEvent::MicLevel(_) if (100..200).contains(&n) => levels += 1,
                    AudioEvent::MicSpeaking { talking: true, .. } if (160..200).contains(&n) => {
                        talking_while_muted = true;
                    }
                    _ => {}
                }
            }
        }
        // A level every 40 ms of the muted second, and talking told again after the pause.
        assert_eq!(levels, 25);
        assert!(talking_while_muted);
        let sent = rig.sent.take();
        assert_eq!(sent.len(), 200, "nothing handed over while muted");
        assert_eq!(sent[99].capture_time, rig.at(99));
        // The first block after the unmute is handed over, marked as after a break.
        assert_eq!(sent[100].capture_time, rig.at(200));
        assert!(sent[100].discontinuity);
        assert!(!sent[101].discontinuity);
    }

    /// The output's power over the last second of five of noise at −30 dBFS through `choice`.
    fn noise_through(choice: NoiseSuppression) -> f64 {
        let mut settings = quiet();
        settings.set_noise_suppression(choice);
        let mut rig = rig(settings, None);
        let mut noise = Noise(11);
        for _ in 0..500 {
            let block = noise.block(0.055);
            rig.block(&block, 1);
        }
        let sent = rig.sent.take();
        power(&sent[400..])
    }

    #[test]
    fn standard_and_rnnoise_each_take_steady_noise_down_and_off_leaves_it() {
        let off = noise_through(NoiseSuppression::Off);
        let rnnoise = noise_through(NoiseSuppression::Rnnoise);
        let standard = noise_through(NoiseSuppression::Standard);
        // Uniform noise of 0.055 peak: −30 dBFS.
        assert!((off + 30.0).abs() < 0.5, "off {off}");
        // RNNoise takes white noise down by about 5 dB (it is trained on real rooms), WebRTC's
        // suppressor at the level Chromium runs it by about 18.
        assert!(rnnoise < off - 3.0, "rnnoise {rnnoise} against {off}");
        assert!(standard < off - 12.0, "standard {standard} against {off}");
    }

    #[test]
    fn hifi_is_stereo_in_and_out_with_no_speech_processing_and_one_gate_gain_for_both_channels() {
        let settings = Settings {
            profile: Profile::HiFi,
            echo_cancellation: true,
            noise_suppression: true,
            gain_control: true,
            gate: true,
            gate_threshold: 15.0,
            ..Settings::default()
        };
        let mut rig = rig(settings, None);
        let stereo = |n: u64, left: f32, right: f32| -> Vec<f32> {
            tone(n, 440.0, left)
                .into_iter()
                .zip(tone(n, 1_000.0, right))
                .flat_map(|(l, r)| [l, r])
                .collect()
        };
        let mut inputs = Vec::new();
        for n in 0..200u64 {
            // Loud for a second, then close to silence: the gate opens, then closes.
            let (l, r) = if n < 100 {
                (0.3, 0.1)
            } else {
                (0.0005, 0.0002)
            };
            let block = stereo(n, l, r);
            rig.block(&block, 2);
            inputs.push(block);
        }
        let sent = rig.sent.take();
        assert_eq!(sent.len(), 200);
        assert!(
            sent.iter()
                .all(|h| h.channels == 2 && h.samples.len() == 2 * BLOCK)
        );
        // Open and settled: exactly the input, the two channels apart (no fold, no processing).
        for n in 50..100 {
            assert_eq!(sent[n].samples, inputs[n], "block {n}");
        }
        let states = rig.worker.processor.chain.stage_states();
        assert_eq!(
            [
                states.echo_cancellation,
                states.noise_suppression,
                states.gain_control
            ],
            [StageState::Off; 3]
        );
        // Closing: each frame's gain the same on both channels, and it reaches 0.
        let mut ramped = false;
        for n in 100..200 {
            for (out, inp) in sent[n].samples.chunks(2).zip(inputs[n].chunks(2)) {
                if inp[0].abs() > 1e-5 && inp[1].abs() > 1e-5 {
                    let (gl, gr) = (out[0] / inp[0], out[1] / inp[1]);
                    assert!((gl - gr).abs() < 1e-4, "block {n}: {gl} against {gr}");
                    ramped |= gl > 0.01 && gl < 0.99;
                }
            }
        }
        assert!(ramped, "the gate ramped");
        assert!(sent[199].samples.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn an_encoder_of_the_other_channel_count_gets_the_block_folded_or_doubled() {
        let mut to = [0.0; MAX_SAMPLES];
        let stereo: Vec<f32> = (0..BLOCK)
            .flat_map(|i| [i as f32, i as f32 + 2.0])
            .collect();
        assert_eq!(convert(&stereo, 2, 1, &mut to), BLOCK);
        assert_eq!(to[10], 11.0);
        let mono: Vec<f32> = (0..BLOCK).map(|i| i as f32).collect();
        assert_eq!(convert(&mono, 1, 2, &mut to), MAX_SAMPLES);
        assert_eq!((to[20], to[21]), (10.0, 10.0));
    }

    #[test]
    fn with_no_encoder_the_chain_gives_levels_every_40_ms_and_speaking_as_it_changes() {
        let mut rig = rig(quiet(), None);
        rig.commands.send(ChainCommand::Encoder(None)).unwrap();
        let mut levels = Vec::new();
        let mut speaking = Vec::new();
        for n in 0..200u64 {
            let amplitude = if n < 100 { 0.2 } else { 0.0 };
            rig.block(&tone(n, 300.0, amplitude), 1);
            for event in rig.events() {
                match event {
                    AudioEvent::MicLevel(level) => levels.push((n, level)),
                    AudioEvent::MicSpeaking { sound, talking } => {
                        speaking.push((n, sound, talking))
                    }
                    _ => {}
                }
            }
        }
        assert!(rig.sent.take().is_empty());
        assert_eq!(levels.len(), 50);
        assert!(levels.windows(2).all(|w| w[1].0 - w[0].0 == 4));
        let (_, loud) = levels[20];
        assert!(
            loud.level > 50.0 && loud.gate_open && loud.gate_gain == 1.0,
            "{loud:?}"
        );
        assert_eq!(loud.threshold, 15.0);
        // A 0.2 tone: −17 dBFS over the tick, as captured and as sent.
        assert!((loud.input_dbfs + 17.0).abs() < 0.5, "{loud:?}");
        assert!((loud.output_dbfs - loud.input_dbfs).abs() < 0.1, "{loud:?}");
        let (_, silent) = levels[45];
        assert_eq!(silent.input_dbfs, f32::NEG_INFINITY);
        // On with the sound, off after it (once each).
        assert_eq!(speaking.first().map(|s| (s.1, s.2)), Some((true, true)));
        assert_eq!(speaking.last().map(|s| (s.1, s.2)), Some((false, false)));
        assert!(speaking.first().unwrap().0 < 5 && speaking.last().unwrap().0 > 100);
        assert!(!rig.worker.speaking.get());
    }

    #[test]
    fn the_chain_reports_its_second_with_the_reference_fed_and_the_samples_it_cleaned() {
        let mut rig = rig(
            Settings {
                echo_cancellation: true,
                ..quiet()
            },
            None,
        );
        for n in 0..250u64 {
            let _ = rig.own.push(ReferenceBlock {
                samples: [0.0; BLOCK],
                play_time: rig.at(n) + Duration::from_millis(30),
            });
            let mut block = tone(n, 440.0, if n < 100 { 0.1 } else { 0.0 });
            if n == 10 {
                block[3] = f32::NAN;
            }
            rig.block(&block, 1);
        }
        let reports: Vec<ChainReport> = rig
            .events()
            .into_iter()
            .filter_map(|e| match e {
                AudioEvent::Chain(report) => Some(report),
                _ => None,
            })
            .collect();
        assert_eq!(reports.len(), 2);
        let first = reports[0];
        assert_eq!(first.blocks, 100);
        assert_eq!(first.blocks_sent, 100);
        assert_eq!(first.reported_delay_max_ms, Some(30));
        assert_eq!(first.reference.fed, 100);
        assert_eq!(first.counts.input_non_finite, 1);
        assert_eq!(first.stages.unwrap().echo_cancellation, StageState::On);
        assert!(first.process_mean_us > 0.0);
    }

    #[test]
    fn a_device_change_throws_away_the_reference_stamped_for_the_devices_before() {
        let mut rig = rig(
            Settings {
                echo_cancellation: true,
                ..quiet()
            },
            None,
        );
        let block = |rig: &mut Rig, ahead_ms: u64| {
            let n = rig.n;
            let _ = rig.own.push(ReferenceBlock {
                samples: [0.01; BLOCK],
                play_time: rig.at(n) + Duration::from_millis(ahead_ms),
            });
            rig.block(&[0.0; BLOCK], 1);
        };
        // A Bluetooth output: 200 ms between the mixer and the loudspeaker.
        for _ in 0..100 {
            block(&mut rig, 200);
        }
        let queued = rig.worker.processor.chain.reference_queued();
        assert!(queued >= 14, "{queued}");
        // The output moves to speakers (20 ms); its stream's event bumps the changes.
        rig.changes.bump();
        for _ in 0..100 {
            block(&mut rig, 20);
        }
        let counts = rig.worker.processor.chain.reference_counts();
        assert_eq!(
            (counts.restarts, counts.dropped_restart, counts.late),
            (1, queued as u64, 0),
            "{counts:?}"
        );
        // Nothing more without another change.
        for _ in 0..100 {
            block(&mut rig, 20);
        }
        assert_eq!(rig.worker.processor.chain.reference_counts().restarts, 1);
    }

    #[test]
    fn the_reference_taken_switches_between_own_and_loopback_at_the_next_block() {
        let mut rig = rig(
            Settings {
                echo_cancellation: true,
                ..quiet()
            },
            None,
        );
        let step = |rig: &mut Rig| {
            let n = rig.n;
            let reference = ReferenceBlock {
                samples: [0.0; BLOCK],
                play_time: rig.at(n) + Duration::from_millis(20),
            };
            let _ = rig.own.push(reference);
            let _ = rig.loopback.push(ReferenceBlock {
                samples: [0.0; BLOCK],
                play_time: rig.at(n) + Duration::from_millis(20),
            });
            rig.block(&[0.0; BLOCK], 1);
        };
        for _ in 0..50 {
            step(&mut rig);
        }
        let own = rig.worker.processor.chain.reference_counts();
        assert_eq!(own.pushed, 50, "only what this end plays");
        rig.commands
            .send(ChainCommand::Reference(EchoReference::Loopback))
            .unwrap();
        for _ in 0..50 {
            step(&mut rig);
        }
        let after = rig.worker.processor.chain.reference_counts();
        // One reference block per microphone block still, but the one waiting at the switch,
        // thrown away with the alignment, which started afresh once.
        assert_eq!((after.pushed, after.restarts), (99, 1));
        // Neither ring fills: the one not taken is emptied each block.
        assert!(rig.own.slots() > 60 && rig.loopback.slots() > 60);
    }

    #[test]
    fn the_monitor_plays_the_processed_microphone_and_nothing_is_sent_meanwhile() {
        let (mut feeder, mut side) = crate::playback::playback(
            pylon_voice_playout::PlayoutConfig::default(),
            1.0,
            std::collections::HashMap::new(),
        );
        side.output_state()
            .note(&audio_capture_core::StreamEvent::Opened {
                device_id: "speaker".into(),
            });
        // The monitor's two switches, the chain's and the speaker's, as `set_monitor` sets them.
        let monitor = side.monitor_switch();
        let mut rig = rig(quiet(), side.take_monitor_input());
        rig.worker.switches.monitor.store(true, Ordering::Release);
        monitor.set(true);
        // Deafened: the others' voices go, the monitor stays.
        feeder.set_deafened(true);
        feeder.collect();
        let mut played = Vec::new();
        let mut out = vec![0f32; 2 * BLOCK];
        for n in 0..200u64 {
            rig.block(&tone(n, 500.0, 0.2), 1);
            out.fill(0.0);
            side.pull(&mut out, rig.at(n) + Duration::from_millis(20), rig.at(n));
            played.extend(out.chunks(2).map(|pair| pair[0]));
        }
        assert!(rig.sent.take().is_empty(), "nothing sent while monitored");
        // The tone plays at its level once the monitor's 20 ms are in.
        let step = |samples: &[f32]| {
            samples
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0f32, f32::max)
        };
        let level = |samples: &[f32]| samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        let steady = &played[10 * BLOCK..];
        let peak = level(steady);
        assert!((peak - 0.2).abs() < 0.01, "{peak}");
        let own = step(steady);
        // Off: the chain hands blocks over again, and the monitor fades out over the next 10 ms
        // rather than playing out the 20 ms it holds and stopping dead.
        rig.worker.switches.monitor.store(false, Ordering::Release);
        monitor.set(false);
        let on = played.len();
        for n in 200..210u64 {
            rig.block(&tone(n, 500.0, 0.2), 1);
            out.fill(0.0);
            side.pull(&mut out, rig.at(n) + Duration::from_millis(20), rig.at(n));
            played.extend(out.chunks(2).map(|pair| pair[0]));
        }
        assert_eq!(rig.sent.take().len(), 10);
        let fading = &played[on..on + BLOCK];
        assert!(level(&fading[..48]) > 0.15, "{}", level(&fading[..48]));
        assert!(level(&fading[200..250]) < 0.13 && level(&fading[400..]) < 0.04);
        assert!(played[on + BLOCK..].iter().all(|s| *s == 0.0));
        // No step anywhere larger than the tone's own movement from one sample to the next.
        assert!(step(&played[on - BLOCK..]) <= own * 1.05, "{own}");
    }

    #[test]
    fn each_mic_level_reads_the_level_and_the_gate_of_the_block_its_powers_end_with() {
        let mut rig = rig(
            Settings {
                gate: true,
                gate_threshold: 15.0,
                ..quiet()
            },
            None,
        );
        rig.commands.send(ChainCommand::Encoder(None)).unwrap();
        // Silence, then a tone from block 9 on.
        let mut levels = Vec::new();
        for n in 0..40u64 {
            let amplitude = if n < 9 { 0.0 } else { 0.2 };
            rig.block(&tone(n, 300.0, amplitude), 1);
            for event in rig.events() {
                if let AudioEvent::MicLevel(level) = event {
                    levels.push((n, level));
                }
            }
        }
        // The first level whose powers have the tone in them reads the tone, and the gate open
        // on it: readings of the same block.
        let (n, first) = levels
            .iter()
            .find(|(_, level)| level.input_dbfs > -60.0)
            .unwrap();
        assert!(
            first.level > 15.0 && first.gate_open,
            "block {n}: {first:?}"
        );
        // And the last silent one reads silence.
        let (_, before) = levels
            .iter()
            .rev()
            .find(|(_, level)| level.input_dbfs == f32::NEG_INFINITY)
            .unwrap();
        assert!(before.level < 1.0 && !before.gate_open, "{before:?}");
    }

    #[test]
    fn a_lost_input_turns_both_speaking_decisions_off_at_once_and_the_next_device_starts_from_off()
    {
        let mut rig = rig(quiet(), None);
        for n in 0..50u64 {
            rig.block(&tone(n, 300.0, 0.2), 1);
        }
        let told: Vec<(bool, bool)> = rig
            .events()
            .into_iter()
            .filter_map(|e| match e {
                AudioEvent::MicSpeaking { sound, talking } => Some((sound, talking)),
                _ => None,
            })
            .collect();
        assert_eq!(told, [(true, true)]);
        // Lost: no block comes, and the chain's thread takes the command while it waits for one.
        rig.commands.send(ChainCommand::InputLost).unwrap();
        rig.worker.take_commands();
        let told: Vec<(bool, bool)> = rig
            .events()
            .into_iter()
            .filter_map(|e| match e {
                AudioEvent::MicSpeaking { sound, talking } => Some((sound, talking)),
                _ => None,
            })
            .collect();
        assert_eq!(told, [(false, false)]);
        assert!(!rig.worker.speaking.get());
        // The next device is silent: no hold from before the loss lights it.
        for _ in 0..50u64 {
            rig.block(&[0.0; BLOCK], 1);
        }
        assert!(
            !rig.events()
                .iter()
                .any(|e| matches!(e, AudioEvent::MicSpeaking { .. }))
        );
    }

    #[test]
    fn what_was_captured_before_a_lost_input_is_not_decided_on_after_it() {
        let mut rig = rig(quiet(), None);
        for n in 0..50u64 {
            rig.block(&tone(n, 300.0, 0.2), 1);
        }
        let _ = rig.events();
        rig.sent.take();
        // Speech still waits in the ring when the loss is told: the chain's thread takes the
        // command with the next block it pops.
        for n in 50..56u64 {
            let mut block = RawBlock {
                samples: [0.0; MAX_SAMPLES],
                channels: 1,
                capture_time: rig.at(n),
                discontinuity: false,
            };
            block.samples[..BLOCK].copy_from_slice(&tone(n, 300.0, 0.2));
            assert!(rig.raw.push(block).is_ok());
        }
        rig.n = 56;
        rig.commands.send(ChainCommand::InputLost).unwrap();
        while rig.worker.step() {}
        let after: Vec<AudioEvent> = rig.events();
        assert!(
            matches!(
                after.as_slice(),
                [AudioEvent::MicSpeaking {
                    sound: false,
                    talking: false
                }]
            ),
            "{after:?}"
        );
        assert!(
            rig.sent.take().is_empty(),
            "nothing from before the loss is sent"
        );
        // The next device's speech is decided on again.
        for _ in 0..20u64 {
            let n = rig.n;
            rig.block(&tone(n, 300.0, 0.2), 1);
        }
        let again = rig.events();
        assert!(again.iter().any(|e| matches!(
            e,
            AudioEvent::MicSpeaking {
                sound: true,
                talking: true
            }
        )));
        assert!(again.iter().any(|e| matches!(e, AudioEvent::MicLevel(_))));
        let sent = rig.sent.take();
        assert_eq!(sent.len(), 20);
        assert!(sent[0].discontinuity, "the blocks dropped are a gap");
    }

    #[test]
    fn spawning_a_chain_keeps_chain_construction_off_the_callers_stack() {
        let setup_size = std::mem::size_of::<ChainSetup>();
        let worker_size = std::mem::size_of::<ChainWorker>();
        eprintln!(
            "size_of::<ChainSetup>() = {setup_size}, size_of::<ChainWorker>() = {worker_size}"
        );
        assert!(
            setup_size <= 512,
            "ChainSetup should only carry lightweight setup handles: got {setup_size} bytes"
        );
        assert!(
            worker_size <= 4_096,
            "ChainWorker should keep processing state heap-allocated: got {worker_size} bytes"
        );
        let handle = std::thread::Builder::new()
            .name("small-stack-caller".into())
            .stack_size(256 << 10)
            .spawn(|| {
                let (events_tx, _events) = std::sync::mpsc::channel();
                let (_own, own_out) = reference_ring();
                let (_loopback, loopback_out) = reference_ring();
                let (mut chain, _raw) = ChainWorker::spawn(ChainSetup {
                    settings: Settings::default(),
                    own_reference: Some(own_out),
                    loopback_reference: Some(loopback_out),
                    reference: EchoReference::Own,
                    reference_drops: ReferenceDrops::default(),
                    changes: DeviceChanges::default(),
                    monitor: None,
                    muted: false,
                    events: events_tx,
                })
                .expect("spawn chain from a 256 KB stack");
                chain.stop();
            })
            .expect("spawn small-stack caller");
        handle
            .join()
            .expect("caller completed without stack overflow");
    }
}
