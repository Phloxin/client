use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Context, Entity, FocusHandle, IntoElement, Render, TestAppContext, Window, div, prelude::*,
    size,
};

use super::super::*;
use super::*;

const PICTURE: &str = "image-viewer-picture";
const LOADER: &str = "image-viewer-loader";

/// What is behind the viewer, with a control of its own that had the keyboard.
struct Host {
    behind: FocusHandle,
    behind_clicks: Rc<Cell<u32>>,
    viewer: Option<Entity<ImageViewer>>,
    heard: Heard<ImageViewerEvent>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.behind_clicks.clone();
        div()
            .size_full()
            .child(
                div()
                    .id("behind-control")
                    .track_focus(&self.behind)
                    .size(px(120.0))
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
            .children(self.viewer.clone())
    }
}

type Open<'a> = (
    Entity<Host>,
    Entity<ImageViewer>,
    Heard<ImageViewerEvent>,
    &'a mut VisualTestContext,
);

/// A viewer over a window of 1000 x 800, where a picture of 1600 x 1200 is fitted to 900 x 675.
fn open(cx: &mut TestAppContext, item: ImageItem) -> Open<'_> {
    let heard = Heard::default();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let behind = cx.focus_handle();
        window.focus(&behind, cx);
        Host {
            behind,
            behind_clicks: Rc::new(Cell::new(0)),
            viewer: None,
            heard: Heard::default(),
        }
    });
    cx.simulate_resize(size(px(1000.0), px(800.0)));
    let events = heard.clone();
    let viewer = cx.update(|window, cx| {
        window.activate_window();
        let owner = host.clone();
        let viewer = cx.new(|cx| {
            ImageViewer::new(item, window, cx).on_event(move |event, _, cx| {
                events.borrow_mut().push(*event);
                if *event == ImageViewerEvent::Close {
                    owner.update(cx, |host, cx| {
                        host.viewer = None;
                        cx.notify();
                    });
                }
            })
        });
        host.update(cx, |host, cx| {
            host.viewer = Some(viewer.clone());
            host.heard = heard.clone();
            cx.notify();
        });
        viewer
    });
    cx.run_until_parked();
    (host, viewer, heard, cx)
}

fn ready(key: &'static str) -> ImageItem {
    ImageItem {
        key: key.into(),
        name: "photo.png".into(),
        size: Some((1600, 1200)),
        picture: PictureState::Ready(picture(16, 12, 1)),
        ..Default::default()
    }
}

/// The second of three.
fn stepped(key: &'static str) -> ImageItem {
    ImageItem {
        gallery: true,
        position: Some((2, 3)),
        has_previous: true,
        has_next: true,
        ..ready(key)
    }
}

fn is_open(host: &Entity<Host>, cx: &VisualTestContext) -> bool {
    host.read_with(cx, |host, _| host.viewer.is_some())
}

#[gpui::test]
fn a_picture_opens_fitted_in_the_middle(cx: &mut TestAppContext) {
    let (_, _, _, cx) = open(cx, ready("a"));
    let shown = bounds(cx, PICTURE);
    assert_eq!(shown.size, size(px(900.0), px(675.0)));
    assert_eq!(shown.center(), at(500.0, 400.0));
    // The owner is told the same.
    let window = size(px(1000.0), px(800.0));
    assert_eq!(
        ImageViewer::fitted_size(&ready("a"), window),
        Some(shown.size)
    );

    // A smaller window fits it anew.
    cx.simulate_resize(size(px(600.0), px(500.0)));
    cx.run_until_parked();
    let shown = bounds(cx, PICTURE);
    assert_eq!(shown.center(), at(300.0, 250.0));
    assert!(shown.size.width < px(540.0));
}

