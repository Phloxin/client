// `join`: one stay in a voice channel from login to leave, across the voice sessions that carry
// it.
//
// A voice session outlives its socket. When the socket goes without a code (a dropped connection,
// a network error, or 40 s without a frame), the session is resumed on a new socket: the media
// transports, the sinks, the microphone, the playback and the call's member stay as they are and
// media keeps flowing; the matcher parks what was in flight and the replay settles it. When the
// node refuses the resume, closes with a code that ends the session, or the session breaks on our
// side (a dead media path, a refused transport, a stream that can't be trusted), the session is
// torn down and a new one made in the same process: a new ticket (op 14), Identify, new
// transports, sinks and microphone, while the devices stay open and the member keeps its group
// and keys. What to do and when is `pylon_voice_signal::life`'s; this file does it.
//
// An outage begins when the voice socket is lost or a media path is found dead, and it is over
// only once a session is ready on a socket and every transport it has asked for has connected and
// is not found dead: new sessions made along the way do not end it. Its backoff grows and its
// give-up clock runs until then; at the give-up the stay ends, whatever is under way.
//
// Our share and our camera are part of the session too (`sending`). A resume keeps them as it keeps
// the microphone, a new session has them published anew, a confirmed move to another channel ends
// them. What goes wrong with one of them never ends the session.
//
// Nothing the loop awaits holds the event socket's heartbeat, which runs in a task of its own
// (`events`), nor waits on a device, whose opens run on threads of their own (`audio`).

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    future::{Future, pending},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant as StdInstant, SystemTime, UNIX_EPOCH},
};

use pylon_call_api::{
    CallEnd, CallPhase, CallQuality, ChangedBy, ChannelId, EventLink, Notice, RemoteVideo, TileKey,
    VideoSource,
};
use pylon_media::{
    MicEvent, MicStats, RecvEvent, RecvStats, SinkId,
    video::{
        decode::{DecodeAdapter, DecodeProbe, probe_software},
        watch::{GPU_DEADLINE, open_error_within, probe_within},
    },
};
use pylon_voice_audio::{
    AudioEvent, DeviceLists, Devices as AudioBackend, EchoReference, InputMode, Profile,
    Settings as MicSettings, VoiceAudio,
};
use pylon_voice_signal::{
    Attempt, ChannelSnapshot, CloseCode, ErrorObject, GroupEvent, Handled, LocalId, Loss, Next,
    Outcome, Plan, Recovery, Request, RequestMatcher, Resumable, ServerMessage, Snowflake, Socket,
    StreamKey, Ticket, Verdict, VoiceChannelState, classify_close, decode_frame,
    events::{
        self, Channel, ChannelType, ErrorData, EventFrame, PresenceStatus, Ready, StreamWatching,
        VoiceState, VoiceStateChangeReason, VoiceStateUpdate, VoiceTicket, VoiceTicketError,
        is_ticket_request_op, op, voice_socket_url,
        voice_ticket_error,
    },
    life::{self, ESTABLISH_TIMEOUT, RESUME_TIMEOUT},
    matcher::MatcherError,
    opus_receive_capabilities,
};
use serde_json::{Value, json};
use tokio::{
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot, watch,
    },
    time::{Instant, sleep_until, timeout_at},
};
use tracing::{debug, error, info, warn};

use self::sending::{Sending, SendingInput, Setup, Sides};
use crate::{
    AuthCredential, CallCommand, CallEvent, CallEventSink, CallHooks, MemberSummary, QuietGuard,
    VideoDevice,
    args::{Join, Tone, WatchVideo},
    attenuation::AttenuationController,
    audio::{self, DeviceNotice, MicSetup, event_line},
    auth::{AccountSession, AuthError, ProactiveRefreshGuard},
    camera::CameraInput,
    cues::CueClips,
    debug_stats::DebugNews,
    dial,
    directory::{Directory, DirectoryChanges, DirectorySink, RingsSink, VoiceTransitionSink},
    e2ee::{Call, Effect},
    emit,
    event_bus::{BusConfig, BusEvent, EventBus},
    media::{
        Media, MediaInput, SharedVideoOutputBuilder, SourcesSink, WatchRequest, decode_adapter,
    },
    mic::{Mic, MicInput, SharedSource},
    net::{self, CLIENT_NAME, Heard, Incoming, Ws},
    path::{Flow, PathWatch},
    rings::{RING_TICK_INTERVAL_MS, RingNotification},
    settings::{CaptureSettings, NativeSettings, capture_echo_reference, capture_input_mode},
    settings_store::SettingsStore,
    share::source::ShareInput,
    timers::{Pending, Phase, Timer, Timers, next_report},
    transports::TransportBudget,
    video_caps,
    view_roles::ViewRole,
};

mod commands;
mod sending;
#[cfg(test)]
mod sending_tests;

/// Returns the current Unix wall-clock timestamp in milliseconds (used for ring deadlines).
fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Whether our own `channel_id` going `None` is only the first half of a two-step move into a
/// private DM call.
///
/// DM calls are private, so when moving from a public voice channel into a DM the backend first
/// broadcasts `channel_id: null` to everyone who could see the old channel (including us), then
/// immediately sends the DM's `channel_id`. Treating that first update as a kick would wrongly
/// tear down the call.
pub(crate) fn is_dm_move_first_half(
    old_channel: Option<&Snowflake>,
    new_channel: Option<&Snowflake>,
    declared_channel: Option<&Snowflake>,
    declared_is_dm: bool,
) -> bool {
    new_channel.is_none()
        && old_channel.is_some()
        && declared_channel != old_channel
        && declared_is_dm
}

/// How long a pushed voice ticket may take, as the Electron client waits for one.
const TICKET_WAIT: Duration = Duration::from_secs(10);

/// How long the backend may take to confirm our leave before the event socket closes anyway.
const LEAVE_WAIT: Duration = Duration::from_secs(5);

/// How long to wait for a voice socket close code after the backend reports `channel_id: null`
/// before ending the call as `CallEnd::TakenOut`.
const TAKEN_OUT_WAIT: Duration = Duration::from_secs(3);

/// Op 5 frame carrying only mute/deafen flags with `channel_id` omitted so channel membership is
/// left unchanged.
pub(super) fn voice_flags_frame(self_mute: bool, self_deaf: bool, nonce: &str) -> String {
    json!({
        "op": op::VOICE_STATE_UPDATE,
        "data": { "self_mute": self_mute, "self_deaf": self_deaf },
        "nonce": nonce,
    })
    .to_string()
}

/// Interval between connection quality emissions.
const QUALITY_INTERVAL: Duration = Duration::from_secs(1);

/// Internal session lifecycle events forwarded to the persistent client loop without changing
/// the legacy `CallEvent` enum.
#[derive(Debug, Clone)]
pub(crate) enum SessionEvent {
    Phase(CallPhase),
    ChannelChanged {
        from: Option<ChannelId>,
        to: Option<ChannelId>,
        by: ChangedBy,
    },
    Sources(Vec<RemoteVideo>),
    LocalSound(bool),
    Quality(Option<CallQuality>),
    /// Only while asked for (`CallCommand::SetDebugStats`).
    Debug(DebugNews),
}

pub(crate) type SessionEventSink = Arc<dyn Fn(SessionEvent) + Send + Sync>;

/// Internal account-level directory/ring mutations forwarded from the persistent client loop into
/// an active call while `VoiceSession` borrows `Link`.
#[derive(Debug, Clone)]
pub(crate) enum SessionOrder {
    RecordOutgoingRing {
        channel_id: Snowflake,
        recipients: Vec<Snowflake>,
    },
    ClearIncomingRing {
        channel_id: Snowflake,
    },
    RegisterChannel(Channel),
}

/// Completion messages from spawned in-session ring/decline REST tasks.
enum SessionRestResult {
    RingDone {
        channel_id: Snowflake,
        requested: Vec<Snowflake>,
        result: Result<Vec<Snowflake>, AuthError>,
    },
    DeclineDone {
        channel_id: Snowflake,
        result: Result<(), AuthError>,
    },
}

/// Aggregates 1 Hz call quality samples from microphone stats (RTT and outbound loss) and
/// receiving audio sink stats (packet-weighted inbound loss).
#[derive(Debug, Default)]
pub(crate) struct CallQualityTracker {
    rtt_ms: Option<f32>,
    loss_out: Option<f32>,
    loss_in: Option<f32>,
    prev_sink_packets: HashMap<SinkId, u64>,
    has_sample: bool,
}

impl CallQualityTracker {
    pub(crate) fn on_mic_stats(&mut self, stats: &MicStats) {
        if let Some(rtt) = stats.rtt_ms.filter(|v| v.is_finite() && *v >= 0.0) {
            self.rtt_ms = Some(rtt as f32);
            self.has_sample = true;
        }
        if let Some(loss) = stats.loss_fraction.filter(|v| v.is_finite() && *v >= 0.0) {
            self.loss_out = Some(loss.clamp(0.0, 1.0));
            self.has_sample = true;
        }
    }

    pub(crate) fn on_recv_stats(&mut self, stats: &RecvStats) {
        let mut next_packets = HashMap::with_capacity(stats.sinks.len());
        let mut delta_weighted_sum = 0.0f64;
        let mut total_delta = 0u64;
        let mut cum_weighted_sum = 0.0f64;
        let mut total_cum = 0u64;
        for sink in &stats.sinks {
            let prev = self.prev_sink_packets.get(&sink.sink).copied().unwrap_or(0);
            let delta = sink.packets.saturating_sub(prev);
            next_packets.insert(sink.sink, sink.packets);
            if let Some(loss) = sink.loss_fraction.filter(|v| v.is_finite() && *v >= 0.0) {
                let clamped = f64::from(loss.clamp(0.0, 1.0));
                if delta > 0 {
                    delta_weighted_sum += clamped * (delta as f64);
                    total_delta = total_delta.saturating_add(delta);
                }
                if sink.packets > 0 {
                    cum_weighted_sum += clamped * (sink.packets as f64);
                    total_cum = total_cum.saturating_add(sink.packets);
                }
            }
        }
        self.prev_sink_packets = next_packets;
        if total_delta > 0 {
            self.loss_in = Some((delta_weighted_sum / total_delta as f64) as f32);
            self.has_sample = true;
        } else if total_cum > 0 {
            self.loss_in = Some((cum_weighted_sum / total_cum as f64) as f32);
            self.has_sample = true;
        } else {
            self.loss_in = None;
        }
    }

    pub(crate) fn snapshot(&self) -> Option<CallQuality> {
        if !self.has_sample
            || (self.rtt_ms.is_none() && self.loss_in.is_none() && self.loss_out.is_none())
        {
            return None;
        }
        Some(CallQuality {
            rtt_ms: self.rtt_ms,
            loss_in: self.loss_in,
            loss_out: self.loss_out,
        })
    }

    pub(crate) fn clear(&mut self) {
        self.rtt_ms = None;
        self.loss_out = None;
        self.loss_in = None;
        self.prev_sink_packets.clear();
        self.has_sample = false;
    }
}

/// Marks every non-offline participant of a DM channel as outgoing ringing when starting a fresh
/// DM call (no other participant is already in the channel).
fn start_dm_outgoing_rings(
    directory: &mut Directory,
    me: &Snowflake,
    channel: &Channel,
) -> DirectoryChanges {
    if channel.channel_type != ChannelType::Dm {
        return DirectoryChanges::default();
    }
    let others_in_call = directory
        .snapshot()
        .voice_states
        .iter()
        .any(|(id, vs)| id != me && vs.channel_id.as_ref() == Some(&channel.id));
    if others_in_call {
        return DirectoryChanges::default();
    }
    let recipients: Vec<Snowflake> = channel
        .participant_ids
        .iter()
        .filter(|id| *id != me)
        .filter(|id| {
            directory
                .snapshot()
                .presences
                .get(*id)
                .copied()
                .is_some_and(|status| status != PresenceStatus::Offline)
        })
        .cloned()
        .collect();
    if recipients.is_empty() {
        return DirectoryChanges::default();
    }
    directory.start_outgoing_ring(channel.id.clone(), &recipients, unix_now_ms())
}

/// Human-readable message for a `CallEnd` returned through `join_with_credential`.
pub(crate) fn call_end_message(end: &CallEnd) -> String {
    match end {
        CallEnd::Left => "left the voice channel".into(),
        CallEnd::TakenOut => "the backend took us out of voice".into(),
        CallEnd::Kicked => "voice ended: kicked".into(),
        CallEnd::Banned => "voice ended: banned".into(),
        CallEnd::Replaced => "voice ended: replaced by a newer connection".into(),
        CallEnd::ChannelGone => "the voice channel was deleted or is no longer visible".into(),
        CallEnd::GaveUp => "could not reconnect to the voice node (gave up)".into(),
        CallEnd::JoinRefused { code, message } => {
            if code.is_empty() {
                message.clone()
            } else {
                format!("joining voice refused ({code}): {message}")
            }
        }
        CallEnd::NoVoiceServer => {
            "the backend sent no voice_endpoint: it has no reachable voice node".into()
        }
        CallEnd::UpdateRequired(msg) => format!("update required: {msg}"),
        CallEnd::Encryption(msg) => msg.clone(),
        CallEnd::SignedOut => "session expired".into(),
        CallEnd::Failed(msg) => msg.clone(),
    }
}

/// Maps a terminal voice socket close code to a structured `CallEnd`.
fn voice_close_call_end(code: Option<u16>, reason: String) -> CallEnd {
    match code.and_then(|c| CloseCode::from_code(Socket::Voice, c)) {
        Some(CloseCode::Kicked) => CallEnd::Kicked,
        Some(CloseCode::Banned) => CallEnd::Banned,
        Some(CloseCode::Replaced) => CallEnd::Replaced,
        Some(CloseCode::VoiceEnded) => CallEnd::TakenOut,
        Some(CloseCode::UpdateRequired) => CallEnd::UpdateRequired(reason),
        _ => CallEnd::Failed(reason),
    }
}

/// Maps a fatal event bus close code to a structured `CallEnd`.
fn event_close_call_end(code: CloseCode, reason: String) -> CallEnd {
    match code {
        CloseCode::Kicked => CallEnd::Kicked,
        CloseCode::Banned => CallEnd::Banned,
        CloseCode::Replaced => CallEnd::Replaced,
        CloseCode::UpdateRequired => CallEnd::UpdateRequired(reason),
        CloseCode::AuthFailed => CallEnd::SignedOut,
        _ => CallEnd::Failed(format!(
            "event socket ended ({} {}): {reason}",
            code.code(),
            code.name()
        )),
    }
}

/// Pending state after the backend reported `channel_id: null` for us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakenOutWait {
    /// Waiting up to `TAKEN_OUT_WAIT` for a more specific voice socket close code.
    WaitingClose(StdInstant),
    /// A voice recovery/outage is running; wait for recovery to finish before deciding.
    WaitingRecovery,
}

/// An in-flight channel switch requested via op 5, kept separate from `declared_channel` so
/// concurrent moderator moves do not lose track of our pending target.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSwitch {
    nonce: String,
    target: Snowflake,
}

/// How long the event socket may take from Identify to Ready.
const READY_WAIT: Duration = net::CONNECT_TIMEOUT;

/// How long the other side may take to answer a close frame.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// The exit status when a second Ctrl-C cuts the leave short, as a shell reports a process that
/// SIGINT ended.
const INTERRUPTED_AGAIN: i32 = 130;

/// How long the voice socket may bring nothing, the node's pings included, before the node is
/// taken for gone. The node pings every socket every 20 s and drops one that has sent it nothing
/// for 40 s; two of its pings missed is the same 40 s. The Electron client cannot see those pings
/// (a browser answers them out of sight), so this check is the native client's own.
const VOICE_SILENCE_LIMIT: Duration = Duration::from_secs(40);

/// When a voice socket last heard from at `heard` is taken for gone.
fn voice_silent_at(heard: Instant) -> Instant {
    heard + VOICE_SILENCE_LIMIT
}

/// Whether a voice socket last heard from at `heard` is gone by `now`.
fn voice_is_silent(heard: Instant, now: Instant) -> bool {
    now >= voice_silent_at(heard)
}

/// A number in 0..1 for the backoff's jitter, different in every process and every call. Not
/// for anything secret: the standard library's randomly keyed hasher over the clock.
fn jitter() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    hasher.write_u128(nanos);
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// Milliseconds from `from` to `to`.
fn ms_between(from: StdInstant, to: StdInstant) -> u64 {
    to.saturating_duration_since(from).as_millis() as u64
}

/// How a long await on the loop ended.
enum Awaited<T> {
    Done(T),
    /// Ctrl-C, `--for` or the host's `Leave`: the loop stops at its next turn.
    Stopped,
    /// The outage reached its give-up meanwhile.
    GaveUp,
}

/// Why the session stopped on our side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Interrupted,
    TimeUp,
    Left,
}

impl Stop {
    fn describe(self) -> &'static str {
        match self {
            Stop::Interrupted => "interrupted",
            Stop::TimeUp => "--for elapsed",
            Stop::Left => "told to leave",
        }
    }
}

/// What the event loop hands on.
enum Input {
    Bus(BusEvent),
    Voice(String),
    /// The voice socket closed, with the node's code and reason, or without (a dropped
    /// connection or a read error).
    VoiceClosed(Option<(u16, String)>),
    /// Nothing came on the voice socket for `VOICE_SILENCE_LIMIT`.
    VoiceSilent,
    Stop(Stop),
    /// The caller's own deadline passed.
    Deadline,
    /// An event of the receiving session, or a notice of a watched sink's decoder.
    Media(MediaInput),
    /// An event of the microphone's session.
    Mic(MicEvent),
    /// Something happened to a device stream.
    Device(AudioEvent),
    /// The microphone chain's `(sound, talking)` decisions changed.
    Speaking(bool, bool),
    /// A runtime command from a GUI host.
    Command(CallCommand),
    /// An internal directory/ring update from the persistent client loop.
    Order(SessionOrder),
    /// Completion of a spawned in-session REST request.
    Rest(SessionRestResult),
    /// News of our share, our camera or a look at the system.
    Sending(SendingInput),
}

/// Why the voice session can't go on as it is.
#[derive(Debug)]
enum Fault {
    /// The socket or the session is lost: `life::plan` says what comes next.
    Lost(Loss, String),
    /// The stay in the channel is over.
    Fatal(CallEnd),
}

/// The session broke on our side: a new one takes its place.
fn broken(reason: impl Into<String>) -> Fault {
    Fault::Lost(Loss::Broken, reason.into())
}

/// Terminal event-bus outcome recorded by `Link::intake_bus_event` so callers can distinguish
/// account-ending events (`SessionExpired`, `UpdateRequired`, `Kicked`, `Banned`, `Replaced`) from
/// call-only failures without parsing strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BusTerminal {
    SessionExpired(String),
    UpdateRequired(String),
    ClosedFatal { code: CloseCode, reason: String },
}

/// Callback invoked whenever the persistent event bus transitions between `Connected`,
/// `Reconnecting`, and `Offline`.
pub(crate) type LinkStateSink = Arc<dyn Fn(EventLink) + Send + Sync>;

/// Per-call cancellation handle returned by `Link::reset_call_controls`, distinguishing a normal
/// leave interrupt from a bounded `Shutdown` that must send op 5 first.
#[derive(Clone)]
pub(crate) struct CallCancel {
    interrupt: watch::Sender<bool>,
    shutdown_deadline: Arc<Mutex<Option<Instant>>>,
}

impl CallCancel {
    /// Interrupts an in-flight join or connect wait without marking a bounded process shutdown.
    pub(crate) fn cancel_call(&self) {
        let _ = self.interrupt.send(true);
    }

    /// Signals a bounded shutdown leave: sends op 5 out of voice first and caps all teardown waits
    /// at `deadline`.
    pub(crate) fn cancel_shutdown(&self, deadline: Instant) {
        *self
            .shutdown_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(deadline);
        let _ = self.interrupt.send(true);
    }
}

/// The persistent event bus (reconnecting and keeping the heartbeat), the account directory and
/// ring tracker that outlive calls, the voice socket once there is one, the receiving and
/// microphone sessions' events once they are open, and per-call + external interrupt handles.
pub(crate) struct Link {
    pub(crate) events: EventBus,
    pub(crate) proactive_refresh: Option<ProactiveRefreshGuard>,
    pub(crate) directory: Directory,
    /// The channel currently being joined or held, used to filter incoming rings for our channel.
    pub(crate) current_channel: Option<Snowflake>,
    pub(crate) on_directory: Option<DirectorySink>,
    pub(crate) on_rings: Option<RingsSink>,
    pub(crate) on_voice_transition: Option<VoiceTransitionSink>,
    pub(crate) on_link_state: Option<LinkStateSink>,
    pub(crate) bus_terminal: Option<BusTerminal>,
    pub(crate) ui_events: Option<CallEventSink>,
    pub(crate) voice: Option<Ws>,
    /// When the voice socket last brought anything, and how many of the node's pings.
    pub(crate) voice_heard: Heard,
    pub(crate) media: Option<UnboundedReceiver<MediaInput>>,
    pub(crate) mic: Option<UnboundedReceiver<MicEvent>>,
    pub(crate) device: Option<UnboundedReceiver<AudioEvent>>,
    /// A wake-up for each change of the microphone chain's `(sound, talking)` decisions.
    pub(crate) speaking: Option<UnboundedReceiver<(bool, bool)>>,
    /// Latest `(sound, talking)` received before `VoiceSession::run` began (for example while
    /// waiting for the voice ticket), so an already-speaking microphone is not lost.
    last_speaking: (bool, bool),
    /// Runtime commands from a GUI host.
    pub(crate) commands: Commands,
    /// Internal directory/ring mutations from the persistent client loop while a call is running.
    pub(crate) orders: Option<UnboundedReceiver<SessionOrder>>,
    /// Per-call interrupt watch (`Leave` / `Shutdown` during join/connect waits).
    pub(crate) interrupt: watch::Receiver<bool>,
    /// Sender for cancelling an in-flight join or connect wait on the current call.
    call_interrupt_tx: watch::Sender<bool>,
    /// Optional deadline bounding teardown during `Shutdown`.
    shutdown_deadline: Arc<Mutex<Option<Instant>>>,
    /// Nonce of an op 5 leave already transmitted early during shutdown, awaiting confirmation.
    pending_leave_nonce: Option<String>,
    /// Optional process-wide interrupt watch (Ctrl-C in CLI).
    external_interrupt: Option<watch::Receiver<bool>>,
    pub(crate) stop_at: Option<Instant>,
    pub(crate) nonces: u64,
    /// We sent an op 5 into the channel, so we owe an op 5 out of it.
    pub(crate) declared: bool,
}

/// The host's commands. Whatever the call waits for reads them, so that a `Leave` is heard at
/// once; the others are kept, in order, until the session is there to act on them.
#[derive(Default)]
pub(crate) struct Commands {
    received: Option<UnboundedReceiver<CallCommand>>,
    kept: VecDeque<CallCommand>,
    /// `Leave` came: the stay stops as an interrupt stops it.
    leave: bool,
}

impl Commands {
    pub(crate) fn new(received: Option<UnboundedReceiver<CallCommand>>) -> Self {
        Self {
            received,
            ..Self::default()
        }
    }

    fn keep(&mut self, command: CallCommand) {
        match command {
            CallCommand::Leave => self.leave = true,
            command => self.kept.push_back(command),
        }
    }

    /// Drains any commands already buffered in the receiver without blocking.
    fn drain_ready(&mut self) {
        loop {
            let received = self.received.as_mut().map(UnboundedReceiver::try_recv);
            match received {
                Some(Ok(command)) => self.keep(command),
                Some(Err(tokio::sync::mpsc::error::TryRecvError::Empty)) | None => break,
                Some(Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)) => {
                    self.received = None;
                    break;
                }
            }
        }
    }

    /// Applies queued `SetMuted` / `SetDeafened` commands onto `muted` / `deafened` before an
    /// initial op 5 is constructed, keeping all other queued commands in order for the call's
    /// first turn.
    fn take_initial_mute_deafen(&mut self, muted: &mut bool, deafened: &mut bool) {
        self.drain_ready();
        let mut rest = VecDeque::with_capacity(self.kept.len());
        while let Some(command) = self.kept.pop_front() {
            match command {
                CallCommand::SetMuted(m) => *muted = m,
                CallCommand::SetDeafened(d) => *deafened = d,
                other => rest.push_back(other),
            }
        }
        self.kept = rest;
    }

    /// Keeps what comes, until a `Leave` does.
    async fn leave_asked(&mut self) {
        while !self.leave {
            match receive_media(&mut self.received).await {
                Some(command) => self.keep(command),
                None => self.received = None,
            }
        }
    }

    /// The oldest kept. None once `Leave` came, which goes before all of them.
    fn next_kept(&mut self) -> Option<CallCommand> {
        if self.leave {
            return None;
        }
        self.kept.pop_front()
    }
}

/// Per-call setup lifted out of CLI `args::Join` so an existing `Link` can enter and leave
/// multiple calls without recreating the event session or parsing CLI arguments.
pub struct CallSetup {
    pub host: String,
    pub muted: bool,
    pub deafened: bool,
    pub watched_streams: BTreeSet<StreamKey>,
    pub watched_tiles: BTreeSet<TileKey>,
    pub tile_view_roles: HashMap<TileKey, ViewRole>,
    pub view_roles_explicit: bool,
    pub settings_path: Option<PathBuf>,
    pub settings_store: Option<SettingsStore>,
    pub settings: NativeSettings,
    pub master_volume: f32,
    pub peer_overrides: HashMap<u64, (f32, bool)>,
    pub stream_overrides: HashMap<u64, (f32, bool)>,
    pub mic_device: Option<String>,
    pub speaker_device: Option<String>,
    pub mic_settings: MicSettings,
    pub echo_reference: EchoReference,
    pub input_mode: InputMode,
    pub tone: Option<Tone>,
    pub dump_opus: Option<PathBuf>,
    pub voice_via: Option<String>,
    pub media_via: Option<SocketAddr>,
    pub watch: WatchVideo,
    pub video_output: Option<SharedVideoOutputBuilder>,
    pub video_device: Option<VideoDevice>,
    /// Pre-probed decode capabilities; when `decodes_probed` is `false` and video is watched,
    /// `enter_call` probes once.
    pub decodes: Option<DecodeProbe>,
    /// Whether `decodes` already holds the result of a completed probe (including `None`).
    pub decodes_probed: bool,
    /// Decoded cue clips shared with the persistent client loop for in-call `PlayCue`.
    pub cue_clips: Option<CueClips>,
    /// The program sources' speaker tap handed in from `IdleAudio` and returned on teardown.
    pub program: Option<pylon_voice_audio::ProgramTap>,
    /// Return slot populated when the call's `VoiceAudio` stops or drops.
    pub(crate) program_home: Option<ProgramHome>,
    pub events: Option<CallEventSink>,
    pub(crate) session_events: Option<SessionEventSink>,
    /// Whether test patterns and the drawn camera are accepted by share/camera setup.
    pub test_sources: bool,
    pub stay: Option<Duration>,
    pub(crate) sides: Sides,
    pub(crate) machine: Machine,
}

impl CallSetup {
    /// Builds a `CallSetup` from persisted settings and explicit caller flags without `args::Join`.
    pub fn from_settings(
        host: String,
        settings: NativeSettings,
        settings_path: Option<PathBuf>,
        muted: bool,
        deafened: bool,
    ) -> Self {
        let peer_overrides: HashMap<u64, (f32, bool)> = settings
            .per_server
            .get(&host)
            .map(|srv| {
                srv.peers
                    .iter()
                    .filter_map(|(k, v)| k.parse::<u64>().ok().map(|id| (id, (v.gain, v.muted))))
                    .collect()
            })
            .unwrap_or_default();
        let stream_overrides: HashMap<u64, (f32, bool)> = settings
            .per_server
            .get(&host)
            .map(|srv| {
                srv.streams
                    .iter()
                    .filter_map(|(k, v)| k.parse::<u64>().ok().map(|id| (id, (v.gain, v.muted))))
                    .collect()
            })
            .unwrap_or_default();
        let mic_settings = settings.audio.to_capture_settings();
        let echo_reference = capture_echo_reference(settings.audio.echo_reference);
        let input_mode = capture_input_mode(settings.audio.input_mode);
        let mic_device = Some(settings.audio.input_device.clone());
        let speaker_device = Some(settings.audio.output_device.clone());
        let master_volume = settings.audio.master_volume;
        Self {
            host,
            muted,
            deafened,
            watched_streams: BTreeSet::new(),
            watched_tiles: BTreeSet::new(),
            tile_view_roles: HashMap::new(),
            view_roles_explicit: false,
            settings_path,
            settings_store: None,
            settings,
            master_volume,
            peer_overrides,
            stream_overrides,
            mic_device,
            speaker_device,
            mic_settings,
            echo_reference,
            input_mode,
            tone: None,
            dump_opus: None,
            voice_via: None,
            media_via: None,
            watch: WatchVideo::default(),
            video_output: None,
            video_device: None,
            decodes: None,
            decodes_probed: false,
            cue_clips: None,
            program: None,
            program_home: None,
            events: None,
            session_events: None,
            test_sources: false,
            stay: None,
            sides: Sides::new(),
            machine: Machine::default(),
        }
    }

