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
// Nothing the loop awaits holds the event socket's heartbeat, which runs in a task of its own
// (`events`), nor waits on a device, whose opens run on threads of their own (`audio`).

use std::{
    collections::HashMap,
    future::{Future, pending},
    net::SocketAddr,
    path::PathBuf,
    time::{Duration, Instant as StdInstant},
};

use pylon_media::{
    MicEvent,
    video::{
        decode::DecodeProbe,
        watch::{GPU_DEADLINE, open_error_within},
    },
};
use pylon_voice_audio::{AudioEvent, EchoReference, VoiceAudio};
use pylon_voice_signal::{
    Attempt, ChannelSnapshot, ErrorObject, Handled, LocalId, Loss, Next, Outcome, Plan, Recovery,
    Request, RequestMatcher, Resumable, ServerMessage, Snowflake, Socket, StreamKey, Ticket,
    Verdict, VoiceChannelState, classify_close, decode_frame,
    events::{
        self, Channel, ErrorData, EventFrame, Identified, Ready, StreamWatching, VoiceState,
        VoiceTicket, VoiceTicketError, find_voice_channel, is_ticket_request_op, op,
        voice_socket_url, voice_ticket_error,
    },
    life::{self, ESTABLISH_TIMEOUT, RESUME_TIMEOUT},
    matcher::MatcherError,
    opus_receive_capabilities,
};
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc::UnboundedReceiver, watch},
    time::{Instant, sleep_until, timeout_at},
};
use tracing::{debug, error, info, warn};

use crate::{
    CallCommand, CallEvent, CallEventSink, CallHooks, MemberSummary, QuietGuard,
    args::{Join, WatchVideo},
    audio::{self, MicSetup, event_line},
    dial,
    e2ee::{Call, Effect},
    emit,
    events::{EventSocket, Received},
    media::{Media, MediaInput, SharedVideoOutputBuilder, WatchRequest},
    mic::{Mic, MicInput, SharedSource},
    net::{self, CLIENT_NAME, Heard, Incoming, Ws},
    path::{Flow, PathWatch},
    timers::{Pending, Phase, Timer, Timers},
    video_caps,
};

/// The E2EE frame formats this client names in SetCapabilities: the ones the Electron client's
/// pylon-e2ee build supports (`Format::SUPPORTED`). The node refuses a client without its own
/// format, so this has to follow that list.
const E2EE_FORMATS: &[u8] = &[1];

/// How long a pushed voice ticket may take, as the Electron client waits for one.
const TICKET_WAIT: Duration = Duration::from_secs(10);

/// How long the backend may take to confirm our leave before the event socket closes anyway.
const LEAVE_WAIT: Duration = Duration::from_secs(5);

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
    /// Ctrl-C or `--for`: the loop stops at its next turn.
    Stopped,
    /// The outage reached its give-up meanwhile.
    GaveUp,
}

/// Why the session stopped on our side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Interrupted,
    TimeUp,
}

impl Stop {
    fn describe(self) -> &'static str {
        match self {
            Stop::Interrupted => "interrupted",
            Stop::TimeUp => "--for elapsed",
        }
    }
}

/// What the event loop hands on.
enum Input {
    Event(EventFrame),
    EventsClosed(Option<(u16, String)>),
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
    /// The microphone chain's speaking decision changed.
    Speaking,
    /// A runtime command from a GUI host.
    Command(CallCommand),
}

/// Why the voice session can't go on as it is.
#[derive(Debug)]
enum Fault {
    /// The socket or the session is lost: `life::plan` says what comes next.
    Lost(Loss, String),
    /// The stay in the channel is over.
    Fatal(String),
}

/// The session broke on our side: a new one takes its place.
fn broken(reason: impl Into<String>) -> Fault {
    Fault::Lost(Loss::Broken, reason.into())
}

/// The event socket (its task keeps the heartbeat), the voice socket once there is one, the
/// receiving and microphone sessions' events once they are open, and what ends the stay on our
/// side: Ctrl-C and `--for`.
struct Link {
    events: EventSocket,
    voice: Option<Ws>,
    /// When the voice socket last brought anything, and how many of the node's pings.
    voice_heard: Heard,
    media: Option<UnboundedReceiver<MediaInput>>,
    mic: Option<UnboundedReceiver<MicEvent>>,
    device: Option<UnboundedReceiver<AudioEvent>>,
    /// A wake-up for each change of the microphone chain's speaking decision.
    speaking: Option<UnboundedReceiver<bool>>,
    /// Runtime commands from a GUI host.
    commands: Option<UnboundedReceiver<CallCommand>>,
    interrupt: watch::Receiver<bool>,
    stop_at: Option<Instant>,
    nonces: u64,
    /// We sent an op 5 into the channel, so we owe an op 5 out of it.
    declared: bool,
}

