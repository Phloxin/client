//! The tab of an activity, its strip and menus, and the menu of the composer's plus, in the whole
//! window over the states of the fixtures.

use std::time::Instant;

use gpui::{TestAppContext, point, px};
use pylon_client_state::{
    Action, ActivityAction, ClientModel, ConfirmAction, OpenMenu, TabAction,
    activities::HostWindow, chat::layout::Content,
};
use pylon_ui::widgets::MenuEntry;

use crate::{
    fixture::apply_fixture,
    views::{
        menus,
        test_window::{TestWindow, open},
    },
};

const NOW: u64 = 1_700_000_000_000;

fn model(preset: &str) -> ClientModel {
    let now = Instant::now();
    let mut model = ClientModel::new_at(now, NOW);
    apply_fixture(&mut model, preset, now, NOW).unwrap();
    model
}

fn window<'a>(preset: &str, cx: &'a mut TestAppContext) -> TestWindow<'a> {
    open(model(preset), cx)
}

/// The tab of a room, and what the strip calls it.
fn room_tab(window: &TestWindow) -> (Content, String) {
    let layout = window.layout();
    let panes = layout.panes().iter();
    let content = panes
        .flat_map(|pane| &pane.tabs)
        .filter_map(|&tab| Some(layout.tab(tab)?.content.clone()))
        .find(|content| matches!(content, Content::Activity(_)))
        .expect("the tab of a room");
    let name = window.tab_name(&content);
    (content, name)
}

#[gpui::test]
fn an_activity_has_its_place_under_the_bar(cx: &mut TestAppContext) {
    let mut window = window("activity-tab", cx);
    let view = window.bounds("activity-view").expect("the tab's body");
    let bar = window.bounds("activity-bar").expect("the bar");
    let slot = window
        .bounds("activity-slot")
        .expect("the activity's place");
    assert_eq!(bar.top(), view.top());
    assert_eq!((slot.top(), slot.bottom()), (bar.bottom(), view.bottom()));
    assert_eq!(slot.size.width, view.size.width);
    assert!(!window.shows("activity-banner") && !window.shows("activity-no-ui"));

    window.click("activity-end");
    let asked = window.model(|m| m.ui.confirm.as_ref().map(|asks| asks.action.clone()));
    assert!(matches!(asked, Some(ConfirmAction::EndActivity(_))));
}

#[gpui::test]
fn the_controls_of_a_player_take_none_of_its_height(cx: &mut TestAppContext) {
    let mut window = window("activity-tab-player", cx);
    let (view, slot) = (
        window.bounds("activity-view"),
        window.bounds("activity-slot"),
    );
    assert_eq!(view, slot);
    assert!(!window.shows("activity-controls-over") && !window.shows("activity-bar"));
    let middle = window.at("activity-slot");
    window
        .cx
        .simulate_mouse_move(middle, None, gpui::Modifiers::default());
    window.cx.run_until_parked();
    assert!(window.shows("activity-controls-over") && !window.shows("activity-bar"));
    window.click("activity-fullscreen");
    assert!(window.model(|m| m.activities.fullscreen(HostWindow::Main).is_some()));
}

#[gpui::test]
fn an_activity_without_a_ui_here_says_so(cx: &mut TestAppContext) {
    let mut window = window("activity-no-ui", cx);
    assert!(window.shows("activity-no-ui") && !window.shows("activity-slot"));
    // There is nothing to put in a window or to fill one with.
    window.click("activity-pop-out");
    window.click("activity-fullscreen");
    let idle = |m: &ClientModel| {
        m.activities.popouts().is_empty() && m.activities.fullscreen(HostWindow::Main).is_none()
    };
    assert!(window.model(idle));
}

#[gpui::test]
fn the_banner_keeps_the_pointer_from_the_activity_and_not_from_the_bar(cx: &mut TestAppContext) {
    for preset in ["activity-connecting", "activity-failed", "activity-empty"] {
        let mut window = window(preset, cx);
        let (banner, slot) = (
            window.bounds("activity-banner"),
            window.bounds("activity-slot"),
        );
        assert!(banner.is_some() && banner == slot, "{preset}");
        let over = preset != "activity-connecting";
        assert_eq!(window.shows("activity-end"), !over, "{preset}");
    }
}

