use pylon_chat_api::Poll;

use super::super::model::*;
use super::{ids, option, poll};

fn voters(generation: u64, voters: u32) -> Poll {
    Poll {
        voters,
        ..poll(generation)
    }
}

fn voted(generation: u64, mine: &[u64]) -> Poll {
    Poll {
        mine: Some(ids(mine)),
        ..poll(generation)
    }
}

fn mine(state: &PollState) -> Option<Vec<pylon_chat_api::Snowflake>> {
    state.shown().mine
}

#[test]
fn news_without_our_votes_says_nothing_about_them() {
    assert_eq!(mine(&PollState::new(poll(3))), None);
    assert_eq!(mine(&PollState::new(voted(3, &[]))), Some(ids(&[])));
}

#[test]
fn newer_news_replaces_the_poll_and_older_or_equal_news_is_dropped() {
    let mut held = PollState::new(voters(5, 4));
    let before = held.clone();
    assert!(!held.merge(voters(4, 1)));
    assert!(!held.merge(voters(5, 9)));
    assert_eq!(held, before);
    assert!(held.merge(voters(6, 7)));
    assert_eq!((held.poll().generation, held.poll().voters), (6, 7));
}

#[test]
fn our_votes_come_only_from_news_that_names_them_and_is_newer_than_the_last_that_did() {
    let mut held = PollState::new(voted(5, &[10]));
    // Told to everybody: newer, and without our votes.
    assert!(held.merge(poll(6)));
    assert_eq!(held.poll().generation, 6);
    assert_eq!(mine(&held), Some(ids(&[10])));
    // An answer from before the last one taken.
    let before = held.clone();
    assert!(!held.merge(voted(4, &[])));
    assert_eq!(held, before);
    assert!(held.merge(voted(7, &[11])));
    assert_eq!(mine(&held), Some(ids(&[11])));
}

#[test]
fn our_votes_and_what_everybody_sees_are_judged_apart() {
    let mut held = PollState::new(voters(8, 3));
    let answer = Poll {
        voters: 2,
        ..voted(7, &[10])
    };
    assert!(held.merge(answer));
    assert_eq!((held.poll().generation, held.poll().voters), (8, 3));
    assert_eq!(mine(&held), Some(ids(&[10])));
    // The votes are of 7: what names them as of 7 is no newer.
    assert!(!held.voted(7, ids(&[11])));
}

#[test]
fn our_votes_are_cut_to_the_options_the_poll_still_has() {
    let mut three = voted(5, &[10, 12]);
    three.answers.push(option(12, "Option 12", 0));
    let mut held = PollState::new(three);
    assert!(held.merge(poll(6)));
    assert_eq!(mine(&held), Some(ids(&[10])));
    assert_eq!(my_votes(held.poll()), ids(&[10]).iter().collect::<Vec<_>>());
}

#[test]
fn votes_newer_than_the_options_wait_for_them() {
    let mut held = PollState::new(voted(5, &[]));
    // Another device added option 12 and voted for it, and that vote came first.
    assert!(held.voted(6, ids(&[12])));
    assert_eq!(mine(&held), Some(ids(&[12])));
    assert!(my_votes(held.poll()).is_empty());
    let mut added = poll(6);
    added.answers.push(option(12, "Option 12", 0));
    assert!(held.merge(added));
    assert_eq!(my_votes(held.poll()), ids(&[12]).iter().collect::<Vec<_>>());
}

#[test]
fn our_votes_told_alone_count_by_their_own_generation() {
    let mut held = PollState::new(voted(5, &[10]));
    let before = held.clone();
    assert!(!held.voted(5, ids(&[11])));
    assert!(!held.voted(4, ids(&[11])));
    assert_eq!(held, before);
    assert!(held.voted(6, ids(&[11])));
    assert_eq!(mine(&held), Some(ids(&[11])));
    assert!(!held.voted(6, ids(&[10])));
}

#[test]
fn a_poll_is_closed_by_somebody_or_once_the_servers_clock_reaches_its_end() {
    let open = Poll {
        expires_at_ms: 1000,
        ..poll(1)
    };
    assert!(!is_poll_closed(&open, 999));
    assert!(is_poll_closed(&open, 1000));
    let closed = Poll {
        closed_at_ms: Some(500),
        ..open
    };
    assert!(is_poll_closed(&closed, 600));
}

#[test]
fn a_poll_refused_as_closed_shows_closed_until_the_server_says_when() {
    let open = Poll {
        expires_at_ms: 10_000,
        ..poll(4)
    };
    let mut held = PollState::new(open.clone());
    assert!(held.close(4000));
    assert_eq!(held.poll().closed_at_ms, Some(4000));
    assert_eq!(held.poll().generation, 4);
    assert!(!held.close(5000));
    assert_eq!(held.poll().closed_at_ms, Some(4000));
    // Past its end it closed at its end.
    let mut late = PollState::new(open.clone());
    late.close(20_000);
    assert_eq!(late.poll().closed_at_ms, Some(10_000));
    assert!(held.merge(Poll {
        generation: 5,
        closed_at_ms: Some(3500),
        ..open
    }));
    assert_eq!(held.poll().closed_at_ms, Some(3500));
}

#[test]
fn an_option_the_server_no_longer_has_is_dropped_with_our_vote_on_it() {
    let mut held = PollState::new(voted(3, &[11]));
    assert!(held.drop_answer(&ids(&[11])[0]));
    let left: Vec<_> = held.poll().answers.iter().map(|a| a.id.clone()).collect();
    assert_eq!(left, ids(&[10]));
    assert_eq!(mine(&held), Some(ids(&[])));
    assert!(!held.drop_answer(&ids(&[11])[0]));
}

#[test]
fn shares_are_of_the_voters_rounded_and_0_while_nobody_voted() {
    assert_eq!(poll_percent(0, 0), 0);
    assert_eq!(poll_percent(3, 0), 0);
    assert_eq!(poll_percent(9, 18), 50);
    assert_eq!(poll_percent(1, 3), 33);
    assert_eq!(poll_percent(2, 3), 67);
    assert_eq!(poll_percent(4, 4), 100);
    assert_eq!(poll_percent(u32::MAX, 1), 100);
}

#[test]
fn the_most_votes_win_once_closed_every_tie_and_none_without_votes() {
    let counted = Poll {
        answers: vec![option(1, "a", 3), option(2, "b", 9), option(3, "c", 9)],
        ..poll(1)
    };
    assert!(poll_winners(&counted, false).is_empty());
    let won: Vec<_> = poll_winners(&counted, true)
        .iter()
        .map(|a| a.id.clone())
        .collect();
    assert_eq!(won, ids(&[2, 3]));
    assert!(poll_winners(&poll(1), true).is_empty());
}

#[test]
fn options_can_be_added_while_open_allowed_and_under_the_most() {
    let custom = Poll {
        custom: true,
        ..poll(1)
    };
    assert!(can_add_option(&custom, false, 20));
    assert!(!can_add_option(&custom, true, 20));
    assert!(!can_add_option(&custom, false, 2));
    assert!(!can_add_option(&poll(1), false, 20));
}
