//! Which event raises which desktop notification, with its key, words and click target. The gate
//! is applied afterwards.

use std::collections::{BTreeSet, VecDeque};

use pylon_call_api::{ChannelInfo, ChannelKind, Cue, Directory, NotificationRow};
use pylon_chat_api::{
    ChannelId, ClientId, Message, MessageId, MessageKind, NotificationSpec, NotificationTarget,
};
use pylon_markdown::{
    CONNECTION_LOST_TITLE, PREVIEW_MAX, call_body, call_title, channel_join_title, clip_text,
    connection_lost_body, dm_title, mention_title, message_preview, poke_title, removed_title,
    stream_started_title,
};

use super::dm::{dm_display_name, dm_others};

/// Older than this, a message is a replay (a resume or a reload of history), not news.
pub const MESSAGE_FRESH_MS: u64 = 60_000;
/// A poke further than this from now stays quiet.
pub const POKE_FRESH_MS: u64 = 5_000;
/// How many messages are remembered as already told of.
pub const NOTIFIED_MAX: usize = 200;
/// How many channels' newest poll is remembered.
pub const LAST_POLLS_MAX: usize = 8;

pub const CONNECTION_KEY: &str = "server:connection";
pub const REMOVED_KEY: &str = "server:removed";
pub const JOINED_KEY: &str = "channel-join";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopupTarget {
    pub channel: ChannelId,
    pub is_dm: bool,
}

/// A notification before the gate: the row whose rules it goes by, and what it would say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    pub row: NotificationRow,
    pub key: String,
    pub title: String,
    pub body: String,
    pub target: Option<PopupTarget>,
}

impl Popup {
    pub fn into_spec(self, server: &str) -> NotificationSpec {
        NotificationSpec {
            key: self.key,
            title: self.title,
            body: self.body,
            target: self.target.map(|target| NotificationTarget {
                server: server.to_owned(),
                channel_id: target.channel,
                is_dm: target.is_dm,
            }),
            force: false,
        }
    }
}

/// A message's kind, with what its notification says beyond the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrivalKind<'a> {
    Default,
    Poke,
    Activity {
        name: Option<&'a str>,
    },
    Poll {
        question: Option<&'a str>,
    },
    /// The ring tells of a call, so these raise no notification and no sound.
    CallStarted,
    CallEnded,
    /// A kind this program does not know.
    Other,
}

/// A new message, as far as telling of it goes.
#[derive(Debug, Clone, Copy)]
pub struct Arrival<'a> {
    pub id: Option<&'a MessageId>,
    pub channel: &'a ChannelId,
    pub author: &'a ClientId,
    pub kind: ArrivalKind<'a>,
    pub content: &'a str,
    pub mentions: &'a [ClientId],
    pub mention_everyone: bool,
    pub attachments: usize,
    /// By the server's clock.
    pub timestamp_ms: Option<u64>,
}

impl<'a> From<&'a Message> for Arrival<'a> {
    fn from(message: &'a Message) -> Self {
        let label = message.label.as_deref();
        Self {
            id: Some(&message.id),
            channel: &message.channel_id,
            author: &message.author_id,
            kind: match message.kind {
                MessageKind::Default => ArrivalKind::Default,
                MessageKind::Poke => ArrivalKind::Poke,
                MessageKind::Activity => ArrivalKind::Activity { name: label },
                MessageKind::Interactable => ArrivalKind::Poll { question: label },
                MessageKind::CallStarted => ArrivalKind::CallStarted,
                MessageKind::CallEnded => ArrivalKind::CallEnded,
                MessageKind::Unknown => ArrivalKind::Other,
            },
            content: &message.content,
            mentions: &message.mentions,
            mention_everyone: message.mention_everyone,
            attachments: message.attachments.len(),
            timestamp_ms: Some(message.timestamp_ms),
        }
    }
}

impl Arrival<'_> {
    /// Whether it names us, or everybody.
    pub fn mentions_us(&self, me: &ClientId) -> bool {
        self.mention_everyone || self.mentions.contains(me)
    }
}

/// The messages already told of, the newest last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifiedIds(VecDeque<MessageId>);

