//! How far each channel has been read and where each channel ends, from which everything unread
//! follows.

use std::collections::BTreeMap;

use pylon_chat_api::{ChannelId, MessageId};

/// A message id's place among all others: the larger the number, the newer the message.
/// `Snowflake`'s own order is that of its text, which puts "9" after "10". Digits beyond `u64`,
/// which no server writes, count as newest.
pub(super) fn age(id: &MessageId) -> u64 {
    id.as_u64().unwrap_or(u64::MAX)
}

/// Whether `id` is a newer message than `than`.
pub fn is_newer_id(id: &MessageId, than: &MessageId) -> bool {
    age(id) > age(than)
}

/// The newer of two message ids. `None` is a channel without messages.
pub fn newer_message_id(a: Option<&MessageId>, b: Option<&MessageId>) -> Option<MessageId> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if is_newer_id(b, a) { b } else { a }.clone()),
        (a, b) => a.or(b).cloned(),
    }
}

/// Whether a channel holds a message newer than the one we last acknowledged.
pub fn is_channel_unread(
    last_message: Option<&MessageId>,
    acknowledged: Option<&MessageId>,
) -> bool {
    match (last_message, acknowledged) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(last), Some(acknowledged)) => is_newer_id(last, acknowledged),
    }
}

/// Every channel's read cursor, newest message and unread mentions of us.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursors {
    pub(super) read_states: BTreeMap<ChannelId, Option<MessageId>>,
    pub(super) last_message: BTreeMap<ChannelId, Option<MessageId>>,
    /// The messages that mentioned us and are not read, the oldest first.
    pub(super) mentions: BTreeMap<ChannelId, Vec<MessageId>>,
}

impl Cursors {
    /// How far we have read a channel. `None`: never.
    pub fn read_state(&self, channel: &ChannelId) -> Option<&MessageId> {
        self.read_states.get(channel)?.as_ref()
    }

    /// A channel's newest message. `None`: it has none, or we have not heard of it.
    pub fn last_message(&self, channel: &ChannelId) -> Option<&MessageId> {
        self.last_message.get(channel)?.as_ref()
    }

    /// The newest unread message that mentions us in a channel, as seen in this session.
    pub fn last_mention(&self, channel: &ChannelId) -> Option<&MessageId> {
        self.mentions.get(channel)?.last()
    }

    /// How many messages that mention us arrived in a channel in this session and are not read.
    pub fn unread_mentions(&self, channel: &ChannelId) -> usize {
        self.mentions.get(channel).map_or(0, Vec::len)
    }

    /// Forgets the mentions of a channel we have read past.
    fn drop_read_mentions(&mut self, channel: &ChannelId) {
        let read = self.read_states.get(channel).and_then(Option::as_ref);
        if let Some(mentions) = self.mentions.get_mut(channel) {
            mentions.retain(|mention| is_channel_unread(Some(mention), read));
        }
    }

    /// Whether a channel holds something we have not read.
    pub fn is_unread(&self, channel: &ChannelId) -> bool {
        is_channel_unread(self.last_message(channel), self.read_state(channel))
    }

    /// The server's snapshot: both maps replace what was held.
    pub fn ready(
        &mut self,
        read_states: BTreeMap<ChannelId, Option<MessageId>>,
        last_message: BTreeMap<ChannelId, Option<MessageId>>,
    ) {
        self.read_states = read_states;
        self.last_message = last_message;
        for channel in self.mentions.keys().cloned().collect::<Vec<_>>() {
            self.drop_read_mentions(&channel);
        }
    }

    /// A channel was made or changed. Its events are applied as they are sent, so this decides
    /// even when the id is older than the one held.
    pub fn channel_updated(&mut self, channel: ChannelId, last_message: Option<MessageId>) {
        self.last_message.insert(channel, last_message);
    }

    /// A new message only moves the newest id forward, whatever order two sends arrive in.
    pub fn created(&mut self, channel: ChannelId, message: &MessageId) {
        let newest = newer_message_id(self.last_message(&channel), Some(message));
        self.last_message.insert(channel, newest);
    }

    /// A message is gone. `last_message` is the channel's newest as the server now has it, which
    /// may be older than before, or nothing.
    pub fn deleted(
        &mut self,
        channel: ChannelId,
        message: &MessageId,
        last_message: Option<MessageId>,
    ) {
        if let Some(mentions) = self.mentions.get_mut(&channel) {
            mentions.retain(|mention| mention != message);
        }
        self.last_message.insert(channel, last_message);
    }

    /// We read a channel, here or on another device.
    pub fn read(&mut self, channel: ChannelId, acknowledged: Option<MessageId>) {
        self.read_states.insert(channel.clone(), acknowledged);
        self.drop_read_mentions(&channel);
    }

    /// Somebody else's message mentioned us.
    pub fn mentioned(&mut self, channel: ChannelId, message: &MessageId) {
        if !is_channel_unread(Some(message), self.read_state(&channel)) {
            return;
        }
        let mentions = self.mentions.entry(channel).or_default();
        if let Err(at) = mentions.binary_search_by_key(&age(message), age) {
            mentions.insert(at, message.clone());
        }
    }

    pub(super) fn forget(&mut self, channel: &ChannelId) {
        self.read_states.remove(channel);
        self.last_message.remove(channel);
        self.mentions.remove(channel);
    }
}

/// How many conversations wait for us: unread DMs, and unread server channels with an unread
/// mention. Conversations rather than messages, since the server keeps no message counts. Each
/// channel comes with whether it is a DM.
pub fn waiting_count<'a>(
    channels: impl IntoIterator<Item = (&'a ChannelId, bool)>,
    cursors: &Cursors,
) -> usize {
    channels
        .into_iter()
        .filter(|(channel, dm)| {
            if !cursors.is_unread(channel) {
                return false;
            }
            *dm || cursors.unread_mentions(channel) > 0
        })
        .count()
}
