//! Messages and ids for the tests.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, ClientId, Message, MessageId, MessageKind, Reaction};

/// An id from a number.
pub fn id(n: u64) -> MessageId {
    MessageId::from(n)
}

/// Channel `n`; the tests name the first two `a` and `b`.
pub fn chan(n: u64) -> ChannelId {
    ChannelId::from(n)
}

pub fn a() -> ChannelId {
    chan(1)
}

pub fn b() -> ChannelId {
    chan(2)
}

pub fn client(n: u64) -> ClientId {
    ClientId::from(n)
}

pub fn msg(channel: &ChannelId, n: u64) -> Message {
    Message {
        id: id(n),
        channel_id: channel.clone(),
        author_id: client(2),
        kind: MessageKind::Default,
        content: format!("m{n}"),
        timestamp_ms: n,
        edited_timestamp_ms: None,
        mentions: Vec::new(),
        mention_everyone: false,
        attachments: Vec::new(),
        embeds: Vec::new(),
        poll: None,
        other_interactable: false,
        reactions: Vec::new(),
        reply: None,
        call_duration_ms: None,
        activity: None,
        label: None,
        missed_call: false,
    }
}

pub fn by(channel: &ChannelId, n: u64, author: u64) -> Message {
    Message {
        author_id: client(author),
        ..msg(channel, n)
    }
}

/// Rows `from`..=`to` of a channel, oldest first.
pub fn rows(channel: &ChannelId, from: u64, to: u64) -> Vec<Message> {
    (from..=to).map(|n| msg(channel, n)).collect()
}

/// A page as the server sends it: newest first.
pub fn page(channel: &ChannelId, from: u64, to: u64) -> Vec<Message> {
    let mut page = rows(channel, from, to);
    page.reverse();
    page
}

pub fn ids(messages: &[Message]) -> Vec<u64> {
    messages
        .iter()
        .map(|m| m.id.as_u64().unwrap_or_default())
        .collect()
}

pub fn range(from: u64, to: u64) -> Vec<u64> {
    (from..=to).collect()
}

pub fn chip(emoji: &str, count: u32, me: bool, reactors: &[u64]) -> Reaction {
    Reaction {
        emoji: emoji.to_owned(),
        count,
        me,
        reactors: reactors.iter().map(|n| client(*n)).collect(),
        reactors_loaded: false,
    }
}

pub fn set(channels: &[ChannelId]) -> BTreeSet<ChannelId> {
    channels.iter().cloned().collect()
}

pub fn cursor_map(entries: &[(ChannelId, Option<u64>)]) -> BTreeMap<ChannelId, Option<MessageId>> {
    entries
        .iter()
        .map(|(channel, n)| (channel.clone(), n.map(id)))
        .collect()
}
