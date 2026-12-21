// The receiving side of the session: one receive transport, a pylon-media receiving session on
// it with encryption on, and a sink for each other member's microphone. The transport is made as
// the Electron client makes its receive transport (soup/index.js, `establishSession` and
// `connectTransport`): CreateTransport in the receiving direction, then ConnectTransport with the
// DTLS parameters of our end. Sinks are made once TransportConnected is in (see `sinks`).
//
// The receiving session runs its own thread and hands out std channels: its events are forwarded
// into a tokio channel by a thread of their own, for the session's loop; its packets go to the
// reporter's thread (`report`). With `--watch` each watched video sink is decoded and presented to
// an output that only counts (`watch`); what its decoders tell is forwarded into the same tokio
// channel by a thread of its own. With streams watched each stream's sound gets a sink too: it is
// played as a stream's sound, and that stream's pictures are held to it. A stream's sinks wait for
// the backend's grant to watch it, which the session's loop asks for on the event socket
// (`take_watch_requests`) and hands back here (`watch_granted`, `watch_refused`).

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::Instant,
};

use pylon_media::{
    AudioSinkParams, ICE_RESTART_LIMIT, PlayedClocks, RecvEvent, RecvParams, RecvSession, SinkE2ee,
    SinkId, SourceBinding, VideoSinkParams,
    video::{
        decode::{DecodeAdapter, DecodeProbe},
        watch::{AudioKind, AudioView, VideoEvent, VideoKind, WatchNotice, WatchedSink},
    },
};
use pylon_voice_signal::{
    Create, Direction, LocalId, NodeId, Outcome, RemoteTransportParameters, Request,
    RequestMatcher, ServerMessage, Settled, SinkConfig, SinkLayers, Snowflake, Source, SourceType,
    StreamKey, Ticket,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, info, warn};

use pylon_voice_audio::Feeder;

use crate::{
    CallEvent, CallEventSink, VideoOutputBuilder,
    args::WatchVideo,
    capture, dial,
    e2ee::KeyChange,
    emit,
    path::{Change, Death, Flow, PathLoss, PathWatch, restart_settled},
    report::{Reporter, SinkInfo},
    sinks::{Landed, Retry, Sinks, Step},
    watch::Watching,
};

pub(crate) type SharedVideoOutputBuilder = Arc<Mutex<VideoOutputBuilder>>;

/// The microphone's binding in the frame AAD (lib/e2ee/index.js, `SOURCE_TAG`).
const MICROPHONE_TAG: u8 = 1;

/// A stream's sound's binding in the frame AAD, with the stream's key (lib/e2ee/index.js,
/// `SOURCE_TAG`).
const STREAM_AUDIO_TAG: u8 = 4;

/// What the receiving session's side tells the session's loop: the receiving session's events, and
/// what the decoders of the watched video tell.
#[derive(Debug)]
pub enum MediaInput {
    Received(RecvEvent),
    Video(WatchNotice),
}

/// What the sinks ask of the backend on the event socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchRequest {
    /// The grant to watch this stream (op 9): its answer goes to `watch_granted` or
    /// `watch_refused`.
    Watch(StreamKey),
    /// This stream's grant given back (op 10).
    StopWatching(StreamKey),
}

/// Where the receive transport stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    None,
    /// CreateTransport sent.
    Creating(Ticket),
    /// ConnectTransport sent for the transport `id`.
    Connecting {
        id: LocalId,
        ticket: Ticket,
    },
    Connected(LocalId),
    /// CloseTransport sent.
    Closing,
}

impl Transport {
    fn id(self) -> Option<LocalId> {
        match self {
            Transport::Connecting { id, .. } | Transport::Connected(id) => Some(id),
            _ => None,
        }
    }
}

pub struct Media {
    me: Snowflake,
    transport: Transport,
    sinks: Sinks,
    session: Option<RecvSession>,
    reporter: Option<Reporter>,
    /// The router's capabilities, from RoutingParams.
    router_capabilities: Option<Value>,
    /// Key changes from before the receiving session opened, applied when it opens.
    early_keys: Vec<KeyChange>,
    /// The receiving session's events and the decoders' notices, until the session's loop takes
    /// them.
    events: Option<UnboundedReceiver<MediaInput>>,
    dump: Option<PathBuf>,
    /// Who each sink receives, for its lines.
    infos: HashMap<SinkId, SinkInfo>,
    /// Whether the transport's path is alive.
    path: PathWatch,
    /// The playback, with `--speaker`, until the reporter takes it.
    feeder: Option<Feeder>,
    /// Diagnostic: the address the transport's media goes to instead of the node's (a relay).
    media_via: Option<SocketAddr>,
    /// Diagnostic: other members' video received (`--watch`).
    watch: WatchVideo,
    /// The watched video sinks.
    videos: HashMap<SinkId, Watched>,
    /// What this machine decodes (the decode probe's answer), when watching; none when the probe
    /// did not answer, and then nothing is decoded.
    decodes: Option<DecodeProbe>,
    /// The watched video decoded and counted, once the receiving session is open.
    watching: Option<Watching>,
    /// ConfigureSink requests of `--layers-at` under way, by ticket: (sink, layers).
    layer_requests: HashMap<Ticket, (SinkId, SinkLayers)>,
    /// Threads of the captures and of the pictures' drains, joined at close so every file is
    /// whole.
    threads: Vec<JoinHandle<()>>,
    /// What the sinks ask of the backend, until the session's loop sends it on the event socket.
    watch_requests: Vec<WatchRequest>,
    /// Optional native video output builder for GUI hosts.
    video_output: Option<SharedVideoOutputBuilder>,
    /// Optional typed call event sink for GUI hosts.
    ui_events: Option<CallEventSink>,
    /// Known member display names for `CallEvent::VideoSinkAdded`.
    member_names: HashMap<Snowflake, String>,
    /// Current deafened state (re-applied when a new session opens `Reporter`).
    deafened: bool,
    /// Ensures `CallEvent::VideoRecoveryNeeded` is emitted once per unusable device.
    recovery_reported: bool,
}

/// A watched video sink: its node, and the timed requests still to make.
struct Watched {
    node: LocalId,
    actions: Vec<(Instant, Action)>,
}

#[derive(Debug, Clone, Copy)]
enum Action {
    KeyFrame,
    Layers(SinkLayers),
}

/// The binding a video source's frames are sealed with (lib/e2ee/index.js, `SOURCE_TAG`).
fn video_binding(source: &Source) -> Option<SourceBinding> {
    match source.kind {
        SourceType::Webcam => Some(SourceBinding {
            tag: 2,
            stream_key: None,
        }),
        SourceType::Stream => Some(SourceBinding {
            tag: 3,
            stream_key: Some(source.stream_key.as_ref()?.as_str().to_string()),
        }),
        _ => None,
    }
}

