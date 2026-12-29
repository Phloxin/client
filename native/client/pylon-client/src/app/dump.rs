//! What the model shows of chat, as JSON for a harness: `chat` in the live statistics. It only
//! looks: a view is told each change of its rows once, so the rows are built here afresh.

use std::time::Instant;

use pylon_chat_api::ChannelId;
use pylon_client_host::crash::wall_now_ms;
use pylon_client_state::{
    ClientModel,
    chat::{
        layout::{Content, Pane, SplitDirection},
        rows::{
            ChannelHead, EdgeState, Header, HourFormat, Line, MessageBody, MessageRow, Original,
            Row, RowContent, RowContext, build_rows,
        },
    },
};
use serde_json::{Value, json};

use super::ClientApp;

impl ClientApp {
    pub(super) fn chat_dump(&self, now: Instant) -> Value {
        let model = &self.model;
        let (chat, layout) = (&model.chat, &model.chat.layout);
        let unread: Vec<&str> = model
            .core
            .directory
            .channels
            .iter()
            .filter(|channel| model.is_unread(&channel.id))
            .map(|channel| channel.id.as_str())
            .collect();
        json!({
            "session": chat.messages.epoch().is_some(),
            "focused": model.host.window.focused,
            "title": model.window_title(),
            "server": model.server_title(),
            "active_pane": layout.active_pane_id().0,
            "split": {
                "direction": match layout.split_direction() {
                    SplitDirection::Row => "row",
                    SplitDirection::Column => "column",
                },
                "ratio": layout.split_ratio(),
            },
            "panes": layout.panes().iter().map(|pane| pane_dump(model, pane)).collect::<Vec<_>>(),
            "unread": unread,
            "badge": model.tray_state().unread,
            "waiting": model.waiting_conversations(),
            "bell": {
                "unread": chat.bell.unread(),
                "toast": model.bell_toast(now).map(|notice| &notice.text),
                "entries": chat.bell.entries().iter().map(|notice| json!({
                    "id": notice.id, "text": notice.text,
                    "channel": notice.channel.as_ref().map(ChannelId::as_str),
                })).collect::<Vec<_>>(),
            },
            "inbox": {
                "unread": chat.inbox.unread(),
                "toast": model.inbox_toast(now).map(|alert| &alert.text),
                "entries": chat.inbox.alerts().iter().map(|alert| json!({
                    "id": alert.id, "text": alert.text, "kind": format!("{:?}", alert.kind),
                    "channel": alert.channel.as_str(),
                })).collect::<Vec<_>>(),
            },
            "notices": model.ui.notices.iter().map(|notice| &notice.text).collect::<Vec<_>>(),
            "bookmarks": chat.bookmarks.list().iter().map(|bookmark| json!({
                "nickname": bookmark.nickname, "host": bookmark.host,
                "username": bookmark.username,
            })).collect::<Vec<_>>(),
            "asks_password": chat.ask_password.is_some(),
            "server_dialog": chat.server_dialog.as_ref().map(|dialog| json!({
                "form": format!("{:?}", dialog.form), "host": dialog.host,
                "invite": dialog.invite, "error": dialog.error,
            })),
            "desktop": self.desk.log.as_ref().map(|log| log.iter().collect::<Vec<_>>()),
        })
    }
}

fn pane_dump(model: &ClientModel, pane: &Pane) -> Value {
    let layout = &model.chat.layout;
    let tabs: Vec<Value> = pane
        .tabs
        .iter()
        .filter_map(|&tab| layout.tab(tab))
        .map(|tab| {
            json!({
                "id": tab.id.0,
                "kind": tab.content.kind().name(),
                "subject": tab.content.subject().map(|subject| subject.as_str()),
                "title": model.tab_title(&tab.content),
                "active": pane.active == Some(tab.id),
                "pinned": tab.pinned,
                "unread": model.is_tab_unread(tab.id),
            })
        })
        .collect();
    let chat = match layout.front_tab(pane).map(|tab| &tab.content) {
        Some(Content::Chat(channel)) => chat_in_front(model, channel),
        _ => Value::Null,
    };
    json!({ "id": pane.id.0, "tabs": tabs, "chat": chat })
}

