//! What a real server sent to two test accounts, kept in `fixtures/`, read by the chat core: the
//! shapes the other tests make up are these. Share links' tokens are taken out.

mod common;

use common::{Chat, dispatch, id, ready, serve};
use pylon_call_core::SessionLifecycle;
use pylon_chat_api::{
    AttachmentKind, ChatCommand, ChatEvent, FileFilter, MessageKind, RequestError, Secret,
};
use serde_json::Value;

const CHANNEL: &str = "390949465667665920";
const DM: &str = "394220114653741056";
const ME: &str = "390935916929089536";
const OTHER: &str = "390935935388221440";

macro_rules! fixture {
    ($name:literal) => {
        serde_json::from_str::<Value>(include_str!(concat!("fixtures/", $name, ".json"))).unwrap()
    };
}

#[tokio::test]
async fn the_servers_answers_read_as_the_chat_cores_events() {
    let base = serve(|mut request| {
        let _ = request.body();
        let path = request
            .path
            .split('?')
            .next()
            .unwrap_or_default()
            .to_owned();
        let (status, answer) = match (request.method.as_str(), path.as_str()) {
            ("GET", path) if path.ends_with("/messages") => (200, fixture!("history")),
            ("POST", path) if path.ends_with("/messages") => (200, fixture!("sent")),
            ("GET", path) if path.contains("/reactions/") => (200, fixture!("reactors")),
            ("GET", path) if path.ends_with("/files") => (200, fixture!("files")),
            ("POST", "/channels/dm") => (200, fixture!("dm")),
            ("POST", path) if path.ends_with("/poke") => (200, fixture!("poke")),
            ("POST", "/auth/password") => (403, fixture!("refusal")),
            ("GET", "/server") => (200, fixture!("server")),
            _ => (404, Value::Null),
        };
        request.answer_json(status, answer);
    });
    let mut chat = Chat::start_at(Some(base.clone()));
    let _tap = chat.signed_in(&base).await;
    let channel = id(CHANNEL);

    let info = serde_json::from_value(fixture!("server")).unwrap();
    chat.tell(SessionLifecycle::ServerInfo { epoch: 1, info });
    let ChatEvent::ServerLimits(limits) = chat.next().await else {
        panic!("no limits");
    };
    assert_eq!(limits.message_content_chars, Some(16384));
    assert_eq!(limits.attachment_bytes, Some(524_288_000));
    assert_eq!(limits.attachments_per_message, Some(10));
    assert_eq!(limits.image_bytes, Some(5_242_880));
    assert_eq!(limits.about_chars, Some(500));
    let ChatEvent::ActivitySupport(support) = chat.next().await else {
        panic!("nothing on the activities");
    };
    assert!(support.supported());

    chat.send(ChatCommand::LoadLatest {
        req_id: 1,
        channel: channel.clone(),
    });
    let ChatEvent::LatestPage {
        result: Ok((page, true)),
        ..
    } = chat.next().await
    else {
        panic!("the page does not read");
    };
    let [with_files, plain, reacted] = page.as_slice() else {
        panic!("{page:?}");
    };
    assert_eq!(with_files.channel_id, channel);
    assert_eq!(with_files.author_id, id(ME));
    let kinds: Vec<_> = with_files.attachments.iter().map(|it| it.kind).collect();
    assert_eq!(kinds, [AttachmentKind::File, AttachmentKind::Image]);
    let text = &with_files.attachments[0];
    assert!(
        text.url
            .starts_with("/files/attachments/channels/390949465667665920/")
    );
    assert!(text.filename.ends_with(" note #1 & 100% é.txt"));
    assert_eq!((text.public, &text.share_url), (false, &None));
    let reply = with_files.reply.as_ref().unwrap();
    assert_eq!(reply.message_id, reacted.id);
    assert_eq!(reply.content, reacted.content);
    assert!(!reply.deleted);
    assert_eq!(plain.reply, None);
    assert!(reacted.edited_timestamp_ms.is_some());
    assert_eq!(reacted.reactions.len(), 1);
    assert_eq!(
        (reacted.reactions[0].count, reacted.reactions[0].me),
        (1, true)
    );
    assert_eq!(reacted.reactions[0].emoji, "\u{1F469}\u{200D}\u{1F4BB}");

    chat.send(ChatCommand::SendMessage {
        req_id: 2,
        channel: channel.clone(),
        content: "x".into(),
        reply_to: None,
        attachments: Vec::new(),
    });
    assert!(matches!(
        chat.next().await,
        ChatEvent::SendDone { req_id: 2, message_id, .. } if message_id == with_files.id
    ));

    chat.send(ChatCommand::FetchReactors {
        channel: channel.clone(),
        message: reacted.id.clone(),
        emoji: reacted.reactions[0].emoji.clone(),
        expected_count: 1,
    });
    assert!(matches!(
        chat.next().await,
        ChatEvent::ReactorsLoaded { result: Ok(reactors), .. } if reactors == [id(ME)]
    ));

    chat.send(ChatCommand::ListChannelFiles {
        req_id: 3,
        channel,
        before: None,
        query: String::new(),
        filter: FileFilter::All,
    });
    let ChatEvent::ChannelFilesPage {
        result: Ok((files, false)),
        ..
    } = chat.next().await
    else {
        panic!("the files do not read");
    };
    let listed: Vec<_> = files
        .iter()
        .map(|it| (&it.file.id, &it.message_id, &it.uploader_id))
        .collect();
    let uploader = id(ME);
    let [first, second] = [&with_files.attachments[1].id, &with_files.attachments[0].id];
    assert_eq!(
        listed,
        [
            (first, &with_files.id, &uploader),
            (second, &with_files.id, &uploader)
        ]
    );

    chat.send(ChatCommand::OpenDm {
        recipient: id(OTHER),
    });
    assert!(matches!(
        chat.next().await,
        ChatEvent::DmOpened { result: Ok(dm), .. } if dm == id(DM)
    ));
    chat.send(ChatCommand::Poke {
        client: id(OTHER),
        content: String::new(),
    });
    assert!(matches!(
        chat.next().await,
        ChatEvent::PokeResult { result: Ok(dm), .. } if dm == id(DM)
    ));
    chat.send(ChatCommand::ChangePassword {
        req_id: 4,
        current_password: Secret::new("a".into()),
        new_password: Secret::new("b".into()),
    });
    assert!(matches!(
        chat.next().await,
        ChatEvent::PasswordChanged {
            result: Err(RequestError::Refused { status: 403, code, .. }), ..
        }
        if code == "invalid_password"
    ));
}

