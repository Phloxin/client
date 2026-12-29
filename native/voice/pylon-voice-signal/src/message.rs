// The messages of the voice socket, both ways. Server source of truth: pylon-voice's
// signal/proto/v1.rs (`InMessages`, `OutMessages`) and the pylon-sfu types they carry.
//
// Messages are serde externally tagged enums: `{ "CreateSink": { ... } }`, or a bare string for a
// variant without fields (`{ "Group": "Rejoin" }`). RTP capabilities, RTP parameters and a
// transport's ICE and DTLS values are mediasoup's own JSON and stay `serde_json::Value` here: this
// crate only carries them.

use std::{fmt, num::NonZeroU8};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{LocalId, NodeId, Snowflake, StreamKey};

// ─── Requests (client to server) ─────────────────────────────────

/// One client frame. `node`, `transport`, `new_*` and `callback` are our own LocalIds; `source`
/// is another client's NodeId. Which answer each gets is in `matcher`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Request {
    /// The first frame of a socket, exactly once, for a new session. The node answers with
    /// `Session` and then pushes `RoutingParams` (seq 1). A refused ticket closes the socket with
    /// 4003 TicketRejected.
    Identify { ticket: String },

    /// The first frame instead of `Identify`, to take over a session whose socket dropped.
    /// `last_seq` is the highest seq received on the session, 0 if none. Answered with `Resumed`,
    /// then the event stream continues from `last_seq + 1`.
    Resume {
        session: Snowflake,
        resume_token: String,
        last_seq: u64,
    },

    /// Answered with `Done { callback }` once every request before it has been handled.
    Sync { callback: LocalId },

    /// Once per socket. No answer on success: the first `Channel` snapshot follows and means the
    /// session is ready. A node pinning an E2EE frame format not in `e2ee_formats` refuses with
    /// an Error on the session, UpdateRequired.
    SetCapabilities {
        capabilities: Value,
        e2ee_formats: Vec<u8>,
    },

    /// Answered with `Transport`. At most 4 per session.
    CreateTransport {
        new_transport: LocalId,
        direction: Direction,
    },

    /// Answered with `TransportConnected`.
    ConnectTransport {
        transport: LocalId,
        transport_parameters: RemoteTransportParameters,
    },

    /// Answered with `IceRestarted`.
    RestartIce { transport: LocalId },

    /// Answered with `Closed` for what was on it (only if anything was), then `TransportClosed`.
    CloseTransport { transport: LocalId },

    /// Answered with `Source`. `replaces` swaps out one of our own sources of the same kind;
    /// `stream_key` is required for Stream and StreamAudio and must be null otherwise (a
    /// replacement may leave it null and inherit its predecessor's).
    CreateSource {
        new_node: LocalId,
        transport: LocalId,
        kind: SourceType,
        rtp_parameters: Value,
        replaces: Option<LocalId>,
        stream_key: Option<StreamKey>,
    },

    /// Answered with `Sink`, which doesn't name the source again.
    CreateSink {
        new_node: LocalId,
        transport: LocalId,
        source: NodeId,
        #[serde(flatten)]
        config: SinkConfig,
    },

    /// No success answer.
    ConfigureSink {
        node: LocalId,
        #[serde(flatten)]
        config: SinkConfig,
    },

    /// The owner's pause of a Webcam, Stream or StreamAudio source; a Microphone is refused
    /// (NotSupported), its mute is voice state. No success answer.
    SetSourcePaused { node: LocalId, paused: bool },

    /// One of our sources or sinks. Answered with `Closed { nodes: [node] }` only while the node
    /// is alive, so nothing waits for it (see `RequestMatcher::notify`).
    Close { node: LocalId },

    /// A request for the channel's MLS delivery service. No success answer.
    Group(GroupRequest),

    /// Asks a sink's source for a keyframe. No success answer.
    RequestKeyFrame { node: LocalId },

    /// What we are speaking with, sent on change. No answer.
    SetSpeaking { flags: SpeakingFlags },
}

