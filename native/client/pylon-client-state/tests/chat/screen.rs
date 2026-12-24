//! Which chats are on screen and read: loading, dividers, acknowledgements, unread marks, badge.

use pylon_chat_api::{ChatCommand, ChatEvent};
use pylon_client_state::chat::layout::Side;
use pylon_client_state::{Action, Changed, ChatAction, OpenMenu, SettingsTab, TabAction};

use crate::support::*;

fn latest_asked(desk: &Desk, out: &pylon_client_state::Outcome) -> Vec<String> {
    asked(desk, out)
        .iter()
        .filter_map(|command| match command {
            ChatCommand::LoadLatest { channel, .. } => Some(channel.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_chat_is_loaded_when_it_comes_on_screen_and_the_call_channels_while_none_is() {
    let mut desk = Desk::connected();
    let out = desk.join(GAMES);
    assert_eq!(latest_asked(&desk, &out), [GAMES.to_string()]);
    let out = desk.open(GENERAL);
    assert_eq!(latest_asked(&desk, &out), [GENERAL.to_string()]);
    let out = desk.tab(TabAction::OpenProfile(id(MIA)));
    assert_eq!(latest_asked(&desk, &out), [GAMES.to_string()]);
}

#[test]
fn a_channels_files_in_front_do_not_count_as_its_chat() {
    let mut desk = Desk::connected();
    let out = desk.tab(TabAction::OpenFiles(id(GENERAL)));
    assert!(latest_asked(&desk, &out).is_empty());
    desk.arrives(message(GENERAL, 10, MIA));
    assert!(desk.model.is_unread(&id(GENERAL)));
}

#[test]
fn a_chat_at_its_bottom_in_a_focused_window_is_acknowledged_and_its_dot_goes() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(10), Some(10))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.at_bottom(GENERAL);
    let out = desk.arrives(message(GENERAL, 11, MIA));
    assert_eq!(
        acks(&asked(&desk, &out)),
        [(id(GENERAL), Some(id(11)))],
        "read as it comes"
    );
    assert!(!desk.model.is_unread(&id(GENERAL)));

    desk.window(false, false, false);
    let out = desk.arrives(message(GENERAL, 12, MIA));
    assert!(acks(&asked(&desk, &out)).is_empty(), "nobody is looking");
    assert!(desk.model.is_unread(&id(GENERAL)));
    assert!(out.changed.contains(Changed::SIDEBAR));
    let divider = desk.model.chat.messages.divider(&id(GENERAL)).unwrap();
    assert_eq!(divider.first, Some(id(12)));
}

#[test]
fn nothing_under_the_open_settings_is_read() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(10), Some(10))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.at_bottom(GENERAL);
    desk.act(Action::OpenSettings(SettingsTab::Audio));
    let out = desk.arrives(message(GENERAL, 11, MIA));
    assert!(acks(&asked(&desk, &out)).is_empty());
    assert!(desk.model.is_unread(&id(GENERAL)));
    let out = desk.act(Action::CloseSettings);
    assert!(latest_asked(&desk, &out).is_empty(), "the chat was kept");
    let after = desk
        .model
        .chat
        .messages
        .divider(&id(GENERAL))
        .unwrap()
        .after;
    let out = desk.say(ChatAction::DividerSeen {
        channel: id(GENERAL),
        after,
    });
    assert_eq!(acks(&asked(&desk, &out)), [(id(GENERAL), Some(id(11)))]);
}

#[test]
fn a_held_acknowledgement_goes_out_when_the_chat_leaves_the_screen_from_its_bottom() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(12), Some(10))]);
    desk.open_with(
        GENERAL,
        vec![message(GENERAL, 10, MIA), message(GENERAL, 12, MIA)],
    );
    let out = desk.at_bottom(GENERAL);
    assert!(
        acks(&asked(&desk, &out)).is_empty(),
        "the divider was not seen"
    );
    let out = desk.open(GAMES);
    assert_eq!(acks(&asked(&desk, &out)), [(id(GENERAL), Some(id(12)))]);
}

