use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AppContext as _, ClipboardItem, Entity, EntityInputHandler, ExternalPaths, Focusable as _,
    Image, ImageFormat, IntoElement, Modifiers, MouseButton, ParentElement as _, Pixels, Point,
    Render, ScrollDelta, ScrollEvent, Styled as _, TestAppContext, VisualTestContext, Window, div,
    point, px,
};

use super::super::{
    EditorState, Mention, MentionQuery, MultiLineInput, MultiLineInputEvent, PopupKey, TYPING_REST,
    copy_with_mentions,
};
use super::*;

/// What a letter takes with the text system of the tests, and the height of a row.
const LETTER: f32 = 8.4;
const ROW: f32 = 20.0;
/// Where the editor stands in its window.
const LEFT: f32 = 30.0;
const TOP: f32 = 50.0;

struct Host {
    input: Entity<MultiLineInput>,
    letters: usize,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div().pl(px(LEFT)).pt(px(TOP)).size_full().child(
            div()
                .w(px(self.letters as f32 * LETTER + 1.0))
                .child(self.input.clone()),
        )
    }
}

type Heard = Rc<RefCell<Vec<MultiLineInputEvent>>>;

/// A focused editor in a window, as wide as so many letters, and what it told its owner.
fn open(
    cx: &mut TestAppContext,
    wire: &str,
    letters: usize,
) -> (
    Entity<MultiLineInput>,
    Heard,
    &'static mut VisualTestContext,
) {
    // The call the program makes for all widgets at once.
    cx.update(crate::widgets::register_key_bindings);
    let heard = Heard::default();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let input = cx.new(|cx| {
            MultiLineInput::new(window, cx)
                .placeholder("Message...")
                .names(|id| (id == "7").then(|| "ann".to_string()))
                .with_wire(wire)
        });
        let heard = heard.clone();
        cx.subscribe(&input, move |_, _, event: &MultiLineInputEvent, _| {
            heard.borrow_mut().push(event.clone());
        })
        .detach();
        Host { input, letters }
    });
    let cx = cx.clone().into_mut();
    let input = host.read_with(cx, |host, _| host.input.clone());
    cx.update(|window, cx| {
        // Focus is told only in the active window.
        window.activate_window();
        input.update(cx, |input, cx| input.focus(window, cx));
    });
    cx.run_until_parked();
    heard.borrow_mut().clear();
    (input, heard, cx)
}

fn shown(input: &Entity<MultiLineInput>, cx: &VisualTestContext) -> String {
    input.read_with(cx, |input, _| {
        check(input.model());
        show(input.model())
    })
}

/// The names of what was heard since the last time.
fn names(heard: &Heard) -> Vec<String> {
    heard
        .borrow_mut()
        .drain(..)
        .map(|event| {
            let name = format!("{event:?}");
            let end = name.find(['(', ' ']).unwrap_or(name.len());
            name[..end].to_string()
        })
        .collect()
}

/// The middle of the left edge of a letter.
fn at(row: usize, column: usize) -> Point<Pixels> {
    point(
        px(LEFT + column as f32 * LETTER + 1.0),
        px(TOP + (row as f32 + 0.5) * ROW),
    )
}

fn high(input: &Entity<MultiLineInput>, cx: &VisualTestContext) -> f32 {
    input.read_with(cx, |input, _| {
        f32::from(input.bounds().expect("drawn").size.height)
    })
}

#[gpui::test]
fn typing_goes_in_and_enter_is_told_to_the_owner_and_changes_nothing(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "", 40);
    cx.simulate_input("hi");
    assert_eq!(names(&heard), ["Changed", "Changed"]);
    cx.simulate_keystrokes("shift-enter");
    cx.simulate_input("you");
    assert_eq!(shown(&input, cx), "hi\nyou‸");
    names(&heard);
    cx.simulate_keystrokes("enter ctrl-enter alt-enter");
    assert_eq!(names(&heard), ["Submit", "Submit", "Submit"]);
    assert_eq!(shown(&input, cx), "hi\nyou‸");
}

