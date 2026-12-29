#[path = "common/beat.rs"]
mod beat;
mod common;
#[path = "common/form.rs"]
mod form;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use common::{Chat, Folder, WAIT, id, large_file, serve};
use form::parse;
use pylon_chat_api::{ChatCommand, ChatEvent, PendingUpload, RequestError, UploadSource};
use serde_json::{Value, json};

const MIB: u64 = 1024 * 1024;

fn upload(source: UploadSource, size: u64, filename: &str, content_type: &str) -> PendingUpload {
    PendingUpload {
        source,
        filename: filename.into(),
        content_type: content_type.into(),
        size,
        description: String::new(),
        public: false,
    }
}

fn large(path: PathBuf, size: u64) -> PendingUpload {
    upload(
        UploadSource::Path(path),
        size,
        "large.bin",
        "application/zip",
    )
}

fn message(req_id: u64, content: &str, attachments: Vec<PendingUpload>) -> ChatCommand {
    ChatCommand::SendMessage {
        req_id,
        channel: id("20"),
        content: content.into(),
        reply_to: None,
        attachments,
    }
}

/// The events of one send up to its end, its progress checked: it only grows, and is the whole at
/// the end.
async fn to_its_end(chat: &mut Chat) -> (usize, ChatEvent) {
    let (mut steps, mut before, mut of) = (0, 0, 0);
    loop {
        match chat.next().await {
            ChatEvent::UploadProgress { sent, total, .. } => {
                assert!(
                    before < sent && sent <= total,
                    "{before} then {sent} of {total}"
                );
                (steps, before, of) = (steps + 1, sent, total);
            }
            event => {
                if matches!(event, ChatEvent::SendDone { .. }) {
                    assert_eq!(before, of);
                }
                return (steps, event);
            }
        }
    }
}

