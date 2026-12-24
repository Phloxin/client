use pylon_chat_api::Message;

use super::support::*;
use crate::chat::messages::cursor::is_newer_id;
use crate::chat::messages::{
    AroundOptions, Edge, Feed, LoadKind, MAX_CHANNEL_ROWS, PAGE_SIZE, Window, is_full_page,
};

/// The newest page, with the start reached as a page of that length says it.
fn latest(feed: &mut Feed, page: Vec<Message>, held_newest: Option<u64>) {
    let at_start = !is_full_page(&page);
    feed.apply_latest_page(&a(), page, at_start, held_newest.map(id).as_ref());
}

fn older(feed: &mut Feed, page: Vec<Message>, before: u64) -> usize {
    let at_start = !is_full_page(&page);
    feed.apply_older_page(&a(), page, &id(before), at_start)
}

fn newer(feed: &mut Feed, page: Vec<Message>, after: u64) -> usize {
    let at_latest = !is_full_page(&page);
    feed.apply_newer_page(&a(), page, &id(after), at_latest)
}

fn around(feed: &mut Feed, page: Vec<Message>, target: u64, options: AroundOptions) -> bool {
    let whole = !is_full_page(&page);
    feed.apply_around_page(&a(), page, &id(target), whole, whole, options)
}

fn held(channel_rows: Vec<Message>) -> Feed {
    let mut feed = Feed::default();
    let mut window = Window::new();
    window.rows = channel_rows;
    feed.windows.insert(a(), window);
    feed
}

/// A feed where `a` holds 100..=149, its newest page, and `b` holds rows of its own.
fn two_channels() -> Feed {
    let mut feed = Feed::default();
    let b_page = page(&b(), 1000, 1004);
    feed.apply_latest_page(&b(), b_page, true, None);
    latest(&mut feed, page(&a(), 100, 149), None);
    feed
}

fn detach(feed: &mut Feed) {
    let window = feed.windows.entry(a()).or_default();
    window.at_latest = false;
    window.touched = true;
}

fn ids_of(feed: &Feed) -> Vec<u64> {
    ids(feed.window(&a()).rows())
}

#[test]
fn ids_compare_as_numbers() {
    assert!(is_newer_id(&id(100), &id(99)));
    assert!(!is_newer_id(&id(99), &id(100)));
    assert!(is_newer_id(&id(124), &id(123)));
    assert!(!is_newer_id(&id(7), &id(7)));
    let mut feed = Feed::default();
    feed.append_live(&a(), msg(&a(), 100));
    feed.append_live(&a(), msg(&a(), 99));
    feed.append_live(&b(), msg(&b(), 500));
    assert_eq!(feed.window(&a()).oldest_id(), Some(&id(99)));
    assert_eq!(feed.window(&a()).newest_id(), Some(&id(100)));
    assert_eq!(Feed::default().window(&a()).newest_id(), None);
}

#[test]
fn a_channel_with_no_window_has_the_default_one() {
    let feed = Feed::default();
    assert_eq!(*feed.window(&a()), Window::new());
    assert!(feed.window(&a()).at_latest());
    assert!(!feed.window(&a()).at_start());
}

#[test]
fn the_newest_page_fills_an_empty_channel_in_id_order() {
    let mut feed = Feed::default();
    latest(&mut feed, page(&a(), 90, 139), None);
    assert_eq!(ids_of(&feed), range(90, 139));
    assert!(feed.window(&a()).at_latest());
    assert!(!feed.window(&a()).at_start());
}

#[test]
fn a_full_newest_page_leaves_the_start_unknown_and_a_short_one_reaches_it() {
    let n = PAGE_SIZE as u64;
    let mut full = Feed::default();
    latest(&mut full, page(&a(), 1, n), None);
    assert!(!full.window(&a()).at_start());
    let mut short = Feed::default();
    latest(&mut short, page(&a(), 1, n - 1), None);
    assert!(short.window(&a()).at_start());
    let mut none = Feed::default();
    latest(&mut none, Vec::new(), None);
    assert!(none.window(&a()).at_start());
    assert!(none.window(&a()).rows().is_empty());
}

#[test]
fn the_newest_page_keeps_a_newer_held_row_and_drops_older_held_rows() {
    // 10..=59 held when the request started, 200 arrived live after the server read the page.
    let mut channel_rows = rows(&a(), 10, 59);
    channel_rows.push(msg(&a(), 200));
    let mut feed = held(channel_rows);
    latest(&mut feed, page(&a(), 150, 199), Some(59));
    let mut expected = range(150, 199);
    expected.push(200);
    assert_eq!(ids_of(&feed), expected);
}

