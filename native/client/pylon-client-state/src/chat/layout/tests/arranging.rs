//! Activating, moving, splitting, the two panes and the divider.

use super::*;

#[test]
fn activate_selects_the_tab_and_its_pane_and_repeats_and_unknown_ids_do_nothing() {
    let mut layout = with_pinned(&["a", "b"]);
    let a = id_of(&layout, &chat("a"));
    layout.activate(a);
    assert_eq!(active(&layout), chat("a"));
    assert_unchanged(&layout, |l| l.activate(a));
    assert_unchanged(&layout, |l| l.activate(TabId(999)));
}

#[test]
fn move_reorders_within_a_pane_and_activates_the_moved_tab() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    let pane = layout.panes()[0].id;
    layout.move_tab(id_of(&layout, &chat("a")), pane, 2);
    assert_view(&layout, &[&["chat:b^", "chat:c^", "chat:a^*"]]);
    layout.move_tab(id_of(&layout, &chat("c")), pane, 0);
    assert_view(&layout, &[&["chat:c^*", "chat:b^", "chat:a^"]]);
    // Dropped where it already is: only activated.
    layout.move_tab(id_of(&layout, &chat("b")), pane, 1);
    assert_view(&layout, &[&["chat:c^", "chat:b^*", "chat:a^"]]);
}

#[test]
fn move_keeps_the_connected_group_as_the_leading_segment() {
    let mut layout = joined(with_pinned(&["a", "b"]), "v", Some(GroupTab::Chat));
    let pane = layout.panes()[0].id;
    layout.move_tab(id_of(&layout, &chat("b")), pane, 0);
    assert_view(
        &layout,
        &[&["chat:v^", "streams:v^", "chat:b^*", "chat:a^"]],
    );
    layout.move_tab(layout.connected().unwrap().chat, pane, 9);
    assert_view(
        &layout,
        &[&["chat:v^*", "streams:v^", "chat:b^", "chat:a^"]],
    );
}

#[test]
fn reordering_a_pane_without_group_tabs_works_while_connected() {
    let mut layout = joined(with_pinned(&["a", "b", "c"]), "v", Some(GroupTab::Chat));
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    let right = layout.panes()[1].id;
    layout.move_tab(id_of(&layout, &chat("c")), right, 1);
    layout.move_tab(id_of(&layout, &chat("c")), right, 0);
    assert_view(
        &layout,
        &[
            &["chat:v^*", "streams:v^", "chat:a^"],
            &["chat:c^*", "chat:b^"],
        ],
    );
}

#[test]
fn move_ignores_unknown_tabs_and_panes() {
    let layout = with_pinned(&["a"]);
    let pane = layout.panes()[0].id;
    assert_unchanged(&layout, |l| l.move_tab(TabId(999), pane, 0));
    assert_unchanged(&layout, |l| {
        l.move_tab(id_of(l, &chat("a")), PaneId(999), 0)
    });
}

#[test]
fn can_split_needs_a_single_pane_and_a_tab_that_is_not_its_last() {
    let lone = with_pinned(&["a"]);
    assert!(!lone.can_split(id_of(&lone, &chat("a"))));
    let mut two = with_pinned(&["a", "b"]);
    assert!(two.can_split(id_of(&two, &chat("b"))));
    assert!(!two.can_split(TabId(999)));
    two.split_with(id_of(&two, &chat("b")), Side::Right);
    assert!(!two.can_split(id_of(&two, &chat("a"))));
}

#[test]
fn move_order_previews_the_order_a_move_produces_group_segment_included() {
    let mut layout = joined(with_pinned(&["a", "b", "c"]), "v", Some(GroupTab::Chat));
    let pane = layout.panes()[0].id;
    let c = id_of(&layout, &chat("c"));
    let order = layout.move_order(c, pane, 0);
    assert_eq!(
        keys(&layout, &order),
        ["chat:v", "streams:v", "chat:c", "chat:a", "chat:b"]
    );
    let mut moved = layout.clone();
    moved.move_tab(c, pane, 0);
    assert_eq!(order, moved.panes()[0].tabs);
    // A group tab stays inside the group segment of its pane.
    let streams_tab = layout.connected().unwrap().streams;
    assert_eq!(
        layout.move_order(streams_tab, pane, 9),
        layout.panes()[0].tabs
    );
    layout.split_with(c, Side::Right);
    let right = layout.panes()[1].id;
    let a = id_of(&layout, &chat("a"));
    assert_eq!(
        keys(&layout, &layout.move_order(a, right, 0)),
        ["chat:a", "chat:c"]
    );
    // Past the end appends, as a drop on a pane's body does.
    assert_eq!(
        keys(&layout, &layout.move_order(a, right, usize::MAX)),
        ["chat:c", "chat:a"]
    );
    let mut appended = layout.clone();
    appended.move_tab(a, right, usize::MAX);
    assert_view(
        &appended,
        &[
            &["chat:v^*", "streams:v^", "chat:b^"],
            &["chat:c^", "chat:a^*"],
        ],
    );
    assert_eq!(
        keys(&layout, &layout.move_order(streams_tab, right, 1)),
        ["streams:v", "chat:c"]
    );
    assert!(layout.move_order(a, PaneId(999), 0).is_empty());
}

