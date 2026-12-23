// One receiving session: str0m in RTP mode through the direct API on a thread of its own, on the
// node's receive transport. Each sink is one consumer of the node. An audio sink is the Opus of
// one remote source: its packets are decrypted and handed out in the order they arrive, nothing
// more (no decoding, no jitter buffer, no reordering). A video sink is one remote picture stream:
// its packets go, still encrypted, to a worker thread of the sink's own (`video`), which puts them
// in order and hands out its pictures opened. The session's thread is the only one that touches
// str0m. It waits on a video sink's worker in one place: opening a voice packet of a sender whose
// picture the worker is opening just then, for that one decryption (1.7 ms for a 1.1 MB H264
// picture).

mod keys;
#[cfg(test)]
mod tests;
pub(crate) mod video;

pub use keys::DecryptDrops;
pub use video::{LayerSpan, ReceivedFrame, RecvCodec, SenderReport, SenderReports, TapStage, TappedPacket, VIDEO_FRAME_QUEUE, VideoSinkFailure};

use std::{
    collections::HashMap,
    fmt,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

use serde::Serialize;
use serde_json::Value;
use str0m::{
    Event as RtcEvent, Input, Output, Rtc,
    format::{Codec as RtpCodec, CodecConfig, FormatParams},
    ice::IceCreds,
    media::{Frequency, KeyframeRequestKind, MediaKind, Mid},
    rtp::{Extension, ExtensionMap, ExtensionSerializer, ExtensionValues, RtpPacket, Ssrc},
};

use crate::{
    CloseReason, Error, IceState, KEY_LEN, SourceBinding,
    av1::DEPENDENCY_DESCRIPTOR_URI,
    engine::{STATS_INTERVAL, add_opus},
    link::{self, Link, RouteLost, RouteWatch},
    wait::{RecvWait, Wake},
    params,
    restart::{self, IceRestartOutcome, Restarts},
    wire::{AudioConsumer, RecvFormat, RecvVideoWire, RecvWire, RemoteTransport, VideoConsumer},
};
use keys::Keys;
use video::{
    Gate, KEY_FRAME_INTERVAL, Opener, SessionLink, Tap, VideoCounters, WorkerParams,
    buffer::VideoPacket,
    depacketizer,
};

/// A sink's dropped packets are logged at most this often, with the counts so far, as the
/// client's worker logs them.
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// The packets waiting between the session's thread and a video sink's worker before the next is
/// dropped: some 1.1 MB, about the largest key frame a 4K share sends, so a worker still opening
/// the picture before loses none of it, and under half a second of a 20 Mbps stream, so a worker
/// that stalls longer loses packets (a gap, repaired by a key frame) rather than the session's
/// memory.
const VIDEO_PACKET_QUEUE: usize = 1024;

/// The receive buffer asked of the OS for a session with video: a second of a 16 Mbps share,
/// time for the loop to come back to the socket after any stall of its own instead of a burst of
/// a picture's packets being dropped by the OS. Linux gives at most `net.core.rmem_max`.
const VIDEO_RECEIVE_BUFFER: usize = 2 * 1024 * 1024;

/// The most datagrams one pass of the loop reads before it serves its commands and timers again:
/// a burst of a large picture does not keep a key, a removal or the stats waiting for long.
const DATAGRAMS_PER_PASS: usize = 64;

/// How long `video_sink_stats` waits for the session's thread to answer.
const STATS_DEADLINE: Duration = Duration::from_millis(250);

/// Everything `RecvSession::open` needs.
#[derive(Clone, Debug)]
pub struct RecvParams {
    /// The router's RTP capabilities, as the node sends them.
    pub router_rtp_capabilities: Value,
    /// The receive transport's parameters, as the node sends them.
    pub transport: Value,
    /// Frames are encrypted and open with the keys `set_key` gives, or with `false` they come in
    /// the clear.
    pub e2ee: bool,
    /// The call receives pictures: the router's H264, VP9 and AV1 entries with their RTX, and the
    /// video extension ids (mid, transport-wide-cc, abs-send-time, Dependency Descriptor), are
    /// registered when the session is built. A router whose audio and video ids clash still
    /// opens; every video sink is then refused.
    pub video: bool,
}

/// What the host forwards to the node untouched.
#[derive(Clone, Debug)]
pub struct RecvOpened {
    /// For `ConnectTransport` of the receive transport.
    pub dtls_parameters: Value,
}

/// One sink of a session, from `add_audio_sink` or `add_video_sink`.
pub use pylon_video_output::SinkId;

/// Whose frames a sink receives and what they were sent from, for a session with E2EE.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkE2ee {
    /// The client id of the source's owner: its keys open the frames.
    pub sender: u64,
    /// The source binding in the frame AAD, from the source's kind: for audio the microphone
    /// (tag 1) or a stream's audio (tag 4 with the stream key), for pictures the webcam (tag 2) or
    /// a stream (tag 3 with the stream key).
    pub source: SourceBinding,
}

/// One remote Opus source.
#[derive(Clone, Debug)]
pub struct AudioSinkParams {
    /// The consumer's RTP parameters, as the node sends them in `Sink`.
    pub rtp_parameters: Value,
    /// Required in a session with E2EE, `None` in one without.
    pub e2ee: Option<SinkE2ee>,
}

/// One remote picture stream.
#[derive(Clone, Debug)]
pub struct VideoSinkParams {
    /// The consumer's RTP parameters, as the node sends them in `Sink`.
    pub rtp_parameters: Value,
    /// Required in a session with E2EE: the sender, and the binding (tag 2 webcam, tag 3 with
    /// the stream key) its frames open with.
    pub e2ee: Option<SinkE2ee>,
}

/// A video sink added: its id, what it carries, and its pictures.
pub struct VideoSinkAdded {
    pub id: SinkId,
    pub codec: RecvCodec,
    /// Spatial layers the consumer's `scalabilityMode` says (1 without one).
    pub spatial_layers: u8,
    /// The sink's pictures, opened, in decode order. Bounded (`VIDEO_FRAME_QUEUE`).
    pub frames: Receiver<ReceivedFrame>,
}

impl fmt::Debug for VideoSinkAdded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoSinkAdded").field("id", &self.id).field("codec", &self.codec).field("spatial_layers", &self.spatial_layers).finish_non_exhaustive()
    }
}

/// The sender's audio level of one packet, from its `ssrc-audio-level` header extension (RFC 6464).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioLevel {
    /// In dBov, from 0 (the loudest) down to -127.
    pub dbov: i8,
    /// The sender's voice activity flag.
    pub voice: bool,
}

