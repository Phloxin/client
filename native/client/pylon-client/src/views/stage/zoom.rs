// Looking closer at the focused stream: the wheel over it, dragging it, and the small map of what is
// shown of it. How far and where is the model's (`ClientModel::stage_zoom`); the video layer cuts the
// part out.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, Div, FocusHandle, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollDelta, ScrollEvent,
    Stateful, canvas, div, prelude::*, px, relative, rgba,
};
use pylon_call_api::TileKey;
use pylon_client_state::{Action, stream_view::Zoom};
use pylon_ui::theme;
use pylon_video_layer::Part;

use crate::views::tile::ActionSink;

/// How far the pointer may move, across and down together, and the press still be a click.
const CLICK_TRAVEL: f32 = 4.0;
/// What a touchpad scrolls for one step, and what a wheel does that turns in parts of a notch.
const STEP_PIXELS: f32 = 40.0;
const STEP_LINES: f32 = 3.0;

const MAP_WIDTH: f32 = 180.0;
const MAP_HEIGHT: f32 = MAP_WIDTH * 9.0 / 16.0;
/// The count of who watches has the corner: the map is under it, with a gap.
const MAP_DOWN: f32 = theme::STAGE_BUTTON_SIZE + theme::SPACE_2;
/// How strongly the part shown is filled on the map, which has no picture of its own.
const SHOWN_FILL: f32 = 0.22;