#[gpui::test]
fn the_wheel_zooms_toward_the_pointer_and_back(cx: &mut TestAppContext) {
    let (_, _, _, cx) = open(cx, ready("a"));
    let rest = bounds(cx, PICTURE);
    let pointer = at(300.0, 250.0);
    // How far along the picture the pointer is, each way.
    let share = |shown: Bounds<Pixels>| {
        (
            (pointer.x - shown.left()) / shown.size.width,
            (pointer.y - shown.top()) / shown.size.height,
        )
    };
    let before = share(rest);
    for _ in 0..20 {
        wheel(cx, pointer, 1.0);
        let now = share(bounds(cx, PICTURE));
        assert!((now.0 - before.0).abs() < 1e-3 && (now.1 - before.1).abs() < 1e-3);
    }
    assert!(near(bounds(cx, PICTURE).size.width.into(), 8.0 * 900.0));
    for _ in 0..20 {
        wheel(cx, pointer, -1.0);
    }
    assert_eq!(bounds(cx, PICTURE), rest);
}

#[gpui::test]
fn dragging_moves_a_zoomed_picture_as_far_as_its_edge(cx: &mut TestAppContext) {
    let (host, _, heard, cx) = open(cx, ready("a"));
    let middle = at(500.0, 400.0);
    // Unzoomed it does not move.
    press(cx, middle);
    drag(cx, at(600.0, 450.0));
    release(cx, at(600.0, 450.0));
    assert_eq!(bounds(cx, PICTURE).center(), middle);

    wheel(cx, middle, 5.0);
    let zoomed = bounds(cx, PICTURE);
    press(cx, middle);
    drag(cx, at(560.0, 380.0));
    let moved = bounds(cx, PICTURE).center() - at(560.0, 380.0);
    assert!(moved.x.abs() < px(0.5) && moved.y.abs() < px(0.5));
    // Past the window's edge the drag goes on, and the picture stops at its own.
    drag(cx, at(5000.0, 380.0));
    let stopped = bounds(cx, PICTURE);
    assert!(near(stopped.left().into(), 50.0), "{stopped:?}");
    release(cx, at(5000.0, 380.0));
    drag(cx, at(400.0, 380.0));
    assert_eq!(bounds(cx, PICTURE), stopped);
    assert_eq!(stopped.size, zoomed.size);
    assert!(is_open(&host, cx));
    assert_eq!(heard.take(), []);
}

#[gpui::test]
fn a_click_beside_the_picture_closes_and_a_drag_that_ends_there_does_not(cx: &mut TestAppContext) {
    let (host, _, heard, cx) = open(cx, ready("a"));
    let beside = at(20.0, 400.0);
    // On the picture, from the picture to beside it, and from beside it to the picture.
    for (from, to) in [
        (at(500.0, 400.0), at(500.0, 400.0)),
        (at(500.0, 400.0), beside),
        (beside, at(500.0, 400.0)),
        (beside, at(20.0, 420.0)),
    ] {
        press(cx, from);
        drag(cx, to);
        release(cx, to);
        assert!(is_open(&host, cx), "{from:?} to {to:?}");
    }
    // Not at the end of a pan either, which may begin beside the picture.
    wheel(cx, at(500.0, 400.0), 2.0);
    press(cx, beside);
    drag(cx, at(40.0, 400.0));
    release(cx, at(40.0, 400.0));
    assert!(is_open(&host, cx));
    // On a control neither: the caption is no part of the backdrop.
    cx.simulate_click(at(30.0, 30.0), Modifiers::none());
    assert!(is_open(&host, cx));
    assert_eq!(heard.take(), []);

    cx.simulate_click(at(23.0, 402.0), Modifiers::none());
    assert_eq!(heard.take(), [ImageViewerEvent::Close]);
    assert!(!is_open(&host, cx));
}

#[gpui::test]
fn keys_step_and_close_and_give_the_keyboard_back(cx: &mut TestAppContext) {
    let (host, _, heard, cx) = open(cx, stepped("b"));
    cx.simulate_keystrokes("left right home end");
    assert_eq!(
        heard.take(),
        [
            GalleryMove::Previous,
            GalleryMove::Next,
            GalleryMove::First,
            GalleryMove::Last
        ]
        .map(ImageViewerEvent::Step)
    );
    let behind = host.read_with(cx, |host, _| host.behind.clone());
    assert!(!cx.update(|window, _| behind.is_focused(window)));
    cx.simulate_keystrokes("escape");
    assert_eq!(heard.take(), [ImageViewerEvent::Close]);
    assert!(cx.update(|window, _| behind.is_focused(window)));
}