    fn from_join(args: &Join, host: Host, sides: Sides) -> Self {
        let Host {
            video_output,
            video_device,
            events,
            settings_path,
            start_muted,
            start_deafened,
            machine,
        } = host;
        let on_write_error = events.clone().map(|sink| {
            Arc::new(move |err: String| sink(CallEvent::Notice(Notice::SettingsNotSaved(err))))
                as crate::settings_store::WriteErrorSink
        });
        let (store, startup_notice) = SettingsStore::open(settings_path.clone(), on_write_error);
        if let (Some(notice), Some(sink)) = (startup_notice, &events) {
            sink(CallEvent::Notice(notice));
        }
        let persisted = store.snapshot();
        let master_volume = args.volume.unwrap_or(persisted.audio.master_volume);
        let mut peer_overrides: HashMap<u64, (f32, bool)> = persisted
            .per_server
            .get(&args.host)
            .map(|srv| {
                srv.peers
                    .iter()
                    .filter_map(|(k, v)| k.parse::<u64>().ok().map(|id| (id, (v.gain, v.muted))))
                    .collect()
            })
            .unwrap_or_default();
        for &(id, gain) in &args.gains {
            peer_overrides.insert(id, (gain, false));
        }
        let stream_overrides: HashMap<u64, (f32, bool)> = persisted
            .per_server
            .get(&args.host)
            .map(|srv| {
                srv.streams
                    .iter()
                    .filter_map(|(k, v)| k.parse::<u64>().ok().map(|id| (id, (v.gain, v.muted))))
                    .collect()
            })
            .unwrap_or_default();
        let mic_settings = if settings_path.is_some() {
            persisted.audio.to_capture_settings()
        } else {
            args.processing
        };
        let echo_reference = if settings_path.is_some() {
            capture_echo_reference(persisted.audio.echo_reference)
        } else {
            args.echo_reference
        };
        let input_mode = capture_input_mode(persisted.audio.input_mode);
        let mic_device = args.mic.clone().or_else(|| {
            settings_path
                .as_ref()
                .map(|_| persisted.audio.input_device.clone())
        });
        let speaker_device = args.speaker.clone().or_else(|| {
            settings_path
                .as_ref()
                .map(|_| persisted.audio.output_device.clone())
        });
        Self {
            host: args.host.clone(),
            muted: start_muted,
            deafened: start_deafened,
            watched_streams: BTreeSet::new(),
            watched_tiles: BTreeSet::new(),
            tile_view_roles: HashMap::new(),
            view_roles_explicit: false,
            settings_path,
            settings_store: Some(store),
            settings: persisted,
            master_volume,
            peer_overrides,
            stream_overrides,
            mic_device,
            speaker_device,
            mic_settings,
            echo_reference,
            input_mode,
            tone: args.tone,
            dump_opus: args.dump_opus.clone(),
            voice_via: args.voice_via.clone(),
            media_via: args.media_via,
            watch: args.watch.clone(),
            video_output,
            video_device,
            decodes: None,
            decodes_probed: false,
            cue_clips: None,
            program: None,
            program_home: None,
            events,
            session_events: None,
            test_sources: args.sends.test_sources,
            stay: args.stay,
            sides,
            machine,
        }
    }
}

pub async fn join_with_credential(
    args: Join,
    credential: AuthCredential,
    hooks: CallHooks,
) -> Result<(), String> {
    join_with_credential_and_interrupt(args, credential, hooks, None).await
}

/// Joins a voice channel using `credential`, optionally observing an external Ctrl-C interrupt
/// channel (installed only by `cli_main`, never by library callers).
pub(crate) async fn join_with_credential_and_interrupt(
    args: Join,
    credential: AuthCredential,
    hooks: CallHooks,
    mut external_interrupt: Option<watch::Receiver<bool>>,
) -> Result<(), String> {
    let CallHooks {
        video_output,
        video_device,
        commands,
        start_muted,
        start_deafened,
        events,
        on_refresh_token,
        settings_path,
        quiet_stdout,
    } = hooks;
    let host = Host {
        video_output: video_output.map(|b| std::sync::Arc::new(std::sync::Mutex::new(b))),
        video_device,
        events,
        settings_path,
        start_muted,
        start_deafened,
        machine: Machine::default(),
    };
    let _quiet = QuietGuard::set(quiet_stdout);
    // Before the login: what the GPU encodes is asked meanwhile, and is known before a share starts.
    let sides = Sides::new();
    let mut commands = Commands::new(commands);
    let tls = net::tls_config();

    let auth_fut = async {
        match credential {
            AuthCredential::Password(password) => {
                AccountSession::login(&tls, &args.host, &args.user, &password, CLIENT_NAME).await
            }
            AuthCredential::RefreshToken(token) => {
                AccountSession::from_refresh_token(&tls, &args.host, token).await
            }
        }
    };
    let account = tokio::select! {
        biased;
        () = commands.leave_asked() => None,
        () = interrupted_opt(&mut external_interrupt) => None,
        account = auth_fut => Some(account),
    };
    let Some(account) = account else {
        info!("stopped while authenticating");
        return Ok(());
    };
    let account = account.map_err(|err| format!("login refused: {err}"))?;
    if let Some(sink) = on_refresh_token {
        account.set_refresh_token_sink(sink);
    }
    let me = account
        .client()
        .ok_or_else(|| "authentication answer carried no client record".to_string())?
        .id;
    info!(client = %me, user = %args.user, "authenticated");

    let proactive_refresh = Some(account.start_proactive_refresh());
    let bus = EventBus::start(
        tls.clone(),
        account.clone(),
        BusConfig::for_host(&args.host),
    );
    let mut link = Link::new(bus, proactive_refresh, Directory::new(&args.host), commands);
    if let Some(interrupt) = external_interrupt {
        link.set_external_interrupt(interrupt);
    }
    if let Some(sink) = host.events.clone() {
        link.set_ui_events(Some(sink));
    }
    Box::pin(stay_with(link, &tls, account, &args, &me, host, sides)).await
}

/// What the host gives a stay, and is told of it.
struct Host {
    video_output: Option<SharedVideoOutputBuilder>,
    video_device: Option<VideoDevice>,
    events: Option<CallEventSink>,
    settings_path: Option<PathBuf>,
    start_muted: bool,
    start_deafened: bool,
    machine: Machine,
}

/// What a join asks of the machine it runs on.
pub(crate) struct Machine {
    audio: AudioBackend,
    /// Asks the GPU an adapter names what it decodes.
    ask_gpu: AskGpu,
    #[cfg(test)]
    feeds: Option<crate::media::tests::Feeds>,
    /// The devices cannot be opened: no made-up one fails before its thread runs.
    #[cfg(test)]
    devices_fail: bool,
}

type AskGpu = Box<dyn FnOnce(&DecodeAdapter) -> GpuAnswer + Send>;

impl Machine {
    pub(crate) fn for_backend(audio: AudioBackend) -> Self {
        Self {
            audio,
            ..Self::default()
        }
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            audio: AudioBackend::Os,
            ask_gpu: Box::new(ask_gpu),
            #[cfg(test)]
            feeds: None,
            #[cfg(test)]
            devices_fail: false,
        }
    }
}

/// Probes video decode capabilities for `adapter` synchronously; meant to be invoked inside
/// `tokio::task::spawn_blocking` by the persistent client loop and cached per video layer.
pub(crate) fn probe_gpu_for_client(adapter: &DecodeAdapter) -> Option<DecodeProbe> {
    ask_gpu(adapter).probe
}

/// Media sides for `client.rs` (CPU-only when using test audio in tests so GPU drivers are not
/// probed during automated tests).
pub(crate) fn sides_for_client(use_cpu_only: bool) -> Sides {
    #[cfg(test)]
    if use_cpu_only {
        return Sides::on_the_cpu();
    }
    let _ = use_cpu_only;
    Sides::new()
}

/// What a GPU said it decodes: nothing when it did not answer in time.
struct GpuAnswer {
    probe: Option<DecodeProbe>,
    /// Why no surface can be made on it, if none can.
    error: Option<String>,
}

/// `stay_with` media sides that ask no GPU, for a stay that sends no video.
#[cfg(test)]
async fn stay(
    link: Link,
    tls: &rustls::ClientConfig,
    account: AccountSession,
    args: &Join,
    me: &Snowflake,
    host: Host,
) -> Result<(), String> {
    stay_with(link, tls, account, args, me, host, Sides::on_the_cpu()).await
}

/// One stay on an event bus that is starting: every way out leaves through `leave`, then closes
/// the event bus and stops proactive refresh.
async fn stay_with(
    mut link: Link,
    tls: &rustls::ClientConfig,
    account: AccountSession,
    args: &Join,
    me: &Snowflake,
    host: Host,
    sides: Sides,
) -> Result<(), String> {
    let mut channel = None;
    let outcome = Box::pin(session(
        &mut link,
        tls,
        account,
        args,
        me,
        &mut channel,
        host,
        sides,
    ))
    .await;
    link.events.close(CLOSE_WAIT).await;
    drop(link.proactive_refresh.take());
    if let Some(channel) = channel {
        emit(json!({
            "event": "left",
            "channel_id": channel.id,
            "ok": outcome.is_ok(),
            "error": outcome.as_ref().err(),
        }));
    }
    outcome
}

/// Waits for the event bus's initial `Ready`, finds the callable channel (`voice` or `dm`, into
/// `found`), and runs one call on `link`.
#[allow(clippy::too_many_arguments)]
async fn session(
    link: &mut Link,
    tls: &rustls::ClientConfig,
    account: AccountSession,
    args: &Join,
    me: &Snowflake,
    found: &mut Option<Channel>,
    host: Host,
    sides: Sides,
) -> Result<(), String> {
    let _ready = match link.ready().await? {
        Ok(ready) => ready,
        Err(stop) => {
            info!("{} before the event socket was ready", stop.describe());
            return Ok(());
        }
    };
    let channel = link
        .directory
        .find_callable_channel(&args.channel)
        .ok_or_else(|| format!("no callable channel {:?} on {}", args.channel, args.host))?;
    info!(
        channel = %channel.id,
        name = %channel.name,
        kind = ?channel.channel_type,
        "joining channel"
    );
    let channel = found.insert(channel);
    let setup = CallSetup::from_join(args, host, sides);
    Box::pin(run_call(link, tls, account, me, channel, setup))
        .await
        .map_err(|end| call_end_message(&end))
}

/// Runs a single voice/video call on an existing `Link` without tearing down the event bus or
/// account directory on exit, so callers can enter and leave multiple calls in one session.
pub(crate) async fn run_call(
    link: &mut Link,
    tls: &rustls::ClientConfig,
    account: AccountSession,
    me: &Snowflake,
    channel: &Channel,
    setup: CallSetup,
) -> Result<(), CallEnd> {
    let stay = setup.stay;
    let entered = Box::pin(enter_call(link, tls, account, me, channel, setup)).await;
    let outcome = match entered {
        Ok(Some((mut voice, ticket))) => Box::pin(voice.hold(link, ticket, stay)).await,
        Ok(None) => Ok(()),
        Err(end) => Err(end),
    };
    link.leave(me).await;
    outcome
}

/// `enter_call` with media sides that ask no GPU, for tests that send no video.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn enter(
    link: &mut Link,
    tls: &rustls::ClientConfig,
    account: AccountSession,
    _ready: &Ready,
    me: &Snowflake,
    channel: &Channel,
    args: &Join,
    host: Host,
) -> Result<Option<(VoiceSession, VoiceTicket)>, String> {
    let setup = CallSetup::from_join(args, host, Sides::on_the_cpu());
    enter_call(link, tls, account, me, channel, setup)
        .await
        .map(|entered| entered.map(|(voice, ticket)| (*voice, ticket)))
        .map_err(|end| call_end_message(&end))
}

/// Declares us into `channel` using `setup` on an existing `Link` and its `Directory`: returns
/// the `VoiceSession` to open and its ticket, or `None` when stopped before the ticket arrives.
pub(crate) async fn enter_call(
    link: &mut Link,
    tls: &rustls::ClientConfig,
    account: AccountSession,
    me: &Snowflake,
    channel: &Channel,
    setup: CallSetup,
) -> Result<Option<(Box<VoiceSession>, VoiceTicket)>, CallEnd> {
    let CallSetup {
        host,
        mut muted,
        mut deafened,
        watched_streams,
        watched_tiles,
        tile_view_roles,
        view_roles_explicit,
        settings_path,
        settings_store,
        settings: persisted,
        master_volume,
        peer_overrides,
        stream_overrides,
        mic_device,
        speaker_device,
        mic_settings,
        echo_reference,
        input_mode,
        tone,
        dump_opus: dump,
        voice_via,
        media_via,
        watch: requested_watch,
        video_output,
        video_device,
        decodes: pre_decodes,
        decodes_probed,
        cue_clips,
        mut program,
        program_home,
        events: ui_events,
        session_events,
        test_sources,
        stay: _,
        sides,
        machine,
    } = setup;

    let settings_store = match settings_store {
        Some(store) => store,
        None => {
            let on_write_error = ui_events.clone().map(|sink| {
                Arc::new(move |err: String| sink(CallEvent::Notice(Notice::SettingsNotSaved(err))))
                    as crate::settings_store::WriteErrorSink
            });
            let (store, notice) = SettingsStore::open(settings_path.clone(), on_write_error);
            if let (Some(notice), Some(sink)) = (notice, &ui_events) {
                sink(CallEvent::Notice(notice));
            }
            if settings_path.is_none() {
                SettingsStore::in_memory(persisted.clone())
            } else {
                store
            }
        }
    };

    let had_ui_events = link.ui_events.is_some();
    if ui_events.is_some() {
        link.ui_events = ui_events.clone();
    }
    link.current_channel = Some(channel.id.clone());
    // Clear any incoming ring we are answering by joining this channel.
    let joined_ring_changes = link.directory.on_joined_channel(&channel.id);
    link.emit_directory_changes(joined_ring_changes);
    // If UI events were attached after Ready (e.g. direct tests), surface already-active rings.
    if !had_ui_events && let Some(sink) = &ui_events {
        for ring in link.directory.rings().incoming() {
            if ring.channel_id != channel.id {
                sink(CallEvent::RingEvent(RingNotification::Incoming(ring)));
            }
        }
    }

    // Apply any SetMuted / SetDeafened commands queued during Ready before opening devices or
    // building the initial op 5.
    link.commands
        .take_initial_mute_deafen(&mut muted, &mut deafened);
    if link.commands.leave || *link.interrupt.borrow() {
        if let (Some(home), Some(tap)) = (&program_home, program.take()) {
            *home.lock().unwrap_or_else(|e| e.into_inner()) = Some(tap);
        }
        info!("stopped before opening audio devices");
        return Ok(None);
    }

    let initial_gains: HashMap<u64, f32> = peer_overrides
        .iter()
        .map(|(&id, &(gain, _))| (id, gain))
        .collect();
    let self_vs = link.directory.voice_state(me).cloned();
    let already = self_vs.as_ref().and_then(|state| state.channel_id.clone());
    let server_mute = self_vs.as_ref().is_some_and(|state| state.server_mute);
    let server_deaf = self_vs.as_ref().is_some_and(|state| state.server_deaf);
    // Told to the microphone as it is made: a command could only follow its first blocks.
    let mic_muted = silences_microphone(muted, deafened, server_mute, server_deaf);
    let mic_setup = mic_device.as_deref().map(|device| MicSetup {
        device,
        settings: mic_settings,
        reference: echo_reference,
    });
    // Waits for no device: each is opened on a thread of its own.
    let opened = audio::open_on(
        machine.audio,
        mic_setup,
        mic_muted,
        speaker_device.as_deref(),
        master_volume,
        initial_gains,
    );
    #[cfg(test)]
    let opened = opened.and_then(|opened| match machine.devices_fail {
        true => Err("no thread for the devices".to_owned()),
        false => Ok(opened),
    });
    let opened = match opened {
        Ok(opened) => opened,
        Err(err) => {
            if let (Some(home), Some(tap)) = (&program_home, program.take()) {
                *home.lock().unwrap_or_else(|e| e.into_inner()) = Some(tap);
            }
            return Err(CallEnd::Failed(err));
        }
    };
    if let Some(tap) = program.take() {
        opened.audio.set_program(tap);
    }
    let (mut audio, feeder) = (Devices::new(opened.audio, program_home), opened.feeder);
    audio.set_input_mode(input_mode);
    link.device = Some(opened.notes);
    let decodes = if decodes_probed {
        pre_decodes
    } else if let Some(cached) = pre_decodes {
        Some(cached)
    } else if !requested_watch.receives() {
        None
    } else {
        let probing = probe(&requested_watch, video_device.as_ref(), machine.ask_gpu);
        let Awaited::Done(decodes) = link.until_stopped(probing, None).await else {
            info!("stopped before it was known what is decoded here");
            audio.stop_off_task(link.shutdown_deadline()).await;
            link.device = None;
            return Ok(None);
        };
        decodes
    };
    let watch = video_caps::watched(requested_watch.clone(), decodes.as_ref());
    if !watch.receives() && requested_watch.receives() {
        warn!("nothing is decoded here and nothing is captured: no video is received");
        emit(json!({
            "event": "video_not_decoded",
            "error": "nothing is decoded here: no video is received",
        }));
    }
    link.last_speaking = (false, false);
    let captured = opened.mic.map(|(source, speaking, changes)| {
        link.speaking = Some(changes);
        (source, speaking)
    });

    // Apply any SetMuted / SetDeafened commands that arrived while probing.
    link.commands
        .take_initial_mute_deafen(&mut muted, &mut deafened);
    if link.commands.leave || *link.interrupt.borrow() {
        info!("stopped before sending op 5");
        audio.stop_off_task(link.shutdown_deadline()).await;
        link.device = None;
        link.speaking = None;
        return Ok(None);
    }
    let has_mic_or_tone = tone.is_some() || captured.is_some();
    let self_mute = muted || !has_mic_or_tone;
    audio.set_muted(silences_microphone(
        self_mute,
        deafened,
        server_mute,
        server_deaf,
    ));

    // Starting an empty DM call marks every non-offline participant as outgoing ringing.
    let dm_ring_changes = start_dm_outgoing_rings(&mut link.directory, me, channel);
    link.emit_directory_changes(dm_ring_changes);

    // The join from no channel mints the first ticket. A join while the backend already has us
    // in voice (another device, an earlier run) mints none, so that one asks with op 14 too.
    // Without a tone or a captured microphone there is no microphone: in muted, so nobody waits
    // on a voice that cannot come. With one, as the host starts, so that the node lets the
    // microphone through only when it may be heard.
    let join_nonce = link.nonce();
    if let Err(err) = link
        .send_events(events::join_voice(
            &channel.id,
            self_mute,
            deafened,
            &join_nonce,
        ))
        .await
    {
        audio.stop_off_task(link.shutdown_deadline()).await;
        link.device = None;
        link.speaking = None;
        return Err(CallEnd::Failed(err));
    }
    link.declared = true;
    let ticket_nonce = match &already {
        Some(current) => {
            info!(%current, "already in voice: asking for a ticket with op 14");
            let nonce = link.nonce();
            if let Err(err) = link.send_events(events::request_voice_ticket(&nonce)).await {
                audio.stop_off_task(link.shutdown_deadline()).await;
                link.device = None;
                link.speaking = None;
                return Err(CallEnd::Failed(err));
            }
            Some(nonce)
        }
        None => None,
    };

    let (ticket, final_muted, final_deafened) = match link
        .wait_ticket_for_join(
            &channel.id,
            me,
            muted,
            deafened,
            has_mic_or_tone,
            join_nonce,
            ticket_nonce,
        )
        .await
    {
        Ok(Ok(res)) => res,
        Ok(Err(stop)) => {
            info!("{} before the voice ticket came", stop.describe());
            audio.stop_off_task(link.shutdown_deadline()).await;
            link.device = None;
            link.speaking = None;
            return Ok(None);
        }
        Err(end) => {
            audio.stop_off_task(link.shutdown_deadline()).await;
            link.device = None;
            link.speaking = None;
            return Err(end);
        }
    };
    let self_mute = final_muted || !has_mic_or_tone;
    let self_deaf = final_deafened;
    let latest_vs = link.directory.voice_state(me);
    let server_mute = latest_vs.is_some_and(|state| state.server_mute);
    let server_deaf = latest_vs.is_some_and(|state| state.server_deaf);
    audio.set_muted(silences_microphone(
        self_mute,
        self_deaf,
        server_mute,
        server_deaf,
    ));
    let names = link.directory.member_names();

    let Some(client_id) = me.as_u64() else {
        audio.stop_off_task(link.shutdown_deadline()).await;
        link.device = None;
        link.speaking = None;
        return Err(CallEnd::Failed(format!("our client id {me} is no u64")));
    };
    // The captured source is shared: each session's microphone runs it in turn, the device
    // staying open between them.
    let microphone = match (tone, captured) {
        (Some(tone), _) => Some(MicInput::Tone(tone)),
        (None, Some((source, speaking))) => Some(MicInput::Captured {
            source: SharedSource::new(source),
            speaking,
        }),
        (None, None) => None,
    };
    let ring_tick_at = link
        .directory
        .has_active_rings()
        .then(|| StdInstant::now() + Duration::from_millis(RING_TICK_INTERVAL_MS));
    if let Some(sink) = &ui_events {
        sink(CallEvent::Joined {
            channel_id: channel.id.as_str().to_string(),
            channel_name: channel.name.clone(),
            me: me.as_str().to_string(),
        });
        sink(CallEvent::AudioState {
            muted: self_mute,
            deafened: self_deaf,
            server_muted: server_mute,
            server_deafened: server_deaf,
        });
    }
    let mut attenuation = AttenuationController::new(persisted.audio.attenuation);
    let now_std = StdInstant::now();
    for (&sender, &(gain, muted)) in &peer_overrides {
        let _ = attenuation.set_peer_audio(sender, gain, muted, now_std);
    }
    let _ = attenuation.set_deafened(self_deaf || server_deaf, now_std);
    let sending = Sending::new(Setup {
        sides,
        video: persisted.video.clone(),
        test_sources,
        ui: ui_events.clone(),
        client: client_id,
        media_via,
    });
    let sources_sink: Option<SourcesSink> = session_events.clone().map(|sink| {
        Arc::new(move |sources: Vec<RemoteVideo>| sink(SessionEvent::Sources(sources)))
            as SourcesSink
    });
    let (rest_tx, rest_rx) = unbounded_channel();
    let mut voice = Box::new(VoiceSession {
        host,
        settings_store,
        settings: persisted,
        attenuation,
        account: Some(account),
        rest_tx,
        rest_rx,
        ring_tick_at,
        quality: CallQualityTracker::default(),
        quality_tick_at: None,
        cue_clips,
        transports: TransportBudget::new(),
        matcher: RequestMatcher::default(),
        life: Resumable::new(),
        recovery: Recovery::new(),
        state: VoiceChannelState::new(),
        names: names.clone(),
        me: me.clone(),
        channel: channel.id.clone(),
        declared_channel: Some(channel.id.clone()),
        pending_switch: None,
        taken_out: None,
        identify: None,
        capabilities: None,
        ready_at: None,
        became_ready: None,
        call: Call::new(client_id),
        media: Media::new(me.clone(), dump.clone(), feeder)
            .with_media_via(media_via)
            .with_watch(watch.clone())
            .with_device(video_device.clone())
            .with_watch_state(
                watched_streams.clone(),
                false,
                HashMap::new(),
                view_roles_explicit,
            )
            .with_tile_watch_state(watched_tiles.clone(), tile_view_roles.clone())
            .with_sources_sink(sources_sink)
            .with_decoding(decodes.clone())
            .with_audio_overrides(
                master_volume,
                peer_overrides.clone(),
                stream_overrides.clone(),
            )
            .with_hooks(
                video_output.clone(),
                ui_events.clone(),
                names,
                self_deaf || server_deaf,
            ),
        mic: None,
        sending,
        microphone,
        mic_profile: mic_settings.profile,
        audio,
        echo_reference,
        input_mode,
        ptt_active: false,
        monitoring: false,
        local_sound: false,
        local_talking: false,
        master_volume,
        peer_overrides,
        stream_overrides,
        dump,
        tls: tls.clone(),
        via: voice_via,
        media_via,
        watch,
        video_device,
        decodes,
        regrouping: None,
        watch_nonces: HashMap::new(),
        watched_streams,
        watched_tiles,
        view_roles: HashMap::new(),
        tile_view_roles,
        view_roles_explicit,
        video_output,
        ui_events,
        session_events,
        last_phase: None,
        muted: self_mute,
        deafened: self_deaf,
        server_mute,
        server_deaf,
        url: None,
        live: false,
        next: None,
        handshake: None,
        ticket_wait: None,
        outage: None,
        replayed: 0,
        sessions: 0,
        timers: Timers::default(),
        acted: Vec::new(),
    });
    voice.emit_stream_directory(&link.directory);
    voice.mic = voice.new_mic();
    if link.last_speaking != (false, false) {
        let (sound, talking) = link.last_speaking;
        voice.on_local_speaking(sound && !voice.microphone_silenced(), talking);
    }

    #[cfg(test)]
    voice.media.feed_from(machine.feeds);
    Ok(Some((voice, ticket)))
}

/// Whether the microphone may not be heard: muted, or deafened, which silences it too, by us or by
/// a moderator. The node forwards it on the same terms.
fn silences_microphone(muted: bool, deafened: bool, server_mute: bool, server_deaf: bool) -> bool {
    muted || deafened || server_mute || server_deaf
}

/// Where a call leaves the tap of the sounds that are not a call's as it lets go of its devices.
type ProgramHome = Arc<std::sync::Mutex<Option<pylon_voice_audio::ProgramTap>>>;

/// The devices of a call. Stopped on a worker thread so closing OS audio streams never stalls the
/// async runtime or delays heartbeats.
struct Devices(Option<OpenDevices>);

/// Stops the devices as it is dropped, which waits for the OS, and leaves the tap they played in
/// `program_home`: wherever this ends up, the tap is not lost with it.
struct OpenDevices {
    audio: VoiceAudio,
    program_home: Option<ProgramHome>,
}

impl Drop for OpenDevices {
    fn drop(&mut self) {
        self.audio.stop();
        if let (Some(home), Some(tap)) = (&self.program_home, self.audio.take_program()) {
            *home.lock().unwrap_or_else(|e| e.into_inner()) = Some(tap);
        }
    }
}

impl Devices {
    fn new(audio: VoiceAudio, program_home: Option<ProgramHome>) -> Self {
        Self(Some(OpenDevices {
            audio,
            program_home,
        }))
    }

    async fn stop_off_task(&mut self, deadline: Option<Instant>) {
        let Some(open) = self.0.take() else {
            return;
        };
        let work = off_task("pylon-voice audio stop", move || drop(open));
        match deadline {
            Some(until) => {
                if timeout_at(until, work).await.is_err() {
                    warn!("audio device stop exceeded shutdown budget; continuing");
                }
            }
            None => {
                let _ = work.await;
            }
        }
    }
}

impl std::ops::Deref for Devices {
    type Target = VoiceAudio;

    fn deref(&self) -> &VoiceAudio {
        &self
            .0
            .as_ref()
            .expect("the devices are there until stopped")
            .audio
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        if let Some(open) = self.0.take() {
            let closing = std::thread::Builder::new().name("pylon-voice audio close".into());
            // Without a thread the closure is dropped here, and the devices are stopped here.
            let _ = closing.spawn(move || drop(open));
        }
    }
}

/// `work`'s result, worked out on a thread of its own: what may wait for a driver or a device
/// does so without holding the call's task, which goes on telling that it is alive.
async fn off_task<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (done, answer) = oneshot::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || done.send(work()).is_ok())
        .map_err(|error| format!("no thread for {name}: {error}"))?;
    answer
        .await
        .map_err(|_| format!("{name} ended without an answer"))
}

/// What is decoded here for an output on `device`, asked once before joining and said as a line:
/// what the GPU says, waited for within its deadline, or what software decodes when there is none
/// to ask. `None` when the GPU did not answer in time, and then nothing is decoded and no video
/// codec is stated.
async fn probe(
    watch: &WatchVideo,
    device: Option<&VideoDevice>,
    ask_gpu: AskGpu,
) -> Option<DecodeProbe> {
    let adapter = decode_adapter(watch, device);
    let software_only = device == Some(&VideoDevice::SoftwareOnly);
    info!(?device, %adapter, "asking what is decoded here");
    let answer = if software_only {
        GpuAnswer {
            probe: Some(probe_software()),
            error: None,
        }
    } else {
        let asked = adapter.clone();
        let answer = off_task("pylon-voice decode probe", move || ask_gpu(&asked)).await;
        answer.unwrap_or_else(|error| GpuAnswer {
            probe: None,
            error: Some(error),
        })
    };
    let GpuAnswer {
        probe: answer,
        error,
    } = answer;
    let decode: Vec<Value> = answer
        .iter()
        .flat_map(|probe| &probe.decode)
        .map(|support| {
            json!({
                "codec": support.codec.name(),
                "hardware": support.hardware,
                "software": support.software,
            })
        })
        .collect();
    if answer.is_none() {
        warn!(
            ms = GPU_DEADLINE.as_millis() as u64,
            "the decode probe did not answer in time: no watched video is decoded"
        );
    }
    emit(json!({
        "event": "video_decode_probe",
        "adapter": match &adapter {
            DecodeAdapter::System => None,
            DecodeAdapter::Named(name) => Some(name.clone()),
            luid => Some(luid.to_string()),
        },
        "software_only": software_only,
        "answered": answer.is_some(),
        "decode": decode,
        "surfaces": answer.as_ref().map(|probe| probe.surfaces),
        "error": error,
    }));
    answer
}

/// What the GPU `adapter` names decodes. Waits for the driver, up to `GPU_DEADLINE` for each of two
/// questions.
fn ask_gpu(adapter: &DecodeAdapter) -> GpuAnswer {
    let probe = probe_within(crate::watch::LAYOUT, adapter, GPU_DEADLINE);
    // A probe that found no surface says why only in the log; the device's own refusal names what
    // is wrong with the adapter (a path or name that is none, the adapters DXGI lists).
    let error = probe
        .as_ref()
        .filter(|probe| !probe.surfaces)
        .and_then(|_| open_error_within(crate::watch::LAYOUT, adapter, GPU_DEADLINE));
    GpuAnswer { probe, error }
}

