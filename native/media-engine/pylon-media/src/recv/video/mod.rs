// A video sink's own work, on a worker thread of its own (never the session's thread, never an
// audio thread): its packets put in order, depacketized, each layer frame opened with the sender's
// keys, the layer frames of a picture joined, and the pictures handed out on a bounded channel.
// The worker also keeps the rules for asking the sender for a key frame.

pub(crate) mod av1;
pub(crate) mod buffer;
#[cfg(test)]
pub(crate) mod capture;
mod clock;
mod codec;
pub(crate) mod depacketize;
mod h26x;
#[cfg(test)]
mod tests;
pub(crate) mod vp9;

pub use clock::{SenderReport, SenderReports};
pub use codec::RecvCodec;
pub use depacketize::{DepacketizeError, Depacketizer, LayerFrame, RtpIn, depacketizer};

use std::{
    collections::VecDeque,
    fmt,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError},
    },
    time::{Duration, Instant, SystemTime},
};

use pylon_e2ee::{FrameError, Source};
use serde::Serialize;

use super::{Command, DecryptDrops, SinkId, keys::Keys};
use crate::wait::Wake;
use buffer::{Next, PacketBuffer, VideoPacket, repair_wait};
use depacketize::LONGEST_FRAME;

/// The pictures a video sink's channel holds before the next is dropped: the consumer (the
/// decoder) takes one at a time, so a few cover its jitter, and a decoder further behind than
/// that is better served by a key frame than by a queue.
pub const VIDEO_FRAME_QUEUE: usize = 4;

/// The fewest milliseconds between two key frame requests of one sink, as the protocol promises
/// the node.
pub(crate) const KEY_FRAME_INTERVAL: Duration = Duration::from_millis(250);

/// The longest wait before a key frame is asked for again while nothing brings it: each wait is twice
/// the one before, from `KEY_FRAME_INTERVAL` up to this. Also how long a sink nothing at all has come
/// for waits before its first request: its path may still be connecting, and the node asks the sender
/// for a key frame itself when it starts a consumer.
const KEY_FRAME_LONGEST_WAIT: Duration = Duration::from_secs(1);

/// How often a worker whose sender's frames do not open looks whether a key of the sender was set.
const KEY_LOOK_INTERVAL: Duration = Duration::from_millis(100);

/// Consecutive authentication failures (without an intervening gap, incomplete frame, or opened
/// frame) before key frame requests stop until a key is set or a frame opens again.
const AUTH_FAIL_LIMIT: u32 = 3;

/// The most layer frames of one picture: a VP9 payload descriptor names eight spatial layers.
const MOST_LAYERS: usize = 8;

/// A sink's dropped frames are logged at most this often, with the counts so far.
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// How often a worker with pictures in its backlog looks whether the consumer took one: a
/// decoder that keeps up takes one every 16 ms at 60 a second and still has the queue's others,
/// so it never waits on this.
const BACKLOG_FEED_INTERVAL: Duration = Duration::from_millis(2);

/// The most pictures a second a sink's backlog is sized for: the app sends at most 60.
const BACKLOG_PICTURES_A_SECOND: u32 = 60;

/// The most bytes a second a sink's backlog is sized for: 64 Mbps, above any bitrate the app's
/// shares are given.
const BACKLOG_BYTES_A_SECOND: u64 = 64_000_000 / 8;

/// The fewest bytes a backlog takes: two of the largest key pictures a 4K share sends (some 1.1 MB
/// each), so a key picture is never what fills it.
const BACKLOG_LEAST_BYTES: usize = 2_300_000;

/// How much a sink's backlog takes, in pictures and in bytes, for a repair window: every picture
/// that can come while a missing packet is waited for (the packet buffer releases them all at once
/// when the repair comes), and the one under way.
pub(crate) fn backlog_limits(window: Duration) -> (usize, usize) {
    let pictures = (window.as_micros() * u128::from(BACKLOG_PICTURES_A_SECOND)).div_ceil(1_000_000) as usize + 1;
    let bytes = (window.as_micros() * u128::from(BACKLOG_BYTES_A_SECOND) / 1_000_000) as usize;
    (pictures, bytes.max(BACKLOG_LEAST_BYTES))
}

