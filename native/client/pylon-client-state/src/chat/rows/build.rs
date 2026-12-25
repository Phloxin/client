//! A channel's window as rows.

use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use jiff::civil::Date;
use pylon_chat_api::{
    ChannelId, ClientId, Message, MessageId, MessageKind, Reaction, ReplyPreview,
};

use super::RowContext;
use super::line::{Line, OriginalLines, collapse_spaces, shown_part};
use super::poll::PollRow;
use super::time::{day_label, hour_minute, local, long_date};
use crate::chat::messages::{ChatMessages, Edge, LoadKind, Window};
use crate::embeds::{EmbedRow, embed_rows};

/// Messages of one author closer together than this share a header.
pub const GROUP_WINDOW_MS: u64 = 7 * 60 * 1000;

const UNSUPPORTED: &str = "Unable to display this message type";

/// Which row this is, for as long as it is in the list. No two rows of a list share one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowId {
    /// The channel's beginning, above its first message.
    Beginning,
    /// Alone in the list: the first page is on its way, or failed.
    FirstLoad,
    /// The upper end of what is loaded, where the channel goes on.
    Older,
    /// The lower end, short of the present.
    Newer,
    /// A day line. `again` is 0 except where the clocks went back over midnight and a day comes
    /// a second time.
    Day {
        date: Date,
        again: u32,
    },
    /// The line above the first unread message.
    New,
    Message(MessageId),
}

impl RowId {
    /// The end a load row is about, to ask for it again.
    pub fn edge(&self) -> Option<Edge> {
        match self {
            Self::FirstLoad => Some(Edge::Latest),
            Self::Older => Some(Edge::Older),
            Self::Newer => Some(Edge::Newer),
            _ => None,
        }
    }
}

/// A name for the row's element, as unique as the id.
impl fmt::Display for RowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Beginning => f.write_str("beginning"),
            Self::FirstLoad => f.write_str("first-load"),
            Self::Older => f.write_str("older"),
            Self::Newer => f.write_str("newer"),
            Self::Day { date, again: 0 } => write!(f, "day-{date}"),
            Self::Day { date, again } => write!(f, "day-{date}-{again}"),
            Self::New => f.write_str("new"),
            Self::Message(id) => write!(f, "message-{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: RowId,
    pub content: RowContent,
}

impl Row {
    pub fn message(&self) -> Option<&MessageRow> {
        match &self.content {
            RowContent::Message(row) => Some(row),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowContent {
    Beginning(Beginning),
    Edge(EdgeState),
    /// `Today`, `Yesterday` or the date.
    Day(String),
    New,
    Message(Box<MessageRow>),
}

/// The top of a channel's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beginning {
    pub title: String,
    pub line: &'static str,
    /// As given; without one the view draws a glyph for a channel or a DM.
    pub icon: Option<String>,
    pub direct: bool,
}

/// The row keeps one height in all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeState {
    /// More may follow at this end; nothing is drawn.
    Idle,
    Loading,
    /// Waits for a retry.
    Failed,
}

/// Who wrote the message, as the row shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header {
    /// Name, avatar and time: the message starts a group.
    Shown,
    /// The message continues the group above it.
    Grouped,
    /// A row without an author: a call.
    Without,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EmojiSize {
    #[default]
    Normal,
    /// Two or three emoji and nothing else.
    Medium,
    /// A single emoji.
    Large,
}

/// What to draw below the header. The message's attachments and reactions are drawn with every
/// one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageBody {
    /// The message's text, which may be empty beside attachments or link previews.
    Text,
    CallStarted {
        missed: bool,
        line: Line,
    },
    CallEnded {
        line: Line,
    },
    /// The line, and below it the message's text as the poke's note, if it has any.
    Poke {
        line: Line,
    },
    /// A poll. [`MessageRow::poll`] is its card; without one the message came without its poll.
    Poll {
        line: Line,
    },
    Activity {
        line: Line,
    },
    /// The only file of a message without text was deleted.
    FileRemoved,
    /// A kind this client does not know, without a text to show instead.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyRow {
    pub message: MessageId,
    pub original: Original,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Original {
    Deleted,
    /// The replies to one message share its line.
    Held {
        author: ClientId,
        line: Arc<Line>,
    },
}

/// A message as it is drawn. Its text and attachments are read from the window by its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    pub id: MessageId,
    pub author: ClientId,
    pub header: Header,
    pub body: MessageBody,
    /// `9:41 AM` or `09:41`.
    pub time: String,
    /// The date and the time, for a tooltip.
    pub full_time: String,
    /// `(edited)` is shown: beside the time in a header, after the text in a grouped row.
    pub edited: bool,
    pub mentions_me: bool,
    /// How large the text is drawn.
    pub emoji: EmojiSize,
    pub reply: Option<ReplyRow>,
    pub reactions: Vec<Reaction>,
    pub poll: Option<PollRow>,
    /// The link previews, below the text.
    pub embeds: Vec<EmbedRow>,
    /// Differs when anything in the message does, so a change of what the row leaves to the
    /// window is a change of the row.
    pub fingerprint: u64,
}

