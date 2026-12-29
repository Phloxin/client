//! The home tab, previews, pinning and what opening does.

use pylon_call_api::Snowflake;
use serde_json::json;

use super::*;

#[test]
fn a_new_layout_is_one_active_pane_on_its_home_tab_nothing_connected() {
    let layout = Layout::new();
    assert_eq!(layout.panes().len(), 1);
    assert_view(&layout, &[&["server-traffic:~*"]]);
    assert_eq!(layout.active_pane_id(), layout.panes()[0].id);
    assert_eq!(layout.connected(), None);
    assert_eq!(active(&layout), TRAFFIC);
    assert!(layout.is_home_tab(layout.panes()[0].active.unwrap()));
}

#[test]
fn the_home_tab_is_not_closed_and_goes_once_another_tab_takes_its_slot() {
    let layout = Layout::new();
    let home = layout.panes()[0].active.unwrap();
    assert_unchanged(&layout, |l| l.close(home));
    // It is the pane's preview, so the first channel opened takes that slot.
    let mut opened = layout.clone();
    open(&mut opened, chat("a"));
    assert_view(&opened, &[&["chat:a~*"]]);
    assert!(!opened.is_home_tab(opened.panes()[0].active.unwrap()));
    // Closing the last tab brings it back.
    opened.close(id_of(&opened, &chat("a")));
    assert_view(&opened, &[&["server-traffic:~*"]]);
    // A pinned traffic tab is the user's own, and stays beside other tabs.
    let mut kept = layout.clone();
    kept.pin(home);
    open(&mut kept, chat("a"));
    assert_view(&kept, &[&["server-traffic:^", "chat:a~*"]]);
}

#[test]
fn content_is_keyed_by_kind_and_subject_with_no_subject_as_empty() {
    assert_eq!(Content::Chat(Snowflake::from(7)).to_string(), "chat:7");
    assert_eq!(Content::ServerTraffic.to_string(), "server-traffic:");
}

#[test]
fn the_traffic_tab_opens_once_and_survives_a_restore() {
    let mut layout = Layout::new();
    open(&mut layout, TRAFFIC);
    assert_view(&layout, &[&["server-traffic:~*"]]);
    open(&mut layout, TRAFFIC);
    assert_view(&layout, &[&["server-traffic:~*"]]);
    let mut restored = Layout::new();
    restored.restore(&read(
        json!({ "panes": [{ "tabs": [{ "kind": "server-traffic" }] }] }),
    ));
    assert_view(&restored, &[&["server-traffic:^*"]]);
}

#[test]
fn open_puts_content_in_a_preview_tab_and_activates_it() {
    let mut layout = Layout::new();
    open(&mut layout, chat("a"));
    assert_view(&layout, &[&["chat:a~*"]]);
    assert_eq!(active(&layout), chat("a"));
}

#[test]
fn the_next_open_replaces_the_preview_in_place_keeping_its_id_and_slot() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.activate(id_of(&layout, &chat("a")));
    open(&mut layout, chat("c"));
    let preview = id_of(&layout, &chat("c"));
    assert_view(&layout, &[&["chat:a^", "chat:c~*", "chat:b^"]]);
    open(&mut layout, profile("u1"));
    assert_view(&layout, &[&["chat:a^", "profile:u1~*", "chat:b^"]]);
    assert_eq!(id_of(&layout, &profile("u1")), preview);
}

#[test]
fn opening_content_the_pane_already_holds_activates_that_tab_instead() {
    let mut layout = with_pinned(&["a"]);
    // Switching back to the pinned tab closes the peek.
    open(&mut layout, chat("b"));
    open(&mut layout, chat("a"));
    assert_view(&layout, &[&["chat:a^*"]]);
    open(&mut layout, chat("b"));
    assert_view(&layout, &[&["chat:a^", "chat:b~*"]]);
    // Already active: nothing changes.
    assert_unchanged(&layout, |l| open(l, chat("b")));
}

#[test]
fn after_a_pin_the_next_open_makes_a_fresh_preview_right_of_the_active_tab() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.activate(id_of(&layout, &chat("a")));
    open(&mut layout, chat("d"));
    assert_view(&layout, &[&["chat:a^", "chat:d~*", "chat:b^", "chat:c^"]]);
}

#[test]
fn open_with_pinned_pins_what_it_opened() {
    let mut layout = Layout::new();
    layout.open(chat("a"), None, true);
    assert_view(&layout, &[&["chat:a^*"]]);
    open(&mut layout, chat("b"));
    layout.open(chat("b"), None, true);
    assert_view(&layout, &[&["chat:a^", "chat:b^*"]]);
    // A preview of other content is replaced in place, then pinned.
    open(&mut layout, chat("c"));
    layout.open(files("a"), None, true);
    assert_view(&layout, &[&["chat:a^", "chat:b^", "files:a^*"]]);
}

