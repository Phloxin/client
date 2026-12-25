//! A chat with given messages, and what its rows are made with.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use pylon_chat_api::{
    Attachment, AttachmentKind, ChannelId, ChatCommand, ChatEvent, ClientId, FileId, Message,
    MessageId, MessageKind, Reaction, ReplyPreview, RequestError,
};

use crate::chat::messages::{ChatMessages, ChatOutput};
use crate::chat::rows::{
    ChannelHead, HourFormat, MessageRow, Row, RowContent, RowContext, build_rows,
};

pub const EPOCH: u64 = 1;
/// Who we are. Messages are from client 2 unless a test says otherwise.
pub const ME: u64 = 1;

pub fn id(n: u64) -> MessageId {
    MessageId::from(n)
}

pub fn client(n: u64) -> ClientId {
    ClientId::from(n)
}

pub fn chan() -> ChannelId {
    ChannelId::from(7)
}

/// Unix milliseconds of an instant such as `2026-12-10T09:41:00Z`.
pub fn ms(at: &str) -> u64 {
    let at: Timestamp = at.parse().expect("an instant");
    u64::try_from(at.as_millisecond()).expect("after 1970")
}

pub fn zone(posix: &str) -> TimeZone {
    TimeZone::posix(posix).expect("a zone")
}

pub fn new_york() -> TimeZone {
    zone("EST5EDT,M3.2.0,M11.1.0")
}

pub fn tokyo() -> TimeZone {
    zone("JST-9")
}

pub fn msg(n: u64, timestamp_ms: u64) -> Message {
    Message {
        id: id(n),
        channel_id: chan(),
        author_id: client(2),
        kind: MessageKind::Default,
        content: format!("m{n}"),
        timestamp_ms,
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

pub fn file(n: u64) -> Attachment {
    Attachment {
        id: FileId::from(n),
        filename: format!("f{n}.txt"),
        content_type: "text/plain".to_owned(),
        size: 10,
        url: format!("/files/{n}"),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::File,
    }
}

pub fn chip(emoji: &str, count: u32) -> Reaction {
    Reaction {
        emoji: emoji.to_owned(),
        count,
        me: false,
        reactors: Vec::new(),
        reactors_loaded: false,
    }
}

/// A reply's copy of a plain message by client 3.
pub fn quote(n: u64, content: &str) -> ReplyPreview {
    ReplyPreview {
        message_id: id(n),
        author_id: Some(client(3)),
        kind: MessageKind::Default,
        content: content.to_owned(),
        attachment_count: 0,
        has_embeds: false,
        call_duration_ms: None,
        label: None,
        deleted: false,
    }
}

/// The request of a page of messages.
pub fn asked(out: &ChatOutput) -> Option<u64> {
    out.commands.iter().find_map(|c| match c {
        ChatCommand::LoadLatest { req_id, .. }
        | ChatCommand::LoadOlder { req_id, .. }
        | ChatCommand::LoadNewer { req_id, .. }
        | ChatCommand::LoadAround { req_id, .. } => Some(*req_id),
        _ => None,
    })
}

/// A chat on screen in a focused window, its newest page still out: the request is given too.
pub fn opening(read: Option<u64>, newest: Option<u64>) -> (ChatMessages, u64) {
    let mut chat = ChatMessages::new();
    chat.handle(EPOCH, ChatEvent::SessionOpened { me: client(ME) });
    chat.set_known_channels(BTreeSet::from([chan()]));
    chat.handle(
        EPOCH,
        ChatEvent::ReadyChat {
            was_resync: false,
            read_states: BTreeMap::from([(chan(), read.map(id))]),
            channel_last_message: BTreeMap::from([(chan(), newest.map(id))]),
            extras: BTreeMap::new(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        },
    );
    chat.set_focused(true);
    let out = chat.set_chats(BTreeSet::from([chan()]), None);
    let request = asked(&out).expect("the newest page is asked for");
    (chat, request)
}

pub fn answer_latest(
    chat: &mut ChatMessages,
    req_id: u64,
    result: Result<(Vec<Message>, bool), RequestError>,
) {
    let channel = chan();
    chat.handle(
        EPOCH,
        ChatEvent::LatestPage {
            req_id,
            channel,
            result,
        },
    );
}

pub fn no_answer() -> RequestError {
    RequestError::NoAnswer("gone".to_owned())
}

/// A chat that holds these messages and reaches the present, read up to `read`.
pub fn chat_read_to(read: Option<u64>, rows: Vec<Message>, at_start: bool) -> ChatMessages {
    let newest = rows.last().and_then(|m| m.id.as_u64());
    let (mut chat, request) = opening(read, newest);
    answer_latest(&mut chat, request, Ok((rows, at_start)));
    chat
}

/// The same with nothing unread.
pub fn chat(rows: Vec<Message>) -> ChatMessages {
    let newest = rows.last().and_then(|m| m.id.as_u64());
    chat_read_to(newest, rows, true)
}

pub fn head() -> ChannelHead<'static> {
    ChannelHead {
        name: "general",
        icon: None,
        direct: false,
    }
}

pub fn direct() -> ChannelHead<'static> {
    ChannelHead {
        name: "Alice",
        icon: Some("/files/alice"),
        direct: true,
    }
}

pub fn context(zone: &TimeZone) -> RowContext<'_> {
    RowContext {
        channel: head(),
        now_ms: ms("2026-12-23T12:00:00Z"),
        zone,
        hours: HourFormat::H12,
        compact: false,
    }
}

pub fn rows(messages: Vec<Message>) -> Vec<Row> {
    build_rows(&chat(messages), &chan(), &context(&UTC))
}

/// The list as one word per row.
pub fn shape(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row.content {
            RowContent::Edge(state) => format!("{} {state:?}", row.id),
            RowContent::Day(label) => label.clone(),
            RowContent::Beginning(_) | RowContent::New => row.id.to_string(),
            RowContent::Message(m) => format!("{} {:?}", m.id, m.header),
        })
        .collect()
}

pub fn message_rows(rows: &[Row]) -> Vec<&MessageRow> {
    rows.iter().filter_map(Row::message).collect()
}

/// The row of the only message.
pub fn only(message: Message) -> MessageRow {
    let rows = rows(vec![message]);
    message_rows(&rows)[0].clone()
}

pub fn name_of(client: &ClientId) -> Option<String> {
    match client.as_u64()? {
        1 => Some("Me".to_owned()),
        2 => Some("Bob".to_owned()),
        3 => Some("Carol".to_owned()),
        _ => None,
    }
}

/// Greenwich, for contexts that outlive the line they are made in.
pub static UTC: TimeZone = TimeZone::UTC;
