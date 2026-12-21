// The backend's event socket (/ws), as far as voice needs it: identify, heartbeat, the Ready
// fields that say who is in voice where, joining and leaving a voice channel (op 5), and the
// voice ticket (op 7, asked for again with op 14), and watching another member's stream: the watch
// grant (op 9, answered by op 13) and its giving back (op 10). Server: src/events/socket.rs and
// src/events/socket/{ops,identify,voice,message}.rs. Starting and ending a stream of our own (ops
// 8, 11 and 12) is not here.
//
// Every frame is `{ "op": n, "data": ..., "nonce"?: "..." }`. A dispatch (op 3) adds `seq` and
// `event`. A refused request is op 0, `{ op, code, message }`, echoing the request's nonce.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ids::{Snowflake, StreamKey};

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
    /// A voice ticket (server to client): after an op 5 that moved us from no channel into one,
    /// or in answer to op 14.
    pub const VOICE_TICKET: u32 = 7;
    /// WatchStream: asks for the grant to receive a stream, by its key. May go as soon as the
    /// stream's source is in the channel. Answered by op 13, refused by op 0.
    pub const WATCH_STREAM: u32 = 9;
    /// StopWatchingStream: gives a stream's grant back. Nothing answers it.
    pub const STOP_WATCHING_STREAM: u32 = 10;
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

/// Op 1. `version` is the client's own label (at most 32 chars), shown to others in presence.
pub fn identify(token: &str, version: Option<&str>) -> String {
    json!({ "op": op::IDENTIFY, "data": { "token": token, "version": version } }).to_string()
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

/// The ops whose refusal can answer a connect waiting on its ticket: op 14, and the join's op 5.
pub fn is_ticket_request_op(op: Option<u32>) -> bool {
    matches!(op, Some(op::REQUEST_VOICE_TICKET | op::VOICE_STATE_UPDATE))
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

/// What kind of channel it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelType {
    Voice,
    Dm,
    Thread,
    PrivateThread,
}

/// A channel, as far as joining one needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Channel {
    pub id: Snowflake,
    pub name: String,
    #[serde(rename = "type")]
    pub channel_type: ChannelType,
}

/// A client, as far as naming one needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Client {
    pub id: Snowflake,
    pub name: String,
}

/// The Ready dispatch, as far as voice needs it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Ready {
    pub clients: Vec<Client>,
    pub voice_states: Vec<VoiceState>,
    pub channels: Vec<Channel>,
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

/// The login request body. No `Debug`: it holds the password.
#[derive(Clone, Serialize)]
pub struct LoginRequest<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub device_name: &'a str,
}

/// The login answer, as far as the event socket needs it. No `Debug`: it holds the token.
#[derive(Clone, Deserialize)]
pub struct Login {
    pub access_token: String,
    pub client: Client,
}
