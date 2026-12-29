use std::sync::{Arc, Mutex};

use pylon_activities_api::{RoomAttachment, StateFrame, ViewId, rooms::rooms_from_ready};
use serde_json::Value;
use tokio::{task::JoinHandle, time::Instant};

use super::*;

const VIDEO: &str = "M7lc1UVf-VE";

struct FakeRoom {
    state: Mutex<RoomControllerState>,
    send_result: ActionSendResult,
    sent: Mutex<Vec<(ViewId, u32, Value)>>,
    view: Arc<Mutex<Option<Box<dyn RoomViewSink>>>>,
}

impl FakeRoom {
    fn new(status: RoomStatus, send_result: ActionSendResult) -> Arc<Self> {
        let room = room("r1", 1, WATCH_TOGETHER, 1);
        Arc::new(Self {
            state: Mutex::new(RoomControllerState {
                room,
                status,
                you: None,
                creator: None,
                clients: Vec::new(),
                clock_offset_ms: 0,
                close_reason: None,
                failure: None,
                busy: false,
                joined_once: false,
            }),
            send_result,
            sent: Mutex::default(),
            view: Arc::default(),
        })
    }

    fn set(&self, status: RoomStatus) {
        let state = {
            let mut state = self.state.lock().unwrap();
            state.status = status;
            state.clone()
        };
        if let Some(view) = &*self.view.lock().unwrap() {
            view.on_status(state);
        }
    }

    fn reply(&self, reply: ActionReply) {
        self.view.lock().unwrap().as_ref().unwrap().on_reply(reply);
    }

    fn accept(&self) {
        self.reply(ActionReply::Ok {
            id: 1,
            generation: 4,
        });
    }

    fn reject(&self, reason: &str) {
        self.reply(ActionReply::Rejected {
            id: 1,
            reason: reason.to_owned(),
        });
    }

    fn sent(&self) -> Vec<Value> {
        let sent = self.sent.lock().unwrap();
        sent.iter().map(|(_, _, data)| data.clone()).collect()
    }

    fn has_view(&self) -> bool {
        self.view.lock().unwrap().is_some()
    }
}

impl RoomConnection for FakeRoom {
    fn room_id(&self) -> &RoomId {
        unimplemented!()
    }

    fn activity_id(&self) -> &str {
        WATCH_TOGETHER
    }

    fn state_snapshot(&self) -> RoomControllerState {
        self.state.lock().unwrap().clone()
    }

    fn state_log(&self) -> Vec<StateFrame> {
        Vec::new()
    }

    fn attach(&self, sink: Box<dyn RoomViewSink>) -> RoomAttachment {
        sink.on_status(self.state_snapshot());
        *self.view.lock().unwrap() = Some(sink);
        let view = self.view.clone();
        RoomAttachment::new(ViewId(1), move || *view.lock().unwrap() = None)
    }

    fn send_action(&self, view_id: ViewId, ui_id: u32, data: Value) -> ActionSendResult {
        self.sent.lock().unwrap().push((view_id, ui_id, data));
        self.send_result
    }

    fn send_input(&self, _: Vec<u8>) -> bool {
        false
    }

    fn set_busy(&self, _: bool) {}
}

fn room(id: &str, channel: u64, activity: &str, opened_at: u64) -> ActivityRoom {
    let ready = json!([{
        "id": id, "channel_id": channel.to_string(), "activity_id": activity, "creator": "1",
        "clients": [], "opened_at": opened_at
    }]);
    rooms_from_ready(&ready).remove(0)
}

/// Starts adding the video, and runs until that waits for something.
async fn add(room: &Arc<FakeRoom>, title: Option<String>) -> JoinHandle<Result<(), String>> {
    let room = room.clone();
    let adding = tokio::spawn(async move { add_video(&*room, VIDEO, title.as_deref()).await });
    settle().await;
    adding
}

async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

fn failed(text: &str) -> Result<(), String> {
    Err(text.to_owned())
}

#[tokio::test(start_paused = true)]
async fn in_a_joined_room_the_add_goes_at_once_the_title_cut_to_120_characters() {
    let room = FakeRoom::new(RoomStatus::Joined, ActionSendResult::Sent);
    let started = Instant::now();
    let adding = add(&room, Some("\u{1F3AC}".repeat(130))).await;
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(
        room.sent(),
        [json!({"type": "add", "video_id": VIDEO, "title": "\u{1F3AC}".repeat(120)})]
    );
    room.accept();
    assert_eq!(adding.await.unwrap(), Ok(()));
    assert!(!room.has_view());
}

