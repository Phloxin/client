use pylon_call_api::Presence;

use super::super::*;
use super::support::{NOW, id};

fn lines(log: &TrafficLog) -> Vec<String> {
    log.entries()
        .map(|e| format!("{} {}", e.name, e.action.text()))
        .collect()
}

#[test]
fn crossing_between_offline_and_here_is_written_and_other_changes_are_not() {
    use Presence::{Away, DoNotDisturb, Offline, Online};
    let me = id(1);
    let mut log = TrafficLog::default();
    let mut change = |who: u64, was, now| log.presence(&id(who), "Alice", was, now, &me, NOW);
    change(2, Offline, Online);
    change(2, Online, Away);
    change(2, Away, DoNotDisturb);
    change(2, DoNotDisturb, Offline);
    change(2, Offline, Offline);
    change(1, Offline, Online);
    assert_eq!(lines(&log), ["Alice came online", "Alice went offline"]);
    assert_eq!(
        log.entries().next().unwrap().subject,
        TrafficSubject::Member {
            client: id(2),
            online: true
        }
    );
}

#[test]
fn kicks_bans_and_server_channels_are_written_oldest_first() {
    let me = id(1);
    let mut log = TrafficLog::default();
    log.removed(&id(2), "Bob", false, &me, NOW);
    log.removed(&id(3), "", true, &me, NOW + 1);
    log.removed(&me, "Me", true, &me, NOW + 2);
    log.channel_created("general", false, NOW + 3);
    log.channel_created("", true, NOW + 4);
    log.channel_deleted("", false, NOW + 5);
    log.channel_deleted("secret", true, NOW + 6);
    assert_eq!(
        lines(&log),
        [
            "Bob was kicked",
            "Someone was banned",
            "general was created",
            "A channel was deleted"
        ]
    );
    assert_eq!(
        log.entries().last().unwrap().subject,
        TrafficSubject::Channel
    );
    let ids: Vec<_> = log.entries().map(|e| e.id).collect();
    assert_eq!(ids, [1, 2, 3, 4]);
    log.clear();
    assert_eq!(log.entries().len(), 0);
}

#[test]
fn the_last_500_entries_are_kept() {
    let mut log = TrafficLog::default();
    for i in 0..=TRAFFIC_MAX {
        log.channel_created(&format!("c{i}"), false, NOW);
    }
    assert_eq!(TRAFFIC_MAX, 500);
    assert_eq!(log.entries().len(), 500);
    assert_eq!(log.entries().next().unwrap().name, "c1");
    assert_eq!(log.entries().next_back().unwrap().name, "c500");
}
