// What the receiving session hands out, counted and printed: a thread of its own drains the
// decrypted packets, prints one JSON line a second for each sink, and with `--dump-opus` writes
// each sender's packets to a file, and with `--speaker` hands every packet to the playback
// (`pylon_voice_audio::Feeder`), adding and removing each sink's stream with the sink and printing the
// playback's figures each second. The session's own once-a-second statistics (decryption drops
// by reason, loss) come in beside the packets, from the session's events.
//
// The packets are someone's voice: nothing here logs their bytes. They go only to the dump files
// and the playback.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_media::{AudioLevel, DecryptDrops, ReceivedAudio, RecvStats, SinkId};
use pylon_voice_playout::PlayoutStats;
use pylon_voice_signal::{LocalId, NodeId, Snowflake};
use serde_json::{Value, json};
use tracing::{info, warn};

use pylon_voice_audio::{CallbackCounts, Feeder, FeederCounts, Report};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::{
    debug_stats::DebugNews,
    emit,
    session::{SessionEvent, SessionEventSink},
};

/// How often each sink's line is printed.
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

/// How often the playback feeder is polled for `Report::Talking` updates (at most 40 ms).
const TALK_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The dump file's first line, naming its format.
pub const DUMP_HEADER: &str = "pylon-voice-cli opus-lp 1: Opus packets at 48 kHz, each a u16 big-endian length then the packet\n";

/// A dump file's name: the sender's client id.
pub const DUMP_EXTENSION: &str = "opus-lp";

/// Who a sink receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkInfo {
    pub sink: SinkId,
    /// The sink's node on the voice socket.
    pub node: LocalId,
    pub source: NodeId,
    pub sender: Snowflake,
    pub name: Option<String>,
    /// For a stream's sound, the key of the stream it belongs to; none for a microphone.
    pub stream_key: Option<String>,
}

/// What the reporter is told besides the packets.
enum Control {
    Add(SinkInfo),
    Remove(SinkId),
    Stats(RecvStats),
    Deafen(bool),
    MasterVolume(f32),
    PeerAudio { sender: u64, gain: f32, muted: bool },
    StreamAudio { sender: u64, gain: f32, muted: bool },
    StreamBus { gain: f32, ramp: Duration },
}

/// One sink's counts.
#[derive(Debug)]
pub struct Tally {
    info: SinkInfo,
    /// Packets and bytes in the current second.
    packets: u64,
    bytes: u64,
    /// Breaks in the sequence in the current second, and the sequence numbers they skipped.
    gaps: u64,
    missing: u64,
    /// Packets at or below the highest sequence number already seen: late or repeated.
    late: u64,
    /// How far the RTP timestamp moved in the current second, in ticks: from the newest packet of
    /// the second before (or the sink's first packet) to the newest of this one.
    ts_span: u64,
    /// Consecutively numbered packets whose timestamps lie further apart than the first packet's
    /// own audio lasts, and the audio missing between them in ticks. A sender that stops sending
    /// while it has nothing to say (Opus DTX), or a forwarder that drops packets and renumbers
    /// the rest, looks like this; packets lost on the way leave a gap in the numbers instead.
    ts_jumps: u64,
    ts_jumped: u64,
    /// Consecutively numbered packets whose timestamp does not move forward.
    ts_stalls: u64,
    /// Packets of at most two bytes: an Opus frame with nothing but its header, which an encoder
    /// in DTX sends as it stops and then now and then while it stays stopped.
    dtx: u64,
    /// Packets since the sink was added.
    total: u64,
    highest: Option<u64>,
    /// The newest packet's timestamp and how long its audio lasts in ticks, when its header says.
    newest: Option<(u32, Option<u32>)>,
    /// The level of the last packet that carried one. Alone it says little: a sender that beeps
    /// once a second or twice puts the last packet before every report at the same place in its
    /// cycle, so it reads the silence floor (or the beep) for the sink's whole life.
    level: Option<AudioLevel>,
    /// In the current second: the loudest level a packet carried, the packets whose level is above
    /// the floor (-127 dBov), and the packets flagged as voice.
    loudest: Option<i8>,
    heard: u64,
    voiced: u64,
    /// From the session's last statistics, since the sink was added.
    drops: DecryptDrops,
    loss_fraction: Option<f32>,
    /// When the newest packet arrived, and the longest wait between two arrivals that ended in
    /// the current second: how long the sink heard nothing, DTX's pauses included.
    arrived: Option<Instant>,
    longest_wait: Option<Duration>,
}

