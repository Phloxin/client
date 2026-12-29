use gpui::{Point, Size, point, px, size};

use super::super::geometry::{
    INLINE_MAX_HEIGHT, INLINE_MAX_WIDTH, MAX_ZOOM, ZoomPan, fit, inline_box, wheel_factor,
};
use super::near;

/// The place on the fitted picture, from its middle, that `pointer` is over.
fn under(view: ZoomPan, pointer: Point<f32>) -> Point<f32> {
    point(
        (pointer.x - view.offset.x) / view.scale,
        (pointer.y - view.offset.y) / view.scale,
    )
}

#[test]
fn zooming_in_and_out_keeps_the_place_under_the_pointer() {
    let fitted = size(900.0, 600.0);
    for pointer in [
        point(0.0, 0.0),
        point(300.0, -200.0),
        point(-450.0, 300.0),
        point(17.0, 299.0),
    ] {
        let start = under(ZoomPan::default(), pointer);
        let mut view = ZoomPan::default();
        let notch = wheel_factor(100.0);
        let mut steps = 0;
        while view.scale < MAX_ZOOM {
            let before = view.scale;
            view = view.zoomed(notch, pointer, fitted);
            assert!(view.scale > before);
            let now = under(view, pointer);
            assert!(near(now.x, start.x) && near(now.y, start.y), "{view:?}");
            steps += 1;
        }
        // ln 8 / 0.15
        assert_eq!(steps, 14);
        assert_eq!(view.scale, MAX_ZOOM);
        while view.scale > 1.0 {
            view = view.zoomed(1.0 / notch, pointer, fitted);
            let now = under(view, pointer);
            assert!(near(now.x, start.x) && near(now.y, start.y), "{view:?}");
        }
        assert!(view.is_at_rest(), "{view:?}");
    }
}

#[test]
fn zooming_out_all_the_way_puts_a_moved_picture_back_in_the_middle() {
    let fitted = size(900.0, 600.0);
    let mut view = ZoomPan::default().zoomed(6.0, point(0.0, 0.0), fitted);
    view = view.moved_to(point(1500.0, -900.0), fitted);
    for _ in 0..40 {
        view = view.zoomed(wheel_factor(-100.0), point(200.0, 100.0), fitted);
    }
    assert!(view.is_at_rest(), "{view:?}");
}

#[test]
fn a_picture_can_be_moved_until_its_edge_stands_where_it_does_unzoomed() {
    // Larger and smaller than a window of 1000 x 800 once zoomed, and larger one way only.
    for fitted in [size(900.0, 600.0), size(16.0, 16.0), size(900.0, 20.0)] {
        for scale in [1.0, 1.5, 3.0, MAX_ZOOM] {
            let far = 100_000.0;
            let view = ZoomPan {
                scale,
                offset: point(0.0, 0.0),
            };
            for (x, y) in [(far, far), (-far, far), (far, -far), (-far, -far)] {
                let moved = view.moved_to(point(x, y), fitted);
                assert_eq!(moved.scale, scale);
                let edge = |offset: f32, side: f32| offset.abs() - side * scale / 2.0;
                assert!(near(
                    edge(moved.offset.x, fitted.width),
                    -fitted.width / 2.0
                ));
                assert!(near(
                    edge(moved.offset.y, fitted.height),
                    -fitted.height / 2.0
                ));
                assert_eq!(
                    moved.offset.x.signum(),
                    if scale > 1.0 {
                        x.signum()
                    } else {
                        moved.offset.x.signum()
                    }
                );
            }
            // Within that it goes exactly where it is put.
            let reach = ZoomPan::reach(scale, fitted);
            let inside = point(reach.x * 0.5, reach.y * -0.5);
            assert_eq!(view.moved_to(inside, fitted).offset, inside);
        }
    }
}

#[test]
fn a_picture_is_fitted_whole_and_never_enlarged() {
    let room = size(900.0, 700.0);
    let check = |picture: Size<f32>, expected: Size<f32>| {
        let fitted = fit(picture, room);
        assert!(
            near(fitted.width, expected.width) && near(fitted.height, expected.height),
            "{picture:?} became {fitted:?}"
        );
    };
    check(size(9000.0, 100.0), size(900.0, 10.0));
    check(size(100.0, 7000.0), size(10.0, 700.0));
    check(size(16.0, 16.0), size(16.0, 16.0));
    check(size(1800.0, 1400.0), size(900.0, 700.0));
    check(size(0.0, 50.0), size(0.0, 0.0));
}

#[test]
fn the_box_in_the_chat_keeps_the_proportions_within_the_largest_box() {
    let largest = size(px(INLINE_MAX_WIDTH), px(INLINE_MAX_HEIGHT));
    assert_eq!(inline_box(None), largest);
    assert_eq!(inline_box(Some((0, 10))), largest);
    // The frame is a pixel on each side.
    assert_eq!(inline_box(Some((3780, 1000))), size(px(380.0), px(102.0)));
    assert_eq!(inline_box(Some((1000, 2580))), size(px(102.0), px(260.0)));
    assert_eq!(inline_box(Some((24, 16))), size(px(26.0), px(18.0)));
    // A line of a picture is still there.
    assert_eq!(inline_box(Some((10_000, 2))), size(px(380.0), px(3.0)));
    for pixels in [(1, 1), (4096, 4096), (1, 9000), (9000, 1), (381, 261)] {
        let room = inline_box(Some(pixels));
        assert!(room.width <= largest.width && room.height <= largest.height);
    }
}
