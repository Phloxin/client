// Server frames and the event stream. Every server frame is an envelope, `{ "seq": n, "ev":
// <message> }`. The session numbers every event it emits from 1 (RoutingParams is 1) and keeps
// the last few, so a resume replays what the client missed under the same numbers. The two
// handshake frames the node sends itself, Session (after Identify) and Resumed (after Resume),
// carry no seq.

use std::fmt;

use serde_json::Value;

use crate::message::ServerMessage;

/// A frame that can't be placed in the stream. Never mistaken for an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Not JSON at all.
    Json(String),
    /// Not a `{ seq, ev }` envelope (a bare message, `null`, an array).
    NotEnvelope,
    /// `ev` is not a single externally tagged message.
    NotTagged,
    /// A known message whose body doesn't read as the server's type.
    Body { name: String, error: String },
    /// A handshake frame with a seq.
    HandshakeSeq { name: String },
    /// Any other frame without a seq of 1 or more.
    NoSeq { name: String },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Json(error) => write!(f, "voice frame is not JSON: {error}"),
            DecodeError::NotEnvelope => f.write_str("voice frame is not a { seq, ev } envelope"),
            DecodeError::NotTagged => {
                f.write_str("voice frame is not an externally tagged message")
            }
            DecodeError::Body { name, error } => write!(f, "{name} frame does not read: {error}"),
            DecodeError::HandshakeSeq { name } => write!(f, "{name} frame carries a seq"),
            DecodeError::NoSeq { name } => write!(f, "{name} frame has no valid seq"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// The externally tagged variant name of an encoded message: the string of a unit variant, the
/// one key of an object. `None` for anything else.
pub fn message_type(message: &Value) -> Option<&str> {
    match message {
        Value::String(name) => Some(name),
        Value::Object(map) if map.len() == 1 => map.keys().next().map(String::as_str),
        _ => None,
    }
}

/// Reads one message (a frame's `ev`, or a bare message as text).
pub fn decode_message(text: &str) -> Result<ServerMessage, DecodeError> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| DecodeError::Json(error.to_string()))?;
    decode_event(value)
}

/// Reads one message from its JSON value.
pub fn decode_event(message: Value) -> Result<ServerMessage, DecodeError> {
    let name = message_type(&message)
        .ok_or(DecodeError::NotTagged)?
        .to_owned();
    if !ServerMessage::NAMES.contains(&name.as_str()) {
        let data = match message {
            Value::Object(mut map) => map.remove(&name),
            _ => None,
        };
        return Ok(ServerMessage::Unknown { name, data });
    }
    serde_json::from_value(message).map_err(|error| DecodeError::Body {
        name,
        error: error.to_string(),
    })
}

/// One server frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// `None` for the handshake frames, Session and Resumed.
    pub seq: Option<u64>,
    pub message: ServerMessage,
}

const HANDSHAKE_TYPES: [&str; 2] = ["Session", "Resumed"];

/// Reads one server frame. A frame without `ev`, a handshake frame with a seq, and any other
/// frame without a seq of 1 or more are errors: none of them can be placed in the stream.
pub fn decode_frame(text: &str) -> Result<Frame, DecodeError> {
    let frame: Value =
        serde_json::from_str(text).map_err(|error| DecodeError::Json(error.to_string()))?;
    let Value::Object(mut frame) = frame else {
        return Err(DecodeError::NotEnvelope);
    };
    let ev = frame.remove("ev").ok_or(DecodeError::NotEnvelope)?;
    let seq = frame.remove("seq").unwrap_or(Value::Null);
    let name = message_type(&ev).ok_or(DecodeError::NotTagged)?.to_owned();
    let seq = if HANDSHAKE_TYPES.contains(&name.as_str()) {
        if !seq.is_null() {
            return Err(DecodeError::HandshakeSeq { name });
        }
        None
    } else {
        match seq.as_u64() {
            Some(seq) if seq >= 1 => Some(seq),
            _ => return Err(DecodeError::NoSeq { name }),
        }
    };
    Ok(Frame {
        seq,
        message: decode_event(ev)?,
    })
}

/// Where a session is in its event stream. `last_seq`, the highest seq applied, is what a Resume
/// sends. A frame at or below it is a duplicate and is skipped: the node filters the events it
/// held before a resume against the replay already, this is defence in depth. One per session,
/// kept across a resume; a new session starts again at 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventCursor {
    last_seq: u64,
}

impl EventCursor {
    pub fn new(last_seq: u64) -> Self {
        Self { last_seq }
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// True for a frame not seen yet, which moves the cursor to it; false for a duplicate. A gap
    /// isn't the cursor's to judge: it moves on.
    pub fn accept(&mut self, seq: u64) -> bool {
        if seq <= self.last_seq {
            return false;
        }
        self.last_seq = seq;
        true
    }
}
