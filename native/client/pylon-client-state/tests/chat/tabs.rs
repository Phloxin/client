//! Opening things, the call's own tabs, and the shortcuts.

use pylon_call_api::{CallPhase, ClientCommand, KeyCombo, SidebarSide};
use pylon_chat_api::{ChatCommand, ChatEvent};
use pylon_client_state::chat::layout::{AppShortcut, Content, Focus, PaneId, Side, TabMenuItem};
use pylon_client_state::servers::ServerForm;
use pylon_client_state::{
    Action, Changed, ChatAction, DM_WAIT, DeskAction, DmCall, OpenMenu, Page, ServerAction,
    SettingsTab, TabAction,
};

use crate::common::{dm_channel, voice_channel};
use crate::support::*;

#[test]
fn a_click_opens_the_chat_in_the_preview_tab_and_the_next_click_takes_its_place() {
    let mut desk = Desk::connected();
    let out = desk.open(GENERAL);
    assert!(out.changed.contains(Changed::TABS));
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
    desk.open(GAMES);
    assert_eq!(desk.contents(), [chat_of(GAMES)]);
    desk.tab(TabAction::OpenProfile(id(MIA)));
    assert_eq!(desk.contents(), [Content::Profile(id(MIA))]);
    desk.tab(TabAction::OpenFiles(id(GAMES)));
    assert_eq!(desk.contents(), [Content::Files(id(GAMES))]);
}

#[test]
fn the_servers_name_opens_its_traffic_in_a_tab_that_stays() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    desk.tab(TabAction::OpenTraffic);
    desk.open(GAMES);
    assert_eq!(desk.contents(), [Content::ServerTraffic, chat_of(GAMES)]);
}

#[test]
fn joining_by_a_double_click_makes_the_group_and_lands_on_the_chat_the_first_click_opened() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let out = desk.act(Action::JoinChannel(id(GENERAL)));
    assert_eq!(joins(&out), [id(GENERAL)]);
    desk.call(CallPhase::Joining {
        channel: id(GENERAL),
    });
    assert_eq!(desk.contents(), [chat_of(GENERAL)], "not in yet");
    desk.join(GENERAL);
    assert_eq!(desk.contents(), [chat_of(GENERAL), streams_of(GENERAL)]);
    assert_eq!(desk.fronts(), [chat_of(GENERAL)]);

    desk.call(CallPhase::Leaving {
        channel: id(GENERAL),
    });
    assert_eq!(desk.contents().len(), 2, "still leaving");
    desk.call(CallPhase::None);
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
}

#[test]
fn the_group_moves_with_us_and_holds_while_the_move_or_the_connection_is_open() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.call(CallPhase::Switching {
        from: id(GENERAL),
        to: id(GAMES),
    });
    assert_eq!(desk.contents(), [chat_of(GENERAL), streams_of(GENERAL)]);
    desk.join(GAMES);
    assert_eq!(desk.contents(), [chat_of(GAMES), streams_of(GAMES)]);
    desk.call(CallPhase::Reconnecting { channel: id(GAMES) });
    assert_eq!(desk.contents(), [chat_of(GAMES), streams_of(GAMES)]);
}

#[test]
fn a_direct_call_started_from_its_preview_tab_keeps_the_tab_after_the_call() {
    let mut desk = Desk::connected();
    desk.open(MIA_DM);
    desk.act(Action::JoinChannel(id(MIA_DM)));
    desk.join(MIA_DM);
    desk.call(CallPhase::None);
    desk.open(GENERAL);
    assert_eq!(desk.contents(), [chat_of(MIA_DM), chat_of(GENERAL)]);
}

#[test]
fn calling_somebody_without_a_dm_brings_the_new_chat_to_the_front_when_the_call_is_there() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let tab = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(tab));
    let out = desk.act(Action::CallUser(id(BEN)));
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::CallUser(who) if *who == id(BEN)))
    );
    desk.change_directory(|d| d.channels.push(dm_channel(300, &[ME, BEN])));
    desk.join(300);
    assert_eq!(desk.fronts(), [chat_of(300)]);
}

