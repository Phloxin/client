// The backend's event socket (/ws), as far as voice needs it: identify, heartbeat, the Ready
// fields that say who is in voice where, joining and leaving a voice channel (op 5), and the
// voice ticket (op 7, asked for again with op 14), and watching another member's stream: the watch
// grant (op 9, answered by op 13) and its giving back (op 10), and a stream of our own: its lease
// (op 8, answered by op 12) and its end (op 11). Server: src/events/socket.rs and
// src/events/socket/{ops,identify,voice,stream,message}.rs.
//
// Every frame is `{ "op": n, "data": ..., "nonce"?: "..." }`. A dispatch (op 3) adds `seq` and
// `event`. A refused request is op 0, `{ op, code, message }`, echoing the request's nonce.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::ids::{Snowflake, StreamKey};

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// The event socket's protocol version (`/ws?v=`). The server closes any other, or a missing
/// one, with 4000.
pub const EVENTS_PROTOCOL_VERSION: u32 = 1;

/// The voice socket's protocol version (`/voice?v=`). The node closes any other, or a missing
/// one, with 4000.
pub const VOICE_PROTOCOL_VERSION: u32 = 1;

/// The REST version, sent as `Pylon-Api-Version` on every API request.
pub const API_VERSION: u32 = 1;

/// The REST version header.
pub const API_VERSION_HEADER: &str = "pylon-api-version";

/// The longest client version label the server takes in Identify.
pub const MAX_CLIENT_VERSION_CHARS: usize = 32;

/// The longest nonce the server takes.
pub const MAX_NONCE_CHARS: usize = 64;

pub mod op {
    /// A request or frame refused (server to client).
    pub const ERROR: u32 = 0;
    /// Identify, the first frame.
    pub const IDENTIFY: u32 = 1;
    /// Heartbeat, with the last dispatch seq seen.
    pub const HEARTBEAT: u32 = 2;
    /// A dispatch event (server to client).
    pub const DISPATCH: u32 = 3;
    pub const HEARTBEAT_ACK: u32 = 4;
    /// VoiceStateUpdate: join, move, leave, mute, deafen.
    pub const VOICE_STATE_UPDATE: u32 = 5;
    /// PresenceUpdate: sets our status, our status message and when the message clears itself.
    /// Nothing answers it but an op 0; what changed comes back as a `PresenceUpdate` dispatch.
    pub const PRESENCE_UPDATE: u32 = 6;
    /// A voice ticket (server to client): after an op 5 that moved us from no channel into one,
    /// or in answer to op 14.
    pub const VOICE_TICKET: u32 = 7;
    /// CreateStream: asks for the lease to publish a stream of our own in the voice channel we are
    /// in. Answered by op 12, refused by op 0 (`already_streaming` while another of ours is live;
    /// one never published is replaced).
    pub const CREATE_STREAM: u32 = 8;
    /// WatchStream: asks for the grant to receive a stream, by its key. May go as soon as the
    /// stream's source is in the channel. Answered by op 13, refused by op 0.
    pub const WATCH_STREAM: u32 = 9;
    /// StopWatchingStream: gives a stream's grant back. Nothing answers it.
    pub const STOP_WATCHING_STREAM: u32 = 10;
    /// EndStream: gives our own stream's lease back. Nothing answers it but an op 0:
    /// `stream_not_found` when the stream is gone already.
    pub const END_STREAM: u32 = 11;
    /// StreamCreated (server to client): the lease is ours, with the stream's key. Its first source
    /// has to be on the node within 30 s.
    pub const STREAM_CREATED: u32 = 12;
    /// StreamWatching (server to client): the grant is ours, so the node takes sinks on the
    /// stream's sources.
    pub const STREAM_WATCHING: u32 = 13;
    /// Asks for a new voice ticket while in a voice channel.
    pub const REQUEST_VOICE_TICKET: u32 = 14;
    /// Identify's answer (server to client).
    pub const IDENTIFIED: u32 = 15;
}

/// `wss://<host>/ws?v=1`.
pub fn event_socket_url(host: &str) -> String {
    format!("wss://{host}/ws?v={EVENTS_PROTOCOL_VERSION}")
}

/// `https://<host>`, the REST base.
pub fn api_base(host: &str) -> String {
    format!("https://{host}")
}

