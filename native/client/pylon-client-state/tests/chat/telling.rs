//! What an arrival tells: the bell, the inbox, the desktop's notifications.

use pylon_call_api::{ClientEvent, IncomingRing, Notice, Presence, Rings, VideoSource, WatchState};
use pylon_chat_api::{ChatEvent, MessageKind};
use pylon_client_state::{ARRIVAL_HOLD, Action, Changed, ChatAction, DesktopRequest, SettingsTab};

use crate::common::{dm_channel, remote_video};
use crate::support::*;

fn texts(desk: &Desk) -> (Vec<&str>, Vec<&str>) {
    let chat = &desk.model.chat;
    (
        chat.bell
            .entries()
            .iter()
            .map(|n| n.text.as_str())
            .collect(),
        chat.inbox
            .alerts()
            .iter()
            .map(|a| a.text.as_str())
            .collect(),
    )
}

fn unfocused() -> Desk {
    let mut desk = Desk::connected();
    desk.window(false, false, false);
    desk
}

fn status(desk: &mut Desk, status: Presence) {
    desk.change_directory(|d| d.clients.get_mut(&id(ME)).unwrap().presence = status);
}

#[test]
fn a_dm_raises_an_alert_a_notification_and_the_flash_until_it_is_on_screen() {
    let mut desk = unfocused();
    let out = desk.arrives(message(MIA_DM, 10, MIA));
    assert!(out.changed.contains(Changed::INBOX | Changed::DESKTOP));
    assert_eq!(
        texts(&desk),
        (vec![], vec!["Mia sent you a direct message"])
    );
    assert_eq!(popup_keys(&out), [format!("dm:{MIA_DM}")]);
    assert!(
        out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::Flash(true)))
    );

    let out = desk.open(MIA_DM);
    assert_eq!(closed_popups(&out), [format!("dm:{MIA_DM}")]);
    assert!(
        out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::Flash(false)))
    );
    assert_eq!(texts(&desk).1, Vec::<&str>::new());
}

#[test]
fn a_message_in_a_chat_on_screen_raises_no_alert_and_its_notification_goes_with_the_focus() {
    let mut desk = unfocused();
    desk.open_with(MIA_DM, vec![]);
    let out = desk.arrives(message(MIA_DM, 10, MIA));
    assert_eq!(texts(&desk).1, Vec::<&str>::new());
    assert_eq!(popup_keys(&out), [format!("dm:{MIA_DM}")]);
    let out = desk.window(true, false, false);
    assert_eq!(closed_popups(&out), [format!("dm:{MIA_DM}")]);
    assert!(
        popups(&desk.arrives(message(MIA_DM, 11, MIA))).is_empty(),
        "focused"
    );
}

#[test]
fn a_message_behind_the_settings_raises_its_alert_and_closing_them_takes_it_away() {
    let mut desk = Desk::connected();
    desk.open_with(MIA_DM, vec![]);
    desk.act(Action::OpenSettings(SettingsTab::Audio));
    desk.arrives(message(MIA_DM, 10, MIA));
    assert_eq!(texts(&desk).1.len(), 1);
    desk.act(Action::CloseSettings);
    assert!(texts(&desk).1.is_empty());
}

#[test]
fn a_mention_rings_the_bell_and_pops_up_and_other_messages_of_a_channel_do_not() {
    let mut desk = unfocused();
    assert!(popups(&desk.arrives(message(GENERAL, 10, MIA))).is_empty());
    let out = desk.arrives(mentioning_us(GENERAL, 11, MIA));
    assert_eq!(
        texts(&desk),
        (vec!["You were mentioned in General"], vec![])
    );
    assert_eq!(popup_keys(&out), [format!("mention:{GENERAL}")]);
    let own = desk.arrives(mentioning_us(GENERAL, 12, ME));
    assert!(popups(&own).is_empty() && !own.changed.contains(Changed::INBOX));
}

