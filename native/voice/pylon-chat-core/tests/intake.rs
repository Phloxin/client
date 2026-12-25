//! What the event socket says, in the shapes the server's own event types serialize to.

mod common;

use std::{collections::BTreeMap, sync::Arc};

use common::{Chat, dispatch, id, logs, ready, serve, serve_ahead};
use pylon_call_core::{BusEvent, SessionLifecycle};
use pylon_chat_api::{
    ActivityCard, AttachmentKind, ChatEvent, Embed, Message, MessageKind, Poll, ProfileExtra,
    Reaction, ReplyPreview, RoomId,
};
use pylon_voice_signal::events::EventFrame;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

fn client(client: &str, name: &str, about: Value) -> Value {
    json!({ "id": client, "name": name, "avatar": "", "about": about, "role_ids": [], "vanity": [] })
}

fn presence(client: &str, status: &str, message: Value, device: &str, version: &str) -> Value {
    json!({
        "client_id": client, "status": status, "status_message": message,
        "status_expires_at": null, "last_seen": null,
        "client_type": { "device": device, "version": version }
    })
}

fn channel(channel: &str, last: Value) -> Value {
    json!({
        "id": channel, "name": "general", "description": null, "channel_icon": "",
        "type": "voice", "user_limit": null, "position": 0, "last_message_id": last,
        "participant_ids": null, "overwrites": [], "parent_id": null, "owner_id": null,
        "root_message_id": null, "archived": false
    })
}

fn message(kind: &str, more: Value) -> Value {
    let mut message = json!({
        "id": "900", "channel_id": "20", "author": "8", "kind": kind, "content": "hi",
        "embeds": [], "attachments": [], "reactions": [], "mention_everyone": false,
        "mentions": [], "message_reference": null, "referenced_message": null,
        "timestamp": 1_729_700_000_000u64, "edited_timestamp": null
    });
    for (key, value) in more.as_object().unwrap() {
        message[key] = value.clone();
    }
    message
}

