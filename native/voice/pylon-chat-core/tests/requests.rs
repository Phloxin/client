//! Each command against a server of the test's own: what is asked of it, and what becomes of each
//! answer. The server here hands every request to the test, which looks at it and answers it.

mod common;

use std::time::Duration;

use common::{Chat, Request, WAIT, id, serve};
use pylon_call_core::{BusEvent, SessionLifecycle};
use pylon_chat_api::{
    AttachmentKind, ChatCommand, ChatEvent, FileFilter, Message, RequestError, Secret,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const QUIET: Duration = Duration::from_millis(300);

struct Server(UnboundedReceiver<Request>);

impl Server {
    /// A signed-in chat core and the server it asks. Each request's body is read before the test
    /// sees it, on the server's thread: reading it on the test's own would hold up the client that
    /// is sending it.
    async fn signed_in() -> (Chat, Server, String) {
        Self::start(true).await
    }

    /// `signed_in` with every body left on its way until the test reads it.
    async fn signed_in_holding_bodies() -> (Chat, Server, String) {
        Self::start(false).await
    }

    async fn start(read_bodies: bool) -> (Chat, Server, String) {
        let (tx, asked) = unbounded_channel();
        let base = serve(move |mut request| {
            if read_bodies {
                request.read_ahead();
            }
            let _ = tx.send(request);
        });
        let mut chat = Chat::start();
        let _tap = chat.signed_in(&base).await;
        (chat, Server(asked), base)
    }

    async fn next(&mut self) -> Request {
        tokio::time::timeout(WAIT, self.0.recv())
            .await
            .expect("timed out waiting for a request")
            .expect("the server ended")
    }

    /// The next request, which has to be this one, and what it sent: `Null` for no body.
    async fn expect(&mut self, method: &str, path: &str) -> (Request, Value) {
        let mut request = self.next().await;
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            (method, path)
        );
        let body = request.body().unwrap();
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        (request, body)
    }

    async fn nothing_for(&mut self, time: Duration) {
        if let Ok(Some(request)) = tokio::time::timeout(time, self.0.recv()).await {
            panic!("asked {} {}", request.method, request.path);
        }
    }
}

fn refuse(request: &mut Request, status: u16, code: &str) {
    request.answer_json(
        status,
        json!({ "code": code, "message": format!("No: {code}") }),
    );
}

fn refused(status: u16, code: &str) -> RequestError {
    RequestError::Refused {
        status,
        code: code.into(),
        message: format!("No: {code}"),
    }
}

fn no_content(request: &mut Request) {
    let _ = request.head(204, "");
}

/// A message as the server writes it.
fn message(n: u64) -> Value {
    json!({
        "id": n.to_string(), "channel_id": "20", "author": "7", "kind": "default",
        "content": format!("m{n}"), "embeds": [], "attachments": [], "reactions": [],
        "mention_everyone": false, "mentions": [], "message_reference": null,
        "referenced_message": null, "timestamp": 1_729_700_000_000u64, "edited_timestamp": null
    })
}

/// `count` messages, newest first as the server gives them.
fn page(count: u64) -> Value {
    Value::Array((1..=count).rev().map(message).collect())
}

fn ids(messages: &[Message]) -> Vec<String> {
    messages.iter().map(|it| it.id.to_string()).collect()
}

#[tokio::test]
async fn the_newest_page_reaches_the_start_only_when_it_is_not_full() {
    let (mut chat, mut server, base) = Server::signed_in().await;
    for (req_id, count, start) in [(1, 50, false), (2, 49, true), (3, 0, true)] {
        chat.send(ChatCommand::LoadLatest {
            req_id,
            channel: id("20"),
        });
        let (mut request, body) = server.expect("GET", "/channels/20/messages?limit=50").await;
        assert_eq!(body, Value::Null);
        request.answer_json(200, page(count));
        let ChatEvent::LatestPage {
            req_id: got,
            channel,
            result,
        } = chat.next().await
        else {
            panic!("no page");
        };
        assert_eq!((got, channel), (req_id, id("20")));
        let (messages, at_start) = result.unwrap();
        assert_eq!(at_start, start, "{count} messages");
        let wanted: Vec<String> = (1..=count).rev().map(|n| n.to_string()).collect();
        assert_eq!(ids(&messages), wanted);
    }
    drop(base);
    chat.send(ChatCommand::LoadLatest {
        req_id: 4,
        channel: id("20"),
    });
    let (mut request, _) = server.expect("GET", "/channels/20/messages?limit=50").await;
    refuse(&mut request, 404, "channel_not_found");
    assert!(matches!(
        chat.next().await,
        ChatEvent::LatestPage { req_id: 4, result: Err(error), .. }
        if error == refused(404, "channel_not_found")
    ));
}