/// An event socket frame while the voice session runs.
fn on_dispatch_in_voice(frame: &EventFrame, me: &Snowflake) -> Result<(), String> {
    match frame.op {
        op::DISPATCH if frame.event.as_deref() == Some("VoiceStateUpdate") => {
            let Ok(state) = serde_json::from_value::<VoiceState>(frame.data.clone()) else {
                return Ok(());
            };
            if &state.client_id != me {
                return Ok(());
            }
            info!(
                channel = ?state.channel_id.as_ref().map(Snowflake::as_str),
                connected = state.connected,
                self_mute = state.self_mute,
                self_deaf = state.self_deaf,
                "the backend's voice state for us"
            );
            if state.channel_id.is_none() {
                return Err("the backend took us out of voice".into());
            }
        }
        op::DISPATCH => debug!(event = ?frame.event, "dispatch"),
        op::ERROR => warn!(error = %frame.data, "event socket refused a request"),
        op::VOICE_TICKET => debug!("a voice ticket nothing asked for"),
        other => debug!(op = other, "event socket frame"),
    }
    Ok(())
}

/// A close as it reads on `socket`.
fn describe_close(socket: Socket, close: Option<(u16, String)>) -> String {
    match close {
        Some((code, reason)) => {
            let class = classify_close(socket, Some(code));
            format!("{code} {reason:?} ({}, {:?})", class.reason, class.action)
        }
        None => "without a close frame".into(),
    }
}

/// Since when, and why, the voice session has been without its socket or its media, and how it
/// came back last.
struct Outage {
    reason: String,
    since: StdInstant,
    /// "resumed" or "fresh" once a session is back on a socket; none while only the media failed.
    how: Option<&'static str>,
}

impl Outage {
    fn new(reason: String, since: StdInstant) -> Outage {
        Outage {
            reason,
            since,
            how: None,
        }
    }
}

/// How far a new session has come in taking its place in the group it was in before. The keys kept
/// from before may be older than the ones the others send under by now, made while we were out, so
/// a key picture asked for on the way back could not be opened, and nothing would ask for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Regroup {
    /// The key package went, or goes, to the node.
    Asked,
    /// We are in from this epoch on, which the others send under from its Execute.
    In(u64),
}

impl Regroup {
    /// Where it stands after `event`, given whether we are `in_group` now; `None` once every key
    /// in use is one we have.
    fn after(self, event: &GroupEvent, in_group: bool) -> Option<Regroup> {
        match (event, self) {
            _ if !in_group => Some(Regroup::Asked),
            // Founded anew with us alone in it.
            (GroupEvent::CreateGroup { .. }, _) => None,
            (GroupEvent::Welcome { epoch, .. }, _) => Some(Regroup::In(*epoch)),
            (GroupEvent::Execute { epoch }, Regroup::In(joined)) if *epoch >= joined => None,
            _ => Some(self),
        }
    }
}

/// What a turn of the loop did to the outage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutageTurn {
    Nothing,
    /// A media path was found dead at this time while the session was whole: an outage begins.
    Began(StdInstant),
    /// The outage is over (or the stay's first session is whole), after this many attempts.
    Over {
        attempts: u32,
    },
}

/// Ends or begins the outage. `whole`: a session is ready on a socket that carries it (not
/// waiting on a resume). `flow`: its media. The outage is over only when both hold; a path found
/// dead while the session was whole begins one, its clock from the death.
fn outage_turn(recovery: &mut Recovery, whole: bool, flow: Flow) -> OutageTurn {
    if !whole {
        return OutageTurn::Nothing;
    }
    match flow {
        Flow::Flowing if recovery.since().is_some() || !recovery.ever_ready() => {
            let attempts = recovery.attempts();
            recovery.recovered();
            OutageTurn::Over { attempts }
        }
        Flow::Dead(since) if recovery.since().is_none() && recovery.ever_ready() => {
            recovery.impaired(since);
            OutageTurn::Began(since)
        }
        Flow::Flowing | Flow::Waiting | Flow::Dead(_) => OutageTurn::Nothing,
    }
}

/// A request the node left unanswered: the socket or the node is not answering, whatever the
/// request (a RestartIce too: it is not its path that is at fault). The socket is given up and the
/// session resumed; the same request unanswered again after a resume that did not help ends it.
fn request_timeout(life: &mut Resumable, request: &'static str) -> Fault {
    Fault::Lost(
        life.timed_out(request),
        format!("the voice node left {request} unanswered"),
    )
}

/// The voice socket's side of the stay: the current session, and what outlives it.
pub(crate) struct VoiceSession {
    /// Server host name (scopes per-server audio overrides in `settings.json`).
    host: String,
    /// Shared debounced settings store (never writes synchronously on the call thread).
    settings_store: SettingsStore,
    /// In-memory mirror of persisted native audio/video settings.
    settings: NativeSettings,
    /// Stream attenuation state machine driven by `Report::Talking` and `MicSpeaking`.
    attenuation: AttenuationController,
    /// Authenticated account session for DM call & moderation REST helpers (`None` in unit tests).
    account: Option<AccountSession>,
    /// Channel delivering completed off-loop ring/decline REST answers back to the session loop.
    rest_tx: UnboundedSender<SessionRestResult>,
    rest_rx: UnboundedReceiver<SessionRestResult>,
    /// Next 1-second ring expiry tick deadline while rings are active.
    ring_tick_at: Option<StdInstant>,
    /// 1 Hz connection quality tracker (RTT and inbound/outbound packet loss).
    quality: CallQualityTracker,
    /// Next 1-second quality emission deadline while connected.
    quality_tick_at: Option<StdInstant>,
    /// Pre-decoded sound cue clips for in-call `PlayCue`.
    cue_clips: Option<CueClips>,
    /// Enforces the SFU's 4-transport ceiling (`recv` + `mic` + `share` + `camera`).
    transports: TransportBudget,
    matcher: RequestMatcher,
    /// The session's id, resume token and place in its event stream.
    life: Resumable,
    /// The attempts of the current outage.
    recovery: Recovery,
    state: VoiceChannelState,
    names: HashMap<Snowflake, String>,
    me: Snowflake,
    channel: Snowflake,
    /// The channel we last declared via `op 5`.
    declared_channel: Option<Snowflake>,
    /// In-flight channel switch request kept separate from `declared_channel`.
    pending_switch: Option<PendingSwitch>,
    /// Pending wait after backend reported `channel_id: null`.
    taken_out: Option<TakenOutWait>,
    identify: Option<Ticket>,
    capabilities: Option<Ticket>,
    /// When the first Channel snapshot came, until `take_ready` hands it on.
    ready_at: Option<Instant>,
    /// When the session's first Channel snapshot came.
    became_ready: Option<Instant>,
    /// The call's encryption. Kept across sessions with its group and keys.
    call: Call,
    /// The receive transport and its sinks. A new one for each session; the playback is handed
    /// from one to the next.
    media: Media,
    /// The microphone, with `--tone` or `--mic`. A new one for each session.
    mic: Option<Mic>,
    /// Our share and our camera, and what belongs to them. For the whole stay.
    sending: Sending,
    /// What the microphone sends, for each session's microphone to send in turn.
    microphone: Option<MicInput>,
    /// Active microphone Opus profile (`Speech` mono 96k DTX vs `HiFi` stereo 128k no-DTX).
    mic_profile: Profile,
    /// The devices, with `--mic` or `--speaker`. Open for the whole stay.
    audio: Devices,
    /// The echo reference the chain was opened with, for its lines.
    echo_reference: EchoReference,
    input_mode: InputMode,
    ptt_active: bool,
    monitoring: bool,
    local_sound: bool,
    local_talking: bool,
    master_volume: f32,
    peer_overrides: HashMap<u64, (f32, bool)>,
    stream_overrides: HashMap<u64, (f32, bool)>,
    dump: Option<PathBuf>,
    tls: rustls::ClientConfig,
    via: Option<String>,
    /// Diagnostic: where the media transports send instead of the node (`--media-via`).
    media_via: Option<SocketAddr>,
    /// Other members' video received (`--watch`).
    watch: WatchVideo,
    /// What the host shows it from, as it said before the join.
    video_device: Option<VideoDevice>,
    /// What this machine decodes, asked once before joining when watching.
    decodes: Option<DecodeProbe>,
    /// In a session that replaced one with media flowing, until the group has us in it again.
    regrouping: Option<Regroup>,
    /// The op 9s of this session waiting for their answer, by nonce: the stream each asked to
    /// watch.
    watch_nonces: HashMap<String, StreamKey>,
    /// Explicitly watched streams, preserved across reconnects and codec swaps.
    watched_streams: BTreeSet<StreamKey>,
    /// Explicitly watched tiles (screen shares and cameras), preserved across reconnects.
    watched_tiles: BTreeSet<TileKey>,
    /// Per-sink view roles assigned by the host.
    view_roles: HashMap<SinkId, ViewRole>,
    /// Per-tile view roles assigned by the host.
    tile_view_roles: HashMap<TileKey, ViewRole>,
    view_roles_explicit: bool,
    video_output: Option<SharedVideoOutputBuilder>,
    ui_events: Option<CallEventSink>,
    session_events: Option<SessionEventSink>,
    last_phase: Option<CallPhase>,
    muted: bool,
    deafened: bool,
    server_mute: bool,
    server_deaf: bool,
    /// The voice socket's URL, from the current session's ticket: a Resume goes back to it.
    url: Option<String>,
    /// The session has media built for it that a new session would have to tear down.
    live: bool,
    /// The next attempt, and of which kind.
    next: Option<(StdInstant, Attempt)>,
    /// A socket open for an attempt: until when it may take, and of which kind.
    handshake: Option<(StdInstant, Attempt)>,
    /// Op 14 sent for a new session's ticket: its nonce and until when it may take.
    ticket_wait: Option<(String, StdInstant)>,
    outage: Option<Outage>,
    /// Frames of the current resume's replay applied so far.
    replayed: u64,
    /// Sessions identified so far.
    sessions: u32,
    /// Which deadlines the loop is offered.
    timers: Timers,
    /// The deadlines the turn under way acted on, each with the instant it was due at.
    acted: Vec<(Timer, StdInstant)>,
}

impl VoiceSession {
    /// Opens the session on `ticket` and holds the stay until we stop or it ends.
    async fn hold(
        &mut self,
        link: &mut Link,
        ticket: VoiceTicket,
        stay: Option<Duration>,
    ) -> Result<(), CallEnd> {
        let outcome = match self.open_session(link, ticket).await {
            Ok(()) => Ok(()),
            Err(fault) => self.fault(link, fault).await,
        };
        let outcome = match outcome {
            Ok(()) => self.run(link, stay).await,
            Err(end) => Err(end),
        };
        self.shutdown(link).await;
        outcome
    }

    /// Holds the stay until we stop or it ends.
    async fn run(&mut self, link: &mut Link, stay: Option<Duration>) -> Result<(), CallEnd> {
        loop {
            let phase = self.phase(link);
            let deadline = self
                .timers
                .next(&self.pending(), phase)
                .map(Instant::from_std);
            let can_send = phase.attached && phase.ready && self.call.media_ready();
            let kept = self.sending.next_early(can_send);
            let input = match kept.or_else(|| link.commands.next_kept()) {
                Some(command) => Input::Command(command),
                // What the sockets bring goes first.
                None => tokio::select! {
                    biased;
                    input = link.next(deadline) => input.map_err(CallEnd::Failed)?,
                    Some(res) = self.rest_rx.recv() => Input::Rest(res),
                    news = self.sending.next() => Input::Sending(news),
                },
            };
            let step = match input {
                Input::Voice(text) => self.on_voice(link, &text, stay).await,
                Input::VoiceClosed(close) => {
                    let code = close.as_ref().map(|(code, _)| *code);
                    let reason = self.closed(close);
                    Err(Fault::Lost(Loss::Closed(code), reason))
                }
                Input::VoiceSilent => {
                    let silent = VOICE_SILENCE_LIMIT.as_secs();
                    warn!(seconds = silent, "the voice node went silent");
                    emit(json!({ "event": "voice_silent", "seconds": silent }));
                    Err(Fault::Lost(
                        Loss::Silent,
                        format!("the voice node sent nothing for {silent} s"),
                    ))
                }
                Input::Bus(bus_event) => self.on_bus(link, bus_event).await,
                Input::Deadline => self.on_deadline(link).await,
                // A path that died is restarted from `flush`; one lost for good ends the session.
                Input::Media(MediaInput::Received(event)) => {
                    if let RecvEvent::Stats(stats) = &event {
                        self.on_recv_stats(stats);
                    }
                    match self.media.event(event) {
                        Ok(()) => self.paths_changed(link).await,
                        Err(lost) => Err(broken(lost)),
                    }
                }
                Input::Media(MediaInput::Video(notice)) => {
                    if let Some(news) = self.media.video_notice(notice) {
                        self.send(|sending, cx| sending.preview_news(news, cx));
                    }
                    Ok(())
                }
                Input::Media(MediaInput::Talking { sender, talking }) => {
                    if let Some(bus) =
                        self.attenuation
                            .set_remote_talking(sender, talking, StdInstant::now())
                    {
                        self.media.set_stream_bus(bus.gain, bus.ramp);
                    }
                    Ok(())
                }
                Input::Mic(event) => {
                    if let MicEvent::Stats(stats) = &event {
                        self.on_mic_stats(stats);
                        self.media
                            .tell_debug(|| DebugNews::Mic(Box::new(stats.clone())));
                    }
                    match self.mic.as_mut().map(|mic| mic.event(event)) {
                        Some(Err(lost)) => Err(broken(lost)),
                        _ => self.paths_changed(link).await,
                    }
                }
                Input::Order(order) => {
                    self.on_session_order(link, order);
                    Ok(())
                }
                Input::Rest(res) => {
                    self.on_rest_result(link, res);
                    Ok(())
                }
                Input::Sending(news) => {
                    self.tell_engine_report(&news);
                    self.send(|sending, cx| sending.input(news, cx));
                    self.flush(link).await
                }
                Input::Device(note) => {
                    self.on_device_event(note);
                    Ok(())
                }
                Input::Speaking(sound, talking) => {
                    self.on_local_speaking(sound, talking);
                    if let Some(mic) = &mut self.mic {
                        mic.speak(&mut self.matcher, Instant::now(), false);
                    }
                    self.flush(link).await
                }
                Input::Stop(stop) => {
                    info!("{}: leaving", stop.describe());
                    return Ok(());
                }
                Input::Command(cmd) => match cmd {
                    CallCommand::Leave => {
                        info!("command: leaving");
                        return Ok(());
                    }
                    CallCommand::SetMuted(muted) => self.on_set_muted(link, muted).await,
                    CallCommand::SetDeafened(deafened) => {
                        self.on_set_deafened(link, deafened).await
                    }
                    CallCommand::SetInputMode(mode) => {
                        self.on_set_input_mode(mode);
                        Ok(())
                    }
                    CallCommand::SetPttActive(active) => {
                        self.on_set_ptt_active(active);
                        Ok(())
                    }
                    CallCommand::SetInputDevice(device) => {
                        self.on_set_input_device(device);
                        Ok(())
                    }
                    CallCommand::SetOutputDevice(device) => {
                        self.on_set_output_device(device);
                        Ok(())
                    }
                    CallCommand::SetEchoReference(reference) => {
                        self.on_set_echo_reference(reference);
                        Ok(())
                    }
                    CallCommand::SetMicSettings(settings) => {
                        self.on_set_mic_settings(link, settings).await
                    }
                    CallCommand::SetMonitor(on) => {
                        self.on_set_monitor(on);
                        Ok(())
                    }
                    CallCommand::SetDebugStats(on) => {
                        self.on_set_debug_stats(on);
                        Ok(())
                    }
                    CallCommand::SetMasterVolume(volume) => {
                        self.on_set_master_volume(volume);
                        Ok(())
                    }
                    CallCommand::SetPeerAudio {
                        client_id,
                        gain,
                        muted,
                    } => {
                        self.on_set_peer_audio(&client_id, gain, muted);
                        Ok(())
                    }
                    CallCommand::SetStreamAudio {
                        client_id,
                        gain,
                        muted,
                    } => {
                        self.on_set_stream_audio(&client_id, gain, muted);
                        Ok(())
                    }
                    CallCommand::SetStreamAttenuation(settings) => {
                        self.on_set_stream_attenuation(settings);
                        Ok(())
                    }
                    CallCommand::SwitchChannel(target) => {
                        self.on_switch_channel(link, target).await
                    }
                    CallCommand::SwitchChannelNamed(wanted) => {
                        self.on_switch_channel_named(link, &wanted).await
                    }
                    CallCommand::WatchStream(key) => {
                        self.watched_streams.insert(key.clone());
                        self.media.watch_stream(key, &mut self.matcher);
                        self.flush(link).await
                    }
                    CallCommand::StopWatchingStream(key) => {
                        self.watched_streams.remove(&key);
                        self.media.stop_watching_stream(&key, &mut self.matcher);
                        self.flush(link).await
                    }
                    CallCommand::Watch { tile, on } => {
                        if tile.client == self.me {
                            let cmd = CallCommand::SetPreview {
                                source: tile.source,
                                on,
                            };
                            self.send(|sending, cx| sending.command(cmd, cx));
                            self.flush(link).await
                        } else {
                            if on {
                                self.watched_tiles.insert(tile.clone());
                            } else {
                                self.watched_tiles.remove(&tile);
                            }
                            self.media.watch_tile(tile, on, &mut self.matcher);
                            self.flush(link).await
                        }
                    }
                    CallCommand::SetVideoViewRoles(roles) => {
                        self.view_roles = roles.clone();
                        self.view_roles_explicit = true;
                        self.media.set_view_roles(roles, &mut self.matcher);
                        self.flush(link).await
                    }
                    CallCommand::SetTileViewRoles(roles) => {
                        let map: HashMap<TileKey, ViewRole> = roles.into_iter().collect();
                        self.tile_view_roles = map.clone();
                        self.view_roles_explicit = true;
                        self.media.set_tile_view_roles(map, &mut self.matcher);
                        self.flush(link).await
                    }
                    CallCommand::RestartVideo => {
                        self.media.restart_video(&mut self.matcher);
                        self.flush(link).await
                    }
                    CallCommand::RingParticipants {
                        channel_id,
                        recipient_ids,
                    } => {
                        self.on_ring_participants(channel_id, recipient_ids);
                        Ok(())
                    }
                    CallCommand::DeclineCall { channel_id } => {
                        self.on_decline_call(link, channel_id);
                        Ok(())
                    }
                    CallCommand::PlayCue { cue, gain } => {
                        if let Some(clips) = &self.cue_clips {
                            let _ = self.audio.play_cue(clips.get(cue), gain);
                        }
                        Ok(())
                    }
                    CallCommand::NetworkOffline => self.on_network_offline(link).await,
                    CallCommand::NetworkOnline => self.on_network_online(link).await,
                    CallCommand::SystemWake => self.on_system_wake(link).await,
                    command @ (CallCommand::StartShare(_)
                    | CallCommand::RetuneShare(_)
                    | CallCommand::PauseShare(_)
                    | CallCommand::StopShare
                    | CallCommand::StartCamera
                    | CallCommand::PauseCamera(_)
                    | CallCommand::StopCamera
                    | CallCommand::SetVideo(_)
                    | CallCommand::SetPreview { .. }
                    | CallCommand::ListShareSources(_)
                    | CallCommand::ListSoundApps(_)
                    | CallCommand::ListCameras(_)) => {
                        if let CallCommand::SetVideo(video) = &command {
                            self.settings.video = video.clone();
                            self.persist_settings();
                        }
                        self.send(|sending, cx| sending.command(command, cx));
                        self.flush(link).await
                    }
                },
            };
            if let Err(fault) = step {
                self.fault(link, fault).await?;
            }
            if let Err(fault) = self.settle_sending(link).await {
                self.fault(link, fault).await?;
            }
            self.after_deadlines(link);
            self.settle_outage(link)?;
        }
    }