#[test]
fn content_without_a_subject_dedupes_on_kind_alone() {
    let mut layout = Layout::new();
    open(&mut layout, TRAFFIC);
    layout.pin(id_of(&layout, &TRAFFIC));
    open(&mut layout, TRAFFIC);
    assert_view(&layout, &[&["server-traffic:^*"]]);
}

#[test]
fn the_same_content_is_one_tab_per_pane() {
    let mut layout = Layout::new();
    open(&mut layout, profile("u1"));
    open(&mut layout, profile("u1"));
    assert_view(&layout, &[&["profile:u1~*"]]);
    layout.pin(id_of(&layout, &profile("u1")));
    let mut layout = pinned(layout, &["a"]);
    layout.split_with(id_of(&layout, &chat("a")), Side::Right);
    let right = layout.active_pane_id();
    layout.open(profile("u1"), Some(right), false);
    assert_view(&layout, &[&["profile:u1^*"], &["chat:a^", "profile:u1~*"]]);
}

#[test]
fn open_ignores_an_unknown_pane_and_no_kind_has_an_unknown_name() {
    let mut layout = Layout::new();
    open(&mut layout, chat("a"));
    assert_unchanged(&layout, |l| l.open(chat("b"), Some(PaneId(999)), false));
    assert_eq!(TabKind::from_name("nope"), None);
}

#[test]
fn a_new_preview_never_lands_inside_the_connected_group() {
    let mut layout = joined(with_pinned(&["x"]), "v", Some(GroupTab::Chat));
    assert_eq!(active(&layout), chat("v"));
    open(&mut layout, chat("y"));
    assert_view(
        &layout,
        &[&["chat:v^", "streams:v^", "chat:y~*", "chat:x^"]],
    );
}

#[test]
fn opening_streams_focuses_the_group_tab_of_that_channel_and_nothing_else() {
    let mut plain = Layout::new();
    open(&mut plain, chat("a"));
    assert_unchanged(&plain, |l| open(l, streams("v")));
    let mut layout = joined(plain, "v", None);
    assert_unchanged(&layout, |l| open(l, streams("other")));
    open(&mut layout, streams("v"));
    assert_eq!(active(&layout), streams("v"));
}

#[test]
fn pin_clears_the_preview_slot_and_pinning_twice_or_a_missing_tab_does_nothing() {
    let mut layout = Layout::new();
    open(&mut layout, chat("a"));
    let tab = id_of(&layout, &chat("a"));
    layout.pin(tab);
    assert_view(&layout, &[&["chat:a^*"]]);
    assert_eq!(layout.panes()[0].preview, None);
    assert_unchanged(&layout, |l| l.pin(tab));
    assert_unchanged(&layout, |l| l.pin(TabId(999)));
}

#[test]
fn unpin_makes_the_tab_the_preview_closing_the_old_preview_first() {
    let mut layout = with_pinned(&["a", "b"]);
    open(&mut layout, chat("c"));
    layout.unpin(id_of(&layout, &chat("a")));
    // The old preview was in front, so its neighbour takes over.
    assert_view(&layout, &[&["chat:a~", "chat:b^*"]]);
    // With no other preview it just becomes the preview.
    layout.pin(id_of(&layout, &chat("a")));
    layout.unpin(id_of(&layout, &chat("b")));
    assert_view(&layout, &[&["chat:a^", "chat:b~*"]]);
}

#[test]
fn unpin_leaves_unpinned_missing_and_connected_group_tabs_alone() {
    let mut layout = Layout::new();
    open(&mut layout, chat("a"));
    assert_unchanged(&layout, |l| l.unpin(id_of(l, &chat("a"))));
    assert_unchanged(&layout, |l| l.unpin(TabId(999)));
    let layout = joined(layout, "v", None);
    let group = layout.connected().unwrap().chat;
    assert_unchanged(&layout, |l| l.unpin(group));
}

#[test]
fn closing_the_active_tab_activates_its_right_neighbour_else_its_left() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.activate(id_of(&layout, &chat("b")));
    layout.close(id_of(&layout, &chat("b")));
    assert_view(&layout, &[&["chat:a^", "chat:c^*"]]);
    layout.close(id_of(&layout, &chat("c")));
    assert_view(&layout, &[&["chat:a^*"]]);
    layout.close(id_of(&layout, &chat("a")));
    assert_view(&layout, &[&["server-traffic:~*"]]);
    assert_eq!(layout.tabs.len(), 1);
}

