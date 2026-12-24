//! Which sound plays, by the settings' rows and Do Not Disturb, for the call's sounds and the
//! chat's.

use pylon_call_api::ClientEvent;
use pylon_call_api::{Cue, IncomingRing, Notice, NotificationRow, Presence, Rings, SoundState};
use pylon_chat_api::{ChatEvent, MessageKind, RequestError};
use pylon_client_state::{Action, ChatAction};

use crate::support::*;

fn set(desk: &mut Desk, cue: Cue, state: SoundState) {
    desk.settings(|s| {
        s.notifications
            .sounds
            .insert(NotificationRow::Sound(cue), state);
    });
}

fn status(desk: &mut Desk, status: Presence) -> Vec<Cue> {
    let out = desk.change_directory(|d| d.clients.get_mut(&id(ME)).unwrap().presence = status);
    cues(&out)
}

fn ring(desk: &mut Desk) -> Vec<Cue> {
    desk.event(ClientEvent::Rings(Rings::default()));
    let deadline_unix_ms = desk.unix_ms + 20_000;
    let out = desk.event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: id(MIA_DM),
            caller: id(MIA),
            deadline_unix_ms,
        }],
        outgoing: None,
    }));
    cues(&out)
}

#[test]
fn a_sounds_row_decides_it_off_on_or_while_deafened_too() {
    let mut desk = Desk::connected();
    let mute = |desk: &mut Desk| cues(&desk.act(Action::ToggleMute));
    assert_eq!(mute(&mut desk), [Cue::MicMuted]);
    set(&mut desk, Cue::MicUnmuted, SoundState::Off);
    assert!(mute(&mut desk).is_empty());

    desk.act(Action::SetDeafened(true));
    assert_eq!(mute(&mut desk), [Cue::MicMuted], "pinned unless changed");
    mute(&mut desk);
    set(&mut desk, Cue::MicMuted, SoundState::On);
    assert!(mute(&mut desk).is_empty());

    assert!(ring(&mut desk).is_empty());
    set(&mut desk, Cue::IncomingCall, SoundState::Pinned);
    assert_eq!(ring(&mut desk), [Cue::IncomingCall]);
}

#[test]
fn a_row_switched_on_plays_after_a_file_whose_switch_had_silenced_every_sound() {
    let mut desk = Desk::connected();
    desk.settings(|s| {
        *s = serde_json::from_str(r#"{ "sounds": { "on": false } }"#).unwrap();
    });
    assert!(ring(&mut desk).is_empty());
    set(&mut desk, Cue::IncomingCall, SoundState::On);
    assert_eq!(ring(&mut desk), [Cue::IncomingCall]);
    assert!(cues(&desk.act(Action::ToggleMute)).is_empty());
}

#[test]
fn do_not_disturb_silences_rings_missed_calls_and_messages_and_not_our_own_doings() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![]);
    let missed = |desk: &mut Desk| {
        cues(&desk.event(ClientEvent::Notice(Notice::MissedCall {
            channel: id(MIA_DM),
            caller: id(MIA),
        })))
    };
    assert_eq!(ring(&mut desk), [Cue::IncomingCall]);
    assert_eq!(missed(&mut desk), [Cue::MissedCall]);
    assert_eq!(
        cues(&desk.arrives(message(GENERAL, 10, MIA))),
        [Cue::MessageReceived]
    );
    status(&mut desk, Presence::DoNotDisturb);
    assert!(ring(&mut desk).is_empty());
    assert!(missed(&mut desk).is_empty());
    assert!(cues(&desk.arrives(message(GENERAL, 11, MIA))).is_empty());
    assert_eq!(cues(&desk.act(Action::ToggleMute)), [Cue::MicMuted]);
}

#[test]
fn a_message_chimes_in_a_chat_on_screen_or_the_call_channels_while_none_is() {
    let mut desk = Desk::connected();
    desk.join(GAMES);
    let hears = |desk: &mut Desk, channel: u64, n: u64| {
        !cues(&desk.arrives(message(channel, n, MIA))).is_empty()
    };
    desk.tab(pylon_client_state::TabAction::OpenProfile(id(MIA)));
    assert!(hears(&mut desk, GAMES, 10));
    assert!(!hears(&mut desk, GENERAL, 11));
    desk.open(GENERAL);
    assert!(hears(&mut desk, GENERAL, 12));
    assert!(!hears(&mut desk, GAMES, 13));
    assert!(cues(&desk.arrives(message(GENERAL, 14, ME))).is_empty());
}

#[test]
fn a_poke_sounds_wherever_it_lands_and_deafened_too_but_not_when_it_is_old() {
    let mut desk = Desk::connected();
    desk.act(Action::SetDeafened(true));
    let poke = |n| of_kind(MessageKind::Poke, MIA_DM, n, MIA);
    assert_eq!(cues(&desk.arrives(poke(10))), [Cue::Poked]);
    desk.wait(5_001);
    assert!(cues(&desk.arrives(poke(11))).is_empty());
}

