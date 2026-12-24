//! The two streams of events, the session's beginning and end, and what outlives it.

use std::time::Duration;

use pylon_call_api::{AccountState, CallPhase, ClientEvent, Directory, EventLink};
use pylon_chat_api::{ChatCommand, ChatEvent};
use pylon_client_state::chat::desk::DraftFile;
use pylon_client_state::chat::layout::{Content, SavedLayout, SavedLayouts, SavedPane};
use pylon_client_state::{
    Action, ChatAction, DesktopRequest, FileWrite, LAYOUT_WRITE_DELAY, StoredFiles, TabAction,
};

use crate::support::*;

fn drafts(out: &pylon_client_state::Outcome) -> Vec<&DraftFile> {
    out.files
        .iter()
        .filter_map(|file| match file {
            FileWrite::Drafts(drafts) => Some(drafts),
            _ => None,
        })
        .collect()
}

fn layouts(out: &pylon_client_state::Outcome) -> Vec<&SavedLayouts> {
    out.files
        .iter()
        .filter_map(|file| match file {
            FileWrite::TabLayouts(layouts) => Some(layouts),
            _ => None,
        })
        .collect()
}

fn saved(tabs: &[Content]) -> StoredFiles {
    StoredFiles {
        layouts: SavedLayouts::from([(
            HOST.to_owned(),
            SavedLayout {
                panes: vec![SavedPane {
                    tabs: tabs.iter().cloned().map(Some).collect(),
                    active: Some(0),
                }],
                ..SavedLayout::default()
            },
        )]),
        ..StoredFiles::default()
    }
}

#[test]
fn commands_carry_the_session_that_was_opened_last_and_none_goes_out_without_one() {
    let mut desk = Desk::signed_out();
    desk.account(EventLink::Connected);
    desk.directory((*sample_directory()).clone());
    let out = desk.open(GENERAL);
    assert!(out.chat.is_empty(), "no session yet");

    desk.epoch = 6;
    let out = desk.open_session();
    assert!(
        out.chat
            .iter()
            .any(|(epoch, c)| *epoch == 7 && matches!(c, ChatCommand::LoadLatest { .. })),
        "the chat on screen is loaded for the new session"
    );

    let out = desk.chat(ChatEvent::SessionClosed);
    assert!(out.chat.is_empty());
    let out = desk.say(ChatAction::Send {
        channel: id(GENERAL),
        text: "hello".into(),
    });
    assert!(out.chat.is_empty());
}

#[test]
fn an_event_of_a_session_that_is_over_changes_nothing() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let before = desk.model.chat.messages.window(&id(GENERAL)).rows().len();
    let out = desk.model.chat_event(
        desk.epoch - 1,
        ChatEvent::MessageCreated(message(GENERAL, 11, MIA)),
        desk.now,
    );
    assert!(out.changed.is_empty());
    assert!(out.commands.is_empty() && out.desktop.is_empty() && out.chat.is_empty());
    assert_eq!(
        desk.model.chat.messages.window(&id(GENERAL)).rows().len(),
        before
    );
}

#[test]
fn a_sessions_end_clears_what_was_its_own_in_whichever_order_the_two_cores_say_so() {
    for chat_first in [true, false] {
        let mut desk = Desk::connected();
        desk.ready(&[(MIA_DM, Some(50), Some(40))]);
        desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
        desk.arrives(mentioning_us(GAMES, 60, MIA));
        assert!(desk.model.waiting_conversations() > 0);
        assert!(!desk.model.chat.bell.entries().is_empty());
        assert!(!desk.model.chat.inbox.alerts().is_empty());

        let signed_out = ClientEvent::Account(AccountState::SignedOut(None));
        let out = if chat_first {
            let mut out = desk.chat(ChatEvent::SessionClosed);
            out.then(desk.event(ClientEvent::Directory(Directory::default().into())));
            out.then(desk.event(signed_out));
            out
        } else {
            let mut out = desk.event(signed_out);
            out.then(desk.chat(ChatEvent::SessionClosed));
            out
        };
        assert_eq!(badges(&out), [0], "chat first: {chat_first}");
        assert!(out.chat.is_empty());

        let chat = &desk.model.chat;
        assert!(chat.messages.epoch().is_none());
        assert!(chat.messages.window(&id(GENERAL)).rows().is_empty());
        assert!(chat.bell.entries().is_empty() && chat.inbox.alerts().is_empty());
        assert!(chat.limits.is_none());
        assert_eq!(chat.traffic.entries().len(), 0);
        assert_eq!(desk.fronts(), [Content::ServerTraffic]);
        assert!(!desk.model.is_unread(&id(GAMES)));
    }
}