#[test]
fn a_second_pane_that_closed_no_longer_says_the_chat_is_at_its_bottom() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(10), Some(10))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let first = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(first));
    desk.open(GAMES);
    let games = desk.tab_of(&chat_of(GAMES));
    // The first chat comes back on screen beside the new pane, and is loaded again.
    let out = desk.tab(TabAction::Split {
        tab: games,
        side: Side::Right,
    });
    desk.answer_latest(GENERAL, vec![message(GENERAL, 10, MIA)], &out.chat);
    desk.second_copy(GENERAL);
    let second = desk.pane();
    desk.at_bottom(GENERAL);
    desk.open(GAMES);
    assert_ne!(desk.model.chat.layout.pane_of(first).unwrap().id, second);
    let out = desk.arrives(message(GENERAL, 11, MIA));
    assert!(
        acks(&asked(&desk, &out)).is_empty(),
        "the pane still showing it never said it was at the bottom"
    );
}

#[test]
fn a_report_from_a_list_that_has_left_the_screen_is_passed_over() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let out = desk.say(ChatAction::AtBottom {
        pane: desk.pane(),
        channel: id(GAMES),
        at_bottom: true,
    });
    assert!(out.chat.is_empty() && out.changed.is_empty());
}

#[test]
fn the_badge_counts_conversations_waiting_and_goes_with_its_setting() {
    let mut desk = Desk::connected();
    let out = desk.arrives(message(MIA_DM, 10, MIA));
    assert_eq!(badges(&out), [1]);
    assert!(badges(&desk.arrives(message(MIA_DM, 11, MIA))).is_empty());
    assert!(badges(&desk.arrives(message(GENERAL, 12, MIA))).is_empty());
    assert!(!desk.model.has_unread_mention(&id(GENERAL)));
    let out = desk.arrives(mentioning_us(GENERAL, 13, MIA));
    assert_eq!(badges(&out), [2]);
    assert!(desk.model.has_unread_mention(&id(GENERAL)));
    assert!(!desk.model.has_unread_mention(&id(MIA_DM)));

    assert_eq!(
        badges(&desk.settings(|s| s.notifications.unread_badge = false)),
        [0]
    );
    assert_eq!(desk.model.waiting_conversations(), 2);
    assert_eq!(
        badges(&desk.settings(|s| s.notifications.unread_badge = true)),
        [2]
    );
    let out = desk.chat(ChatEvent::ReadStateUpdated {
        channel: id(MIA_DM),
        last_acknowledged_message_id: Some(id(11)),
    });
    assert_eq!(badges(&out), [1], "read on another device");
}

/// Ids of different lengths sort the other way as text.
#[test]
fn a_longer_id_is_the_newer_one() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(9), Some(9))]);
    desk.arrives(mentioning_us(GENERAL, 10, MIA));
    assert!(desk.model.is_unread(&id(GENERAL)) && desk.model.has_unread_mention(&id(GENERAL)));
}

#[test]
fn a_tab_behind_another_has_a_dot_while_its_chat_is_unread() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    desk.open(GAMES);
    let out = desk.arrives(message(GENERAL, 10, MIA));
    assert!(out.changed.contains(Changed::TABS));
    assert!(desk.model.is_tab_unread(general));
    desk.tab(TabAction::Activate(general));
    assert!(!desk.model.is_tab_unread(general), "it is in front");
}

#[test]
fn mark_as_read_acknowledges_at_once() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(12), Some(10))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 12, MIA)]);
    let out = desk.say(ChatAction::MarkRead(id(GENERAL)));
    assert_eq!(acks(&asked(&desk, &out)), [(id(GENERAL), Some(id(12)))]);
}