#[test]
fn split_fits_needs_room_for_two_minimum_panes_in_the_split_direction() {
    let width = 2.0 * MIN_PANE_WIDTH;
    let height = 2.0 * MIN_PANE_HEIGHT;
    for side in [Side::Left, Side::Right] {
        assert!(split_fits(side, width, 0.0));
        assert!(!split_fits(side, width - 1.0, 9999.0));
    }
    for side in [Side::Top, Side::Bottom] {
        assert!(split_fits(side, 0.0, height));
        assert!(!split_fits(side, 9999.0, height - 1.0));
    }
}

#[test]
fn split_right_puts_the_tab_in_a_new_pane_after_the_source_side_by_side() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    assert_view(&layout, &[&["chat:a^*"], &["chat:b^*"]]);
    assert_eq!(layout.split_direction(), SplitDirection::Row);
    assert_eq!(layout.active_pane_id(), layout.panes()[1].id);
    assert_eq!(active(&layout), chat("b"));
}

#[test]
fn split_left_top_and_bottom_choose_the_order_and_direction() {
    let base = with_pinned(&["a", "b"]);
    let b = id_of(&base, &chat("b"));
    let mut left = base.clone();
    left.split_with(b, Side::Left);
    assert_view(&left, &[&["chat:b^*"], &["chat:a^*"]]);
    assert_eq!(left.split_direction(), SplitDirection::Row);
    let mut top = base.clone();
    top.split_with(b, Side::Top);
    assert_view(&top, &[&["chat:b^*"], &["chat:a^*"]]);
    assert_eq!(top.split_direction(), SplitDirection::Column);
    let mut bottom = base.clone();
    bottom.split_with(b, Side::Bottom);
    assert_view(&bottom, &[&["chat:a^*"], &["chat:b^*"]]);
    assert_eq!(bottom.split_direction(), SplitDirection::Column);
}

#[test]
fn split_refuses_a_lone_tab_a_third_pane_and_unknown_tabs() {
    let lone = with_pinned(&["a"]);
    assert_unchanged(&lone, |l| l.split_with(id_of(l, &chat("a")), Side::Right));
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.split_with(id_of(&layout, &chat("c")), Side::Right);
    assert_unchanged(&layout, |l| {
        l.split_with(id_of(l, &chat("b")), Side::Bottom)
    });
    assert_unchanged(&lone, |l| l.split_with(TabId(999), Side::Right));
}

#[test]
fn a_preview_split_or_moved_into_another_pane_is_pinned_there() {
    let mut layout = with_pinned(&["a"]);
    open(&mut layout, chat("b"));
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    assert_view(&layout, &[&["chat:a^*"], &["chat:b^*"]]);
    assert_eq!(layout.panes()[0].preview, None);
}

#[test]
fn moving_across_panes_activates_in_the_destination_and_the_source_falls_to_a_neighbour() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.split_with(id_of(&layout, &chat("c")), Side::Right);
    let panes = pane_ids(&layout);
    let (left, right) = (panes[0], panes[1]);
    layout.activate(id_of(&layout, &chat("b")));
    layout.move_tab(id_of(&layout, &chat("b")), right, 0);
    assert_view(&layout, &[&["chat:a^*"], &["chat:b^*", "chat:c^"]]);
    assert_eq!(layout.active_pane_id(), right);
    // Moving the last tab out removes its pane.
    layout.move_tab(id_of(&layout, &chat("a")), right, 5);
    assert_view(&layout, &[&["chat:b^", "chat:c^", "chat:a^*"]]);
    assert_eq!(layout.active_pane_id(), right);
    assert!(layout.pane(left).is_none());
}