#[test]
fn the_same_message_twice_and_an_old_one_do_not_pop_up() {
    let mut desk = unfocused();
    assert_eq!(popups(&desk.arrives(message(MIA_DM, 10, MIA))).len(), 1);
    assert!(popups(&desk.arrives(message(MIA_DM, 10, MIA))).is_empty());
    desk.wait(61_000);
    assert!(popups(&desk.arrives(message(MIA_DM, 11, MIA))).is_empty());
}

/// Our clock runs behind the server's; the times on messages are the server's.
#[test]
fn how_fresh_a_message_is_goes_by_the_servers_clock() {
    let mut desk = unfocused();
    let ahead = 3_600_000;
    desk.ready_with(&[], false, Some(ahead));
    let mut fresh = message(MIA_DM, 10, MIA);
    fresh.timestamp_ms = START_MS + ahead as u64;
    assert_eq!(popups(&desk.arrives(fresh)).len(), 1);
    assert!(
        popups(&desk.arrives(message(MIA_DM, 11, MIA))).is_empty(),
        "an hour old"
    );
}

#[test]
fn an_arrival_for_a_channel_not_named_yet_waits_for_the_directory() {
    let mut desk = unfocused();
    let out = desk.arrives(message(300, 10, BEN));
    assert!(popups(&out).is_empty() && texts(&desk).1.is_empty());
    assert_eq!(
        out.wake_at.map(|at| at <= desk.now + ARRIVAL_HOLD),
        Some(true)
    );
    desk.wait(500);
    let out = desk.change_directory(|d| d.channels.push(dm_channel(300, &[ME, BEN])));
    assert_eq!(popups(&out).len(), 1);
    assert_eq!(texts(&desk).1, ["Ben sent you a direct message"]);
    assert_eq!(badges(&out), [1], "its unread message was kept");
}

#[test]
fn an_arrival_whose_channel_never_comes_is_told_without_a_name_after_two_seconds() {
    let mut desk = unfocused();
    desk.arrives(mentioning_us(300, 10, BEN));
    desk.wait(1999);
    assert!(texts(&desk).0.is_empty());
    desk.wait(1);
    assert_eq!(texts(&desk).0, ["You were mentioned in a channel"]);
    let late = desk.change_directory(|d| d.channels.push(dm_channel(300, &[ME, BEN])));
    assert!(popups(&late).is_empty());
    assert_eq!(texts(&desk).0.len(), 1, "told once");
}

#[test]
fn unread_dms_of_the_snapshot_are_listed_whichever_of_it_and_the_directory_comes_first() {
    for directory_first in [true, false] {
        let mut desk = Desk::signed_out();
        desk.account(pylon_call_api::EventLink::Connected);
        if directory_first {
            desk.directory((*sample_directory()).clone());
        }
        desk.epoch = 1;
        desk.chat(ChatEvent::SessionOpened { me: id(ME) });
        desk.ready(&[(MIA_DM, Some(9), Some(8)), (GROUP, Some(5), Some(5))]);
        if !directory_first {
            assert!(texts(&desk).1.is_empty());
            desk.directory((*sample_directory()).clone());
        }
        assert_eq!(texts(&desk).1, ["Mia sent you a direct message"]);
    }
}

/// The alerts of the inbox, and the count beside its icon.
fn inbox(desk: &Desk) -> (usize, u32) {
    let inbox = &desk.model.chat.inbox;
    (inbox.alerts().len(), inbox.unread())
}

/// The server's word that a chat was read up to a message, on whichever device.
fn read_up_to(desk: &mut Desk, channel: u64, message: u64) -> Changed {
    let out = desk.chat(ChatEvent::ReadStateUpdated {
        channel: id(channel),
        last_acknowledged_message_id: Some(id(message)),
    });
    out.changed
}

#[test]
fn a_dm_read_on_another_device_leaves_the_inbox_and_its_count() {
    let mut desk = unfocused();
    desk.arrives(message(MIA_DM, 10, MIA));
    desk.arrives(message(MIA_DM, 11, MIA));
    assert_eq!(inbox(&desk), (1, 2));
    // Read up to the first of them: the second still waits.
    read_up_to(&mut desk, MIA_DM, 10);
    assert_eq!(inbox(&desk), (1, 2));
    assert!(read_up_to(&mut desk, MIA_DM, 11).contains(Changed::INBOX));
    assert_eq!(inbox(&desk), (0, 0));
}