#[gpui::test]
fn a_composition_is_shown_marked_and_committed_as_one_step(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "a", 40);
    let compose = |cx: &mut VisualTestContext, text: &str| {
        let units = text.encode_utf16().count();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, text, Some(units..units), window, cx);
                (
                    input.marked_text_range(window, cx),
                    input
                        .selected_text_range(false, window, cx)
                        .map(|s| s.range),
                )
            })
        })
    };
    assert_eq!(compose(cx, "😀"), (Some(1..3), Some(3..3)));
    assert_eq!(compose(cx, "にほ"), (Some(1..3), Some(3..3)));
    cx.simulate_keystrokes("enter");
    assert!(
        !names(&heard).contains(&"Submit".to_string()),
        "nothing is sent while composing"
    );
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_text_in_range(None, "日本", window, cx);
            assert_eq!(input.marked_text_range(window, cx), None);
        });
    });
    assert_eq!(shown(&input, cx), "a日本‸");
    cx.simulate_keystrokes("enter");
    assert_eq!(names(&heard), ["Changed", "Submit"]);
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(shown(&input, cx), "a‸");

    // Given up: the text is what it was, with no step added.
    compose(cx, "xyz");
    compose(cx, "");
    assert_eq!(shown(&input, cx), "a‸");
    assert_eq!(
        input.read_with(cx, |input, _| input.model().undo_depth()),
        0
    );
}

#[gpui::test]
fn the_input_method_gets_whole_characters_and_the_place_of_the_caret(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "a😀<@7>\nb", 40);
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            assert_eq!(input.text_length_utf16(window, cx), Some(6));
            let mut adjusted = None;
            // From between the units of the emoji to behind the pill.
            let text = input.text_for_range(2..4, &mut adjusted, window, cx);
            assert_eq!(
                (text.as_deref(), adjusted),
                (Some("😀\u{fffc}"), Some(1..4))
            );
            let bounds = input.bounds().expect("drawn");
            let place =
                |input: &mut MultiLineInput, units: usize, window: &mut Window, cx: &mut _| {
                    let range = units..units;
                    input
                        .bounds_for_range(range, bounds, window, cx)
                        .expect("laid out")
                        .origin
                };
            assert_eq!(place(input, 5, window, cx), point(px(LEFT), px(TOP + ROW)));
            assert_eq!(
                place(input, 3, window, cx),
                point(px(LEFT + 3.0 * LETTER), px(TOP))
            );
            assert_eq!(
                input.character_index_for_point(self::at(1, 1), window, cx),
                Some(6)
            );
            input.set_selected_text_range(1..4, window, cx);
        });
    });
    assert_eq!(shown(&input, cx), "a«😀<@7>»\nb");
}

#[gpui::test]
fn one_backspace_and_one_delete_take_a_pill(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "a <@7>", 40);
    cx.simulate_keystrokes("backspace");
    assert_eq!(shown(&input, cx), "a ‸");
    cx.simulate_keystrokes("ctrl-z left delete");
    assert_eq!(shown(&input, cx), "a ‸");
    cx.simulate_keystrokes("ctrl-z right shift-backspace ctrl-z left shift-delete");
    assert_eq!(shown(&input, cx), "a ‸");
}

#[gpui::test]
fn the_format_keys_wrap_and_unwrap(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "word", 40);
    for (key, marker) in [
        ("ctrl-b", "**"),
        ("ctrl-i", "*"),
        ("ctrl-u", "__"),
        ("ctrl-e", "`"),
        ("ctrl-shift-x", "~~"),
    ] {
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_keystrokes(key);
        assert_eq!(shown(&input, cx), format!("{marker}«word»{marker}"));
        cx.simulate_keystrokes(key);
        assert_eq!(shown(&input, cx), "«word»");
    }
}

