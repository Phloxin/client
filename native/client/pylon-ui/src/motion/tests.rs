use std::{cell::Cell, rc::Rc};

use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, div, prelude::*};

use super::*;

mod widgets;

const fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[test]
fn curves_give_the_values_css_gives() {
    for (curve, t, value) in [
        (EASE, 0.25, 0.40851),
        (EASE, 0.5, 0.80240),
        (EASE, 0.75, 0.96046),
        (EASE_IN, 0.5, 0.31536),
        (EASE_OUT, 0.5, 0.68464),
        (EASE_IN_OUT, 0.25, 0.12916),
        (EASE_IN_OUT, 0.5, 0.5),
        (SETTLE, 0.25, 0.76112),
        (OVERSHOOT, 0.5, 1.08740),
        (SHIFT, 0.5, 0.92958),
    ] {
        let got = curve.at(t);
        assert!((got - value).abs() < 0.001, "{curve:?} at {t}: {got}");
    }
}

#[test]
fn a_curve_begins_at_0_and_ends_at_1_exactly_and_goes_beyond_only_between() {
    for curve in [
        EASE,
        EASE_IN,
        EASE_OUT,
        EASE_IN_OUT,
        SETTLE,
        OVERSHOOT,
        SHIFT,
    ] {
        for (t, value) in [(-1.0, 0.0), (0.0, 0.0), (1.0, 1.0), (7.0, 1.0)] {
            assert_eq!(curve.at(t), value, "{curve:?} at {t}");
        }
    }
    let highest = (0..100).map(|t| OVERSHOOT.at(t as f32 / 100.0));
    assert!(highest.fold(0.0, f32::max) > 1.05);
}

/// Its x stands still in the middle, where Newton's steps find no slope.
#[test]
fn a_curve_that_is_flat_in_the_middle_is_solved_too() {
    let flat = Curve(1.0, 0.0, 0.0, 1.0);
    assert!((flat.at(0.5) - 0.5).abs() < 0.01);
    let mut last = 0.0;
    for t in 1..=1000 {
        let now = flat.at(t as f32 / 1000.0);
        assert!(now >= last - 1e-3, "at {t}: {last} then {now}");
        last = now;
    }
}

#[test]
fn a_glide_aimed_again_half_way_goes_on_from_where_it_is() {
    let start = Instant::now();
    let (lasts, curve) = (ms(120), EASE);
    let mut glide = Glide::resting(1.0);
    assert_eq!(glide.at(start, lasts, curve), (1.0, false));
    glide.aim(0.0, start, lasts, curve);
    assert_eq!(glide.at(start, lasts, curve), (1.0, true));
    let half = start + ms(60);
    let (there, moving) = glide.at(half, lasts, curve);
    assert!(moving && (there - 0.1976).abs() < 0.001, "{there}");

    // Aimed where it is going already, it does not begin anew.
    glide.aim(0.0, half, lasts, curve);
    assert_eq!(glide.at(half, lasts, curve), (there, true));

    glide.aim(1.0, half, lasts, curve);
    assert_eq!(glide.at(half, lasts, curve), (there, true));
    let (later, _) = glide.at(half + ms(60), lasts, curve);
    assert!(later > there && later < 1.0);
    assert_eq!(glide.at(half + lasts, lasts, curve), (1.0, false));
}

#[test]
fn arrivals_are_on_their_way_for_their_time_and_then_forgotten() {
    let start = Instant::now();
    let mut arrivals = Arrivals::new(ms(200));
    assert!(!arrivals.sweep(start));
    arrivals.arrive("first", start);
    arrivals.arrive("second", start + ms(100));
    let at = |arrivals: &Arrivals<_>, key, now| arrivals.progress(&key, start + ms(now));
    assert_eq!(at(&arrivals, "first", 0), Some(0.0));
    assert_eq!(at(&arrivals, "first", 100), Some(0.5));
    assert_eq!(at(&arrivals, "first", 200), None);
    assert_eq!(at(&arrivals, "never", 0), None);
    assert!(arrivals.sweep(start + ms(200)));
    assert_eq!(at(&arrivals, "second", 200), Some(0.5));
    // Swept, it is gone, and does not come back when the clock is asked about the past.
    assert_eq!(at(&arrivals, "first", 100), None);
    assert!(!arrivals.sweep(start + ms(300)));
    arrivals.arrive("third", start);
    arrivals.clear();
    assert_eq!(at(&arrivals, "third", 0), None);
}

