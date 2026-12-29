use std::cell::RefCell;

use gpui::{Modifiers, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext};

use super::*;

type Events = Rc<RefCell<Vec<EmojiPickerEvent>>>;

fn picker(
    without_flag_glyphs: bool,
    cx: &mut TestAppContext,
) -> (Entity<EmojiPicker>, Events, &mut VisualTestContext) {
    cx.update(super::super::register_key_bindings);
    let events = Events::default();
    let seen = events.clone();
    let (picker, cx) = cx.add_window_view(|_, cx| {
        EmojiPicker::new(without_flag_glyphs, cx)
            .on_event(move |event, _, _| seen.borrow_mut().push(*event))
    });
    picker.update_in(cx, |picker, window, cx| picker.open(window, cx));
    cx.run_until_parked();
    (picker, events, cx)
}

fn center(cx: &mut VisualTestContext, selector: &'static str) -> Point<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
        .center()
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = center(cx, selector);
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

fn heading(picker: &Entity<EmojiPicker>, cx: &mut VisualTestContext) -> String {
    picker.read_with(cx, |picker, _| picker.heading().to_string())
}

fn highlighted(picker: &Entity<EmojiPicker>, cx: &mut VisualTestContext) -> Option<&'static str> {
    picker.read_with(cx, |picker, _| Some(picker.highlighted()?.slug))
}

fn picked(events: &Events) -> Vec<&'static str> {
    events
        .take()
        .into_iter()
        .map(|event| match event {
            EmojiPickerEvent::Picked(emoji) => emoji.slug,
            EmojiPickerEvent::Dismissed => "(dismissed)",
        })
        .collect()
}

fn slug(category: usize, ix: usize) -> &'static str {
    pylon_emoji::categories(false)[category].emojis[ix].slug
}

