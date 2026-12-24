use std::cell::RefCell;

use gpui::{
    Entity, Modifiers, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, size,
};

use super::*;

type Events = Rc<RefCell<Vec<TabStripEvent>>>;

fn tab(id: TabKey) -> TabItem {
    TabItem::new(id, format!("Tab {id}"), TabIcon::Glyph(Icon::Message))
}

fn group_tab(id: TabKey, narrow: bool) -> TabItem {
    TabItem {
        group: true,
        narrow,
        closable: false,
        pinnable: false,
        ..tab(id)
    }
}

fn strip(
    tabs: Vec<TabItem>,
    width: f32,
    cx: &mut TestAppContext,
) -> (Entity<TabStrip>, Events, &mut VisualTestContext) {
    let events = Events::default();
    let seen = events.clone();
    let (strip, cx) = cx.add_window_view(|_, cx| {
        let mut strip = TabStrip::new(cx).on_event(move |event, _, _| {
            seen.borrow_mut().push(event.clone());
        });
        strip.set_tabs(tabs, cx);
        strip
    });
    cx.simulate_resize(size(px(width), px(200.0)));
    cx.run_until_parked();
    (strip, events, cx)
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn left_down(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
}

fn drag_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
}

fn left_up(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
}

fn hover(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.run_until_parked();
}

fn take(events: &Events) -> Vec<TabStripEvent> {
    events.take()
}

/// The index the last drag event told.
fn last_index(events: &Events) -> Option<usize> {
    match events.borrow().last() {
        Some(TabStripEvent::DragMoved { index, .. }) => *index,
        other => panic!("the last event is no drag move: {other:?}"),
    }
}

#[gpui::test]
fn a_click_activates(cx: &mut TestAppContext) {
    let (_, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    let at = bounds(cx, "tab-2").center();
    cx.simulate_click(at, Modifiers::none());
    assert_eq!(take(&events), [TabStripEvent::Activate { id: 2 }]);

    // Pressed on one tab and released off it, or on another: nothing.
    let other = bounds(cx, "tab-1").center();
    left_down(cx, at);
    left_up(cx, other);
    left_down(cx, at);
    left_up(cx, point(at.x, px(150.0)));
    assert_eq!(take(&events), []);
}

#[gpui::test]
fn the_cross_and_the_middle_button_close(cx: &mut TestAppContext) {
    let (_, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    // The cross is there once the pointer is on the tab.
    assert!(cx.debug_bounds("tab-close-2").is_none());
    let tab_2 = bounds(cx, "tab-2").center();
    hover(cx, tab_2);
    let cross = bounds(cx, "tab-close-2").center();
    cx.simulate_click(cross, Modifiers::none());
    assert_eq!(take(&events), [TabStripEvent::Close { id: 2 }]);

    cx.simulate_mouse_down(tab_2, MouseButton::Middle, Modifiers::none());
    assert_eq!(take(&events), []);
    cx.simulate_mouse_up(tab_2, MouseButton::Middle, Modifiers::none());
    assert_eq!(take(&events), [TabStripEvent::Close { id: 2 }]);
}

#[gpui::test]
fn the_connected_group_stands_first_and_cannot_be_closed(cx: &mut TestAppContext) {
    // Given in the wrong order on purpose.
    let tabs = vec![tab(1), group_tab(8, false), group_tab(9, true)];
    let (_, events, cx) = strip(tabs, 900.0, cx);
    let [chat, streams, own] = ["tab-8", "tab-9", "tab-1"].map(|tab| bounds(cx, tab));
    assert_eq!(chat.left(), px(0.0));
    assert_eq!(chat.size.width, px(192.0));
    assert_eq!(streams.left(), chat.right());
    assert_eq!(streams.size.width, px(96.0));
    assert_eq!(own.left(), streams.right() + px(8.0));

    for at in [chat.center(), streams.center()] {
        hover(cx, at);
        cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
    }
    assert_eq!(take(&events), []);
    for button in ["tab-close-8", "tab-close-9", "tab-pin-8", "tab-pin-9"] {
        assert!(cx.debug_bounds(button).is_none(), "{button}");
    }
}

#[gpui::test]
fn a_double_click_pins_a_preview_and_nothing_else(cx: &mut TestAppContext) {
    let preview = TabItem {
        preview: true,
        ..tab(1)
    };
    let (_, events, cx) = strip(vec![preview, tab(2)], 800.0, cx);
    for (selector, id, pins) in [("tab-1", 1, true), ("tab-2", 2, false)] {
        let position = bounds(cx, selector).center();
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position,
                modifiers: Modifiers::none(),
                button: MouseButton::Left,
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                position,
                modifiers: Modifiers::none(),
                button: MouseButton::Left,
                click_count,
            });
        }
        let mut expected = vec![TabStripEvent::Activate { id }; 2];
        if pins {
            expected.push(TabStripEvent::Pin { id });
        }
        assert_eq!(take(&events), expected);
    }
}

