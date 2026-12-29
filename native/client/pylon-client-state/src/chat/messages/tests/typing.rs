use super::support::*;
use crate::chat::messages::{TYPING_MS, Typing, typing_line};

#[test]
fn our_notice_goes_to_one_channel_at_most_once_in_ten_seconds() {
    let mut typing = Typing::default();
    let start = 1_000_000;
    assert!(typing.notice(&a(), start));
    assert!(!typing.notice(&a(), start));
    assert!(!typing.notice(&a(), start + TYPING_MS - 1));
    assert!(typing.notice(&a(), start + TYPING_MS));
    assert_eq!(TYPING_MS, 10_000);
}

#[test]
fn each_channel_is_throttled_by_itself() {
    let mut typing = Typing::default();
    assert!(typing.notice(&a(), 500));
    assert!(typing.notice(&b(), 501));
    assert!(!typing.notice(&a(), 502));
}

#[test]
fn a_clock_set_back_does_not_keep_our_notice_back() {
    let mut typing = Typing::default();
    assert!(typing.notice(&a(), 1_000_000));
    assert!(typing.notice(&a(), 1_000));
}

#[test]
fn a_notice_stands_for_ten_seconds() {
    let mut typing = Typing::default();
    typing.started(a(), client(2), 5_000);
    assert_eq!(typing.next_expiry(), Some(15_000));
    assert!(!typing.expire(14_999));
    assert_eq!(typing.typing_in(&a(), None), [client(2)]);
    assert!(typing.expire(15_000));
    assert!(typing.typing_in(&a(), None).is_empty());
    assert_eq!(typing.next_expiry(), None);
}

#[test]
fn a_new_notice_replaces_the_clients_old_one_and_gives_it_ten_more_seconds() {
    let mut typing = Typing::default();
    typing.started(a(), client(2), 0);
    typing.started(a(), client(3), 100);
    typing.started(a(), client(2), 200);
    assert_eq!(typing.typing_in(&a(), None), [client(3), client(2)]);
    assert!(!typing.expire(10_000));
    // In another channel now: no longer typing in the first.
    typing.started(b(), client(2), 300);
    assert_eq!(typing.typing_in(&a(), None), [client(3)]);
    assert_eq!(typing.typing_in(&b(), None), [client(2)]);
}

#[test]
fn we_are_not_in_the_list_of_those_typing() {
    let mut typing = Typing::default();
    typing.started(a(), client(1), 0);
    typing.started(a(), client(2), 0);
    assert_eq!(typing.typing_in(&a(), Some(&client(1))), [client(2)]);
}

#[test]
fn a_clients_message_ends_only_their_own_notice() {
    let mut typing = Typing::default();
    typing.started(a(), client(2), 0);
    typing.started(a(), client(3), 0);
    assert!(typing.stopped(&client(2)));
    assert_eq!(typing.typing_in(&a(), None), [client(3)]);
    assert!(!typing.stopped(&client(2)));
}

#[test]
fn the_indicator_names_up_to_three_and_counts_no_further() {
    assert_eq!(typing_line::<&str>(&[]), None);
    assert_eq!(typing_line(&["Alice"]).as_deref(), Some("Alice is typing"));
    assert_eq!(
        typing_line(&["Alice", "Bob"]).as_deref(),
        Some("Alice and Bob are typing")
    );
    assert_eq!(
        typing_line(&["Alice", "Bob", "Cat"]).as_deref(),
        Some("Alice, Bob and Cat are typing")
    );
    assert_eq!(
        typing_line(&["Alice", "Bob", "Cat", "Dan"]).as_deref(),
        Some("Several people are typing")
    );
}
