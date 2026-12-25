use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{ActivityCard, ChannelId, ClientId, FileId, MessageId, Poll};

/// A message's `kind` on the wire. A kind this client does not know is `Unknown`, and the message
/// is still a message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// What somebody wrote. The only kind that can be edited.
    #[default]
    Default,
    /// Written by the server when the first client joins voice in a DM; the author is that client.
    CallStarted,
    /// Written by the server when the last client leaves voice in a DM.
    CallEnded,
    /// A poke from the author to the other one of a 1:1 DM; the text is its optional note.
    Poke,
    /// Written by the server when an activity room opens.
    Activity,
    /// A poll.
    Interactable,
    /// A kind newer than this client.
    #[serde(other)]
    Unknown,
}

/// How a file is shown, by the first part of its content type: `image/`, `video/`, `audio/`, and
/// `File` for every other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    /// A picture, animated ones too.
    Image,
    /// A film.
    Video,
    /// Sound alone.
    Audio,
    /// Anything else, text included.
    File,
}

/// A file on a message. The server does not say how large a picture is in pixels: that is known
/// once its bytes are here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// Names it in the requests that change or delete it.
    pub id: FileId,
    /// The name its uploader gave it.
    pub filename: String,
    /// What the server found in the file's first bytes. The uploader's word counts only for text.
    pub content_type: String,
    /// In bytes.
    pub size: u64,
    /// Server-relative, `/files/...`: needs our session.
    pub url: String,
    /// Absolute, and opens for anybody who has it. Only while the file is public.
    pub share_url: Option<String>,
    /// The uploader's words for it: the alt text.
    pub description: Option<String>,
    /// Whether anybody with the link can open it, without an account.
    pub public: bool,
    /// From `content_type`.
    pub kind: AttachmentKind,
}

/// A link preview. The server passes on what was sent with the message or found at the link,
/// unchecked: an address of any scheme but `http` and `https` is left out, and so is a picture or
/// film that is neither that nor a path on this server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Embed {
    pub title: Option<String>,
    pub description: Option<String>,
    /// Where the preview leads.
    pub url: Option<String>,
    pub image: Option<EmbedMedia>,
    pub thumbnail: Option<EmbedMedia>,
    pub video: Option<EmbedMedia>,
}

/// A picture or film of a link preview.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmbedMedia {
    /// Server-relative, or an absolute `http` or `https` address of somebody else's server.
    pub url: String,
    /// In pixels, when the sender or the link's page named it.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Everybody who reacted to a message with one emoji. Custom emoji are left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    /// The emoji itself, as Unicode text.
    pub emoji: String,
    /// How many they are, us included.
    pub count: u32,
    /// Whether we are among them.
    pub me: bool,
    /// Those known by name. A message from the server names none; they come with
    /// `ReactorsLoaded` and with live reactions.
    pub reactors: Vec<ClientId>,
    /// Whether `reactors` was asked for already. `false` on a message from the server.
    pub reactors_loaded: bool,
}

/// The message a reply answers, as the reply shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyPreview {
    /// Which message; of the same channel as the reply.
    pub message_id: MessageId,
    /// `None` when the message was deleted.
    pub author_id: Option<ClientId>,
    /// `Default` when the message was deleted.
    pub kind: MessageKind,
    /// The text as sent, markdown and mention tokens included.
    pub content: String,
    /// How many files it carries.
    pub attachment_count: usize,
    /// Whether it carries link previews.
    pub has_embeds: bool,
    /// How long the call was, on a `CallEnded`.
    pub call_duration_ms: Option<u64>,
    /// The activity's name on an `Activity`. `None` on every other message, a poll too: the server
    /// leaves the question out of a replied message.
    pub label: Option<String>,
    /// The message is gone; only its id is left, and every other field is empty.
    pub deleted: bool,
}

/// A message as the server has it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Never changes, and gives the message its place among the others.
    pub id: MessageId,
    /// The channel or DM it is in.
    pub channel_id: ChannelId,
    /// May name somebody who is no longer on the server.
    pub author_id: ClientId,
    /// Never changes after the message was sent.
    pub kind: MessageKind,
    /// The text as sent, markdown and mention tokens (`<@id>`, `@everyone`) included.
    pub content: String,
    /// When it was sent, in Unix milliseconds of the server's clock.
    pub timestamp_ms: u64,
    /// When it was last edited. `None`: never.
    pub edited_timestamp_ms: Option<u64>,
    /// The clients it mentions by name, each once.
    pub mentions: Vec<ClientId>,
    /// Whether it mentions everybody who sees the channel.
    pub mention_everyone: bool,
    /// In the order the author gave them.
    pub attachments: Vec<Attachment>,
    /// Its link previews, which may also come later with an update. At most 10.
    pub embeds: Vec<Embed>,
    /// The poll of an `Interactable` that is one.
    pub poll: Option<Arc<Poll>>,
    /// An `Interactable` that is no poll this client can read.
    pub other_interactable: bool,
    /// One entry for each emoji.
    pub reactions: Vec<Reaction>,
    /// `None` when it answers no message.
    pub reply: Option<ReplyPreview>,
    /// How long the call was, on a `CallEnded`.
    pub call_duration_ms: Option<u64>,
    /// The room of an `Activity`: open, or how it went. `None` on every other message, and when
    /// this client cannot read it.
    pub activity: Option<ActivityCard>,
    /// The activity's name on an `Activity`, the poll's question on an `Interactable`. `None` on
    /// every other message.
    pub label: Option<String>,
    /// On a `CallStarted`: we did not answer that call. The server does not record it, so it is
    /// `false` on every message that comes from the core; whoever saw the ring end sets it.
    pub missed_call: bool,
}

/// How far we have read a channel, on all our devices together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadState {
    /// Which channel.
    pub channel_id: ChannelId,
    /// `None`: never read.
    pub last_acknowledged_message_id: Option<MessageId>,
}