#[test]
fn a_dm_marked_as_read_leaves_the_inbox_and_its_count() {
    let mut desk = unfocused();
    desk.arrives(message(MIA_DM, 10, MIA));
    assert_eq!(inbox(&desk), (1, 1));
    let out = desk.say(ChatAction::MarkRead(id(MIA_DM)));
    assert!(out.changed.contains(Changed::INBOX));
    assert_eq!(inbox(&desk), (0, 0));
}

#[test]
fn a_dm_read_while_the_connection_was_lost_leaves_the_inbox_and_its_count() {
    let mut desk = unfocused();
    desk.arrives(message(MIA_DM, 10, MIA));
    desk.ready_with(&[(MIA_DM, Some(10), Some(10))], true, None);
    assert_eq!(inbox(&desk), (0, 0));
}

#[test]
fn reading_one_dm_leaves_the_count_of_the_others_whose_messages_wait() {
    let mut desk = unfocused();
    desk.arrives(message(MIA_DM, 10, MIA));
    desk.arrives(message(MIA_DM, 11, MIA));
    desk.arrives(message(GROUP, 12, ANA));
    assert_eq!(inbox(&desk), (2, 3));
    // On screen.
    desk.open(MIA_DM);
    assert_eq!(inbox(&desk), (1, 1));
}

/// The message of the alert is gone, which is not the same as having seen it.
#[test]
fn a_deleted_message_does_not_count_as_a_read_one() {
    let mut desk = unfocused();
    desk.ready(&[(MIA_DM, Some(9), Some(9))]);
    desk.arrives(message(MIA_DM, 10, MIA));
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(MIA_DM),
        message_id: id(10),
        last_message_id: Some(id(9)),
    });
    assert_eq!(inbox(&desk), (1, 1));
}

/// The unread DMs of a snapshot count as one piece of news, which waits as long as one of them.
#[test]
fn the_dms_found_unread_together_count_once_until_all_are_read() {
    let mut desk = Desk::connected();
    desk.ready(&[(MIA_DM, Some(9), Some(8)), (GROUP, Some(5), Some(4))]);
    assert_eq!(inbox(&desk), (2, 1));
    read_up_to(&mut desk, MIA_DM, 9);
    assert_eq!(inbox(&desk), (1, 1));
    read_up_to(&mut desk, GROUP, 5);
    assert_eq!(inbox(&desk), (0, 0));
}

#[test]
fn somebody_new_on_the_server_is_a_notice_with_a_toast_for_four_seconds() {
    let mut desk = Desk::connected();
    let at_unix_ms = desk.unix_ms;
    let out = desk.chat(ChatEvent::NewUserJoined {
        client: id(9),
        name: "Otter".into(),
        at_unix_ms,
    });
    assert_eq!(out.changed, Changed::INBOX);
    assert_eq!(texts(&desk).0, ["Otter joined the server."]);
    assert!(desk.model.bell_toast(desk.now).is_some());
    assert_eq!(desk.wait(3999).changed, Changed::EMPTY);
    assert_eq!(desk.wait(1).changed, Changed::INBOX);
    assert!(desk.model.bell_toast(desk.now).is_none());
}

#[test]
fn do_not_disturb_keeps_the_lists_and_holds_back_toast_notification_and_flash() {
    let mut desk = unfocused();
    status(&mut desk, Presence::DoNotDisturb);
    let out = desk.arrives(message(MIA_DM, 10, MIA));
    assert_eq!(texts(&desk).1.len(), 1);
    assert_eq!(badges(&out), [1], "the count goes on");
    assert!(popups(&out).is_empty());
    assert!(
        !out.desktop
            .iter()
            .any(|r| matches!(r, DesktopRequest::Flash(_)))
    );
    assert!(desk.model.inbox_toast(desk.now).is_none());
}

