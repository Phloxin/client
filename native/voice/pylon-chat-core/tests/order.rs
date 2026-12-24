//! The order in which messages go out.

mod common;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{Chat, Request, WAIT, id, serve};
use pylon_chat_api::{ChatCommand, ChatEvent, PendingUpload, RequestError, UploadSource};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const QUIET: Duration = Duration::from_millis(300);

fn text(req_id: u64, channel: &str, content: &str) -> ChatCommand {
    ChatCommand::SendMessage {
        req_id,
        channel: id(channel),
        content: content.into(),
        reply_to: None,
        attachments: Vec::new(),
    }
}

fn file(req_id: u64, content: &str) -> ChatCommand {
    ChatCommand::SendMessage {
        req_id,
        channel: id("20"),
        content: content.into(),
        reply_to: None,
        attachments: vec![PendingUpload {
            source: UploadSource::Bytes(Arc::from(&b"abc"[..])),
            filename: "a.txt".into(),
            content_type: "text/plain".into(),
            size: 3,
            description: String::new(),
            public: false,
        }],
    }
}

/// A message's request as the server has it, and its text.
struct Sent {
    request: Request,
    content: String,
}

impl Sent {
    fn answer(&mut self, status: u16) {
        let body = match status {
            200 => json!([{ "id": "900" }]),
            _ => json!({ "code": "bad_request", "message": "no" }),
        };
        self.request.answer_json(status, body);
    }
}

struct Server(UnboundedReceiver<Sent>);

impl Server {
    async fn signed_in() -> (Chat, Server) {
        let (tx, sent) = unbounded_channel();
        let base = serve(move |mut request| {
            let body = String::from_utf8(request.body().unwrap()).unwrap();
            let from = body.find("{\"").unwrap();
            let to = from + body[from..].find("\r\n").unwrap();
            let json: serde_json::Value = serde_json::from_str(&body[from..to]).unwrap();
            let content = json["content"].as_str().unwrap().to_owned();
            let _ = tx.send(Sent { request, content });
        });
        let mut chat = Chat::start();
        let _tap = chat.signed_in(&base).await;
        (chat, Server(sent))
    }

    async fn expect(&mut self, content: &str) -> Sent {
        let sent = tokio::time::timeout(WAIT, self.0.recv())
            .await
            .expect("timed out waiting for a message")
            .expect("the server ended");
        assert_eq!(sent.content, content);
        sent
    }

    async fn nothing_for(&mut self, time: Duration) {
        if let Ok(Some(sent)) = tokio::time::timeout(time, self.0.recv()).await {
            panic!("sent {}", sent.content);
        }
    }
}

async fn done(chat: &mut Chat) -> u64 {
    loop {
        match chat.next().await {
            ChatEvent::SendDone { req_id, .. } | ChatEvent::SendFailed { req_id, .. } => {
                return req_id;
            }
            ChatEvent::UploadProgress { .. } => {}
            event => panic!("{event:?}"),
        }
    }
}

#[tokio::test]
async fn two_quick_texts_arrive_in_order_although_the_first_answer_is_slow() {
    let (mut chat, mut server) = Server::signed_in().await;
    for (req_id, content) in [(1, "one"), (2, "two"), (3, "three")] {
        chat.send(text(req_id, "20", content));
    }
    // Another channel does not wait for this one.
    chat.send(text(4, "21", "elsewhere"));
    let mut first = [
        server.0.recv().await.unwrap(),
        server.0.recv().await.unwrap(),
    ];
    first.sort_by_key(|sent| sent.content.clone());
    let [mut elsewhere, mut one] = first;
    assert_eq!(
        (elsewhere.content.as_str(), one.content.as_str()),
        ("elsewhere", "one")
    );
    server.nothing_for(QUIET).await;

    elsewhere.answer(200);
    assert_eq!(done(&mut chat).await, 4);
    server.nothing_for(QUIET).await;

    one.answer(200);
    let mut two = server.expect("two").await;
    assert_eq!(done(&mut chat).await, 1);
    server.nothing_for(QUIET).await;
    two.answer(200);
    server.expect("three").await.answer(200);
    assert_eq!(done(&mut chat).await, 2);
    assert_eq!(done(&mut chat).await, 3);

    // With none out, the next goes at once.
    chat.send(text(5, "20", "later"));
    server.expect("later").await.answer(200);
    assert_eq!(done(&mut chat).await, 5);
}

#[tokio::test]
async fn a_refused_text_lets_the_next_go() {
    let (mut chat, mut server) = Server::signed_in().await;
    chat.send(text(1, "20", "one"));
    chat.send(text(2, "20", "two"));
    let mut one = server.expect("one").await;
    server.nothing_for(QUIET).await;
    one.answer(400);
    server.expect("two").await.answer(200);
    assert_eq!(done(&mut chat).await, 1);
    assert_eq!(done(&mut chat).await, 2);
}

