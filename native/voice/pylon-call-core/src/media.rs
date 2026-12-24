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
    collections::{BTreeSet, HashMap},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Instant,
};

use pylon_call_api::{RemoteVideo, TileKey, VideoSource, WatchState};
use pylon_media::{
    AudioSinkParams, ICE_RESTART_LIMIT, PlayedClocks, RecvEvent, RecvParams, RecvSession,
    SenderReports, SinkE2ee, SinkId, SourceBinding, VideoSinkParams,
    video::{
        decode::{DecodeAdapter, DecodeProbe, GpuDevice, probe_software},
        watch::{AudioKind, AudioView, VideoEvent, VideoKind, WatchNotice, WatchedSink},
    },
};
use pylon_voice_signal::{
    Create, Direction, LocalId, NodeId, Outcome, RemoteTransportParameters, Request,
    RequestMatcher, ServerMessage, Settled, SinkConfig, SinkLayers, Snowflake, Source, SourceType,
    StreamKey, Ticket,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{
    UnboundedReceiver, UnboundedSender, WeakUnboundedSender, unbounded_channel,
};
use tracing::{debug, info, warn};

use pylon_voice_audio::Feeder;

use crate::{
    CallEvent, CallEventSink, VideoDevice, VideoOutputBuilder,
    args::WatchVideo,
    capture,
    debug_stats::{DebugNews, received_sounds},
    dial,
    e2ee::KeyChange,
    emit,
    path::{Change, Death, Flow, PathLoss, PathWatch, restart_settled},
    preview::is_preview,
    report::{Reporter, SinkInfo},
    session::{SessionEvent, SessionEventSink},
    sinks::{Grant, Landed, Retry, Sinks, Step, source_tile_key},
    transports::{TransportBudget, TransportSlot},
    view_roles::{
        LayerCapabilities, ViewRole, apply_sink_config, sink_config_changes,
        sink_config_for_view_role, sink_layer_capabilities,
    },
    watch::Watching,
};

pub(crate) type SharedVideoOutputBuilder = Arc<Mutex<VideoOutputBuilder>>;

/// Callback receiving the whole list of remote video sources on every change.
pub(crate) type SourcesSink = Arc<dyn Fn(Vec<RemoteVideo>) + Send + Sync>;

/// The id the next receiving session's first sink gets. A host tells sinks apart by id alone, so
/// one session's numbering goes on where the session before it stopped.
static NEXT_SINK: AtomicU64 = AtomicU64::new(1);

/// `sink` is taken: no later session gives its id again.
fn sink_taken(sink: SinkId) {
    debug_assert!(!is_preview(sink), "{sink:?} is of the previews' range");
    NEXT_SINK.fetch_max(sink.0 + 1, Ordering::Relaxed);
}

/// The next video output's number. One is never taken for another, whatever session it was of.
static NEXT_OUTPUT: AtomicU64 = AtomicU64::new(1);

/// The microphone's binding in the frame AAD (lib/e2ee/index.js, `SOURCE_TAG`).
const MICROPHONE_TAG: u8 = 1;

/// A stream's sound's binding in the frame AAD, with the stream's key (lib/e2ee/index.js,
/// `SOURCE_TAG`).
const STREAM_AUDIO_TAG: u8 = 4;

/// What the receiving session's side tells the session's loop: the receiving session's events,
/// what the decoders of the watched video tell, and remote talking updates from playback.
#[derive(Debug)]
pub enum MediaInput {
    Received(RecvEvent),
    Video(WatchNotice),
    Talking { sender: u64, talking: bool },
}

/// What the decoder of one of our own previews tells: its pictures come from our own engine, not
/// from a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewNews {
    KeyFrameWanted(SinkId),
    Failed(SinkId),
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
    /// Where they go in, for the notices of decoders started later. It does not hold the channel
    /// open: that ends with the receiving session.
    inputs: Option<WeakUnboundedSender<MediaInput>>,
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
    /// What the host shows received video from, when it said so.
    device: Option<VideoDevice>,
    /// The watched video sinks.
    videos: HashMap<SinkId, Watched>,
    /// Those the host was told of (`CallEvent::VideoSinkAdded`) and not yet told gone.
    announced: BTreeSet<SinkId>,
    /// What the playback plays, which pictures are held to.
    played: PlayedClocks,
    /// What this machine decodes (the decode probe's answer), when watching; none when the probe
    /// did not answer, and then nothing is decoded.
    decodes: Option<DecodeProbe>,
    /// The watched video decoded and counted, once the receiving session is open.
    watching: Option<Watching>,
    /// The number of the last video output there was.
    output: u64,
    /// ConfigureSink requests of `--layers-at` under way, by ticket: (sink, layers).
    layer_requests: HashMap<Ticket, (SinkId, SinkLayers)>,
    /// ConfigureSink requests driven by view-role or `media_ready` changes, by ticket.
    role_requests: HashMap<Ticket, SinkId>,
    /// Whether E2EE media is ready (video sinks remain paused until `true`).
    media_ready: bool,
    /// Per-sink view roles assigned by the host (`Focused` / `Grid` / `Thumbnail` / `Hidden`).
    view_roles: HashMap<SinkId, ViewRole>,
    /// Per-tile view roles assigned by the host, applied immediately as sinks are created or
    /// replaced.
    tile_view_roles: HashMap<TileKey, ViewRole>,
    /// Whether the host explicitly manages view roles; when `false` (CLI `--watch`), video sinks
    /// default to `ViewRole::Focused` once `media_ready` is true.
    view_roles_explicit: bool,
    /// Video tiles whose sink or decoder failed until re-watched or replaced.
    failed_tiles: HashMap<TileKey, String>,
    /// Optional sink receiving the full remote video list on every change.
    on_sources: Option<SourcesSink>,
    /// Last emitted remote video list for change deduplication.
    last_sources: Vec<RemoteVideo>,
    /// Video sink nodes that need a `RequestKeyFrame`: they recovered from E2EE decrypt drops, or
    /// their decoder is a new one.
    recovery_key_frames: Vec<LocalId>,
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
    /// Current stream audio bus gain (re-applied when a new session opens `Reporter`).
    stream_bus_gain: f32,
    /// Ramp duration associated with `stream_bus_gain`.
    stream_bus_ramp: std::time::Duration,
    /// Current master output volume (0..=2).
    master_volume: f32,
    /// Per-peer `(gain, muted)` overrides applied to live and future microphone sinks.
    peer_overrides: HashMap<u64, (f32, bool)>,
    /// Per-sender `(gain, muted)` overrides applied to live and future `StreamAudio` sinks.
    stream_overrides: HashMap<u64, (f32, bool)>,
    /// Ensures `CallEvent::VideoRecoveryNeeded` is emitted once per unusable device.
    recovery_reported: bool,
    /// Where the reports go for the debug views, while somebody looks at them.
    debug: Option<SessionEventSink>,
    /// Where a test puts each video sink's pictures, in place of those the network brings.
    #[cfg(test)]
    feeds: Option<tests::Feeds>,
}

/// A watched video sink: its node and the consumer the node made there, timed requests, layer
/// capabilities, active config, and decrypt recovery tracking.
struct Watched {
    node: LocalId,
    tile: TileKey,
    codec_name: String,
    rtp_parameters: Value,
    actions: Vec<(Instant, Action)>,
    caps: LayerCapabilities,
    current_config: SinkConfig,
    last_decrypt_drops: u64,
    last_frames_received: u64,
    needs_decrypt_recovery_kf: bool,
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
    #[cfg(test)]
    pub fn receiving(&self) -> usize {
        self.sinks.receiving()
    }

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
            inputs: None,
            dump,
            infos: HashMap::new(),
            path: PathWatch::default(),
            feeder,
            media_via: None,
            watch: WatchVideo::default(),
            device: None,
            videos: HashMap::new(),
            announced: BTreeSet::new(),
            played: PlayedClocks::new(0),
            decodes: None,
            watching: None,
            output: 0,
            layer_requests: HashMap::new(),
            role_requests: HashMap::new(),
            media_ready: false,
            view_roles: HashMap::new(),
            tile_view_roles: HashMap::new(),
            view_roles_explicit: false,
            failed_tiles: HashMap::new(),
            on_sources: None,
            last_sources: Vec::new(),
            recovery_key_frames: Vec::new(),
            threads: Vec::new(),
            watch_requests: Vec::new(),
            video_output: None,
            ui_events: None,
            member_names: HashMap::new(),
            deafened: false,
            stream_bus_gain: 1.0,
            stream_bus_ramp: std::time::Duration::ZERO,
            master_volume: 1.0,
            peer_overrides: HashMap::new(),
            stream_overrides: HashMap::new(),
            recovery_reported: false,
            debug: None,
            #[cfg(test)]
            feeds: None,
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

    pub fn with_debug(mut self, sink: Option<SessionEventSink>) -> Self {
        self.debug = sink;
        self
    }

    pub fn debug(&self) -> Option<SessionEventSink> {
        self.debug.clone()
    }

    /// Where the reports go for the debug views from now on; `None` when nobody looks any more.
    pub fn set_debug(&mut self, sink: Option<SessionEventSink>) {
        if let Some(reporter) = &self.reporter {
            reporter.set_debug(sink.clone());
        }
        self.debug = sink;
    }

    /// Tells the debug views what `news` makes. It is not made while nobody looks.
    pub fn tell_debug(&self, news: impl FnOnce() -> DebugNews) {
        if let Some(sink) = &self.debug {
            sink(SessionEvent::Debug(news()));
        }
    }

    /// Updates the display name used when announcing new tiles for `client`.
    pub fn name_member(&mut self, client: Snowflake, name: String) {
        self.member_names.insert(client, name);
    }

    pub fn with_sources_sink(mut self, sink: Option<SourcesSink>) -> Self {
        self.on_sources = sink;
        self
    }

    pub fn with_stream_bus(mut self, gain: f32, ramp: std::time::Duration) -> Self {
        self.stream_bus_gain = gain;
        self.stream_bus_ramp = ramp;
        self
    }

    pub fn set_deafened(&mut self, deafened: bool) {
        self.deafened = deafened;
        if let Some(reporter) = &self.reporter {
            reporter.set_deafened(deafened);
        }
    }

    pub fn with_audio_overrides(
        mut self,
        master_volume: f32,
        peer_overrides: HashMap<u64, (f32, bool)>,
        stream_overrides: HashMap<u64, (f32, bool)>,
    ) -> Self {
        self.master_volume = master_volume;
        self.peer_overrides = peer_overrides;
        self.stream_overrides = stream_overrides;
        self
    }

    pub fn set_master_volume(&mut self, volume: f32) {
        self.master_volume = volume;
        if let Some(reporter) = &self.reporter {
            reporter.set_master_volume(volume);
        }
    }