#[test]
fn rows_held_before_the_request_and_missing_from_the_newest_page_go() {
    // 148 and 149 were deleted while the session was lost.
    let mut feed = held(rows(&a(), 100, 149));
    latest(&mut feed, page(&a(), 98, 147), Some(149));
    assert_eq!(ids_of(&feed), range(98, 147));
    // A row that arrived while the request was out stays.
    let mut arrived = held(rows(&a(), 100, 150));
    latest(&mut arrived, page(&a(), 98, 147), Some(149));
    let mut expected = range(98, 147);
    expected.push(150);
    assert_eq!(ids_of(&arrived), expected);
}

#[test]
fn an_empty_newest_page_keeps_rows_that_arrived_live_meanwhile_and_no_others() {
    let mut feed = held(vec![msg(&a(), 7)]);
    latest(&mut feed, Vec::new(), None);
    assert_eq!(ids_of(&feed), [7]);
    assert!(feed.window(&a()).at_start());
    // 5 and 6 were held when it started (since deleted); 7 came in meanwhile.
    let mut stale = held(rows(&a(), 5, 7));
    latest(&mut stale, Vec::new(), Some(6));
    assert_eq!(ids_of(&stale), [7]);
}

#[test]
fn only_a_page_as_long_as_the_server_sends_is_full() {
    let n = PAGE_SIZE as u64;
    assert!(is_full_page(&page(&a(), 1, n)));
    assert!(!is_full_page(&page(&a(), 1, n - 1)));
    assert!(!is_full_page(&[]));
}

#[test]
fn the_newest_page_ends_the_load_and_clears_an_earlier_error_and_missed_message() {
    let mut feed = Feed::default();
    feed.start_load(&a(), LoadKind::Older);
    feed.fail_load(&a(), Some(Edge::Older));
    feed.start_load(&a(), LoadKind::Latest);
    assert_eq!(feed.window(&a()).loading(), Some(LoadKind::Latest));
    assert_eq!(feed.window(&a()).error(), None);
    latest(&mut feed, page(&a(), 1, 60), None);
    let window = feed.window(&a());
    assert_eq!(window.loading(), None);
    assert_eq!(window.error(), None);
    assert!(!window.missed_live());
}

#[test]
fn every_change_leaves_other_channels_as_they_were() {
    let base = two_channels();
    let other = base.window(&b()).clone();
    let mut results = vec![base.clone(); 6];
    latest(&mut results[0], page(&a(), 120, 169), None);
    older(&mut results[1], page(&a(), 50, 99), 100);
    newer(&mut results[2], page(&a(), 150, 160), 149);
    results[3].append_live(&a(), msg(&a(), 150));
    results[4].start_load(&a(), LoadKind::Older);
    results[5].fail_load(&a(), Some(Edge::Older));
    for feed in &results {
        assert_eq!(*feed.window(&b()), other);
    }
}

#[test]
fn an_older_page_deduplicates_sorts_and_reports_the_rows_it_added() {
    let mut feed = two_channels();
    feed.start_load(&a(), LoadKind::Older);
    // Out of order, with two rows the window already holds.
    let newest_first = page(&a(), 60, 99);
    let mut messages = vec![msg(&a(), 101)];
    messages.extend_from_slice(&newest_first[25..]);
    messages.push(msg(&a(), 100));
    messages.extend_from_slice(&newest_first[..25]);
    assert_eq!(older(&mut feed, messages, 100), 40);
    assert_eq!(ids_of(&feed), range(60, 149));
    assert_eq!(feed.window(&a()).loading(), None);
}

#[test]
fn an_older_page_of_fifty_leaves_the_start_unknown_and_a_shorter_one_reaches_it() {
    let mut full = two_channels();
    older(&mut full, page(&a(), 50, 99), 100);
    assert!(!full.window(&a()).at_start());
    let mut short = two_channels();
    older(&mut short, page(&a(), 51, 99), 100);
    assert!(short.window(&a()).at_start());
}

#[test]
fn an_empty_older_page_adds_nothing_and_marks_the_start() {
    let base = two_channels();
    let mut feed = base.clone();
    assert_eq!(older(&mut feed, Vec::new(), 100), 0);
    assert_eq!(feed.window(&a()).rows(), base.window(&a()).rows());
    assert!(feed.window(&a()).at_start());
}