#[test]
fn closing_an_inactive_tab_keeps_the_active_one_and_closing_the_preview_frees_the_slot() {
    let mut layout = with_pinned(&["a"]);
    open(&mut layout, chat("b"));
    let peek = id_of(&layout, &chat("b"));
    layout.activate(id_of(&layout, &chat("a")));
    // The peek closed with the switch, so closing it again changes nothing.
    assert_unchanged(&layout, |l| l.close(peek));
    assert_view(&layout, &[&["chat:a^*"]]);
    assert_eq!(layout.panes()[0].preview, None);
}

#[test]
fn close_leaves_connected_group_tabs_and_unknown_ids_alone() {
    let layout = joined(Layout::new(), "v", None);
    let group = layout.connected().unwrap().clone();
    assert_unchanged(&layout, |l| l.close(group.chat));
    assert_unchanged(&layout, |l| l.close(group.streams));
    assert_unchanged(&layout, |l| l.close(TabId(999)));
}

#[test]
fn close_others_keeps_the_target_and_the_group_and_activates_the_target() {
    let mut layout = joined(with_pinned(&["a", "b"]), "v", Some(GroupTab::Chat));
    open(&mut layout, chat("c"));
    layout.close_others(id_of(&layout, &chat("a")));
    assert_view(&layout, &[&["chat:v^", "streams:v^", "chat:a^*"]]);
    assert_unchanged(&layout, |l| l.close_others(TabId(999)));
}

#[test]
fn close_to_the_right_drops_later_tabs_and_an_active_casualty_hands_over_to_the_target() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.close_to_right(id_of(&layout, &chat("a")));
    assert_view(&layout, &[&["chat:a^*"]]);
    // From inside the group, the group itself survives.
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    let group = layout.connected().unwrap().clone();
    layout.close_to_right(group.chat);
    assert_view(&layout, &[&["chat:v^*", "streams:v^"]]);
    assert_unchanged(&layout, |l| l.close_to_right(TabId(999)));
    // Nothing to the right: unchanged.
    assert_unchanged(&layout, |l| l.close_to_right(group.streams));
}

#[test]
fn a_press_in_the_other_pane_makes_it_the_active_one() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    let panes = pane_ids(&layout);
    assert_unchanged(&layout, |l| l.focus_pane(panes[1]));
    assert_unchanged(&layout, |l| l.focus_pane(PaneId(999)));
    assert!(layout.focus_pane(panes[0]));
    assert_eq!(layout.active_pane_id(), panes[0]);
    assert_eq!(active(&layout), chat("a"));
}

#[test]
fn a_chat_of_the_other_pane_is_gone_to_and_naming_a_pane_opens_a_second_copy() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    let left = layout.panes()[0].id;
    layout.focus_pane(left);
    open(&mut layout, chat("b"));
    assert_view(&layout, &[&["chat:a^*"], &["chat:b^*"]]);
    assert_eq!(layout.active_pane_id(), layout.panes()[1].id);
    layout.open(chat("b"), Some(left), false);
    assert_view(&layout, &[&["chat:a^", "chat:b~*"], &["chat:b^*"]]);
    // With a copy in each, the active pane's is the one that is meant.
    open(&mut layout, chat("b"));
    assert_eq!(layout.active_pane_id(), left);
}

#[test]
fn reopening_what_the_other_pane_has_counts_as_a_move_of_the_keyboard() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.close(id_of(&layout, &chat("a")));
    layout.split_with(id_of(&layout, &chat("c")), Side::Right);
    open(&mut layout, chat("a"));
    let left = layout.panes()[0].id;
    layout.focus_pane(left);
    let moves = layout.keyboard_moves();
    layout.reopen(|_| true);
    assert_eq!(layout.active_pane_id(), layout.panes()[1].id);
    assert_eq!(layout.keyboard_moves(), moves + 1);
}

#[test]
fn an_activity_opens_pinned_and_takes_the_previews_slot() {
    let mut layout = with_pinned(&["a"]);
    open(&mut layout, chat("b"));
    let room = Content::Activity(pylon_chat_api::RoomId::new("r1").unwrap());
    layout.open(room.clone(), None, false);
    let pane = &layout.panes()[0];
    assert_eq!((pane.tabs.len(), pane.preview), (2, None));
    assert!(
        layout
            .front_tab(pane)
            .is_some_and(|tab| tab.pinned && tab.content == room)
    );
    assert_eq!(room.to_string(), "activity:r1");
}
