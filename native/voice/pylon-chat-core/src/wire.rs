//! The server's JSON, as far as chat reads it and `pylon_voice_signal::events` does not.

use std::sync::Arc;

use pylon_chat_api::{
    ActivityCard, ActivityProtocolSupport, ActivityRoom, Attachment, AttachmentKind,
    ChannelFileEntry, ChannelId, ClientId, Embed, EmbedMedia, FileId, Message, MessageId,
    MessageKind, Reaction, RegistrationMode, ReplyPreview, ServerLimits, Snowflake,
};
use pylon_voice_signal::events::Client;
use reqwest::Url;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::polls::read_interactable;

pub(crate) fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// A message, in the events and in the answers of the requests.
#[derive(Deserialize)]
pub(crate) struct WireMessage {
    pub id: MessageId,
    channel_id: ChannelId,
    author: ClientId,
    #[serde(default)]
    kind: MessageKind,
    #[serde(default, deserialize_with = "null_as_default")]
    content: String,
    /// Read one by one, so that one that does not read costs only itself.
    #[serde(default, deserialize_with = "null_as_default")]
    embeds: Vec<Value>,
    #[serde(default, deserialize_with = "null_as_default")]
    attachments: Vec<WireAttachment>,
    #[serde(default, deserialize_with = "null_as_default")]
    reactions: Vec<WireReaction>,
    #[serde(default)]
    mention_everyone: bool,
    #[serde(default, deserialize_with = "null_as_default")]
    mentions: Vec<ClientId>,
    #[serde(default)]
    message_reference: Option<WireReference>,
    /// `None` on a reply whose target was deleted.
    #[serde(default)]
    referenced_message: Option<Box<WireMessage>>,
    timestamp: u64,
    #[serde(default)]
    edited_timestamp: Option<u64>,
    #[serde(default)]
    call: Option<WireCall>,
    /// Read apart, so that one that does not read costs only itself.
    #[serde(default)]
    activity: Option<Value>,
    /// Of whatever type: what is in it is read once the type is known.
    #[serde(default)]
    interactable: Option<Value>,
}

#[derive(Deserialize)]
struct WireAttachment {
    id: FileId,
    filename: String,
    #[serde(default)]
    description: Option<String>,
    url: String,
    /// Server-relative, `None` while the file is private.
    #[serde(default)]
    public_url: Option<String>,
    content_type: String,
    size: u64,
}