pub async fn join_with_hooks(args: Join, password: String, hooks: CallHooks) -> Result<(), String> {
    let CallHooks {
        video_output,
        commands,
        events,
        quiet_stdout,
    } = hooks;
    let _quiet = QuietGuard::set(quiet_stdout);
    let mut interrupt = watch_interrupts();
    let tls = net::tls_config();
    let login = net::login(&tls, &args.host, &args.user, &password);
    let Some(login) = until_interrupted(&mut interrupt, login).await else {
        info!("interrupted while logging in");
        return Ok(());
    };
    let login = login?;
    drop(password);
    let me = login.client.id.clone();
    info!(client = %me, user = %args.user, "logged in");

    let url = events::event_socket_url(&args.host);
    let connecting = net::connect(&tls, &url);
    let Some(events_ws) = until_interrupted(&mut interrupt, connecting).await else {
        info!("interrupted while connecting the event socket");
        return Ok(());
    };
    let mut link = Link {
        events: EventSocket::start(events_ws?),
        voice: None,
        voice_heard: Heard::now(),
        media: None,
        mic: None,
        device: None,
        speaking: None,
        commands,
        interrupt,
        stop_at: None,
        nonces: 0,
        declared: false,
    };
    // From here every way out leaves through `leave`, whatever stopped the session.
    let mut channel = None;
    let video_output = video_output.map(|b| std::sync::Arc::new(std::sync::Mutex::new(b)));
    let outcome = session(
        &mut link,
        &tls,
        &args,
        &login.access_token,
        &me,
        &mut channel,
        video_output,
        events,
    )
    .await;
    link.leave(&me).await;
    link.events.close(CLOSE_WAIT).await;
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

/// Identifies on the event socket, finds the channel (into `found`) and holds its voice session.
#[allow(clippy::too_many_arguments)]
async fn session(
    link: &mut Link,
    tls: &rustls::ClientConfig,
    args: &Join,
    token: &str,
    me: &Snowflake,
    found: &mut Option<Channel>,
    video_output: Option<SharedVideoOutputBuilder>,
    ui_events: Option<CallEventSink>,
) -> Result<(), String> {
    link.send_events(events::identify(token, Some(CLIENT_NAME)))
        .await?;
    let ready = match link.ready().await? {
        Ok(ready) => ready,
        Err(stop) => {
            info!("{} before the event socket was ready", stop.describe());
            return Ok(());
        }
    };
    let channel = find_voice_channel(&ready.channels, &args.channel)
        .ok_or_else(|| format!("no voice channel {:?} on {}", args.channel, args.host))?;
    info!(channel = %channel.id, name = %channel.name, "voice channel");
    let channel = found.insert(channel.clone());
    in_channel(
        link,
        tls,
        &ready,
        me,
        channel,
        args,
        video_output,
        ui_events,
    )
    .await
}

/// Joins `channel`, holds its voice session as `args` ask (how long, the dump, the tone), and
/// returns once we stop or the stay ends.
#[allow(clippy::too_many_arguments)]
async fn in_channel(
    link: &mut Link,
    tls: &rustls::ClientConfig,
    ready: &Ready,
    me: &Snowflake,
    channel: &Channel,
    args: &Join,
    video_output: Option<SharedVideoOutputBuilder>,
    ui_events: Option<CallEventSink>,
) -> Result<(), String> {
    let (stay, dump, tone) = (args.stay, args.dump_opus.clone(), args.tone);
    // The devices first: one that cannot be opened ends the run before it joins.
    let mic_setup = args.mic.as_deref().map(|device| MicSetup {
        device,
        settings: args.processing,
        reference: args.echo_reference,
    });
    let opened = audio::open(
        mic_setup,
        args.speaker.as_deref(),
        args.volume.unwrap_or(1.0),
        args.gains.iter().copied().collect(),
    )?;
    let (audio, feeder) = (opened.audio, opened.feeder);
    link.device = Some(opened.notes);
    let decodes = (!args.watch.kinds.is_empty())
        .then(|| probe(&args.watch))
        .flatten();
    let watch = video_caps::watched(args.watch.clone(), decodes.as_ref());
    if watch.kinds.is_empty() && !args.watch.kinds.is_empty() {
        warn!("nothing is decoded here and nothing is captured: no video is received");
        emit(json!({
            "event": "video_not_decoded",
            "error": "nothing is decoded here: no video is received",
        }));
    }
    let captured = opened.mic.map(|(source, speaking, changes)| {
        link.speaking = Some(changes);
        (source, speaking)
    });
    let names: HashMap<Snowflake, String> = ready
        .clients
        .iter()
        .map(|client| (client.id.clone(), client.name.clone()))
        .collect();

    // The join from no channel mints the first ticket. A join while the backend already has us
    // in voice (another device, an earlier run) mints none, so that one asks with op 14 too.
    let already = ready
        .voice_states
        .iter()
        .find(|state| &state.client_id == me)
        .and_then(|state| state.channel_id.clone());
    // Without a tone or a captured microphone there is no microphone: in muted, so nobody waits
    // on a voice that cannot come. With one, unmuted, so the node lets the microphone through.
    // Never deafened, since the session receives.
    let join_nonce = link.nonce();
    let self_mute = tone.is_none() && captured.is_none();
    link.send_events(events::join_voice(
        &channel.id,
        self_mute,
        false,
        &join_nonce,
    ))
    .await?;
    link.declared = true;
    let ticket_nonce = match &already {
        Some(current) => {
            info!(%current, "already in voice: asking for a ticket with op 14");
            let nonce = link.nonce();
            link.send_events(events::request_voice_ticket(&nonce))
                .await?;
            Some(nonce)
        }
        None => None,
    };

    let wait = TicketWait {
        join_nonce: &join_nonce,
        ticket_nonce: ticket_nonce.as_deref(),
    };
    let ticket = match link.wait_ticket(&wait).await? {
        Ok(ticket) => ticket,
        Err(stop) => {
            info!("{} before the voice ticket came", stop.describe());
            return Ok(());
        }
    };

    let client_id = me
        .as_u64()
        .ok_or_else(|| format!("our client id {me} is no u64"))?;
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
    if let Some(sink) = &ui_events {
        sink(CallEvent::Joined {
            channel_id: channel.id.as_str().to_string(),
            channel_name: channel.name.clone(),
            me: me.as_str().to_string(),
        });
        sink(CallEvent::AudioState {
            muted: self_mute,
            deafened: false,
        });
    }
    let mut voice = VoiceSession {
        matcher: RequestMatcher::default(),
        life: Resumable::new(),
        recovery: Recovery::new(),
        state: VoiceChannelState::new(),
        names: names.clone(),
        me: me.clone(),
        channel: channel.id.clone(),
        identify: None,
        capabilities: None,
        ready_at: None,
        became_ready: None,
        call: Call::new(client_id),
        media: Media::new(me.clone(), dump.clone(), feeder)
            .with_media_via(args.media_via)
            .with_watch(watch.clone())
            .with_decoding(decodes.clone())
            .with_hooks(video_output.clone(), ui_events.clone(), names, false),
        mic: None,
        microphone,
        audio,
        echo_reference: args.echo_reference,
        dump,
        tls: tls.clone(),
        via: args.voice_via.clone(),
        media_via: args.media_via,
        watch,
        decodes,
        watch_nonces: HashMap::new(),
        video_output,
        ui_events,
        muted: self_mute,
        deafened: false,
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
    };
    voice.mic = voice.new_mic();

    let outcome = match voice.open_session(link, ticket).await {
        Ok(()) => Ok(()),
        Err(fault) => voice.fault(link, fault).await,
    };
    let outcome = match outcome {
        Ok(()) => voice.run(link, stay).await,
        Err(error) => Err(error),
    };
    voice.shutdown(link).await;
    outcome
}

/// What this machine decodes on the GPU `watch` names, asked once before joining and waited for
/// within the GPU's deadline, said as a line; `None` when it did not answer in time, and then
/// nothing is decoded and no video codec is stated.
fn probe(watch: &WatchVideo) -> Option<DecodeProbe> {
    let adapter = watch.decode_adapter.clone().map_or(
        pylon_media::video::decode::DecodeAdapter::System,
        pylon_media::video::decode::DecodeAdapter::Named,
    );
    let answer =
        pylon_media::video::watch::probe_within(crate::watch::LAYOUT, &adapter, GPU_DEADLINE);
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
    // A probe that found no surface says why only in the log; the device's own refusal names what
    // is wrong with the adapter (a path or name that is none, the adapters DXGI lists).
    let error = answer
        .as_ref()
        .filter(|probe| !probe.surfaces)
        .and_then(|_| open_error_within(crate::watch::LAYOUT, &adapter, GPU_DEADLINE));
    emit(json!({
        "event": "video_decode_probe",
        "adapter": watch.decode_adapter,
        "answered": answer.is_some(),
        "decode": decode,
        "surfaces": answer.as_ref().map(|probe| probe.surfaces),
        "error": error,
    }));
    answer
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
struct VoiceSession {
    matcher: RequestMatcher,
    /// The session's id, resume token and place in its event stream.
    life: Resumable,
    /// The attempts of the current outage.
    recovery: Recovery,
    state: VoiceChannelState,
    names: HashMap<Snowflake, String>,
    me: Snowflake,
    channel: Snowflake,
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
    /// What the microphone sends, for each session's microphone to send in turn.
    microphone: Option<MicInput>,
    /// The devices, with `--mic` or `--speaker`. Open for the whole stay.
    audio: VoiceAudio,
    /// The echo reference the chain was opened with, for its lines.
    echo_reference: EchoReference,
    dump: Option<PathBuf>,
    tls: rustls::ClientConfig,
    via: Option<String>,
    /// Diagnostic: where the media transports send instead of the node (`--media-via`).
    media_via: Option<SocketAddr>,
    /// Other members' video received (`--watch`).
    watch: WatchVideo,
    /// What this machine decodes, asked once before joining when watching.
    decodes: Option<DecodeProbe>,
    /// The op 9s of this session waiting for their answer, by nonce: the stream each asked to
    /// watch.
    watch_nonces: HashMap<String, StreamKey>,
    video_output: Option<SharedVideoOutputBuilder>,
    ui_events: Option<CallEventSink>,
    muted: bool,
    deafened: bool,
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
    /// Holds the stay until we stop or it ends.
    async fn run(&mut self, link: &mut Link, stay: Option<Duration>) -> Result<(), String> {
        loop {
            let phase = self.phase(link);
            let deadline = self
                .timers
                .next(&self.pending(), phase)
                .map(Instant::from_std);
            let step = match link.next(deadline).await? {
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
                Input::Event(frame) => self.on_event(link, &frame).await,
                Input::EventsClosed(close) => {
                    return Err(format!(
                        "event socket closed: {}",
                        describe_close(Socket::Events, close)
                    ));
                }
                Input::Deadline => self.on_deadline(link).await,
                // A path that died is restarted from `flush`; one lost for good ends the session.
                Input::Media(MediaInput::Received(event)) => match self.media.event(event) {
                    Ok(()) => self.paths_changed(link).await,
                    Err(lost) => Err(broken(lost)),
                },
                Input::Media(MediaInput::Video(notice)) => {
                    self.media.video_notice(notice);
                    Ok(())
                }
                Input::Mic(event) => match self.mic.as_mut().map(|mic| mic.event(event)) {
                    Some(Err(lost)) => Err(broken(lost)),
                    _ => self.paths_changed(link).await,
                },
                Input::Device(note) => {
                    // The devices act on it themselves (the echo reference following the output,
                    // a lost device reopened): never a reason for a new voice session.
                    if let Some(line) = event_line(&note, self.echo_reference) {
                        emit(line);
                    }
                    Ok(())
                }
                Input::Speaking => {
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
                    CallCommand::SetMuted(muted) => {
                        self.muted = muted;
                        self.audio.set_muted(muted);
                        self.emit_ui(CallEvent::AudioState {
                            muted: self.muted,
                            deafened: self.deafened,
                        });
                        Ok(())
                    }
                    CallCommand::SetDeafened(deafened) => {
                        self.deafened = deafened;
                        self.media.set_deafened(deafened);
                        self.emit_ui(CallEvent::AudioState {
                            muted: self.muted,
                            deafened: self.deafened,
                        });
                        Ok(())
                    }
                },
            };
            if let Err(fault) = step {
                self.fault(link, fault).await?;
            }
            self.after_deadlines(link);
            self.settle_outage(link);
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

    /// Ends the outage once a session is ready on its socket with its media flowing, and begins
    /// one when a path is found dead while it was.
    fn settle_outage(&mut self, link: &Link) {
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
            }
            OutageTurn::Over { attempts } => {
                let Some(outage) = self.outage.take() else {
                    return;
                };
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
                emit(line);
            }
        }
    }

    /// Acts on a fault: what is lost is resumed or replaced as `life::plan` says, when the
    /// recovery's schedule says; a fatal one ends the stay.
    async fn fault(&mut self, link: &mut Link, fault: Fault) -> Result<(), String> {
        let (loss, reason) = match fault {
            Fault::Fatal(reason) => return Err(reason),
            Fault::Lost(loss, reason) => (loss, reason),
        };
        let now = StdInstant::now();
        if let Some(mut voice) = link.voice.take() {
            // A socket we give up on is closed; one already closed just goes.
            if !matches!(loss, Loss::Closed(_)) {
                net::close(&mut voice, Duration::ZERO).await;
            }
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
                Err(format!("voice ended: {reason}"))
            }
            Plan::Update => Err(format!("this client can no longer join voice: {reason}")),
            Plan::Resume => {
                if !self.life.is_detached() {
                    self.life.detach(&mut self.matcher, &reason);
                    let effects = self.call.detach();
                    self.apply_effects(effects).map_err(fault_reason)?;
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
                self.end_session(link, &reason).map_err(fault_reason)?;
                // A resume the node refused: the new session follows at once.
                self.schedule(Attempt::Fresh, was_resuming)
            }
        }
    }

    /// Schedules the next attempt, or gives up.
    fn schedule(&mut self, kind: Attempt, immediate: bool) -> Result<(), String> {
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
            Next::GiveUp => Err(self.give_up(now)),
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
                    Awaited::GaveUp => return Err(Fault::Fatal(self.give_up(StdInstant::now()))),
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
                    .map_err(Fault::Fatal)?;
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
        let endpoint = ticket.voice_endpoint.as_deref().ok_or_else(|| {
            Fault::Fatal(
                "the backend sent no voice_endpoint: it has no reachable voice node".into(),
            )
        })?;
        let url = voice_socket_url(endpoint)
            .ok_or_else(|| Fault::Fatal(format!("unusable voice_endpoint {endpoint:?}")))?;
        info!(%url, via = ?self.via, "voice ticket received; opening the voice socket");
        let connecting =
            dial::connect_voice(&self.tls, &url, self.via.as_deref(), ESTABLISH_TIMEOUT);
        let give_up = self.recovery.give_up_at();
        let socket = match link.until_stopped(connecting, give_up).await {
            Awaited::Stopped => return Ok(()),
            Awaited::GaveUp => return Err(Fault::Fatal(self.give_up(StdInstant::now()))),
            Awaited::Done(socket) => {
                socket.map_err(|error| Fault::Lost(Loss::Unreachable, error))?
            }
        };
        self.url = Some(url);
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

    /// Tears the current session down without its socket, and readies a new one in its place:
    /// the transports, sinks and microphone go (the node already ended the session, or holds one
    /// we no longer take up); the playback, the devices and the call's member stay, and the new
    /// receiving session and microphone start from the member's keys.
    fn end_session(&mut self, link: &mut Link, reason: &str) -> Result<(), Fault> {
        if !self.live {
            return Ok(());
        }
        self.live = false;
        info!(reason, "the voice session is over: tearing its media down");
        self.matcher.close(reason);
        let _ = self.matcher.take_settled();
        link.mic = None;
        if let Some(mut mic) = self.mic.take() {
            mic.close(&mut self.call);
        }
        link.media = None;
        let feeder = self.media.close();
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
        self.media = Media::new(self.me.clone(), self.dump.clone(), feeder)
            .with_media_via(self.media_via)
            .with_watch(self.watch.clone())
            .with_decoding(self.decodes.clone())
            .with_hooks(
                self.video_output.clone(),
                self.ui_events.clone(),
                self.names.clone(),
                self.deafened,
            );
        // The new session asks for its watches again. A grant still on its way for the old one
        // is taken as one nothing waits for; a refusal of then is not the new session's.
        self.watch_nonces.clear();
        for key in self.call.receive_keys() {
            self.media.key(key);
        }
        emit(json!({ "event": "voice_session_ended", "reason": reason }));
        self.mic = self.new_mic();
        Ok(())
    }

    /// The microphone for a new session, seeded with the member's sending key.
    /// The old one is closed first: the captured source runs in one session at a time.
    fn new_mic(&self) -> Option<Mic> {
        let mut mic = Mic::new(self.microphone.clone()?).with_media_via(self.media_via);
        let (sending, media_ready) = self.call.sending();
        if sending.is_some() {
            mic.sending_key(sending);
        }
        mic.media_ready(media_ready);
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
            Timer::GiveUp => Err(Fault::Fatal(self.give_up(now))),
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
        }
    }

    /// An event socket frame: a stream's watch granted or refused, a new session's ticket, or the
    /// backend's word on our voice state.
    async fn on_event(&mut self, link: &mut Link, frame: &EventFrame) -> Result<(), Fault> {
        if self.watch_answer(frame) {
            return self.flush(link).await;
        }
        if let Some((nonce, _)) = &self.ticket_wait {
            let wait = TicketWait {
                join_nonce: nonce,
                ticket_nonce: None,
            };
            match wait.step(frame).map_err(Fault::Fatal)? {
                TicketStep::Ticket(ticket) => {
                    self.ticket_wait = None;
                    return self.open_session(link, ticket).await;
                }
                TicketStep::Refused {
                    message,
                    not_in_voice: true,
                } => {
                    emit(json!({ "event": "voice_stopped", "reason": message, "leave": false }));
                    link.declared = false;
                    return Err(Fault::Fatal(format!(
                        "no longer in a voice channel: {message}"
                    )));
                }
                TicketStep::Refused { message, .. } => {
                    self.ticket_wait = None;
                    return Err(Fault::Lost(Loss::Unreachable, message));
                }
                TicketStep::Other => {}
            }
        }
        on_dispatch_in_voice(frame, &self.me).map_err(Fault::Fatal)
    }

    /// A voice socket frame.
    async fn on_voice(
        &mut self,
        link: &mut Link,
        text: &str,
        stay: Option<Duration>,
    ) -> Result<(), Fault> {
        self.receive(text)?;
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

    /// Pauses the microphone and reports it not speaking; then closes it and the send transport,
    /// then the sinks and the receive transport on the node while the voice socket is still
    /// there, waiting up to `CLOSE_WAIT` for each TransportClosed; then the sessions, the
    /// microphone's kid, and the call's keys.
    async fn shutdown(&mut self, link: &mut Link) {
        // Before anything closes: the microphone sends nothing more, and is not speaking.
        if let Some(mic) = &mut self.mic {
            mic.silence(&mut self.matcher);
        }
        // The devices stop before the transports close: the capture first, then the playback,
        // which fades out.
        self.audio.stop();
        link.device = None;
        if link.voice.is_some() && !self.matcher.is_detached() {
            let mut closing = Vec::new();
            if let Some(mic) = &mut self.mic {
                closing.extend(mic.shutdown(&mut self.matcher));
            }
            closing.extend(self.media.shutdown(&mut self.matcher));
            if self.flush_leaving(link).await.is_ok() && !closing.is_empty() {
                self.wait_settled(link, closing).await;
            }
        }
        if let Some(mic) = &mut self.mic {
            mic.close(&mut self.call);
            info!("sending stopped");
        }
        link.media = None;
        link.mic = None;
        let _ = self.media.close();
        self.call.leave();
        info!("receiving stopped");
    }

    /// Reads the voice socket until every one of `tickets` settles, it closes, or `CLOSE_WAIT`
    /// passes. Ctrl-C and `--for` have already fired by now, so this reads the socket alone.
    async fn wait_settled(&mut self, link: &mut Link, mut tickets: Vec<Ticket>) {
        let deadline = Instant::now() + CLOSE_WAIT;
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
            mic.begin(&mut self.matcher, || call.register_engine())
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
        }
        for request in self.matcher.take_outgoing() {
            debug!(request = request.name(), "voice request");
            link.send_voice(request.to_json(), interruptible)
                .await
                .map_err(|error| Fault::Lost(Loss::Closed(None), error))?;
        }
        if let Some(line) = self.call.status_line() {
            emit(line);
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
                    link.send_events(events::watch_stream(&key, &nonce))
                        .await
                        .map_err(Fault::Fatal)?;
                    info!(stream_key = %key, %nonce, "asking to watch the stream (op 9)");
                    emit(json!({ "event": "stream_watch_asked", "stream_key": key }));
                    self.watch_nonces.insert(nonce, key);
                }
                WatchRequest::StopWatching(key) => {
                    link.send_events(events::stop_watching_stream(&key))
                        .await
                        .map_err(Fault::Fatal)?;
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

    fn receive(&mut self, text: &str) -> Result<(), Fault> {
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
            Handled::Event => self.apply(&frame.message)?,
            Handled::Answer => {}
        }
        for settled in self.matcher.take_settled() {
            if self.life.settled(&settled) {
                self.resumed()?;
            } else if Some(settled.ticket) == self.identify {
                self.on_identified(settled.outcome)?;
            } else if Some(settled.ticket) == self.capabilities {
                self.on_capabilities(settled.outcome)?;
            } else if let Some(mic) = &mut self.mic
                && mic.settled(&settled, &mut self.matcher).map_err(broken)?
            {
                // The microphone's own request, taken.
            } else if !self
                .media
                .settled(&settled, &mut self.matcher, &self.names)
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
                    if let Some(mic) = &mut self.mic {
                        mic.sending_key(key);
                    }
                }
                Effect::MediaReady(ready) => {
                    if let Some(mic) = &mut self.mic {
                        mic.media_ready(ready);
                    }
                }
                Effect::Fatal(fatal) => {
                    warn!(reason = %fatal.reason, detail = %fatal.detail, "encryption failed");
                    emit(json!({
                        "event": "e2ee_fatal",
                        "reason": fatal.reason.as_str(),
                        "detail": fatal.detail,
                    }));
                    return Err(Fault::Fatal(format!(
                        "the call's encryption failed ({}): {}",
                        fatal.reason, fatal.detail
                    )));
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
            .map_err(|error| Fault::Fatal(error.to_string()))?;
        let video = !self.watch.kinds.is_empty();
        let set = video
            .then(|| video_caps::stated_set(self.watch.capture.is_some(), self.decodes.as_ref()));
        if let Some(set) = &set {
            capabilities = video_caps::with_video_set(capabilities, &router_capabilities, set);
        }
        if let Some(mic) = &mut self.mic {
            mic.set_router_capabilities(router_capabilities.clone());
        }
        self.media.set_router_capabilities(router_capabilities);
        info!(
            codecs = capabilities["codecs"].as_array().map_or(0, Vec::len),
            header_extensions = capabilities["headerExtensions"].as_array().map_or(0, Vec::len),
            e2ee_formats = ?E2EE_FORMATS,
            video = ?set,
            "sending SetCapabilities"
        );
        debug!(%capabilities, "SetCapabilities capabilities");
        self.capabilities = Some(
            self.matcher
                .request(Request::SetCapabilities {
                    capabilities,
                    e2ee_formats: E2EE_FORMATS.to_vec(),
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
                Ok(())
            }
            Outcome::Failed(error) if error.update_required() => Err(Fault::Fatal(format!(
                "the node's E2EE frame format is not in {E2EE_FORMATS:?}: update required ({error})"
            ))),
            other => Err(broken(format!("SetCapabilities failed: {other:?}"))),
        }
    }

    fn emit_ui(&self, event: CallEvent) {
        if let Some(sink) = &self.ui_events {
            sink(event);
        }
    }

    fn emit_members(&self) {
        let Some(sink) = &self.ui_events else {
            return;
        };
        let list = std::iter::once(&self.me)
            .chain(self.state.clients.iter())
            .map(|id| {
                let is_me = id == &self.me;
                MemberSummary {
                    client_id: id.as_str().to_string(),
                    display_name: self
                        .names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| id.as_str().to_string()),
                    muted: is_me && self.muted,
                    deafened: is_me && self.deafened,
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
    fn apply(&mut self, message: &ServerMessage) -> Result<(), Fault> {
        match message {
            ServerMessage::Channel(snapshot) => self.apply_snapshot(snapshot)?,
            ServerMessage::ClientsJoined { clients } => {
                let joined = self.state.add_clients(clients);
                if !joined.is_empty() {
                    emit(json!({
                        "event": "clients_joined",
                        "channel_id": self.state.channel_id,
                        "clients": self.named(&joined),
                        "members": self.members(),
                    }));
                    self.emit_members();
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
                    self.emit_members();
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
                if let Some(removed) = replacement.removed {
                    self.media.sources_removed(&[removed], &mut self.matcher);
                }
                if let Some(added) = replacement.added {
                    self.media.sources_added(&[added], &mut self.matcher);
                }
            }
            ServerMessage::SourceUpdated { source } => {
                self.state.update_source(source);
            }
            ServerMessage::Codecs { codecs } => self.state.set_codecs(Some(codecs.clone())),
            ServerMessage::Speakers { speakers } => {
                let diff = self.state.set_speakers(speakers);
                debug!(started = ?diff.started, stopped = ?diff.stopped, "speakers");
            }
            ServerMessage::Group(event) => {
                debug!(event = ?event, "group event");
                let effects = self.call.event(event);
                self.apply_effects(effects)?;
            }
            ServerMessage::Closed { nodes } => {
                debug!(?nodes, "closed");
                if let Some(mic) = &mut self.mic {
                    mic.closed(nodes).map_err(broken)?;
                }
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
    fn apply_snapshot(&mut self, snapshot: &ChannelSnapshot) -> Result<(), Fault> {
        let first = !self.state.has_snapshot;
        let previous = self.state.channel_id.clone();
        let diff = self.state.apply_snapshot(snapshot);
        let moved = previous.is_some_and(|previous| previous != snapshot.channel_id);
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
        self.emit_members();
        if first {
            // The transport first, so the node has it before any key reaches us.
            self.media.start(&mut self.matcher).map_err(broken)?;
        }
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

/// The reason inside a fault, for a step that can only end the stay.
fn fault_reason(fault: Fault) -> String {
    match fault {
        Fault::Fatal(reason) | Fault::Lost(_, reason) => reason,
    }
}

impl Link {
    fn nonce(&mut self) -> String {
        self.nonces += 1;
        format!("c-{}", self.nonces)
    }

    /// Sends on the event socket within `net::SEND_TIMEOUT`. A Ctrl-C abandons the send, and
    /// the session stops on it at its next turn, so a peer that stopped reading cannot swallow it.
    async fn send_events(&mut self, text: String) -> Result<(), String> {
        let send = self.events.send(text);
        until_interrupted(&mut self.interrupt, send)
            .await
            .unwrap_or(Ok(()))
    }

    /// Sends on the voice socket within `net::SEND_TIMEOUT`; `interruptible` as `send_events`.
    async fn send_voice(&mut self, text: String, interruptible: bool) -> Result<(), String> {
        let voice = self.voice.as_mut().ok_or("no voice socket")?;
        let send = net::send_text(voice, text);
        if !interruptible {
            return send.await;
        }
        until_interrupted(&mut self.interrupt, send)
            .await
            .unwrap_or(Ok(()))
    }

    /// `work`'s result, unless Ctrl-C or `--for` comes first (the loop stops on either at its
    /// next turn), or the outage's give-up.
    async fn until_stopped<T>(
        &mut self,
        work: impl Future<Output = T>,
        give_up: Option<StdInstant>,
    ) -> Awaited<T> {
        let stop_at = self.stop_at;
        tokio::select! {
            biased;
            () = interrupted(&mut self.interrupt) => Awaited::Stopped,
            () = sleep_until_some(stop_at) => Awaited::Stopped,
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
            Events(Received),
            Voice(Result<Incoming, String>),
            Media(Option<MediaInput>),
            Mic(Option<MicEvent>),
            Device(Option<AudioEvent>),
            Speaking(Option<bool>),
            Command(Option<CallCommand>),
        }
        loop {
            let silent_at = self
                .voice
                .as_ref()
                .map(|_| voice_silent_at(self.voice_heard.at));
            let got = {
                let interrupt = &mut self.interrupt;
                let events = &mut self.events;
                let voice = &mut self.voice;
                let heard = &mut self.voice_heard;
                let media = &mut self.media;
                let mic = &mut self.mic;
                let device = &mut self.device;
                let speaking = &mut self.speaking;
                let commands = &mut self.commands;
                tokio::select! {
                    biased;
                    () = interrupted(interrupt) => Got::Interrupted,
                    () = sleep_until_some(self.stop_at) => Got::TimeUp,
                    () = sleep_until_some(deadline) => Got::Deadline,
                    received = events.receive() => Got::Events(received),
                    incoming = receive_some(voice, heard) => Got::Voice(incoming),
                    event = receive_media(media) => Got::Media(event),
                    event = receive_media(mic) => Got::Mic(event),
                    note = receive_media(device) => Got::Device(note),
                    change = receive_media(speaking) => Got::Speaking(change),
                    cmd = receive_media(commands) => Got::Command(cmd),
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
                Got::Events(received) => match received {
                    Received::Frame(frame) => return Ok(Input::Event(frame)),
                    Received::Closed(close) => return Ok(Input::EventsClosed(close)),
                    Received::Failed(error) => return Err(error),
                },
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
                Got::Speaking(Some(_)) => return Ok(Input::Speaking),
                Got::Command(None) => self.commands = None,
                Got::Command(Some(cmd)) => return Ok(Input::Command(cmd)),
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

    /// Op 15, then the Ready dispatch, within `READY_WAIT`; or why we stopped first. The event
    /// socket's task starts the heartbeat on op 15.
    async fn ready(&mut self) -> Result<Result<Ready, Stop>, String> {
        let deadline = Instant::now() + READY_WAIT;
        loop {
            match self.next(Some(deadline)).await? {
                Input::Event(frame) if frame.op == op::IDENTIFIED => {
                    let identified: Identified = serde_json::from_value(frame.data)
                        .map_err(|error| format!("op 15 does not read: {error}"))?;
                    info!(
                        session = %identified.session_id,
                        heartbeat_ms = identified.heartbeat_interval_ms,
                        "event socket identified"
                    );
                }
                Input::Event(frame)
                    if frame.op == op::DISPATCH && frame.event.as_deref() == Some("Ready") =>
                {
                    return serde_json::from_value(frame.data)
                        .map(Ok)
                        .map_err(|error| format!("Ready does not read: {error}"));
                }
                Input::Event(frame) if frame.op == op::ERROR => {
                    return Err(format!("event socket refused us: {}", frame.data));
                }
                Input::Event(_) => {}
                Input::EventsClosed(close) => {
                    return Err(format!(
                        "event socket closed: {}",
                        describe_close(Socket::Events, close)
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
                | Input::Command(_)
                | Input::Mic(_)
                | Input::Speaking => {}
                Input::Device(note) => {
                    if let Some(line) = event_line(&note, EchoReference::Own) {
                        emit(line);
                    }
                }
            }
        }
    }

    /// The ticket `wait` asks for, or the refusal of its request.
    async fn wait_ticket(
        &mut self,
        wait: &TicketWait<'_>,
    ) -> Result<Result<VoiceTicket, Stop>, String> {
        let deadline = Instant::now() + TICKET_WAIT;
        loop {
            match self.next(Some(deadline)).await? {
                Input::Event(frame) => match wait.step(&frame)? {
                    TicketStep::Ticket(ticket) => return Ok(Ok(ticket)),
                    TicketStep::Refused { message, .. } => return Err(message),
                    TicketStep::Other => {}
                },
                Input::EventsClosed(close) => {
                    return Err(format!(
                        "event socket closed: {}",
                        describe_close(Socket::Events, close)
                    ));
                }
                Input::Stop(stop) => return Ok(Err(stop)),
                Input::Deadline => {
                    return Err(format!(
                        "no voice ticket within {} s",
                        TICKET_WAIT.as_secs()
                    ));
                }
                Input::Voice(_)
                | Input::VoiceClosed(_)
                | Input::VoiceSilent
                | Input::Media(_)
                | Input::Command(_)
                | Input::Mic(_)
                | Input::Speaking => {}
                Input::Device(note) => {
                    if let Some(line) = event_line(&note, EchoReference::Own) {
                        emit(line);
                    }
                }
            }
        }
    }

    /// Leaves as the Electron client does: the voice socket closes, then op 5 out of voice. Then
    /// waits for the backend's VoiceStateUpdate saying so, so the event socket doesn't close
    /// before the backend has acted on it. Every step has its time limit, and a Ctrl-C does not
    /// cut any short: the leave is what Ctrl-C asks for. Only a second one ends the process
    /// before the leave is done (`watch_interrupts`). No op 5 when another device took voice
    /// over or we were kicked (`declared` cleared).
    async fn leave(&mut self, me: &Snowflake) {
        if let Some(mut voice) = self.voice.take() {
            net::close(&mut voice, CLOSE_WAIT).await;
            info!(node_pings = self.voice_heard.pings, "voice socket closed");
        }
        if !self.declared {
            return;
        }
        let nonce = self.nonce();
        if let Err(error) = self.events.send(events::leave_voice(&nonce)).await {
            warn!("could not send the leave: {error}");
            return;
        }
        let deadline = Instant::now() + LEAVE_WAIT;
        loop {
            let frame = match timeout_at(deadline, self.events.receive()).await {
                Err(_) => {
                    warn!("the backend did not confirm the leave within {LEAVE_WAIT:?}");
                    return;
                }
                Ok(Received::Failed(error)) => {
                    warn!("event socket while leaving: {error}");
                    return;
                }
                Ok(Received::Closed(close)) => {
                    warn!(
                        "event socket closed while leaving: {}",
                        describe_close(Socket::Events, close)
                    );
                    return;
                }
                Ok(Received::Frame(frame)) => frame,
            };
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
                if is_ticket_request_op(error.op) && (ours || refusal.is_some()) {
                    return Ok(TicketStep::Refused {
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

/// Watches Ctrl-C: the first sets the flag the session stops on, so it leaves; a second, while
/// that leave is still going, ends the process at once. A first one that comes while a leave for
/// another reason is under way has nothing left to start: that leave goes on to its end (each of
/// its steps time limited), and the process exits with that leave's status; a Ctrl-C after it
/// ends the process at once, as above.
fn watch_interrupts() -> watch::Receiver<bool> {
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

/// `work`'s result, or `None` when Ctrl-C comes first.
async fn until_interrupted<T>(
    interrupt: &mut watch::Receiver<bool>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = interrupted(interrupt) => None,
        done = work => Some(done),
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
mod tests {
    use super::*;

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
        // A ticket refusal code ends it whatever the nonce; another request's error does not.
        // Not being in voice any more is told apart: no retry fixes it.
        assert!(matches!(
            refusal(op::REQUEST_VOICE_TICKET, "not_in_voice", None),
            TicketStep::Refused {
                not_in_voice: true,
                ..
            }
        ));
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
        VoiceSession {
            matcher: RequestMatcher::default(),
            life: Resumable::new(),
            recovery: Recovery::new(),
            state: VoiceChannelState::new(),
            names: HashMap::new(),
            me: me.clone(),
            channel: Snowflake::parse("383686472366030848").unwrap(),
            identify: None,
            capabilities: None,
            ready_at: None,
            became_ready: None,
            call: Call::new(100),
            media: Media::new(me, None, None),
            mic: None,
            microphone: None,
            audio,
            echo_reference: EchoReference::Own,
            dump: None,
            tls: net::tls_config(),
            via: None,
            media_via: None,
            watch: WatchVideo::default(),
            decodes: None,
            watch_nonces: HashMap::new(),
            video_output: None,
            ui_events: None,
            muted: false,
            deafened: false,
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
            Err(Fault::Fatal(reason)) if reason.contains("the voice socket closed")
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
}