#[test]
fn a_call_that_never_came_about_does_not_decide_where_a_later_one_lands() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let tab = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(tab));
    desk.act(Action::CallUser(id(BEN)));
    desk.call(CallPhase::Joining { channel: id(300) });
    desk.call(CallPhase::None);
    desk.join(GAMES);
    assert_eq!(desk.fronts(), [chat_of(GENERAL)], "the focus stays");
}

#[test]
fn answering_a_ring_joins_and_opens_the_chat() {
    let mut desk = Desk::connected();
    let out = desk.act(Action::AnswerRing(id(MIA_DM)));
    assert_eq!(joins(&out), [id(MIA_DM)]);
    assert_eq!(desk.fronts(), [chat_of(MIA_DM)]);
    assert_eq!(desk.model.ui.page, Page::Stage, "the panes stay the page");
}

#[test]
fn opening_a_dm_there_is_none_of_asks_for_it_and_opens_it_once_the_directory_has_it() {
    let mut desk = Desk::connected();
    let out = desk.act(Action::OpenDirect(id(MIA)));
    assert!(
        out.chat
            .iter()
            .all(|(_, c)| !matches!(c, ChatCommand::OpenDm { .. }))
    );
    assert_eq!(
        desk.fronts(),
        [chat_of(MIA_DM)],
        "the group with Mia is another"
    );

    let out = desk.act(Action::OpenDirect(id(BEN)));
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::OpenDm { recipient }] if *recipient == id(BEN)));
    desk.chat(ChatEvent::DmOpened {
        recipient: id(BEN),
        result: Ok(id(300)),
    });
    assert_eq!(desk.fronts(), [chat_of(MIA_DM)]);
    desk.change_directory(|d| d.channels.push(dm_channel(300, &[ME, BEN])));
    assert_eq!(desk.fronts(), [chat_of(300)]);

    // One the directory never names is not opened out of the blue later.
    desk.chat(ChatEvent::DmOpened {
        recipient: id(BEN),
        result: Ok(id(301)),
    });
    desk.wait(DM_WAIT.as_millis() as u64);
    desk.change_directory(|d| d.channels.push(dm_channel(301, &[ME, BEN, ANA])));
    assert_eq!(desk.fronts(), [chat_of(300)]);

    desk.chat(ChatEvent::DmOpened {
        recipient: id(BEN),
        result: Err(refused(403, "")),
    });
    assert_eq!(
        notices(&desk),
        ["Failed to open direct message: refused with 403"]
    );
}

#[test]
fn we_cannot_open_a_dm_with_ourselves() {
    let mut desk = Desk::connected();
    let out = desk.act(Action::OpenDirect(id(ME)));
    assert!(out.chat.is_empty() && out.changed.is_empty());
}

#[test]
fn a_poke_opens_the_dm_it_went_to_and_too_many_only_say_so() {
    let mut desk = Desk::connected();
    let out = desk.say(ChatAction::Poke {
        client: id(MIA),
        note: "  hey ".into(),
    });
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::Poke { client, content }] if *client == id(MIA) && content == "hey"));
    desk.chat(ChatEvent::PokeResult {
        client: id(MIA),
        result: Ok(id(MIA_DM)),
    });
    assert_eq!(desk.fronts(), [chat_of(MIA_DM)]);
    let out = desk.chat(ChatEvent::PokeResult {
        client: id(MIA),
        result: Err(refused(429, "")),
    });
    assert_eq!(notices(&desk), ["refused with 429"]);
    assert!(cues(&out).is_empty(), "a warning has no sound");
    assert!(
        desk.say(ChatAction::Poke {
            client: id(ME),
            note: String::new()
        })
        .chat
        .is_empty()
    );
}