/// A dispatch that does not read is dropped, so each has to give its event.
#[tokio::test]
async fn the_servers_dispatches_read_as_the_chat_cores_events() {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    let Value::Array(events) = fixture!("events") else {
        panic!("no list");
    };
    let mut told = Vec::new();
    for event in &events {
        let kind = event["event"].as_str().unwrap();
        let data = event["data"].clone();
        let sent = match kind {
            "Ready" => ready(data, false),
            kind => dispatch(kind, data),
        };
        tap.send(sent).unwrap();
        told.push((kind.to_owned(), chat.next().await));
    }

    for (kind, event) in told {
        match (kind.as_str(), event) {
            (
                "Ready",
                ChatEvent::ReadyChat {
                    read_states,
                    channel_last_message,
                    extras,
                    ..
                },
            ) => {
                assert_eq!(read_states.get(&id(CHANNEL)), Some(&None));
                assert_eq!(channel_last_message.get(&id(CHANNEL)), Some(&None));
                let me = &extras[&id(ME)];
                assert_eq!(me.version.as_deref(), Some("chat-smoke"));
                assert_eq!(me.device.as_deref(), Some("desktop"));
                // A client that is offline is said to run an "unknown" version.
                assert_eq!(extras[&id(OTHER)].version, None);
                assert!(extras[&id(OTHER)].last_seen_ms.is_some());
            }
            ("MessageCreated", ChatEvent::MessageCreated(message)) => {
                if message.kind == MessageKind::Poke {
                    assert_eq!(message.channel_id, id(DM));
                } else {
                    assert_eq!(message.attachments.len(), 2);
                    assert!(message.reply.is_some());
                }
            }
            ("MessageUpdated", ChatEvent::MessageUpdated { message, .. }) => {
                let public: Vec<_> = message
                    .attachments
                    .iter()
                    .filter(|it| it.public)
                    .filter_map(|it| it.share_url.as_deref())
                    .collect();
                assert_eq!(public, [format!("{base}/shared/removed")]);
            }
            (
                "ReactionAdded" | "ReactionRemoved",
                ChatEvent::ReactionChanged { client, added, .. },
            ) => {
                assert_eq!(client, id(ME));
                assert_eq!(added, kind == "ReactionAdded");
            }
            (
                "ReadStateUpdated",
                ChatEvent::ReadStateUpdated {
                    channel,
                    last_acknowledged_message_id: Some(_),
                },
            ) => assert_eq!(channel, id(CHANNEL)),
            ("TypingStarted", ChatEvent::TypingStarted { client, .. }) => {
                assert_eq!(client, id(ME));
            }
            ("PresenceUpdate", ChatEvent::ExtraChanged { client, extra }) => {
                assert_eq!(client, id(ME));
                assert!(extra.status_message.is_some() && extra.status_expires_at_ms.is_some());
            }
            ("ClientModified", ChatEvent::ExtraChanged { client, extra }) => {
                assert_eq!(client, id(ME));
                assert!(extra.about.is_some());
            }
            ("MessageDeleted", ChatEvent::MessageDeleted { .. }) => {}
            (kind, event) => panic!("{kind} gave {event:?}"),
        }
    }
}