#[tokio::test]
async fn the_older_newer_and_around_pages_ask_from_their_message() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let channel = id("20");

    for (count, end) in [(50, false), (2, true)] {
        chat.send(ChatCommand::LoadOlder {
            req_id: 1,
            channel: channel.clone(),
            before: id("900"),
        });
        let path = "/channels/20/messages?limit=50&before=900";
        server
            .expect("GET", path)
            .await
            .0
            .answer_json(200, page(count));
        let ChatEvent::OlderPage {
            req_id: 1,
            before,
            result: Ok((messages, start)),
            ..
        } = chat.next().await
        else {
            panic!("no older page");
        };
        assert_eq!(
            (before, messages.len(), start),
            (id("900"), count as usize, end)
        );

        chat.send(ChatCommand::LoadNewer {
            req_id: 2,
            channel: channel.clone(),
            after: id("800"),
        });
        let path = "/channels/20/messages?limit=50&after=800";
        server
            .expect("GET", path)
            .await
            .0
            .answer_json(200, page(count));
        let ChatEvent::NewerPage {
            req_id: 2,
            after,
            result: Ok((messages, present)),
            ..
        } = chat.next().await
        else {
            panic!("no newer page");
        };
        assert_eq!(
            (after, messages.len(), present),
            (id("800"), count as usize, end)
        );

        chat.send(ChatCommand::LoadAround {
            req_id: 3,
            channel: channel.clone(),
            around: id("850"),
        });
        let path = "/channels/20/messages?limit=50&around=850";
        server
            .expect("GET", path)
            .await
            .0
            .answer_json(200, page(count));
        let ChatEvent::AroundPage {
            req_id: 3,
            around,
            result: Ok((messages, start, present)),
            ..
        } = chat.next().await
        else {
            panic!("no page around");
        };
        assert_eq!(around, id("850"));
        assert_eq!((messages.len(), start, present), (count as usize, end, end));
    }

    chat.send(ChatCommand::LoadOlder {
        req_id: 4,
        channel: channel.clone(),
        before: id("900"),
    });
    refuse(&mut server.next().await, 403, "missing_permission");
    assert!(matches!(
        chat.next().await,
        ChatEvent::OlderPage { req_id: 4, result: Err(error), .. }
        if error == refused(403, "missing_permission")
    ));
    chat.send(ChatCommand::LoadNewer {
        req_id: 5,
        channel: channel.clone(),
        after: id("800"),
    });
    refuse(&mut server.next().await, 500, "internal_error");
    assert!(matches!(
        chat.next().await,
        ChatEvent::NewerPage { req_id: 5, result: Err(error), .. }
        if error == refused(500, "internal_error")
    ));
    chat.send(ChatCommand::LoadAround {
        req_id: 6,
        channel,
        around: id("850"),
    });
    refuse(&mut server.next().await, 404, "not_found");
    assert!(matches!(
        chat.next().await,
        ChatEvent::AroundPage { req_id: 6, result: Err(error), .. }
        if error == refused(404, "not_found")
    ));
}

/// Older, newer and around are asked once while an answer is out, and again after it.
#[tokio::test]
async fn a_page_asked_for_again_is_answered_once_for_each_request_from_one_answer() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let older = |req_id, before: &str| ChatCommand::LoadOlder {
        req_id,
        channel: id("20"),
        before: id(before),
    };
    chat.send(older(1, "900"));
    chat.send(older(2, "900"));
    chat.send(older(3, "900"));
    // Another cursor and another kind of page are other requests.
    chat.send(older(4, "901"));
    chat.send(ChatCommand::LoadNewer {
        req_id: 5,
        channel: id("20"),
        after: id("900"),
    });

    let mut asked = Vec::new();
    for _ in 0..3 {
        asked.push(server.next().await);
    }
    server.nothing_for(QUIET).await;
    asked.sort_by(|a, b| a.path.cmp(&b.path));
    let paths: Vec<_> = asked.iter().map(|it| it.path.clone()).collect();
    assert_eq!(
        paths,
        [
            "/channels/20/messages?limit=50&after=900",
            "/channels/20/messages?limit=50&before=900",
            "/channels/20/messages?limit=50&before=901",
        ]
    );
    asked[1].answer_json(200, page(1));
    for wanted in 1..=3 {
        assert!(matches!(
            chat.next().await,
            ChatEvent::OlderPage { req_id, result: Ok((messages, true)), .. }
            if req_id == wanted && ids(&messages) == ["1"]
        ));
    }
    chat.nothing_for(QUIET).await;

    // Its answer is in, so the same page is asked for again.
    chat.send(older(6, "900"));
    let (mut request, _) = server
        .expect("GET", "/channels/20/messages?limit=50&before=900")
        .await;
    request.answer_json(200, page(0));
    assert!(matches!(
        chat.next().await,
        ChatEvent::OlderPage { req_id: 6, .. }
    ));
}

