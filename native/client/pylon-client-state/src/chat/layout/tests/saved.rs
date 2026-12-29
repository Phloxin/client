//! What is saved and what comes back.

use serde_json::json;

use super::*;

#[test]
fn to_saved_keeps_pinned_tabs_the_saved_active_index_and_the_split() {
    let mut layout = joined(with_pinned(&["a", "b"]), "v", None);
    layout.activate(id_of(&layout, &chat("a")));
    layout.set_split_ratio(0.6);
    assert_eq!(
        layout.to_saved(),
        SavedLayout {
            panes: vec![SavedPane {
                tabs: vec![Some(chat("a")), Some(chat("b"))],
                active: Some(0),
            }],
            split_direction: SplitDirection::Row,
            split_ratio: 0.6,
        }
    );
    // An active preview or group tab is not saved, so nothing is marked active.
    let mut peeking = layout.clone();
    open(&mut peeking, profile("u1"));
    assert_eq!(peeking.to_saved().panes[0].active, None);
    let watching = joined(layout, "v", Some(GroupTab::Streams));
    assert_eq!(watching.to_saved().panes[0].active, None);
    assert!(Layout::new().to_saved().panes.is_empty());
}

#[test]
fn restore_brings_pinned_tabs_back_per_pane_on_their_saved_active_tab() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    layout.split_with(id_of(&layout, &chat("c")), Side::Bottom);
    layout.activate(id_of(&layout, &chat("b")));
    layout.set_split_ratio(0.3);
    let saved = layout.to_saved();
    let text = serde_json::to_string(&saved).unwrap();
    assert_eq!(serde_json::from_str::<SavedLayout>(&text).unwrap(), saved);
    let mut restored = Layout::new();
    restored.restore(&saved);
    assert_view(&restored, &[&["chat:a^", "chat:b^*"], &["chat:c^*"]]);
    assert_eq!(restored.split_direction(), SplitDirection::Column);
    assert_eq!(restored.split_ratio(), 0.3);
    assert_eq!(restored.active_pane_id(), restored.panes()[0].id);
    assert_eq!(restored.to_saved(), saved);
    // Fresh ids keep coming after the restored ones.
    open(&mut restored, chat("d"));
    assert_eq!(restored.tabs.len(), 4);
}

#[test]
fn restore_drops_invalid_streams_and_duplicate_entries_and_empty_and_extra_panes() {
    let mut layout = Layout::new();
    layout.restore(&read(json!({
        "panes": [
            {
                "tabs": [
                    written("chat", "a"),
                    written("chat", "a"),
                    written("streams", "v"),
                    written("files", "a"),
                ],
                // The saved active entry was a duplicate: land on the first tab.
                "active": 1
            },
            {
                "tabs": [
                    null,
                    "x",
                    { "kind": "nope" },
                    { "kind": "channel-details" },
                    written("profile", "u1"),
                    { "kind": "server-traffic" },
                    { "kind": "server-traffic", "ref": null },
                ],
                "active": 9
            },
            "junk",
            [written("chat", "y")],
            { "tabs": [written("chat", "q")] },
            { "tabs": [written("chat", "z")] },
        ],
        "splitDirection": "diagonal",
        "splitRatio": 2
    })));
    assert_view(
        &layout,
        &[
            &["chat:a^*", "files:a^"],
            &["profile:u1^*", "server-traffic:^"],
        ],
    );
    assert_eq!(layout.split_direction(), SplitDirection::Row);
    assert_eq!(layout.split_ratio(), 0.75);
}

#[test]
fn restoring_nothing_usable_gives_a_fresh_layout() {
    for value in [
        json!(null),
        json!("x"),
        json!(7),
        json!([1, 2, 3]),
        json!({}),
        json!({ "version": 1, "tabs": [] }),
        json!({ "panes": "x", "splitDirection": 3, "splitRatio": "half" }),
        json!({ "panes": [{ "tabs": [] }, null] }),
        json!({ "panes": [{ "tabs": "x" }, { "active": 0 }] }),
        json!({ "panes": [{ "tabs": [{ "kind": "chat" }, { "kind": "chat", "ref": "abc" }] }] }),
    ] {
        let mut layout = Layout::new();
        layout.restore(&read(value.clone()));
        assert_view(&layout, &[&["server-traffic:~*"]]);
        assert_eq!(layout.split_ratio(), 0.5, "{value}");
    }
}