#[derive(Deserialize)]
struct WireReaction {
    count: u32,
    #[serde(default)]
    me: bool,
    emoji: WireEmoji,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum WireEmoji {
    Basic {
        value: String,
    },
    /// Custom emoji, which the server does not take yet.
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct WireReference {
    message_id: MessageId,
}

#[derive(Deserialize)]
struct WireCall {
    duration_ms: u64,
}

#[derive(Deserialize)]
struct WireEmbed {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    image: Option<WireMedia>,
    #[serde(default)]
    thumbnail: Option<WireMedia>,
    #[serde(default)]
    video: Option<WireMedia>,
}

#[derive(Deserialize)]
struct WireMedia {
    url: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

/// An absolute address of the web.
fn is_web(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// A path of this server's files, also once the dots in it are resolved: anything else that begins
/// with a slash would be a request of ours to whatever the sender named.
fn is_own_file(url: &str) -> bool {
    url.starts_with("/files/")
        && Url::parse("http://server.invalid")
            .and_then(|base| base.join(url))
            .is_ok_and(|url| url.path().starts_with("/files/"))
}

impl WireEmbed {
    fn into_embed(self) -> Embed {
        let media = |media: Option<WireMedia>| {
            media
                .filter(|media| is_web(&media.url) || is_own_file(&media.url))
                .map(|media| EmbedMedia {
                    url: media.url,
                    width: media.width,
                    height: media.height,
                })
        };
        Embed {
            title: self.title,
            description: self.description,
            url: self.url.filter(|url| is_web(url)),
            image: media(self.image),
            thumbnail: media(self.thumbnail),
            video: media(self.video),
        }
    }
}

/// `ReactionAdded` and `ReactionRemoved`.
#[derive(Deserialize)]
pub(crate) struct WireReactionChange {
    pub channel_id: ChannelId,
    pub message_id: MessageId,
    pub user_id: ClientId,
    pub emoji: WireEmoji,
}

/// `MessageDeleted`.
#[derive(Deserialize)]
pub(crate) struct WireMessageDeleted {
    pub channel_id: ChannelId,
    pub id: MessageId,
    #[serde(default)]
    pub last_message_id: Option<MessageId>,
}

/// `TypingStarted`.
#[derive(Deserialize)]
pub(crate) struct WireTyping {
    pub channel_id: ChannelId,
    pub client_id: ClientId,
}

/// One row of `GET /channels/{id}/files`: an attachment, and where and whose it is.
#[derive(Deserialize)]
pub(crate) struct WireFile {
    #[serde(flatten)]
    file: WireAttachment,
    message_id: MessageId,
    uploader: ClientId,
    created_at: u64,
}

/// `ClientBanRemoved`.
#[derive(Deserialize)]
pub(crate) struct WireBanLifted {
    pub client: Client,
}

/// `InteractableUpdated`.
#[derive(Deserialize)]
pub(crate) struct WireInteractableUpdate {
    pub channel_id: ChannelId,
    pub message_id: MessageId,
    pub interactable: Value,
}

/// `InteractableViewerUpdated`.
#[derive(Deserialize)]
pub(crate) struct WireViewerUpdate {
    pub channel_id: ChannelId,
    pub message_id: MessageId,
    pub generation: u64,
    pub state: WireViewerState,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum WireViewerState {
    Poll {
        my_answer_ids: Vec<Snowflake>,
    },
    #[serde(other)]
    Other,
}

/// `ActivityRoomOpened`.
#[derive(Deserialize)]
pub(crate) struct WireRoomOpened {
    pub room: ActivityRoom,
}

/// The users a page of reactors or of voters names.
#[derive(Deserialize)]
pub(crate) struct WireUserIds {
    pub user_ids: Vec<ClientId>,
}

/// A channel, where only which one it is matters.
#[derive(Deserialize)]
pub(crate) struct WireChannelRef {
    pub id: ChannelId,
}

/// A message just posted, where only its channel matters.
#[derive(Deserialize)]
pub(crate) struct WirePosted {
    pub channel_id: ChannelId,
}

impl WireFile {
    pub fn into_entry(self, base: &str) -> ChannelFileEntry {
        ChannelFileEntry {
            file: self.file.into_attachment(base),
            message_id: self.message_id,
            uploader_id: self.uploader,
            uploaded_at_ms: self.created_at,
        }
    }
}

impl WireMessage {
    fn label(&self) -> Option<String> {
        match self.kind {
            MessageKind::Activity => self
                .activity
                .as_ref()
                .and_then(|it| it["name"].as_str())
                .map(str::to_owned),
            // Read before the poll is, so that one this client cannot read still has its words.
            MessageKind::Interactable => self
                .interactable
                .as_ref()
                .and_then(|it| it["question"].as_str())
                .map(str::to_owned),
            _ => None,
        }
    }

    /// `base` is the server's address, which the links that open without an account begin with.
    pub fn into_message(self, base: &str) -> Message {
        let label = self.label();
        let poll = self.interactable.as_ref().and_then(read_interactable);
        let activity = self
            .activity
            .filter(|_| self.kind == MessageKind::Activity)
            .and_then(|card| ActivityCard::deserialize(card).ok());
        let other_interactable = self.kind == MessageKind::Interactable && poll.is_none();
        let referenced = self.referenced_message;
        let reply = self
            .message_reference
            .map(|reference| preview(reference.message_id, referenced));
        Message {
            id: self.id,
            channel_id: self.channel_id,
            author_id: self.author,
            kind: self.kind,
            content: self.content,
            timestamp_ms: self.timestamp,
            edited_timestamp_ms: self.edited_timestamp,
            mentions: self.mentions,
            mention_everyone: self.mention_everyone,
            attachments: self
                .attachments
                .into_iter()
                .map(|file| file.into_attachment(base))
                .collect(),
            embeds: self
                .embeds
                .iter()
                .filter_map(|embed| WireEmbed::deserialize(embed).ok())
                .map(WireEmbed::into_embed)
                .collect(),
            poll: poll.map(Arc::new),
            other_interactable,
            reactions: self
                .reactions
                .into_iter()
                .filter_map(WireReaction::into_reaction)
                .collect(),
            reply,
            call_duration_ms: self.call.map(|call| call.duration_ms),
            activity,
            label,
            missed_call: false,
        }
    }
}

fn preview(message_id: MessageId, message: Option<Box<WireMessage>>) -> ReplyPreview {
    let Some(message) = message else {
        return ReplyPreview {
            message_id,
            author_id: None,
            kind: MessageKind::Default,
            content: String::new(),
            attachment_count: 0,
            has_embeds: false,
            call_duration_ms: None,
            label: None,
            deleted: true,
        };
    };
    let label = message.label();
    ReplyPreview {
        message_id,
        author_id: Some(message.author),
        kind: message.kind,
        content: message.content,
        attachment_count: message.attachments.len(),
        has_embeds: !message.embeds.is_empty(),
        call_duration_ms: message.call.map(|call| call.duration_ms),
        label,
        deleted: false,
    }
}

impl WireAttachment {
    fn into_attachment(self, base: &str) -> Attachment {
        let kind = match self.content_type.split('/').next() {
            Some("image") => AttachmentKind::Image,
            Some("video") => AttachmentKind::Video,
            Some("audio") => AttachmentKind::Audio,
            _ => AttachmentKind::File,
        };
        Attachment {
            id: self.id,
            filename: self.filename,
            content_type: self.content_type,
            size: self.size,
            url: self.url,
            public: self.public_url.is_some(),
            share_url: self.public_url.map(|path| format!("{base}{path}")),
            description: self.description,
            kind,
        }
    }
}

impl WireReaction {
    fn into_reaction(self) -> Option<Reaction> {
        let WireEmoji::Basic { value } = self.emoji else {
            return None;
        };
        Some(Reaction {
            emoji: value,
            count: self.count,
            me: self.me,
            reactors: Vec::new(),
            reactors_loaded: false,
        })
    }
}

/// The limits the client checks. One that is missing, or is no number, is `None`.
pub(crate) fn server_limits(limits: Option<&Value>) -> ServerLimits {
    let numbers = limits.and_then(Value::as_object).map(|limits| {
        limits
            .iter()
            .filter(|(_, limit)| limit.is_u64())
            .map(|(name, limit)| (name.clone(), limit.clone()))
            .collect()
    });
    serde_json::from_value(Value::Object(numbers.unwrap_or_default())).unwrap_or_default()
}

/// What a server says of its activities. One that says nothing, or nothing that reads, has none.
pub(crate) fn activity_support(protocols: Option<Value>) -> ActivityProtocolSupport {
    protocols
        .and_then(|protocols| serde_json::from_value(protocols).ok())
        .unwrap_or_default()
}

pub(crate) fn registration(mode: Option<String>) -> RegistrationMode {
    mode.and_then(|mode| serde_json::from_value(Value::String(mode)).ok())
        .unwrap_or_default()
}