    /// One entry into what we send, with the parts of the session it works with.
    fn send<T>(&mut self, entry: impl FnOnce(&mut Sending, &mut sending::Cx<'_>) -> T) -> T {
        let mut cx = sending::Cx {
            now: StdInstant::now(),
            matcher: &mut self.matcher,
            budget: &mut self.transports,
            call: &mut self.call,
            media: &mut self.media,
        };
        entry(&mut self.sending, &mut cx)
    }

    /// Once a turn: brings the previews and the division of the uplink up to date with it, and
    /// sends what an entry into the share or the camera left to send, to the node first.
    async fn settle_sending(&mut self, link: &mut Link) -> Result<(), Fault> {
        let mic = self.mic_profile;
        self.send(|sending, cx| sending.settle(mic, cx));
        let flushed = match self.sending.take_unsent() {
            true => self.flush(link).await,
            false => Ok(()),
        };
        self.send_stream_requests(link).await;
        flushed
    }

    /// Sends on the event socket what our share asks of the backend: a stream (op 8), or its giving
    /// back (op 11). What cannot go out waits for the socket to be up again.
    async fn send_stream_requests(&mut self, link: &mut Link) {
        let mut requests = self.sending.take_requests();
        while let Some(request) = requests.front() {
            if let Err(error) = link.send_events(request.frame()).await {
                warn!(%error, "our share's request waits for the event socket");
                self.sending.put_back(requests);
                return;
            }
            requests.pop_front();
        }
    }

    /// Where the session stands for acting on its deadlines.
    fn phase(&self, link: &Link) -> Phase {
        self.phase_with(link.voice.is_some())
    }

    /// `phase`, given whether a voice socket is open. The session is attached once the replay of
    /// a resume has been read: until then the node's answers to what was in flight, and the
    /// removal of what it dropped meanwhile, are still to come, and what is acted on now would
    /// be on a session the replay is about to change.
    fn phase_with(&self, socket: bool) -> Phase {
        Phase {
            attached: socket && !self.matcher.is_detached() && !self.life.is_detached(),
            ready: self.matcher.is_ready(),
        }
    }

    /// When each of the session's deadlines falls due.
    fn pending(&self) -> Pending {
        let mut pending = Pending::default();
        let send_path = self.mic.as_ref().and_then(Mic::path_deadline);
        let paths = [self.media.path_deadline(), send_path]
            .into_iter()
            .flatten()
            .min();
        pending.set(Timer::GiveUp, self.recovery.give_up_at());
        pending.set(
            Timer::TakenOut,
            match self.taken_out {
                Some(TakenOutWait::WaitingClose(at)) if self.outage.is_none() => Some(at),
                _ => None,
            },
        );
        pending.set(Timer::Request, self.matcher.deadline());
        pending.set(Timer::Handshake, self.handshake.map(|(at, _)| at));
        pending.set(Timer::Ticket, self.ticket_wait.as_ref().map(|(_, at)| *at));
        pending.set(Timer::Attempt, self.next.map(|(at, _)| at));
        pending.set(Timer::Paths, paths);
        pending.set(Timer::Call, self.call.deadline());
        pending.set(Timer::SinkRetry, self.media.retry_deadline());
        pending.set(
            Timer::Speaking,
            self.mic
                .as_ref()
                .and_then(Mic::deadline)
                .map(Instant::into_std),
        );
        pending.set(Timer::RingExpiry, self.ring_tick_at);
        pending.set(Timer::Attenuation, self.attenuation.deadline());
        for timer in [Timer::Share, Timer::Camera, Timer::Lists, Timer::Uplink] {
            pending.set(timer, self.sending.deadline(timer));
        }
        pending.set(Timer::Quality, self.quality_tick_at);
        pending
    }

    /// After a turn that acted on deadlines: one still where it was was not consumed. It is said
    /// once as an error and not offered again at that instant, so the loop never spins on it.
    fn after_deadlines(&mut self, link: &Link) {
        let acted = std::mem::take(&mut self.acted);
        let phase = self.phase(link);
        for timer in self.timers.after(&acted, &self.pending(), phase) {
            error!(
                ?timer,
                ?phase,
                "a deadline fired and nothing acted on it: it is not waited for again"
            );
        }
    }

    fn emit_session_event(&self, event: SessionEvent) {
        if let Some(sink) = &self.session_events {
            sink(event);
        }
    }

    fn emit_phase(&mut self, phase: CallPhase) {
        if self.last_phase.as_ref() != Some(&phase) {
            self.last_phase = Some(phase.clone());
            self.emit_session_event(SessionEvent::Phase(phase));
        }
    }

    fn current_live_phase(&self) -> CallPhase {
        if self.outage.is_some() {
            CallPhase::Reconnecting {
                channel: self.channel.clone(),
            }
        } else if let Some(sw) = &self.pending_switch {
            CallPhase::Switching {
                from: self.channel.clone(),
                to: sw.target.clone(),
            }
        } else {
            CallPhase::Connected {
                channel: self.channel.clone(),
            }
        }
    }

    /// Ends the outage once a session is ready on its socket with its media flowing, and begins
    /// one when a path is found dead while it was.
    fn settle_outage(&mut self, link: &mut Link) -> Result<(), CallEnd> {
        let whole = link.voice.is_some()
            && !self.matcher.is_detached()
            && !self.life.is_detached()
            && self.matcher.is_ready();
        let flow = self
            .media
            .flow()
            .and(self.mic.as_ref().map_or(Flow::Flowing, Mic::flow));
        let now = StdInstant::now();
        match outage_turn(&mut self.recovery, whole, flow) {
            OutageTurn::Nothing => {}
            OutageTurn::Began(since) => {
                warn!("a media path is dead: the outage's clock runs until it is back");
                self.outage = Some(Outage::new("a media path is dead".into(), since));
                self.clear_quality();
                if matches!(self.taken_out, Some(TakenOutWait::WaitingClose(_))) {
                    self.taken_out = Some(TakenOutWait::WaitingRecovery);
                }
                self.emit_phase(self.current_live_phase());
            }
            OutageTurn::Over { attempts } => {
                let outage = self.outage.take();
                if self.quality_tick_at.is_none() {
                    self.quality_tick_at = Some(now + QUALITY_INTERVAL);
                }
                if let Some(outage) = outage {
                    let how = outage.how.unwrap_or("media");
                    info!(how, attempts, "the voice session is whole again");
                    let mut line = json!({
                        "event": "voice_recovered",
                        "how": how,
                        "reason": outage.reason,
                        "ms_since_drop": ms_between(outage.since, now),
                        "attempts": attempts,
                        "session_id": self.life.id(),
                    });
                    if how == "resumed" {
                        line["last_seq"] = json!(self.life.last_seq());
                        line["replayed"] = json!(self.replayed);
                    }
                    let out = self.sending.out();
                    if !out.is_empty() {
                        line["not_back_yet"] = json!(out);
                    }
                    emit(line);
                }
                if self.taken_out == Some(TakenOutWait::WaitingRecovery) {
                    let still_none = link
                        .directory
                        .voice_state(&self.me)
                        .and_then(|vs| vs.channel_id.as_ref())
                        .is_none();
                    self.taken_out = None;
                    if still_none {
                        link.declared = false;
                        return Err(CallEnd::TakenOut);
                    }
                }
                self.emit_phase(self.current_live_phase());
            }
        }
        Ok(())
    }

    /// Acts on a fault: what is lost is resumed or replaced as `life::plan` says, when the
    /// recovery's schedule says; a fatal one ends the stay.
    async fn fault(&mut self, link: &mut Link, fault: Fault) -> Result<(), CallEnd> {
        let (loss, reason) = match fault {
            Fault::Fatal(end) => {
                if matches!(
                    end,
                    CallEnd::TakenOut
                        | CallEnd::Kicked
                        | CallEnd::Banned
                        | CallEnd::Replaced
                        | CallEnd::ChannelGone
                        | CallEnd::SignedOut
                ) {
                    link.declared = false;
                }
                return Err(end);
            }
            Fault::Lost(loss, reason) => (loss, reason),
        };
        let now = StdInstant::now();
        if let Some(mut voice) = link.voice.take() {
            // A socket we give up on is closed; one already closed just goes.
            if !matches!(loss, Loss::Closed(_)) {
                net::close(&mut voice, Duration::ZERO).await;
            }
        }
        // If the backend already told us `channel_id: null` and the voice socket closes with
        // 4008 VoiceEnded, end immediately as TakenOut without requesting a new ticket.
        if let Loss::Closed(Some(code)) = loss
            && CloseCode::from_code(Socket::Voice, code) == Some(CloseCode::VoiceEnded)
            && self.taken_out.is_some()
        {
            self.taken_out = None;
            link.declared = false;
            emit(json!({ "event": "voice_stopped", "reason": reason, "leave": false }));
            return Err(CallEnd::TakenOut);
        }
        let was_resuming = matches!(self.handshake, Some((_, Attempt::Resume)));
        self.handshake = None;
        self.ticket_wait = None;
        self.recovery.lost(now);
        let resumable =
            self.life.can_resume() && self.matcher.is_ready() && self.recovery.held_at(now);
        let plan = life::plan(&loss, resumable);
        warn!(?loss, ?plan, "{reason}");
        let since = self.outage.as_ref().map(|outage| outage.since);
        emit(json!({
            "event": "voice_lost",
            "loss": format!("{loss:?}"),
            "reason": reason,
            "plan": format!("{plan:?}"),
            "ms_since_drop": since.map(|since| ms_between(since, now)),
        }));
        self.outage
            .get_or_insert_with(|| Outage::new(reason.clone(), now));
        match plan {
            Plan::Stop { leave } => {
                // Another device took voice over, or we were kicked: an op 5 out of voice now
                // would be wrong (it would take the other device out).
                if !leave {
                    link.declared = false;
                }
                emit(json!({ "event": "voice_stopped", "reason": reason, "leave": leave }));
                let code = match loss {
                    Loss::Closed(code) => code,
                    _ => None,
                };
                Err(voice_close_call_end(code, reason))
            }
            Plan::Update => Err(CallEnd::UpdateRequired(reason)),
            Plan::Resume => {
                self.clear_quality();
                if matches!(self.taken_out, Some(TakenOutWait::WaitingClose(_))) {
                    self.taken_out = Some(TakenOutWait::WaitingRecovery);
                }
                self.emit_phase(self.current_live_phase());
                if !self.life.is_detached() {
                    self.life.detach(&mut self.matcher, &reason);
                    let effects = self.call.detach();
                    self.apply_effects(effects).map_err(fault_end)?;
                    emit(json!({
                        "event": "voice_detached",
                        "session_id": self.life.id(),
                        "last_seq": self.life.last_seq(),
                        "reason": reason,
                    }));
                } else {
                    // A resume that failed: the session waits for the next.
                    self.life.detach(&mut self.matcher, &reason);
                }
                self.schedule(Attempt::Resume, false)
            }
            Plan::Fresh => {
                self.clear_quality();
                if matches!(self.taken_out, Some(TakenOutWait::WaitingClose(_))) {
                    self.taken_out = Some(TakenOutWait::WaitingRecovery);
                }
                self.emit_phase(self.current_live_phase());
                self.end_session(link, &reason).map_err(fault_end)?;
                // A resume the node refused: the new session follows at once.
                self.schedule(Attempt::Fresh, was_resuming)
            }
        }
    }

    /// Schedules the next attempt, or gives up.
    fn schedule(&mut self, kind: Attempt, immediate: bool) -> Result<(), CallEnd> {
        let now = StdInstant::now();
        match self.recovery.schedule(now, kind, immediate, jitter()) {
            Next::At(at, kind) => {
                self.next = Some((at, kind));
                emit(json!({
                    "event": "voice_reconnect_scheduled",
                    "kind": format!("{kind:?}"),
                    "attempt": self.recovery.attempts(),
                    "in_ms": ms_between(now, at),
                }));
                Ok(())
            }
            Next::GiveUp => {
                let _ = self.give_up(now);
                Err(CallEnd::GaveUp)
            }
        }
    }

    /// The outage lasted past its give-up, or a first join used up its attempts: said on
    /// stdout, and the reason the stay ends.
    fn give_up(&self, now: StdInstant) -> String {
        let reason = self
            .outage
            .as_ref()
            .map_or("the voice session was lost", |outage| {
                outage.reason.as_str()
            })
            .to_owned();
        let since = self.outage.as_ref().map(|outage| outage.since);
        warn!(
            attempts = self.recovery.attempts(),
            "giving up on the voice session: {reason}"
        );
        emit(json!({
            "event": "voice_gave_up",
            "reason": reason,
            "attempts": self.recovery.attempts(),
            "ms_since_drop": since.map(|since| ms_between(since, now)),
        }));
        format!(
            "could not reconnect to the voice node ({reason}) after {} attempts",
            self.recovery.attempts()
        )
    }

    /// Makes the attempt that is due: a Resume on a new socket, or op 14 for a new session's
    /// ticket. A Resume whose hold ran out while it waited becomes a new session.
    async fn attempt(&mut self, link: &mut Link, planned: Attempt) -> Result<(), Fault> {
        let now = StdInstant::now();
        let kind = self.recovery.attempt_kind(now, planned);
        emit(json!({
            "event": "voice_reconnecting",
            "kind": format!("{kind:?}"),
            "attempt": self.recovery.attempts(),
            "ms_since_drop": self.outage.as_ref().map(|outage| ms_between(outage.since, now)),
        }));
        match kind {
            Attempt::Resume => {
                let url = self
                    .media_url()
                    .ok_or_else(|| Fault::Lost(Loss::Untrusted, "no voice socket URL".into()))?;
                let connecting =
                    dial::connect_voice(&self.tls, &url, self.via.as_deref(), RESUME_TIMEOUT);
                let give_up = self.recovery.give_up_at();
                let socket = match link.until_stopped(connecting, give_up).await {
                    Awaited::Stopped => return Ok(()),
                    Awaited::GaveUp => {
                        let _ = self.give_up(StdInstant::now());
                        return Err(Fault::Fatal(CallEnd::GaveUp));
                    }
                    Awaited::Done(socket) => {
                        socket.map_err(|error| Fault::Lost(Loss::Unreachable, error))?
                    }
                };
                let Some(resume) = self.life.resume_request() else {
                    return Err(Fault::Lost(
                        Loss::Untrusted,
                        "the session has no resume token".into(),
                    ));
                };
                link.voice = Some(socket);
                link.voice_heard = Heard::now();
                // The resume's own limit counts from the open socket; the give-up bounds the whole.
                self.handshake = Some((StdInstant::now() + RESUME_TIMEOUT, Attempt::Resume));
                info!(session = ?self.life.id(), last_seq = self.life.last_seq(), "voice socket open: resuming");
                // The frame carries the resume token: it goes on the socket, never in a log.
                link.send_voice(resume.to_json(), true)
                    .await
                    .map_err(|error| Fault::Lost(Loss::Closed(None), error))
            }
            Attempt::Fresh => {
                if self.live {
                    self.end_session(link, "the node's hold ran out")?;
                }
                let nonce = link.nonce();
                link.send_events(events::request_voice_ticket(&nonce))
                    .await
                    .map_err(|err| Fault::Lost(Loss::Unreachable, err))?;
                info!("asking for a ticket for a new voice session (op 14)");
                self.ticket_wait = Some((nonce, now + TICKET_WAIT));
                Ok(())
            }
        }
    }

    /// The voice socket's URL of the current session, kept from its ticket.
    fn media_url(&self) -> Option<String> {
        self.url.clone()
    }

    /// Opens the voice socket for a new session on `ticket` and identifies.
    async fn open_session(&mut self, link: &mut Link, ticket: VoiceTicket) -> Result<(), Fault> {
        let endpoint = ticket
            .voice_endpoint
            .as_deref()
            .ok_or(Fault::Fatal(CallEnd::NoVoiceServer))?;
        let url = voice_socket_url(endpoint).ok_or_else(|| {
            Fault::Fatal(CallEnd::Failed(format!(
                "unusable voice_endpoint {endpoint:?}"
            )))
        })?;
        info!(%url, via = ?self.via, "voice ticket received; opening the voice socket");
        let connecting =
            dial::connect_voice(&self.tls, &url, self.via.as_deref(), ESTABLISH_TIMEOUT);
        let give_up = self.recovery.give_up_at();
        let socket = match link.until_stopped(connecting, give_up).await {
            Awaited::Stopped => return Ok(()),
            Awaited::GaveUp => {
                let _ = self.give_up(StdInstant::now());
                return Err(Fault::Fatal(CallEnd::GaveUp));
            }
            Awaited::Done(socket) => {
                socket.map_err(|error| Fault::Lost(Loss::Unreachable, error))?
            }
        };
        self.url = Some(url);
        self.tell_server();
        link.voice = Some(socket);
        link.voice_heard = Heard::now();
        self.live = true;
        self.sessions += 1;
        // The handshake's own limit counts from the open socket; the give-up bounds the whole.
        self.handshake = Some((StdInstant::now() + ESTABLISH_TIMEOUT, Attempt::Fresh));
        self.identify = Some(
            self.matcher
                .request(Request::Identify {
                    ticket: ticket.ticket,
                })
                .map_err(|error| broken(error.to_string()))?,
        );
        self.flush(link).await
    }

    fn microphone_silenced(&self) -> bool {
        silences_microphone(
            self.muted,
            self.deafened,
            self.server_mute,
            self.server_deaf,
        )
    }

    fn on_local_speaking(&mut self, sound: bool, talking: bool) {
        if self.local_sound != sound {
            self.local_sound = sound;
            self.emit_session_event(SessionEvent::LocalSound(sound));
        }
        if self.local_talking != talking {
            self.local_talking = talking;
            self.emit_ui(CallEvent::LocalTalking(talking));
        }
        self.sync_self_talking_attenuation(StdInstant::now());
    }

    fn on_mic_stats(&mut self, stats: &MicStats) {
        self.sending.mic_stats(stats, StdInstant::now());
        self.quality.on_mic_stats(stats);
        if self.quality_tick_at.is_none() && self.outage.is_none() {
            self.quality_tick_at = Some(StdInstant::now() + QUALITY_INTERVAL);
        }
    }

    /// The debug views opened, or closed: from now on the engines' reports are handed on, or no
    /// longer.
    fn on_set_debug_stats(&mut self, on: bool) {
        let sink = self.session_events.clone().filter(|_| on);
        self.media.set_debug(sink);
        self.tell_server();
    }

    fn tell_server(&self) {
        if let Some(url) = &self.url {
            self.media.tell_debug(|| DebugNews::Server(url.clone()));
        }
    }

    /// Hands on what our share's or our camera's engine reported.
    fn tell_engine_report(&self, news: &SendingInput) {
        let (source, event) = match news {
            SendingInput::Share(ShareInput::Engine(_, event)) => (VideoSource::Screen, event),
            SendingInput::Camera(CameraInput::Engine(_, event)) => (VideoSource::Camera, event),
            _ => return,
        };
        if let pylon_media::Event::Stats(stats) = &**event {
            self.media
                .tell_debug(|| DebugNews::Sending(source, Box::new(stats.clone())));
        }
    }

    fn on_recv_stats(&mut self, stats: &RecvStats) {
        self.quality.on_recv_stats(stats);
        if self.quality_tick_at.is_none() && self.outage.is_none() {
            self.quality_tick_at = Some(StdInstant::now() + QUALITY_INTERVAL);
        }
    }

    fn emit_quality_sample(&mut self) {
        if let Some(sample) = self.quality.snapshot() {
            self.emit_session_event(SessionEvent::Quality(Some(sample)));
        }
    }

    fn clear_quality(&mut self) {
        self.quality.clear();
        self.quality_tick_at = None;
        self.emit_session_event(SessionEvent::Quality(None));
    }

    fn on_session_order(&mut self, link: &mut Link, order: SessionOrder) {
        match order {
            SessionOrder::RecordOutgoingRing {
                channel_id,
                recipients,
            } => {
                let changes =
                    link.directory
                        .start_outgoing_ring(channel_id, &recipients, unix_now_ms());
                link.emit_directory_changes(changes);
                self.refresh_ring_timer(&link.directory);
            }
            SessionOrder::ClearIncomingRing { channel_id } => {
                let changes = link.directory.decline_ring(&channel_id);
                link.emit_directory_changes(changes);
                self.refresh_ring_timer(&link.directory);
            }
            SessionOrder::RegisterChannel(channel) => {
                link.directory
                    .snapshot_mut()
                    .channels
                    .insert(channel.id.clone(), channel);
                if let Some(sink) = &link.on_directory {
                    sink(link.directory.build());
                }
            }
        }
    }

    fn on_rest_result(&mut self, link: &mut Link, res: SessionRestResult) {
        match res {
            SessionRestResult::RingDone {
                channel_id,
                requested,
                result,
            } => match result {
                Ok(rung) => {
                    if !rung.is_empty() {
                        let changes =
                            link.directory
                                .start_outgoing_ring(channel_id, &rung, unix_now_ms());
                        link.emit_directory_changes(changes);
                        self.refresh_ring_timer(&link.directory);
                    }
                    for client in requested {
                        if !rung.contains(&client) {
                            self.emit_ui(CallEvent::Notice(Notice::NotAvailable(client)));
                        }
                    }
                }
                Err(AuthError::Refused {
                    status: 429,
                    message,
                    ..
                }) => {
                    self.emit_ui(CallEvent::Notice(Notice::RingLimited(message)));
                }
                Err(err) => {
                    warn!(%channel_id, %err, "POST /call/ring failed");
                    for client in requested {
                        self.emit_ui(CallEvent::Notice(Notice::RingFailed {
                            client,
                            text: err.to_string(),
                        }));
                    }
                }
            },
            SessionRestResult::DeclineDone { channel_id, result } => {
                if let Err(err) = result {
                    warn!(%channel_id, %err, "POST /call/decline failed");
                    self.emit_ui(CallEvent::Notice(Notice::DeclineFailed(err.to_string())));
                }
            }
        }
    }

    fn on_device_event(&self, note: AudioEvent) {
        if let Some(line) = event_line(&note, self.echo_reference) {
            emit(line);
        }
        match note {
            AudioEvent::MicLevel(level) => self.emit_ui(CallEvent::MicLevel(level)),
            AudioEvent::DeviceList(list) => {
                self.emit_ui(CallEvent::DeviceList(DeviceLists::from(&list)))
            }
            AudioEvent::Device {
                way,
                state,
                id,
                name,
                ..
            } => self.emit_ui(CallEvent::DeviceNotice(DeviceNotice::DeviceState {
                way,
                state,
                id,
                name,
            })),
            AudioEvent::Reopen(reopen) => {
                self.emit_ui(CallEvent::DeviceNotice(DeviceNotice::Reopen(reopen)))
            }
            AudioEvent::Stream { way, event, name } => {
                self.emit_ui(CallEvent::DeviceNotice(DeviceNotice::Stream {
                    way,
                    event,
                    name,
                }))
            }
            AudioEvent::EchoReference(loopback) => self.emit_ui(CallEvent::DeviceNotice(
                DeviceNotice::EchoReference(loopback),
            )),
            AudioEvent::MicSpeaking { .. } | AudioEvent::Figures(_) | AudioEvent::Chain(_) => {}
        }
    }

    /// Requests a switch to `target` channel via `op 5` while keeping `/voice` and the current
    /// channel's media intact until the move is confirmed by `VoiceStateUpdate` or a snapshot.
    ///
    /// An unsent switch never tears down a healthy voice session: it clears `pending_switch`,
    /// restates op 5 for the live channel, and emits `Notice::JoinFailed`.
    async fn on_switch_channel(&mut self, link: &mut Link, target: Snowflake) -> Result<(), Fault> {
        if target == self.channel {
            if self.pending_switch.take().is_some() {
                self.declared_channel = Some(self.channel.clone());
                self.emit_phase(self.current_live_phase());
            }
            return Ok(());
        }
        let nonce = link.nonce();
        let frame = events::join_voice(&target, self.muted, self.deafened, &nonce);
        if let Err(err) = link.send_events(frame).await {
            warn!(%target, %err, "op 5 channel switch could not be sent; keeping live channel");
            self.pending_switch = None;
            self.declared_channel = Some(self.channel.clone());
            self.emit_ui(CallEvent::Notice(Notice::JoinFailed {
                channel: target,
                text: err,
            }));
            self.emit_phase(self.current_live_phase());
            self.restate_live_channel(link).await;
            return Ok(());
        }
        link.declared = true;
        self.declared_channel = Some(target.clone());
        self.pending_switch = Some(PendingSwitch {
            nonce,
            target: target.clone(),
        });
        self.emit_phase(self.current_live_phase());
        self.flush(link).await
    }

    /// Re-states op 5 for the currently live channel after a switch is refused or fails to send.
    async fn restate_live_channel(&mut self, link: &mut Link) {
        let nonce = link.nonce();
        let frame = events::join_voice(&self.channel, self.muted, self.deafened, &nonce);
        if let Err(err) = link.send_events(frame).await {
            warn!(channel = %self.channel, %err, "op 5 live-channel restatement waits for event bus");
        }
    }

    /// Confirms a channel move (from `VoiceStateUpdate`, `ChannelSnapshot`, or fresh `Ready`):
    /// clears old channel media, ends own share/camera, updates `pending_switch` only when the
    /// target matches, and emits `ChannelChanged`, `ChannelSwitched`, and the updated `CallPhase`.
    fn confirm_channel_move(
        &mut self,
        link: &mut Link,
        new_ch: Snowflake,
        reason: Option<VoiceStateChangeReason>,
    ) {
        let old = self.channel.clone();
        let matched_pending = self
            .pending_switch
            .as_ref()
            .is_some_and(|sw| sw.target == new_ch);
        if matched_pending {
            self.pending_switch = None;
        }
        let by = match reason {
            Some(VoiceStateChangeReason::Moved) => ChangedBy::Moderator,
            Some(VoiceStateChangeReason::SelfAction) => ChangedBy::Us,
            _ => {
                if matched_pending {
                    ChangedBy::Us
                } else {
                    ChangedBy::Moderator
                }
            }
        };
        self.taken_out = None;
        self.channel = new_ch.clone();
        self.declared_channel = Some(new_ch.clone());
        link.current_channel = Some(new_ch.clone());
        self.clear_old_channel_media(link, &new_ch);
        if by == ChangedBy::Us
            && let Some(target_ch) = link.directory.channel(&new_ch).cloned()
        {
            let dm_changes = start_dm_outgoing_rings(&mut link.directory, &self.me, &target_ch);
            link.emit_directory_changes(dm_changes);
            self.refresh_ring_timer(&link.directory);
        }
        self.clear_quality();
        self.send(|sending, cx| sending.set_channel(&new_ch, cx));
        let channel_name = link.directory.channel_name(&new_ch);
        self.emit_session_event(SessionEvent::ChannelChanged {
            from: Some(old),
            to: Some(new_ch.clone()),
            by,
        });
        self.emit_ui(CallEvent::ChannelSwitched {
            channel_id: new_ch.as_str().to_string(),
            channel_name,
        });
        self.emit_phase(self.current_live_phase());
        self.emit_stream_directory(&link.directory);
        self.emit_members(&link.directory);
    }

    /// `on_switch_channel` for the channel a person names, by its id or its name.
    async fn on_switch_channel_named(
        &mut self,
        link: &mut Link,
        wanted: &str,
    ) -> Result<(), Fault> {
        let Some(channel) = link.directory.find_callable_channel(wanted) else {
            warn!(
                wanted,
                "no callable channel of that name: staying in this one"
            );
            return Ok(());
        };
        self.on_switch_channel(link, channel.id).await
    }

    /// Immediately clears tiles, watched streams, speaking rings, and answered rings for a
    /// channel switch while keeping `/voice` and the receive transport open.
    fn clear_old_channel_media(&mut self, link: &mut Link, next_channel: &Snowflake) {
        self.media.on_channel_switch(&mut self.matcher);
        self.watched_streams.clear();
        self.watched_tiles.clear();
        self.watch_nonces.clear();
        self.state.speakers.clear();
        self.emit_ui(CallEvent::Speaking(Vec::new()));
        if let Some(bus) = self.attenuation.clear_remote_talkers(StdInstant::now()) {
            self.media.set_stream_bus(bus.gain, bus.ramp);
        }
        let changes = link.directory.on_joined_channel(next_channel);
        link.emit_directory_changes(changes);
        self.refresh_ring_timer(&link.directory);
        pylon_media::memory::reclaim_unused_heap();
    }

    fn on_ring_participants(
        &mut self,
        channel_id: Snowflake,
        recipient_ids: Option<Vec<Snowflake>>,
    ) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let rest_tx = self.rest_tx.clone();
        let requested = recipient_ids.clone().unwrap_or_default();
        tokio::spawn(async move {
            let result = account
                .ring_call(&channel_id, recipient_ids.as_deref())
                .await;
            let _ = rest_tx.send(SessionRestResult::RingDone {
                channel_id,
                requested,
                result,
            });
        });
    }

    fn on_decline_call(&mut self, link: &mut Link, channel_id: Snowflake) {
        let changes = link.directory.decline_ring(&channel_id);
        link.emit_directory_changes(changes);
        self.refresh_ring_timer(&link.directory);
        let Some(account) = self.account.clone() else {
            return;
        };
        let rest_tx = self.rest_tx.clone();
        tokio::spawn(async move {
            let result = account.decline_call(&channel_id).await;
            let _ = rest_tx.send(SessionRestResult::DeclineDone { channel_id, result });
        });
    }

    fn refresh_ring_timer(&mut self, directory: &Directory) {
        if directory.has_active_rings() {
            if self.ring_tick_at.is_none() {
                self.ring_tick_at =
                    Some(StdInstant::now() + Duration::from_millis(RING_TICK_INTERVAL_MS));
            }
        } else {
            self.ring_tick_at = None;
        }
    }

    fn in_call_member_set(&self, directory: &Directory) -> BTreeSet<Snowflake> {
        let mut ids = BTreeSet::new();
        ids.insert(self.me.clone());
        for client in &self.state.clients {
            ids.insert(client.clone());
        }
        for vs in directory.snapshot().voice_states.values() {
            if vs.channel_id.as_ref() == Some(&self.channel) {
                ids.insert(vs.client_id.clone());
            }
        }
        ids
    }

    fn emit_stream_directory(&self, directory: &Directory) {
        let streams = directory.streams_in_channel(&self.channel);
        self.emit_ui(CallEvent::StreamDirectory(streams));
    }

    /// Tears the current session down without its socket, and readies a new one in its place:
    /// the transports, sinks and microphone go (the node already ended the session, or holds one
    /// we no longer take up); the playback, the devices and the call's member stay, and the new
    /// receiving session and microphone start from the member's keys.
    fn end_session(&mut self, link: &mut Link, reason: &str) -> Result<(), Fault> {
        if !self.live {
            return Ok(());
        }
        self.live = false;
        self.clear_quality();
        info!(reason, "the voice session is over: tearing its media down");
        self.matcher.close(reason);
        let _ = self.matcher.take_settled();
        link.mic = None;
        if let Some(mut mic) = self.mic.take() {
            mic.close(&mut self.call);
        }
        link.media = None;
        self.watched_streams = self.media.watched_streams();
        self.watched_tiles = self.media.watched_tiles();
        let feeder = self.media.close();
        self.transports.reset();
        let effects = self.call.session_ended();
        // Nothing of the old session is left to take these: the new one starts from the cache.
        drop(effects);
        self.matcher = RequestMatcher::default();
        self.life = Resumable::new();
        self.state = VoiceChannelState::new();
        self.identify = None;
        self.capabilities = None;
        self.ready_at = None;
        self.became_ready = None;
        self.regrouping = self.call.media_ready().then_some(Regroup::Asked);
        let bus_update = self.attenuation.clear_remote_talkers(StdInstant::now());
        let (bus_gain, bus_ramp) = match bus_update {
            Some(bus) => (bus.gain, bus.ramp),
            None => (self.attenuation.bus_gain(), Duration::ZERO),
        };
        let sources_sink: Option<SourcesSink> = self.session_events.clone().map(|sink| {
            Arc::new(move |sources: Vec<RemoteVideo>| sink(SessionEvent::Sources(sources)))
                as SourcesSink
        });
        let debug = self.media.debug();
        self.media = Media::new(self.me.clone(), self.dump.clone(), feeder)
            .with_debug(debug)
            .with_media_via(self.media_via)
            .with_watch(self.watch.clone())
            .with_device(self.video_device.clone())
            .with_watch_state(
                self.watched_streams.clone(),
                self.video_ready(),
                self.view_roles.clone(),
                self.view_roles_explicit,
            )
            .with_tile_watch_state(self.watched_tiles.clone(), self.tile_view_roles.clone())
            .with_sources_sink(sources_sink)
            .with_stream_bus(bus_gain, bus_ramp)
            .with_decoding(self.decodes.clone())
            .with_audio_overrides(
                self.master_volume,
                self.peer_overrides.clone(),
                self.stream_overrides.clone(),
            )
            .with_hooks(
                self.video_output.clone(),
                self.ui_events.clone(),
                self.names.clone(),
                self.deafened || self.server_deaf,
            );
        // The new session asks for its watches again. A grant still on its way for the old one
        // is taken as one nothing waits for; a refusal of then is not the new session's.
        self.watch_nonces.clear();
        for key in self.call.receive_keys() {
            self.media.key(key);
        }
        self.send(|sending, cx| sending.session_ended(cx));
        emit(json!({ "event": "voice_session_ended", "reason": reason }));
        self.mic = self.new_mic();
        Ok(())
    }

    /// Whether a video sink may flow: the keys its pictures are sealed with are here.
    fn video_ready(&self) -> bool {
        self.call.media_ready() && self.regrouping.is_none()
    }

    /// The microphone for a new session, seeded with the member's sending key and muted as we are.
    /// The old one is closed first: the captured source runs in one session at a time.
    fn new_mic(&self) -> Option<Mic> {
        let mut mic = Mic::with_profile(self.microphone.clone()?, self.mic_profile)
            .with_media_via(self.media_via);
        let (sending, media_ready) = self.call.sending();
        if sending.is_some() {
            mic.sending_key(sending);
        }
        mic.media_ready(media_ready);
        mic.set_muted(self.microphone_silenced());
        Some(mic)
    }

    /// Acts on every deadline that is due and that the session can act on now, in order; an
    /// attempt at a session is made here, the rest in `act`.
    async fn on_deadline(&mut self, link: &mut Link) -> Result<(), Fault> {
        let now = StdInstant::now();
        let due = self.timers.due(&self.pending(), self.phase(link), now);
        for (timer, at) in due {
            // An earlier one may have changed the phase (an attempt opened a socket).
            if !self.phase(link).can(timer) {
                continue;
            }
            self.acted.push((timer, at));
            if timer == Timer::RingExpiry {
                self.ring_tick_at = None;
                let in_call = self.in_call_member_set(&link.directory);
                let changes = link.directory.tick_rings(&in_call, unix_now_ms());
                link.emit_directory_changes(changes);
                self.refresh_ring_timer(&link.directory);
                continue;
            }
            if timer == Timer::Quality {
                self.emit_quality_sample();
                self.quality_tick_at = Some(next_report(at, now, QUALITY_INTERVAL));
                continue;
            }
            if let Some(kind) = self.act(timer, now)? {
                self.attempt(link, kind).await?;
            }
        }
        self.flush(link).await
    }

    /// Acts on `timer`, due at `now` and one the session can act on in its phase: its deadline
    /// moves or goes, or the session faults. An attempt at a session is handed back to be made.
    fn act(&mut self, timer: Timer, now: StdInstant) -> Result<Option<Attempt>, Fault> {
        match timer {
            Timer::GiveUp => {
                let _ = self.give_up(now);
                Err(Fault::Fatal(CallEnd::GaveUp))
            }
            Timer::TakenOut => {
                self.taken_out = None;
                Err(Fault::Fatal(CallEnd::TakenOut))
            }
            Timer::Request => match self.matcher.poll_timeout(now) {
                Some(request) => Err(request_timeout(&mut self.life, request)),
                None => Ok(None),
            },
            Timer::Handshake => {
                let Some((_, kind)) = self.handshake.take() else {
                    return Ok(None);
                };
                let (what, limit) = match kind {
                    Attempt::Resume => ("the resume", RESUME_TIMEOUT),
                    Attempt::Fresh => ("the new session", ESTABLISH_TIMEOUT),
                };
                Err(Fault::Lost(
                    Loss::Unreachable,
                    format!(
                        "{what} was not taken up within {} s of its socket opening",
                        limit.as_secs()
                    ),
                ))
            }
            Timer::Ticket => {
                self.ticket_wait = None;
                Err(Fault::Lost(
                    Loss::Unreachable,
                    format!("no voice ticket within {} s", TICKET_WAIT.as_secs()),
                ))
            }
            Timer::Attempt => Ok(self.next.take().map(|(_, kind)| kind)),
            Timer::Paths => self.check_paths().map(|()| None),
            // The devices look after themselves on a thread of their own.
            Timer::Devices => Ok(None),
            Timer::Call => {
                let effects = self.call.poll();
                self.apply_effects(effects).map(|()| None)
            }
            Timer::SinkRetry => {
                self.media.retry_due(&mut self.matcher);
                Ok(None)
            }
            Timer::Speaking => {
                if let Some(mic) = &mut self.mic {
                    mic.speak(&mut self.matcher, Instant::now(), false);
                }
                Ok(None)
            }
            Timer::RingExpiry => Ok(None),
            Timer::Attenuation => {
                if let Some(bus) = self.attenuation.poll(now) {
                    self.media.set_stream_bus(bus.gain, bus.ramp);
                }
                Ok(None)
            }
            Timer::Share | Timer::Camera | Timer::Lists | Timer::Uplink => {
                self.send(|sending, cx| sending.tick(timer, cx));
                Ok(None)
            }
            Timer::Quality => Ok(None),
        }
    }

    /// Handles an event from the persistent `/ws` event bus while in a call.
    async fn on_bus(&mut self, link: &mut Link, event: BusEvent) -> Result<(), Fault> {
        match event {
            BusEvent::Connected {
                session_id,
                resumed,
            } => {
                info!(%session_id, resumed, "event bus connected");
                self.sending.set_events_up(true);
                self.emit_ui(CallEvent::EventsState {
                    connected: true,
                    resumed: Some(resumed),
                });
                // A fresh event session says first in its Ready whether the backend still lists
                // us in voice; only a resumed session can safely restate flags and wake voice
                // immediately.
                if !resumed {
                    return Ok(());
                }
                self.events_back(link).await
            }
            BusEvent::Ready {
                ready,
                was_resync,
                snapshot: _,
            } => {
                for client in &ready.clients {
                    self.names.insert(client.id.clone(), client.name.clone());
                    self.media
                        .name_member(client.id.clone(), client.name.clone());
                }
                self.refresh_ring_timer(&link.directory);
                self.emit_stream_directory(&link.directory);
                if let Some(vs) = ready.voice_states.iter().find(|vs| vs.client_id == self.me)
                    && (vs.server_mute != self.server_mute || vs.server_deaf != self.server_deaf)
                {
                    self.server_mute = vs.server_mute;
                    self.server_deaf = vs.server_deaf;
                    self.sync_audio_state();
                }
                if was_resync {
                    let target_alive = self
                        .pending_switch
                        .as_ref()
                        .is_some_and(|sw| ready.channels.iter().any(|ch| ch.id == sw.target));
                    // If the channel itself was deleted or hidden from us (and we are not landing
                    // in a pending switch target), end cleanly rather than trying to rejoin.
                    if !ready.channels.iter().any(|ch| ch.id == self.channel) && !target_alive {
                        warn!(
                            channel = %self.channel,
                            "fresh Ready no longer includes our voice channel; leaving"
                        );
                        link.declared = false;
                        return Err(Fault::Fatal(CallEnd::ChannelGone));
                    }
                    let in_voice = ready
                        .voice_states
                        .iter()
                        .find(|vs| vs.client_id == self.me)
                        .and_then(|vs| vs.channel_id.as_ref())
                        .cloned();
                    if let Some(new_ch) = &in_voice
                        && *new_ch != self.channel
                    {
                        self.confirm_channel_move(link, new_ch.clone(), None);
                        return self.events_back(link).await;
                    }
                    if in_voice.as_ref() != Some(&self.channel) {
                        warn!(
                            expected = %self.channel,
                            server = ?in_voice,
                            "fresh Ready dropped our voice membership; re-declaring op 5"
                        );
                        return self.rejoin_after_ready_drop(link).await;
                    }
                    self.taken_out = None;
                    if let Some(sw) = self.pending_switch.take() {
                        self.declared_channel = Some(self.channel.clone());
                        self.emit_ui(CallEvent::Notice(Notice::JoinFailed {
                            channel: sw.target,
                            text: "channel switch was not confirmed before reconnect".into(),
                        }));
                        self.emit_phase(self.current_live_phase());
                    }
                    self.emit_members(&link.directory);
                    return self.events_back(link).await;
                }
                self.emit_members(&link.directory);
                Ok(())
            }
            BusEvent::Frame(frame) => self.on_event(link, &frame).await,
            BusEvent::Reconnecting { attempt, reason } => {
                warn!(attempt, %reason, "event bus reconnecting while call continues");
                self.sending.set_events_up(false);
                self.emit_ui(CallEvent::EventsState {
                    connected: false,
                    resumed: None,
                });
                Ok(())
            }
            BusEvent::Offline => {
                info!("event bus offline");
                self.sending.set_events_up(false);
                self.emit_ui(CallEvent::EventsState {
                    connected: false,
                    resumed: None,
                });
                Ok(())
            }
            BusEvent::SessionExpired(msg) => {
                self.emit_ui(CallEvent::SessionExpired(msg));
                link.declared = false;
                Err(Fault::Fatal(CallEnd::SignedOut))
            }
            BusEvent::UpdateRequired(msg) => {
                self.emit_ui(CallEvent::UpdateRequired(msg.clone()));
                link.declared = false;
                Err(Fault::Fatal(CallEnd::UpdateRequired(msg)))
            }
            BusEvent::ClosedFatal { code, reason } => {
                link.declared = false;
                Err(Fault::Fatal(event_close_call_end(code, reason)))
            }
        }
    }

