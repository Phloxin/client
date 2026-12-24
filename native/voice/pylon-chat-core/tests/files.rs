mod common;

use std::{
    collections::HashSet,
    sync::{Arc, Condvar, Mutex, mpsc},
    time::Duration,
};

use common::{Chat, Folder, WAIT, id, serve};
use pylon_chat_api::{ChatCommand, ChatEvent, RequestError};
use serde_json::json;

fn fetch(url: &str, max_bytes: usize) -> ChatCommand {
    ChatCommand::FetchAttachmentBytes {
        url: url.into(),
        max_bytes,
    }
}

fn save(req_id: u64, url: &str, dest: std::path::PathBuf) -> ChatCommand {
    ChatCommand::DownloadFile {
        req_id,
        url: url.into(),
        filename: "a.bin".into(),
        dest,
    }
}

fn content() -> Vec<u8> {
    (0..3_000_017u32).map(|n| (n * 31 % 256) as u8).collect()
}

#[tokio::test]
async fn a_download_is_saved_byte_for_byte_over_what_was_there() {
    let base = serve(|mut request| {
        assert_eq!(request.header("authorization"), Some("Bearer at-1"));
        request.answer(200, &content());
    });
    let folder = Folder::new();
    let dest = folder.file("chosen.bin", b"older");
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    chat.send(save(4, "/files/attachments/a.bin", dest.clone()));
    let mut before = 0;
    let finished = loop {
        match chat.next().await {
            ChatEvent::DownloadProgress {
                req_id: 4,
                received,
                total,
            } => {
                assert_eq!(total, Some(3_000_017));
                assert!(before < received);
                before = received;
            }
            event => break event,
        }
    };
    assert_eq!(before, 3_000_017);
    assert!(
        matches!(finished, ChatEvent::DownloadFinished { req_id: 4, filename, result: Ok(path) }
        if filename == "a.bin" && path == dest)
    );
    assert!(std::fs::read(&dest).unwrap() == content());
    assert_eq!(folder.names(), ["chosen.bin"]);
}

#[tokio::test]
async fn a_download_that_fails_leaves_what_was_there_and_nothing_beside_it() {
    let base = serve(|mut request| match request.path.as_str() {
        "/files/short" => {
            request.head(200, "Content-Length: 2000000\r\n").unwrap();
            request.send(&[1; 1_000_000]).unwrap();
        }
        "/files/gone" => request.answer_json(
            404,
            json!({ "code": "not_found", "message": "File not found" }),
        ),
        _ => request.answer(200, b"fine"),
    });
    let folder = Folder::new();
    let dest = folder.file("chosen.bin", b"older");
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let taken = folder.0.join("folder");
    std::fs::create_dir_all(taken.join("full")).unwrap();
    let cases = [
        ("/files/short", dest.clone()),
        ("/files/gone", dest.clone()),
        // Renaming onto a folder, and into one that is not there.
        ("/files/fine", taken),
        ("/files/fine", folder.0.join("missing").join("a")),
        // Would be another server, given our token.
        ("@elsewhere.test/files/a", dest.clone()),
    ];
    let mut errors = Vec::new();
    for (url, dest) in cases {
        chat.send(save(1, url, dest));
        loop {
            match chat.next().await {
                ChatEvent::DownloadProgress { .. } => {}
                ChatEvent::DownloadFinished {
                    result: Err(error), ..
                } => break errors.push(error),
                event => panic!("{event:?}"),
            }
        }
        let names: HashSet<_> = folder.names().into_iter().collect();
        assert_eq!(
            names,
            HashSet::from(["chosen.bin".into(), "folder".into()]),
            "after {url}"
        );
    }
    assert_eq!(std::fs::read(&dest).unwrap(), b"older");
    assert!(matches!(errors[0], RequestError::NoAnswer(_)));
    assert!(
        matches!(&errors[1], RequestError::Refused { status: 404, code, .. } if code == "not_found")
    );
    assert!(
        errors[2..]
            .iter()
            .all(|error| matches!(error, RequestError::Local(_))),
        "{errors:?}"
    );
}