#[test]
fn a_spring_comes_to_rest_and_says_so() {
    for spring in [SPRING, SPRING_SOFT] {
        let pace = Pace::Spring(spring);
        assert_eq!(pace.at(Duration::ZERO), (0.0, true));
        let (early, moving) = pace.at(ms(60));
        assert!(moving && (0.3..0.9).contains(&early), "{early}");
        assert_eq!(pace.at(ms(600)), (1.0, false));
    }
}

#[gpui::test]
fn each_switch_stops_its_own_kind_and_the_first_and_the_system_stop_all(cx: &mut TestAppContext) {
    type Switch = fn(&mut MotionSwitches) -> &mut bool;
    let kinds: [(Moves, Switch); 8] = [
        (Moves::SwitchViews, |s| &mut s.switch_views),
        (Moves::UserJoin, |s| &mut s.user_join),
        (Moves::ChannelList, |s| &mut s.channel_list),
        (Moves::NewMessages, |s| &mut s.new_messages),
        (Moves::Overlays, |s| &mut s.overlays),
        (Moves::StreamFocus, |s| &mut s.stream_focus),
        (Moves::Tabs, |s| &mut s.tabs),
        (Moves::CallBar, |s| &mut s.call_bar),
    ];
    let all = || kinds.iter().map(|(kind, _)| *kind).chain([Moves::Always]);
    cx.update(|cx| {
        assert!(all().all(|kind| !moves(kind, cx)), "before any were set");
        set_motion(MotionSwitches::ALL_ON, cx);
        assert!(all().all(|kind| moves(kind, cx)));
        for (off, switch) in kinds {
            let mut switches = MotionSwitches::ALL_ON;
            *switch(&mut switches) = false;
            set_motion(switches, cx);
            for kind in all() {
                assert_eq!(moves(kind, cx), kind != off, "{kind:?} without {off:?}");
            }
        }
        for stop in [
            MotionSwitches {
                enabled: false,
                ..MotionSwitches::ALL_ON
            },
            MotionSwitches {
                system_reduces: true,
                ..MotionSwitches::ALL_ON
            },
        ] {
            set_motion(stop, cx);
            assert!(all().all(|kind| !moves(kind, cx)), "{stop:?}");
        }
    });
}

/// Two boxes under each other, the first of which appears.
struct Appears {
    run: u64,
    clicks: Rc<Cell<u32>>,
}

const FADE_DOWN: Enter = Enter {
    from: Point {
        x: px(0.0),
        y: px(-20.0),
    },
    opacity: Pace::Curve(ms(100), EASE_OUT),
    place: Pace::Curve(ms(200), EASE_OUT),
};

impl Render for Appears {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        let first = div()
            .id("first")
            .debug_selector(|| "first".to_string())
            .size(px(40.0))
            .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
        div()
            .pt(px(50.0))
            .child(enter(
                first,
                "enter",
                self.run,
                FADE_DOWN,
                Moves::Overlays,
                cx,
            ))
            .child(div().debug_selector(|| "second".to_string()).size(px(40.0)))
    }
}

fn top(name: &'static str, cx: &mut VisualTestContext) -> f32 {
    f32::from(cx.debug_bounds(name).unwrap().top())
}

/// The next frame, `later` milliseconds on. Says whether anybody had asked for it.
fn frame(later: u64, cx: &mut VisualTestContext) -> bool {
    cx.executor().advance_clock(ms(later));
    let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    asked > 0
}