#[test]
fn an_older_page_that_no_longer_joins_the_window_is_left_out() {
    // A live message trimmed the window's oldest row while the page was loading.
    let mut feed = two_channels();
    feed.start_load(&a(), LoadKind::Older);
    feed.remove_message(&a(), &id(100));
    let trimmed = feed.window(&a()).rows().to_vec();
    assert_eq!(older(&mut feed, page(&a(), 51, 99), 100), 0);
    assert_eq!(feed.window(&a()).rows(), trimmed);
    assert!(!feed.window(&a()).at_start());
    assert_eq!(feed.window(&a()).loading(), None);
}

#[test]
fn a_newer_page_merges_with_live_rows_deduplicates_and_reports_what_it_added() {
    // 151 already arrived live; the page has 150..=160.
    let mut feed = two_channels();
    feed.append_live(&a(), msg(&a(), 151));
    assert_eq!(newer(&mut feed, page(&a(), 150, 160), 149), 10);
    assert_eq!(ids_of(&feed), range(100, 160));
}

#[test]
fn a_newer_page_of_fifty_leaves_the_present_unreached_and_a_shorter_one_reaches_it() {
    let mut detached = two_channels();
    detach(&mut detached);
    detached.windows.entry(a()).or_default().missed_live = true;
    let mut full = detached.clone();
    newer(&mut full, page(&a(), 150, 199), 149);
    assert!(!full.window(&a()).at_latest());
    assert!(full.window(&a()).missed_live());
    let mut short = detached.clone();
    newer(&mut short, page(&a(), 150, 198), 149);
    assert!(short.window(&a()).at_latest());
    assert!(!short.window(&a()).missed_live());
}

#[test]
fn an_empty_newer_page_adds_nothing_and_reaches_the_present() {
    let mut feed = two_channels();
    detach(&mut feed);
    let before = feed.window(&a()).rows().to_vec();
    assert_eq!(newer(&mut feed, Vec::new(), 149), 0);
    assert_eq!(feed.window(&a()).rows(), before);
    assert!(feed.window(&a()).at_latest());
}

#[test]
fn a_live_message_joins_an_attached_window_once() {
    let mut feed = two_channels();
    feed.append_live(&a(), msg(&a(), 150));
    assert_eq!(ids_of(&feed), range(100, 150));
    let revision = feed.window(&a()).revision();
    let once = feed.clone();
    feed.append_live(&a(), msg(&a(), 150));
    assert_eq!(feed, once);
    assert_eq!(feed.window(&a()).revision(), revision);
}

#[test]
fn a_live_message_that_overtook_an_older_one_still_lands_in_id_order() {
    let mut feed = two_channels();
    feed.append_live(&a(), msg(&a(), 151));
    feed.append_live(&a(), msg(&a(), 150));
    let held = ids_of(&feed);
    assert_eq!(held[held.len() - 3..], [149, 150, 151]);
}

#[test]
fn a_live_message_leaves_a_detached_window_alone_and_notes_that_it_missed_one() {
    let mut feed = two_channels();
    detach(&mut feed);
    let before = feed.window(&a()).rows().to_vec();
    feed.append_live(&a(), msg(&a(), 150));
    assert_eq!(feed.window(&a()).rows(), before);
    assert!(feed.window(&a()).missed_live());
    let once = feed.clone();
    feed.append_live(&a(), msg(&a(), 151));
    assert_eq!(feed, once);
}

#[test]
fn the_501st_row_trims_the_channels_oldest_and_forgets_its_start() {
    let max = MAX_CHANNEL_ROWS as u64;
    let mut feed = held(rows(&a(), 1, max));
    feed.windows.entry(a()).or_default().at_start = true;
    let b_page = page(&b(), 9000, 9009);
    feed.apply_latest_page(&b(), b_page, true, None);
    let other = feed.window(&b()).clone();
    feed.append_live(&a(), msg(&a(), max + 1));
    assert_eq!(ids_of(&feed), range(2, max + 1));
    assert!(!feed.window(&a()).at_start());
    assert_eq!(ids(feed.window(&b()).rows()), range(9000, 9009));
    assert_eq!(*feed.window(&b()), other);
}

#[test]
fn paging_never_trims() {
    let max = MAX_CHANNEL_ROWS as u64;
    let mut feed = held(rows(&a(), 1000, 1000 + max - 1));
    older(&mut feed, page(&a(), 950, 999), 1000);
    assert_eq!(feed.window(&a()).rows().len(), MAX_CHANNEL_ROWS + 50);
}

