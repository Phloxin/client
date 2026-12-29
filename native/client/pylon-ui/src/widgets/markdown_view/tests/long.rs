//! Texts too long to be shaped as a whole.

use std::sync::Arc;

use gpui::{
    InteractiveElement as _, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    ParentElement as _, Pixels, Point, Render, ScrollDelta, ScrollEvent, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext, Window, div,
    point, px,
};

use super::super::inline::{Fonts, SHAPED};
use super::super::layout::{Layout, MOST_SHAPED};
use super::super::{MarkdownLook, MarkdownSelection, MarkdownView, PreparedMarkdown};
use super::random::{PIECES, Random};
use super::{face, name, prepare};

const MEGABYTE: usize = 1024 * 1024;
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 400.0;

struct Page {
    text: Arc<PreparedMarkdown>,
    selection: MarkdownSelection,
    scroll: ScrollHandle,
    query: &'static str,
    max_lines: Option<usize>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let mut view = MarkdownView::new("text", self.text.clone(), &self.selection)
            .names(name)
            .look(MarkdownLook::Document)
            .highlight(self.query);
        if let Some(lines) = self.max_lines {
            view = view.max_lines(lines);
        }
        div()
            .id("page")
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(view)
    }
}

struct Opened {
    page: gpui::Entity<Page>,
    cx: &'static mut VisualTestContext,
}

fn open(cx: &mut TestAppContext, source: &str) -> Opened {
    let text = Arc::new(prepare(source));
    let (page, cx) = cx.add_window_view(|_, cx| Page {
        text,
        selection: MarkdownSelection::new(cx),
        scroll: ScrollHandle::new(),
        query: "",
        max_lines: None,
    });
    let cx = cx.clone().into_mut();
    cx.run_until_parked();
    Opened { page, cx }
}

impl Opened {
    /// Scrolls so far down, from 0 to 1, and returns how many bytes that had shaped.
    fn scroll_to(&mut self, part: f32) -> usize {
        let before = SHAPED.get();
        self.page.update(self.cx, |page, cx| {
            let end = page.scroll.max_offset().y;
            page.scroll.set_offset(point(px(0.0), -end * part));
            cx.notify();
        });
        self.cx.run_until_parked();
        SHAPED.get() - before
    }

    fn press(&mut self, position: Point<Pixels>, shift: bool) {
        self.cx
            .simulate_mouse_move(position, None, Modifiers::default());
        let modifiers = Modifiers {
            shift,
            ..Modifiers::default()
        };
        self.cx.simulate_event(MouseDownEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
            ..MouseDownEvent::default()
        });
        self.cx.simulate_event(MouseUpEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
        });
    }

    fn selected(&mut self) -> Option<String> {
        self.page
            .read_with(self.cx, |page, cx| page.selection.selected_text(cx))
    }

    fn quads(&mut self) -> usize {
        let mut quads = self.cx.update(|window, _| window.painted_quads());
        // One with round corners is painted in parts, each with all of its bounds.
        quads.dedup_by_key(|quad| quad.bounds);
        quads.len()
    }
}

/// A megabyte of words that tell where they are.
fn words() -> String {
    let mut out = String::with_capacity(MEGABYTE + 16);
    let mut i = 0;
    while out.len() < MEGABYTE {
        out.push_str(&format!("w{i} "));
        i += 1;
    }
    out
}

#[gpui::test]
fn a_frame_shapes_only_what_is_seen_of_a_megabyte(cx: &mut TestAppContext) {
    let words = words();
    let texts = [
        ("a paragraph", words.clone()),
        ("a word", "x".repeat(MEGABYTE)),
        ("paragraphs", "some words\n\n".repeat(MEGABYTE / 12)),
        ("lines", "a\n".repeat(MEGABYTE / 2)),
        (
            "code",
            format!("```rust\n{}```", "let a = 1;\n".repeat(MEGABYTE / 11)),
        ),
        ("a line of code", format!("```\n{words}\n```")),
        ("a cell", format!("| a | b |\n|---|---|\n| {words} | 2 |")),
        (
            "cells",
            format!(
                "| a | b |\n|---|---|\n{}",
                "| 1 | 2 |\n".repeat(MEGABYTE / 10)
            ),
        ),
        ("a quote", format!("> {words}")),
        ("joined letters", "مرحبا بالعالم ".repeat(MEGABYTE / 26)),
        ("marks", format!("a{}", "\u{301}".repeat(MEGABYTE / 2))),
        ("styles", "**a** `b` *c* 😀 <@7> ".repeat(MEGABYTE / 25)),
    ];
    // The page shows less than 20 rows of 72 letters. A text that shapes a hundredth of itself is not
    // shaped as a whole, whatever else the page shows of it.
    let most = MEGABYTE / 100;
    for (what, source) in texts {
        SHAPED.set(0);
        let mut view = open(cx, &source);
        let first = SHAPED.get();
        assert!(first > 0 && first < 4 * most, "{what}: {first} at first");
        for part in [0.0, 0.3, 0.9, 1.0] {
            let shaped = view.scroll_to(part);
            assert!(shaped < most, "{what}: {shaped} bytes at {part}");
        }
    }
}

