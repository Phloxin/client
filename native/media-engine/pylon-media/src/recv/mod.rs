// One receiving session: str0m in RTP mode through the direct API on a thread of its own, on the
// node's receive transport. Each sink is one consumer of the node, the Opus of one remote source;
// its packets are decrypted and handed out in the order they arrive, nothing more: no decoding, no
// jitter buffer, no reordering.

mod keys;
#[cfg(test)]
mod tests;

pub use keys::DecryptDrops;

use std::{
    collections::HashMap,
    fmt,
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::Value;
use str0m::{
    Event as RtcEvent, Input, Output, Rtc,
    ice::IceCreds,
    media::{MediaKind, Mid},
    rtp::{Extension, ExtensionMap, RtpPacket, Ssrc},
};

use crate::{
    CloseReason, Error, IceState, KEY_LEN, SourceBinding,
    engine::{STATS_INTERVAL, add_opus},
    link::{self, Link, RouteLost, RouteWatch},
    wait::{RecvWait, Wake},
    params,
    restart::{self, IceRestartOutcome, Restarts},
    wire::{AudioConsumer, RecvWire, RemoteTransport},
};
use keys::Keys;

/// A sink's dropped packets are logged at most this often, with the counts so far, as the
/// client's worker logs them.
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(5);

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
}

/// What the host forwards to the node untouched.
#[derive(Clone, Debug)]
pub struct RecvOpened {
    /// For `ConnectTransport` of the receive transport.
    pub dtls_parameters: Value,
}

/// One sink of a session, from `add_audio_sink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct SinkId(pub u64);

/// Whose frames a sink receives and what they were sent from, for a session with E2EE.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkE2ee {
    /// The client id of the source's owner: its keys open the frames.
    pub sender: u64,
    /// The source binding in the frame AAD: the microphone (tag 1) or a stream's audio (tag 4 with
    /// the stream key), from the source's kind.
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

/// The session's counters, once a second after connecting.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RecvStats {
    pub ms_since_open: u64,
    pub dtls_version: Option<String>,
    /// Every open sink, in the order they were added.
    pub sinks: Vec<SinkStats>,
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
    Error { message: String, fatal: bool },
    Closed(CloseReason),
}