#[test]
fn a_deleted_channel_takes_its_tabs_draft_files_and_messages_with_it() {
    let mut desk = Desk::connected();
    desk.open_with(GAMES, vec![message(GAMES, 10, MIA)]);
    desk.say(ChatAction::Typed {
        channel: id(GAMES),
        text: "x".into(),
    });
    let out = desk.change_directory(|d| d.channels.retain(|c| c.id != id(GAMES)));
    assert_eq!(desk.contents(), [Content::ServerTraffic]);
    assert_eq!(desk.model.chat.draft_text(&id(GAMES)), "");
    assert!(
        desk.model
            .chat
            .messages
            .window(&id(GAMES))
            .rows()
            .is_empty()
    );
    assert!(out.changed.contains(Changed::TABS | Changed::TRAFFIC));
    let last = desk.model.chat.traffic.entries().next_back().unwrap();
    assert_eq!(
        (last.name.as_str(), last.action.text()),
        ("Games", "was deleted")
    );
}

#[test]
fn a_profile_tab_goes_with_the_person_and_a_closed_tab_comes_back_only_while_its_subject_exists() {
    let mut desk = Desk::connected();
    desk.tab(TabAction::OpenProfile(id(BEN)));
    let tab = desk.tab_of(&Content::Profile(id(BEN)));
    desk.tab(TabAction::Close(tab));
    desk.tab(TabAction::Reopen);
    assert_eq!(desk.fronts(), [Content::Profile(id(BEN))]);
    let tab = desk.tab_of(&Content::Profile(id(BEN)));
    desk.tab(TabAction::Close(tab));
    desk.change_directory(|d| {
        d.clients.remove(&id(BEN));
    });
    desk.tab(TabAction::Reopen);
    assert_eq!(desk.fronts(), [Content::ServerTraffic]);
}

#[test]
fn a_tab_is_named_after_its_channel_its_people_or_the_server() {
    let mut desk = Desk::connected();
    let title = |desk: &Desk, content: Content| desk.model.tab_title(&content);
    assert_eq!(title(&desk, chat_of(GENERAL)), "General");
    assert_eq!(title(&desk, chat_of(MIA_DM)), "Mia");
    assert_eq!(title(&desk, Content::Files(id(GAMES))), "Games");
    assert_eq!(title(&desk, streams_of(GAMES)), "Streams");
    assert_eq!(title(&desk, Content::Profile(id(ANA))), "Ana");
    assert_eq!(title(&desk, Content::ServerTraffic), "Pylon HQ");
    let out = desk.change_directory(|d| {
        d.clients.get_mut(&id(MIA)).unwrap().name = "Mila".into();
    });
    assert!(out.changed.contains(Changed::TABS));
    assert_eq!(title(&desk, chat_of(MIA_DM)), "Mila");
}

#[test]
fn shortcuts_act_on_the_tabs_only_while_connected_and_with_the_settings_closed() {
    let mut desk = Desk::signed_out();
    let close = KeyCombo::parse("Ctrl+W");
    assert_eq!(
        desk.model.app_shortcut(close.as_ref(), Focus::Nothing),
        None
    );
    desk.connect();
    desk.open(GENERAL);
    assert_eq!(
        desk.model.app_shortcut(close.as_ref(), Focus::TextEditor),
        Some(AppShortcut::CloseTab)
    );
    assert_eq!(
        desk.model
            .app_shortcut(KeyCombo::parse("Ctrl+1").as_ref(), Focus::TextLine),
        None,
        "a numbered tab is not for somebody typing"
    );
    desk.act(Action::OpenSettings(SettingsTab::General));
    assert_eq!(
        desk.model.app_shortcut(close.as_ref(), Focus::Nothing),
        None
    );
    desk.act(Action::CloseSettings);
    let answers = |desk: &Desk| {
        desk.model
            .app_shortcut(close.as_ref(), Focus::Nothing)
            .is_some()
    };
    for (open, shut) in [
        (Action::OpenMenu(OpenMenu::Bell), Action::CloseMenu),
        (
            Action::Servers(ServerAction::OpenDialog(ServerForm::Login)),
            Action::Servers(ServerAction::CloseDialog),
        ),
    ] {
        desk.act(open.clone());
        assert!(!answers(&desk), "{open:?} lies over the tabs");
        desk.act(shut);
        assert!(answers(&desk), "{open:?} was closed");
    }
    desk.tab(TabAction::Shortcut(AppShortcut::CloseTab));
    assert_eq!(desk.contents(), [Content::ServerTraffic]);
    desk.tab(TabAction::Shortcut(AppShortcut::ReopenTab));
    assert_eq!(desk.contents(), [chat_of(GENERAL)]);
}