#[test]
fn a_ring_notifies_until_it_ends_and_a_stale_one_does_not() {
    let mut desk = unfocused();
    let ring = |desk: &mut Desk, left: Option<u64>| {
        let deadline = desk.unix_ms + left.unwrap_or(0);
        desk.event(ClientEvent::Rings(Rings {
            incoming: left
                .map(|_| IncomingRing {
                    channel: id(MIA_DM),
                    caller: id(MIA),
                    deadline_unix_ms: deadline,
                })
                .into_iter()
                .collect(),
            outgoing: None,
        }))
    };
    let out = ring(&mut desk, Some(20_000));
    assert_eq!(popup_keys(&out), [format!("call:{MIA_DM}")]);
    let out = ring(&mut desk, None);
    assert_eq!(closed_popups(&out), [format!("call:{MIA_DM}")]);
    assert!(popups(&ring(&mut desk, Some(4_000))).is_empty());

    ring(&mut desk, None);
    ring(&mut desk, Some(20_000));
    let out = desk.act(Action::DeclineRing(id(MIA_DM)));
    assert_eq!(closed_popups(&out), [format!("call:{MIA_DM}")]);
}

#[test]
fn a_missed_call_is_an_alert_and_marks_the_call_in_the_chat() {
    let mut desk = Desk::connected();
    desk.arrives(of_kind(MessageKind::CallStarted, MIA_DM, 10, MIA));
    assert_eq!(texts(&desk).1, ["Mia started a call"]);
    let out = desk.event(ClientEvent::Notice(Notice::MissedCall {
        channel: id(MIA_DM),
        caller: id(MIA),
    }));
    assert!(out.changed.contains(Changed::INBOX));
    assert_eq!(
        texts(&desk).1,
        ["Missed call from Mia"],
        "in the place of the other"
    );
    let rows = desk.model.chat.messages.window(&id(MIA_DM)).rows();
    assert!(rows[0].missed_call);
    desk.open(MIA_DM);
    assert!(texts(&desk).1.is_empty());
    assert!(desk.model.ui.missed_calls.is_empty());
}

#[test]
fn a_call_missed_with_its_chat_in_front_leaves_the_inbox_when_we_read_on_or_click_its_row() {
    let missed = || {
        let mut desk = Desk::connected();
        desk.open_with(MIA_DM, vec![]);
        desk.at_bottom(MIA_DM);
        desk.arrives(of_kind(MessageKind::CallStarted, MIA_DM, 20, MIA));
        desk.event(ClientEvent::Notice(Notice::MissedCall {
            channel: id(MIA_DM),
            caller: id(MIA),
        }));
        assert_eq!(inbox(&desk), (1, 1));
        desk
    };
    let mut desk = missed();
    let out = desk.arrives(message(MIA_DM, 21, MIA));
    assert_eq!(inbox(&desk), (0, 0));
    assert!(out.changed.contains(Changed::INBOX));

    let mut desk = missed();
    let out = desk.act(Action::SelectDm(id(MIA_DM)));
    assert_eq!(inbox(&desk), (0, 0));
    assert!(out.changed.contains(Changed::INBOX));
    assert!(desk.model.ui.missed_calls.is_empty());

    // What comes while nobody reads takes nothing away.
    let mut desk = missed();
    desk.window(false, false, false);
    desk.arrives(message(MIA_DM, 21, MIA));
    assert_eq!(inbox(&desk).0, 1);
}

/// Our message to Mia, sent from here and landing once another chat is in front.
fn ours_lands_late() -> (Desk, pylon_client_state::Outcome) {
    let mut desk = Desk::connected();
    desk.ready(&[(MIA_DM, Some(10), Some(10)), (GENERAL, Some(5), Some(5))]);
    desk.open_with(MIA_DM, vec![message(MIA_DM, 10, MIA)]);
    desk.at_bottom(MIA_DM);
    desk.say(ChatAction::Send {
        channel: id(MIA_DM),
        text: "look at this".into(),
    });
    let req_id = *desk.model.chat.sends.keys().next().unwrap();
    desk.open_with(GENERAL, vec![message(GENERAL, 5, MIA)]);
    let mut out = desk.arrives(pylon_chat_api::Message {
        content: "look at this".into(),
        ..message(MIA_DM, 20, ME)
    });
    out.then(desk.chat(ChatEvent::SendDone {
        req_id,
        channel: id(MIA_DM),
        message_id: id(20),
    }));
    (desk, out)
}