/// One Opus packet as it came, decrypted. It is someone's voice: its `Debug` leaves the bytes out,
/// and it is never logged.
pub struct ReceivedAudio {
    pub sink: SinkId,
    pub seq: u16,
    /// `seq` unwrapped across its wraps, as str0m counts it for the sink's stream.
    pub extended_seq: u64,
    pub timestamp: u32,
    pub marker: bool,
    /// `None` when the consumer's RTP parameters do not list the extension, or the packet does not
    /// carry it.
    pub audio_level: Option<AudioLevel>,
    /// When its datagram was read from the socket.
    pub arrival: Instant,
    pub data: Vec<u8>,
}

impl fmt::Debug for ReceivedAudio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceivedAudio")
            .field("sink", &self.sink)
            .field("seq", &self.seq)
            .field("extended_seq", &self.extended_seq)
            .field("timestamp", &self.timestamp)
            .field("marker", &self.marker)
            .field("audio_level", &self.audio_level)
            .field("arrival", &self.arrival)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// A sink's counters, in all since it was added.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SinkStats {
    pub sink: SinkId,
    /// RTP packets of the sink that came, duplicates left out, and their payload bytes.
    pub packets: u64,
    pub bytes: u64,
    /// The fraction lost in the last receiver report sent for the sink, as str0m reports it.
    pub loss_fraction: Option<f32>,
    /// NACKs sent for the sink, when its consumer takes them.
    pub nacks: u64,
    /// Packets dropped because they did not open. The others were handed out.
    pub decrypt_drops: DecryptDrops,
}

/// A video sink's counters, in all since it was added: the receiving half of the protocol's
/// `receive.video_sinks`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VideoSinkStats {
    pub sink: SinkId,
    pub codec: RecvCodec,
    /// RTP packets that came, duplicates and retransmissions counted once, and their payload bytes.
    pub packets: u64,
    pub bytes: u64,
    /// Packets that never came, after NACKs, within their repair window.
    pub packets_lost: u64,
    /// Of the last receiver report sent for the sink.
    pub loss_fraction: Option<f32>,
    /// NACKs sent for it.
    pub nacks: u64,
    /// Key frames asked for (PLI, or FIR to a consumer that takes only that).
    pub plis: u64,
    /// Key pictures received and opened.
    pub key_frames: u64,
    /// Frames (each spatial layer's frame on its own) dropped because they did not open.
    pub decrypt_drops: DecryptDrops,
    /// Pictures whose packets all came and whose frames all opened, handed on to the consumer.
    pub frames_received: u64,
    /// Pictures dropped because packets of them were missing after their repair window, or that
    /// came while waiting for a key picture (from the start, and after a picture dropped).
    pub frames_dropped_incomplete: u64,
    /// Pictures dropped because the consumer's queue and the sink's backlog behind it were full.
    pub frames_dropped_behind: u64,
    /// Why the sink cannot go on, once it cannot (`RecvEvent::VideoSinkFailed` told it).
    pub failed: Option<String>,
}

/// The session's counters, once a second after connecting.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RecvStats {
    pub ms_since_open: u64,
    pub dtls_version: Option<String>,
    /// Every open audio sink, in the order they were added.
    pub sinks: Vec<SinkStats>,
    /// Every open video sink, in the order they were added.
    pub video_sinks: Vec<VideoSinkStats>,
}

/// What a receiving session reports.
#[derive(Clone, Debug, PartialEq)]
pub enum RecvEvent {
    IceState(IceState),
    Connected,
    /// How the ICE restart a `restart_ice` began ended.
    IceRestart(IceRestartOutcome),
    /// The OS refused a send because the route to the node is gone; told once until a send gets
    /// through again.
    RouteLost(RouteLost),
    Stats(RecvStats),
    /// A video sink cannot go on: it hands out no more pictures (its channel ends), its packets
    /// are dropped and its counters stay, until it is removed. Told once per sink.
    VideoSinkFailed { sink: SinkId, reason: VideoSinkFailure, message: String },
    Error { message: String, fatal: bool },
    Closed(CloseReason),
}

pub(crate) enum Command {
    AddSink(SinkId, AudioConsumer, Option<(u64, pylon_e2ee::Source)>),
    AddVideoSink(Box<NewVideoSink>),
    RemoveSink(SinkId),
    /// A key frame for a video sink, from its worker or its decoder.
    KeyFrame(SinkId),
    /// A video sink's worker ended, and why.
    VideoFailed(SinkId, VideoSinkFailure, String),
    /// Answers with a video sink's counters now, or `None` if it is gone.
    VideoSinkStats(SinkId, Sender<Option<VideoSinkStats>>),
    SetKey(u64, pylon_e2ee::Format, u8, [u8; KEY_LEN]),
    RemoveKey(u64, u8),
    RestartIce(IceCreds, Duration),
    /// Panics on the session's thread, as a bug there would.
    #[cfg(test)]
    Panic,
    /// Answers with when the session's thread handled it.
    #[cfg(test)]
    Ping(Sender<Instant>),
    Close,
}

/// A video sink for the session's thread to declare: its worker runs already.
pub(crate) struct NewVideoSink {
    id: SinkId,
    consumer: VideoConsumer,
    sender: Option<u64>,
    packets: SyncSender<VideoPacket>,
    counters: Arc<VideoCounters>,
}

/// What a sink holds of the session's numbers, which a new sink must not share, and a video sink's
/// worker.
struct Taken {
    mid: String,
    ssrc: u32,
    rtx_ssrc: Option<u32>,
    video: Option<(Gate, Option<JoinHandle<()>>)>,
}

/// One receiving session.
pub struct RecvSession {
    commands: Sender<Command>,
    /// Wakes the session's thread for each command, which it blocks without.
    wake: Wake,
    thread: Option<JoinHandle<()>>,
    /// `None` in the clear. Shared with the session's thread and the video sinks' workers.
    keys: Option<Arc<Keys>>,
    /// What every consumer must agree with.
    wire: RecvWire,
    /// With `video`: the router's video codecs and extension ids.
    video: Option<RecvVideoWire>,
    reports: SenderReports,
    sinks: HashMap<SinkId, Taken>,
    next_sink: u64,
    /// The session thread's loop passes, for the tests that count its wakeups.
    #[cfg(test)]
    passes: Arc<std::sync::atomic::AtomicU64>,
}

/// Holds the Dependency Descriptor's id in str0m's extension map, so no other extension is read
/// under it. Nothing here reads the descriptor.
#[derive(Debug)]
struct Unread;