impl Request {
    /// The variant's name, as it goes on the wire.
    pub fn name(&self) -> &'static str {
        match self {
            Request::Identify { .. } => "Identify",
            Request::Resume { .. } => "Resume",
            Request::Sync { .. } => "Sync",
            Request::SetCapabilities { .. } => "SetCapabilities",
            Request::CreateTransport { .. } => "CreateTransport",
            Request::ConnectTransport { .. } => "ConnectTransport",
            Request::RestartIce { .. } => "RestartIce",
            Request::CloseTransport { .. } => "CloseTransport",
            Request::CreateSource { .. } => "CreateSource",
            Request::CreateSink { .. } => "CreateSink",
            Request::ConfigureSink { .. } => "ConfigureSink",
            Request::SetSourcePaused { .. } => "SetSourcePaused",
            Request::Close { .. } => "Close",
            Request::Group(_) => "Group",
            Request::RequestKeyFrame { .. } => "RequestKeyFrame",
            Request::SetSpeaking { .. } => "SetSpeaking",
        }
    }

    /// The frame as it goes on the wire.
    pub fn to_json(&self) -> String {
        // Every field is a plain struct, a string, a number or a JSON value: this can't fail.
        serde_json::to_string(self).expect("a voice request serializes")
    }
}

/// A create without its new id, which `RequestMatcher::create` takes from its counter (and takes
/// again for a create lost with its socket).
#[derive(Debug, Clone, PartialEq)]
pub enum Create {
    Transport {
        direction: Direction,
    },
    Source {
        transport: LocalId,
        kind: SourceType,
        rtp_parameters: Value,
        replaces: Option<LocalId>,
        stream_key: Option<StreamKey>,
    },
    Sink {
        transport: LocalId,
        source: NodeId,
        config: SinkConfig,
    },
}

impl Create {
    /// The request around the new id `id`.
    pub fn into_request(self, id: LocalId) -> Request {
        match self {
            Create::Transport { direction } => Request::CreateTransport {
                new_transport: id,
                direction,
            },
            Create::Source {
                transport,
                kind,
                rtp_parameters,
                replaces,
                stream_key,
            } => Request::CreateSource {
                new_node: id,
                transport,
                kind,
                rtp_parameters,
                replaces,
                stream_key,
            },
            Create::Sink {
                transport,
                source,
                config,
            } => Request::CreateSink {
                new_node: id,
                transport,
                source,
                config,
            },
        }
    }
}

/// What a transport is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    /// Carries our sources.
    Send,
    /// Carries our sinks.
    Receive,
}

/// The kind of a source, bare, as CreateSource names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SourceType {
    Microphone,
    Webcam,
    Stream,
    StreamAudio,
}

impl SourceType {
    /// Microphone and StreamAudio are audio; Webcam and Stream are video.
    pub fn is_audio(self) -> bool {
        matches!(self, SourceType::Microphone | SourceType::StreamAudio)
    }
}

/// ConnectTransport's parameters: mediasoup's `WebRtcTransportRemoteParameters`, whose one field
/// is camelCase.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemoteTransportParameters {
    #[serde(rename = "dtlsParameters")]
    pub dtls_parameters: Value,
}

/// A sink's preferences, flattened into CreateSink and ConfigureSink. A field left `None` is left
/// out of the frame, which leaves the server's value alone. The types hold the server's limits:
/// layers are u8, and a priority of 0 is refused there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SinkConfig {
    /// The preferred simulcast / SVC layers (video only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<SinkLayers>,
    /// The sink's share of a short downlink.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<NonZeroU8>,
    /// Our own pause. A sink flows only when this and our voice state allow it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
}

/// Simulcast / SVC layers. A `temporal` of `None` goes out as null: unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkLayers {
    pub spatial: u8,
    pub temporal: Option<u8>,
}