    /// Re-states call state after the event socket comes back while the backend still has us in
    /// voice: wakes any stalled voice reconnect backoff, re-sends mute/deafen flags without
    /// `channel_id`, and re-asks unanswered stream watch grants.
    async fn events_back(&mut self, link: &mut Link) -> Result<(), Fault> {
        if let Some((at, _)) = &mut self.next {
            let now = StdInstant::now();
            if *at > now {
                info!("event bus restored: waking stalled voice reconnect");
                *at = now;
            }
        }
        self.send_voice_state_update(link).await;
        self.watch_nonces.clear();
        self.media.ask_watches_again(&mut self.matcher);
        self.flush(link).await
    }

    /// Re-declares `op 5` into `self.channel` after a fresh `Ready` reports that the backend no
    /// longer has us in voice, tearing down the stale voice session so the pushed ticket opens a
    /// new one.
    async fn rejoin_after_ready_drop(&mut self, link: &mut Link) -> Result<(), Fault> {
        if let Some(mut voice) = link.voice.take() {
            net::close(&mut voice, Duration::ZERO).await;
        }
        self.handshake = None;
        self.next = None;
        if self.live {
            self.end_session(link, "fresh Ready did not list us in voice")?;
        }
        let nonce = link.nonce();
        link.send_events(events::join_voice(
            &self.channel,
            self.muted,
            self.deafened,
            &nonce,
        ))
        .await
        .map_err(|err| Fault::Lost(Loss::Unreachable, err))?;
        link.declared = true;
        self.ticket_wait = Some((nonce, StdInstant::now() + TICKET_WAIT));
        Ok(())
    }

    /// OS reported network offline: close the event bus and drop the voice socket so resume
    /// recovery begins cleanly when connectivity returns.
    async fn on_network_offline(&mut self, link: &mut Link) -> Result<(), Fault> {
        info!("network offline: closing event bus and voice socket");
        link.events.notify_offline();
        if link.voice.is_some() {
            return Err(Fault::Lost(Loss::Closed(None), "network offline".into()));
        }
        Ok(())
    }

    /// OS reported network online: reconnect `/ws` immediately; on a healthy voice session
    /// restart ICE on all active transports, and on a disconnected one kick immediate retry.
    async fn on_network_online(&mut self, link: &mut Link) -> Result<(), Fault> {
        info!("network online: waking event bus and voice recovery");
        link.events.notify_online();
        let now = StdInstant::now();
        if let Some((at, _)) = &mut self.next {
            *at = now;
        }
        if link.voice.is_some() && !self.matcher.is_detached() && self.matcher.is_ready() {
            let mut restarted = self.media.path().1.request_restart_now(now);
            if let Some(mic) = &mut self.mic {
                restarted |= mic.path().1.request_restart_now(now);
            }
            restarted |= self.send(|sending, cx| sending.restart_paths(cx));
            if restarted {
                return self.flush(link).await;
            }
        }
        Ok(())
    }

    /// OS resumed from sleep: check/refresh tokens, reset stale `/ws` and `/voice` sockets, and
    /// kick immediate recovery.
    async fn on_system_wake(&mut self, link: &mut Link) -> Result<(), Fault> {
        info!("system wake: refreshing session and resetting stale sockets");
        if let Some(guard) = &link.proactive_refresh {
            guard.wake();
        }
        link.events.notify_wake();
        let now = StdInstant::now();
        if let Some((at, _)) = &mut self.next {
            *at = now;
        }
        if link.voice.is_some() {
            return Err(Fault::Lost(
                Loss::Closed(None),
                "system woke from sleep".into(),
            ));
        }
        Ok(())
    }

    /// An event socket frame: a stream's watch granted or refused, our own stream granted or refused,
    /// a new session's ticket, or the backend's word on our voice state.
    async fn on_event(&mut self, link: &mut Link, frame: &EventFrame) -> Result<(), Fault> {
        if self.watch_answer(frame) {
            return self.flush(link).await;
        }
        if self.send(|sending, cx| sending.event_answer(frame, cx)) {
            return self.flush(link).await;
        }
        if frame.op == op::ERROR
            && let Some(sw) = self
                .pending_switch
                .as_ref()
                .filter(|sw| frame.nonce.as_deref() == Some(sw.nonce.as_str()))
                .cloned()
        {
            self.pending_switch = None;
            self.declared_channel = Some(self.channel.clone());
            let message = serde_json::from_value::<ErrorData>(frame.data.clone())
                .map(|err| {
                    if err.message.is_empty() {
                        err.code
                    } else {
                        err.message
                    }
                })
                .unwrap_or_else(|_| frame.data.to_string());
            warn!(target = %sw.target, %message, "channel switch refused; staying in live channel");
            self.emit_ui(CallEvent::Notice(Notice::JoinFailed {
                channel: sw.target,
                text: message,
            }));
            self.emit_phase(self.current_live_phase());
            self.restate_live_channel(link).await;
            return Ok(());
        }
        if let Some((nonce, _)) = &self.ticket_wait {
            let wait = TicketWait {
                join_nonce: nonce,
                ticket_nonce: None,
            };
            match wait
                .step(frame)
                .map_err(|e| Fault::Fatal(CallEnd::Failed(e)))?
            {
                TicketStep::Ticket(ticket) => {
                    self.ticket_wait = None;
                    return self.open_session(link, ticket).await;
                }
                TicketStep::Refused {
                    message,
                    not_in_voice: true,
                    ..
                } => {
                    emit(json!({ "event": "voice_stopped", "reason": message, "leave": false }));
                    link.declared = false;
                    return Err(Fault::Fatal(CallEnd::TakenOut));
                }
                TicketStep::Refused { message, .. } => {
                    self.ticket_wait = None;
                    return Err(Fault::Lost(Loss::Unreachable, message));
                }
                TicketStep::Other => {}
            }
        }
        self.on_dispatch_frame(link, frame)
    }

    /// Processes an event-socket dispatch while in a call: voice state updates (mute/deafen,
    /// server mute/deafen, moderator moves, two-step DM moves), deleted channels, streams, and
    /// DM call rings.
    fn on_dispatch_frame(&mut self, link: &mut Link, frame: &EventFrame) -> Result<(), Fault> {
        if frame.op != op::DISPATCH {
            return on_dispatch_in_voice(frame, &self.me)
                .map_err(|_| Fault::Fatal(CallEnd::TakenOut));
        }
        let Some(ev_name) = frame.event.as_deref() else {
            return Ok(());
        };
        match ev_name {
            "VoiceStateUpdate" => {
                let Ok(update) = serde_json::from_value::<VoiceStateUpdate>(frame.data.clone())
                else {
                    return Ok(());
                };
                let state = update.state;
                let reason = update.reason;
                if state.client_id == self.me {
                    info!(
                        channel = ?state.channel_id.as_ref().map(Snowflake::as_str),
                        connected = state.connected,
                        self_mute = state.self_mute,
                        self_deaf = state.self_deaf,
                        server_mute = state.server_mute,
                        server_deaf = state.server_deaf,
                        reason = ?reason,
                        "the backend's voice state for us"
                    );
                    if state.server_mute != self.server_mute
                        || state.server_deaf != self.server_deaf
                    {
                        self.server_mute = state.server_mute;
                        self.server_deaf = state.server_deaf;
                        self.sync_audio_state();
                    }
                    match state.channel_id {
                        None => {
                            let pending_target = self.pending_switch.as_ref().map(|sw| &sw.target);
                            let pending_is_dm = pending_target
                                .and_then(|id| link.directory.channel(id))
                                .is_some_and(|ch| ch.channel_type == ChannelType::Dm);
                            if is_dm_move_first_half(
                                Some(&self.channel),
                                None,
                                pending_target,
                                pending_is_dm,
                            ) {
                                info!(
                                    from = %self.channel,
                                    to = ?pending_target,
                                    "ignoring first-half null during DM channel move"
                                );
                                return Ok(());
                            }
                            match reason {
                                Some(VoiceStateChangeReason::ChannelDeleted) => {
                                    link.declared = false;
                                    return Err(Fault::Fatal(CallEnd::ChannelGone));
                                }
                                Some(VoiceStateChangeReason::KickedServer) => {
                                    link.declared = false;
                                    return Err(Fault::Fatal(CallEnd::Kicked));
                                }
                                Some(VoiceStateChangeReason::Banned) => {
                                    link.declared = false;
                                    return Err(Fault::Fatal(CallEnd::Banned));
                                }
                                Some(VoiceStateChangeReason::SelfAction) => {
                                    link.declared = false;
                                    return Err(Fault::Fatal(CallEnd::Left));
                                }
                                Some(VoiceStateChangeReason::KickedChannel) => {
                                    link.declared = false;
                                    return Err(Fault::Fatal(CallEnd::TakenOut));
                                }
                                _ => {}
                            }
                            // Wait 3 s for a more specific voice close code (kicked/banned/replaced),
                            // or wait until the active outage finishes if a recovery is running.
                            if self.outage.is_some() {
                                self.taken_out = Some(TakenOutWait::WaitingRecovery);
                            } else if self.taken_out.is_none() {
                                self.taken_out = Some(TakenOutWait::WaitingClose(
                                    StdInstant::now() + TAKEN_OUT_WAIT,
                                ));
                            }
                            return Ok(());
                        }
                        Some(new_ch) if new_ch != self.channel => {
                            info!(from = %self.channel, to = %new_ch, reason = ?reason, "voice channel changed");
                            self.confirm_channel_move(link, new_ch, reason);
                        }
                        Some(_) => {
                            self.taken_out = None;
                            self.emit_members(&link.directory);
                        }
                    }
                } else {
                    if state.channel_id.as_ref() == Some(&self.channel) {
                        let in_call = self.in_call_member_set(&link.directory);
                        let changes = link.directory.settle_outgoing(&in_call, unix_now_ms());
                        link.emit_directory_changes(changes);
                        self.refresh_ring_timer(&link.directory);
                    }
                    self.emit_members(&link.directory);
                }
            }
            "ChannelDeleted" => {
                if let Some(id) = frame.data["id"].as_str().or_else(|| frame.data.as_str())
                    && let Some(sf) = Snowflake::parse(id)
                    && sf == self.channel
                {
                    link.declared = false;
                    return Err(Fault::Fatal(CallEnd::ChannelGone));
                }
            }
            "NewUser" | "ClientModified" => {
                if let Ok(client) = serde_json::from_value::<events::Client>(frame.data.clone()) {
                    self.media
                        .name_member(client.id.clone(), client.name.clone());
                    self.names.insert(client.id, client.name);
                    self.emit_members(&link.directory);
                }
            }
            "StreamStarted" | "StreamEnded" => {
                self.emit_stream_directory(&link.directory);
            }
            "StreamViewersUpdated" => {
                if let Ok(upd) =
                    serde_json::from_value::<events::StreamViewersUpdated>(frame.data.clone())
                    && upd.channel_id == self.channel
                {
                    let viewers = link
                        .directory
                        .snapshot()
                        .streams
                        .get(&upd.stream_key)
                        .map(|s| s.viewers.clone())
                        .unwrap_or_default();
                    self.emit_ui(CallEvent::StreamViewers {
                        stream_key: upd.stream_key,
                        viewers,
                    });
                    self.emit_stream_directory(&link.directory);
                }
            }
            "CallRinging" | "CallRingEnded" => {
                self.refresh_ring_timer(&link.directory);
            }
            _ => debug!(event = ev_name, "dispatch"),
        }
        Ok(())
    }

    /// A voice socket frame.
    async fn on_voice(
        &mut self,
        link: &mut Link,
        text: &str,
        stay: Option<Duration>,
    ) -> Result<(), Fault> {
        self.receive(link, text)?;
        if let Some(ready_at) = self.take_ready()
            && link.stop_at.is_none()
        {
            link.stop_at = stay.map(|stay| ready_at + stay);
        }
        if let Some(events) = self.media.take_events() {
            link.media = Some(events);
        }
        self.flush(link).await
    }

    /// A transport's path changed: one lost for good ends the session, and a restart a dead one
    /// wants goes out with what else is queued.
    async fn paths_changed(&mut self, link: &mut Link) -> Result<(), Fault> {
        self.check_paths()?;
        self.flush(link).await
    }

    /// Ends the session when a media transport's path is lost: never connected, or dead and its
    /// restart failed or refused, or dead too often in a row, or its local address gone. Nothing would be received or sent any more, so a new session takes its place.
    fn check_paths(&self) -> Result<(), Fault> {
        let now = StdInstant::now();
        let lost = self
            .media
            .path_lost(now)
            .map(|(transport, loss)| ("Receive", transport, loss))
            .or_else(|| {
                let mic = self.mic.as_ref()?;
                mic.path_lost(now)
                    .map(|(transport, loss)| ("Send", transport, loss))
            });
        let Some((direction, transport, loss)) = lost else {
            return Ok(());
        };
        warn!(
            direction,
            ?transport,
            reason = loss.as_str(),
            detail = ?loss.detail(),
            "a media path is lost"
        );
        emit(json!({
            "event": "media_path_lost",
            "direction": direction,
            "transport": transport,
            "reason": loss.as_str(),
            "detail": loss.detail(),
        }));
        Err(broken(format!(
            "the {} transport's path is lost ({}{})",
            direction.to_lowercase(),
            loss.as_str(),
            loss.detail()
                .map(|detail| format!(": {detail}"))
                .unwrap_or_default()
        )))
    }

    /// Asks the node for new ICE credentials for each transport whose path died, while a socket
    /// carries the ready session; a restart wanted while it does not waits for the resume.
    fn request_restarts(&mut self) {
        if !self.matcher.is_ready() || self.matcher.is_detached() {
            return;
        }
        ask_restart(&mut self.matcher, "Receive", self.media.path());
        if let Some(mic) = &mut self.mic {
            ask_restart(&mut self.matcher, "Send", mic.path());
        }
    }

    /// Pauses the microphone and reports it not speaking, and has our share and our camera send and
    /// capture nothing more; then closes them and the send transports, then the sinks and the
    /// receive transport on the node while the voice socket is still there, gives our stream back
    /// while the event socket is, and waits up to `CLOSE_WAIT` for each TransportClosed and as long
    /// for the engines; then the sessions, the microphone's kid, and the call's keys.
    ///
    /// During an urgent shutdown leave (`link.is_shutdown_leave()`), op 5 out of voice is sent
    /// FIRST before stopping devices or closing transports and sockets, and every teardown wait
    /// respects `link.shutdown_deadline()`.
    async fn shutdown(&mut self, link: &mut Link) {
        let deadline = link.shutdown_deadline();
        if link.is_shutdown_leave() {
            link.send_leave_first().await;
        }
        // Before anything closes: the microphone sends nothing more, and is not speaking.
        if let Some(mic) = &mut self.mic {
            mic.silence(&mut self.matcher);
        }
        self.send(|sending, cx| sending.silence(cx));
        // The devices stop before the transports close: the capture first, then the playback,
        // which fades out. Stopped off-task so OS audio teardown never stalls heartbeats.
        self.audio.stop_off_task(deadline).await;
        link.device = None;
        let sent = self.send(|sending, cx| sending.shutdown(cx));
        // Counted from here: an engine that has not closed by then is left behind.
        let sent_until = cap_deadline(Instant::now() + CLOSE_WAIT, deadline);
        if link.voice.is_some() && !self.matcher.is_detached() {
            let mut closing = Vec::new();
            if let Some(mic) = &mut self.mic {
                closing.extend(mic.shutdown(&mut self.matcher, &mut self.transports));
            }
            closing.extend(self.media.shutdown(&mut self.matcher, &mut self.transports));
            closing.extend(sent);
            let flushed = match deadline {
                Some(until) => timeout_at(until, self.flush_leaving(link))
                    .await
                    .unwrap_or_else(|_| Err(broken("shutdown flush deadline"))),
                None => self.flush_leaving(link).await,
            };
            match deadline {
                Some(until) => {
                    let _ = timeout_at(until, self.send_stream_requests(link)).await;
                }
                None => self.send_stream_requests(link).await,
            }
            if flushed.is_ok() && !closing.is_empty() {
                self.wait_settled(link, closing, deadline).await;
            }
        } else {
            match deadline {
                Some(until) => {
                    let _ = timeout_at(until, self.send_stream_requests(link)).await;
                }
                None => self.send_stream_requests(link).await,
            }
        }
        self.wait_sent(sent_until).await;
        if let Some(mic) = &mut self.mic {
            mic.close(&mut self.call);
            info!("sending stopped");
        }
        link.media = None;
        link.mic = None;
        let _ = self.media.close();
        self.call.leave();
        let store = self.settings_store.clone();
        let flush_work = off_task("settings-flush", move || store.flush());
        match deadline {
            Some(until) => {
                let _ = timeout_at(until, flush_work).await;
            }
            None => {
                let _ = flush_work.await;
            }
        }
        info!("receiving stopped");
    }

    /// Waits until what our share and our camera were sent with is closed, or `until`. Nothing to
    /// wait for in a stay that sent neither.
    async fn wait_sent(&mut self, until: Instant) {
        /// How often it is looked at: a capture's end is told by nobody.
        const LOOK_EVERY: Duration = Duration::from_millis(5);
        while !self.sending.is_over() && Instant::now() < until {
            let look = until.min(Instant::now() + LOOK_EVERY);
            if let Ok(news) = timeout_at(look, self.sending.next()).await {
                self.send(|sending, cx| sending.input(news, cx));
            }
        }
        if !self.sending.is_over() {
            warn!("what the share or the camera was sent with does not close: it is left behind");
        }
        self.send(|sending, cx| sending.end(cx));
    }

    /// Reads the voice socket until every one of `tickets` settles, it closes, or `CLOSE_WAIT`
    /// (capped by `budget` during shutdown) passes.
    async fn wait_settled(
        &mut self,
        link: &mut Link,
        mut tickets: Vec<Ticket>,
        budget: Option<Instant>,
    ) {
        let deadline = cap_deadline(Instant::now() + CLOSE_WAIT, budget);
        let Some(voice) = link.voice.as_mut() else {
            return;
        };
        loop {
            let text = match timeout_at(deadline, net::receive(voice)).await {
                Ok(Ok(Incoming::Text(text))) => text,
                Err(_) => {
                    debug!("a transport's close was not answered in time");
                    return;
                }
                Ok(_) => return,
            };
            let Ok(frame) = decode_frame(&text) else {
                continue;
            };
            self.matcher.handle(&frame.message);
            for settled in self.matcher.take_settled() {
                if let Outcome::Answered(ServerMessage::TransportClosed { transport }) =
                    &settled.outcome
                {
                    self.transports.mark_closed_by_id(*transport);
                }
                if tickets.contains(&settled.ticket) {
                    tickets.retain(|ticket| *ticket != settled.ticket);
                    info!(?settled.outcome, "transport closed");
                }
            }
            if tickets.is_empty() {
                return;
            }
        }
    }

    /// Sends what the session has queued, while a socket carries it. While the session waits
    /// for a resume, its frames stay queued in the matcher. A write that fails loses the socket.
    async fn flush(&mut self, link: &mut Link) -> Result<(), Fault> {
        self.flush_with(link, true).await
    }

    /// `flush` while leaving: the sends that close our sinks and transport go out even after the
    /// Ctrl-C that started the leave, each within `net::SEND_TIMEOUT`.
    async fn flush_leaving(&mut self, link: &mut Link) -> Result<(), Fault> {
        self.flush_with(link, false).await
    }

    async fn flush_with(&mut self, link: &mut Link, interruptible: bool) -> Result<(), Fault> {
        // The event socket carries these whatever the voice socket is doing.
        self.send_watch_requests(link).await?;
        if link.voice.is_none() || self.matcher.is_detached() {
            return Ok(());
        }
        // While in the channel: the microphone begins once it may, and reports its speaking.
        if interruptible && let Some(mic) = &mut self.mic {
            let call = &mut self.call;
            let transports = &mut self.transports;
            mic.begin(&mut self.matcher, transports, || call.register_engine())
                .map_err(broken)?;
            mic.speak(&mut self.matcher, Instant::now(), false);
            if let Some(events) = mic.take_events() {
                link.mic = Some(events);
            }
        }
        // While in the channel: a dead path asks for its restart; a refused one is lost.
        if interruptible {
            self.request_restarts();
            self.check_paths()?;
            self.media.flush_recovery_key_frames(&mut self.matcher);
        }
        let _ = self.sending.take_unsent();
        for request in self.matcher.take_outgoing() {
            debug!(request = request.name(), "voice request");
            link.send_voice(request.to_json(), interruptible)
                .await
                .map_err(|error| Fault::Lost(Loss::Closed(None), error))?;
        }
        if let Some(line) = self.call.status_line() {
            emit(line);
            self.emit_ui(CallEvent::E2eeStatus(self.call.status()));
        }
        Ok(())
    }

    /// Sends on the event socket what the sinks ask of the backend, as the Electron client sends
    /// it: the grant to watch a stream (op 9, with a nonce its answer echoes), or its giving back
    /// (op 10, which nothing answers).
    async fn send_watch_requests(&mut self, link: &mut Link) -> Result<(), Fault> {
        for request in self.media.take_watch_requests() {
            match request {
                WatchRequest::Watch(key) => {
                    let nonce = link.nonce();
                    if let Err(err) = link.send_events(events::watch_stream(&key, &nonce)).await {
                        warn!(stream_key = %key, %err, "op 9 watch request deferred while event bus is down");
                        continue;
                    }
                    info!(stream_key = %key, %nonce, "asking to watch the stream (op 9)");
                    emit(json!({ "event": "stream_watch_asked", "stream_key": key }));
                    self.watch_nonces.insert(nonce, key);
                }
                WatchRequest::StopWatching(key) => {
                    if let Err(err) = link.send_events(events::stop_watching_stream(&key)).await {
                        warn!(stream_key = %key, %err, "op 10 stop-watch dropped while event bus is down");
                        continue;
                    }
                    info!(stream_key = %key, "giving the stream's watch back (op 10)");
                    emit(json!({ "event": "stream_watch_given_back", "stream_key": key }));
                }
            }
        }
        Ok(())
    }

    /// An answer to an op 9: the grant (op 13), or its refusal (op 0 with an op 9's nonce of this
    /// session), handed to the sinks. An op 13 no op 9 of this session waits for is handed on
    /// too, as the Electron client takes one: kept if its stream is wanted, given back if not.
    /// False for any other frame.
    fn watch_answer(&mut self, frame: &EventFrame) -> bool {
        let asked = frame
            .nonce
            .as_ref()
            .and_then(|nonce| self.watch_nonces.remove(nonce));
        match (frame.op, asked) {
            (op::STREAM_WATCHING, _) => {
                match serde_json::from_value::<StreamWatching>(frame.data.clone()) {
                    Ok(watching) => self
                        .media
                        .watch_granted(&watching.stream_key, &mut self.matcher),
                    Err(error) => warn!(data = %frame.data, "op 13 does not read: {error}"),
                }
                true
            }
            (op::ERROR, Some(key)) => {
                let (code, message) = serde_json::from_value::<ErrorData>(frame.data.clone())
                    .map_or_else(
                        |_| ("unreadable".to_string(), frame.data.to_string()),
                        |error| (error.code, error.message),
                    );
                self.media.watch_refused(&key, &code, &message);
                true
            }
            (_, Some(key)) => {
                // Not an answer after all: the op 9 still waits for one.
                if let Some(nonce) = frame.nonce.clone() {
                    self.watch_nonces.insert(nonce, key);
                }
                false
            }
            (_, None) => false,
        }
    }

    fn take_ready(&mut self) -> Option<Instant> {
        if self.matcher.is_ready() {
            return self.ready_at.take();
        }
        None
    }

    fn receive(&mut self, link: &mut Link, text: &str) -> Result<(), Fault> {
        let frame = decode_frame(text)
            .map_err(|error| Fault::Lost(Loss::Untrusted, format!("voice frame: {error}")))?;
        let verdict = self
            .life
            .frame(&frame, &mut self.matcher)
            .map_err(|error| Fault::Lost(Loss::Untrusted, error.to_string()))?;
        match verdict {
            // The resume token is a credential: neither printed nor logged.
            Verdict::Started(id) => {
                info!(session = %id, "voice session started");
                emit(json!({
                    "event": "session",
                    "session_id": id,
                    "client_id": self.me,
                    "channel_id": self.channel,
                    "session": self.sessions,
                }));
                return Ok(());
            }
            Verdict::Resumed => {
                info!(session = ?self.life.id(), last_seq = self.life.last_seq(), "resumed: replaying what was missed");
                self.replayed = 0;
                return Ok(());
            }
            Verdict::Duplicate => {
                debug!(seq = ?frame.seq, "duplicate voice frame skipped");
                return Ok(());
            }
            Verdict::Message => {}
        }
        if self.life.is_resuming() {
            self.replayed += 1;
        }
        match self.matcher.handle(&frame.message) {
            Handled::Unexpected(error) => {
                return Err(Fault::Lost(Loss::Untrusted, error.to_string()));
            }
            Handled::Event => self.apply(link, &frame.message)?,
            Handled::Answer => {}
        }
        for settled in self.matcher.take_settled() {
            if let Outcome::Answered(ServerMessage::TransportClosed { transport }) =
                &settled.outcome
            {
                self.transports.mark_closed_by_id(*transport);
            }
            if self.life.settled(&settled) {
                self.resumed()?;
            } else if Some(settled.ticket) == self.identify {
                self.on_identified(settled.outcome)?;
            } else if Some(settled.ticket) == self.capabilities {
                self.on_capabilities(settled.outcome)?;
            } else if let Some(mic) = &mut self.mic
                && mic
                    .settled(&settled, &mut self.matcher, &mut self.transports)
                    .map_err(broken)?
            {
                // The microphone's own request, taken. Report any non-fatal profile swap failure.
                if let Some(err) = mic.take_profile_error() {
                    let reverted = mic.profile();
                    self.mic_profile = reverted;
                    let mut mic_settings = self.settings.audio.to_capture_settings();
                    mic_settings.profile = reverted;
                    self.audio.set_settings(mic_settings);
                    self.settings.audio.apply_capture_settings(mic_settings);
                    self.persist_settings();
                    self.emit_ui(CallEvent::Notice(Notice::HiFiFailed(err)));
                }
            } else if self.send(|sending, cx| sending.settled(&settled, cx)) {
                // The share's or the camera's.
            } else if !self
                .media
                .settled(
                    &settled,
                    &mut self.matcher,
                    &mut self.transports,
                    &self.names,
                )
                .map_err(broken)?
            {
                match self.call.settled(settled.ticket, &settled.outcome) {
                    Some(effects) => self.apply_effects(effects)?,
                    None => {
                        debug!(request = settled.request, outcome = ?settled.outcome, "settled")
                    }
                }
            }
        }
        Ok(())
    }

    /// The resume's Sync came back: every request the node got before the drop is answered,
    /// what it never got has gone out again, and the replay is applied. The member hears of it
    /// (a member waiting for keys sends a fresh key package), the speaking state the node
    /// cleared while it held the session goes out again, and every wanted source has a sink.
    /// The outage is over once the media flows too (`settle_outage`).
    fn resumed(&mut self) -> Result<(), Fault> {
        self.handshake = None;
        self.recovery.attached();
        if let Some(outage) = &mut self.outage {
            outage.how = Some("resumed");
        }
        let effects = self.call.resume();
        self.apply_effects(effects)?;
        if let Some(mic) = &mut self.mic {
            mic.speak(&mut self.matcher, Instant::now(), true);
        }
        self.media.ensure(&mut self.matcher);
        self.send(|sending, cx| sending.attached(cx));
        info!(replayed = self.replayed, "voice session resumed");
        Ok(())
    }

