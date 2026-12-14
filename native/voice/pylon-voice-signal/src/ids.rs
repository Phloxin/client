// The four kinds of id on the voice socket. Each has its own JSON type, and a wrong one is a frame
// the node can't parse: it closes the socket with 4001 InvalidPayload. Distinct Rust types keep
// one from being passed where another belongs.

use std::fmt;

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, Visitor},
};

/// One of this client's own transports, sources or sinks: a JSON number (u32) the client picks.
///
/// Every new id a socket's session names (CreateTransport, CreateSource, CreateSink, and a
/// Sync's callback) has to be above every id it named before, and an id is never reused, not even
/// after its create failed. One counter serves all four: `RequestMatcher` owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LocalId(pub u32);

impl LocalId {
    /// The first id of the range the node hands out itself. It refuses a new id from there
    /// (Error on the session, InvalidArgument).
    pub const SERVER_MADE_MIN: LocalId = LocalId(0xff00_0000);
}

impl fmt::Display for LocalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Another client's source: the JSON string `"<session>:<local>"`, `<session>` being its owner's
/// voice session. Opaque here: only ever echo one the server sent (CreateSink's `source`), since
/// a reconnect gives the owner's sources new ones. So there is no constructor but `Deserialize`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A stream's key: an opaque string from the backend (event socket op 12, or a source's kind).
/// Only ever echo one the server sent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StreamKey(String);

impl StreamKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A snowflake (client, channel, session id). The server sends a JSON string, which is kept as
/// it came: a u64 above 2^53 does not survive a JSON number. A number is read too, and held as
/// its decimal string, so the two compare equal.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Snowflake(String);

impl Snowflake {
    /// A snowflake from its decimal digits, as the server writes it. None for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        (!text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The snowflake as a number, as the call's group and frame keys name a client. `None` for
    /// digits beyond `u64::MAX`, which `parse` lets through at twenty digits.
    pub fn as_u64(&self) -> Option<u64> {
        self.0.parse().ok()
    }
}

impl From<u64> for Snowflake {
    fn from(value: u64) -> Self {
        Self(value.to_string())
    }
}

impl fmt::Display for Snowflake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Snowflake {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

struct SnowflakeVisitor;

impl Visitor<'_> for SnowflakeVisitor {
    type Value = Snowflake;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a snowflake, as a string of digits or a number")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Snowflake::parse(value).ok_or_else(|| E::invalid_value(de::Unexpected::Str(value), &self))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Snowflake::from(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        u64::try_from(value)
            .map(Snowflake::from)
            .map_err(|_| E::invalid_value(de::Unexpected::Signed(value), &self))
    }
}

impl<'de> Deserialize<'de> for Snowflake {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(SnowflakeVisitor)
    }
}