impl NotifiedIds {
    pub fn contains(&self, id: &MessageId) -> bool {
        self.0.contains(id)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds `id` as the newest; past [`NOTIFIED_MAX`] the oldest go.
    pub fn remember(&mut self, id: Option<&MessageId>) {
        let Some(id) = id else { return };
        self.0.retain(|held| held != id);
        self.0.push_back(id.clone());
        while self.0.len() > NOTIFIED_MAX {
            self.0.pop_front();
        }
    }
}

/// The newest poll of each channel lately. The text sent with a poll comes right after it as a
/// message of its own, by the same author at the same time, and is not news a second time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollMemory(VecDeque<(ChannelId, MessageId, ClientId, Option<u64>)>);

impl PollMemory {
    /// Takes note of a message that arrived, and says whether it is the text that came with a
    /// poll.
    pub fn note(&mut self, arrival: &Arrival<'_>) -> bool {
        let comment = arrival.kind == ArrivalKind::Default
            && self.0.iter().any(|(channel, id, author, at)| {
                channel == arrival.channel
                    && Some(id) != arrival.id
                    && author == arrival.author
                    && *at == arrival.timestamp_ms
            });
        if let (ArrivalKind::Poll { .. }, Some(id)) = (arrival.kind, arrival.id) {
            self.0.retain(|(channel, ..)| channel != arrival.channel);
            self.0.push_back((
                arrival.channel.clone(),
                id.clone(),
                arrival.author.clone(),
                arrival.timestamp_ms,
            ));
            while self.0.len() > LAST_POLLS_MAX {
                self.0.pop_front();
            }
        }
        comment
    }
}

/// What is known about the message's channel and people.
#[derive(Debug, Clone, Copy)]
pub struct PopupContext<'a> {
    /// `None` before we know who we are: nothing pops up.
    pub me: Option<&'a ClientId>,
    pub directory: &'a Directory,
    /// The server's time now.
    pub now_ms: u64,
    pub notified: &'a NotifiedIds,
}

fn name_of<'a>(directory: &'a Directory, client: &ClientId) -> &'a str {
    directory
        .clients
        .get(client)
        .map_or("", |client| client.name.as_str())
}

fn channel_of<'a>(directory: &'a Directory, id: &ChannelId) -> Option<&'a ChannelInfo> {
    directory.channels.iter().find(|channel| channel.id == *id)
}

/// A group DM (more than one other participant) by the others' names. `None` for a DM of two and
/// for anything else.
pub fn group_dm_name(
    channel: Option<&ChannelInfo>,
    me: Option<&ClientId>,
    directory: &Directory,
) -> Option<String> {
    let channel = channel.filter(|c| c.kind == ChannelKind::Direct)?;
    (dm_others(channel, me).len() > 1).then(|| dm_display_name(channel, me, directory))
}

/// The notification a new message raises, if any. Nothing of ours, of a call, older than
/// [`MESSAGE_FRESH_MS`] or told of already. A poke pops up within [`POKE_FRESH_MS`], even from a
/// channel not yet known. A DM gives the DM's notification only, even when it names us. In a
/// server channel only what names us or everybody does.
pub fn message_popup(arrival: &Arrival<'_>, at: &PopupContext<'_>) -> Option<Popup> {
    let me = at.me?;
    let of_a_call = matches!(
        arrival.kind,
        ArrivalKind::CallStarted | ArrivalKind::CallEnded
    );
    if arrival.author == me || of_a_call {
        return None;
    }
    let sent_at = arrival.timestamp_ms?;
    if at.now_ms.saturating_sub(sent_at) > MESSAGE_FRESH_MS
        || arrival.id.is_some_and(|id| at.notified.contains(id))
    {
        return None;
    }

    let author = name_of(at.directory, arrival.author);
    let preview = || match arrival.kind {
        ArrivalKind::Poll { question } => {
            let question = question
                .map(|q| q.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|q| !q.is_empty());
            match question {
                Some(question) => clip_text(&format!("Poll: {question}"), PREVIEW_MAX),
                None => "Poll".to_owned(),
            }
        }
        _ => message_preview(arrival.content, arrival.attachments, PREVIEW_MAX, |id| {
            let client = at.directory.clients.get(&ClientId::parse(id)?)?;
            Some(client.name.clone())
        }),
    };
    let popup = |row, kind: &str, title, body, is_dm| Popup {
        row,
        key: format!("{kind}:{}", arrival.channel),
        title,
        body,
        target: Some(PopupTarget {
            channel: arrival.channel.clone(),
            is_dm,
        }),
    };

    if arrival.kind == ArrivalKind::Poke {
        return (at.now_ms.abs_diff(sent_at) <= POKE_FRESH_MS).then(|| {
            let row = NotificationRow::Sound(Cue::Poked);
            popup(row, "poke", poke_title(author), preview(), true)
        });
    }
    if arrival.kind == ArrivalKind::Other {
        return None;
    }
    let channel = channel_of(at.directory, arrival.channel)?;

    if channel.kind == ChannelKind::Direct {
        let group = group_dm_name(Some(channel), at.me, at.directory).unwrap_or_default();
        let body = match arrival.kind {
            ArrivalKind::Activity { name } => format!(
                "{} started {}",
                if author.is_empty() { "Someone" } else { author },
                name.unwrap_or_default()
            ),
            _ => preview(),
        };
        let title = dm_title(author, &group);
        return Some(popup(
            NotificationRow::DirectMessage,
            "dm",
            title,
            body,
            true,
        ));
    }

    if !arrival.mentions_us(me) {
        return None;
    }
    let title = mention_title(author, &channel.name, !arrival.mentions.contains(me));
    Some(popup(
        NotificationRow::Mention,
        "mention",
        title,
        preview(),
        false,
    ))
}