#[test]
fn a_jump_to_a_message_of_another_chat_opens_it_there_without_its_newest_page() {
    let mut desk = Desk::connected();
    let out = desk.say(ChatAction::JumpTo {
        channel: id(GAMES),
        message: id(40),
    });
    assert_eq!(desk.fronts(), [chat_of(GAMES)]);
    let commands = asked(&desk, &out);
    let [ChatCommand::LoadAround { req_id, around, .. }] = &commands[..] else {
        panic!("{commands:?}");
    };
    assert_eq!(*around, id(40));
    let out = desk.chat(ChatEvent::AroundPage {
        req_id: *req_id,
        channel: id(GAMES),
        around: id(40),
        result: Ok((
            vec![message(GAMES, 41, MIA), message(GAMES, 40, MIA)],
            true,
            true,
        )),
    });
    assert!(out.changed.contains(Changed::CHAT_FEED));
    let landing = desk
        .model
        .chat
        .messages
        .landing(&id(GAMES))
        .unwrap()
        .clone();
    assert_eq!(landing.message, id(40));
    desk.say(ChatAction::Landed {
        channel: id(GAMES),
        nonce: landing.nonce,
    });
    assert!(desk.model.chat.messages.landing(&id(GAMES)).is_none());

    let out = desk.say(ChatAction::JumpTo {
        channel: id(999),
        message: id(1),
    });
    assert!(out.chat.is_empty());
    assert_eq!(
        notices(&desk),
        ["That message is in a channel you can't open."]
    );
    assert!(cues(&out).is_empty());
}

#[test]
fn jumping_to_the_unread_part_goes_to_the_read_cursor() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(90), Some(10))]);
    desk.open_with(GENERAL, vec![message(GENERAL, 90, MIA)]);
    // The page did not reach the start, so the unread part may begin above it.
    let out = desk.say(ChatAction::JumpToUnread(id(GENERAL)));
    let commands = asked(&desk, &out);
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, ChatCommand::LoadAround { around, .. } if *around == id(10))),
        "{commands:?}"
    );
}

#[test]
fn search_opens_in_the_chat_in_front_and_closes_when_the_chat_leaves() {
    let mut desk = Desk::connected();
    assert!(
        desk.say(ChatAction::OpenSearch).changed.is_empty(),
        "no chat is open"
    );
    desk.open_with(
        GENERAL,
        vec![message(GENERAL, 10, MIA), message(GENERAL, 11, MIA)],
    );
    desk.say(ChatAction::OpenSearch);
    desk.say(ChatAction::Search {
        channel: id(GENERAL),
        query: "m1".into(),
    });
    let search = desk.model.chat.messages.search(&id(GENERAL)).unwrap();
    assert_eq!(search.matches.len(), 2);
    let out = desk.say(ChatAction::StepSearch {
        channel: id(GENERAL),
        delta: 1,
    });
    assert!(out.changed.contains(Changed::CHAT_FEED));
    desk.open(GAMES);
    assert!(desk.model.chat.messages.search(&id(GENERAL)).is_none());
}

#[test]
fn older_and_newer_pages_are_asked_for_and_a_failed_edge_is_retried_by_hand() {
    let mut desk = Desk::connected();
    let out = desk.open(GENERAL);
    let page: Vec<_> = (101..=150).map(|n| message(GENERAL, n, MIA)).collect();
    let commands = asked(&desk, &out);
    let Some(ChatCommand::LoadLatest { req_id, .. }) = commands.last() else {
        panic!();
    };
    desk.chat(ChatEvent::LatestPage {
        req_id: *req_id,
        channel: id(GENERAL),
        result: Ok((page.into_iter().rev().collect(), false)),
    });
    let out = desk.say(ChatAction::LoadOlder(id(GENERAL)));
    let commands = asked(&desk, &out);
    let [ChatCommand::LoadOlder { req_id, before, .. }] = &commands[..] else {
        panic!("{commands:?}");
    };
    assert_eq!(*before, id(101));
    desk.chat(ChatEvent::OlderPage {
        req_id: *req_id,
        channel: id(GENERAL),
        before: id(101),
        result: Err(refused(500, "")),
    });
    let edge = desk
        .model
        .chat
        .messages
        .window(&id(GENERAL))
        .error()
        .unwrap();
    let out = desk.say(ChatAction::RetryLoad {
        channel: id(GENERAL),
        edge,
    });
    assert_eq!(asked(&desk, &out).len(), 1);
    assert!(desk.say(ChatAction::LoadNewer(id(GENERAL))).chat.is_empty());
}

