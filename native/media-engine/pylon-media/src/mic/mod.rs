// One micophone sending session: str0m in RTP mode through the direct API on a thread of its own,
// on the node's send transport, carrying one Opus stream and no video, fed by an `AudioSource` on
// a second thread. Each packet is sealed with the microphone's binding, carries the level of its
// audio for the node's speaking detection, and with DTX on, silence is sent as libwebrtc sends a
// microphone's: the first packet of the encoder's header alone, then nothing until it makes a
// full packet again. The loop blocks between packets, socket reads and str0m's timers.

#[cfg(all(test, feature = "audio"))]
mod tests;

use std::{
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_e2ee::{Codec, Encryptor, FrameError};
use serde::Serialize;
use serde_json::Value;
use str0m::{
    Event as RtcEvent, Input, Output, Rtc,
    ice::IceCreds,
    media::{MediaKind, Mid},
    net::Transmit,
    rtp::{Extension, ExtensionMap, ExtensionValues, RtpWrite, SeqNo, Ssrc},
};

use crate::{
    CloseReason, E2eeParams, Error, IceState, KEY_LEN,
    audio::{
        AudioControl, AudioSource, EncodedAudioFrame, MIN_LEVEL, OpusApplication, OpusSettings, level_of_mean_square, mean_square_of_level,
        waking_audio_frame_channel,
    },
    engine::{AudioRtpClock, Numbers, STATS_INTERVAL, add_opus, median_max, session_cname},
    link::{self, Link, RouteLost, RouteWatch},
    params,
    restart::{self, IceRestartOutcome, Restarts},
    wait::{RecvWait, Wake},
    wire::{MicCodec, MicWire, RemoteTransport},
};

/// The microphone's mid: the first media of its transport, as the Electron client's microphone
/// is the first of its send transport.
const MIC_MID: &str = "0";
/// The microphone's binding in the frame AAD.
const MICROPHONE_TAG: u8 = 1;
/// Packets that wait between the source and the session's thread before pushes fail: 80 ms of
/// 20 ms packets.
const FRAME_QUEUE: usize = 4;
/// libwebrtc's Opus effort on a desktop.
const COMPLEXITY: u8 = 9;
/// The Opus bitrates a host may ask for, as libwebrtc bounds them.
const BITRATES: std::ops::RangeInclusive<u32> = 6_000..=510_000;
/// A packet this short is the encoder's header alone: libopus's DTX frame.
const DTX_PACKET_MAX: usize = 2;
/// libopus refreshes the comfort noise after this many DTX frames in a row (400 ms), and
/// libwebrtc does not mark that refresh as voice.
const DTX_REFRESH_AFTER: u32 = 20;

/// The microphone's Opus: what the encoder does and what the RTP parameters say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicOpus {
    /// The encoder's bitrate, and the encoding's `maxBitrate`.
    pub bitrate: u32,
    /// 10 or 20.
    pub ptime_ms: u8,
    /// Stereo encodes music (libopus's AUDIO application) from two channels, mono speech (VOIP)
    /// from one.
    pub stereo: bool,
    pub fec: bool,
    pub dtx: bool,
}

impl MicOpus {
    /// The Electron client's default microphone profile (`speech` in micAudioProfile.js): 96 kbit/s
    /// mono speech in 20 ms packets, FEC and DTX on.
    pub const SPEECH: MicOpus = MicOpus { bitrate: 96_000, ptime_ms: 20, stereo: false, fec: true, dtx: true };
    /// Its Hi-Fi Voice profile (`hifi`): 128 kbit/s stereo music, FEC on, DTX off.
    pub const HIFI: MicOpus = MicOpus { bitrate: 128_000, ptime_ms: 20, stereo: true, fec: true, dtx: false };

    fn check(&self) -> Result<(), Error> {
        if !BITRATES.contains(&self.bitrate) {
            return Err(Error::invalid(format!("microphone bitrate {} is not in {} to {}", self.bitrate, BITRATES.start(), BITRATES.end())));
        }
        if ![10, 20].contains(&self.ptime_ms) {
            return Err(Error::invalid(format!("microphone ptime {} ms is not 10 or 20", self.ptime_ms)));
        }
        Ok(())
    }

    /// The encoder's settings, as libwebrtc sets up a microphone's encoder.
    pub fn settings(&self) -> OpusSettings {
        OpusSettings {
            bitrate: self.bitrate,
            ptime_ms: self.ptime_ms,
            channels: if self.stereo { 2 } else { 1 },
            application: if self.stereo { OpusApplication::Audio } else { OpusApplication::Voip },
            fec: self.fec,
            dtx: self.dtx,
            complexity: COMPLEXITY,
        }
    }