/// The directory is emptied before the account's end is told, which must not read as every channel
/// being deleted.
#[test]
fn a_draft_outlives_the_session_and_comes_back_with_the_account() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![]);
    let out = desk.say(ChatAction::Typed {
        channel: id(GENERAL),
        text: "half a thou".into(),
    });
    assert!(drafts(&out).is_empty(), "written after a pause");

    let mut out = desk.chat(ChatEvent::SessionClosed);
    out.then(desk.event(ClientEvent::Directory(Directory::default().into())));
    out.then(desk.event(ClientEvent::Account(AccountState::SignedOut(None))));
    let written = drafts(&out);
    assert_eq!(written.len(), 1, "what was still waiting is written");
    let kept = &written[0].0[&format!("{ME}@{HOST}")];
    assert_eq!(kept[&GENERAL.to_string()].text, "half a thou");
    assert_eq!(desk.model.chat.draft_text(&id(GENERAL)), "");

    desk.connect();
    assert_eq!(desk.model.chat.draft_text(&id(GENERAL)), "half a thou");
}

#[test]
fn another_account_on_the_same_server_does_not_see_the_draft() {
    let mut desk = Desk::connected();
    desk.say(ChatAction::Typed {
        channel: id(GENERAL),
        text: "mine".into(),
    });
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    desk.event(ClientEvent::Account(AccountState::Online {
        me: id(MIA),
        server: HOST.into(),
        link: EventLink::Connected,
    }));
    assert_eq!(desk.model.chat.draft_text(&id(GENERAL)), "");
}

#[test]
fn a_draft_is_written_half_a_second_after_typing_stops_and_at_once_when_the_window_is_hidden() {
    let mut desk = Desk::connected();
    let typed = |text: &str| ChatAction::Typed {
        channel: id(GENERAL),
        text: text.into(),
    };
    let out = desk.say(typed("a"));
    assert!(
        out.wake_at
            .is_some_and(|at| at <= desk.now + Duration::from_millis(500))
    );
    assert!(drafts(&desk.wait(400)).is_empty());
    assert_eq!(drafts(&desk.wait(100)).len(), 1);
    assert!(drafts(&desk.wait(5000)).is_empty());

    desk.say(typed("ab"));
    assert_eq!(drafts(&desk.window(false, true, false)).len(), 1);
    desk.say(typed("abc"));
    assert_eq!(drafts(&desk.act(Action::Quit)).len(), 1);
}

#[test]
fn a_servers_tabs_come_back_and_the_first_look_at_its_channels_closes_the_ones_that_are_gone() {
    let gone = Content::Chat(id(999));
    let mut desk = Desk::with_files(saved(&[gone, chat_of(GENERAL), chat_of(GAMES)]));
    desk.account(EventLink::Connected);
    assert_eq!(desk.contents().len(), 3, "nothing is judged without a list");
    desk.directory((*sample_directory()).clone());
    assert_eq!(desk.contents(), [chat_of(GENERAL), chat_of(GAMES)]);
    assert_eq!(desk.fronts(), [chat_of(GENERAL)], "the first that is left");
}

#[test]
fn pinned_tabs_are_written_a_moment_after_the_last_change_and_only_when_they_differ() {
    let mut desk = Desk::connected();
    let out = desk.open(GENERAL);
    assert!(layouts(&out).is_empty());
    assert!(layouts(&desk.wait(600)).is_empty(), "a preview is not kept");

    let tab = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(tab));
    let delay = LAYOUT_WRITE_DELAY.as_millis() as u64;
    assert!(layouts(&desk.wait(delay - 1)).is_empty());
    let out = desk.wait(1);
    let written = layouts(&out);
    assert_eq!(written.len(), 1);
    assert_eq!(
        written[0][HOST].panes[0].tabs,
        [Some(chat_of(GENERAL))],
        "under the server's address"
    );

    desk.tab(TabAction::Unpin(tab));
    let out = desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert_eq!(layouts(&out).len(), 1, "a session's end does not wait");
    assert!(!layouts(&out)[0].contains_key(HOST));
}

#[test]
fn a_tab_folded_into_the_calls_group_is_kept_when_the_session_ends_during_the_call() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let tab = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(tab));
    desk.join(GENERAL);
    let out = desk.chat(ChatEvent::SessionClosed);
    let kept = layouts(&out).last().map(|l| l[HOST].panes[0].tabs.clone());
    // Nothing is written at all when it is what the file already holds.
    assert!(kept.is_none_or(|tabs| tabs == [Some(chat_of(GENERAL))]));
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    desk.connect();
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
}