#[gpui::test]
fn a_single_picture_has_nothing_to_step_to(cx: &mut TestAppContext) {
    let (_, _, heard, cx) = open(cx, ready("a"));
    cx.simulate_keystrokes("left right home end");
    assert_eq!(heard.take(), []);
    for part in [
        "image-viewer-previous",
        "image-viewer-next",
        "image-viewer-counter",
    ] {
        assert!(cx.debug_bounds(part).is_none(), "{part}");
    }
}

#[gpui::test]
fn every_button_tells_its_event(cx: &mut TestAppContext) {
    let (host, viewer, heard, cx) = open(cx, stepped("b"));
    for (part, event) in [
        (
            "image-viewer-previous",
            ImageViewerEvent::Step(GalleryMove::Previous),
        ),
        (
            "image-viewer-next",
            ImageViewerEvent::Step(GalleryMove::Next),
        ),
        ("image-viewer-download", ImageViewerEvent::Download),
    ] {
        click(cx, part);
        assert_eq!(heard.take(), [event], "{part}");
    }
    // At an end of the set, and while the download runs, nothing.
    viewer.update(cx, |viewer, cx| {
        let first = ImageItem {
            has_previous: false,
            position: Some((1, 3)),
            ..stepped("a")
        };
        viewer.set_item(first, cx);
        viewer.set_downloading(true, cx);
    });
    cx.run_until_parked();
    click(cx, "image-viewer-previous");
    click(cx, "image-viewer-download");
    cx.simulate_keystrokes("left home");
    assert_eq!(heard.take(), []);

    click(cx, "image-viewer-close");
    assert_eq!(heard.take(), [ImageViewerEvent::Close]);
    assert!(!is_open(&host, cx));
}

#[gpui::test]
fn the_picture_goes_back_to_rest_by_its_button_and_with_another_picture(cx: &mut TestAppContext) {
    let (_, viewer, _, cx) = open(cx, stepped("b"));
    let rest = bounds(cx, PICTURE);
    wheel(cx, at(300.0, 300.0), 3.0);
    let zoomed = bounds(cx, PICTURE);
    assert_ne!(zoomed, rest);
    click(cx, "image-viewer-reset");
    assert_eq!(bounds(cx, PICTURE), rest);

    // More of the same picture leaves the zoom alone.
    wheel(cx, at(300.0, 300.0), 3.0);
    viewer.update(cx, |viewer, cx| viewer.set_item(stepped("b"), cx));
    cx.run_until_parked();
    assert_eq!(bounds(cx, PICTURE), zoomed);
    viewer.update(cx, |viewer, cx| viewer.set_item(stepped("c"), cx));
    cx.run_until_parked();
    assert_eq!(bounds(cx, PICTURE), rest);
}

#[gpui::test]
fn tab_goes_round_inside_the_viewer(cx: &mut TestAppContext) {
    let (host, _, heard, cx) = open(cx, ready("a"));
    let behind = host.read_with(cx, |host, _| host.behind.clone());
    // Download, then Close: Reset is disabled while the picture is at rest.
    type_keys(cx, "tab enter tab tab enter shift-tab shift-tab enter");
    assert_eq!(heard.take(), [ImageViewerEvent::Download; 3]);
    assert!(!cx.update(|window, _| behind.is_focused(window)));

    // Reset disables itself, and the keys go on arriving.
    wheel(cx, at(500.0, 400.0), 1.0);
    type_keys(cx, "tab enter escape");
    assert_eq!(heard.take(), [ImageViewerEvent::Close]);
}

#[gpui::test]
fn the_loader_waits_for_150_ms(cx: &mut TestAppContext) {
    let loading = |key: &'static str| ImageItem {
        picture: PictureState::Loading,
        ..stepped(key)
    };
    let (_, viewer, _, cx) = open(cx, loading("a"));
    let pass = |cx: &mut VisualTestContext, ms| {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
    };
    let show = |cx: &mut VisualTestContext, item| {
        viewer.update(cx, |viewer, cx| viewer.set_item(item, cx));
        cx.run_until_parked();
    };
    pass(cx, 149);
    assert!(cx.debug_bounds(LOADER).is_none());
    // News of the same picture does not start the wait again.
    show(cx, loading("a"));
    pass(cx, 1);
    assert!(cx.debug_bounds(LOADER).is_some());

    // Another picture has a wait of its own.
    show(cx, loading("b"));
    assert!(cx.debug_bounds(LOADER).is_none());
    pass(cx, 100);
    show(cx, stepped("b"));
    pass(cx, 100);
    assert!(cx.debug_bounds(LOADER).is_none());
    assert!(cx.debug_bounds(PICTURE).is_some());
}