impl Tally {
    pub fn new(info: SinkInfo) -> Self {
        Self {
            info,
            packets: 0,
            bytes: 0,
            gaps: 0,
            missing: 0,
            late: 0,
            ts_span: 0,
            ts_jumps: 0,
            ts_jumped: 0,
            ts_stalls: 0,
            dtx: 0,
            total: 0,
            highest: None,
            newest: None,
            level: None,
            loudest: None,
            heard: 0,
            voiced: 0,
            drops: DecryptDrops::default(),
            loss_fraction: None,
            arrived: None,
            longest_wait: None,
        }
    }

    /// A packet arrived at `at`, before `packet` counts it.
    pub fn arrival(&mut self, at: Instant) {
        if let Some(previous) = self.arrived {
            let wait = at.saturating_duration_since(previous);
            self.longest_wait = Some(self.longest_wait.map_or(wait, |longest| longest.max(wait)));
        }
        self.arrived = Some(at);
    }

    /// One packet, by its extended sequence number and RTP timestamp, with its decrypted Opus
    /// payload. A packet the session dropped because it did not open never comes here, so it
    /// shows as a gap.
    pub fn packet(
        &mut self,
        extended_seq: u64,
        timestamp: u32,
        data: &[u8],
        level: Option<AudioLevel>,
    ) {
        self.packets += 1;
        self.total += 1;
        self.bytes += data.len() as u64;
        if data.len() <= 2 {
            self.dtx += 1;
        }
        let duration = opus_duration(data);
        match self.highest {
            Some(highest) if extended_seq <= highest => self.late += 1,
            Some(highest) => {
                if extended_seq > highest + 1 {
                    self.gaps += 1;
                    self.missing += extended_seq - highest - 1;
                }
                self.highest = Some(extended_seq);
                if let Some((newest, lasts)) = self.newest {
                    // Timestamps wrap at 2^32; packets in order lie well within half of that.
                    let advance = timestamp.wrapping_sub(newest) as i32;
                    if advance > 0 {
                        self.ts_span += advance as u64;
                    }
                    if extended_seq == highest + 1 {
                        if advance <= 0 {
                            self.ts_stalls += 1;
                        } else if let Some(lasts) = lasts
                            && advance as u32 > lasts
                        {
                            self.ts_jumps += 1;
                            self.ts_jumped += u64::from(advance as u32 - lasts);
                        }
                    }
                }
                self.newest = Some((timestamp, duration));
            }
            None => {
                self.highest = Some(extended_seq);
                self.newest = Some((timestamp, duration));
            }
        }
        if let Some(level) = level {
            self.level = Some(level);
            self.loudest = Some(
                self.loudest
                    .map_or(level.dbov, |loudest| loudest.max(level.dbov)),
            );
            self.heard += u64::from(level.dbov > -127);
            self.voiced += u64::from(level.voice);
        }
    }

    /// The second's line, which starts the next second.
    pub fn line(&mut self) -> Value {
        let line = json!({
            "event": "sink_stats",
            "sink": self.info.sink,
            "node": self.info.node,
            "source": self.info.source,
            "sender": self.info.sender,
            "name": self.info.name,
            "packets": self.packets,
            "bytes": self.bytes,
            "highest_seq": self.highest,
            "gaps": self.gaps,
            "missing": self.missing,
            "late": self.late,
            "ts_span_ms": ticks_to_ms(self.ts_span),
            "ts_jumps": self.ts_jumps,
            "ts_jumped_ms": ticks_to_ms(self.ts_jumped),
            "ts_stalls": self.ts_stalls,
            "dtx_packets": self.dtx,
            "packets_total": self.total,
            "last_packet_level_dbov": self.level.map(|level| level.dbov),
            "last_packet_voice": self.level.map(|level| level.voice),
            "loudest_dbov": self.loudest,
            "heard_packets": self.heard,
            "voice_packets": self.voiced,
            "decrypt_drops": self.drops,
            "loss_fraction": self.loss_fraction,
            "longest_arrival_gap_ms": self.longest_wait.map(|wait| wait.as_secs_f64() * 1000.0),
        });
        self.longest_wait = None;
        self.packets = 0;
        self.bytes = 0;
        self.gaps = 0;
        self.missing = 0;
        self.late = 0;
        self.ts_span = 0;
        self.ts_jumps = 0;
        self.ts_jumped = 0;
        self.ts_stalls = 0;
        self.dtx = 0;
        self.loudest = None;
        self.heard = 0;
        self.voiced = 0;
        line
    }
}

/// Opus's RTP clock: 48 kHz whatever the audio's own rate (RFC 7587).
const TICKS_PER_MS: u64 = 48;