/// The flags we speak with (a u32 bit set). The node refuses a bit it doesn't know.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpeakingFlags(pub u32);

impl SpeakingFlags {
    pub const MICROPHONE: SpeakingFlags = SpeakingFlags(1);

    /// Every bit the node knows (pylon-sfu's `SpeakingFlags`); it refuses any other.
    pub const KNOWN: SpeakingFlags = SpeakingFlags(Self::MICROPHONE.0);

    /// Whether every bit set is one the node knows.
    pub fn is_known(self) -> bool {
        self.0 & !Self::KNOWN.0 == 0
    }
}

/// A request for the channel's MLS delivery service. Bytes are base64 strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupRequest {
    KeyPackage {
        key_package: String,
    },
    GroupCreated {
        group_info: String,
    },
    Commit {
        epoch: u64,
        commit: String,
        welcome: Option<String>,
    },
    Ready {
        epoch: u64,
    },
}

// ─── Server messages ─────────────────────────────────────────────

/// One server message, the `ev` of a frame (see `frame`). A message whose name this crate
/// doesn't know is `Unknown`: it is the caller's to log, never mistaken for an answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub enum ServerMessage {
    /// The handshake frame after `Identify`: the new session's id and resume token. No seq.
    Session {
        id: Snowflake,
        resume_token: String,
    },

    /// The handshake frame after a `Resume`: the rotated resume token. No seq.
    Resumed {
        resume_token: String,
    },

    /// Every request sent before the Sync `callback` has been handled.
    Done {
        callback: LocalId,
    },

    /// Pushed once the session starts, seq 1. Mediasoup's `RtpCapabilitiesFinalized`.
    RoutingParams {
        router_capabilities: Value,
    },

    /// The channel snapshot. The first one also means the session is ready; later ones follow a
    /// channel move or a resync.
    Channel(ChannelSnapshot),

    /// An E2EE group event for this session.
    Group(GroupEvent),

    /// Everyone speaking now, this client included.
    Speakers {
        speakers: Vec<Snowflake>,
    },

    ClientsJoined {
        clients: Vec<Snowflake>,
    },

    ClientsLeft {
        clients: Vec<Snowflake>,
    },

    SourcesAdded {
        sources: Vec<ChannelSource>,
    },

    SourcesRemoved {
        nodes: Vec<NodeId>,
    },

    /// A member swapped one source for another of the same kind.
    SourceReplaced {
        old: NodeId,
        new: ChannelSource,
    },

    /// Another member's source changed: today, its owner's pause.
    SourceUpdated {
        source: ChannelSource,
    },

    Codecs {
        codecs: ChannelCodecs,
    },

    /// Answers CreateSource.
    Source {
        node: LocalId,
        kind: SourceKind,
    },

    /// Answers CreateSink.
    Sink {
        node: LocalId,
        rtp_parameters: Value,
    },

    /// The layers one of our video sinks forwards now (`None`: nothing).
    SinkLayers {
        node: LocalId,
        layers: Option<SinkLayers>,
    },

    /// Our own sources and sinks that closed, for any reason.
    Closed {
        nodes: Vec<LocalId>,
    },

    /// Answers CreateTransport. `parameters` is the node's `TransportConnectionParameters`, the
    /// one snake_case object in the protocol (see `TransportParameters`).
    Transport {
        transport: LocalId,
        parameters: Value,
    },

    TransportConnected {
        transport: LocalId,
    },

    IceRestarted {
        transport: LocalId,
        ice_parameters: Value,
    },

    TransportClosed {
        transport: LocalId,
    },

    /// A request failed. Not fatal: the socket stays open.
    Error(RequestError),

    /// A message this crate doesn't know: its name, and its body (`None` for a bare string).
    #[serde(skip_deserializing)]
    Unknown {
        name: String,
        data: Option<Value>,
    },
}