#[tokio::test]
async fn the_newest_page_goes_to_the_server_each_time_it_is_asked_for() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    for req_id in [1, 2] {
        chat.send(ChatCommand::LoadLatest {
            req_id,
            channel: id("20"),
        });
    }
    let mut first = server.next().await;
    let mut second = server.next().await;
    first.answer_json(200, page(1));
    second.answer_json(200, page(2));
    let mut answered = Vec::new();
    for _ in 0..2 {
        let ChatEvent::LatestPage { req_id, .. } = chat.next().await else {
            panic!("no page");
        };
        answered.push(req_id);
    }
    answered.sort_unstable();
    assert_eq!(answered, [1, 2]);
}

#[tokio::test]
async fn an_edit_and_a_delete_say_something_only_when_they_are_refused() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let edit = |req_id| ChatCommand::EditMessage {
        req_id,
        channel: id("20"),
        message: id("900"),
        content: "new <@7>".into(),
    };
    let delete = |req_id| ChatCommand::DeleteMessage {
        req_id,
        channel: id("20"),
        message: id("900"),
    };

    chat.send(edit(1));
    let (mut request, body) = server.expect("PATCH", "/channels/20/messages/900").await;
    assert_eq!(body, json!({ "content": "new <@7>" }));
    request.answer_json(200, message(900));
    chat.send(delete(2));
    let (mut request, body) = server.expect("DELETE", "/channels/20/messages/900").await;
    assert_eq!(body, Value::Null);
    no_content(&mut request);
    chat.nothing_for(QUIET).await;

    chat.send(edit(3));
    refuse(&mut server.next().await, 403, "forbidden");
    assert!(matches!(
        chat.next().await,
        ChatEvent::EditFailed { req_id: 3, channel, error }
        if channel == id("20") && error == refused(403, "forbidden")
    ));
    chat.send(delete(4));
    refuse(&mut server.next().await, 404, "message_not_found");
    assert!(matches!(
        chat.next().await,
        ChatEvent::DeleteFailed { req_id: 4, channel, error }
        if channel == id("20") && error == refused(404, "message_not_found")
    ));
}