/// Ticks at 48 kHz in milliseconds, to a tenth.
fn ticks_to_ms(ticks: u64) -> f64 {
    (ticks * 10 / TICKS_PER_MS) as f64 / 10.0
}

/// How long an Opus packet's audio lasts, in ticks at 48 kHz, from its table of contents
/// (RFC 6716, 3.1). `None` for an empty packet, or a code 3 packet without its frame count.
pub fn opus_duration(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    // A frame's length in tenths of a millisecond: SILK, then hybrid, then CELT.
    let frame_tenths: u32 = match config {
        0..=11 => [100, 200, 400, 600][usize::from(config % 4)],
        12..=15 => [100, 200][usize::from(config % 2)],
        _ => [25, 50, 100, 200][usize::from(config % 4)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet.get(1)? & 0x3f),
    };
    Some(frame_tenths * frames * TICKS_PER_MS as u32 / 10)
}

/// Writes one packet: its length, u16 big-endian, then its bytes. Opus packets are at most a
/// few kilobytes; one that does not fit the length is refused.
pub fn write_packet(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let length = u16::try_from(data.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a packet of {} bytes does not fit the length", data.len()),
        )
    })?;
    out.write_all(&length.to_be_bytes())?;
    out.write_all(data)
}

/// The dump files, one per sender, opened when its first packet comes.
struct Dumps {
    dir: PathBuf,
    files: HashMap<Snowflake, Option<BufWriter<File>>>,
}

impl Dumps {
    fn path(dir: &Path, sender: &Snowflake) -> PathBuf {
        dir.join(format!("{sender}.{DUMP_EXTENSION}"))
    }

    /// Opens a sender's file for appending, with the header when it is new: a sender who leaves
    /// and comes back goes on in the same file.
    fn open(dir: &Path, sender: &Snowflake) -> io::Result<BufWriter<File>> {
        let path = Self::path(dir, sender);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let mut out = BufWriter::new(file);
        if out.get_ref().metadata()?.len() == 0 {
            out.write_all(DUMP_HEADER.as_bytes())?;
        }
        info!(path = %path.display(), "dumping Opus");
        Ok(out)
    }

    /// A sender whose file fails is dumped no further.
    fn write(&mut self, sender: &Snowflake, data: &[u8]) {
        let dir = &self.dir;
        let slot =
            self.files
                .entry(sender.clone())
                .or_insert_with(|| match Self::open(dir, sender) {
                    Ok(out) => Some(out),
                    Err(error) => {
                        warn!(%sender, "cannot open the Opus dump: {error}");
                        None
                    }
                });
        if let Some(out) = slot
            && let Err(error) = write_packet(out, data)
        {
            warn!(%sender, "the Opus dump failed, no more for this sender: {error}");
            *slot = None;
        }
    }

    fn flush(&mut self) {
        for (sender, out) in &mut self.files {
            if let Some(out) = out
                && let Err(error) = out.flush()
            {
                warn!(%sender, "the Opus dump did not flush: {error}");
            }
        }
    }
}

/// The reporter's thread and what feeds it besides the packets.
pub struct Reporter {
    control: Sender<Control>,
    debug: Sender<Option<SessionEventSink>>,
    talking: Option<UnboundedReceiver<(u64, bool)>>,
    thread: Option<JoinHandle<Option<Feeder>>>,
}

impl Reporter {
    /// Starts draining `packets`. With `dump`, each sender's packets go to a file in that
    /// directory; with `feeder`, every sink is played: its stream is added and removed with it,
    /// its packets handed to the playback, and the playback's figures printed each second.
    /// `peer_overrides` and `stream_overrides` seed initial per-sender `(gain, muted)` overrides
    /// applied to every future sink added. The thread ends once the receiving session has closed
    /// and the last packet is in.
    pub fn start(
        packets: Receiver<ReceivedAudio>,
        dump: Option<PathBuf>,
        feeder: Option<Feeder>,
        peer_overrides: HashMap<u64, (f32, bool)>,
        stream_overrides: HashMap<u64, (f32, bool)>,
    ) -> Result<Self, String> {
        let (control, controls) = mpsc::channel();
        let (debug, debug_asks) = mpsc::channel();
        let (talking_tx, talking_rx) = unbounded_channel();
        let dumps = dump.map(|dir| Dumps {
            dir,
            files: HashMap::new(),
        });
        let thread = std::thread::Builder::new()
            .name("pylon-voice-cli report".into())
            .spawn(move || {
                run(
                    packets,
                    controls,
                    dumps,
                    feeder,
                    peer_overrides,
                    stream_overrides,
                    talking_tx,
                    debug_asks,
                )
            })
            .map_err(|error| format!("report thread: {error}"))?;
        Ok(Self {
            control,
            debug,
            talking: Some(talking_rx),
            thread: Some(thread),
        })
    }