#[test]
fn a_feeds_revision_moves_with_its_own_changes_only() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    let general = desk.model.chat.feed_revision(&id(GENERAL));
    let out = desk.arrives(message(GAMES, 11, MIA));
    assert!(!out.changed.contains(Changed::CHAT_FEED));
    assert_eq!(desk.model.chat.feed_revision(&id(GENERAL)), general);
    let out = desk.arrives(message(GENERAL, 12, MIA));
    assert!(out.changed.contains(Changed::CHAT_FEED));
    assert!(desk.model.chat.feed_revision(&id(GENERAL)) > general);

    let before = desk.model.chat.feed_revision(&id(GENERAL));
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(GAMES)));
    });
    assert_eq!(
        desk.model.chat.feed_revision(&id(GENERAL)),
        before,
        "who is in voice is not in the feed"
    );
    desk.change_directory(|d| d.clients.get_mut(&id(MIA)).unwrap().name = "Mila".into());
    assert!(desk.model.chat.feed_revision(&id(GENERAL)) > before);
}

#[test]
fn typing_shows_who_types_for_ten_seconds_and_marks_only_its_own_line() {
    let mut desk = Desk::connected();
    desk.open_with(GENERAL, vec![]);
    let typing = |desk: &mut Desk, channel: u64, client: u64| {
        let at_unix_ms = desk.unix_ms;
        desk.chat(ChatEvent::TypingStarted {
            channel: id(channel),
            client: id(client),
            at_unix_ms,
        })
    };
    assert!(typing(&mut desk, GAMES, MIA).changed.is_empty());
    let out = typing(&mut desk, GENERAL, MIA);
    assert_eq!(out.changed, Changed::TYPING);
    let text = desk.model.typing_text(&id(GENERAL)).unwrap();
    assert!(text.starts_with("Mia"), "{text}");
    assert!(desk.wait(9_999).changed.is_empty());
    assert_eq!(desk.wait(1).changed, Changed::TYPING);
    assert_eq!(desk.model.typing_text(&id(GENERAL)), None);
}

#[test]
fn the_open_panel_is_the_open_menu() {
    let mut desk = Desk::connected();
    desk.arrives(mentioning_us(GENERAL, 10, MIA));
    assert_eq!(desk.model.chat.bell.unread(), 1);
    let out = desk.act(Action::OpenMenu(OpenMenu::Bell));
    assert!(out.changed.contains(Changed::OVERLAY | Changed::INBOX));
    assert_eq!(desk.model.chat.bell.unread(), 0);
    desk.act(Action::OpenMenu(OpenMenu::Inbox));
    assert!(!desk.model.chat.bell.is_open() && desk.model.chat.inbox.is_open());
    desk.act(Action::CloseMenu);
    assert!(!desk.model.chat.inbox.is_open());
}

#[test]
fn a_channel_counts_its_mentions_until_they_are_read_or_deleted() {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(9), Some(9)), (MIA_DM, Some(9), Some(9))]);
    let count = |desk: &Desk| desk.model.mention_count(&id(GENERAL));
    assert_eq!(count(&desk), 0);
    for n in [10, 12] {
        let out = desk.arrives(mentioning_us(GENERAL, n, MIA));
        assert!(out.changed.contains(Changed::SIDEBAR), "the pill's number");
    }
    desk.arrives(message(GENERAL, 13, MIA));
    desk.arrives(mentioning_us(GENERAL, 14, ANA));
    assert_eq!(count(&desk), 3);
    assert_eq!(desk.model.mention_count(&id(GAMES)), 0);

    desk.chat(ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(14),
        last_message_id: Some(id(13)),
    });
    assert_eq!(count(&desk), 2, "the ones before it are unread still");
    let read_to = |n: u64| ChatEvent::ReadStateUpdated {
        channel: id(GENERAL),
        last_acknowledged_message_id: Some(id(n)),
    };
    let out = desk.chat(read_to(10));
    assert_eq!(count(&desk), 1);
    assert!(out.changed.contains(Changed::SIDEBAR));
    desk.chat(read_to(13));
    assert_eq!(count(&desk), 0);

    desk.arrives(mentioning_us(MIA_DM, 15, MIA));
    assert_eq!(desk.model.mention_count(&id(MIA_DM)), 0, "a DM has a dot");
}