#[gpui::test]
fn undo_and_redo_by_their_keys(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "", 40);
    cx.simulate_input("one");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.simulate_input(" two");
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(shown(&input, cx), "one‸");
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(shown(&input, cx), "‸");
    cx.simulate_keystrokes("ctrl-shift-z");
    assert_eq!(shown(&input, cx), "one‸");
    cx.simulate_keystrokes("ctrl-y");
    assert_eq!(shown(&input, cx), "one two‸");
}

#[gpui::test]
fn a_paste_of_several_lines_keeps_them_and_a_copy_brings_its_pills_back(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "ab", 40);
    cx.simulate_keystrokes("left");
    cx.write_to_clipboard(ClipboardItem::new_string("x\r\n\ty\n\nz".into()));
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(shown(&input, cx), "ax\n\ty\n\nz‸b");

    cx.update(|window, cx| input.update(cx, |input, cx| input.set_wire("hi <@7>!", window, cx)));
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    let clipboard = |cx: &VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(clipboard(cx).as_deref(), Some("hi @ann!"));
    cx.simulate_keystrokes("end ctrl-v");
    assert_eq!(shown(&input, cx), "hi <@7>!hi <@7>!‸");
    cx.simulate_keystrokes("ctrl-a ctrl-x");
    assert_eq!(shown(&input, cx), "‸");
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(shown(&input, cx), "hi <@7>!hi <@7>!‸");
    // The same letters from anywhere else than the clipboard's last copy are only letters.
    cx.write_to_clipboard(ClipboardItem::new_string("hi @ann".into()));
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    assert_eq!(shown(&input, cx), "hi @ann‸");
    // A message copied by another part of the program.
    cx.update(|_, cx| {
        let copied = super::super::Copied {
            plain: "@ann?".into(),
            wire: "<@7>?".into(),
        };
        copy_with_mentions(copied, cx);
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    assert_eq!(shown(&input, cx), "<@7>?‸");
}

#[gpui::test]
fn pictures_files_and_text_past_the_limit_go_to_the_owner(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "abc", 40);
    input.update(cx, |input, _| input.set_paste_limit(Some(10)));
    let picture = Image::from_bytes(ImageFormat::PNG, vec![1, 2, 3]);
    cx.write_to_clipboard(ClipboardItem::new_image(&picture));
    cx.simulate_keystrokes("ctrl-v");
    cx.write_to_clipboard(ClipboardItem {
        entries: vec![gpui::ClipboardEntry::ExternalPaths(ExternalPaths(
            ["/tmp/a.txt".into()].into_iter().collect(),
        ))],
    });
    cx.simulate_keystrokes("ctrl-v");
    cx.write_to_clipboard(ClipboardItem::new_string("1234567\r\n".into()));
    cx.simulate_keystrokes("ctrl-v");
    {
        let heard = heard.borrow();
        assert_eq!(heard.len(), 3);
        assert!(matches!(&heard[0], MultiLineInputEvent::PasteImages(p) if *p == [picture]));
        assert!(matches!(&heard[1], MultiLineInputEvent::PasteFiles(p) if p.0.len() == 1));
        assert!(matches!(&heard[2], MultiLineInputEvent::PasteLongText(t) if t == "1234567\n"));
    }
    assert_eq!(shown(&input, cx), "abc‸");
    cx.write_to_clipboard(ClipboardItem::new_string("1234567".into()));
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(shown(&input, cx), "abc1234567‸");
}

