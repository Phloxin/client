use pylon_chat_api::{Attachment, AttachmentKind, ClientId, Embed, MessageId};

use super::super::*;
use super::support::{id, image};

struct Msg {
    id: MessageId,
    author: ClientId,
    attachments: Vec<Attachment>,
    embeds: Vec<GalleryEmbed>,
}

fn msg(n: u64, attachments: Vec<Attachment>, embeds: Vec<GalleryEmbed>) -> Msg {
    Msg {
        id: id(n),
        author: id(7),
        attachments,
        embeds,
    }
}

fn items_where(feed: &[Msg], opens: impl Fn(&GalleryEmbed) -> bool) -> Vec<GalleryItem> {
    gallery_items(
        feed.iter().map(|m| GalleryMessage {
            id: &m.id,
            author: &m.author,
            timestamp_ms: m.id.as_u64().unwrap(),
            attachments: &m.attachments,
            embeds: &m.embeds,
        }),
        opens,
    )
}

fn items(feed: &[Msg]) -> Vec<GalleryItem> {
    items_where(feed, |_| true)
}

fn keys(items: &[GalleryItem]) -> Vec<&str> {
    items.iter().map(|item| item.key.as_str()).collect()
}

fn embed_image(url: &str) -> GalleryEmbed {
    GalleryEmbed {
        image: Some(url.to_owned()),
        ..GalleryEmbed::default()
    }
}

#[test]
fn order_follows_the_feed_then_attachments_then_embeds() {
    let linked = GalleryEmbed {
        title: Some("linked".to_owned()),
        ..embed_image("/e/1.png")
    };
    let thumbnail = GalleryEmbed {
        thumbnail: Some("/e/2.png".to_owned()),
        ..GalleryEmbed::default()
    };
    let feed = [
        msg(10, vec![image(1), image(2)], vec![linked]),
        msg(11, vec![], vec![thumbnail]),
        msg(12, vec![image(3)], vec![]),
    ];
    let all = items(&feed);
    assert_eq!(keys(&all), ["10:1", "10:2", "10:e0", "11:e0", "12:3"]);
    assert_eq!(
        all[0],
        GalleryItem {
            key: "10:1".to_owned(),
            message_id: id(10),
            author_id: id(7),
            author: None,
            ts: 10,
            url: "/files/1.png".to_owned(),
            name: "1.png".to_owned(),
            size: Some(1000),
        }
    );
    assert_eq!(all[3].name, "image");
    assert_eq!(all[3].size, None);
}

#[test]
fn attachments_that_are_no_picture_are_skipped() {
    let other = |n, kind| Attachment { kind, ..image(n) };
    let feed = [msg(
        10,
        vec![
            other(4, AttachmentKind::Video),
            other(5, AttachmentKind::File),
            other(6, AttachmentKind::Audio),
            image(1),
        ],
        vec![],
    )];
    assert_eq!(keys(&items(&feed)), ["10:1"]);
}

#[test]
fn an_attachment_an_embed_shows_appears_once_as_the_embed() {
    let feed = [msg(10, vec![image(1)], vec![embed_image("/files/1.png")])];
    assert_eq!(keys(&items(&feed)), ["10:e0"]);
}

#[test]
fn an_embed_image_wins_over_the_thumbnail_and_embeds_that_do_not_open_are_left_out() {
    let both = GalleryEmbed {
        thumbnail: Some("/small.png".to_owned()),
        ..embed_image("/big.png")
    };
    let video = GalleryEmbed {
        url: Some("https://youtu.be/x".to_owned()),
        thumbnail: Some("/yt.png".to_owned()),
        ..GalleryEmbed::default()
    };
    let feed = [msg(10, vec![], vec![both, video])];
    let all = items_where(&feed, |embed| {
        !embed
            .url
            .as_deref()
            .is_some_and(|url| url.contains("youtu"))
    });
    let shown: Vec<_> = all.iter().map(|i| (&*i.key, &*i.url)).collect();
    assert_eq!(shown, [("10:e0", "/big.png")]);
}

#[test]
fn keys_are_unique_and_stay_the_same_when_a_message_is_prepended() {
    let mut feed = vec![
        msg(11, vec![image(1), image(2)], vec![]),
        msg(12, vec![], vec![embed_image("/e.png")]),
    ];
    let before: Vec<String> = items(&feed).into_iter().map(|i| i.key).collect();
    feed.insert(0, msg(9, vec![image(1)], vec![]));
    let after: Vec<String> = items(&feed).into_iter().map(|i| i.key).collect();
    let unique: std::collections::BTreeSet<_> = after.iter().collect();
    assert_eq!(unique.len(), after.len());
    assert_eq!(after[1..], before);
    // The feed's order holds where the ids' text order would not: "9" comes before "11".
    assert_eq!(after[0], "9:1");
}