#[test]
fn a_crash_in_a_call_keeps_the_pinned_tab_of_its_channel() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let tab = desk.tab_of(&chat_of(GENERAL));
    let mut out = desk.tab(TabAction::Pin(tab));
    out.then(desk.wait(1_000));
    out.then(desk.join(GENERAL));
    out.then(desk.wait(1_000));
    // The process ends here, with what was written so far.
    let written = layouts(&out);
    let mut next = Desk::with_files(StoredFiles {
        layouts: (*written.last().expect("tabs were written")).clone(),
        ..StoredFiles::default()
    });
    next.connect();
    assert_eq!(next.contents(), [chat_of(GENERAL)]);
}

#[test]
fn messages_on_their_way_when_the_session_ends_or_we_quit_are_kept_as_a_draft() {
    for quit in [false, true] {
        let mut desk = Desk::connected();
        desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
        desk.say(ChatAction::Reply {
            channel: id(GENERAL),
            message: id(10),
        });
        let send = |desk: &mut Desk, text: &str| {
            desk.say(ChatAction::Send {
                channel: id(GENERAL),
                text: text.into(),
            });
        };
        send(&mut desk, "in the chat");
        send(&mut desk, "not there yet");
        send(&mut desk, "nor is this");
        desk.arrives(pylon_chat_api::Message {
            content: "in the chat".into(),
            ..message(GENERAL, 11, ME)
        });
        let mut out = if quit {
            desk.act(Action::Quit)
        } else {
            // The directory may be emptied first.
            let mut out = desk.event(ClientEvent::Directory(Directory::default().into()));
            out.then(desk.event(ClientEvent::Account(AccountState::SignedOut(None))));
            out
        };
        out.then(desk.chat(ChatEvent::SessionClosed));
        let written = drafts(&out);
        let kept = &written.last().expect("drafts are written").0[&format!("{ME}@{HOST}")];
        let draft = &kept[&GENERAL.to_string()];
        assert_eq!(draft.text, "not there yet\n\nnor is this", "quit: {quit}");
    }
}

#[test]
fn what_a_message_on_its_way_answered_is_kept_with_its_draft() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.say(ChatAction::Reply {
        channel: id(GENERAL),
        message: id(10),
    });
    desk.say(ChatAction::Send {
        channel: id(GENERAL),
        text: "yes".into(),
    });
    let out = desk.act(Action::Quit);
    let kept = &drafts(&out)[0].0[&format!("{ME}@{HOST}")][&GENERAL.to_string()];
    assert_eq!((&*kept.text, &kept.reply_to), ("yes", &Some(id(10))));
}

#[test]
fn a_message_that_went_out_while_we_quit_leaves_its_draft_again() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    desk.say(ChatAction::Send {
        channel: id(GENERAL),
        text: "just in time".into(),
    });
    let req_id = *desk.model.chat.sends.keys().next().unwrap();
    assert_eq!(drafts(&desk.act(Action::Quit)).len(), 1);
    let mut out = desk.chat(ChatEvent::SendDone {
        req_id,
        channel: id(GENERAL),
        message_id: id(20),
    });
    out.then(desk.event(ClientEvent::Account(AccountState::SignedOut(None))));
    let written = drafts(&out);
    assert!(written.last().expect("written once more").0.is_empty());
}

#[test]
fn a_chat_read_while_the_connection_is_down_is_acknowledged_when_it_is_back() {
    let mut desk = Desk::connected();
    desk.ready(&[(MIA_DM, Some(10), Some(10))]);
    desk.open_with(MIA_DM, vec![message(MIA_DM, 10, MIA)]);
    desk.at_bottom(MIA_DM);
    desk.window(false, false, false);
    desk.arrives(message(MIA_DM, 20, MIA));
    desk.account(EventLink::Reconnecting { attempt: 1 });
    // Back at the machine: the window has the focus before the connection is back.
    desk.window(true, false, false);
    desk.at_bottom(MIA_DM);
    if let Some(d) = desk.model.chat.messages.divider(&id(MIA_DM)) {
        desk.say(ChatAction::DividerSeen {
            channel: id(MIA_DM),
            after: d.after,
        });
    }
    // The socket resumes: no snapshot comes, and what was asked meanwhile failed without a word.
    let mut out = desk.account(EventLink::Connected);
    out.then(desk.wait(1_000));
    let read = [(id(MIA_DM), Some(id(20)))];
    assert_eq!(acks(&asked(&desk, &out)), read);
    desk.account(EventLink::Reconnecting { attempt: 1 });
    let out = desk.account(EventLink::Connected);
    assert_eq!(acks(&asked(&desk, &out)), [], "once is enough");

    // Or a snapshot comes, which does not know of it.
    let out = desk.ready_with(&[(MIA_DM, Some(20), Some(10))], true, None);
    assert_eq!(acks(&asked(&desk, &out)), read);
    assert!(!desk.model.is_unread(&id(MIA_DM)));
}

