//! One picture over the whole window: zoomed with the wheel, moved by dragging, stepped through its set.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, Context, CursorStyle, DispatchPhase,
    FocusHandle, Focusable, FontWeight, Instant, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, RenderImage, Role, ScrollEvent,
    SharedString, Size, Stateful, Task, Window, canvas, div, img, point, prelude::*, px, rgba,
    size, white,
};

use super::attachment::PictureState;
use super::controls::{is_click, keep_tab_inside};
use super::geometry::{ZoomPan, fit, wheel_factor};
use crate::emoji_text::emoji_text;
use crate::icons::Icon;
use crate::motion::{Curve, DARK_GROUND, Moves, Pace, motion_switches, moves};
use crate::theme;
use crate::widgets::tooltip::PylonTooltipExt;

/// A picture that is there sooner than this shows no loader at all.
const LOADER_DELAY: Duration = Duration::from_millis(150);
const SLIDE: Duration = Duration::from_millis(140);
/// How far a picture slides in from the side it comes from.
const SLIDE_DISTANCE: f32 = 24.0;
/// Wheel travel of one line, so that a notch of three lines zooms as far as it does in a browser.
const WHEEL_LINE: f32 = 100.0 / 3.0;
/// The picture's share of its fitted size when it begins opening and when it finishes closing.
const OPEN_SCALE: f32 = 0.96;
const EXIT_SCALE: f32 = 0.95;
/// The scrim dissolves a little slower than the picture, so the picture is gone before the ground.
const SCRIM_EXIT: Pace = Pace::Curve(Duration::from_millis(220), Curve(0.4, 0.0, 0.2, 1.0));
const PICTURE_EXIT: Pace = Pace::Curve(Duration::from_millis(180), Curve(0.4, 0.0, 1.0, 1.0));

const SCRIM: u32 = 0x000000e0;
const PLATE: u32 = 0x00000080;
const PLATE_LIT: u32 = 0x000000bf;

/// The empty band round the stage.
const MARGIN: f32 = 48.0;
/// The bands above and below when there is a caption of two lines and a counter to keep clear of.
const CAPTION_BAND: f32 = 84.0;
const COUNTER_BAND: f32 = 64.0;
const PICTURE_MAX_WIDTH: f32 = 1400.0;
/// Both arrows with the gaps beside them.
const ARROWS: f32 = 152.0;

/// The picture on show.
#[derive(Clone, Default)]
pub struct ImageItem {
    /// Another key is another picture: zoom and place start anew.
    pub key: SharedString,
    pub name: SharedString,
    /// Who sent it and when, under the name.
    pub meta: Option<SharedString>,
    /// The original's size in pixels, once known.
    pub size: Option<(u32, u32)>,
    /// The picture at its full size.
    pub picture: PictureState,
    /// A smaller copy of a still picture. It stands in until the full one is there, and is drawn after
    /// that wherever it has pixels enough: a large picture scaled down on screen looks rough.
    pub preview: Option<Arc<RenderImage>>,
    /// Whether it is one of several, which brings the arrows and the keys that step.
    pub gallery: bool,
    /// Its place, counted from one, and how many there are. `None` once it has left the set.
    pub position: Option<(usize, usize)>,
    pub has_previous: bool,
    pub has_next: bool,
}

impl ImageItem {
    fn pixels(&self) -> Option<Size<f32>> {
        if let Some((width, height)) = self.size {
            return Some(size(width as f32, height as f32));
        }
        let shown = match &self.picture {
            PictureState::Ready(image) => Some(image),
            _ => self.preview.as_ref(),
        }?;
        let pixels = shown.size(0);
        Some(size(pixels.width.0 as f32, pixels.height.0 as f32))
    }

    fn is_captioned(&self) -> bool {
        self.gallery || self.meta.is_some()
    }