impl ExtensionSerializer for Unread {
    fn write_to(&self, _buf: &mut [u8], _ev: &ExtensionValues) -> usize {
        0
    }

    fn parse_value(&self, _buf: &[u8], _ev: &mut ExtensionValues) -> bool {
        false
    }

    fn is_video(&self) -> bool {
        true
    }

    fn is_audio(&self) -> bool {
        false
    }
}

/// The extension map of a session: the router's audio ids, and with `video` (whose ids fit
/// beside them) its video ids.
pub(crate) fn extension_map(wire: &RecvWire, video: Option<&RecvVideoWire>) -> ExtensionMap {
    let mut exts = ExtensionMap::empty();
    if let Some(id) = wire.mid_id {
        exts.set(id, Extension::RtpMid);
    }
    if let Some(id) = wire.twcc_id {
        exts.set(id, Extension::TransportSequenceNumber);
    }
    if let Some(id) = wire.audio_level_id {
        exts.set(id, Extension::AudioLevel);
    }
    if let Some(Ok(ids)) = video.map(|video| &video.extensions) {
        if let Some(id) = ids.mid_id {
            exts.set(id, Extension::RtpMid);
        }
        if let Some(id) = ids.twcc_id {
            exts.set(id, Extension::TransportSequenceNumber);
        }
        if let Some(id) = ids.abs_send_time_id {
            exts.set(id, Extension::AbsoluteSendTime);
        }
        if let Some(id) = ids.dependency_descriptor_id {
            exts.set(id, Extension::with_serializer(DEPENDENCY_DESCRIPTOR_URI, Unread));
        }
    }
    exts
}

/// Registers the router's video entries the session takes, each with its RTX: str0m drops a
/// packet whose payload type it has no parameters for.
pub(crate) fn add_video_codecs(config: &mut CodecConfig, video: &RecvVideoWire) {
    for entry in &video.codecs {
        let (pt, rtx) = (entry.pt.into(), Some(entry.rtx_pt.into()));
        match entry.format {
            RecvFormat::H264 { profile_level_id } => config.add_h264(pt, rtx, true, profile_level_id),
            RecvFormat::Vp9 => {
                config.add_config(pt, rtx, RtpCodec::Vp9, Frequency::NINETY_KHZ, None, FormatParams { profile_id: Some(0), ..Default::default() })
            }
            RecvFormat::Av1 { profile, level_idx, tier } => config.add_config(
                pt,
                rtx,
                RtpCodec::Av1,
                Frequency::NINETY_KHZ,
                None,
                FormatParams { profile: Some(profile), level_idx: Some(level_idx), tier: Some(tier), ..Default::default() },
            ),
        }
    }
}

impl RecvSession {
    /// Binds the socket and starts ICE and DTLS toward the node's receive transport. Returns the
    /// session, what to send the node, its events, and the packets of its audio sinks. Its sinks
    /// are numbered from 1.
    #[allow(clippy::type_complexity)]
    pub fn open(params: RecvParams) -> Result<(RecvSession, RecvOpened, Receiver<RecvEvent>, Receiver<ReceivedAudio>), Error> {
        Self::open_numbered(params, 1)
    }

    /// As `open`, its sinks numbered from `first_sink`: for a program that opens one session after
    /// another and tells their sinks apart by id alone.
    #[allow(clippy::type_complexity)]
    pub fn open_numbered(params: RecvParams, first_sink: u64) -> Result<(RecvSession, RecvOpened, Receiver<RecvEvent>, Receiver<ReceivedAudio>), Error> {
        let opened_at = Instant::now();
        let wire = RecvWire::from_router_capabilities(&params.router_rtp_capabilities)?;
        let video = params.video.then(|| RecvVideoWire::from_router_capabilities(&params.router_rtp_capabilities, &wire));
        let remote = RemoteTransport::from_json(&params.transport)?;
        let link = Link::open(remote.candidate)?;
        if video.is_some() {
            match link.enlarge_receive_buffer(VIDEO_RECEIVE_BUFFER) {
                Ok(bytes) => tracing::info!(asked = VIDEO_RECEIVE_BUFFER, bytes, "receive buffer"),
                Err(error) => tracing::warn!(%error, "receive buffer left as it was"),
            }
        }

        // str0m takes its codecs and extension ids only when it is built: the router's, which
        // every consumer of the node uses.
        let mut config = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_rtp_mode(true)
            .clear_codecs()
            .set_extension_map(extension_map(&wire, video.as_ref()))
            .set_stats_interval(Some(STATS_INTERVAL));
        // Finds a dead path within some 4 s, where str0m's own timing takes over 20.
        restart::voice_ice_timing(&mut config);
        add_opus(config.codec_config(), wire.pt);
        if let Some(video) = &video {
            add_video_codecs(config.codec_config(), video);
        }
        let mut rtc = config.build(Instant::now());
        // A call with video acknowledges every packet of its transport that carries a
        // transport-wide number from the start: the node probes the transport's bandwidth, on an
        // SSRC of its own, as soon as it connects, and takes a probe not acknowledged for a lost
        // one, which holds its estimate (and a webcam's layer) down. A voice-only call keeps
        // feedback to the packets of its sinks, from the first sink that takes it.
        let twcc_feedback = video.is_some();
        if twcc_feedback {
            rtc.direct_api().enable_twcc_feedback_for_every_packet();
        }
        link.add_candidates(&mut rtc);
        let dtls_parameters = link::connect(&mut rtc.direct_api(), &remote)?;
        let (wait, wake) = link.recv_wait()?;
        tracing::info!(
            local = %link.local,
            remote = %remote.candidate,
            pt = wire.pt,
            encrypted = params.e2ee,
            video = ?video.as_ref().map(|v| v.codecs.iter().map(|c| (c.codec.name(), c.pt)).collect::<Vec<_>>()),
            video_extensions = ?video.as_ref().map(|v| v.extensions.as_ref().err()),
            "receive session open"
        );

        let (commands, command_rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let (packets, packet_rx) = mpsc::channel();
        let keys = params.e2ee.then(|| Arc::new(Keys::default()));
        let reports = SenderReports::default();
        #[cfg(test)]
        let passes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let session = Session {
            rtc,
            link,
            wait,
            commands: command_rx,
            events: events.clone(),
            packets,
            keys: keys.clone(),
            reports: reports.clone(),
            sinks: Vec::new(),
            video_sinks: Vec::new(),
            twcc_feedback,
            opened_at,
            connected: false,
            next_stats: opened_at,
            dtls_version: None,
            restarts: Restarts::default(),
            route: RouteWatch::default(),
            #[cfg(test)]
            passes: passes.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("pylon-media receive".into())
            .spawn(move || {
                let _priority = crate::priority::media_thread();
                // A panic ends the session with an error and a close, never silently. (A release
                // build of the sidecar aborts on a panic instead.)
                if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| session.run())) {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown".into());
                    tracing::error!(%message, "receive session panicked");
                    let _ = events.send(RecvEvent::Error { message: format!("panic: {message}"), fatal: true });
                    let _ = events.send(RecvEvent::Closed(CloseReason::Error));
                }
            })
            .map_err(|e| Error::io("receive thread", e))?;

        Ok((
            RecvSession {
                commands,
                wake,
                thread: Some(thread),
                keys,
                wire,
                video,
                reports,
                sinks: HashMap::new(),
                next_sink: first_sink,
                #[cfg(test)]
                passes,
            },
            RecvOpened { dtls_parameters },
            event_rx,
            packet_rx,
        ))
    }