/// The voice socket's URL for the `voice_endpoint` that came with a ticket, or `None` when it
/// isn't an origin (scheme `ws` or `wss`, host, optional port, nothing else): a bad endpoint
/// otherwise surfaces only as voice that never connects. A server without a public voice
/// endpoint sends none, which means it has no reachable voice plane.
pub fn voice_socket_url(voice_endpoint: &str) -> Option<String> {
    let origin = voice_endpoint.trim().trim_end_matches('/');
    let rest = origin
        .strip_prefix("wss://")
        .or_else(|| origin.strip_prefix("ws://"))?;
    if rest.is_empty() || rest.contains(['/', '?', '#']) {
        return None;
    }
    Some(format!("{origin}/voice?v={VOICE_PROTOCOL_VERSION}"))
}

/// One frame from the event socket.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EventFrame {
    pub op: u32,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub nonce: Option<String>,
    /// A dispatch's position in the session's event stream.
    #[serde(default)]
    pub seq: Option<u64>,
    /// A dispatch's event name.
    #[serde(default)]
    pub event: Option<String>,
}

impl EventFrame {
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

/// Position in the event socket's dispatch stream used to resume after a disconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeCursor {
    pub session_id: Snowflake,
    pub seq: u64,
}

/// Op 1. `version` is the client's own label (at most 32 chars), shown to others in presence.
pub fn identify(token: &str, version: Option<&str>) -> String {
    identify_with_resume(token, version, None)
}

/// Op 1, optionally asking the server to resume `session_id` from `seq`.
pub fn identify_with_resume(
    token: &str,
    version: Option<&str>,
    resume: Option<(&Snowflake, u64)>,
) -> String {
    match resume {
        Some((session_id, seq)) => json!({
            "op": op::IDENTIFY,
            "data": {
                "token": token,
                "version": version,
                "resume": { "session_id": session_id, "seq": seq },
            },
        })
        .to_string(),
        None => json!({
            "op": op::IDENTIFY,
            "data": { "token": token, "version": version },
        })
        .to_string(),
    }
}

/// Op 2, with the last dispatch seq processed (`None` before the first).
pub fn heartbeat(last_seq: Option<u64>) -> String {
    json!({ "op": op::HEARTBEAT, "data": last_seq }).to_string()
}

/// Op 5 into `channel_id`, with our mute and deafen, as the Electron client joins.
pub fn join_voice(channel_id: &Snowflake, self_mute: bool, self_deaf: bool, nonce: &str) -> String {
    json!({
        "op": op::VOICE_STATE_UPDATE,
        "data": { "channel_id": channel_id, "self_mute": self_mute, "self_deaf": self_deaf },
        "nonce": nonce,
    })
    .to_string()
}

/// Op 5 out of voice.
pub fn leave_voice(nonce: &str) -> String {
    json!({ "op": op::VOICE_STATE_UPDATE, "data": { "channel_id": null }, "nonce": nonce })
        .to_string()
}

/// Op 6. A `None` leaves that part out, and the server leaves it as it is; `Some(None)` clears the
/// status message. The server refuses a frame with neither a status nor a message, and
/// `clear_after_secs` without the message it is for.
pub fn update_presence(
    status: Option<PresenceStatus>,
    status_message: Option<Option<&str>>,
    clear_after_secs: Option<u64>,
    nonce: &str,
) -> String {
    let mut data = serde_json::Map::new();
    if let Some(status) = status {
        data.insert("status".into(), json!(status));
    }
    if let Some(message) = status_message {
        data.insert("status_message".into(), json!(message));
    }
    if let Some(secs) = clear_after_secs {
        data.insert("status_clear_after_secs".into(), json!(secs));
    }
    json!({ "op": op::PRESENCE_UPDATE, "data": data, "nonce": nonce }).to_string()
}

/// Op 14.
pub fn request_voice_ticket(nonce: &str) -> String {
    json!({ "op": op::REQUEST_VOICE_TICKET, "data": null, "nonce": nonce }).to_string()
}

/// Op 9 for the stream `key`.
pub fn watch_stream(key: &StreamKey, nonce: &str) -> String {
    json!({ "op": op::WATCH_STREAM, "data": { "stream_key": key }, "nonce": nonce }).to_string()
}

/// Op 10 for the stream `key`, without a nonce, as the Electron client sends it: nothing answers it.
pub fn stop_watching_stream(key: &StreamKey) -> String {
    json!({ "op": op::STOP_WATCHING_STREAM, "data": { "stream_key": key } }).to_string()
}

/// Op 8 for a stream in `channel_id`.
pub fn create_stream(channel_id: &Snowflake, nonce: &str) -> String {
    json!({ "op": op::CREATE_STREAM, "data": { "channel_id": channel_id }, "nonce": nonce })
        .to_string()
}

/// Op 11 for our stream `key`, without a nonce, as the Electron client sends it.
pub fn end_stream(key: &StreamKey) -> String {
    json!({ "op": op::END_STREAM, "data": { "stream_key": key } }).to_string()
}