    pub fn set_peer_audio(&mut self, sender: u64, gain: f32, muted: bool) {
        self.peer_overrides.insert(sender, (gain, muted));
        if let Some(reporter) = &self.reporter {
            reporter.set_peer_audio(sender, gain, muted);
        }
    }

    pub fn set_stream_audio(&mut self, sender: u64, gain: f32, muted: bool) {
        self.stream_overrides.insert(sender, (gain, muted));
        if let Some(reporter) = &self.reporter {
            reporter.set_stream_audio(sender, gain, muted);
        }
    }

    pub fn set_stream_bus(&mut self, gain: f32, ramp: std::time::Duration) {
        self.stream_bus_gain = gain;
        self.stream_bus_ramp = ramp;
        if let Some(reporter) = &self.reporter {
            reporter.set_stream_bus(gain, ramp);
        }
    }

    fn emit_ui(&self, event: CallEvent) {
        if let Some(sink) = &self.ui_events {
            sink(event);
        }
    }

    /// Tells the host that video sink `sink` is gone, if it knows of it.
    fn say_gone(&mut self, sink: SinkId) {
        if self.announced.remove(&sink) {
            self.emit_ui(CallEvent::VideoSinkRemoved(sink));
        }
    }

    fn say_all_gone(&mut self) {
        for sink in std::mem::take(&mut self.announced) {
            self.emit_ui(CallEvent::VideoSinkRemoved(sink));
        }
    }

    /// Diagnostic: the transport's media goes to `via` instead of the node's address.
    pub fn with_media_via(mut self, via: Option<SocketAddr>) -> Self {
        self.media_via = via;
        self
    }

    /// Diagnostic: other members' video sources of `watch.kinds` are received too.
    pub fn with_watch(mut self, watch: WatchVideo) -> Self {
        let streams = self.sinks.watched_streams();
        let tiles = self.sinks.watched_tiles();
        self.sinks = Sinks::watching(watch.kinds.clone())
            .with_watched_streams(streams)
            .with_watched_tiles(tiles);
        self.watch = watch;
        self
    }

    /// What the host shows received video from.
    pub fn with_device(mut self, device: Option<VideoDevice>) -> Self {
        self.device = device;
        self
    }

    /// Restores explicit stream watch intent, view roles, and E2EE `media_ready` state across a
    /// session rebuild.
    pub fn with_watch_state(
        mut self,
        watched_streams: BTreeSet<StreamKey>,
        media_ready: bool,
        view_roles: HashMap<SinkId, ViewRole>,
        view_roles_explicit: bool,
    ) -> Self {
        self.sinks = self.sinks.with_watched_streams(watched_streams);
        self.media_ready = media_ready;
        self.view_roles = view_roles;
        self.view_roles_explicit = view_roles_explicit;
        self
    }

    /// Restores explicit tile watch intent and per-tile view roles across a session rebuild.
    pub fn with_tile_watch_state(
        mut self,
        watched_tiles: BTreeSet<TileKey>,
        tile_view_roles: HashMap<TileKey, ViewRole>,
    ) -> Self {
        self.sinks = self.sinks.with_watched_tiles(watched_tiles);
        self.tile_view_roles = tile_view_roles;
        self
    }

    /// Current explicit stream watch intent (preserved across reconnects and codec swaps).
    pub fn watched_streams(&self) -> BTreeSet<StreamKey> {
        self.sinks.watched_streams()
    }

    /// Current explicit tile watch intent (preserved across reconnects and codec swaps).
    pub fn watched_tiles(&self) -> BTreeSet<TileKey> {
        self.sinks.watched_tiles()
    }

    /// Explicitly starts watching a remote screen share by stream key (`op 9`).
    pub fn watch_stream(&mut self, key: StreamKey, matcher: &mut RequestMatcher) {
        let steps = self.sinks.watch_stream(key, &self.me);
        self.take(steps, matcher);
        self.emit_sources();
    }

    /// Stops explicitly watching a remote screen share (`op 10` and closes its sinks).
    pub fn stop_watching_stream(&mut self, key: &StreamKey, matcher: &mut RequestMatcher) {
        let steps = self.sinks.stop_watching_stream(key);
        self.take(steps, matcher);
        self.emit_sources();
    }

    /// Starts or stops watching a remote tile (screen share or camera) by `TileKey`.
    pub fn watch_tile(&mut self, tile: TileKey, on: bool, matcher: &mut RequestMatcher) {
        self.failed_tiles.remove(&tile);
        let steps = self.sinks.watch_tile(tile, on, &self.me);
        self.take(steps, matcher);
        self.emit_sources();
    }

    /// Updates E2EE `media_ready` gating and applies view-role `ConfigureSink` updates to all
    /// active video sinks.
    pub fn set_media_ready(&mut self, ready: bool, matcher: &mut RequestMatcher) {
        if self.media_ready == ready {
            return;
        }
        self.media_ready = ready;
        self.apply_all_view_roles(matcher);
    }

    /// Assigns per-sink view roles (`Focused` / `Grid` / `Thumbnail` / `Hidden`) and sends minimal
    /// `ConfigureSink` updates to the SFU.
    pub fn set_view_roles(
        &mut self,
        roles: HashMap<SinkId, ViewRole>,
        matcher: &mut RequestMatcher,
    ) {
        self.view_roles = roles;
        self.view_roles_explicit = true;
        self.apply_all_view_roles(matcher);
    }

    /// Assigns per-tile view roles keyed by `TileKey` so newly created or replaced sinks receive
    /// their role immediately.
    pub fn set_tile_view_roles(
        &mut self,
        roles: HashMap<TileKey, ViewRole>,
        matcher: &mut RequestMatcher,
    ) {
        self.tile_view_roles = roles;
        self.view_roles_explicit = true;
        self.apply_all_view_roles(matcher);
    }

    fn desired_view_role(&self, sink: SinkId) -> ViewRole {
        if !self.media_ready {
            return ViewRole::Hidden;
        }
        if !self.view_roles_explicit {
            return ViewRole::Focused;
        }
        if let Some(watched) = self.videos.get(&sink)
            && let Some(&role) = self.tile_view_roles.get(&watched.tile)
        {
            return role;
        }
        self.view_roles
            .get(&sink)
            .copied()
            .unwrap_or(ViewRole::Hidden)
    }

    /// Builds the current authoritative list of remote video sources in the channel.
    pub fn remote_videos(&self) -> Vec<RemoteVideo> {
        let mut by_tile: std::collections::BTreeMap<TileKey, RemoteVideo> =
            std::collections::BTreeMap::new();
        for (node, source) in self.sinks.known_videos() {
            let Some(tile) = source_tile_key(source) else {
                continue;
            };
            let sink = self.sinks.sink_id(node).filter(|id| {
                self.videos.contains_key(id) && !self.failed_tiles.contains_key(&tile)
            });
            let codec = sink
                .and_then(|id| self.videos.get(&id))
                .map(|w| w.codec_name.clone())
                .or_else(|| source.codec.map(|c| format!("{c:?}")));
            let watch = if let Some(reason) = self.failed_tiles.get(&tile) {
                WatchState::Failed(reason.clone())
            } else if sink.is_some() {
                WatchState::Yes
            } else if let Some(Grant::Refused(reason)) = source
                .stream_key
                .as_ref()
                .and_then(|k| self.sinks.grant_state(k))
            {
                WatchState::Refused(reason.clone())
            } else if self.sinks.wants(source, &self.me) {
                WatchState::Asked
            } else {
                WatchState::No
            };
            by_tile.insert(
                tile.clone(),
                RemoteVideo {
                    tile,
                    stream: source.stream_key.clone(),
                    paused: source.paused,
                    watch,
                    sink,
                    codec,
                },
            );
        }
        by_tile.into_values().collect()
    }

    fn emit_sources(&mut self) {
        let next = self.remote_videos();
        if next != self.last_sources {
            self.last_sources = next.clone();
            if let Some(sink) = &self.on_sources {
                sink(next);
            }
        }
    }

    fn apply_all_view_roles(&mut self, matcher: &mut RequestMatcher) {
        let sinks: Vec<SinkId> = self.videos.keys().copied().collect();
        for sink in sinks {
            self.apply_view_role(sink, matcher);
        }
    }

    fn apply_view_role(&mut self, sink: SinkId, matcher: &mut RequestMatcher) {
        let role = self.desired_view_role(sink);
        let Some(watched) = self.videos.get_mut(&sink) else {
            return;
        };
        let desired = sink_config_for_view_role(role, watched.caps);
        let Some(changes) = sink_config_changes(&watched.current_config, &desired) else {
            return;
        };
        let node = watched.node;
        match matcher.request_synced(Request::ConfigureSink {
            node,
            config: changes,
        }) {
            Ok(ticket) => {
                apply_sink_config(&mut watched.current_config, &changes);
                self.role_requests.insert(ticket, sink);
            }
            Err(error) => {
                debug!(%node, "ConfigureSink for view role not sent: {error}");
            }
        }
    }

    /// Sends queued `RequestKeyFrame` notifications for video sinks that recovered from E2EE
    /// decrypt drops or got a new decoder.
    pub fn flush_recovery_key_frames(&mut self, matcher: &mut RequestMatcher) {
        for node in self.recovery_key_frames.drain(..) {
            if let Err(error) = matcher.notify(Request::RequestKeyFrame { node }) {
                debug!(%node, "RequestKeyFrame not sent: {error}");
            }
        }
    }

    /// Immediately drops all old channel tiles, sinks, and pending watches on a channel switch
    /// while keeping the receive transport open for the new channel.
    pub fn on_channel_switch(&mut self, matcher: &mut RequestMatcher) {
        self.role_requests.clear();
        self.layer_requests.clear();
        self.recovery_key_frames.clear();
        self.watch_requests.clear();
        self.failed_tiles.clear();
        let steps = self.sinks.clear_channel();
        self.take(steps, matcher);
        self.emit_sources();
    }

    /// Every video sink's pictures come from `feeds`, when a test has them.
    #[cfg(test)]
    pub fn feed_from(&mut self, feeds: Option<tests::Feeds>) {
        self.feeds = feeds;
    }

    /// The watched video sinks are decoded as `decodes` (the decode probe's answer) says.
    pub fn with_decoding(mut self, decodes: Option<DecodeProbe>) -> Self {
        self.decodes = decodes;
        self
    }

    pub fn set_router_capabilities(&mut self, capabilities: Value) {
        self.router_capabilities = Some(capabilities);
    }

