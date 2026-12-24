//! The view in a window. A letter of the tests' text system is 0.6 times as wide as its size, and an
//! emoji twice that.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels,
    Point, Render, ScrollDelta, ScrollEvent, Styled as _, TestAppContext, VisualTestContext,
    Window, div, point, px,
};

use super::super::inline::Fonts;
use super::super::layout::Layout;
use super::super::{
    MarkdownEvent, MarkdownLook, MarkdownOptions, MarkdownSelection, MarkdownSize, MarkdownView,
    PreparedMarkdown,
};
use super::{face, name, prepare};

const LETTER: f32 = 8.4;
const ROW: f32 = 21.0;
const LEFT: f32 = 30.0;
const TOP: f32 = 50.0;
/// Between the tops of two views.
const APART: f32 = 300.0;

type Heard = Rc<RefCell<Vec<(usize, MarkdownEvent)>>>;

struct Host {
    texts: Vec<Arc<PreparedMarkdown>>,
    selection: MarkdownSelection,
    heard: Heard,
    width: f32,
    max_lines: Option<usize>,
    look: MarkdownLook,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .children(self.texts.iter().enumerate().map(|(i, text)| {
                let heard = self.heard.clone();
                let mut view = MarkdownView::new(("view", i), text.clone(), &self.selection)
                    .names(name)
                    .look(self.look)
                    .on_event(move |event, _, _| heard.borrow_mut().push((i, event.clone())));
                if let Some(lines) = self.max_lines {
                    view = view.max_lines(lines);
                }
                div()
                    .absolute()
                    .left(px(LEFT))
                    .top(px(TOP + APART * i as f32))
                    .w(px(self.width))
                    .child(view)
            }))
    }
}

struct Opened {
    host: gpui::Entity<Host>,
    selection: MarkdownSelection,
    heard: Heard,
    cx: &'static mut VisualTestContext,
}

fn open(cx: &mut TestAppContext, sources: &[&str], width: f32, max_lines: Option<usize>) -> Opened {
    let heard = Heard::default();
    let (host, cx) = cx.add_window_view(|_, cx| Host {
        texts: sources
            .iter()
            .map(|source| Arc::new(prepare(source)))
            .collect(),
        selection: MarkdownSelection::new(cx),
        heard: heard.clone(),
        width,
        max_lines,
        look: MarkdownLook::Chat,
    });
    let cx = cx.clone().into_mut();
    let selection = host.read_with(cx, |host, _| host.selection.clone());
    cx.run_until_parked();
    Opened {
        host,
        selection,
        heard,
        cx,
    }
}

/// The left edge of a letter in a row of plain text, a little to the right.
fn at(row: usize, column: usize) -> Point<Pixels> {
    point(
        px(LEFT + column as f32 * LETTER + 1.0),
        px(TOP + (row as f32 + 0.5) * ROW),
    )
}

impl Opened {
    fn down(&mut self, position: Point<Pixels>, clicks: usize) {
        self.cx.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: clicks,
            ..MouseDownEvent::default()
        });
    }

    fn up(&mut self, position: Point<Pixels>, clicks: usize) {
        self.cx.simulate_event(MouseUpEvent {
            position,
            button: MouseButton::Left,
            click_count: clicks,
            ..MouseUpEvent::default()
        });
    }

    fn click(&mut self, position: Point<Pixels>, clicks: usize) {
        self.cx
            .simulate_mouse_move(position, None, Modifiers::default());
        self.down(position, clicks);
        self.up(position, clicks);
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(from, None, Modifiers::default());
        self.down(from, 1);
        self.cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        self.up(to, 1);
    }

    fn selected(&mut self) -> Option<String> {
        let selection = self.selection.clone();
        self.cx.update(|_, cx| selection.selected_text(cx))
    }

    fn clipboard(&mut self) -> Option<String> {
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }

    /// Where the first letters of the text `piece` of a view are drawn.
    fn place_of(&mut self, view: usize, piece: &str) -> Point<Pixels> {
        let (layout, origin) = self.layout(view);
        let start = layout.prepared.text.find(piece).expect("the piece");
        for row in &layout.rows {
            if let Some(span) = row.spans(&(start..start + piece.len())).first() {
                return origin
                    + point(
                        px(row.left + span.start + 2.0),
                        px(row.top + row.height / 2.0),
                    );
            }
        }
        panic!("{piece} is drawn");
    }

    /// The layout a view has in its room.
    fn layout(&mut self, view: usize) -> (Layout, Point<Pixels>) {
        let (text, width, look) = self.host.read_with(self.cx, |host, _| {
            (host.texts[view].clone(), host.width, host.look)
        });
        let names = text.names(name);
        let layout = self.cx.update(|window, cx| {
            Layout::new(
                text,
                names,
                face(look),
                width,
                &Fonts::new(cx),
                window.text_system(),
            )
        });
        (layout, point(px(LEFT), px(TOP + APART * view as f32)))
    }
}