#[gpui::test]
fn a_very_long_line_of_code_can_be_scrolled_to_its_end(cx: &mut TestAppContext) {
    let mut view = open(cx, &format!("```\n{}end\n```", words()));
    let inside = point(px(100.0), px(25.0));
    view.cx
        .simulate_mouse_move(inside, None, Modifiers::default());
    view.cx.simulate_event(ScrollEvent {
        position: inside,
        delta: ScrollDelta::Pixels(point(px(-1.0e8), px(0.0))),
        ..ScrollEvent::default()
    });
    view.cx.run_until_parked();
    // From the third letter from the end to past it.
    let end = WIDTH - 14.0;
    view.press(point(px(end - 3.0 * 7.2 + 1.0), px(25.0)), false);
    view.press(point(px(end + 5.0), px(25.0)), true);
    assert_eq!(view.selected().as_deref(), Some("end"));
}

#[gpui::test]
fn a_selection_from_one_end_of_a_megabyte_to_the_other_copies_all_of_it(cx: &mut TestAppContext) {
    let source = format!("{}<@7> end", words());
    let mut view = open(cx, &source);
    view.press(point(px(0.0), px(5.0)), false);
    view.scroll_to(1.0);
    view.press(point(px(WIDTH - 1.0), px(HEIGHT - 2.0)), true);
    let wanted = source.replace("<@7>", "@ann");
    // Not `assert_eq`, which would print both.
    assert!(view.selected() == Some(wanted.clone()));
    view.cx.simulate_keystrokes("ctrl-c");
    let copied = view.cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied == Some(wanted));
}

#[gpui::test]
fn matches_are_marked_and_lines_cut_in_a_text_that_is_not_shaped_as_a_whole(
    cx: &mut TestAppContext,
) {
    let source = format!("{}needle {}", "word ".repeat(10), words());
    let mut view = open(cx, &source);
    let without = view.quads();
    view.page.update(view.cx, |page, cx| {
        page.query = "needle";
        cx.notify();
    });
    view.cx.run_until_parked();
    assert_eq!(view.quads(), without + 1);
    view.page.update(view.cx, |page, cx| {
        page.max_lines = Some(6);
        cx.notify();
    });
    view.cx.run_until_parked();
    let end = view
        .page
        .read_with(view.cx, |page, _| page.scroll.max_offset().y);
    assert_eq!(end, px(0.0));
}

/// The text laid out both ways.
fn both_ways(cx: &mut VisualTestContext, text: &Arc<PreparedMarkdown>, room: f32) -> [Layout; 2] {
    [false, true].map(|measured| {
        let look = MarkdownLook::Chat;
        cx.update(|window, cx| {
            let (fonts, names) = (Fonts::new(cx), text.names(name));
            let system = window.text_system();
            Layout::found_by(
                measured,
                text.clone(),
                names,
                face(look),
                room,
                &fonts,
                system,
            )
        })
    })
}