/// The emoji is several code points, so a path that took them as they are would name another
/// thing, or nothing.
#[tokio::test]
async fn a_reaction_names_its_emoji_percent_encoded_in_the_path() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    // A thumb with a skin tone, a woman technologist (a joined sequence), and a flag of two.
    let cases = [
        ("\u{1F44D}\u{1F3FD}", "%F0%9F%91%8D%F0%9F%8F%BD"),
        (
            "\u{1F469}\u{200D}\u{1F4BB}",
            "%F0%9F%91%A9%E2%80%8D%F0%9F%92%BB",
        ),
        ("\u{1F1F8}\u{1F1EA}", "%F0%9F%87%B8%F0%9F%87%AA"),
        ("#\u{FE0F}\u{20E3}", "%23%EF%B8%8F%E2%83%A3"),
    ];
    for (emoji, escaped) in cases {
        for add in [true, false] {
            chat.send(ChatCommand::ToggleReaction {
                channel: id("20"),
                message: id("900"),
                emoji: emoji.into(),
                add,
            });
            let method = if add { "PUT" } else { "DELETE" };
            let path = format!("/channels/20/messages/900/reactions/{escaped}");
            let (mut request, body) = server.expect(method, &path).await;
            assert_eq!(body, Value::Null);
            request.answer_json(200, message(900));
        }
        chat.send(ChatCommand::FetchReactors {
            channel: id("20"),
            message: id("900"),
            emoji: emoji.into(),
            expected_count: 2,
        });
        let path = format!("/channels/20/messages/900/reactions/{escaped}?limit=9");
        let (mut request, _) = server.expect("GET", &path).await;
        request.answer_json(200, json!({ "user_ids": ["7", "8"] }));
        assert!(matches!(
            chat.next().await,
            ChatEvent::ReactorsLoaded {
                channel, message_id, emoji: got, expected_count: 2, result: Ok(reactors)
            }
            if channel == id("20") && message_id == id("900") && got == emoji
                && reactors == [id("7"), id("8")]
        ));
    }
    chat.nothing_for(QUIET).await;

    for add in [true, false] {
        chat.send(ChatCommand::ToggleReaction {
            channel: id("20"),
            message: id("900"),
            emoji: "a".into(),
            add,
        });
        refuse(&mut server.next().await, 400, "bad_request");
        assert!(matches!(
            chat.next().await,
            ChatEvent::ReactionFailed { channel, message_id, emoji, added, error }
            if channel == id("20") && message_id == id("900") && emoji == "a" && added == add
                && error == refused(400, "bad_request")
        ));
    }
    chat.send(ChatCommand::FetchReactors {
        channel: id("20"),
        message: id("900"),
        emoji: "a".into(),
        expected_count: 1,
    });
    refuse(&mut server.next().await, 404, "message_not_found");
    assert!(matches!(
        chat.next().await,
        ChatEvent::ReactorsLoaded { expected_count: 1, result: Err(error), .. }
        if error == refused(404, "message_not_found")
    ));
}

#[tokio::test]
async fn a_read_acknowledgement_and_typing_are_never_answered_with_an_event() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    for (last, wire) in [(Some(id("900")), json!("900")), (None, Value::Null)] {
        chat.send(ChatCommand::AckRead {
            channel: id("20"),
            last_message_id: last,
        });
        let (mut request, body) = server.expect("PUT", "/channels/20/read-state").await;
        assert_eq!(body, json!({ "last_acknowledged_message_id": wire }));
        request.answer_json(200, json!({ "channel_id": "20" }));
    }
    for status in [204, 403] {
        chat.send(ChatCommand::SendTyping { channel: id("20") });
        let (mut request, body) = server.expect("POST", "/channels/20/typing").await;
        assert_eq!(body, Value::Null);
        match status {
            204 => no_content(&mut request),
            _ => refuse(&mut request, status, "missing_permission"),
        }
    }
    chat.send(ChatCommand::AckRead {
        channel: id("20"),
        last_message_id: Some(id("1")),
    });
    refuse(&mut server.next().await, 400, "bad_request");
    chat.nothing_for(QUIET).await;
}

#[tokio::test]
async fn opening_a_dm_and_poking_give_the_dms_channel() {
    let (mut chat, mut server, _) = Server::signed_in().await;

    chat.send(ChatCommand::OpenDm { recipient: id("8") });
    let (mut request, body) = server.expect("POST", "/channels/dm").await;
    assert_eq!(body, json!({ "recipient_ids": ["8"] }));
    request.answer_json(
        200,
        json!({ "id": "30", "name": "", "type": "dm", "participant_ids": ["7", "8"] }),
    );
    assert!(matches!(
        chat.next().await,
        ChatEvent::DmOpened { recipient, result: Ok(channel) }
        if recipient == id("8") && channel == id("30")
    ));
    chat.send(ChatCommand::OpenDm { recipient: id("8") });
    refuse(&mut server.next().await, 404, "not_found");
    assert!(matches!(
        chat.next().await,
        ChatEvent::DmOpened { result: Err(error), .. } if error == refused(404, "not_found")
    ));

    for (content, wire) in [("  hi there \n", json!("hi there")), ("   ", Value::Null)] {
        chat.send(ChatCommand::Poke {
            client: id("8"),
            content: content.into(),
        });
        let (mut request, body) = server.expect("POST", "/clients/8/poke").await;
        assert_eq!(body, json!({ "content": wire }));
        let mut posted = message(901);
        posted["channel_id"] = json!("30");
        posted["kind"] = json!("poke");
        request.answer_json(200, posted);
        assert!(matches!(
            chat.next().await,
            ChatEvent::PokeResult { client, result: Ok(channel) }
            if client == id("8") && channel == id("30")
        ));
    }
    chat.send(ChatCommand::Poke {
        client: id("8"),
        content: String::new(),
    });
    refuse(&mut server.next().await, 429, "rate_limited");
    assert!(matches!(
        chat.next().await,
        ChatEvent::PokeResult { result: Err(error), .. } if error == refused(429, "rate_limited")
    ));
}

