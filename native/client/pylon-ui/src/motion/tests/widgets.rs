//! How the widgets appear and what moves in them. The clock is the test's.

use gpui::{Entity, FocusHandle, MouseButton, size};

use super::*;
use crate::{
    icons::Icon,
    widgets::{
        ContextMenu, IconButton, MenuAnchor, MenuEntry, Modal, Popover, SegmentedChoice,
        SegmentedOption, TabCall, TabIcon, TabItem, TabStrip, Toggle,
    },
};

fn moving(cx: &mut TestAppContext) {
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
}

fn without(change: impl FnOnce(&mut MotionSwitches), cx: &mut TestAppContext) {
    let mut switches = MotionSwitches::ALL_ON;
    change(&mut switches);
    cx.update(|cx| set_motion(switches, cx));
}

fn left(name: &'static str, cx: &mut VisualTestContext) -> f32 {
    f32::from(cx.debug_bounds(name).expect(name).left())
}

/// Lets all that moves come to its end, after which nobody may ask for a frame.
#[track_caller]
fn rest(cx: &mut VisualTestContext) {
    frame(1000, cx);
    frame(16, cx);
    assert!(!frame(16, cx), "something asks for frames without end");
}

struct Shows<V: 'static>(Entity<V>);

impl<V: Render> Render for Shows<V> {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn item(id: &str) -> MenuEntry {
    MenuEntry::Item {
        id: id.into(),
        label: id.into(),
        icon: None,
        checked: None,
        danger: false,
        disabled: false,
        shortcut: None,
    }
}

type Menu<'a> = (
    Entity<ContextMenu>,
    Rc<Cell<u32>>,
    &'a mut VisualTestContext,
);

fn menu(cx: &mut TestAppContext) -> Menu<'_> {
    let chosen = Rc::new(Cell::new(0));
    let count = chosen.clone();
    let (host, cx) = cx.add_window_view(|_, cx| {
        Shows(
            cx.new(|cx| ContextMenu::new(cx).on_action(move |_, _, _| count.set(count.get() + 1))),
        )
    });
    let menu = host.read_with(cx, |host, _| host.0.clone());
    (menu, chosen, cx)
}