#[gpui::test]
fn a_smaller_copy_stands_in_for_the_picture_and_for_the_loader(cx: &mut TestAppContext) {
    let item = ImageItem {
        picture: PictureState::Loading,
        preview: Some(picture(16, 12, 1)),
        ..ready("a")
    };
    let (_, _, _, cx) = open(cx, item);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(cx.debug_bounds(LOADER).is_none());
    assert_eq!(bounds(cx, PICTURE).size, size(px(900.0), px(675.0)));
}

#[gpui::test]
fn the_smaller_copy_is_drawn_only_where_it_has_pixels_enough(cx: &mut TestAppContext) {
    let (full, copy) = (picture(160, 120, 1), picture(90, 60, 1));
    let item = ImageItem {
        picture: PictureState::Ready(full.clone()),
        preview: Some(copy.clone()),
        ..ready("a")
    };
    let (_, viewer, _, cx) = open(cx, item);
    let drawn = |width: f32, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            viewer
                .read(cx)
                .image_for(width / window.scale_factor(), window)
        })
        .expect("there is a picture")
    };
    assert!(Arc::ptr_eq(&drawn(90.0, cx), &copy));
    assert!(Arc::ptr_eq(&drawn(91.0, cx), &full));
    // An animation is never replaced by its first frame.
    let moving = picture(160, 120, 2);
    viewer.update(cx, |viewer, cx| {
        let picture = PictureState::Ready(moving.clone());
        let item = ImageItem {
            picture,
            ..viewer.item().clone()
        };
        viewer.set_item(item, cx);
    });
    assert!(Arc::ptr_eq(&drawn(90.0, cx), &moving));
}

#[gpui::test]
fn a_failed_picture_says_so_and_the_backdrop_is_everywhere(cx: &mut TestAppContext) {
    let item = ImageItem {
        picture: PictureState::Failed,
        ..ready("a")
    };
    let (_, _, heard, cx) = open(cx, item);
    assert!(cx.debug_bounds("image-viewer-failed").is_some());
    assert!(cx.debug_bounds(PICTURE).is_none());
    cx.simulate_click(at(300.0, 300.0), Modifiers::none());
    assert_eq!(heard.take(), [ImageViewerEvent::Close]);
}

#[gpui::test]
fn a_picture_grows_into_its_place_while_the_viewer_opens(cx: &mut TestAppContext) {
    use crate::motion::{MotionSwitches, set_motion};
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (_, _, _, cx) = open(cx, ready("one"));
    let frame = |later, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(later));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        asked > 0
    };
    let drawn = |cx: &mut VisualTestContext| cx.debug_bounds("image-viewer-picture").unwrap();
    let first = drawn(cx);
    assert_eq!(first.size.width, px(864.0));
    assert!(frame(60, cx));
    let coming = drawn(cx);
    assert!(coming.size.width > first.size.width && coming.size.width < px(900.0));
    assert_eq!(coming.center().x, first.center().x);
    // Finishes cleanly with the 180 ms scrim fade without a long trailing settle.
    assert!(frame(120, cx));
    assert_eq!(drawn(cx).size, size(px(900.0), px(675.0)));
    assert!(!frame(16, cx));
}

#[gpui::test]
fn a_picture_stands_at_once_and_a_step_does_not_slide_when_dialogs_do_not_move(
    cx: &mut TestAppContext,
) {
    use crate::motion::{MotionSwitches, set_motion};
    cx.update(|cx| {
        let switches = MotionSwitches {
            overlays: false,
            ..MotionSwitches::ALL_ON
        };
        set_motion(switches, cx);
    });
    let (_, viewer, _, cx) = open(cx, stepped("one"));
    let drawn = |cx: &mut VisualTestContext| cx.debug_bounds("image-viewer-picture").unwrap();
    let place = drawn(cx);
    cx.simulate_keystrokes("right");
    viewer.update(cx, |viewer, cx| viewer.set_item(stepped("two"), cx));
    cx.run_until_parked();
    assert_eq!(drawn(cx), place);
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
}