/// The rows of a channel, top to bottom.
pub fn build_rows(messages: &ChatMessages, channel: &ChannelId, context: &RowContext) -> Vec<Row> {
    build_rows_with(messages, channel, context, &mut OriginalLines::default())
}

/// The same with the lines kept from the making before.
pub(super) fn build_rows_with(
    messages: &ChatMessages,
    channel: &ChannelId,
    context: &RowContext,
    lines: &mut OriginalLines,
) -> Vec<Row> {
    let window = messages.window(channel);
    let held = window.rows();
    if held.is_empty()
        && (matches!(window.loading(), Some(LoadKind::Latest | LoadKind::Jump))
            || window.error() == Some(Edge::Latest))
    {
        let state = match window.loading() {
            Some(_) => EdgeState::Loading,
            None => EdgeState::Failed,
        };
        return vec![edge_row(RowId::FirstLoad, state)];
    }

    let first_unread = messages.divider(channel).and_then(|d| d.first);
    let today = local(context.now_ms, context.zone).map(|now| now.date());
    let mut rows = Vec::with_capacity(held.len() + 8);
    rows.push(if window.at_start() {
        beginning(context, held.is_empty())
    } else {
        edge_row(
            RowId::Older,
            edge_state(window, Edge::Older, LoadKind::Older),
        )
    });
    let mut days: Vec<Date> = Vec::new();
    let mut above: Option<(&Message, Option<Date>)> = None;
    for message in held {
        // A message without a time has no day.
        let at = (message.timestamp_ms != 0)
            .then(|| local(message.timestamp_ms, context.zone))
            .flatten();
        let date = at.map(|at| at.date());
        let mut broken = false;
        if let Some(date) = date
            && above.is_none_or(|(_, day)| day != Some(date))
        {
            let again = days.iter().filter(|d| **d == date).count();
            days.push(date);
            rows.push(Row {
                id: RowId::Day {
                    date,
                    again: u32::try_from(again).unwrap_or(u32::MAX),
                },
                content: RowContent::Day(day_label(date, today)),
            });
            broken = true;
        }
        if first_unread.as_ref() == Some(&message.id) {
            rows.push(Row {
                id: RowId::New,
                content: RowContent::New,
            });
            broken = true;
        }
        let header = if is_headless(message.kind) {
            Header::Without
        } else if !context.compact
            && !broken
            && message.reply.is_none()
            && above.is_some_and(|(above, _)| joins(message, above))
        {
            Header::Grouped
        } else {
            Header::Shown
        };
        let (time, full_time) = match at {
            Some(at) => {
                let time = hour_minute(at, context.hours);
                let full = format!("{} at {time}", long_date(at.date()));
                (time, full)
            }
            None => Default::default(),
        };
        rows.push(Row {
            id: RowId::Message(message.id.clone()),
            content: RowContent::Message(Box::new(MessageRow {
                id: message.id.clone(),
                author: message.author_id.clone(),
                header,
                body: body(message, messages.me(), context),
                time,
                full_time,
                edited: message.edited_timestamp_ms.is_some() && header != Header::Without,
                mentions_me: message.mention_everyone
                    || messages
                        .me()
                        .is_some_and(|me| message.mentions.contains(me)),
                emoji: emoji_size(message),
                reply: message
                    .reply
                    .as_ref()
                    .map(|reply| reply_row(reply, window, messages.me(), context, lines)),
                reactions: message.reactions.clone(),
                poll: message
                    .poll
                    .as_ref()
                    .map(|poll| PollRow::new(poll, context)),
                embeds: embed_rows(message),
                fingerprint: fingerprint(message),
            })),
        });
        above = Some((message, date));
    }
    if !window.at_latest() {
        rows.push(edge_row(
            RowId::Newer,
            edge_state(window, Edge::Newer, LoadKind::Newer),
        ));
    }
    rows
}

fn edge_row(id: RowId, state: EdgeState) -> Row {
    Row {
        id,
        content: RowContent::Edge(state),
    }
}