#[gpui::test]
fn a_drag_selects_across_blocks_and_ctrl_c_copies_it(cx: &mut TestAppContext) {
    let mut view = open(
        cx,
        &["one **two**\nthree <@7>\n\nfour\n```rust\nlet a = 1;\nlet b;\n```"],
        400.0,
        None,
    );
    let end = view.place_of(0, "b;");
    view.drag(at(0, 4), end);
    let wanted = "two\nthree @ann\nfour\nlet a = 1;\nlet ";
    assert_eq!(view.selected().as_deref(), Some(wanted));
    view.cx.simulate_keystrokes("ctrl-c");
    assert_eq!(view.clipboard().as_deref(), Some(wanted));
}

#[gpui::test]
fn a_drag_works_in_both_directions_and_past_the_ends(cx: &mut TestAppContext) {
    let mut view = open(cx, &["one two\nthree"], 400.0, None);
    view.drag(at(1, 2), at(0, 4));
    assert_eq!(view.selected().as_deref(), Some("two\nth"));
    view.drag(at(0, 4), point(px(5.0), px(TOP + 200.0)));
    assert_eq!(view.selected().as_deref(), Some("two\nthree"));
    view.drag(at(1, 2), point(px(500.0), px(5.0)));
    assert_eq!(view.selected().as_deref(), Some("one two\nth"));
}

#[gpui::test]
fn a_double_click_selects_a_word_and_a_triple_click_a_block(cx: &mut TestAppContext) {
    let mut view = open(cx, &["one two\nthree\n\nfour"], 400.0, None);
    view.click(at(0, 5), 2);
    assert_eq!(view.selected().as_deref(), Some("two"));
    view.click(at(0, 5), 3);
    assert_eq!(view.selected().as_deref(), Some("one two\nthree"));
    view.cx.simulate_keystrokes("ctrl-c");
    assert_eq!(view.clipboard().as_deref(), Some("one two\nthree"));
}

#[gpui::test]
fn a_drag_after_a_double_click_goes_by_words(cx: &mut TestAppContext) {
    let mut view = open(cx, &["one two three four"], 400.0, None);
    view.down(at(0, 5), 2);
    view.cx
        .simulate_mouse_move(at(0, 10), MouseButton::Left, Modifiers::default());
    assert_eq!(view.selected().as_deref(), Some("two three"));
    view.cx
        .simulate_mouse_move(at(0, 1), MouseButton::Left, Modifiers::default());
    assert_eq!(view.selected().as_deref(), Some("one two"));
}

#[gpui::test]
fn shift_and_a_click_extend_from_where_the_selection_began(cx: &mut TestAppContext) {
    let mut view = open(cx, &["one two three"], 400.0, None);
    view.click(at(0, 4), 1);
    assert_eq!(view.selected(), None);
    view.cx.simulate_click(at(0, 7), Modifiers::shift());
    assert_eq!(view.selected().as_deref(), Some("two"));
    view.cx.simulate_click(at(0, 0), Modifiers::shift());
    assert_eq!(view.selected().as_deref(), Some("one "));
}

#[gpui::test]
fn a_selection_in_another_view_or_a_click_anywhere_ends_the_one_before(cx: &mut TestAppContext) {
    let mut view = open(cx, &["first text", "second text"], 400.0, None);
    let second = |column| at(0, column) + point(px(0.0), px(APART));
    view.drag(at(0, 0), at(0, 5));
    assert_eq!(view.selected().as_deref(), Some("first"));
    view.drag(second(0), second(6));
    assert_eq!(view.selected().as_deref(), Some("second"));
    // On the empty window, and then on a text without a drag.
    view.click(point(px(700.0), px(20.0)), 1);
    assert_eq!(view.selected(), None);
    view.drag(second(0), second(6));
    view.click(at(0, 3), 1);
    assert_eq!(view.selected(), None);
}