fn open_menu(menu: &Entity<ContextMenu>, y: f32, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        menu.update(cx, |menu, cx| {
            let at = MenuAnchor::Point(point(px(100.0), px(y)));
            menu.open_at(at, None, vec![item("one"), item("two")], None, window, cx);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
fn a_menu_comes_down_and_takes_a_click_in_its_first_frame(cx: &mut TestAppContext) {
    moving(cx);
    let (menu, chosen, cx) = menu(cx);
    open_menu(&menu, 100.0, cx);
    assert_eq!(top("context-menu", cx), 96.0);
    let first = cx.debug_bounds("context-menu").unwrap();
    cx.simulate_click(
        first.origin + point(px(20.0), px(16.0)),
        Modifiers::default(),
    );
    assert_eq!(chosen.get(), 1);

    open_menu(&menu, 100.0, cx);
    let mut last = 96.0;
    for _ in 0..3 {
        assert!(frame(30, cx));
        let now = top("context-menu", cx);
        assert!(now > last, "{last} then {now}");
        last = now;
    }
    rest(cx);
    assert_eq!(top("context-menu", cx), 100.0);

    // Opened anew without having been closed, it comes anew.
    open_menu(&menu, 200.0, cx);
    assert_eq!(top("context-menu", cx), 196.0);
}

#[gpui::test]
fn a_menu_stands_in_its_first_frame_when_menus_do_not_move(cx: &mut TestAppContext) {
    without(|switches| switches.overlays = false, cx);
    let (menu, _, cx) = menu(cx);
    open_menu(&menu, 100.0, cx);
    assert_eq!(top("context-menu", cx), 100.0);
    assert!(!frame(16, cx));
}

#[gpui::test]
fn a_menu_over_its_button_rises_out_of_it(cx: &mut TestAppContext) {
    moving(cx);
    let (menu, _, cx) = menu(cx);
    cx.update(|window, cx| {
        menu.update(cx, |menu, cx| {
            let button = Bounds::new(point(px(100.0), px(300.0)), size(px(30.0), px(30.0)));
            menu.open_above(button, None, vec![item("one")], None, window, cx);
        });
    });
    cx.run_until_parked();
    let first = top("context-menu", cx);
    rest(cx);
    assert_eq!(first - top("context-menu", cx), 6.0);
}

type Dialog<'a> = (Entity<Modal>, Rc<Cell<u32>>, &'a mut VisualTestContext);

fn dialog(cx: &mut TestAppContext) -> Dialog<'_> {
    let clicks = Rc::new(Cell::new(0));
    let count = clicks.clone();
    let (host, cx) = cx.add_window_view(|_, cx| {
        Shows(cx.new(|cx| {
            Modal::new("Leave?", cx).body(move |_, _| {
                let count = count.clone();
                div()
                    .id("inside")
                    .debug_selector(|| "inside".to_string())
                    .size(px(60.0))
                    .on_click(move |_, _, _| count.set(count.get() + 1))
                    .into_any_element()
            })
        }))
    });
    let dialog = host.read_with(cx, |host, _| host.0.clone());
    cx.update(|window, cx| dialog.update(cx, |dialog, cx| dialog.open(0, None, window, cx)));
    cx.run_until_parked();
    (dialog, clicks, cx)
}

#[gpui::test]
fn a_dialog_rises_and_takes_a_click_in_its_first_frame(cx: &mut TestAppContext) {
    moving(cx);
    let (_, clicks, cx) = dialog(cx);
    let first = cx.debug_bounds("inside").unwrap();
    cx.simulate_click(first.center(), Modifiers::default());
    assert_eq!(clicks.get(), 1);
    assert!(frame(60, cx));
    let coming = top("inside", cx);
    rest(cx);
    let there = top("inside", cx);
    assert_eq!(f32::from(first.top()) - there, 10.0);
    assert!(coming > there && coming < there + 10.0);
}

#[gpui::test]
fn a_dialog_stands_in_its_first_frame_when_dialogs_do_not_move(cx: &mut TestAppContext) {
    without(|switches| switches.overlays = false, cx);
    let (_, _, cx) = dialog(cx);
    let first = top("inside", cx);
    assert!(!frame(16, cx));
    frame(1000, cx);
    assert_eq!(top("inside", cx), first);
}

#[gpui::test]
fn a_popover_comes_down_and_takes_a_click_in_its_first_frame(cx: &mut TestAppContext) {
    moving(cx);
    let clicks = Rc::new(Cell::new(0));
    let count = clicks.clone();
    let (host, cx) = cx.add_window_view(|_, cx| {
        Shows(cx.new(|cx| {
            Popover::new(cx).content(move |_, _| {
                let count = count.clone();
                div()
                    .id("inside")
                    .size(px(60.0))
                    .on_click(move |_, _, _| count.set(count.get() + 1))
                    .into_any_element()
            })
        }))
    });
    let popover = host.read_with(cx, |host, _| host.0.clone());
    cx.update(|window, cx| {
        let target = Bounds::new(point(px(50.0), px(50.0)), size(px(40.0), px(20.0)));
        popover.update(cx, |popover, cx| popover.open_for(target, None, window, cx));
    });
    cx.run_until_parked();
    let first = cx.debug_bounds("popover-panel").unwrap();
    cx.simulate_click(
        first.origin + point(px(30.0), px(30.0)),
        Modifiers::default(),
    );
    assert_eq!(clicks.get(), 1);
    rest(cx);
    assert_eq!(top("popover-panel", cx) - f32::from(first.top()), 4.0);
}

struct Controls {
    on: bool,
    chosen: usize,
    keys: FocusHandle,
}

impl Render for Controls {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (on, chosen) = (cx.entity(), cx.entity());
        let options = ["First", "The second one", "Third"].map(|it| SegmentedOption::new(it, it));
        div()
            .flex()
            .flex_col()
            .items_start()
            .track_focus(&self.keys)
            .child(Toggle::new("switch", self.on).on_change(move |now, _, cx| {
                on.update(cx, |this, cx| {
                    this.on = now;
                    cx.notify();
                });
            }))
            .child(
                SegmentedChoice::new("choice", options.to_vec(), self.chosen).on_change(
                    move |now, _, _, cx| {
                        chosen.update(cx, |this, cx| {
                            this.chosen = now;
                            cx.notify();
                        });
                    },
                ),
            )
    }
}