/// The server takes a message only as a form whose first field is the JSON, without files too.
#[tokio::test]
async fn a_message_without_files_is_a_form_with_only_its_json() {
    let (seen, was_seen) = mpsc::channel();
    let base = serve(move |mut request| {
        let body = request.body().unwrap();
        let content_type = request.header("content-type").unwrap().to_owned();
        let line = format!("{} {}", request.method, request.path);
        seen.send((line, parse(&content_type, &body))).unwrap();
        request.answer_json(200, json!([{ "id": "900" }]));
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    chat.send(ChatCommand::SendMessage {
        req_id: 5,
        channel: id("20"),
        content: "a \"quoted\"\r\nline <@8> é".into(),
        reply_to: Some(id("899")),
        attachments: Vec::new(),
    });
    let (steps, end) = to_its_end(&mut chat).await;
    assert_eq!(steps, 0, "progress of a message without files");
    assert!(
        matches!(end, ChatEvent::SendDone { req_id: 5, channel, message_id }
        if channel == id("20") && message_id == id("900"))
    );
    let (line, parts) = was_seen.recv().unwrap();
    assert_eq!(line, "POST /channels/20/messages");
    let [part] = &parts[..] else {
        panic!("{parts:?}")
    };
    assert_eq!(part.name, "payload_json");
    assert_eq!(
        serde_json::from_slice::<Value>(&part.bytes).unwrap(),
        json!({
            "content": "a \"quoted\"\r\nline <@8> é", "attachments": [],
            "message_reference": { "message_id": "899" }
        })
    );
}

#[tokio::test]
async fn files_and_text_arrive_as_they_were_given_and_the_same_again_after_an_expired_token() {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&bodies);
    let base = serve(move |mut request| {
        let body = request.body().unwrap();
        let head = |name: &str| request.header(name).unwrap().to_owned();
        let head = [
            head("authorization"),
            head("content-type"),
            head("content-length"),
        ];
        let mut seen = seen.lock().unwrap();
        seen.push((head, body));
        if seen.len() == 1 {
            request.answer_json(
                401,
                json!({ "code": "token_expired", "message": "Expired" }),
            );
        } else {
            request.answer_json(200, json!([{ "id": "900" }]));
        }
    });
    let folder = Folder::new();
    // Longer than one read, and with what looks like the end of a part in it.
    let mut first: Vec<u8> = (0..200_000u32).map(|n| (n * 7 % 256) as u8).collect();
    first.extend_from_slice(b"\r\n--pylon-\r\n\r\n");
    let second: Arc<[u8]> = "pasted\r\n".as_bytes().into();
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let path = folder.file("first", &first);
    let name = "Grüße \"最終\" 🍅.png";
    let attachments = vec![
        PendingUpload {
            description: "  a \"cat\"\non a mat ".into(),
            public: true,
            ..upload(
                UploadSource::Path(path),
                first.len() as u64,
                name,
                "image/png",
            )
        },
        upload(
            UploadSource::Bytes(Arc::clone(&second)),
            8,
            "b.txt",
            "text/plain\r\nX: y",
        ),
        upload(
            UploadSource::Path(folder.file("none", b"")),
            0,
            "empty",
            "text/plain",
        ),
    ];
    chat.send(message(1, "say \"hi\" é", attachments));
    let (steps, end) = to_its_end(&mut chat).await;
    assert!(steps > 0);
    assert!(
        matches!(end, ChatEvent::SendDone { req_id: 1, .. }),
        "{end:?}"
    );

    let bodies = bodies.lock().unwrap();
    let [(before, sent), (after, again)] = &bodies[..] else {
        panic!("{} requests", bodies.len());
    };
    assert_eq!([&before[0], &after[0]], ["Bearer at-1", "Bearer at-2"]);
    assert_eq!(before[1..], after[1..]);
    assert!(sent == again, "the second body is another");
    let parts = parse(&before[1], sent);
    let payload: Value = serde_json::from_slice(&parts[0].bytes).unwrap();
    assert_eq!(parts[0].name, "payload_json");
    assert_eq!(
        payload,
        json!({
            "content": "say \"hi\" é",
            "attachments": [
                { "ref": 0, "filename": name, "description": "a \"cat\"\non a mat", "public": true },
                { "ref": 1, "filename": "b.txt", "description": null, "public": false },
                { "ref": 2, "filename": "empty", "description": null, "public": false }
            ]
        })
    );
    let files: Vec<_> = parts[1..]
        .iter()
        .map(|part| {
            let filename = part.filename.as_deref().unwrap();
            (
                &part.name[..],
                filename,
                part.content_type.as_deref().unwrap(),
                &part.bytes[..],
            )
        })
        .collect();
    let expected = [
        ("files[0]", name, "image/png", &first[..]),
        // A type that would have written a header of its own.
        ("files[1]", "b.txt", "application/octet-stream", &second[..]),
        ("files[2]", "empty", "text/plain", &[]),
    ];
    assert!(files == expected, "the files differ");
}

#[tokio::test]
async fn a_file_that_changed_its_size_is_not_sent() {
    let folder = Folder::new();
    let path = folder.file("log", &[b'a'; 100_000]);
    let whole = Arc::new(AtomicUsize::new(0));
    let (counted, grows) = (Arc::clone(&whole), path.clone());
    let base = serve(move |mut request| {
        if request.body().is_err() {
            return;
        }
        counted.fetch_add(1, Ordering::SeqCst);
        // Between the first sending and the second.
        std::fs::write(&grows, [b'a'; 100_001]).unwrap();
        request.answer_json(
            401,
            json!({ "code": "token_expired", "message": "Expired" }),
        );
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    // Of another size from the start; gone; and changed between two sendings.
    let there = |size| {
        upload(
            UploadSource::Path(path.clone()),
            size,
            "log.txt",
            "text/plain",
        )
    };
    let gone = UploadSource::Path(folder.0.join("gone"));
    for (req_id, file) in [
        (1, there(99_999)),
        (2, upload(gone, 5, "gone.txt", "text/plain")),
        (3, there(100_000)),
    ] {
        let named = format!("\"{}\"", file.filename);
        chat.send(message(req_id, "", vec![file]));
        let (_, end) = to_its_end(&mut chat).await;
        let ChatEvent::SendFailed {
            req_id: of,
            error: RequestError::Local(why),
            ..
        } = end
        else {
            panic!("{end:?}");
        };
        assert_eq!(of, req_id);
        assert!(why.starts_with(&named), "{why}");
    }
    // The last one, before it changed.
    assert_eq!(whole.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_refusal_and_a_dropped_connection_are_told_apart() {
    let folder = Folder::new();
    let path = folder.0.join("large");
    large_file(&path, 20 * MIB);
    let base = serve(|mut request| {
        match request.path.as_str() {
            "/channels/1/messages" => {
                let _ = request.body();
                request.answer_json(403, json!({ "code": "missing_permission", "message": "Missing required permission" }));
            }
            "/channels/2/messages" => {
                let _ = request.body();
                request.answer(502, b"<html>");
            }
            // What the account asks after an upload that was cut off, to learn whether its token
            // was the reason: it was not.
            "/auth/sessions" => request.answer_json(200, json!([])),
            // Closes in the middle of the upload, saying nothing.
            _ => assert!(request.read(&mut [0; 1000]).unwrap() > 0),
        }
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let mut errors = Vec::new();
    for channel in ["1", "2", "3"] {
        chat.send(ChatCommand::SendMessage {
            req_id: 1,
            channel: id(channel),
            content: String::new(),
            reply_to: None,
            attachments: vec![large(path.clone(), 20 * MIB)],
        });
        let (_, ChatEvent::SendFailed { error, .. }) = to_its_end(&mut chat).await else {
            panic!("not refused");
        };
        errors.push(error);
    }
    let refused = |status, code: &str, message: &str| RequestError::Refused {
        status,
        code: code.into(),
        message: message.into(),
    };
    assert_eq!(
        errors[0],
        refused(403, "missing_permission", "Missing required permission")
    );
    assert_eq!(
        errors[1],
        RequestError::NoAnswer("the server did not answer (HTTP 502)".into())
    );
    assert!(
        matches!(errors[2], RequestError::NoAnswer(_)),
        "{:?}",
        errors[2]
    );
}

#[tokio::test]
async fn cancelling_an_upload_closes_its_request_and_ends_its_events() {
    let folder = Folder::new();
    let path = folder.0.join("large");
    large_file(&path, 50 * MIB);
    let (closed, was_closed) = mpsc::channel();
    let base = serve(move |mut request| {
        // Reads a little and then nothing, so the client cannot get rid of the rest.
        assert!(request.read(&mut [0; 1000]).unwrap() > 0);
        std::thread::sleep(Duration::from_millis(300));
        let at = std::time::Instant::now();
        closed.send((request.is_given_up(), at.elapsed())).unwrap();
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    chat.send(message(1, "", vec![large(path, 50 * MIB)]));
    assert!(matches!(
        chat.next().await,
        ChatEvent::UploadProgress { req_id: 1, .. }
    ));
    chat.send(ChatCommand::CancelSend { req_id: 1 });
    // Told already when the cancellation was read.
    tokio::time::sleep(Duration::from_millis(100)).await;
    while chat.events.try_recv().is_ok() {}
    let given_up = tokio::task::spawn_blocking(move || was_closed.recv_timeout(WAIT).unwrap());
    let (given_up, after) = given_up.await.unwrap();
    assert!(
        given_up && after < Duration::from_secs(5),
        "{given_up} after {after:?}"
    );
    chat.nothing_for(Duration::from_millis(300)).await;
    // Of a send that is not.
    chat.send(ChatCommand::CancelSend { req_id: 1 });
}

/// The server may have the message although it has not answered, so the answer still counts.
#[tokio::test]
async fn cancelling_after_the_last_byte_still_tells_that_the_server_has_the_message() {
    let (arrived, was_read) = mpsc::channel();
    let (cancelled, may_answer) = mpsc::channel::<()>();
    let may_answer = Mutex::new(may_answer);
    let base = serve(move |mut request| {
        let body = request.body().unwrap();
        arrived.send(()).unwrap();
        may_answer.lock().unwrap().recv().unwrap();
        if String::from_utf8_lossy(&body).contains("good") {
            request.answer_json(200, json!([{ "id": "900" }]));
        } else {
            request.answer_json(400, json!({ "code": "invalid_request", "message": "No" }));
        }
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let was_read = Arc::new(Mutex::new(was_read));
    for (req_id, content) in [(1, "bad"), (2, "good")] {
        chat.send(message(req_id, content, Vec::new()));
        let was_read = Arc::clone(&was_read);
        tokio::task::spawn_blocking(move || was_read.lock().unwrap().recv().unwrap())
            .await
            .unwrap();
        chat.send(ChatCommand::CancelSend { req_id });
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancelled.send(()).unwrap();
    }
    assert!(matches!(
        chat.next().await,
        ChatEvent::SendDone { req_id: 2, .. }
    ));
}

/// One thread runs the core, its requests and the beat.
#[tokio::test(flavor = "current_thread")]
async fn a_10_ms_beat_beside_a_50_mib_upload_comes_no_more_than_5_ms_later_than_alone() {
    let folder = Folder::new();
    let path = folder.0.join("large");
    large_file(&path, 50 * MIB);
    let base = serve(|mut request| {
        let mut chunk = vec![0; 256 * 1024];
        while request.read(&mut chunk).unwrap() > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        request.answer_json(200, json!([{ "id": "900" }]));
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    beat::assert_nothing_held_up(async || {
        chat.send(message(1, "", vec![large(path.clone(), 50 * MIB)]));
        let (_, end) = to_its_end(&mut chat).await;
        assert!(matches!(end, ChatEvent::SendDone { .. }), "{end:?}");
    })
    .await;
}

/// A proxy in front of the server answers for it when it takes too long. The server may have the
/// message.
#[tokio::test]
async fn a_gateway_that_gives_up_waiting_is_no_refusal_of_the_server() {
    for status in [502, 503, 504] {
        let base = serve(move |mut request| {
            let _ = request.body();
            request.answer(status, b"<html>Gateway</html>");
        });
        let mut chat = Chat::start();
        let _tap = chat.signed_in(&base).await;
        chat.send(ChatCommand::SendMessage {
            req_id: 1,
            channel: id("20"),
            content: "did it go out?".into(),
            reply_to: None,
            attachments: Vec::new(),
        });
        let ChatEvent::SendFailed { error, .. } = chat.next().await else {
            panic!("not that");
        };
        assert!(matches!(error, RequestError::NoAnswer(_)), "{error:?}");
    }
}