/// Op 12's data: the stream whose lease is ours.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamCreated {
    pub stream_key: StreamKey,
}

/// Op 13's data: the stream whose grant is ours.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamWatching {
    pub stream_key: StreamKey,
}

/// Op 15's data.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Identified {
    pub session_id: Snowflake,
    /// `false` on a fresh session, including a refused resume.
    pub resumed: bool,
    pub heartbeat_interval_ms: u64,
}

/// Op 7's data. `voice_endpoint` is the voice node's origin the ticket is good for; the server
/// leaves it out when it has no public voice endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceTicket {
    pub ticket: String,
    #[serde(default)]
    pub voice_endpoint: Option<String>,
}

/// Op 0's data. `op` is the refused request's op, `None` when the frame could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ErrorData {
    pub op: Option<u32>,
    pub code: String,
    pub message: String,
}

/// Why a ticket was refused (op 0 after op 14, or after the join's op 5). Any other code is not
/// a ticket refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceTicketError {
    /// Not in a voice channel (any more): stop.
    NotInVoice,
    /// No voice node can take the channel right now: back off and retry.
    VoiceUnavailable,
}

impl VoiceTicketError {
    pub fn code(self) -> &'static str {
        match self {
            VoiceTicketError::NotInVoice => "not_in_voice",
            VoiceTicketError::VoiceUnavailable => "voice_unavailable",
        }
    }
}

/// The ticket refusal an op 0 code means, or `None` for any other.
pub fn voice_ticket_error(code: &str) -> Option<VoiceTicketError> {
    match code {
        "not_in_voice" => Some(VoiceTicketError::NotInVoice),
        "voice_unavailable" => Some(VoiceTicketError::VoiceUnavailable),
        _ => None,
    }
}

/// Op 0's code for an op 8 while a stream of ours is live.
pub const ALREADY_STREAMING: &str = "already_streaming";

/// The ops whose refusal can answer a connect waiting on its ticket: op 14, and the join's op 5.
pub fn is_ticket_request_op(op: Option<u32>) -> bool {
    matches!(op, Some(op::REQUEST_VOICE_TICKET | op::VOICE_STATE_UPDATE))
}

/// Why a client's voice channel membership changed in a `VoiceStateUpdate` dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceStateChangeReason {
    #[serde(rename = "self")]
    SelfAction,
    Moved,
    KickedChannel,
    KickedServer,
    Banned,
    ConnectionLost,
    ChannelDeleted,
    #[serde(other)]
    Unknown,
}

/// A client's voice state, in Ready and in the VoiceStateUpdate dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceState {
    pub client_id: Snowflake,
    /// `None` once it left.
    pub channel_id: Option<Snowflake>,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub server_mute: bool,
    pub server_deaf: bool,
    /// Whether a voice node session is carrying the client's media.
    pub connected: bool,
}

/// A `VoiceStateUpdate` dispatch payload: the resulting `VoiceState` plus the optional channel
/// transition `reason`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceStateUpdate {
    #[serde(flatten)]
    pub state: VoiceState,
    #[serde(default)]
    pub reason: Option<VoiceStateChangeReason>,
}

/// What kind of channel it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelType {
    Voice,
    Dm,
    Thread,
    PrivateThread,
}

/// A channel, as far as joining and listing one needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Channel {
    pub id: Snowflake,
    pub name: String,
    #[serde(rename = "type")]
    pub channel_type: ChannelType,
    #[serde(default)]
    pub position: Option<u32>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub participant_ids: Vec<Snowflake>,
}

impl Channel {
    /// Whether this channel hosts voice/video calls (`voice` or `dm`).
    pub fn is_callable(&self) -> bool {
        matches!(self.channel_type, ChannelType::Voice | ChannelType::Dm)
    }
}

/// A client, as far as naming and showing one needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Client {
    pub id: Snowflake,
    pub name: String,
    #[serde(default)]
    pub avatar: Option<String>,
}

/// Effective presence status of a roster member.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStatus {
    Online,
    Away,
    DoNotDisturb,
    #[default]
    #[serde(other)]
    Offline,
}

/// `PresenceUpdate` dispatch payload and element of `Ready.presences`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PresenceUpdate {
    pub client_id: Snowflake,
    #[serde(default)]
    pub status: PresenceStatus,
    #[serde(default)]
    pub status_message: Option<String>,
    /// When `status_message` clears itself, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub status_expires_at: Option<u64>,
    /// When the client was last visibly online, in milliseconds since the Unix epoch. Sent only
    /// while it reads as offline.
    #[serde(default)]
    pub last_seen: Option<u64>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub client_type: ClientType,
}

