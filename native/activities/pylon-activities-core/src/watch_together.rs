//! "Watch together" on a YouTube video in chat: the one place outside a room's own view that sends
//! an activity's action. It attaches to the room, waits for it to be joined, sends `add`, and
//! detaches when the reply comes.

use std::time::Duration;

use pylon_activities_api::{
    ActionReply, ActionSendResult, ActivityRoom, ChannelId, RoomConnection, RoomControllerState,
    RoomId, RoomStatus, RoomViewSink, rooms::rooms_in_channel,
};
use serde_json::json;
use tokio::sync::mpsc;

/// The activity's id on the server.
pub const WATCH_TOGETHER: &str = "watch_together";
pub const JOIN_WAIT: Duration = Duration::from_secs(10);
const MAX_TITLE_CHARS: usize = 120;
pub const NO_ROOM_TEXT: &str = "Couldn't reach the room";

/// The room a video from a channel goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchRoom {
    /// One this client is in already.
    In(RoomId),
    /// The channel's oldest open one, to be joined first.
    Open(RoomId),
    /// None is open: a new one, where this client may open rooms.
    New,
}

/// `in_room` says whether this client is in a room.
pub fn watch_room(
    rooms: &[ActivityRoom],
    channel_id: &ChannelId,
    in_room: impl Fn(&RoomId) -> bool,
) -> WatchRoom {
    let mut open = rooms_in_channel(rooms, channel_id);
    open.retain(|room| room.activity_id == WATCH_TOGETHER);
    match (open.iter().find(|room| in_room(&room.id)), open.first()) {
        (Some(room), _) => WatchRoom::In(room.id.clone()),
        (None, Some(room)) => WatchRoom::Open(room.id.clone()),
        (None, None) => WatchRoom::New,
    }
}

fn error_text(reason: &str) -> String {
    match reason {
        "adding_locked" => "Only the leader can add videos",
        "queue_full" => "The queue is full",
        "too_many_queued" => "You have 10 videos queued already",
        other => other,
    }
    .to_owned()
}

enum Heard {
    Joined,
    Reply(ActionReply),
}

struct Sink(mpsc::UnboundedSender<Heard>);

impl RoomViewSink for Sink {
    fn on_reply(&self, reply: ActionReply) {
        let _ = self.0.send(Heard::Reply(reply));
    }

    fn on_status(&self, state: RoomControllerState) {
        if state.status == RoomStatus::Joined {
            let _ = self.0.send(Heard::Joined);
        }
    }
}

/// Adds the video to the room. Returns once the room has taken it, or with the text to show.
pub async fn add_video(
    room: &dyn RoomConnection,
    video_id: &str,
    title: Option<&str>,
) -> Result<(), String> {
    let (sink, mut heard) = mpsc::unbounded_channel();
    let view = room.attach(Box::new(Sink(sink)));

    // Attaching tells the room's state, so a room joined already is heard at once.
    let joined = async {
        while let Some(heard) = heard.recv().await {
            if matches!(heard, Heard::Joined) {
                return true;
            }
        }
        false
    };
    if tokio::time::timeout(JOIN_WAIT, joined).await != Ok(true) {
        return Err(NO_ROOM_TEXT.to_owned());
    }

    let title: String = title
        .unwrap_or_default()
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    let action = json!({"type": "add", "video_id": video_id, "title": title});
    let sent = room.send_action(view.view_id(), 1, action);
    if sent != ActionSendResult::Sent {
        return Err(error_text(sent.as_str()));
    }
    while let Some(heard) = heard.recv().await {
        match heard {
            Heard::Reply(ActionReply::Ok { .. }) => return Ok(()),
            Heard::Reply(ActionReply::Rejected { reason, .. }) => return Err(error_text(&reason)),
            Heard::Joined => {}
        }
    }
    // The room was left before it answered.
    Err(NO_ROOM_TEXT.to_owned())
}

#[cfg(test)]
#[path = "watch_together_tests.rs"]
mod tests;