    /// The room a picture is fitted into in an overlay of this size.
    fn room(&self, overlay: Size<f32>) -> Size<f32> {
        let stage = self.stage(overlay).size;
        let beside_arrows = if self.gallery {
            overlay.width - ARROWS
        } else {
            overlay.width * 0.9
        };
        size(
            stage.width.min(beside_arrows).min(PICTURE_MAX_WIDTH),
            if self.is_captioned() {
                stage.height
            } else {
                stage.height.min(overlay.height * 0.9)
            },
        )
    }

    /// The part of the overlay that shows the picture, zoomed or not.
    fn stage(&self, overlay: Size<f32>) -> Bounds<f32> {
        let (above, below) = if self.is_captioned() {
            (CAPTION_BAND, COUNTER_BAND)
        } else {
            (MARGIN, MARGIN)
        };
        Bounds::new(
            point(MARGIN, above),
            size(
                (overlay.width - 2.0 * MARGIN).max(0.0),
                (overlay.height - above - below).max(0.0),
            ),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GalleryMove {
    Previous,
    Next,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageViewerEvent {
    /// Show another picture of the set: answered with [`ImageViewer::set_item`].
    Step(GalleryMove),
    Download,
    /// Take the viewer away. The keyboard focus is back where it was.
    Close,
}

type Handler = Rc<dyn Fn(&ImageViewerEvent, &mut Window, &mut App)>;
type OnDone = Box<dyn FnOnce(&mut App)>;

/// A press of the left button that is still down.
#[derive(Clone, Copy)]
struct Press {
    at: Point<Pixels>,
    /// The picture's place when the press began.
    origin: Point<f32>,
    beside_the_picture: bool,
}

struct Stops {
    download: FocusHandle,
    reset: FocusHandle,
    close: FocusHandle,
    previous: FocusHandle,
    next: FocusHandle,
}

/// The state held while the viewer fades out after being dismissed.
struct Closing {
    since: Instant,
    scrim_from: f32,
    picture_scale_from: f32,
    picture_opacity_from: f32,
    on_done: Option<OnDone>,
}

/// The body of an overlay that fills the window. The owner makes one to open it, draws it above
/// everything else, and on [`ImageViewerEvent::Close`] either drops it or calls
/// [`ImageViewer::fade_out`] to let it dissolve before dropping it.
pub struct ImageViewer {
    item: ImageItem,
    on_event: Option<Handler>,
    focus: FocusHandle,
    stops: Stops,
    return_focus: Option<FocusHandle>,
    view: ZoomPan,
    press: Option<Press>,
    /// Where the overlay was last laid out.
    bounds: Option<Bounds<Pixels>>,
    downloading: bool,
    /// Whether the picture has been waited for long enough to say so.
    slow: bool,
    loader: Option<Task<()>>,
    motion: bool,
    /// The way of the step that was asked for and not answered yet: -1 back, 1 on.
    asked: Option<f32>,
    /// The way the picture on show came, and a number that tells one arrival from the next.
    slide: Option<(f32, usize)>,
    arrivals: usize,
    /// When it was drawn first.
    opened: Option<Instant>,
    /// Set once [`Self::fade_out`] begins dismissing the viewer.
    closing: Option<Closing>,
}

impl ImageViewer {
    /// Takes the keyboard focus, and gives it back when the viewer closes.
    pub fn new(item: ImageItem, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let return_focus = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut viewer = Self {
            item,
            on_event: None,
            focus,
            stops: Stops {
                download: cx.focus_handle(),
                reset: cx.focus_handle(),
                close: cx.focus_handle(),
                previous: cx.focus_handle(),
                next: cx.focus_handle(),
            },
            return_focus,
            view: ZoomPan::default(),
            press: None,
            bounds: None,
            downloading: false,
            slow: false,
            loader: None,
            motion: true,
            asked: None,
            slide: None,
            arrivals: 0,
            opened: None,
            closing: None,
        };
        viewer.wait_for_picture(cx);
        viewer
    }

    pub fn on_event(
        mut self,
        handler: impl Fn(&ImageViewerEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Some(Rc::new(handler));
        self
    }

    pub fn item(&self) -> &ImageItem {
        &self.item
    }

    /// Shows another picture, or more of the same one: its bytes have arrived, its place has changed.
    pub fn set_item(&mut self, item: ImageItem, cx: &mut Context<Self>) {
        let other = item.key != self.item.key;
        let waited = matches!(self.item.picture, PictureState::Loading);
        self.item = item;
        if other {
            self.view = ZoomPan::default();
            self.press = None;
            self.arrivals += 1;
            self.slide = self.asked.take().map(|way| (way, self.arrivals));
        }
        if other || !waited || !matches!(self.item.picture, PictureState::Loading) {
            self.wait_for_picture(cx);
        }
        cx.notify();
    }

    /// Whether the picture is being downloaded, which disables the button.
    pub fn set_downloading(&mut self, downloading: bool, cx: &mut Context<Self>) {
        self.downloading = downloading;
        cx.notify();
    }

    /// Whether a picture that was stepped to slides in. It does unless told otherwise.
    pub fn set_motion(&mut self, motion: bool, cx: &mut Context<Self>) {
        self.motion = motion;
        cx.notify();
    }

    /// How large a picture is shown before it is zoomed, in a window of this size: what to decode its
    /// smaller copy for.
    pub fn fitted_size(item: &ImageItem, window: Size<Pixels>) -> Option<Size<Pixels>> {
        let room = item.room(window.map(f32::from));
        Some(fit(item.pixels()?, room).map(px))
    }

    /// Gives the keyboard focus back and tells the owner to take the viewer away.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() {
            return;
        }
        if let Some(focus) = self.return_focus.clone() {
            window.focus(&focus, cx);
        }
        self.emit(ImageViewerEvent::Close, window, cx);
    }

    /// Dissolves the viewer out while letting clicks and keys pass straight through to what lies
    /// under it, then calls `on_done` once the fade has finished. Returns `false` when motion is
    /// off or nothing visible was drawn yet, so the owner drops the viewer at once.
    pub fn fade_out(
        &mut self,
        on_done: impl FnOnce(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(closing) = &self.closing {
            return closing.on_done.is_some();
        }
        if !moves(Moves::Overlays, cx) {
            return false;
        }
        let Some(opened) = self.opened else {
            return false;
        };
        let now = cx.background_executor().now();
        let elapsed = now.saturating_duration_since(opened);
        let (at, _) = DARK_GROUND.opacity.at(elapsed);
        if at <= 0.0 {
            return false;
        }
        let opacity = at.clamp(0.0, 1.0);
        self.press = None;
        self.loader = None;
        self.slide = None;
        self.closing = Some(Closing {
            since: now,
            scrim_from: opacity,
            picture_scale_from: OPEN_SCALE + (1.0 - OPEN_SCALE) * at,
            picture_opacity_from: opacity,
            on_done: Some(Box::new(on_done)),
        });
        cx.notify();
        true
    }

    fn emit(&self, event: ImageViewerEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handler) = self.on_event.clone() {
            window.defer(cx, move |window, cx| handler(&event, window, cx));
        }
    }

    fn wait_for_picture(&mut self, cx: &mut Context<Self>) {
        self.slow = false;
        self.loader = matches!(self.item.picture, PictureState::Loading).then(|| {
            cx.spawn(async move |viewer, cx| {
                cx.background_executor().timer(LOADER_DELAY).await;
                // Gone if the viewer was closed meanwhile.
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.slow = true;
                    cx.notify();
                });
            })
        });
    }

    fn step(&mut self, to: GalleryMove, window: &mut Window, cx: &mut Context<Self>) {
        let back = matches!(to, GalleryMove::Previous | GalleryMove::First);
        let possible = if back {
            self.item.has_previous
        } else {
            self.item.has_next
        };
        if self.item.gallery && possible {
            self.asked = Some(if back { -1.0 } else { 1.0 });
            self.emit(ImageViewerEvent::Step(to), window, cx);
        }
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = ZoomPan::default();
        if self.stops.reset.is_focused(window) {
            // The button is disabled now, and the keys must go on arriving here.
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// The controls that Tab goes through, in their order on screen.
    fn stops(&self) -> Vec<FocusHandle> {
        let stops = &self.stops;
        let mut open = Vec::with_capacity(5);
        if !self.downloading {
            open.push(stops.download.clone());
        }
        if !self.view.is_at_rest() {
            open.push(stops.reset.clone());
        }
        open.push(stops.close.clone());
        if self.item.gallery {
            open.extend([stops.previous.clone(), stops.next.clone()]);
        }
        open
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if keep_tab_inside(event, &self.stops(), window, cx) {
            cx.notify();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        let to = match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                return self.close(window, cx);
            }
            "left" => GalleryMove::Previous,
            "right" => GalleryMove::Next,
            "home" => GalleryMove::First,
            "end" => GalleryMove::Last,
            _ => return,
        };
        if self.item.gallery {
            cx.stop_propagation();
            self.step(to, window, cx);
        }
    }

    fn overlay(&self, window: &Window) -> Bounds<Pixels> {
        self.bounds
            .unwrap_or_else(|| Bounds::new(Point::default(), window.viewport_size()))
    }

    /// The stage in the window, and the size of the picture fitted into it.
    fn layout(&self, window: &Window) -> (Bounds<Pixels>, Option<Size<f32>>) {
        let overlay = self.overlay(window);
        let extent = overlay.size.map(f32::from);
        let stage = self.item.stage(extent);
        let stage = Bounds::new(overlay.origin + stage.origin.map(px), stage.size.map(px));
        let pixels = match self.item.picture {
            PictureState::Failed => None,
            _ => self.item.pixels(),
        };
        (
            stage,
            pixels.map(|pixels| fit(pixels, self.item.room(extent))),
        )
    }

    fn is_beside_the_picture(&self, at: Point<Pixels>, window: &Window) -> bool {
        let (stage, fitted) = self.layout(window);
        !fitted.is_some_and(|fitted| {
            stage.contains(&at) && self.view.picture(stage.center(), fitted).contains(&at)
        })
    }

    fn on_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let (stage, Some(fitted)) = self.layout(window) else {
            return;
        };
        let travel = f32::from(event.delta.pixel_delta(px(WHEEL_LINE)).y);
        let pointer = (event.position - stage.center()).map(f32::from);
        let view = self.view.zoomed(wheel_factor(travel), pointer, fitted);
        if view != self.view {
            self.view = view;
            // A drag that is under way goes on from here.
            if let Some(press) = &mut self.press {
                press.at = event.position;
                press.origin = view.offset;
                press.beside_the_picture = false;
            }
            cx.notify();
        }
    }

    fn on_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.press = Some(Press {
            at: event.position,
            origin: self.view.offset,
            beside_the_picture: self.is_beside_the_picture(event.position, window),
        });
        cx.notify();
    }