    fn codec(&self) -> MicCodec {
        MicCodec { bitrate: self.bitrate, ptime_ms: self.ptime_ms, stereo: self.stereo, fec: self.fec, dtx: self.dtx }
    }
}

impl Default for MicOpus {
    fn default() -> Self {
        MicOpus::SPEECH
    }
}

/// Everything `MicSession::open` needs.
#[derive(Clone, Debug)]
pub struct MicParams {
    /// The router's RTP capabilities, as the node sends them.
    pub router_rtp_capabilities: Value,
    /// The send transport's parameters, as the node sends them.
    pub transport: Value,
    /// Frame encryption with the microphone's binding (source tag 1), or `None` to send in the
    /// clear.
    pub e2ee: Option<E2eeParams>,
    pub opus: MicOpus,
}

/// What the host forwards to the node untouched.
#[derive(Clone, Debug)]
pub struct MicOpened {
    /// For `ConnectTransport` of the send transport.
    pub dtls_parameters: Value,
    /// For `CreateSource` of the Microphone.
    pub rtp_parameters: Value,
}

/// The session's counters, once a second after connecting. In all since the open unless said
/// otherwise.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MicStats {
    pub ms_since_open: u64,
    pub dtls_version: Option<String>,
    pub paused: bool,
    /// Packets the source made.
    pub frames_encoded: u64,
    /// Packets handed to the transport; of those, the encoder's DTX packets and the ones flagged as
    /// voice.
    pub frames_sent: u64,
    pub dtx_frames_sent: u64,
    pub voice_frames_sent: u64,
    /// DTX packets not sent: the second and later of a silence.
    pub frames_skipped_dtx: u64,
    /// Packets the source made while the session was too far behind to take them.
    pub frames_dropped_capture: u64,
    /// Packets the source did not encode because they were finished too long after their capture.
    pub frames_dropped_stale: u64,
    pub frames_dropped_encryption: u64,
    /// RTP packets on the socket and their bytes, headers included.
    pub packets_sent: u64,
    pub bytes_sent: u64,
    /// The packets on the socket since the last statistics.
    pub bitrate_bps: u64,
    /// What the encoder is set to.
    pub encoder_bitrate_bps: u32,
    /// From the node's receiver reports: the fraction lost in the last, the packets lost in all,
    /// the interarrival jitter, and the round trip.
    pub loss_fraction: Option<f32>,
    pub packets_lost: Option<u64>,
    pub jitter_ms: Option<f64>,
    pub rtt_ms: Option<f64>,
    /// From capture to the encoder, and the encode time, per packet since the last statistics.
    pub capture_delay_ms_median: Option<f64>,
    pub encode_ms_median: Option<f64>,
}

/// What a microphone session reports.
#[derive(Clone, Debug, PartialEq)]
pub enum MicEvent {
    IceState(IceState),
    Connected,
    /// How the ICE restart a `restart_ice` began ended.
    IceRestart(IceRestartOutcome),
    /// The OS refused a send because the route to the node is gone; told once until a send gets
    /// through again.
    RouteLost(RouteLost),
    Stats(MicStats),
    /// What the packets sent are flagged as changed: voice, or not (a DTX packet, its comfort noise
    /// refresh, the silence after it). Told with the first packet sent after the change, and as not
    /// voice when the source stops.
    Voice(bool),
    /// A fatal error ends the session (a `Closed` follows); its source failing or ending is one.
    Error { message: String, fatal: bool },
    Closed(CloseReason),
}

enum Command {
    Start(Box<dyn AudioSource>),
    PrepareOpus(MicOpus, Sender<Result<Value, Error>>),
    SetKey(pylon_e2ee::Format, u8, [u8; KEY_LEN]),
    SetPaused(bool),
    RestartIce(IceCreds, Duration),
    /// Panics on the session's thread, as a bug there would.
    #[cfg(all(test, feature = "audio"))]
    Panic,
    Close,
}

/// One microphone sending session.
pub struct MicSession {
    commands: Sender<Command>,
    /// Wakes the session's thread for each command, which it blocks without.
    wake: Wake,
    thread: Option<JoinHandle<()>>,
    encrypted: bool,
    started: bool,
    /// The session thread's loop passes, for the tests that count its wakeups.
    #[cfg(all(test, feature = "audio"))]
    passes: Arc<AtomicU64>,
}