#[test]
fn no_shortcut_hangs_up() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    let out = desk.tab(TabAction::Shortcut(AppShortcut::CloseTab));
    assert!(out.commands.is_empty());
    assert_eq!(desk.contents(), [chat_of(GENERAL), streams_of(GENERAL)]);
}

#[test]
fn a_shortcut_is_recorded_replaced_and_cleared() {
    let mut desk = Desk::connected();
    desk.act(Action::OpenSettings(SettingsTab::Keys));
    desk.act(Action::StartShortcutCapture(AppShortcut::NextTab));
    let combo = KeyCombo::parse("Alt+Right").unwrap();
    let out = desk.act(Action::KeyCaptured(combo.clone()));
    assert!(matches!(&out.commands[..],
        [ClientCommand::SetShortcuts(s)] if s.next_tab == Some(combo.clone())));
    assert_eq!(desk.model.ui.capturing_shortcut, None);

    let out = desk.act(Action::ClearShortcut(AppShortcut::Tab(2)));
    assert!(matches!(&out.commands[..],
        [ClientCommand::SetShortcuts(s)] if s.tabs[2].is_none() && s.tabs[1].is_some()));

    desk.act(Action::StartShortcutCapture(AppShortcut::LastTab));
    desk.act(Action::Escape);
    assert_eq!(desk.model.ui.capturing_shortcut, None);
    assert_eq!(desk.model.ui.page, Page::Settings);
}

#[test]
fn a_tabs_menu_offers_and_does_what_the_tab_can() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.open(GAMES);
    let games = desk.tab_of(&chat_of(GAMES));
    assert!(
        desk.model
            .tab_menu(games, 1200.0, 800.0)
            .contains(&TabMenuItem::SplitRight)
    );
    desk.tab(TabAction::Menu {
        tab: games,
        item: TabMenuItem::SplitRight,
    });
    assert_eq!(desk.model.chat.layout.panes().len(), 2);
    let group = desk.tab_of(&chat_of(GENERAL));
    assert!(
        desk.model
            .tab_menu(group, 1200.0, 800.0)
            .contains(&TabMenuItem::LeaveCall)
    );
    let out = desk.tab(TabAction::Menu {
        tab: group,
        item: TabMenuItem::LeaveCall,
    });
    assert!(
        out.commands
            .iter()
            .any(|c| matches!(c, ClientCommand::Leave))
    );
}

#[test]
fn a_tab_moves_splits_and_its_pane_closes() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    desk.open(GAMES);
    let games = desk.tab_of(&chat_of(GAMES));
    desk.tab(TabAction::Drag(Some(games)));
    desk.tab(TabAction::Split {
        tab: games,
        side: Side::Left,
    });
    assert_eq!(desk.model.ui.tab_drag, None);
    assert_eq!(desk.fronts(), [chat_of(GAMES), chat_of(GENERAL)]);
    desk.tab(TabAction::SetSplit(0.3));
    assert_eq!(desk.model.chat.layout.split_ratio(), 0.3);
    let other = desk.model.chat.layout.pane_of(general).unwrap().id;
    desk.tab(TabAction::Move {
        tab: games,
        pane: other,
        index: 0,
    });
    assert_eq!(desk.contents(), [chat_of(GAMES), chat_of(GENERAL)]);
    assert_eq!(desk.model.chat.layout.panes().len(), 1);
}