    /// What the call's member asks for: its group requests sent with a Sync behind each, its
    /// keys handed to the receiving session. A fatal failure ends the stay, as the Electron
    /// client ends voice when encryption fails: E2EE is mandatory.
    fn apply_effects(&mut self, effects: Vec<Effect>) -> Result<(), Fault> {
        for effect in effects {
            match effect {
                Effect::Send(request) => {
                    match self.matcher.request_synced(Request::Group(request.clone())) {
                        Ok(ticket) => self.call.sent(ticket, request),
                        // The member hears of the resume and sends again what it still needs.
                        Err(MatcherError::Detached(_)) => {
                            debug!("a group request while the socket is down: not sent")
                        }
                        Err(error) => return Err(broken(format!("group request: {error}"))),
                    }
                }
                Effect::Key(change) => self.media.key(change),
                Effect::SendingKey(key) => {
                    self.send(|sending, cx| sending.sending_key(key.as_ref(), cx));
                    if let Some(mic) = &mut self.mic {
                        mic.sending_key(key);
                    }
                }
                Effect::MediaReady(ready) => {
                    self.send(|sending, cx| sending.media_ready(ready, cx));
                    if let Some(mic) = &mut self.mic {
                        mic.media_ready(ready);
                    }
                    self.media
                        .set_media_ready(self.video_ready(), &mut self.matcher);
                }
                Effect::SendKeyFrames => {
                    emit(json!({ "event": "e2ee_send_keyframes" }));
                    self.emit_ui(CallEvent::SendKeyFramesRequested);
                    self.send(|sending, cx| sending.send_key_frames(cx));
                }
                Effect::Fatal(fatal) => {
                    warn!(reason = %fatal.reason, detail = %fatal.detail, "encryption failed");
                    emit(json!({
                        "event": "e2ee_fatal",
                        "reason": fatal.reason.as_str(),
                        "detail": fatal.detail,
                    }));
                    return Err(Fault::Fatal(CallEnd::Encryption(format!(
                        "the call's encryption failed ({}): {}",
                        fatal.reason, fatal.detail
                    ))));
                }
            }
        }
        Ok(())
    }

    /// Identify's answer, RoutingParams: what the router offers, and so what we can receive.
    fn on_identified(&mut self, outcome: Outcome) -> Result<(), Fault> {
        let Outcome::Answered(ServerMessage::RoutingParams {
            router_capabilities,
        }) = outcome
        else {
            return Err(broken(format!(
                "Identify ended without RoutingParams: {outcome:?}"
            )));
        };
        let mut capabilities = opus_receive_capabilities(&router_capabilities)
            .map_err(|error| Fault::Fatal(CallEnd::Failed(error.to_string())))?;
        let video = self.watch.receives();
        let set = video
            .then(|| video_caps::stated_set(self.watch.capture.is_some(), self.decodes.as_ref()));
        if let Some(set) = &set {
            capabilities = video_caps::with_video_set(capabilities, &router_capabilities, set);
        }
        if let Some(mic) = &mut self.mic {
            mic.set_router_capabilities(router_capabilities.clone());
        }
        self.send(|sending, cx| sending.set_router_capabilities(&router_capabilities, cx));
        self.media.set_router_capabilities(router_capabilities);
        let e2ee_formats = pylon_voice_e2ee::supported_formats();
        info!(
            codecs = capabilities["codecs"].as_array().map_or(0, Vec::len),
            header_extensions = capabilities["headerExtensions"].as_array().map_or(0, Vec::len),
            ?e2ee_formats,
            video = ?set,
            "sending SetCapabilities"
        );
        debug!(%capabilities, "SetCapabilities capabilities");
        self.capabilities = Some(
            self.matcher
                .request(Request::SetCapabilities {
                    capabilities,
                    e2ee_formats,
                })
                .map_err(|error| broken(error.to_string()))?,
        );
        Ok(())
    }

    /// SetCapabilities' answer, the first Channel snapshot: the session is ready. An outage is
    /// over once its media flows too (`settle_outage`).
    fn on_capabilities(&mut self, outcome: Outcome) -> Result<(), Fault> {
        match outcome {
            Outcome::Answered(ServerMessage::Channel(_)) => {
                let now = Instant::now();
                self.ready_at = Some(now);
                self.became_ready = Some(now);
                self.handshake = None;
                info!("voice session ready");
                self.recovery.attached();
                if let Some(outage) = &mut self.outage {
                    outage.how = Some("fresh");
                }
                self.send(|sending, cx| sending.attached(cx));
                Ok(())
            }
            Outcome::Failed(error) if error.update_required() => {
                Err(Fault::Fatal(CallEnd::UpdateRequired(format!(
                    "the node's E2EE frame format is not in {:?}: update required ({error})",
                    pylon_voice_e2ee::supported_formats()
                ))))
            }
            other => Err(broken(format!("SetCapabilities failed: {other:?}"))),
        }
    }

    fn emit_ui(&self, event: CallEvent) {
        if let Some(sink) = &self.ui_events {
            sink(event);
        }
    }

    pub(super) fn emit_members(&self, directory: &Directory) {
        let Some(sink) = &self.ui_events else {
            return;
        };
        let list = std::iter::once(&self.me)
            .chain(self.state.clients.iter())
            .map(|id| {
                let is_me = id == &self.me;
                let vs = directory.voice_state(id);
                MemberSummary {
                    client_id: id.as_str().to_string(),
                    display_name: self
                        .names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| id.as_str().to_string()),
                    muted: if is_me {
                        self.muted
                    } else {
                        vs.is_some_and(|v| v.self_mute)
                    },
                    deafened: if is_me {
                        self.deafened
                    } else {
                        vs.is_some_and(|v| v.self_deaf)
                    },
                    server_muted: if is_me {
                        self.server_mute
                    } else {
                        vs.is_some_and(|v| v.server_mute)
                    },
                    server_deafened: if is_me {
                        self.server_deaf
                    } else {
                        vs.is_some_and(|v| v.server_deaf)
                    },
                    speaking: self.state.speakers.contains(id),
                }
            })
            .collect();
        sink(CallEvent::Members(list));
    }

    /// Everyone in the channel, us first.
    fn members(&self) -> Value {
        let ids = std::iter::once(&self.me).chain(self.state.clients.iter());
        Value::Array(
            ids.map(|id| json!({ "id": id, "name": self.names.get(id) }))
                .collect(),
        )
    }

    fn named(&self, ids: &[Snowflake]) -> Value {
        Value::Array(
            ids.iter()
                .map(|id| json!({ "id": id, "name": self.names.get(id) }))
                .collect(),
        )
    }

    /// An event: kept in the channel state, and handed to the call and the sinks; the snapshot
    /// and membership changes printed.
    fn apply(&mut self, link: &mut Link, message: &ServerMessage) -> Result<(), Fault> {
        match message {
            ServerMessage::Channel(snapshot) => self.apply_snapshot(link, snapshot)?,
            ServerMessage::ClientsJoined { clients } => {
                let joined = self.state.add_clients(clients);
                if !joined.is_empty() {
                    emit(json!({
                        "event": "clients_joined",
                        "channel_id": self.state.channel_id,
                        "clients": self.named(&joined),
                        "members": self.members(),
                    }));
                    self.emit_members(&link.directory);
                }
            }
            ServerMessage::ClientsLeft { clients } => {
                let left = self.state.remove_clients(clients);
                if !left.is_empty() {
                    emit(json!({
                        "event": "clients_left",
                        "channel_id": self.state.channel_id,
                        "clients": self.named(&left),
                        "members": self.members(),
                    }));
                    self.emit_members(&link.directory);
                }
                self.media.members_left(&left, &mut self.matcher);
            }
            ServerMessage::SourcesAdded { sources } => {
                let added = self.state.add_sources(sources);
                for source in &added {
                    info!(node = %source.node, owner = %source.owner, kind = ?source.kind, "source added");
                }
                self.media.sources_added(&added, &mut self.matcher);
            }
            ServerMessage::SourcesRemoved { nodes } => {
                let removed = self.state.remove_sources(nodes);
                for source in &removed {
                    info!(node = %source.node, "source removed");
                }
                self.media.sources_removed(&removed, &mut self.matcher);
            }
            ServerMessage::SourceReplaced { old, new } => {
                let replacement = self.state.replace_source(old, Some(new));
                info!(%old, new = %new.node, "source replaced");
                match (replacement.removed, replacement.added) {
                    (Some(_), Some(added)) => {
                        self.media.source_replaced(old, &added, &mut self.matcher);
                    }
                    (Some(removed), None) => {
                        self.media.sources_removed(&[removed], &mut self.matcher);
                    }
                    (None, Some(added)) => {
                        self.media.sources_added(&[added], &mut self.matcher);
                    }
                    (None, None) => {}
                }
            }
            ServerMessage::SourceUpdated { source } => {
                if let Some(updated) = self.state.update_source(source) {
                    self.media.source_updated(&updated);
                    self.emit_ui(CallEvent::SourcePaused {
                        node: updated.node,
                        owner: updated.owner,
                        paused: updated.paused,
                    });
                }
            }
            ServerMessage::Codecs { codecs } => {
                self.state.set_codecs(Some(codecs.clone()));
                self.send(|sending, cx| sending.set_codecs(Some(codecs), cx));
                self.emit_ui(CallEvent::ChannelCodecs(codecs.clone()));
            }
            ServerMessage::Speakers { speakers } => {
                let diff = self.state.set_speakers(speakers);
                debug!(started = ?diff.started, stopped = ?diff.stopped, "speakers");
                if !diff.started.is_empty() || !diff.stopped.is_empty() {
                    self.emit_ui(CallEvent::Speaking(
                        self.state
                            .speakers
                            .iter()
                            .map(|id| id.as_str().to_string())
                            .collect(),
                    ));
                    self.emit_members(&link.directory);
                }
            }
            ServerMessage::Group(event) => {
                debug!(event = ?event, "group event");
                let effects = self.call.event(event);
                if let Some(regroup) = self.regrouping {
                    let in_group = self.call.status().epoch.is_some();
                    self.regrouping = regroup.after(event, in_group);
                }
                self.apply_effects(effects)?;
                // After the keys that came with it.
                self.media
                    .set_media_ready(self.video_ready(), &mut self.matcher);
            }
            ServerMessage::Closed { nodes } => {
                debug!(?nodes, "closed");
                if let Some(mic) = &mut self.mic {
                    mic.closed(nodes).map_err(broken)?;
                }
                self.send(|sending, cx| sending.closed(nodes, cx));
                self.media.closed(nodes, &mut self.matcher);
            }
            ServerMessage::Error(error) => return unclaimed(error),
            // Which layers the node forwards on a sink: said for the watched video sinks.
            ServerMessage::SinkLayers { node, layers } => emit(json!({
                "event": "sink_layers",
                "node": node,
                "spatial": layers.map(|l| l.spatial),
                "temporal": layers.and_then(|l| l.temporal),
            })),
            other => warn!(message = other.name(), "voice message not handled"),
        }
        Ok(())
    }

    /// A Channel snapshot. The session's first one starts the receive transport and joins the
    /// call's group; one in another channel (a move) joins that channel's group. Each is a new
    /// membership on the node, which needs its own key package. A resync of the same channel
    /// comes with a Group Rejoin instead.
    fn apply_snapshot(&mut self, link: &mut Link, snapshot: &ChannelSnapshot) -> Result<(), Fault> {
        let first = !self.state.has_snapshot;
        let previous = self.state.channel_id.clone();
        let diff = self.state.apply_snapshot(snapshot);
        let moved = previous.is_some_and(|previous| previous != snapshot.channel_id);
        if moved && snapshot.channel_id != self.channel {
            self.confirm_channel_move(link, snapshot.channel_id.clone(), None);
        }
        info!(
            channel = %snapshot.channel_id,
            clients = snapshot.clients.len(),
            sources = diff.added.len(),
            codecs = ?snapshot.codecs,
            group = ?snapshot.group,
            moved,
            "channel snapshot"
        );
        emit(json!({
            "event": "channel",
            "channel_id": snapshot.channel_id,
            "members": self.members(),
        }));
        if let Some(codecs) = &snapshot.codecs {
            self.emit_ui(CallEvent::ChannelCodecs(codecs.clone()));
        }
        self.emit_ui(CallEvent::Speaking(
            self.state
                .speakers
                .iter()
                .map(|id| id.as_str().to_string())
                .collect(),
        ));
        self.emit_members(&link.directory);
        if first {
            // The transport first, so the node has it before any key reaches us.
            self.media
                .start(&mut self.matcher, &mut self.transports)
                .map_err(broken)?;
        }
        // A move ends what we send before the new channel's group takes its keys.
        let channel = self.channel.clone();
        self.send(|sending, cx| {
            sending.set_channel(&channel, cx);
            sending.set_codecs(snapshot.codecs.as_ref(), cx);
        });
        if first || moved {
            let effects = self.call.join(snapshot.group.as_ref(), moved);
            self.apply_effects(effects)?;
        }
        self.media.snapshot_seen();
        self.media.sources_removed(&diff.removed, &mut self.matcher);
        self.media.sources_added(&diff.added, &mut self.matcher);
        self.media.ensure(&mut self.matcher);
        Ok(())
    }

    /// The voice socket closed under us: say how, and when against the session's start.
    fn closed(&self, close: Option<(u16, String)>) -> String {
        let after = self.became_ready.map(|at| at.elapsed());
        let (code, reason) = close.clone().unzip();
        let class = classify_close(Socket::Voice, code);
        emit(json!({
            "event": "voice_closed",
            "code": code,
            "reason": reason,
            "action": format!("{:?}", class.action),
            "seconds_after_ready": after.map(|after| after.as_secs_f64()),
        }));
        format!(
            "the voice socket closed: {}{}",
            describe_close(Socket::Voice, close),
            after
                .map(|after| format!(
                    ", {:.1} s after the session became ready",
                    after.as_secs_f64()
                ))
                .unwrap_or_default()
        )
    }
}

/// A refusal no request claimed: said on stdout whatever it names. One on the session means the
/// node refused something of ours that nothing can be told apart by (an id or a state it does not
/// agree with), so the session can't be trusted any more and a new one takes its place. One on a
/// transport, source or sink belongs to a request sent and forgotten (a Close), and changes
/// nothing.
fn unclaimed(error: &pylon_voice_signal::RequestError) -> Result<(), Fault> {
    let session = error.object == ErrorObject::Session;
    warn!(
        object = %error.object, code = %error.code, message = %error.message,
        "a voice request failed and no request claims it"
    );
    emit(json!({
        "event": "voice_request_error",
        "claimed": false,
        "object": error.object.to_string(),
        "code": error.code.to_string(),
        "message": error.message,
        "ends_session": session,
    }));
    if session {
        return Err(Fault::Lost(
            Loss::Untrusted,
            format!(
                "the node refused a request on the session that no request claims: {} ({})",
                error.code, error.message
            ),
        ));
    }
    Ok(())
}

/// Sends RestartIce for `transport` going `direction` if its path wants one. A request the
/// matcher refuses (the session closing) is a refused restart.
fn ask_restart(
    matcher: &mut RequestMatcher,
    direction: &str,
    (transport, watch): (Option<LocalId>, &mut PathWatch),
) {
    let Some(transport) = transport else {
        return;
    };
    if !watch.wants_restart(true) {
        return;
    }
    match matcher.request(Request::RestartIce { transport }) {
        Ok(ticket) => {
            watch.asked(ticket);
            let since = watch.dead_since();
            info!(direction, %transport, "the path is dead: restarting ICE");
            emit(json!({
                "event": "media_restart_asked",
                "direction": direction,
                "transport": transport,
                "ms_since_dead": since.map(|since| ms_between(since, StdInstant::now())),
            }));
        }
        Err(error) => watch.refused(format!("RestartIce not sent: {error}")),
    }
}

/// The `CallEnd` inside a fault, for a step that can only end the stay.
fn fault_end(fault: Fault) -> CallEnd {
    match fault {
        Fault::Fatal(end) => end,
        Fault::Lost(_, reason) => CallEnd::Failed(reason),
    }
}

impl Link {
    pub(crate) fn new(
        events: EventBus,
        proactive_refresh: Option<ProactiveRefreshGuard>,
        directory: Directory,
        commands: Commands,
    ) -> Self {
        let (call_interrupt_tx, interrupt) = watch::channel(false);
        Self {
            events,
            proactive_refresh,
            directory,
            current_channel: None,
            on_directory: None,
            on_rings: None,
            on_voice_transition: None,
            on_link_state: None,
            bus_terminal: None,
            ui_events: None,
            voice: None,
            voice_heard: Heard::now(),
            media: None,
            mic: None,
            device: None,
            speaking: None,
            last_speaking: (false, false),
            commands,
            orders: None,
            interrupt,
            call_interrupt_tx,
            shutdown_deadline: Arc::new(Mutex::new(None)),
            pending_leave_nonce: None,
            external_interrupt: None,
            stop_at: None,
            nonces: 0,
            declared: false,
        }
    }

    pub(crate) fn set_external_interrupt(&mut self, rx: watch::Receiver<bool>) {
        self.external_interrupt = Some(rx);
    }

    pub(crate) fn set_directory_sink(&mut self, sink: Option<DirectorySink>) {
        self.on_directory = sink;
    }

    pub(crate) fn set_rings_sink(&mut self, sink: Option<RingsSink>) {
        self.on_rings = sink;
    }

    pub(crate) fn set_voice_transition_sink(&mut self, sink: Option<VoiceTransitionSink>) {
        self.on_voice_transition = sink;
    }

    pub(crate) fn set_link_state_sink(&mut self, sink: Option<LinkStateSink>) {
        self.on_link_state = sink;
    }

    pub(crate) fn set_ui_events(&mut self, sink: Option<CallEventSink>) {
        self.ui_events = sink;
    }

    /// Replaces the per-call interrupt watch with a fresh unsignalled channel and returns a
    /// `CallCancel` handle for cancelling a join/connect or requesting a bounded shutdown leave.
    pub(crate) fn reset_call_controls(&mut self) -> CallCancel {
        let (tx, rx) = watch::channel(false);
        self.call_interrupt_tx = tx.clone();
        self.interrupt = rx;
        self.pending_leave_nonce = None;
        *self
            .shutdown_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        CallCancel {
            interrupt: tx,
            shutdown_deadline: Arc::clone(&self.shutdown_deadline),
        }
    }

    /// Replaces the per-call interrupt watch with a fresh unsignalled channel and returns its
    /// sender so `Leave` or `Shutdown` can cancel an in-flight join or connect wait immediately.
    #[cfg(test)]
    pub(crate) fn reset_call_interrupt(&mut self) -> watch::Sender<bool> {
        self.reset_call_controls().interrupt
    }

    pub(crate) fn is_shutdown_leave(&self) -> bool {
        *self.interrupt.borrow() || self.shutdown_deadline().is_some()
    }

    pub(crate) fn shutdown_deadline(&self) -> Option<Instant> {
        *self
            .shutdown_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Sends op 5 (`channel_id: null`) ahead of transport and socket teardown so the backend
    /// learns we left even if voice or transport closes stall on a dead link.
    pub(crate) async fn send_leave_first(&mut self) {
        if !self.declared || self.pending_leave_nonce.is_some() {
            return;
        }
        self.declared = false;
        let nonce = self.nonce();
        let deadline = self.shutdown_deadline();
        let send = self.events.send(events::leave_voice(&nonce));
        let sent = match deadline {
            Some(until) => match timeout_at(until, send).await {
                Ok(res) => res,
                Err(_) => Err("shutdown budget elapsed before op 5 leave sent".into()),
            },
            None => send.await,
        };
        match sent {
            Ok(()) => {
                self.pending_leave_nonce = Some(nonce);
            }
            Err(error) => {
                warn!("could not send early op 5 leave: {error}");
            }
        }
    }

    /// Single bus intake used across idle, `ready`, `wait_ticket`, in-call, and `leave`:
    /// applies every `Ready` and dispatch frame into `self.directory` and notifies registered
    /// directory/ring/link-state sinks before any caller inspects the event.
    pub(crate) fn intake_bus_event(&mut self, event: &BusEvent) {
        match event {
            BusEvent::Connected { .. } => {
                if let Some(sink) = &self.on_link_state {
                    sink(EventLink::Connected);
                }
                return;
            }
            BusEvent::Reconnecting { attempt, .. } => {
                if let Some(sink) = &self.on_link_state {
                    sink(EventLink::Reconnecting { attempt: *attempt });
                }
                return;
            }
            BusEvent::Offline => {
                if let Some(sink) = &self.on_link_state {
                    sink(EventLink::Offline);
                }
                return;
            }
            BusEvent::SessionExpired(msg) => {
                self.bus_terminal = Some(BusTerminal::SessionExpired(msg.clone()));
                return;
            }
            BusEvent::UpdateRequired(msg) => {
                self.bus_terminal = Some(BusTerminal::UpdateRequired(msg.clone()));
                return;
            }
            BusEvent::ClosedFatal { code, reason } => {
                self.bus_terminal = Some(BusTerminal::ClosedFatal {
                    code: *code,
                    reason: reason.clone(),
                });
                return;
            }
            _ => {}
        }
        let changes = match event {
            BusEvent::Ready {
                ready, snapshot, ..
            } => self.directory.apply_ready(
                ready,
                (**snapshot).clone(),
                unix_now_ms(),
                self.current_channel.as_ref(),
            ),
            BusEvent::Frame(frame) if frame.op == op::DISPATCH => {
                let Some(ev_name) = frame.event.as_deref() else {
                    return;
                };
                self.directory.apply_dispatch(
                    ev_name,
                    &frame.data,
                    unix_now_ms(),
                    self.current_channel.as_ref(),
                )
            }
            _ => return,
        };
        self.emit_directory_changes(changes);
    }

    /// Delivers directory and ring slice updates produced by `Directory` mutations.
    pub(crate) fn emit_directory_changes(&self, changes: DirectoryChanges) {
        if let Some(transition) = changes.voice_transition
            && let Some(sink) = &self.on_voice_transition
        {
            sink(transition);
        }
        if changes.directory_changed
            && let Some(sink) = &self.on_directory
        {
            sink(self.directory.build());
        }
        if changes.rings_changed
            && let Some(sink) = &self.on_rings
        {
            sink(self.directory.build_rings());
        }
        if let Some(sink) = &self.ui_events {
            for note in changes.ring_notes {
                sink(CallEvent::RingEvent(note));
            }
        }
    }

    /// Receives the next event from the bus and applies it through `intake_bus_event`.
    /// Used while idle outside a call and while waiting for leave confirmation.
    pub(crate) async fn next_bus_event(&mut self) -> Option<BusEvent> {
        let event = self.events.recv().await?;
        self.intake_bus_event(&event);
        Some(event)
    }

    fn nonce(&mut self) -> String {
        self.nonces += 1;
        format!("c-{}", self.nonces)
    }

    /// Sends on the event socket within `net::SEND_TIMEOUT`. An interrupt abandons the send, and
    /// the session stops on it at its next turn, so a peer that stopped reading cannot swallow it.
    async fn send_events(&mut self, text: String) -> Result<(), String> {
        let send = self.events.send(text);
        let interrupt = &mut self.interrupt;
        let external = &mut self.external_interrupt;
        tokio::select! {
            biased;
            () = interrupted_any(interrupt, external) => Ok(()),
            res = send => res,
        }
    }

    /// Sends on the voice socket within `net::SEND_TIMEOUT`; `interruptible` as `send_events`.
    async fn send_voice(&mut self, text: String, interruptible: bool) -> Result<(), String> {
        let voice = self.voice.as_mut().ok_or("no voice socket")?;
        let send = net::send_text(voice, text);
        if !interruptible {
            return send.await;
        }
        let interrupt = &mut self.interrupt;
        let external = &mut self.external_interrupt;
        tokio::select! {
            biased;
            () = interrupted_any(interrupt, external) => Ok(()),
            res = send => res,
        }
    }

    /// `work`'s result, unless a per-call interrupt (`Leave` / `Shutdown`), Ctrl-C, `--for` or
    /// the host's `Leave` comes first (the loop stops on each at its next turn), or the outage's
    /// give-up. The host's other commands are kept.
    async fn until_stopped<T>(
        &mut self,
        work: impl Future<Output = T>,
        give_up: Option<StdInstant>,
    ) -> Awaited<T> {
        let stop_at = self.stop_at;
        let interrupt = &mut self.interrupt;
        let external = &mut self.external_interrupt;
        let commands = &mut self.commands;
        tokio::select! {
            biased;
            () = interrupted_any(interrupt, external) => Awaited::Stopped,
            () = sleep_until_some(stop_at) => Awaited::Stopped,
            () = commands.leave_asked() => Awaited::Stopped,
            () = sleep_until_some(give_up.map(Instant::from_std)) => Awaited::GaveUp,
            done = work => Awaited::Done(done),
        }
    }

    /// The next thing to act on.
    async fn next(&mut self, deadline: Option<Instant>) -> Result<Input, String> {
        enum Got {
            Interrupted,
            TimeUp,
            Deadline,
            Silent,
            Bus(Option<BusEvent>),
            Voice(Result<Incoming, String>),
            Media(Option<MediaInput>),
            Mic(Option<MicEvent>),
            Device(Option<AudioEvent>),
            Speaking(Option<(bool, bool)>),
            Command(Option<CallCommand>),
            Order(Option<SessionOrder>),
        }
        loop {
            if self.commands.leave {
                return Ok(Input::Stop(Stop::Left));
            }
            let silent_at = self
                .voice
                .as_ref()
                .map(|_| voice_silent_at(self.voice_heard.at));
            let got = {
                let interrupt = &mut self.interrupt;
                let external = &mut self.external_interrupt;
                let events = &mut self.events;
                let voice = &mut self.voice;
                let heard = &mut self.voice_heard;
                let media = &mut self.media;
                let mic = &mut self.mic;
                let device = &mut self.device;
                let speaking = &mut self.speaking;
                let commands = &mut self.commands.received;
                let orders = &mut self.orders;
                tokio::select! {
                    biased;
                    () = interrupted_any(interrupt, external) => Got::Interrupted,
                    () = sleep_until_some(self.stop_at) => Got::TimeUp,
                    () = sleep_until_some(deadline) => Got::Deadline,
                    received = events.recv() => Got::Bus(received),
                    incoming = receive_some(voice, heard) => Got::Voice(incoming),
                    event = receive_media(media) => Got::Media(event),
                    event = receive_media(mic) => Got::Mic(event),
                    note = receive_media(device) => Got::Device(note),
                    change = receive_media(speaking) => Got::Speaking(change),
                    cmd = receive_media(commands) => Got::Command(cmd),
                    order = receive_media(orders) => Got::Order(order),
                    () = sleep_until_some(silent_at) => Got::Silent,
                }
            };
            match got {
                Got::Interrupted => return Ok(Input::Stop(Stop::Interrupted)),
                Got::TimeUp => return Ok(Input::Stop(Stop::TimeUp)),
                Got::Deadline => return Ok(Input::Deadline),
                // A read in this same turn may have just noted the socket: only real silence ends.
                Got::Silent if !voice_is_silent(self.voice_heard.at, Instant::now()) => {}
                Got::Silent => return Ok(Input::VoiceSilent),
                Got::Bus(Some(event)) => {
                    self.intake_bus_event(&event);
                    return Ok(Input::Bus(event));
                }
                Got::Bus(None) => return Err("event bus stopped unexpectedly".into()),
                // The receiving session's threads are gone: nothing more comes.
                Got::Media(None) => self.media = None,
                Got::Media(Some(event)) => return Ok(Input::Media(event)),
                // The microphone session's threads are gone: nothing more comes.
                Got::Mic(None) => self.mic = None,
                Got::Mic(Some(event)) => return Ok(Input::Mic(event)),
                // The device streams' threads are gone: nothing more comes.
                Got::Device(None) => self.device = None,
                Got::Device(Some(note)) => return Ok(Input::Device(note)),
                // The microphone's source is gone: no more changes come.
                Got::Speaking(None) => self.speaking = None,
                Got::Speaking(Some((sound, talking))) => {
                    return Ok(Input::Speaking(sound, talking));
                }
                Got::Command(None) => self.commands.received = None,
                Got::Command(Some(cmd)) => return Ok(Input::Command(cmd)),
                Got::Order(None) => self.orders = None,
                Got::Order(Some(order)) => return Ok(Input::Order(order)),
                Got::Voice(incoming) => match incoming {
                    Ok(Incoming::Text(text)) => return Ok(Input::Voice(text)),
                    Ok(Incoming::Closed(close)) => {
                        self.voice = None;
                        return Ok(Input::VoiceClosed(close));
                    }
                    // A connection reset or a broken pipe: a drop without a close.
                    Err(error) => {
                        warn!("voice socket: {error}");
                        self.voice = None;
                        return Ok(Input::VoiceClosed(None));
                    }
                },
            }
        }
    }

    /// Waits for the event bus's initial `Ready` dispatch within `READY_WAIT`, or why we stopped
    /// first.
    pub(crate) async fn ready(&mut self) -> Result<Result<Ready, Stop>, String> {
        let deadline = Instant::now() + READY_WAIT;
        loop {
            match self.next(Some(deadline)).await? {
                Input::Bus(BusEvent::Ready { ready, .. }) => return Ok(Ok(*ready)),
                Input::Bus(
                    BusEvent::Connected { .. } | BusEvent::Reconnecting { .. } | BusEvent::Offline,
                ) => {}
                Input::Bus(BusEvent::Frame(frame)) if frame.op == op::ERROR => {
                    return Err(format!("event socket refused us: {}", frame.data));
                }
                Input::Bus(BusEvent::Frame(_)) => {}
                Input::Bus(BusEvent::SessionExpired(msg)) => {
                    return Err(format!("session expired: {msg}"));
                }
                Input::Bus(BusEvent::UpdateRequired(msg)) => {
                    return Err(format!("update required: {msg}"));
                }
                Input::Bus(BusEvent::ClosedFatal { code, reason }) => {
                    return Err(format!(
                        "event socket closed ({} {}): {reason}",
                        code.code(),
                        code.name()
                    ));
                }
                Input::Stop(stop) => return Ok(Err(stop)),
                Input::Deadline => {
                    return Err(format!(
                        "the event socket was not ready within {} s",
                        READY_WAIT.as_secs()
                    ));
                }
                Input::Voice(_)
                | Input::VoiceClosed(_)
                | Input::VoiceSilent
                | Input::Media(_)
                | Input::Mic(_)
                | Input::Sending(_)
                | Input::Rest(_) => {}
                Input::Speaking(sound, talking) => self.last_speaking = (sound, talking),
                Input::Order(order) => self.apply_order_early(order),
                Input::Command(command) => self.commands.keep(command),
                Input::Device(note) => {
                    if let Some(line) = event_line(&note, EchoReference::Own) {
                        emit(line);
                    }
                }
            }
        }
    }

    /// Waits for the initial voice ticket while keeping `Directory` updated from every dispatch.
    /// If a fresh `Ready` arrives (event session reset before the ticket), re-sends op 5 with the
    /// latest queued mute/deafen state and continues waiting for the new nonce's ticket.
    #[allow(clippy::too_many_arguments)]
    async fn wait_ticket_for_join(
        &mut self,
        channel_id: &Snowflake,
        me: &Snowflake,
        mut muted: bool,
        mut deafened: bool,
        has_mic_or_tone: bool,
        mut join_nonce: String,
        mut ticket_nonce: Option<String>,
    ) -> Result<Result<(VoiceTicket, bool, bool), Stop>, CallEnd> {
        let mut deadline = Instant::now() + TICKET_WAIT;
        loop {
            match self.next(Some(deadline)).await.map_err(CallEnd::Failed)? {
                Input::Bus(BusEvent::Frame(frame)) => {
                    let wait = TicketWait {
                        join_nonce: &join_nonce,
                        ticket_nonce: ticket_nonce.as_deref(),
                    };
                    match wait.step(&frame).map_err(CallEnd::Failed)? {
                        TicketStep::Ticket(ticket) => {
                            return Ok(Ok((ticket, muted, deafened)));
                        }
                        TicketStep::Refused { code, message, .. } => {
                            return Err(CallEnd::JoinRefused { code, message });
                        }
                        TicketStep::Other => {}
                    }
                }
                Input::Bus(BusEvent::Ready { ready, .. }) => {
                    if !ready.channels.iter().any(|ch| &ch.id == channel_id) {
                        self.declared = false;
                        return Err(CallEnd::ChannelGone);
                    }
                    self.commands
                        .take_initial_mute_deafen(&mut muted, &mut deafened);
                    if self.commands.leave {
                        return Ok(Err(Stop::Left));
                    }
                    let self_mute = muted || !has_mic_or_tone;
                    info!(
                        channel = %channel_id,
                        "fresh Ready while waiting for voice ticket: re-sending op 5"
                    );
                    join_nonce = self.nonce();
                    self.send_events(events::join_voice(
                        channel_id,
                        self_mute,
                        deafened,
                        &join_nonce,
                    ))
                    .await
                    .map_err(CallEnd::Failed)?;
                    self.declared = true;
                    let already = ready
                        .voice_states
                        .iter()
                        .find(|vs| &vs.client_id == me)
                        .and_then(|vs| vs.channel_id.as_ref());
                    ticket_nonce = if already.is_some() {
                        let nonce = self.nonce();
                        self.send_events(events::request_voice_ticket(&nonce))
                            .await
                            .map_err(CallEnd::Failed)?;
                        Some(nonce)
                    } else {
                        None
                    };
                    deadline = Instant::now() + TICKET_WAIT;
                }
                Input::Bus(BusEvent::SessionExpired(_)) => {
                    return Err(CallEnd::SignedOut);
                }
                Input::Bus(BusEvent::UpdateRequired(msg)) => {
                    return Err(CallEnd::UpdateRequired(msg));
                }
                Input::Bus(BusEvent::ClosedFatal { code, reason }) => {
                    return Err(event_close_call_end(code, reason));
                }
                Input::Bus(
                    BusEvent::Connected { .. } | BusEvent::Reconnecting { .. } | BusEvent::Offline,
                ) => {}
                Input::Stop(stop) => return Ok(Err(stop)),
                Input::Deadline => {
                    return Err(CallEnd::Failed(format!(
                        "no voice ticket within {} s",
                        TICKET_WAIT.as_secs()
                    )));
                }
                Input::Voice(_)
                | Input::VoiceClosed(_)
                | Input::VoiceSilent
                | Input::Media(_)
                | Input::Mic(_)
                | Input::Sending(_)
                | Input::Rest(_) => {}
                Input::Speaking(sound, talking) => self.last_speaking = (sound, talking),
                Input::Order(order) => self.apply_order_early(order),
                Input::Command(command) => self.commands.keep(command),
                Input::Device(note) => {
                    if let Some(line) = event_line(&note, EchoReference::Own) {
                        emit(line);
                    }
                }
            }
        }
    }

    /// Applies an internal directory/ring order while waiting before `VoiceSession::run` starts.
    fn apply_order_early(&mut self, order: SessionOrder) {
        match order {
            SessionOrder::RecordOutgoingRing {
                channel_id,
                recipients,
            } => {
                let changes =
                    self.directory
                        .start_outgoing_ring(channel_id, &recipients, unix_now_ms());
                self.emit_directory_changes(changes);
            }
            SessionOrder::ClearIncomingRing { channel_id } => {
                let changes = self.directory.decline_ring(&channel_id);
                self.emit_directory_changes(changes);
            }
            SessionOrder::RegisterChannel(channel) => {
                self.directory
                    .snapshot_mut()
                    .channels
                    .insert(channel.id.clone(), channel);
                if let Some(sink) = &self.on_directory {
                    sink(self.directory.build());
                }
            }
        }
    }

    /// Leaves the active call while keeping `self.events` and `self.directory` alive for any
    /// subsequent calls. Every bus event arriving during the leave wait passes through
    /// `intake_bus_event` so rings and directory changes are never dropped.
    pub(crate) async fn leave(&mut self, me: &Snowflake) {
        let budget = self.shutdown_deadline();
        if self.is_shutdown_leave() {
            self.send_leave_first().await;
        }
        if let Some(mut voice) = self.voice.take() {
            match budget {
                Some(until) => {
                    let close_wait = until
                        .saturating_duration_since(Instant::now())
                        .min(CLOSE_WAIT);
                    let _ = timeout_at(until, net::close(&mut voice, close_wait)).await;
                }
                None => net::close(&mut voice, CLOSE_WAIT).await,
            }
            info!(node_pings = self.voice_heard.pings, "voice socket closed");
        }
        self.current_channel = None;
        self.media = None;
        self.mic = None;
        self.device = None;
        self.speaking = None;
        self.stop_at = None;
        self.commands.leave = false;
        let nonce = if let Some(already_sent) = self.pending_leave_nonce.take() {
            already_sent
        } else {
            if !self.declared {
                return;
            }
            self.declared = false;
            let nonce = self.nonce();
            let send = self.events.send(events::leave_voice(&nonce));
            let res = match budget {
                Some(until) => match timeout_at(until, send).await {
                    Ok(res) => res,
                    Err(_) => Err("shutdown budget elapsed before op 5 leave sent".into()),
                },
                None => send.await,
            };
            if let Err(error) = res {
                warn!("could not send the leave: {error}");
                return;
            }
            nonce
        };
        let deadline = cap_deadline(Instant::now() + LEAVE_WAIT, budget);
        loop {
            let event = match timeout_at(deadline, self.next_bus_event()).await {
                Err(_) => {
                    warn!("the backend did not confirm the leave within {LEAVE_WAIT:?}");
                    return;
                }
                Ok(None) => {
                    warn!("event bus stopped while leaving");
                    return;
                }
                Ok(Some(event)) => event,
            };
            match event {
                BusEvent::Frame(frame) => {
                    if frame.op == op::ERROR && frame.nonce.as_deref() == Some(nonce.as_str()) {
                        warn!(error = %frame.data, "the backend refused the leave");
                        return;
                    }
                    if frame.op == op::DISPATCH
                        && frame.event.as_deref() == Some("VoiceStateUpdate")
                        && let Ok(state) = serde_json::from_value::<VoiceState>(frame.data)
                        && &state.client_id == me
                        && state.channel_id.is_none()
                    {
                        info!("left the voice channel");
                        return;
                    }
                }
                BusEvent::SessionExpired(_)
                | BusEvent::UpdateRequired(_)
                | BusEvent::ClosedFatal { .. }
                | BusEvent::Offline => {
                    return;
                }
                BusEvent::Connected { .. }
                | BusEvent::Ready { .. }
                | BusEvent::Reconnecting { .. } => {}
            }
        }
    }
}

/// The requests a connect waits on for its voice ticket: the join's op 5, and op 14 when it was
/// sent too.
struct TicketWait<'a> {
    join_nonce: &'a str,
    ticket_nonce: Option<&'a str>,
}