fn keyed(names: &[&str]) -> Vec<GalleryItem> {
    names
        .iter()
        .map(|&key| GalleryItem {
            key: key.to_owned(),
            message_id: id(1),
            author_id: id(7),
            author: None,
            ts: 1,
            url: format!("/{key}"),
            name: key.to_owned(),
            size: Some(2),
        })
        .collect()
}

#[test]
fn a_step_moves_one_at_a_time_and_stops_at_both_ends() {
    let set = keyed(&["a", "b", "c"]);
    let step = |key, at, step| gallery_step(&set, key, at, step);
    assert_eq!(step("b", 1, Step::Newer), Some("c"));
    assert_eq!(step("b", 1, Step::Older), Some("a"));
    assert_eq!(step("c", 2, Step::Newer), None);
    assert_eq!(step("a", 0, Step::Older), None);
    assert_eq!(step("b", 1, Step::First), Some("a"));
    assert_eq!(step("b", 1, Step::Last), Some("c"));
    assert_eq!(step("a", 0, Step::First), None);
    assert_eq!(step("c", 2, Step::Last), None);
}

#[test]
fn a_step_counts_from_the_last_known_index_when_the_key_is_gone() {
    // "b" at index 1 was deleted: newer lands on what is now at 1, older on 0.
    let set = keyed(&["a", "c", "d"]);
    assert_eq!(gallery_step(&set, "b", 1, Step::Newer), Some("c"));
    assert_eq!(gallery_step(&set, "b", 1, Step::Older), Some("a"));
    // A last index past the end of a shorter list is held to it.
    assert_eq!(gallery_step(&set, "x", 9, Step::Newer), Some("d"));
    assert_eq!(gallery_step(&set, "x", 9, Step::Older), Some("d"));
    assert_eq!(
        gallery_step(&keyed(&["only"]), "gone", 0, Step::Older),
        Some("only")
    );
}

#[test]
fn there_is_nothing_to_do_in_an_empty_set() {
    assert_eq!(gallery_step(&[], "a", 0, Step::Newer), None);
    assert_eq!(gallery_step(&[], "a", 0, Step::First), None);
}

#[test]
fn a_neighbour_is_fetched_ahead_up_to_8_mib_or_of_unknown_size() {
    assert_eq!(PRELOAD_MAX_BYTES, 8_388_608);
    assert!(should_preload(Some(8_388_608)));
    assert!(!should_preload(Some(8_388_609)));
    assert!(should_preload(None));
}

#[test]
fn a_key_not_in_the_set_at_all_leads_both_ways_to_the_first_item() {
    let set = keyed(&["a", "b", "c"]);
    assert_eq!(gallery_step(&set, "missing", 0, Step::Newer), Some("a"));
    assert_eq!(gallery_step(&set, "missing", 0, Step::Older), Some("a"));
    assert_eq!(gallery_step(&set, "missing", 0, Step::Last), Some("c"));
}

#[test]
fn sets_are_the_same_by_what_the_viewer_shows() {
    let a = keyed(&["a", "b"]);
    assert!(same_items(Some(&a), Some(&a)));
    assert!(same_items(Some(&a), Some(&keyed(&["a", "b"]))));
    assert!(!same_items(Some(&a), Some(&keyed(&["a"]))));
    let mut other_author = a.clone();
    other_author[1].author = Some("y".to_owned());
    assert!(!same_items(Some(&a), Some(&other_author)));
    assert!(!same_items(Some(&a), Some(&keyed(&["b", "a"]))));
    assert!(!same_items(None, Some(&a)));
    assert!(same_items(None, None));
}

#[test]
fn the_shown_picture_deleted_from_the_middle_keeps_its_place_for_the_next_step() {
    let set = keyed(&["a", "b", "c", "d"]);
    let mut cursor = GalleryCursor::open(&set, "b");
    let without = keyed(&["a", "c", "d"]);
    cursor.seen(&without);
    assert_eq!((cursor.key.as_str(), cursor.index), ("b", 1));
    assert!(cursor.step(&without, Step::Newer));
    assert_eq!((cursor.key.as_str(), cursor.index), ("c", 1));
    assert!(cursor.step(&without, Step::Last));
    assert!(!cursor.step(&without, Step::Newer));
    assert_eq!((cursor.key.as_str(), cursor.index), ("d", 2));
}

#[test]
fn a_message_from_the_server_offers_its_attached_pictures() {
    let mut message = super::support::message(10, 70, 7);
    message.attachments.push(image(1));
    message.embeds.push(Embed {
        title: None,
        description: None,
        url: None,
        image: None,
        thumbnail: None,
        video: None,
    });
    let all = gallery_items([GalleryMessage::from(&message)], |_| true);
    assert_eq!(keys(&all), ["10:1"]);
}
