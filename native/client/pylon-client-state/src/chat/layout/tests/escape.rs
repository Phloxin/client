//! The order in which Escape closes things: each test has its layer open together with every
//! layer under it.

use super::*;

const PREVIEW: TabId = TabId(7);

const ORDER: [EscapeStep; 13] = [
    EscapeStep::KeyCapture,
    EscapeStep::TabDrag,
    EscapeStep::Popup,
    EscapeStep::Dialog,
    EscapeStep::IncomingCall,
    EscapeStep::ActivityFullscreen,
    EscapeStep::StageOnly,
    EscapeStep::Theatre,
    EscapeStep::Settings,
    EscapeStep::ChatSearch,
    EscapeStep::Reply,
    EscapeStep::PreviewTab(PREVIEW),
    EscapeStep::FocusedStream,
];

fn set(open: &mut OpenLayers, step: EscapeStep) {
    match step {
        EscapeStep::ActivityFullscreen => open.activity_fullscreen = true,
        EscapeStep::KeyCapture => open.key_capture = true,
        EscapeStep::TabDrag => open.tab_drag = true,
        EscapeStep::Popup => open.popup = true,
        EscapeStep::Dialog => open.dialog = true,
        EscapeStep::IncomingCall => open.incoming_call = true,
        EscapeStep::StageOnly => open.stage_only = true,
        EscapeStep::Theatre => open.theatre = true,
        EscapeStep::Settings => open.settings = true,
        EscapeStep::ChatSearch => open.chat_search = true,
        EscapeStep::Reply => open.reply = true,
        EscapeStep::PreviewTab(tab) => open.preview_tab = Some(tab),
        EscapeStep::FocusedStream => open.focused_stream = true,
    }
}

#[track_caller]
fn closes_first(step: EscapeStep) {
    let mut open = OpenLayers::default();
    let from = ORDER.iter().position(|&s| s == step).unwrap();
    for &under in &ORDER[from..] {
        set(&mut open, under);
    }
    assert_eq!(escape_step(&open), Some(step));
    let mut alone = OpenLayers::default();
    set(&mut alone, step);
    assert_eq!(escape_step(&alone), Some(step));
}

#[test]
fn nothing_open_closes_nothing() {
    assert_eq!(escape_step(&OpenLayers::default()), None);
}

#[test]
fn key_capture_is_first() {
    closes_first(EscapeStep::KeyCapture);
}

#[test]
fn a_tab_drag_is_put_back_before_anything_is_closed() {
    closes_first(EscapeStep::TabDrag);
}

#[test]
fn a_menu_or_popover_closes_before_a_dialog() {
    closes_first(EscapeStep::Popup);
}

#[test]
fn a_dialog_or_viewer_closes_before_the_incoming_call() {
    closes_first(EscapeStep::Dialog);
}

#[test]
fn the_incoming_call_overlay_hides_before_anything_leaves_fullscreen() {
    closes_first(EscapeStep::IncomingCall);
}

#[test]
fn an_activity_leaves_fullscreen_before_anything_behind_it() {
    closes_first(EscapeStep::ActivityFullscreen);
}

#[test]
fn the_stage_leaves_fullscreen_before_anything_behind_it() {
    closes_first(EscapeStep::StageOnly);
}

#[test]
fn theatre_mode_ends_after_fullscreen_and_before_anything_behind_it() {
    closes_first(EscapeStep::Theatre);
}

#[test]
fn settings_close_before_the_chat_search() {
    closes_first(EscapeStep::Settings);
}

#[test]
fn the_chat_search_closes_before_the_reply() {
    closes_first(EscapeStep::ChatSearch);
}

#[test]
fn a_reply_is_dropped_before_the_preview_tab() {
    closes_first(EscapeStep::Reply);
}

#[test]
fn a_preview_tab_closes_before_a_focused_stream() {
    closes_first(EscapeStep::PreviewTab(PREVIEW));
}

#[test]
fn a_focused_stream_is_last() {
    closes_first(EscapeStep::FocusedStream);
}

#[test]
fn only_a_preview_that_can_close_is_offered_to_escape() {
    // A pinned tab and the home tab, though a preview, never close on Escape.
    assert_eq!(Layout::new().closable_preview(), None);
    assert_eq!(with_pinned(&["a"]).closable_preview(), None);
    let mut layout = with_pinned(&["a"]);
    open(&mut layout, chat("b"));
    assert_eq!(layout.closable_preview(), Some(id_of(&layout, &chat("b"))));
    // Only the active pane's front tab counts.
    layout.split_with(id_of(&layout, &chat("b")), Side::Right);
    let left = layout.panes()[0].id;
    layout.open(chat("c"), Some(left), false);
    layout.activate(id_of(&layout, &chat("b")));
    assert_eq!(layout.closable_preview(), None);
}

#[test]
fn the_active_pane_shows_the_stage_only_with_the_streams_tab_in_front() {
    let mut layout = joined(with_pinned(&["a"]), "v", Some(GroupTab::Streams));
    assert!(layout.active_shows_streams());
    layout.split_with(id_of(&layout, &chat("a")), Side::Right);
    assert!(!layout.active_shows_streams());
}
