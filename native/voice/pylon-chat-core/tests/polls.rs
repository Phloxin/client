//! Polls: how one is sent, what is asked of it, and what the server says of it. The answers are
//! written after `PollApiObject` of `src/api/response.rs` and the routes of
//! `src/api/handlers/polls.rs` and `channel.rs` of the server.

mod common;

#[path = "common/asked.rs"]
mod asked;
#[path = "common/form.rs"]
mod form;

use asked::{QUIET, Server};
use common::{dispatch, id, ready};
use form::parse;
use pylon_chat_api::{
    ChatCommand, ChatEvent, Poll, PollAnswer, PollAsk, PollDraft, PollOption, RequestError,
};
use serde_json::{Value, json};

/// `PollAnswerApiObject`.
fn option(option: &str, text: &str, emoji: Value, count: u32) -> Value {
    let mut value = json!({
        "id": option, "text": text, "created_by": "7", "is_custom": false, "count": count,
        "voter_preview_ids": ["7"]
    });
    // Left out of the server's JSON when there is none.
    if !emoji.is_null() {
        value["emoji"] = emoji;
    }
    value
}

/// A poll as a vote answers with it: without a `type`, and with our votes.
fn poll_body(generation: u64, mine: Option<Value>) -> Value {
    let mut value = json!({
        "generation": generation, "question": "Lunch?",
        "answers": [
            option("61", "Pizza", json!({ "type": "basic", "value": "🍕" }), 2),
            option("62", "Soup", Value::Null, 0),
            { "id": "63", "text": "Gone", "created_by": null, "is_custom": true, "count": 0,
              "voter_preview_ids": [], "emoji": { "type": "custom", "id": "1", "url": "/x" } },
        ],
        "allow_multi_answer": true, "allow_custom_answers": true, "anonymous": false,
        "total_voters": 2, "expires_at": 900, "closed_at": null
    });
    if let Some(mine) = mine {
        value["my_answer_ids"] = mine;
    }
    value
}

fn poll(generation: u64, mine: Option<&[&str]>) -> Poll {
    let option = |of: &str, text: &str, emoji: Option<&str>, count| PollOption {
        id: id(of),
        text: text.into(),
        emoji: emoji.map(str::to_owned),
        by: Some(id("7")),
        custom: false,
        count,
        preview: vec![id("7")],
    };
    Poll {
        generation,
        question: "Lunch?".into(),
        answers: vec![
            option("61", "Pizza", Some("🍕"), 2),
            option("62", "Soup", None, 0),
            PollOption {
                by: None,
                custom: true,
                preview: Vec::new(),
                ..option("63", "Gone", None, 0)
            },
        ],
        multi: true,
        custom: true,
        anonymous: false,
        voters: 2,
        expires_at_ms: 900,
        closed_at_ms: None,
        mine: mine.map(|mine| mine.iter().map(|it| id(it)).collect()),
    }
}

/// The poll of a message or of a dispatch, which says what it is.
fn interactable(generation: u64, mine: Option<Value>) -> Value {
    let mut value = poll_body(generation, mine);
    value["type"] = "poll".into();
    value
}

/// `MessageApiObject` of an `interactable` message.
fn message(message: &str, kind: &str, content: &str, interactable: Value) -> Value {
    let mut value = json!({
        "id": message, "channel_id": "20", "author": "7", "kind": kind, "content": content,
        "embeds": [], "attachments": [], "reactions": [], "mention_everyone": false,
        "mentions": [], "message_reference": null, "referenced_message": null,
        "timestamp": 1_729_700_000_000u64, "edited_timestamp": null
    });
    if !interactable.is_null() {
        value["interactable"] = interactable;
    }
    value
}

fn draft() -> PollDraft {
    PollDraft {
        question: "Lunch?".into(),
        options: vec![("Pizza".into(), Some("🍕".into())), ("Soup".into(), None)],
        duration_ms: 86_400_000,
        multi: false,
        custom: false,
        anonymous: true,
    }
}