#[test]
fn a_message_the_server_took_has_its_sound_and_a_refused_one_the_errors() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![]);
    let send = |desk: &mut Desk| {
        desk.say(ChatAction::Send {
            channel: id(GENERAL),
            text: "hi".into(),
        });
        *desk.model.chat.sends.keys().next_back().unwrap()
    };
    let req_id = send(&mut desk);
    let out = desk.chat(ChatEvent::SendDone {
        req_id,
        channel: id(GENERAL),
        message_id: id(10),
    });
    assert_eq!(cues(&out), [Cue::MessageSent]);
    assert!(desk.model.chat.sends.is_empty());

    let mut fail = |error: RequestError| {
        let req_id = send(&mut desk);
        let out = desk.chat(ChatEvent::SendFailed {
            req_id,
            channel: id(GENERAL),
            error,
        });
        (cues(&out), notices(&desk).pop().unwrap())
    };
    assert_eq!(
        fail(refused(403, "")),
        (
            vec![Cue::InsufficientPermissions],
            "Failed to send message: refused with 403".to_owned()
        )
    );
    assert_eq!(
        fail(RequestError::NoAnswer("timed out".into())),
        (
            vec![Cue::Error],
            "Failed to send message: timed out".to_owned()
        )
    );
}

#[test]
fn an_errors_banner_goes_with_its_row_and_its_sound_with_another_switch() {
    let mut desk = Desk::connected();
    desk.settings(|s| {
        let row = NotificationRow::Sound(Cue::Error);
        s.notifications.banners.insert(row, false);
    });
    let error = |desk: &mut Desk| {
        desk.chat(ChatEvent::ServerError {
            code: "bad".into(),
            message: "No such thing".into(),
        })
    };
    assert_eq!(cues(&error(&mut desk)), [Cue::Error]);
    assert!(notices(&desk).is_empty());
    desk.settings(|s| s.notifications.banners.clear());
    error(&mut desk);
    error(&mut desk);
    assert_eq!(
        notices(&desk),
        ["No such thing"],
        "one that is up starts over"
    );
}

#[test]
fn our_status_going_away_and_coming_back_has_its_sounds() {
    let mut desk = Desk::connected();
    assert_eq!(status(&mut desk, Presence::Away), [Cue::AwayOn]);
    assert!(status(&mut desk, Presence::Away).is_empty());
    assert_eq!(status(&mut desk, Presence::Online), [Cue::AwayOff]);
    assert!(status(&mut desk, Presence::DoNotDisturb).is_empty());
}

#[test]
fn an_edit_of_the_channel_we_are_in_sounds_and_of_another_does_not() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    let edited = |desk: &mut Desk, channel: u64| {
        cues(&desk.chat(ChatEvent::ChannelUpdated {
            channel: id(channel),
            created: false,
            last_message_id: None,
        }))
    };
    assert_eq!(edited(&mut desk, GENERAL), [Cue::YourChannelEdited]);
    assert!(edited(&mut desk, GAMES).is_empty());
}

/// The directory and the chat's events come in no order.
#[test]
fn a_kick_or_ban_in_our_voice_channel_sounds_whichever_of_the_two_says_it_first() {
    let removed = |desk: &mut Desk, banned: bool| {
        let (client, name, reason, at_unix_ms) = (id(MIA), "Mia".to_owned(), None, desk.unix_ms);
        cues(&desk.chat(if banned {
            ChatEvent::MemberBanned {
                client,
                name,
                reason,
                at_unix_ms,
            }
        } else {
            ChatEvent::MemberKicked {
                client,
                name,
                reason,
                at_unix_ms,
            }
        }))
    };
    let leave = |desk: &mut Desk| {
        desk.change_directory(|d| {
            d.voice.remove(&id(MIA));
        });
    };
    for (banned, cue) in [
        (false, Cue::SomeoneKickedServer),
        (true, Cue::SomeoneBanned),
    ] {
        let together = |channel: u64| {
            let mut desk = Desk::connected();
            desk.join(GENERAL);
            desk.change_directory(|d| {
                d.voice.insert(id(MIA), voice_info(id(channel)));
            });
            desk
        };
        let mut desk = together(GENERAL);
        assert_eq!(removed(&mut desk, banned), [cue], "still listed with us");

        let mut desk = together(GENERAL);
        leave(&mut desk);
        desk.wait(4_900);
        assert_eq!(removed(&mut desk, banned), [cue], "left a moment ago");

        let mut desk = together(GENERAL);
        leave(&mut desk);
        desk.wait(5_100);
        assert!(removed(&mut desk, banned).is_empty(), "left long ago");

        let mut desk = together(GAMES);
        assert!(removed(&mut desk, banned).is_empty(), "elsewhere");
        let last = desk.model.chat.traffic.entries().next_back().unwrap();
        let what = if banned { "was banned" } else { "was kicked" };
        assert_eq!((last.name.as_str(), last.action.text()), ("Mia", what));
    }
}
