//! The closed tabs and reopening them.

use serde_json::json;

use super::*;

#[test]
fn closing_pushes_the_tab_with_its_pane_and_index_and_reopen_restores_it_pinned_and_active() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    open(&mut layout, chat("d"));
    let pane = layout.panes()[0].id;
    layout.close(id_of(&layout, &chat("b")));
    layout.close(id_of(&layout, &chat("d")));
    assert_eq!(
        layout.closed(),
        [
            ClosedTab {
                content: chat("b"),
                pane,
                index: 1
            },
            ClosedTab {
                content: chat("d"),
                pane,
                index: 2
            },
        ]
    );
    // The closed preview comes back pinned.
    layout.activate(id_of(&layout, &chat("a")));
    layout.reopen(|_| true);
    assert_view(&layout, &[&["chat:a^", "chat:c^", "chat:d^*"]]);
    layout.reopen(|_| true);
    assert_view(&layout, &[&["chat:a^", "chat:b^*", "chat:c^", "chat:d^"]]);
    assert!(layout.closed().is_empty());
    assert_unchanged(&layout, |l| l.reopen(|_| true));
}

#[test]
fn close_others_and_close_to_the_right_push_in_strip_order_and_reopen_right_to_left() {
    let mut layout = joined(
        with_pinned(&["a", "b", "c", "d"]),
        "v",
        Some(GroupTab::Chat),
    );
    layout.close_others(id_of(&layout, &chat("b")));
    assert_view(&layout, &[&["chat:v^", "streams:v^", "chat:b^*"]]);
    assert_eq!(closed_of(&layout), ["chat:a@2", "chat:c@3", "chat:d@3"]);
    for _ in 0..3 {
        layout.reopen(|_| true);
    }
    assert_view(
        &layout,
        &[&[
            "chat:v^",
            "streams:v^",
            "chat:a^*",
            "chat:b^",
            "chat:c^",
            "chat:d^",
        ]],
    );
    layout.close_to_right(id_of(&layout, &chat("a")));
    assert_eq!(closed_of(&layout), ["chat:b@3", "chat:c@3", "chat:d@3"]);
    for _ in 0..3 {
        layout.reopen(|_| true);
    }
    assert_view(
        &layout,
        &[&[
            "chat:v^",
            "streams:v^",
            "chat:a^",
            "chat:b^*",
            "chat:c^",
            "chat:d^",
        ]],
    );
}

#[test]
fn pruning_a_replaced_or_displaced_preview_and_leaving_the_group_push_nothing() {
    let mut layout = with_pinned(&["a"]);
    // b is replaced in place by c, and c goes when a is unpinned.
    open(&mut layout, chat("b"));
    open(&mut layout, chat("c"));
    layout.unpin(id_of(&layout, &chat("a")));
    layout.pin(id_of(&layout, &chat("a")));
    open(&mut layout, chat("d"));
    layout.prune(|content| *content == chat("d"), false);
    let mut layout = joined(layout, "v", None);
    layout.set_connected(None, None);
    assert_view(&layout, &[&["chat:v~", "chat:a^*"]]);
    assert!(layout.closed().is_empty());
}

#[test]
fn the_closed_stack_keeps_the_most_recent_up_to_its_limit() {
    let names: Vec<String> = (0..MAX_CLOSED + 2).map(|i| format!("c{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut layout = with_pinned(&names);
    let last = names[names.len() - 1];
    layout.close_others(id_of(&layout, &chat(last)));
    assert_eq!(layout.closed().len(), MAX_CLOSED);
    assert_eq!(layout.closed()[0].content, chat("c1"));
    assert_eq!(
        layout.closed()[MAX_CLOSED - 1].content,
        chat(names[names.len() - 2])
    );
}

#[test]
fn the_closed_stack_is_never_saved_and_starts_over_on_reset_and_restore() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.close(id_of(&layout, &chat("a")));
    assert_eq!(layout.closed().len(), 1);
    let saved = serde_json::to_value(layout.to_saved()).unwrap();
    let mut fields: Vec<&String> = saved.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(fields, ["panes", "splitDirection", "splitRatio"]);
    let mut reset = layout.clone();
    reset.reset();
    assert!(reset.closed().is_empty());
    let mut restored = layout.clone();
    restored.restore(&layout.to_saved());
    assert!(restored.closed().is_empty());
}

#[test]
fn a_profile_tab_opens_pins_and_focuses_like_any_other_tab() {
    let mut layout = with_pinned(&["a"]);
    layout.open(profile("r1"), None, true);
    assert_view(&layout, &[&["chat:a^", "profile:r1^*"]]);
    layout.activate(id_of(&layout, &chat("a")));
    open(&mut layout, profile("r1"));
    assert_view(&layout, &[&["chat:a^", "profile:r1^*"]]);
}

#[test]
fn every_way_of_closing_remembers_each_tab_and_reopen_skips_the_refused_ones() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.open(profile("r1"), None, true);
    layout.open(profile("r2"), None, true);
    layout.close(id_of(&layout, &profile("r1")));
    assert_view(&layout, &[&["chat:a^", "chat:b^", "profile:r2^*"]]);
    assert_eq!(closed_of(&layout), ["profile:r1@2"]);
    layout.open(profile("r3"), None, true);
    layout.close_to_right(id_of(&layout, &chat("b")));
    assert_view(&layout, &[&["chat:a^", "chat:b^*"]]);
    assert_eq!(
        closed_of(&layout),
        ["profile:r1@2", "profile:r2@2", "profile:r3@2"]
    );
    layout.open(profile("r4"), None, true);
    layout.close_others(id_of(&layout, &chat("a")));
    assert_eq!(
        closed_of(&layout)[3..],
        ["chat:b@1".to_string(), "profile:r4@1".to_string()]
    );
    layout.reopen(|content| content.kind() == TabKind::Chat);
    assert_view(&layout, &[&["chat:a^", "chat:b^*"]]);
    assert_eq!(
        closed_of(&layout),
        ["profile:r1@2", "profile:r2@2", "profile:r3@2"]
    );
}