#[test]
fn a_page_request_clears_only_its_own_edges_error_and_a_jump_keeps_every_error() {
    let mut failed = Feed::default();
    failed.start_load(&a(), LoadKind::Older);
    failed.fail_load(&a(), Some(Edge::Older));
    assert_eq!(failed.window(&a()).error(), Some(Edge::Older));
    assert_eq!(failed.window(&a()).loading(), None);
    let after = |kind| {
        let mut feed = failed.clone();
        feed.start_load(&a(), kind);
        feed
    };
    assert_eq!(
        after(LoadKind::Newer).window(&a()).error(),
        Some(Edge::Older)
    );
    assert_eq!(
        after(LoadKind::Jump).window(&a()).error(),
        Some(Edge::Older)
    );
    assert_eq!(after(LoadKind::Older).window(&a()).error(), None);
    // Ending a load without naming an edge keeps the error that was there.
    let mut ended = after(LoadKind::Jump);
    ended.fail_load(&a(), None);
    assert_eq!(ended.window(&a()).error(), Some(Edge::Older));
    assert_eq!(ended.window(&a()).loading(), None);
}

#[test]
fn a_change_to_a_copy_leaves_the_original_as_it_was() {
    let base = two_channels();
    let snapshot = format!("{base:?}");
    latest(&mut base.clone(), page(&a(), 120, 169), None);
    older(&mut base.clone(), page(&a(), 50, 99), 100);
    newer(&mut base.clone(), page(&a(), 150, 160), 149);
    base.clone().append_live(&a(), msg(&a(), 150));
    base.clone().start_load(&a(), LoadKind::Older);
    base.clone().fail_load(&a(), Some(Edge::Older));
    around(
        &mut base.clone(),
        page(&a(), 30, 79),
        55,
        AroundOptions::default(),
    );
    base.clone().drop_window(&a());
    assert_eq!(format!("{base:?}"), snapshot);
}

/// Rows of `a` with authors: ours are 1, everyone else's 2 or 3.
fn authored(pairs: &[(u64, u64)]) -> Feed {
    held(pairs.iter().map(|(n, who)| by(&a(), *n, *who)).collect())
}

#[test]
fn the_first_unread_is_the_oldest_row_past_the_cursor_written_by_someone_else() {
    let feed = authored(&[(100, 2), (101, 1), (102, 3), (103, 2)]);
    let me = client(1);
    let first = |feed: &Feed, after| {
        feed.window(&a())
            .first_unread_id(Some(&id(after)), Some(&me))
            .cloned()
    };
    assert_eq!(first(&feed, 100), Some(id(102)));
    assert_eq!(first(&feed, 99), Some(id(100)));
    // Held after a send that overtook another: still the oldest.
    let mut overtaken = Feed::default();
    for (n, who) in [(103, 2), (102, 3), (101, 1), (100, 2)] {
        overtaken.append_live(&a(), by(&a(), n, who));
    }
    assert_eq!(first(&overtaken, 100), Some(id(102)));
    // 99 is older than 100.
    let across = authored(&[(99, 2), (100, 2)]);
    assert_eq!(first(&across, 99), Some(id(100)));
}

#[test]
fn no_first_unread_when_every_newer_row_is_ours_nothing_is_newer_or_there_is_no_cursor() {
    let feed = authored(&[(100, 2), (101, 1), (102, 1)]);
    let window = feed.window(&a());
    let me = client(1);
    assert_eq!(window.first_unread_id(Some(&id(100)), Some(&me)), None);
    assert_eq!(window.first_unread_id(Some(&id(102)), Some(&me)), None);
    assert_eq!(window.first_unread_id(None, Some(&me)), None);
    // Without knowing who we are, every newer row counts.
    assert_eq!(window.first_unread_id(Some(&id(100)), None), Some(&id(101)));
    // The same client id however it was made.
    let parsed = pylon_chat_api::ClientId::parse("1");
    assert_eq!(
        window.first_unread_id(Some(&id(100)), parsed.as_ref()),
        None
    );
}

#[test]
fn the_unread_part_starts_above_the_rows_only_past_the_cursor_and_short_of_the_start() {
    let mut feed = held(rows(&a(), 200, 249));
    feed.append_live(&b(), msg(&b(), 1));
    let above = |feed: &Feed, after: Option<u64>| {
        feed.window(&a())
            .unread_starts_above(after.map(id).as_ref())
    };
    assert!(above(&feed, Some(150)));
    // The cursor is held or newer: the divider can be found among the rows.
    assert!(!above(&feed, Some(200)));
    assert!(!above(&feed, Some(230)));
    // The channel's first message is held: nothing is above it.
    let mut whole = feed.clone();
    whole.windows.entry(a()).or_default().at_start = true;
    assert!(!above(&whole, Some(150)));
    assert!(!above(&feed, None));
    assert!(!above(&Feed::default(), Some(150)));
    // 99 is older than 200 although it sorts after it as text.
    assert!(above(&feed, Some(99)));
}