#[gpui::test]
fn the_pin_button_pins_and_unpins(cx: &mut TestAppContext) {
    let pinned = TabItem {
        pinned: true,
        ..tab(2)
    };
    let (_, events, cx) = strip(vec![tab(1), pinned], 800.0, cx);
    for (tab, button, event) in [
        ("tab-1", "tab-pin-1", TabStripEvent::Pin { id: 1 }),
        ("tab-2", "tab-pin-2", TabStripEvent::Unpin { id: 2 }),
    ] {
        let at = bounds(cx, tab).center();
        hover(cx, at);
        let at = bounds(cx, button).center();
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(take(&events), [event]);
    }
}

#[gpui::test]
fn a_right_click_asks_for_the_menu_where_it_was(cx: &mut TestAppContext) {
    let (_, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    let position = bounds(cx, "tab-2").center() + point(px(11.0), px(3.0));
    cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    assert_eq!(
        take(&events),
        [TabStripEvent::ContextMenu { id: 2, position }]
    );
}

#[gpui::test]
fn the_keyboard_activates_a_focused_tab(cx: &mut TestAppContext) {
    let (strip, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    strip.update_in(cx, |strip, window, cx| {
        let focus = strip.focus[&2].clone();
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter space shift-f10");
    let position = bounds(cx, "tab-2").bottom_left();
    assert_eq!(
        take(&events),
        [
            TabStripEvent::Activate { id: 2 },
            TabStripEvent::Activate { id: 2 },
            TabStripEvent::ContextMenu { id: 2, position },
        ]
    );
}

#[gpui::test]
fn a_press_is_no_drag_before_the_pointer_has_moved_four_pixels(cx: &mut TestAppContext) {
    let (_, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    let from = bounds(cx, "tab-1").center();
    left_down(cx, from);
    for step in [point(px(3.9), px(0.0)), point(px(-2.0), px(3.0))] {
        drag_to(cx, from + step);
    }
    assert_eq!(take(&events), []);
    // Released before that, it was a click.
    left_up(cx, from + point(px(2.0), px(0.0)));
    assert_eq!(take(&events), [TabStripEvent::Activate { id: 1 }]);

    left_down(cx, from);
    let position = from + point(px(4.0), px(0.0));
    drag_to(cx, position);
    assert_eq!(
        take(&events),
        [
            TabStripEvent::DragStarted { id: 1, position },
            TabStripEvent::DragMoved {
                id: 1,
                position,
                index: Some(0),
            },
        ]
    );
}

#[gpui::test]
fn a_drag_tells_the_place_before_and_after_each_tab(cx: &mut TestAppContext) {
    let (_, events, cx) = strip(vec![tab(1), tab(2), tab(3), tab(4)], 1000.0, cx);
    let start = bounds(cx, "tab-2").center();
    left_down(cx, start);
    drag_to(cx, start + point(px(6.0), px(0.0)));
    assert_eq!(last_index(&events), Some(1));

    // Each other tab, left and right of its middle as it stands at that moment.
    for (selector, before) in [("tab-1", 0), ("tab-3", 1), ("tab-4", 2)] {
        let middle = bounds(cx, selector).center();
        drag_to(cx, middle - point(px(1.0), px(0.0)));
        assert_eq!(last_index(&events), Some(before), "before {selector}");
        let middle = bounds(cx, selector).center();
        drag_to(cx, middle + point(px(1.0), px(0.0)));
        assert_eq!(last_index(&events), Some(before + 1), "after {selector}");
    }
    // The empty part of the bar is still the strip.
    let end = point(px(990.0), px(20.0));
    drag_to(cx, end);
    assert_eq!(last_index(&events), Some(3));
    take(&events);
    left_up(cx, end);
    assert_eq!(
        take(&events),
        [TabStripEvent::Dropped {
            id: 2,
            position: end,
            index: Some(3),
        }]
    );
}

#[gpui::test]
fn the_dragged_tab_is_shown_where_it_would_land_with_one_under_the_pointer(
    cx: &mut TestAppContext,
) {
    let (_, _, cx) = strip(vec![tab(1), tab(2), tab(3)], 1000.0, cx);
    let before = bounds(cx, "tab-1");
    let grabbed = point(px(20.0), px(20.0));
    left_down(cx, grabbed);
    assert!(cx.debug_bounds("tab-ghost").is_none());
    let to = point(px(560.0), px(100.0));
    drag_to(cx, point(px(560.0), px(20.0)));
    cx.run_until_parked();
    assert_eq!(bounds(cx, "tab-2").left(), before.left());
    assert!(bounds(cx, "tab-1").left() > bounds(cx, "tab-3").left());
    drag_to(cx, to);
    cx.run_until_parked();
    // Off the strip it goes back to its place, and the one under the pointer stays held where
    // it was taken.
    assert_eq!(bounds(cx, "tab-1"), before);
    let ghost = bounds(cx, "tab-ghost");
    assert_eq!(ghost.origin, to - grabbed);
    assert_eq!(ghost.size.width, before.size.width);
}

#[gpui::test]
fn no_tab_lands_before_or_inside_the_group_and_none_of_the_groups_after_it(
    cx: &mut TestAppContext,
) {
    let tabs = || vec![group_tab(8, false), group_tab(9, true), tab(1), tab(2)];
    let (_, events, cx) = strip(tabs(), 1000.0, cx);
    let start = bounds(cx, "tab-2").center();
    left_down(cx, start);
    for (x, index) in [(2.0, 2), (150.0, 2), (290.0, 2)] {
        drag_to(cx, point(px(x), px(20.0)));
        assert_eq!(last_index(&events), Some(index), "at {x}");
    }
    let past_1 = bounds(cx, "tab-1").center() + point(px(1.0), px(0.0));
    drag_to(cx, past_1);
    assert_eq!(last_index(&events), Some(3));
    left_up(cx, past_1);

    // A tab of the group stays within it.
    let start = bounds(cx, "tab-8").center();
    left_down(cx, start);
    drag_to(cx, point(px(990.0), px(20.0)));
    assert_eq!(last_index(&events), Some(1));
    drag_to(cx, point(px(1.0), px(20.0)));
    assert_eq!(last_index(&events), Some(0));
}

#[gpui::test]
fn off_the_strip_a_drag_goes_on_without_a_place(cx: &mut TestAppContext) {
    let (_, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    let start = bounds(cx, "tab-1").center();
    left_down(cx, start);
    drag_to(cx, start + point(px(8.0), px(0.0)));
    take(&events);
    let position = point(px(300.0), px(120.0));
    drag_to(cx, position);
    left_up(cx, position);
    assert_eq!(
        take(&events),
        [
            TabStripEvent::DragMoved {
                id: 1,
                position,
                index: None,
            },
            TabStripEvent::Dropped {
                id: 1,
                position,
                index: None,
            },
        ]
    );
}

#[gpui::test]
fn escape_a_lost_release_and_a_vanished_tab_cancel_a_drag(cx: &mut TestAppContext) {
    let (strip, events, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    let start = bounds(cx, "tab-1").center();
    let away = start + point(px(30.0), px(0.0));
    for how in ["escape", "lost release", "vanished"] {
        left_down(cx, start);
        drag_to(cx, away);
        take(&events);
        match how {
            "escape" => cx.simulate_keystrokes("escape"),
            "lost release" => hover(cx, away),
            _ => {
                strip.update(cx, |strip, cx| strip.set_tabs(vec![tab(2)], cx));
                drag_to(cx, start);
            }
        }
        assert_eq!(
            take(&events),
            [TabStripEvent::DragCancelled { id: 1 }],
            "{how}"
        );
        // Nothing is left of it: the release drops and activates nothing.
        drag_to(cx, start);
        left_up(cx, start);
        assert_eq!(take(&events), [], "{how}");
    }
}

#[gpui::test]
fn a_tab_from_another_strip_is_placed_and_shown(cx: &mut TestAppContext) {
    let (strip, _, cx) = strip(vec![tab(1), tab(2)], 800.0, cx);
    let guest = tab(7);
    let past_1 = bounds(cx, "tab-1").center() + point(px(1.0), px(0.0));
    let index = strip.read_with(cx, |strip, _| strip.insertion_index(&guest, past_1));
    assert_eq!(index, Some(1));
    strip.update(cx, |strip, cx| strip.set_guest(Some((guest, 1)), cx));
    cx.run_until_parked();
    let [one, seven, two] = ["tab-1", "tab-7", "tab-2"].map(|tab| bounds(cx, tab).left());
    assert!(one < seven && seven < two);
    strip.update(cx, |strip, cx| strip.set_guest(None, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-7").is_none());
}

#[gpui::test]
fn tabs_shrink_to_a_minimum_and_then_a_wheel_scrolls_them(cx: &mut TestAppContext) {
    let (strip, _, cx) = strip((1..=4).map(tab).collect(), 500.0, cx);
    let width = bounds(cx, "tab-1").size.width;
    assert!(width > px(80.0) && width < px(192.0), "{width:?}");

    strip.update(cx, |strip, cx| {
        strip.set_tabs((1..=10).map(tab).collect(), cx);
    });
    cx.run_until_parked();
    let before = bounds(cx, "tab-1");
    assert_eq!((before.left(), before.size.width), (px(0.0), px(80.0)));
    cx.simulate_event(ScrollEvent {
        position: before.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-60.0))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(bounds(cx, "tab-1").left(), px(-60.0));
}

#[gpui::test]
fn the_active_tab_is_scrolled_into_view_when_it_changes(cx: &mut TestAppContext) {
    let tabs = |active| {
        (1..=10)
            .map(|id| TabItem {
                active: id == active,
                ..tab(id)
            })
            .collect::<Vec<_>>()
    };
    let (strip, _, cx) = strip(tabs(1), 500.0, cx);
    strip.update(cx, |strip, cx| strip.set_tabs(tabs(10), cx));
    cx.run_until_parked();
    assert_eq!(bounds(cx, "tab-10").right(), px(500.0));
    strip.update(cx, |strip, cx| strip.set_tabs(tabs(1), cx));
    cx.run_until_parked();
    assert_eq!(bounds(cx, "tab-1").left(), px(0.0));
}

#[gpui::test]
fn the_active_tab_stays_in_sight_when_the_strip_gets_narrower(cx: &mut TestAppContext) {
    let tabs = (1..=6)
        .map(|id| TabItem {
            active: id == 6,
            ..tab(id)
        })
        .collect();
    let (_, _, cx) = strip(tabs, 1200.0, cx);
    assert!(bounds(cx, "tab-6").right() <= px(1200.0));
    for width in [400.0, 250.0] {
        cx.simulate_resize(size(px(width), px(200.0)));
        cx.run_until_parked();
        let active = bounds(cx, "tab-6");
        assert!(
            active.left() >= px(0.0) && active.right() <= px(width),
            "{active:?} outside {width}"
        );
    }
}

// The count is kept only with debug assertions.
#[cfg(debug_assertions)]
// The count is kept only with debug assertions.
#[cfg(debug_assertions)]
// The count is kept only with debug assertions.
#[cfg(debug_assertions)]
// The count is kept only with debug assertions.
#[cfg(debug_assertions)]
// The count is kept only with debug assertions.
#[cfg(debug_assertions)]
// The count is kept only with debug assertions.
// The count is kept only with debug assertions.
#[cfg(debug_assertions)]
#[gpui::test]
fn a_title_with_a_keycap_is_drawn_with_its_emoji_apart(cx: &mut TestAppContext) {
    use crate::emoji_text::emoji_texts_made;
    let named = |title: &str| TabItem {
        title: title.to_owned().into(),
        ..tab(1)
    };
    let before = emoji_texts_made();
    let (strip, _, cx) = strip(vec![named("room 3")], 800.0, cx);
    assert_eq!(emoji_texts_made(), before);
    strip.update(cx, |strip, cx| strip.set_tabs(vec![named("room 3️⃣")], cx));
    cx.run_until_parked();
    assert!(emoji_texts_made() > before);
}