fn send_poll(req_id: u64, content: &str, reply_to: Option<&str>) -> ChatCommand {
    ChatCommand::SendPoll {
        req_id,
        channel: id("20"),
        content: content.into(),
        reply_to: reply_to.map(id),
        poll: draft(),
    }
}

/// The one part of a poll's request, read as JSON.
fn payload(request: &mut common::Request) -> Value {
    let content_type = request.header("content-type").unwrap().to_owned();
    let mut parts = parse(&content_type, &request.body().unwrap());
    let part = parts.remove(0);
    assert!(parts.is_empty(), "a poll carries no file");
    assert_eq!(part.name, "payload_json");
    serde_json::from_slice(&part.bytes).unwrap()
}

#[tokio::test]
async fn a_poll_goes_as_one_part_and_the_first_message_of_the_answer_is_the_polls() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    chat.send(send_poll(1, "vote!", Some("800")));
    let mut request = server.next().await;
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/channels/20/messages")
    );
    let wanted = json!({
        "interactable": {
            "type": "poll", "question": "Lunch?",
            "answers": [{ "text": "Pizza", "emoji": "🍕" }, { "text": "Soup" }],
            "duration_ms": 86_400_000, "allow_multi_answer": false,
            "allow_custom_answers": false, "anonymous": true
        },
        "content": "vote!",
        "message_reference": { "message_id": "800" }
    });
    assert_eq!(payload(&mut request), wanted);
    // The poll, and the text that follows it as a message of its own.
    let sent = json!([
        message("901", "interactable", "", interactable(0, None)),
        message("902", "default", "vote!", Value::Null),
    ]);
    request.answer_json(200, sent);
    assert!(matches!(
        chat.next().await,
        ChatEvent::SendDone { req_id: 1, message_id, channel } if message_id == id("901") && channel == id("20")
    ));

    // Blank words are no words.
    chat.send(send_poll(2, "  ", None));
    let mut request = server.next().await;
    let said = payload(&mut request);
    assert_eq!(said.as_object().unwrap().len(), 1, "{said}");
    request.answer_json(
        409,
        json!({ "code": "duplicate_poll_option", "message": "Poll options must differ" }),
    );
    assert!(matches!(
        chat.next().await,
        ChatEvent::SendFailed { req_id: 2, error: RequestError::Refused { status: 409, code, .. }, .. }
        if code == "duplicate_poll_option"
    ));
}

#[tokio::test]
async fn a_poll_takes_its_turn_among_the_channels_texts() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    chat.send(ChatCommand::SendMessage {
        req_id: 1,
        channel: id("20"),
        content: "first".into(),
        reply_to: None,
        attachments: Vec::new(),
    });
    chat.send(send_poll(2, "", None));
    let mut first = server.next().await;
    assert_eq!(payload(&mut first)["content"], "first");
    server.nothing_for(QUIET).await;
    first.answer_json(
        200,
        json!([message("900", "default", "first", Value::Null)]),
    );
    assert!(matches!(
        chat.next().await,
        ChatEvent::SendDone { req_id: 1, .. }
    ));
    let mut second = server.next().await;
    assert!(payload(&mut second)["interactable"].is_object());
}