impl ServerMessage {
    /// The name of every variant `Deserialize` reads (all but `Unknown`).
    pub const NAMES: &'static [&'static str] = &[
        "Session",
        "Resumed",
        "Done",
        "RoutingParams",
        "Channel",
        "Group",
        "Speakers",
        "ClientsJoined",
        "ClientsLeft",
        "SourcesAdded",
        "SourcesRemoved",
        "SourceReplaced",
        "SourceUpdated",
        "Codecs",
        "Source",
        "Sink",
        "SinkLayers",
        "Closed",
        "Transport",
        "TransportConnected",
        "IceRestarted",
        "TransportClosed",
        "Error",
    ];

    /// The variant's name, as it came on the wire.
    pub fn name(&self) -> &str {
        match self {
            ServerMessage::Session { .. } => "Session",
            ServerMessage::Resumed { .. } => "Resumed",
            ServerMessage::Done { .. } => "Done",
            ServerMessage::RoutingParams { .. } => "RoutingParams",
            ServerMessage::Channel(_) => "Channel",
            ServerMessage::Group(_) => "Group",
            ServerMessage::Speakers { .. } => "Speakers",
            ServerMessage::ClientsJoined { .. } => "ClientsJoined",
            ServerMessage::ClientsLeft { .. } => "ClientsLeft",
            ServerMessage::SourcesAdded { .. } => "SourcesAdded",
            ServerMessage::SourcesRemoved { .. } => "SourcesRemoved",
            ServerMessage::SourceReplaced { .. } => "SourceReplaced",
            ServerMessage::SourceUpdated { .. } => "SourceUpdated",
            ServerMessage::Codecs { .. } => "Codecs",
            ServerMessage::Source { .. } => "Source",
            ServerMessage::Sink { .. } => "Sink",
            ServerMessage::SinkLayers { .. } => "SinkLayers",
            ServerMessage::Closed { .. } => "Closed",
            ServerMessage::Transport { .. } => "Transport",
            ServerMessage::TransportConnected { .. } => "TransportConnected",
            ServerMessage::IceRestarted { .. } => "IceRestarted",
            ServerMessage::TransportClosed { .. } => "TransportClosed",
            ServerMessage::Error(_) => "Error",
            ServerMessage::Unknown { name, .. } => name,
        }
    }
}

/// The `Channel` snapshot. Clients and sources never include this client. The lists and
/// `group` may be absent from a frame and read as empty / `None`, as the JS client does; the
/// node always sends them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChannelSnapshot {
    pub channel_id: Snowflake,
    #[serde(default)]
    pub codecs: Option<ChannelCodecs>,
    #[serde(default)]
    pub clients: Vec<Snowflake>,
    #[serde(default)]
    pub sources: Vec<ChannelSource>,
    #[serde(default)]
    pub speakers: Vec<Snowflake>,
    #[serde(default)]
    pub group: Option<GroupParams>,
}

/// The video codecs every member can decode, best first, and the best of them. The node refuses
/// video in any other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCodecs {
    pub allowed: Vec<VideoCodec>,
    pub preferred: VideoCodec,
}

/// The node's video codec ladder, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodec {
    Av1,
    Vp9,
    /// H264 whose profile is High. It shares H264's mime type.
    H264High,
    /// Any other H264.
    H264,
    Vp8,
}

/// Another client's source as the channel lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ChannelSource {
    /// To be echoed in CreateSink.
    pub node: NodeId,
    pub owner: Snowflake,
    pub kind: SourceKind,
    /// Its owner's pause (SetSourcePaused).
    #[serde(default)]
    pub paused: bool,
}

/// A source's kind with what is fixed for its life: the video codec of a Webcam or Stream, the
/// stream of a Stream or StreamAudio. Adjacently tagged: `{ "type": ..., "attr": { ... } }`,
/// `attr` absent for a Microphone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "attr")]
pub enum SourceKind {
    Microphone,
    Webcam {
        codec: VideoCodec,
    },
    Stream {
        codec: VideoCodec,
        stream_key: StreamKey,
    },
    StreamAudio {
        stream_key: StreamKey,
    },
}