#[test]
fn text_that_is_no_saved_layout_at_all_is_an_error_and_the_default_is_a_fresh_one() {
    for text in ["", "{\"panes\":[", "not json", "\u{0}"] {
        assert!(serde_json::from_str::<SavedLayout>(text).is_err());
        assert!(serde_json::from_str::<SavedLayouts>(text).is_err());
    }
    let deep = "[".repeat(100_000);
    assert!(serde_json::from_str::<SavedLayout>(&deep).is_err());
    let mut layout = Layout::new();
    layout.restore(&SavedLayout::default());
    assert_eq!(layout, Layout::new());
}

#[test]
fn each_server_keeps_its_own_layout_and_a_broken_one_spoils_no_other() {
    let layouts: SavedLayouts = serde_json::from_value(json!({
        "one.example": {
            "panes": [{ "tabs": [written("chat", "a")], "active": 0 }],
            "splitDirection": "column",
            "splitRatio": 0.4
        },
        "two.example": "broken"
    }))
    .unwrap();
    assert_eq!(layouts["one.example"].panes.len(), 1);
    assert_eq!(layouts["two.example"], SavedLayout::default());
    let text = serde_json::to_string(&layouts).unwrap();
    assert_eq!(
        serde_json::from_str::<SavedLayouts>(&text).unwrap(),
        layouts
    );
}

#[test]
fn restore_installs_a_live_connected_group_on_top() {
    let mut layout = joined(Layout::new(), "v", None);
    layout.restore(&read(json!({
        "panes": [{
            "tabs": [written("chat", "v"), written("files", "v")],
            "active": 0
        }]
    })));
    assert_view(&layout, &[&["chat:v^*", "streams:v^", "files:v^"]]);
    assert_eq!(layout.connected().unwrap().channel, id("v"));
    assert!(layout.connected().unwrap().restore_pinned);
}

#[test]
fn the_first_prune_after_a_restore_lands_a_pane_on_its_first_remaining_tab() {
    let saved = read(json!({
        "panes": [{
            "tabs": [written("chat", "a"), written("chat", "b"), written("chat", "c")],
            "active": 1
        }]
    }));
    let mut restored = Layout::new();
    restored.restore(&saved);
    let gone = |content: &Content| *content == chat("b");
    let mut first = restored.clone();
    first.prune(gone, true);
    assert_view(&first, &[&["chat:a^*", "chat:c^"]]);
    // Later prunes hand over to a neighbour as usual.
    let mut later = restored.clone();
    later.prune(gone, false);
    assert_view(&later, &[&["chat:a^", "chat:c^*"]]);
    // A pane that kept its active tab is left alone, and the group is skipped.
    let mut kept = restored.clone();
    kept.prune(|content| *content == chat("c"), true);
    assert_view(&kept, &[&["chat:a^", "chat:b^*"]]);
    let mut with_group = joined(restored.clone(), "v", None);
    with_group.prune(gone, true);
    assert_view(
        &with_group,
        &[&["chat:v^", "streams:v^", "chat:a^*", "chat:c^"]],
    );
    let mut only_group = Layout::new();
    open(&mut only_group, chat("b"));
    let mut only_group = joined(only_group, "w", None);
    only_group.prune(gone, true);
    assert_view(&only_group, &[&["chat:w^*", "streams:w^"]]);
    let mut emptied = restored;
    emptied.prune(|_| true, true);
    assert_view(&emptied, &[&["server-traffic:~*"]]);
}

#[test]
fn reset_returns_a_fresh_layout() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    assert!(layout.reset());
    assert_eq!(layout, Layout::new());
    assert!(!layout.reset());
}
