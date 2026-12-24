use pylon_chat_api::Reaction;

use super::support::*;
use crate::chat::messages::reactions::{keep_reactors, merge_reactors};
use crate::chat::messages::{apply_reaction, needs_reactors, reaction_title};

const UP: &str = "👍";

fn react(chips: &mut Vec<Reaction>, who: u64, added: bool) -> bool {
    apply_reaction(chips, UP, &client(who), added, Some(&client(1)))
}

#[test]
fn a_first_reaction_makes_a_chip_whose_reactor_needs_no_fetching() {
    let mut chips = Vec::new();
    assert!(react(&mut chips, 2, true));
    assert_eq!(chips.len(), 1);
    assert_eq!((chips[0].count, chips[0].me), (1, false));
    assert_eq!(chips[0].reactors, [client(2)]);
    assert!(chips[0].reactors_loaded);
}

#[test]
fn the_echo_of_our_own_toggle_changes_nothing() {
    let mut chips = vec![chip(UP, 2, false, &[])];
    assert!(react(&mut chips, 1, true));
    assert_eq!((chips[0].count, chips[0].me), (3, true));
    assert!(!react(&mut chips, 1, true));
    assert_eq!(chips[0].count, 3);
    assert!(react(&mut chips, 1, false));
    assert!(!react(&mut chips, 1, false));
    assert_eq!((chips[0].count, chips[0].me), (2, false));
}

#[test]
fn a_known_reactor_added_again_is_not_counted_twice() {
    let mut chips = vec![chip(UP, 1, false, &[2])];
    assert!(!react(&mut chips, 2, true));
    assert_eq!(chips[0].count, 1);
}

#[test]
fn a_chip_goes_with_its_last_reaction_and_a_removal_without_a_chip_is_nothing() {
    let mut chips = vec![chip(UP, 1, false, &[2])];
    assert!(react(&mut chips, 2, false));
    assert!(chips.is_empty());
    assert!(!react(&mut chips, 2, false));
}

#[test]
fn reactors_are_asked_for_only_while_the_known_ones_do_not_make_up_the_count() {
    let me = client(1);
    let needs = |chip: &Reaction| needs_reactors(chip, Some(&me));
    assert!(needs(&chip(UP, 2, false, &[])));
    assert!(needs(&chip(UP, 2, true, &[1])));
    assert!(!needs(&chip(UP, 1, true, &[])));
    assert!(!needs(&chip(UP, 2, true, &[2])));
    let mut asked = chip(UP, 5, false, &[]);
    asked.reactors_loaded = true;
    assert!(!needs(&asked));
}

#[test]
fn fetched_reactors_join_the_known_ones_once_each() {
    let mut held = chip(UP, 4, false, &[3]);
    merge_reactors(&mut held, &[client(2), client(3), client(4)]);
    assert_eq!(held.reactors, [client(3), client(2), client(4)]);
    assert!(held.reactors_loaded);
}

#[test]
fn a_newer_copy_keeps_the_reactors_only_of_chips_whose_count_is_the_same() {
    let mut loaded = chip(UP, 1, false, &[2]);
    loaded.reactors_loaded = true;
    let mut moved = chip("🍅", 1, false, &[3]);
    moved.reactors_loaded = true;
    let held = vec![loaded.clone(), moved];
    let mut new = vec![chip(UP, 1, false, &[]), chip("🍅", 2, false, &[])];
    keep_reactors(&held, &mut new);
    assert_eq!(new[0], loaded);
    assert_eq!(new[1], chip("🍅", 2, false, &[]));
}

#[test]
fn a_chips_hover_text_names_who_reacted_and_counts_the_rest() {
    let me = client(1);
    let title = |chip: &Reaction| {
        reaction_title(chip, Some(&me), |c| match c.as_u64() {
            Some(2) => Some("Alice".to_owned()),
            Some(3) => Some("Bob".to_owned()),
            _ => None,
        })
    };
    assert_eq!(
        title(&chip(UP, 4, true, &[1, 2])),
        "You, Alice, and 2 others reacted with 👍"
    );
    assert_eq!(title(&chip(UP, 1, true, &[])), "You reacted with 👍");
    assert_eq!(
        title(&chip(UP, 2, false, &[2, 3])),
        "Alice and Bob reacted with 👍"
    );
    assert_eq!(
        title(&chip(UP, 2, false, &[2, 9])),
        "Alice and 1 other reacted with 👍"
    );
    assert_eq!(title(&chip(UP, 1, false, &[])), "1 reaction");
    assert_eq!(title(&chip(UP, 3, false, &[9])), "3 reactions");
}

#[test]
fn a_hover_text_gives_at_most_eight_names() {
    let reactors: Vec<u64> = (10..20).collect();
    let title = reaction_title(&chip(UP, 10, false, &reactors), None, |c| {
        Some(c.to_string())
    });
    assert_eq!(
        title,
        "10, 11, 12, 13, 14, 15, 16, 17, and 2 others reacted with 👍"
    );
}
