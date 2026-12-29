//! The connected group, and pruning around it.

use super::*;

#[test]
fn prune_drops_matching_tabs_never_the_connected_group() {
    let mut layout = joined(with_pinned(&["a", "b"]), "v", Some(GroupTab::Chat));
    open(&mut layout, chat("c"));
    assert_unchanged(&layout, |l| l.prune(|_| false, false));
    layout.prune(|content| content.kind() == TabKind::Chat, false);
    assert_view(&layout, &[&["chat:v^", "streams:v^*"]]);
    assert_eq!(layout.tabs.len(), 2);
}

#[test]
fn pruning_every_tab_of_one_pane_removes_it_and_of_both_keeps_the_active_one_empty() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    let panes = pane_ids(&layout);
    let mut one = layout.clone();
    one.prune(|content| *content == chat("b"), false);
    assert_view(&one, &[&["chat:a^*"]]);
    assert_eq!(one.active_pane_id(), panes[0]);
    layout.prune(|_| true, false);
    assert_view(&layout, &[&["server-traffic:~*"]]);
    assert_eq!(layout.panes()[0].id, panes[1]);
    assert_eq!(layout.active_pane_id(), panes[1]);
}

#[test]
fn joining_installs_chat_and_streams_pinned_at_the_left_edge_without_moving_the_focus() {
    let layout = joined(with_pinned(&["a"]), "v", None);
    assert_view(&layout, &[&["chat:v^", "streams:v^", "chat:a^*"]]);
    assert_eq!(
        layout.connected(),
        Some(&Connected {
            channel: id("v"),
            chat: id_of(&layout, &chat("v")),
            streams: id_of(&layout, &streams("v")),
            restore_pinned: false,
        })
    );
    let group = layout.connected().unwrap();
    assert!(layout.is_group_tab(group.chat));
    assert!(layout.is_group_tab(group.streams));
    assert!(!layout.is_group_tab(id_of(&layout, &chat("a"))));
    assert!(!Layout::new().is_group_tab(TabId(1)));
}

#[test]
fn joining_from_the_home_tab_lands_on_chat_and_the_home_tab_goes() {
    assert_view(
        &joined(Layout::new(), "v", None),
        &[&["chat:v^*", "streams:v^"]],
    );
}

#[test]
fn a_peek_closes_when_another_tab_in_its_pane_takes_the_focus() {
    let mut layout = joined(with_pinned(&["a"]), "v", None);
    open(&mut layout, chat("b"));
    assert_view(
        &layout,
        &[&["chat:v^", "streams:v^", "chat:a^", "chat:b~*"]],
    );
    let group = layout.connected().unwrap().chat;
    layout.activate(group);
    assert_view(&layout, &[&["chat:v^*", "streams:v^", "chat:a^"]]);
    // A pinned peek stays.
    open(&mut layout, chat("b"));
    layout.pin(id_of(&layout, &chat("b")));
    layout.activate(group);
    assert_view(
        &layout,
        &[&["chat:v^*", "streams:v^", "chat:b^", "chat:a^"]],
    );
}

#[test]
fn joining_folds_the_active_preview_of_the_same_channel_and_lands_on_chat() {
    let mut layout = with_pinned(&["a"]);
    open(&mut layout, chat("v"));
    let preview = id_of(&layout, &chat("v"));
    let layout = joined(layout, "v", None);
    assert_view(&layout, &[&["chat:v^*", "streams:v^", "chat:a^"]]);
    assert_eq!(layout.connected().unwrap().chat, preview);
    assert!(!layout.connected().unwrap().restore_pinned);
    assert_eq!(layout.panes()[0].preview, None);
}

#[test]
fn joining_folds_an_inactive_pinned_tab_without_moving_the_focus() {
    let mut layout = with_pinned(&["a", "v"]);
    open(&mut layout, chat("p"));
    let layout = joined(layout, "v", None);
    assert_view(
        &layout,
        &[&["chat:v^", "streams:v^", "chat:a^", "chat:p~*"]],
    );
    assert!(layout.connected().unwrap().restore_pinned);
}