    /// Asks for the receive transport, respecting the 4-transport ceiling.
    pub fn start(
        &mut self,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> Result<(), String> {
        if self.transport != Transport::None {
            return Ok(());
        }
        let (ticket, _) = matcher
            .create(Create::Transport {
                direction: Direction::Receive,
            })
            .map_err(|error| format!("CreateTransport: {error}"))?;
        budget
            .begin_create(TransportSlot::Receive, ticket)
            .map_err(|error| error.to_string())?;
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
        budget: &mut TransportBudget,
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
        if let Some(sink) = self.role_requests.remove(&ticket) {
            if !matches!(settled.outcome, Outcome::Done) {
                warn!(sink = sink.0, outcome = ?settled.outcome, "view-role ConfigureSink failed");
                if let Some(watched) = self.videos.get_mut(&sink) {
                    watched.current_config = SinkConfig::default();
                }
            }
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
                if let Err(err) = self.transport_made(&settled.outcome, matcher, budget) {
                    budget.create_failed(TransportSlot::Receive);
                    return Err(err);
                }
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

    /// Re-asks every stream watch grant still waiting for a backend answer after an event socket
    /// reconnect.
    pub fn ask_watches_again(&mut self, matcher: &mut RequestMatcher) {
        let steps = self.sinks.unanswered();
        self.take(steps, matcher);
    }

    /// The backend granted us a watch of the stream `key` (op 13): its sources' sinks are asked
    /// of the node, or the grant is given back when nothing of the stream is wanted any more.
    pub fn watch_granted(&mut self, key: &StreamKey, matcher: &mut RequestMatcher) {
        info!(stream_key = %key, "watch of the stream granted");
        emit(json!({ "event": "stream_watch_granted", "stream_key": key }));
        let steps = self.sinks.granted(key);
        self.take(steps, matcher);
        self.emit_sources();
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
        let reason = if message.is_empty() {
            code.to_string()
        } else {
            message.to_string()
        };
        self.sinks.refused(key, reason);
        self.emit_sources();
    }

    /// The Transport answer: opens the receiving session on it and connects the transport.
    fn transport_made(
        &mut self,
        outcome: &Outcome,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> Result<(), String> {
        let Outcome::Answered(ServerMessage::Transport {
            transport,
            parameters,
        }) = outcome
        else {
            return Err(format!("CreateTransport failed: {outcome:?}"));
        };
        budget.mark_created(TransportSlot::Receive, *transport);
        let router_rtp_capabilities = self
            .router_capabilities
            .clone()
            .ok_or("no RoutingParams before the receive transport")?;
        let params = RecvParams {
            router_rtp_capabilities,
            transport: dial::media_via(parameters, self.media_via),
            e2ee: true,
            // Receive video whenever video reception is enabled, explicit watches exist, or
            // decoders were probed.
            video: self.watch.receives()
                || !self.sinks.watched_streams().is_empty()
                || !self.sinks.watched_tiles().is_empty()
                || self.decodes.is_some(),
        };
        let (mut session, opened, events, packets) =
            RecvSession::open_numbered(params, NEXT_SINK.load(Ordering::Relaxed))
                .map_err(|error| format!("the receiving session did not open: {error}"))?;
        for change in std::mem::take(&mut self.early_keys) {
            apply_key(&mut session, change);
        }
        // Pictures are held to the sounds the playback plays: without `--speaker` none plays, and
        // each picture keeps its own timing.
        self.played = self
            .feeder
            .as_ref()
            .map_or_else(|| PlayedClocks::new(0), Feeder::played_clocks);
        // Without an output the call goes on: what is watched is received, not decoded.
        let notices = self
            .start_watching(session.sender_reports())
            .unwrap_or_default();
        let mut reporter = Reporter::start(
            packets,
            self.dump.clone(),
            self.feeder.take(),
            self.peer_overrides.clone(),
            self.stream_overrides.clone(),
        )?;
        reporter.set_master_volume(self.master_volume);
        // The handed-over playback retains its previous deafen and stream-bus state across session
        // rebuilds, so both values are always restated on the new reporter.
        reporter.set_deafened(self.deafened);
        reporter.set_stream_bus(self.stream_bus_gain, self.stream_bus_ramp);
        if self.debug.is_some() {
            reporter.set_debug(self.debug.clone());
        }
        let talking = reporter.take_talking();
        self.reporter = Some(reporter);
        let (inputs, events) = forward_media(events, notices, talking)?;
        self.inputs = Some(inputs);
        self.events = Some(events);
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

    /// With `--watch` and something decoded here: the presenter on the host's output, or on a
    /// counting one, its pictures held to what is played by the senders' `reports`. The decoders'
    /// notices, to forward; `Err`, said on stdout, when there is no output or no presenter.
    fn start_watching(
        &mut self,
        reports: SenderReports,
    ) -> Result<Option<mpsc::Receiver<WatchNotice>>, String> {
        if !self.watch.receives() {
            return Ok(None);
        }
        let Some(decodes) = self.decodes.clone() else {
            warn!("the decode probe did not answer: watched video is received, not decoded");
            return Ok(None);
        };
        let played = self.played.clone();
        let adapter = decode_adapter(&self.watch, self.device.as_ref());
        let started = match &self.video_output {
            Some(builder) => {
                let custom = builder.lock().unwrap_or_else(|e| e.into_inner())(&decodes, &adapter);
                custom.and_then(|mut custom| {
                    if self.device == Some(VideoDevice::SoftwareOnly) {
                        // Without one of the output's, the first sink would open a GPU.
                        custom.device.get_or_insert_with(GpuDevice::software_only);
                    }
                    // The probe asked the machine's GPU. An output without one takes what is
                    // decoded in software.
                    let without_gpu = custom.device.as_ref().is_some_and(GpuDevice::is_cpu_only);
                    let decodes = if without_gpu {
                        probe_software()
                    } else {
                        decodes
                    };
                    Watching::start_custom(
                        decodes,
                        adapter,
                        played,
                        reports,
                        crate::epoch(),
                        custom,
                    )
                })
            }
            None => Watching::start(decodes, adapter, played, reports, crate::epoch()),
        };
        match started {
            Ok((watching, notices)) => {
                self.watching = Some(watching);
                self.output = NEXT_OUTPUT.fetch_add(1, Ordering::Relaxed);
                self.recovery_reported = false;
                Ok(Some(notices))
            }
            Err(error) => {
                warn!("watched video is received, not decoded: {error}");
                emit(json!({ "event": "video_not_decoded", "error": error }));
                Err(error)
            }
        }
    }

    /// The number of the video output there is: another one after each `RestartVideo` and in each
    /// receiving session.
    pub fn output(&self) -> Option<u64> {
        self.watching.as_ref().map(|_| self.output)
    }

    /// The video output, for our own previews.
    pub fn watching(&mut self) -> Option<&mut Watching> {
        self.watching.as_mut()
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
            Ok(sink) => {
                sink_taken(sink);
                sink
            }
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
        if self.videos.contains_key(&sink) {
            // Video sinks stay paused on the SFU until `e2ee.media_ready` is true and the sink's
            // view role is visible (`Focused` / `Grid` / `Thumbnail`).
            self.sinks.added_paused(source, node, sink);
            self.apply_view_role(sink, matcher);
            self.emit_sources();
        } else {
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
        // Even when it is refused below: its id was given.
        sink_taken(added.id);
        #[cfg(test)]
        let added = tests::fed(added, self.feeds.as_ref());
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
                            self.announced.insert(added.id);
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
        let caps = sink_layer_capabilities(rtp_parameters);
        let tile = source_tile_key(source).unwrap_or(TileKey {
            client: source.owner.clone(),
            source: match source.kind {
                SourceType::Stream | SourceType::StreamAudio => VideoSource::Screen,
                _ => VideoSource::Camera,
            },
        });
        self.failed_tiles.remove(&tile);
        self.videos.insert(
            added.id,
            Watched {
                node,
                tile,
                codec_name: added.codec.name().to_string(),
                rtp_parameters: rtp_parameters.clone(),
                actions,
                caps,
                // SFU creates every sink paused; view-role logic unpauses when `media_ready` and
                // visible.
                current_config: SinkConfig {
                    paused: Some(true),
                    priority: None,
                    layers: None,
                },
                last_decrypt_drops: 0,
                last_frames_received: 0,
                needs_decrypt_recovery_kf: false,
            },
        );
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

    /// Received video goes to a new output: all that was made on the old one and its device goes,
    /// the host's builder is asked for an output again, and every video sink, one that failed too,
    /// is made again on it. The node keeps its sinks and is only asked for their key frames; a
    /// source left without a sink gets one. Without a new output video is received and not
    /// decoded, which the host is told once, until the next restart.
    ///
    /// Nothing is made anew of the old sinks' ids: what an old decoder still has to tell, or a
    /// report on its way, names a sink nobody has.
    ///
    /// Between receiving sessions there is nothing to do: the next one asks for its output itself.
    pub fn restart_video(&mut self, matcher: &mut RequestMatcher) {
        let Some(reports) = self.session.as_ref().map(RecvSession::sender_reports) else {
            return;
        };
        if let Some(watching) = self.watching.take() {
            let session = self.session.as_ref();
            watching.finish(|sink| session.and_then(|session| session.video_sink_stats(sink)));
        }
        self.say_all_gone();
        // All of them go before the first is made again: the sounds pictures follow are what
        // `infos` holds beside `videos`, so one left there would pass for a microphone.
        let mut before: Vec<(SinkId, Watched)> = self.videos.drain().collect();
        before.sort_by_key(|(sink, _)| *sink);
        let mut again = Vec::new();
        for (sink, watched) in before {
            // One that failed has left the receiving session already.
            if let Some(session) = &mut self.session
                && let Err(error) = session.remove_sink(sink)
            {
                debug!(sink = sink.0, "remove_sink: {error}");
            }
            if let Some(info) = self.infos.remove(&sink) {
                again.push((watched, info));
            }
        }
        let started = self.start_watching(reports).and_then(|notices| {
            match (notices, self.inputs.as_ref()) {
                (Some(notices), Some(inputs)) => {
                    let inputs = inputs.upgrade().ok_or("the receiving session has ended")?;
                    pipe(notices, inputs, MediaInput::Video)
                }
                _ => Ok(()),
            }
        });
        if let Err(error) = started {
            self.watching = None;
            self.recovery_reported = true;
            self.emit_ui(CallEvent::VideoRecoveryNeeded(error));
        }
        info!(
            sinks = again.len(),
            on = self.watching.is_some(),
            "received video restarted"
        );
        if self.watching.is_some() {
            self.sinks.forgive_video();
        }
        for (watched, info) in again {
            self.make_again(watched, info, matcher);
        }
        if self.watching.is_some() {
            let steps = self.sinks.ensure();
            self.take(steps, matcher);
        }
        self.emit_sources();
    }

    /// Receives `before`, a video sink taken out of the receiving session, under a new id. What
    /// was known of it by its old id is known by the new one.
    fn make_again(&mut self, before: Watched, mut info: SinkInfo, matcher: &mut RequestMatcher) {
        let node = before.node;
        let added = self
            .sinks
            .source(&info.source)
            .cloned()
            .ok_or_else(|| "its source is gone".to_string())
            .and_then(|source| {
                let sender = info.sender.as_u64().ok_or("its owner is no client id")?;
                self.add_video(sender, &source, node, &before.rtp_parameters)
            });
        let sink = match added {
            Ok(sink) => sink,
            Err(error) => {
                warn!(source = %info.source, %node, "the sink cannot be received again: {error}");
                // It is out of the receiving session: only the node still has it.
                let _ = self.sinks.closed(&[node]);
                self.take(vec![Step::Close(node)], matcher);
                self.retry(&info.source, "add_video_sink", &error, true);
                return;
            }
        };
        let old = std::mem::replace(&mut info.sink, sink);
        self.sinks.renumbered(&info.source, sink);
        self.infos.insert(sink, info);
        if let Some(watched) = self.videos.get_mut(&sink) {
            watched.actions = before.actions;
            watched.current_config = before.current_config;
        }
        if let Some(role) = self.view_roles.remove(&old) {
            self.view_roles.insert(sink, role);
        }
        let asked = self.role_requests.values_mut();
        for of in asked.chain(self.layer_requests.values_mut().map(|(of, _)| of)) {
            if *of == old {
                *of = sink;
            }
        }
        self.apply_view_role(sink, matcher);
        if self.watching.as_ref().is_some_and(|w| w.has(sink)) {
            // Asked both ways: a still share sends no packet that would show an RTCP request lost.
            self.recovery_key_frames.push(node);
            if let Some(session) = &self.session {
                let _ = session.request_key_frame(sink);
            }
        }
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
                    let was_watched = self.videos.remove(&sink).is_some();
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
                    }
                    self.say_gone(sink);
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
                    if was_watched {
                        pylon_media::memory::reclaim_unused_heap();
                    }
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
        self.emit_sources();
    }

    pub fn sources_removed(&mut self, sources: &[Source], matcher: &mut RequestMatcher) {
        for source in sources {
            if let Some(tile) = source_tile_key(source) {
                self.failed_tiles.remove(&tile);
            }
            let steps = self.sinks.remove(&source.node);
            self.take(steps, matcher);
        }
        self.emit_sources();
    }

    pub fn source_replaced(&mut self, old: &NodeId, new: &Source, matcher: &mut RequestMatcher) {
        if let Some(tile) = source_tile_key(new) {
            self.failed_tiles.remove(&tile);
        }
        let steps = self.sinks.replace(old, new, &self.me);
        self.take(steps, matcher);
        self.emit_sources();
    }

    pub fn source_updated(&mut self, source: &Source) {
        self.sinks.source_updated(source);
        self.emit_sources();
    }

    pub fn members_left(&mut self, clients: &[Snowflake], matcher: &mut RequestMatcher) {
        for client in clients {
            self.failed_tiles.retain(|tile, _| &tile.client != client);
            let steps = self.sinks.member_left(client);
            self.take(steps, matcher);
        }
        self.emit_sources();
    }

    /// After a snapshot or a resume: a wanted source without a sink gets one, and desired view
    /// roles chosen while the voice socket was detached are applied to the node.
    pub fn ensure(&mut self, matcher: &mut RequestMatcher) {
        let steps = self.sinks.ensure();
        self.take(steps, matcher);
        self.apply_all_view_roles(matcher);
        self.emit_sources();
    }

    /// Closed: our nodes the node closed.
    pub fn closed(&mut self, nodes: &[LocalId], matcher: &mut RequestMatcher) {
        let steps = self.sinks.closed(nodes);
        self.take(steps, matcher);
        self.emit_sources();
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
                for v in &stats.video_sinks {
                    if let Some(watched) = self.videos.get_mut(&v.sink) {
                        let drops = v.decrypt_drops.total();
                        if drops > watched.last_decrypt_drops {
                            watched.needs_decrypt_recovery_kf = true;
                        }
                        if watched.needs_decrypt_recovery_kf
                            && v.frames_received > watched.last_frames_received
                        {
                            watched.needs_decrypt_recovery_kf = false;
                            self.recovery_key_frames.push(watched.node);
                            if let Some(session) = &self.session {
                                let _ = session.request_key_frame(v.sink);
                            }
                        }
                        watched.last_decrypt_drops = drops;
                        watched.last_frames_received = v.frames_received;
                    }
                }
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
                if let Some(reason) = unusable
                    && !self.recovery_reported
                {
                    self.recovery_reported = true;
                    self.emit_ui(CallEvent::VideoRecoveryNeeded(reason));
                }
                self.tell_debug(|| {
                    received_sounds(&stats, |sink| {
                        let info = self.infos.get(&sink)?;
                        Some((info.sender.clone(), info.stream_key.is_some()))
                    })
                });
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
                    self.take_down_video(sink, message);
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
    /// of the sender), a sink that cannot go on (said, and taken down: the call goes on). What is to
    /// be done for one of our own previews is handed back: nothing of it is received.
    pub fn video_notice(&mut self, notice: WatchNotice) -> Option<PreviewNews> {
        match self.watching.as_mut()?.notice(notice) {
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
            Some(VideoEvent::KeyFrameWanted(sink)) if is_preview(sink) => {
                return Some(PreviewNews::KeyFrameWanted(sink));
            }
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
                if is_preview(sink) {
                    return Some(PreviewNews::Failed(sink));
                }
                self.take_down_video(sink, message);
            }
        }
        None
    }

    /// A watched sink whose decoding failed leaves the receiving session and makes no more timed
    /// requests; its node stays, so that it is not made again, its row stays in the totals, and it
    /// stays known as a video sink until its source goes.
    fn take_down_video(&mut self, sink: SinkId, reason: String) {
        if let Some(watched) = self.videos.get_mut(&sink) {
            watched.actions.clear();
            self.failed_tiles.insert(watched.tile.clone(), reason);
        }
        if let Some(session) = &mut self.session
            && let Err(error) = session.remove_sink(sink)
        {
            debug!(sink = sink.0, "remove_sink: {error}");
        }
        self.say_gone(sink);
        self.emit_sources();
        pylon_media::memory::reclaim_unused_heap();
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
    pub fn shutdown(
        &mut self,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> Option<Ticket> {
        info!(
            sinks = self.sinks.receiving(),
            "closing the sinks and the receive transport"
        );
        self.path.stop();
        let steps = self.sinks.close_all();
        self.take(steps, matcher);
        let transport = self.transport.id()?;
        self.transport = Transport::Closing;
        let ticket = matcher
            .request(Request::CloseTransport { transport })
            .inspect_err(|error| debug!("CloseTransport not sent: {error}"))
            .ok();
        budget.begin_close(TransportSlot::Receive, ticket);
        ticket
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
        self.say_all_gone();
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
        self.role_requests.clear();
        self.failed_tiles.clear();
        self.emit_sources();
        // The session's end ended every sink's tap and pictures: their threads finish now.
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        pylon_media::memory::reclaim_unused_heap();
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

/// The GPU the host shows video from, else the one `--decode-adapter` names, else the system's.
pub(crate) fn decode_adapter(watch: &WatchVideo, device: Option<&VideoDevice>) -> DecodeAdapter {
    match device {
        Some(VideoDevice::Adapter(adapter)) => adapter.clone(),
        Some(VideoDevice::SoftwareOnly) => DecodeAdapter::System,
        None => watch
            .decode_adapter
            .clone()
            .map_or(DecodeAdapter::System, DecodeAdapter::Named),
    }
}

/// Forwards the receiving session's events, the decoders' notices (when watching), and playback
/// talking notifications into one tokio channel. Its sender, for what is forwarded later, and its
/// receiver.
fn forward_media(
    events: mpsc::Receiver<RecvEvent>,
    notices: Option<mpsc::Receiver<WatchNotice>>,
    talking: Option<UnboundedReceiver<(u64, bool)>>,
) -> Result<
    (
        WeakUnboundedSender<MediaInput>,
        UnboundedReceiver<MediaInput>,
    ),
    String,
> {
    let (to, into) = unbounded_channel();
    pipe(events, to.clone(), MediaInput::Received)?;
    if let Some(notices) = notices {
        pipe(notices, to.clone(), MediaInput::Video)?;
    }
    if let Some(mut talking) = talking {
        let to_talk = to.clone();
        tokio::spawn(async move {
            while let Some((sender, talking)) = talking.recv().await {
                if to_talk
                    .send(MediaInput::Talking { sender, talking })
                    .is_err()
                {
                    break;
                }
            }
        });
    }
    Ok((to.downgrade(), into))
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
pub(crate) mod tests {
    use std::{
        collections::BTreeMap,
        sync::atomic::{AtomicBool, AtomicUsize},
        time::Duration,
    };

    use pylon_call_api::{TileKey, VideoSource};
    use pylon_media::{
        LayerSpan, ReceivedFrame, RecvCodec,
        video::{decode::SurfaceLayout, present::Follow, watch::follow_of},
    };
    use pylon_voice_e2ee::{KEY_LEN, ReceiveKey};

    use super::*;
    use crate::CustomVideoOutput;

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
        let mut budget = TransportBudget::new();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.start(&mut matcher, &mut budget).unwrap();
        media.start(&mut matcher, &mut budget).unwrap();
        let sent = matcher.take_outgoing();
        assert_eq!(sent.len(), 1);
        assert_eq!(budget.active_count(), 1);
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
        let mut budget = TransportBudget::new();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.start(&mut matcher, &mut budget).unwrap();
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
        let ended = media.settled(&settled[0], &mut matcher, &mut budget, &HashMap::new());
        assert!(ended.is_err());
        assert_eq!(budget.active_count(), 0);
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
                tile: TileKey {
                    client: Snowflake::parse("7").unwrap(),
                    source: VideoSource::Screen,
                },
                codec_name: "H264".into(),
                rtp_parameters: Value::Null,
                actions: vec![(Instant::now(), Action::KeyFrame)],
                caps: LayerCapabilities::default(),
                current_config: SinkConfig::default(),
                last_decrypt_drops: 0,
                last_frames_received: 0,
                needs_decrypt_recovery_kf: false,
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
        media.take_down_video(SinkId(2), "failed".into());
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
        let mut budget = TransportBudget::new();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        assert_eq!(media.shutdown(&mut matcher, &mut budget), None);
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
                tile: TileKey {
                    client: Snowflake::parse("7").unwrap(),
                    source: VideoSource::Screen,
                },
                codec_name: "H264".into(),
                rtp_parameters: Value::Null,
                actions: vec![(Instant::now(), Action::KeyFrame)],
                caps: LayerCapabilities::default(),
                current_config: SinkConfig::default(),
                last_decrypt_drops: 0,
                last_frames_received: 0,
                needs_decrypt_recovery_kf: false,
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

    #[test]
    fn video_sinks_stay_paused_until_media_ready_and_follow_view_roles() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.videos.insert(
            SinkId(5),
            Watched {
                node: LocalId(15),
                tile: TileKey {
                    client: Snowflake::parse("2").unwrap(),
                    source: VideoSource::Screen,
                },
                codec_name: "H264".into(),
                rtp_parameters: Value::Null,
                actions: Vec::new(),
                caps: LayerCapabilities {
                    max_spatial: 2,
                    max_temporal: 2,
                },
                current_config: SinkConfig {
                    paused: Some(true),
                    priority: None,
                    layers: None,
                },
                last_decrypt_drops: 0,
                last_frames_received: 0,
                needs_decrypt_recovery_kf: false,
            },
        );

        // Before media_ready, assigning Focused must keep the sink paused (no ConfigureSink sent).
        let mut roles = HashMap::new();
        roles.insert(SinkId(5), ViewRole::Focused);
        media.set_view_roles(roles, &mut matcher);
        assert!(matcher.take_outgoing().is_empty());

        // Once media_ready becomes true, ConfigureSink unpauses with Focused priority & max layers.
        media.set_media_ready(true, &mut matcher);
        let out = matcher.take_outgoing();
        assert!(matches!(
            out.first(),
            Some(Request::ConfigureSink {
                node: LocalId(15),
                config: SinkConfig {
                    paused: Some(false),
                    priority: Some(p),
                    layers: Some(SinkLayers {
                        spatial: 2,
                        temporal: Some(2),
                    }),
                },
            }) if p.get() == 2
        ));

        // Switching to Hidden pauses the sink.
        let mut hidden = HashMap::new();
        hidden.insert(SinkId(5), ViewRole::Hidden);
        media.set_view_roles(hidden, &mut matcher);
        let out = matcher.take_outgoing();
        assert!(matches!(
            out.first(),
            Some(Request::ConfigureSink {
                node: LocalId(15),
                config: SinkConfig {
                    paused: Some(true),
                    priority: None,
                    layers: None,
                },
            })
        ));
    }

    #[test]
    fn decrypt_recovery_on_video_sink_requests_key_frame_over_voice_socket() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.videos.insert(
            SinkId(7),
            Watched {
                node: LocalId(27),
                tile: TileKey {
                    client: Snowflake::parse("7").unwrap(),
                    source: VideoSource::Screen,
                },
                codec_name: "H264".into(),
                rtp_parameters: Value::Null,
                actions: Vec::new(),
                caps: LayerCapabilities::default(),
                current_config: SinkConfig::default(),
                last_decrypt_drops: 0,
                last_frames_received: 0,
                needs_decrypt_recovery_kf: false,
            },
        );

        let stats_with_drops = |no_key: u64, frames: u64| {
            let mut stats = pylon_media::RecvStats::default();
            stats.video_sinks.push(pylon_media::VideoSinkStats {
                sink: SinkId(7),
                codec: pylon_media::RecvCodec::H264,
                packets: 0,
                bytes: 0,
                packets_lost: 0,
                loss_fraction: None,
                nacks: 0,
                plis: 0,
                key_frames: 0,
                decrypt_drops: pylon_media::DecryptDrops {
                    no_key,
                    ..Default::default()
                },
                frames_received: frames,
                frames_dropped_incomplete: 0,
                frames_dropped_behind: 0,
                failed: None,
            });
            stats
        };

        // First stats: decrypt drops without decrypted frames yet -> no RequestKeyFrame yet.
        media
            .event(RecvEvent::Stats(stats_with_drops(3, 0)))
            .unwrap();
        media.flush_recovery_key_frames(&mut matcher);
        assert!(matcher.take_outgoing().is_empty());

        // Next stats: frames decrypt again -> emits RequestKeyFrame for node 27.
        media
            .event(RecvEvent::Stats(stats_with_drops(3, 2)))
            .unwrap();
        media.flush_recovery_key_frames(&mut matcher);
        assert_eq!(
            matcher.take_outgoing(),
            vec![Request::RequestKeyFrame { node: LocalId(27) }]
        );

        // Steady subsequent frames without new drops do not re-request keyframes.
        media
            .event(RecvEvent::Stats(stats_with_drops(3, 10)))
            .unwrap();
        media.flush_recovery_key_frames(&mut matcher);
        assert!(matcher.take_outgoing().is_empty());
    }

    /// Where the test puts each video sink's pictures.
    pub(crate) type Feeds = Arc<Mutex<HashMap<SinkId, mpsc::SyncSender<ReceivedFrame>>>>;

    /// `added` with its pictures coming from `feeds`, when a test has them.
    pub(super) fn fed(
        added: pylon_media::VideoSinkAdded,
        feeds: Option<&Feeds>,
    ) -> pylon_media::VideoSinkAdded {
        let Some(feeds) = feeds else {
            return added;
        };
        let (feed, frames) = mpsc::sync_channel(64);
        feeds.lock().unwrap().insert(added.id, feed);
        pylon_media::VideoSinkAdded { frames, ..added }
    }

    /// One output the fake builder handed out: what reached it, added up over every reading.
    pub(crate) struct Output {
        counts: pylon_video_count::Counts,
        device: GpuDevice,
        pictures: BTreeMap<SinkId, u64>,
    }

    /// The host's end of the video outputs, which outlives every receiving session.
    #[derive(Clone, Default)]
    pub(crate) struct Host {
        outputs: Arc<Mutex<Vec<Output>>>,
        /// How often the builder was asked for an output.
        pub asked: Arc<AtomicUsize>,
        /// The builder has no output to give.
        refuses: Arc<AtomicBool>,
        pub said: Arc<Mutex<Vec<CallEvent>>>,
    }

    impl Host {
        pub fn builder(&self) -> SharedVideoOutputBuilder {
            let host = self.clone();
            Arc::new(Mutex::new(Box::new(move |_: &_, _: &_| {
                host.asked.fetch_add(1, Ordering::SeqCst);
                if host.refuses.load(Ordering::SeqCst) {
                    return Err("no output to give".into());
                }
                let (output, counts) = pylon_video_count::CountingOutput::new(crate::epoch());
                let device = GpuDevice::software_only();
                host.outputs.lock().unwrap().push(Output {
                    counts,
                    device: device.clone(),
                    pictures: BTreeMap::new(),
                });
                Ok(CustomVideoOutput {
                    output: Box::new(output),
                    device: Some(device),
                    layout: SurfaceLayout::Linear,
                    on_feedback: None,
                })
            })))
        }

        /// The pictures that reached output `n`, counted from 1.
        pub fn pictures(&self, n: usize) -> u64 {
            let mut outputs = self.outputs.lock().unwrap();
            let Some(output) = outputs.get_mut(n - 1) else {
                return 0;
            };
            for counts in output.counts.take() {
                *output.pictures.entry(counts.sink).or_default() += counts.pictures;
            }
            output.pictures.values().sum()
        }

        /// What the core said of its video since this was last asked: a sink added with its member,
        /// kind and stream key, a sink removed, or that video needs a recovery.
        fn said(&self) -> Vec<Said> {
            let said = std::mem::take(&mut *self.said.lock().unwrap());
            said.into_iter()
                .filter_map(|event| match event {
                    CallEvent::VideoSinkAdded {
                        sink,
                        member_name,
                        kind,
                        stream_key,
                        ..
                    } => Some(Said::Added(sink, member_name, kind, stream_key)),
                    CallEvent::VideoSinkRemoved(sink) => Some(Said::Removed(sink)),
                    CallEvent::VideoRecoveryNeeded(reason) => Some(Said::Recovery(reason)),
                    _ => None,
                })
                .collect()
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Said {
        Added(SinkId, String, VideoKind, Option<String>),
        Removed(SinkId),
        Recovery(String),
    }

    /// The sinks among `said` that were added, in order.
    fn added(said: &[Said]) -> Vec<SinkId> {
        said.iter()
            .filter_map(|said| match said {
                Said::Added(sink, ..) => Some(*sink),
                _ => None,
            })
            .collect()
    }

    /// A call's receiving side in the channel: a real receiving session, a node played by
    /// `answer`, and each video sink's pictures fed by the test in place of the network's.
    struct Rig {
        host: Host,
        media: Media,
        matcher: RequestMatcher,
        budget: TransportBudget,
        inputs: UnboundedReceiver<MediaInput>,
        feeds: Feeds,
        /// The SSRC the node gives the next sink.
        next_ssrc: u32,
        /// Where a node's silent end is: nothing there answers.
        node: std::net::UdpSocket,
    }

    impl Rig {
        fn new(host: &Host) -> Rig {
            let me = Snowflake::parse("1").unwrap();
            let names = [("7", "Ana"), ("8", "Ben")]
                .map(|(id, name)| (Snowflake::parse(id).unwrap(), name.to_string()))
                .into();
            let feeds = Feeds::default();
            let said = host.said.clone();
            let mut media = Media::new(me, None, None)
                .with_watch(WatchVideo {
                    kinds: vec![SourceType::Webcam, SourceType::Stream],
                    // Only an output's own device is there: opening another one fails.
                    decode_adapter: Some("no such adapter".into()),
                    ..WatchVideo::default()
                })
                .with_decoding(Some(pylon_media::video::decode::probe_software()))
                .with_hooks(
                    Some(host.builder()),
                    Some(Arc::new(move |event| said.lock().unwrap().push(event))),
                    names,
                    false,
                );
            media.feeds = Some(feeds.clone());
            let router = include_str!("../testdata/router-rtp-capabilities-dev-node.json");
            media.set_router_capabilities(serde_json::from_str(router).unwrap());
            let mut matcher = RequestMatcher::default();
            let mut budget = TransportBudget::new();
            media.start(&mut matcher, &mut budget).unwrap();
            let mut rig = Rig {
                host: host.clone(),
                media,
                matcher,
                budget,
                inputs: unbounded_channel().1,
                feeds,
                next_ssrc: 1000,
                node: std::net::UdpSocket::bind("127.0.0.1:0").unwrap(),
            };
            rig.answer();
            rig.inputs = rig
                .media
                .take_events()
                .expect("the receiving session opened");
            rig
        }

        /// Answers every request as the node would, until none is left. The requests, in order.
        fn answer(&mut self) -> Vec<Request> {
            let mut sent = Vec::new();
            loop {
                self.media.flush_recovery_key_frames(&mut self.matcher);
                let out = self.matcher.take_outgoing();
                if out.is_empty() {
                    return sent;
                }
                for request in &out {
                    let answer = match request {
                        Request::CreateTransport { new_transport, .. } => {
                            Some(ServerMessage::Transport {
                                transport: *new_transport,
                                parameters: self.transport(),
                            })
                        }
                        Request::ConnectTransport { transport, .. } => {
                            Some(ServerMessage::TransportConnected {
                                transport: *transport,
                            })
                        }
                        Request::CreateSink {
                            new_node, source, ..
                        } => Some(ServerMessage::Sink {
                            node: *new_node,
                            rtp_parameters: self.consumer(source),
                        }),
                        Request::Sync { callback } => Some(ServerMessage::Done {
                            callback: *callback,
                        }),
                        _ => None,
                    };
                    if let Some(answer) = answer {
                        self.matcher.handle(&answer);
                    }
                    for settled in self.matcher.take_settled() {
                        self.media
                            .settled(
                                &settled,
                                &mut self.matcher,
                                &mut self.budget,
                                &HashMap::new(),
                            )
                            .unwrap();
                    }
                }
                sent.extend(out);
            }
        }

        fn transport(&self) -> Value {
            node_transport(self.node.local_addr().unwrap().port())
        }

        fn consumer(&mut self, source: &NodeId) -> Value {
            let ssrc = self.next_ssrc;
            self.next_ssrc += 2;
            let sound = self.media.sinks.source(source).unwrap().kind.is_audio();
            node_consumer(sound, ssrc)
        }

        /// `sources` come into the channel, and the node makes their sinks.
        fn join(&mut self, sources: &[Source]) {
            self.media.sources_added(sources, &mut self.matcher);
            for request in self.media.take_watch_requests() {
                if let WatchRequest::Watch(key) = request {
                    self.media.watch_granted(&key, &mut self.matcher);
                }
            }
            self.answer();
        }

        /// The receiving session's sink of `source`.
        fn sink(&self, source: &Source) -> Option<SinkId> {
            let of = |info: &&SinkInfo| info.source == source.node;
            self.media.infos.values().find(of).map(|info| info.sink)
        }

        /// Closes the session. The feeds end first, as the network's pictures end with a sink.
        fn close(&mut self) {
            self.feeds.lock().unwrap().clear();
            self.media.close();
        }

        fn restart(&mut self) -> Vec<Request> {
            self.media.restart_video(&mut self.matcher);
            self.answer()
        }

        /// Sends the test clip's first `count` pictures to `sink` from its key picture on.
        fn feed(&self, sink: SinkId, count: usize) {
            feed(&self.feeds, sink, count);
        }

        /// Waits until output `n` has more than `before` pictures.
        fn reached(&self, n: usize, before: u64) -> bool {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if self.host.pictures(n) > before {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        }

        /// Waits until the decoder of `sink` told the session's loop that it opened.
        fn decoder_heard(&mut self, sink: SinkId) -> bool {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                while let Ok(input) = self.inputs.try_recv() {
                    if let MediaInput::Video(notice) = input {
                        self.media.video_notice(notice);
                    }
                }
                let watching = self.media.watching.as_mut().expect("watching");
                let rows = watching.second(&pylon_media::RecvStats::default());
                if rows
                    .iter()
                    .any(|row| row.sink == sink && row.decoder.is_some())
                {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        }
    }

    /// A transport as the node makes it, at `port` of this machine.
    pub(crate) fn node_transport(port: u16) -> Value {
        json!({
            "id": "transport",
            "ice_parameters": { "usernameFragment": "node", "password": "nodenodenodenodenodenode" },
            "ice_candidates": [{
                "protocol": "udp", "address": "127.0.0.1", "port": port,
            }],
            "dtls_parameters": { "role": "auto", "fingerprints": [{
                "algorithm": "sha-256", "value": vec!["AB"; 32].join(":"),
            }] },
        })
    }

    /// The consumer the node makes of a source: Opus for a sound, VP9 for a picture.
    pub(crate) fn node_consumer(sound: bool, ssrc: u32) -> Value {
        let (codecs, encoding) = if sound {
            let opus = json!({
                "mimeType": "audio/opus", "payloadType": 100, "clockRate": 48000, "channels": 2,
                "parameters": {}, "rtcpFeedback": [],
            });
            (json!([opus]), json!({ "ssrc": ssrc }))
        } else {
            let video = |mime: &str, pt: u8, parameters: Value, feedback: Value| {
                json!({
                    "mimeType": mime, "payloadType": pt, "clockRate": 90000,
                    "parameters": parameters, "rtcpFeedback": feedback,
                })
            };
            let pli = json!([{ "type": "nack", "parameter": "pli" }]);
            let vp9 = video("video/VP9", 103, json!({ "profile-id": 0 }), pli);
            let rtx = video("video/rtx", 104, json!({ "apt": 103 }), json!([]));
            let encoding = json!({ "ssrc": ssrc, "rtx": { "ssrc": ssrc + 1 } });
            (json!([vp9, rtx]), encoding)
        };
        json!({
            "mid": ssrc.to_string(),
            "codecs": codecs,
            "headerExtensions": [{
                "uri": "urn:ietf:params:rtp-hdrext:sdes:mid", "id": 1, "encrypt": false, "parameters": {},
            }],
            "encodings": [encoding],
            "rtcp": { "cname": "node", "reducedSize": true, "mux": true },
        })
    }

    /// Sends the test clip's first `count` pictures to `sink` from its key picture on.
    pub(crate) fn feed(feeds: &Feeds, sink: SinkId, count: usize) {
        let feed = feeds.lock().unwrap()[&sink].clone();
        for (n, data) in clip().into_iter().take(count).enumerate() {
            let now = Instant::now();
            let _ = feed.send(ReceivedFrame {
                sink,
                codec: RecvCodec::Vp9,
                key: n == 0,
                rtp_time: n as u32 * 3000,
                capture_time: None,
                arrival: now,
                complete: now,
                layers: vec![LayerSpan {
                    spatial: 0,
                    range: 0..data.len(),
                }],
                data,
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The pictures of the VP9 test clip, whose first is a key picture.
    fn clip() -> Vec<Vec<u8>> {
        let file = include_bytes!(
            "../../../media-engine/pylon-media/testdata/video/vp9-profile0-320x180.ivf"
        );
        let mut at = u16::from_le_bytes([file[6], file[7]]) as usize;
        let mut pictures = Vec::new();
        while at < file.len() {
            let size = u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            pictures.push(file[at + 12..at + 12 + size].to_vec());
            at += 12 + size;
        }
        pictures
    }

    fn channel_source(
        node: &str,
        owner: &str,
        kind: SourceType,
        stream_key: Option<&str>,
    ) -> Source {
        Source {
            node: serde_json::from_value(json!(node)).unwrap(),
            owner: Snowflake::parse(owner).unwrap(),
            ..source_of(kind, stream_key)
        }
    }

    /// Ana's microphone and webcam, and Ben's share.
    fn channel() -> [Source; 3] {
        [
            channel_source("a:1", "7", SourceType::Microphone, None),
            channel_source("a:2", "7", SourceType::Webcam, None),
            channel_source("b:1", "8", SourceType::Stream, Some("8:3:screen")),
        ]
    }

    #[tokio::test]
    async fn after_a_restart_pictures_reach_the_new_output_and_none_the_old_one() {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        let [mic, cam, share] = channel();
        rig.join(&[mic.clone(), cam.clone(), share.clone()]);
        let (old_cam, old_share) = (rig.sink(&cam).unwrap(), rig.sink(&share).unwrap());
        let ana = |sink| Said::Added(sink, "Ana".into(), VideoKind::Webcam, None);
        let ben = |sink| {
            Said::Added(
                sink,
                "Ben".into(),
                VideoKind::Stream,
                Some("8:3:screen".into()),
            )
        };
        assert_eq!(host.said(), [ana(old_cam), ben(old_share)]);
        rig.feed(old_cam, 5);
        assert!(rig.reached(1, 0), "no picture reached the first output");

        let nodes = [&cam, &share]
            .map(|source| rig.media.infos[&rig.sink(source).unwrap()].node)
            .map(|node| Request::RequestKeyFrame { node });
        let sent = rig.restart();
        let on_the_first = host.pictures(1);
        let (new_cam, new_share) = (rig.sink(&cam).unwrap(), rig.sink(&share).unwrap());
        rig.feed(new_cam, 5);
        rig.feed(new_share, 5);
        assert!(
            rig.reached(2, 0),
            "no picture reached the second output; the first has {} more, and the builder was asked {} time(s)",
            host.pictures(1) - on_the_first,
            host.asked.load(Ordering::SeqCst),
        );
        assert_eq!(host.pictures(1), on_the_first, "the old output got more");
        assert_eq!(host.asked.load(Ordering::SeqCst), 2);
        assert_eq!(
            host.said(),
            [
                Said::Removed(old_cam),
                Said::Removed(old_share),
                ana(new_cam),
                ben(new_share),
            ]
        );
        assert!(new_cam > old_share && new_share > new_cam);
        assert_eq!(sent, nodes, "a key frame of each sender, and nothing else");
        // What the new decoders tell reaches the session's loop.
        assert!(rig.decoder_heard(new_cam));
        rig.close();
    }

    #[tokio::test]
    async fn a_restart_with_nothing_watched_gives_the_next_stream_the_new_output() {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        assert!(rig.restart().is_empty());
        assert!(host.said().is_empty());
        let [_, cam, _] = channel();
        rig.join(std::slice::from_ref(&cam));
        rig.feed(rig.sink(&cam).unwrap(), 5);
        assert!(
            rig.reached(2, 0),
            "no picture reached the second output; the first has {}",
            host.pictures(1)
        );
        assert_eq!(host.pictures(1), 0);
        rig.close();
    }

    #[tokio::test]
    async fn a_restart_without_an_output_is_said_once_leaves_the_sound_and_the_next_restart_brings_video_back()
     {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        let [mic, cam, share] = channel();
        rig.join(&[mic.clone(), cam.clone()]);
        let (voice, old_cam) = (rig.sink(&mic).unwrap(), rig.sink(&cam).unwrap());
        host.said();

        host.refuses.store(true, Ordering::SeqCst);
        let sent = rig.restart();
        assert_eq!(
            host.said(),
            [
                Said::Removed(old_cam),
                Said::Recovery("no output to give".into())
            ]
        );
        assert!(
            sent.is_empty(),
            "asked of the node without an output: {sent:?}"
        );
        // A report of the receiving session and a share that comes meanwhile say nothing more.
        rig.media
            .event(RecvEvent::Stats(pylon_media::RecvStats::default()))
            .unwrap();
        rig.join(std::slice::from_ref(&share));
        assert!(host.said().is_empty());
        // The voice has the sink it had, in the receiving session too, and its counter runs.
        assert_eq!(rig.sink(&mic), Some(voice));
        assert_eq!(
            audio_views(&rig.media.infos, &rig.media.videos)
                .iter()
                .map(|view| view.id)
                .collect::<Vec<_>>(),
            [voice]
        );
        assert!(rig.media.reporter.is_some());

        host.refuses.store(false, Ordering::SeqCst);
        rig.restart();
        let (new_cam, new_share) = (rig.sink(&cam).unwrap(), rig.sink(&share).unwrap());
        assert_eq!(added(&host.said()), [new_cam, new_share]);
        rig.feed(new_cam, 5);
        assert!(rig.reached(2, 0), "no picture after the second restart");
        assert_eq!(rig.sink(&mic), Some(voice));
        let session = rig.media.session.as_mut().unwrap();
        assert_eq!(session.remove_sink(voice), Ok(()), "the voice was received");
        rig.close();
    }

    #[tokio::test]
    async fn closing_a_session_says_every_video_sink_gone_and_the_next_sessions_sinks_have_new_ids()
    {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        let sources = channel();
        rig.join(&sources);
        let old: Vec<SinkId> = sources.iter().map(|s| rig.sink(s).unwrap()).collect();
        host.said();
        rig.close();
        assert_eq!(host.said(), [Said::Removed(old[1]), Said::Removed(old[2])]);

        let mut rig = Rig::new(&host);
        rig.join(&sources);
        let new: Vec<SinkId> = sources.iter().map(|s| rig.sink(s).unwrap()).collect();
        assert!(
            new.iter().all(|sink| !old.contains(sink)),
            "ids given again: {old:?}, then {new:?}"
        );
        assert_eq!(added(&host.said()), new[1..]);
        rig.close();
    }

    #[tokio::test]
    async fn a_restart_makes_a_failed_sink_again_and_one_whose_retries_are_spent() {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        let [_, cam, share] = channel();
        rig.join(std::slice::from_ref(&cam));
        let old_cam = rig.sink(&cam).unwrap();
        // The output's device is lost: the sink there is fails, and the share that comes finds no
        // device and is given up on.
        host.outputs.lock().unwrap()[0].device.mark_stuck();
        rig.media
            .event(RecvEvent::VideoSinkFailed {
                sink: old_cam,
                reason: pylon_media::VideoSinkFailure::Internal,
                message: "lost".into(),
            })
            .unwrap();
        rig.join(std::slice::from_ref(&share));
        while let Some(at) = rig.media.retry_deadline() {
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
            rig.media.retry_due(&mut rig.matcher);
            rig.answer();
        }
        assert_eq!(rig.sink(&share), None);
        let said = host.said();
        assert_eq!(said.last(), Some(&Said::Removed(old_cam)), "{said:?}");

        rig.restart();
        let (new_cam, new_share) = (rig.sink(&cam), rig.sink(&share));
        assert_eq!(
            added(&host.said()),
            [new_cam, new_share]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        );
        assert!(new_cam > Some(old_cam) && new_share > new_cam);
        rig.close();
    }

    #[tokio::test]
    async fn a_restarted_sink_keeps_its_view_role_and_what_the_node_was_told_of_it() {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        let [_, cam, share] = channel();
        rig.join(&[cam.clone(), share.clone()]);
        let roles = [(&cam, ViewRole::Focused), (&share, ViewRole::Hidden)]
            .map(|(source, role)| (rig.sink(source).unwrap(), role));
        rig.media.set_media_ready(true, &mut rig.matcher);
        rig.media.set_view_roles(roles.into(), &mut rig.matcher);
        rig.answer();

        let sent = rig.restart();
        assert!(
            sent.iter()
                .all(|request| matches!(request, Request::RequestKeyFrame { .. })),
            "the node is told nothing it knows: {sent:?}"
        );
        // The new sinks answer to roles as the old ones did.
        let new_cam = rig.sink(&cam).unwrap();
        assert_eq!(rig.media.desired_view_role(new_cam), ViewRole::Focused);
        let paused = |rig: &Rig, source| {
            let sink = rig.sink(source).unwrap();
            rig.media.videos[&sink].current_config.paused
        };
        assert_eq!(paused(&rig, &cam), Some(false));
        assert_eq!(paused(&rig, &share), Some(true));
        assert_eq!(added(&host.said()).last(), rig.sink(&share).as_ref());
        rig.close();
    }

    /// Encodes `frames` 20 ms 440 Hz mono Opus frames for feeding into an in-memory playback.
    fn encode_opus_tone(frames: usize) -> Vec<Vec<u8>> {
        let mut err = 0;
        let enc = unsafe {
            opusic_sys::opus_encoder_create(48_000, 1, opusic_sys::OPUS_APPLICATION_VOIP, &mut err)
        };
        assert_eq!(err, 0);
        let mut packets = Vec::with_capacity(frames);
        for n in 0..frames {
            let pcm: Vec<f32> = (n * 960..(n + 1) * 960)
                .map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin() * 0.4)
                .collect();
            let mut out = vec![0u8; 1500];
            let len = unsafe {
                opusic_sys::opus_encode_float(enc, pcm.as_ptr(), 960, out.as_mut_ptr(), 1500)
            };
            assert!(len > 0);
            out.truncate(len as usize);
            packets.push(out);
        }
        unsafe { opusic_sys::opus_encoder_destroy(enc) };
        packets
    }

    /// Opens a receive transport on `media` using a local silent UDP socket so `Reporter` starts
    /// with the handed-over `Feeder`, then closes `media` and returns that `Feeder`.
    fn open_and_close_with_feeder(mut media: Media) -> Feeder {
        let router = include_str!("../testdata/router-rtp-capabilities-dev-node.json");
        media.set_router_capabilities(serde_json::from_str(router).unwrap());
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let params = node_transport(udp.local_addr().unwrap().port());
        let mut matcher = RequestMatcher::default();
        let mut budget = TransportBudget::new();
        media.start(&mut matcher, &mut budget).unwrap();
        let Request::CreateTransport { new_transport, .. } = matcher.take_outgoing().remove(0)
        else {
            unreachable!()
        };
        matcher.handle(&ServerMessage::Transport {
            transport: new_transport,
            parameters: params,
        });
        let settled = matcher.take_settled().remove(0);
        media
            .settled(&settled, &mut matcher, &mut budget, &HashMap::new())
            .unwrap();
        // Give the reporter thread a brief window to drain its initial control messages.
        std::thread::sleep(Duration::from_millis(40));
        media.close().expect("handed-over playback feeder")
    }

    /// Feeds 10 Opus tone packets into `sink` on `feeder` and pulls 150 ms of output from `side`,
    /// returning the peak sample magnitude.
    fn pull_peak_after_feeding(
        feeder: &mut Feeder,
        side: &mut pylon_voice_audio::AudioSide,
        sink: u64,
    ) -> f32 {
        side.output_state()
            .note(&pylon_voice_audio::StreamEvent::Opened {
                device_id: "speaker".into(),
            });
        let packets = encode_opus_tone(10);
        let t0 = Instant::now();
        for (i, data) in packets.into_iter().enumerate() {
            feeder.packet(&pylon_media::ReceivedAudio {
                sink: SinkId(sink),
                seq: i as u16,
                extended_seq: 1000 + i as u64,
                timestamp: (i * 960) as u32,
                marker: false,
                audio_level: None,
                arrival: t0 + Duration::from_millis(i as u64 * 20),
                data,
            });
        }
        let mut out = vec![0.0f32; 960];
        let mut peak = 0.0f32;
        for step in 0..15 {
            let now = t0 + Duration::from_millis(300 + step * 10);
            out.fill(0.0);
            side.pull(&mut out, now + Duration::from_millis(20), now);
            for &s in &out {
                peak = peak.max(s.abs());
            }
        }
        peak
    }

    #[test]
    fn view_role_chosen_while_voice_socket_is_detached_reaches_node_on_resume() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.videos.insert(
            SinkId(5),
            Watched {
                node: LocalId(15),
                tile: TileKey {
                    client: Snowflake::parse("2").unwrap(),
                    source: VideoSource::Screen,
                },
                codec_name: "H264".into(),
                rtp_parameters: Value::Null,
                actions: Vec::new(),
                caps: LayerCapabilities {
                    max_spatial: 1,
                    max_temporal: 0,
                },
                current_config: SinkConfig {
                    paused: Some(true),
                    priority: None,
                    layers: None,
                },
                last_decrypt_drops: 0,
                last_frames_received: 0,
                needs_decrypt_recovery_kf: false,
            },
        );
        media.set_media_ready(true, &mut matcher);
        media.set_view_roles(HashMap::from([(SinkId(5), ViewRole::Hidden)]), &mut matcher);
        matcher.take_outgoing();

        matcher.detach("cut");
        media.set_view_roles(
            HashMap::from([(SinkId(5), ViewRole::Focused)]),
            &mut matcher,
        );
        matcher.resume().unwrap();
        media.ensure(&mut matcher);
        let sent = matcher.take_outgoing();
        assert!(
            sent.iter()
                .any(|request| matches!(request, Request::ConfigureSink { .. })),
            "expected ConfigureSink after resume for role chosen while detached, got {sent:?}"
        );
    }

    #[tokio::test]
    async fn undeafening_before_new_session_transport_restores_microphone_playback() {
        let (feeder, mut pull) = pylon_voice_audio::playback(
            pylon_voice_audio::PlayoutConfig::default(),
            1.0,
            HashMap::new(),
        );
        let me = Snowflake::parse("1").unwrap();

        // Session 1 opens while deafened: Feeder becomes deafened.
        let mut first = Media::new(me.clone(), None, Some(feeder));
        first.set_deafened(true);
        let feeder = open_and_close_with_feeder(first);

        // Session 2 is created with undeafened state before its transport opens.
        let mut second = Media::new(me, None, Some(feeder));
        second.set_deafened(false);
        let mut feeder = open_and_close_with_feeder(second);

        feeder.add(1, 200).unwrap();
        let peak = pull_peak_after_feeding(&mut feeder, &mut pull, 1);
        assert!(
            peak > 0.01,
            "microphone playback stayed silent after undeafening before new session transport (peak={peak})"
        );
    }

    #[tokio::test]
    async fn stream_bus_gain_release_between_sessions_restores_stream_playback() {
        let (feeder, mut pull) = pylon_voice_audio::playback(
            pylon_voice_audio::PlayoutConfig::default(),
            1.0,
            HashMap::new(),
        );
        pull.output_state()
            .note(&pylon_voice_audio::StreamEvent::Opened {
                device_id: "speaker".into(),
            });
        let me = Snowflake::parse("1").unwrap();

        // Session 1 ducks the stream bus to silence.
        let router = include_str!("../testdata/router-rtp-capabilities-dev-node.json");
        let mut first = Media::new(me.clone(), None, Some(feeder));
        first.set_router_capabilities(serde_json::from_str(router).unwrap());
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let params = node_transport(udp.local_addr().unwrap().port());
        let mut matcher = RequestMatcher::default();
        let mut budget = TransportBudget::new();
        first.start(&mut matcher, &mut budget).unwrap();
        let Request::CreateTransport { new_transport, .. } = matcher.take_outgoing().remove(0)
        else {
            unreachable!()
        };
        matcher.handle(&ServerMessage::Transport {
            transport: new_transport,
            parameters: params,
        });
        let settled = matcher.take_settled().remove(0);
        first
            .settled(&settled, &mut matcher, &mut budget, &HashMap::new())
            .unwrap();
        first.set_stream_bus(0.0, Duration::ZERO);
        std::thread::sleep(Duration::from_millis(40));
        // Advance the mixer past the 10 ms minimum ramp so the stream bus reaches 0.0.
        let mut scratch = vec![0.0f32; 960];
        let now = Instant::now();
        for step in 0..4 {
            let t = now + Duration::from_millis(step * 10);
            pull.pull(&mut scratch, t + Duration::from_millis(20), t);
        }
        let feeder = first.close().expect("handed-over playback feeder");

        // Between sessions, attenuation release restores the stream bus to 1.0 before the new
        // transport opens.
        let mut second = Media::new(me, None, Some(feeder));
        second.set_stream_bus(1.0, Duration::ZERO);
        let mut feeder = open_and_close_with_feeder(second);

        feeder.add_stream_audio(2, 200, 1.0, false).unwrap();
        let peak = pull_peak_after_feeding(&mut feeder, &mut pull, 2);
        assert!(
            peak > 0.01,
            "stream audio remained ducked after release fired between sessions (peak={peak})"
        );
    }

    #[tokio::test]
    async fn on_demand_watch_decodes_share_and_camera_without_auto_watching_and_sends_stop_watching()
     {
        let host = Host::default();
        let sources_log: Arc<Mutex<Vec<Vec<RemoteVideo>>>> = Arc::new(Mutex::new(Vec::new()));
        let sources_sink: SourcesSink = {
            let log = Arc::clone(&sources_log);
            Arc::new(move |list| log.lock().unwrap().push(list))
        };
        let me = Snowflake::parse("1").unwrap();
        let names = [("7", "Ana"), ("8", "Ben")]
            .map(|(id, name)| (Snowflake::parse(id).unwrap(), name.to_string()))
            .into();
        let feeds = Feeds::default();
        let said = host.said.clone();
        // Video receiving is enabled with NO auto-watched kinds.
        let mut media = Media::new(me, None, None)
            .with_watch(WatchVideo {
                receive: true,
                kinds: Vec::new(),
                decode_adapter: Some("no such adapter".into()),
                ..WatchVideo::default()
            })
            .with_decoding(Some(pylon_media::video::decode::probe_software()))
            .with_sources_sink(Some(sources_sink))
            .with_hooks(
                Some(host.builder()),
                Some(Arc::new(move |event| said.lock().unwrap().push(event))),
                names,
                false,
            );
        media.feeds = Some(feeds.clone());
        let router = include_str!("../testdata/router-rtp-capabilities-dev-node.json");
        media.set_router_capabilities(serde_json::from_str(router).unwrap());
        let mut matcher = RequestMatcher::default();
        let mut budget = TransportBudget::new();
        media.start(&mut matcher, &mut budget).unwrap();
        let mut rig = Rig {
            host: host.clone(),
            media,
            matcher,
            budget,
            inputs: unbounded_channel().1,
            feeds,
            next_ssrc: 1000,
            node: std::net::UdpSocket::bind("127.0.0.1:0").unwrap(),
        };
        rig.answer();
        rig.inputs = rig
            .media
            .take_events()
            .expect("receiving session must open for on-demand video");
        rig.media.set_media_ready(true, &mut rig.matcher);

        let [_mic, cam, share] = channel();
        let share_tile = TileKey {
            client: share.owner.clone(),
            source: VideoSource::Screen,
        };
        let cam_tile = TileKey {
            client: cam.owner.clone(),
            source: VideoSource::Camera,
        };

        // Pre-watch camera BEFORE its source appears: intent must be retained.
        rig.media
            .watch_tile(cam_tile.clone(), true, &mut rig.matcher);

        // Announce share only: must NOT be watched unasked (no op 9, no sink).
        rig.media
            .sources_added(std::slice::from_ref(&share), &mut rig.matcher);
        assert!(
            rig.media.take_watch_requests().is_empty(),
            "share must not be watched unasked when kinds is empty"
        );
        rig.answer();
        assert_eq!(rig.sink(&share), None);
        assert!(
            sources_log
                .lock()
                .unwrap()
                .last()
                .is_some_and(|list| list.iter().any(|rv| {
                    rv.tile == share_tile && rv.watch == WatchState::No && rv.sink.is_none()
                })),
            "unwatched share must still appear in Sources with WatchState::No"
        );

        // Explicitly watch the share: sends op 9, decodes a picture, updates Sources to Yes.
        rig.media
            .watch_tile(share_tile.clone(), true, &mut rig.matcher);
        let reqs = rig.media.take_watch_requests();
        assert_eq!(
            reqs,
            vec![WatchRequest::Watch(share.stream_key.clone().unwrap())]
        );
        rig.media
            .watch_granted(share.stream_key.as_ref().unwrap(), &mut rig.matcher);
        rig.answer();
        let share_sink = rig
            .sink(&share)
            .expect("explicitly watched share gets a sink");
        rig.feed(share_sink, 5);
        assert!(
            rig.reached(1, 0),
            "explicitly watched share must decode and present pictures"
        );
        assert!(
            sources_log
                .lock()
                .unwrap()
                .last()
                .is_some_and(|list| list.iter().any(|rv| {
                    rv.tile == share_tile
                        && rv.watch == WatchState::Yes
                        && rv.sink == Some(share_sink)
                })),
            "watched share must report WatchState::Yes and its SinkId"
        );

        // Unwatch the share: removes sink and emits op 10 (StopWatching).
        rig.media
            .watch_tile(share_tile.clone(), false, &mut rig.matcher);
        let stop_reqs = rig.media.take_watch_requests();
        assert_eq!(
            stop_reqs,
            vec![WatchRequest::StopWatching(
                share.stream_key.clone().unwrap()
            )]
        );
        assert_eq!(rig.sink(&share), None);

        // Now announce the pre-watched camera: retained watch intent creates its sink immediately.
        rig.media
            .sources_added(std::slice::from_ref(&cam), &mut rig.matcher);
        rig.answer();
        let cam_sink = rig
            .sink(&cam)
            .expect("camera with retained watch intent gets a sink as soon as it appears");
        let before = rig.host.pictures(1);
        rig.feed(cam_sink, 5);
        assert!(
            rig.reached(1, before),
            "on-demand camera must decode and present pictures"
        );
        // Unwatch camera removes its sink cleanly.
        rig.media.watch_tile(cam_tile, false, &mut rig.matcher);
        assert_eq!(rig.sink(&cam), None);
        rig.close();
    }

    #[tokio::test]
    async fn tile_view_role_set_before_sink_creation_applies_immediately_and_survives_replacement()
    {
        let host = Host::default();
        let mut rig = Rig::new(&host);
        let [_, cam, share] = channel();
        let cam_tile = TileKey {
            client: cam.owner.clone(),
            source: VideoSource::Camera,
        };
        let share_tile = TileKey {
            client: share.owner.clone(),
            source: VideoSource::Screen,
        };
        rig.media.set_media_ready(true, &mut rig.matcher);
        // Assign tile view roles BEFORE either sink exists.
        rig.media.set_tile_view_roles(
            HashMap::from([
                (cam_tile.clone(), ViewRole::Focused),
                (share_tile.clone(), ViewRole::Thumbnail),
            ]),
            &mut rig.matcher,
        );
        rig.answer();

        rig.join(&[cam.clone(), share.clone()]);
        let cam_sink = rig.sink(&cam).unwrap();
        let share_sink = rig.sink(&share).unwrap();
        assert_eq!(rig.media.desired_view_role(cam_sink), ViewRole::Focused);
        assert_eq!(rig.media.desired_view_role(share_sink), ViewRole::Thumbnail);
        assert_eq!(
            rig.media.videos[&cam_sink].current_config.paused,
            Some(false)
        );
        assert_eq!(
            rig.media.videos[&share_sink].current_config.paused,
            Some(false)
        );

        // Replace the camera source (codec swap): the new sink immediately picks up Focused.
        let mut cam_replaced = cam.clone();
        cam_replaced.node = serde_json::from_value(json!("a:99")).unwrap();
        rig.media
            .source_replaced(&cam.node, &cam_replaced, &mut rig.matcher);
        rig.answer();
        let cam_sink_v2 = rig.sink(&cam_replaced).unwrap();
        assert_ne!(cam_sink_v2, cam_sink);
        assert_eq!(rig.media.desired_view_role(cam_sink_v2), ViewRole::Focused);
        assert_eq!(
            rig.media.videos[&cam_sink_v2].current_config.paused,
            Some(false)
        );
        rig.close();
    }

    #[tokio::test]
    async fn watch_refusal_surfaces_reason_and_explicit_retry_asks_again_without_spurious_unwatch()
    {
        let mut media =
            Media::new(Snowflake::parse("100").unwrap(), None, None).with_watch(WatchVideo {
                receive: true,
                ..WatchVideo::default()
            });
        let mut matcher = RequestMatcher::default();
        let [_, _, share] = channel();
        let share_key = share.stream_key.clone().unwrap();
        let tile = TileKey {
            client: share.owner.clone(),
            source: VideoSource::Screen,
        };
        media.sources_added(std::slice::from_ref(&share), &mut matcher);

        // Request watch -> Asked.
        media.watch_tile(tile.clone(), true, &mut matcher);
        assert_eq!(
            media.take_watch_requests(),
            vec![WatchRequest::Watch(share_key.clone())]
        );
        let before = media.remote_videos();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].watch, WatchState::Asked);

        // Backend refuses op 9 -> WatchState::Refused(reason).
        media.watch_refused(&share_key, "stream_full", "viewer limit reached");
        let refused = media.remote_videos();
        assert_eq!(
            refused[0].watch,
            WatchState::Refused("viewer limit reached".into())
        );

        // Retrying an explicit watch clears Refused and sends op 9 again.
        media.watch_tile(tile.clone(), true, &mut matcher);
        assert_eq!(
            media.take_watch_requests(),
            vec![WatchRequest::Watch(share_key.clone())]
        );
        assert_eq!(media.remote_videos()[0].watch, WatchState::Asked);

        // Refused again, then unwatching must not emit op 10 for a never-granted watch.
        media.watch_refused(&share_key, "stream_full", "viewer limit reached");
        media.watch_tile(tile, false, &mut matcher);
        assert_eq!(media.take_watch_requests(), vec![]);
        assert_eq!(media.remote_videos()[0].watch, WatchState::No);
    }

    #[test]
    fn a_report_for_the_debug_views_is_not_even_made_while_nobody_looks() {
        let made = std::cell::Cell::new(0);
        let news = || {
            made.set(made.get() + 1);
            DebugNews::Server("ws://voice".into())
        };
        let told = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&told);
        let sink: SessionEventSink = Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        let tell = |media: &Media| {
            media.tell_debug(news);
            (made.get(), told.load(Ordering::Relaxed))
        };
        assert_eq!(tell(&media), (0, 0));
        media.set_debug(Some(sink));
        assert_eq!(tell(&media), (1, 1));
        // The next session's goes on as this one's did.
        let next = Media::new(Snowflake::parse("1").unwrap(), None, None).with_debug(media.debug());
        assert_eq!(tell(&next), (2, 2));
        media.set_debug(None);
        assert_eq!(tell(&media), (2, 2));
    }
}
