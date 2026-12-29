//! What a tab shows, and the ids of tabs and panes.

use std::fmt;

use pylon_call_api::{ChannelId, ClientId, Snowflake};
use pylon_chat_api::RoomId;
use serde::de::{self, Deserializer};
use serde::ser::{SerializeStruct, Serializer};
use serde::{Deserialize, Serialize};

/// A tab's id, unique within one layout until it is reset or restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabId(pub u64);

/// A pane's id, unique within one layout until it is reset or restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(pub u64);

/// The kinds of tab there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TabKind {
    Chat,
    Streams,
    Profile,
    Files,
    ServerTraffic,
    ChannelDetails,
    ServerSummary,
    Bans,
    ServerSettings,
    ConnectionInfo,
    Activity,
}

impl TabKind {
    pub const ALL: [Self; 11] = [
        Self::Chat,
        Self::Streams,
        Self::Profile,
        Self::Files,
        Self::ServerTraffic,
        Self::ChannelDetails,
        Self::ServerSummary,
        Self::Bans,
        Self::ServerSettings,
        Self::ConnectionInfo,
        Self::Activity,
    ];

    /// The name the saved layout writes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Streams => "streams",
            Self::Profile => "profile",
            Self::Files => "files",
            Self::ServerTraffic => "server-traffic",
            Self::ChannelDetails => "channel-details",
            Self::ServerSummary => "server-summary",
            Self::Bans => "bans",
            Self::ServerSettings => "server-admin",
            Self::ConnectionInfo => "connection-info",
            Self::Activity => "activity",
        }
    }

    /// `None` for a name no kind has.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// A tab's content. Two tabs show the same content when these are equal.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Content {
    /// The messages of a channel, direct or not.
    Chat(ChannelId),
    /// The video stage of the call in this channel. Only the connected group holds one.
    Streams(ChannelId),
    Profile(ClientId),
    /// The files of a channel.
    Files(ChannelId),
    ServerTraffic,
    /// The name, description, limit, icon and rights of a channel.
    ChannelDetails(ChannelId),
    ServerSummary,
    /// Who is banned.
    Bans,
    /// Registration and invites.
    ServerSettings,
    /// What the call's streams are doing.
    ConnectionInfo,
    /// An activity room we are in. The tab is our place in it: a room has one tab at most, always
    /// pinned, which is neither saved nor remembered once it is closed.
    Activity(RoomId),
}

impl Content {
    pub fn kind(&self) -> TabKind {
        match self {
            Self::Chat(_) => TabKind::Chat,
            Self::Streams(_) => TabKind::Streams,
            Self::Profile(_) => TabKind::Profile,
            Self::Files(_) => TabKind::Files,
            Self::ServerTraffic => TabKind::ServerTraffic,
            Self::ChannelDetails(_) => TabKind::ChannelDetails,
            Self::ServerSummary => TabKind::ServerSummary,
            Self::Bans => TabKind::Bans,
            Self::ServerSettings => TabKind::ServerSettings,
            Self::ConnectionInfo => TabKind::ConnectionInfo,
            Self::Activity(_) => TabKind::Activity,
        }
    }

    /// The channel or client the tab is about; a tab about the server, the
    /// call or an activity has none.
    pub fn subject(&self) -> Option<&Snowflake> {
        match self {
            Self::Chat(id)
            | Self::Streams(id)
            | Self::Profile(id)
            | Self::Files(id)
            | Self::ChannelDetails(id) => Some(id),
            Self::ServerTraffic
            | Self::ServerSummary
            | Self::Bans
            | Self::ServerSettings
            | Self::ConnectionInfo
            | Self::Activity(_) => None,
        }
    }

    /// Whether what the tab is about is still there: a channel that is neither deleted nor hidden
    /// from us, a client who has not left. An activity's tab goes with our place in its room, which
    /// is not known here.
    pub fn subject_exists(
        &self,
        channel: impl Fn(&ChannelId) -> bool,
        client: impl Fn(&ClientId) -> bool,
    ) -> bool {
        match self {
            Self::Chat(id) | Self::Streams(id) | Self::Files(id) | Self::ChannelDetails(id) => {
                channel(id)
            }
            Self::Profile(id) => client(id),
            Self::ServerTraffic
            | Self::ServerSummary
            | Self::Bans
            | Self::ServerSettings
            | Self::ConnectionInfo
            | Self::Activity(_) => true,
        }
    }

    /// What sets it apart from others of its kind.
    fn reference(&self) -> Option<&str> {
        match self {
            Self::Activity(room) => Some(room.as_str()),
            other => other.subject().map(Snowflake::as_str),
        }
    }

    fn from_parts(kind: TabKind, subject: Option<Snowflake>) -> Option<Self> {
        Some(match kind {
            TabKind::Chat => Self::Chat(subject?),
            TabKind::Streams => Self::Streams(subject?),
            TabKind::Profile => Self::Profile(subject?),
            TabKind::Files => Self::Files(subject?),
            TabKind::ServerTraffic => Self::ServerTraffic,
            TabKind::ChannelDetails => Self::ChannelDetails(subject?),
            TabKind::ServerSummary => Self::ServerSummary,
            TabKind::Bans => Self::Bans,
            TabKind::ServerSettings => Self::ServerSettings,
            TabKind::ConnectionInfo => Self::ConnectionInfo,
            // Reading one back would claim a place in a room that we do not have.
            TabKind::Activity => return None,
        })
    }
}

/// "kind:subject", with nothing after the colon where there is no subject: a stable key for the
/// view of a tab.
impl fmt::Display for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", self.kind().name())?;
        match self.reference() {
            Some(reference) => f.write_str(reference),
            None => Ok(()),
        }
    }
}

impl Serialize for Content {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut tab = serializer.serialize_struct("Content", 2)?;
        tab.serialize_field("kind", self.kind().name())?;
        tab.serialize_field("ref", &self.reference())?;
        tab.end()
    }
}

/// Fails for a kind there is none of, and for a kind that needs a subject and has none.
impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Written {
            kind: String,
            #[serde(rename = "ref", default)]
            subject: Option<Snowflake>,
        }
        let written = Written::deserialize(deserializer)?;
        TabKind::from_name(&written.kind)
            .and_then(|kind| Self::from_parts(kind, written.subject))
            .ok_or_else(|| de::Error::custom("no such tab"))
    }
}

/// One tab of a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    pub id: TabId,
    pub content: Content,
    /// An unpinned tab is its pane's preview: the next thing opened takes its place, and it
    /// closes when another tab of the pane comes to the front.
    pub pinned: bool,
}