/// What a client is connected with, as its presence tells.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ClientType {
    /// `desktop`, `mobile`, `web` or `unknown`.
    #[serde(default)]
    pub device: String,
    /// The label the client gave in its Identify, `unknown` while it reads as offline.
    #[serde(default)]
    pub version: String,
}

/// A caller's read cursor in one channel: an entry of `Ready.read_states`, and the
/// `ReadStateUpdated` dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReadyReadState {
    pub channel_id: Snowflake,
    /// `None` before the first message was read.
    #[serde(default)]
    pub last_acknowledged_message_id: Option<Snowflake>,
}

/// What a channel's record holds for its chat, beside what `Channel` reads of the same object: in
/// `Ready.channels`, `ChannelCreated` and `ChannelUpdated`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ChannelChat {
    pub id: Snowflake,
    /// The newest message in the channel.
    #[serde(default)]
    pub last_message_id: Option<Snowflake>,
    #[serde(default)]
    pub description: Option<String>,
    /// A server-relative `/files/` path, empty without an icon.
    #[serde(default, deserialize_with = "null_as_default")]
    pub channel_icon: String,
    /// How many may be in it. `None` or 0: no limit.
    #[serde(default)]
    pub user_limit: Option<u32>,
    /// The overwrites of its rights, as sent: whoever shows them reads each one, so that one of a
    /// kind it does not know costs only itself.
    #[serde(default, deserialize_with = "null_as_default")]
    pub overwrites: Vec<Value>,
}

/// What a client's record holds for its profile, beside what `Client` reads of the same object: in
/// `Ready.clients`, `NewUser` and `ClientModified`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClientProfile {
    pub id: Snowflake,
    #[serde(default)]
    pub about: Option<String>,
    /// The roles they were given, as sent.
    #[serde(default, deserialize_with = "null_as_default")]
    pub role_ids: Vec<Value>,
    /// Their groups and whatever else is carried for show, as sent: a kind nobody knows yet costs
    /// only itself.
    #[serde(default, deserialize_with = "null_as_default")]
    pub vanity: Vec<Value>,
}

/// What the Ready dispatch holds for chat, beside what `Ready` reads of the same data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ReadyChat {
    #[serde(default, deserialize_with = "null_as_default")]
    pub read_states: Vec<ReadyReadState>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub channels: Vec<ChannelChat>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub clients: Vec<ClientProfile>,
    /// The open activity rooms, as sent. Null from a server that has none.
    #[serde(default)]
    pub rooms: Value,
}

/// `ClientKicked` dispatch payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClientKicked {
    pub client: Client,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `ClientBanned` dispatch payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClientBanned {
    pub client: Client,
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `GET /server` response body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    #[serde(default)]
    pub version: String,
    /// Who may register: `open` or `invite`.
    #[serde(default)]
    pub registration: Option<String>,
    /// The server's limits by name, as it sent them.
    #[serde(default)]
    pub limits: Option<Value>,
    /// The versions the server speaks of each protocol, by the protocol's name, as it sent them.
    #[serde(default)]
    pub protocols: Option<Value>,
}

/// A live screen-share stream entry in `Ready.streams`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReadyStream {
    pub stream_key: StreamKey,
    pub owner: Snowflake,
    pub channel_id: Snowflake,
    #[serde(default)]
    pub viewers: Vec<Snowflake>,
}

/// An active DM call ring in `Ready.rings` and `CallRinging`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReadyRing {
    pub channel_id: Snowflake,
    pub caller_id: Snowflake,
    pub deadline: u64,
}

/// `StreamStarted` dispatch payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamStarted {
    pub stream_key: StreamKey,
    pub owner: Snowflake,
    pub channel_id: Snowflake,
}

/// `StreamViewersUpdated` dispatch payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamViewersUpdated {
    pub stream_key: StreamKey,
    pub channel_id: Snowflake,
    #[serde(default)]
    pub added: Vec<Snowflake>,
    #[serde(default)]
    pub removed: Vec<Snowflake>,
}

/// `StreamEnded` dispatch payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamEnded {
    pub stream_key: StreamKey,
    pub channel_id: Snowflake,
}

/// `CallRingEnded` dispatch payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CallRingEnded {
    pub channel_id: Snowflake,
    pub reason: String,
}

/// The Ready dispatch, as far as voice and call state need it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Ready {
    pub clients: Vec<Client>,
    pub voice_states: Vec<VoiceState>,
    pub channels: Vec<Channel>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub presences: Vec<PresenceUpdate>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub streams: Vec<ReadyStream>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub rings: Vec<ReadyRing>,
}