#[gpui::test]
fn a_room_with_a_window_of_its_own_can_be_brought_back(cx: &mut TestAppContext) {
    let mut window = window("activity-tab", cx);
    window.click("activity-pop-out");
    assert_eq!(window.model(|m| m.activities.popouts().len()), 1);
    assert!(window.shows("activity-popped-out") && window.shows("activity-focus-window"));
    assert!(!window.shows("activity-slot") && !window.shows("activity-bar"));
    window.click("activity-bring-back");
    assert!(window.model(|m| m.activities.popouts().is_empty()));
    assert!(window.shows("activity-slot") && !window.shows("activity-popped-out"));
}

#[gpui::test]
fn a_tab_has_the_speaker_only_while_it_is_heard_and_not_seen(cx: &mut TestAppContext) {
    let mut window = window("activity-speaker", cx);
    let (content, tab) = room_tab(&window);
    let speaker = tab.replace("tab-", "tab-heard-");
    assert!(window.shows(&speaker));
    let id = window.tab_of(&content);
    window.tab(TabAction::Activate(id));
    assert!(window.shows("activity-view") && !window.shows(&speaker));
}

#[gpui::test]
fn only_who_may_end_a_room_finds_that_in_its_tabs_menu(cx: &mut TestAppContext) {
    for (preset, may) in [("activity-tab", true), ("activity-popped-out", false)] {
        let mut window = window(preset, cx);
        let (_, tab) = room_tab(&window);
        window.right_click(&tab);
        assert!(window.shows("context-menu"));
        assert_eq!(window.shows("end-activity"), may, "{preset}");
        if may {
            window.click("end-activity");
            assert!(window.model(|m| m.ui.confirm.is_some() && m.ui.open_menu.is_none()));
        }
    }
}

// ── The composer's plus ────────────────────────────────────────────────────

/// "Activities" of the menu: why it is off, and what is in it by id, with why that is off.
fn offered(m: &ClientModel) -> (Option<String>, Vec<(String, Option<String>)>) {
    let Some(OpenMenu::Attach(channel)) = &m.ui.open_menu else {
        panic!("the menu is not open");
    };
    let entry = menus::attach::activities(m, channel);
    let MenuEntry::Submenu { items, .. } = entry.plain() else {
        panic!("no submenu");
    };
    let why = |entry: &MenuEntry| entry.why_off().map(str::to_owned);
    let items = items.iter().filter_map(|item| match item.plain() {
        MenuEntry::Item { id, .. } => Some((id.clone(), why(item))),
        _ => None,
    });
    (why(&entry), items.collect())
}

#[gpui::test]
fn the_plus_offers_the_rooms_of_the_channel_and_what_can_be_started(cx: &mut TestAppContext) {
    let (off, items) = offered(&model("activity-menu"));
    assert_eq!(off, None);
    let ids: Vec<&str> = items.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids[..2], ["join-room-room-poker", "join-room-room-watch"]);
    assert_eq!(
        ids[4..6],
        ["start-activity-blackjack", "start-activity-chess"]
    );
    assert!(ids.len() == 14 && items.iter().all(|(_, off)| off.is_none()));

    let mut window = window("activity-menu", cx);
    let entry = window.at("activities");
    window
        .cx
        .simulate_mouse_move(entry, None, gpui::Modifiers::default());
    window.cx.run_until_parked();
    assert!(window.shows("context-submenu"));
    let (list, last) = (
        window.bounds("context-submenu").unwrap(),
        window.bounds("start-activity-whiteboard").unwrap(),
    );
    assert_eq!(list.size.height, px(420.0));
    assert!(last.top() > list.bottom(), "more than there is room for");
    // The keyboard brings what it is on into sight.
    window.keys("end");
    let last = window.bounds("start-activity-whiteboard").unwrap();
    assert!(last.bottom() <= list.bottom(), "{last:?} {list:?}");
    assert!(list.contains(&(last.origin + point(px(1.0), px(1.0)))));
}