#[gpui::test]
fn a_closing_viewer_fades_out_without_blocking_what_lies_behind_it(cx: &mut TestAppContext) {
    use crate::motion::{MotionSwitches, set_motion};
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (host, viewer, _, cx) = open(cx, ready("one"));
    let frame = |later, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(later));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        asked > 0
    };
    // Let the open animation come to rest.
    frame(1000, cx);
    frame(16, cx);
    assert!(!frame(16, cx));
    assert_eq!(bounds(cx, PICTURE).size.width, px(900.0));

    // Start fading out while keeping the viewer mounted until on_done fires.
    let owner = host.clone();
    let id = viewer.entity_id();
    let fading = cx.update(|_, cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.fade_out(
                move |cx| {
                    owner.update(cx, |host, cx| {
                        if host.viewer.as_ref().is_some_and(|v| v.entity_id() == id) {
                            host.viewer = None;
                            cx.notify();
                        }
                    });
                },
                cx,
            )
        })
    });
    assert!(fading);
    cx.run_until_parked();

    // Clicks pass straight through to the control behind the fading overlay.
    let clicks = host.read_with(cx, |host, _| host.behind_clicks.clone());
    cx.simulate_click(at(40.0, 40.0), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(clicks.get(), 1);

    // Mid-way through the picture's 180 ms exit, it has shrunk toward 95% (855 px) without drift.
    assert!(frame(90, cx));
    let shrinking = bounds(cx, PICTURE);
    assert!(shrinking.size.width < px(900.0) && shrinking.size.width > px(855.0));
    assert_eq!(shrinking.center(), at(500.0, 400.0));

    // At 180 ms, the picture is gone while the scrim finishes its last 40 ms.
    assert!(frame(90, cx));
    assert!(cx.debug_bounds(PICTURE).is_none());
    assert!(cx.debug_bounds("image-viewer").is_some());

    // At 220 ms, the scrim finishes, on_done drops the viewer, and no more frames are asked.
    assert!(frame(40, cx));
    assert!(!is_open(&host, cx));
    assert!(cx.debug_bounds("image-viewer").is_none());
    assert!(!frame(16, cx));
}

#[gpui::test]
fn a_viewer_closed_mid_open_fades_out_from_where_it_is(cx: &mut TestAppContext) {
    use crate::motion::{MotionSwitches, set_motion};
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (host, viewer, _, cx) = open(cx, ready("one"));
    let frame = |later, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(later));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        asked > 0
    };
    assert!(frame(40, cx));
    let mid_open = bounds(cx, PICTURE).size.width;
    assert!(mid_open > px(864.0) && mid_open < px(900.0));

    let owner = host.clone();
    let fading = cx.update(|_, cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.fade_out(
                move |cx| {
                    owner.update(cx, |host, cx| {
                        host.viewer = None;
                        cx.notify();
                    });
                },
                cx,
            )
        })
    });
    assert!(fading);
    cx.run_until_parked();
    assert!(frame(90, cx));
    assert!(bounds(cx, PICTURE).size.width < mid_open);

    assert!(frame(130, cx));
    assert!(!is_open(&host, cx));
    assert!(!frame(16, cx));
}

#[gpui::test]
fn fade_out_is_skipped_when_overlay_motion_is_off(cx: &mut TestAppContext) {
    use crate::motion::{MotionSwitches, set_motion};
    cx.update(|cx| {
        set_motion(
            MotionSwitches {
                overlays: false,
                ..MotionSwitches::ALL_ON
            },
            cx,
        );
    });
    let (_, viewer, _, cx) = open(cx, ready("one"));
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    let fading = cx.update(|_, cx| viewer.update(cx, |viewer, cx| viewer.fade_out(|_| {}, cx)));
    assert!(!fading);
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
}