/// The keys of the notifications that reading a channel takes away.
pub fn channel_popup_keys(channel: &ChannelId) -> [String; 3] {
    ["dm", "mention", "poke"].map(|kind| format!("{kind}:{channel}"))
}

/// The chats on screen, to tell which have just been read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShownChats(BTreeSet<ChannelId>);

impl ShownChats {
    /// The chats on screen changed: the keys to close, for those that came on.
    pub fn shown(&mut self, visible: &BTreeSet<ChannelId>) -> Vec<String> {
        let keys = visible
            .difference(&self.0)
            .flat_map(channel_popup_keys)
            .collect();
        self.0 = visible.clone();
        keys
    }

    /// The window gained the focus: the keys of every chat on screen.
    pub fn focused(&self) -> Vec<String> {
        self.0.iter().flat_map(channel_popup_keys).collect()
    }
}

pub fn call_popup_key(channel: &ChannelId) -> String {
    format!("call:{channel}")
}

/// A ring that has just arrived. It goes when the ring ends.
pub fn call_popup(
    channel: &ChannelId,
    caller: &ClientId,
    me: Option<&ClientId>,
    directory: &Directory,
) -> Popup {
    let group = group_dm_name(channel_of(directory, channel), me, directory).unwrap_or_default();
    Popup {
        row: NotificationRow::Sound(Cue::IncomingCall),
        key: call_popup_key(channel),
        title: call_title(name_of(directory, caller)),
        body: call_body(&group),
        target: Some(PopupTarget {
            channel: channel.clone(),
            is_dm: true,
        }),
    }
}

/// The link to the server dropped: once for each drop. Its key is closed when the link is back.
pub fn connection_lost_popup(server_name: &str) -> Popup {
    Popup {
        row: NotificationRow::Sound(Cue::ConnectionLost),
        key: CONNECTION_KEY.to_owned(),
        title: CONNECTION_LOST_TITLE.to_owned(),
        body: connection_lost_body(server_name),
        target: None,
    }
}

/// We were kicked or banned from the server.
pub fn removed_popup(server_name: &str, banned: bool) -> Popup {
    let cue = if banned {
        Cue::YouWereBanned
    } else {
        Cue::YouKickedServer
    };
    Popup {
        row: NotificationRow::Sound(cue),
        key: REMOVED_KEY.to_owned(),
        title: removed_title(server_name, banned),
        body: String::new(),
        target: None,
    }
}

/// Somebody else entered the voice channel we are in.
pub fn joined_channel_popup(name: &str, channel_name: &str) -> Popup {
    Popup {
        row: NotificationRow::Sound(Cue::SomeoneJoined),
        key: JOINED_KEY.to_owned(),
        title: channel_join_title(name, channel_name),
        body: String::new(),
        target: None,
    }
}

/// Somebody else started a stream in our channel. One for each person.
pub fn stream_popup(client: &ClientId, name: &str) -> Popup {
    Popup {
        row: NotificationRow::Sound(Cue::StreamStarted),
        key: format!("stream:{client}"),
        title: stream_started_title(name),
        body: String::new(),
        target: None,
    }
}

/// What a click on a notification opens: only what came from the server we are connected to.
/// `None` brings the window forward and no more.
pub fn click_destination(
    target: Option<&NotificationTarget>,
    connected: Option<&str>,
) -> Option<PopupTarget> {
    let target = target.filter(|t| connected == Some(t.server.as_str()))?;
    Some(PopupTarget {
        channel: target.channel_id.clone(),
        is_dm: target.is_dm,
    })
}