fn edge_state(window: &Window, edge: Edge, load: LoadKind) -> EdgeState {
    if window.loading() == Some(load) {
        EdgeState::Loading
    } else if window.error() == Some(edge) {
        EdgeState::Failed
    } else {
        EdgeState::Idle
    }
}

fn beginning(context: &RowContext, empty: bool) -> Row {
    let channel = &context.channel;
    let line = if empty {
        "No messages yet. Say something to get it started."
    } else if channel.direct {
        "This is the beginning of your conversation."
    } else {
        "This is where the channel starts."
    };
    let title = if channel.direct {
        channel.name.to_owned()
    } else if channel.name.is_empty() {
        "Beginning of this channel".to_owned()
    } else {
        format!("Beginning of {}", channel.name)
    };
    Row {
        id: RowId::Beginning,
        content: RowContent::Beginning(Beginning {
            title,
            line,
            icon: channel.icon.map(str::to_owned),
            direct: channel.direct,
        }),
    }
}

/// What the server writes about calls has no author to show, so it neither joins a group nor starts
/// one. An activity's message is headed by whoever started it.
fn is_headless(kind: MessageKind) -> bool {
    matches!(kind, MessageKind::CallStarted | MessageKind::CallEnded)
}

fn joins(message: &Message, above: &Message) -> bool {
    !is_headless(above.kind)
        && message.kind != MessageKind::Activity
        && above.kind != MessageKind::Activity
        && above.author_id == message.author_id
        && message.timestamp_ms.saturating_sub(above.timestamp_ms) < GROUP_WINDOW_MS
}

fn body(message: &Message, me: Option<&ClientId>, context: &RowContext) -> MessageBody {
    let author = &message.author_id;
    let label = message.label.as_deref();
    match message.kind {
        MessageKind::CallStarted => MessageBody::CallStarted {
            missed: message.missed_call,
            line: if message.missed_call {
                Line::text("Missed call from ").join(Line::name(author))
            } else {
                call_started(author)
            },
        },
        MessageKind::CallEnded => MessageBody::CallEnded {
            line: call_ended(message.call_duration_ms),
        },
        MessageKind::Poke => MessageBody::Poke {
            line: poke(author, me, context),
        },
        // Something else to act on, newer than this client.
        MessageKind::Interactable if message.other_interactable => {
            if message.content.is_empty() {
                MessageBody::Unsupported
            } else {
                MessageBody::Text
            }
        }
        MessageKind::Interactable => MessageBody::Poll { line: poll(label) },
        MessageKind::Activity => MessageBody::Activity {
            line: activity(author, me, label),
        },
        MessageKind::Unknown if message.content.is_empty() => MessageBody::Unsupported,
        MessageKind::Default
            if message.content.is_empty()
                && message.attachments.is_empty()
                && message.embeds.is_empty() =>
        {
            MessageBody::FileRemoved
        }
        MessageKind::Default | MessageKind::Unknown => MessageBody::Text,
    }
}

fn call_started(author: &ClientId) -> Line {
    Line::name(author).then(" started a call")
}

fn call_ended(duration_ms: Option<u64>) -> Line {
    Line::text(match duration_ms {
        Some(ms) => format!("Call ended · {}", call_duration(ms)),
        None => "Call ended".to_owned(),
    })
}

/// `m:ss`, or `h:mm:ss` from an hour up.
fn call_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Pokes are written into the DM of the two, whose name is that of the one poked.
fn poke(author: &ClientId, me: Option<&ClientId>, context: &RowContext) -> Line {
    if me != Some(author) {
        return Line::name(author).then(" poked you");
    }
    let channel = &context.channel;
    if channel.direct && !channel.name.is_empty() {
        Line::text(format!("You poked {}", channel.name))
    } else {
        Line::text("You poked")
    }
}

fn poll(question: Option<&str>) -> Line {
    match question.map(collapse_spaces).filter(|q| !q.is_empty()) {
        Some(question) => Line::text(format!("Poll: {question}")),
        None => Line::text("Poll"),
    }
}

fn activity(author: &ClientId, me: Option<&ClientId>, name: Option<&str>) -> Line {
    let name = name.unwrap_or("an activity");
    if me == Some(author) {
        Line::text(format!("You started {name}"))
    } else {
        Line::name(author).then(format!(" started {name}"))
    }
}