#[gpui::test]
fn a_selection_stays_when_the_same_text_is_prepared_again_and_goes_with_another(
    cx: &mut TestAppContext,
) {
    let mut view = open(cx, &["first text"], 400.0, None);
    view.drag(at(0, 0), at(0, 5));
    for (source, wanted) in [("first text", Some("first")), ("edited text", None)] {
        view.host.update(view.cx, |host, cx| {
            host.texts[0] = Arc::new(prepare(source));
            cx.notify();
        });
        view.cx.run_until_parked();
        assert_eq!(view.selected().as_deref(), wanted);
    }
}

#[gpui::test]
fn a_click_on_a_link_or_a_mention_is_told_and_selects_nothing(cx: &mut TestAppContext) {
    let source = "[text](https://e.org) <@7> <@99> @everyone plain";
    let mut view = open(cx, &[source], 600.0, None);
    for column in [1, 6, 11, 21, 33] {
        view.click(at(0, column), 1);
        assert_eq!(view.selected(), None);
    }
    let heard = view.heard.borrow();
    assert_eq!(heard.len(), 2, "{heard:?}");
    let link = MarkdownEvent::Link {
        address: "https://e.org".into(),
    };
    assert_eq!(heard[0], (0, link));
    let (_, MarkdownEvent::Mention { id, bounds }) = &heard[1] else {
        panic!("{heard:?}");
    };
    assert_eq!(id.as_ref(), "7");
    // Four letters and the room at both ends, after "text ".
    assert!((f32::from(bounds.size.width) - (4.0 * LETTER + 6.0)).abs() < 0.1);
    assert!((f32::from(bounds.origin.x) - (LEFT + 5.0 * LETTER)).abs() < 0.1);
}

#[gpui::test]
fn a_drag_from_a_link_selects_and_does_not_open_it(cx: &mut TestAppContext) {
    let mut view = open(cx, &["[linked text](https://e.org) after"], 600.0, None);
    view.drag(at(0, 0), at(0, 6));
    assert_eq!(view.selected().as_deref(), Some("linked"));
    // Released on another word: not a click on the link either.
    view.drag(at(0, 2), at(0, 14));
    assert!(view.heard.borrow().is_empty());
}

#[gpui::test]
fn a_link_under_the_pointer_is_underlined_and_tells_its_address(cx: &mut TestAppContext) {
    let mut view = open(cx, &["to [text](https://e.org) after"], 600.0, None);
    let underlines = |view: &mut Opened| {
        view.cx
            .update(|window, _| window.painted_underlines().len())
    };
    assert_eq!(underlines(&mut view), 0);
    view.cx
        .simulate_mouse_move(at(0, 4), None, Modifiers::default());
    assert_eq!(underlines(&mut view), 1);
    let quads = |view: &mut Opened| view.cx.update(|window, _| window.painted_quads().len());
    let without = quads(&mut view);
    view.cx
        .simulate_mouse_move(at(0, 5), None, Modifiers::default());
    view.cx.executor().advance_clock(Duration::from_millis(600));
    view.cx.run_until_parked();
    assert!(quads(&mut view) > without, "the tooltip has a frame");
    view.cx
        .simulate_mouse_move(at(0, 12), None, Modifiers::default());
    assert_eq!(underlines(&mut view), 0);
}

#[gpui::test]
fn a_long_line_of_code_and_a_wide_table_scroll_and_widen_nothing(cx: &mut TestAppContext) {
    let code = format!("```\n{}end\n```", "0123456789".repeat(10));
    let cell = "wide_wide_wide_wide";
    let table = format!("| {cell} | {cell} | {cell} |\n|---|---|---|\n| 1 | 2 | last |");
    let mut view = open(cx, &[&code, &table], 300.0, None);
    for (i, last) in [(0, "end"), (1, "last")] {
        let (layout, origin) = view.layout(i);
        assert!(layout.widest <= 300.0, "{}", layout.widest);
        assert_eq!(layout.areas.len(), 1);
        let max = layout.areas[0].max;
        assert!(max > 50.0);
        let inside = origin + point(px(100.0), px(20.0));
        view.cx
            .simulate_mouse_move(inside, None, Modifiers::default());
        let wheel = |view: &mut Opened, x: f32, y: f32| {
            view.cx.simulate_event(ScrollEvent {
                position: inside,
                delta: ScrollDelta::Pixels(point(px(x), px(y))),
                ..ScrollEvent::default()
            });
        };
        // Up and down is for the list around it.
        wheel(&mut view, 0.0, -500.0);
        let place = view.place_of(i, last);
        view.click(place - point(px(max), px(0.0)), 2);
        assert_ne!(view.selected().as_deref(), Some(last));
        wheel(&mut view, -5_000.0, 0.0);
        view.click(place - point(px(max), px(0.0)), 2);
        let selected = view.selected().unwrap_or_default();
        assert!(selected.ends_with(last), "{selected}");
    }
}

