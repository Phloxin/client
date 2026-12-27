// What the core says. Each slice of state comes whole and replaces the one before it.

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{
    ChannelId, ClientId, Listing, NativeSettings, ShareSource, ShareState, SinkId, SoundApp,
    StreamKey,
};

#[derive(Debug, Clone)]
pub enum ClientEvent {
    Account(AccountState),
    Directory(Arc<Directory>),
    Call(CallState),
    Video(Vec<RemoteVideo>),
    /// The others who are speaking, as the node says.
    Speaking(Vec<ClientId>),
    /// Our own ring.
    LocalSound(bool),
    /// The "talking" decision, also while muted.
    LocalTalking(bool),
    /// Once a second. `None`: not known since the last drop.
    Quality(Option<CallQuality>),
    Encryption(Encryption),
    Rings(Rings),
    Devices(DeviceState),
    Settings(Arc<NativeSettings>),
    Share(ShareState),
    Camera(ShareState),
    ShareSources(Listing<ShareSource>),
    SoundApps(Listing<SoundApp>),

    // Not state.
    /// 25 a second, only while asked for.
    MicLevel(MicLevel),
    /// Once a second.
    TileStats(Vec<TileStats>),
    /// Once a second, only while asked for.
    DebugStats(Arc<DebugStats>),
    ChannelChanged {
        from: Option<ChannelId>,
        to: Option<ChannelId>,
        by: ChangedBy,
    },
    /// A client's voice channel membership changed, with the server's transition reason when known.
    VoiceTransition {
        client: ClientId,
        from: Option<ChannelId>,
        to: Option<ChannelId>,
        reason: Option<VoiceChangeReason>,
    },
    /// Result of fetching a client's avatar image (`None` when the fetch failed or was empty).
    Avatar {
        client: ClientId,
        source: String,
        bytes: Option<Arc<[u8]>>,
    },
    Notice(Notice),
    VideoOutputLost(String),
    Heartbeat,
    /// `Shutdown` is done: the leave went out or its limit passed.
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountState {
    SignedOut(Option<SignInError>),
    SigningIn,
    Online {
        me: ClientId,
        server: String,
        link: EventLink,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventLink {
    Connected,
    Reconnecting { attempt: u32 },
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInError {
    /// Not a host name, or no answer.
    BadServer(String),
    WrongPassword,
    Banned(String),
    RateLimited,
    UpdateRequired(String),
    SessionExpired,
    Kicked(String),
    ReplacedElsewhere,
    Other(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Directory {
    pub server_name: String,
    /// In the server's order.
    pub channels: Vec<ChannelInfo>,
    pub clients: BTreeMap<ClientId, ClientInfo>,
    /// Everybody in any call.
    pub voice: BTreeMap<ClientId, VoiceInfo>,
    /// In every channel we see.
    pub streams: Vec<StreamInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInfo {
    pub id: ChannelId,
    pub name: String,
    pub kind: ChannelKind,
    pub participants: Vec<ClientId>,
    /// A server-relative `/files/` path.
    pub icon: Option<String>,
}

/// Threads are left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Voice,
    Direct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub name: String,
    pub presence: Presence,
    pub avatar: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Online,
    Away,
    DoNotDisturb,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceInfo {
    pub channel: ChannelId,
    pub muted: bool,
    pub deafened: bool,
    pub gagged: bool,
    pub server_deafened: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub key: StreamKey,
    pub owner: ClientId,
    pub channel: ChannelId,
    pub viewers: Vec<ClientId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallState {
    pub phase: CallPhase,
    /// Our toggle, also outside a call.
    pub muted: bool,
    /// Our toggle, also outside a call.
    pub deafened: bool,
    pub gagged: bool,
    pub server_deafened: bool,
    /// The last call's end, until the next join.
    pub ended: Option<(ChannelId, CallEnd)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CallPhase {
    #[default]
    None,
    Joining {
        channel: ChannelId,
    },
    Connected {
        channel: ChannelId,
    },
    /// The old channel is over for us, the new one has not confirmed yet.
    Switching {
        from: ChannelId,
        to: ChannelId,
    },
    Reconnecting {
        channel: ChannelId,
    },
    Leaving {
        channel: ChannelId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEnd {
    Left,
    TakenOut,
    Kicked,
    Banned,
    Replaced,
    ChannelGone,
    GaveUp,
    JoinRefused { code: String, message: String },
    NoVoiceServer,
    UpdateRequired(String),
    Encryption(String),
    SignedOut,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedBy {
    Us,
    Moderator,
    Recovery,
}

/// Why a client's voice channel membership changed, as reported by `VoiceStateUpdate.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceChangeReason {
    SelfAction,
    Moved,
    KickedChannel,
    KickedServer,
    Banned,
    ConnectionLost,
    ChannelDeleted,
}

/// One picture in the call. It keeps its key through codec changes and reconnects.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TileKey {
    pub client: ClientId,
    pub source: VideoSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VideoSource {
    Screen,
    Camera,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteVideo {
    pub tile: TileKey,
    pub stream: Option<StreamKey>,
    pub paused: bool,
    pub watch: WatchState,
    /// Never given to another picture while the process lives.
    pub sink: Option<SinkId>,
    pub codec: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchState {
    No,
    Asked,
    Yes,
    Refused(String),
    Failed(String),
}

/// How a watched video sink is presented by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ViewRole {
    /// Full-resolution spotlight/focused tile: highest priority and top spatial/temporal layer.
    Focused,
    /// Multi-tile grid view: normal priority and middle spatial tier (or full layer when only 1-2 layers exist).
    Grid,
    /// Small carousel/strip thumbnail: lowest spatial and temporal layer.
    Thumbnail,
    /// Off-screen or gated until E2EE media is ready: paused on the SFU so it uses zero downlink.
    Hidden,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CallQuality {
    pub rtt_ms: Option<f32>,
    pub loss_in: Option<f32>,
    pub loss_out: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Encryption {
    pub failed: bool,
    pub call_code: Option<String>,
    pub can_decrypt: Vec<ClientId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rings {
    pub incoming: Vec<IncomingRing>,
    pub outgoing: Option<(ChannelId, Vec<ClientId>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingRing {
    pub channel: ChannelId,
    pub caller: ClientId,
    pub deadline_unix_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceState {
    pub inputs: Vec<DeviceEntry>,
    pub outputs: Vec<DeviceEntry>,
    pub cameras: Vec<DeviceEntry>,
    pub input_trouble: Option<DeviceTrouble>,
    pub output_trouble: Option<DeviceTrouble>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceTrouble {
    UsingDefault {
        chosen: String,
    },
    /// There is no device. Spelled so that a glob import does not hide `Option::None`.
    None_,
    InUse,
    Denied,
    Failed(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MicLevel {
    pub level: f32,
    pub gate_open: bool,
    pub threshold: f32,
}

/// Things to say once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    JoinFailed {
        channel: ChannelId,
        text: String,
    },
    CallFailed {
        client: ClientId,
        text: String,
    },
    RingFailed {
        client: ClientId,
        text: String,
    },
    NotAvailable(ClientId),
    RingLimited(String),
    DeclineFailed(String),
    MissedCall {
        channel: ChannelId,
        caller: ClientId,
    },
    ShareEnded {
        source: VideoSource,
        reason: Option<String>,
    },
    ShareSoundLost(String),
    /// Another thing to share, or another camera, could not be had: what was sent before goes on.
    ShareUnchanged {
        source: VideoSource,
        reason: String,
    },
    HiFiFailed(String),
    SettingsReset {
        kept_as: String,
    },
    SettingsNotSaved(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TileStats {
    pub tile: TileKey,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: f32,
    pub hardware: Option<bool>,
    pub codec: String,
}

/// What the call is doing on the wire, for whoever wants to know why a stream looks as it does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DebugStats {
    /// The voice server.
    pub server: String,
    /// The way there and back. `None`: not measured yet.
    pub rtt_ms: Option<f32>,
    /// One entry for each stream we send or get.
    pub streams: Vec<StreamStats>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamStats {
    pub of: StreamOf,
    pub codec: String,
    /// What encodes or decodes it. `None`: not known.
    pub coder: Option<String>,
    /// Whether that is the graphics card. `None`: not known.
    pub hardware: Option<bool>,
    /// Those of the figures that have a source.
    pub figures: BTreeMap<Figure, f64>,
}

/// Which stream.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StreamOf {
    OurMic,
    OurShare,
    OurShareSound,
    OurCamera,
    Voice(ClientId),
    Video(TileKey),
    ShareSound(ClientId),
}

/// One thing that is counted or measured of a stream. Times are in milliseconds, `Kbps` and
/// `AvailableKbps` in thousands of bits a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Figure {
    Kbps,
    AvailableKbps,
    Fps,
    Width,
    Height,
    EncodeMs,
    DecodeMs,
    Rtt,
    /// The share of the packets that were lost.
    LossShare,
    Lost,
    Nacks,
    Plis,
    KeyFrames,
    Decoded,
    Presented,
    DroppedIncomplete,
    DroppedBehind,
    DroppedDecode,
    DroppedLate,
    DroppedNoSurface,
    SyncOffsetMs,
    SyncHoldMs,
    JitterMs,
    BufferMs,
    ConcealedMs,
    FramesSkipped,
    GapP95Ms,
}
