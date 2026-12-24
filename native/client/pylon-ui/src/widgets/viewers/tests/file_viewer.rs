use gpui::{
    Context, Entity, FocusHandle, IntoElement, Render, TestAppContext, Window, div, prelude::*,
    size,
};

use super::super::*;
use super::*;

struct Host {
    behind: FocusHandle,
    viewer: Option<Entity<FileViewer>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(div().track_focus(&self.behind).size(px(20.0)))
            .children(self.viewer.clone())
    }
}

type Open<'a> = (
    Entity<Host>,
    Entity<FileViewer>,
    Heard<FileViewerEvent>,
    &'a mut VisualTestContext,
);

/// A viewer over a window of 1000 x 800, whose panel is 900 wide.
fn open<'a>(cx: &'a mut TestAppContext, name: &'static str, kind: FileKind) -> Open<'a> {
    let heard = Heard::default();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let behind = cx.focus_handle();
        window.focus(&behind, cx);
        Host {
            behind,
            viewer: None,
        }
    });
    cx.simulate_resize(size(px(1000.0), px(800.0)));
    let events = heard.clone();
    let viewer = cx.update(|window, cx| {
        window.activate_window();
        let viewer = cx.new(|cx| {
            FileViewer::new(name, Some(1234), kind, window, cx)
                .on_event(move |event, _, _| events.borrow_mut().push(*event))
                .preview(|_, _| {
                    div()
                        .debug_selector(|| "supplied".into())
                        .h(px(2000.0))
                        .child("drawn by the owner")
                        .into_any_element()
                })
        });
        host.update(cx, |host, cx| {
            host.viewer = Some(viewer.clone());
            cx.notify();
        });
        viewer
    });
    cx.run_until_parked();
    (host, viewer, heard, cx)
}

fn fill(viewer: &Entity<FileViewer>, cx: &mut VisualTestContext, text: &str, truncated: bool) {
    let text = text.to_owned().into();
    viewer.update(cx, |viewer, cx| {
        viewer.set_contents(FileContents::Ready { text, truncated }, cx);
    });
    cx.run_until_parked();
}

fn code(lines: usize) -> String {
    (0..lines)
        .map(|line| format!("let line_{line} = {line};\n"))
        .collect()
}