#[test]
fn a_reaction_during_the_reload_after_a_lost_connection_does_not_undo_a_missed_edit() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    // Mia edits it while we are away; the socket comes back and the newest page is asked for.
    let out = desk.ready_with(&[(GENERAL, Some(10), Some(10))], true, None);
    desk.chat(ChatEvent::ReactionChanged {
        channel: id(GENERAL),
        message_id: id(10),
        emoji: "👍".into(),
        client: id(ANA),
        added: true,
    });
    let edited = pylon_chat_api::Message {
        content: "edited while we were away".into(),
        edited_timestamp_ms: Some(START_MS + 5),
        reactions: vec![pylon_chat_api::Reaction {
            emoji: "👍".into(),
            count: 1,
            me: false,
            reactors: Vec::new(),
            reactors_loaded: false,
        }],
        ..message(GENERAL, 10, MIA)
    };
    desk.answer_latest(GENERAL, vec![edited], &out.chat);
    let row = &desk.model.chat.messages.window(&id(GENERAL)).rows()[0];
    assert_eq!(row.content, "edited while we were away");
    assert_eq!((row.reactions.len(), row.reactions[0].count), (1, 1));
}

#[test]
fn the_first_directory_may_come_before_the_account_or_after_it() {
    let mut desk = Desk::with_files(saved(&[chat_of(GENERAL), Content::Chat(id(999))]));
    desk.directory((*sample_directory()).clone());
    desk.account(EventLink::Connected);
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
}

#[test]
fn a_lost_connection_keeps_the_tabs_the_drafts_and_the_messages() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.join(GAMES);
    let tabs = desk.contents();
    desk.account(EventLink::Reconnecting { attempt: 1 });
    desk.call(CallPhase::Reconnecting { channel: id(GAMES) });
    assert_eq!(desk.contents(), tabs);
    assert_eq!(
        desk.model.chat.messages.window(&id(GENERAL)).rows().len(),
        1
    );
    desk.account(EventLink::Connected);

    let out = desk.ready_with(&[(GENERAL, Some(12), Some(10))], true, None);
    assert!(
        asked(&desk, &out).iter().any(
            |c| matches!(c, ChatCommand::LoadLatest { channel, .. } if *channel == id(GENERAL))
        ),
        "what may have been missed is loaded"
    );
}

#[test]
fn a_page_that_failed_is_asked_for_again_when_the_model_said_it_would_be() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let out = desk.ready_with(&[(GENERAL, Some(12), Some(10))], true, None);
    let req_id = asked(&desk, &out)
        .iter()
        .find_map(|c| match c {
            ChatCommand::LoadLatest { req_id, .. } => Some(*req_id),
            _ => None,
        })
        .unwrap();
    let out = desk.chat(ChatEvent::LatestPage {
        req_id,
        channel: id(GENERAL),
        result: Err(refused(500, "")),
    });
    assert_eq!(notices(&desk), ["Couldn't load the latest messages."]);
    assert!(
        out.wake_at
            .is_some_and(|at| at <= desk.now + Duration::from_secs(2))
    );

    let loads = |out: &pylon_client_state::Outcome| {
        out.chat
            .iter()
            .filter(|(_, c)| matches!(c, ChatCommand::LoadLatest { .. }))
            .count()
    };
    assert_eq!(loads(&desk.wait(1900)), 0);
    assert_eq!(loads(&desk.wait(100)), 1);
}

#[test]
fn quitting_takes_the_notifications_away_and_asks_no_more_for_the_idle_time() {
    let mut desk = Desk::connected();
    desk.window(false, false, false);
    desk.arrives(message(MIA_DM, 10, MIA));
    let out = desk.act(Action::Quit);
    assert_eq!(closed_popups(&out), [format!("dm:{MIA_DM}")]);
    for _ in 0..4 {
        let out = desk.wait(5000);
        assert!(
            !out.desktop
                .iter()
                .any(|r| matches!(r, DesktopRequest::ReadIdle))
        );
    }
}

#[test]
fn an_emptied_directory_is_a_session_ending_and_not_every_channel_being_deleted() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.say(ChatAction::Typed {
        channel: id(GENERAL),
        text: "kept".into(),
    });
    let out = desk.event(ClientEvent::Directory(Directory::default().into()));
    assert!(!out.changed.contains(pylon_client_state::Changed::TRAFFIC));
    assert_eq!(desk.model.chat.draft_text(&id(GENERAL)), "kept");
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    desk.connect();
    assert_eq!(desk.model.chat.draft_text(&id(GENERAL)), "kept");
}