#[gpui::test]
fn the_scrollbar_of_a_code_block_can_be_dragged(cx: &mut TestAppContext) {
    let code = format!("```\n{}end\n```", "0123456789".repeat(10));
    let mut view = open(cx, &[&code], 300.0, None);
    let (layout, origin) = view.layout(0);
    let (area, thumb) = (&layout.areas[0], layout.areas[0].thumb(0.0));
    let grab = origin + point(px(thumb.x + 5.0), px(thumb.y + 3.0));
    let end = view.place_of(0, "end") - point(px(area.max), px(0.0));
    view.drag(grab, grab + point(px(400.0), px(40.0)));
    assert_eq!(view.selected(), None);
    view.click(end, 2);
    assert!(view.selected().is_some_and(|text| text.ends_with("end")));
}

#[gpui::test]
fn a_drag_past_the_edge_of_a_code_block_scrolls_it(cx: &mut TestAppContext) {
    let code = format!("```\n{}end\n```", "0123456789".repeat(10));
    let mut view = open(cx, &[&code], 300.0, None);
    let start = view.place_of(0, "0123");
    view.cx
        .simulate_mouse_move(start, None, Modifiers::default());
    view.down(start, 1);
    for i in 0..200 {
        let to = start + point(px(320.0 + (i % 2) as f32 * 8.0), px(0.0));
        view.cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    }
    assert!(view.selected().is_some_and(|text| text.ends_with("end")));
}

#[gpui::test]
fn six_lines_are_shown_and_the_owner_learns_of_the_rest(cx: &mut TestAppContext) {
    let seven = "1\n2\n3\n4\n5\n6\n7";
    let mut view = open(cx, &[seven, "1\n2\n3\n4\n5\n6"], 300.0, Some(6));
    assert_eq!(*view.heard.borrow(), [(0, MarkdownEvent::Cut(true))]);
    // The seventh line cannot be pressed.
    view.click(at(6, 0), 2);
    assert_eq!(view.selected(), None);
    view.click(at(5, 0), 2);
    assert_eq!(view.selected().as_deref(), Some("6"));
    view.host.update(view.cx, |host, cx| {
        host.max_lines = None;
        cx.notify();
    });
    view.cx.run_until_parked();
    assert_eq!(
        view.heard.borrow().last(),
        Some(&(0, MarkdownEvent::Cut(false)))
    );
    view.click(at(6, 0), 2);
    assert_eq!(view.selected().as_deref(), Some("7"));
}

#[gpui::test]
fn text_wraps_at_words_and_a_long_word_where_the_room_ends(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    let mut rows = |source: &str, letters: usize| -> Vec<String> {
        let text = Arc::new(prepare(source));
        let room = letters as f32 * LETTER;
        cx.update(|window, cx| {
            let names = text.names(name);
            let fonts = Fonts::new(cx);
            Layout::new(
                text.clone(),
                names,
                face(MarkdownLook::Chat),
                room,
                &fonts,
                window.text_system(),
            )
        })
        .rows
        .iter()
        .map(|row| text.text[row.text.clone()].to_string())
        .collect()
    };
    assert_eq!(rows("one two three", 8), ["one two ", "three"]);
    assert_eq!(rows("one **two** three", 7), ["one two ", "three"]);
    assert_eq!(rows("a abcdefghij b", 4), ["a ", "abcd", "efgh", "ij b"]);
    assert_eq!(
        rows("half-done run --help", 6),
        ["half-", "done ", "run ", "--help"]
    );
    assert_eq!(rows("中文，中文。", 2), ["中", "文，", "中", "文。"]);
    assert_eq!(rows("a\n\nb\nc", 9), ["a", "b", "c"]);
}