    pub fn take_talking(&mut self) -> Option<UnboundedReceiver<(u64, bool)>> {
        self.talking.take()
    }

    /// Counting starts with `info.sink`'s next packet. Tell it before the sink's packets can
    /// come.
    pub fn add(&self, info: SinkInfo) {
        let _ = self.control.send(Control::Add(info));
    }

    pub fn remove(&self, sink: SinkId) {
        let _ = self.control.send(Control::Remove(sink));
    }

    pub fn stats(&self, stats: RecvStats) {
        let _ = self.control.send(Control::Stats(stats));
    }

    pub fn set_deafened(&self, deafened: bool) {
        let _ = self.control.send(Control::Deafen(deafened));
    }

    pub fn set_master_volume(&self, volume: f32) {
        let _ = self.control.send(Control::MasterVolume(volume));
    }

    pub fn set_peer_audio(&self, sender: u64, gain: f32, muted: bool) {
        let _ = self.control.send(Control::PeerAudio {
            sender,
            gain,
            muted,
        });
    }

    pub fn set_stream_audio(&self, sender: u64, gain: f32, muted: bool) {
        let _ = self.control.send(Control::StreamAudio {
            sender,
            gain,
            muted,
        });
    }

    pub fn set_stream_bus(&self, gain: f32, ramp: Duration) {
        let _ = self.control.send(Control::StreamBus { gain, ramp });
    }

    /// Where each stream's playout figures go besides the lines, from the next second on. `None`:
    /// nowhere.
    pub fn set_debug(&self, sink: Option<SessionEventSink>) {
        let _ = self.debug.send(sink);
    }

    /// Waits for the thread, which ends once the receiving session is closed, and hands back the
    /// playback with none of this session's streams left in it, for the next session to use.
    pub fn finish(&mut self) -> Option<Feeder> {
        self.thread
            .take()
            .and_then(|thread| thread.join().ok().flatten())
    }
}

/// One stream's playout figures, as a line.
pub fn playout_line(info: Option<&SinkInfo>, sink: u64, stats: &PlayoutStats) -> Value {
    json!({
        "event": "playout_stats",
        "sink": sink,
        "sender": info.map(|info| &info.sender),
        "name": info.and_then(|info| info.name.as_ref()),
        // The jitter buffer's delay, without the output's latency (speaker_stats' lead_ms): what
        // reaches the ear is this plus the lead.
        "buffer_delay_ms": stats.current_delay_ms,
        "target_ms": stats.target_delay_ms,
        "jitter_ms": stats.jitter_ms,
        "packets_received": stats.packets_received,
        "lost": stats.lost,
        "fec_recovered": stats.fec_recovered,
        "concealed_ms": stats.concealed_ms,
        "late": stats.late_dropped,
        "duplicates": stats.duplicates,
        "discarded": stats.discarded,
        "underruns": stats.underruns,
        "frames_dropped": stats.frames_dropped,
        "dropped_ms": stats.dropped_ms,
        "frames_inserted": stats.frames_inserted,
        "inserted_ms": stats.inserted_ms,
        "silence_removed_ms": stats.silence_removed_ms,
        "silence_added_ms": stats.silence_added_ms,
        "comfort_ms": stats.comfort_ms,
        "restarts": stats.restarts,
    })
}

/// The output callback's figures over one second of audio, and what the network's side could
/// not hand it, as a line.
pub fn speaker_line(counts: &CallbackCounts, fed: &FeederCounts) -> Value {
    json!({
        "event": "speaker_stats",
        "pulls": counts.pulls,
        "frames": counts.frames,
        "min_pull_frames": counts.min_pull_frames,
        "max_pull_frames": counts.max_pull_frames,
        "lead_ms_min": counts.min_lead_ms,
        "lead_ms_mean": counts.mean_lead_ms,
        "lead_ms_max": counts.max_lead_ms,
        "packets_played": counts.packets,
        "packets_unknown_sink": counts.unknown_sink,
        "packets_stale_stream": counts.stale_stream,
        "adds_refused": counts.refused,
        "reports_lost": counts.reports_lost,
        "packets_fed_total": fed.packets,
        "packets_ring_full_total": fed.ring_full,
        "packets_oversize_total": fed.oversize,
        "packets_not_running_total": fed.not_running,
        "packets_before_add_total": fed.before_add,
    })
}

