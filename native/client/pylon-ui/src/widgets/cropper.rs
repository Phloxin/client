//! Chooses the square of a picture that is cut out of it, for a profile picture or an icon: the
//! picture is dragged and zoomed behind a fixed frame.

use std::sync::Arc;

use gpui::{
    Context, CursorStyle, DispatchPhase, Entity, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, RenderImage,
    ScrollEvent, Window, canvas, div, img, prelude::*, px,
};

use crate::pictures::{AVATAR_SIDE, Picture};
use crate::theme;
use crate::widgets::{Slider, SliderModel};

/// The side of the frame in logical pixels. It is that of the picture that is cut, so that a distance
/// on the screen is the same one in the picture.
const FRAME: f32 = AVATAR_SIDE as f32;
const MAX_ZOOM: f32 = 4.0;
const ZOOM_STEP: f32 = 0.01;
/// The share of itself that the zoom changes by for each pixel the wheel moves.
const ZOOM_PER_PIXEL: f32 = 0.002;
/// A notch of the wheel is three lines, and 100 pixels in a browser.
const WHEEL_LINE: f32 = 100.0 / 3.0;
/// Fully zoomed out, a picture takes this much of the frame.
const MARGIN: f32 = 0.8;

const HINT: &str = "Drag to reposition, scroll to zoom. The dashed circle shows the round crop.";

/// How a picture lies behind the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    /// 1: the picture just fills the frame.
    pub zoom: f32,
    /// How far the picture's middle is from the frame's, in pixels of the frame.
    pub x: f32,
    pub y: f32,
}

impl Default for Crop {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            x: 0.0,
            y: 0.0,
        }
    }
}

/// What a picture is scaled by to fill a frame of this side.
pub fn cover_scale(width: u32, height: u32, side: f32) -> f32 {
    (side / width as f32).max(side / height as f32)
}

/// The size a picture has behind the frame.
pub fn scaled_size(width: u32, height: u32, side: f32, zoom: f32) -> (f32, f32) {
    let scale = cover_scale(width, height, side) * zoom;
    (width as f32 * scale, height as f32 * scale)
}

/// How far a picture can be zoomed out: until all of it is inside the frame, with a margin around it.
pub fn min_zoom(width: u32, height: u32) -> f32 {
    width.min(height) as f32 / width.max(height) as f32 * MARGIN
}

impl Crop {
    /// The same with the picture moved back to where it leaves no gap at the frame's edges. Along a
    /// side that is shorter than the frame it stands in the middle.
    pub fn kept_in(self, width: u32, height: u32, side: f32) -> Self {
        let (drawn_width, drawn_height) = scaled_size(width, height, side, self.zoom);
        let kept = |offset: f32, drawn: f32| {
            let most = ((drawn - side) / 2.0).max(0.0);
            offset.clamp(-most, most)
        };
        Self {
            x: kept(self.x, drawn_width),
            y: kept(self.y, drawn_height),
            ..self
        }
    }
}

struct Drag {
    from: Point<Pixels>,
    crop: Crop,
}

/// The frame with the picture behind it, the slider that zooms it, and a line that says how.
pub struct Cropper {
    image: Arc<RenderImage>,
    size: (u32, u32),
    crop: Crop,
    slider: Entity<Slider>,
    drag: Option<Drag>,
}

impl Cropper {
    /// For a picture as [`crate::decode_to_crop`] gives it.
    pub fn new(picture: &Picture, cx: &mut Context<Self>) -> Self {
        let size = (picture.width.max(1), picture.height.max(1));
        let this = cx.weak_entity();
        let slider = cx.new(|cx| {
            let model = SliderModel::new(min_zoom(size.0, size.1), MAX_ZOOM, ZOOM_STEP, 1.0, 1.0)
                .with_wheel_step(0.1);
            Slider::new(model, cx).on_change(move |zoom, _, cx| {
                // The slider counts its steps from its lowest end and may miss the zoom at which the
                // picture just fills the frame by less than one: that would leave a gap.
                let zoom = if (zoom - 1.0).abs() < ZOOM_STEP {
                    1.0
                } else {
                    zoom
                };
                let _ = this.update(cx, |this, cx| this.zoom_to(zoom, cx));
            })
        });
        Self {
            image: Arc::clone(&picture.image),
            size,
            crop: Crop::default(),
            slider,
            drag: None,
        }
    }

    /// What is chosen now, for [`crate::prepare_avatar_at`].
    pub fn crop(&self) -> Crop {
        self.crop
    }

