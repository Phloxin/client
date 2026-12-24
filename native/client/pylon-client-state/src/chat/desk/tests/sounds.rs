use pylon_call_api::{Cue, NotificationRow, NotificationSettings, Presence, SoundState};
use pylon_chat_api::{Message, MessageKind};

use super::super::*;
use super::support::{NOW, id, message};

fn chime(held: &Message, change: impl FnOnce(&mut MessageSound<'_>)) -> Option<Cue> {
    let me = id(1);
    let mut at = MessageSound {
        me: &me,
        live: true,
        poll_comment: false,
        dnd: false,
        now_ms: NOW,
    };
    change(&mut at);
    cue_for_message(&Arrival::from(held), &at)
}

fn of_kind(kind: MessageKind) -> Message {
    let mut held = message(900, 70, 2);
    held.kind = kind;
    held
}

#[test]
fn a_message_of_others_chimes_in_a_live_chat_only() {
    for kind in [
        MessageKind::Default,
        MessageKind::Activity,
        MessageKind::Interactable,
        MessageKind::Unknown,
    ] {
        assert_eq!(chime(&of_kind(kind), |_| {}), Some(Cue::MessageReceived));
        assert_eq!(chime(&of_kind(kind), |at| at.live = false), None);
        assert_eq!(chime(&of_kind(kind), |at| at.dnd = true), None);
    }
    assert_eq!(chime(&message(900, 70, 1), |_| {}), None);
    assert_eq!(
        chime(&of_kind(MessageKind::Default), |at| at.poll_comment = true),
        None
    );
    assert_eq!(chime(&of_kind(MessageKind::CallStarted), |_| {}), None);
    assert_eq!(chime(&of_kind(MessageKind::CallEnded), |_| {}), None);
}

#[test]
fn a_poke_sounds_wherever_it_lands_within_5_s_of_its_time() {
    let poke = of_kind(MessageKind::Poke);
    let at = |ms: u64| chime(&poke, |at| (at.live, at.now_ms) = (false, ms));
    assert_eq!(at(NOW + POKE_FRESH_MS), Some(Cue::Poked));
    assert_eq!(at(NOW - POKE_FRESH_MS), Some(Cue::Poked));
    assert_eq!(at(NOW + POKE_FRESH_MS + 1), None);
    assert_eq!(at(NOW - POKE_FRESH_MS - 1), None);
    assert_eq!(chime(&poke, |at| at.dnd = true), None);
}

#[test]
fn a_row_that_is_off_never_plays_and_only_a_pinned_one_plays_while_deafened() {
    let mut settings = NotificationSettings::default();
    let cue = Cue::MessageReceived;
    let row = NotificationRow::Sound(cue);
    assert!(cue_allowed(cue, &settings, false));
    assert!(!cue_allowed(cue, &settings, true));
    assert!(cue_allowed(Cue::Poked, &settings, true));
    settings.sounds.insert(row, SoundState::Pinned);
    assert!(cue_allowed(cue, &settings, true));
    settings.sounds.insert(row, SoundState::Off);
    assert!(!cue_allowed(cue, &settings, false));
}

#[test]
fn a_banner_shows_unless_its_row_has_it_switched_off() {
    let mut settings = NotificationSettings::default();
    assert!(banner_shown(Cue::Error, &settings));
    assert!(banner_shown(Cue::MessageReceived, &settings));
    settings
        .banners
        .insert(NotificationRow::Sound(Cue::Error), false);
    assert!(!banner_shown(Cue::Error, &settings));
}

#[test]
fn dnd_silences_what_somebody_else_wants_us_by() {
    for cue in [
        Cue::MessageReceived,
        Cue::Poked,
        Cue::IncomingCall,
        Cue::MissedCall,
    ] {
        assert!(silenced_by_dnd(cue), "{cue:?}");
    }
    for cue in [Cue::MessageSent, Cue::Error, Cue::MicMuted] {
        assert!(!silenced_by_dnd(cue), "{cue:?}");
    }
    assert_eq!(cue_for_sent(), Cue::MessageSent);
}

#[test]
fn our_own_status_sounds_as_it_crosses_into_and_out_of_away() {
    use Presence::{Away, DoNotDisturb, Offline, Online};
    assert_eq!(cue_for_own_status(Online, Away), Some(Cue::AwayOn));
    assert_eq!(cue_for_own_status(Offline, Away), Some(Cue::AwayOn));
    assert_eq!(cue_for_own_status(Away, DoNotDisturb), Some(Cue::AwayOff));
    assert_eq!(cue_for_own_status(Away, Away), None);
    assert_eq!(cue_for_own_status(Online, Offline), None);
}

#[test]
fn a_channel_edit_sounds_for_the_channel_whose_call_we_are_in() {
    let chat = id(7);
    assert_eq!(
        cue_for_channel_edit(&chat, Some(&chat)),
        Some(Cue::YourChannelEdited)
    );
    assert_eq!(cue_for_channel_edit(&chat, Some(&id(8))), None);
    assert_eq!(cue_for_channel_edit(&chat, None), None);
}

#[test]
fn a_kick_or_ban_sounds_for_us_and_for_somebody_in_our_voice_channel() {
    let (me, other) = (id(1), id(2));
    assert_eq!(
        cue_for_removal(&other, &me, false, true),
        Some(Cue::SomeoneKickedServer)
    );
    assert_eq!(
        cue_for_removal(&other, &me, true, true),
        Some(Cue::SomeoneBanned)
    );
    assert_eq!(cue_for_removal(&other, &me, true, false), None);
    assert_eq!(cue_for_removal(&me, &me, false, true), None);
    assert_eq!(cue_for_own_removal(false), Cue::YouKickedServer);
    assert_eq!(cue_for_own_removal(true), Cue::YouWereBanned);
}

#[test]
fn an_error_for_want_of_permission_has_its_own_sound() {
    assert_eq!(error_cue(Some(403), "no"), Cue::InsufficientPermissions);
    for message in [
        "Missing Permissions",
        "Forbidden",
        "You are NOT ALLOWED to",
        "insufficient rank",
    ] {
        assert_eq!(
            error_cue(None, message),
            Cue::InsufficientPermissions,
            "{message}"
        );
    }
    assert_eq!(error_cue(Some(404), "not found"), Cue::Error);
}

#[test]
fn who_left_a_voice_channel_is_remembered_for_5_s() {
    let mut leavers = RecentLeavers::default();
    let (who, chat) = (id(2), id(7));
    leavers.left(who.clone(), chat.clone(), NOW);
    assert_eq!(LEAVER_MEMORY_MS, 5_000);
    assert!(leavers.was_in(&who, &chat, NOW + LEAVER_MEMORY_MS));
    assert!(!leavers.was_in(&who, &chat, NOW + LEAVER_MEMORY_MS + 1));
    assert!(!leavers.was_in(&who, &id(8), NOW));
    assert!(!leavers.was_in(&id(3), &chat, NOW));
}