    fn send(&self, command: Command) -> Result<(), Error> {
        self.commands.send(command).map_err(|_| Error::Closed)?;
        self.wake.wake();
        Ok(())
    }

    /// The sender and its frames' binding for a sink of `tags`, as the session's E2EE asks.
    fn sink_e2ee(&self, e2ee: Option<SinkE2ee>, tags: [u8; 2], what: &str) -> Result<Option<(u64, pylon_e2ee::Source)>, Error> {
        match (self.keys.is_some(), e2ee) {
            (true, Some(e2ee)) => {
                if !tags.contains(&e2ee.source.tag) {
                    return Err(Error::invalid(format!("source tag {} does not send {what}", e2ee.source.tag)));
                }
                Ok(Some((e2ee.sender, e2ee.source.to_source()?)))
            }
            (true, None) => Err(Error::invalid("the session has E2EE, and the sink has no sender and source")),
            (false, Some(_)) => Err(Error::InvalidState("opened without E2EE, a sink has no keys to open with")),
            (false, None) => Ok(None),
        }
    }

    /// Refuses a sink whose mid, SSRC or RTX SSRC another sink has.
    fn check_free(&self, mid: &str, ssrcs: &[u32]) -> Result<(), Error> {
        let clash = self.sinks.iter().find(|(_, taken)| {
            taken.mid == mid || ssrcs.iter().any(|ssrc| *ssrc == taken.ssrc || Some(*ssrc) == taken.rtx_ssrc)
        });
        match clash {
            Some((id, _)) => {
                let ssrcs: Vec<String> = ssrcs.iter().map(u32::to_string).collect();
                Err(Error::invalid(format!("sink {} has mid {mid} or SSRC {} already", id.0, ssrcs.join(" or "))))
            }
            None => Ok(()),
        }
    }

    /// Receives the Opus of one consumer of the node, from its RTP parameters and, with E2EE,
    /// whose frames they are. Its packets are handed out from the next that comes: add it before
    /// the node's consumer is resumed, since packets of a consumer the session does not know are
    /// dropped.
    pub fn add_audio_sink(&mut self, sink: AudioSinkParams) -> Result<SinkId, Error> {
        let consumer = AudioConsumer::from_rtp_parameters(&sink.rtp_parameters, &self.wire)?;
        let e2ee = self.sink_e2ee(sink.e2ee, [1, 4], "Opus")?;
        self.check_free(&consumer.mid, &[consumer.ssrc])?;
        let id = SinkId(self.next_sink);
        let taken = Taken { mid: consumer.mid.clone(), ssrc: consumer.ssrc, rtx_ssrc: None, video: None };
        self.send(Command::AddSink(id, consumer, e2ee))?;
        self.next_sink += 1;
        self.sinks.insert(id, taken);
        Ok(id)
    }

    /// Receives one consumer's pictures. Refuses (with a message the host puts after
    /// `add_video_sink: `) what PROTOCOL.md's `add_video_sink` refuses that the session can tell:
    /// a session opened without video, a codec not received, an AV1 stream with spatial layers,
    /// no RTX, a payload type the session did not take, extension ids that do not fit, a mid,
    /// SSRC or RTX SSRC another sink has, a binding other than tag 2 or 3. Whether `hello.video`
    /// lists a decoder is the host's check, not the session's.
    pub fn add_video_sink(&mut self, sink: VideoSinkParams) -> Result<VideoSinkAdded, Error> {
        self.add_video(sink, None)
    }

    /// Diagnostics, not for a call's own use: `add_video_sink` with a copy of each of the sink's
    /// packets, still encrypted, sent to `tap` as it reaches the sink's worker and as the packet
    /// buffer hands it on (a full tap drops copies, never packets). The sink makes its pictures as
    /// without the tap, and is refused for the same reasons.
    pub fn add_video_sink_tapped(&mut self, sink: VideoSinkParams, tap: SyncSender<TappedPacket>) -> Result<VideoSinkAdded, Error> {
        self.add_video(sink, Some(tap))
    }

    fn add_video(&mut self, sink: VideoSinkParams, tap: Option<SyncSender<TappedPacket>>) -> Result<VideoSinkAdded, Error> {
        let Some(video) = &self.video else {
            return Err(Error::InvalidState("this call receives no video"));
        };
        let consumer = VideoConsumer::from_rtp_parameters(&sink.rtp_parameters, &self.wire, video)?;
        let e2ee = self.sink_e2ee(sink.e2ee, [2, 3], "pictures")?;
        self.check_free(&consumer.mid, &[consumer.ssrc, consumer.rtx_ssrc])?;

        let id = SinkId(self.next_sink);
        let (packets, packet_rx) = mpsc::sync_channel(VIDEO_PACKET_QUEUE);
        let (frames, frame_rx) = mpsc::sync_channel(VIDEO_FRAME_QUEUE);
        let counters = Arc::new(VideoCounters::default());
        let gate: Gate = Arc::new(Mutex::new(true));
        let sender = e2ee.as_ref().map(|(sender, _)| *sender);
        let opener = match (&self.keys, e2ee) {
            (Some(keys), Some((sender, source))) => Some(Opener { keys: keys.clone(), sender, source }),
            _ => None,
        };
        let worker = video::spawn(
            WorkerParams {
                sink: id,
                codec: consumer.codec,
                depacketizer: depacketizer(consumer.codec),
                opener,
                frames,
                gate: gate.clone(),
                session: SessionLink { commands: self.commands.clone(), wake: Some(self.wake.clone()) },
                counters: counters.clone(),
                reports: self.reports.clone(),
                tap: tap.map(Tap::new),
            },
            packet_rx,
        )
        .map_err(|e| Error::io("video sink thread", e))?;
        let added = VideoSinkAdded { id, codec: consumer.codec, spatial_layers: consumer.spatial_layers, frames: frame_rx };
        let taken = Taken { mid: consumer.mid.clone(), ssrc: consumer.ssrc, rtx_ssrc: Some(consumer.rtx_ssrc), video: Some((gate, Some(worker))) };
        // Should the session have stopped, its worker ends with the packet sender dropped here.
        self.send(Command::AddVideoSink(Box::new(NewVideoSink { id, consumer, sender, packets, counters })))?;
        self.next_sink += 1;
        self.sinks.insert(id, taken);
        Ok(added)
    }