impl MicSession {
    /// Binds the socket and starts ICE and DTLS toward the node's send transport. Returns the
    /// session, what to send the node, and its events.
    pub fn open(params: MicParams) -> Result<(MicSession, MicOpened, Receiver<MicEvent>), Error> {
        let opened_at = Instant::now();
        params.opus.check()?;
        let wire = MicWire::from_router_capabilities(&params.router_rtp_capabilities)?;
        let remote = RemoteTransport::from_json(&params.transport)?;
        let encryption = params.e2ee.as_ref().map(Sealing::new).transpose()?;
        let numbers = Numbers::pick()?;
        let cname = session_cname()?;
        let link = Link::open(remote.candidate)?;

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
        let dtls_parameters = {
            let mut api = rtc.direct_api();
            let dtls_parameters = link::connect(&mut api, &remote)?;
            api.declare_media(MIC_MID.into(), MediaKind::Audio);
            api.declare_stream_tx(Ssrc::from(numbers.ssrc), None, MIC_MID.into(), None);
            dtls_parameters
        };
        let (wait, wake) = link.recv_wait()?;
        let rtp_parameters = wire.rtp_parameters(MIC_MID, numbers.ssrc, &cname, params.opus.codec());
        let encrypted = encryption.is_some();
        tracing::info!(
            local = %link.local,
            remote = %remote.candidate,
            pt = wire.pt,
            ssrc = numbers.ssrc,
            first_seq = numbers.seq,
            audio_level = wire.audio_level_id.is_some(),
            transport_cc = wire.twcc_id.is_some(),
            encrypted,
            opus = ?params.opus,
            "microphone session open"
        );

        let (commands, command_rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        #[cfg(all(test, feature = "audio"))]
        let passes = Arc::new(AtomicU64::new(0));
        let settings = params.opus.settings();
        let pt = wire.pt;
        let session = Session {
            rtc,
            link,
            wait,
            wake: wake.clone(),
            commands: command_rx,
            events: events.clone(),
            wire,
            cname,
            mid_counter: 0,
            pt,
            mid: MIC_MID.into(),
            ssrc: Ssrc::from(numbers.ssrc),
            seq: numbers.seq,
            clock: AudioRtpClock::new(numbers.rtp_base),
            settings,
            sealing: encryption,
            source: SourceState::None,
            paused: false,
            dtx: DtxGate::default(),
            marker: MarkerBit::default(),
            level: LevelSum::default(),
            voice: false,
            last_loss: None,
            opened_at,
            connected: false,
            next_stats: opened_at,
            stats: MicStats { encoder_bitrate_bps: settings.bitrate, ..MicStats::default() },
            stats_at: (opened_at, 0),
            encrypt_errors_logged: Vec::new(),
            restarts: Restarts::default(),
            route: RouteWatch::default(),
            #[cfg(all(test, feature = "audio"))]
            passes: passes.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("pylon-media microphone".into())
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
                    tracing::error!(%message, "microphone session panicked");
                    let _ = events.send(MicEvent::Error { message: format!("panic: {message}"), fatal: true });
                    let _ = events.send(MicEvent::Closed(CloseReason::Error));
                }
            })
            .map_err(|e| Error::io("microphone thread", e))?;

