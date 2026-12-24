mod common;

use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use common::{Chat, WAIT, id, log_in, serve, server_info};
use pylon_call_core::SessionLifecycle;
use pylon_chat_api::{ChatCommand, ChatCore, ChatEvent, ServerLimits};
use serde_json::json;

fn say(req_id: u64) -> ChatCommand {
    ChatCommand::SendMessage {
        req_id,
        channel: id("20"),
        content: "hi".into(),
        reply_to: None,
        attachments: Vec::new(),
    }
}

#[tokio::test]
async fn each_session_opens_first_and_closes_last_and_takes_only_its_own_commands() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let base = serve(move |mut request| {
        let body = String::from_utf8(request.body().unwrap()).unwrap();
        seen.lock().unwrap().push(body);
        request.answer_json(200, json!([{ "id": "900" }]));
    });
    let mut chat = Chat::start();
    let account = log_in(&base).await;
    let _first = chat.online(3, account.clone());
    // Of a session that is not, or not yet.
    chat.handle.send(4, say(1));
    chat.handle.send(3, say(2));
    assert!(
        matches!(chat.next_of_any().await, (3, ChatEvent::SessionOpened { me }) if me == id("7"))
    );
    assert!(matches!(
        chat.next_of_any().await,
        (3, ChatEvent::SendDone { req_id: 2, channel, message_id }) if channel == id("20") && message_id == id("900")
    ));
    chat.tell(SessionLifecycle::SignedOut { epoch: 3 });
    assert!(matches!(
        chat.next_of_any().await,
        (3, ChatEvent::SessionClosed)
    ));

    let _second = chat.online(4, account);
    // Late words about the first.
    chat.tell(SessionLifecycle::SignedOut { epoch: 3 });
    let info = server_info(json!({ "name": "S", "limits": { "about_chars": 1 } }));
    chat.tell(SessionLifecycle::ServerInfo { epoch: 3, info });
    chat.handle.send(3, say(5));
    chat.handle.send(4, say(6));
    assert!(matches!(
        chat.next_of_any().await,
        (4, ChatEvent::SessionOpened { .. })
    ));
    assert!(matches!(
        chat.next_of_any().await,
        (4, ChatEvent::SendDone { req_id: 6, .. })
    ));

    // The way in closes, and with it the session and the core.
    let Chat {
        handle,
        lifecycle,
        mut events,
        runner,
    } = chat;
    drop((handle, lifecycle));
    assert!(matches!(
        events.recv().await,
        Some((4, ChatEvent::SessionClosed))
    ));
    assert!(events.recv().await.is_none());
    runner.await.unwrap();
    assert_eq!(
        asked.lock().unwrap().len(),
        2,
        "a dropped command was carried out"
    );
}

#[tokio::test]
async fn a_request_in_flight_at_the_sign_out_is_given_up_and_yields_no_event() {
    let (arrived, was_asked) = mpsc::channel();
    let (closed, was_closed) = mpsc::channel();
    let base = serve(move |mut request| {
        request.body().unwrap();
        arrived.send(()).unwrap();
        closed.send(request.is_given_up()).unwrap();
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    chat.send(say(1));
    chat.send(ChatCommand::FetchAttachmentBytes {
        url: "/files/a".into(),
        max_bytes: 10,
    });
    tokio::task::spawn_blocking(move || {
        was_asked.recv().unwrap();
        was_asked.recv().unwrap();
    })
    .await
    .unwrap();
    chat.tell(SessionLifecycle::SignedOut { epoch: 1 });
    assert!(matches!(chat.next().await, ChatEvent::SessionClosed));
    let given_up = tokio::task::spawn_blocking(move || {
        was_closed.recv().unwrap() && was_closed.recv().unwrap()
    });
    assert!(given_up.await.unwrap());
    chat.nothing_for(Duration::from_millis(200)).await;
}

/// Each sign-out comes right after the server wrote an answer, another one each time, so that the
/// two race without any wait that a timer would have to keep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_of_a_session_follows_its_close_when_an_answer_races_the_sign_out() {
    const ROUNDS: u64 = 60;
    let (wrote, mut written) = tokio::sync::mpsc::unbounded_channel();
    let base = serve(move |mut request| {
        // One given up by the sign-out may be cut off anywhere.
        let Ok(body) = request.body() else { return };
        let body = String::from_utf8(body).unwrap();
        let of = body.split("round ").nth(1).unwrap().split('.').next();
        let epoch: u64 = of.unwrap().parse().unwrap();
        request.answer_json(200, json!([{ "id": "900" }]));
        let _ = wrote.send(epoch);
    });
    let mut chat = Chat::start();
    let account = log_in(&base).await;
    for epoch in 1..=ROUNDS {
        let _tap = chat.online(epoch, account.clone());
        for req_id in 0..8 {
            let ChatCommand::SendMessage {
                channel,
                reply_to,
                attachments,
                ..
            } = say(req_id)
            else {
                unreachable!()
            };
            let content = format!("round {epoch}.");
            let command = ChatCommand::SendMessage {
                req_id,
                channel,
                content,
                reply_to,
                attachments,
            };
            chat.handle.send(epoch, command);
        }
        let mut answers = epoch % 9;
        while answers > 0 {
            let of = tokio::time::timeout(WAIT, written.recv()).await;
            if of.expect("timed out waiting for an answer") == Some(epoch) {
                answers -= 1;
            }
        }
        chat.tell(SessionLifecycle::SignedOut { epoch });
    }
    let (mut last, mut answered) = (0, 0);
    while last < ROUNDS {
        match chat.next_of_any().await {
            (epoch, ChatEvent::SessionOpened { .. }) => assert_eq!(epoch, last + 1),
            (epoch, ChatEvent::SessionClosed) => last = epoch,
            (epoch, event) => {
                assert_eq!(epoch, last + 1, "after its close: {event:?}");
                assert!(matches!(event, ChatEvent::SendDone { .. }), "{event:?}");
                answered += 1;
            }
        }
    }
    chat.nothing_for(Duration::from_millis(200)).await;
    assert!(
        0 < answered && answered < ROUNDS * 8,
        "no race: {answered} answers"
    );
}

#[tokio::test]
async fn the_servers_limits_are_told_and_one_it_does_not_name_is_none() {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let info = server_info(json!({
        "name": "S",
        "limits": { "message_content_chars": 16384, "attachment_bytes": 524288000u64, "about_chars": "many" }
    }));
    chat.tell(SessionLifecycle::ServerInfo { epoch: 1, info });
    let ChatEvent::ServerLimits(limits) = chat.next().await else {
        panic!("no limits");
    };
    let expected = ServerLimits {
        message_content_chars: Some(16384),
        attachment_bytes: Some(524_288_000),
        ..ServerLimits::default()
    };
    assert_eq!(limits, expected);
}
