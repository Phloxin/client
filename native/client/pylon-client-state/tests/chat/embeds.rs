//! Link previews in a chat: what each shows, and their pictures in the viewer.

use pylon_chat_api::{Attachment, AttachmentKind, ChatCommand, ChatEvent, Embed, EmbedMedia};
use pylon_client_state::chat::rows::{MessageBody, MessageRow, Row};
use pylon_client_state::embeds::{EmbedKind, shown_attachments, youtube_id};
use pylon_client_state::files::Viewer;
use pylon_client_state::{Action, Changed, FileAction};

use crate::support::*;

fn media(url: &str) -> EmbedMedia {
    EmbedMedia {
        url: url.into(),
        width: Some(1280),
        height: Some(720),
    }
}

fn embed(change: impl FnOnce(&mut Embed)) -> Embed {
    let mut embed = Embed {
        title: Some("A page".into()),
        description: None,
        url: Some("https://example.com/a".into()),
        image: None,
        thumbnail: None,
        video: None,
    };
    change(&mut embed);
    embed
}

fn file(n: u64) -> Attachment {
    Attachment {
        id: id(n),
        filename: format!("{n}.png"),
        content_type: "image/png".into(),
        size: 10,
        url: format!("/files/{n}"),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Image,
    }
}

fn row(desk: &mut Desk, n: u64) -> MessageRow {
    let (pane, now) = (desk.pane(), desk.now);
    desk.model.update_rows(pane, &id(GENERAL), now);
    let rows = desk.model.rows(pane, &id(GENERAL)).iter();
    let mut rows = rows.filter_map(Row::message);
    rows.find(|row| row.id == id(n)).expect("the row").clone()
}

fn kind_of(change: impl FnOnce(&mut Embed)) -> EmbedKind {
    let mut desk = Desk::connected();
    let mut with = message(GENERAL, 10, MIA);
    with.embeds = vec![embed(change)];
    desk.open_with(GENERAL, vec![with]);
    row(&mut desk, 10).embeds.remove(0).what
}

#[test]
fn a_preview_is_a_video_on_youtube_a_film_a_picture_or_text_in_this_order() {
    let film = |e: &mut Embed| {
        e.video = Some(media("https://a.example/Film.MP4?x=1"));
        e.image = Some(media("https://a.example/i.png"));
        e.thumbnail = Some(media("https://a.example/t.png"));
    };
    let watched = |e: &mut Embed| {
        film(e);
        e.url = Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".into());
    };
    assert_eq!(
        kind_of(watched),
        EmbedKind::YouTube {
            id: "dQw4w9WgXcQ".into(),
            picture: media("https://a.example/i.png"),
        }
    );
    assert_eq!(
        kind_of(film),
        EmbedKind::Film {
            film: media("https://a.example/Film.MP4?x=1"),
            poster: Some(media("https://a.example/i.png")),
        }
    );
    // The page of a player is no film.
    let player = |e: &mut Embed| {
        film(e);
        e.video = Some(media("https://a.example/player"));
    };
    let image = EmbedKind::Picture(media("https://a.example/i.png"));
    assert_eq!(kind_of(player), image);
    let thumbnail = |e: &mut Embed| e.thumbnail = Some(media("/files/9"));
    assert_eq!(kind_of(thumbnail), EmbedKind::Picture(media("/files/9")));
    assert_eq!(kind_of(|_| {}), EmbedKind::Text);
}

#[test]
fn a_video_without_a_picture_of_its_own_gets_youtubes() {
    let kind = kind_of(|e| e.url = Some("https://youtu.be/dQw4w9WgXcQ".into()));
    let EmbedKind::YouTube { picture, .. } = kind else {
        panic!("{kind:?}");
    };
    assert_eq!(
        picture.url,
        "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
    );
}