enum Command {
    AddSink(SinkId, AudioConsumer, Option<(u64, pylon_e2ee::Source)>),
    RemoveSink(SinkId),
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

/// One receiving session.
pub struct RecvSession {
    commands: Sender<Command>,
    /// Wakes the session's thread for each command, which it blocks without.
    wake: Wake,
    thread: Option<JoinHandle<()>>,
    encrypted: bool,
    /// What every consumer must agree with.
    wire: RecvWire,
    /// The open sinks' mids and SSRCs, which a new sink must not share.
    sinks: HashMap<SinkId, (String, u32)>,
    next_sink: u64,
    /// The session thread's loop passes, for the tests that count its wakeups.
    #[cfg(test)]
    passes: Arc<std::sync::atomic::AtomicU64>,
}

impl RecvSession {
    /// Binds the socket and starts ICE and DTLS toward the node's receive transport. Returns the
    /// session, what to send the node, its events, and the packets of its sinks.
    #[allow(clippy::type_complexity)]
    pub fn open(params: RecvParams) -> Result<(RecvSession, RecvOpened, Receiver<RecvEvent>, Receiver<ReceivedAudio>), Error> {
        let opened_at = Instant::now();
        let wire = RecvWire::from_router_capabilities(&params.router_rtp_capabilities)?;
        let remote = RemoteTransport::from_json(&params.transport)?;
        let link = Link::open(remote.candidate)?;

        // str0m takes its codecs and extension ids only when it is built: the router's, which
        // every consumer of the node uses.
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
        let mut config = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_rtp_mode(true)
            .clear_codecs()
            .set_extension_map(exts)
            .set_stats_interval(Some(STATS_INTERVAL));
        // Finds a dead path within some 4 s, where str0m's own timing takes over 20.
        restart::voice_ice_timing(&mut config);
        add_opus(config.codec_config(), wire.pt);
        let mut rtc = config.build(Instant::now());
        link.add_candidates(&mut rtc);
        let dtls_parameters = link::connect(&mut rtc.direct_api(), &remote)?;
        let (wait, wake) = link.recv_wait()?;
        tracing::info!(local = %link.local, remote = %remote.candidate, pt = wire.pt, encrypted = params.e2ee, "receive session open");

        let (commands, command_rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let (packets, packet_rx) = mpsc::channel();
        #[cfg(test)]
        let passes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let session = Session {
            rtc,
            link,
            wait,
            commands: command_rx,
            events: events.clone(),
            packets,
            keys: params.e2ee.then(Keys::default),
            sinks: Vec::new(),
            twcc_feedback: false,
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
                encrypted: params.e2ee,
                wire,
                sinks: HashMap::new(),
                next_sink: 1,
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

    /// Receives the Opus of one consumer of the node, from its RTP parameters and, with E2EE,
    /// whose frames they are. Its packets are handed out from the next that comes: add it before
    /// the node's consumer is resumed, since packets of a consumer the session does not know are
    /// dropped.
    pub fn add_audio_sink(&mut self, sink: AudioSinkParams) -> Result<SinkId, Error> {
        let consumer = AudioConsumer::from_rtp_parameters(&sink.rtp_parameters, &self.wire)?;
        let e2ee = match (self.encrypted, sink.e2ee) {
            (true, Some(e2ee)) => {
                if ![1, 4].contains(&e2ee.source.tag) {
                    return Err(Error::invalid(format!("source tag {} does not send Opus", e2ee.source.tag)));
                }
                Some((e2ee.sender, e2ee.source.to_source()?))
            }
            (true, None) => return Err(Error::invalid("the session has E2EE, and the sink has no sender and source")),
            (false, Some(_)) => return Err(Error::InvalidState("opened without E2EE, a sink has no keys to open with")),
            (false, None) => None,
        };
        if let Some((id, _)) = self.sinks.iter().find(|(_, (mid, ssrc))| *mid == consumer.mid || *ssrc == consumer.ssrc) {
            return Err(Error::invalid(format!("sink {} has mid {} or SSRC {} already", id.0, consumer.mid, consumer.ssrc)));
        }
        let id = SinkId(self.next_sink);
        let taken = (consumer.mid.clone(), consumer.ssrc);
        self.send(Command::AddSink(id, consumer, e2ee))?;
        self.next_sink += 1;
        self.sinks.insert(id, taken);
        Ok(id)
    }

    /// Stops receiving a sink, and its counters go. Packets of it that the session's thread handed
    /// out before it took the removal may still be waiting in the packet channel: a caller that
    /// must see none after this filters them by `SinkId`, which is never used again.
    pub fn remove_sink(&mut self, id: SinkId) -> Result<(), Error> {
        if !self.sinks.contains_key(&id) {
            return Err(Error::InvalidState("no such sink"));
        }
        self.send(Command::RemoveSink(id))?;
        self.sinks.remove(&id);
        Ok(())
    }

    /// Sets `sender`'s frame key of `epoch` (the trailer's epoch byte), replacing one of the same
    /// epoch. Keys of other epochs stay, so frames sent before a key change still open.
    pub fn set_key(&self, sender: u64, format: u8, epoch: u8, key: [u8; KEY_LEN]) -> Result<(), Error> {
        if !self.encrypted {
            return Err(Error::InvalidState("opened without E2EE, there is no key to set"));
        }
        self.send(Command::SetKey(sender, params::format(format)?, epoch, key))
    }

    /// Forgets `sender`'s key of `epoch`: frames of that epoch no longer open.
    pub fn remove_key(&self, sender: u64, epoch: u8) -> Result<(), Error> {
        if !self.encrypted {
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

    /// Stops the session and waits for its thread.
    pub fn close(&mut self) {
        let _ = self.send(Command::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for RecvSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// A sink on the session's thread.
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
    keys: Option<Keys>,
    sinks: Vec<Sink>,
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

            let timeout = loop {
                match self.rtc.poll_output().map_err(|e| format!("poll_output: {e}"))? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(transmit) => {
                        if let Some(lost) = self.link.send_watching(&transmit.contents, transmit.destination, &mut self.route) {
                            tracing::warn!(error = %lost.error, address_gone = lost.address_gone, "receive: no route to the node");
                            self.emit(RecvEvent::RouteLost(lost));
                        }
                    }
                    Output::Event(event) => self.rtc_event(event),
                }
            };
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
            self.link.receive_or_wait(&mut self.rtc, &mut buffer, &self.wait, deadline)?;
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
                });
            }
            Command::RemoveSink(id) => {
                let Some(at) = self.sinks.iter().position(|sink| sink.stats.sink == id) else {
                    return;
                };
                let sink = self.sinks.remove(at);
                self.rtc.direct_api().remove_media(sink.mid);
                if let (Some(keys), Some((sender, _))) = (&mut self.keys, &sink.e2ee)
                    && !self.sinks.iter().any(|other| other.e2ee.as_ref().is_some_and(|(s, _)| s == sender))
                {
                    keys.sinks_closed(*sender);
                }
                tracing::info!(sink = id.0, packets = sink.stats.packets, decrypt_drops = sink.stats.decrypt_drops.total(), "sink removed");
            }
            Command::SetKey(sender, format, epoch, key) => {
                if let Some(keys) = &mut self.keys {
                    keys.set_key(sender, format, epoch, key);
                    tracing::info!(sender, epoch, "frame key set");
                }
            }
            Command::RemoveKey(sender, epoch) => {
                if let Some(keys) = &mut self.keys {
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
                }
            }
            _ => {}
        }
    }

    /// Opens a sink's packet and hands it out. One that does not open is counted and dropped,
    /// never handed out as it came.
    fn packet(&mut self, packet: RtpPacket) {
        let ssrc = *packet.header.ssrc;
        // A sink removed while its consumer still sent.
        let Some(sink) = self.sinks.iter_mut().find(|sink| sink.ssrc == ssrc) else {
            return;
        };
        sink.stats.packets += 1;
        sink.stats.bytes += packet.payload.len() as u64;
        let opened = match (&mut self.keys, &sink.e2ee) {
            (None, _) => Ok(packet.payload.to_vec()),
            // An empty frame has nothing to open, and the worker passes it on as it is.
            (Some(_), _) if packet.payload.is_empty() => Ok(Vec::new()),
            (Some(keys), Some((sender, source))) => keys.decrypt(*sender, source, &packet.payload),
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
        };
        self.emit(RecvEvent::Stats(stats));
    }
}