#[gpui::test]
fn a_category_button_shows_its_emoji_from_the_top(cx: &mut TestAppContext) {
    let (picker, _, cx) = picker(false, cx);
    let names: Vec<_> = pylon_emoji::categories(false)
        .iter()
        .map(|category| category.name)
        .collect();
    assert_eq!(heading(&picker, cx), names[0]);
    let over_grid = center(cx, "emoji-grinning_face");
    cx.simulate_event(ScrollEvent {
        position: over_grid,
        delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("emoji-grinning_face").is_none());

    click(cx, "emoji-category-animals_nature");
    assert_eq!(heading(&picker, cx), names[2]);
    assert!(cx.debug_bounds("emoji-monkey_face").is_some());
    let scrolled = picker.read_with(cx, |picker, _| picker.scroll.offset().y);
    assert_eq!(scrolled, px(0.0));
}

#[gpui::test]
fn typing_searches_and_an_empty_field_goes_back_to_the_category(cx: &mut TestAppContext) {
    let (picker, _, cx) = picker(false, cx);
    click(cx, "emoji-category-food_drink");
    let category = heading(&picker, cx);

    cx.simulate_input("red heart");
    cx.run_until_parked();
    let found = pylon_emoji::search("red heart", false).len();
    assert!(found > 0);
    assert_eq!(heading(&picker, cx), format!("Results ({found})"));
    assert!(cx.debug_bounds("emoji-red_heart").is_some());
    assert!(cx.debug_bounds("emoji-category-food_drink").is_none());

    cx.simulate_input("zzz");
    cx.run_until_parked();
    assert_eq!(heading(&picker, cx), "Results (0)");
    assert!(picker.read_with(cx, |picker, _| picker.is_empty()));
    // There is nothing to go down to or to pick.
    cx.simulate_keystrokes("down enter");
    assert_eq!(highlighted(&picker, cx), None);

    cx.simulate_keystrokes("ctrl-a backspace");
    cx.run_until_parked();
    assert_eq!(heading(&picker, cx), category);
}

#[gpui::test]
fn the_arrows_move_through_the_grid_and_enter_picks(cx: &mut TestAppContext) {
    let (picker, events, cx) = picker(false, cx);
    cx.simulate_keystrokes("enter");
    assert_eq!(picked(&events), [""; 0]);

    cx.simulate_keystrokes("down");
    assert_eq!(highlighted(&picker, cx), Some(slug(0, 0)));
    cx.simulate_keystrokes("right right down left enter");
    assert_eq!(highlighted(&picker, cx), Some(slug(0, 9)));
    assert_eq!(picked(&events), [slug(0, 9)]);
    // It stays where it is, for another.
    cx.simulate_keystrokes("enter");
    assert_eq!(picked(&events), [slug(0, 9)]);
    // Up from the first row leaves the grid.
    cx.simulate_keystrokes("up up");
    assert_eq!(highlighted(&picker, cx), None);
}

#[gpui::test]
fn the_highlight_stops_at_the_last_emoji_and_is_scrolled_into_view(cx: &mut TestAppContext) {
    let (picker, _, cx) = picker(false, cx);
    let count = picker.read_with(cx, |picker, _| picker.len());
    for _ in 0..count.div_ceil(COLUMNS) + 3 {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let (highlighted, on_screen) = picker.read_with(cx, |picker, _| {
            (picker.highlighted.expect("one is"), picker.on_screen())
        });
        assert!(on_screen.contains(&highlighted));
    }
    cx.simulate_keystrokes("right right right right right right right right right");
    assert_eq!(highlighted(&picker, cx), Some(slug(0, count - 1)));
}

#[gpui::test]
fn without_a_highlight_the_side_arrows_move_the_caret(cx: &mut TestAppContext) {
    let (picker, _, cx) = picker(false, cx);
    cx.simulate_input("cat");
    cx.simulate_keystrokes("left left");
    let caret = picker.read_with(cx, |picker, cx| picker.search.read(cx).model.cursor());
    assert_eq!(caret, 1);
    cx.simulate_keystrokes("down right");
    let caret = picker.read_with(cx, |picker, cx| picker.search.read(cx).model.cursor());
    assert_eq!(caret, 1);
}

#[gpui::test]
fn a_click_picks_and_escape_dismisses(cx: &mut TestAppContext) {
    let (_, events, cx) = picker(false, cx);
    click(cx, "emoji-grinning_face");
    assert_eq!(picked(&events), ["grinning_face"]);
    cx.simulate_keystrokes("escape");
    assert_eq!(picked(&events), ["(dismissed)"]);
}

#[gpui::test]
fn opening_again_starts_over(cx: &mut TestAppContext) {
    let (picker, _, cx) = picker(false, cx);
    click(cx, "emoji-category-objects");
    cx.simulate_input("cat");
    picker.update_in(cx, |picker, window, cx| picker.open(window, cx));
    cx.run_until_parked();
    assert_eq!(heading(&picker, cx), pylon_emoji::categories(false)[0].name);
    cx.simulate_input("dog");
    assert!(heading(&picker, cx).starts_with("Results"));
}

#[gpui::test]
fn flags_without_a_glyph_are_left_out_on_request(cx: &mut TestAppContext) {
    for without in [false, true] {
        let (picker, _, cx) = picker(without, cx);
        click(cx, "emoji-category-flags");
        let flags = picker.read_with(cx, |picker, _| picker.len());
        assert_eq!(flags, if without { 8 } else { 270 });
        cx.simulate_input("flag japan");
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.is_empty()), without);
    }
}

#[gpui::test]
fn only_the_rows_on_screen_are_built(cx: &mut TestAppContext) {
    let (picker, _, cx) = picker(false, cx);
    let built = picker.read_with(cx, |picker, _| picker.on_screen());
    assert_eq!(built.start, 0);
    assert!(built.len() < 80, "{built:?}");
    // The view cuts the row it starts in and the one it ends in; both are built.
    let row_3 = row_top(3);
    assert_eq!(rows_on_screen(row_3 + 1.0, 2.0 * CELL, 1000), 3..6);
    assert_eq!(rows_on_screen(row_3, 2.0 * CELL, 1000), 3..5);
    // Past the end there is nothing.
    assert_eq!(rows_on_screen(100_000.0, 300.0, 20), 3..3);
}