#[gpui::test]
fn blocks_stand_apart_by_the_larger_of_their_spaces(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    let mut height = |source: &str, size, compact| {
        let text = PreparedMarkdown::new(source, MarkdownOptions { size, compact });
        cx.update(|window, cx| {
            let fonts = Fonts::new(cx);
            Layout::new(
                Arc::new(text),
                Vec::new(),
                face(MarkdownLook::Chat),
                400.0,
                &fonts,
                window.text_system(),
            )
            .height
        })
    };
    let normal = MarkdownSize::Normal;
    let heading = 14.0 * 1.35 * 1.3;
    for (source, wanted) in [
        ("a", 21.0),
        ("a\nb", 42.0),
        ("a\n\nb", 46.0),
        ("# a", 6.0 + heading + 2.0),
        ("# a\nb", 6.0 + heading + 2.0 + 21.0),
        ("> a", 4.0 + 25.0 + 4.0),
        ("```\na\n```", 6.0 + 40.0 + 6.0),
        // Six and four between them make six.
        ("```\na\n```\n> a", 6.0 + 40.0 + 6.0 + 25.0 + 4.0),
        ("| a |\n|---|\n| b |", 6.0 + 2.0 * 27.0 + 1.0 + 6.0),
    ] {
        let found = height(source, normal, false);
        assert!(
            (found - wanted).abs() < 0.01,
            "{source:?}: {found} not {wanted}"
        );
    }
    assert!((height("# a", normal, true) - heading - 2.0).abs() < 0.01);
    assert!((height("😀", MarkdownSize::Medium, false) - 41.6).abs() < 0.01);
    assert!((height("😀", MarkdownSize::Large, false) - 60.0).abs() < 0.01);
}

#[gpui::test]
fn six_lines_on_a_persons_page_are_as_high_as_its_own_lines(cx: &mut TestAppContext) {
    let mut view = open(
        cx,
        &["1\n2\n3\n4\n5\n6", "1\n2\n3\n4\n5\n6\n7"],
        300.0,
        Some(6),
    );
    view.host.update(view.cx, |host, cx| {
        host.look = MarkdownLook::Profile;
        cx.notify();
    });
    view.cx.run_until_parked();
    // Lines of 22.5 pixels: the sixth ends at 135, and only the text of seven is cut.
    let (six, _) = view.layout(0);
    assert_eq!((six.line_height, six.height), (22.5, 135.0));
    assert_eq!(
        view.heard.borrow().last(),
        Some(&(1, MarkdownEvent::Cut(true)))
    );
    assert!(!view.heard.borrow().contains(&(0, MarkdownEvent::Cut(true))));
    let at = |y: f32| point(px(LEFT + 2.0), px(TOP + APART + y));
    view.click(at(134.0), 2);
    assert_eq!(view.selected().as_deref(), Some("6"));
    view.click(at(136.0), 2);
    assert_eq!(view.selected(), None);
}

#[gpui::test]
fn each_look_has_its_own_sizes_and_spaces(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    let mut lay_out = |source: &str, look, room| {
        let text = Arc::new(prepare(source));
        cx.update(|window, cx| {
            let fonts = Fonts::new(cx);
            Layout::new(
                text,
                Vec::new(),
                face(look),
                room,
                &fonts,
                window.text_system(),
            )
        })
    };
    use MarkdownLook::{Chat, Document, Profile};
    let heights = [
        ("# a", 14.0 * 1.35 * 1.3 + 8.0, 15.0 * 1.15 * 1.3 + 2.0),
        ("## a", 14.0 * 1.2 * 1.3 + 8.0, 15.0 * 1.08 * 1.3 + 2.0),
        ("### a", 14.0 * 1.05 * 1.3 + 8.0, 15.0 * 1.3 + 2.0),
        ("a\n\nb", 46.0, 49.0),
        (
            "a\n# b",
            21.0 + 14.0 * 1.35 * 1.3 + 8.0,
            22.5 + 15.0 * 1.15 * 1.3 + 8.0,
        ),
    ];
    for (source, message, person) in heights {
        for (look, wanted) in [(Chat, message), (Document, message), (Profile, person)] {
            let found = lay_out(source, look, 900.0).height;
            assert!(
                (found - wanted).abs() < 0.01,
                "{source:?} {look:?}: {found}"
            );
        }
    }
    let code = "```\na\n```";
    for (look, wanted) in [(Chat, 640.0), (Document, 900.0), (Profile, 900.0)] {
        assert_eq!(lay_out(code, look, 900.0).widest, wanted, "{look:?}");
    }
    let table = "| a_long_word_in_a_cell | b |\n|---|---|\n| 1 | 2 |";
    for (look, areas) in [(Chat, 1), (Document, 1), (Profile, 0)] {
        assert_eq!(lay_out(table, look, 120.0).areas.len(), areas, "{look:?}");
    }
}