#[test]
fn moving_onto_content_the_destination_already_holds_keeps_that_copy() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    let panes = pane_ids(&layout);
    layout.open(chat("b"), Some(panes[0]), false);
    assert_view(&layout, &[&["chat:a^", "chat:b~*"], &["chat:b^*"]]);
    let kept = id_in(&layout, &chat("b"), 1);
    layout.move_tab(id_in(&layout, &chat("b"), 0), panes[1], 0);
    assert_view(&layout, &[&["chat:a^*"], &["chat:b^*"]]);
    assert_eq!(id_in(&layout, &chat("b"), 1), kept);
    assert_eq!(layout.active_pane_id(), panes[1]);
}

#[test]
fn the_streams_tab_can_move_to_the_other_pane_and_the_group_re_forms_when_it_returns() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    let streams_tab = layout.connected().unwrap().streams;
    layout.split_with(streams_tab, Side::Right);
    assert_view(&layout, &[&["chat:v^*", "chat:a^"], &["streams:v^*"]]);
    let panes = pane_ids(&layout);
    layout.move_tab(id_of(&layout, &chat("a")), panes[1], 0);
    // A group tab leads whichever pane it is in.
    assert_view(&layout, &[&["chat:v^*"], &["streams:v^", "chat:a^*"]]);
    layout.move_tab(streams_tab, panes[0], 0);
    assert_view(&layout, &[&["chat:v^", "streams:v^*"], &["chat:a^*"]]);
}

#[test]
fn a_group_tab_moved_onto_its_own_content_replaces_the_copy_there() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    layout.split_with(id_of(&layout, &chat("a")), Side::Right);
    let right = layout.panes()[1].id;
    layout.open(chat("v"), Some(right), false);
    let group = layout.connected().unwrap().chat;
    layout.move_tab(group, right, 3);
    assert_view(&layout, &[&["streams:v^*"], &["chat:v^*", "chat:a^"]]);
    assert_eq!(layout.connected().unwrap().chat, group);
    assert_eq!(layout.tab(group).unwrap().content, chat("v"));
}

#[test]
fn a_group_tab_moved_onto_a_pane_holding_only_its_copy_takes_that_pane() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    layout.split_with(id_of(&layout, &chat("a")), Side::Right);
    let right = layout.panes()[1].id;
    layout.open(chat("v"), Some(right), false);
    layout.close(id_of(&layout, &chat("a")));
    assert_view(&layout, &[&["chat:v^*", "streams:v^"], &["chat:v~*"]]);
    let group = layout.connected().unwrap().chat;
    layout.move_tab(group, right, 0);
    assert_view(&layout, &[&["streams:v^*"], &["chat:v^*"]]);
    assert_eq!(layout.panes()[1].id, right);
    assert_eq!(layout.panes()[1].tabs, [group]);
}

#[test]
fn close_pane_hands_group_tabs_over_in_place_of_the_remaining_panes_copy() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    layout.split_with(id_of(&layout, &chat("a")), Side::Right);
    let panes = pane_ids(&layout);
    layout.open(chat("v"), Some(panes[1]), false);
    assert_view(
        &layout,
        &[&["chat:v^*", "streams:v^"], &["chat:a^", "chat:v~*"]],
    );
    let mut closed = layout.clone();
    closed.close_pane(panes[0]);
    assert_view(&closed, &[&["chat:v^*", "streams:v^", "chat:a^"]]);
    assert_eq!(closed.tabs.len(), 3);
    // A copy that was neither active nor the preview just goes.
    layout.pin(id_in(&layout, &chat("v"), 1));
    layout.activate(id_of(&layout, &chat("a")));
    layout.close_pane(panes[0]);
    assert_view(&layout, &[&["chat:v^", "streams:v^", "chat:a^*"]]);
}

#[test]
fn set_split_ratio_clamps_to_its_bounds_and_ignores_non_numbers_and_repeats() {
    let mut layout = Layout::new();
    layout.set_split_ratio(0.9);
    assert_eq!(layout.split_ratio(), 0.75);
    layout.set_split_ratio(0.1);
    assert_eq!(layout.split_ratio(), 0.25);
    layout.set_split_ratio(0.4);
    assert_eq!(layout.split_ratio(), 0.4);
    assert_unchanged(&layout, |l| l.set_split_ratio(0.4));
    assert_unchanged(&layout, |l| l.set_split_ratio(f32::NAN));
    assert_unchanged(&layout, |l| l.set_split_ratio(f32::INFINITY));
}