/// The binding an audio source's frames are sealed with: a stream's sound's with the stream's
/// key, without which its frames cannot be opened; otherwise a microphone's.
fn audio_binding(source: Option<&Source>) -> Result<SourceBinding, String> {
    match source {
        Some(source) if source.kind == SourceType::StreamAudio => Ok(SourceBinding {
            tag: STREAM_AUDIO_TAG,
            stream_key: Some(
                source
                    .stream_key
                    .as_ref()
                    .ok_or("a stream's sound without its stream key")?
                    .as_str()
                    .to_string(),
            ),
        }),
        _ => Ok(SourceBinding {
            tag: MICROPHONE_TAG,
            stream_key: None,
        }),
    }
}

/// The audio sinks among `infos`, as what pictures follow sees them: every other member's
/// microphone, and the sound of each watched stream with the stream's key.
fn audio_views<'a>(
    infos: &'a HashMap<SinkId, SinkInfo>,
    videos: &HashMap<SinkId, Watched>,
) -> Vec<AudioView<'a>> {
    let mut views: Vec<AudioView<'a>> = infos
        .values()
        .filter(|info| !videos.contains_key(&info.sink))
        .filter_map(|info| {
            Some(AudioView {
                id: info.sink,
                client: info.sender.as_u64()?,
                kind: match info.stream_key {
                    Some(_) => AudioKind::StreamAudio,
                    None => AudioKind::Microphone,
                },
                stream_key: info.stream_key.as_deref(),
            })
        })
        .collect();
    // Oldest first, as what pictures follow takes them: a webcam follows its owner's newest
    // microphone. The receiving session numbers its sinks in the order added.
    views.sort_by_key(|view| view.id);
    views
}

impl Media {
    pub fn new(me: Snowflake, dump: Option<PathBuf>, feeder: Option<Feeder>) -> Self {
        Self {
            me,
            transport: Transport::None,
            sinks: Sinks::default(),
            session: None,
            reporter: None,
            router_capabilities: None,
            early_keys: Vec::new(),
            events: None,
            dump,
            infos: HashMap::new(),
            path: PathWatch::default(),
            feeder,
            media_via: None,
            watch: WatchVideo::default(),
            videos: HashMap::new(),
            decodes: None,
            watching: None,
            layer_requests: HashMap::new(),
            threads: Vec::new(),
            watch_requests: Vec::new(),
            video_output: None,
            ui_events: None,
            member_names: HashMap::new(),
            deafened: false,
            recovery_reported: false,
        }
    }

    pub fn with_hooks(
        mut self,
        video_output: Option<SharedVideoOutputBuilder>,
        ui_events: Option<CallEventSink>,
        member_names: HashMap<Snowflake, String>,
        deafened: bool,
    ) -> Self {
        self.video_output = video_output;
        self.ui_events = ui_events;
        self.member_names = member_names;
        self.deafened = deafened;
        self
    }

    pub fn set_deafened(&mut self, deafened: bool) {
        self.deafened = deafened;
        if let Some(reporter) = &self.reporter {
            reporter.set_deafened(deafened);
        }
    }

    fn emit_ui(&self, event: CallEvent) {
        if let Some(sink) = &self.ui_events {
            sink(event);
        }
    }

    /// Diagnostic: the transport's media goes to `via` instead of the node's address.
    pub fn with_media_via(mut self, via: Option<SocketAddr>) -> Self {
        self.media_via = via;
        self
    }

    /// Diagnostic: other members' video sources of `watch.kinds` are received too.
    pub fn with_watch(mut self, watch: WatchVideo) -> Self {
        self.sinks = Sinks::watching(watch.kinds.clone());
        self.watch = watch;
        self
    }

    /// The watched video sinks are decoded as `decodes` (the decode probe's answer) says.
    pub fn with_decoding(mut self, decodes: Option<DecodeProbe>) -> Self {
        self.decodes = decodes;
        self
    }

    pub fn set_router_capabilities(&mut self, capabilities: Value) {
        self.router_capabilities = Some(capabilities);
    }

    /// Asks for the receive transport.
    pub fn start(&mut self, matcher: &mut RequestMatcher) -> Result<(), String> {
        if self.transport != Transport::None {
            return Ok(());
        }
        let (ticket, _) = matcher
            .create(Create::Transport {
                direction: Direction::Receive,
            })
            .map_err(|error| format!("CreateTransport: {error}"))?;
        self.transport = Transport::Creating(ticket);
        Ok(())
    }

    /// The receiving session's events and the decoders' notices, once, after it opened.
    pub fn take_events(&mut self) -> Option<UnboundedReceiver<MediaInput>> {
        self.events.take()
    }

    /// A settled request, if it is one of ours: `Ok(false)` when it isn't. An error ends the
    /// session: without the receive transport nothing can be received.
    pub fn settled(
        &mut self,
        settled: &Settled,
        matcher: &mut RequestMatcher,
        names: &HashMap<Snowflake, String>,
    ) -> Result<bool, String> {
        let ticket = settled.ticket;
        if let Some((sink, layers)) = self.layer_requests.remove(&ticket) {
            emit(json!({
                "event": "video_layers_asked",
                "sink": sink,
                "spatial": layers.spatial,
                "temporal": layers.temporal,
                "outcome": format!("{:?}", settled.outcome),
            }));
            return Ok(true);
        }
        if self.path.is_restart(ticket) {
            let session = self.session.as_ref();
            restart_settled(&mut self.path, &settled.outcome, |ice| {
                session
                    .ok_or_else(|| "no receiving session".to_string())?
                    .restart_ice(ice, ICE_RESTART_LIMIT)
                    .map_err(|error| error.to_string())
            });
            return Ok(true);
        }
        match self.transport {
            Transport::Creating(t) if t == ticket => {
                self.transport_made(&settled.outcome, matcher)?;
                return Ok(true);
            }
            Transport::Connecting { id, ticket: t } if t == ticket => {
                match &settled.outcome {
                    Outcome::Answered(ServerMessage::TransportConnected { .. }) => {
                        info!(transport = %id, "receive transport connected");
                        emit(json!({ "event": "transport_connected", "transport": id }));
                        self.transport = Transport::Connected(id);
                        let steps = self.sinks.open();
                        self.take(steps, matcher);
                    }
                    other => return Err(format!("ConnectTransport failed: {other:?}")),
                }
                return Ok(true);
            }
            _ => {}
        }
        match &settled.outcome {
            Outcome::Answered(ServerMessage::Sink {
                node,
                rtp_parameters,
            }) => match self.sinks.landed(ticket, *node) {
                Landed::Unknown => Ok(false),
                Landed::Discard(node) => {
                    debug!(%node, "a sink whose source went while it was made: closing it");
                    self.take(vec![Step::Close(node)], matcher);
                    Ok(true)
                }
                Landed::Start { source, owner } => {
                    self.start_sink(ticket, *node, rtp_parameters, source, owner, matcher, names);
                    Ok(true)
                }
            },
            Outcome::Done if self.sinks.resumed(ticket) => Ok(true),
            outcome => match self.sinks.failed(ticket) {
                Some((source, mut steps)) => {
                    let gone = matches!(outcome, Outcome::Failed(error) if error.source_gone());
                    if gone {
                        debug!(?outcome, "a sink whose source is gone");
                    } else {
                        warn!(request = settled.request, outcome = ?outcome, "a sink failed");
                    }
                    if matches!(outcome, Outcome::Failed(error) if error.denied()) {
                        steps.extend(self.sinks.denied(&source));
                    }
                    self.take(steps, matcher);
                    let error = format!("{outcome:?}");
                    self.retry(&source, settled.request, &error, !gone);
                    Ok(true)
                }
                None => Ok(false),
            },
        }
    }