/// What of the tile the layer is to show.
pub(super) fn part_of(zoom: Zoom) -> Part {
    let (x, y, size) = zoom.shown();
    Part {
        x,
        y,
        w: size,
        h: size,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Picture,
    Map,
}

/// The left button is held on the picture or its map.
#[derive(Clone, Copy)]
struct Drag {
    what: What,
    /// Where the pointer and the corner of what is shown were when it began, and how far it was
    /// zoomed in then.
    from: Point<Pixels>,
    corner: (f32, f32),
    factor: f32,
    at: Point<Pixels>,
    clicks: usize,
    moved: bool,
}

/// What of the wheel and a drag is kept from one frame to the next.
#[derive(Default)]
pub(super) struct ZoomInput {
    /// Turned since the last step, in steps.
    wheel: Rc<Cell<f32>>,
    drag: Rc<Cell<Option<Drag>>>,
    map: Rc<Cell<Bounds<Pixels>>>,
}

/// The steps in one event of the wheel, closer above 0. A notch of a wheel is one, however many lines
/// the system scrolls for it; what comes in smaller pieces is added up in `kept`.
fn steps(delta: ScrollDelta, kept: &Cell<f32>) -> i32 {
    let turned = match delta {
        ScrollDelta::Lines(lines) if lines.y.abs() >= 1.0 => {
            kept.set(0.0);
            return lines.y.signum() as i32;
        }
        ScrollDelta::Lines(lines) => lines.y / STEP_LINES,
        ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / STEP_PIXELS,
    };
    let before = kept.get();
    let sum = if before * turned < 0.0 {
        turned
    } else {
        before + turned
    };
    // Eighths of a notch add up to one but for the rounding.
    let whole = (sum + sum.signum() * 1e-3).trunc();
    kept.set(sum - whole);
    whole as i32
}

/// A place in the window as 0 to 1 of `bounds`.
fn within(bounds: Bounds<Pixels>, at: Point<Pixels>) -> (f32, f32) {
    let share = |at: Pixels, from: Pixels, side: Pixels| {
        (f32::from(at - from) / f32::from(side).max(1.0)).clamp(0.0, 1.0)
    };
    (
        share(at.x, bounds.origin.x, bounds.size.width),
        share(at.y, bounds.origin.y, bounds.size.height),
    )
}

/// Where a tile was laid out last, if it was.
pub(super) type TilePlace = Rc<dyn Fn() -> Option<Bounds<Pixels>>>;

/// The focused tile as the input finds it.
pub(super) struct ZoomTile {
    pub key: TileKey,
    pub zoom: Zoom,
    pub place: TilePlace,
    pub focus: FocusHandle,
}

impl ZoomInput {
    /// Whether the small map is being dragged, wherever the pointer is.
    pub(super) fn map_held(&self) -> bool {
        self.drag.get().is_some_and(|drag| drag.what == What::Map)
    }

    /// Lies over the focused tile. The wheel is its own; of the buttons it takes the left one, and
    /// only while the picture is zoomed in: then a press may become a drag, and is a click only when
    /// it is let go of without one.
    pub(super) fn surface(
        &self,
        tile: ZoomTile,
        on_action: &ActionSink,
    ) -> impl IntoElement + use<> {
        let ZoomTile {
            key,
            zoom,
            place,
            focus,
        } = tile;
        self.follow(zoom);

        let wheel = Rc::clone(&self.wheel);
        let (act, over) = (Rc::clone(on_action), Rc::clone(&place));
        let surface = div()
            .id("stage-zoom")
            .debug_selector(|| "stage-zoom".to_owned())
            .absolute()
            .inset_0()
            .on_scroll(move |event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let Some(bounds) = over() else {
                    return;
                };
                let steps = steps(event.delta, &wheel);
                for _ in 0..steps.abs() {
                    act(
                        Action::ZoomStream {
                            closer: steps > 0,
                            at: within(bounds, event.position),
                        },
                        cx,
                    );
                }
            });
        if zoom.is_none() {
            return surface;
        }
        let begin = Rc::clone(&self.drag);
        surface
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&focus, cx);
                    let (x, y, _) = zoom.shown();
                    begin.set(Some(Drag {
                        what: What::Picture,
                        from: event.position,
                        corner: (x, y),
                        factor: zoom.factor(),
                        at: event.position,
                        clicks: event.click_count,
                        moved: false,
                    }));
                },
            )
            .child(self.drags(key, place, on_action))
    }

    /// The zoom changed under a drag: it goes on from here, or is over with the zoom.
    fn follow(&self, zoom: Zoom) {
        let held = self.drag.get();
        let Some(drag) = held.filter(|drag| drag.factor != zoom.factor()) else {
            return;
        };
        let (x, y, _) = zoom.shown();
        self.drag.set((!zoom.is_none()).then_some(Drag {
            from: drag.at,
            corner: (x, y),
            factor: zoom.factor(),
            moved: true,
            ..drag
        }));
    }

    /// Follows the pointer wherever it is while the button is held. Always there while the picture is
    /// zoomed in, since a move and the release may come before the frame after the press is drawn.
    fn drags(
        &self,
        key: TileKey,
        place: TilePlace,
        on_action: &ActionSink,
    ) -> impl IntoElement + use<> {
        let (held, map) = (Rc::clone(&self.drag), Rc::clone(&self.map));
        let on_action = Rc::clone(on_action);
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if held.get().is_some() {
                    window.set_window_cursor_style(CursorStyle::ClosedHand);
                }
                let (moving, act) = (Rc::clone(&held), Rc::clone(&on_action));
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let Some(mut drag) = moving.get() else {
                        return;
                    };
                    if !event.dragging() {
                        moving.set(None);
                        return;
                    }
                    drag.at = event.position;
                    let dx = f32::from(event.position.x - drag.from.x);
                    let dy = f32::from(event.position.y - drag.from.y);
                    drag.moved |= dx.abs() + dy.abs() > CLICK_TRAVEL;
                    moving.set(Some(drag));
                    if !drag.moved {
                        return;
                    }
                    // The picture goes with the pointer, so what is shown of it goes the other way;
                    // on the map the outline itself goes with it.
                    let (over, by) = match drag.what {
                        What::Picture => (place(), -1.0 / drag.factor),
                        What::Map => (Some(map.get()), 1.0),
                    };
                    let Some(over) = over else {
                        return;
                    };
                    let share = |d: f32, side: Pixels| d / f32::from(side).max(1.0) * by;
                    let to = (
                        drag.corner.0 + share(dx, over.size.width),
                        drag.corner.1 + share(dy, over.size.height),
                    );
                    act(Action::MoveZoom { to }, cx);
                });
                let act = Rc::clone(&on_action);
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                        return;
                    }
                    let Some(drag) = held.take() else {
                        return;
                    };
                    if drag.what == What::Picture && !drag.moved {
                        let clicked = if drag.clicks >= 2 {
                            Action::DoubleClickTile(key.clone())
                        } else {
                            Action::ClickTile(key.clone())
                        };
                        act(clicked, cx);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// The small map: all of the tile, with what is shown of it outlined. A press centers what is
    /// shown there, and a drag goes on from that.
    pub(super) fn map(&self, zoom: Zoom, on_action: &ActionSink) -> Stateful<Div> {
        let (x, y, size) = zoom.shown();
        let measured = Rc::clone(&self.map);
        let (map, begin) = (Rc::clone(&self.map), Rc::clone(&self.drag));
        let act = Rc::clone(on_action);
        let mention = theme::mention();
        div()
            .id("stage-zoom-map")
            .debug_selector(|| "stage-zoom-map".to_owned())
            .absolute()
            .top(px(theme::SPACE_3 + MAP_DOWN))
            .right(px(theme::SPACE_3))
            .w(px(MAP_WIDTH))
            .h(px(MAP_HEIGHT))
            .rounded(px(8.0))
            .overflow_hidden()
            // Over a picture, the same in every theme.
            .bg(rgba(0x000000ff))
            .border_1()
            .border_color(rgba(0xffffff40))
            .cursor(CursorStyle::OpenHand)
            .child(
                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
            .child(
                div()
                    .debug_selector(|| "stage-zoom-shown".to_owned())
                    .absolute()
                    .left(relative(x))
                    .top(relative(y))
                    .w(relative(size))
                    .h(relative(size))
                    .rounded(px(4.0))
                    .bg(Rgba {
                        a: SHOWN_FILL,
                        ..mention
                    })
                    .border_2()
                    .border_color(mention),
            )
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, _, cx: &mut App| {
                    cx.stop_propagation();
                    let (fx, fy) = within(map.get(), event.position);
                    let (x, y, _) = zoom.centered_on(fx, fy).shown();
                    begin.set(Some(Drag {
                        what: What::Map,
                        from: event.position,
                        corner: (x, y),
                        factor: zoom.factor(),
                        at: event.position,
                        clicks: event.click_count,
                        moved: true,
                    }));
                    act(Action::MoveZoom { to: (x, y) }, cx);
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Instant};

    use gpui::{Modifiers, TestAppContext, point};
    use pylon_call_api::{ClientEvent, StreamInfo};
    use pylon_client_state::{ClientModel, TabAction, chat::layout::Content};

    use super::*;
    use crate::views::{
        test_window::{ANA, GENERAL, MIA, TestWindow, connected, join, open, screen_of, watch},
        tile::tile_element_id,
    };

    #[test]
    fn a_notch_is_one_step_and_smaller_turns_add_up_to_one() {
        let kept = Cell::new(0.0);
        let lines = |y: f32| ScrollDelta::Lines(point(0.0, y));
        for y in [1.0, 3.0, 12.0] {
            assert_eq!(steps(lines(y), &kept), 1);
            assert_eq!(steps(lines(-y), &kept), -1);
        }
        let eighths: i32 = (0..16).map(|_| steps(lines(-0.375), &kept)).sum();
        assert_eq!(eighths, -2);
        let pixels = |y: f32| ScrollDelta::Pixels(point(px(0.0), px(y)));
        kept.set(0.0);
        let taken = [15.0, 15.0, 15.0, -20.0, -20.0, 100.0].map(|y| steps(pixels(y), &kept));
        assert_eq!(taken, [0, 0, 1, 0, -1, 2]);
    }

    /// The streams of `clients` in front.
    fn streams<'a>(clients: &[u64], cx: &'a mut TestAppContext) -> TestWindow<'a> {
        let mut model: ClientModel = connected();
        join(&mut model, GENERAL);
        watch(&mut model, clients);
        let mut w = open(model, cx);
        let tab = w.tab_of(&Content::Streams(GENERAL.into()));
        w.tab(TabAction::Activate(tab));
        w
    }

    /// The place at these shares of the tile's picture area.
    fn on_tile(w: &mut TestWindow, client: u64, x: f32, y: f32) -> Point<Pixels> {
        let tile = w.bounds(&tile_element_id(&screen_of(client))).unwrap();
        // Inside its edge of one pixel.
        let place = |from: Pixels, side: Pixels, at: f32| from + px(1.0) + (side - px(2.0)) * at;
        point(
            place(tile.origin.x, tile.size.width, x),
            place(tile.origin.y, tile.size.height, y),
        )
    }

    fn turn(w: &mut TestWindow, position: Point<Pixels>, lines: f32) {
        w.cx.simulate_mouse_move(position, None, Modifiers::default());
        w.cx.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0.0, lines)),
            ..ScrollEvent::default()
        });
        w.cx.run_until_parked();
    }

    fn zoom(w: &TestWindow) -> Zoom {
        w.model(|m| m.stage_zoom())
    }

    #[track_caller]
    fn near(a: (f32, f32, f32), b: (f32, f32, f32)) {
        let off = (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs();
        assert!(off < 3e-3, "{a:?} {b:?}");
    }

    #[gpui::test]
    fn the_wheel_zooms_at_the_pointer_and_back_to_the_whole(cx: &mut TestAppContext) {
        let mut w = streams(&[MIA], cx);
        let at = on_tile(&mut w, MIA, 0.25, 0.75);
        turn(&mut w, at, 3.0);
        turn(&mut w, at, 3.0);
        let expected = Zoom::NONE
            .stepped(true, (0.25, 0.75))
            .stepped(true, (0.25, 0.75));
        near(zoom(&w).shown(), expected.shown());
        assert!(w.shows("stage-zoom-map"));
        for _ in 0..3 {
            turn(&mut w, at, -3.0);
        }
        assert!(zoom(&w).is_none());
        assert!(!w.shows("stage-zoom-map"));
    }

    #[gpui::test]
    fn a_grid_has_no_zoom(cx: &mut TestAppContext) {
        let mut w = streams(&[MIA, ANA], cx);
        assert!(!w.shows("stage-zoom"));
        let at = on_tile(&mut w, MIA, 0.5, 0.5);
        turn(&mut w, at, 3.0);
        assert!(zoom(&w).is_none());
    }

    #[gpui::test]
    fn a_drag_moves_the_picture_with_the_pointer_and_is_no_click(cx: &mut TestAppContext) {
        let mut w = streams(&[MIA, ANA], cx);
        w.act(Action::FocusTile(screen_of(MIA)));
        let middle = on_tile(&mut w, MIA, 0.5, 0.5);
        for _ in 0..4 {
            turn(&mut w, middle, 3.0);
        }
        let (x, y, size) = zoom(&w).shown();
        let to = on_tile(&mut w, MIA, 0.4, 0.55);
        w.press_and_drag(middle, to);
        near(zoom(&w).shown(), (x + 0.1 * size, y - 0.05 * size, size));
        // Far outside the window the picture's edge stays at the tile's.
        let outside = point(px(-4000.0), middle.y);
        w.drag_to(outside);
        assert_eq!(zoom(&w).shown().0, 1.0 - size);
        w.release(outside);
        let focused = w.model(|m| m.ui.selected_tile.clone());
        assert_eq!(focused, Some(screen_of(MIA)), "still focused");
        // It is over with the button.
        let before = zoom(&w);
        w.cx.simulate_mouse_move(middle, None, Modifiers::default());
        w.cx.run_until_parked();
        assert_eq!(zoom(&w), before);
    }

    #[gpui::test]
    fn a_press_on_a_zoomed_picture_that_hardly_moves_is_a_click(cx: &mut TestAppContext) {
        let mut w = streams(&[MIA, ANA], cx);
        w.act(Action::FocusTile(screen_of(MIA)));
        let at = on_tile(&mut w, MIA, 0.5, 0.5);
        turn(&mut w, at, 3.0);
        let to = at + point(px(2.0), px(2.0));
        w.press_and_drag(at, to);
        assert!(w.model(|m| m.ui.selected_tile.is_some()), "not yet");
        w.release(to);
        assert!(w.model(|m| m.ui.selected_tile.is_none()));
        assert!(zoom(&w).is_none());
    }

    #[gpui::test]
    fn a_double_click_on_a_zoomed_picture_fills_the_screen(cx: &mut TestAppContext) {
        let mut w = streams(&[MIA], cx);
        let at = on_tile(&mut w, MIA, 0.5, 0.5);
        turn(&mut w, at, 3.0);
        w.click_at(at, MouseButton::Left, 1);
        assert!(!w.model(|m| m.ui.stage_only));
        w.click_at(at, MouseButton::Left, 2);
        assert!(w.model(|m| m.ui.stage_only));
    }

    #[gpui::test]
    fn a_right_click_on_a_zoomed_picture_opens_the_streams_menu(cx: &mut TestAppContext) {
        let mut w = streams(&[MIA], cx);
        let at = on_tile(&mut w, MIA, 0.5, 0.5);
        turn(&mut w, at, 3.0);
        w.click_at(at, MouseButton::Right, 1);
        assert!(w.model(|m| m.ui.open_menu.is_some()));
    }

    #[gpui::test]
    fn the_small_map_is_under_the_count_of_those_who_watch(cx: &mut TestAppContext) {
        let mut model: ClientModel = connected();
        join(&mut model, GENERAL);
        let mut directory = (*model.core.directory).clone();
        directory.streams = vec![StreamInfo {
            key: serde_json::from_value("stream-mia".into()).unwrap(),
            owner: MIA.into(),
            channel: GENERAL.into(),
            viewers: vec![ANA.into()],
        }];
        let _ = model.event(ClientEvent::Directory(Arc::new(directory)), Instant::now());
        watch(&mut model, &[MIA]);
        let mut w = open(model, cx);
        let tab = w.tab_of(&Content::Streams(GENERAL.into()));
        w.tab(TabAction::Activate(tab));
        let at = on_tile(&mut w, MIA, 0.5, 0.5);
        turn(&mut w, at, 3.0);
        let count = w.bounds("stage-viewer-badge").unwrap();
        let map = w.bounds("stage-zoom-map").unwrap();
        assert_eq!(map.top() - count.top(), px(40.0));
        assert_eq!(
            (map.right(), map.top()),
            (count.right(), count.bottom() + px(8.0))
        );
    }

    #[gpui::test]
    fn the_small_map_outlines_what_is_shown_and_a_press_and_a_drag_on_it_move_that(
        cx: &mut TestAppContext,
    ) {
        let mut w = streams(&[MIA], cx);
        let at = on_tile(&mut w, MIA, 1.0, 1.0);
        for _ in 0..12 {
            turn(&mut w, at, 3.0);
        }
        assert_eq!(zoom(&w).shown(), (0.875, 0.875, 0.125));
        let map = w.bounds("stage-zoom-map").unwrap();
        let (width, height) = (f32::from(map.size.width), f32::from(map.size.height));
        assert!(width == 180.0 && (height - 101.25).abs() < 0.5, "{map:?}");
        // Inside its edge of one pixel.
        let inside = (width - 2.0, height - 2.0);
        let place =
            |x: f32, y: f32| map.origin + point(px(1.0 + inside.0 * x), px(1.0 + inside.1 * y));
        let shown = w.bounds("stage-zoom-shown").unwrap();
        let off = shown.origin - place(0.875, 0.875);
        assert!(f32::from(off.x).abs() < 0.6 && f32::from(off.y).abs() < 0.6);
        assert!((f32::from(shown.size.width) - inside.0 / 8.0).abs() < 0.6);

        w.press_and_drag(place(0.25, 0.5), place(0.5, 0.75));
        near(zoom(&w).shown(), (0.4375, 0.6875, 0.125));
        w.release(place(0.5, 0.75));
        w.click_at(place(0.0, 0.0), MouseButton::Left, 1);
        assert_eq!(zoom(&w).shown(), (0.0, 0.0, 0.125));
    }
}
