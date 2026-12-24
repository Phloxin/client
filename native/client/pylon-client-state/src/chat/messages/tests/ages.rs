//! Ids of different lengths, for every rule that orders messages or compares a cursor: as text "9"
//! comes after "10", as a message it is older.

use super::support::*;
use crate::chat::messages::{
    AroundOptions, Cursors, Feed, MAX_CHANNEL_ROWS, Marker, MarkerPass, Markers, Search,
    is_channel_unread, is_newer_id, newer_message_id, next_markers, waiting_count,
};

const PAIRS: [(u64, u64); 3] = [
    (9, 10),
    (99, 100),
    (999_999_999_999_999_999, 1_000_000_000_000_000_000),
];

#[test]
fn the_ids_used_here_order_the_other_way_as_text() {
    for (older, newer) in PAIRS {
        assert!(id(older) > id(newer));
        assert!(is_newer_id(&id(newer), &id(older)));
        assert!(!is_newer_id(&id(older), &id(newer)));
        assert_eq!(
            newer_message_id(Some(&id(older)), Some(&id(newer))),
            Some(id(newer))
        );
        assert!(is_channel_unread(Some(&id(newer)), Some(&id(older))));
        assert!(!is_channel_unread(Some(&id(older)), Some(&id(newer))));
    }
}

fn held(feed: &Feed) -> Vec<u64> {
    ids(feed.window(&a()).rows())
}

#[test]
fn a_newest_page_is_ordered_by_age_and_keeps_only_what_is_newer_than_it() {
    let mut feed = Feed::default();
    feed.apply_latest_page(&a(), vec![msg(&a(), 100), msg(&a(), 99)], true, None);
    assert_eq!(held(&feed), [99, 100]);
    // 9 is older than the page's newest and goes; 1000 is newer than it and than what was held.
    let mut feed = Feed::default();
    feed.append_live(&a(), msg(&a(), 9));
    feed.append_live(&a(), msg(&a(), 1000));
    feed.apply_latest_page(
        &a(),
        vec![msg(&a(), 100), msg(&a(), 99)],
        true,
        Some(&id(9)),
    );
    assert_eq!(held(&feed), [99, 100, 1000]);
    // Older than the newest held at the start of the request: deleted meanwhile.
    let mut feed = Feed::default();
    feed.append_live(&a(), msg(&a(), 100));
    feed.apply_latest_page(&a(), vec![msg(&a(), 9)], true, Some(&id(100)));
    assert_eq!(held(&feed), [9]);
}

#[test]
fn an_older_page_adds_only_older_rows_and_a_newer_page_only_newer_ones() {
    let mut feed = Feed::default();
    feed.append_live(&a(), msg(&a(), 10));
    let page = vec![msg(&a(), 100), msg(&a(), 9), msg(&a(), 8)];
    assert_eq!(feed.apply_older_page(&a(), page, &id(10), true), 2);
    assert_eq!(held(&feed), [8, 9, 10]);
    let page = vec![msg(&a(), 100), msg(&a(), 11), msg(&a(), 7)];
    assert_eq!(feed.apply_newer_page(&a(), page, &id(10), true), 2);
    assert_eq!(held(&feed), [8, 9, 10, 11, 100]);
}

#[test]
fn live_messages_are_inserted_and_trimmed_by_age() {
    let mut feed = Feed::default();
    for n in [100, 9, 10, 99] {
        feed.append_live(&a(), msg(&a(), n));
    }
    assert_eq!(held(&feed), [9, 10, 99, 100]);
    let max = MAX_CHANNEL_ROWS as u64;
    for n in 101..101 + max - 4 {
        feed.append_live(&a(), msg(&a(), n));
    }
    feed.append_live(&a(), msg(&a(), 1_000_000));
    assert_eq!(held(&feed)[..3], [10, 99, 100]);
}

#[test]
fn a_jump_page_is_ordered_by_age() {
    let mut feed = Feed::default();
    let page = vec![msg(&a(), 1000), msg(&a(), 99), msg(&a(), 100)];
    feed.apply_around_page(&a(), page, &id(99), true, true, AroundOptions::default());
    assert_eq!(held(&feed), [99, 100, 1000]);
}

#[test]
fn the_divider_goes_by_age() {
    let mut feed = Feed::default();
    for n in [9, 10, 100] {
        feed.append_live(&a(), msg(&a(), n));
    }
    let window = feed.window(&a());
    assert_eq!(window.first_unread_id(Some(&id(9)), None), Some(&id(10)));
    assert_eq!(window.first_unread_id(Some(&id(99)), None), Some(&id(100)));
    assert!(window.unread_starts_above(Some(&id(8))));
    assert!(!window.unread_starts_above(Some(&id(10))));
}

#[test]
fn a_marker_is_placed_only_for_a_message_newer_than_the_cursor() {
    let visible = set(&[a()]);
    let none = set(&[]);
    let place = |cursor, last| {
        next_markers(
            &Markers::new(),
            &MarkerPass {
                visible: &visible,
                reading: &visible,
                was_reading: &none,
                was_caught_up: &none,
                read_states: &cursor_map(&[(a(), Some(cursor))]),
                last_message: &cursor_map(&[(a(), Some(last))]),
            },
        )
    };
    let marked = place(9, 10).expect("10 is unread after 9");
    assert_eq!(
        marked.get(&a()),
        Some(&Marker {
            after: id(9),
            seen: false
        })
    );
    assert_eq!(place(10, 9), None);
}

#[test]
fn the_cursors_fold_creations_and_mentions_by_age() {
    let mut cursors = Cursors::default();
    cursors.created(a(), &id(9));
    cursors.created(a(), &id(10));
    cursors.created(a(), &id(8));
    assert_eq!(cursors.last_message(&a()), Some(&id(10)));
    cursors.mentioned(a(), &id(9));
    cursors.mentioned(a(), &id(10));
    cursors.mentioned(a(), &id(2));
    assert_eq!(cursors.last_mention(&a()), Some(&id(10)));
    cursors.read(a(), Some(id(9)));
    assert_eq!(waiting_count([(&a(), false)], &cursors), 1);
    cursors.read(a(), Some(id(100)));
    assert_eq!(waiting_count([(&a(), false)], &cursors), 0);
}

#[test]
fn search_goes_through_the_rows_oldest_first() {
    let mut feed = Feed::default();
    for n in [100, 9, 10] {
        feed.append_live(&a(), msg(&a(), n));
    }
    let mut search = Search::default();
    search.set_query("m");
    assert_eq!(
        search.matches(feed.window(&a()).rows()),
        [id(9), id(10), id(100)]
    );
}