/// Diagnostics: one packet of a tapped video sink, as it reached the sink's worker or as the
/// packet buffer handed it on. The payload is as on the wire, still encrypted.
pub struct TappedPacket {
    pub sink: SinkId,
    pub stage: TapStage,
    /// Unwrapped across its wraps; for a gap, the first sequence number missing.
    pub seq: u64,
    /// For a gap, 0.
    pub rtp_time: u32,
    pub marker: bool,
    /// When its datagram was read from the socket (a repaired one's, when the repair was); for a
    /// gap, when it was given up.
    pub arrival: Instant,
    /// Empty for a gap.
    pub payload: Arc<[u8]>,
}

impl fmt::Debug for TappedPacket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TappedPacket")
            .field("sink", &self.sink)
            .field("stage", &self.stage)
            .field("seq", &self.seq)
            .field("rtp_time", &self.rtp_time)
            .field("marker", &self.marker)
            .field("bytes", &self.payload.len())
            .finish()
    }
}

/// Where a tapped packet was seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapStage {
    /// As it reached the sink's worker: in the order of arrival, retransmissions and duplicates
    /// included.
    Arrived,
    /// As the packet buffer handed it on: in sequence order, each number once, what a
    /// depacketizer is given.
    Ordered,
    /// These many packets before the next one handed on were given up.
    Gap { lost: u64 },
}

/// Where a tapped sink's copies go, and how many found the tap full.
pub(crate) struct Tap {
    packets: SyncSender<TappedPacket>,
    dropped: u64,
    logged: Option<Instant>,
}

impl Tap {
    pub fn new(packets: SyncSender<TappedPacket>) -> Tap {
        Tap { packets, dropped: 0, logged: None }
    }

    fn send(&mut self, packet: TappedPacket) {
        if let Err(TrySendError::Full(_)) = self.packets.try_send(packet) {
            self.dropped += 1;
            let now = Instant::now();
            if self.logged.is_none_or(|at| now.saturating_duration_since(at) >= DROP_LOG_INTERVAL) {
                self.logged = Some(now);
                tracing::warn!(dropped = self.dropped, "video sink's tap is full: dropping its copies");
            }
        }
    }
}

/// The tap's copy of `packet`: its payload shared, not copied.
fn tapped(sink: SinkId, stage: TapStage, packet: &VideoPacket) -> TappedPacket {
    TappedPacket { sink, stage, seq: packet.seq, rtp_time: packet.rtp_time, marker: packet.marker, arrival: packet.arrival, payload: packet.payload.clone() }
}

/// Why a video sink failed: the host's `video_sink_failed` says it as `"stream"` or `"internal"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoSinkFailure {
    /// The stream is not one received here: the depacketizer refused it.
    Stream,
    /// The sink's own work ended for another reason (its thread panicked).
    Internal,
}

/// One picture of a video sink, every layer frame of it opened. The design called it
/// `EncodedFrame`; that name is the sending side's (`source::EncodedFrame`), so the receiving
/// one is named as `ReceivedAudio` is. Decrypted: its `Debug` leaves the bytes out.
pub struct ReceivedFrame {
    pub sink: SinkId,
    pub codec: RecvCodec,
    pub key: bool,
    /// As on the wire, 90 kHz.
    pub rtp_time: u32,
    /// The sender's capture instant, from the sink's sender report in force when the picture was
    /// assembled; `None` before the first report.
    pub capture_time: Option<SystemTime>,
    /// The first packet's arrival, and that of the last to come (the picture complete), which is a
    /// repaired one's when a packet inside the picture was lost.
    pub arrival: Instant,
    pub complete: Instant,
    /// The opened layer frames in `data`, lowest spatial layer first (one entry without
    /// spatial layers). The decoder takes them in this order.
    pub layers: Vec<LayerSpan>,
    pub data: Vec<u8>,
}

impl fmt::Debug for ReceivedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceivedFrame")
            .field("sink", &self.sink)
            .field("codec", &self.codec)
            .field("key", &self.key)
            .field("rtp_time", &self.rtp_time)
            .field("capture_time", &self.capture_time)
            .field("arrival", &self.arrival)
            .field("complete", &self.complete)
            .field("layers", &self.layers)
            .field("bytes", &self.data.len())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerSpan {
    pub spatial: u8,
    pub range: std::ops::Range<usize>,
}