#[test]
fn our_own_message_landing_after_we_went_to_another_chat_does_not_make_its_chat_unread() {
    let (desk, out) = ours_lands_late();
    let waiting = desk.model.waiting_conversations();
    assert_eq!((desk.model.is_unread(&id(MIA_DM)), waiting), (false, 0));
    assert!(badges(&out).is_empty());
    assert_eq!(acks(&asked(&desk, &out)), [(id(MIA_DM), Some(id(20)))]);
}

#[test]
fn our_own_message_reads_nothing_that_waits_before_it() {
    let mut desk = Desk::connected();
    desk.ready(&[(MIA_DM, Some(11), Some(10))]);
    let out = desk.arrives(message(MIA_DM, 20, ME));
    assert!(desk.model.is_unread(&id(MIA_DM)));
    assert_eq!(acks(&asked(&desk, &out)), []);
}

#[test]
fn our_own_last_message_is_not_told_as_the_others_after_a_resync() {
    let (mut desk, _) = ours_lands_late();
    // The connection is lost, the acknowledgement with it, and the server tells all anew.
    let snapshot = [(MIA_DM, Some(20), Some(10)), (GENERAL, Some(5), Some(5))];
    let out = desk.ready_with(&snapshot, true, None);
    assert_eq!(inbox(&desk), (0, 0));
    assert_eq!(acks(&asked(&desk, &out)), [(id(MIA_DM), Some(id(20)))]);
}

#[test]
fn a_call_ending_is_no_alert_and_neither_is_one_we_are_in() {
    let mut desk = Desk::connected();
    desk.arrives(of_kind(MessageKind::CallEnded, MIA_DM, 10, MIA));
    assert!(texts(&desk).1.is_empty());
    desk.join(MIA_DM);
    desk.open(GENERAL);
    desk.arrives(of_kind(MessageKind::CallStarted, MIA_DM, 11, MIA));
    assert!(texts(&desk).1.is_empty());
}

#[test]
fn a_poll_and_the_text_that_came_with_it_tell_once() {
    let mut desk = unfocused();
    let mut poll = of_kind(MessageKind::Interactable, MIA_DM, 10, MIA);
    poll.label = Some("Lunch?".into());
    assert_eq!(popups(&desk.arrives(poll)).len(), 1);
    let out = desk.arrives(message(MIA_DM, 11, MIA));
    assert!(popups(&out).is_empty() && cues(&out).is_empty());
    assert_eq!(texts(&desk).1, ["Mia sent a poll"]);
}

#[test]
fn joins_and_streams_pop_up_only_where_their_row_is_switched_on() {
    use pylon_call_api::{Cue, NotificationRow};
    let mut desk = unfocused();
    desk.join(GENERAL);
    let enter = |desk: &mut Desk, who: u64| {
        desk.change_directory(|d| {
            d.voice.insert(id(who), voice_info(id(GENERAL)));
        })
    };
    assert!(popups(&enter(&mut desk, MIA)).is_empty());
    desk.settings(|s| {
        for cue in [Cue::SomeoneJoined, Cue::StreamStarted] {
            s.notifications
                .os_rows
                .insert(NotificationRow::Sound(cue), true);
        }
    });
    let out = enter(&mut desk, ANA);
    assert_eq!(popup_keys(&out), ["channel-join"]);
    assert!(popups(&out)[0].contains("Ana") && popups(&out)[0].contains("General"));

    desk.wait(3_000);
    let out = desk.event(ClientEvent::Video(vec![
        remote_video(MIA, VideoSource::Screen, WatchState::No),
        remote_video(MIA, VideoSource::Camera, WatchState::No),
    ]));
    assert_eq!(
        popup_keys(&out),
        [format!("stream:{MIA}")],
        "once for a person"
    );
}