        Ok((
            MicSession {
                commands,
                wake,
                thread: Some(thread),
                encrypted,
                started: false,
                #[cfg(all(test, feature = "audio"))]
                passes,
            },
            MicOpened { dtls_parameters, rtp_parameters },
            event_rx,
        ))
    }

    fn send(&self, command: Command) -> Result<(), Error> {
        self.commands.send(command).map_err(|_| Error::Closed)?;
        self.wake.wake();
        Ok(())
    }

    /// Starts the microphone's audio from `source` once the transport is connected and while the
    /// session is not paused. Once per session (or again after `prepare_opus`). The source
    /// encodes with the session's Opus settings (`AudioControl::opus_settings`). A source that
    /// fails or ends ends the session.
    pub fn start(&mut self, source: Box<dyn AudioSource>) -> Result<(), Error> {
        if self.started {
            return Err(Error::InvalidState("already started"));
        }
        self.send(Command::Start(source))?;
        self.started = true;
        Ok(())
    }

    /// Switches the microphone's Opus profile (`Speech` mono 96k DTX ↔ `Hi-Fi` stereo 128k
    /// no-DTX) on the existing send transport, stopping the previous source, allocating a fresh
    /// SSRC/mid on the same `Rtc` while preserving the E2EE encryptor and monotonic counter, and
    /// returning the new `rtp_parameters` for `CreateSource { replaces }`. Call `replace_source`
    /// once the node answers `Source`.
    pub fn prepare_opus(&mut self, opus: MicOpus) -> Result<Value, Error> {
        opus.check()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::PrepareOpus(opus, reply_tx))?;
        let rtp_parameters = reply_rx.recv().map_err(|_| Error::Closed)??;
        self.started = false;
        Ok(rtp_parameters)
    }

    /// Starts a replacement `AudioSource` after `prepare_opus`.
    pub fn replace_source(&mut self, source: Box<dyn AudioSource>) -> Result<(), Error> {
        self.send(Command::Start(source))?;
        self.started = true;
        Ok(())
    }

    /// Replaces the frame key. The kid and the counter carry on.
    pub fn set_key(&self, format: u8, epoch: u8, key: [u8; KEY_LEN]) -> Result<(), Error> {
        if !self.encrypted {
            return Err(Error::InvalidState("opened without E2EE, there is no key to replace"));
        }
        self.send(Command::SetKey(params::format(format)?, epoch, key))
    }

    /// Stops sending, or sends again, without closing. Paused, the source is stopped and nothing
    /// is sent; resumed, it starts again with a new encoder, so nothing it held from before goes
    /// out, and the RTP timestamps step over the pause. The command is taken between packets: after
    /// a pause returns, at most one packet is still sealed (the one the thread may be taking from
    /// the source then), and at most two go out (that one, and one sealed before that was not yet
    /// on the socket); the rest the source had queued are dropped unsealed.
    pub fn set_paused(&self, paused: bool) -> Result<(), Error> {
        self.send(Command::SetPaused(paused))
    }

    /// Restarts ICE on the transport with the node's new `ice_parameters`, from its
    /// `IceRestarted` answer to `RestartIce`, for a path that died while the signalling lives.
    /// The source, encoder, sealing and DTLS stay as they are: packets keep their sequence numbers
    /// and frame counters, and reach the node again once ICE connects. `IceRestart` tells how it
    /// ended: connected; failed, when not connected `within` (`ICE_RESTART_LIMIT` for most
    /// callers); or superseded by a newer restart. Harmless while the path is up: its pair is
    /// checked again with the new credentials.
    pub fn restart_ice(&self, ice_parameters: &Value, within: Duration) -> Result<(), Error> {
        let creds = restart::remote_credentials(ice_parameters)?;
        self.send(Command::RestartIce(creds, within))
    }

    /// Stops the session and waits for its threads.
    pub fn close(&mut self) {
        let _ = self.send(Command::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for MicSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Frame encryption: the encryptor with the kid and counter the open gave, and the microphone's
/// binding.
struct Sealing {
    encryptor: Encryptor,
    source: pylon_e2ee::Source,
}

impl Sealing {
    fn new(e2ee: &E2eeParams) -> Result<Self, Error> {
        if e2ee.source.tag != MICROPHONE_TAG || e2ee.source.stream_key.is_some() {
            return Err(Error::invalid(format!("a microphone is bound as source tag {MICROPHONE_TAG}, not {:?}", e2ee.source)));
        }
        let format = params::format(e2ee.format)?;
        let source = e2ee.source.to_source()?;
        let mut encryptor = Encryptor::new(e2ee.kid, e2ee.counter);
        encryptor.set_key(format, e2ee.epoch, &e2ee.key);
        Ok(Sealing { encryptor, source })
    }

    fn seal(&mut self, packet: &[u8]) -> Result<Vec<u8>, FrameError> {
        self.encryptor.encrypt(Codec::Opus, &self.source, packet)
    }
}

/// libwebrtc's rule for a DTX encoder's packets (`WebRtcOpus_Encode`): of the encoder's header-only
/// packets in a row only the first is sent, to tell the decoder the encoder went into DTX; and
/// `AudioEncoderOpusImpl`'s voice flag: a packet is voice unless it is a DTX packet or the comfort
/// noise refresh that follows 20 of them.
#[derive(Debug, Default)]
struct DtxGate {
    in_dtx: bool,
    /// DTX packets in a row, the ones not sent too.
    consecutive: u32,
}

impl DtxGate {
    /// Whether a packet of `len` bytes is sent, and if so whether it is voice.
    fn take(&mut self, len: usize) -> Option<bool> {
        let dtx = len <= DTX_PACKET_MAX;
        let voice = !dtx && self.consecutive != DTX_REFRESH_AFTER;
        self.consecutive = if dtx { self.consecutive + 1 } else { 0 };
        if dtx {
            if self.in_dtx {
                return None;
            }
            self.in_dtx = true;
        } else {
            self.in_dtx = false;
        }
        Some(voice)
    }
}

/// libwebrtc's marker bit for audio (`RTPSenderAudio::MarkerBit`, one payload type): set on the
/// first packet if it is voice, and on the first voice packet after one that was not. Packets not
/// sent do not count.
#[derive(Debug, Default)]
struct MarkerBit {
    started: bool,
    after_silence: bool,
}

impl MarkerBit {
    fn of(&mut self, voice: bool) -> bool {
        if !std::mem::replace(&mut self.started, true) {
            self.after_silence = !voice;
            return voice;
        }
        if !voice {
            self.after_silence = true;
            return false;
        }
        std::mem::replace(&mut self.after_silence, false)
    }
}

/// The level of the audio since the packet sent last, as libwebrtc averages the frames' mean
/// squares between the packets it sends (frames not sent included).
#[derive(Debug, Default)]
struct LevelSum {
    mean_squares: f64,
    frames: u32,
}

impl LevelSum {
    fn add(&mut self, level: Option<u8>) {
        if let Some(level) = level {
            self.mean_squares += mean_square_of_level(level);
            self.frames += 1;
        }
    }

    /// The level of the packet being sent, in -dBov; silence when the source measured none.
    fn take(&mut self) -> u8 {
        let taken = std::mem::take(self);
        if taken.frames == 0 { MIN_LEVEL } else { level_of_mean_square(taken.mean_squares / f64::from(taken.frames)) }
    }
}

/// A source on its thread: its control, its packets, the packets it made that had no room. Its
/// thread hands the source back when it returns.
struct Running {
    control: Arc<AudioControl>,
    thread: JoinHandle<Box<dyn AudioSource>>,
    frames: Receiver<EncodedAudioFrame>,
    dropped: Arc<AtomicU64>,
}

/// Where the source is.
enum SourceState {
    None,
    /// Given, waiting for the transport to connect and the session to be unpaused.
    Waiting(Box<dyn AudioSource>),
    Running(Running),
    /// Stopped by a pause: its thread, which hands it back for the resume.
    Stopped(JoinHandle<Box<dyn AudioSource>>),
}

/// Everything the session's thread owns.
struct Session {
    rtc: Rtc,
    link: Link,
    /// After `link`, so the socket closes before the wait's handles.
    wait: RecvWait,
    /// For the source's sink, which wakes the loop for each packet.
    wake: Wake,
    commands: Receiver<Command>,
    events: Sender<MicEvent>,
    wire: MicWire,
    cname: String,
    mid_counter: u32,
    pt: u8,
    mid: Mid,
    ssrc: Ssrc,
    seq: u64,
    clock: AudioRtpClock,
    settings: OpusSettings,
    sealing: Option<Sealing>,
    source: SourceState,
    paused: bool,
    dtx: DtxGate,
    marker: MarkerBit,
    level: LevelSum,
    /// Whether the packets sent last were voice, as last told.
    voice: bool,
    /// The loss in the node's last receiver report, which a restarted source protects against
    /// from its start.
    last_loss: Option<f32>,
    opened_at: Instant,
    connected: bool,
    next_stats: Instant,
    stats: MicStats,
    /// When the statistics were last taken, and the bytes sent then.
    stats_at: (Instant, u64),
    encrypt_errors_logged: Vec<FrameError>,
    restarts: Restarts,
    /// Whether the route to the node is known to be gone.
    route: RouteWatch,
    #[cfg(all(test, feature = "audio"))]
    passes: Arc<AtomicU64>,
}

impl Session {
    fn run(mut self) {
        let reason = match self.run_loop() {
            Ok(reason) => reason,
            Err(message) => {
                tracing::error!(%message, "microphone session stopped");
                self.emit(MicEvent::Error { message, fatal: true });
                CloseReason::Error
            }
        };
        if let Some(thread) = self.stop_source() {
            let _ = thread.join();
        }
        if let SourceState::Stopped(thread) = std::mem::replace(&mut self.source, SourceState::None) {
            let _ = thread.join();
        }
        tracing::info!(?reason, frames = self.stats.frames_sent, "microphone session closed");
        self.emit(MicEvent::Closed(reason));
    }

    fn emit(&self, event: MicEvent) {
        let _ = self.events.send(event);
    }

    fn ms_since_open(&self) -> u64 {
        self.opened_at.elapsed().as_millis() as u64
    }

    fn run_loop(&mut self) -> Result<CloseReason, String> {
        let mut buffer = vec![0u8; 2000];
        loop {
            #[cfg(all(test, feature = "audio"))]
            self.passes.fetch_add(1, Ordering::Relaxed);
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Close) | Err(TryRecvError::Disconnected) => return Ok(CloseReason::Requested),
                    Ok(command) => self.command(command)?,
                    Err(TryRecvError::Empty) => break,
                }
            }
            if self.connected && !self.paused {
                self.start_source()?;
            }

            let timeout = loop {
                match self.rtc.poll_output().map_err(|e| format!("poll_output: {e}"))? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(transmit) => self.transmit(transmit),
                    Output::Event(event) => self.rtc_event(event),
                }
            };
            if !self.rtc.is_alive() {
                return Ok(CloseReason::Disconnected);
            }
            // Connected in this pass: the source starts now, not after the wait below, which can
            // last until str0m's next timer (hundreds of milliseconds of a microphone lost).
            if self.connected && !self.paused {
                self.start_source()?;
            }

            let now = Instant::now();
            if self.connected && now >= self.next_stats {
                self.emit_stats(now);
                self.next_stats = (self.next_stats + STATS_INTERVAL).max(now);
            }

            if let Some(outcome) = self.restarts.expired(now) {
                self.restart_ended(outcome);
            }

            if let Some(frame) = self.next_frame()? {
                self.send_frame(frame);
                continue;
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

    fn command(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Start(source) => self.source = SourceState::Waiting(source),
            Command::PrepareOpus(opus, reply) => {
                let res = self.reconfigure_opus(opus);
                let _ = reply.send(res);
            }
            Command::SetKey(format, epoch, key) => {
                if let Some(sealing) = &mut self.sealing {
                    sealing.encryptor.set_key(format, epoch, &key);
                    tracing::info!(epoch, "frame key replaced");
                }
            }
            Command::SetPaused(paused) => {
                if paused == self.paused {
                    return Ok(());
                }
                self.paused = paused;
                if paused && let Some(thread) = self.stop_source() {
                    self.source = SourceState::Stopped(thread);
                }
                tracing::info!(paused, "microphone");
            }
            Command::RestartIce(creds, within) => {
                self.link.restart_ice(&mut self.rtc, creds);
                tracing::info!(ms = self.ms_since_open(), within_ms = within.as_millis() as u64, "microphone ice restart");
                if let Some(outcome) = self.restarts.begin(Instant::now(), within) {
                    self.emit(MicEvent::IceRestart(outcome));
                }
            }
            #[cfg(all(test, feature = "audio"))]
            Command::Panic => panic!("a bug on the session's thread"),
            Command::Close => {}
        }
        Ok(())
    }

    /// Stops a running source and returns its thread. What it made and was not sent goes, and the
    /// packets after it start a new timeline: a new encoder, the next timestamp by its capture
    /// time, the marker as on the first packet.
    fn stop_source(&mut self) -> Option<JoinHandle<Box<dyn AudioSource>>> {
        let running = match std::mem::replace(&mut self.source, SourceState::None) {
            SourceState::Running(running) => running,
            // Preserve waiting or already-stopped sources so a pause before connect or a close
            // while paused does not drop them.
            other => {
                self.source = other;
                return None;
            }
        };
        running.control.stop();
        self.stats.frames_dropped_capture += running.dropped.load(Ordering::Relaxed);
        self.stats.frames_dropped_stale += running.control.take_report().frames_dropped_stale;
        self.clock.dropped();
        self.dtx = DtxGate::default();
        self.marker = MarkerBit::default();
        self.level = LevelSum::default();
        self.tell_voice(false);
        Some(running.thread)
    }

    /// Stops any active/stopped source, registers a fresh mid + SSRC for `opus` on the existing
    /// str0m transport (preserving E2EE encryptor/counter), and returns its `rtp_parameters`.
    fn reconfigure_opus(&mut self, opus: MicOpus) -> Result<Value, Error> {
        opus.check()?;
        if let Some(thread) = self.stop_source() {
            let _ = thread.join();
        }
        if let SourceState::Stopped(thread) = std::mem::replace(&mut self.source, SourceState::None) {
            let _ = thread.join();
        }
        let numbers = Numbers::pick()?;
        self.mid_counter += 1;
        let mid_str = self.mid_counter.to_string();
        let next_mid: Mid = mid_str.as_str().into();
        {
            let mut api = self.rtc.direct_api();
            api.declare_media(next_mid, MediaKind::Audio);
            api.declare_stream_tx(Ssrc::from(numbers.ssrc), None, next_mid, None);
        }
        let settings = opus.settings();
        let rtp_parameters = self.wire.rtp_parameters(&mid_str, numbers.ssrc, &self.cname, opus.codec());
        self.mid = next_mid;
        self.ssrc = Ssrc::from(numbers.ssrc);
        self.seq = numbers.seq;
        self.clock = AudioRtpClock::new(numbers.rtp_base);
        self.settings = settings;
        self.dtx = DtxGate::default();
        self.marker = MarkerBit::default();
        self.level = LevelSum::default();
        self.stats.encoder_bitrate_bps = settings.bitrate;
        tracing::info!(
            mid = %mid_str,
            ssrc = numbers.ssrc,
            opus = ?opus,
            "microphone session reconfigured on existing transport"
        );
        Ok(rtp_parameters)
    }

    /// Starts the source given, or the one a pause stopped, on a thread of its own with a new
    /// control.
    fn start_source(&mut self) -> Result<(), String> {
        let mut source = match std::mem::replace(&mut self.source, SourceState::None) {
            SourceState::Waiting(source) => source,
            // Stopped a while ago: its thread has returned or is about to.
            SourceState::Stopped(thread) => thread.join().map_err(|_| "audio source: panicked".to_string())?,
            other => {
                self.source = other;
                return Ok(());
            }
        };
        let control = Arc::new(AudioControl::with_settings(self.settings));
        if let Some(loss) = self.last_loss {
            control.set_loss_fraction(loss);
        }
        let (sink, frames, dropped) = waking_audio_frame_channel(FRAME_QUEUE, Some(self.wake.clone()));
        let thread = {
            let control = control.clone();
            std::thread::Builder::new()
                .name("pylon-media microphone source".into())
                .spawn(move || {
                    let _priority = crate::priority::media_thread();
                    source.run(sink, &control);
                    source
                })
                .map_err(|e| format!("audio source thread: {e}"))?
        };
        tracing::info!(bitrate = self.settings.bitrate, channels = self.settings.channels, dtx = self.settings.dtx, "microphone source started");
        self.source = SourceState::Running(Running { control, thread, frames, dropped });
        Ok(())
    }

    /// The source's next packet if one waits. A source that failed, or is gone from its channel,
    /// ends the session.
    fn next_frame(&mut self) -> Result<Option<EncodedAudioFrame>, String> {
        let SourceState::Running(running) = &self.source else {
            return Ok(None);
        };
        if let Some(failure) = running.control.failure() {
            return Err(format!("audio source: {failure}"));
        }
        match running.frames.try_recv() {
            Ok(frame) => Ok(Some(frame)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(running.control.failure().map_or_else(|| "audio source: ended".into(), |failure| format!("audio source: {failure}"))),
        }
    }

    /// Sends one packet as libwebrtc would: a DTX packet after the first of a silence is not sent;
    /// the rest are sealed (one that does not seal is dropped, never sent in the clear) and go out
    /// with their level, voice flag and marker.
    fn send_frame(&mut self, frame: EncodedAudioFrame) {
        self.stats.frames_encoded += 1;
        self.level.add(frame.audio_level);
        let Some(voice) = self.dtx.take(frame.data.len()) else {
            self.stats.frames_skipped_dtx += 1;
            self.clock.dropped();
            self.tell_voice(false);
            return;
        };
        let dtx = frame.data.len() <= DTX_PACKET_MAX;
        let data = match &mut self.sealing {
            None => frame.data,
            Some(sealing) => match sealing.seal(&frame.data) {
                Ok(sealed) => sealed,
                Err(error) => {
                    self.stats.frames_dropped_encryption += 1;
                    self.clock.dropped();
                    if !self.encrypt_errors_logged.contains(&error) {
                        self.encrypt_errors_logged.push(error);
                        tracing::warn!(%error, "microphone frame dropped, encryption failed");
                    }
                    return;
                }
            },
        };
        let (rtp_time, _) = self.clock.stamp(frame.capture_time, frame.samples, frame.discontinuity);
        let marker = self.marker.of(voice);
        let level = self.level.take();
        // As the share's audio: never a wallclock in the future.
        let wallclock = frame.capture_time.min(Instant::now());
        let ext_vals = ExtensionValues { audio_level: Some(-(level as i8)), voice_activity: Some(voice), ..Default::default() };
        let mut api = self.rtc.direct_api();
        let Some(stream) = api.stream_tx(&self.ssrc) else {
            return;
        };
        stream.write_rtp(RtpWrite::new(self.pt.into(), SeqNo::from(self.seq), rtp_time, wallclock, data).marker(marker).nackable(false).ext_vals(ext_vals));
        self.seq += 1;
        self.stats.frames_sent += 1;
        self.stats.dtx_frames_sent += u64::from(dtx);
        self.stats.voice_frames_sent += u64::from(voice);
        self.tell_voice(voice);
    }

    /// Tells a change of the voice flag.
    fn tell_voice(&mut self, voice: bool) {
        if std::mem::replace(&mut self.voice, voice) != voice {
            self.emit(MicEvent::Voice(voice));
        }
    }

    fn transmit(&mut self, transmit: Transmit) {
        let data: &[u8] = &transmit.contents;
        // SRTP leaves the RTP header readable. RTCP packet types land in 192..=223.
        if data.len() >= 12 && (128..192).contains(&data[0]) && !(192..=223).contains(&data[1]) && data[1] & 0x7f == self.pt {
            self.stats.packets_sent += 1;
            self.stats.bytes_sent += data.len() as u64;
        }
        if let Some(lost) = self.link.send_watching(data, transmit.destination, &mut self.route) {
            tracing::warn!(error = %lost.error, address_gone = lost.address_gone, "microphone: no route to the node");
            self.emit(MicEvent::RouteLost(lost));
        }
    }

    fn rtc_event(&mut self, event: RtcEvent) {
        match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.next_stats = Instant::now() + STATS_INTERVAL;
                self.stats.dtls_version = self.rtc.direct_api().dtls_protocol_version().map(|v| format!("{v:?}"));
                tracing::info!(ms = self.ms_since_open(), dtls = ?self.stats.dtls_version, "microphone session connected");
                self.emit(MicEvent::Connected);
            }
            RtcEvent::IceConnectionStateChange(state) => {
                let state = link::ice_state(state);
                tracing::info!(?state, ms = self.ms_since_open(), "microphone ice");
                self.emit(MicEvent::IceState(state));
                if let Some(outcome) = self.restarts.ice(state) {
                    self.restart_ended(outcome);
                }
                // A pair given up while its caller still waits for it (to connect at all, or a
                // restart to connect within its limit) is checked again: the caller's limit
                // decides when the path is dead, not the voice timing's few seconds.
                if state == IceState::Disconnected && (!self.connected || self.restarts.under_way()) {
                    tracing::info!(connected = self.connected, "microphone ice: checking the pair again");
                    self.link.recheck(&mut self.rtc);
                }
            }
            RtcEvent::MediaEgressStats(report) if report.mid == self.mid => {
                if let Some(loss) = report.loss {
                    self.stats.loss_fraction = Some(loss);
                    self.last_loss = Some(loss);
                    if let SourceState::Running(running) = &self.source {
                        running.control.set_loss_fraction(loss);
                    }
                }
                if let Some(rtt) = report.rtt {
                    self.stats.rtt_ms = Some(rtt.as_secs_f64() * 1000.0);
                }
                if let Some(remote) = report.remote {
                    self.stats.packets_lost = Some(remote.packets_lost);
                    self.stats.jitter_ms = Some(f64::from(remote.jitter) * 1000.0 / f64::from(crate::audio::SAMPLE_RATE));
                }
            }
            _ => {}
        }
    }

    /// Tells how the restart under way ended.
    fn restart_ended(&mut self, outcome: IceRestartOutcome) {
        let ms = self.restarts.began().map(|at| at.elapsed().as_millis() as u64);
        tracing::info!(?outcome, ms_since_restart = ms, "microphone ice restart ended");
        self.emit(MicEvent::IceRestart(outcome));
    }

    fn emit_stats(&mut self, now: Instant) {
        let mut stats = self.stats.clone();
        stats.ms_since_open = self.ms_since_open();
        stats.paused = self.paused;
        if let SourceState::Running(running) = &self.source {
            let mut report = running.control.take_report();
            stats.frames_dropped_capture += running.dropped.load(Ordering::Relaxed);
            stats.frames_dropped_stale += report.frames_dropped_stale;
            stats.capture_delay_ms_median = median_max(&mut report.capture_delay_ms).0;
            stats.encode_ms_median = median_max(&mut report.encode_ms).0;
            // `take_report` keeps the stale count, the running total of this source.
            running.control.update_report(|r| r.frames_dropped_stale = report.frames_dropped_stale);
        }
        let (at, bytes) = std::mem::replace(&mut self.stats_at, (now, stats.bytes_sent));
        let seconds = now.saturating_duration_since(at).as_secs_f64();
        if seconds > 0.0 {
            stats.bitrate_bps = ((stats.bytes_sent - bytes) as f64 * 8.0 / seconds).round() as u64;
        }
        self.emit(MicEvent::Stats(stats));
    }
}
