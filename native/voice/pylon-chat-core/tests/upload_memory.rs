//! Alone in its program, whose allocator counts.

mod common;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use common::{Chat, Folder, id, large_file, serve};
use pylon_chat_api::{ChatCommand, ChatEvent, PendingUpload, UploadSource};
use serde_json::json;

struct Counting;

static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: both calls go to the system's allocator unchanged; the counters allocate nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let held = HELD.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(held, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Everything the program allocates meanwhile is counted, the server's side too.
#[tokio::test]
async fn a_50_mib_file_is_sent_with_less_than_1_mib_of_memory() {
    const SIZE: u64 = 50 * 1024 * 1024;
    let folder = Folder::new();
    let path = folder.0.join("large");
    large_file(&path, SIZE);
    let base = serve(|mut request| {
        let (mut read, mut chunk) = (0, [0u8; 16 * 1024]);
        loop {
            match request.read(&mut chunk).unwrap() {
                0 => break,
                more => read += more,
            }
        }
        assert!(read as u64 > SIZE);
        request.answer_json(200, json!([{ "id": "900" }]));
    });
    let mut chat = Chat::start();
    let _tap = chat.signed_in(&base).await;
    let before = HELD.load(Ordering::Relaxed);
    MOST.store(before, Ordering::Relaxed);
    chat.send(ChatCommand::SendMessage {
        req_id: 1,
        channel: id("20"),
        content: String::new(),
        reply_to: None,
        attachments: vec![PendingUpload {
            source: UploadSource::Path(path),
            filename: "large".into(),
            content_type: "application/zip".into(),
            size: SIZE,
            description: String::new(),
            public: false,
        }],
    });
    loop {
        match chat.next().await {
            ChatEvent::UploadProgress { .. } => {}
            ChatEvent::SendDone { .. } => break,
            event => panic!("{event:?}"),
        }
    }
    let most = MOST.load(Ordering::Relaxed) - before;
    println!("{most} bytes at most");
    assert!(most < 1024 * 1024, "{most} bytes");
}