#[tokio::test]
async fn a_download_cut_off_by_the_sign_out_leaves_nothing_behind() {
    let base = serve(|mut request| {
        request.head(200, "Content-Length: 2000000\r\n").unwrap();
        request.send(&[1; 1_000_000]).unwrap();
        request.is_given_up();
    });
    let folder = Folder::new();
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    chat.send(save(1, "/files/a", folder.0.join("a")));
    assert!(matches!(
        chat.next().await,
        ChatEvent::DownloadProgress { .. }
    ));
    assert_eq!(folder.names().len(), 1);
    chat.tell(pylon_call_core::SessionLifecycle::SignedOut { epoch: 1 });
    while !folder.names().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_file_is_fetched_whole_and_never_more_of_it_than_was_allowed() {
    let (stopped, was_stopped) = mpsc::channel();
    let base = serve(move |mut request| match request.path.as_str() {
        "/files/exact" => request.answer(200, &content()),
        "/files/large" => {
            // Nothing of it is sent: the header alone has to be enough.
            request.head(200, "Content-Length: 1001\r\n").unwrap();
            request.is_given_up();
        }
        // Says no length and does not stop.
        _ => {
            request.head(200, "Transfer-Encoding: chunked\r\n").unwrap();
            let chunk = [b"200\r\n".as_slice(), &[7; 0x200], b"\r\n"].concat();
            let mut sent = 0;
            while sent < 200_000_000 && request.send(&chunk).is_ok() {
                sent += 0x200;
            }
            stopped.send(sent).unwrap();
        }
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    chat.send(fetch("/files/exact", 3_000_017));
    let ChatEvent::AttachmentBytes {
        url,
        result: Ok(bytes),
    } = chat.next().await
    else {
        panic!("not fetched");
    };
    assert_eq!(url, "/files/exact");
    assert!(*bytes == content());
    for (url, max) in [("/files/large", 1000), ("/files/endless", 100_000)] {
        chat.send(fetch(url, max));
        let ChatEvent::AttachmentBytes {
            url: of,
            result: Err(error),
        } = chat.next().await
        else {
            panic!("too much was taken");
        };
        assert_eq!(
            (of.as_str(), matches!(error, RequestError::Local(_))),
            (url, true)
        );
    }
    let sent = tokio::task::spawn_blocking(move || was_stopped.recv_timeout(WAIT).unwrap());
    assert!(sent.await.unwrap() < 200_000_000, "it was read to its end");
}

#[tokio::test]
async fn the_start_of_a_file_is_read_as_text() {
    let base = serve(|mut request| match request.path.as_str() {
        "/files/bom" => request.answer(200, "\u{feff}a\r\nb".as_bytes()),
        "/files/latin" => request.answer(200, b"caf\xe9!"),
        _ => request.answer(200, "aé€😀".as_bytes()),
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let cases = [
        // 10 bytes long.
        ("/files/a", 10, ("aé€😀", false)),
        ("/files/a", 9, ("aé€", true)),
        ("/files/a", 2, ("a", true)),
        ("/files/bom", 100, ("a\r\nb", false)),
        ("/files/latin", 100, ("caf\u{fffd}!", false)),
    ];
    for (url, max_bytes, (text, goes_on)) in cases {
        chat.send(ChatCommand::FetchTextPreview {
            file_id: id("50"),
            url: url.into(),
            max_bytes,
        });
        let ChatEvent::TextPreviewLoaded {
            file_id,
            max_bytes: of,
            result,
        } = chat.next().await
        else {
            panic!("no preview");
        };
        assert_eq!((file_id, of), (id("50"), max_bytes));
        assert_eq!(result, Ok((text.to_owned(), goes_on)));
    }
}

/// A server that begins every answer at once and ends it when the test says so.
#[derive(Default)]
struct Held {
    asked: Mutex<Vec<String>>,
    /// The paths whose answers may end.
    let_go: Mutex<HashSet<String>>,
    changed: Condvar,
}

impl Held {
    fn serve(self: &Arc<Self>) -> String {
        let held = Arc::clone(self);
        serve(move |mut request| {
            held.asked.lock().unwrap().push(request.path.clone());
            request.head(200, "Content-Length: 2\r\n").unwrap();
            request.send(b"a").unwrap();
            let let_go = held.let_go.lock().unwrap();
            let waits = |paths: &mut HashSet<String>| !paths.contains(&request.path);
            drop(
                held.changed
                    .wait_timeout_while(let_go, WAIT, waits)
                    .unwrap(),
            );
            let _ = request.send(b"b");
        })
    }

    fn let_go(&self, path: &str) {
        self.let_go.lock().unwrap().insert(path.into());
        self.changed.notify_all();
    }

    async fn asked(&self, count: usize) -> Vec<String> {
        let begun = std::time::Instant::now();
        while self.asked.lock().unwrap().len() < count {
            assert!(begun.elapsed() < WAIT, "{:?}", self.asked.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Long enough for one too many to show.
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.asked.lock().unwrap().clone()
    }
}

async fn answered(chat: &mut Chat) -> String {
    match chat.next().await {
        ChatEvent::AttachmentBytes {
            url,
            result: Ok(bytes),
        } if *bytes == *b"ab" => url,
        event => panic!("{event:?}"),
    }
}

#[tokio::test]
async fn six_fetches_run_four_at_a_time_and_the_others_follow_in_order() {
    let held = Arc::new(Held::default());
    let base = held.serve();
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    for n in 1..=6 {
        chat.send(fetch(&format!("/files/{n}"), 10));
    }
    let first: HashSet<_> = held.asked(4).await.into_iter().collect();
    assert_eq!(
        first,
        HashSet::from(["/files/1", "/files/2", "/files/3", "/files/4"].map(str::to_owned))
    );
    held.let_go("/files/3");
    assert_eq!(answered(&mut chat).await, "/files/3");
    assert_eq!(held.asked(5).await[4..], ["/files/5"]);
    held.let_go("/files/1");
    assert_eq!(answered(&mut chat).await, "/files/1");
    assert_eq!(held.asked(6).await[5..], ["/files/6"]);
}

#[tokio::test]
async fn a_cancelled_fetch_is_never_answered_and_one_that_ran_makes_room_for_the_next() {
    let held = Arc::new(Held::default());
    let base = held.serve();
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    for n in 1..=6 {
        chat.send(fetch(&format!("/files/{n}"), 10));
    }
    held.asked(4).await;
    // One that waits, then one that runs.
    for url in ["/files/5", "/files/2"] {
        chat.send(ChatCommand::CancelFetch { url: url.into() });
    }
    assert_eq!(held.asked(5).await[4..], ["/files/6"]);
    for n in 1..=6 {
        held.let_go(&format!("/files/{n}"));
    }
    let mut urls = Vec::new();
    for _ in 0..4 {
        urls.push(answered(&mut chat).await);
    }
    urls.sort();
    assert_eq!(urls, ["/files/1", "/files/3", "/files/4", "/files/6"]);
    chat.nothing_for(Duration::from_millis(200)).await;
}