    /// Asks the sink's sender for a key frame (RTCP PLI), at most one every 250 ms per sink; a
    /// request inside that time is merged into the next. The session asks by itself on its own
    /// rules (no key frame yet, a picture that opens after ones that did not, a gap given up);
    /// this is for the decoder's asking. A sink not added, or an audio sink: `Err`.
    pub fn request_key_frame(&self, sink: SinkId) -> Result<(), Error> {
        match self.sinks.get(&sink) {
            None => Err(Error::InvalidState("no such sink")),
            Some(Taken { video: None, .. }) => Err(Error::InvalidState("not a video sink")),
            Some(_) => self.send(Command::KeyFrame(sink)),
        }
    }

    /// The sender-report clock of every sink, for the presenter.
    pub fn sender_reports(&self) -> SenderReports {
        self.reports.clone()
    }

    /// A video sink's counters now, without waiting for the next `RecvEvent::Stats`. `None` for
    /// a sink that is not a live video sink, or if the session's thread does not answer in time.
    pub fn video_sink_stats(&self, sink: SinkId) -> Option<VideoSinkStats> {
        if !self.sinks.get(&sink).is_some_and(|taken| taken.video.is_some()) {
            return None;
        }
        let (reply, got) = mpsc::channel();
        self.send(Command::VideoSinkStats(sink, reply)).ok()?;
        got.recv_timeout(STATS_DEADLINE).ok().flatten()
    }

    /// Stops receiving a sink, and its counters go. Packets of an audio sink that the session's
    /// thread handed out before it took the removal may still be waiting in the packet channel: a
    /// caller that must see none after this filters them by `SinkId`, which is never used again.
    /// A video sink hands out no picture after this returns; its channel ends once drained.
    pub fn remove_sink(&mut self, id: SinkId) -> Result<(), Error> {
        let Some(taken) = self.sinks.get(&id) else {
            return Err(Error::InvalidState("no such sink"));
        };
        if let Some((gate, _)) = &taken.video {
            *gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
        }
        self.send(Command::RemoveSink(id))?;
        self.sinks.remove(&id);
        Ok(())
    }

    /// Sets `sender`'s frame key of `epoch` (the trailer's epoch byte), replacing one of the same
    /// epoch. Keys of other epochs stay, so frames sent before a key change still open.
    pub fn set_key(&self, sender: u64, format: u8, epoch: u8, key: [u8; KEY_LEN]) -> Result<(), Error> {
        if self.keys.is_none() {
            return Err(Error::InvalidState("opened without E2EE, there is no key to set"));
        }
        self.send(Command::SetKey(sender, params::format(format)?, epoch, key))
    }

    /// Forgets `sender`'s key of `epoch`: frames of that epoch no longer open.
    pub fn remove_key(&self, sender: u64, epoch: u8) -> Result<(), Error> {
        if self.keys.is_none() {
            return Err(Error::InvalidState("opened without E2EE, there is no key to remove"));
        }
        self.send(Command::RemoveKey(sender, epoch))
    }

    /// Restarts ICE on the transport with the node's new `ice_parameters`, from its
    /// `IceRestarted` answer to `RestartIce`, for a path that died while the signalling lives.
    /// Sinks, keys and DTLS stay as they are; packets come again once ICE connects. `IceRestart`
    /// tells how it ended: connected; failed, when not connected `within` (`ICE_RESTART_LIMIT`
    /// for most callers); or superseded by a newer restart. Harmless while the path is up: its
    /// pair is checked again with the new credentials.
    pub fn restart_ice(&self, ice_parameters: &Value, within: Duration) -> Result<(), Error> {
        let creds = restart::remote_credentials(ice_parameters)?;
        self.send(Command::RestartIce(creds, within))
    }