#[gpui::test]
fn the_mouse_places_the_caret_and_drags_a_selection_over_rows(cx: &mut TestAppContext) {
    // Rows of ten letters: "abcdefghij" | "klm" // "second"
    let (input, _, cx) = open(cx, "abcdefghijklm\nsecond", 10);
    let none = Modifiers::none();
    cx.simulate_click(at(0, 4), none);
    assert_eq!(shown(&input, cx), "abcd‸efghijklm\nsecond");
    cx.simulate_click(at(1, 1), none);
    assert_eq!(shown(&input, cx), "abcdefghijk‸lm\nsecond");
    cx.simulate_click(at(1, 9), none);
    assert_eq!(shown(&input, cx), "abcdefghijklm‸\nsecond");

    cx.simulate_mouse_down(at(0, 2), MouseButton::Left, none);
    cx.simulate_mouse_move(at(1, 1), MouseButton::Left, none);
    assert_eq!(shown(&input, cx), "ab«cdefghijk»lm\nsecond");
    cx.simulate_mouse_move(at(2, 3), MouseButton::Left, none);
    cx.simulate_mouse_up(at(2, 3), MouseButton::Left, none);
    assert_eq!(shown(&input, cx), "ab«cdefghijklm\nsec»ond");
    // The button is up: moving on changes nothing.
    cx.simulate_mouse_move(at(0, 0), None, none);
    assert_eq!(shown(&input, cx), "ab«cdefghijklm\nsec»ond");
    cx.simulate_click(at(2, 5), Modifiers::shift());
    assert_eq!(shown(&input, cx), "ab«cdefghijklm\nsecon»d");
}

#[gpui::test]
fn two_clicks_select_a_word_and_three_a_line(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "one two three\nfour", 40);
    for (clicks, expected) in [(2, "one «two» three\nfour"), (3, "«one two three»\nfour")] {
        cx.simulate_event(gpui::MouseDownEvent {
            position: at(0, 5),
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: clicks,
            first_mouse: false,
        });
        assert_eq!(shown(&input, cx), expected);
    }
}

#[gpui::test]
fn a_click_on_a_pill_goes_to_its_nearer_side(cx: &mut TestAppContext) {
    // Drawn as "a", then the six letters of " @ann ", then "b".
    let (input, _, cx) = open(cx, "a<@7>b", 40);
    for (column, expected) in [(2, "a‸<@7>b"), (6, "a<@7>‸b"), (8, "a<@7>b‸")] {
        cx.simulate_click(at(0, column), Modifiers::none());
        assert_eq!(shown(&input, cx), expected, "{column}");
    }
}

#[gpui::test]
fn the_arrows_and_home_and_end_follow_the_drawn_rows(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "abcdefghijklm\nsecond", 10);
    cx.simulate_keystrokes("up");
    assert_eq!(shown(&input, cx), "abcdefghijklm‸\nsecond");
    cx.simulate_keystrokes("up");
    assert_eq!(shown(&input, cx), "abcdef‸ghijklm\nsecond");
    cx.simulate_keystrokes("end");
    assert_eq!(shown(&input, cx), "abcdefghij‸klm\nsecond");
    cx.simulate_keystrokes("home");
    assert_eq!(shown(&input, cx), "‸abcdefghijklm\nsecond");
    cx.simulate_keystrokes("shift-down shift-end");
    assert_eq!(shown(&input, cx), "«abcdefghijklm»\nsecond");
    cx.simulate_keystrokes("ctrl-end ctrl-shift-home");
    assert_eq!(shown(&input, cx), "»abcdefghijklm\nsecond«");
}