#[tokio::test]
async fn a_profile_change_sends_only_what_changes_and_a_refusal_is_told_for_each_field() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let patch = |nickname: Option<&str>,
                 about: Option<Option<&str>>,
                 avatar: Option<Option<&str>>| ChatCommand::PatchSelf {
        nickname: nickname.map(str::to_owned),
        about: about.map(|it| it.map(str::to_owned)),
        avatar: avatar.map(|it| it.map(str::to_owned)),
    };
    let cases = [
        (patch(Some("Bo"), None, None), json!({ "nickname": "Bo" })),
        (
            patch(None, Some(Some("hi")), None),
            json!({ "about": "hi" }),
        ),
        (
            patch(None, Some(None), Some(None)),
            json!({ "about": null, "avatar": null }),
        ),
        (
            patch(None, None, Some(Some("data:image/png;base64,AA=="))),
            json!({ "avatar": "data:image/png;base64,AA==" }),
        ),
    ];
    for (command, wire) in cases {
        chat.send(command);
        let (mut request, body) = server.expect("PATCH", "/clients/self").await;
        assert_eq!(body, wire);
        request.answer_json(200, json!({ "id": "7", "name": "me" }));
    }
    // Nothing named is nothing to ask for.
    chat.send(patch(None, None, None));
    server.nothing_for(QUIET).await;
    chat.nothing_for(QUIET).await;

    chat.send(patch(Some("x"), Some(Some("y")), Some(None)));
    refuse(&mut server.next().await, 400, "bad_request");
    for wanted in ["nickname", "about", "avatar"] {
        assert!(matches!(
            chat.next().await,
            ChatEvent::SelfPatchFailed { field, error }
            if field == wanted && error == refused(400, "bad_request")
        ));
    }
    chat.send(patch(None, Some(None), None));
    refuse(&mut server.next().await, 429, "rate_limited");
    assert!(matches!(
        chat.next().await,
        ChatEvent::SelfPatchFailed { field: "about", .. }
    ));
    chat.nothing_for(QUIET).await;
}

#[tokio::test]
async fn a_password_change_sends_both_passwords_and_says_whether_it_was_taken() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let logs = common::logs();
    let change = |req_id| ChatCommand::ChangePassword {
        req_id,
        current_password: Secret::new("old-and-secret".to_owned()),
        new_password: Secret::new("new-and-secret".to_owned()),
    };
    chat.send(change(1));
    let (mut request, body) = server.expect("POST", "/auth/password").await;
    assert_eq!(
        body,
        json!({ "current_password": "old-and-secret", "new_password": "new-and-secret" })
    );
    no_content(&mut request);
    assert!(matches!(
        chat.next().await,
        ChatEvent::PasswordChanged {
            req_id: 1,
            result: Ok(())
        }
    ));
    chat.send(change(2));
    refuse(&mut server.next().await, 403, "invalid_password");
    assert!(matches!(
        chat.next().await,
        ChatEvent::PasswordChanged { req_id: 2, result: Err(error) }
        if error == refused(403, "invalid_password")
    ));
    let logs = logs.lock().unwrap();
    assert!(
        logs.iter().all(|(_, line)| !line.contains("-and-secret")),
        "a password was logged"
    );
}

fn file(n: u64, public_url: Value) -> Value {
    json!({
        "id": n.to_string(), "filename": "cat.png", "description": "a cat",
        "url": "/files/attachments/x.png", "public_url": public_url,
        "content_type": "image/png", "size": 12, "channel_id": "20",
        "message_id": "900", "uploader": "8", "created_at": 1_729_700_000_000u64
    })
}