#[test]
fn a_preview_is_never_saved_and_a_kind_there_is_none_of_is_never_restored() {
    let mut layout = with_pinned(&["a"]);
    open(&mut layout, profile("r1"));
    assert_eq!(
        layout.to_saved().panes,
        [SavedPane {
            tabs: vec![Some(chat("a"))],
            active: None
        }]
    );
    let mut restored = Layout::new();
    restored.restore(&read(json!({
        "panes": [{
            "tabs": [written("activity", "r1"), written("chat", "a")],
            "active": 0
        }]
    })));
    assert_view(&restored, &[&["chat:a^*"]]);
}

#[test]
fn reopen_discards_every_entry_it_skips_reopening_nothing_when_none_is_left() {
    let mut layout = with_pinned(&["a", "b", "c", "d"]);
    for name in ["a", "b", "c"] {
        layout.close(id_of(&layout, &chat(name)));
    }
    layout.reopen(|content| *content != chat("c"));
    assert_view(&layout, &[&["chat:b^*", "chat:d^"]]);
    assert_eq!(closed_of(&layout), ["chat:a@0"]);
    let mut none = layout.clone();
    assert!(none.reopen(|_| false));
    assert_eq!(view(&none), view(&layout));
    assert!(none.closed().is_empty());
    // An empty stack: unchanged.
    assert_unchanged(&none, |l| l.reopen(|_| true));
}

#[test]
fn can_reopen_says_whether_some_closed_entry_still_exists() {
    let mut layout = with_pinned(&["a", "b"]);
    assert!(!layout.can_reopen(|_| true));
    layout.close(id_of(&layout, &chat("a")));
    assert!(layout.can_reopen(|_| true));
    assert!(layout.can_reopen(|content| *content == chat("a")));
    assert!(!layout.can_reopen(|_| false));
}

#[test]
fn reopening_content_that_is_open_again_activates_it_where_it_is() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.close(id_of(&layout, &chat("a")));
    open(&mut layout, chat("a"));
    // Switching to b closed the peek of a, so reopen brings it back pinned.
    layout.activate(id_of(&layout, &chat("b")));
    layout.reopen(|_| true);
    assert_view(&layout, &[&["chat:a^*", "chat:b^"]]);
    assert!(layout.closed().is_empty());
    // Open in the other pane: activated there, and that pane becomes active.
    let mut split = with_pinned(&["a", "b", "c"]);
    split.close(id_of(&split, &chat("a")));
    split.split_with(id_of(&split, &chat("c")), Side::Right);
    open(&mut split, chat("a"));
    split.activate(id_of(&split, &chat("b")));
    split.reopen(|_| true);
    assert_view(&split, &[&["chat:b^*"], &["chat:c^", "chat:a~*"]]);
    assert_eq!(split.active_pane_id(), split.panes()[1].id);
}

#[test]
fn reopen_keeps_clear_of_the_group_and_a_lost_pane_reopens_right_of_the_active_tab() {
    let mut layout = with_pinned(&["a", "b"]);
    layout.close(id_of(&layout, &chat("a")));
    let mut layout = joined(layout, "v", None);
    layout.reopen(|_| true);
    assert_view(
        &layout,
        &[&["chat:v^", "streams:v^", "chat:a^*", "chat:b^"]],
    );
    let mut lost = with_pinned(&["a", "b", "c"]);
    lost.split_with(id_of(&lost, &chat("c")), Side::Right);
    lost.close(id_of(&lost, &chat("c")));
    assert_eq!(lost.panes().len(), 1);
    let mut lost = joined(lost, "v", Some(GroupTab::Chat));
    lost.reopen(|_| true);
    assert_view(
        &lost,
        &[&["chat:v^", "streams:v^", "chat:c^*", "chat:a^", "chat:b^"]],
    );
}
