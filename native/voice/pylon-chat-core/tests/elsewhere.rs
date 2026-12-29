//! What a message can point at outside of this server: its link previews, and the pictures of them.
//! The server passes on what the sender wrote, unchecked (`Embed` of `src/api/response.rs`).

mod common;

#[path = "common/asked.rs"]
mod asked;

use asked::{QUIET, Server};
use common::{dispatch, id};
use pylon_chat_api::{ChatCommand, ChatEvent, Embed, EmbedMedia, RequestError};
use serde_json::{Value, json};

fn message(embeds: Value) -> Value {
    json!({
        "id": "900", "channel_id": "20", "author": "8", "kind": "default", "content": "look",
        "embeds": embeds, "attachments": [], "reactions": [], "mention_everyone": false,
        "mentions": [], "message_reference": null, "referenced_message": null,
        "timestamp": 1_729_700_000_000u64, "edited_timestamp": null
    })
}

fn media(url: &str) -> Value {
    json!({ "url": url, "width": null, "height": null })
}

fn bare() -> Embed {
    Embed {
        title: None,
        description: None,
        url: None,
        image: None,
        thumbnail: None,
        video: None,
    }
}

fn picture(url: &str, size: Option<(u32, u32)>) -> EmbedMedia {
    EmbedMedia {
        url: url.into(),
        width: size.map(|it| it.0),
        height: size.map(|it| it.1),
    }
}

#[tokio::test]
async fn a_preview_keeps_web_addresses_and_this_servers_files_and_drops_every_other() {
    let (mut chat, _server, tap) = Server::signed_in().await;
    let full = json!({
        "title": "A page", "description": "About it", "url": "https://example.test/page",
        "image": { "url": "HTTP://example.test/a.png", "width": 640, "height": 360 },
        "thumbnail": media("/files/attachments/channels/20/a.png"),
        "video": media("https://example.test/a.mp4")
    });
    // Each of these would open a program, another host's share, or a request of ours to whatever
    // the sender named.
    let hostile = [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "attachment://a.png",
        "data:image/png;base64,AA==",
        "//example.test/a.png",
        "/server/settings",
        "/files/../invites",
        "/files/%2e%2e/invites",
        "a.png",
    ]
    .map(|url| json!({ "title": url, "url": url, "image": media(url), "thumbnail": media(url), "video": media(url) }));
    let mut embeds = vec![full, json!("not an object"), json!({})];
    embeds.extend(hostile.clone());
    tap.send(dispatch("MessageCreated", message(Value::Array(embeds))))
        .unwrap();
    let ChatEvent::MessageCreated(created) = chat.next().await else {
        panic!("no message");
    };
    let mut wanted = vec![
        Embed {
            title: Some("A page".into()),
            description: Some("About it".into()),
            url: Some("https://example.test/page".into()),
            image: Some(picture("HTTP://example.test/a.png", Some((640, 360)))),
            thumbnail: Some(picture("/files/attachments/channels/20/a.png", None)),
            video: Some(picture("https://example.test/a.mp4", None)),
        },
        bare(),
    ];
    wanted.extend(hostile.iter().map(|embed| Embed {
        title: embed["title"].as_str().map(str::to_owned),
        ..bare()
    }));
    assert_eq!(created.embeds, wanted);
}

/// A server on this machine stands for one of the network around it.
#[tokio::test]
async fn a_picture_from_a_private_address_is_not_asked_for() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    // Written as a number, as a name, and as this server's own address, which is private here too.
    let urls = [
        format!("http://127.0.0.1:{port}/a.png"),
        format!("http://localhost:{port}/a.png"),
        format!("http://[::1]:{port}/a.png"),
        format!("HTTP://2130706433:{port}/a.png"),
        format!("{}/files/a.png", server.base),
        "http://192.168.1.1/a.png".into(),
        "https://169.254.169.254/latest".into(),
    ];
    for url in urls {
        chat.send(ChatCommand::FetchAttachmentBytes {
            url: url.clone(),
            max_bytes: 1000,
        });
        let ChatEvent::AttachmentBytes {
            url: of,
            result: Err(RequestError::Local(why)),
        } = chat.next().await
        else {
            panic!("{url} was fetched");
        };
        assert_eq!(of, url);
        assert_eq!(
            why, "the address is not one of the public internet",
            "{url}"
        );
    }
    server.nothing_for(QUIET).await;
    assert!(listener.accept().is_err(), "somebody knocked");
}

#[tokio::test]
async fn the_start_of_a_text_and_a_download_are_of_this_server_alone() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    chat.send(ChatCommand::FetchTextPreview {
        file_id: id("50"),
        url: "https://example.test/a.txt".into(),
        max_bytes: 100,
    });
    assert!(matches!(
        chat.next().await,
        ChatEvent::TextPreviewLoaded {
            result: Err(RequestError::Local(_)),
            ..
        }
    ));
    server.nothing_for(QUIET).await;
}