#[gpui::test]
fn measuring_and_shaping_a_text_find_the_same_rows(cx: &mut TestAppContext) {
    // Nothing whose letters are drawn as one, which the tests' text system does not know, and mentions
    // only as words of their own: where one has to be broken, only shaping does it.
    let mut pieces: Vec<&str> = PIECES
        .iter()
        .copied()
        .filter(|piece| !piece.contains(['\u{301}', '\u{fe0f}', '\u{200d}', '\u{20e3}', '🇯']))
        .filter(|piece| !piece.starts_with("<@") && *piece != "@everyone")
        .collect();
    pieces.extend([" <@7> ", " @everyone ", " <@99> "]);
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..1_000 {
        let source: String = (0..1 + random.below(60))
            .map(|_| pieces[random.below(pieces.len())])
            .collect();
        let text = Arc::new(prepare(&source));
        for room in [220.0, 500.0] {
            let [shaped, measured] = both_ways(cx, &text, room);
            let near = |a: f32, b: f32| (a - b).abs() < 0.1;
            assert!(near(shaped.height, measured.height), "{source:?}");
            // A column is as wide as its text in whole pixels, which rounding takes to the next one.
            let nearly = |a: f32, b: f32| (a - b).abs() < 4.0;
            assert!(nearly(shaped.widest, measured.widest), "{source:?}");
            assert_eq!(shaped.areas.len(), measured.areas.len(), "{source:?}");
            assert_eq!(shaped.rows.len(), measured.rows.len(), "{source:?}");
            for (i, (a, b)) in shaped.rows.iter().zip(&measured.rows).enumerate() {
                assert_eq!(a.text, b.text, "{source:?}");
                assert_eq!(a.breaks, b.breaks);
                assert!(near(a.top, b.top) && near(a.width, b.width), "{source:?}");
                assert!(nearly(a.left, b.left), "{source:?}");
                let made = measured.letters(i, 0.0..room);
                assert_eq!(a.fragments.len(), made.fragments().len(), "{source:?}");
                for (a, b) in a.fragments.iter().zip(made.fragments()) {
                    assert_eq!((&a.text, a.kind), (&b.text, b.kind), "{source:?}");
                    assert_eq!((a.first, a.last), (b.first, b.last), "{source:?}");
                    assert!(near(a.x, b.x) && near(a.width, b.width), "{source:?}");
                    assert_eq!(a.inset, b.inset);
                }
            }
        }
    }
}

#[gpui::test]
fn a_measured_text_of_any_kind_loses_no_letter(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for round in 0..150 {
        // Some of them long enough to be found by measuring without being asked to.
        let count = if round % 10 == 0 { 4_000 } else { 60 };
        let source: String = (0..count)
            .map(|_| PIECES[random.below(PIECES.len())])
            .collect();
        let text = Arc::new(prepare(&source));
        for room in [1.0, 150.0, 900.0] {
            let [_, layout] = both_ways(cx, &text, room);
            let mut rows = layout.rows.iter().enumerate().peekable();
            for line in &text.lines {
                let mut end = line.range.start;
                while let Some((i, row)) = rows.next_if(|(_, row)| row.text.end <= line.range.end) {
                    assert_eq!(row.text.start, end, "{source:?}");
                    end = row.text.end;
                    if i % (1 + count / 60) == 0 {
                        let letters = layout.letters(i, f32::NEG_INFINITY..f32::INFINITY);
                        let mut at = row.text.start;
                        for part in letters.fragments() {
                            assert_eq!(part.text.start, at, "{source:?}");
                            at = part.text.end;
                        }
                        assert_eq!(at, end, "{source:?}");
                    }
                    if end == line.range.end {
                        break;
                    }
                }
                assert_eq!(end, line.range.end, "{source:?}");
            }
            assert!(rows.next().is_none());
            let scroll = vec![0.0; layout.areas.len()];
            for _ in 0..10 {
                let x = random.below(1_000) as f32 - 50.0;
                let y = random.below(layout.height as usize + 60) as f32 - 30.0;
                let at = layout.offset_at(x, y, &scroll);
                assert!(text.text.is_char_boundary(at), "{source:?}");
                layout.target_at(x, y, &scroll);
                layout.reveal(at, &scroll);
            }
        }
    }
}

#[gpui::test]
fn what_is_in_sight_is_found_the_same_with_and_without_an_index(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    // Quotes and tables stand beside what they hold, and one of them is very high.
    let source = "> words in a quote\n\n| a | b |\n|---|---|\n| 1\n2 | 2 |\n\n".repeat(40)
        + &format!("> {}\n\n", "high ".repeat(20_000))
        + &"```\nlet a = 1;\n```\n".repeat(200);
    let text = Arc::new(prepare(&source));
    assert!(text.text.len() > MOST_SHAPED);
    let [_, layout] = both_ways(cx, &text, 300.0);
    let mut y = -100.0;
    while y < layout.height + 200.0 {
        let seen = y..y + 500.0;
        let sections: Vec<f32> = layout
            .sections_in(seen.clone())
            .map(|section| section.top)
            .collect();
        let wanted: Vec<f32> = layout
            .sections
            .iter()
            .filter(|section| section.bottom >= seen.start && section.top <= seen.end)
            .map(|section| section.top)
            .collect();
        assert_eq!(sections, wanted, "at {y}");
        let rows: Vec<usize> = layout.rows_in(0..layout.rows.len(), seen.clone()).collect();
        let wanted: Vec<usize> = (0..layout.rows.len())
            .filter(|i| {
                let row = &layout.rows[*i];
                row.top + row.height >= seen.start && row.top <= seen.end
            })
            .collect();
        assert_eq!(rows, wanted, "at {y}");
        y += 377.0;
    }
}