#[test]
fn focus_lands_the_join_or_an_existing_group_on_the_named_group_tab() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Streams));
    assert_view(&layout, &[&["chat:v^", "streams:v^*", "chat:a^"]]);
    assert_unchanged(&layout, |l| l.set_connected(Some(&id("v")), None));
    layout.set_connected(Some(&id("v")), Some(GroupTab::Chat));
    assert_eq!(active(&layout), chat("v"));
    let layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    assert_view(&layout, &[&["chat:v^*", "streams:v^", "chat:a^"]]);
}

#[test]
fn switching_channels_swaps_the_group_in_place_and_keeps_the_active_tab() {
    let layout = joined(with_pinned(&["a"]), "v", None);
    let before = layout.connected().unwrap().clone();
    let mut layout = joined(layout, "w", None);
    assert_view(&layout, &[&["chat:w^", "streams:w^", "chat:a^*"]]);
    assert_eq!(
        layout.connected(),
        Some(&Connected {
            channel: id("w"),
            restore_pinned: false,
            ..before
        })
    );
    layout.set_connected(Some(&id("x")), Some(GroupTab::Streams));
    assert_eq!(active(&layout), streams("x"));
}

#[test]
fn switching_folds_a_tab_of_the_new_channel_and_if_it_was_active_the_group_chat_takes_over() {
    let mut layout = joined(with_pinned(&["a"]), "v", None);
    open(&mut layout, chat("w"));
    let layout = joined(layout, "w", None);
    assert_view(&layout, &[&["chat:w^*", "streams:w^", "chat:a^"]]);
    // An inactive one folds without moving the focus, and remembers its pin.
    let mut layout = pinned(layout, &["x"]);
    layout.activate(id_of(&layout, &chat("a")));
    let layout = joined(layout, "x", None);
    assert_view(&layout, &[&["chat:x^", "streams:x^", "chat:a^*"]]);
    assert!(layout.connected().unwrap().restore_pinned);
}

#[test]
fn switching_away_from_a_channel_that_was_pinned_leaves_its_tab_pinned_after_the_group() {
    let layout = joined(with_pinned(&["a", "v"]), "v", None);
    assert!(layout.connected().unwrap().restore_pinned);
    let layout = joined(layout, "w", None);
    assert_view(
        &layout,
        &[&["chat:w^*", "streams:w^", "chat:v^", "chat:a^"]],
    );
    assert!(!layout.connected().unwrap().restore_pinned);
}

#[test]
fn leaving_drops_streams_and_an_unpinned_chat_stays_as_the_preview_replacing_the_old_one() {
    let mut layout = joined(with_pinned(&["a"]), "v", None);
    open(&mut layout, chat("p"));
    layout.activate(id_of(&layout, &chat("a")));
    layout.set_connected(None, None);
    assert_view(&layout, &[&["chat:v~", "chat:a^*"]]);
    assert_eq!(layout.connected(), None);
    assert!(!layout.is_group_tab(id_of(&layout, &chat("v"))));
    assert_unchanged(&layout, |l| l.set_connected(None, None));
}

#[test]
fn leaving_keeps_a_chat_that_was_pinned_before_the_join_pinned() {
    let mut layout = with_pinned(&["v", "a"]);
    open(&mut layout, chat("p"));
    let mut layout = joined(layout, "v", None);
    layout.set_connected(None, None);
    assert_view(&layout, &[&["chat:v^", "chat:a^", "chat:p~*"]]);
}

#[test]
fn leaving_from_the_streams_tab_lands_on_the_tab_after_the_group_else_on_chat() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Streams));
    layout.set_connected(None, None);
    assert_view(&layout, &[&["chat:v~", "chat:a^*"]]);
    let mut layout = joined(Layout::new(), "v", Some(GroupTab::Streams));
    layout.set_connected(None, None);
    assert_view(&layout, &[&["chat:v~*"]]);
}