#[test]
fn the_row_of_the_chat_in_front_is_lit_unless_it_is_the_channel_we_are_in() {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    assert!(desk.model.is_channel_lit(&id(GENERAL)));
    assert!(!desk.model.is_channel_lit(&id(GAMES)));
    desk.join(GENERAL);
    assert!(!desk.model.is_channel_lit(&id(GENERAL)));
}

#[test]
fn the_sidebar_changes_sides_with_its_setting() {
    let mut desk = Desk::connected();
    let out = desk.settings(|s| s.chat.sidebar_side = SidebarSide::Right);
    assert!(out.changed.contains(Changed::SIDEBAR | Changed::TABS));
}

#[test]
fn a_new_channel_is_logged_under_the_name_the_directory_gives_it() {
    let mut desk = Desk::connected();
    desk.chat(ChatEvent::ChannelUpdated {
        channel: id(102),
        created: true,
        last_message_id: None,
    });
    assert_eq!(desk.model.chat.traffic.entries().len(), 0);
    desk.change_directory(|d| d.channels.push(voice_channel(102, "Music")));
    let entry = desk.model.chat.traffic.entries().next_back().unwrap();
    assert_eq!(
        (entry.name.as_str(), entry.action.text()),
        ("Music", "was created")
    );

    desk.chat(ChatEvent::ChannelUpdated {
        channel: id(300),
        created: true,
        last_message_id: None,
    });
    desk.change_directory(|d| d.channels.push(dm_channel(300, &[ME, BEN])));
    desk.wait(3000);
    assert_eq!(
        desk.model.chat.traffic.entries().len(),
        1,
        "a DM is private"
    );
}

#[test]
fn a_direct_chat_has_a_call_while_others_or_we_are_in_it() {
    let mut desk = Desk::connected();
    let call = |desk: &Desk, channel| desk.model.dm_call(&id(channel));
    assert_eq!(call(&desk, MIA_DM), None);
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(MIA_DM)));
        d.voice.insert(id(ANA), voice_info(id(GENERAL)));
    });
    assert_eq!(call(&desk, MIA_DM), Some(DmCall::Live));
    assert_eq!(call(&desk, GROUP), None);
    assert_eq!(call(&desk, GENERAL), None, "a server channel has none");
    desk.join(MIA_DM);
    assert_eq!(call(&desk, MIA_DM), Some(DmCall::Joined));
}

/// What each pane's strip shows.
fn strips(desk: &Desk) -> Vec<Vec<Content>> {
    let layout = &desk.model.chat.layout;
    layout
        .panes()
        .iter()
        .map(|pane| {
            pane.tabs
                .iter()
                .filter_map(|&tab| layout.tab(tab))
                .map(|tab| tab.content.clone())
                .collect()
        })
        .collect()
}

fn pane_at(desk: &Desk, at: usize) -> PaneId {
    desk.model.chat.layout.panes()[at].id
}

fn pin(desk: &mut Desk, content: &Content) {
    let tab = desk.tab_of(content);
    desk.tab(TabAction::Pin(tab));
}

/// Moves a tab into a second pane on the right and leaves the keyboard on the left.
fn split_off(desk: &mut Desk, content: &Content) {
    let tab = desk.tab_of(content);
    desk.tab(TabAction::Split {
        tab,
        side: Side::Right,
    });
    desk.tab(TabAction::FocusPane(pane_at(desk, 0)));
}

/// `#general` on the left, which has the keyboard, and on the right `#games` in front.
fn two_panes() -> Desk {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    pin(&mut desk, &chat_of(GENERAL));
    desk.open(GAMES);
    pin(&mut desk, &chat_of(GAMES));
    split_off(&mut desk, &chat_of(GAMES));
    assert_eq!(desk.pane(), pane_at(&desk, 0));
    desk
}