/// The voice channel `wanted` names: its id, or else its name.
pub fn find_voice_channel<'a>(channels: &'a [Channel], wanted: &str) -> Option<&'a Channel> {
    let voice = || {
        channels
            .iter()
            .filter(|channel| channel.channel_type == ChannelType::Voice)
    };
    voice()
        .find(|channel| channel.id.as_str() == wanted)
        .or_else(|| voice().find(|channel| channel.name == wanted))
}

/// The callable channel (`voice` or `dm`) `wanted` names: its id, or else its name.
pub fn find_callable_channel<'a>(channels: &'a [Channel], wanted: &str) -> Option<&'a Channel> {
    let callable = || channels.iter().filter(|channel| channel.is_callable());
    callable()
        .find(|channel| channel.id.as_str() == wanted)
        .or_else(|| callable().find(|channel| channel.name == wanted))
}

/// `POST /channels/dm` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreateDmRequest<'a> {
    pub recipient_ids: &'a [Snowflake],
}

/// `POST /channels/{id}/call/ring` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RingCallRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_ids: Option<&'a [Snowflake]>,
}

/// `POST /channels/{id}/call/ring` response body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RingCallResponse {
    #[serde(default)]
    pub rung: Vec<Snowflake>,
}

/// `PATCH /voice-states/{client_id}` request body.
///
/// Outer `None` omits the field (leaves server value unchanged); `channel_id: Some(None)`
/// serializes `"channel_id": null` to disconnect the target client from voice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VoiceStatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<Option<Snowflake>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_mute: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_deaf: Option<bool>,
}

impl VoiceStatePatch {
    pub fn is_empty(&self) -> bool {
        self.channel_id.is_none() && self.server_mute.is_none() && self.server_deaf.is_none()
    }
}

/// The login request body. No `Debug`: it holds the password.
#[derive(Clone, Serialize)]
pub struct LoginRequest<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub device_name: &'a str,
}

/// The register request body (`POST /auth/register`), which `Login` answers. No `Debug`: it holds
/// the password.
#[derive(Clone, Serialize)]
pub struct RegisterRequest<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub device_name: &'a str,
    /// The invite's code, where the server asks for one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite: Option<&'a str>,
}

/// The password reset request body (`POST /auth/recovery`), which `Login` answers. No `Debug`: it
/// holds the reset code and the new password.
#[derive(Clone, Serialize)]
pub struct RecoveryRequest<'a> {
    pub username: &'a str,
    pub code: &'a str,
    pub new_password: &'a str,
    pub device_name: &'a str,
}

/// The refresh request body (`POST /auth/refresh`). No `Debug`: it holds the refresh token.
#[derive(Clone, Serialize)]
pub struct RefreshRequest<'a> {
    pub refresh_token: &'a str,
}

/// The login answer. No `Debug`: it holds access and refresh tokens.
#[derive(Clone, Deserialize)]
pub struct Login {
    pub access_token: String,
    #[serde(default)]
    pub access_expires_at: Option<u64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub refresh_expires_at: Option<u64>,
    #[serde(default)]
    pub server_time: Option<u64>,
    pub client: Client,
}

/// The `POST /auth/refresh` answer. No `Debug`: it holds access and refresh tokens.
#[derive(Clone, Deserialize)]
pub struct RefreshResponse {
    pub access_token: String,
    pub access_expires_at: u64,
    pub refresh_token: String,
    pub refresh_expires_at: u64,
    #[serde(default)]
    pub server_time: Option<u64>,
    #[serde(default)]
    pub client: Option<Client>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_with_resume_includes_resume_cursor_only_when_present() {
        let fresh: Value = serde_json::from_str(&identify("tok-a", Some("pylon/1"))).unwrap();
        assert_eq!(fresh["op"], op::IDENTIFY);
        assert_eq!(fresh["data"]["token"], "tok-a");
        assert_eq!(fresh["data"]["version"], "pylon/1");
        assert!(fresh["data"].get("resume").is_none());

        let sid = Snowflake::parse("998877").unwrap();
        let resumed: Value = serde_json::from_str(&identify_with_resume(
            "tok-b",
            Some("pylon/1"),
            Some((&sid, 42)),
        ))
        .unwrap();
        assert_eq!(resumed["op"], op::IDENTIFY);
        assert_eq!(resumed["data"]["token"], "tok-b");
        assert_eq!(resumed["data"]["resume"]["session_id"], "998877");
        assert_eq!(resumed["data"]["resume"]["seq"], 42);
    }