#[gpui::test]
fn it_grows_to_ten_rows_and_then_scrolls_with_the_caret_in_view(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "", 10);
    let scroll =
        |cx: &VisualTestContext| input.read_with(cx, |input, _| f32::from(input.scroll_offset()));
    assert_eq!(high(&input, cx), ROW);
    for rows in 2..=12 {
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        assert_eq!(
            input.read_with(cx, |input, _| input.rows()),
            (rows, rows.min(10))
        );
        assert_eq!(high(&input, cx), rows.min(10) as f32 * ROW);
        assert_eq!(scroll(cx), rows.saturating_sub(10) as f32 * ROW);
    }
    // A line that wraps takes as many rows as it needs.
    cx.simulate_input("abcdefghijk");
    assert_eq!(input.read_with(cx, |input, _| input.rows()), (13, 10));
    assert_eq!(scroll(cx), 3.0 * ROW);
    // The view only moves once the caret leaves it.
    cx.simulate_keystrokes("up up up");
    assert_eq!(scroll(cx), 3.0 * ROW);
    cx.simulate_keystrokes("ctrl-home");
    assert_eq!(scroll(cx), 0.0);

    let wheel = |cx: &mut VisualTestContext, y: f32| {
        cx.simulate_event(ScrollEvent {
            position: at(3, 2),
            delta: ScrollDelta::Pixels(point(px(0.0), px(y))),
            ..ScrollEvent::default()
        });
    };
    wheel(cx, -30.0);
    assert_eq!(scroll(cx), 30.0);
    wheel(cx, -500.0);
    assert_eq!(scroll(cx), 3.0 * ROW);
    // A click lands on the row that is there now.
    cx.simulate_click(at(9, 0), Modifiers::none());
    assert_eq!(
        shown(&input, cx)
            .split('‸')
            .next()
            .map(|t| t.matches('\n').count()),
        Some(11)
    );
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.run_until_parked();
    assert_eq!((high(&input, cx), scroll(cx)), (ROW, 0.0));
}

#[gpui::test]
fn a_drag_past_the_edge_scrolls_on(cx: &mut TestAppContext) {
    let lines: Vec<String> = (0..30).map(|i| format!("line {i}")).collect();
    let (input, _, cx) = open(cx, &lines.join("\n"), 20);
    cx.simulate_keystrokes("ctrl-home");
    cx.simulate_mouse_down(at(0, 0), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(at(12, 0), MouseButton::Left, Modifiers::none());
    let scroll = input.read_with(cx, |input, _| input.scroll_offset());
    assert!(scroll > px(0.0));
    let selected = input.read_with(cx, |input, _| input.model().selection().range().end);
    assert!(selected > lines[..10].join("\n").len());
}

fn queries(heard: &Heard) -> Vec<(char, String)> {
    let query = |kind, query: MentionQuery| Some((kind, query.query));
    heard
        .borrow_mut()
        .drain(..)
        .filter_map(|event| match event {
            MultiLineInputEvent::MentionQueryStarted(q) => query('+', q),
            MultiLineInputEvent::MentionQueryChanged(q) => query('~', q),
            MultiLineInputEvent::MentionQueryEnded => Some(('-', String::new())),
            _ => None,
        })
        .collect()
}

fn told(list: &[(char, &str)]) -> Vec<(char, String)> {
    list.iter().map(|&(kind, q)| (kind, q.into())).collect()
}

#[gpui::test]
fn a_typed_mention_is_told_from_its_start_to_its_pick(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "", 40);
    cx.simulate_input("hi @an");
    {
        let heard = heard.borrow();
        let Some(MultiLineInputEvent::MentionQueryChanged(last)) = heard.last() else {
            panic!("{heard:?}");
        };
        assert_eq!(last.anchor.origin, point(px(LEFT + 3.0 * LETTER), px(TOP)));
        assert_eq!(last.anchor.size.height, px(ROW));
        assert!((f32::from(last.anchor.size.width) - 3.0 * LETTER).abs() < 0.01);
    }
    assert_eq!(queries(&heard), told(&[('+', ""), ('~', "a"), ('~', "an")]));
    cx.update(|window, cx| {
        let ann = Mention::from_id("7").expect("an id");
        input.update(cx, |input, cx| input.pick_mention(ann, window, cx));
    });
    assert_eq!(shown(&input, cx), "hi <@7> ‸");
    assert_eq!(queries(&heard), told(&[('-', "")]));

    // It ends with the caret elsewhere, and is there again when the caret comes back.
    cx.simulate_input("@b @c");
    queries(&heard);
    cx.simulate_keystrokes("ctrl-left");
    assert_eq!(queries(&heard), told(&[('~', "")]));
    cx.simulate_keystrokes("left left");
    assert_eq!(queries(&heard), told(&[('-', ""), ('+', "b")]));
    // It is over while the editor has no focus.
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    assert_eq!(queries(&heard), told(&[('-', "")]));
    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    cx.run_until_parked();
    assert_eq!(queries(&heard), told(&[('+', "b")]));
}