#[gpui::test]
fn what_appears_is_drawn_on_its_way_while_its_neighbour_stands_and_then_asks_for_nothing(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let clicks = Rc::new(Cell::new(0));
    let (view, cx) = cx.add_window_view(|_, _| Appears {
        run: 0,
        clicks: clicks.clone(),
    });
    assert_eq!(top("first", cx), 30.0);
    assert_eq!(top("second", cx), 90.0);

    // It takes a click where it is drawn, before it has moved at all.
    cx.simulate_click(point(px(20.0), px(35.0)), Modifiers::default());
    assert_eq!(clicks.get(), 1);

    let mut last = 30.0;
    for _ in 0..3 {
        assert!(frame(50, cx));
        let now = top("first", cx);
        assert!(now > last && now < 50.0, "{last} then {now}");
        assert_eq!(top("second", cx), 90.0);
        last = now;
    }
    assert!(frame(50, cx));
    assert_eq!(top("first", cx), 50.0);
    assert!(!frame(16, cx), "nothing moves, and nobody asks for a frame");

    // Another appearance plays again, drawn anew alone does not.
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(top("first", cx), 50.0);
    view.update(cx, |view, cx| {
        view.run += 1;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(top("first", cx), 30.0);
}

#[gpui::test]
fn what_appears_stands_in_its_first_frame_when_its_kind_is_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let switches = MotionSwitches {
            overlays: false,
            ..MotionSwitches::ALL_ON
        };
        set_motion(switches, cx);
    });
    let (_, cx) = cx.add_window_view(|_, _| Appears {
        run: 0,
        clicks: Rc::default(),
    });
    assert_eq!(top("first", cx), 50.0);
    assert!(!frame(16, cx));
}

#[test]
fn a_swing_displaced_on_its_way_keeps_its_place_and_its_speed() {
    let start = Instant::now();
    let pace = Pace::Spring(SPRING);
    let mut swing = Swing::resting(0.0);
    assert_eq!(swing.at(start), (0.0, false));
    swing.displace(100.0, start, pace);
    assert_eq!(swing.at(start), (100.0, true));

    let half = start + ms(60);
    let (there, moving) = swing.at(half);
    assert!(moving && there > 0.0 && there < 100.0, "{there}");
    let speed = there - swing.at(half + ms(1)).0;
    swing.displace(100.0, half, pace);
    assert_eq!(swing.at(half), (there + 100.0, true));
    let after = there + 100.0 - swing.at(half + ms(1)).0;
    assert!(after >= speed && speed > 0.5, "{speed} then {after}");
    assert_eq!(swing.at(half + ms(800)), (0.0, false));
}

#[test]
fn a_fold_opens_and_closes_from_where_it_is_and_what_is_in_it_goes_first() {
    let start = Instant::now();
    let mut fold = Fold::resting(true);
    fold.aim(true, start);
    assert_eq!(fold.at(start), (1.0, 1.0, false));
    fold.aim(false, start);
    assert_eq!(fold.at(start), (1.0, 1.0, true));
    let (share, opacity, _) = fold.at(start + ms(100));
    assert!(share > 0.1 && opacity == 0.0, "{share} {opacity}");
    let turned = start + ms(50);
    let (share, opacity, _) = fold.at(turned);
    fold.aim(true, turned);
    assert_eq!(fold.at(turned), (share, opacity, true));
    assert_eq!(fold.at(turned + ms(900)), (1.0, 1.0, false));
    fold.aim(false, turned + ms(900));
    assert_eq!(fold.at(turned + ms(1100)), (0.0, 0.0, false));
}

/// Boxes of 40 by 40 pixels under each other in the order given, over one that is no part of it.
struct Ordered {
    order: Vec<&'static str>,
    signal: u64,
    above: f32,
    stands: Option<&'static str>,
    noted: Rc<Cell<Bounds<Pixels>>>,
    clicked: Rc<Cell<&'static str>>,
}