#[tokio::test]
async fn each_thing_asked_of_a_poll_is_its_own_request_and_answers_with_the_poll() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    let base = "/channels/20/messages/900/poll";
    let cases = [
        (
            PollAsk::Vote(id("61")),
            "PUT",
            "/answers/61/vote",
            Value::Null,
        ),
        (
            PollAsk::Unvote(id("61")),
            "DELETE",
            "/answers/61/vote",
            Value::Null,
        ),
        (
            PollAsk::Add {
                text: "Salad".into(),
                emoji: None,
            },
            "POST",
            "/answers",
            json!({ "text": "Salad" }),
        ),
        (
            PollAsk::Add {
                text: "Salad".into(),
                emoji: Some("🥗".into()),
            },
            "POST",
            "/answers",
            json!({ "text": "Salad", "emoji": "🥗" }),
        ),
        (
            PollAsk::Remove(id("63")),
            "DELETE",
            "/answers/63",
            Value::Null,
        ),
        (PollAsk::Close, "POST", "/close", Value::Null),
    ];
    for (req_id, (ask, method, path, body)) in (1..).zip(cases) {
        chat.send(ChatCommand::Poll {
            req_id,
            channel: id("20"),
            message: id("900"),
            ask,
        });
        let (mut request, said) = server.expect(method, &format!("{base}{path}")).await;
        assert_eq!(said, body, "{path}");
        request.answer_json(200, poll_body(req_id, Some(json!(["61"]))));
        let ChatEvent::PollDone {
            req_id: of,
            channel,
            message,
            result: Ok(PollAnswer::Poll(told)),
        } = chat.next().await
        else {
            panic!("{path} was not answered");
        };
        assert_eq!((of, channel, message), (req_id, id("20"), id("900")));
        assert_eq!(told, poll(req_id, Some(&["61"])));
    }

    // Refusals of the server's own.
    for (status, code) in [(409, "poll_closed"), (404, "poll_answer_not_found")] {
        chat.send(ChatCommand::Poll {
            req_id: 9,
            channel: id("20"),
            message: id("900"),
            ask: PollAsk::Vote(id("61")),
        });
        server
            .next()
            .await
            .answer_json(status, json!({ "code": code, "message": "No" }));
        assert!(matches!(
            chat.next().await,
            ChatEvent::PollDone { result: Err(RequestError::Refused { code: told, .. }), .. }
            if told == code
        ));
    }
}

#[tokio::test]
async fn what_changes_a_poll_goes_out_one_at_a_time_and_a_look_at_the_voters_waits_for_none() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    let ask = |req_id, message: &str, ask| ChatCommand::Poll {
        req_id,
        channel: id("20"),
        message: id(message),
        ask,
    };
    chat.send(ask(1, "900", PollAsk::Vote(id("61"))));
    chat.send(ask(2, "900", PollAsk::Unvote(id("61"))));
    let (mut vote, _) = server
        .expect("PUT", "/channels/20/messages/900/poll/answers/61/vote")
        .await;
    server.nothing_for(QUIET).await;

    chat.send(ask(
        3,
        "900",
        PollAsk::Voters {
            answer: id("61"),
            after: None,
        },
    ));
    let (mut voters, _) = server
        .expect(
            "GET",
            "/channels/20/messages/900/poll/answers/61/voters?limit=50",
        )
        .await;
    // `UserIdsApiObject` of `src/api/response.rs`.
    voters.answer_json(200, json!({ "user_ids": ["7", "8"] }));
    assert!(matches!(
        chat.next().await,
        ChatEvent::PollDone { req_id: 3, result: Ok(PollAnswer::Voters(who)), .. }
        if who == [id("7"), id("8")]
    ));
    chat.send(ask(
        4,
        "900",
        PollAsk::Voters {
            answer: id("61"),
            after: Some(id("8")),
        },
    ));
    let (mut voters, _) = server
        .expect(
            "GET",
            "/channels/20/messages/900/poll/answers/61/voters?limit=50&after=8",
        )
        .await;
    voters.answer_json(200, json!({ "user_ids": [] }));
    assert!(matches!(
        chat.next().await,
        ChatEvent::PollDone { req_id: 4, result: Ok(PollAnswer::Voters(who)), .. } if who.is_empty()
    ));

    // Another poll has its own turn.
    chat.send(ask(5, "901", PollAsk::Close));
    let (mut other, _) = server
        .expect("POST", "/channels/20/messages/901/poll/close")
        .await;
    other.answer_json(200, poll_body(1, None));
    assert!(matches!(
        chat.next().await,
        ChatEvent::PollDone { req_id: 5, .. }
    ));

    // The first is answered, even with a refusal, and then the second goes.
    vote.answer_json(409, json!({ "code": "poll_closed", "message": "No" }));
    assert!(matches!(
        chat.next().await,
        ChatEvent::PollDone {
            req_id: 1,
            result: Err(_),
            ..
        }
    ));
    let (mut unvote, _) = server
        .expect("DELETE", "/channels/20/messages/900/poll/answers/61/vote")
        .await;
    // The server leaves our votes out of the answer of closing and removing.
    unvote.answer_json(200, poll_body(2, None));
    let ChatEvent::PollDone {
        req_id: 2,
        result: Ok(PollAnswer::Poll(told)),
        ..
    } = chat.next().await
    else {
        panic!("not answered");
    };
    assert_eq!(told.mine, None);
}