#[gpui::test]
fn an_open_popup_gets_the_keys_and_escape_closes_it_for_good(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "one\n", 40);
    cx.simulate_input("@a");
    input.update(cx, |input, cx| input.set_popup_open(true, cx));
    cx.run_until_parked();
    names(&heard);
    cx.simulate_keystrokes("down up enter tab");
    let keys: Vec<PopupKey> = heard
        .borrow_mut()
        .drain(..)
        .filter_map(|event| match event {
            MultiLineInputEvent::PopupKey(key) => Some(key),
            _ => None,
        })
        .collect();
    assert_eq!(
        keys,
        [PopupKey::Down, PopupKey::Up, PopupKey::Pick, PopupKey::Pick]
    );
    assert_eq!(shown(&input, cx), "one\n@a‸");
    // Shift+Enter stays a new line.
    cx.simulate_keystrokes("shift-enter");
    assert_eq!(shown(&input, cx), "one\n@a\n‸");
    cx.simulate_keystrokes("backspace");
    input.update(cx, |input, cx| input.set_popup_open(true, cx));
    cx.run_until_parked();
    names(&heard);

    cx.simulate_keystrokes("escape");
    assert_eq!(names(&heard), ["MentionQueryEnded"]);
    cx.simulate_input("nn");
    assert_eq!(names(&heard), ["Changed", "Changed"]);
    cx.simulate_keystrokes("enter escape");
    assert_eq!(names(&heard), ["Submit", "Escape"]);
    // Another @ is another query.
    cx.simulate_input(" @");
    assert_eq!(queries(&heard), told(&[('+', "")]));
}

#[gpui::test]
fn up_is_told_only_from_an_editor_without_any_content(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "", 40);
    cx.simulate_keystrokes("up");
    assert_eq!(names(&heard), ["ArrowUpInEmpty"]);
    cx.simulate_keystrokes("shift-up ctrl-up alt-up");
    assert!(names(&heard).is_empty());
    for wire in ["\n", " ", "<@7>"] {
        cx.update(|window, cx| input.update(cx, |input, cx| input.set_wire(wire, window, cx)));
        names(&heard);
        cx.simulate_keystrokes("up");
        assert!(names(&heard).is_empty(), "{wire:?}");
    }
}

