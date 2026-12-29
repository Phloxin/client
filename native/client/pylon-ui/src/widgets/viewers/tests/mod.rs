use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Bounds, ImageFrame, KeyUpEvent, Keystroke, Modifiers, MouseButton, Pixels, Point, RenderImage,
    ScrollDelta, ScrollEvent, VisualTestContext, point, px,
};

mod attachment;
mod file_viewer;
mod geometry;
mod image_viewer;
mod names;
mod rows;

type Heard<E> = Rc<RefCell<Vec<E>>>;

fn picture(width: u32, height: u32, frames: usize) -> Arc<RenderImage> {
    let pixels = vec![0x80; (width * height * 4) as usize];
    Arc::new(RenderImage::from_frames((0..frames).map(|_| {
        ImageFrame::from_bgra(width, height, pixels.clone(), Duration::from_millis(80))
            .expect("the pixels fill the frame")
    })))
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::none());
}

fn press(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
}

fn drag(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
}

fn release(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
}

/// Turns the wheel by `notches`, away from the user when positive.
fn wheel(cx: &mut VisualTestContext, at: Point<Pixels>, notches: f32) {
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(0.0, 3.0 * notches)),
        ..Default::default()
    });
    cx.run_until_parked();
}

/// Presses and releases keys: a focused button answers the release.
fn type_keys(cx: &mut VisualTestContext, keys: &'static str) {
    for key in keys.split(' ') {
        cx.simulate_keystrokes(key);
        let keystroke = Keystroke::parse(key).expect("it is a key");
        cx.simulate_event(KeyUpEvent { keystroke });
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

fn at(x: f32, y: f32) -> Point<Pixels> {
    point(px(x), px(y))
}