#[tokio::test]
async fn the_socket_tells_what_changed_of_a_poll_and_what_we_voted_for() {
    let (mut chat, _server, tap) = Server::signed_in().await;
    // `InteractableUpdated` and `InteractableViewerUpdated` of `src/events/types.rs`.
    let update = |interactable| json!({ "channel_id": "20", "message_id": "900", "interactable": interactable });
    let viewer =
        |state| json!({ "channel_id": "20", "message_id": "900", "generation": 3, "state": state });
    // A kind of interactable that is newer than this client says nothing.
    tap.send(dispatch(
        "InteractableUpdated",
        update(json!({ "type": "quiz", "generation": 9 })),
    ))
    .unwrap();
    tap.send(dispatch(
        "InteractableViewerUpdated",
        viewer(json!({ "type": "quiz", "my_answer_ids": ["1"] })),
    ))
    .unwrap();
    tap.send(dispatch(
        "InteractableUpdated",
        update(interactable(3, None)),
    ))
    .unwrap();
    tap.send(dispatch(
        "InteractableViewerUpdated",
        viewer(json!({ "type": "poll", "my_answer_ids": ["61", "62"] })),
    ))
    .unwrap();
    let ChatEvent::PollChanged {
        channel,
        message,
        poll: told,
    } = chat.next().await
    else {
        panic!("no change");
    };
    assert_eq!((channel, message), (id("20"), id("900")));
    assert_eq!(told, poll(3, None));
    assert!(matches!(
        chat.next().await,
        ChatEvent::PollMine { generation: 3, answers, .. } if answers == [id("61"), id("62")]
    ));
}

#[tokio::test]
async fn a_message_carries_its_poll_and_one_that_cannot_be_read_is_marked_so() {
    let (mut chat, mut server, tap) = Server::signed_in().await;
    tap.send(ready(
        json!({ "clients": [], "channels": [], "voice_states": [] }),
        false,
    ))
    .unwrap();
    assert!(matches!(chat.next().await, ChatEvent::ReadyChat { .. }));
    chat.send(ChatCommand::LoadLatest {
        req_id: 1,
        channel: id("20"),
    });
    let history = json!([
        message(
            "904",
            "interactable",
            "",
            json!({ "type": "poll", "question": "No generation" })
        ),
        message(
            "903",
            "interactable",
            "",
            json!({ "type": "quiz", "question": "Later?" })
        ),
        message("902", "interactable", "", interactable(2, Some(json!([])))),
        message(
            "901",
            "interactable",
            "",
            interactable(1, Some(json!(["62"])))
        ),
    ]);
    server.next().await.answer_json(200, history);
    let ChatEvent::LatestPage {
        result: Ok((page, _)),
        ..
    } = chat.next().await
    else {
        panic!("no page");
    };
    let told: Vec<_> = page
        .iter()
        .map(|it| {
            (
                it.poll.as_deref(),
                it.other_interactable,
                it.label.as_deref(),
            )
        })
        .collect();
    let (voted, none) = (poll(1, Some(&["62"])), poll(2, Some(&[])));
    assert_eq!(
        told,
        [
            (None, true, Some("No generation")),
            (None, true, Some("Later?")),
            (Some(&none), false, Some("Lunch?")),
            (Some(&voted), false, Some("Lunch?")),
        ]
    );

    // A new message does not say what we voted for.
    tap.send(dispatch(
        "MessageCreated",
        message("905", "interactable", "", interactable(0, None)),
    ))
    .unwrap();
    let ChatEvent::MessageCreated(created) = chat.next().await else {
        panic!("no message");
    };
    assert_eq!(created.poll.unwrap().mine, None);
}
