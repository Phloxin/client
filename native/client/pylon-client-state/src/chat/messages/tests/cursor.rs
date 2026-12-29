use pylon_chat_api::ChannelId;

use super::support::*;
use crate::chat::messages::{Cursors, is_channel_unread, newer_message_id, waiting_count};

fn channels(entries: &[(ChannelId, Option<u64>)]) -> Cursors {
    let mut cursors = Cursors::default();
    for (channel, last) in entries {
        cursors.channel_updated(channel.clone(), last.map(id));
    }
    cursors
}

fn last(cursors: &Cursors, channel: ChannelId) -> Option<u64> {
    cursors.last_message(&channel).and_then(|n| n.as_u64())
}

#[test]
fn the_newer_of_two_message_ids_wins_and_none_means_no_messages() {
    let newer = |x: Option<u64>, y: Option<u64>| {
        newer_message_id(x.map(id).as_ref(), y.map(id).as_ref()).and_then(|n| n.as_u64())
    };
    assert_eq!(newer(None, None), None);
    assert_eq!(newer(None, Some(5)), Some(5));
    assert_eq!(newer(Some(5), None), Some(5));
    assert_eq!(newer(Some(9), Some(10)), Some(10));
    assert_eq!(newer(Some(10), Some(9)), Some(10));
    let older = 123_456_789_012_345_678;
    assert_eq!(newer(Some(older), Some(older + 1)), Some(older + 1));
    assert_eq!(newer(Some(older + 1), Some(older)), Some(older + 1));
}

#[test]
fn a_channel_change_before_a_message_does_not_undo_it() {
    let mut c = channels(&[(a(), Some(5))]);
    c.channel_updated(a(), Some(id(5)));
    c.created(a(), &id(6));
    assert_eq!(last(&c, a()), Some(6));
}

#[test]
fn a_message_right_behind_a_new_channel_lands_on_it() {
    let mut c = Cursors::default();
    c.channel_updated(a(), None);
    c.created(a(), &id(7));
    assert_eq!(last(&c, a()), Some(7));
}

#[test]
fn a_channel_change_before_a_delete_does_not_bring_the_message_back() {
    let mut c = channels(&[(a(), Some(6))]);
    c.channel_updated(a(), Some(id(6)));
    c.deleted(a(), &id(6), Some(id(5)));
    assert_eq!(last(&c, a()), Some(5));
}

#[test]
fn a_channel_change_sent_after_the_message_events_still_wins() {
    let mut c = channels(&[(a(), Some(5))]);
    c.created(a(), &id(6));
    c.created(a(), &id(7));
    // Channel events are applied as sent, so the later event decides even when its id is older.
    c.channel_updated(a(), Some(id(6)));
    assert_eq!(last(&c, a()), Some(6));
}

#[test]
fn two_sends_that_arrive_newest_first_keep_the_newest() {
    let mut c = channels(&[(a(), Some(5))]);
    c.channel_updated(a(), Some(id(5)));
    c.created(a(), &id(7));
    c.created(a(), &id(6));
    assert_eq!(last(&c, a()), Some(7));
}

#[test]
fn deleting_the_only_message_leaves_none() {
    let mut c = channels(&[(a(), Some(5))]);
    c.channel_updated(a(), Some(id(5)));
    c.deleted(a(), &id(5), None);
    assert_eq!(last(&c, a()), None);
}

#[test]
fn channel_changes_update_known_channels_and_add_new_ones() {
    let third = chan(3);
    let mut c = channels(&[(a(), Some(1)), (b(), Some(2))]);
    c.channel_updated(third.clone(), None);
    c.channel_updated(a(), Some(id(1)));
    assert_eq!(
        c,
        channels(&[(a(), Some(1)), (b(), Some(2)), (third, None)])
    );
    c.channel_updated(b(), Some(id(2)));
    assert_eq!(last(&c, a()), Some(1));
    assert_eq!(last(&c, b()), Some(2));
}

#[test]
fn a_channel_is_unread_with_a_newer_message_than_the_one_acknowledged() {
    let unread = |last: Option<u64>, acked: Option<u64>| {
        is_channel_unread(last.map(id).as_ref(), acked.map(id).as_ref())
    };
    assert!(!unread(None, None));
    assert!(unread(Some(5), None));
    assert!(!unread(None, Some(5)));
    assert!(!unread(Some(5), Some(5)));
    assert!(unread(Some(6), Some(5)));
    assert!(!unread(Some(5), Some(6)));
    assert!(unread(Some(10), Some(9)));
}

fn state(acked: &[(ChannelId, u64)], last: &[(ChannelId, Option<u64>)]) -> Cursors {
    let mut cursors = channels(last);
    for (channel, n) in acked {
        cursors.read(channel.clone(), Some(id(*n)));
    }
    cursors
}

fn waiting(cursors: &Cursors, listed: &[(u64, bool)]) -> usize {
    let listed: Vec<(ChannelId, bool)> = listed.iter().map(|(n, dm)| (chan(*n), *dm)).collect();
    waiting_count(listed.iter().map(|(c, dm)| (c, *dm)), cursors)
}

#[test]
fn unread_dms_count_each_once_and_read_and_empty_ones_do_not() {
    // 2 is read, 3 was never opened, 4 has no message.
    let cursors = state(
        &[(chan(1), 40), (chan(2), 50)],
        &[
            (chan(1), Some(50)),
            (chan(2), Some(50)),
            (chan(3), Some(50)),
            (chan(4), None),
        ],
    );
    assert_eq!(
        waiting(&cursors, &[(1, true), (2, true), (3, true), (4, true)]),
        2
    );
}

#[test]
fn a_server_channel_counts_only_for_a_mention_we_have_not_read() {
    let count = |acked: Option<u64>, mention: Option<u64>| {
        let acked: Vec<(ChannelId, u64)> = acked.into_iter().map(|n| (chan(1), n)).collect();
        let mut cursors = state(&acked, &[(chan(1), Some(50))]);
        if let Some(mention) = mention {
            cursors.mentioned(chan(1), &id(mention));
        }
        waiting(&cursors, &[(1, false)])
    };
    assert_eq!(count(Some(40), None), 0);
    assert_eq!(count(Some(40), Some(45)), 1);
    assert_eq!(count(None, Some(45)), 1);
    // Read past the mention, with newer messages still unread.
    assert_eq!(count(Some(47), Some(45)), 0);
    assert_eq!(count(Some(50), Some(45)), 0);
    // The mention was deleted.
    let mut cursors = state(&[(chan(1), 40)], &[(chan(1), Some(50))]);
    cursors.mentioned(chan(1), &id(45));
    cursors.deleted(chan(1), &id(45), Some(id(50)));
    assert_eq!(waiting(&cursors, &[(1, false)]), 0);
}

#[test]
fn a_mention_in_a_dm_does_not_count_it_twice() {
    let mut cursors = state(&[(chan(1), 40)], &[(chan(1), Some(50))]);
    cursors.mentioned(chan(1), &id(50));
    assert_eq!(waiting(&cursors, &[(1, true)]), 1);
}

#[test]
fn waiting_ids_compare_as_numbers_past_what_a_double_holds() {
    let mut cursors = state(
        &[(chan(1), 9_999_999_999_999_999_999)],
        &[(chan(1), Some(10_000_000_000_000_000_002))],
    );
    cursors.mentioned(chan(1), &id(10_000_000_000_000_000_001));
    assert_eq!(waiting(&cursors, &[(1, false)]), 1);
}