/// A sink's counters its worker keeps, read by the session's thread for the stats.
#[derive(Default)]
pub(crate) struct VideoCounters {
    pub packets_lost: AtomicU64,
    pub key_frames: AtomicU64,
    pub frames_received: AtomicU64,
    pub frames_dropped_incomplete: AtomicU64,
    pub frames_dropped_behind: AtomicU64,
    pub decrypt_drops: Mutex<DecryptDrops>,
    /// The round trip to the node the session's thread last learned for the sink, in
    /// microseconds; 0 while unknown.
    pub rtt_micros: AtomicU64,
    /// The worker's loop passes, for the tests that count its wake-ups.
    #[cfg(test)]
    pub passes: AtomicU64,
}

impl VideoCounters {
    fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }

    pub fn decrypt_drops(&self) -> DecryptDrops {
        *self.decrypt_drops.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn rtt(&self) -> Option<Duration> {
        match self.rtt_micros.load(Ordering::Relaxed) {
            0 => None,
            micros => Some(Duration::from_micros(micros)),
        }
    }
}

/// Whether the sink's pictures may still be handed out: closed by `remove_sink` before the session
/// takes the removal, so that none is handed out after.
pub(crate) type Gate = Arc<Mutex<bool>>;

/// How a sink's frames open: with its sender's keys, as its binding, for its codec.
pub(crate) struct Opener {
    pub keys: Arc<Keys>,
    pub sender: u64,
    pub source: Source,
}

/// What the worker tells the session's thread: key frame requests and its own end.
pub(crate) struct SessionLink {
    pub commands: Sender<Command>,
    /// `None` only in tests that have no session.
    pub wake: Option<Wake>,
}

impl SessionLink {
    fn send(&self, command: Command) {
        if self.commands.send(command).is_ok()
            && let Some(wake) = &self.wake
        {
            wake.wake();
        }
    }
}

/// Everything a sink's worker starts with.
pub(crate) struct WorkerParams {
    pub sink: SinkId,
    pub codec: RecvCodec,
    pub depacketizer: Box<dyn Depacketizer>,
    /// `None` in a session without E2EE: frames come in the clear.
    pub opener: Option<Opener>,
    pub frames: SyncSender<ReceivedFrame>,
    pub gate: Gate,
    pub session: SessionLink,
    pub counters: Arc<VideoCounters>,
    pub reports: SenderReports,
    /// Diagnostics: copies of the sink's packets.
    pub tap: Option<Tap>,
}

/// Runs a sink's worker on a thread of its own until the session drops its packet sender. A panic
/// there fails the sink, as anything else that ends it would.
pub(crate) fn spawn(params: WorkerParams, packets: Receiver<VideoPacket>) -> std::io::Result<std::thread::JoinHandle<()>> {
    let sink = params.sink;
    std::thread::Builder::new().name(format!("pylon-media video {}", sink.0)).spawn(move || {
        let _priority = crate::priority::media_thread();
        let commands = params.session.commands.clone();
        let wake = params.session.wake.clone();
        let gate = params.gate.clone();
        if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| Worker::new(params).run(packets))) {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into());
            tracing::error!(sink = sink.0, %message, "video sink's worker panicked");
            *gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
            SessionLink { commands, wake }.send(Command::VideoFailed(sink, VideoSinkFailure::Internal, format!("the sink's thread ended: {message}")));
        }
    })
}

/// The picture being put together from its layer frames.
struct Picture {
    rtp_time: u32,
    key: bool,
    first_arrival: Instant,
    last_arrival: Instant,
    layers: Vec<LayerSpan>,
    data: Vec<u8>,
    /// A layer frame of it did not open: it is dropped whole.
    dropped: bool,
    /// One did not open for another reason than a replay: the stream is failing. How often a key of
    /// its sender had been set by then.
    failing: Option<u64>,
}

struct Worker {
    sink: SinkId,
    codec: RecvCodec,
    depacketizer: Box<dyn Depacketizer>,
    buffer: PacketBuffer,
    opener: Option<Opener>,
    frames: SyncSender<ReceivedFrame>,
    gate: Gate,
    session: SessionLink,
    counters: Arc<VideoCounters>,
    reports: SenderReports,
    tap: Option<Tap>,
    /// Layer frames the depacketizer finished, reused.
    finished: Vec<LayerFrame>,
    picture: Option<Picture>,
    /// Nothing but a key picture is handed out: from the start, and after a picture dropped or
    /// given up.
    need_key: bool,
    /// Frames of the sink stopped opening, when a key of its sender had been set this often: another
    /// key picture would not open either, so none is asked for until a key is set or a picture opens
    /// again.
    failing: Option<u64>,
    /// Consecutive `FrameError::Auth` failures since the last gap, incomplete frame, or decrypt.
    consecutive_auth_errors: u32,
    /// When this worker last asked for a key frame.
    asked: Option<Instant>,
    /// When it asks again if the need for one lasts, and how long it waited or waits for that.
    ask_at: Instant,
    ask_wait: Duration,
    /// When the last packet given to the depacketizer came.
    last_packet: Option<Instant>,
    dropped_logged: Option<Instant>,
    backlog: Backlog,
}

