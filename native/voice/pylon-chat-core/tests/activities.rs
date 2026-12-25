//! Activity rooms and cards as the server's types serialize, and the requests of the rooms.

mod common;

#[path = "common/asked.rs"]
mod asked;

use asked::{QUIET, Server};
use common::{Chat, WAIT, dispatch, id, ready, serve, server_info};
use pylon_activities_api::{ActivityCatalogItem, OpenRoomResponse, RoomTicket};
use pylon_call_core::{BusEvent, SessionLifecycle};
use pylon_chat_api::{
    ActivityCard, ActivityCardEnded, ActivityError, ActivityProtocolSupport, ActivityResult,
    ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate, ChatCore, ChatEvent, Described, Message,
    RestError, RestFuture, RoomId,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

const ROOM: &str = "0b9d2c7e-room";

fn room_id() -> RoomId {
    RoomId::new(ROOM).unwrap()
}

/// `ActivityRoomApiObject`, whose `detail` is left out when there is none.
fn wire_room(detail: Option<&str>) -> Value {
    let mut room = json!({
        "id": ROOM, "channel_id": "20", "activity_id": "watch_together", "creator": "8",
        "clients": ["8", "7"], "opened_at": 1_798_094_908_488u64
    });
    if let Some(detail) = detail {
        room["detail"] = detail.into();
    }
    room
}

fn room(detail: Option<&str>) -> ActivityRoom {
    ActivityRoom {
        id: room_id(),
        channel_id: id("20"),
        activity_id: "watch_together".into(),
        creator: id("8"),
        clients: vec![id("8"), id("7")],
        opened_at: 1_798_094_908_488,
        detail: detail.map(str::to_owned),
    }
}

fn wire_message(activity: Value) -> Value {
    json!({
        "id": "900", "channel_id": "20", "author": "8", "kind": "activity", "content": "",
        "embeds": [], "attachments": [], "reactions": [], "mention_everyone": false,
        "mentions": [], "message_reference": null, "referenced_message": null,
        "timestamp": 1_798_094_908_488u64, "edited_timestamp": null, "activity": activity
    })
}

fn wire_card() -> Value {
    json!({ "room_id": ROOM, "activity_id": "poker", "name": "Poker" })
}

fn wire_ended_card(ended: Value) -> Value {
    let mut card = wire_card();
    card["ended"] = ended;
    card
}

fn card(ended: Option<ActivityCardEnded>) -> ActivityCard {
    ActivityCard {
        room_id: room_id(),
        activity_id: "poker".into(),
        name: "Poker".into(),
        ended,
    }
}

async fn listening() -> (Chat, UnboundedSender<BusEvent>) {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    (chat, tap)
}

async fn created(chat: &mut Chat, tap: &UnboundedSender<BusEvent>, message: Value) -> Message {
    tap.send(dispatch("MessageCreated", message)).unwrap();
    match chat.next().await {
        ChatEvent::MessageCreated(message) => message,
        other => panic!("{other:?}"),
    }
}

async fn updated(chat: &mut Chat, tap: &UnboundedSender<BusEvent>, message: Value) -> Message {
    tap.send(dispatch("MessageUpdated", message)).unwrap();
    match chat.next().await {
        ChatEvent::MessageUpdated { channel, message } => {
            assert_eq!(channel, message.channel_id);
            message
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_ready_gives_the_open_rooms_and_one_without_the_field_gives_none() {
    let (mut chat, tap) = listening().await;
    let snapshot = |rooms: Option<Value>| {
        let mut data = json!({
            "clients": [], "voice_states": [], "channels": [], "read_states": [],
            "presences": [], "streams": [], "rings": []
        });
        if let Some(rooms) = rooms {
            data["rooms"] = rooms;
        }
        data
    };
    let playing = wire_room(Some("Now playing: Clocks"));
    let cases = [
        (
            Some(json!([playing, wire_room(None)])),
            vec![room(Some("Now playing: Clocks")), room(None)],
        ),
        // One that does not read costs neither the others nor the snapshot.
        (
            Some(json!([{ "id": 5 }, wire_room(None)])),
            vec![room(None)],
        ),
        (Some(json!([])), vec![]),
        (Some(Value::Null), vec![]),
        (None, vec![]),
    ];
    for (wire, expected) in cases {
        tap.send(ready(snapshot(wire), true)).unwrap();
        let ChatEvent::ReadyChat { rooms, .. } = chat.next().await else {
            panic!("no ready");
        };
        assert_eq!(rooms, expected);
    }
}

#[tokio::test]
async fn each_dispatch_of_a_room_becomes_its_event() {
    let (mut chat, tap) = listening().await;
    for detail in [Some("Now playing: Clocks"), None] {
        let opened = json!({ "room": wire_room(detail) });
        tap.send(dispatch("ActivityRoomOpened", opened)).unwrap();
        let ChatEvent::ActivityRoomOpened(opened) = chat.next().await else {
            panic!("not opened");
        };
        assert_eq!(opened, room(detail));

        let mut update = json!({ "room_id": ROOM, "channel_id": "20", "clients": ["7"] });
        if let Some(detail) = detail {
            update["detail"] = detail.into();
        }
        tap.send(dispatch("ActivityRoomUpdated", update)).unwrap();
        let ChatEvent::ActivityRoomUpdated(update) = chat.next().await else {
            panic!("not updated");
        };
        let expected = ActivityRoomUpdate {
            room_id: room_id(),
            channel_id: id("20"),
            clients: vec![id("7")],
            detail: detail.map(str::to_owned),
        };
        assert_eq!(update, expected);
    }

    // One that does not read is dropped, and what follows it is not.
    let nameless = json!({ "room": { "id": "" } });
    tap.send(dispatch("ActivityRoomOpened", nameless)).unwrap();
    let closed = json!({ "room_id": ROOM, "channel_id": "20" });
    tap.send(dispatch("ActivityRoomClosed", closed)).unwrap();
    let ChatEvent::ActivityRoomClosed(closed) = chat.next().await else {
        panic!("not closed");
    };
    let expected = ActivityRoomClosed {
        room_id: room_id(),
        channel_id: id("20"),
    };
    assert_eq!(closed, expected);
}

#[tokio::test]
async fn an_update_with_an_ended_card_gives_the_message_that_card() {
    let (mut chat, tap) = listening().await;
    let open = created(&mut chat, &tap, wire_message(wire_card())).await;
    assert_eq!(open.activity, Some(card(None)));
    assert_eq!(open.label.as_deref(), Some("Poker"));

    let scored = json!({
        "duration_ms": 252_000, "participants": ["8", "7"],
        "results": [{ "client_id": "7", "score": -40 }, { "client_id": "8", "score": 40 }],
        "summary": "3 hands"
    });
    let score = |client, score| ActivityResult {
        client_id: id(client),
        score,
    };
    let quiet = json!({ "duration_ms": 1, "participants": [] });
    let cases = [
        (
            scored,
            ActivityCardEnded {
                duration_ms: 252_000,
                participants: vec![id("8"), id("7")],
                results: Some(vec![score("7", -40), score("8", 40)]),
                summary: Some("3 hands".into()),
            },
        ),
        (
            quiet,
            ActivityCardEnded {
                duration_ms: 1,
                participants: vec![],
                results: None,
                summary: None,
            },
        ),
    ];
    for (wire, ended) in cases {
        let now = updated(&mut chat, &tap, wire_message(wire_ended_card(wire))).await;
        let expected = Message {
            activity: Some(card(Some(ended))),
            ..open.clone()
        };
        assert_eq!(now, expected);
    }
}

#[tokio::test]
async fn a_message_and_a_reply_to_it_are_labelled_with_the_activitys_name() {
    let (mut chat, tap) = listening().await;
    let mut reply = wire_message(Value::Null);
    reply["id"] = "901".into();
    reply["kind"] = "default".into();
    reply["message_reference"] = json!({ "message_id": "900", "channel_id": "20" });
    for (activity, label) in [
        (wire_card(), Some("Poker")),
        (
            wire_ended_card(json!({ "duration_ms": 1, "participants": [] })),
            Some("Poker"),
        ),
        // The name is there even when the card is one that cannot be read.
        (json!({ "name": "Poker" }), Some("Poker")),
        (json!({}), None),
        (Value::Null, None),
    ] {
        let reads = activity["room_id"].is_string();
        reply["referenced_message"] = wire_message(activity.clone());
        let message = created(&mut chat, &tap, wire_message(activity)).await;
        assert_eq!(message.label.as_deref(), label);
        assert_eq!(message.activity.is_some(), reads);
        let answer = created(&mut chat, &tap, reply.clone()).await;
        assert_eq!((&answer.label, &answer.activity), (&None, &None));
        assert_eq!(answer.reply.unwrap().label.as_deref(), label);
    }
}

#[tokio::test]
async fn the_versions_of_the_rooms_the_server_speaks_are_told_with_its_limits() {
    let (mut chat, _tap) = listening().await;
    let cases = [
        (
            json!({ "api": [1], "events": [1], "voice": [1, 2], "activities": [1] }),
            Some(vec![1]),
            true,
        ),
        (json!({ "activities": [2, 3] }), Some(vec![2, 3]), false),
        (json!({ "api": [1] }), None, false),
        (json!({ "activities": "all" }), None, false),
        (Value::Null, None, false),
    ];
    for (protocols, activities, supported) in cases {
        let info = server_info(json!({ "name": "S", "protocols": protocols }));
        chat.tell(SessionLifecycle::ServerInfo { epoch: 1, info });
        assert!(matches!(chat.next().await, ChatEvent::ServerLimits(_)));
        let ChatEvent::ActivitySupport(support) = chat.next().await else {
            panic!("not told");
        };
        assert_eq!(support, ActivityProtocolSupport { activities });
        assert_eq!(support.supported(), supported);
    }
}

#[tokio::test]
async fn each_request_of_the_rooms_goes_out_on_the_account_and_gives_its_answer() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    let rest = chat.handle.activities(1);

    let answer = rest.list_activities();
    let (mut request, body) = server.expect("GET", "/activities").await;
    assert_eq!(body, Value::Null);
    assert_eq!(request.header("authorization"), Some("Bearer at-1"));
    request.answer_json(
        200,
        json!([{ "id": "uno", "name": "Uno", "required_clients": { "min": 2, "max": 10 } }]),
    );
    let uno = ActivityCatalogItem {
        id: "uno".into(),
        name: "Uno".into(),
        min_clients: 2,
        max_clients: 10,
    };
    assert_eq!(answer.await, Ok(vec![uno]));

    let hashes = ["ab".repeat(32), "cd".repeat(32)];
    let joinable = RoomTicket {
        ticket: "t-1".into(),
        url: Some("https://rooms.test:9876/rooms/r".into()),
        cert_hashes: hashes.to_vec(),
        ttl_ms: 30_000,
    };
    // Without a public address the server leaves the URL out, and without an endpoint of its own
    // the hashes.
    let bare = RoomTicket {
        url: None,
        cert_hashes: vec![],
        ..joinable.clone()
    };
    let whole = json!({
        "ticket": "t-1", "url": "https://rooms.test:9876/rooms/r", "cert_hashes": hashes,
        "ttl_ms": 30_000
    });
    for (wire, ticket) in [
        (whole, joinable),
        (json!({ "ticket": "t-1", "ttl_ms": 30_000 }), bare),
    ] {
        let answer = rest.open_room(&id("20"), "watch_together");
        let (mut request, body) = server.expect("POST", "/channels/20/activities").await;
        assert_eq!(body, json!({ "activity_id": "watch_together" }));
        let mut opened = wire.clone();
        opened["room"] = wire_room(None);
        request.answer_json(201, opened);
        let expected = OpenRoomResponse {
            room: room(None),
            ticket: ticket.clone(),
        };
        assert_eq!(answer.await, Ok(expected));

        let answer = rest.room_ticket(&room_id());
        let path = format!("/activities/rooms/{ROOM}/ticket");
        let (mut request, _) = server.expect("POST", &path).await;
        request.answer_json(200, wire);
        assert_eq!(answer.await, Ok(ticket));
    }

    // An id is the server's own string, and must not lead anywhere else.
    let odd = RoomId::new("..a b?c#d%2F").unwrap();
    let path = "/activities/rooms/..a%20b%3Fc%23d%252F";
    let answer = rest.end_room(&odd);
    let (mut request, _) = server.expect("DELETE", path).await;
    request.answer(204, b"");
    assert_eq!(answer.await, Ok(()));
    let answer = rest.room_ticket(&odd);
    let (mut request, _) = server.expect("POST", &format!("{path}/ticket")).await;
    request.answer_json(200, json!({ "ticket": "t-1", "ttl_ms": 30_000 }));
    assert_eq!(answer.await.unwrap().ticket, "t-1");
}

#[tokio::test]
async fn nothing_is_asked_about_a_room_whose_id_would_name_another_path() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    let rest = chat.handle.activities(1);
    let refused = RestError {
        code: None,
        status: None,
        message: "the room's id is not one a request can be made for".into(),
    };
    for bad in [".", "..", "/", "a/b", "../a"] {
        let room = RoomId::new(bad).unwrap();
        // The answer is there without anything of the server's.
        let ticket = tokio::time::timeout(WAIT, rest.room_ticket(&room)).await;
        assert_eq!(ticket, Ok(Err(refused.clone())), "{bad}");
        let end = tokio::time::timeout(WAIT, rest.end_room(&room)).await;
        assert_eq!(end, Ok(Err(refused.clone())), "{bad}");
    }
    server.nothing_for(QUIET).await;
}

#[tokio::test]
async fn a_refusal_keeps_the_servers_code_and_becomes_its_typed_error() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    let rest = chat.handle.activities(1);
    let other = |text: &str| ActivityError::Other(text.into());
    let cases = [
        (429, "rate_limited", ActivityError::TooFast),
        (409, "too_many_rooms", ActivityError::ChannelFull),
        (403, "missing_permission", ActivityError::Forbidden),
        (404, "room_not_found", ActivityError::RoomNotFound),
        (404, "channel_not_found", other("Said channel_not_found")),
        (404, "activity_not_found", other("Said activity_not_found")),
    ];
    for (status, code, typed) in cases {
        let refusal = json!({ "code": code, "message": format!("Said {code}") });
        let mut errors: Vec<RestError> = Vec::new();
        let answer = rest.list_activities();
        server.next().await.answer_json(status, refusal.clone());
        errors.extend(answer.await.err());
        let answer = rest.open_room(&id("20"), "uno");
        server.next().await.answer_json(status, refusal.clone());
        errors.extend(answer.await.err());
        let answer = rest.room_ticket(&room_id());
        server.next().await.answer_json(status, refusal.clone());
        errors.extend(answer.await.err());
        let answer = rest.end_room(&room_id());
        server.next().await.answer_json(status, refusal);
        errors.extend(answer.await.err());
        let expected = RestError {
            code: Some(code.into()),
            status: Some(status),
            message: format!("Said {code}"),
        };
        assert_eq!(errors, vec![expected; 4]);
        assert_eq!(ActivityError::from(errors.remove(0)), typed);
    }
}

#[tokio::test]
async fn a_request_without_a_proper_answer_says_why_and_has_no_code() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    let rest = chat.handle.activities(1);
    let failed = async |answer: RestFuture<RoomTicket>| {
        let error = answer.await.unwrap_err();
        assert_eq!((&error.code, error.status), (&None, None));
        ActivityError::from(error)
    };
    let other = |text: &str| ActivityError::Other(text.into());

    let answer = rest.room_ticket(&room_id());
    let stopping = json!({ "code": "unavailable", "message": "Shutting down" });
    server.next().await.answer_json(503, stopping);
    assert_eq!(failed(answer).await, other("Shutting down"));

    let answer = rest.room_ticket(&room_id());
    drop(server.next().await);
    let lost = "the server did not answer, or closed the connection";
    assert_eq!(failed(answer).await, other(lost));

    let answer = rest.room_ticket(&room_id());
    server.next().await.answer_json(200, json!({ "ttl_ms": 1 }));
    let unread = "the server's answer could not be understood";
    assert_eq!(failed(answer).await, other(unread));
}

