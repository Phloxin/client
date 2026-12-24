use pylon_call_api::{ChannelKind, Directory};

use super::super::*;
use super::support::{channel, directory, id};

const ME: u64 = 9;
const A: u64 = 1;
const B: u64 = 2;
const C: u64 = 3;
const Z: u64 = 26;

fn people() -> Directory {
    directory(vec![], &[(A, "Alice"), (B, "Bob"), (C, "Cara")])
}

fn dm(participants: &[u64]) -> pylon_call_api::ChannelInfo {
    channel(100, "", ChannelKind::Direct, participants)
}

fn name(participants: &[u64], directory: &Directory) -> String {
    dm_display_name(&dm(participants), Some(&id(ME)), directory)
}

#[test]
fn the_other_participants_are_all_but_us() {
    let held = dm(&[A, ME, B]);
    assert_eq!(dm_others(&held, Some(&id(ME))), [&id(A), &id(B)]);
}

#[test]
fn a_participant_is_named_as_the_directory_names_them() {
    let directory = directory(vec![], &[(A, "Al")]);
    assert_eq!(name(&[ME, A], &directory), "Al");
}

#[test]
fn only_the_participants_say_who_is_in_a_dm() {
    assert_eq!(dm_others(&dm(&[B]), Some(&id(ME))), [&id(B)]);
}

#[test]
fn a_channel_with_no_other_participants_has_none() {
    assert!(dm_others(&dm(&[ME]), Some(&id(ME))).is_empty());
    assert!(dm_others(&dm(&[]), Some(&id(ME))).is_empty());
}

#[test]
fn a_dm_of_two_is_named_after_the_other_participant() {
    assert_eq!(name(&[ME, A], &people()), "Alice");
}

#[test]
fn a_group_dm_joins_every_other_name() {
    assert_eq!(name(&[A, B, C, ME], &people()), "Alice, Bob, Cara");
}

#[test]
fn an_unknown_id_reads_as_unknown() {
    let directory = directory(vec![], &[(A, "Al")]);
    assert_eq!(name(&[A, Z], &directory), "Al, Unknown");
}

#[test]
fn with_nobody_else_the_channel_name_or_a_general_one_is_used() {
    let notes = channel(100, "Notes", ChannelKind::Direct, &[ME]);
    assert_eq!(dm_display_name(&notes, Some(&id(ME)), &people()), "Notes");
    assert_eq!(name(&[ME], &people()), "Direct Message");
    assert_eq!(name(&[ME, A], &Directory::default()), "Unknown");
}

#[test]
fn who_is_in_the_call_reads_naturally_for_one_two_or_more() {
    let text = |names: &[&str]| {
        let names: Vec<String> = names.iter().map(|&n| n.to_owned()).collect();
        in_call_text(&names)
    };
    assert_eq!(text(&[]), "");
    assert_eq!(text(&["Alice"]), "Alice is in the call");
    assert_eq!(text(&["Alice", "Bob"]), "Alice and Bob are in the call");
    assert_eq!(
        text(&["Alice", "Bob", "Cara"]),
        "Alice, Bob and Cara are in the call"
    );
}

#[test]
fn the_dm_of_a_person_is_the_one_with_nobody_else_in_it() {
    let directory = directory(
        vec![
            channel(10, "", ChannelKind::Direct, &[ME, A, B]),
            channel(11, "general", ChannelKind::Voice, &[A]),
            channel(12, "", ChannelKind::Direct, &[A, ME]),
        ],
        &[],
    );
    assert_eq!(dm_with(&directory, &id(ME), &id(A)), Some(id(12)));
    assert_eq!(dm_with(&directory, &id(ME), &id(B)), None);
}