#[test]
fn close_pane_drops_its_tabs_but_hands_connected_group_tabs_to_the_remaining_pane() {
    let mut layout = joined(with_pinned(&["a", "b"]), "v", Some(GroupTab::Chat));
    layout.split_with(layout.connected().unwrap().streams, Side::Right);
    let right = layout.panes()[1].id;
    layout.move_tab(id_of(&layout, &chat("b")), right, 1);
    let panes = pane_ids(&layout);
    layout.close_pane(panes[1]);
    assert_view(&layout, &[&["chat:v^*", "streams:v^", "chat:a^"]]);
    assert_eq!(layout.active_pane_id(), panes[0]);
    assert!(layout.tabs.values().all(|tab| tab.content != chat("b")));
    assert_unchanged(&layout, |l| l.close_pane(panes[0]));
    assert_unchanged(&layout, |l| l.close_pane(PaneId(999)));
}

#[test]
fn a_drop_splits_toward_the_nearest_edge_with_room_within_its_zone() {
    let (width, height) = (1000.0, 800.0);
    assert_eq!(edge_drop(10.0, 400.0, width, height), Some(Side::Left));
    assert_eq!(edge_drop(990.0, 400.0, width, height), Some(Side::Right));
    assert_eq!(edge_drop(500.0, 10.0, width, height), Some(Side::Top));
    assert_eq!(edge_drop(500.0, 790.0, width, height), Some(Side::Bottom));
    assert_eq!(edge_drop(500.0, 400.0, width, height), None);
    assert_eq!(edge_drop(249.0, 400.0, width, height), Some(Side::Left));
    assert_eq!(edge_drop(250.0, 400.0, width, height), None);
    assert_eq!(edge_drop(-1.0, 400.0, width, height), None);
    assert_eq!(edge_drop(10.0, 801.0, width, height), None);
    // Too narrow for two panes side by side: the left edge's nearness does not count.
    assert_eq!(edge_drop(10.0, 100.0, 600.0, height), Some(Side::Top));
    assert_eq!(edge_drop(10.0, 100.0, 600.0, 400.0), None);
}

#[test]
fn a_dragged_divider_keeps_the_bounds_and_both_panes_minimum() {
    assert_eq!(
        divider_ratio(500.0, 2000.0, SplitDirection::Row),
        Some(0.25)
    );
    assert_eq!(divider_ratio(0.0, 2000.0, SplitDirection::Row), Some(0.25));
    assert_eq!(
        divider_ratio(2000.0, 2000.0, SplitDirection::Row),
        Some(0.75)
    );
    assert_eq!(divider_ratio(0.0, 800.0, SplitDirection::Row), Some(0.4));
    assert_eq!(divider_ratio(800.0, 800.0, SplitDirection::Row), Some(0.6));
    assert_eq!(divider_ratio(0.0, 800.0, SplitDirection::Column), Some(0.3));
    assert_eq!(divider_ratio(300.0, 600.0, SplitDirection::Row), None);
    assert_eq!(divider_ratio(0.0, 0.0, SplitDirection::Row), None);
}

#[test]
fn active_pane_and_pane_of_find_panes_and_a_closed_out_pane_falls_back_to_home() {
    let mut layout = with_pinned(&["a"]);
    assert_eq!(layout.active_pane(), Some(&layout.panes()[0]));
    assert_eq!(
        layout.pane_of(id_of(&layout, &chat("a"))),
        Some(&layout.panes()[0])
    );
    assert_eq!(layout.pane_of(TabId(999)), None);
    layout.close(id_of(&layout, &chat("a")));
    assert_eq!(active(&layout), TRAFFIC);
}

