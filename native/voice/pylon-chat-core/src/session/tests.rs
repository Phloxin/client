use std::{io::Read, net::TcpListener, thread};

use pylon_call_core::{AuthTiming, BusConfig, EventBus, auth::default_tls_config};
use serde::de::IgnoredAny;
use serde_json::json;

use super::*;

/// Answers each connection with the next of `answers`, and gives what was asked.
fn serve(answers: Vec<String>) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (asked, was_asked) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for answer in answers {
            let mut stream = listener.accept().unwrap().0;
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse().unwrap());
                if body.len() == length {
                    let line = head.lines().next().unwrap();
                    asked.send(format!("{line}|{body}")).unwrap();
                    break;
                }
            }
            std::io::Write::write_all(&mut stream, answer.as_bytes()).unwrap();
        }
    });
    (base, was_asked)
}

fn answer(status: &str, body: &str) -> String {
    let length = body.len();
    format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}")
}

/// The three shapes the requests of a session have: an answer that does not matter, a typed one,
/// and a refusal.
#[tokio::test]
async fn a_request_is_a_path_a_body_and_what_its_answer_becomes() {
    let (base, asked) = serve(vec![
        answer(
            "200 OK",
            r#"{"access_token":"at","client":{"id":"7","name":"x"}}"#,
        ),
        "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".into(),
        answer("200 OK", r#"{"user_ids":["8","9"]}"#),
        answer(
            "404 Not Found",
            r#"{"code":"message_not_found","message":"No such one"}"#,
        ),
    ]);
    let tls = default_tls_config();
    let timing = AuthTiming::default();
    let account = AccountSession::login_at_base(&tls, base, "me", "pw", "Test", timing)
        .await
        .unwrap();
    let config = BusConfig {
        ws_url: "ws://127.0.0.1:1/ws".into(),
        ..BusConfig::for_host("nowhere.test")
    };
    let bus = EventBus::start(tls, account.clone(), config);
    let (_tap, tapped) = unbounded_channel();
    let (posts, mut posted) = unbounded_channel();
    let mut session = Session::new(account, bus.sender(), tapped, Post::new(3, posts));
    let id = |text: &str| pylon_chat_api::Snowflake::parse(text).unwrap();
    let mut next = async || match posted.recv().await {
        Some((3, Posted::Event(event))) => event,
        _ => panic!("something else was posted"),
    };

    let channel = id("20");
    session.ask(
        Method::PUT,
        format!("/channels/{channel}/read-state"),
        Some(json!({ "last_acknowledged_message_id": "5" })),
        move |result: Result<IgnoredAny, _>| {
            result.ok().map(|_| ChatEvent::ReadStateUpdated {
                channel,
                last_acknowledged_message_id: None,
            })
        },
    );
    assert!(matches!(next().await, ChatEvent::ReadStateUpdated { .. }));

    #[derive(serde::Deserialize)]
    struct Users {
        user_ids: Vec<pylon_chat_api::ClientId>,
    }
    let (channel, message_id) = (id("20"), id("900"));
    session.ask(
        Method::GET,
        "/reactors".into(),
        None,
        move |result: Result<Users, _>| {
            [ChatEvent::ReactorsLoaded {
                channel,
                message_id,
                emoji: "a".into(),
                expected_count: 2,
                result: result.map(|users| users.user_ids),
            }]
        },
    );
    assert!(
        matches!(next().await, ChatEvent::ReactorsLoaded { result: Ok(ids), .. }
        if ids == [id("8"), id("9")])
    );

    let channel = id("20");
    session.ask(
        Method::DELETE,
        format!("/channels/{channel}/messages/900"),
        None,
        move |result: Result<IgnoredAny, _>| {
            result.err().map(|error| ChatEvent::DeleteFailed {
                req_id: 1,
                channel,
                error,
            })
        },
    );
    assert!(
        matches!(next().await, ChatEvent::DeleteFailed { error: RequestError::Refused { status: 404, code, message }, .. }
        if code == "message_not_found" && message == "No such one")
    );

    let asked: Vec<_> = asked.iter().skip(1).collect();
    assert_eq!(
        asked,
        [
            r#"PUT /channels/20/read-state HTTP/1.1|{"last_acknowledged_message_id":"5"}"#,
            "GET /reactors HTTP/1.1|",
            "DELETE /channels/20/messages/900 HTTP/1.1|"
        ]
    );
}