impl Ordered {
    fn new(order: &[&'static str]) -> Self {
        Self {
            order: order.to_vec(),
            signal: 0,
            above: 0.0,
            stands: None,
            noted: Rc::default(),
            clicked: Rc::default(),
        }
    }
}

impl Render for Ordered {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let boxes: Vec<_> = self
            .order
            .iter()
            .map(|name| {
                let name = *name;
                let clicked = self.clicked.clone();
                let noted = self.noted.clone();
                let child = div()
                    .id(name)
                    .debug_selector(move || name.to_string())
                    .size(px(40.0))
                    .on_click(move |_, _, _| clicked.set(name));
                flip(
                    child,
                    name,
                    self.signal,
                    Pace::Spring(SPRING),
                    Axis::Vertical,
                    Moves::ChannelList,
                )
                .stands(self.stands == Some(name))
                .noted(move |bounds, _| {
                    if name == "a" {
                        noted.set(bounds);
                    }
                })
            })
            .collect();
        div()
            .child(div().h(px(self.above)))
            .children(boxes)
            .child(div().debug_selector(|| "last".to_string()).size(px(40.0)))
    }
}

#[gpui::test]
fn what_got_another_place_is_drawn_where_it_was_and_glides_from_there(cx: &mut TestAppContext) {
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (view, cx) = cx.add_window_view(|_, _| Ordered::new(&["a", "b", "c"]));
    assert_eq!((top("a", cx), top("b", cx)), (0.0, 40.0));
    assert!(!frame(16, cx));

    view.update(cx, |view, cx| {
        view.order = vec!["b", "c", "a"];
        view.signal += 1;
        cx.notify();
    });
    cx.run_until_parked();
    // The first frame of the new order shows the old one, and takes clicks where it is drawn.
    let tops = |cx: &mut _| [top("a", cx), top("b", cx), top("c", cx)];
    assert_eq!(tops(cx), [0.0, 40.0, 80.0]);
    let (noted, clicked) = view.read_with(cx, |view, _| (view.noted.get(), view.clicked.clone()));
    assert_eq!(noted.top(), px(80.0));
    cx.simulate_click(point(px(10.0), px(50.0)), Modifiers::default());
    assert_eq!(clicked.get(), "b");

    let mut before = tops(cx);
    for _ in 0..3 {
        assert!(frame(40, cx));
        let now = tops(cx);
        assert!(now[0] > before[0] && now[1] < before[1] && now[2] < before[2]);
        // What is displaced by the same way moves as one block, and what is no part of it stands.
        assert!((now[2] - now[1] - 40.0).abs() < 0.01);
        assert_eq!(top("last", cx), 120.0);
        before = now;
    }

    // Given its old place back on its way, nothing jumps.
    view.update(cx, |view, cx| {
        view.order = vec!["a", "b", "c"];
        view.signal += 1;
        cx.notify();
    });
    cx.run_until_parked();
    let now = tops(cx);
    for (now, before) in now.iter().zip(before) {
        assert!((now - before).abs() < 0.01, "{before} then {now}");
    }
    frame(900, cx);
    assert_eq!(tops(cx), [0.0, 40.0, 80.0]);
    assert!(!frame(16, cx), "nothing moves, and nobody asks for a frame");
}

#[gpui::test]
fn a_place_is_taken_at_once_without_a_new_signal_and_by_what_stands(cx: &mut TestAppContext) {
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (view, cx) = cx.add_window_view(|_, _| Ordered::new(&["a", "b"]));
    view.update(cx, |view, cx| {
        view.above = 25.0;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!((top("a", cx), top("b", cx)), (25.0, 65.0));
    assert!(!frame(16, cx));

    view.update(cx, |view, cx| {
        view.order = vec!["b", "a"];
        view.signal += 1;
        view.stands = Some("a");
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!((top("a", cx), top("b", cx)), (65.0, 65.0));

    // A scroll under way takes what glides along with it.
    view.update(cx, |view, cx| {
        view.above = 0.0;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!((top("a", cx), top("b", cx)), (40.0, 40.0));
}

#[gpui::test]
fn another_place_is_taken_at_once_when_its_kind_is_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let switches = MotionSwitches {
            channel_list: false,
            ..MotionSwitches::ALL_ON
        };
        set_motion(switches, cx);
    });
    let (view, cx) = cx.add_window_view(|_, _| Ordered::new(&["a", "b"]));
    view.update(cx, |view, cx| {
        view.order = vec!["b", "a"];
        view.signal += 1;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!((top("a", cx), top("b", cx)), (40.0, 0.0));
    assert!(!frame(16, cx));
}