#[tokio::test]
async fn a_channels_files_are_listed_with_search_and_filter_in_the_query() {
    let (mut chat, mut server, base) = Server::signed_in().await;
    let list = |req_id, before: Option<&str>, query: &str, filter| ChatCommand::ListChannelFiles {
        req_id,
        channel: id("20"),
        before: before.map(id),
        query: query.into(),
        filter,
    };

    chat.send(list(1, None, "   ", FileFilter::All));
    let (mut request, body) = server.expect("GET", "/channels/20/files?limit=50").await;
    assert_eq!(body, Value::Null);
    request.answer_json(200, json!([file(51, json!("/shared/tok"))]));
    let ChatEvent::ChannelFilesPage {
        req_id: 1,
        channel,
        before: None,
        result: Ok((entries, false)),
    } = chat.next().await
    else {
        panic!("no page of files");
    };
    assert_eq!(channel, id("20"));
    let [entry] = entries.as_slice() else {
        panic!("{entries:?}");
    };
    assert_eq!(
        (&entry.message_id, &entry.uploader_id, entry.uploaded_at_ms),
        (&id("900"), &id("8"), 1_729_700_000_000)
    );
    assert_eq!(entry.file.id, id("51"));
    assert_eq!(entry.file.kind, AttachmentKind::Image);
    assert_eq!(entry.file.share_url, Some(format!("{base}/shared/tok")));
    assert!(entry.file.public);

    // A full page may have older ones behind it.
    chat.send(list(
        2,
        Some("51"),
        " a b&c#d 100% åäö ",
        FileFilter::Images,
    ));
    let path = "/channels/20/files?limit=50&before=51\
                &q=a%20b%26c%23d%20100%25%20%C3%A5%C3%A4%C3%B6&type=image";
    let (mut request, _) = server.expect("GET", path).await;
    let full: Vec<_> = (1..=50).map(|n| file(n, Value::Null)).collect();
    request.answer_json(200, Value::Array(full));
    assert!(matches!(
        chat.next().await,
        ChatEvent::ChannelFilesPage { req_id: 2, before: Some(before), result: Ok((entries, true)), .. }
        if before == id("51") && entries.len() == 50
    ));

    for (filter, word) in [
        (FileFilter::Videos, "video"),
        (FileFilter::Audio, "audio"),
        (FileFilter::Text, "text"),
        (FileFilter::Other, "other"),
    ] {
        chat.send(list(3, None, "x+y=z/?", filter));
        let path = format!("/channels/20/files?limit=50&q=x%2By%3Dz%2F%3F&type={word}");
        let (mut request, _) = server.expect("GET", &path).await;
        refuse(&mut request, 400, "bad_request");
        assert!(matches!(
            chat.next().await,
            ChatEvent::ChannelFilesPage { req_id: 3, result: Err(error), .. }
            if error == refused(400, "bad_request")
        ));
    }
}

#[tokio::test]
async fn making_a_file_public_or_deleting_it_says_how_it_went() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let public = |public| ChatCommand::SetFilePublic {
        channel: id("20"),
        file_id: id("51"),
        public,
    };
    let delete = || ChatCommand::DeleteFile {
        channel: id("20"),
        file_id: id("51"),
    };
    let ok = |event: ChatEvent| {
        matches!(
            event,
            ChatEvent::FileOpResult { channel, file_id, result: Ok(()) }
            if channel == id("20") && file_id == id("51")
        )
    };

    for wanted in [true, false] {
        chat.send(public(wanted));
        let (mut request, body) = server.expect("PATCH", "/channels/20/files/51").await;
        assert_eq!(body, json!({ "public": wanted }));
        request.answer_json(200, file(51, Value::Null));
        assert!(ok(chat.next().await));
    }
    chat.send(delete());
    let (mut request, body) = server.expect("DELETE", "/channels/20/files/51").await;
    assert_eq!(body, Value::Null);
    no_content(&mut request);
    assert!(ok(chat.next().await));

    for command in [public(true), delete()] {
        chat.send(command);
        refuse(&mut server.next().await, 403, "forbidden");
        assert!(matches!(
            chat.next().await,
            ChatEvent::FileOpResult { result: Err(error), .. } if error == refused(403, "forbidden")
        ));
    }
}