#[gpui::test]
fn focus_is_told_and_a_disabled_editor_takes_nothing_and_calls_nothing_an_edit(
    cx: &mut TestAppContext,
) {
    let (input, heard, cx) = open(cx, "draft", 40);
    cx.update(|window, cx| {
        input.update(cx, |input, cx| input.set_disabled(true, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(names(&heard), ["Blurred"]);
    cx.simulate_click(at(0, 1), Modifiers::none());
    cx.simulate_input("x");
    cx.simulate_keystrokes("backspace enter ctrl-v");
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            assert!(!input.accepts_text_input(window, cx));
            input.replace_text_in_range(None, "x", window, cx);
            input.insert_text("x", window, cx);
            input.focus(window, cx);
            assert!(!input.focus_handle(cx).is_focused(window));
            input.set_disabled(false, window, cx);
            input.focus(window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(names(&heard), ["Focused"]);
    assert_eq!(shown(&input, cx), "draft‸");
}

#[gpui::test]
fn states_change_places_without_being_an_edit_and_a_send_leaves_nothing_to_undo(
    cx: &mut TestAppContext,
) {
    let (input, heard, cx) = open(cx, "", 40);
    cx.simulate_input("first");
    names(&heard);
    let put = |cx: &mut VisualTestContext, state| {
        cx.update(|window, cx| input.update(cx, |input, cx| input.replace_state(state, window, cx)))
    };
    let first = put(cx, EditorState::from_wire("second"));
    assert!(names(&heard).is_empty());
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(shown(&input, cx), "second‸");
    put(cx, first);
    cx.simulate_keystrokes("ctrl-z ctrl-y");
    assert_eq!(shown(&input, cx), "first‸");
    names(&heard);
    cx.update(|window, cx| input.update(cx, |input, cx| input.clear(window, cx)));
    assert_eq!(names(&heard), ["Changed"]);
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(shown(&input, cx), "‸");
}

#[gpui::test]
fn a_new_name_relabels_the_pills_that_are_there(cx: &mut TestAppContext) {
    let (input, heard, cx) = open(cx, "<@7>", 40);
    let end = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.bounds().expect("drawn");
                let place = input.bounds_for_range(1..1, bounds, window, cx);
                ((f32::from(place.expect("laid out").origin.x) - LEFT) / LETTER).round()
            })
        })
    };
    // " @ann " and " @annabel ".
    assert_eq!(end(cx), 6.0);
    input.update(cx, |input, cx| {
        input.set_names(|_| Some("annabel".into()), cx);
    });
    assert_eq!(end(cx), 10.0);
    assert!(names(&heard).is_empty());
}

#[gpui::test]
fn a_very_long_text_is_styled_after_a_rest(cx: &mut TestAppContext) {
    let (input, _, cx) = open(cx, "", 40);
    let passes = |cx: &VisualTestContext| input.read_with(cx, |input, _| input.styling_figures().1);
    let first = passes(cx);
    cx.simulate_input("ab");
    assert_eq!(passes(cx), first + 2, "a short text at every key");
    cx.update(|window, cx| {
        let long = "**x** ".repeat(8_000);
        input.update(cx, |input, cx| input.set_wire(&long, window, cx));
    });
    for _ in 0..5 {
        cx.simulate_input("y");
        cx.executor()
            .advance_clock(TYPING_REST - Duration::from_millis(1));
        cx.run_until_parked();
    }
    assert_eq!(
        passes(cx),
        first + 2,
        "none between keys that come sooner than the rest"
    );
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(passes(cx), first + 3);
}

#[gpui::test]
fn the_text_it_is_made_with_is_styled_and_can_be_selected_before_it_is_drawn(
    cx: &mut TestAppContext,
) {
    let (input, _, cx) = open(cx, "**a**", 40);
    assert_eq!(input.read_with(cx, |input, _| input.styling_figures().1), 1);
    let fresh = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut input = MultiLineInput::new(window, cx).with_wire("one two");
            input.set_selected_text_range(0..3, window, cx);
            input
        })
    });
    assert_eq!(shown(&fresh, cx), "«one» two");
}

#[gpui::test]
fn a_pill_has_the_colour_a_mention_has_in_a_message(cx: &mut TestAppContext) {
    use crate::widgets::markdown_view::{MarkdownSelection, MarkdownView, PreparedMarkdown};

    struct Message(MarkdownSelection);
    impl Render for Message {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let text = PreparedMarkdown::new("<@7>", Default::default());
            MarkdownView::new("message", text.into(), &self.0)
        }
    }

    fn backgrounds(cx: &mut VisualTestContext) -> Vec<gpui::Background> {
        let quads = cx.update(|window, _| window.painted_quads());
        quads.iter().map(|quad| quad.background).collect()
    }

    let tint: gpui::Background = crate::theme::mention_tint().into();
    let (_, _, editor) = open(cx, "<@7>", 40);
    assert!(backgrounds(editor).contains(&tint));
    let (_, message) = cx.add_window_view(|_, cx| Message(MarkdownSelection::new(cx)));
    message.run_until_parked();
    assert!(backgrounds(message).contains(&tint));
}