fn controls(cx: &mut TestAppContext) -> (Entity<Controls>, &mut VisualTestContext) {
    cx.add_window_view(|_, cx| Controls {
        on: false,
        chosen: 0,
        keys: cx.focus_handle(),
    })
}

#[gpui::test]
fn the_knob_of_a_switch_glides_a_little_too_far_and_back(cx: &mut TestAppContext) {
    moving(cx);
    let (view, cx) = controls(cx);
    let off = left("toggle-knob", cx);
    let at = cx.debug_bounds("toggle-switch").unwrap().center();
    cx.simulate_click(at, Modifiers::default());
    assert!(view.read_with(cx, |view, _| view.on), "it is on at once");
    assert_eq!(left("toggle-knob", cx), off);
    assert!(frame(40, cx));
    let coming = left("toggle-knob", cx);
    assert!(coming > off && coming < off + 18.0);
    let mut furthest = coming;
    for _ in 0..13 {
        frame(10, cx);
        furthest = furthest.max(left("toggle-knob", cx));
    }
    assert!(furthest > off + 18.0, "{off} to {furthest}");
    rest(cx);
    assert_eq!(left("toggle-knob", cx), off + 18.0);
}

#[gpui::test]
fn the_lit_field_glides_to_the_chosen_segment(cx: &mut TestAppContext) {
    moving(cx);
    let (view, cx) = controls(cx);
    assert!(cx.debug_bounds("segment-lit").is_none());
    let choose = |chosen, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.chosen = chosen;
            cx.notify();
        });
        cx.run_until_parked();
    };
    choose(1, cx);
    let first = cx.debug_bounds("segment-lit").expect("on its way");
    frame(60, cx);
    let coming = cx.debug_bounds("segment-lit").expect("on its way");
    assert!(coming.left() > first.left() && coming.size.width > first.size.width);
    // Chosen anew on its way, it turns where it is.
    choose(0, cx);
    let turned = cx.debug_bounds("segment-lit").expect("on its way");
    assert!((turned.left() - coming.left()).abs() < px(0.5));
    rest(cx);
    assert!(cx.debug_bounds("segment-lit").is_none());
}