/// Every command of a signed-in account that asks the server, each with its request out.
#[tokio::test]
async fn no_request_of_these_commands_says_anything_after_the_sign_out() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let channel = id("20");
    let message = id("900");
    let commands = [
        ChatCommand::LoadLatest {
            req_id: 1,
            channel: channel.clone(),
        },
        ChatCommand::LoadOlder {
            req_id: 2,
            channel: channel.clone(),
            before: message.clone(),
        },
        ChatCommand::LoadNewer {
            req_id: 3,
            channel: channel.clone(),
            after: message.clone(),
        },
        ChatCommand::LoadAround {
            req_id: 4,
            channel: channel.clone(),
            around: message.clone(),
        },
        ChatCommand::EditMessage {
            req_id: 5,
            channel: channel.clone(),
            message: message.clone(),
            content: "x".into(),
        },
        ChatCommand::DeleteMessage {
            req_id: 6,
            channel: channel.clone(),
            message: message.clone(),
        },
        ChatCommand::ToggleReaction {
            channel: channel.clone(),
            message: message.clone(),
            emoji: "a".into(),
            add: true,
        },
        ChatCommand::FetchReactors {
            channel: channel.clone(),
            message: message.clone(),
            emoji: "a".into(),
            expected_count: 1,
        },
        ChatCommand::AckRead {
            channel: channel.clone(),
            last_message_id: None,
        },
        ChatCommand::SendTyping {
            channel: channel.clone(),
        },
        ChatCommand::OpenDm { recipient: id("8") },
        ChatCommand::Poke {
            client: id("8"),
            content: String::new(),
        },
        ChatCommand::PatchSelf {
            nickname: Some("n".into()),
            about: None,
            avatar: None,
        },
        ChatCommand::ChangePassword {
            req_id: 7,
            current_password: Secret::new("a".to_owned()),
            new_password: Secret::new("b".to_owned()),
        },
        ChatCommand::ListChannelFiles {
            req_id: 8,
            channel: channel.clone(),
            before: None,
            query: String::new(),
            filter: FileFilter::All,
        },
        ChatCommand::SetFilePublic {
            channel: channel.clone(),
            file_id: id("51"),
            public: true,
        },
        ChatCommand::DeleteFile {
            channel,
            file_id: id("51"),
        },
    ];
    let count = commands.len();
    for command in commands {
        chat.send(command);
    }
    let mut out = Vec::new();
    for _ in 0..count {
        out.push(server.next().await);
    }
    chat.tell(SessionLifecycle::SignedOut { epoch: 1 });
    assert!(matches!(chat.next().await, ChatEvent::SessionClosed));
    for request in &mut out {
        refuse(request, 500, "internal_error");
    }
    chat.nothing_for(QUIET).await;
}

#[tokio::test]
async fn the_toggles_of_one_reaction_go_one_at_a_time_and_other_reactions_do_not_wait() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let toggle = |message: &str, emoji: &str, add| ChatCommand::ToggleReaction {
        channel: id("20"),
        message: id(message),
        emoji: emoji.into(),
        add,
    };
    chat.send(toggle("900", "a", true));
    chat.send(toggle("900", "a", false));
    chat.send(toggle("900", "a", true));
    // Another emoji, and the same emoji on another message.
    chat.send(toggle("900", "b", true));
    chat.send(toggle("901", "a", true));

    let mut out = Vec::new();
    for _ in 0..3 {
        out.push(server.next().await);
    }
    server.nothing_for(QUIET).await;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    let asked: Vec<_> = out
        .iter()
        .map(|it| (it.method.as_str(), it.path.as_str()))
        .collect();
    assert_eq!(
        asked,
        [
            ("PUT", "/channels/20/messages/900/reactions/a"),
            ("PUT", "/channels/20/messages/900/reactions/b"),
            ("PUT", "/channels/20/messages/901/reactions/a"),
        ]
    );

    // The next of the first goes when it is answered, a refusal too.
    refuse(&mut out[0], 400, "bad_request");
    let (mut second, _) = server
        .expect("DELETE", "/channels/20/messages/900/reactions/a")
        .await;
    assert!(matches!(
        chat.next().await,
        ChatEvent::ReactionFailed { added: true, .. }
    ));
    server.nothing_for(QUIET).await;
    second.answer_json(200, message(900));
    let (mut third, _) = server
        .expect("PUT", "/channels/20/messages/900/reactions/a")
        .await;
    third.answer_json(200, message(900));
    // With none out, the next goes at once.
    chat.send(toggle("900", "a", false));
    server
        .expect("DELETE", "/channels/20/messages/900/reactions/a")
        .await;
}