#[test]
fn a_jump_page_with_its_target_replaces_the_window_and_leaves_both_ends_open_at_fifty_rows() {
    let base = two_channels();
    let mut feed = base.clone();
    assert!(around(
        &mut feed,
        page(&a(), 30, 79),
        55,
        AroundOptions::default()
    ));
    assert_eq!(ids_of(&feed), range(30, 79));
    assert_eq!(feed.window(&b()), base.window(&b()));
    let window = feed.window(&a());
    assert!(!window.at_start());
    assert!(!window.at_latest());
    assert_eq!(window.swaps(), base.window(&a()).swaps() + 1);
}

#[test]
fn a_jump_page_shorter_than_fifty_is_the_whole_channel() {
    let mut feed = two_channels();
    around(&mut feed, page(&a(), 1, 49), 20, AroundOptions::default());
    assert!(feed.window(&a()).at_start());
    assert!(feed.window(&a()).at_latest());
}

#[test]
fn a_jump_page_without_its_target_changes_nothing_unless_landing_near_it_will_do() {
    let base = two_channels();
    let mut without = page(&a(), 30, 54);
    without.extend(page(&a(), 56, 80));
    let mut feed = base.clone();
    assert!(!around(
        &mut feed,
        without.clone(),
        55,
        AroundOptions::default()
    ));
    assert_eq!(feed, base);
    // The cursor an unread jump starts from may be a deleted message.
    let options = AroundOptions {
        any_target: true,
        ..AroundOptions::default()
    };
    assert!(around(&mut feed, without, 55, options));
    let expected: Vec<u64> = range(30, 80).into_iter().filter(|n| *n != 55).collect();
    assert_eq!(ids_of(&feed), expected);
}

#[test]
fn a_live_message_during_a_jump_is_noted_as_missed_only_if_the_page_stops_short_of_the_present() {
    // The window stays attached while the jump is out, so the live row joins it.
    let mut during = two_channels();
    during.start_load(&a(), LoadKind::Jump);
    during.append_live(&a(), msg(&a(), 150));
    assert_eq!(ids_of(&during).last(), Some(&150));
    let arrived = AroundOptions {
        any_target: false,
        arrived_live: true,
    };
    let mut detached = during.clone();
    around(&mut detached, page(&a(), 30, 79), 55, arrived);
    assert!(!ids_of(&detached).contains(&150));
    assert!(detached.window(&a()).missed_live());
    // Nothing came in: nothing missed.
    let mut quiet = two_channels();
    around(&mut quiet, page(&a(), 30, 79), 55, AroundOptions::default());
    assert!(!quiet.window(&a()).missed_live());
    // A page shorter than 50 is the whole channel: live messages are taken again.
    let mut whole = during.clone();
    around(&mut whole, page(&a(), 120, 150), 130, arrived);
    assert!(whole.window(&a()).at_latest());
    assert!(!whole.window(&a()).missed_live());
}

#[test]
fn the_newest_page_after_a_detached_window_swaps_the_view_and_an_attached_one_does_not() {
    let mut feed = two_channels();
    around(&mut feed, page(&a(), 30, 79), 55, AroundOptions::default());
    let swaps = feed.window(&a()).swaps();
    latest(&mut feed, page(&a(), 100, 149), Some(79));
    assert_eq!(ids_of(&feed), range(100, 149));
    assert!(feed.window(&a()).at_latest());
    assert_eq!(feed.window(&a()).swaps(), swaps + 1);
    latest(&mut feed, page(&a(), 100, 149), Some(149));
    assert_eq!(feed.window(&a()).swaps(), swaps + 1);
}

#[test]
fn dropping_a_window_removes_its_rows_and_starts_it_over() {
    let mut feed = two_channels();
    around(&mut feed, page(&a(), 30, 79), 55, AroundOptions::default());
    let before = feed.clone();
    feed.drop_window(&a());
    let window = feed.window(&a());
    assert!(window.rows().is_empty());
    assert_eq!(feed.window(&b()), before.window(&b()));
    assert_eq!(window.swaps(), before.window(&a()).swaps() + 1);
    assert!(window.revision() > before.window(&a()).revision());
    assert!(!window.at_start());
    assert!(window.at_latest());
    assert_eq!(window.loading(), None);
    assert_eq!(window.error(), None);
    assert!(!window.missed_live());
    // Nothing held: nothing to drop.
    let dropped = feed.clone();
    feed.drop_window(&chan(99));
    assert_eq!(feed, dropped);
}