/// Only text is enlarged: a row that is a line of its own has none, except a poke's note.
fn emoji_size(message: &Message) -> EmojiSize {
    let is_card = matches!(
        message.kind,
        MessageKind::Interactable | MessageKind::Activity
    );
    if is_card || is_headless(message.kind) {
        return EmojiSize::Normal;
    }
    match pylon_emoji::emoji_only(&message.content) {
        Some(1) => EmojiSize::Large,
        Some(2 | 3) => EmojiSize::Medium,
        _ => EmojiSize::Normal,
    }
}

fn reply_row(
    reply: &ReplyPreview,
    window: &Window,
    me: Option<&ClientId>,
    context: &RowContext,
    lines: &mut OriginalLines,
) -> ReplyRow {
    let original = match &reply.author_id {
        Some(author) if !reply.deleted => Original::Held {
            author: author.clone(),
            line: reply_line(reply, author, window, me, context, lines),
        },
        _ => Original::Deleted,
    };
    ReplyRow {
        message: reply.message_id.clone(),
        original,
    }
}

fn reply_line(
    reply: &ReplyPreview,
    author: &ClientId,
    window: &Window,
    me: Option<&ClientId>,
    context: &RowContext,
    lines: &mut OriginalLines,
) -> Arc<Line> {
    match reply.kind {
        MessageKind::CallStarted => return call_started(author).into(),
        MessageKind::CallEnded => return call_ended(reply.call_duration_ms).into(),
        MessageKind::Activity => return activity(author, me, reply.label.as_deref()).into(),
        MessageKind::Interactable => {
            // The server leaves the question out of a replied poll; the poll itself has it.
            let held = || window.message(&reply.message_id)?.label.as_deref();
            return poll(reply.label.as_deref().or_else(held)).into();
        }
        MessageKind::Default | MessageKind::Poke | MessageKind::Unknown => {}
    }
    let text = lines.line(&reply.message_id, &reply.content);
    if reply.kind == MessageKind::Poke {
        let label = poke(author, me, context);
        return Arc::new(if text.is_empty() {
            label
        } else {
            label.then(": ").join(Line::clone(&text))
        });
    }
    if !text.is_empty() {
        return text;
    }
    Arc::new(match reply.attachment_count {
        0 if reply.has_embeds => Line::text("Embed"),
        0 if reply.kind == MessageKind::Unknown => Line::text(UNSUPPORTED),
        0 => Line::default(),
        1 => Line::text("1 attachment"),
        files => Line::text(format!("{files} attachments")),
    })
}

/// Everything of a message that is not in its row as it stands. The fields are named one by one,
/// so that one added to the message cannot be forgotten here.
fn fingerprint(message: &Message) -> u64 {
    let Message {
        // Never change.
        id: _,
        channel_id: _,
        // In the row whole.
        author_id: _,
        reactions: _,
        kind,
        content,
        timestamp_ms,
        edited_timestamp_ms,
        mentions,
        mention_everyone,
        attachments,
        embeds,
        poll,
        other_interactable,
        reply,
        call_duration_ms,
        activity,
        label,
        missed_call,
    } = message;
    let mut hash = DefaultHasher::new();
    std::mem::discriminant(kind).hash(&mut hash);
    content.hash(&mut hash);
    timestamp_ms.hash(&mut hash);
    edited_timestamp_ms.hash(&mut hash);
    mentions.hash(&mut hash);
    mention_everyone.hash(&mut hash);
    attachments.len().hash(&mut hash);
    for file in attachments {
        let pylon_chat_api::Attachment {
            id,
            filename,
            content_type,
            size,
            url,
            share_url,
            description,
            public,
            kind,
        } = file;
        (id, filename, content_type, size, url).hash(&mut hash);
        (share_url, description, public).hash(&mut hash);
        std::mem::discriminant(kind).hash(&mut hash);
    }
    embeds.hash(&mut hash);
    poll.hash(&mut hash);
    other_interactable.hash(&mut hash);
    if let Some(reply) = reply {
        let ReplyPreview {
            message_id,
            author_id,
            kind,
            content,
            attachment_count,
            has_embeds,
            call_duration_ms,
            label,
            deleted,
        } = reply;
        (message_id, author_id, attachment_count).hash(&mut hash);
        // The rest of the original is not drawn anywhere.
        shown_part(content).hash(&mut hash);
        (has_embeds, call_duration_ms, label, deleted).hash(&mut hash);
        std::mem::discriminant(kind).hash(&mut hash);
    }
    call_duration_ms.hash(&mut hash);
    if let Some(card) = activity {
        format!("{card:?}").hash(&mut hash);
    }
    label.hash(&mut hash);
    missed_call.hash(&mut hash);
    hash.finish()
}