#[tokio::test(start_paused = true)]
async fn an_add_with_no_title_sends_an_empty_one() {
    let room = FakeRoom::new(RoomStatus::Joined, ActionSendResult::Sent);
    let adding = add(&room, None).await;
    assert_eq!(room.sent()[0]["title"], "");
    room.accept();
    assert_eq!(adding.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn it_waits_for_joined_up_to_10_s() {
    let room = FakeRoom::new(RoomStatus::Connecting, ActionSendResult::Sent);
    let adding = add(&room, Some("t".to_owned())).await;
    tokio::time::sleep(JOIN_WAIT - Duration::from_millis(1)).await;
    assert!(room.sent().is_empty());
    room.set(RoomStatus::Joined);
    settle().await;
    assert_eq!(room.sent().len(), 1);
    // The wait was for the join only: the reply may take longer, and a second join sends nothing.
    room.set(RoomStatus::Joined);
    tokio::time::sleep(JOIN_WAIT * 2).await;
    assert!(!adding.is_finished());
    assert_eq!(room.sent().len(), 1);
    room.reject("queue_full");
    assert_eq!(adding.await.unwrap(), failed("The queue is full"));
    assert!(!room.has_view());
}

#[tokio::test(start_paused = true)]
async fn not_joined_in_time_is_told_as_such_and_nothing_is_sent() {
    let room = FakeRoom::new(RoomStatus::Connecting, ActionSendResult::Sent);
    let started = Instant::now();
    let adding = add(&room, Some("t".to_owned())).await;
    assert_eq!(adding.await.unwrap(), failed("Couldn't reach the room"));
    assert_eq!(started.elapsed(), Duration::from_secs(10));
    assert!(!room.has_view());
    room.set(RoomStatus::Joined);
    settle().await;
    assert!(room.sent().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_rejection_texts_and_anything_else_as_the_reason() {
    for (reason, text) in [
        ("adding_locked", "Only the leader can add videos"),
        ("queue_full", "The queue is full"),
        ("too_many_queued", "You have 10 videos queued already"),
        ("bad_video", "bad_video"),
        ("not_connected", "not_connected"),
    ] {
        let room = FakeRoom::new(RoomStatus::Joined, ActionSendResult::Sent);
        let adding = add(&room, Some("t".to_owned())).await;
        room.reject(reason);
        assert_eq!(adding.await.unwrap(), failed(text), "{reason}");
    }
    let room = FakeRoom::new(RoomStatus::Joined, ActionSendResult::NotConnected);
    let adding = add(&room, Some("t".to_owned())).await;
    assert_eq!(adding.await.unwrap(), failed("not_connected"));
    assert!(!room.has_view());
}

#[tokio::test(start_paused = true)]
async fn a_room_left_before_it_answers_ends_the_add() {
    let room = FakeRoom::new(RoomStatus::Joined, ActionSendResult::Sent);
    let adding = add(&room, None).await;
    room.view.lock().unwrap().take();
    assert_eq!(adding.await.unwrap(), failed(NO_ROOM_TEXT));
}

#[test]
fn a_video_goes_to_the_room_we_are_in_else_the_oldest_open_one_else_a_new_one() {
    let id = |id: &str| RoomId::new(id).unwrap();
    let rooms = [
        room("newer", 1, WATCH_TOGETHER, 30),
        room("older", 1, WATCH_TOGETHER, 20),
        room("game", 1, "chess", 10),
        room("elsewhere", 2, WATCH_TOGETHER, 5),
    ];
    let channel = ChannelId::from(1);
    let none = |_: &RoomId| false;
    assert_eq!(
        watch_room(&rooms, &channel, |room| room.as_str() == "newer"),
        WatchRoom::In(id("newer"))
    );
    assert_eq!(
        watch_room(&rooms, &channel, none),
        WatchRoom::Open(id("older"))
    );
    // Being in another activity's room, or in one of another channel, counts for nothing.
    assert_eq!(
        watch_room(&rooms, &channel, |room| {
            ["game", "elsewhere"].contains(&room.as_str())
        }),
        WatchRoom::Open(id("older"))
    );
    assert_eq!(watch_room(&rooms[2..], &channel, none), WatchRoom::New);
}