/// What an event socket frame is to a connect waiting on its ticket.
#[derive(Debug, PartialEq, Eq)]
enum TicketStep {
    Ticket(VoiceTicket),
    /// The join or the ticket request was refused. `not_in_voice`: the backend no longer has us
    /// in a voice channel, which no retry changes.
    Refused {
        code: String,
        message: String,
        not_in_voice: bool,
    },
    /// Anything else, which the wait passes over.
    Other,
}

impl TicketWait<'_> {
    /// The request whose op 7 is the ticket. Every ticket the backend mints revokes the ones it
    /// minted before on the same event socket session, so after op 14 only op 14's ticket is
    /// good: a ticket the join minted (when the backend had us out of voice after all) is
    /// already revoked when it arrives. The backend echoes each request's nonce on its op 7, and
    /// the answer finds its request by nonce, as the Electron client pairs its stream requests.
    fn wanted(&self) -> &str {
        self.ticket_nonce.unwrap_or(self.join_nonce)
    }

    fn step(&self, frame: &EventFrame) -> Result<TicketStep, String> {
        match frame.op {
            op::VOICE_TICKET if frame.nonce.as_deref() == Some(self.wanted()) => {
                serde_json::from_value(frame.data.clone())
                    .map(TicketStep::Ticket)
                    .map_err(|error| format!("op 7 does not read: {error}"))
            }
            op::VOICE_TICKET => {
                debug!(
                    nonce = ?frame.nonce,
                    wanted = self.wanted(),
                    "a voice ticket for another request, passed over"
                );
                Ok(TicketStep::Other)
            }
            op::ERROR => {
                let error: ErrorData = serde_json::from_value(frame.data.clone())
                    .map_err(|error| format!("op 0 does not read: {error}"))?;
                let ours = frame.nonce.as_deref() == Some(self.join_nonce)
                    || frame.nonce.as_deref() == self.ticket_nonce;
                let refusal = voice_ticket_error(&error.code);
                if is_ticket_request_op(error.op)
                    && (ours || (refusal.is_some() && frame.nonce.is_none()))
                {
                    return Ok(TicketStep::Refused {
                        code: error.code.clone(),
                        message: format!(
                            "joining voice refused (op {:?}): {}: {}",
                            error.op, error.code, error.message
                        ),
                        not_in_voice: refusal == Some(VoiceTicketError::NotInVoice),
                    });
                }
                warn!(error = %frame.data, "event socket refused a request");
                Ok(TicketStep::Other)
            }
            _ => {
                debug!(op = frame.op, event = ?frame.event, "event while waiting for the ticket");
                Ok(TicketStep::Other)
            }
        }
    }
}

/// Caps `deadline` against an optional outer shutdown `budget`.
fn cap_deadline(deadline: Instant, budget: Option<Instant>) -> Instant {
    match budget {
        Some(until) => deadline.min(until),
        None => deadline,
    }
}

/// Watches Ctrl-C for `cli_main` only: the first sets the flag the session stops on, so it leaves;
/// a second, while that leave is still going, ends the process at once. Library joins and
/// `run_client` never install this handler.
pub(crate) fn watch_interrupts() -> watch::Receiver<bool> {
    let (interrupt_tx, interrupt) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_err() {
            return;
        }
        let _ = interrupt_tx.send(true);
        if tokio::signal::ctrl_c().await.is_ok() {
            warn!("interrupted again: exiting without finishing the leave");
            std::process::exit(INTERRUPTED_AGAIN);
        }
    });
    interrupt
}

async fn interrupted_opt(interrupt: &mut Option<watch::Receiver<bool>>) {
    match interrupt {
        Some(rx) => interrupted(rx).await,
        None => pending::<()>().await,
    }
}

async fn interrupted(interrupt: &mut watch::Receiver<bool>) {
    // The sender only goes away if Ctrl-C can't be watched: then nothing ever interrupts.
    if interrupt
        .wait_for(|interrupted| *interrupted)
        .await
        .is_err()
    {
        pending::<()>().await;
    }
}

async fn interrupted_any(
    call: &mut watch::Receiver<bool>,
    external: &mut Option<watch::Receiver<bool>>,
) {
    match external {
        Some(ext) => tokio::select! {
            biased;
            () = interrupted(call) => {}
            () = interrupted(ext) => {}
        },
        None => interrupted(call).await,
    }
}

async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

async fn receive_some(socket: &mut Option<Ws>, heard: &mut Heard) -> Result<Incoming, String> {
    match socket {
        Some(socket) => net::receive_heard(socket, heard).await,
        None => pending().await,
    }
}

async fn receive_media<T>(events: &mut Option<UnboundedReceiver<T>>) -> Option<T> {
    match events {
        Some(events) => events.recv().await,
        None => pending().await,
    }
}