    /// Stops the session and waits for its thread, and for its video sinks' workers.
    pub fn close(&mut self) {
        let _ = self.send(Command::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The session's thread dropped their packet senders as it ended: each ends now.
        for taken in self.sinks.values_mut() {
            if let Some((_, worker)) = &mut taken.video
                && let Some(worker) = worker.take()
            {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for RecvSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// The last sender report a sink's packets carried, to tell a new one.
type ReportSeen = Option<(SystemTime, u64)>;

/// Hands a sink's sender report on when its packet carries a new one.
fn note_sender_report(reports: &SenderReports, seen: &mut ReportSeen, sink: SinkId, clock_rate: u32, packet: &RtpPacket) {
    let Some(info) = packet.last_sender_info else {
        return;
    };
    let key = (info.ntp_time, info.rtp_time.numer());
    if *seen == Some(key) {
        return;
    }
    *seen = Some(key);
    // str0m does not say when the report itself came: the first packet after it stands in.
    reports.set(sink, SenderReport { rtp_time: info.rtp_time.numer() as u32, ntp_time: info.ntp_time, clock_rate, received: packet.timestamp });
}

/// An audio sink on the session's thread.
struct Sink {
    mid: Mid,
    ssrc: u32,
    /// Its consumer lists the audio level extension.
    audio_level: bool,
    /// The sender and the binding its frames open with, with E2EE.
    e2ee: Option<(u64, pylon_e2ee::Source)>,
    stats: SinkStats,
    /// When its dropped packets were last logged.
    drops_logged: Option<Instant>,
    report: ReportSeen,
}

/// One every `KEY_FRAME_INTERVAL` at most; one asked for inside it goes when it ends.
#[derive(Debug, Default)]
struct KeyFrameLimit {
    last: Option<Instant>,
    pending: bool,
}

impl KeyFrameLimit {
    /// Whether to ask now; if not, the request waits for `due`.
    fn ask(&mut self, now: Instant) -> bool {
        if self.last.is_some_and(|last| now < last + KEY_FRAME_INTERVAL) {
            self.pending = true;
            return false;
        }
        self.last = Some(now);
        self.pending = false;
        true
    }

    fn due(&self) -> Option<Instant> {
        self.pending.then(|| self.last.map_or_else(Instant::now, |last| last + KEY_FRAME_INTERVAL))
    }
}

/// A video sink on the session's thread: what str0m knows of it, and the queue to its worker.
struct VideoSink {
    id: SinkId,
    mid: Mid,
    ssrc: u32,
    codec: RecvCodec,
    sender: Option<u64>,
    key_frame_kind: KeyframeRequestKind,
    /// `None` once the sink failed: its packets are dropped.
    packets: Option<SyncSender<VideoPacket>>,
    counters: Arc<VideoCounters>,
    packet_count: u64,
    bytes: u64,
    loss_fraction: Option<f32>,
    nacks: u64,
    plis: u64,
    failed: Option<String>,
    key_frames: KeyFrameLimit,
    report: ReportSeen,
    /// Packets dropped because the worker's queue was full; the worker sees them as missing.
    queue_drops: u64,
    drops_logged: Option<Instant>,
}

impl VideoSink {
    fn stats(&self) -> VideoSinkStats {
        let counters = &self.counters;
        let load = |counter: &std::sync::atomic::AtomicU64| counter.load(Ordering::Relaxed);
        VideoSinkStats {
            sink: self.id,
            codec: self.codec,
            packets: self.packet_count,
            bytes: self.bytes,
            packets_lost: load(&counters.packets_lost),
            loss_fraction: self.loss_fraction,
            nacks: self.nacks,
            plis: self.plis,
            key_frames: load(&counters.key_frames),
            decrypt_drops: counters.decrypt_drops(),
            frames_received: load(&counters.frames_received),
            frames_dropped_incomplete: load(&counters.frames_dropped_incomplete),
            frames_dropped_behind: load(&counters.frames_dropped_behind),
            failed: self.failed.clone(),
        }
    }
}

/// Everything the session's thread owns.
struct Session {
    rtc: Rtc,
    link: Link,
    /// After `link`, so the socket closes before the wait's handles.
    wait: RecvWait,
    commands: Receiver<Command>,
    events: Sender<RecvEvent>,
    packets: Sender<ReceivedAudio>,
    /// `None` in the clear.
    keys: Option<Arc<Keys>>,
    reports: SenderReports,
    sinks: Vec<Sink>,
    video_sinks: Vec<VideoSink>,
    /// str0m sends transport-wide congestion control feedback: some consumer takes it.
    twcc_feedback: bool,
    opened_at: Instant,
    connected: bool,
    next_stats: Instant,
    dtls_version: Option<String>,
    restarts: Restarts,
    /// Whether the route to the node is known to be gone.
    route: RouteWatch,
    #[cfg(test)]
    passes: Arc<std::sync::atomic::AtomicU64>,
}

impl Session {
    fn run(mut self) {
        let reason = match self.run_loop() {
            Ok(reason) => reason,
            Err(message) => {
                tracing::error!(%message, "receive session stopped");
                self.emit(RecvEvent::Error { message, fatal: true });
                CloseReason::Error
            }
        };
        tracing::info!(?reason, "receive session closed");
        self.emit(RecvEvent::Closed(reason));
    }

    fn emit(&self, event: RecvEvent) {
        let _ = self.events.send(event);
    }

    fn ms_since_open(&self) -> u64 {
        self.opened_at.elapsed().as_millis() as u64
    }

    /// Takes everything str0m has to send and to tell. When it next needs a timeout.
    fn poll(&mut self) -> Result<Instant, String> {
        loop {
            match self.rtc.poll_output().map_err(|e| format!("poll_output: {e}"))? {
                Output::Timeout(at) => return Ok(at),
                Output::Transmit(transmit) => {
                    if let Some(lost) = self.link.send_watching(&transmit.contents, transmit.destination, &mut self.route) {
                        tracing::warn!(error = %lost.error, address_gone = lost.address_gone, "receive: no route to the node");
                        self.emit(RecvEvent::RouteLost(lost));
                    }
                }
                Output::Event(event) => self.rtc_event(event),
            }
        }
    }

    fn run_loop(&mut self) -> Result<CloseReason, String> {
        let mut buffer = vec![0u8; 2000];
        loop {
            #[cfg(test)]
            self.passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Close) | Err(TryRecvError::Disconnected) => return Ok(CloseReason::Requested),
                    Ok(command) => self.command(command),
                    Err(TryRecvError::Empty) => break,
                }
            }

            let now = Instant::now();
            self.key_frames_due(now);
            let timeout = self.poll()?;
            if !self.rtc.is_alive() {
                return Ok(CloseReason::Disconnected);
            }

            let now = Instant::now();
            if self.connected && now >= self.next_stats {
                self.emit_stats();
                self.next_stats = (self.next_stats + STATS_INTERVAL).max(now);
            }
            if let Some(outcome) = self.restarts.expired(now) {
                self.restart_ended(outcome);
            }
            if timeout <= now {
                self.rtc.handle_input(Input::Timeout(now)).map_err(|e| format!("handle_input timeout: {e}"))?;
                continue;
            }
            let mut deadline = if self.connected { timeout.min(self.next_stats) } else { timeout };
            if let Some(restart) = self.restarts.deadline() {
                deadline = deadline.min(restart);
            }
            if let Some(due) = self.video_sinks.iter().filter_map(|sink| sink.key_frames.due()).min() {
                deadline = deadline.min(due);
            }
            // Every datagram waiting, each followed by what it gave: in RTP mode str0m holds one
            // packet for the next poll, so each read is polled before the next goes in. The
            // voices' arrival stamps are taken by these reads, so none waits behind a pass.
            let mut read = 0;
            while read < DATAGRAMS_PER_PASS && self.link.read(&mut self.rtc, &mut buffer)? {
                read += 1;
                self.poll()?;
            }
            if read == 0 {
                self.link.wait(&self.wait, deadline);
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::AddSink(id, consumer, e2ee) => {
                let mid = Mid::from(consumer.mid.as_str());
                let mut api = self.rtc.direct_api();
                api.declare_media(mid, MediaKind::Audio);
                // The node resends Opus only when its consumer takes NACKs; otherwise str0m's
                // reports of every gap would go unanswered.
                api.expect_stream_rx(Ssrc::from(consumer.ssrc), None, mid, None).suppress_nack(!consumer.nack);
                if consumer.transport_cc && !self.twcc_feedback {
                    api.enable_twcc_feedback();
                    self.twcc_feedback = true;
                }
                tracing::info!(
                    sink = id.0,
                    mid = %consumer.mid,
                    ssrc = consumer.ssrc,
                    nack = consumer.nack,
                    transport_cc = consumer.transport_cc,
                    audio_level = consumer.audio_level,
                    sender = e2ee.as_ref().map(|(sender, _)| *sender),
                    source_tag = e2ee.as_ref().map(|(_, source)| source.tag()),
                    "sink added"
                );
                self.sinks.push(Sink {
                    mid,
                    ssrc: consumer.ssrc,
                    audio_level: consumer.audio_level,
                    e2ee,
                    stats: SinkStats { sink: id, packets: 0, bytes: 0, loss_fraction: None, nacks: 0, decrypt_drops: DecryptDrops::default() },
                    drops_logged: None,
                    report: None,
                });
            }
            Command::AddVideoSink(new) => {
                let NewVideoSink { id, consumer, sender, packets, counters } = *new;
                let mid = Mid::from(consumer.mid.as_str());
                let mut api = self.rtc.direct_api();
                api.declare_media(mid, MediaKind::Video);
                // str0m takes a stream without RTX for audio: the RTX SSRC is required, and
                // repairs come on it.
                let stream = api.expect_stream_rx(Ssrc::from(consumer.ssrc), Some(Ssrc::from(consumer.rtx_ssrc)), mid, None);
                stream.suppress_nack(!consumer.nack);
                // A missing packet is asked for after a reorder hold and asked again on the measured
                // round trip: see `repair_timing`.
                stream.set_repair_timing(video::buffer::repair_timing());
                if consumer.transport_cc && !self.twcc_feedback {
                    api.enable_twcc_feedback();
                    self.twcc_feedback = true;
                }
                tracing::info!(
                    sink = id.0,
                    mid = %consumer.mid,
                    codec = consumer.codec.name(),
                    ssrc = consumer.ssrc,
                    rtx_ssrc = consumer.rtx_ssrc,
                    spatial_layers = consumer.spatial_layers,
                    nack = consumer.nack,
                    pli = consumer.pli,
                    transport_cc = consumer.transport_cc,
                    sender,
                    "video sink added"
                );
                self.video_sinks.push(VideoSink {
                    id,
                    mid,
                    ssrc: consumer.ssrc,
                    codec: consumer.codec,
                    sender,
                    key_frame_kind: if consumer.pli || !consumer.fir { KeyframeRequestKind::Pli } else { KeyframeRequestKind::Fir },
                    packets: Some(packets),
                    counters,
                    packet_count: 0,
                    bytes: 0,
                    loss_fraction: None,
                    nacks: 0,
                    plis: 0,
                    failed: None,
                    key_frames: KeyFrameLimit::default(),
                    report: None,
                    queue_drops: 0,
                    drops_logged: None,
                });
            }
            Command::RemoveSink(id) => {
                let (mid, sender, packets, decrypt_drops) = if let Some(at) = self.sinks.iter().position(|sink| sink.stats.sink == id) {
                    let sink = self.sinks.remove(at);
                    (sink.mid, sink.e2ee.map(|(sender, _)| sender), sink.stats.packets, sink.stats.decrypt_drops.total())
                } else if let Some(at) = self.video_sinks.iter().position(|sink| sink.id == id) {
                    // Its packet sender goes with it: the worker ends.
                    let sink = self.video_sinks.remove(at);
                    (sink.mid, sink.sender, sink.packet_count, sink.counters.decrypt_drops().total())
                } else {
                    return;
                };
                self.rtc.direct_api().remove_media(mid);
                self.reports.remove(id);
                if let (Some(keys), Some(sender)) = (&self.keys, sender)
                    && !self.sinks.iter().any(|other| other.e2ee.as_ref().is_some_and(|(s, _)| *s == sender))
                    && !self.video_sinks.iter().any(|other| other.sender == Some(sender))
                {
                    keys.sinks_closed(sender);
                }
                tracing::info!(sink = id.0, packets, decrypt_drops, "sink removed");
            }
            Command::KeyFrame(id) => {
                let now = Instant::now();
                if let Some(sink) = self.video_sinks.iter_mut().find(|sink| sink.id == id && sink.failed.is_none())
                    && sink.key_frames.ask(now)
                {
                    let (ssrc, kind) = (sink.ssrc, sink.key_frame_kind);
                    self.request_key_frame(ssrc, kind);
                }
            }
            Command::VideoFailed(id, reason, message) => {
                if let Some(sink) = self.video_sinks.iter_mut().find(|sink| sink.id == id)
                    && sink.failed.is_none()
                {
                    sink.failed = Some(message.clone());
                    sink.packets = None;
                    sink.key_frames = KeyFrameLimit::default();
                    self.emit(RecvEvent::VideoSinkFailed { sink: id, reason, message });
                }
            }
            Command::VideoSinkStats(id, reply) => {
                let _ = reply.send(self.video_sinks.iter().find(|sink| sink.id == id).map(VideoSink::stats));
            }
            Command::SetKey(sender, format, epoch, key) => {
                if let Some(keys) = &self.keys {
                    keys.set_key(sender, format, epoch, key);
                    tracing::info!(sender, epoch, "frame key set");
                }
            }
            Command::RemoveKey(sender, epoch) => {
                if let Some(keys) = &self.keys {
                    keys.remove_key(sender, epoch);
                    tracing::info!(sender, epoch, "frame key removed");
                }
            }
            Command::RestartIce(creds, within) => {
                self.link.restart_ice(&mut self.rtc, creds);
                tracing::info!(ms = self.ms_since_open(), within_ms = within.as_millis() as u64, "receive ice restart");
                if let Some(outcome) = self.restarts.begin(Instant::now(), within) {
                    self.emit(RecvEvent::IceRestart(outcome));
                }
            }
            #[cfg(test)]
            Command::Panic => panic!("a bug on the session's thread"),
            #[cfg(test)]
            Command::Ping(answer) => {
                let _ = answer.send(Instant::now());
            }
            Command::Close => {}
        }
    }

    /// Sends the key frame requests that waited out their interval.
    fn key_frames_due(&mut self, now: Instant) {
        let mut due = Vec::new();
        for sink in &mut self.video_sinks {
            if sink.key_frames.due().is_some_and(|at| now >= at) && sink.key_frames.ask(now) {
                due.push((sink.ssrc, sink.key_frame_kind));
            }
        }
        for (ssrc, kind) in due {
            self.request_key_frame(ssrc, kind);
        }
    }

    fn request_key_frame(&mut self, ssrc: u32, kind: KeyframeRequestKind) {
        if let Some(stream) = self.rtc.direct_api().stream_rx(&Ssrc::from(ssrc)) {
            stream.request_keyframe(kind);
        }
    }

    fn rtc_event(&mut self, event: RtcEvent) {
        match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.next_stats = Instant::now() + STATS_INTERVAL;
                self.dtls_version = self.rtc.direct_api().dtls_protocol_version().map(|v| format!("{v:?}"));
                tracing::info!(ms = self.ms_since_open(), dtls = ?self.dtls_version, "receive session connected");
                self.emit(RecvEvent::Connected);
            }
            RtcEvent::IceConnectionStateChange(state) => {
                let state = link::ice_state(state);
                tracing::info!(?state, ms = self.ms_since_open(), "receive ice");
                self.emit(RecvEvent::IceState(state));
                if let Some(outcome) = self.restarts.ice(state) {
                    self.restart_ended(outcome);
                }
                // A pair given up while its caller still waits for it (to connect at all, or a
                // restart to connect within its limit) is checked again: the caller's limit
                // decides when the path is dead, not the voice timing's few seconds.
                if state == IceState::Disconnected && (!self.connected || self.restarts.under_way()) {
                    tracing::info!(connected = self.connected, "receive ice: checking the pair again");
                    self.link.recheck(&mut self.rtc);
                }
            }
            RtcEvent::RtpPacket(packet) => self.packet(packet),
            RtcEvent::MediaIngressStats(report) => {
                if let Some(sink) = self.sinks.iter_mut().find(|sink| sink.mid == report.mid) {
                    sink.stats.nacks = report.nacks;
                    if let Some(loss) = report.loss {
                        sink.stats.loss_fraction = Some(loss);
                    }
                } else if let Some(sink) = self.video_sinks.iter_mut().find(|sink| sink.mid == report.mid) {
                    sink.nacks = report.nacks;
                    sink.plis = report.plis + report.firs;
                    if let Some(loss) = report.loss {
                        sink.loss_fraction = Some(loss);
                    }
                    if let Some(rtt) = report.rtt {
                        if sink.counters.rtt_micros.load(Ordering::Relaxed) == 0 {
                            tracing::info!(sink = sink.id.0, rtt_ms = rtt.as_secs_f64() * 1000.0, "video sink's round trip learned");
                        }
                        sink.counters.rtt_micros.store((rtt.as_micros() as u64).max(1), Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }

    /// Hands a video sink's packet to its worker, or opens an audio sink's packet and hands it
    /// out. An audio packet that does not open is counted and dropped, never handed out as it came.
    fn packet(&mut self, packet: RtpPacket) {
        let ssrc = *packet.header.ssrc;
        if let Some(sink) = self.video_sinks.iter_mut().find(|sink| sink.ssrc == ssrc) {
            Self::video_packet(sink, &self.reports, packet);
            return;
        }
        // A sink removed while its consumer still sent.
        let Some(sink) = self.sinks.iter_mut().find(|sink| sink.ssrc == ssrc) else {
            return;
        };
        sink.stats.packets += 1;
        sink.stats.bytes += packet.payload.len() as u64;
        note_sender_report(&self.reports, &mut sink.report, sink.stats.sink, 48_000, &packet);
        let opened = match (&self.keys, &sink.e2ee) {
            (None, _) => Ok(packet.payload.to_vec()),
            // An empty frame has nothing to open, and the worker passes it on as it is.
            (Some(_), _) if packet.payload.is_empty() => Ok(Vec::new()),
            (Some(keys), Some((sender, source))) => keys.decrypt(*sender, pylon_e2ee::Codec::Opus, source, &packet.payload),
            (Some(_), None) => Err(pylon_e2ee::FrameError::NoKey),
        };
        let data = match opened {
            Ok(data) => data,
            Err(error) => {
                sink.stats.decrypt_drops.count(error);
                let now = Instant::now();
                if sink.drops_logged.is_none_or(|at| now.saturating_duration_since(at) >= DROP_LOG_INTERVAL) {
                    sink.drops_logged = Some(now);
                    tracing::warn!(sink = sink.stats.sink.0, sender = sink.e2ee.as_ref().map(|(s, _)| *s), %error, drops = ?sink.stats.decrypt_drops, "dropping packets that do not open");
                }
                return;
            }
        };
        // Nobody draining the packets is no reason to stop.
        let ext = &packet.header.ext_vals;
        let audio_level = match (sink.audio_level, ext.audio_level, ext.voice_activity) {
            (true, Some(dbov), Some(voice)) => Some(AudioLevel { dbov, voice }),
            _ => None,
        };
        let _ = self.packets.send(ReceivedAudio {
            sink: sink.stats.sink,
            seq: packet.header.sequence_number,
            extended_seq: *packet.seq_no,
            timestamp: packet.header.timestamp,
            marker: packet.header.marker,
            audio_level,
            arrival: packet.timestamp,
            data,
        });
    }

    /// Counts a video sink's packet and queues it for the worker, never waiting: a full queue
    /// drops it, and the worker's buffer finds it missing.
    fn video_packet(sink: &mut VideoSink, reports: &SenderReports, packet: RtpPacket) {
        let Some(queue) = &sink.packets else {
            return;
        };
        sink.packet_count += 1;
        sink.bytes += packet.payload.len() as u64;
        note_sender_report(reports, &mut sink.report, sink.id, 90_000, &packet);
        let queued = VideoPacket { seq: *packet.seq_no, rtp_time: packet.header.timestamp, marker: packet.header.marker, payload: packet.payload, arrival: packet.timestamp };
        match queue.try_send(queued) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                sink.queue_drops += 1;
                let now = Instant::now();
                if sink.drops_logged.is_none_or(|at| now.saturating_duration_since(at) >= DROP_LOG_INTERVAL) {
                    sink.drops_logged = Some(now);
                    tracing::warn!(sink = sink.id.0, dropped = sink.queue_drops, "video sink's worker is behind: dropping its packets");
                }
            }
            // The worker ended; the failure it sent says why.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Tells how the restart under way ended; the restart's own clock from `began`.
    fn restart_ended(&mut self, outcome: IceRestartOutcome) {
        let ms = self.restarts.began().map(|at| at.elapsed().as_millis() as u64);
        tracing::info!(?outcome, ms_since_restart = ms, "receive ice restart ended");
        self.emit(RecvEvent::IceRestart(outcome));
    }

    fn emit_stats(&mut self) {
        let stats = RecvStats {
            ms_since_open: self.ms_since_open(),
            dtls_version: self.dtls_version.clone(),
            sinks: self.sinks.iter().map(|sink| sink.stats.clone()).collect(),
            video_sinks: self.video_sinks.iter().map(VideoSink::stats).collect(),
        };
        self.emit(RecvEvent::Stats(stats));
    }
}