#[tokio::test]
async fn a_file_upload_neither_holds_up_a_later_text_nor_waits_for_an_earlier_one() {
    let (mut chat, mut server) = Server::signed_in().await;
    chat.send(file(1, "with a file"));
    let mut upload = server.expect("with a file").await;
    chat.send(text(2, "20", "text"));
    let mut text_out = server.expect("text").await;
    // The text is out and unanswered; a file goes all the same.
    chat.send(file(3, "another file"));
    server.expect("another file").await.answer(200);
    assert_eq!(done(&mut chat).await, 3);
    text_out.answer(200);
    assert_eq!(done(&mut chat).await, 2);
    upload.answer(200);
    assert_eq!(done(&mut chat).await, 1);
}

/// The first request is slow on its way, the second is not.
#[tokio::test]
async fn the_last_of_two_edits_is_what_the_message_says() {
    let says = Arc::new(Mutex::new((0, String::new())));
    let written = Arc::clone(&says);
    let base = serve(move |mut request| {
        let content = request.body_json()["content"].as_str().unwrap().to_owned();
        if content == "first edit" {
            std::thread::sleep(Duration::from_millis(500));
        }
        let mut says = written.lock().unwrap();
        *says = (says.0 + 1, content);
        drop(says);
        request.answer_json(200, json!({}));
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    for (req_id, content) in [(1, "first edit"), (2, "second edit")] {
        chat.send(ChatCommand::EditMessage {
            req_id,
            channel: id("20"),
            message: id("900"),
            content: content.into(),
        });
    }
    chat.nothing_for(Duration::from_millis(1500)).await;
    assert_eq!(*says.lock().unwrap(), (2, "second edit".to_owned()));
}

/// The first is never answered, so only its cancellation can let the second go. The third waits
/// for the second, not for the first.
#[tokio::test]
async fn a_cancelled_first_text_lets_the_second_go_and_a_cancelled_waiting_one_is_left_out() {
    let (mut chat, mut server) = Server::signed_in().await;
    for (req_id, content) in [(1, "one"), (2, "two"), (3, "three"), (4, "four")] {
        chat.send(text(req_id, "20", content));
    }
    let _one = server.expect("one").await;
    // A waiting one is taken out without a request, and the others keep their places.
    chat.send(ChatCommand::CancelSend { req_id: 3 });
    server.nothing_for(QUIET).await;
    chat.send(ChatCommand::CancelSend { req_id: 1 });
    let mut two = server.expect("two").await;
    server.nothing_for(QUIET).await;
    two.answer(200);
    server.expect("four").await.answer(200);
    assert_eq!(done(&mut chat).await, 2);
    assert_eq!(done(&mut chat).await, 4);
    server.nothing_for(QUIET).await;
    chat.nothing_for(QUIET).await;
}

#[tokio::test]
async fn a_text_that_is_never_answered_fails_after_30_seconds_and_the_next_goes() {
    let (mut chat, mut server) = Server::signed_in().await;
    chat.send(text(1, "20", "one"));
    chat.send(text(2, "20", "two"));
    let _never_answered = server.expect("one").await;

    // Simulated time: it moves on by itself to whatever is due next.
    tokio::time::pause();
    let from = tokio::time::Instant::now();
    let event = tokio::time::timeout(Duration::from_secs(600), chat.events.recv()).await;
    let waited = from.elapsed();
    tokio::time::resume();

    let Ok(Some((
        _,
        ChatEvent::SendFailed {
            req_id: 1, error, ..
        },
    ))) = event
    else {
        panic!("{event:?}");
    };
    assert!(matches!(error, RequestError::NoAnswer(_)), "{error:?}");
    let about = Duration::from_secs(29)..=Duration::from_secs(31);
    assert!(about.contains(&waited), "after {waited:?}");
    server.expect("two").await.answer(200);
    assert_eq!(done(&mut chat).await, 2);
}

/// The limit on a text is not one on a message with files.
#[tokio::test]
async fn a_message_with_files_waits_longer_than_a_text_may() {
    let (mut chat, mut server) = Server::signed_in().await;
    chat.send(file(1, "with a file"));
    let mut upload = server.expect("with a file").await;

    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(45)).await;
    // The body is out, which is all that may have been told.
    while let Ok((_, event)) = chat.events.try_recv() {
        assert!(
            matches!(event, ChatEvent::UploadProgress { .. }),
            "given up: {event:?}"
        );
    }
    tokio::time::resume();

    upload.answer(200);
    assert_eq!(done(&mut chat).await, 1);
}
