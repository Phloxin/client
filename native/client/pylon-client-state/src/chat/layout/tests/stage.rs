//! Which pane owns the video stage.

use super::*;

/// The stage's owner for a call in `channel`.
fn owner(
    layout: &Layout,
    channel: &str,
    direct: bool,
    expanded: bool,
    stage_only: bool,
) -> Option<StageOwner> {
    let channel = id(channel);
    layout.stage_owner(StageInput {
        call: Some(StageCall {
            channel: &channel,
            direct,
        }),
        call_bar_expanded: expanded,
        stage_only,
        popped_out: false,
    })
}

#[test]
fn no_call_has_no_stage() {
    let layout = joined(Layout::new(), "v", Some(GroupTab::Streams));
    for stage_only in [false, true] {
        let input = StageInput {
            call: None,
            call_bar_expanded: true,
            stage_only,
            popped_out: false,
        };
        assert_eq!(layout.stage_owner(input), None);
    }
}

#[test]
fn stage_fullscreen_takes_the_whole_window_whatever_the_panes_show() {
    for focus in [GroupTab::Chat, GroupTab::Streams] {
        let layout = joined(Layout::new(), "v", Some(focus));
        assert_eq!(
            owner(&layout, "v", true, true, true),
            Some(StageOwner::StageOnly)
        );
    }
}

#[test]
fn the_pane_with_streams_in_front_owns_the_stage() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Streams));
    let left = layout.panes()[0].id;
    assert_eq!(
        owner(&layout, "v", false, false, false),
        Some(StageOwner::Streams(left))
    );
    layout.split_with(layout.connected().unwrap().streams, Side::Right);
    let right = layout.panes()[1].id;
    // In the other pane, and whether or not that pane is the active one.
    layout.activate(id_of(&layout, &chat("a")));
    assert_eq!(
        owner(&layout, "v", false, false, false),
        Some(StageOwner::Streams(right))
    );
}

#[test]
fn a_direct_calls_expanded_bar_owns_the_stage_when_no_streams_tab_is_in_front() {
    let layout = joined(Layout::new(), "v", Some(GroupTab::Chat));
    let pane = layout.panes()[0].id;
    assert_eq!(
        owner(&layout, "v", true, true, false),
        Some(StageOwner::CallBar(pane))
    );
}

#[test]
fn a_streams_tab_in_front_beats_an_expanded_call_bar() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    layout.split_with(layout.connected().unwrap().streams, Side::Right);
    assert_eq!(
        layout.panes()[0].active,
        Some(layout.connected().unwrap().chat)
    );
    assert_eq!(
        owner(&layout, "v", true, true, false),
        Some(StageOwner::Streams(layout.panes()[1].id))
    );
}

#[test]
fn a_slim_bar_a_channel_that_is_not_direct_or_another_chat_in_front_has_no_stage() {
    let layout = joined(Layout::new(), "v", Some(GroupTab::Chat));
    assert_eq!(owner(&layout, "v", true, false, false), None);
    assert_eq!(owner(&layout, "v", false, true, false), None);
    let mut elsewhere = layout.clone();
    open(&mut elsewhere, chat("a"));
    assert_eq!(owner(&elsewhere, "v", true, true, false), None);
    let mut files_in_front = layout;
    open(&mut files_in_front, files("v"));
    assert_eq!(owner(&files_in_front, "v", true, true, false), None);
}

#[test]
fn with_the_calls_chat_in_front_in_both_panes_the_group_tabs_pane_owns_the_stage() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Chat));
    layout.split_with(id_of(&layout, &chat("a")), Side::Right);
    let panes = pane_ids(&layout);
    layout.open(chat("v"), Some(panes[1]), false);
    for _ in 0..2 {
        assert_eq!(
            owner(&layout, "v", true, true, false),
            Some(StageOwner::CallBar(panes[0]))
        );
        // Which pane is active makes no difference.
        layout.focus_pane(panes[0]);
    }
    // The same with the panes the other way round.
    let group = layout.connected().unwrap().chat;
    let mut swapped = layout.clone();
    swapped.open(files("v"), Some(panes[0]), true);
    swapped.move_tab(group, panes[1], 0);
    swapped.open(chat("v"), Some(panes[0]), true);
    assert_eq!(swapped.pane_of(group).unwrap().id, panes[1]);
    assert_eq!(
        owner(&swapped, "v", true, true, false),
        Some(StageOwner::CallBar(panes[1]))
    );
    // With the group's tab behind another, the copy in front has the stage.
    layout.open(files("v"), Some(panes[0]), false);
    assert_eq!(
        owner(&layout, "v", true, true, false),
        Some(StageOwner::CallBar(panes[1]))
    );
}

#[test]
fn popped_out_owns_the_stage_ahead_of_panes_call_bars_and_stage_only() {
    let channel = id("v");
    let layout = joined(Layout::new(), "v", Some(GroupTab::Streams));
    for stage_only in [false, true] {
        for expanded in [false, true] {
            for direct in [false, true] {
                let input = StageInput {
                    call: Some(StageCall {
                        channel: &channel,
                        direct,
                    }),
                    call_bar_expanded: expanded,
                    stage_only,
                    popped_out: true,
                };
                assert_eq!(layout.stage_owner(input), Some(StageOwner::PoppedOut));
            }
        }
    }
    let no_call = StageInput {
        call: None,
        call_bar_expanded: true,
        stage_only: false,
        popped_out: true,
    };
    assert_eq!(layout.stage_owner(no_call), None);
}