    #[test]
    fn a_stream_of_our_own_is_asked_for_with_a_nonce_and_ended_by_its_key() {
        let channel = Snowflake::parse("383686472366030848").unwrap();
        let create: Value = serde_json::from_str(&create_stream(&channel, "s-1")).unwrap();
        assert_eq!(
            create,
            json!({ "op": 8, "data": { "channel_id": "383686472366030848" }, "nonce": "s-1" })
        );
        let created = EventFrame::parse(
            r#"{ "op": 12, "data": { "stream_key": "383:200:k" }, "nonce": "s-1" }"#,
        )
        .unwrap();
        assert_eq!(created.op, op::STREAM_CREATED);
        assert_eq!(created.nonce.as_deref(), Some("s-1"));
        let lease: StreamCreated = serde_json::from_value(created.data).unwrap();
        let end: Value = serde_json::from_str(&end_stream(&lease.stream_key)).unwrap();
        assert_eq!(
            end,
            json!({ "op": 11, "data": { "stream_key": "383:200:k" } })
        );
    }

    #[test]
    fn login_and_refresh_parse_full_token_pair_and_minimal_legacy_login() {
        let minimal: Login = serde_json::from_value(json!({
            "access_token": "a1",
            "client": { "id": "10", "name": "alice" }
        }))
        .unwrap();
        assert_eq!(minimal.access_token, "a1");
        assert_eq!(minimal.refresh_token, None);

        let full: Login = serde_json::from_value(json!({
            "access_token": "a2",
            "access_expires_at": 1_700_000_900_000u64,
            "refresh_token": "r2",
            "refresh_expires_at": 1_702_592_000_000u64,
            "server_time": 1_700_000_000_000u64,
            "client": { "id": "10", "name": "alice" }
        }))
        .unwrap();
        assert_eq!(full.refresh_token.as_deref(), Some("r2"));
        assert_eq!(full.access_expires_at, Some(1_700_000_900_000));
        assert_eq!(full.server_time, Some(1_700_000_000_000));

        let refreshed: RefreshResponse = serde_json::from_value(json!({
            "access_token": "a3",
            "access_expires_at": 1_700_001_800_000u64,
            "refresh_token": "r3",
            "refresh_expires_at": 1_702_592_900_000u64,
            "server_time": 1_700_000_900_000u64,
            "client": { "id": "10", "name": "alice" }
        }))
        .unwrap();
        assert_eq!(refreshed.access_token, "a3");
        assert_eq!(refreshed.refresh_token, "r3");
        assert_eq!(refreshed.client.as_ref().map(|c| c.id.as_str()), Some("10"));
    }

    #[test]
    fn ready_parses_streams_and_rings_with_empty_defaults() {
        let ready: Ready = serde_json::from_value(json!({
            "clients": [{ "id": "1", "name": "alice" }],
            "voice_states": [],
            "channels": [{ "id": "2", "name": "dm", "type": "dm" }],
            "streams": [{
                "stream_key": "s-1",
                "owner": "1",
                "channel_id": "2",
                "viewers": ["3"]
            }],
            "rings": [{
                "channel_id": "2",
                "caller_id": "1",
                "deadline": 1_700_000_030_000u64
            }]
        }))
        .unwrap();
        assert_eq!(ready.streams.len(), 1);
        assert_eq!(ready.streams[0].stream_key.as_str(), "s-1");
        assert_eq!(ready.rings.len(), 1);
        assert_eq!(ready.rings[0].caller_id.as_str(), "1");
    }

    #[test]
    fn find_callable_channel_accepts_voice_and_dm_and_skips_threads() {
        let channels = vec![
            Channel {
                id: Snowflake::parse("10").unwrap(),
                name: "general".into(),
                channel_type: ChannelType::Thread,
                position: Some(0),
                participant_ids: Vec::new(),
            },
            Channel {
                id: Snowflake::parse("20").unwrap(),
                name: "Lobby".into(),
                channel_type: ChannelType::Voice,
                position: Some(1),
                participant_ids: Vec::new(),
            },
            Channel {
                id: Snowflake::parse("30").unwrap(),
                name: "Alice".into(),
                channel_type: ChannelType::Dm,
                position: None,
                participant_ids: vec![Snowflake::parse("1").unwrap()],
            },
        ];
        assert!(find_callable_channel(&channels, "10").is_none());
        assert_eq!(
            find_callable_channel(&channels, "20").map(|c| c.id.as_str()),
            Some("20")
        );
        assert_eq!(
            find_callable_channel(&channels, "30").map(|c| c.channel_type),
            Some(ChannelType::Dm)
        );
        assert_eq!(
            find_callable_channel(&channels, "Alice").map(|c| c.id.as_str()),
            Some("30")
        );
    }