    fn on_drag(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(press), (_, Some(fitted))) = (self.press, self.layout(window)) else {
            return;
        };
        let moved = (at - press.at).map(f32::from);
        self.view = self.view.moved_to(press.origin + moved, fitted);
        cx.notify();
    }

    fn on_release(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.press.take() else {
            return;
        };
        cx.notify();
        if press.beside_the_picture
            && is_click(press.at, at)
            && self.is_beside_the_picture(at, window)
        {
            self.close(window, cx);
        }
    }

    /// The copy that is drawn `width` wide.
    pub(super) fn image_for(&self, width: f32, window: &Window) -> Option<Arc<RenderImage>> {
        let preview = self.item.preview.as_ref();
        match &self.item.picture {
            PictureState::Failed => None,
            PictureState::Loading => preview.cloned(),
            PictureState::Ready(full) => {
                let needed = width * window.scale_factor();
                let preview = preview.filter(|copy| {
                    full.frame_count() == 1 && copy.size(0).width.0 as f32 >= needed
                });
                Some(preview.unwrap_or(full).clone())
            }
        }
    }

    /// Scrim opacity, picture scale, and picture opacity for this frame. `None` once a fade-out
    /// has finished and nothing more should be drawn.
    fn frame_motion(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<(f32, f32, f32)> {
        let now = cx.background_executor().now();
        if let Some(closing) = &mut self.closing {
            if !moves(Moves::Overlays, cx) {
                if let Some(on_done) = closing.on_done.take() {
                    window.defer(cx, move |_, cx| on_done(cx));
                }
                return None;
            }
            let elapsed = now.saturating_duration_since(closing.since);
            let (scrim_gone, scrim_moving) = SCRIM_EXIT.at(elapsed);
            let (pic_gone, pic_moving) = PICTURE_EXIT.at(elapsed);
            if !scrim_moving && !pic_moving {
                if let Some(on_done) = closing.on_done.take() {
                    window.defer(cx, move |_, cx| on_done(cx));
                }
                return None;
            }
            window.request_animation_frame();
            let scrim = (closing.scrim_from * (1.0 - scrim_gone)).clamp(0.0, 1.0);
            let picture_scale =
                closing.picture_scale_from + (EXIT_SCALE - closing.picture_scale_from) * pic_gone;
            let picture_opacity = (closing.picture_opacity_from * (1.0 - pic_gone)).clamp(0.0, 1.0);
            return Some((scrim, picture_scale, picture_opacity));
        }

        let opened = *self.opened.get_or_insert(now);
        if !moves(Moves::Overlays, cx) {
            return Some((1.0, 1.0, 1.0));
        }
        let elapsed = now.saturating_duration_since(opened);
        // Share the 180 ms ease-out curve with the scrim: a spring's long tail crawls through the
        // last pixel after the scrim has settled, producing a visible 1px snap on integer bounds.
        let (at, moving) = DARK_GROUND.opacity.at(elapsed);
        if moving {
            window.request_animation_frame();
        }
        let opacity = at.clamp(0.0, 1.0);
        Some((opacity, OPEN_SCALE + (1.0 - OPEN_SCALE) * at, opacity))
    }

    fn render_picture(
        &self,
        share: f32,
        opacity: f32,
        closing: bool,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if closing && opacity <= 0.0 {
            return None;
        }
        // Told by the program, or by the switches where there are any.
        let slides = !closing
            && self.motion
            && (motion_switches(cx).is_none() || moves(Moves::Overlays, cx));
        let (stage, fitted) = self.layout(window);
        let whole = self.view.picture(stage.center(), fitted?);
        let image = self.image_for(f32::from(whole.size.width), window)?;
        let picture = if (share - 1.0).abs() < f32::EPSILON {
            whole
        } else if self.view.is_at_rest() {
            // Inset the rest box by whole device pixels on opposite edges together so GPUI's
            // layout/paint pixel snapping never shifts the picture's center by 1px mid-scale.
            let scale = window.scale_factor();
            let snap = |v: Pixels| (f32::from(window.pixel_snap(v)) * scale).round();
            let (left, top) = (snap(whole.left()), snap(whole.top()));
            let (right, bottom) = (snap(whole.right()), snap(whole.bottom()));
            let max_dx = (((right - left) - 1.0) * 0.5).floor().max(0.0);
            let max_dy = (((bottom - top) - 1.0) * 0.5).floor().max(0.0);
            let dx = ((right - left) * (1.0 - share) * 0.5)
                .round()
                .clamp(0.0, max_dx);
            let dy = ((bottom - top) * (1.0 - share) * 0.5)
                .round()
                .clamp(0.0, max_dy);
            Bounds::from_corners(
                point(px((left + dx) / scale), px((top + dy) / scale)),
                point(px((right - dx) / scale), px((bottom - dy) / scale)),
            )
        } else {
            let beside = whole.center() - stage.center();
            Bounds::centered_at(
                stage.center() + beside.map(|by| by * share),
                whole.size.map(|side| side * share),
            )
        };
        let place = picture.origin - stage.origin;
        let element = div()
            .debug_selector(|| "image-viewer-picture".into())
            .absolute()
            .left(place.x)
            .top(place.y)
            .w(picture.size.width)
            .h(picture.size.height)
            .when(opacity < 1.0, |el| el.opacity(opacity))
            // `picture` already carries the exact aspect ratio of `item.size`; `Fill` avoids a
            // sub-pixel shift when an integer-rounded preview/fitted copy swaps in.
            .child(
                img(image)
                    .id("picture")
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            );
        Some(match self.slide.filter(|_| slides) {
            Some((way, arrival)) => element
                .with_animation(
                    ("arrival", arrival),
                    Animation::new(SLIDE).with_easing(|t| 1.0 - (1.0 - t) * (1.0 - t)),
                    move |el, t| {
                        el.left(place.x + px(way * SLIDE_DISTANCE * (1.0 - t)))
                            .opacity(t)
                    },
                )
                .into_any_element(),
            None => element.into_any_element(),
        })
    }

    fn render_status(&self) -> Option<AnyElement> {
        let status = match self.item.picture {
            PictureState::Loading if self.slow && self.item.preview.is_none() => div()
                .id("loader")
                .debug_selector(|| "image-viewer-loader".into())
                .role(Role::Status)
                .aria_label("Loading")
                .with_animation(
                    "dots",
                    Animation::new(Duration::from_millis(1200)).repeat(),
                    |el, turn| el.child(dots(turn)),
                )
                .into_any_element(),
            PictureState::Failed => div()
                .debug_selector(|| "image-viewer-failed".into())
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .text_size(px(theme::TEXT_SM))
                .text_color(rgba(0xffffffb3))
                .child(Icon::PhotoOff.render(px(48.0), rgba(0xffffffb3)))
                .child("Couldn't load this image")
                .into_any_element(),
            _ => return None,
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(status)
                .into_any_element(),
        )
    }

    fn render_caption(&self, closing: bool) -> impl IntoElement + use<> {
        div()
            .absolute()
            .top(px(16.0))
            .left(px(16.0))
            .max_w(gpui::relative(0.5))
            .when(!closing, |el| el.occlude())
            .flex()
            .flex_col()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(rgba(PLATE))
            .text_color(white())
            .child(
                div()
                    .truncate()
                    .text_size(px(16.0))
                    .line_height(px(25.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(emoji_text(self.item.name.clone())),
            )
            .children(self.item.meta.clone().map(|meta| {
                div()
                    .truncate()
                    .text_size(px(theme::TEXT_SM))
                    .line_height(px(19.0))
                    .opacity(0.7)
                    .child(emoji_text(meta))
            }))
    }

    fn render_controls(&self, closing: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let stops = &self.stops;
        let moved = !self.view.is_at_rest();
        let download = plate_button(
            "download",
            Icon::Download,
            "Download",
            (!closing).then_some(&stops.download),
        )
        .map(|button| {
            if self.downloading {
                if closing {
                    button.opacity(0.4)
                } else {
                    disabled(button)
                }
            } else if closing {
                button
            } else {
                lit(button).on_click(cx.listener(|viewer, _, window, cx| {
                    viewer.emit(ImageViewerEvent::Download, window, cx);
                }))
            }
        });
        let reset = plate_button(
            "reset",
            Icon::ZoomReset,
            "Reset zoom",
            (!closing).then_some(&stops.reset),
        )
        .when(!closing, |button| button.pylon_tooltip("Reset zoom"))
        .map(|button| {
            if moved {
                if closing {
                    button
                } else {
                    lit(button)
                        .on_click(cx.listener(|viewer, _, window, cx| viewer.reset(window, cx)))
                }
            } else if closing {
                button.opacity(0.4)
            } else {
                disabled(button)
            }
        });
        let close = plate_button(
            "close",
            Icon::X,
            "Close",
            (!closing).then_some(&stops.close),
        )
        .when(!closing, |button| {
            lit(button).on_click(cx.listener(|viewer, _, window, cx| viewer.close(window, cx)))
        });
        div()
            .absolute()
            .top(px(16.0))
            .right(px(16.0))
            .when(!closing, |el| el.occlude())
            .flex()
            .gap(px(8.0))
            .child(download)
            .child(reset)
            .child(close)
    }

    fn render_arrow(
        &self,
        to: GalleryMove,
        closing: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let back = to == GalleryMove::Previous;
        let (id, icon, label, focus, possible) = if back {
            let focus = &self.stops.previous;
            let possible = self.item.has_previous;
            (
                "previous",
                Icon::ChevronLeft,
                "Previous image",
                focus,
                possible,
            )
        } else {
            let focus = &self.stops.next;
            let possible = self.item.has_next;
            ("next", Icon::ChevronRight, "Next image", focus, possible)
        };
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .map(|el| {
                if back {
                    el.left(px(16.0))
                } else {
                    el.right(px(16.0))
                }
            })
            .flex()
            .items_center()
            .child(
                // It keeps the focus at an end of the set, so that it is there on the way back.
                plate_button(id, icon, label, (!closing).then_some(focus))
                    .size(px(44.0))
                    .rounded_full()
                    .when(!closing, |button| button.occlude().pylon_tooltip(label))
                    .map(|button| {
                        if possible {
                            if closing { button } else { lit(button) }
                        } else {
                            button.opacity(0.3)
                        }
                    })
                    .when(!closing, |button| {
                        button.on_click(
                            cx.listener(move |viewer, _, window, cx| viewer.step(to, window, cx)),
                        )
                    }),
            )
    }

    fn render_counter(&self, closing: bool) -> Option<impl IntoElement + use<>> {
        let (place, count) = self.item.position.filter(|_| self.item.gallery)?;
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(16.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "image-viewer-counter".into())
                        .when(!closing, |el| el.occlude())
                        .px(px(12.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(rgba(PLATE))
                        .text_color(white())
                        .text_size(px(theme::TEXT_SM))
                        .line_height(px(19.0))
                        .font_features(theme::tabular_nums())
                        .child(format!("{place} / {count}")),
                ),
        )
    }

    /// Learns where the overlay is, and follows a drag wherever in or outside of the window it goes.
    fn render_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (measuring, dragging) = (cx.entity(), cx.entity());
        let known = self.bounds;
        let pressed = self.press.is_some();
        canvas(
            move |bounds, window, cx| {
                if known != Some(bounds) {
                    window.defer(cx, move |_, cx| {
                        measuring.update(cx, |viewer, cx| {
                            viewer.bounds = Some(bounds);
                            cx.notify();
                        });
                    });
                }
            },
            move |_, (), window, _| {
                if !pressed {
                    return;
                }
                let viewer = dragging.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        viewer.update(cx, |viewer, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                viewer.on_drag(event.position, window, cx);
                            } else {
                                // Released where the window was not told.
                                viewer.press = None;
                                cx.notify();
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        dragging.update(cx, |viewer, cx| {
                            viewer.on_release(event.position, window, cx);
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

/// A button on a dark plate that reads over any picture.
fn plate_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    focus: Option<&FocusHandle>,
) -> Stateful<gpui::Div> {
    let side = if matches!(icon, Icon::ChevronLeft | Icon::ChevronRight) {
        22.0
    } else {
        18.0
    };
    div()
        .id(id)
        .debug_selector(|| format!("image-viewer-{id}"))
        .role(Role::Button)
        .aria_label(label)
        .size(px(36.0))
        .rounded(px(theme::RADIUS_MD))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(PLATE))
        .border_2()
        .border_color(gpui::transparent_black())
        .when_some(focus, |el, focus| {
            el.track_focus(focus)
                .focus_visible(|style| style.bg(rgba(PLATE_LIT)).border_color(theme::focus_ring()))
        })
        .child(icon.render(px(side), white()))
}

fn lit(button: Stateful<gpui::Div>) -> Stateful<gpui::Div> {
    button
        .cursor_pointer()
        .hover(|style| style.bg(rgba(PLATE_LIT)))
}

fn disabled(button: Stateful<gpui::Div>) -> Stateful<gpui::Div> {
    button.opacity(0.4).cursor(CursorStyle::OperationNotAllowed)
}

/// Three dots that hop one after the other; `turn` runs from 0 to 1.
fn dots(turn: f32) -> impl IntoElement {
    const HOP: f32 = 3.0;
    div()
        .flex()
        .gap(px(6.0))
        .children([0.0, 0.125, 0.25].map(|behind| {
            let at = (turn - behind).rem_euclid(1.0);
            // Up until 0.3, down until 0.6, then a rest.
            let line = (1.0 - (at - 0.3).abs() / 0.3).max(0.0);
            let height = line * line * (3.0 - 2.0 * line);
            div()
                .relative()
                .top(px(-HOP * height))
                .size(px(8.0))
                .rounded_full()
                .bg(white())
                .opacity(0.45 + 0.55 * height)
        }))
}

impl Focusable for ImageViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((scrim_opacity, picture_scale, picture_opacity)) = self.frame_motion(window, cx)
        else {
            return div().into_any_element();
        };
        let closing = self.closing.is_some();
        // The window may have become smaller since the picture was moved.
        if let (_, Some(fitted)) = self.layout(window) {
            self.view = self.view.within_reach(fitted);
        }
        let extent = self.overlay(window).size.map(f32::from);
        let stage = self.item.stage(extent);
        let cursor = match (self.view.scale > 1.0, self.press.is_some()) {
            (true, true) => CursorStyle::ClosedHand,
            (true, false) => CursorStyle::OpenHand,
            (false, _) => CursorStyle::Arrow,
        };
        let picture = self.render_picture(picture_scale, picture_opacity, closing, window, cx);
        div()
            .id("image-viewer")
            .debug_selector(|| "image-viewer".into())
            .role(Role::Dialog)
            .aria_label(self.item.name.clone())
            .absolute()
            .inset_0()
            .size_full()
            .bg(rgba(SCRIM))
            .when(scrim_opacity < 1.0, |el| el.opacity(scrim_opacity))
            .when(!closing, |el| {
                el.track_focus(&self.focus)
                    .occlude()
                    .cursor(cursor)
                    .capture_key_down(cx.listener(Self::on_key))
                    .on_scroll(cx.listener(Self::on_wheel))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_press))
            })
            .child(
                div()
                    .absolute()
                    .left(px(stage.origin.x))
                    .top(px(stage.origin.y))
                    .w(px(stage.size.width))
                    .h(px(stage.size.height))
                    .overflow_hidden()
                    .children(picture),
            )
            .children(self.render_status())
            .child(self.render_caption(closing))
            .child(self.render_controls(closing, cx))
            .when(self.item.gallery, |el| {
                el.child(self.render_arrow(GalleryMove::Previous, closing, cx))
                    .child(self.render_arrow(GalleryMove::Next, closing, cx))
                    .children(self.render_counter(closing))
            })
            .when(!closing, |el| el.child(self.render_tracker(cx)))
            .into_any_element()
    }
}