    fn set(&mut self, crop: Crop, cx: &mut Context<Self>) {
        let crop = crop.kept_in(self.size.0, self.size.1, FRAME);
        if crop != self.crop {
            self.crop = crop;
            cx.notify();
        }
    }

    fn zoom_to(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = zoom.clamp(min_zoom(self.size.0, self.size.1), MAX_ZOOM);
        self.set(Crop { zoom, ..self.crop }, cx);
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let travel = f32::from(event.delta.pixel_delta(px(WHEEL_LINE)).y);
        let zoom = self.crop.zoom;
        self.zoom_to(zoom + travel * ZOOM_PER_PIXEL * zoom, cx);
        let zoom = self.crop.zoom;
        self.slider
            .update(cx, |slider, cx| slider.set_value(zoom, cx));
    }

    fn drag_to(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(Drag { from, crop }) = &self.drag {
            let moved = at - *from;
            let crop = Crop {
                zoom: self.crop.zoom,
                x: crop.x + f32::from(moved.x),
                y: crop.y + f32::from(moved.y),
            };
            self.set(crop, cx);
        }
    }

    fn render_frame(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (width, height) = scaled_size(self.size.0, self.size.1, FRAME, self.crop.zoom);
        let dragging = self.drag.is_some();
        let this = cx.entity();
        // On the window and not on the frame: the drag goes on wherever the pointer is. Always there,
        // since a move and the release may come before the frame after the press is drawn.
        let follow = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if dragging {
                    window.set_window_cursor_style(CursorStyle::ClosedHand);
                }
                let moved = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && moved.read(cx).drag.is_some() {
                        moved.update(cx, |this, cx| {
                            if event.dragging() {
                                this.drag_to(event.position, cx);
                            } else {
                                this.drag = None;
                                cx.notify();
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && this.read(cx).drag.is_some()
                    {
                        this.update(cx, |this, cx| {
                            this.drag = None;
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0();
        div()
            .id("cropper-frame")
            .debug_selector(|| "cropper-frame".to_owned())
            .relative()
            .flex_none()
            .size(px(FRAME))
            // What is drawn in it is cut off square.
            .overflow_hidden()
            .bg(theme::well())
            .cursor(CursorStyle::OpenHand)
            .on_scroll(cx.listener(Self::on_wheel))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    this.drag = Some(Drag {
                        from: event.position,
                        crop: this.crop,
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .debug_selector(|| "cropper-picture".to_owned())
                    .absolute()
                    .left(px((FRAME - width) / 2.0 + self.crop.x))
                    .top(px((FRAME - height) / 2.0 + self.crop.y))
                    .w(px(width))
                    .h(px(height))
                    .child(
                        img(Arc::clone(&self.image))
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    ),
            )
            .child(
                // It lies on the picture, whatever the theme.
                div()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .border_2()
                    .border_dashed()
                    .border_color(gpui::white().opacity(0.55)),
            )
            .child(follow)
    }
}

impl Focusable for Cropper {
    /// The slider's: the arrow keys zoom.
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.slider.focus_handle(cx)
    }
}

impl Render for Cropper {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(FRAME))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .child(self.render_frame(cx))
            .child(
                div()
                    .debug_selector(|| "cropper-zoom".to_owned())
                    .child(self.slider.clone()),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .line_height(theme::line_height_for(
                        theme::TEXT_SM,
                        theme::LINE_HEIGHT_TEXT,
                    ))
                    .text_color(theme::text_2())
                    .child(HINT),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Modifiers, ScrollDelta, TestAppContext, VisualTestContext, point};

    use super::*;

    const SIDE: f32 = 256.0;

    fn kept(x: f32, y: f32, (width, height): (u32, u32), zoom: f32) -> (f32, f32) {
        let crop = Crop { zoom, x, y }.kept_in(width, height, SIDE);
        (crop.x, crop.y)
    }

    #[test]
    fn at_first_the_shorter_side_fills_the_frame() {
        assert_eq!(cover_scale(512, 1024, SIDE), 0.5);
        assert_eq!(scaled_size(512, 1024, SIDE, 1.0), (256.0, 512.0));
    }

    #[test]
    fn a_picture_that_just_fills_the_frame_moves_along_its_longer_side_only() {
        let tall = (512, 1024);
        assert_eq!(kept(50.0, 50.0, tall, 1.0), (0.0, 50.0));
        assert_eq!(kept(0.0, 999.0, tall, 1.0), (0.0, 128.0));
        assert_eq!(kept(0.0, -999.0, tall, 1.0), (0.0, -128.0));
    }

    #[test]
    fn zoomed_out_all_of_a_picture_is_inside_the_frame_with_a_margin() {
        let zoom = min_zoom(512, 1024);
        assert_eq!(zoom, 0.4);
        let (width, height) = scaled_size(512, 1024, SIDE, zoom);
        assert!(width <= SIDE && height <= SIDE);
        assert_eq!(kept(99.0, 99.0, (512, 1024), zoom), (0.0, 0.0));
    }

    #[test]
    fn zoomed_in_a_picture_moves_both_ways() {
        assert_eq!(kept(999.0, -999.0, (400, 400), 2.0), (128.0, -128.0));
    }

    struct Shown<'a> {
        cropper: Entity<Cropper>,
        cx: &'a mut VisualTestContext,
    }

    /// The cropper over a grey picture of this size.
    fn show(width: u32, height: u32, cx: &mut TestAppContext) -> Shown<'_> {
        let grey = image::RgbImage::from_pixel(width, height, image::Rgb([90; 3]));
        let mut png = std::io::Cursor::new(Vec::new());
        grey.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let picture = crate::decode_to_crop(png.get_ref()).unwrap();
        let (cropper, cx) = cx.add_window_view(|_, cx| Cropper::new(&picture, cx));
        cx.run_until_parked();
        Shown { cropper, cx }
    }

    impl Shown<'_> {
        fn crop(&self) -> Crop {
            self.cropper
                .read_with(&*self.cx, |cropper, _| cropper.crop())
        }

        fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
            self.cx.debug_bounds(name).unwrap()
        }

        fn wheel(&mut self, lines: f32) {
            let position = self.bounds("cropper-frame").center();
            self.cx.simulate_event(ScrollEvent {
                position,
                delta: ScrollDelta::Lines(point(0.0, lines)),
                ..Default::default()
            });
            self.cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn a_drag_moves_the_picture_also_outside_of_the_frame_and_ends_with_the_release(
        cx: &mut TestAppContext,
    ) {
        let mut s = show(200, 400, cx);
        let start = s.bounds("cropper-picture");
        let at = s.bounds("cropper-frame").center();
        let held = Some(MouseButton::Left);
        let none = Modifiers::default();
        s.cx.simulate_mouse_down(at, MouseButton::Left, none);
        s.cx.simulate_mouse_move(at + point(px(30.0), px(40.0)), held, none);
        assert_eq!((s.crop().x, s.crop().y), (0.0, 40.0));
        s.cx.simulate_mouse_move(at + point(px(0.0), px(-900.0)), held, none);
        assert_eq!((s.crop().x, s.crop().y), (0.0, -128.0));
        assert_eq!(s.bounds("cropper-picture").top(), start.top() - px(128.0));
        s.cx.simulate_mouse_up(at, MouseButton::Left, none);
        s.cx.simulate_mouse_move(at + point(px(0.0), px(50.0)), None, none);
        assert_eq!(s.crop().y, -128.0);
    }

    #[gpui::test]
    fn the_wheel_zooms_between_the_whole_picture_and_four_times(cx: &mut TestAppContext) {
        let mut s = show(200, 400, cx);
        s.wheel(3.0);
        assert!((s.crop().zoom - 1.2).abs() < 0.001, "{:?}", s.crop());
        for _ in 0..20 {
            s.wheel(3.0);
        }
        assert_eq!(s.crop().zoom, MAX_ZOOM);
        let slider = s.cropper.read_with(&*s.cx, |c, _| c.slider.clone());
        let shown = slider.read_with(&*s.cx, |slider, _| slider.value());
        assert_eq!(shown, MAX_ZOOM);
        for _ in 0..40 {
            s.wheel(-3.0);
        }
        assert_eq!(s.crop().zoom, min_zoom(200, 400));
        let (frame, picture) = (s.bounds("cropper-frame"), s.bounds("cropper-picture"));
        assert!(frame.contains(&picture.origin) && frame.contains(&picture.bottom_right()));
    }

    #[gpui::test]
    fn the_slider_zooms_and_a_double_click_on_it_leaves_no_gap(cx: &mut TestAppContext) {
        // Its lowest zoom is no multiple of the slider's steps away from 1.
        let mut s = show(300, 411, cx);
        let slider = s.bounds("cropper-zoom");
        let end = point(slider.right() - px(1.0), slider.center().y);
        s.cx.simulate_click(end, Modifiers::default());
        assert!(s.crop().zoom > 3.9);
        for click_count in 1..=2 {
            s.cx.simulate_event(MouseDownEvent {
                position: end,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
        }
        assert_eq!(s.crop().zoom, 1.0);
    }
}