#[test]
fn a_chat_of_the_active_pane_is_brought_forward_in_that_pane() {
    let mut desk = two_panes();
    let layout = desk.model.chat.layout.clone();
    desk.open(GENERAL);
    assert_eq!(desk.model.chat.layout, layout, "it is in front already");

    desk.tab(TabAction::OpenTraffic);
    desk.open(GENERAL);
    assert_eq!(desk.fronts(), [chat_of(GENERAL), chat_of(GAMES)]);
    assert_eq!(desk.pane(), pane_at(&desk, 0));
    assert_eq!(
        strips(&desk),
        [
            vec![chat_of(GENERAL), Content::ServerTraffic],
            vec![chat_of(GAMES)]
        ]
    );
}

#[test]
fn a_chat_in_front_of_the_other_pane_is_gone_to_and_not_opened_a_second_time() {
    let mut desk = two_panes();
    let before = strips(&desk);
    let out = desk.open(GAMES);
    assert!(out.changed.contains(Changed::TABS));
    assert_eq!(strips(&desk), before);
    assert_eq!(desk.fronts(), [chat_of(GENERAL), chat_of(GAMES)]);
    assert_eq!(desk.pane(), pane_at(&desk, 1));
}

#[test]
fn a_chat_behind_another_tab_of_the_other_pane_comes_forward_there() {
    let mut desk = two_panes();
    desk.tab(TabAction::FocusPane(pane_at(&desk, 1)));
    desk.tab(TabAction::OpenTraffic);
    desk.tab(TabAction::FocusPane(pane_at(&desk, 0)));
    assert_eq!(desk.fronts(), [chat_of(GENERAL), Content::ServerTraffic]);
    let before = strips(&desk);
    desk.open(GAMES);
    assert_eq!(strips(&desk), before);
    assert_eq!(desk.fronts(), [chat_of(GENERAL), chat_of(GAMES)]);
    assert_eq!(desk.pane(), pane_at(&desk, 1));
}

#[test]
fn a_preview_in_the_other_pane_is_gone_to_and_stays_a_preview() {
    let mut desk = two_panes();
    desk.tab(TabAction::FocusPane(pane_at(&desk, 1)));
    desk.open(MIA_DM);
    desk.tab(TabAction::FocusPane(pane_at(&desk, 0)));
    let before = strips(&desk);
    desk.open(MIA_DM);
    assert_eq!(strips(&desk), before);
    assert_eq!(desk.pane(), pane_at(&desk, 1));
    let preview = desk.tab_of(&chat_of(MIA_DM));
    let right = desk.model.chat.layout.active_pane().unwrap();
    assert_eq!(right.preview, Some(preview));
    // The pane that was left keeps what it had: the peek is the other pane's.
    assert_eq!(desk.fronts()[0], chat_of(GENERAL));
}

#[test]
fn the_calls_own_chat_tab_in_the_other_pane_is_gone_to() {
    let mut desk = Desk::connected();
    desk.join(GENERAL);
    desk.open(GAMES);
    pin(&mut desk, &chat_of(GAMES));
    split_off(&mut desk, &chat_of(GAMES));
    desk.tab(TabAction::FocusPane(pane_at(&desk, 1)));
    let before = strips(&desk);
    desk.open(GENERAL);
    assert_eq!(strips(&desk), before);
    assert_eq!(desk.pane(), pane_at(&desk, 0));
    assert_eq!(desk.fronts(), [chat_of(GENERAL), chat_of(GAMES)]);
}

/// `#general` on the left, which has the keyboard, and the direct chat with Mia on the right.
fn beside_the_dm() -> Desk {
    let mut desk = Desk::connected();
    desk.open(GENERAL);
    pin(&mut desk, &chat_of(GENERAL));
    desk.open(MIA_DM);
    pin(&mut desk, &chat_of(MIA_DM));
    split_off(&mut desk, &chat_of(MIA_DM));
    desk
}