#[test]
fn visible_channels_lists_only_what_the_panes_have_in_front() {
    let mut layout = pinned(joined(Layout::new(), "v", None), &["a", "b"]);
    let v = id("v");
    let seen = |layout: &Layout, joined: bool| -> Vec<String> {
        layout
            .visible_channels(joined.then_some(&v))
            .into_iter()
            .map(|channel| key(&Content::Chat(channel)))
            .collect()
    };
    // Background tabs of a and the joined channel do not count; b is in front.
    assert_eq!(seen(&layout, true), ["chat:b"]);
    layout.activate(id_of(&layout, &chat("a")));
    assert_eq!(seen(&layout, true), ["chat:a"]);
    // Chat of the joined channel counts only when it is not the joined one.
    layout.activate(layout.connected().unwrap().chat);
    assert!(seen(&layout, true).is_empty());
    assert_eq!(seen(&layout, false), ["chat:v"]);
    // Tabs that are not a channel's light nothing; the files of any channel count.
    open(&mut layout, profile("u1"));
    assert!(seen(&layout, true).is_empty());
    let mut own_files = layout.clone();
    open(&mut own_files, files("v"));
    assert_eq!(seen(&own_files, true), ["chat:v"]);
    let mut other_files = layout.clone();
    open(&mut other_files, files("c"));
    assert_eq!(seen(&other_files, true), ["chat:c"]);
    // One per pane: a split lights both.
    let mut layout = pinned(layout, &["d"]);
    layout.split_with(id_of(&layout, &chat("d")), Side::Right);
    assert_eq!(seen(&layout, true), ["chat:a", "chat:d"]);
}

#[test]
fn cycle_target_wraps_within_the_active_pane() {
    let home = Layout::new();
    assert_eq!(home.cycle_target(1), home.panes()[0].active);
    let mut layout = with_pinned(&["a", "b", "c"]);
    let tabs = layout.panes()[0].tabs.clone();
    assert_eq!(layout.cycle_target(1), Some(tabs[0]));
    assert_eq!(layout.cycle_target(-1), Some(tabs[1]));
    layout.activate(tabs[0]);
    assert_eq!(layout.cycle_target(-1), Some(tabs[2]));
}

#[test]
fn tab_at_picks_the_nth_tab_of_the_active_pane_and_last_tab_the_last() {
    let layout = with_pinned(&["a", "b", "c"]);
    let tabs = layout.panes()[0].tabs.clone();
    assert_eq!(layout.tab_at(0), Some(tabs[0]));
    assert_eq!(layout.last_tab(), Some(tabs[2]));
    assert_eq!(layout.tab_at(7), None);
    let home = Layout::new();
    assert_eq!(home.last_tab(), home.panes()[0].active);
}

#[test]
fn a_tabs_menu_offers_what_can_be_done_to_it() {
    use TabMenuItem::*;
    let mut layout = joined(with_pinned(&["a"]), "v", None);
    open(&mut layout, chat("b"));
    let (wide, high) = (1000.0, 800.0);
    let group = layout.connected().unwrap().chat;
    assert_eq!(
        layout.tab_menu(group, wide, high, |_| true),
        [CloseOthers, CloseToRight, SplitRight, SplitDown, LeaveCall]
    );
    let a = id_of(&layout, &chat("a"));
    assert_eq!(
        layout.tab_menu(a, wide, high, |_| true),
        [
            Unpin,
            Close,
            CloseOthers,
            CloseToRight,
            SplitRight,
            SplitDown
        ]
    );
    let b = id_of(&layout, &chat("b"));
    layout.close(a);
    assert_eq!(
        layout.tab_menu(b, 600.0, high, |_| true),
        [Pin, Close, CloseOthers, CloseToRight, Reopen, SplitDown]
    );
    assert_eq!(
        layout.tab_menu(b, 600.0, 400.0, |_| false),
        [Pin, Close, CloseOthers, CloseToRight]
    );
    let home = Layout::new();
    let tab = home.panes()[0].active.unwrap();
    assert_eq!(
        home.tab_menu(tab, wide, high, |_| true),
        [Pin, CloseOthers, CloseToRight]
    );
    assert!(home.tab_menu(TabId(999), wide, high, |_| true).is_empty());
}

#[test]
fn a_subject_exists_by_its_channel_or_its_client() {
    let channel = |channel: &pylon_call_api::ChannelId| *channel == id("a");
    let client = |client: &pylon_call_api::ClientId| *client == id("u1");
    for (content, expected) in [
        (chat("a"), true),
        (chat("u1"), false),
        (files("a"), true),
        (files("b"), false),
        (streams("a"), true),
        (profile("u1"), true),
        (profile("a"), false),
        (TRAFFIC, true),
    ] {
        assert_eq!(
            content.subject_exists(channel, client),
            expected,
            "{content}"
        );
    }
}