    #[test]
    fn voice_state_patch_distinguishes_omitted_from_explicit_null_channel() {
        let empty = VoiceStatePatch::default();
        assert!(empty.is_empty());
        assert_eq!(serde_json::to_value(&empty).unwrap(), json!({}));

        let disconnect = VoiceStatePatch {
            channel_id: Some(None),
            server_mute: Some(true),
            server_deaf: None,
        };
        assert!(!disconnect.is_empty());
        assert_eq!(
            serde_json::to_value(&disconnect).unwrap(),
            json!({ "channel_id": null, "server_mute": true })
        );

        let moved = VoiceStatePatch {
            channel_id: Some(Some(Snowflake::parse("55").unwrap())),
            ..VoiceStatePatch::default()
        };
        assert_eq!(
            serde_json::to_value(&moved).unwrap(),
            json!({ "channel_id": "55" })
        );
    }

    #[test]
    fn ready_and_directory_dispatches_parse_optional_fields_and_nulls() {
        let ready: Ready = serde_json::from_value(json!({
            "clients": [
                { "id": "1", "name": "alice", "avatar": "/files/avatars/1/a.png" },
                { "id": "2", "name": "bob", "avatar": "" }
            ],
            "voice_states": [],
            "channels": [
                { "id": "10", "name": "Lobby", "type": "voice", "position": 2, "participant_ids": null },
                { "id": "20", "name": "dm", "type": "dm", "participant_ids": ["1", "2"] }
            ],
            "presences": [
                { "client_id": "1", "status": "online" },
                { "client_id": "2", "status": "do_not_disturb" }
            ]
        }))
        .unwrap();
        assert_eq!(
            ready.clients[0].avatar.as_deref(),
            Some("/files/avatars/1/a.png")
        );
        assert_eq!(ready.clients[1].avatar.as_deref(), Some(""));
        assert_eq!(ready.channels[0].position, Some(2));
        assert!(ready.channels[0].participant_ids.is_empty());
        assert_eq!(ready.channels[1].position, None);
        assert_eq!(ready.channels[1].participant_ids.len(), 2);
        assert_eq!(ready.presences.len(), 2);
        assert_eq!(ready.presences[0].status, PresenceStatus::Online);
        assert_eq!(ready.presences[1].status, PresenceStatus::DoNotDisturb);

        let kicked: ClientKicked = serde_json::from_value(json!({
            "client": { "id": "2", "name": "bob" },
            "reason": "afk"
        }))
        .unwrap();
        assert_eq!(kicked.client.id.as_str(), "2");
        assert_eq!(kicked.reason.as_deref(), Some("afk"));

        let banned: ClientBanned = serde_json::from_value(json!({
            "client": { "id": "2", "name": "bob" },
            "expires_at": 1_800_000_000_000u64,
            "reason": null
        }))
        .unwrap();
        assert_eq!(banned.client.id.as_str(), "2");
        assert_eq!(banned.expires_at, Some(1_800_000_000_000));
        assert_eq!(banned.reason, None);

        let info: ServerInfo = serde_json::from_value(json!({
            "name": "Home",
            "version": "1.2.3"
        }))
        .unwrap();
        assert_eq!(info.name, "Home");
        assert_eq!(info.version, "1.2.3");
    }

    #[test]
    fn a_presence_change_sends_only_what_it_changes_and_null_clears_the_message() {
        let read = |text: String| serde_json::from_str::<Value>(&text).unwrap();
        assert_eq!(
            read(update_presence(
                Some(PresenceStatus::DoNotDisturb),
                None,
                None,
                "p-1"
            )),
            json!({ "op": 6, "data": { "status": "do_not_disturb" }, "nonce": "p-1" })
        );
        assert_eq!(
            read(update_presence(
                Some(PresenceStatus::Offline),
                Some(Some("lunch")),
                Some(1800),
                "p-2"
            )),
            json!({
                "op": 6,
                "data": {
                    "status": "offline",
                    "status_message": "lunch",
                    "status_clear_after_secs": 1800
                },
                "nonce": "p-2"
            })
        );
        assert_eq!(
            read(update_presence(None, Some(None), None, "p-3")),
            json!({ "op": 6, "data": { "status_message": null }, "nonce": "p-3" })
        );
    }