#[tokio::test]
async fn of_the_acknowledgements_asked_for_while_one_is_out_only_the_newest_follows() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    let ack = |channel: &str, last: &str| ChatCommand::AckRead {
        channel: id(channel),
        last_message_id: Some(id(last)),
    };
    let read = |last: &str| json!({ "last_acknowledged_message_id": last });
    for last in ["1", "2", "3"] {
        chat.send(ack("20", last));
    }
    let (mut first, body) = server.expect("PUT", "/channels/20/read-state").await;
    assert_eq!(body, read("1"));
    server.nothing_for(QUIET).await;
    // Another channel does not wait for this one.
    chat.send(ack("21", "7"));
    let (mut other, _) = server.expect("PUT", "/channels/21/read-state").await;
    other.answer_json(200, json!({}));

    first.answer_json(200, json!({}));
    let (mut last, body) = server.expect("PUT", "/channels/20/read-state").await;
    assert_eq!(body, read("3"));
    server.nothing_for(QUIET).await;
    last.answer_json(200, json!({}));
    server.nothing_for(QUIET).await;
    chat.nothing_for(QUIET).await;

    // With none out, the next goes at once, an older message too.
    chat.send(ack("20", "2"));
    let (_, body) = server.expect("PUT", "/channels/20/read-state").await;
    assert_eq!(body, read("2"));
}

#[tokio::test]
async fn an_acknowledgement_without_an_answer_goes_out_again_once_the_socket_is_back() {
    let (tx, asked) = unbounded_channel();
    let base = serve(move |mut request| {
        request.read_ahead();
        let _ = tx.send(request);
    });
    let (mut chat, mut server) = (Chat::start(), Server(asked));
    let tap = chat.signed_in(&base).await;
    let ack = |channel: &str, last: &str| ChatCommand::AckRead {
        channel: id(channel),
        last_message_id: Some(id(last)),
    };
    let read = |last: &str| json!({ "last_acknowledged_message_id": last });
    let connected = || BusEvent::Connected {
        session_id: id("1"),
        resumed: true,
    };
    // One is lost, one is refused, and one is lost with a newer one behind it.
    chat.send(ack("20", "1"));
    server.next().await.answer(504, b"");
    chat.send(ack("21", "2"));
    refuse(&mut server.next().await, 403, "missing_permission");
    chat.send(ack("22", "3"));
    let mut third = server.next().await;
    chat.send(ack("22", "4"));
    server.nothing_for(QUIET).await;
    third.answer(504, b"");
    let (mut fourth, body) = server.expect("PUT", "/channels/22/read-state").await;
    assert_eq!(body, read("4"));
    fourth.answer_json(200, json!({}));
    server.nothing_for(QUIET).await;

    tap.send(connected()).unwrap();
    let (mut again, body) = server.expect("PUT", "/channels/20/read-state").await;
    assert_eq!(body, read("1"));
    again.answer_json(200, json!({}));
    server.nothing_for(QUIET).await;
    tap.send(connected()).unwrap();
    server.nothing_for(QUIET).await;
    chat.nothing_for(QUIET).await;
}

/// The server takes nothing of the request for 20 seconds of simulated time, more than a request
/// without a picture is given.
#[tokio::test]
async fn a_large_picture_still_on_its_way_after_15_seconds_is_taken() {
    let (mut chat, mut server, _) = Server::signed_in_holding_bodies().await;
    // More than the sockets of both ends hold, so that it cannot all be out meanwhile.
    let picture = format!("data:image/gif;base64,{}", "A".repeat(32 * 1024 * 1024));
    chat.send(ChatCommand::PatchSelf {
        nickname: None,
        about: Some(Some("hi".into())),
        avatar: Some(Some(picture.clone())),
    });
    let mut request = server.next().await;
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("PATCH", "/clients/self")
    );
    assert_eq!(request.header("content-type"), Some("application/json"));

    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(chat.events.try_recv().is_err(), "given up");
    tokio::time::resume();

    let body = tokio::task::spawn_blocking(move || {
        let body = request.body().unwrap();
        request.answer_json(200, json!({ "id": "7", "name": "me" }));
        serde_json::from_slice::<Value>(&body).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(body, json!({ "about": "hi", "avatar": picture }));
    chat.nothing_for(QUIET).await;
}

#[tokio::test]
async fn a_refused_picture_is_told_for_each_field_that_went_with_it() {
    let (mut chat, mut server, _) = Server::signed_in().await;
    chat.send(ChatCommand::PatchSelf {
        nickname: Some("Bo".into()),
        about: None,
        avatar: Some(Some("data:image/png;base64,AA==".into())),
    });
    refuse(&mut server.next().await, 429, "rate_limited");
    for wanted in ["nickname", "avatar"] {
        assert!(matches!(
            chat.next().await,
            ChatEvent::SelfPatchFailed { field, error }
            if field == wanted && error == refused(429, "rate_limited")
        ));
    }
    chat.nothing_for(QUIET).await;
}