fn collect_feeder(
    feeder: &mut Option<Feeder>,
    tallies: &[Tally],
    talking_tx: &UnboundedSender<(u64, bool)>,
    debug: Option<&SessionEventSink>,
) {
    let Some(feeder) = feeder else {
        return;
    };
    for report in feeder.collect() {
        match report {
            Report::Stream { sink, stats } => {
                if let Some(tell) = debug {
                    let played = DebugNews::Played(SinkId(sink), Box::new(stats));
                    tell(SessionEvent::Debug(played));
                }
                let info = tallies.iter().find(|t| t.info.sink.0 == sink);
                emit(playout_line(info.map(|t| &t.info), sink, &stats));
            }
            Report::Callback(counts) => emit(speaker_line(&counts, &feeder.counts)),
            Report::Talking { sender, talking } => {
                let _ = talking_tx.send((sender, talking));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    packets: Receiver<ReceivedAudio>,
    controls: Receiver<Control>,
    mut dumps: Option<Dumps>,
    mut feeder: Option<Feeder>,
    mut peer_overrides: HashMap<u64, (f32, bool)>,
    mut stream_overrides: HashMap<u64, (f32, bool)>,
    talking_tx: UnboundedSender<(u64, bool)>,
    debug_asks: Receiver<Option<SessionEventSink>>,
) -> Option<Feeder> {
    let mut debug: Option<SessionEventSink> = None;
    let mut tallies: Vec<Tally> = Vec::new();
    let now = Instant::now();
    let mut next_report = now + REPORT_INTERVAL;
    let mut next_talk_poll = now + TALK_POLL_INTERVAL;
    loop {
        control(
            &controls,
            &mut tallies,
            &mut feeder,
            &mut peer_overrides,
            &mut stream_overrides,
        );
        let now = Instant::now();
        if now >= next_talk_poll {
            collect_feeder(&mut feeder, &tallies, &talking_tx, debug.as_ref());
            next_talk_poll = crate::timers::next_report(next_talk_poll, now, TALK_POLL_INTERVAL);
        }
        if now >= next_report {
            for tally in &mut tallies {
                emit(tally.line());
            }
            if let Some(dumps) = &mut dumps {
                dumps.flush();
            }
            collect_feeder(&mut feeder, &tallies, &talking_tx, debug.as_ref());
            // Asked once a second, not with every packet.
            if let Some(asked) = debug_asks.try_iter().last() {
                debug = asked;
            }
            next_report = crate::timers::next_report(next_report, now, REPORT_INTERVAL);
        }
        let next_wake = next_report.min(next_talk_poll);
        let packet = match packets.recv_timeout(next_wake.saturating_duration_since(now)) {
            Ok(packet) => packet,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // A sink is announced before its packets can come; take any announcement now.
        control(
            &controls,
            &mut tallies,
            &mut feeder,
            &mut peer_overrides,
            &mut stream_overrides,
        );
        // A sink already removed: its stragglers are not counted, nor played.
        let Some(tally) = tallies.iter_mut().find(|t| t.info.sink == packet.sink) else {
            continue;
        };
        tally.arrival(Instant::now());
        if let Some(feeder) = &mut feeder {
            feeder.packet(&packet);
        }
        tally.packet(
            packet.extended_seq,
            packet.timestamp,
            &packet.data,
            packet.audio_level,
        );
        if let Some(dumps) = &mut dumps {
            dumps.write(&tally.info.sender, &packet.data);
        }
    }
    if let Some(dumps) = &mut dumps {
        dumps.flush();
    }
    // The session is over: its streams leave the playback, whatever the output's state, before a
    // new session, whose sink ids start again at 1, takes it up.
    if let Some(feeder) = &mut feeder {
        feeder.end_session();
    }
    feeder
}

fn control(
    controls: &Receiver<Control>,
    tallies: &mut Vec<Tally>,
    feeder: &mut Option<Feeder>,
    peer_overrides: &mut HashMap<u64, (f32, bool)>,
    stream_overrides: &mut HashMap<u64, (f32, bool)>,
) {
    loop {
        match controls.try_recv() {
            Ok(Control::Add(info)) => {
                if let Some(feeder) = feeder {
                    let sender = info.sender.as_u64().unwrap_or_default();
                    let added = match info.stream_key {
                        Some(_) => {
                            let (gain, muted) = stream_overrides
                                .get(&sender)
                                .copied()
                                .unwrap_or((1.0, false));
                            feeder.add_stream_audio(info.sink.0, sender, gain, muted)
                        }
                        None => match peer_overrides.get(&sender).copied() {
                            Some((gain, muted)) => {
                                feeder.add_with(info.sink.0, sender, gain, muted)
                            }
                            None => feeder.add(info.sink.0, sender),
                        },
                    };
                    if let Err(error) = added {
                        warn!(sink = info.sink.0, "the sink is not played: {error}");
                    }
                }
                tallies.retain(|t| t.info.sink != info.sink);
                tallies.push(Tally::new(info));
            }
            Ok(Control::Remove(sink)) => {
                if let Some(feeder) = feeder {
                    feeder.remove(sink.0);
                }
                tallies.retain(|t| t.info.sink != sink);
            }
            Ok(Control::Stats(stats)) => {
                for sink in stats.sinks {
                    if let Some(tally) = tallies.iter_mut().find(|t| t.info.sink == sink.sink) {
                        tally.drops = sink.decrypt_drops;
                        tally.loss_fraction = sink.loss_fraction;
                    }
                }
            }
            Ok(Control::Deafen(deafened)) => {
                if let Some(feeder) = feeder {
                    feeder.set_deafened(deafened);
                }
            }
            Ok(Control::MasterVolume(volume)) => {
                if let Some(feeder) = feeder {
                    feeder.set_master(volume);
                }
            }
            Ok(Control::PeerAudio {
                sender,
                gain,
                muted,
            }) => {
                peer_overrides.insert(sender, (gain, muted));
                if let Some(feeder) = feeder {
                    feeder.set_sender(sender, Some(gain), Some(muted));
                }
            }
            Ok(Control::StreamAudio {
                sender,
                gain,
                muted,
            }) => {
                stream_overrides.insert(sender, (gain, muted));
                if let Some(feeder) = feeder {
                    feeder.set_stream_audio_sender(sender, Some(gain), Some(muted));
                }
            }
            Ok(Control::StreamBus { gain, ramp }) => {
                if let Some(feeder) = feeder {
                    feeder.set_stream_bus(gain, ramp);
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use pylon_voice_audio::StreamKind;

    use super::*;

    fn info() -> SinkInfo {
        SinkInfo {
            sink: SinkId(3),
            node: LocalId(9),
            source: serde_json::from_value(json!("77:2")).unwrap(),
            sender: Snowflake::parse("383686472366030848").unwrap(),
            name: Some("e2e-2".into()),
            stream_key: None,
        }
    }

    #[test]
    fn a_streams_sound_joins_the_playback_as_a_streams_sound_and_a_microphone_as_a_microphone() {
        let (feeder, _side) = pylon_voice_audio::playback(
            pylon_voice_audio::PlayoutConfig::default(),
            1.0,
            HashMap::new(),
        );
        let mut feeder = Some(feeder);
        let mut tallies = Vec::new();
        let (control_tx, controls) = mpsc::channel();
        let sound = SinkInfo {
            sink: SinkId(4),
            stream_key: Some("383686472366030848:3:screen".into()),
            ..info()
        };
        let mut peer_overrides = HashMap::new();
        let mut stream_overrides = HashMap::new();
        control_tx.send(Control::Add(info())).unwrap();
        control_tx.send(Control::Add(sound)).unwrap();
        control(
            &controls,
            &mut tallies,
            &mut feeder,
            &mut peer_overrides,
            &mut stream_overrides,
        );
        let feeder = feeder.unwrap();
        assert_eq!(feeder.kind_of(3), Some(StreamKind::Microphone));
        assert_eq!(feeder.kind_of(4), Some(StreamKind::StreamAudio));
        // Both are counted as any sink is.
        assert_eq!(tallies.len(), 2);
    }

    fn level(dbov: i8) -> Option<AudioLevel> {
        Some(AudioLevel { dbov, voice: true })
    }

    /// One 20 ms CELT fullband frame (config 31, code 0) of `len` bytes.
    fn frame(len: usize) -> Vec<u8> {
        let mut data = vec![0u8; len];
        data[0] = 0xf8;
        data
    }

    /// 20 ms at 48 kHz.
    const FRAME: u32 = 960;

    #[test]
    fn a_second_counts_its_packets_gaps_and_late_ones_and_the_next_starts_at_zero() {
        let mut tally = Tally::new(info());
        for seq in [100, 101, 102, 105, 106, 104, 110] {
            tally.packet(seq, seq as u32 * FRAME, &frame(80), level(-30));
        }
        let line = tally.line();
        assert_eq!(line["packets"], 7);
        assert_eq!(line["bytes"], 560);
        assert_eq!(line["highest_seq"], 110);
        // 103 and 104 skipped before 105, then 107 to 109 before 110. 104 came late after all.
        assert_eq!(line["gaps"], 2);
        assert_eq!(line["missing"], 5);
        assert_eq!(line["late"], 1);
        // Lost packets move the timestamp on but are no jump: their numbers are missing.
        assert_eq!(line["ts_span_ms"], 200.0);
        assert_eq!(line["ts_jumps"], 0);
        assert_eq!(line["last_packet_level_dbov"], -30);
        assert_eq!(line["last_packet_voice"], true);
        assert_eq!(line["sender"], "383686472366030848");
        assert_eq!(line["source"], "77:2");

        tally.packet(111, 111 * FRAME, &frame(80), None);
        let next = tally.line();
        assert_eq!(next["packets"], 1);
        assert_eq!(next["gaps"], 0);
        assert_eq!(next["late"], 0);
        assert_eq!(next["packets_total"], 8);
        // A packet without a level keeps the last one.
        assert_eq!(next["last_packet_level_dbov"], -30);
        // A silent second still has its line.
        assert_eq!(tally.line()["packets"], 0);
    }

    #[test]
    fn a_sender_that_stops_while_silent_shows_as_timestamp_jumps_between_consecutive_numbers() {
        let mut tally = Tally::new(info());
        let start = u32::MAX - 2 * FRAME;
        // Five frames of sound, a header-only frame as the encoder stops, then 160 ms unsent.
        let mut ts = start;
        for seq in 0..5 {
            tally.packet(seq, ts, &frame(240), level(-40));
            ts = ts.wrapping_add(FRAME);
        }
        tally.packet(5, ts, &[0xf8], level(-127));
        ts = ts.wrapping_add(FRAME + 8 * FRAME);
        tally.packet(6, ts, &frame(240), level(-40));
        // A repeated timestamp under a new number.
        tally.packet(7, ts, &frame(240), level(-40));
        let line = tally.line();
        assert_eq!(line["packets"], 8);
        assert_eq!(line["gaps"], 0);
        assert_eq!(line["ts_jumps"], 1);
        assert_eq!(line["ts_jumped_ms"], 160.0);
        assert_eq!(line["ts_stalls"], 1);
        assert_eq!(line["dtx_packets"], 1);
        // Across the 2^32 wrap: six frames' advance plus the jump.
        assert_eq!(line["ts_span_ms"], 280.0);

        // The next second's span starts from this one's newest packet.
        tally.packet(8, ts.wrapping_add(FRAME), &frame(240), None);
        let next = tally.line();
        assert_eq!(next["ts_span_ms"], 20.0);
        assert_eq!(next["ts_jumps"], 0);
        assert_eq!(next["ts_stalls"], 0);
        assert_eq!(next["dtx_packets"], 0);
    }

    #[test]
    fn a_beeping_sender_reads_at_the_floor_in_its_last_packet_and_at_its_beep_in_the_loudest() {
        let mut tally = Tally::new(info());
        let silent = Some(AudioLevel {
            dbov: -127,
            voice: false,
        });
        let mut seq = 0;
        for _ in 0..3 {
            // 300 ms of beep at -9 dBov, then the silence: a few silent frames still sent as
            // voice, the DTX packet, then nothing until the next second.
            for _ in 0..15 {
                tally.packet(seq, seq as u32 * FRAME, &frame(120), level(-9));
                seq += 1;
            }
            for _ in 0..5 {
                tally.packet(
                    seq,
                    seq as u32 * FRAME,
                    &frame(40),
                    Some(AudioLevel {
                        dbov: -127,
                        voice: true,
                    }),
                );
                seq += 1;
            }
            tally.packet(seq, seq as u32 * FRAME, &[0xf8], silent);
            seq += 1;
            let line = tally.line();
            // The report's tick falls in the silence every second: the last packet is the floor.
            assert_eq!(line["last_packet_level_dbov"], -127);
            assert_eq!(line["last_packet_voice"], false);
            // What the second carried: 15 packets of the beep at -9, 20 flagged as voice.
            assert_eq!(line["loudest_dbov"], -9);
            assert_eq!(line["heard_packets"], 15);
            assert_eq!(line["voice_packets"], 20);
        }
        let quiet = tally.line();
        assert_eq!(quiet["loudest_dbov"], Value::Null);
        assert_eq!(quiet["heard_packets"], 0);
    }

    #[test]
    fn an_opus_packet_lasts_what_its_table_of_contents_says() {
        // SILK 60 ms, one frame.
        assert_eq!(opus_duration(&[3 << 3]), Some(2880));
        // Hybrid 10 ms, two frames.
        assert_eq!(opus_duration(&[(14 << 3) | 1]), Some(960));
        // CELT 2.5 ms, code 3 with five frames.
        assert_eq!(opus_duration(&[(16 << 3) | 3, 5]), Some(600));
        assert_eq!(opus_duration(&[0xf8]), Some(FRAME));
        assert_eq!(opus_duration(&[(16 << 3) | 3]), None);
        assert_eq!(opus_duration(&[]), None);
    }

    #[test]
    fn a_line_names_the_decryption_drops_by_reason() {
        let mut tally = Tally::new(info());
        tally.drops = DecryptDrops {
            no_key: 2,
            auth: 1,
            ..DecryptDrops::default()
        };
        let drops = &tally.line()["decrypt_drops"];
        assert_eq!(drops["no_key"], 2);
        assert_eq!(drops["auth"], 1);
        assert_eq!(drops["replay"], 0);
    }

    #[test]
    fn packets_are_length_prefixed_big_endian() {
        let mut out = Vec::new();
        write_packet(&mut out, &[0xfc, 0x01, 0x02]).unwrap();
        write_packet(&mut out, &[]).unwrap();
        assert_eq!(out, vec![0, 3, 0xfc, 1, 2, 0, 0]);
        assert!(write_packet(&mut out, &vec![0; 70_000]).is_err());
    }

    #[test]
    fn a_dump_file_has_one_header_and_a_returning_sender_goes_on_in_it() {
        let dir = std::env::temp_dir().join(format!(
            "pylon-voice-cli-dump-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sender = Snowflake::parse("42").unwrap();
        let path = Dumps::path(&dir, &sender);
        let _ = std::fs::remove_file(&path);
        for packet in [[1u8, 2], [3, 4]] {
            let mut dumps = Dumps {
                dir: dir.clone(),
                files: HashMap::new(),
            };
            dumps.write(&sender, &packet);
            dumps.flush();
        }
        let bytes = std::fs::read(&path).unwrap();
        let body = bytes
            .strip_prefix(DUMP_HEADER.as_bytes())
            .expect("the header first");
        assert_eq!(body, [0, 2, 1, 2, 0, 2, 3, 4]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_thread_ends_once_the_session_lets_go_of_its_packets() {
        let (packets_tx, packets) = mpsc::channel();
        let mut reporter =
            Reporter::start(packets, None, None, HashMap::new(), HashMap::new()).unwrap();
        reporter.add(info());
        let packet = |sink: u64, seq: u64| ReceivedAudio {
            sink: SinkId(sink),
            seq: seq as u16,
            extended_seq: seq,
            timestamp: 0,
            marker: false,
            audio_level: None,
            arrival: Instant::now(),
            data: vec![0xfc],
        };
        packets_tx.send(packet(3, 1)).unwrap();
        packets_tx.send(packet(4, 1)).unwrap();
        reporter.remove(SinkId(3));
        drop(packets_tx);
        reporter.finish();
    }

    #[test]
    fn playout_figures_go_to_the_debug_views_only_while_asked_for() {
        let (feeder, mut side) = pylon_voice_audio::playback(
            pylon_voice_audio::PlayoutConfig::default(),
            1.0,
            HashMap::new(),
        );
        side.output_state()
            .note(&pylon_voice_audio::StreamEvent::Opened {
                device_id: "test".into(),
            });
        let mut feeder = Some(feeder);
        feeder.as_mut().unwrap().add(3, 7).unwrap();
        let (talking, _talking_rx) = unbounded_channel();
        let (told, heard) = mpsc::channel();
        let sink: SessionEventSink = std::sync::Arc::new(move |event| {
            let _ = told.send(event);
        });
        // The stream is made now that the output runs.
        collect_feeder(&mut feeder, &[], &talking, None);
        let start = Instant::now();
        let mut out = vec![0f32; 2 * 480];
        let mut pulls = 0u32;
        // Three seconds of playback, of which it is asked for in the middle one.
        for (second, asked) in [None, Some(&sink), None].into_iter().enumerate() {
            for _ in 0..100 {
                let now = start + Duration::from_millis(10) * pulls;
                side.pull(&mut out, now + Duration::from_millis(20), now);
                pulls += 1;
            }
            collect_feeder(&mut feeder, &[], &talking, asked);
            let played: Vec<SessionEvent> = heard.try_iter().collect();
            assert_eq!(played.len(), usize::from(second == 1), "second {second}");
            assert!(played.iter().all(|event| matches!(
                event,
                SessionEvent::Debug(DebugNews::Played(SinkId(3), _))
            )));
        }
    }
}