/// Pictures ready that the consumer's queue had no room for yet, in decode order, fed into it as
/// the consumer takes: a repaired gap releases every picture held behind it at once, more than the
/// queue holds, and dropping those would undo the repair.
#[derive(Default)]
struct Backlog {
    pictures: VecDeque<ReceivedFrame>,
    bytes: usize,
}

impl Backlog {
    /// Whether `frame` fits under `limits` (pictures, bytes). An empty backlog takes any one
    /// picture, however large.
    fn has_room(&self, frame: &ReceivedFrame, (pictures, bytes): (usize, usize)) -> bool {
        self.pictures.is_empty() || (self.pictures.len() < pictures && self.bytes + frame.data.len() <= bytes)
    }

    fn push(&mut self, frame: ReceivedFrame) {
        self.bytes += frame.data.len();
        self.pictures.push_back(frame);
    }

    fn pop(&mut self) -> Option<ReceivedFrame> {
        let frame = self.pictures.pop_front()?;
        self.bytes -= frame.data.len();
        Some(frame)
    }

    fn put_back(&mut self, frame: ReceivedFrame) {
        self.bytes += frame.data.len();
        self.pictures.push_front(frame);
    }

    /// Empties it; the number of pictures it held.
    fn clear(&mut self) -> u64 {
        let held = self.pictures.len() as u64;
        self.pictures.clear();
        self.bytes = 0;
        held
    }
}

impl Worker {
    fn new(params: WorkerParams) -> Worker {
        let WorkerParams { sink, codec, depacketizer, opener, frames, gate, session, counters, reports, tap } = params;
        Worker {
            sink,
            codec,
            depacketizer,
            buffer: PacketBuffer::with_wait(repair_wait(counters.rtt())),
            opener,
            frames,
            gate,
            session,
            counters,
            reports,
            tap,
            finished: Vec::new(),
            picture: None,
            need_key: true,
            failing: None,
            consecutive_auth_errors: 0,
            asked: None,
            ask_at: Instant::now() + KEY_FRAME_LONGEST_WAIT,
            ask_wait: KEY_FRAME_INTERVAL,
            last_packet: None,
            dropped_logged: None,
            backlog: Backlog::default(),
        }
    }

