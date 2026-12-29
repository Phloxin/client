//! The server's activity types, as its JSON has them (docs/API.md "Activities"). Unknown fields
//! are ignored.

use std::{fmt, sync::Arc};

pub use pylon_voice_signal::Snowflake;
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;

pub type ClientId = Snowflake;
pub type ChannelId = Snowflake;

/// The room session's protocol version (`?v=` on its URL), and the one looked for in the server's
/// `protocols.activities`.
pub const ROOMS_PROTOCOL_VERSION: u32 = 1;

/// An open room's id: an opaque string, never empty.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomId(Arc<str>);

impl RoomId {
    /// None for an empty id.
    pub fn new(id: &str) -> Option<Self> {
        (!id.is_empty()).then(|| Self(id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RoomId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = String::deserialize(deserializer)?;
        Self::new(&id).ok_or_else(|| de::Error::custom("a room id is not empty"))
    }
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// A string, or nothing for any other value.
fn text_or_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) => Some(text),
        _ => None,
    })
}

/// The strings of an array, and none for any other value.
fn texts_or_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let Value::Array(items) = Value::deserialize(deserializer)? else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .filter_map(|item| match item {
            Value::String(text) => Some(text),
            _ => None,
        })
        .collect())
}

/// What a room can be opened for (one entry of `GET /activities`). The counts are of seated
/// players and only for display: anyone may join.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "WireCatalogItem")]
pub struct ActivityCatalogItem {
    pub id: String,
    pub name: String,
    pub min_clients: u32,
    pub max_clients: u32,
}

#[derive(Deserialize)]
struct WireCatalogItem {
    id: String,
    name: String,
    required_clients: WireClientRange,
}

#[derive(Deserialize)]
struct WireClientRange {
    min: u32,
    max: u32,
}

impl From<WireCatalogItem> for ActivityCatalogItem {
    fn from(wire: WireCatalogItem) -> Self {
        Self {
            id: wire.id,
            name: wire.name,
            min_clients: wire.required_clients.min,
            max_clients: wire.required_clients.max,
        }
    }
}

/// An open activity room.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ActivityRoom {
    pub id: RoomId,
    pub channel_id: ChannelId,
    pub activity_id: String,
    pub creator: ClientId,
    /// Everyone connected to the room, spectators included.
    #[serde(default, deserialize_with = "null_as_default")]
    pub clients: Vec<ClientId>,
    /// Milliseconds since the Unix epoch.
    #[serde(default)]
    pub opened_at: u64,
    /// One line about what the room is doing now.
    #[serde(default, deserialize_with = "text_or_none")]
    pub detail: Option<String>,
}

/// The `ActivityRoomUpdated` event: the room's clients and detail as they are now.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ActivityRoomUpdate {
    pub room_id: RoomId,
    pub channel_id: ChannelId,
    #[serde(default, deserialize_with = "null_as_default")]
    pub clients: Vec<ClientId>,
    #[serde(default, deserialize_with = "text_or_none")]
    pub detail: Option<String>,
}

/// The `ActivityRoomClosed` event.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ActivityRoomClosed {
    pub room_id: RoomId,
    pub channel_id: ChannelId,
}

/// The room an `activity` message records.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ActivityCard {
    pub room_id: RoomId,
    pub activity_id: String,
    pub name: String,
    /// Set on the same message when the room closes.
    #[serde(default)]
    pub ended: Option<ActivityCardEnded>,
}

/// How a room went.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ActivityCardEnded {
    pub duration_ms: u64,
    /// Everyone who was ever in the room, in the order they first joined.
    #[serde(default, deserialize_with = "null_as_default")]
    pub participants: Vec<ClientId>,
    /// Every client who played a round, in no meaningful order. None when nobody scored.
    #[serde(default)]
    pub results: Option<Vec<ActivityResult>>,
    /// A short line from the activity, such as "3 videos".
    #[serde(default)]
    pub summary: Option<String>,
}

/// One client's score. Negative where the activity reports a net (poker).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ActivityResult {
    pub client_id: ClientId,
    pub score: i64,
}

/// A ticket for one room session. Works once, for `ttl_ms`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct RoomTicket {
    pub ticket: String,
    /// The session's URL without a version. None when the server has no public room endpoint: then
    /// no room can be joined.
    #[serde(default)]
    pub url: Option<String>,
    /// SHA-256 of the room endpoint's certificates in hex, the one in use first.
    #[serde(default, deserialize_with = "texts_or_none")]
    pub cert_hashes: Vec<String>,
    #[serde(default)]
    pub ttl_ms: u64,
}

/// The ticket itself is a credential and is left out.
impl fmt::Debug for RoomTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomTicket")
            .field("ticket", &"[redacted]")
            .field("url", &self.url)
            .field("cert_hashes", &self.cert_hashes)
            .field("ttl_ms", &self.ttl_ms)
            .finish()
    }
}

/// The answer to opening a room: the room, and its creator's ticket in the same JSON object.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpenRoomResponse {
    pub room: ActivityRoom,
    #[serde(flatten)]
    pub ticket: RoomTicket,
}

/// The `protocols` of `GET /server`, as far as activities go.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ActivityProtocolSupport {
    /// The room session versions the server accepts. None from a server without activities.
    #[serde(default)]
    pub activities: Option<Vec<u32>>,
}