#[tokio::test]
async fn a_request_fails_when_its_session_ends_or_is_not_the_live_one() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    let over = RestError {
        code: None,
        status: None,
        message: "the session is over".into(),
    };
    let another = chat.handle.activities(2).end_room(&room_id()).await;
    assert_eq!(another, Err(over.clone()));

    let rest = chat.handle.activities(1);
    let answer = rest.end_room(&room_id());
    let mut request = server.next().await;
    chat.tell(SessionLifecycle::SignedOut { epoch: 1 });
    assert_eq!(answer.await, Err(over.clone()));
    assert!(request.is_given_up());
    assert!(matches!(chat.next().await, ChatEvent::SessionClosed));

    // What was given out does not keep the core running.
    let Chat {
        handle,
        lifecycle,
        runner,
        ..
    } = chat;
    drop((handle, lifecycle));
    runner.await.unwrap();
    assert_eq!(rest.end_room(&room_id()).await, Err(over));
}

#[tokio::test]
async fn a_request_goes_out_though_nobody_waits_for_its_answer() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    drop(chat.handle.activities(1).end_room(&room_id()));
    let path = format!("/activities/rooms/{ROOM}");
    let (mut request, _) = server.expect("DELETE", &path).await;
    request.answer(204, b"");
}

#[tokio::test]
async fn a_video_asked_about_without_a_session_is_playable_without_a_title() {
    let (chat, _server, _tap) = Server::signed_in().await;
    let of_no_session = chat.handle.describe_video(2, "M7lc1UVf-VE").await;
    let nothing = Described {
        title: None,
        playable: true,
    };
    assert_eq!(of_no_session, nothing);
}
