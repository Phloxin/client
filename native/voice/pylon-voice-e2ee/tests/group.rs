// Members against the real delivery service, sequenced by a port of the node's group state
// machine (tests/support/node.rs), on a simulated clock.

#[allow(dead_code)]
mod support;

use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pylon_e2ee::FrameError;
use pylon_voice_e2ee::{
    E2eeMember, EngineKeyError, FatalReason, JOIN_TIMEOUT, MAX_FAILED_JOINS, Now, Output,
    RETIRE_AFTER, StatusKind,
};
use pylon_voice_signal::{ErrorCode, GroupEvent, GroupParams, GroupRequest};
use support::{
    call::{Call, open_with, seal_with},
    node::{E2eeConfig, GroupState},
};

const A: u64 = 101;
const B: u64 = 102;
const C: u64 = 103;
const D: u64 = 104;

/// A call of `ids`, each joined and settled in turn.
fn call_of(ids: &[u64]) -> Call {
    let mut call = Call::new();
    for id in ids {
        call.add(*id);
        call.settle();
    }
    call
}

fn requests(outputs: &[Output]) -> Vec<&GroupRequest> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Request(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn is_key_package(request: &GroupRequest) -> bool {
    matches!(request, GroupRequest::KeyPackage { .. })
}

fn last_event(call: &Call, at: usize, pick: impl Fn(&GroupEvent) -> bool) -> GroupEvent {
    call.clients[at]
        .seen
        .iter()
        .rev()
        .find(|event| pick(event))
        .cloned()
        .expect("no such event")
}

#[test]
fn first_member_founds_the_group_and_others_join_by_welcome() {
    let mut call = Call::new();
    let a = call.add(A);
    call.settle();

    // Alone in the channel: the node asks it to found, and it sends under epoch 0 at once.
    assert!(matches!(
        call.clients[a].seen.as_slice(),
        [GroupEvent::CreateGroup { .. }]
    ));
    let sent = &call.clients[a].sent;
    assert!(is_key_package(&sent[0]));
    assert!(matches!(sent[1], GroupRequest::GroupCreated { .. }));
    assert_eq!(call.node.epoch(), Some(0));
    assert_eq!(call.clients[a].sending.as_ref().map(|k| k.epoch), Some(0));
    assert!(call.clients[a].media_ready);
    assert!(call.clients[a].keys.is_empty(), "nobody else to hear yet");
    call.assert_agree(&[a]);

    let b = call.add(B);
    call.settle();
    assert_eq!(call.node.epoch(), Some(1));
    assert!(matches!(
        call.clients[b].seen.as_slice(),
        [
            GroupEvent::Welcome { epoch: 1, .. },
            GroupEvent::Execute { epoch: 1 }
        ]
    ));
    // The committer was the only member: it committed its own proposals.
    assert!(
        call.clients[a]
            .sent
            .iter()
            .any(|r| matches!(r, GroupRequest::Commit { epoch: 0, .. }))
    );

    let c = call.add(C);
    call.settle();
    assert_eq!(call.node.epoch(), Some(2));
    call.assert_agree(&[a, b, c]);
    call.assert_everyone_hears_everyone(&[a, b, c]);
}

#[test]
fn every_member_derives_the_same_key_for_each_sender_and_epoch() {
    let mut call = call_of(&[A, B, C, D]);
    let everyone = [0, 1, 2, 3];
    call.assert_agree(&everyone);

    for sender in everyone {
        let id = call.clients[sender].id();
        let own = call.clients[sender].sending.clone().unwrap();
        for to in everyone.into_iter().filter(|to| *to != sender) {
            let theirs = &call.clients[to].keys[&(id, own.epoch)];
            assert_eq!(theirs.key, own.key, "{to}'s key for {sender}");
            assert_eq!(theirs.format, own.format);
        }
        // Older epochs both still hold agree too.
        for epoch in 0..own.epoch {
            let held: Vec<_> = everyone
                .into_iter()
                .filter(|to| *to != sender)
                .filter_map(|to| call.clients[to].keys.get(&(id, epoch)))
                .map(|key| key.key)
                .collect();
            assert!(held.windows(2).all(|w| w[0] == w[1]));
        }
    }
    // Nobody holds a key for itself.
    for at in everyone {
        let id = call.clients[at].id();
        assert!(
            call.clients[at]
                .keys
                .keys()
                .all(|(sender, _)| *sender != id)
        );
    }
}

#[test]
fn joiner_sends_under_the_new_epoch_only_after_execute() {
    let mut call = call_of(&[A, B]);
    let c = call.add(C);
    call.settle();

    // The members keep sending under epoch 1 until Execute, though they can decrypt epoch 2 as
    // soon as they merged the commit and said Ready.
    let outputs = &call.clients[0].outputs;
    let set_key = outputs
        .iter()
        .position(|o| matches!(o, Output::SetKey(k) if k.epoch == 2))
        .unwrap();
    let ready = outputs
        .iter()
        .position(|o| matches!(o, Output::Request(GroupRequest::Ready { epoch: 2 })))
        .unwrap();
    let sending = outputs
        .iter()
        .position(|o| matches!(o, Output::SendingKey(Some(k)) if k.epoch == 2))
        .unwrap();
    assert!(set_key < ready && ready < sending);

    // The joiner only reports media ready at the Execute of the epoch it joined.
    let outputs = &call.clients[c].outputs;
    let ready_at = outputs
        .iter()
        .position(|o| matches!(o, Output::MediaReady(true)))
        .unwrap();
    let keyed_at = outputs
        .iter()
        .position(|o| matches!(o, Output::SendingKey(Some(_))))
        .unwrap();
    assert!(keyed_at <= ready_at);
    assert!(
        !outputs[..keyed_at]
            .iter()
            .any(|o| matches!(o, Output::MediaReady(true)))
    );
}

#[test]
fn a_leaver_cannot_derive_the_epoch_the_rest_move_to() {
    let mut call = call_of(&[A, B, C]);
    let epoch = call.node.epoch().unwrap();

    // The node drops C (its session is gone) while C keeps everything it had.
    call.forget_session(2);
    call.settle();
    assert_eq!(call.node.epoch(), Some(epoch + 1));
    call.assert_agree(&[0, 1]);
    call.assert_everyone_hears_everyone(&[0, 1]);

    // C's own frames, still under the old epoch, are heard until that epoch retires.
    let from_c = call.seal(2, b"still old");

    // Even handed the proposals and the commit that move the rest on, C derives no key for the
    // new epoch: the commit removes it.
    let proposals = last_event(&call, 0, |e| matches!(e, GroupEvent::Proposals { .. }));
    let commit = last_event(&call, 0, |e| matches!(e, GroupEvent::Commit { .. }));
    call.inject(2, proposals);
    call.inject(2, commit);
    let new = (epoch + 1) as u8;
    assert!(call.clients[2].keys.keys().all(|(_, e)| *e != new));
    assert!(call.clients[2].sending.is_none());
    let sealed = call.seal(0, b"after the leave");
    assert_eq!(call.open(2, A, &sealed), Err(FrameError::NoKey));

    assert_eq!(call.open(0, C, &from_c), Ok(b"still old".to_vec()));
    call.run_for(RETIRE_AFTER);
    assert_eq!(call.open(0, C, &from_c), Err(FrameError::NoKey));
    assert!(call.clients[0].keys.keys().all(|(sender, _)| *sender != C));
}

#[test]
fn leaving_voice_drops_every_key() {
    let mut call = call_of(&[A, B]);
    call.leave(1);
    let client = &call.clients[1];
    assert!(client.keys.is_empty());
    assert!(client.sending.is_none());
    assert!(!client.media_ready);
    assert_eq!(call.status(1).kind, StatusKind::Idle);
    call.settle();
    call.assert_agree(&[0]);
}

#[test]
fn a_commit_that_removes_us_while_in_the_channel_rejoins() {
    let mut call = call_of(&[A, B, C]);
    call.forget_session(2);
    call.settle();

    // C gets the proposals and the commit that removed it. (The node itself sends neither to a
    // removed leaf, so this is the member's own guard.)
    let proposals = last_event(&call, 0, |e| matches!(e, GroupEvent::Proposals { .. }));
    let commit = last_event(&call, 0, |e| matches!(e, GroupEvent::Commit { .. }));
    let before = call.clients[2].key_packages_sent();
    call.inject(2, proposals);
    assert_eq!(call.clients[2].key_packages_sent(), before);
    call.inject(2, commit);
    let client = &call.clients[2];
    assert!(client.keys.is_empty());
    assert!(client.sending.is_none());
    assert_eq!(client.key_packages_sent(), before + 1);
    assert_eq!(call.status(2).kind, StatusKind::Joining);
}

#[test]
fn old_epochs_retire_ten_seconds_after_the_execute_that_replaced_them() {
    let mut call = call_of(&[A, B]);
    let old = call.seal(0, b"under epoch 1");
    let started = call.now;
    call.add(C);
    call.settle();
    assert_eq!(call.node.epoch(), Some(2));
    assert_eq!(call.clients[1].epochs_of(A), vec![1, 2]);
    assert_eq!(call.open(1, A, &old), Ok(b"under epoch 1".to_vec()));

    // The retire timer started at the Execute, which `settle` ended on.
    assert!(call.now - started <= Duration::from_millis(100));
    call.run_for(RETIRE_AFTER - Duration::from_millis(100));
    assert_eq!(call.clients[1].epochs_of(A), vec![1, 2]);
    call.run_for(Duration::from_millis(200));
    assert_eq!(call.clients[1].epochs_of(A), vec![2]);
    assert_eq!(call.open(1, A, &old), Err(FrameError::NoKey));
    // The epoch being sent under is never retired.
    call.run_for(RETIRE_AFTER * 3);
    assert_eq!(call.clients[1].epochs_of(A), vec![2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn at_most_four_epochs_are_kept() {
    let mut call = call_of(&[A, B]);
    // Five changes well inside the retire time: joins and leaves of others.
    for (n, id) in [C, D, 105, 106, 107].into_iter().enumerate() {
        let at = call.add(id);
        call.settle();
        if n % 2 == 1 {
            call.leave(at);
            call.settle();
        }
    }
    let epoch = call.node.epoch().unwrap();
    assert!(epoch >= 7);
    let kept = call.clients[1].epochs_of(A);
    assert_eq!(kept.len(), 4, "{kept:?}");
    assert_eq!(*kept.last().unwrap(), epoch as u8);
    let everyone: Vec<usize> = (0..call.clients.len())
        .filter(|at| call.clients[*at].member_ref.is_some())
        .collect();
    call.assert_everyone_hears_everyone(&everyone);
}

#[test]
fn a_new_session_in_the_same_channel_replaces_our_leaf_and_keeps_the_keys() {
    let mut call = call_of(&[A, B, C]);
    let group = call.node.group_id();
    let old = call.seal(0, b"before the reconnect");

    call.new_session(1);
    // Until the rejoin commits, B keeps the old group's keys and keeps sending.
    assert_eq!(call.open(1, A, &old), Ok(b"before the reconnect".to_vec()));
    assert!(call.clients[1].sending.is_some());
    call.settle();

    assert_eq!(call.node.group_id(), group);
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
    // A rejoin into the group it was sending in kept media flowing throughout.
    assert!(
        !call.clients[1]
            .outputs
            .iter()
            .any(|o| matches!(o, Output::MediaReady(false)))
    );
    assert_eq!(call.open(1, A, &old), Ok(b"before the reconnect".to_vec()));
}

#[test]
fn a_move_drops_the_old_group_and_joins_the_new_one() {
    let mut one = call_of(&[A, B]);
    let mut two = Call::with_channel(2);
    two.add(C);
    two.settle();

    let moving = one.move_out(1);
    let b = two.move_in(moving);
    // Every key of the old channel went at once.
    assert!(two.clients[b].keys.keys().all(|(sender, _)| *sender == C));
    two.settle();
    one.settle();

    one.assert_agree(&[0]);
    two.assert_agree(&[0, b]);
    two.assert_everyone_hears_everyone(&[0, b]);
    assert!(two.clients[b].keys.keys().all(|(sender, _)| *sender == C));
    // Media stopped between the move and the Execute that let B in.
    let outputs = &two.clients[b].outputs;
    let stopped = outputs
        .iter()
        .rposition(|o| matches!(o, Output::MediaReady(false)))
        .unwrap();
    assert!(outputs[stopped..].contains(&Output::MediaReady(true)));
}

/// A node that waits long for Readies, so a joiner sits between its Welcome and the Execute.
fn slow_ready() -> E2eeConfig {
    E2eeConfig {
        ready_deadline: Duration::from_secs(15),
        ..E2eeConfig::default()
    }
}

#[test]
fn a_move_leaves_no_retire_behind_to_take_the_new_groups_epoch_of_the_same_number() {
    // B's Execute of epoch 2 sets its epoch 1 to retire ten seconds later.
    let mut one = call_of(&[A, B]);
    one.add(C);
    one.settle();
    assert_eq!(one.node.epoch(), Some(2));

    // The other channel's group puts B in at its own epoch 1, and that epoch's Execute waits on
    // D's lost Ready past the moment the old epoch 1 was due to retire.
    let mut two = Call::with_config(2, slow_ready());
    let now = one.now.max(two.now);
    (one.now, two.now) = (now, now);
    let d = two.add(D);
    two.settle();
    two.clients[d].lose_readies = 1;
    let b = two.move_in(one.move_out(1));
    two.run_for(slow_ready().ready_deadline + Duration::from_secs(1));
    two.settle();

    assert_eq!(two.node.epoch(), Some(1));
    assert!(two.clients[b].sending.is_some());
    two.assert_agree(&[d, b]);
    two.assert_everyone_hears_everyone(&[d, b]);
}

#[test]
fn a_welcome_into_a_new_group_leaves_no_retire_behind_to_take_its_epoch_of_the_same_number() {
    let mut call = Call::with_config(1, slow_ready());
    for id in [A, B, C] {
        call.add(id);
        call.settle();
    }
    // Each Execute of epoch 2 set the senders' epoch 1 to retire ten seconds later.
    assert_eq!(call.node.epoch(), Some(2));
    let group = call.node.group_id();

    // Nobody commits D's add, so the node founds a new group through D and welcomes the others
    // into its epoch 1, whose Execute then waits on D's lost Ready past that retire.
    for client in &mut call.clients {
        client.lose_commits = 1;
    }
    let d = call.add(D);
    call.clients[d].lose_readies = 1;
    call.run_for(slow_ready().ready_deadline + Duration::from_secs(5));
    call.settle();

    assert_ne!(call.node.group_id(), group);
    assert_eq!(call.node.epoch(), Some(1));
    call.assert_agree(&[0, 1, 2, d]);
    call.assert_everyone_hears_everyone(&[0, 1, 2, d]);
}

#[test]
fn a_rejoin_into_the_same_group_still_retires_the_epoch_it_replaced() {
    let mut call = call_of(&[A, B, C]);
    // B's Execute of epoch 2 set its epoch 1 to retire ten seconds later.
    let replaced = call.now;
    call.run_for(Duration::from_secs(2));
    call.new_session(1);
    call.settle();
    assert_eq!(call.node.epoch(), Some(3));
    let rejoined = call.now;
    assert_eq!(call.clients[1].epochs_of(A), vec![1, 2, 3]);

    call.run_for(replaced + RETIRE_AFTER + Duration::from_millis(100) - call.now);
    assert_eq!(call.clients[1].epochs_of(A), vec![2, 3]);
    call.run_for(rejoined + RETIRE_AFTER + Duration::from_millis(100) - call.now);
    assert_eq!(call.clients[1].epochs_of(A), vec![3]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn the_next_member_commits_when_the_committer_is_too_slow() {
    let mut call = call_of(&[A, B]);
    call.clients[0].lose_commits = 1;
    call.add(C);
    call.settle();
    assert!(
        call.clients[1]
            .seen
            .iter()
            .any(|e| matches!(e, GroupEvent::CommitRequested { .. }))
    );
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn the_group_is_founded_again_when_nobody_can_commit() {
    let mut call = call_of(&[A, B]);
    let group = call.node.group_id();
    call.clients[0].lose_commits = 1;
    call.clients[1].lose_commits = 1;
    call.add(C);
    call.settle();

    assert_ne!(call.node.group_id(), group);
    assert!(
        call.clients[0]
            .seen
            .iter()
            .any(|e| matches!(e, GroupEvent::Rejoin))
    );
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
    // Nothing of the old group is kept: the rejoiners entered the new one at epoch 1.
    assert_eq!(call.node.epoch(), Some(1));
    assert_eq!(call.clients[0].epochs_of(B), vec![1]);
    assert_eq!(call.clients[0].epochs_of(C), vec![1]);
}

#[test]
fn a_commit_we_cannot_apply_fails_the_join_and_rejoins() {
    let mut call = call_of(&[A, B, C]);
    let epoch = call.node.epoch().unwrap();
    let before = call.clients[1].key_packages_sent();
    call.inject(
        1,
        GroupEvent::Commit {
            epoch,
            commit: STANDARD.encode(b"not a commit"),
        },
    );
    assert_eq!(call.clients[1].key_packages_sent(), before + 1);
    call.settle();
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn duplicate_and_out_of_order_events() {
    let mut call = call_of(&[A, B, C]);
    let epoch = call.node.epoch().unwrap();
    let packages = call.clients[1].key_packages_sent();

    // A repeated Execute changes nothing.
    call.inject(1, GroupEvent::Execute { epoch });
    // An Execute for an epoch never entered is ignored.
    call.inject(1, GroupEvent::Execute { epoch: epoch + 5 });
    assert_eq!(call.clients[1].key_packages_sent(), packages);
    assert_eq!(call.clients[1].sending.as_ref().unwrap().epoch, epoch as u8);
    call.assert_agree(&[0, 1, 2]);

    // Proposals for an epoch the member isn't in fail the join while keyed...
    let proposals = GroupEvent::Proposals {
        epoch: call.node.epoch().unwrap() + 3,
        proposals: Vec::new(),
        committer: A.into(),
    };
    call.inject(1, proposals.clone());
    assert_eq!(call.clients[1].key_packages_sent(), packages + 1);
    // ...and are ignored while waiting for keys, when an old leaf may still see them.
    call.inject(1, proposals);
    assert_eq!(call.clients[1].key_packages_sent(), packages + 1);
    call.settle();
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn a_commit_or_welcome_for_an_epoch_already_passed_fails_the_join_and_rejoins() {
    // The node never sends an event twice, so one this member can't process, whatever its
    // epoch, means it and the group have parted.
    let mut call = call_of(&[A, B, C]);
    let epoch = call.node.epoch().unwrap();
    assert!(epoch >= 2);
    let commit = last_event(&call, 1, |e| matches!(e, GroupEvent::Commit { .. }));
    let welcome = last_event(&call, 2, |e| matches!(e, GroupEvent::Welcome { .. }));
    let junk = STANDARD.encode(b"junk");
    for (at, event) in [
        (1, commit),
        (2, welcome),
        (
            1,
            GroupEvent::Commit {
                epoch: 0,
                commit: junk.clone(),
            },
        ),
        (
            2,
            GroupEvent::Welcome {
                epoch: epoch - 1,
                welcome: junk.clone(),
                ratchet_tree: junk.clone(),
            },
        ),
    ] {
        let packages = call.clients[at].key_packages_sent();
        call.inject(at, event);
        assert_eq!(call.clients[at].key_packages_sent(), packages + 1);
        call.settle();
        call.assert_agree(&[0, 1, 2]);
        call.assert_everyone_hears_everyone(&[0, 1, 2]);
    }
    assert!(call.clients.iter().all(|client| client.fatal.is_none()));
}

#[test]
fn a_welcome_we_cannot_process_into_a_later_epoch_fails_the_join_and_rejoins() {
    let mut call = call_of(&[A, B, C]);
    let epoch = call.node.epoch().unwrap();
    let packages = call.clients[1].key_packages_sent();
    let junk = STANDARD.encode(b"junk");
    call.inject(
        1,
        GroupEvent::Welcome {
            epoch: epoch + 1,
            welcome: junk.clone(),
            ratchet_tree: junk,
        },
    );
    assert_eq!(call.clients[1].key_packages_sent(), packages + 1);
    call.settle();
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn a_commit_for_a_later_epoch_fails_the_join_and_rejoins() {
    let mut call = call_of(&[A, B, C]);
    let epoch = call.node.epoch().unwrap();
    let packages = call.clients[1].key_packages_sent();
    call.inject(
        1,
        GroupEvent::Commit {
            epoch: epoch + 1,
            commit: STANDARD.encode(b"junk"),
        },
    );
    assert_eq!(call.clients[1].key_packages_sent(), packages + 1);
    call.settle();
    call.assert_agree(&[0, 1, 2]);
}

#[test]
fn a_commit_while_waiting_for_keys_is_ignored() {
    let mut call = call_of(&[A, B]);
    call.inject(1, GroupEvent::Rejoin);
    let packages = call.clients[1].key_packages_sent();
    call.inject(
        1,
        GroupEvent::Commit {
            epoch: 0,
            commit: STANDARD.encode(b"junk"),
        },
    );
    assert_eq!(call.clients[1].key_packages_sent(), packages);
    call.settle();
    call.assert_agree(&[0, 1]);
}

#[test]
fn rejoin_from_the_node_is_not_a_failure() {
    let mut call = call_of(&[A, B]);
    for _ in 0..MAX_FAILED_JOINS + 1 {
        call.inject(1, GroupEvent::Rejoin);
        call.settle();
        // Past the node's key package refill, so none is refused.
        call.run_for(Duration::from_secs(6));
    }
    assert!(call.clients[1].fatal.is_none());
    call.assert_agree(&[0, 1]);
}

#[test]
fn three_lost_key_packages_in_a_row_give_up_on_the_call() {
    let mut call = call_of(&[A]);
    let b = call.add(B);
    // The first key package is already through; the next three never arrive.
    call.settle();
    call.clients[b].lose_key_packages = 3;
    call.inject(b, GroupEvent::Rejoin);
    call.run_for(Duration::from_secs(14));
    assert!(call.clients[b].fatal.is_none());
    call.run_for(Duration::from_secs(1));
    assert_eq!(call.clients[b].key_packages_sent(), 3);
    call.run_for(Duration::from_secs(30));
    assert_eq!(call.clients[b].key_packages_sent(), 4);
    assert_eq!(call.fatal_reason(b), Some(FatalReason::E2eeFailed));
    assert_eq!(
        call.clients[b].fatal.as_ref().unwrap().detail,
        "join timed out"
    );
    assert_eq!(call.status(b).kind, StatusKind::Failed);

    // Nothing more is sent, and events are ignored.
    call.run_for(Duration::from_secs(60));
    call.inject(b, GroupEvent::Rejoin);
    assert_eq!(call.clients[b].key_packages_sent(), 4);

    // A fresh session starts over.
    call.new_session(b);
    call.settle();
    assert!(call.status(b).fatal.is_none());
    call.assert_agree(&[0, b]);
}

#[test]
fn a_member_without_a_group_sends_its_key_package_again_on_resume() {
    let mut call = call_of(&[A, B]);
    let c = call.add_losing_key_packages(C, 1);
    assert_eq!(call.clients[c].key_packages_sent(), 1);
    call.settle();
    assert_eq!(call.status(c).kind, StatusKind::Joining);

    call.pause(c);
    call.resume(c);
    assert_eq!(call.clients[c].key_packages_sent(), 2);
    call.settle();
    call.assert_agree(&[0, 1, c]);

    // A keyed member's resume sends nothing.
    call.pause(c);
    call.resume(c);
    call.settle();
    assert_eq!(call.clients[c].key_packages_sent(), 2);
    call.assert_agree(&[0, 1, c]);
}

#[test]
fn a_keyed_member_whose_rejoin_was_lost_with_the_socket_rejoins_on_resume() {
    let mut call = call_of(&[A, B]);
    // The node asks for a rejoin and the key package never arrives: the socket went down.
    call.clients[1].lose_key_packages = 1;
    call.inject(1, GroupEvent::Rejoin);
    let packages = call.clients[1].key_packages_sent();
    call.pause(1);
    call.run_for(Duration::from_secs(1));
    call.resume(1);
    // At once, not a join timeout later.
    assert_eq!(call.clients[1].key_packages_sent(), packages + 1);
    let resumed = call.now;
    call.settle();
    call.assert_agree(&[0, 1]);
    assert!(call.now - resumed < JOIN_TIMEOUT);
    call.assert_everyone_hears_everyone(&[0, 1]);
}

#[test]
fn no_join_fails_while_the_socket_is_down_however_long() {
    let mut call = call_of(&[A, B]);
    call.clients[1].lose_key_packages = 1;
    call.inject(1, GroupEvent::Rejoin);
    let packages = call.clients[1].key_packages_sent();
    call.pause(1);
    // No timer about joining runs, and nothing is sent.
    assert_eq!(call.clients[1].peer.deadline(), None);
    call.run_for(Duration::from_secs(600));
    assert_eq!(call.clients[1].key_packages_sent(), packages);
    assert!(call.clients[1].fatal.is_none());
    assert_eq!(call.status(1).kind, StatusKind::Joining);

    // Back, with every attempt but the last lost: had the outage counted a failed join, the
    // third would give up.
    call.clients[1].lose_key_packages = MAX_FAILED_JOINS as usize - 1;
    call.resume(1);
    assert_eq!(call.clients[1].key_packages_sent(), packages + 1);
    call.run_for(JOIN_TIMEOUT * (MAX_FAILED_JOINS - 1));
    assert_eq!(
        call.clients[1].key_packages_sent(),
        packages + MAX_FAILED_JOINS as usize
    );
    call.settle();
    assert!(call.clients[1].fatal.is_none());
    call.assert_agree(&[0, 1]);
}

#[test]
fn a_member_not_waiting_for_keys_sends_nothing_on_resume() {
    let mut call = call_of(&[A, B]);
    let packages = call.clients[1].key_packages_sent();
    for outage in [
        Duration::ZERO,
        Duration::from_secs(20),
        Duration::from_secs(300),
    ] {
        call.pause(1);
        call.run_for(outage);
        call.resume(1);
        call.settle();
        assert_eq!(call.clients[1].key_packages_sent(), packages);
        call.assert_agree(&[0, 1]);
    }
    assert!(call.clients[1].fatal.is_none());
}

#[test]
fn quick_detaches_and_resumes_stay_within_the_key_package_budget() {
    let mut call = call_of(&[A, B]);
    // Every key package from here on is lost until the socket settles.
    call.clients[1].lose_key_packages = usize::MAX;
    call.inject(1, GroupEvent::Rejoin);
    for _ in 0..10 {
        call.pause(1);
        call.run_for(Duration::from_millis(200));
        call.resume(1);
        call.run_for(Duration::from_millis(200));
    }
    // One key package per resume, nothing from timers in between, and no failed join: each
    // resume starts the join over.
    assert_eq!(call.clients[1].key_packages_sent(), 2 + 10);
    assert!(call.clients[1].fatal.is_none());

    // Now they get through: the burst first, then the node's refusals as RateLimited, which wait
    // for the refill and never count as failed joins.
    call.clients[1].lose_key_packages = 0;
    let before = call.clients[1].key_packages_sent();
    for _ in 0..6 {
        call.pause(1);
        call.resume(1);
    }
    assert_eq!(call.clients[1].key_packages_sent(), before + 6);
    assert!(call.clients[1].refused.contains(&ErrorCode::RateLimited));
    assert!(call.clients[1].fatal.is_none());
    call.run_for(pylon_voice_e2ee::RATE_LIMIT_RETRY);
    call.settle();
    assert!(call.clients[1].fatal.is_none());
    call.assert_agree(&[0, 1]);
    call.assert_everyone_hears_everyone(&[0, 1]);
}

#[test]
fn a_session_that_ended_while_waiting_for_keys_starts_over_with_the_next() {
    let mut call = call_of(&[A, B]);
    let c = call.add_losing_key_packages(C, 1);
    call.new_session(c);
    assert_eq!(call.clients[c].key_packages_sent(), 2);
    call.settle();
    call.assert_agree(&[0, 1, c]);
}

#[test]
fn events_held_over_a_pause_are_replayed_on_resume() {
    let mut call = call_of(&[A, B]);
    call.pause(1);
    call.add(C);
    // B is detached: the node doesn't wait for its Ready, and holds its events.
    call.settle();
    assert_eq!(call.status(1).epoch, Some(1));
    call.resume(1);
    call.settle();
    call.assert_agree(&[0, 1, 2]);
    call.assert_everyone_hears_everyone(&[0, 1, 2]);
}

#[test]
fn rate_limited_key_packages_go_out_again_after_the_refill() {
    let mut call = call_of(&[A, B]);
    let packages = call.clients[1].key_packages_sent();
    // The first key package of the session spent one of the three; two more spend the rest.
    call.inject(1, GroupEvent::Rejoin);
    call.inject(1, GroupEvent::Rejoin);
    call.inject(1, GroupEvent::Rejoin);
    assert_eq!(call.clients[1].key_packages_sent(), packages + 3);
    // The last one was refused, which waits instead of failing the join.
    let retry_at = call.clients[1].peer.deadline().unwrap();
    assert_eq!(retry_at, call.now + pylon_voice_e2ee::RATE_LIMIT_RETRY);
    call.settle();
    // The accepted ones rejoined it before the retry, which went with the join.
    assert!(call.clients[1].fatal.is_none());
    call.run_for(Duration::from_secs(20));
    assert_eq!(call.clients[1].key_packages_sent(), packages + 3);
    call.assert_agree(&[0, 1]);
}

/// A member alone, without a node: the channel's params and the clock are all it needs.
struct Lone {
    member: E2eeMember,
    params: GroupParams,
    start: Instant,
}

impl Lone {
    fn new() -> Self {
        Self {
            member: E2eeMember::new(A),
            params: GroupState::new(1, 1, E2eeConfig::default()).params(),
            start: Instant::now(),
        }
    }

    fn at(&self, secs: f64) -> Now {
        Now::new(
            self.start + Duration::from_secs_f64(secs),
            1_797_000_000 + secs as u64,
        )
    }
}

#[test]
fn a_rate_limited_key_package_is_sent_again_after_five_seconds() {
    let mut lone = Lone::new();
    let params = lone.params.clone();
    let out = lone.member.join(Some(&params), false, lone.at(0.0));
    let request = requests(&out)[0].clone();
    assert!(is_key_package(&request));
    assert_eq!(lone.member.deadline(), Some(lone.at(15.0).at));

    let out = lone.member.request_failed(
        &request,
        ErrorCode::RateLimited,
        "too many key packages",
        lone.at(1.0),
    );
    assert!(out.is_empty());
    // The retry replaces the join timeout.
    assert_eq!(lone.member.deadline(), Some(lone.at(6.0).at));
    assert!(requests(&lone.member.poll(lone.at(5.9))).is_empty());
    let out = lone.member.poll(lone.at(6.0));
    assert!(is_key_package(requests(&out)[0]));
    assert_eq!(lone.member.deadline(), Some(lone.at(21.0).at));
    assert_eq!(lone.member.status().kind, StatusKind::Joining);
}

#[test]
fn refused_key_packages_fail_the_join_until_the_call_gives_up() {
    let mut lone = Lone::new();
    let params = lone.params.clone();
    let out = lone.member.join(Some(&params), false, lone.at(0.0));
    let request = requests(&out)[0].clone();
    for attempt in 1..MAX_FAILED_JOINS {
        let out = lone.member.request_failed(
            &request,
            ErrorCode::InvalidArgument,
            "key package: invalid",
            lone.at(attempt as f64),
        );
        assert!(is_key_package(requests(&out)[0]));
    }
    let out = lone.member.request_failed(
        &request,
        ErrorCode::InvalidArgument,
        "key package: invalid",
        lone.at(9.0),
    );
    let fatal = out
        .iter()
        .find_map(|o| match o {
            Output::Fatal(fatal) => Some(fatal.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(fatal.reason, FatalReason::E2eeFailed);
    assert_eq!(fatal.detail, "refused: key package: invalid");
    assert_eq!(lone.member.deadline(), None);

    // Refusals of other requests don't count.
    let mut lone = Lone::new();
    lone.member.join(Some(&params), false, lone.at(0.0));
    let ready = GroupRequest::Ready { epoch: 1 };
    for _ in 0..5 {
        assert!(
            lone.member
                .request_failed(&ready, ErrorCode::InvalidState, "no", lone.at(1.0))
                .is_empty()
        );
    }
    assert!(lone.member.status().fatal.is_none());
}

#[test]
fn group_params_this_build_cannot_speak_need_an_update() {
    let good = Lone::new().params;
    let cases = [
        GroupParams {
            format: 9,
            ..good.clone()
        },
        GroupParams {
            ciphersuite: 2,
            ..good.clone()
        },
        GroupParams {
            external_sender: "not base64!".into(),
            ..good.clone()
        },
        GroupParams {
            external_sender: STANDARD.encode(b"not an external sender"),
            ..good.clone()
        },
    ];
    for params in cases {
        let mut lone = Lone::new();
        let out = lone.member.join(Some(&params), false, lone.at(0.0));
        assert!(requests(&out).is_empty(), "{params:?}");
        assert!(
            out.iter()
                .any(|o| matches!(o, Output::Fatal(f) if f.reason == FatalReason::UpdateRequired)),
            "{params:?}"
        );
        assert_eq!(lone.member.status().kind, StatusKind::Failed);
        // Nothing more happens until a new join.
        assert!(
            lone.member
                .handle_event(&GroupEvent::Rejoin, lone.at(1.0))
                .is_empty()
        );
        let out = lone.member.join(Some(&good), false, lone.at(2.0));
        assert!(is_key_package(requests(&out)[0]));
    }

    let mut lone = Lone::new();
    let out = lone.member.join(None, false, lone.at(0.0));
    assert!(matches!(
        out.as_slice(),
        [Output::Fatal(f)] if f.reason == FatalReason::UpdateRequired
    ));
}

#[test]
fn events_outside_voice_are_ignored() {
    let mut lone = Lone::new();
    let event = GroupEvent::CreateGroup {
        group_id: STANDARD.encode(b"g"),
    };
    assert!(lone.member.handle_event(&event, lone.at(0.0)).is_empty());
    assert!(lone.member.resume(lone.at(0.0)).is_empty());
    assert_eq!(lone.member.status().kind, StatusKind::Idle);
}

#[test]
fn engines_get_their_own_kids_and_follow_the_key() {
    let mut call = call_of(&[A, B]);
    let mut lone = Lone::new();
    assert_eq!(
        lone.member.register_engine().unwrap_err(),
        EngineKeyError::NotSending
    );

    // Engines on client 0 of a running call.
    let key = call.clients[0].sending.clone().unwrap();
    let engines: Vec<_> = (0..2).map(|_| call.register_engine(0).unwrap()).collect();
    assert_eq!(engines[0].kid, 1);
    assert_eq!(engines[1].kid, 2);
    assert_eq!(engines[0].key, key);
    assert!(engines[0].counter < 1 << 31);
    // A frame sealed by an engine opens for the other member.
    let sealed = seal_with(&engines[1].key, engines[1].kid, b"engine frame");
    assert_eq!(
        open_with(call.clients[1].keys.values(), A, &sealed),
        Ok(b"engine frame".to_vec())
    );

    // A released kid is never handed out again under the same key.
    call.release_engine(0, engines[0].engine);
    assert_eq!(call.register_engine(0).unwrap().kid, 3);

    // A new key: the registered engines keep theirs, and new ones skip them.
    call.add(C);
    call.settle();
    assert_ne!(call.clients[0].sending.as_ref().unwrap().epoch, key.epoch);
    let next = call.register_engine(0).unwrap();
    assert_eq!(next.kid, 1);
    assert_eq!(call.engine_kid(0, engines[1].engine), Some(2));
    assert_eq!(call.register_engine(0).unwrap().kid, 4);
}

#[test]
fn keys_never_show_in_debug_output() {
    let mut call = call_of(&[A, B]);
    let engine = call.register_engine(0).unwrap();
    let key_bytes = format!("{:?}", engine.key.key);
    let hex: String = engine.key.key.iter().map(|b| format!("{b:02x}")).collect();
    let printed = [
        format!("{engine:?}"),
        format!("{:?}", call.clients[0].sending),
        format!("{:?}", call.clients[1].outputs),
        format!("{:?}", call.clients[1].keys),
    ];
    for text in printed {
        assert!(!text.contains(&key_bytes), "{text}");
        assert!(!text.contains(&hex), "{text}");
    }
}

#[test]
fn a_member_keyed_with_a_second_key_package_outstanding_follows_a_refounding() {
    const M: u64 = 105;
    let mut call = call_of(&[A, B]);
    assert_eq!(call.node.epoch(), Some(1));
    // A loses the commit adding M, so that change stalls at the node.
    call.clients[0].lose_commits = 1;
    let m = call.add(M);
    call.pause(m);
    call.run_for(Duration::from_millis(60));
    // C asks to join while that change is stalled; its key package waits for the next round.
    let c = call.add(C);
    // M's socket comes back while its first key package is still in the stalled round: it sends
    // a second one, which stays outstanding at the node.
    call.resume(m);
    assert_eq!(call.clients[m].key_packages_sent(), 2);
    // M is keyed by the first key package's Welcome.
    for _ in 0..400 {
        call.run_for(Duration::from_millis(10));
        if call.status(m).kind != StatusKind::Joining {
            break;
        }
    }
    assert_ne!(call.status(m).kind, StatusKind::Joining);
    // Then nobody commits the next round, and the node founds the group again. The Welcome into
    // the new group comes into an epoch at or below M's own, and the new group's Commits for
    // epochs below it: M must take them, or it stays behind in the old group.
    call.clients[0].lose_commits = 1;
    call.clients[1].lose_commits = 1;
    let group = call.node.group_id();
    call.settle();
    call.run_for(Duration::from_secs(20));
    call.settle();
    assert_ne!(call.node.group_id(), group);
    call.assert_agree(&[0, 1, m, c]);
    call.assert_everyone_hears_everyone(&[0, 1, m, c]);
}