#[test]
fn the_plus_says_why_there_are_no_activities() {
    let mut model = model("activity-unsupported");
    let now = Instant::now();
    let general = OpenMenu::Attach(
        match model.chat.layout.active_tab().unwrap().content.clone() {
            Content::Chat(channel) => channel,
            other => panic!("{other}"),
        },
    );
    let _ = model.act(Action::OpenMenu(general), now);
    let (off, _) = offered(&model);
    assert_eq!(
        off.as_deref(),
        Some("This server does not support activities")
    );
}

#[test]
fn who_may_not_start_activities_can_still_join_one() {
    let (off, items) = offered(&model("activity-forbidden"));
    assert_eq!(off, None);
    let (rooms, start) = items.split_at(4);
    assert!(rooms.iter().all(|(_, off)| off.is_none()));
    let why = Some("You can't start activities here");
    assert!(start.iter().all(|(_, off)| off.as_deref() == why));
}

#[gpui::test]
fn the_question_before_a_round_is_given_up_has_no_empty_heading(cx: &mut TestAppContext) {
    let mut window = window("activity-leave", cx);
    assert!(window.shows("confirm-ok"));
    window.click("confirm-cancel");
    assert!(window.model(|m| m.ui.confirm.is_none()));
    let (content, _) = room_tab(&window);
    window.act(Action::Activity(ActivityAction::AskEnd(match content {
        Content::Activity(room) => room,
        _ => unreachable!(),
    })));
    // We did not open this one.
    assert!(window.model(|m| m.ui.confirm.is_none()));
}

#[gpui::test]
fn ended_room_cannot_be_popped_out_or_fullscreened_and_keeps_its_metadata(cx: &mut TestAppContext) {
    let mut window = window("activity-empty", cx);
    assert!(window.shows("activity-banner"));
    assert!(!window.shows("activity-no-ui"));
    let (content, _) = room_tab(&window);
    let title = window.model(|m| m.tab_title(&content));
    assert!(!title.is_empty(), "ended room keeps its tab title");
    window.click("activity-pop-out");
    window.click("activity-fullscreen");
    assert!(window.model(|m| {
        m.activities.popouts().is_empty() && m.activities.fullscreen(HostWindow::Main).is_none()
    }));
}

#[test]
fn the_plus_shows_disabled_note_when_rooms_exist_but_catalogue_is_missing() {
    let mut m = model("activity-unsupported");
    let now = Instant::now();
    let channel = match m.chat.layout.active_tab().unwrap().content.clone() {
        Content::Chat(channel) => channel,
        other => panic!("{other}"),
    };
    let _ = m.chat_event(
        1,
        pylon_chat_api::ChatEvent::ActivitySupport(pylon_chat_api::ActivityProtocolSupport {
            activities: Some(vec![1]),
        }),
        now,
    );
    let _ = m.chat_event(
        1,
        pylon_chat_api::ChatEvent::ActivityRoomOpened(pylon_chat_api::ActivityRoom {
            id: pylon_activities_api::RoomId::new("room-open").unwrap(),
            channel_id: channel.clone(),
            activity_id: "chess".into(),
            creator: pylon_call_api::ClientId::from(1u64),
            clients: vec![pylon_call_api::ClientId::from(1u64)],
            opened_at: NOW,
            detail: None,
        }),
        now,
    );
    let _ = m.act(Action::OpenMenu(OpenMenu::Attach(channel)), now);
    let (off, items) = offered(&m);
    assert_eq!(off, None);
    let disabled_note = items
        .iter()
        .find(|(id, _)| id == "activities-start-disabled");
    assert!(
        disabled_note.is_some(),
        "expected disabled note row under Start an activity, got {items:?}"
    );
}