#[test]
fn a_video_is_known_by_the_address_of_its_page() {
    for url in [
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://youtube.com/watch?t=5&v=dQw4w9WgXcQ#a",
        "http://m.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://youtu.be/dQw4w9WgXcQ?t=5",
        "https://www.youtube.com/embed/dQw4w9WgXcQ",
        "https://www.youtube.com/shorts/dQw4w9WgXcQ/",
    ] {
        assert_eq!(youtube_id(url).as_deref(), Some("dQw4w9WgXcQ"), "{url}");
    }
    for url in [
        "https://www.youtube.com/@somebody",
        "https://www.youtube.com/watch",
        "https://youtu.be/",
        "https://notyoutube.com/watch?v=dQw4w9WgXcQ",
        "https://example.com/https://youtu.be/dQw4w9WgXcQ",
        "https://youtu.be/..%2F..%2Fa",
        "youtu.be/dQw4w9WgXcQ",
    ] {
        assert_eq!(youtube_id(url), None, "{url}");
    }
}

#[test]
fn a_file_a_preview_shows_is_not_drawn_a_second_time() {
    let mut with = message(GENERAL, 10, MIA);
    with.attachments = vec![file(1), file(2), file(3), file(4)];
    with.embeds = vec![
        embed(|e| e.image = Some(media("/files/1"))),
        embed(|e| {
            e.thumbnail = Some(media("/files/2"));
            e.video = Some(media("/files/4"));
        }),
    ];
    let shown: Vec<_> = shown_attachments(&with).map(|f| f.id.clone()).collect();
    assert_eq!(shown, [id(3)]);
}

#[test]
fn a_message_of_a_preview_alone_has_lost_no_file_and_a_late_preview_changes_its_row() {
    let mut desk = Desk::connected();
    let mut bare = message(GENERAL, 10, MIA);
    bare.content = String::new();
    bare.embeds = vec![embed(|_| {})];
    desk.open_with(GENERAL, vec![bare, message(GENERAL, 11, MIA)]);
    assert_eq!(row(&mut desk, 10).body, MessageBody::Text);

    let before = row(&mut desk, 11);
    let mut whole = message(GENERAL, 11, MIA);
    whole.embeds = vec![embed(|e| e.image = Some(media("/files/1")))];
    let out = desk.chat(ChatEvent::MessageUpdated {
        channel: id(GENERAL),
        message: whole,
    });
    assert_eq!(out.changed, Changed::CHAT_FEED);
    let after = row(&mut desk, 11);
    assert_eq!(after.embeds.len(), 1);
    assert_ne!(after.fingerprint, before.fingerprint);
}

#[test]
fn a_previews_picture_opens_the_viewer_after_the_files_and_a_videos_does_not() {
    let mut desk = Desk::connected();
    let mut with = message(GENERAL, 10, MIA);
    with.attachments = vec![file(1)];
    with.embeds = vec![
        embed(|e| {
            e.url = Some("https://youtu.be/dQw4w9WgXcQ".into());
            e.image = Some(media("https://a.example/video.png"));
        }),
        embed(|e| {
            e.video = Some(media("https://a.example/a.webm"));
            e.image = Some(media("https://a.example/film.png"));
        }),
        embed(|e| e.image = Some(media("https://a.example/i.png"))),
    ];
    desk.open_with(GENERAL, vec![with]);
    let open = |desk: &mut Desk, embed| {
        desk.act(Action::Files(FileAction::OpenEmbed {
            channel: id(GENERAL),
            message: id(10),
            embed,
        }))
    };
    for nothing in [0, 1, 9] {
        assert_eq!(open(&mut desk, nothing).changed, Changed::EMPTY);
    }
    let out = open(&mut desk, 2);
    assert_eq!(out.changed, Changed::VIEWER);
    let Some(Viewer::Image(view)) = &desk.model.chat.viewer else {
        panic!("no picture is open");
    };
    let urls: Vec<_> = view.items.iter().map(|item| item.url.as_str()).collect();
    assert_eq!(urls, ["/files/1", "https://a.example/i.png"]);
    assert_eq!(view.shown.name, "A page");
    assert!(asked(&desk, &out).iter().any(|command| matches!(
        command,
        ChatCommand::FetchAttachmentBytes { url, .. } if url == "https://a.example/i.png"
    )));
}