    /// A Ready as the backend serializes it, its nulls and empty strings included.
    #[test]
    fn a_ready_reads_as_the_calls_part_and_as_the_chats() {
        let data = json!({
            "clients": [
                { "id": "1", "name": "alice", "avatar": "", "about": "hi", "role_ids": [], "vanity": [] },
                { "id": "2", "name": "bob", "avatar": "/files/avatars/2/b.png", "about": null, "role_ids": ["5"], "vanity": [] }
            ],
            "voice_states": [],
            "channels": [
                { "id": "10", "name": "Lobby", "description": "all", "channel_icon": "/files/icons/10/i.png", "type": "voice", "user_limit": null, "position": 0, "last_message_id": "900", "participant_ids": null, "overwrites": [], "parent_id": null, "owner_id": null, "root_message_id": null, "archived": false },
                { "id": "20", "name": "dm", "description": null, "channel_icon": "", "type": "dm", "user_limit": null, "position": null, "last_message_id": null, "participant_ids": ["1", "2"], "overwrites": [], "parent_id": null, "owner_id": null, "root_message_id": null, "archived": false }
            ],
            "read_states": [
                { "channel_id": "10", "last_acknowledged_message_id": "899" },
                { "channel_id": "20", "last_acknowledged_message_id": null }
            ],
            "presences": [
                { "client_id": "1", "status": "away", "status_message": "lunch", "status_expires_at": 1_800_000_000_000u64, "last_seen": null, "client_type": { "device": "desktop", "version": "0.1.8 (Linux)" } },
                { "client_id": "2", "status": "offline", "status_message": null, "status_expires_at": null, "last_seen": 1_700_000_000_000u64, "client_type": { "device": "desktop", "version": "unknown" } }
            ],
            "streams": [],
            "rings": [],
            "rooms": [
                { "id": "r1", "channel_id": "10", "activity_id": "chess", "creator": "1", "clients": [], "opened_at": 1_800_000_000_000u64 }
            ]
        });
        let ready: Ready = serde_json::from_value(data.clone()).unwrap();
        let away = &ready.presences[0];
        assert_eq!(away.status, PresenceStatus::Away);
        assert_eq!(away.status_message.as_deref(), Some("lunch"));
        assert_eq!(away.status_expires_at, Some(1_800_000_000_000));
        assert_eq!(away.last_seen, None);
        assert_eq!(away.client_type.device, "desktop");
        assert_eq!(away.client_type.version, "0.1.8 (Linux)");
        assert_eq!(ready.presences[1].last_seen, Some(1_700_000_000_000));

        let chat: ReadyChat = serde_json::from_value(data).unwrap();
        let id = |text: &str| Snowflake::parse(text).unwrap();
        assert_eq!(
            chat.read_states,
            [
                ReadyReadState {
                    channel_id: id("10"),
                    last_acknowledged_message_id: Some(id("899")),
                },
                ReadyReadState {
                    channel_id: id("20"),
                    last_acknowledged_message_id: None,
                },
            ]
        );
        assert_eq!(chat.channels[0].last_message_id, Some(id("900")));
        assert_eq!(chat.channels[0].description.as_deref(), Some("all"));
        assert_eq!(chat.channels[0].channel_icon, "/files/icons/10/i.png");
        assert_eq!(chat.channels[1].last_message_id, None);
        assert_eq!(chat.channels[1].channel_icon, "");
        assert_eq!(chat.clients[0].about.as_deref(), Some("hi"));
        assert_eq!(chat.rooms[0]["id"], "r1");
        assert_eq!(chat.clients[1].about, None);
    }

    #[test]
    fn what_a_server_leaves_out_reads_as_nothing() {
        let presence: PresenceUpdate =
            serde_json::from_value(json!({ "client_id": "1", "status": "online" })).unwrap();
        assert_eq!(presence.status_message, None);
        assert_eq!(presence.client_type, ClientType::default());
        let chat: ReadyChat =
            serde_json::from_value(json!({ "clients": [], "read_states": null })).unwrap();
        assert_eq!(chat, ReadyChat::default());
        let bare: ServerInfo = serde_json::from_value(json!({ "name": "Home" })).unwrap();
        assert_eq!((bare.registration, bare.limits), (None, None));
        assert_eq!(bare.protocols, None);
        let whole: ServerInfo = serde_json::from_value(json!({
            "name": "Home",
            "version": "1.2.3",
            "registration": "invite",
            "limits": { "attachment_bytes": 524_288_000 },
            "protocols": { "api": [1], "activities": [1] }
        }))
        .unwrap();
        assert_eq!(whole.registration.as_deref(), Some("invite"));
        assert_eq!(whole.limits.unwrap()["attachment_bytes"], 524_288_000);
        assert_eq!(whole.protocols.unwrap()["activities"], json!([1]));
    }

    #[test]
    fn registering_leaves_the_invite_out_where_there_is_none() {
        let mut request = RegisterRequest {
            username: "ana",
            password: "pw",
            device_name: "desk",
            invite: None,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "username": "ana", "password": "pw", "device_name": "desk" })
        );
        request.invite = Some("ABC");
        assert_eq!(serde_json::to_value(&request).unwrap()["invite"], "ABC");
    }
}