#[gpui::test]
fn it_says_that_a_file_is_loading_cannot_be_loaded_or_is_empty(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.txt", FileKind::Text);
    assert!(cx.debug_bounds("file-viewer-status").is_some());
    viewer.update(cx, |viewer, cx| {
        viewer.set_contents(FileContents::Failed("Server responded 404".into()), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-viewer-status").is_some());
    fill(&viewer, cx, "", false);
    assert!(cx.debug_bounds("file-viewer-status").is_some());
    fill(&viewer, cx, "text", false);
    assert!(cx.debug_bounds("file-viewer-status").is_none());
    assert!(cx.debug_bounds("file-viewer-row-0").is_some());
}

#[gpui::test]
fn only_the_rows_on_screen_are_built(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.rs", FileKind::Text);
    fill(&viewer, cx, &code(20_000), false);
    let rows = viewer.read_with(cx, |viewer, _| viewer.row_count());
    assert_eq!(rows, 20_000);
    assert!(cx.debug_bounds("file-viewer-row-30").is_some());
    // The window is 800 high, a row 18.
    assert!(cx.debug_bounds("file-viewer-row-45").is_none());
    assert!(cx.debug_bounds("file-viewer-row-19999").is_none());

    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-viewer-row-19999").is_some());
    assert!(cx.debug_bounds("file-viewer-row-30").is_none());
    let (last, panel) = (
        bounds(cx, "file-viewer-row-19999"),
        bounds(cx, "file-viewer-panel"),
    );
    assert!(last.bottom() <= panel.bottom());
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-viewer-row-0").is_some());
}

#[gpui::test]
fn a_short_file_makes_a_short_panel(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.txt", FileKind::Text);
    fill(&viewer, cx, "one\ntwo", false);
    let panel = bounds(cx, "file-viewer-panel");
    assert_eq!(panel.size.width, px(900.0));
    assert!(panel.size.height < px(150.0));
    fill(&viewer, cx, &code(1000), false);
    assert_eq!(bounds(cx, "file-viewer-panel").size.height, px(736.0));
}

#[gpui::test]
fn colours_that_arrive_later_leave_the_scroll_where_it_is(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.rs", FileKind::Text);
    // As many lines as stay under the limit for colours.
    fill(&viewer, cx, &code(8000), false);
    assert!(viewer.read_with(cx, |viewer, _| viewer.is_coloured()));
    let still = viewer.update(cx, |viewer, cx| {
        // As it was before they came.
        viewer.forget_colours(cx);
        viewer.is_coloured()
    });
    assert!(!still);
    wheel(cx, at(500.0, 400.0), -200.0);
    let scrolled = viewer.read_with(cx, |viewer, _| viewer.scrolled_by());
    assert!(scrolled > px(5000.0));
    // On screen at that height: 866 rows are above.
    let row = "file-viewer-row-880";
    let before = bounds(cx, row);

    let at_once = viewer.update(cx, |viewer, cx| {
        viewer.colour(cx);
        viewer.is_coloured()
    });
    // Not computed in that call: the plain rows are what is shown until the colours are there.
    assert!(!at_once);
    cx.run_until_parked();
    assert!(viewer.read_with(cx, |viewer, _| viewer.is_coloured()));
    assert_eq!(
        viewer.read_with(cx, |viewer, _| viewer.scrolled_by()),
        scrolled
    );
    assert_eq!(bounds(cx, row), before);
}

#[gpui::test]
fn a_text_is_coloured_up_to_the_limit_and_where_its_language_is_known(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.RS", FileKind::Text);
    let coloured = |cx: &mut VisualTestContext, text: &str| {
        fill(&viewer, cx, text, false);
        viewer.read_with(cx, |viewer, _| viewer.is_coloured())
    };
    assert!(coloured(cx, &"x".repeat(HIGHLIGHT_MAX_UNITS)));
    assert!(!coloured(cx, &"x".repeat(HIGHLIGHT_MAX_UNITS + 1)));
    // Counted in UTF-16 units, not in bytes.
    assert!(coloured(cx, &"é".repeat(HIGHLIGHT_MAX_UNITS)));
}

#[gpui::test]
fn a_file_of_no_known_language_stays_plain(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.txt", FileKind::Text);
    fill(&viewer, cx, "let a = 1;", false);
    assert!(!viewer.read_with(cx, |viewer, _| viewer.is_coloured()));
}

#[gpui::test]
fn another_width_wraps_the_text_anew_and_keeps_the_place(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.txt", FileKind::Text);
    // Each line fills one row of the wide panel and more of a narrow one.
    let text = "word ".repeat(20) + "\n";
    fill(&viewer, cx, &text.repeat(500), false);
    assert_eq!(viewer.read_with(cx, |viewer, _| viewer.row_count()), 500);
    wheel(cx, at(500.0, 400.0), -100.0);
    let top = viewer.read_with(cx, |viewer, _| viewer.top_text(20));
    assert!(top.is_some());
    cx.simulate_resize(size(px(500.0), px(800.0)));
    cx.run_until_parked();
    assert_eq!(viewer.read_with(cx, |viewer, _| viewer.row_count()), 1000);
    assert_eq!(viewer.read_with(cx, |viewer, _| viewer.top_text(20)), top);
}

#[gpui::test]
fn a_markdown_file_has_the_owners_preview_and_its_source(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.md", FileKind::Markdown);
    fill(&viewer, cx, "# Title\n\nText", false);
    let preview = bounds(cx, "supplied");
    assert!(cx.debug_bounds("file-viewer-row-0").is_none());
    // It is higher than the window and scrolls.
    wheel(cx, at(500.0, 400.0), -1.0);
    assert!(bounds(cx, "supplied").top() < preview.top());

    // From the tabs, the first stop, to the other one.
    cx.simulate_keystrokes("tab right");
    cx.run_until_parked();
    assert!(cx.debug_bounds("supplied").is_none());
    assert!(cx.debug_bounds("file-viewer-row-2").is_some());
    assert!(viewer.read_with(cx, |viewer, _| viewer.is_coloured()));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(cx.debug_bounds("supplied").is_some());
}

#[gpui::test]
fn the_banner_is_there_only_for_a_file_that_is_cut(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, "a.log", FileKind::Text);
    fill(&viewer, cx, &code(1000), false);
    assert!(cx.debug_bounds("file-viewer-note").is_none());
    fill(&viewer, cx, &code(1000), true);
    let (note, panel) = (
        bounds(cx, "file-viewer-note"),
        bounds(cx, "file-viewer-panel"),
    );
    // Under the text, in sight however long that is.
    assert!(near((panel.bottom() - note.bottom()).into(), 1.0));
}

#[gpui::test]
fn buttons_keys_and_the_backdrop_tell_their_events(cx: &mut TestAppContext) {
    let (host, viewer, heard, cx) = open(cx, "a.txt", FileKind::Text);
    // There is nothing to copy yet.
    click(cx, "file-viewer-copy");
    assert_eq!(heard.take(), []);
    fill(&viewer, cx, "text", false);
    for (part, event) in [
        ("file-viewer-copy", FileViewerEvent::CopyAll),
        ("file-viewer-download", FileViewerEvent::Download),
        ("file-viewer-close", FileViewerEvent::Close),
    ] {
        click(cx, part);
        assert_eq!(heard.take(), [event], "{part}");
    }
    viewer.update(cx, |viewer, cx| viewer.set_downloading(true, cx));
    cx.run_until_parked();
    click(cx, "file-viewer-download");
    assert_eq!(heard.take(), []);

    let (backdrop, panel) = (at(10.0, 10.0), bounds(cx, "file-viewer-panel").center());
    press(cx, panel);
    release(cx, backdrop);
    press(cx, backdrop);
    release(cx, panel);
    press(cx, panel);
    release(cx, panel);
    assert_eq!(heard.take(), []);
    cx.simulate_click(backdrop, Modifiers::none());
    assert_eq!(heard.take(), [FileViewerEvent::Close]);

    let behind = host.read_with(cx, |host, _| host.behind.clone());
    assert!(cx.update(|window, _| behind.is_focused(window)));
}

#[gpui::test]
fn escape_closes_and_tab_stays_inside(cx: &mut TestAppContext) {
    let (host, viewer, heard, cx) = open(cx, "a.txt", FileKind::Text);
    fill(&viewer, cx, "text", false);
    type_keys(cx, "tab enter tab enter tab tab enter");
    assert_eq!(
        heard.take(),
        [
            FileViewerEvent::CopyAll,
            FileViewerEvent::Download,
            FileViewerEvent::CopyAll
        ]
    );
    let behind = host.read_with(cx, |host, _| host.behind.clone());
    assert!(!cx.update(|window, _| behind.is_focused(window)));
    cx.simulate_keystrokes("escape");
    assert_eq!(heard.take(), [FileViewerEvent::Close]);
    assert!(cx.update(|window, _| behind.is_focused(window)));
}

#[gpui::test]
fn the_choice_between_preview_and_source_is_told_and_can_be_made_by_the_owner(
    cx: &mut TestAppContext,
) {
    let (host, _, _, cx) = open(cx, "a.md", FileKind::Markdown);
    let told = Heard::default();
    let choices = told.clone();
    let viewer = cx.update(|window, cx| {
        let viewer = cx.new(|cx| {
            FileViewer::new("b.md", None, FileKind::Markdown, window, cx)
                .on_show_source(move |on, _, _| choices.borrow_mut().push(on))
                .preview(|_, _| {
                    let drawn = div().debug_selector(|| "supplied".into());
                    drawn.size(px(20.0)).into_any_element()
                })
        });
        host.update(cx, |host, cx| {
            host.viewer = Some(viewer.clone());
            cx.notify();
        });
        viewer
    });
    fill(&viewer, cx, "# Title\n\nText", false);
    let shows_source = |cx: &mut VisualTestContext| cx.debug_bounds("supplied").is_none();
    cx.simulate_keystrokes("tab right");
    cx.run_until_parked();
    assert_eq!(told.take(), [true]);
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert_eq!(told.take(), [false]);

    viewer.update(cx, |viewer, cx| viewer.set_source(true, cx));
    cx.run_until_parked();
    assert!(shows_source(cx));
    viewer.update(cx, |viewer, cx| viewer.set_source(false, cx));
    cx.run_until_parked();
    assert!(!shows_source(cx));
    assert!(told.take().is_empty());
}

#[gpui::test]
fn the_panel_of_a_file_rises_into_its_place(cx: &mut TestAppContext) {
    use crate::motion::{MotionSwitches, set_motion};
    use std::time::Duration;
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (_, _, _, cx) = open(cx, "notes.txt", FileKind::Text);
    let top = |cx: &mut VisualTestContext| cx.debug_bounds("file-viewer-panel").unwrap().top();
    let first = top(cx);
    for later in [1000, 16] {
        cx.executor().advance_clock(Duration::from_millis(later));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }
    assert_eq!(first - top(cx), px(10.0));
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
}