fn plain() -> Message {
    Message {
        id: id("900"),
        channel_id: id("20"),
        author_id: id("8"),
        kind: MessageKind::Default,
        content: "hi".into(),
        timestamp_ms: 1_729_700_000_000,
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

fn first_ready() -> Value {
    json!({
        "clients": [client("7", "me", Value::Null), client("8", "bo", json!("I am Bo"))],
        "voice_states": [],
        "channels": [channel("20", json!("899")), channel("21", Value::Null)],
        "read_states": [
            { "channel_id": "20", "last_acknowledged_message_id": "850" },
            { "channel_id": "21", "last_acknowledged_message_id": null }
        ],
        "presences": [
            presence("7", "online", Value::Null, "desktop", "0.1.9 (Linux)"),
            {
                "client_id": "8", "status": "offline", "status_message": "away for lunch",
                "status_expires_at": 1_729_700_360_000u64, "last_seen": 1_729_700_000_000u64,
                "client_type": { "device": "unknown", "version": "unknown" }
            }
        ],
        "streams": [], "rings": [], "rooms": []
    })
}

async fn after_ready() -> (Chat, UnboundedSender<BusEvent>) {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    tap.send(ready(first_ready(), false)).unwrap();
    assert!(matches!(
        chat.next().await,
        ChatEvent::ReadyChat {
            was_resync: false,
            ..
        }
    ));
    (chat, tap)
}

fn extra(about: Option<&str>, message: Option<&str>, version: Option<&str>) -> ProfileExtra {
    ProfileExtra {
        about: about.map(str::to_owned),
        status_message: message.map(str::to_owned),
        version: version.map(str::to_owned),
        device: version.map(|_| "desktop".to_owned()),
        ..ProfileExtra::default()
    }
}

#[tokio::test]
async fn ready_gives_the_read_states_the_newest_messages_and_everybodys_extras() {
    const HOUR: i64 = 3_600_000;
    let base = serve_ahead(HOUR as u64, |_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    for resync in [false, true] {
        tap.send(ready(first_ready(), resync)).unwrap();
        let ChatEvent::ReadyChat {
            was_resync,
            read_states,
            channel_last_message,
            extras,
            rooms,
            server_clock_offset_ms,
        } = chat.next().await
        else {
            panic!("no Ready");
        };
        assert_eq!(was_resync, resync);
        assert!(rooms.is_empty());
        // Behind by as long as the login's answer was on its way, which here is next to nothing.
        let offset = server_clock_offset_ms.unwrap();
        assert!((HOUR - 2_000..=HOUR).contains(&offset), "{offset}");
        assert_eq!(
            read_states,
            BTreeMap::from([(id("20"), Some(id("850"))), (id("21"), None)])
        );
        assert_eq!(
            channel_last_message,
            BTreeMap::from([(id("20"), Some(id("899"))), (id("21"), None)])
        );
        let bo = ProfileExtra {
            about: Some("I am Bo".into()),
            status_message: Some("away for lunch".into()),
            status_expires_at_ms: Some(1_729_700_360_000),
            last_seen_ms: Some(1_729_700_000_000),
            version: None,
            device: None,
        };
        let me = extra(None, None, Some("0.1.9 (Linux)"));
        assert_eq!(extras, BTreeMap::from([(id("7"), me), (id("8"), bo)]));
    }
}

#[tokio::test]
async fn a_message_keeps_what_the_server_says_of_it() {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    let file = |public: Value| {
        json!({
            "id": "50", "filename": "a b.png", "description": "a cat", "url": "/files/attachments/x.png",
            "public_url": public, "content_type": "image/png", "size": 12
        })
    };
    let full = message(
        "default",
        json!({
            "content": "look <@7>", "mentions": ["7"], "mention_everyone": true,
            "edited_timestamp": 1_729_700_005_000u64,
            "embeds": [{ "title": "T", "description": null, "url": null, "thumbnail": null, "image": null, "video": null }],
            "attachments": [file(json!("/shared/tok")), file(Value::Null)],
            "reactions": [
                { "count": 3, "me": true, "emoji": { "type": "basic", "value": "👍" } },
                { "count": 1, "me": false, "emoji": { "type": "custom", "id": "1", "url": "/x" } }
            ],
            "message_reference": { "message_id": "899", "channel_id": "20" },
            "referenced_message": message("call_ended", json!({ "id": "899", "call": { "duration_ms": 61000 }, "attachments": [file(Value::Null)] })),
        }),
    );
    tap.send(dispatch("MessageCreated", full.clone())).unwrap();
    let ChatEvent::MessageCreated(created) = chat.next().await else {
        panic!("no message");
    };
    let mut files = created.attachments.iter();
    let public = files.next().unwrap();
    assert_eq!(public.share_url, Some(format!("{base}/shared/tok")));
    assert!(public.public);
    assert_eq!(public.url, "/files/attachments/x.png");
    assert_eq!(public.kind, AttachmentKind::Image);
    assert_eq!(public.description.as_deref(), Some("a cat"));
    let private = files.next().unwrap();
    assert_eq!((private.public, &private.share_url), (false, &None));
    let expected = Message {
        content: "look <@7>".into(),
        mentions: vec![id("7")],
        mention_everyone: true,
        edited_timestamp_ms: Some(1_729_700_005_000),
        embeds: vec![Embed {
            title: Some("T".into()),
            description: None,
            url: None,
            image: None,
            thumbnail: None,
            video: None,
        }],
        attachments: created.attachments.clone(),
        reactions: vec![Reaction {
            emoji: "👍".into(),
            count: 3,
            me: true,
            reactors: Vec::new(),
            reactors_loaded: false,
        }],
        reply: Some(ReplyPreview {
            message_id: id("899"),
            author_id: Some(id("8")),
            kind: MessageKind::CallEnded,
            content: "hi".into(),
            attachment_count: 1,
            has_embeds: false,
            call_duration_ms: Some(61000),
            label: None,
            deleted: false,
        }),
        ..plain()
    };
    assert_eq!(created, expected);

    tap.send(dispatch("MessageUpdated", full)).unwrap();
    let ChatEvent::MessageUpdated {
        channel,
        message: updated,
    } = chat.next().await
    else {
        panic!("no update");
    };
    assert_eq!((channel, updated), (id("20"), expected));

    let gone = message(
        "default",
        json!({ "message_reference": { "message_id": "1", "channel_id": "20" } }),
    );
    tap.send(dispatch("MessageCreated", gone)).unwrap();
    let ChatEvent::MessageCreated(reply) = chat.next().await else {
        panic!("no reply");
    };
    let reply = reply.reply.unwrap();
    assert!(reply.deleted && reply.author_id.is_none() && reply.message_id == id("1"));
}

#[tokio::test]
async fn every_kind_of_message_comes_with_its_label_or_length_and_a_new_kind_is_unknown() {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    let activity =
        json!({ "activity": { "room_id": "r", "activity_id": "chess", "name": "Chess" } });
    let poll = json!({ "interactable": {
        "type": "poll", "generation": 1, "question": "Lunch?", "answers": [], "allow_multi_answer": false,
        "allow_custom_answers": false, "anonymous": false, "total_voters": 0, "expires_at": 10, "closed_at": null
    } });
    let cases = [
        (
            message("default", json!({})),
            MessageKind::Default,
            None,
            None,
        ),
        (message("poke", json!({})), MessageKind::Poke, None, None),
        (
            message("call_started", json!({})),
            MessageKind::CallStarted,
            None,
            None,
        ),
        (
            message("call_ended", json!({ "call": { "duration_ms": 5 } })),
            MessageKind::CallEnded,
            Some(5),
            None,
        ),
        (
            message("activity", activity),
            MessageKind::Activity,
            None,
            Some("Chess"),
        ),
        (
            message("interactable", poll),
            MessageKind::Interactable,
            None,
            Some("Lunch?"),
        ),
        (
            message("sticker", json!({ "sticker": { "id": 1 } })),
            MessageKind::Unknown,
            None,
            None,
        ),
    ];
    for (data, kind, call_duration_ms, label) in cases {
        tap.send(dispatch("MessageCreated", data)).unwrap();
        let ChatEvent::MessageCreated(created) = chat.next().await else {
            panic!("no message");
        };
        let label = label.map(str::to_owned);
        assert_eq!(
            created,
            Message {
                kind,
                call_duration_ms,
                label,
                activity: (kind == MessageKind::Activity).then(|| ActivityCard {
                    room_id: RoomId::new("r").unwrap(),
                    activity_id: "chess".into(),
                    name: "Chess".into(),
                    ended: None,
                }),
                // The one kind here that carries a poll.
                poll: (kind == MessageKind::Interactable).then(|| {
                    Arc::new(Poll {
                        generation: 1,
                        question: "Lunch?".into(),
                        answers: Vec::new(),
                        multi: false,
                        custom: false,
                        anonymous: false,
                        voters: 0,
                        expires_at_ms: 10,
                        closed_at_ms: None,
                        mine: None,
                    })
                }),
                ..plain()
            }
        );
    }
}

#[tokio::test]
async fn each_dispatch_of_chat_becomes_its_event() {
    let (mut chat, tap) = after_ready().await;
    let reaction = json!({
        "channel_id": "20", "message_id": "900", "user_id": "8",
        "emoji": { "type": "basic", "value": "🍅" }
    });
    let told = [
        (
            "MessageDeleted",
            json!({ "channel_id": "20", "id": "900", "last_message_id": null }),
        ),
        ("ReactionAdded", reaction.clone()),
        ("ReactionRemoved", reaction),
        (
            "ReadStateUpdated",
            json!({ "channel_id": "20", "last_acknowledged_message_id": "900" }),
        ),
        (
            "TypingStarted",
            json!({ "channel_id": "20", "client_id": "8", "timestamp": 1_729_700_000_000u64 }),
        ),
        ("ChannelCreated", channel("22", Value::Null)),
        ("ChannelUpdated", channel("20", json!("901"))),
        ("NewUser", client("9", "cy", json!("new here"))),
        (
            "ClientKicked",
            json!({ "client": client("8", "bo", Value::Null), "reason": "spam" }),
        ),
        (
            "ClientBanned",
            json!({ "client": client("8", "bo", Value::Null), "expires_at": null, "reason": null }),
        ),
        // The call core's, one of nobody here, and one of a server newer than this client.
        ("VoiceStateUpdate", json!({})),
        ("ClientRemoved", client("9", "cy", Value::Null)),
        ("SomethingNew", json!({ "a": 1 })),
        (
            "MessageDeleted",
            json!({ "channel_id": "21", "id": "2", "last_message_id": "1" }),
        ),
    ];
    for (kind, data) in told {
        tap.send(dispatch(kind, data)).unwrap();
    }
    assert!(
        matches!(chat.next().await, ChatEvent::MessageDeleted { channel, message_id, last_message_id: None }
        if channel == id("20") && message_id == id("900"))
    );
    for wanted in [true, false] {
        assert!(
            matches!(chat.next().await, ChatEvent::ReactionChanged { channel, message_id, emoji, client, added }
            if channel == id("20") && message_id == id("900") && emoji == "🍅" && client == id("8") && added == wanted)
        );
    }
    assert!(
        matches!(chat.next().await, ChatEvent::ReadStateUpdated { channel, last_acknowledged_message_id }
        if channel == id("20") && last_acknowledged_message_id == Some(id("900")))
    );
    assert!(
        matches!(chat.next().await, ChatEvent::TypingStarted { channel, client, at_unix_ms }
        if channel == id("20") && client == id("8") && at_unix_ms > 1_729_700_000_000)
    );
    assert!(
        matches!(chat.next().await, ChatEvent::ChannelUpdated { channel, created: true, last_message_id: None }
        if channel == id("22"))
    );
    assert!(
        matches!(chat.next().await, ChatEvent::ChannelUpdated { channel, created: false, last_message_id }
        if channel == id("20") && last_message_id == Some(id("901")))
    );
    assert!(
        matches!(chat.next().await, ChatEvent::NewUserJoined { client, name, .. }
        if client == id("9") && name == "cy")
    );
    assert!(
        matches!(chat.next().await, ChatEvent::ExtraChanged { client, extra: told }
        if client == id("9") && told == extra(Some("new here"), None, None))
    );
    assert!(
        matches!(chat.next().await, ChatEvent::MemberKicked { client, name, reason, .. }
        if client == id("8") && name == "bo" && reason.as_deref() == Some("spam"))
    );
    assert!(
        matches!(chat.next().await, ChatEvent::MemberBanned { client, name, reason: None, .. }
        if client == id("8") && name == "bo")
    );
    assert!(
        matches!(chat.next().await, ChatEvent::MessageDeleted { channel, .. } if channel == id("21"))
    );
}

#[tokio::test]
async fn a_dispatch_that_does_not_read_is_dropped_with_one_warning_that_quotes_nothing() {
    let logs = logs();
    let (mut chat, tap) = after_ready().await;
    let malformed = [
        json!({ "channel_id": "what bo wrote" }),
        json!([]),
        json!("what bo wrote"),
        Value::Null,
    ];
    for data in malformed {
        tap.send(dispatch("ReadStateUpdated", data)).unwrap();
    }
    let good = json!({ "channel_id": "20", "last_acknowledged_message_id": null });
    tap.send(dispatch("ReadStateUpdated", good)).unwrap();
    assert!(matches!(
        chat.next().await,
        ChatEvent::ReadStateUpdated {
            last_acknowledged_message_id: None,
            ..
        }
    ));
    let logs = logs.lock().unwrap();
    let ours = logs
        .iter()
        .filter(|(_, line)| line.starts_with("pylon_chat_core"));
    let warned: Vec<_> = ours
        .filter(|(level, line)| *level <= tracing::Level::WARN && line.contains("ReadStateUpdated"))
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(!logs.iter().any(|(_, line)| line.contains("bo wrote")));
}

#[tokio::test]
async fn a_change_of_the_profile_and_one_of_the_presence_keep_what_the_other_told() {
    let (mut chat, tap) = after_ready().await;
    let steps = [
        (
            "ClientModified",
            client("7", "me", json!("about me")),
            Some(extra(Some("about me"), None, Some("0.1.9 (Linux)"))),
        ),
        (
            "PresenceUpdate",
            presence("7", "away", json!("brb"), "desktop", "0.2.0"),
            Some(extra(Some("about me"), Some("brb"), Some("0.2.0"))),
        ),
        // Only the status, which the directory tells, and only the name.
        (
            "PresenceUpdate",
            presence("7", "online", json!("brb"), "desktop", "0.2.0"),
            None,
        ),
        (
            "ClientModified",
            client("7", "myself", json!("about me")),
            None,
        ),
        (
            "ClientModified",
            client("7", "me", Value::Null),
            Some(extra(None, Some("brb"), Some("0.2.0"))),
        ),
        // Somebody whose presence comes before the rest of them.
        (
            "PresenceUpdate",
            presence("9", "online", json!("hello"), "desktop", "1"),
            Some(extra(None, Some("hello"), Some("1"))),
        ),
        (
            "ClientModified",
            client("9", "cy", json!("cy")),
            Some(extra(Some("cy"), Some("hello"), Some("1"))),
        ),
    ];
    for (kind, data, expected) in steps {
        let of = id(data["client_id"].as_str().or(data["id"].as_str()).unwrap());
        tap.send(dispatch(kind, data)).unwrap();
        let Some(expected) = expected else { continue };
        let ChatEvent::ExtraChanged { client, extra } = chat.next().await else {
            panic!("no change");
        };
        assert_eq!((client, extra), (of, expected));
    }
    chat.nothing_for(std::time::Duration::from_millis(100))
        .await;
}

#[tokio::test]
async fn everybodys_presence_after_a_resume_gives_way_to_what_the_socket_told_since() {
    let (mut chat, tap) = after_ready().await;
    let joined = client("9", "cy", json!("cy"));
    let session_id = id("3001");
    // Before the resume, so older than the answer.
    tap.send(dispatch(
        "PresenceUpdate",
        presence("7", "online", json!("old"), "desktop", "1"),
    ))
    .unwrap();
    tap.send(BusEvent::Reconnecting {
        attempt: 1,
        reason: "lost".into(),
    })
    .unwrap();
    tap.send(BusEvent::Connected {
        session_id,
        resumed: true,
    })
    .unwrap();
    // After it.
    tap.send(dispatch(
        "PresenceUpdate",
        presence("8", "online", json!("newer"), "desktop", "2"),
    ))
    .unwrap();
    tap.send(dispatch("NewUser", joined)).unwrap();
    tap.send(dispatch(
        "ClientBanned",
        json!({ "client": client("10", "di", Value::Null), "expires_at": null, "reason": null }),
    ))
    .unwrap();
    // The answer is told on another way than the socket's events, and may be read first.
    let answer = [
        presence("7", "online", json!("fetched"), "desktop", "3"),
        presence("8", "online", json!("older"), "desktop", "1"),
        presence("10", "online", json!("banned"), "desktop", "1"),
    ];
    let presences = answer
        .map(|it| serde_json::from_value(it).unwrap())
        .to_vec();
    chat.tell(SessionLifecycle::Presences {
        epoch: 1,
        presences,
    });
    let synced = loop {
        if let ChatEvent::ExtrasSynced(synced) = chat.next().await {
            break synced;
        }
    };
    let expected = BTreeMap::from([
        (id("7"), extra(None, Some("fetched"), Some("3"))),
        (id("8"), extra(Some("I am Bo"), Some("newer"), Some("2"))),
        (id("9"), extra(Some("cy"), None, None)),
    ]);
    assert_eq!(synced, expected);
}

#[tokio::test]
async fn a_refusal_on_the_socket_is_told_only_when_it_answers_a_frame_of_chat() {
    let (mut chat, tap) = after_ready().await;
    let refusal = |nonce: Option<&str>, op: u32| {
        BusEvent::Frame(EventFrame {
            op: 0,
            data: json!({ "op": op, "code": "invalid_payload", "message": "No" }),
            nonce: nonce.map(str::to_owned),
            seq: None,
            event: None,
        })
    };
    tap.send(refusal(None, 6)).unwrap();
    tap.send(refusal(Some("c-4"), 5)).unwrap();
    tap.send(refusal(Some("p-1"), 6)).unwrap();
    tap.send(refusal(Some("p-2"), 99)).unwrap();
    assert!(matches!(chat.next().await, ChatEvent::PresenceFailed { message } if message == "No"));
    assert!(
        matches!(chat.next().await, ChatEvent::ServerError { code, message }
        if code == "invalid_payload" && message == "No")
    );
}