#[gpui::test]
fn an_emoji_of_several_signs_is_one_step_one_selection_and_one_click(cx: &mut TestAppContext) {
    for emoji in ["3️⃣", "🇯🇵", "👍🏽", "👨‍👩‍👧‍👦"] {
        let text = format!("a{emoji}{emoji}b");
        let stops = [0, 1, 1 + emoji.len(), 1 + 2 * emoji.len(), text.len()];
        let (input, _, cx) = open(cx, &text, 40);
        let head =
            |cx: &VisualTestContext| input.read_with(cx, |input, _| input.model().selection().head);
        cx.simulate_keystrokes("home");
        for stop in &stops[1..] {
            cx.simulate_keystrokes("right");
            assert_eq!(head(cx), *stop, "{emoji} forward");
        }

        let letters = text.chars().count();
        let mut seen = Vec::new();
        // No letter is wider than four of the usual ones.
        for step in 0..=letters * 16 {
            let place = at(0, 0) + point(px(step as f32 * LETTER / 4.0 - 1.0), px(0.0));
            cx.simulate_click(place, Modifiers::default());
            let now = head(cx);
            assert!(stops.contains(&now), "{emoji}: {now} at {step}");
            if seen.last() != Some(&now) {
                seen.push(now);
            }
        }
        assert_eq!(seen, stops, "{emoji}: every place can be clicked, in order");

        cx.simulate_keystrokes("home right shift-right ctrl-c");
        let copied = cx.read_from_clipboard().and_then(|copied| copied.text());
        assert_eq!(copied.as_deref(), Some(emoji));
        cx.simulate_keystrokes("backspace delete");
        assert_eq!(shown(&input, cx), "a‸b");
    }
}

/// The text system of the tests has one font, so the fonts themselves are asked for here.
#[gpui::test]
fn an_emoji_has_its_own_font_in_a_word_in_code_and_in_a_heading(cx: &mut TestAppContext) {
    let emoji = "3️⃣";
    let wire = format!("**a{emoji}** `b{emoji}`\n# {emoji}\nc{emoji}");
    let (input, _, cx) = open(cx, &wire, 40);
    let fonts = input.read_with(cx, |input, _| {
        let (layout, _) = input.drawn().expect("drawn");
        layout.fonts_of(emoji)
    });
    assert_eq!(fonts, vec![crate::emoji_font().family; 4]);
}

#[gpui::test]
fn a_plain_editor_keeps_everything_as_it_is_typed_on_one_line(cx: &mut TestAppContext) {
    cx.update(crate::widgets::register_key_bindings);
    let (host, cx) = cx.add_window_view(|window, cx| {
        let input = cx.new(|cx| MultiLineInput::new(window, cx).plain("a <@7>\nb", 13.0));
        Host { input, letters: 40 }
    });
    let input = host.read_with(cx, |host, _| host.input.clone());
    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    assert_eq!(input.read_with(cx, |input, _| input.wire()), "a <@7> b");
    // Typed, a mention is no pill, a new line a space, and the keys of markdown do nothing.
    cx.simulate_input(" **c** <@7>");
    cx.simulate_keystrokes("shift-enter ctrl-b");
    cx.simulate_input("@d");
    let (text, query) = input.read_with(cx, |input, _| {
        (input.model().text().to_owned(), input.mention_query())
    });
    assert_eq!(text, "a <@7> b **c** <@7> @d");
    assert!(query.is_none());
    cx.write_to_clipboard(ClipboardItem::new_string("\r\nand\ne".into()));
    cx.simulate_keystrokes("ctrl-v");
    let text = input.read_with(cx, |input, _| input.wire());
    assert_eq!(text, "a <@7> b **c** <@7> @d and e");
}