impl SourceKind {
    pub fn source_type(&self) -> SourceType {
        match self {
            SourceKind::Microphone => SourceType::Microphone,
            SourceKind::Webcam { .. } => SourceType::Webcam,
            SourceKind::Stream { .. } => SourceType::Stream,
            SourceKind::StreamAudio { .. } => SourceType::StreamAudio,
        }
    }

    /// The video codec of a Webcam or Stream.
    pub fn codec(&self) -> Option<VideoCodec> {
        match self {
            SourceKind::Webcam { codec } | SourceKind::Stream { codec, .. } => Some(*codec),
            SourceKind::Microphone | SourceKind::StreamAudio { .. } => None,
        }
    }

    /// The stream of a Stream or StreamAudio.
    pub fn stream_key(&self) -> Option<&StreamKey> {
        match self {
            SourceKind::Stream { stream_key, .. } | SourceKind::StreamAudio { stream_key } => {
                Some(stream_key)
            }
            SourceKind::Microphone | SourceKind::Webcam { .. } => None,
        }
    }
}

/// The node's E2EE settings, in every snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupParams {
    pub ciphersuite: u16,
    /// The key the node signs group changes with, TLS-encoded, base64.
    pub external_sender: String,
    /// The frame format every call on this node uses.
    pub format: u8,
}

/// An E2EE group event for this session. Bytes are base64 strings. `Proposals`,
/// `CommitRequested` and `Commit` carry the epoch they change; `Welcome` and `Execute` the epoch
/// they create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupEvent {
    CreateGroup {
        group_id: String,
    },
    Proposals {
        epoch: u64,
        proposals: Vec<String>,
        committer: Snowflake,
    },
    CommitRequested {
        epoch: u64,
    },
    Commit {
        epoch: u64,
        commit: String,
    },
    Welcome {
        epoch: u64,
        welcome: String,
        ratchet_tree: String,
    },
    Execute {
        epoch: u64,
    },
    /// Send a new key package: the group was lost or rebuilt, or the session missed events.
    Rejoin,
}

/// A transport's parameters from its `Transport` answer. The keys are snake_case; the values
/// inside are mediasoup's camelCase JSON.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TransportParameters {
    pub id: String,
    pub ice_parameters: Value,
    pub ice_candidates: Vec<Value>,
    pub dtls_parameters: Value,
}

impl TransportParameters {
    /// Reads a `Transport` answer's `parameters`.
    pub fn from_value(parameters: &Value) -> Result<Self, serde_json::Error> {
        Self::deserialize(parameters)
    }
}

// ─── Errors ──────────────────────────────────────────────────────

/// What a failed request was about: `"Session"`, or one of our LocalIds as
/// `{ "Transport": n }`, `{ "Source": n }`, `{ "Sink": n }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorObject {
    Session,
    Transport(LocalId),
    Source(LocalId),
    Sink(LocalId),
}

impl fmt::Display for ErrorObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ErrorObject::Session => f.write_str("Session"),
            ErrorObject::Transport(id) => write!(f, "Transport({id})"),
            ErrorObject::Source(id) => write!(f, "Source({id})"),
            ErrorObject::Sink(id) => write!(f, "Sink({id})"),
        }
    }
}

/// The server's `ErrorCode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    InvalidState,
    NotFound,
    InvalidArgument,
    NotSupported,
    /// A stream source or sink without the lease for it.
    Denied,
    Internal,
    /// SetCapabilities: this build can't speak the node's E2EE frame format.
    UpdateRequired,
    /// Too many key packages in a row (a Group KeyPackage).
    RateLimited,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// The body of an `Error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestError {
    pub object: ErrorObject,
    pub code: ErrorCode,
    pub message: String,
}