    fn run(mut self, packets: Receiver<VideoPacket>) {
        loop {
            #[cfg(test)]
            VideoCounters::add(&self.counters.passes, 1);
            let feed = (!self.backlog.pictures.is_empty()).then(|| Instant::now() + BACKLOG_FEED_INTERVAL);
            let look = self.failing.map(|_| Instant::now() + KEY_LOOK_INTERVAL);
            let received = match self.buffer.deadline().into_iter().chain(feed).chain(look).chain(self.ask_again_at()).min() {
                Some(deadline) => packets.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                None => packets.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(packet) => {
                    self.arrived(packet);
                    // Everything waiting, so a burst is put in order before any of it goes on.
                    while let Ok(packet) = packets.try_recv() {
                        self.arrived(packet);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                // The sink was removed, or the session ended.
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.buffer.set_wait(repair_wait(self.counters.rtt()));
            // What waited goes before anything newer.
            self.feed();
            let now = Instant::now();
            if let Err(why) = self.drain(now) {
                tracing::warn!(sink = self.sink.0, codec = self.codec.name(), %why, "video sink cannot go on");
                *self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
                self.session.send(Command::VideoFailed(self.sink, VideoSinkFailure::Stream, why.to_string()));
                return;
            }
            self.ask_again(now);
        }
    }

    /// A packet from the session, into the packet buffer.
    fn arrived(&mut self, packet: VideoPacket) {
        if let Some(tap) = &mut self.tap {
            tap.send(tapped(self.sink, TapStage::Arrived, &packet));
        }
        self.buffer.push(packet);
    }

    /// Moves pictures from the backlog into the consumer's queue while it has room.
    fn feed(&mut self) {
        while let Some(frame) = self.backlog.pop() {
            let open = self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !*open {
                self.backlog.clear();
                return;
            }
            match self.frames.try_send(frame) {
                Ok(()) => VideoCounters::add(&self.counters.frames_received, 1),
                Err(TrySendError::Full(frame)) => {
                    self.backlog.put_back(frame);
                    return;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.backlog.clear();
                    return;
                }
            }
        }
    }

    /// Hands on what the buffer has ready at `now`. An error ends the sink.
    fn drain(&mut self, now: Instant) -> Result<(), &'static str> {
        while let Some(next) = self.buffer.pop(now) {
            match next {
                Next::Gap { lost, next } => {
                    if let Some(tap) = &mut self.tap {
                        tap.send(TappedPacket { sink: self.sink, stage: TapStage::Gap { lost }, seq: next - lost, rtp_time: 0, marker: false, arrival: now, payload: Arc::from([]) });
                    }
                    VideoCounters::add(&self.counters.packets_lost, lost);
                    self.depacketizer.gap();
                    self.given_up("a gap not repaired in time", now);
                }
                Next::Packet(packet) => {
                    if let Some(tap) = &mut self.tap {
                        tap.send(tapped(self.sink, TapStage::Ordered, &packet));
                    }
                    if !packet.payload.is_empty() {
                        self.last_packet = self.last_packet.max(Some(packet.arrival));
                    }
                    let rtp = RtpIn { seq: packet.seq, rtp_time: packet.rtp_time, marker: packet.marker, payload: &packet.payload, arrival: packet.arrival };
                    let mut finished = std::mem::take(&mut self.finished);
                    let result = self.depacketizer.push(&rtp, &mut finished);
                    // VP9 reports a prior unfinished layer frame alongside the new layer frame
                    // that superseded it: drop the prior frame before handling the new one so a
                    // delta frame is never delivered across the loss and a new recovery keyframe
                    // base layer is not wiped.
                    if result == Err(DepacketizeError::Malformed(vp9::UNFINISHED_LAYER_FRAME)) {
                        self.given_up(vp9::UNFINISHED_LAYER_FRAME, now);
                        for frame in finished.drain(..) {
                            self.layer_frame(frame, now);
                        }
                        self.finished = finished;
                    } else {
                        // Frames it finished come before the packet: an error is about the packet's
                        // own frame, which is newer.
                        for frame in finished.drain(..) {
                            self.layer_frame(frame, now);
                        }
                        self.finished = finished;
                        match result {
                            Ok(()) => {}
                            Err(DepacketizeError::Malformed(why)) => self.given_up(why, now),
                            Err(DepacketizeError::NotReceived(why)) => return Err(why),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// A frame was given up before it was finished: the picture under way goes with it.
    fn given_up(&mut self, why: &'static str, now: Instant) {
        self.picture = None;
        self.consecutive_auth_errors = 0;
        self.picture_lost(why, now);
    }

    /// A picture is lost: nothing but a key picture follows, asked for now unless a request is
    /// already in flight within `KEY_FRAME_INTERVAL`.
    fn picture_lost(&mut self, why: &'static str, now: Instant) {
        VideoCounters::add(&self.counters.frames_dropped_incomplete, 1);
        let waiting = std::mem::replace(&mut self.need_key, true);
        self.log_dropped(why);
        // Another loss before the answer to a recent request: queuing a second request now would
        // send a redundant one after the key picture arrives. If none comes, `ask_again` retries.
        match self.asked.filter(|at| waiting && now.saturating_duration_since(*at) < KEY_FRAME_INTERVAL) {
            Some(asked) => (self.ask_wait, self.ask_at) = (KEY_FRAME_INTERVAL, asked + KEY_FRAME_INTERVAL),
            None => self.ask_key_frame(true, now),
        }
    }

    /// Opens one layer frame and adds it to its picture.
    fn layer_frame(&mut self, frame: LayerFrame, now: Instant) {
        // A layer frame of a later picture: the one under way ends with the layers that came.
        if self.picture.as_ref().is_some_and(|picture| picture.rtp_time != frame.rtp_time) {
            self.finish_picture(now);
        }
        let picture = self.picture.get_or_insert_with(|| Picture {
            rtp_time: frame.rtp_time,
            key: frame.key,
            first_arrival: frame.first_arrival,
            last_arrival: frame.last_arrival,
            layers: Vec::new(),
            data: Vec::new(),
            dropped: false,
            failing: None,
        });
        picture.last_arrival = picture.last_arrival.max(frame.last_arrival);
        // Read before the frame is opened: a key set right after it failed counts as set since.
        let keys_set = self.opener.as_ref().map_or(0, |opener| opener.keys.times_set(opener.sender));
        let opened = match &self.opener {
            None => Ok(frame.data),
            Some(opener) => opener.keys.decrypt(opener.sender, self.codec.e2ee(), &opener.source, &frame.data),
        };
        match opened {
            Ok(data) if !picture.dropped && (picture.layers.len() == MOST_LAYERS || picture.data.len() + data.len() > LONGEST_FRAME) => {
                // A picture whose end never comes must not grow without end. What more of it comes is
                // dropped with it.
                picture.dropped = true;
                picture.layers = Vec::new();
                picture.data = Vec::new();
                self.picture_lost("a picture of more layers or more bytes than any", now);
            }
            Ok(data) if !picture.dropped => {
                self.consecutive_auth_errors = 0;
                let start = picture.data.len();
                picture.data.extend_from_slice(&data);
                picture.layers.push(LayerSpan { spatial: frame.spatial, range: start..picture.data.len() });
            }
            Ok(_) => {
                self.consecutive_auth_errors = 0;
            }
            Err(error) => {
                self.counters.decrypt_drops.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).count(error);
                picture.dropped = true;
                match error {
                    FrameError::NoKey | FrameError::CounterExhausted => {
                        picture.failing.get_or_insert(keys_set);
                    }
                    FrameError::Auth => {
                        self.consecutive_auth_errors += 1;
                        if self.consecutive_auth_errors >= AUTH_FAIL_LIMIT {
                            picture.failing.get_or_insert(keys_set);
                        }
                    }
                    FrameError::Replay | FrameError::NoTrailer | FrameError::Malformed => {}
                }
                let drops = self.counters.decrypt_drops();
                if self.dropped_logged.is_none_or(|at| now.saturating_duration_since(at) >= DROP_LOG_INTERVAL) {
                    self.dropped_logged = Some(now);
                    let sender = self.opener.as_ref().map(|o| o.sender);
                    tracing::warn!(sink = self.sink.0, sender, %error, ?drops, "dropping pictures that do not open");
                }
            }
        }
        if frame.end_of_picture {
            self.finish_picture(now);
        }
    }

    /// The picture under way is complete: handed out when it may be.
    fn finish_picture(&mut self, now: Instant) {
        let Some(picture) = self.picture.take() else {
            return;
        };
        if picture.dropped {
            self.failing = picture.failing.or(self.failing);
            if !std::mem::replace(&mut self.need_key, true) {
                self.ask_wait = KEY_FRAME_INTERVAL;
                self.ask_at = now + self.ask_wait;
            }
            return;
        }
        if self.failing.take().is_some() && !picture.key {
            // Frames open again (a key that came late, say), but what came before is gone.
            self.ask_key_frame(true, now);
        }
        if picture.key {
            VideoCounters::add(&self.counters.key_frames, 1);
            self.need_key = false;
        }
        if self.need_key {
            VideoCounters::add(&self.counters.frames_dropped_incomplete, 1);
            self.ask_key_frame(false, now);
            return;
        }
        let frame = ReceivedFrame {
            sink: self.sink,
            codec: self.codec,
            key: picture.key,
            rtp_time: picture.rtp_time,
            capture_time: self.reports.get(self.sink).map(|report| report.capture_time(picture.rtp_time)),
            arrival: picture.first_arrival,
            complete: picture.last_arrival,
            layers: picture.layers,
            data: picture.data,
        };
        self.hand_out(frame, now);
    }

    /// Hands a picture to the consumer, or to the backlog behind the pictures waiting there. Only
    /// when the backlog is full is a picture dropped as behind, and a key frame asked for; a key
    /// picture then takes the backlog's place, since nothing before it is needed any more.
    fn hand_out(&mut self, frame: ReceivedFrame, now: Instant) {
        let open = self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*open {
            self.backlog.clear();
            return;
        }
        let frame = if self.backlog.pictures.is_empty() {
            match self.frames.try_send(frame) {
                Ok(()) => {
                    VideoCounters::add(&self.counters.frames_received, 1);
                    return;
                }
                Err(TrySendError::Full(frame)) => frame,
                // Nobody takes the pictures any more (the decoder stopped): nothing to ask for.
                Err(TrySendError::Disconnected(_)) => return,
            }
        } else {
            frame
        };
        drop(open);
        let limits = backlog_limits(self.buffer.window());
        if self.backlog.has_room(&frame, limits) {
            self.backlog.push(frame);
            return;
        }
        if frame.key {
            let dropped = self.backlog.clear();
            VideoCounters::add(&self.counters.frames_dropped_behind, dropped);
            self.log_dropped("the consumer is behind");
            self.backlog.push(frame);
            return;
        }
        VideoCounters::add(&self.counters.frames_dropped_behind, 1);
        self.need_key = true;
        self.log_dropped("the consumer is behind");
        self.ask_key_frame(true, now);
    }

    /// Asks the sender for a key frame through the session, which keeps to one request every
    /// `KEY_FRAME_INTERVAL` and merges the rest. `now_or_never`: asked because something was just
    /// lost; otherwise asked again while waiting for one, at the session's pace at most, in case
    /// the request or its answer was lost too.
    fn ask_key_frame(&mut self, now_or_never: bool, now: Instant) {
        if now_or_never {
            self.ask_wait = KEY_FRAME_INTERVAL;
        } else if self.asked.is_some_and(|at| now.saturating_duration_since(at) < KEY_FRAME_INTERVAL) {
            return;
        }
        self.asked = Some(now);
        self.ask_at = now + self.ask_wait;
        self.session.send(Command::KeyFrame(self.sink));
    }

    /// A frame or a picture has begun whose end did not come, and nothing says yet that it will not.
    fn unfinished(&self) -> bool {
        self.depacketizer.unfinished() || self.picture.is_some()
    }

    /// Whether a key frame was asked for since the last packet came.
    fn asked_since_the_last_packet(&self) -> bool {
        self.asked.is_some_and(|asked| self.last_packet.is_none_or(|came| asked >= came))
    }

    /// When a key frame is asked for with no packet coming to say so; `None` while nothing is needed,
    /// so that the worker then sleeps until the next packet. A sender whose screen is still sends
    /// nothing, so a lost end of a picture, a lost request and a lost answer show only by the time
    /// that passes.
    fn ask_again_at(&self) -> Option<Instant> {
        // Frames that do not open wait for a key. A gap under way is repaired or given up first, and
        // giving it up asks.
        if self.failing.is_some() || self.buffer.holds_behind_a_gap() {
            return None;
        }
        if self.unfinished() {
            // While its packets still come it is not late, a key picture asked for before least of
            // all. Past the wait for a missing one its end is lost: a late resend may still finish
            // it, so it is kept, and a key frame asked for.
            if !self.asked_since_the_last_packet() {
                return self.last_packet.map(|came| came + self.buffer.single_wait().max(KEY_FRAME_INTERVAL));
            }
            return Some(self.ask_at);
        }
        self.need_key.then_some(self.ask_at)
    }

    /// Asks for a key frame when one is needed at `now` and no packet brought the asking about.
    fn ask_again(&mut self, now: Instant) {
        if let (Some(set), Some(opener)) = (self.failing, &self.opener) {
            if opener.keys.times_set(opener.sender) != set {
                // What came before the key is gone, and a still sender sends nothing more by itself.
                self.failing = None;
                self.ask_key_frame(true, now);
            }
            return;
        }
        if self.ask_again_at().is_none_or(|at| now < at) {
            return;
        }
        if self.unfinished() && !self.asked_since_the_last_packet() {
            self.ask_key_frame(true, now);
        } else {
            self.ask_wait = (self.ask_wait * 2).min(KEY_FRAME_LONGEST_WAIT);
            self.ask_key_frame(false, now);
        }
    }

    fn log_dropped(&mut self, why: &'static str) {
        let now = Instant::now();
        if self.dropped_logged.is_none_or(|at| now.saturating_duration_since(at) >= DROP_LOG_INTERVAL) {
            self.dropped_logged = Some(now);
            let counters = &self.counters;
            tracing::warn!(
                sink = self.sink.0,
                why,
                lost = counters.packets_lost.load(Ordering::Relaxed),
                incomplete = counters.frames_dropped_incomplete.load(Ordering::Relaxed),
                behind = counters.frames_dropped_behind.load(Ordering::Relaxed),
                "dropping pictures"
            );
        }
    }
}