impl ActivityProtocolSupport {
    /// Whether the server takes the room session this client speaks.
    pub fn supported(&self) -> bool {
        self.activities
            .as_ref()
            .is_some_and(|versions| versions.contains(&ROOMS_PROTOCOL_VERSION))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn id(n: u64) -> Snowflake {
        Snowflake::from(n)
    }

    #[test]
    fn a_catalogue_entry_carries_the_seated_range() {
        let list: Vec<ActivityCatalogItem> = serde_json::from_str(
            r#"[{"id":"chess","name":"Chess","required_clients":{"min":2,"max":2}},
                {"id":"uno","name":"Uno","required_clients":{"min":2,"max":10}}]"#,
        )
        .unwrap();
        assert_eq!(
            list[1],
            ActivityCatalogItem {
                id: "uno".into(),
                name: "Uno".into(),
                min_clients: 2,
                max_clients: 10
            }
        );
    }

    #[test]
    fn a_room_decodes_with_and_without_its_detail() {
        let text = r#"{"id":"r-1","channel_id":"390949448622014464","activity_id":"chess",
            "creator":"378986376470724608","clients":["378986376470724608"],
            "opened_at":1798094908488,"detail":"Now playing"}"#;
        let room: ActivityRoom = serde_json::from_str(text).unwrap();
        assert_eq!(room.id.as_str(), "r-1");
        assert_eq!(room.channel_id, id(390949448622014464));
        assert_eq!(room.creator, id(378986376470724608));
        assert_eq!(room.clients, [id(378986376470724608)]);
        assert_eq!(room.opened_at, 1798094908488);
        assert_eq!(room.detail.as_deref(), Some("Now playing"));

        let bare: ActivityRoom =
            serde_json::from_str(&text.replace(r#","detail":"Now playing""#, "")).unwrap();
        assert_eq!(bare.detail, None);
    }

    #[test]
    fn the_answer_to_opening_a_room_has_the_ticket_beside_the_room() {
        let mut answer = json!({
            "room": {
                "id": "r1", "channel_id": "5", "activity_id": "uno", "creator": "7",
                "clients": [], "opened_at": 9
            },
            "ticket": "secret",
            "url": "https://rooms.example:9876/rooms/r1",
            "cert_hashes": ["ab".repeat(32), "cd".repeat(32)],
            "ttl_ms": 30000
        });
        let opened: OpenRoomResponse = serde_json::from_value(answer.clone()).unwrap();
        assert_eq!(opened.room.id.as_str(), "r1");
        assert_eq!(opened.ticket.ticket, "secret");
        assert_eq!(
            opened.ticket.url.as_deref(),
            Some("https://rooms.example:9876/rooms/r1")
        );
        assert_eq!(opened.ticket.cert_hashes.len(), 2);
        assert_eq!(opened.ticket.ttl_ms, 30_000);
        assert!(!format!("{opened:?}").contains("secret"));

        // A server without a public room endpoint leaves both out.
        let fields = answer.as_object_mut().unwrap();
        fields.remove("url");
        fields.remove("cert_hashes");
        let opened: OpenRoomResponse = serde_json::from_value(answer).unwrap();
        assert_eq!(opened.ticket.url, None);
        assert!(opened.ticket.cert_hashes.is_empty());
    }

    #[test]
    fn a_card_decodes_open_and_ended() {
        let open: ActivityCard =
            serde_json::from_str(r#"{"room_id":"r1","activity_id":"poker","name":"Poker"}"#)
                .unwrap();
        assert_eq!(open.ended, None);

        let ended: ActivityCard = serde_json::from_str(
            r#"{"room_id":"r1","activity_id":"poker","name":"Poker","ended":{
                "duration_ms":252000,"participants":["7","8"],
                "results":[{"client_id":"7","score":-40},{"client_id":"8","score":40}],
                "summary":"3 hands"}}"#,
        )
        .unwrap();
        let ended = ended.ended.unwrap();
        assert_eq!(ended.duration_ms, 252_000);
        assert_eq!(ended.participants, [id(7), id(8)]);
        assert_eq!(ended.results.unwrap()[0].score, -40);
        assert_eq!(ended.summary.as_deref(), Some("3 hands"));

        let quiet: ActivityCard = serde_json::from_str(
            r#"{"room_id":"r1","activity_id":"uno","name":"Uno",
                "ended":{"duration_ms":1,"participants":[]}}"#,
        )
        .unwrap();
        let quiet = quiet.ended.unwrap();
        assert_eq!((quiet.results, quiet.summary), (None, None));
    }

    #[test]
    fn the_room_events_decode() {
        let update: ActivityRoomUpdate =
            serde_json::from_str(r#"{"room_id":"r1","channel_id":"5","clients":["7"]}"#).unwrap();
        assert_eq!(update.clients, [id(7)]);
        assert_eq!(update.detail, None);
        let closed: ActivityRoomClosed =
            serde_json::from_str(r#"{"room_id":"r1","channel_id":"5"}"#).unwrap();
        assert_eq!(closed.room_id.as_str(), "r1");
    }

    #[test]
    fn activities_are_supported_only_with_the_version_this_client_speaks() {
        let support = |value| {
            serde_json::from_value::<ActivityProtocolSupport>(value)
                .unwrap()
                .supported()
        };
        assert!(support(
            json!({"api": [1], "events": [1], "voice": [1, 2], "activities": [1]})
        ));
        assert!(support(json!({"activities": [1, 2]})));
        assert!(!support(json!({"activities": [2]})));
        assert!(!support(json!({"api": [1]})));
    }
}