#[cfg(test)]
mod join_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attenuation::AttenuationSettings;

    /// How long a test waits for what must come: past it the test fails and does not hang.
    const SOON: Duration = Duration::from_secs(10);

    async fn next(bus: &mut EventBus) -> Option<BusEvent> {
        timeout_at(Instant::now() + SOON, bus.recv())
            .await
            .expect("the event bus said nothing for 10 s")
    }

    fn frame(text: Value) -> EventFrame {
        EventFrame::parse(&text.to_string()).unwrap()
    }

    fn ticket(nonce: &str, ticket: &str) -> EventFrame {
        frame(json!({
            "op": op::VOICE_TICKET,
            "data": { "ticket": ticket, "voice_endpoint": "wss://voice.example" },
            "nonce": nonce,
        }))
    }

    fn minted(ticket: &str) -> TicketStep {
        TicketStep::Ticket(VoiceTicket {
            ticket: ticket.into(),
            voice_endpoint: Some("wss://voice.example".into()),
        })
    }

    #[test]
    fn the_voice_node_is_taken_for_gone_once_two_of_its_pings_are_missed() {
        let opened = Instant::now();
        let at = |secs: f64| opened + Duration::from_secs_f64(secs);
        assert!(!voice_is_silent(opened, at(39.9)));
        assert!(voice_is_silent(opened, at(40.0)));
        // The node's ping at 20 s keeps the socket alive until 60 s.
        assert!(!voice_is_silent(at(20.0), at(59.9)));
        assert!(voice_is_silent(at(20.0), at(60.0)));
        assert_eq!(voice_silent_at(at(20.0)), at(60.0));
    }

    #[test]
    fn after_op_14_only_its_own_ticket_is_taken() {
        let wait = TicketWait {
            join_nonce: "c-1",
            ticket_nonce: Some("c-2"),
        };
        // The join's ticket, minted when the backend had us out of voice after all, is revoked
        // by op 14's.
        assert_eq!(wait.step(&ticket("c-1", "revoked")), Ok(TicketStep::Other));
        assert_eq!(wait.step(&ticket("c-2", "good")), Ok(minted("good")));
        // Nor is one without a nonce, or another request's, taken for it.
        let bare = frame(json!({ "op": op::VOICE_TICKET, "data": { "ticket": "t" } }));
        assert_eq!(wait.step(&bare), Ok(TicketStep::Other));
        assert_eq!(wait.step(&ticket("c-9", "t")), Ok(TicketStep::Other));
    }

    #[test]
    fn without_op_14_the_joins_ticket_is_taken() {
        let wait = TicketWait {
            join_nonce: "c-1",
            ticket_nonce: None,
        };
        assert_eq!(wait.step(&ticket("c-1", "good")), Ok(minted("good")));
        assert_eq!(wait.step(&ticket("c-2", "t")), Ok(TicketStep::Other));
    }

    #[test]
    fn a_refused_join_or_ticket_request_ends_the_wait() {
        let wait = TicketWait {
            join_nonce: "c-1",
            ticket_nonce: Some("c-2"),
        };
        let refusal = |request: u32, code: &str, nonce: Option<&str>| {
            let mut refusal = json!({
                "op": op::ERROR,
                "data": { "op": request, "code": code, "message": "no" },
            });
            if let Some(nonce) = nonce {
                refusal["nonce"] = json!(nonce);
            }
            wait.step(&frame(refusal)).unwrap()
        };
        assert!(matches!(
            refusal(op::REQUEST_VOICE_TICKET, "voice_unavailable", Some("c-2")),
            TicketStep::Refused {
                not_in_voice: false,
                ..
            }
        ));
        assert!(matches!(
            refusal(op::VOICE_STATE_UPDATE, "missing_permissions", Some("c-1")),
            TicketStep::Refused { .. }
        ));
        // A ticket refusal code without a nonce ends it; one carrying a foreign nonce belongs to
        // an earlier request and is ignored.
        assert!(matches!(
            refusal(op::REQUEST_VOICE_TICKET, "not_in_voice", None),
            TicketStep::Refused {
                not_in_voice: true,
                ..
            }
        ));
        assert_eq!(
            refusal(op::REQUEST_VOICE_TICKET, "not_in_voice", Some("c-99")),
            TicketStep::Other
        );
        assert_eq!(
            refusal(op::VOICE_STATE_UPDATE, "missing_permissions", Some("c-7")),
            TicketStep::Other
        );
        assert_eq!(
            refusal(8, "invalid_payload", Some("c-2")),
            TicketStep::Other
        );
        // Anything else is passed over.
        let dispatch =
            frame(json!({ "op": op::DISPATCH, "event": "TypingStart", "data": {}, "seq": 4 }));
        assert_eq!(wait.step(&dispatch), Ok(TicketStep::Other));
    }

    #[test]
    fn a_new_session_is_back_in_the_group_at_the_execute_of_the_epoch_it_was_let_in_at() {
        let welcome = |epoch| GroupEvent::Welcome {
            epoch,
            welcome: String::new(),
            ratchet_tree: String::new(),
        };
        let execute = |epoch| GroupEvent::Execute { epoch };
        let founded = GroupEvent::CreateGroup {
            group_id: String::new(),
        };
        let (asked, joined) = (Regroup::Asked, Regroup::In(7));
        // What the group did without us goes on arriving until we are let in.
        assert_eq!(asked.after(&execute(5), false), Some(asked));
        assert_eq!(asked.after(&execute(5), true), Some(asked));
        assert_eq!(asked.after(&welcome(7), true), Some(joined));
        assert_eq!(joined.after(&execute(6), true), Some(joined));
        assert_eq!(joined.after(&execute(7), true), None);
        // The next change may be made before ours is executed.
        assert_eq!(joined.after(&execute(8), true), None);
        // Put out again, or a welcome that could not be read: from the start.
        assert_eq!(joined.after(&execute(7), false), Some(asked));
        assert_eq!(asked.after(&welcome(7), false), Some(asked));
        assert_eq!(asked.after(&founded, true), None);
    }

    fn error(object: Value, code: &str) -> pylon_voice_signal::RequestError {
        serde_json::from_value(json!({ "object": object, "code": code, "message": "no" })).unwrap()
    }

    #[test]
    fn an_unclaimed_refusal_on_the_session_ends_it_and_one_on_a_node_is_only_said() {
        for code in ["InvalidArgument", "NotFound", "InvalidState"] {
            assert!(matches!(
                unclaimed(&error(json!("Session"), code)),
                Err(Fault::Lost(Loss::Untrusted, _))
            ));
        }
        assert!(unclaimed(&error(json!({ "Transport": 3 }), "InvalidArgument")).is_ok());
        assert!(unclaimed(&error(json!({ "Sink": 3 }), "NotFound")).is_ok());
        assert!(unclaimed(&error(json!({ "Source": 3 }), "InvalidArgument")).is_ok());
    }

    /// A session as `in_channel` makes it, without sockets or devices.
    fn session() -> VoiceSession {
        let (audio, _, _) = VoiceAudio::open(pylon_voice_audio::AudioConfig::default()).unwrap();
        let me = Snowflake::parse("100").unwrap();
        let channel = Snowflake::parse("383686472366030848").unwrap();
        let (rest_tx, rest_rx) = unbounded_channel();
        VoiceSession {
            host: "localhost".into(),
            settings_store: SettingsStore::in_memory(NativeSettings::default()),
            settings: NativeSettings::default(),
            attenuation: AttenuationController::default(),
            account: None,
            rest_tx,
            rest_rx,
            ring_tick_at: None,
            quality: CallQualityTracker::default(),
            quality_tick_at: None,
            cue_clips: None,
            transports: TransportBudget::new(),
            matcher: RequestMatcher::default(),
            life: Resumable::new(),
            recovery: Recovery::new(),
            state: VoiceChannelState::new(),
            names: HashMap::new(),
            me: me.clone(),
            channel: channel.clone(),
            declared_channel: Some(channel),
            pending_switch: None,
            taken_out: None,
            identify: None,
            capabilities: None,
            ready_at: None,
            became_ready: None,
            call: Call::new(100),
            media: Media::new(me, None, None),
            mic: None,
            sending: Sending::new(Setup::for_tests()),
            microphone: None,
            mic_profile: Profile::Speech,
            audio: Devices::new(audio, None),
            echo_reference: EchoReference::Own,
            input_mode: InputMode::VoiceActivity,
            ptt_active: false,
            monitoring: false,
            local_sound: false,
            local_talking: false,
            master_volume: 1.0,
            peer_overrides: HashMap::new(),
            stream_overrides: HashMap::new(),
            dump: None,
            tls: net::tls_config(),
            via: None,
            media_via: None,
            watch: WatchVideo::default(),
            video_device: None,
            decodes: None,
            regrouping: None,
            watch_nonces: HashMap::new(),
            watched_streams: BTreeSet::new(),
            watched_tiles: BTreeSet::new(),
            view_roles: HashMap::new(),
            tile_view_roles: HashMap::new(),
            view_roles_explicit: false,
            video_output: None,
            ui_events: None,
            session_events: None,
            last_phase: None,
            muted: false,
            deafened: false,
            server_mute: false,
            server_deaf: false,
            url: None,
            live: false,
            next: None,
            handshake: None,
            ticket_wait: None,
            outage: None,
            replayed: 0,
            sessions: 0,
            timers: Timers::default(),
            acted: Vec::new(),
        }
    }

    #[test]
    fn a_watch_refusal_is_taken_by_its_nonce_and_not_asked_again_and_a_grant_nothing_asked_for_is_given_back()
     {
        use pylon_voice_signal::{Source, SourceType};
        let mut voice = session();
        voice.media = Media::new(voice.me.clone(), None, None).with_watch(WatchVideo {
            kinds: vec![SourceType::Stream],
            ..WatchVideo::default()
        });
        let key = |text: &str| -> StreamKey { serde_json::from_value(json!(text)).unwrap() };
        let share = Source {
            node: serde_json::from_value(json!("a:3")).unwrap(),
            owner: Snowflake::parse("200").unwrap(),
            kind: SourceType::Stream,
            codec: None,
            stream_key: Some(key("200:3:screen")),
            paused: false,
        };
        voice.media.sources_added(&[share], &mut voice.matcher);
        assert_eq!(
            voice.media.take_watch_requests(),
            vec![WatchRequest::Watch(key("200:3:screen"))]
        );
        voice.watch_nonces.insert("c-7".into(), key("200:3:screen"));
        // Another request's refusal is not the watch's.
        let ticket_refused = frame(json!({
            "op": op::ERROR,
            "data": { "op": op::REQUEST_VOICE_TICKET, "code": "voice_unavailable", "message": "no" },
            "nonce": "c-6",
        }));
        assert!(!voice.watch_answer(&ticket_refused));
        assert_eq!(voice.watch_nonces.len(), 1);
        let refused = frame(json!({
            "op": op::ERROR,
            "data": { "op": op::WATCH_STREAM, "code": "not_in_voice", "message": "not in its channel" },
            "nonce": "c-7",
        }));
        assert!(voice.watch_answer(&refused));
        assert!(voice.watch_nonces.is_empty());
        voice.media.ensure(&mut voice.matcher);
        assert_eq!(voice.media.take_watch_requests(), vec![], "not asked again");
        // A grant no op 9 waits for, of a stream nothing here wants, is given back.
        let unasked =
            frame(json!({ "op": op::STREAM_WATCHING, "data": { "stream_key": "300:1:screen" } }));
        assert!(voice.watch_answer(&unasked));
        assert_eq!(
            voice.media.take_watch_requests(),
            vec![WatchRequest::StopWatching(key("300:1:screen"))]
        );
    }

    #[test]
    fn a_restart_ice_left_unanswered_gives_up_the_socket_and_resumes_like_any_request() {
        let mut voice = session();
        voice
            .matcher
            .request(Request::RestartIce {
                transport: LocalId(1),
            })
            .unwrap();
        let at = voice.matcher.deadline().unwrap();
        let mut pending = voice.pending();
        assert_eq!(pending.get(Timer::Request), Some(at));
        let Err(Fault::Lost(loss, reason)) = voice.act(Timer::Request, at) else {
            panic!("an unanswered request is a loss of the socket");
        };
        assert_eq!(loss, Loss::RequestTimeout { again: false });
        assert!(reason.contains("RestartIce"), "{reason}");
        // The node still holds the session: it is resumed, not made anew.
        assert_eq!(life::plan(&loss, true), Plan::Resume);
        // Consumed: the turn does not leave it where it was.
        pending = voice.pending();
        assert_eq!(pending.get(Timer::Request), None);
        // Unanswered again after a resume that did not help: a new session.
        let Fault::Lost(again, _) = request_timeout(&mut voice.life, "RestartIce") else {
            unreachable!()
        };
        assert_eq!(life::plan(&again, true), Plan::Fresh);
    }

    #[test]
    fn the_give_up_ends_the_stay_whatever_the_phase() {
        let mut voice = session();
        let start = StdInstant::now();
        voice.recovery.recovered();
        voice.recovery.lost(start);
        voice.outage = Some(Outage::new("the voice socket closed".into(), start));
        let at = voice.pending().get(Timer::GiveUp).unwrap();
        assert_eq!(at, start + life::GIVE_UP_AFTER);
        for phase in Phase::ALL {
            assert_eq!(voice.timers.next(&voice.pending(), phase), Some(at));
        }
        assert!(matches!(
            voice.act(Timer::GiveUp, at),
            Err(Fault::Fatal(CallEnd::GaveUp))
        ));
    }

    fn connected_path(at: StdInstant) -> PathWatch {
        let mut path = PathWatch::default();
        path.connecting(at);
        path.connected();
        path
    }

    #[test]
    fn an_outage_only_in_the_media_that_never_ends_is_given_up_40_s_after_the_path_was_found_dead()
    {
        let start = StdInstant::now();
        let s = |secs: f64| start + Duration::from_secs_f64(secs);
        let mut recovery = Recovery::new();
        // The stay's first session is whole.
        let mut path = connected_path(start);
        assert_eq!(
            outage_turn(&mut recovery, true, path.flow()),
            OutageTurn::Over { attempts: 0 }
        );
        assert_eq!(
            outage_turn(&mut recovery, true, path.flow()),
            OutageTurn::Nothing
        );
        // The media path dies, found dead at 4 s; the socket is fine.
        path.ice(pylon_media::IceState::Disconnected, s(4.0));
        assert_eq!(
            outage_turn(&mut recovery, true, path.flow()),
            OutageTurn::Began(s(4.0))
        );
        let give_up = recovery.give_up_at().unwrap();
        assert_eq!(give_up, s(44.0));
        // Its restart fails 10 s later: the session is broken and new ones follow, each ready a
        // second after its attempt and its transport never connected.
        let mut lost_at = s(14.0);
        let mut sessions = Vec::new();
        let mut waits = Vec::new();
        for _ in 0..100 {
            recovery.lost(lost_at);
            let Next::At(at, Attempt::Fresh) =
                recovery.schedule(lost_at, Attempt::Fresh, false, 1.0)
            else {
                break;
            };
            let ready = at + Duration::from_secs(1);
            if ready >= give_up {
                break;
            }
            waits.push(at - lost_at);
            sessions.push(at - start);
            recovery.attached();
            let mut fresh = PathWatch::default();
            fresh.connecting(ready);
            // Ready on its socket, but its media never flows: the outage goes on.
            assert_eq!(
                outage_turn(&mut recovery, true, fresh.flow()),
                OutageTurn::Nothing
            );
            assert_eq!(recovery.give_up_at(), Some(give_up));
            lost_at = fresh.deadline().unwrap();
            if lost_at >= give_up {
                break;
            }
        }
        // Two new sessions, at 15 s and 33 s, the second after a longer wait; then the give-up at
        // 44 s, 40 s after the path was found dead, ends the stay.
        assert_eq!(sessions, [Duration::from_secs(15), Duration::from_secs(33)]);
        assert_eq!(waits, [Duration::from_secs(1), Duration::from_secs(2)]);
        assert_eq!(recovery.attempts(), 2);
    }

    #[test]
    fn a_resume_or_a_new_session_ends_the_outage_only_once_its_media_flows() {
        let start = StdInstant::now();
        let mut recovery = Recovery::new();
        recovery.recovered();
        recovery.lost(start);
        // Detached: nothing, whatever the media.
        assert_eq!(
            outage_turn(&mut recovery, false, Flow::Flowing),
            OutageTurn::Nothing
        );
        // Resumed with its path dead (the network cut both ways): still out.
        recovery.attached();
        assert_eq!(
            outage_turn(&mut recovery, true, Flow::Dead(start)),
            OutageTurn::Nothing
        );
        assert_eq!(
            outage_turn(&mut recovery, true, Flow::Waiting),
            OutageTurn::Nothing
        );
        assert!(recovery.since().is_some());
        // The restart brings it back: over.
        recovery.schedule(start, Attempt::Resume, false, 0.5);
        assert_eq!(
            outage_turn(&mut recovery, true, Flow::Flowing),
            OutageTurn::Over { attempts: 1 }
        );
        assert_eq!(recovery.since(), None);
        assert_eq!(recovery.give_up_at(), None);
    }

    #[test]
    fn the_jitter_stays_within_0_and_1_and_varies() {
        let samples: Vec<f64> = (0..64).map(|_| jitter()).collect();
        assert!(samples.iter().all(|j| (0.0..1.0).contains(j)));
        let first = samples[0];
        assert!(samples.iter().any(|j| *j != first));
    }

    /// The session after the node's Session frame, on an open socket.
    fn started() -> VoiceSession {
        let mut voice = session();
        let frame = decode_frame(
            &json!({ "ev": { "Session": { "id": "9", "resume_token": "x" } } }).to_string(),
        )
        .unwrap();
        voice.life.frame(&frame, &mut voice.matcher).unwrap();
        voice
    }

    #[test]
    fn a_resume_is_not_attached_and_offers_no_sink_retry_or_speaking_timer_until_its_replay_has_been_read()
     {
        let mut voice = started();
        // The session is ready: only the resume keeps the timers back.
        let snapshot: ServerMessage = serde_json::from_value(json!({ "Channel": {
            "channel_id": "1", "clients": [], "sources": [], "speakers": []
        }}))
        .unwrap();
        voice.matcher.handle(&snapshot);
        assert!(voice.matcher.is_ready());
        assert!(voice.phase_with(true).attached);
        let carried = voice.phase_with(true);
        assert!(carried.can(Timer::SinkRetry) && carried.can(Timer::Speaking));
        assert!(!voice.phase_with(false).attached, "no socket");
        // The socket is lost: nothing carries the session until the resume is done.
        voice.life.detach(&mut voice.matcher, "connection lost");
        assert!(!voice.phase_with(false).attached);
        voice.life.resume_request().unwrap();
        assert!(
            !voice.phase_with(true).attached,
            "resume sent, not answered"
        );
        // Resumed is in and the matcher is attached, but the replay (which may remove sources,
        // and answers what was in flight) is not read: a sink retry now would ask for a sink on a
        // source that is about to be gone.
        let resumed =
            decode_frame(&json!({ "ev": { "Resumed": { "resume_token": "y" } } }).to_string())
                .unwrap();
        voice.life.frame(&resumed, &mut voice.matcher).unwrap();
        assert!(!voice.matcher.is_detached());
        assert!(voice.life.is_detached());
        let replaying = voice.phase_with(true);
        assert!(!replaying.attached);
        assert!(!replaying.can(Timer::SinkRetry) && !replaying.can(Timer::Speaking));
        // The Done behind the replay ends the resume: attached.
        let sync = voice
            .matcher
            .take_outgoing()
            .into_iter()
            .map(|request| serde_json::from_str::<Value>(&request.to_json()).unwrap())
            .find_map(|request| request.get("Sync").cloned())
            .expect("the resume sends a Sync");
        let done = decode_frame(
            &json!({ "seq": 1, "ev": { "Done": { "callback": sync["callback"] } } }).to_string(),
        )
        .unwrap();
        voice.matcher.handle(&done.message);
        let settled = voice.matcher.take_settled();
        assert!(settled.iter().any(|settled| voice.life.settled(settled)));
        let after = voice.phase_with(true);
        assert!(after.attached);
        assert!(after.can(Timer::SinkRetry) && after.can(Timer::Speaking));
    }

    /// Helper: spawns a loopback WebSocket server accepting connections and sending `op 15` +
    /// `Ready`, while forwarding every client text frame onto `received_tx`.
    async fn spawn_mock_event_server() -> (
        String,
        tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
    ) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{MaybeTlsStream, accept_async, tungstenite::Message};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut idx = 0u32;
            while let Ok((stream, _)) = listener.accept().await {
                idx += 1;
                let tx = tx.clone();
                let resumed = idx > 1;
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_async(MaybeTlsStream::Plain(stream)).await else {
                        return;
                    };
                    while let Some(Ok(Message::Text(text))) = ws.next().await {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                            continue;
                        };
                        let op_num = val["op"].as_u64().unwrap_or(999);
                        let _ = tx.send(val);
                        if op_num == op::IDENTIFY as u64 {
                            let _ = ws
                                .send(Message::text(
                                    json!({
                                        "op": op::IDENTIFIED,
                                        "data": {
                                            "session_id": "3001",
                                            "resumed": resumed,
                                            "heartbeat_interval_ms": 10_000
                                        }
                                    })
                                    .to_string(),
                                ))
                                .await;
                            if !resumed {
                                let _ = ws
                                    .send(Message::text(
                                        json!({
                                            "op": op::DISPATCH,
                                            "seq": 1,
                                            "event": "Ready",
                                            "data": {
                                                "clients": [{ "id": "100", "name": "alice" }],
                                                "voice_states": [],
                                                "channels": [{ "id": "383686472366030848", "name": "Lobby", "type": "voice" }]
                                            }
                                        })
                                        .to_string(),
                                    ))
                                    .await;
                            }
                        }
                    }
                });
            }
        });
        (format!("ws://{addr}/ws?v=1"), rx)
    }

    async fn spawn_mock_refresh_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>)
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_c = std::sync::Arc::clone(&count);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let count_c = std::sync::Arc::clone(&count_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let n = count_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as u64;
                    let body = json!({
                        "access_token": format!("at-{n}"),
                        "access_expires_at": now + 120,
                        "refresh_token": format!("rt-{n}"),
                        "refresh_expires_at": now + 60_000,
                        "server_time": now
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), count)
    }

    async fn loopback_ws_pair() -> (Ws, Ws) {
        use tokio_tungstenite::{MaybeTlsStream, accept_async, client_async};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            accept_async(MaybeTlsStream::Plain(s)).await.unwrap()
        });
        let client_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (client_ws, _) = client_async(
            format!("ws://{addr}/voice"),
            MaybeTlsStream::Plain(client_stream),
        )
        .await
        .unwrap();
        (client_ws, server.await.unwrap())
    }

    #[tokio::test]
    async fn mid_call_token_refresh_rotates_tokens_without_dropping_voice_or_events() {
        let (http_base, refresh_calls) = spawn_mock_refresh_server().await;
        let (ws_url, _ws_rx) = spawn_mock_event_server().await;
        let tls = net::tls_config();
        let timing = crate::auth::AuthTiming {
            refresh_early: Duration::from_millis(60),
            min_refresh_interval: Duration::from_millis(40),
            retry_delay: Duration::from_millis(40),
            request_timeout: Duration::from_secs(5),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let account = AccountSession::seeded_for_test(
            &tls,
            http_base,
            "at-0".into(),
            Some(now + 100),
            Some("rt-0".into()),
            Some(now),
            timing,
        );
        let rotated = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rot_c = std::sync::Arc::clone(&rotated);
        account.set_refresh_token_sink(std::sync::Arc::new(move |t| {
            rot_c.lock().unwrap().push(t);
        }));
        let proactive = account.start_proactive_refresh();
        let mut cfg = BusConfig::for_host("localhost");
        cfg.ws_url = ws_url;
        cfg.base_delay = Duration::from_millis(20);
        let mut bus = EventBus::start(tls, account.clone(), cfg);
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { resumed: false, .. })
        ));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Ready { .. })));

        // Wait for at least two mid-call proactive rotations while /ws stays connected.
        let deadline = Instant::now() + Duration::from_secs(3);
        while refresh_calls.load(std::sync::atomic::Ordering::SeqCst) < 2
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(refresh_calls.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        let seen = rotated.lock().unwrap().clone();
        assert!(seen.len() >= 3 && seen[0] == "rt-0" && seen[1] == "rt-1" && seen[2] == "rt-2");
        // No reconnect/disconnect event was emitted on the event bus.
        assert!(
            tokio::time::timeout(Duration::from_millis(40), bus.recv())
                .await
                .is_err()
        );
        proactive.stop();
        bus.close(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn events_reconnect_kicks_stalled_voice_backoff_and_fresh_ready_redeclares_op5() {
        let (ws_url, mut ws_rx) = spawn_mock_event_server().await;
        let tls = net::tls_config();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let account = AccountSession::seeded_for_test(
            &tls,
            "http://127.0.0.1:1".into(),
            "at-0".into(),
            Some(now + 900_000),
            Some("rt-0".into()),
            Some(now),
            crate::auth::AuthTiming::default(),
        );
        let mut cfg = BusConfig::for_host("localhost");
        cfg.ws_url = ws_url;
        cfg.base_delay = Duration::from_millis(20);
        let mut bus = EventBus::start(tls, account, cfg);
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { .. })
        ));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Ready { .. })));
        // Consume initial op 1 Identify from server capture.
        let _ = timeout_at(Instant::now() + SOON, ws_rx.recv())
            .await
            .unwrap();

        let mut link = Link::new(bus, None, Directory::new("localhost"), Commands::default());
        link.declared = true;
        let mut voice = session();
        // Voice reconnect sitting 30 s in backoff.
        let far = StdInstant::now() + Duration::from_secs(30);
        voice.next = Some((far, Attempt::Fresh));
        voice
            .on_bus(
                &mut link,
                BusEvent::Connected {
                    session_id: Snowflake::from(3002u64),
                    resumed: true,
                },
            )
            .await
            .unwrap();
        let (kicked_at, _) = voice.next.unwrap();
        assert!(
            kicked_at < far - Duration::from_secs(25),
            "event bus restore should wake stalled voice backoff immediately"
        );

        // Fresh Ready (was_resync: true) still listing our channel without us in voice_states ->
        // re-declares op 5.
        let ready = Ready {
            clients: vec![events::Client {
                id: voice.me.clone(),
                name: "alice".into(),
                avatar: None,
            }],
            voice_states: vec![],
            channels: vec![Channel {
                id: voice.channel.clone(),
                name: "Lobby".into(),
                channel_type: ChannelType::Voice,
                position: Some(0),
                participant_ids: vec![],
            }],
            presences: vec![],
            streams: vec![],
            rings: vec![],
        };
        let ready_ev = BusEvent::Ready {
            ready: Box::new(ready),
            was_resync: true,
            snapshot: Box::new(crate::event_bus::BusSnapshot::default()),
        };
        link.intake_bus_event(&ready_ev);
        voice.on_bus(&mut link, ready_ev).await.unwrap();
        assert!(voice.ticket_wait.is_some());
        // Resumed event bus first restated mute/deafen flags without channel_id.
        let flags = tokio::time::timeout(Duration::from_secs(2), ws_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(flags["op"], op::VOICE_STATE_UPDATE);
        assert!(flags["data"].get("channel_id").is_none());
        let sent = tokio::time::timeout(Duration::from_secs(2), ws_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sent["op"], op::VOICE_STATE_UPDATE);
        assert_eq!(sent["data"]["channel_id"], voice.channel.as_str());
        link.events.close(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn offline_and_wake_give_the_voice_socket_up_and_online_and_wake_bring_the_event_bus_back_at_once()
     {
        let (http_base, refresh_calls) = spawn_mock_refresh_server().await;
        let (ws_url, _ws_rx) = spawn_mock_event_server().await;
        let tls = net::tls_config();
        let timing = crate::auth::AuthTiming {
            refresh_early: Duration::from_secs(90),
            min_refresh_interval: Duration::from_millis(10),
            retry_delay: Duration::from_millis(40),
            request_timeout: Duration::from_secs(5),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let account = AccountSession::seeded_for_test(
            &tls,
            http_base,
            "at-0".into(),
            Some(now + 500),
            Some("rt-0".into()),
            Some(now),
            timing,
        );
        let proactive = account.start_proactive_refresh();
        let mut cfg = BusConfig::for_host("localhost");
        cfg.ws_url = ws_url;
        cfg.base_delay = Duration::from_millis(20);
        let mut bus = EventBus::start(tls, account, cfg);
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { .. })
        ));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Ready { .. })));

        let (voice_ws, _voice_srv) = loopback_ws_pair().await;
        let mut link = Link::new(
            bus,
            Some(proactive),
            Directory::new("localhost"),
            Commands::default(),
        );
        link.voice = Some(voice_ws);
        link.declared = true;
        let mut voice = session();

        // Offline drops the voice socket into recovery and puts EventBus offline.
        let err = voice.on_network_offline(&mut link).await.unwrap_err();
        assert!(matches!(err, Fault::Lost(Loss::Closed(None), _)));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), link.events.recv())
                .await
                .unwrap(),
            Some(BusEvent::Offline)
        ));

        // Online kicks stalled voice backoff immediately and reconnects EventBus.
        let far = StdInstant::now() + Duration::from_secs(30);
        voice.next = Some((far, Attempt::Resume));
        voice.on_network_online(&mut link).await.unwrap();
        assert!(voice.next.unwrap().0 < far - Duration::from_secs(25));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), link.events.recv())
                .await
                .unwrap(),
            Some(BusEvent::Connected { resumed: true, .. })
        ));

        // System wake refreshes token, reconnects EventBus, and drops stale voice socket.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (voice_ws2, _voice_srv2) = loopback_ws_pair().await;
        link.voice = Some(voice_ws2);
        let wake_err = voice.on_system_wake(&mut link).await.unwrap_err();
        assert!(matches!(wake_err, Fault::Lost(Loss::Closed(None), _)));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), link.events.recv())
                .await
                .unwrap(),
            Some(BusEvent::Connected { resumed: true, .. })
        ));
        assert!(refresh_calls.load(std::sync::atomic::Ordering::SeqCst) >= 1);

        link.events.close(Duration::from_millis(100)).await;
    }

    #[test]
    fn dm_two_step_move_ignores_only_first_half_null_into_dm_channel() {
        let lobby = Snowflake::parse("10").unwrap();
        let other_voice = Snowflake::parse("11").unwrap();
        let dm = Snowflake::parse("20").unwrap();

        // Moving from lobby into DM: first-half null is ignored.
        assert!(is_dm_move_first_half(Some(&lobby), None, Some(&dm), true));
        // Already in the DM: null is a real leave/kick.
        assert!(!is_dm_move_first_half(Some(&dm), None, Some(&dm), true));
        // Moving to another voice channel (not DM): null is a real kick.
        assert!(!is_dm_move_first_half(
            Some(&lobby),
            None,
            Some(&other_voice),
            false
        ));
        // Receiving a non-null channel id is not a first-half null.
        assert!(!is_dm_move_first_half(
            Some(&lobby),
            Some(&dm),
            Some(&dm),
            true
        ));
    }

    #[tokio::test]
    async fn mute_deafen_switch_channel_moderator_move_and_deleted_channel_state_transitions() {
        let (ws_url, mut ws_rx) = spawn_mock_event_server().await;
        let tls = net::tls_config();
        let now = unix_now_ms();
        let account = AccountSession::seeded_for_test(
            &tls,
            "http://127.0.0.1:1".into(),
            "at-0".into(),
            Some(now + 900_000),
            Some("rt-0".into()),
            Some(now),
            crate::auth::AuthTiming::default(),
        );
        let mut cfg = BusConfig::for_host("localhost");
        cfg.ws_url = ws_url;
        cfg.base_delay = Duration::from_millis(20);
        let mut bus = EventBus::start(tls, account, cfg);
        assert!(matches!(
            next(&mut bus).await,
            Some(BusEvent::Connected { .. })
        ));
        assert!(matches!(next(&mut bus).await, Some(BusEvent::Ready { .. })));
        // Identify.
        let _ = timeout_at(Instant::now() + SOON, ws_rx.recv())
            .await
            .unwrap();

        let (voice_ws, _voice_srv) = loopback_ws_pair().await;
        let mut link = Link::new(bus, None, Directory::new("localhost"), Commands::default());
        link.voice = Some(voice_ws);
        link.declared = true;

        let events_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<CallEvent>::new()));
        let ev_c = std::sync::Arc::clone(&events_log);
        let mut voice = session();
        voice.ui_events = Some(std::sync::Arc::new(move |e| ev_c.lock().unwrap().push(e)));
        let ch_b = Snowflake::parse("500").unwrap();
        let ch_dm = Snowflake::parse("600").unwrap();
        link.directory.snapshot_mut().channels.insert(
            ch_b.clone(),
            Channel {
                id: ch_b.clone(),
                name: "Room B".into(),
                channel_type: ChannelType::Voice,
                position: Some(1),
                participant_ids: vec![],
            },
        );
        link.directory.snapshot_mut().channels.insert(
            ch_dm.clone(),
            Channel {
                id: ch_dm.clone(),
                name: "DM Alice".into(),
                channel_type: ChannelType::Dm,
                position: None,
                participant_ids: vec![],
            },
        );

        // 1. SetMuted sends op 5 and updates AudioState.
        voice.on_set_muted(&mut link, true).await.unwrap();
        let op5_mute = tokio::time::timeout(Duration::from_secs(2), ws_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(op5_mute["op"], op::VOICE_STATE_UPDATE);
        assert_eq!(op5_mute["data"]["self_mute"], true);
        assert_eq!(op5_mute["data"]["self_deaf"], false);

        // 2. Server mute/deafen arrives via VoiceStateUpdate and updates AudioState.
        let srv_gag = frame(json!({
            "op": op::DISPATCH,
            "event": "VoiceStateUpdate",
            "data": {
                "client_id": "100",
                "channel_id": voice.channel.as_str(),
                "self_mute": true,
                "self_deaf": false,
                "server_mute": true,
                "server_deaf": true,
                "connected": true
            }
        }));
        voice.on_event(&mut link, &srv_gag).await.unwrap();
        assert!(voice.server_mute && voice.server_deaf);

        // 3. SwitchChannel into DM sends op 5 while keeping `/voice` socket and current channel
        //    state intact until confirmed, and tolerates first-half `channel_id: null`.
        voice.state.speakers.push(Snowflake::parse("200").unwrap());
        voice
            .on_switch_channel(&mut link, ch_dm.clone())
            .await
            .unwrap();
        assert!(
            link.voice.is_some(),
            "/voice socket must stay open across SwitchChannel"
        );
        assert_eq!(
            voice.state.speakers.len(),
            1,
            "current channel state stays intact until move is confirmed"
        );
        let op5_dm = tokio::time::timeout(Duration::from_secs(2), ws_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(op5_dm["op"], op::VOICE_STATE_UPDATE);
        assert_eq!(op5_dm["data"]["channel_id"], "600");

        let first_half_null = frame(json!({
            "op": op::DISPATCH,
            "event": "VoiceStateUpdate",
            "data": {
                "client_id": "100",
                "channel_id": null,
                "self_mute": true,
                "self_deaf": false,
                "server_mute": true,
                "server_deaf": true,
                "connected": true
            }
        }));
        voice
            .on_event(&mut link, &first_half_null)
            .await
            .expect("first-half null during DM move must not end the call");

        let second_half_dm = frame(json!({
            "op": op::DISPATCH,
            "event": "VoiceStateUpdate",
            "data": {
                "client_id": "100",
                "channel_id": "600",
                "self_mute": true,
                "self_deaf": false,
                "server_mute": false,
                "server_deaf": false,
                "connected": true
            }
        }));
        voice.on_event(&mut link, &second_half_dm).await.unwrap();
        assert_eq!(voice.channel, ch_dm);
        assert!(
            voice.state.speakers.is_empty(),
            "old speaking rings must clear once the move is confirmed"
        );

        // 4. Moderator move to Room B updates channel and emits ChannelSwitched.
        let mod_move = frame(json!({
            "op": op::DISPATCH,
            "event": "VoiceStateUpdate",
            "data": {
                "client_id": "100",
                "channel_id": "500",
                "self_mute": true,
                "self_deaf": false,
                "server_mute": false,
                "server_deaf": false,
                "connected": true
            }
        }));
        voice.on_event(&mut link, &mod_move).await.unwrap();
        assert_eq!(voice.channel, ch_b);
        assert!(events_log.lock().unwrap().iter().any(
            |e| matches!(e, CallEvent::ChannelSwitched { channel_id, .. } if channel_id == "500")
        ));

        // 5. ChannelDeleted for our active channel ends cleanly without leaving op 5 declared.
        let deleted = frame(json!({
            "op": op::DISPATCH,
            "event": "ChannelDeleted",
            "data": { "id": "500" }
        }));
        let err = voice.on_event(&mut link, &deleted).await.unwrap_err();
        assert!(matches!(err, Fault::Fatal(_)));
        assert!(!link.declared);

        // 6. 4004 Replaced on /voice is a hard stop with leave: false (never sends op 5 null).
        assert_eq!(
            life::plan(&Loss::Closed(Some(4004)), true),
            Plan::Stop { leave: false }
        );

        // 7. SetCapabilities uses pylon_voice_e2ee::supported_formats().
        assert!(!pylon_voice_e2ee::supported_formats().is_empty());

        link.events.close(Duration::from_millis(100)).await;
    }

    #[test]
    fn audio_commands_persist_settings_and_drive_attenuation() {
        let path = std::env::temp_dir().join(format!(
            "pylon-session-settings-{}-{}.json",
            std::process::id(),
            unix_now_ms()
        ));
        let _ = std::fs::remove_file(&path);

        let mut voice = session();
        voice.host = "test.pylon.local".into();
        let (store, _) = SettingsStore::open(Some(path.clone()), None);
        voice.settings_store = store;

        voice.on_set_master_volume(1.35);
        voice.on_set_input_mode(InputMode::PushToTalk);
        voice.on_set_ptt_active(false);
        let peer = Snowflake::parse("200").unwrap();
        voice.on_set_peer_audio(&peer, 0.75, false);
        voice.on_set_stream_audio(&peer, 0.5, true);
        voice.on_set_stream_attenuation(AttenuationSettings {
            enabled: true,
            amount: 50.0,
            others: true,
            self_speaking: true,
        });

        // Self talking while PTT is released does not duck stream audio.
        voice.on_local_speaking(false, true);
        assert!((voice.attenuation.bus_gain() - 1.0).abs() < 1e-6);

        // Pressing PTT while talking ducks stream audio to (1 - 0.5)^2 = 0.25.
        voice.on_set_ptt_active(true);
        assert!((voice.attenuation.bus_gain() - 0.25).abs() < 1e-6);

        // Flush the debounced background writer and verify every change persisted under host.
        voice.settings_store.flush();
        let saved = <NativeSettings as crate::settings::SettingsFile>::load(&path).unwrap();
        assert!((saved.audio.master_volume - 1.35).abs() < 1e-6);
        assert_eq!(
            saved.audio.input_mode,
            crate::settings::StoredInputMode::PushToTalk
        );
        assert_eq!(saved.peer_audio("test.pylon.local", "200").gain, 0.75);
        assert!(saved.stream_audio("test.pylon.local", "200").muted);
        assert!(saved.audio.attenuation.enabled);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn deafening_silences_microphone_and_blocks_self_talking_attenuation() {
        let mut voice = session();
        voice.microphone = Some(MicInput::Tone(Tone {
            hz: 440.0,
            pattern: crate::args::TonePattern::Steady,
        }));
        voice.mic = voice.new_mic();
        voice.on_set_stream_attenuation(AttenuationSettings {
            enabled: true,
            amount: 50.0,
            others: false,
            self_speaking: true,
        });

        // Unmuted and undeafened: mic is not held and self talking ducks stream audio.
        voice.sync_audio_state();
        assert!(!voice.mic.as_ref().unwrap().held());
        voice.on_local_speaking(true, true);
        assert!((voice.attenuation.bus_gain() - 0.25).abs() < 1e-6);

        // Self-deafen silences the mic even while self_mute is false.
        voice.deafened = true;
        voice.sync_audio_state();
        assert!(voice.microphone_silenced());
        assert!(voice.mic.as_ref().unwrap().held());
        assert!(voice.attenuation.deadline().is_some());

        // Server-deafen also silences the mic even while self_mute and self_deaf are false.
        voice.deafened = false;
        voice.server_deaf = true;
        voice.sync_audio_state();
        assert!(voice.microphone_silenced());
        assert!(voice.mic.as_ref().unwrap().held());
    }

    #[test]
    fn call_quality_aggregates_mic_rtt_loss_and_weighted_audio_sink_loss_and_clears_on_drop() {
        let mut voice = session();
        let events = Arc::new(Mutex::new(Vec::<SessionEvent>::new()));
        let events_c = Arc::clone(&events);
        voice.session_events = Some(Arc::new(move |ev| {
            events_c.lock().unwrap().push(ev);
        }));

        // Feed mic stats (RTT + outbound loss) and recv stats (weighted inbound loss).
        // Sink 1: 80 packets @ 0.01 loss, Sink 2: 20 packets @ 0.06 loss -> mean = 0.02.
        let mic_stats = pylon_media::MicStats {
            rtt_ms: Some(42.5),
            loss_fraction: Some(0.03),
            ..pylon_media::MicStats::default()
        };
        let recv_stats = pylon_media::RecvStats {
            ms_since_open: 1_000,
            dtls_version: None,
            sinks: vec![
                pylon_media::SinkStats {
                    sink: SinkId(1),
                    packets: 80,
                    bytes: 8_000,
                    loss_fraction: Some(0.01),
                    nacks: 0,
                    decrypt_drops: pylon_media::DecryptDrops::default(),
                },
                pylon_media::SinkStats {
                    sink: SinkId(2),
                    packets: 20,
                    bytes: 2_000,
                    loss_fraction: Some(0.06),
                    nacks: 0,
                    decrypt_drops: pylon_media::DecryptDrops::default(),
                },
            ],
            video_sinks: Vec::new(),
        };
        voice.on_mic_stats(&mic_stats);
        voice.on_recv_stats(&recv_stats);
        assert!(voice.quality_tick_at.is_some());
        voice.emit_quality_sample();

        let first = events
            .lock()
            .unwrap()
            .iter()
            .find_map(|ev| match ev {
                SessionEvent::Quality(Some(q)) => Some(*q),
                _ => None,
            })
            .expect("expected Quality(Some(..)) event");
        assert!((first.rtt_ms.unwrap() - 42.5).abs() < 1e-4);
        assert!((first.loss_out.unwrap() - 0.03).abs() < 1e-5);
        assert!((first.loss_in.unwrap() - 0.02).abs() < 1e-5);

        // Next second: Sink 1 goes silent (0 delta packets), Sink 2 receives 50 new packets @ 0.10.
        // Weighted mean over active delta packets must equal 0.10.
        let recv_stats_2 = pylon_media::RecvStats {
            ms_since_open: 2_000,
            dtls_version: None,
            sinks: vec![
                pylon_media::SinkStats {
                    sink: SinkId(1),
                    packets: 80,
                    bytes: 8_000,
                    loss_fraction: Some(0.01),
                    nacks: 0,
                    decrypt_drops: pylon_media::DecryptDrops::default(),
                },
                pylon_media::SinkStats {
                    sink: SinkId(2),
                    packets: 70,
                    bytes: 7_000,
                    loss_fraction: Some(0.10),
                    nacks: 0,
                    decrypt_drops: pylon_media::DecryptDrops::default(),
                },
            ],
            video_sinks: Vec::new(),
        };
        voice.on_recv_stats(&recv_stats_2);
        voice.emit_quality_sample();
        let second = events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|ev| match ev {
                SessionEvent::Quality(Some(q)) => Some(*q),
                _ => None,
            })
            .unwrap();
        assert!((second.loss_in.unwrap() - 0.10).abs() < 1e-5);

        // Drop clears quality and emits Quality(None); ticking before fresh samples emits nothing.
        voice.clear_quality();
        assert!(matches!(
            events.lock().unwrap().last(),
            Some(SessionEvent::Quality(None))
        ));
        let len_after_clear = events.lock().unwrap().len();
        voice.emit_quality_sample();
        assert_eq!(events.lock().unwrap().len(), len_after_clear);
    }

    #[tokio::test]
    async fn hifi_profile_swap_refusal_emits_notice_without_breaking_session() {
        let mut voice = session();
        let notices = Arc::new(Mutex::new(Vec::<Notice>::new()));
        let notices_c = Arc::clone(&notices);
        voice.ui_events = Some(Arc::new(move |ev| {
            if let CallEvent::Notice(notice) = ev {
                notices_c.lock().unwrap().push(notice);
            }
        }));
        // Audio opened without an input stream makes encoder_source(2) fail on Speech -> HiFi swap.
        let (audio_no_mic, _, _) =
            VoiceAudio::open(pylon_voice_audio::AudioConfig::default()).unwrap();
        let (audio_with_mic, _, _) = VoiceAudio::open_in_background(
            pylon_voice_audio::AudioConfig {
                input: Some(pylon_voice_audio::MicConfig {
                    device: pylon_voice_audio::Device::Default,
                    settings: MicSettings::default(),
                    reference: EchoReference::Own,
                    muted: false,
                }),
                ..pylon_voice_audio::AudioConfig::default()
            },
            AudioBackend::Test,
        )
        .unwrap();
        let pcm_src = audio_with_mic.encoder_source(1).unwrap();
        voice.audio = Devices::new(audio_no_mic, None);
        voice.microphone = Some(MicInput::Captured {
            source: SharedSource::new(pcm_src),
            speaking: pylon_voice_audio::Speaking::default(),
        });
        let tls = net::tls_config();
        let acct = AccountSession::seeded_for_test(
            &tls,
            "http://127.0.0.1:1".into(),
            "t".into(),
            None,
            None,
            None,
            crate::auth::AuthTiming::default(),
        );
        let bus = EventBus::start(tls, acct, BusConfig::for_host("127.0.0.1:1"));
        let mut link = Link::new(bus, None, Directory::new("t"), Commands::default());

        let hifi = MicSettings {
            profile: Profile::HiFi,
            ..MicSettings::default()
        };
        voice
            .on_set_mic_settings(&mut link, hifi)
            .await
            .expect("Hi-Fi profile swap failure must not break the voice session");
        assert_eq!(voice.mic_profile, Profile::Speech);
        assert!(
            notices
                .lock()
                .unwrap()
                .iter()
                .any(|n| matches!(n, Notice::HiFiFailed(_))),
            "expected Notice::HiFiFailed when Hi-Fi profile swap fails: {:?}",
            notices.lock().unwrap()
        );
        link.events.close(Duration::from_millis(50)).await;
    }
}
