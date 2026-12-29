//! What is done to messages and channels that are there already.

use pylon_chat_api::{ChannelId, ChatEvent, MessageId, RequestError};
use reqwest::Method;
use serde::de::IgnoredAny;
use serde_json::json;

use crate::{
    order::Turn,
    request::encoded,
    session::{Posted, Session},
    wire::WireUserIds,
};

/// How many of those who reacted are named.
const REACTORS: usize = 9;

/// One message: its channel and its id.
pub(crate) type MessageKey = (ChannelId, MessageId);

/// One reaction of ours: the channel, the message and the emoji.
pub(crate) type ReactionKey = (ChannelId, MessageId, String);

impl Session {
    /// The edits of one message go out one at a time, so that the last one saved is what it says.
    pub fn edit(&mut self, req_id: u64, channel: ChannelId, message: MessageId, content: String) {
        let key = (channel, message);
        if let Some((req_id, content)) = self.edits.join(&key, (req_id, content)) {
            self.send_edit(key, req_id, content);
        }
    }

    pub fn edit_answered(&mut self, key: MessageKey) {
        if let Some((req_id, content)) = self.edits.over(&key) {
            self.send_edit(key, req_id, content);
        }
    }

    fn send_edit(&mut self, key: MessageKey, req_id: u64, content: String) {
        let turn = Turn::new(self.post.clone(), Posted::EditOver(key.clone()));
        let (channel, message) = key;
        self.ask(
            Method::PATCH,
            format!("/channels/{channel}/messages/{message}"),
            Some(json!({ "content": content })),
            move |result: Result<IgnoredAny, _>| {
                drop(turn);
                result.err().map(|error| ChatEvent::EditFailed {
                    req_id,
                    channel,
                    error,
                })
            },
        );
    }

    pub fn delete(&mut self, req_id: u64, channel: ChannelId, message: MessageId) {
        self.ask(
            Method::DELETE,
            format!("/channels/{channel}/messages/{message}"),
            None,
            move |result: Result<IgnoredAny, _>| {
                result.err().map(|error| ChatEvent::DeleteFailed {
                    req_id,
                    channel,
                    error,
                })
            },
        );
    }

    /// The toggles of one reaction go out one at a time, so that the last one asked for is what
    /// stays.
    pub fn react(&mut self, channel: ChannelId, message_id: MessageId, emoji: String, add: bool) {
        let key = (channel, message_id, emoji);
        if let Some(add) = self.reactions.join(&key, add) {
            self.send_reaction(key, add);
        }
    }

    pub fn reaction_answered(&mut self, key: ReactionKey) {
        if let Some(add) = self.reactions.over(&key) {
            self.send_reaction(key, add);
        }
    }

    fn send_reaction(&mut self, key: ReactionKey, add: bool) {
        let turn = Turn::new(self.post.clone(), Posted::ReactionOver(key.clone()));
        let (channel, message_id, emoji) = key;
        let method = if add { Method::PUT } else { Method::DELETE };
        let path = format!(
            "/channels/{channel}/messages/{message_id}/reactions/{}",
            encoded(&emoji)
        );
        self.ask(method, path, None, move |result: Result<IgnoredAny, _>| {
            drop(turn);
            result.err().map(|error| ChatEvent::ReactionFailed {
                channel,
                message_id,
                emoji,
                added: add,
                error,
            })
        });
    }

    pub fn reactors(
        &mut self,
        channel: ChannelId,
        message_id: MessageId,
        emoji: String,
        expected_count: u32,
    ) {
        let path = format!(
            "/channels/{channel}/messages/{message_id}/reactions/{}?limit={REACTORS}",
            encoded(&emoji)
        );
        self.ask(
            Method::GET,
            path,
            None,
            move |result: Result<WireUserIds, _>| {
                [ChatEvent::ReactorsLoaded {
                    channel,
                    message_id,
                    emoji,
                    expected_count,
                    result: result.map(|users| users.user_ids),
                }]
            },
        );
    }

    /// One acknowledgement of a channel is out at a time. Of those asked for meanwhile only the
    /// newest follows it: it would overtake the others.
    pub fn acknowledge(&mut self, channel: ChannelId, last_message_id: Option<MessageId>) {
        self.lost_reads.remove(&channel);
        if let Some(last) = self.reads.replace(&channel, last_message_id) {
            self.send_acknowledgement(channel, last);
        }
    }

    pub fn acknowledgement_answered(&mut self, channel: ChannelId) {
        if let Some(last) = self.reads.over(&channel) {
            self.send_acknowledgement(channel, last);
        }
    }

    /// An acknowledgement got no answer. It is kept, unless a newer one of its channel waits.
    pub fn acknowledgement_lost(&mut self, channel: ChannelId, last: Option<MessageId>) {
        if !self.reads.any_waits(&channel) {
            self.lost_reads.insert(channel, last);
        }
    }

    /// The event socket is connected again: what could not be acknowledged is asked for once more.
    pub fn acknowledge_lost(&mut self) {
        for (channel, last) in std::mem::take(&mut self.lost_reads) {
            self.acknowledge(channel, last);
        }
    }

    fn send_acknowledgement(&mut self, channel: ChannelId, last_message_id: Option<MessageId>) {
        let turn = Turn::new(self.post.clone(), Posted::ReadOver(channel.clone()));
        let post = self.post.clone();
        self.ask(
            Method::PUT,
            format!("/channels/{channel}/read-state"),
            Some(json!({ "last_acknowledged_message_id": last_message_id })),
            move |result: Result<IgnoredAny, _>| {
                if let Err(RequestError::NoAnswer(_)) = result {
                    post.post(Posted::ReadLost(channel, last_message_id));
                }
                drop(turn);
                None
            },
        );
    }

    pub fn typing(&mut self, channel: ChannelId) {
        self.ask(
            Method::POST,
            format!("/channels/{channel}/typing"),
            None,
            |_: Result<IgnoredAny, _>| None,
        );
    }
}