#[gpui::test]
fn switches_and_choices_stand_when_nothing_moves(cx: &mut TestAppContext) {
    without(|switches| switches.enabled = false, cx);
    let (view, cx) = controls(cx);
    let off = left("toggle-knob", cx);
    view.update(cx, |view, cx| {
        (view.on, view.chosen) = (true, 2);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(left("toggle-knob", cx), off + 18.0);
    assert!(cx.debug_bounds("segment-lit").is_none());
    assert!(!frame(16, cx));
}

fn tab(id: u64) -> TabItem {
    TabItem::new(id, format!("Tab {id}"), TabIcon::Glyph(Icon::Message))
}

fn strip(cx: &mut TestAppContext) -> (Entity<TabStrip>, &mut VisualTestContext) {
    let (strip, cx) = cx.add_window_view(|_, cx| {
        let mut strip = TabStrip::new(cx);
        strip.set_tabs((1..=4).map(tab).collect(), cx);
        strip
    });
    cx.simulate_resize(size(px(900.0), px(200.0)));
    cx.run_until_parked();
    (strip, cx)
}

fn lefts(cx: &mut VisualTestContext) -> [f32; 3] {
    ["tab-1", "tab-2", "tab-3"].map(|name| left(name, cx))
}

#[gpui::test]
fn tabs_slide_aside_for_a_dragged_one_and_it_lands_where_they_make_room(cx: &mut TestAppContext) {
    moving(cx);
    let (strip, cx) = strip(cx);
    let [one, two, three] = lefts(cx);
    let from = point(px(one + 50.0), px(20.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    for x in [one + 80.0, two + 120.0, three + 120.0] {
        cx.simulate_mouse_move(
            point(px(x), px(20.0)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.run_until_parked();
    }
    // Drawn where they were; the place it would land at counts them where they go.
    let dragged = strip.read_with(cx, |strip, _| strip.tabs()[0].clone());
    let landing = |cx: &mut VisualTestContext| {
        let at = point(px(three + 120.0), px(20.0));
        strip.read_with(cx, |strip, _| strip.insertion_index(&dragged, at))
    };
    assert_eq!(landing(cx), Some(2));
    let mut last = [two, three];
    for _ in 0..3 {
        assert!(frame(30, cx));
        let [_, now_two, now_three] = lefts(cx);
        assert!(now_two < last[0] && now_three < last[1], "{last:?}");
        assert_eq!(landing(cx), Some(2), "it does not change with what moves");
        last = [now_two, now_three];
    }
    rest(cx);
    assert_eq!(lefts(cx), [three, one, two]);
    cx.simulate_mouse_up(
        point(px(three + 120.0), px(20.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
}

#[gpui::test]
fn tabs_close_up_when_one_goes_and_stand_when_one_comes(cx: &mut TestAppContext) {
    moving(cx);
    let (strip, cx) = strip(cx);
    let [one, two, three] = lefts(cx);
    let set = |ids: &[u64], cx: &mut VisualTestContext| {
        let tabs = ids.iter().copied().map(tab).collect();
        strip.update(cx, |strip, cx| strip.set_tabs(tabs, cx));
        cx.run_until_parked();
    };
    set(&[1, 3, 4], cx);
    assert_eq!([left("tab-1", cx), left("tab-3", cx)], [one, three]);
    frame(60, cx);
    let coming = left("tab-3", cx);
    assert!(coming < three && coming > two);
    rest(cx);
    assert_eq!(left("tab-3", cx), two);
    set(&[1, 2, 3, 4], cx);
    assert_eq!(lefts(cx), [one, two, three]);
    assert!(!frame(16, cx));
}

#[gpui::test]
fn tabs_take_their_places_at_once_when_they_do_not_move(cx: &mut TestAppContext) {
    without(|switches| switches.tabs = false, cx);
    let (strip, cx) = strip(cx);
    let two = left("tab-2", cx);
    strip.update(cx, |strip, cx| {
        strip.set_tabs(vec![tab(1), tab(3), tab(4)], cx);
    });
    cx.run_until_parked();
    assert_eq!(left("tab-3", cx), two);
    assert!(!frame(16, cx));
}

#[gpui::test]
fn the_phone_of_a_call_pops_once_and_then_the_views_are_drawn_no_more(cx: &mut TestAppContext) {
    moving(cx);
    let (strip, cx) = strip(cx);
    let call = |call, cx: &mut VisualTestContext| {
        let with_call = TabItem {
            call: Some(call),
            ..tab(1)
        };
        strip.update(cx, |strip, cx| {
            strip.set_tabs(vec![with_call, tab(2), tab(3), tab(4)], cx);
        });
        cx.run_until_parked();
    };
    // Breathing goes on for as long as the call: the window does it without drawing the views.
    call(TabCall::Live, cx);
    assert!(frame(16, cx));
    rest(cx);
    // Joining it changes the icon, and is no new call.
    call(TabCall::Joined, cx);
    assert!(!frame(16, cx));
}

struct Turning(bool);

impl Render for Turning {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let degrees = if self.0 { 45.0 } else { 0.0 };
        let turns = Pace::Curve(ms(280), EASE);
        IconButton::new("plus", Icon::Plus).icon_turn(degrees, turns, Moves::Overlays)
    }
}

/// How far it is turned is not to be read here, only that it is on its way and for how long.
#[gpui::test]
fn the_icon_of_a_button_turns_for_its_time_and_its_plate_stands(cx: &mut TestAppContext) {
    for on in [true, false] {
        without(|switches| switches.overlays = on, cx);
        let (view, cx) = cx.add_window_view(|_, _| Turning(false));
        assert!(!frame(16, cx), "it is not turning when it is drawn first");
        let plate = cx.debug_bounds("plus-plate").unwrap();
        for turned in [true, false] {
            view.update(cx, |view, cx| {
                view.0 = turned;
                cx.notify();
            });
            cx.run_until_parked();
            for _ in 0..4 {
                assert_eq!(frame(70, cx), on);
                assert_eq!(cx.debug_bounds("plus-plate").unwrap(), plate);
            }
            assert!(!frame(16, cx));
        }
    }
}
