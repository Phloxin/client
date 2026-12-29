use pylon_chat_api::{Message, MessageKind};

use super::support::*;
use crate::chat::messages::Search;

fn said(n: u64, text: &str) -> Message {
    Message {
        content: text.to_owned(),
        ..msg(&a(), n)
    }
}

fn search(query: &str) -> Search {
    let mut search = Search::default();
    search.set_query(query);
    search
}

fn found(query: &str, rows: &[Message]) -> Vec<u64> {
    search(query)
        .matches(rows)
        .iter()
        .filter_map(|n| n.as_u64())
        .collect()
}

#[test]
fn a_query_matches_whatever_the_case_and_surrounding_spaces_oldest_first() {
    let rows = [said(9, "Hello there"), said(10, "no"), said(11, "oh HELLO")];
    assert_eq!(found("  hello ", &rows), [9, 11]);
}

#[test]
fn a_blank_query_matches_nothing_and_has_no_counter() {
    let rows = [said(1, "a b")];
    assert!(found("   ", &rows).is_empty());
    assert_eq!(search("   ").counter(&[]), None);
}

#[test]
fn a_poll_matches_by_its_question_and_an_activity_not_by_its_name() {
    let poll = Message {
        kind: MessageKind::Interactable,
        label: Some("Which map?".to_owned()),
        ..said(1, "")
    };
    let activity = Message {
        kind: MessageKind::Activity,
        label: Some("Map game".to_owned()),
        ..said(2, "")
    };
    assert_eq!(found("map", &[poll, activity]), [1]);
}

#[test]
fn the_counter_says_which_match_of_how_many() {
    let search = search("x");
    assert_eq!(
        search.counter(&[id(7), id(8), id(9)]).as_deref(),
        Some("1/3")
    );
    assert_eq!(search.counter(&[]).as_deref(), Some("0/0"));
    assert_eq!(search.current(&[]), None);
}

#[test]
fn next_and_previous_go_around_the_ends() {
    let matches = [id(7), id(8), id(9)];
    let mut search = search("x");
    search.step(-1, &matches);
    assert_eq!(search.current(&matches), Some(&id(9)));
    search.step(1, &matches);
    assert_eq!(search.current(&matches), Some(&id(7)));
    search.step(1, &matches);
    search.step(1, &matches);
    search.step(1, &matches);
    assert_eq!(search.current(&matches), Some(&id(7)));
    search.step(1, &[]);
    assert_eq!(search.current(&matches), Some(&id(7)));
}

#[test]
fn the_current_match_stays_so_wherever_it_is_among_the_others() {
    let mut search = search("x");
    // By number and not by text, which would put 100 before 20.
    search.step(1, &[id(9), id(20), id(100)]);
    let more = [id(3), id(8), id(9), id(20), id(100)];
    assert_eq!(search.current(&more), Some(&id(20)));
    assert_eq!(search.counter(&more).as_deref(), Some("4/5"));
    search.step(1, &more);
    assert_eq!(search.current(&more), Some(&id(100)));
}

#[test]
fn the_nearest_later_match_takes_the_place_of_one_that_is_gone_or_else_the_nearest_earlier() {
    let mut search = search("x");
    search.step(1, &[id(7), id(8), id(9)]);
    let without = [id(6), id(7), id(9), id(10)];
    assert_eq!(search.current(&without), Some(&id(9)));
    assert_eq!(search.counter(&without).as_deref(), Some("3/4"));
    assert_eq!(search.current(&[id(6), id(7)]), Some(&id(7)));
    // A step goes from there.
    search.step(1, &without);
    assert_eq!(search.current(&without), Some(&id(10)));
}

#[test]
fn a_new_query_starts_at_its_first_match() {
    let matches = [id(7), id(8), id(9)];
    let mut search = search("x");
    search.step(1, &matches);
    search.set_query("y");
    assert_eq!(search.current(&matches), Some(&id(7)));
}