fn chat_in_front(model: &ClientModel, channel: &ChannelId) -> Value {
    let chat = &model.chat;
    let window = chat.messages.window(channel);
    let name = model.tab_title(&Content::Chat(channel.clone()));
    let rows = build_rows(
        &chat.messages,
        channel,
        &RowContext {
            channel: ChannelHead {
                name: &name,
                icon: None,
                direct: model.is_dm_channel(channel),
            },
            now_ms: wall_now_ms(),
            zone: &model.host.zone,
            hours: if model.uses_12_hours() {
                HourFormat::H12
            } else {
                HourFormat::H24
            },
            compact: false,
        },
    );
    let sends: Vec<Value> = chat
        .sends
        .values()
        .filter(|send| &send.channel == channel)
        .map(|send| json!({ "files": send.files, "progress": send.progress }))
        .collect();
    let divider = chat.messages.divider(channel);
    json!({
        "channel": channel.as_str(),
        "direct": model.is_dm_channel(channel),
        "at_start": window.at_start(),
        "at_latest": window.at_latest(),
        "revision": chat.feed_revision(channel),
        "rows": rows.iter().map(|row| row_dump(model, channel, row)).collect::<Vec<_>>(),
        "divider_after": divider.map(|divider| divider.after.to_string()),
        "typing": model.typing_text(channel),
        "search": chat.messages.search(channel).map(|search| json!({
            "query": search.query, "counter": search.counter,
        })),
        "editing": chat.composer.editing(channel).map(|message| message.to_string()),
        "composer": {
            "text": chat.draft_text(channel),
            "reply_to": chat.composer.reply(channel).map(|reply| reply.message.to_string()),
            "files": chat.pending_files(channel).iter().map(|file| json!({
                "id": file.id, "name": file.name, "size": file.size, "type": file.content_type,
            })).collect::<Vec<_>>(),
            "can_write": model.can_write_in(channel),
            "sending": sends,
        },
    })
}

fn row_dump(model: &ClientModel, channel: &ChannelId, row: &Row) -> Value {
    let id = row.id.to_string();
    match &row.content {
        RowContent::Beginning(beginning) => {
            json!({ "id": id, "kind": "beginning", "text": beginning.title })
        }
        RowContent::Edge(state) => json!({
            "id": id, "kind": "edge",
            "state": match state {
                EdgeState::Idle => "idle",
                EdgeState::Loading => "loading",
                EdgeState::Failed => "failed",
            },
        }),
        RowContent::Day(day) => json!({ "id": id, "kind": "day", "text": day }),
        RowContent::New => json!({ "id": id, "kind": "new" }),
        RowContent::Message(message) => message_dump(model, channel, message),
    }
}

fn message_dump(model: &ClientModel, channel: &ChannelId, row: &MessageRow) -> Value {
    let read = |line: &Line| line.with_names(|client| Some(model.name_of(client).to_owned()));
    let (body, line) = match &row.body {
        MessageBody::Text => ("text", None),
        MessageBody::CallStarted { line, .. } => ("call_started", Some(line)),
        MessageBody::CallEnded { line } => ("call_ended", Some(line)),
        MessageBody::Poke { line } => ("poke", Some(line)),
        MessageBody::Poll { line } => ("poll", Some(line)),
        MessageBody::Activity { line } => ("activity", Some(line)),
        MessageBody::FileRemoved => ("file_removed", None),
        MessageBody::Unsupported => ("unsupported", None),
    };
    let held = model.chat.messages.window(channel).message(&row.id);
    json!({
        "id": row.id.as_str(),
        "kind": "message",
        "body": body,
        "author": row.author.as_str(),
        "author_name": model.name_of(&row.author),
        "header": matches!(row.header, Header::Shown),
        "text": held.map(|message| &message.content),
        "line": line.map(read),
        "time": row.time,
        "edited": row.edited,
        "mentions_me": row.mentions_me,
        "reply": row.reply.as_ref().map(|reply| json!({
            "message": reply.message.as_str(),
            "line": match &reply.original {
                Original::Deleted => None,
                Original::Held { line, .. } => Some(read(line)),
            },
        })),
        "reactions": row.reactions.iter().map(|reaction| json!({
            "emoji": reaction.emoji, "count": reaction.count, "me": reaction.me,
        })).collect::<Vec<_>>(),
        "files": held.map(|message| message.attachments.iter().map(|file| json!({
            "id": file.id.as_str(), "name": file.filename, "size": file.size,
        })).collect::<Vec<_>>()),
    })
}