    /// After `source`'s sink failed in `request`: when it is made again, said on stdout. A sink
    /// whose retries are spent leaves its source unheard; the call goes on.
    fn retry(&mut self, source: &NodeId, request: &str, error: &str, retry: bool) {
        let decision = self.sinks.retry(source, Instant::now(), retry);
        let mut line = json!({
            "event": "sink_failed",
            "source": source,
            "request": request,
            "error": error,
        });
        match decision {
            Retry::After { attempt, delay } => {
                line["retry"] = json!(attempt);
                line["retry_in_ms"] = json!(delay.as_millis() as u64);
            }
            Retry::GaveUp { attempts } => {
                warn!(%source, attempts, "giving up on the sink until the next snapshot");
                line["gave_up_after"] = json!(attempts);
            }
            Retry::No => line["retry"] = json!(null),
        }
        emit(line);
    }

    /// When a failed sink is next made again, or a watched video sink's timed request is due.
    pub fn retry_deadline(&self) -> Option<Instant> {
        [self.sinks.retry_deadline(), self.video_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Makes again the sinks whose wait is over, and the watched video sinks' due requests.
    pub fn retry_due(&mut self, matcher: &mut RequestMatcher) {
        let now = Instant::now();
        let steps = self.sinks.due(now);
        self.take(steps, matcher);
        self.video_due(now, matcher);
    }

    /// A snapshot listed the channel's sources again: every source's sink gets a new budget.
    pub fn snapshot_seen(&mut self) {
        self.sinks.snapshot();
    }

    /// What the sinks ask of the backend, once, for the event socket.
    pub fn take_watch_requests(&mut self) -> Vec<WatchRequest> {
        std::mem::take(&mut self.watch_requests)
    }

    /// The backend granted us a watch of the stream `key` (op 13): its sources' sinks are asked
    /// of the node, or the grant is given back when nothing of the stream is wanted any more.
    pub fn watch_granted(&mut self, key: &StreamKey, matcher: &mut RequestMatcher) {
        info!(stream_key = %key, "watch of the stream granted");
        emit(json!({ "event": "stream_watch_granted", "stream_key": key }));
        let steps = self.sinks.granted(key);
        self.take(steps, matcher);
    }

    /// The backend refused us a watch of the stream `key` (op 0): said, and its sources get no
    /// sink until a new snapshot asks again.
    pub fn watch_refused(&mut self, key: &StreamKey, code: &str, message: &str) {
        warn!(stream_key = %key, code, "watch of the stream refused: {message}");
        emit(json!({
            "event": "stream_watch_refused",
            "stream_key": key,
            "code": code,
            "message": message,
        }));
        self.sinks.refused(key);
    }

    /// The Transport answer: opens the receiving session on it and connects the transport.
    fn transport_made(
        &mut self,
        outcome: &Outcome,
        matcher: &mut RequestMatcher,
    ) -> Result<(), String> {
        let Outcome::Answered(ServerMessage::Transport {
            transport,
            parameters,
        }) = outcome
        else {
            return Err(format!("CreateTransport failed: {outcome:?}"));
        };
        let router_rtp_capabilities = self
            .router_capabilities
            .clone()
            .ok_or("no RoutingParams before the receive transport")?;
        let (mut session, opened, events, packets) = RecvSession::open(RecvParams {
            router_rtp_capabilities,
            transport: dial::media_via(parameters, self.media_via),
            e2ee: true,
            // Voices are played; pictures are received only to be watched for diagnostics.
            video: !self.watch.kinds.is_empty(),
        })
        .map_err(|error| format!("the receiving session did not open: {error}"))?;
        for change in std::mem::take(&mut self.early_keys) {
            apply_key(&mut session, change);
        }
        // Pictures are held to the sounds the playback plays: without `--speaker` none plays, and
        // each picture keeps its own timing.
        let played = self
            .feeder
            .as_ref()
            .map_or_else(|| PlayedClocks::new(0), Feeder::played_clocks);
        let notices = self.start_watching(&session, played);
        let reporter = Reporter::start(packets, self.dump.clone(), self.feeder.take())?;
        if self.deafened {
            reporter.set_deafened(true);
        }
        self.reporter = Some(reporter);
        self.events = Some(forward_media(events, notices)?);
        self.session = Some(session);
        info!(transport = %transport, "receiving session open; connecting the transport");
        emit(json!({ "event": "transport", "transport": transport, "direction": "Receive" }));
        let ticket = matcher
            .request(Request::ConnectTransport {
                transport: *transport,
                transport_parameters: RemoteTransportParameters {
                    dtls_parameters: opened.dtls_parameters,
                },
            })
            .map_err(|error| format!("ConnectTransport: {error}"))?;
        self.path.connecting(Instant::now());
        self.transport = Transport::Connecting {
            id: *transport,
            ticket,
        };
        Ok(())
    }

    /// With `--watch` and something decoded here: the presenter on a counting output, its pictures
    /// held to `played` by `session`'s sender reports. The decoders' notices, to forward.
    fn start_watching(
        &mut self,
        session: &RecvSession,
        played: PlayedClocks,
    ) -> Option<mpsc::Receiver<WatchNotice>> {
        if self.watch.kinds.is_empty() {
            return None;
        }
        let Some(decodes) = self.decodes.clone() else {
            warn!("the decode probe did not answer: watched video is received, not decoded");
            return None;
        };
        let adapter = decode_adapter(&self.watch);
        let started = match &self.video_output {
            Some(builder) => {
                let custom = builder.lock().unwrap_or_else(|e| e.into_inner())(&decodes, &adapter);
                custom.and_then(|custom| {
                    Watching::start_custom(
                        decodes,
                        adapter,
                        played,
                        session.sender_reports(),
                        crate::epoch(),
                        custom,
                    )
                })
            }
            None => Watching::start(
                decodes,
                adapter,
                played,
                session.sender_reports(),
                crate::epoch(),
            ),
        };
        match started {
            Ok((watching, notices)) => {
                self.watching = Some(watching);
                self.recovery_reported = false;
                Some(notices)
            }
            Err(error) => {
                warn!("watched video is received, not decoded: {error}");
                emit(json!({ "event": "video_not_decoded", "error": error }));
                None
            }
        }
    }

    /// What each watched sink follows, after an audio sink came or went.
    fn refollow(&mut self) {
        let audio = audio_views(&self.infos, &self.videos);
        if let Some(watching) = &mut self.watching {
            watching.refollow(&audio);
        }
    }

    /// A sink the node made: into the receiving session, then started flowing.
    #[allow(clippy::too_many_arguments)]
    fn start_sink(
        &mut self,
        create: Ticket,
        node: LocalId,
        rtp_parameters: &Value,
        source: NodeId,
        owner: Snowflake,
        matcher: &mut RequestMatcher,
        names: &HashMap<Snowflake, String>,
    ) {
        let wanted = self.sinks.source(&source).cloned();
        let video = wanted.clone().filter(|s| !s.kind.is_audio());
        let request = if video.is_some() {
            "add_video_sink"
        } else {
            "add_audio_sink"
        };
        // A stream's sound keeps its stream's key, by which pictures find the sound they follow.
        let stream_key = wanted
            .as_ref()
            .filter(|s| s.kind == SourceType::StreamAudio)
            .and_then(|s| s.stream_key.as_ref())
            .map(|key| key.as_str().to_string());
        let added = match (owner.as_u64(), video, wanted) {
            (None, ..) => Err(format!("the owner {owner} is no client id")),
            (Some(sender), Some(video), _) => self.add_video(sender, &video, node, rtp_parameters),
            (Some(_), None, _) if self.session.is_none() => Err("no receiving session".into()),
            (Some(sender), None, audio) => audio_binding(audio.as_ref()).and_then(|binding| {
                self.session
                    .as_mut()
                    .expect("a receiving session")
                    .add_audio_sink(AudioSinkParams {
                        rtp_parameters: rtp_parameters.clone(),
                        e2ee: Some(SinkE2ee {
                            sender,
                            source: binding,
                        }),
                    })
                    .map_err(|error| error.to_string())
            }),
        };
        let sink = match added {
            Ok(sink) => sink,
            Err(error) => {
                warn!(%source, %node, "the sink cannot be received: {error}");
                if let Some((_, steps)) = self.sinks.failed(create) {
                    self.take(steps, matcher);
                }
                self.take(vec![Step::Close(node)], matcher);
                self.retry(&source, request, &error, true);
                return;
            }
        };
        let info = SinkInfo {
            sink,
            node,
            source: source.clone(),
            sender: owner.clone(),
            name: names.get(&owner).cloned(),
            stream_key,
        };
        // Counted from its first packet, which can only come once ConfigureSink below is in. The
        // reporter counts voices: a watched video sink's counts are in its own stats lines.
        if let Some(reporter) = &self.reporter
            && !self.videos.contains_key(&sink)
        {
            reporter.add(info.clone());
        }
        emit(json!({
            "event": "sink_added",
            "sink": sink,
            "node": node,
            "source": source,
            "sender": owner,
            "name": info.name,
            "stream_key": info.stream_key,
        }));
        self.infos.insert(sink, info);
        self.refollow();
        let resume = matcher.request_synced(Request::ConfigureSink {
            node,
            config: SinkConfig {
                paused: Some(false),
                ..SinkConfig::default()
            },
        });
        match resume {
            Ok(ticket) => self.sinks.resuming(source, node, sink, ticket),
            Err(error) => {
                warn!(%node, "ConfigureSink not sent: {error}");
                self.sinks.resuming(source.clone(), node, sink, create);
                if let Some((_, steps)) = self.sinks.failed(create) {
                    self.take(steps, matcher);
                }
                self.retry(&source, "ConfigureSink", &error.to_string(), true);
            }
        }
    }

    /// A watched video source's sink into the receiving session: tapped into a file with
    /// `--capture-video`, its pictures decoded and presented to the counting output, its timed
    /// requests scheduled. A sink whose codec is not decoded here, or whose decoding cannot start,
    /// is refused and taken out of the receiving session; with `--capture-video` it stays, its
    /// packets written and its pictures dropped, since the capture is what was asked for.
    fn add_video(
        &mut self,
        sender: u64,
        source: &Source,
        node: LocalId,
        rtp_parameters: &Value,
    ) -> Result<SinkId, String> {
        let session = self.session.as_mut().ok_or("no receiving session")?;
        let binding = video_binding(source)
            .ok_or_else(|| format!("no binding for a {:?} source", source.kind))?;
        let params = VideoSinkParams {
            rtp_parameters: rtp_parameters.clone(),
            e2ee: Some(SinkE2ee {
                sender,
                source: binding,
            }),
        };
        let (added, copies) = match &self.watch.capture {
            Some(_) => {
                let (tap, copies) = capture::tap();
                let added = session.add_video_sink_tapped(params, tap);
                (added, Some(copies))
            }
            None => (session.add_video_sink(params), None),
        };
        let added = added.map_err(|error| error.to_string())?;
        let header = capture::Header::of(added.codec.name(), rtp_parameters);
        let mut path = None;
        if let (Some(dir), Some(copies)) = (&self.watch.capture, copies) {
            let kind = format!("{:?}", source.kind).to_lowercase();
            let file = dir.join(format!(
                "{kind}-{}-sink{}.pylonrtp",
                header.codec, added.id.0
            ));
            self.threads
                .push(capture::start(&file, header.clone(), copies)?);
            path = Some(file);
        }
        let audio = audio_views(&self.infos, &self.videos);
        let capturing = self.watch.capture.is_some();
        let stream_key = source
            .stream_key
            .as_ref()
            .map(|key| key.as_str().to_string());
        let kind = video_kind(source.kind);
        let frames = match &mut self.watching {
            None => Some(added.frames),
            Some(watching) => match watching.decodable(added.codec, added.spatial_layers) {
                Err(error) if capturing => {
                    emit(json!({ "event": "video_not_decoded", "sink": added.id, "error": error }));
                    Some(added.frames)
                }
                refused_or_decodable => {
                    let started = refused_or_decodable.and_then(|_| {
                        watching.add(
                            WatchedSink {
                                id: added.id,
                                codec: added.codec,
                                spatial_layers: added.spatial_layers,
                                frames: added.frames,
                                kind,
                                client: sender,
                                stream_key: stream_key.clone(),
                            },
                            &audio,
                        )
                    });
                    match started {
                        Ok(()) => {
                            let member_name = self
                                .member_names
                                .get(&source.owner)
                                .cloned()
                                .unwrap_or_else(|| sender.to_string());
                            self.emit_ui(CallEvent::VideoSinkAdded {
                                sink: added.id,
                                client: sender,
                                member_name,
                                kind,
                                stream_key: stream_key.clone(),
                                codec: added.codec,
                            });
                        }
                        // The capture is what was asked for, and it goes on without the decoding:
                        // the receiving session drops the pictures nobody takes, and its tap keeps
                        // writing the packets.
                        Err(error) if capturing => emit(
                            json!({ "event": "video_not_decoded", "sink": added.id, "error": error }),
                        ),
                        Err(error) => {
                            if let Some(session) = &mut self.session
                                && let Err(removed) = session.remove_sink(added.id)
                            {
                                debug!(sink = added.id.0, "remove_sink: {removed}");
                            }
                            return Err(error);
                        }
                    }
                    None
                }
            },
        };
        if let Some(frames) = frames {
            let drain = std::thread::Builder::new()
                .name("watched pictures".into())
                .spawn(move || for _ in frames.iter() {})
                .map_err(|error| format!("pictures thread: {error}"))?;
            self.threads.push(drain);
        }
        let now = Instant::now();
        let mut actions: Vec<(Instant, Action)> = self
            .watch
            .key_frames_at
            .iter()
            .map(|at| (now + *at, Action::KeyFrame))
            .chain(
                self.watch
                    .layers_at
                    .iter()
                    .map(|(at, layers)| (now + *at, Action::Layers(*layers))),
            )
            .collect();
        actions.sort_by_key(|(at, _)| *at);
        self.videos.insert(added.id, Watched { node, actions });
        emit(json!({
            "event": "video_sink",
            "sink": added.id,
            "node": node,
            "source": source.node,
            "kind": format!("{:?}", source.kind),
            "codec": header.codec,
            "spatial_layers": added.spatial_layers,
            "payload_type": header.payload_type,
            "ssrc": header.ssrc,
            "rtx_ssrc": header.rtx_ssrc,
            "scalability_mode": header.scalability_mode,
            "capture": path,
        }));
        Ok(added.id)
    }

    /// When the next timed request of a watched video sink is due.
    fn video_deadline(&self) -> Option<Instant> {
        self.videos
            .values()
            .filter_map(|watched| watched.actions.first().map(|(at, _)| *at))
            .min()
    }

    /// Makes the timed requests that are due: a key frame through the receiving session, layers
    /// through ConfigureSink.
    fn video_due(&mut self, now: Instant, matcher: &mut RequestMatcher) {
        let mut due = Vec::new();
        for (sink, watched) in &mut self.videos {
            while watched.actions.first().is_some_and(|(at, _)| *at <= now) {
                due.push((*sink, watched.node, watched.actions.remove(0).1));
            }
        }
        for (sink, node, action) in due {
            match action {
                Action::KeyFrame => {
                    let result = self
                        .session
                        .as_ref()
                        .map(|session| session.request_key_frame(sink));
                    emit(json!({
                        "event": "video_key_frame_asked",
                        "sink": sink,
                        "error": result.and_then(|r| r.err()).map(|e| e.to_string()),
                    }));
                }
                Action::Layers(layers) => {
                    let request = Request::ConfigureSink {
                        node,
                        config: SinkConfig {
                            layers: Some(layers),
                            ..SinkConfig::default()
                        },
                    };
                    match matcher.request_synced(request) {
                        Ok(ticket) => {
                            self.layer_requests.insert(ticket, (sink, layers));
                        }
                        Err(error) => warn!(%node, "ConfigureSink not sent: {error}"),
                    }
                }
            }
        }
    }

    /// Takes the steps the sinks asked for.
    fn take(&mut self, steps: Vec<Step>, matcher: &mut RequestMatcher) {
        for step in steps {
            match step {
                Step::Create(source) => {
                    let Some(transport) = self.transport.id() else {
                        continue;
                    };
                    let create = Create::Sink {
                        transport,
                        source: source.clone(),
                        config: SinkConfig::default(),
                    };
                    match matcher.create(create) {
                        Ok((ticket, _)) => {
                            debug!(%source, "creating a sink");
                            self.sinks.creating(source, ticket);
                        }
                        Err(error) => warn!(%source, "CreateSink not sent: {error}"),
                    }
                }
                // Sent and forgotten: a sink the node already closed gets no answer.
                Step::Close(node) => {
                    if let Err(error) = matcher.notify(Request::Close { node }) {
                        debug!(%node, "Close not sent: {error}");
                    }
                }
                Step::Watch(key) => self.watch_requests.push(WatchRequest::Watch(key)),
                Step::StopWatching(key) => {
                    self.watch_requests.push(WatchRequest::StopWatching(key));
                }
                Step::Remove(sink) => {
                    self.videos.remove(&sink);
                    if let Some(watching) = &mut self.watching
                        && watching.has(sink)
                    {
                        // Its counters now, while the receive session still has it: its last row
                        // joins them with its decoding and presenting as they are now.
                        let received = self
                            .session
                            .as_ref()
                            .and_then(|session| session.video_sink_stats(sink));
                        watching.remove(sink, received.as_ref());
                        self.emit_ui(CallEvent::VideoSinkRemoved(sink));
                    }
                    if let Some(session) = &mut self.session
                        && let Err(error) = session.remove_sink(sink)
                    {
                        debug!(sink = sink.0, "remove_sink: {error}");
                    }
                    if let Some(reporter) = &self.reporter {
                        reporter.remove(sink);
                    }
                    let info = self.infos.remove(&sink);
                    self.refollow();
                    emit(json!({
                        "event": "sink_removed",
                        "sink": sink,
                        "node": info.as_ref().map(|info| info.node),
                        "source": info.as_ref().map(|info| &info.source),
                        "sender": info.as_ref().map(|info| &info.sender),
                    }));
                }
            }
        }
    }

    // ─── The channel ─────────────────────────────────────────────

    pub fn sources_added(&mut self, sources: &[Source], matcher: &mut RequestMatcher) {
        for source in sources {
            let steps = self.sinks.add(source, &self.me);
            self.take(steps, matcher);
        }
    }

    pub fn sources_removed(&mut self, sources: &[Source], matcher: &mut RequestMatcher) {
        for source in sources {
            let steps = self.sinks.remove(&source.node);
            self.take(steps, matcher);
        }
    }

    pub fn members_left(&mut self, clients: &[Snowflake], matcher: &mut RequestMatcher) {
        for client in clients {
            let steps = self.sinks.member_left(client);
            self.take(steps, matcher);
        }
    }

    /// After a snapshot: a wanted source without a sink gets one.
    pub fn ensure(&mut self, matcher: &mut RequestMatcher) {
        let steps = self.sinks.ensure();
        self.take(steps, matcher);
    }

    /// Closed: our nodes the node closed.
    pub fn closed(&mut self, nodes: &[LocalId], matcher: &mut RequestMatcher) {
        let steps = self.sinks.closed(nodes);
        self.take(steps, matcher);
    }

    // ─── Keys and events ─────────────────────────────────────────

    pub fn key(&mut self, change: KeyChange) {
        match &mut self.session {
            Some(session) => apply_key(session, change),
            None => match change {
                KeyChange::Remove { sender, epoch } => self.early_keys.retain(|early| {
                    !matches!(early, KeyChange::Set(key) if key.sender == sender && key.epoch == epoch)
                }),
                set => self.early_keys.push(set),
            },
        }
    }

    /// One of the receiving session's events. `Err` with the reason when the session closed
    /// before we began to leave: nothing can be received any more, so staying in voice would only
    /// look like listening. The session closes only when asked to or when DTLS closes; a path
    /// whose ICE dies is the path watch's, which restarts it or gives it up (`path_lost`).
    pub fn event(&mut self, event: RecvEvent) -> Result<(), String> {
        let now = Instant::now();
        let change = match event {
            RecvEvent::Stats(stats) => {
                if !stats.video_sinks.is_empty() {
                    // Each sink's last sender report: the sender's clock against its timestamps.
                    let reports = self.session.as_ref().map(RecvSession::sender_reports);
                    let sender_reports: Vec<Value> = stats
                        .video_sinks
                        .iter()
                        .filter_map(|v| Some((v.sink, reports.as_ref()?.get(v.sink)?)))
                        .map(|(sink, report)| {
                            let ntp = report.ntp_time.duration_since(std::time::UNIX_EPOCH);
                            json!({
                                "sink": sink,
                                "rtp_time": report.rtp_time,
                                "ntp_ms": ntp.map(|d| d.as_millis() as u64).ok(),
                                "clock_rate": report.clock_rate,
                                "age_ms": report.received.elapsed().as_millis() as u64,
                            })
                        })
                        .collect();
                    emit(json!({
                        "event": "video_stats",
                        "video_sinks": stats.video_sinks,
                        "sender_reports": sender_reports,
                    }));
                }
                let mut rows = Vec::new();
                let mut unusable = None;
                if let Some(watching) = &mut self.watching {
                    rows = watching.second(&stats);
                    unusable = watching.video_unusable_reason();
                }
                if !rows.is_empty() {
                    self.emit_ui(CallEvent::VideoStats(rows));
                }
                self.emit_ui(CallEvent::SessionHeartbeat);
                if let Some(reason) = unusable
                    && !self.recovery_reported
                {
                    self.recovery_reported = true;
                    self.emit_ui(CallEvent::VideoRecoveryNeeded(reason));
                }
                if let Some(reporter) = &self.reporter {
                    reporter.stats(stats);
                }
                None
            }
            RecvEvent::IceState(state) => {
                emit(json!({ "event": "media_ice", "state": format!("{state:?}") }));
                self.path.ice(state, now)
            }
            RecvEvent::Connected => {
                self.path.connected();
                emit(json!({ "event": "media_connected" }));
                None
            }
            RecvEvent::IceRestart(outcome) => {
                info!(?outcome, "receiving ICE restart ended");
                let mut line = serde_json::to_value(&outcome).unwrap_or_default();
                line["event"] = json!("media_ice_restart");
                emit(line);
                self.path.restart_ended(&outcome, now)
            }
            RecvEvent::RouteLost(lost) => {
                warn!(error = %lost.error, address_gone = lost.address_gone, "receiving: no route to the node");
                emit(json!({
                    "event": "media_route_lost",
                    "direction": "Receive",
                    "error": lost.error,
                    "address_gone": lost.address_gone,
                }));
                self.path.route_lost(lost.error, lost.address_gone, now)
            }
            // A watched video sink's receiving failed: its decoding is taken down too.
            RecvEvent::VideoSinkFailed {
                sink,
                reason,
                message,
            } => {
                warn!(
                    sink = sink.0,
                    ?reason,
                    "a watched video sink failed: {message}"
                );
                // Said once and taken down, decoded here or not: a sink whose decoding failed first
                // was said and taken down then.
                let say = match &mut self.watching {
                    Some(watching) if watching.has(sink) => matches!(
                        watching.receive_failed(sink, reason, message.clone()),
                        Some(VideoEvent::Failed { .. })
                    ),
                    _ => true,
                };
                if say {
                    emit(
                        json!({ "event": "video_sink_failed", "sink": sink, "reason": reason, "message": message }),
                    );
                    self.take_down_video(sink);
                }
                None
            }
            RecvEvent::Error { message, fatal } => {
                warn!(fatal, "receiving session: {message}");
                emit(json!({ "event": "media_error", "message": message, "fatal": fatal }));
                None
            }
            RecvEvent::Closed(reason) => {
                info!(?reason, "receiving session closed");
                emit(json!({ "event": "media_closed", "reason": format!("{reason:?}") }));
                if self.transport != Transport::Closing {
                    return Err(format!(
                        "the receiving session closed while in the channel: {reason:?}"
                    ));
                }
                None
            }
        };
        if let Some(change) = change {
            emit(path_line("Receive", self.transport.id(), &change));
        }
        Ok(())
    }

    /// What a watched sink's decoder told: a decoder opened (said), a key frame wished for (asked
    /// of the sender), a sink that cannot go on (said, and taken down: the call goes on).
    pub fn video_notice(&mut self, notice: WatchNotice) {
        let Some(watching) = &mut self.watching else {
            return;
        };
        match watching.notice(notice) {
            None => {}
            Some(VideoEvent::Opened {
                sink,
                codec,
                decoder,
            }) => emit(json!({
                "event": "video_sink_opened",
                "sink": sink,
                "codec": codec,
                "decoder": decoder.name,
                "hardware": decoder.hardware,
            })),
            Some(VideoEvent::KeyFrameWanted(sink)) => {
                if let Some(session) = &self.session
                    && let Err(error) = session.request_key_frame(sink)
                {
                    debug!(sink = sink.0, "a key frame for a decoder: {error}");
                }
            }
            Some(VideoEvent::Failed {
                sink,
                reason,
                message,
            }) => {
                emit(json!({
                    "event": "video_sink_failed",
                    "sink": sink,
                    "reason": reason,
                    "message": message,
                }));
                self.take_down_video(sink);
            }
        }
    }

    /// A watched sink whose decoding failed leaves the receiving session and makes no more timed
    /// requests; its node stays, so that it is not made again, its row stays in the totals, and it
    /// stays known as a video sink until its source goes.
    fn take_down_video(&mut self, sink: SinkId) {
        if let Some(watched) = self.videos.get_mut(&sink) {
            watched.actions.clear();
        }
        if let Some(session) = &mut self.session
            && let Err(error) = session.remove_sink(sink)
        {
            debug!(sink = sink.0, "remove_sink: {error}");
        }
        self.emit_ui(CallEvent::VideoSinkRemoved(sink));
    }

    /// When the transport's path is next taken for lost if nothing changes.
    pub fn path_deadline(&self) -> Option<Instant> {
        self.path.deadline()
    }

    /// The receive transport and why its path is lost at `now`, if it is.
    pub fn path_lost(&self, now: Instant) -> Option<(Option<LocalId>, PathLoss)> {
        self.path.lost(now).map(|loss| (self.transport.id(), loss))
    }

    /// The receive transport's path, to restart.
    pub fn path(&mut self) -> (Option<LocalId>, &mut PathWatch) {
        (self.transport.id(), &mut self.path)
    }

    /// How the received media stands. A ready session always asks for its receive transport, so
    /// one not made yet is waited for too.
    pub fn flow(&self) -> Flow {
        match self.transport {
            Transport::None | Transport::Creating(_) => Flow::Waiting,
            Transport::Connecting { .. } | Transport::Connected(_) => self.path.flow(),
            Transport::Closing => Flow::Flowing,
        }
    }

    // ─── Leaving ─────────────────────────────────────────────────

    /// Closes every sink and the transport on the node. Returns the CloseTransport's ticket, to
    /// wait for.
    pub fn shutdown(&mut self, matcher: &mut RequestMatcher) -> Option<Ticket> {
        info!(
            sinks = self.sinks.receiving(),
            "closing the sinks and the receive transport"
        );
        self.path.stop();
        let steps = self.sinks.close_all();
        self.take(steps, matcher);
        let transport = self.transport.id()?;
        self.transport = Transport::Closing;
        matcher
            .request(Request::CloseTransport { transport })
            .inspect_err(|error| debug!("CloseTransport not sent: {error}"))
            .ok()
    }

    /// Stops the receiving session and waits for its threads. Its packets are counted and dumped
    /// to the last before the reporter ends. Hands back the playback, without this session's
    /// streams, for a new session to play through: the output device stays open.
    pub fn close(&mut self) -> Option<Feeder> {
        self.path.stop();
        // The decoders stop before the session whose pictures they take; each sink still decoded
        // keeps its last row with the session's counters of it now.
        if let Some(watching) = self.watching.take() {
            let session = self.session.as_ref();
            watching.finish(|sink| session.and_then(|session| session.video_sink_stats(sink)));
        }
        if let Some(mut session) = self.session.take() {
            session.close();
        }
        let feeder = match self.reporter.take() {
            Some(mut reporter) => reporter.finish(),
            None => self.feeder.take(),
        };
        self.early_keys.clear();
        self.infos.clear();
        self.videos.clear();
        self.layer_requests.clear();
        // The session's end ended every sink's tap and pictures: their threads finish now.
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        feeder
    }
}

fn apply_key(session: &mut RecvSession, change: KeyChange) {
    let result = match change {
        KeyChange::Set(key) => session.set_key(key.sender, key.format, key.epoch, key.key),
        KeyChange::Remove { sender, epoch } => session.remove_key(sender, epoch),
    };
    if let Err(error) = result {
        warn!("receive key not applied: {error}");
    }
}

/// The line that tells of a change of a transport's path going `direction` (Receive or Send).
pub(crate) fn path_line(direction: &str, transport: Option<LocalId>, change: &Change) -> Value {
    match change {
        Change::Dead { death, restart } => {
            let mut line = json!({
                "event": "media_path_dead",
                "direction": direction,
                "transport": transport,
                "cause": death.as_str(),
                // Which restart in a row the path gets, or none: lost.
                "restart": restart,
            });
            if let Death::Route(error) = death {
                line["error"] = json!(error);
            }
            line
        }
        Change::Back { after, restarted } => json!({
            "event": "media_path_back",
            "direction": direction,
            "transport": transport,
            "after_ms": after.as_millis() as u64,
            "restarted": restarted,
        }),
    }
}

/// The kind of a watched source's video.
fn video_kind(kind: SourceType) -> VideoKind {
    match kind {
        SourceType::Stream => VideoKind::Stream,
        _ => VideoKind::Webcam,
    }
}

/// The GPU `--decode-adapter` names, else the system's.
fn decode_adapter(watch: &WatchVideo) -> DecodeAdapter {
    watch
        .decode_adapter
        .clone()
        .map_or(DecodeAdapter::System, DecodeAdapter::Named)
}

/// Forwards the receiving session's events and, when watching, the decoders' notices into one
/// tokio channel, each on a thread that blocks on them. Each thread ends once its sender is gone.
fn forward_media(
    events: mpsc::Receiver<RecvEvent>,
    notices: Option<mpsc::Receiver<WatchNotice>>,
) -> Result<UnboundedReceiver<MediaInput>, String> {
    let (to, into) = unbounded_channel();
    pipe(events, to.clone(), MediaInput::Received)?;
    if let Some(notices) = notices {
        pipe(notices, to, MediaInput::Video)?;
    }
    Ok(into)
}

/// Forwards `from` into `to` as `wrap` makes each, on a thread of its own.
fn pipe<T: Send + 'static>(
    from: mpsc::Receiver<T>,
    to: UnboundedSender<MediaInput>,
    wrap: fn(T) -> MediaInput,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("pylon-voice-cli media events".into())
        .spawn(move || {
            while let Ok(item) = from.recv() {
                if to.send(wrap(item)).is_err() {
                    break;
                }
            }
        })
        .map(drop)
        .map_err(|error| format!("event thread: {error}"))
}

/// Forwards the receiving session's events into a tokio channel, on a thread that blocks on them.
/// It ends once the session has closed.
pub(crate) fn forward<T: Send + 'static>(
    from: mpsc::Receiver<T>,
) -> Result<UnboundedReceiver<T>, String> {
    let (to, into): (UnboundedSender<T>, _) = unbounded_channel();
    std::thread::Builder::new()
        .name("pylon-voice-cli events".into())
        .spawn(move || {
            while let Ok(item) = from.recv() {
                if to.send(item).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| format!("event thread: {error}"))?;
    Ok(into)
}

#[cfg(test)]
mod tests {
    use pylon_media::video::{present::Follow, watch::follow_of};
    use pylon_voice_e2ee::{KEY_LEN, ReceiveKey};

    use super::*;

    fn set(sender: u64, epoch: u8) -> KeyChange {
        KeyChange::Set(ReceiveKey {
            sender,
            format: 1,
            epoch,
            key: [7; KEY_LEN],
        })
    }

    #[test]
    fn keys_from_before_the_session_opened_wait_and_a_removal_cancels_its_set() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.key(set(5, 1));
        media.key(set(5, 2));
        media.key(set(6, 1));
        media.key(KeyChange::Remove {
            sender: 5,
            epoch: 1,
        });
        assert_eq!(media.early_keys, vec![set(5, 2), set(6, 1)]);
    }

    #[test]
    fn a_receiving_session_that_closes_before_the_leave_ends_the_call() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        let lost = media.event(RecvEvent::Closed(pylon_media::CloseReason::Error));
        assert!(lost.unwrap_err().contains("closed while in the channel"));
        // Closing it ourselves is the leave going as it should.
        media.transport = Transport::Closing;
        assert_eq!(
            media.event(RecvEvent::Closed(pylon_media::CloseReason::Disconnected)),
            Ok(())
        );
    }

    #[test]
    fn the_receive_transport_is_asked_for_once() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.start(&mut matcher).unwrap();
        media.start(&mut matcher).unwrap();
        let sent = matcher.take_outgoing();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            sent[0],
            Request::CreateTransport {
                direction: Direction::Receive,
                ..
            }
        ));
    }

    #[test]
    fn a_refused_transport_ends_the_session() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.start(&mut matcher).unwrap();
        let Request::CreateTransport { new_transport, .. } = matcher.take_outgoing()[0].clone()
        else {
            unreachable!()
        };
        let refusal: ServerMessage = serde_json::from_value(json!({ "Error": {
            "object": { "Transport": new_transport.0 }, "code": "Internal", "message": "no"
        }}))
        .unwrap();
        matcher.handle(&refusal);
        let settled = matcher.take_settled();
        assert_eq!(settled.len(), 1);
        let ended = media.settled(&settled[0], &mut matcher, &HashMap::new());
        assert!(ended.is_err());
    }

    fn info(sink: u64, sender: &str) -> SinkInfo {
        SinkInfo {
            sink: SinkId(sink),
            node: LocalId(sink as u32),
            source: serde_json::from_value(json!(format!("a:{sink}"))).unwrap(),
            sender: Snowflake::parse(sender).unwrap(),
            name: None,
            stream_key: None,
        }
    }

    fn source_of(kind: SourceType, stream_key: Option<&str>) -> Source {
        Source {
            node: serde_json::from_value(json!("a:4")).unwrap(),
            owner: Snowflake::parse("7").unwrap(),
            kind,
            codec: None,
            stream_key: stream_key.map(|key| serde_json::from_value(json!(key)).unwrap()),
            paused: false,
        }
    }

    #[test]
    fn a_streams_sound_is_opened_with_the_streams_key_and_a_microphone_without_one() {
        let sound = audio_binding(Some(&source_of(
            SourceType::StreamAudio,
            Some("7:3:screen"),
        )))
        .unwrap();
        assert_eq!(
            (sound.tag, sound.stream_key.as_deref()),
            (4, Some("7:3:screen"))
        );
        let mic = audio_binding(Some(&source_of(SourceType::Microphone, None))).unwrap();
        assert_eq!((mic.tag, mic.stream_key), (1, None));
        assert_eq!(
            audio_binding(None).map(|b| b.tag),
            Ok(1),
            "a source no longer listed is taken for a microphone"
        );
        assert!(
            audio_binding(Some(&source_of(SourceType::StreamAudio, None))).is_err(),
            "a stream's sound without a key cannot be opened"
        );
    }

    #[test]
    fn a_watched_share_follows_its_own_sound_and_a_webcam_its_owners_voice() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.infos.insert(SinkId(1), info(1, "7"));
        media.infos.insert(
            SinkId(2),
            SinkInfo {
                stream_key: Some("7:3:screen".into()),
                ..info(2, "7")
            },
        );
        // Another share of the same sender, whose sound is not this share's.
        media.infos.insert(
            SinkId(3),
            SinkInfo {
                stream_key: Some("7:4:screen".into()),
                ..info(3, "7")
            },
        );
        let mut views: Vec<(u64, AudioKind, Option<&str>)> =
            audio_views(&media.infos, &media.videos)
                .iter()
                .map(|view| (view.id.0, view.kind, view.stream_key))
                .collect();
        views.sort_by_key(|view| view.0);
        assert_eq!(
            views,
            [
                (1, AudioKind::Microphone, None),
                (2, AudioKind::StreamAudio, Some("7:3:screen")),
                (3, AudioKind::StreamAudio, Some("7:4:screen")),
            ]
        );
        let audio = audio_views(&media.infos, &media.videos);
        assert_eq!(
            follow_of(VideoKind::Stream, 7, Some("7:3:screen"), &audio),
            Follow::Sound { audio: SinkId(2) }
        );
        assert_eq!(
            follow_of(VideoKind::Webcam, 7, None, &audio),
            Follow::Voice { mic: SinkId(1) }
        );
        // A share whose sound is not received keeps its own timing.
        assert_eq!(
            follow_of(VideoKind::Stream, 7, Some("7:5:screen"), &audio),
            Follow::Own
        );
    }

    #[test]
    fn pictures_follow_microphones_only_and_a_failed_video_sink_stays_a_video_sink() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        for (sink, sender) in [(1, "7"), (2, "7"), (3, "8")] {
            media.infos.insert(SinkId(sink), info(sink, sender));
        }
        media.videos.insert(
            SinkId(2),
            Watched {
                node: LocalId(2),
                actions: vec![(Instant::now(), Action::KeyFrame)],
            },
        );
        let views = |media: &Media| {
            let mut views: Vec<(u64, u64)> = audio_views(&media.infos, &media.videos)
                .iter()
                .map(|view| {
                    assert_eq!((view.kind, view.stream_key), (AudioKind::Microphone, None));
                    (view.id.0, view.client)
                })
                .collect();
            views.sort();
            views
        };
        assert_eq!(views(&media), [(1, 7), (3, 8)]);
        media.take_down_video(SinkId(2));
        assert_eq!(views(&media), [(1, 7), (3, 8)]);
        assert!(media.videos[&SinkId(2)].actions.is_empty());
        assert_eq!(
            media.retry_deadline(),
            None,
            "no timed request is left for it"
        );
    }

    #[test]
    fn without_a_transport_leaving_has_nothing_to_close() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        assert_eq!(media.shutdown(&mut matcher), None);
        assert!(matcher.take_outgoing().is_empty());
        media.close();
    }

    #[test]
    fn audio_views_orders_microphones_oldest_to_newest_so_a_webcam_follows_the_newest() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        for sink in 1..=32u64 {
            media.infos.insert(SinkId(sink), info(sink, "7"));
        }
        let views = audio_views(&media.infos, &media.videos);
        let ids: Vec<u64> = views.iter().map(|v| v.id.0).collect();
        let expected: Vec<u64> = (1..=32).collect();
        assert_eq!(
            ids, expected,
            "audio_views must preserve oldest-to-newest sink order"
        );
        assert_eq!(
            follow_of(VideoKind::Webcam, 7, None, &views),
            Follow::Voice { mic: SinkId(32) },
            "a webcam must follow its owner's newest microphone sink"
        );
    }

    #[test]
    fn a_receive_side_video_failure_clears_timed_actions_even_without_decoding() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.videos.insert(
            SinkId(2),
            Watched {
                node: LocalId(2),
                actions: vec![(Instant::now(), Action::KeyFrame)],
            },
        );
        media
            .event(RecvEvent::VideoSinkFailed {
                sink: SinkId(2),
                reason: pylon_media::VideoSinkFailure::Stream,
                message: "refused packet".into(),
            })
            .unwrap();
        assert!(
            media.videos[&SinkId(2)].actions.is_empty(),
            "a failed video sink must drop its timed requests even when decoding is off"
        );
        assert_eq!(media.retry_deadline(), None);
    }
}