#[test]
fn a_direct_chats_row_a_message_to_a_person_and_the_bell_go_to_the_other_pane() {
    let ways: [&dyn Fn(&mut Desk); 3] = [
        &|desk| {
            desk.act(Action::SelectDm(id(MIA_DM)));
        },
        &|desk| {
            desk.act(Action::OpenDirect(id(MIA)));
        },
        &|desk| {
            desk.arrives(mentioning_us(GENERAL, 10, MIA));
            desk.tab(TabAction::FocusPane(pane_at(desk, 1)));
            desk.act(Action::OpenMenu(OpenMenu::Bell));
            let notice = desk.model.chat.bell.entries()[0].id;
            desk.act(Action::Desk(DeskAction::OpenNotice(notice)));
        },
    ];
    for (at, way) in ways.iter().enumerate() {
        let mut desk = beside_the_dm();
        let before = strips(&desk);
        way(&mut desk);
        assert_eq!(strips(&desk), before, "way {at}");
        // The bell's notice is about `#general`, which is on the left.
        let there = if at == 2 { 0 } else { 1 };
        assert_eq!(desk.pane(), pane_at(&desk, there), "way {at}");
    }
}

#[test]
fn an_alert_of_the_inbox_goes_to_the_chat_behind_a_tab_of_the_other_pane() {
    let mut desk = beside_the_dm();
    desk.tab(TabAction::FocusPane(pane_at(&desk, 1)));
    desk.tab(TabAction::OpenTraffic);
    desk.tab(TabAction::FocusPane(pane_at(&desk, 0)));
    desk.arrives(message(MIA_DM, 11, MIA));
    desk.act(Action::OpenMenu(OpenMenu::Inbox));
    let before = strips(&desk);
    let alert = desk.model.chat.inbox.alerts()[0].id;
    desk.act(Action::Desk(DeskAction::OpenAlert(alert)));
    assert_eq!(strips(&desk), before);
    assert_eq!(desk.fronts(), [chat_of(GENERAL), chat_of(MIA_DM)]);
    assert_eq!(desk.pane(), pane_at(&desk, 1));
}

#[test]
fn only_an_open_that_takes_the_keyboard_to_another_pane_counts_as_a_move_of_it() {
    let mut desk = two_panes();
    let moves = |desk: &Desk| desk.model.chat.layout.keyboard_moves();
    let start = moves(&desk);
    desk.open(GENERAL);
    desk.tab(TabAction::FocusPane(pane_at(&desk, 1)));
    desk.tab(TabAction::FocusPane(pane_at(&desk, 0)));
    assert_eq!(moves(&desk), start, "in this pane, and by presses");
    desk.open(GAMES);
    assert_eq!(moves(&desk), start + 1);
    desk.open(GAMES);
    assert_eq!(moves(&desk), start + 1, "the keyboard is there");
}

/// Opens something in the right pane, then asks for it again from the left.
fn asked_for_again_from_the_other_pane(open: TabAction) {
    let mut desk = two_panes();
    desk.tab(TabAction::FocusPane(pane_at(&desk, 1)));
    desk.tab(open.clone());
    desk.tab(TabAction::FocusPane(pane_at(&desk, 0)));
    let before = strips(&desk);
    let moves = desk.model.chat.layout.keyboard_moves();
    desk.tab(open);
    assert_eq!(strips(&desk), before);
    assert_eq!(desk.pane(), pane_at(&desk, 1));
    assert_eq!(desk.model.chat.layout.keyboard_moves(), moves + 1);
}

#[test]
fn the_files_of_a_channel_the_other_pane_has_are_gone_to() {
    asked_for_again_from_the_other_pane(TabAction::OpenFiles(id(GAMES)));
}

#[test]
fn a_profile_the_other_pane_has_is_gone_to() {
    asked_for_again_from_the_other_pane(TabAction::OpenProfile(id(MIA)));
}

#[test]
fn the_servers_traffic_the_other_pane_has_is_gone_to() {
    asked_for_again_from_the_other_pane(TabAction::OpenTraffic);
}
