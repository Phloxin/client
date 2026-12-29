use std::rc::Rc;

use gpui::{
    App, Bounds, Context, CursorStyle, DispatchPhase, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta, ScrollEvent,
    Window, canvas, div, prelude::*, px,
};

use crate::theme;

/// Visual preset for sliders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SliderStyle {
    /// Standard 4 px track with 14 px circular thumb.
    #[default]
    Standard,
    /// Compact 4 px track with 12 px thumb for video overlays.
    Video,
    /// 10 px level bar with an 8x18 vertical threshold marker for the voice gate.
    Gate,
}

/// Plain-Rust model for a bounded stepped slider with wheel snapping and double-click reset.
#[derive(Clone, Debug, PartialEq)]
pub struct SliderModel {
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub wheel_step: f32,
    pub value: f32,
    pub reset: f32,
    pub tick: Option<f32>,
    pub disabled: bool,
}

impl SliderModel {
    pub fn new(min: f32, max: f32, step: f32, value: f32, reset: f32) -> Self {
        let (min, max) = if min <= max { (min, max) } else { (max, min) };
        let step = if step > 0.0 && step.is_finite() {
            step
        } else {
            1.0
        };
        let mut model = Self {
            min,
            max,
            step,
            wheel_step: step,
            value: min,
            reset: reset.clamp(min, max),
            tick: None,
            disabled: false,
        };
        model.value = model.snap_and_clamp(value);
        model
    }

    pub fn with_wheel_step(mut self, wheel_step: f32) -> Self {
        if wheel_step > 0.0 && wheel_step.is_finite() {
            self.wheel_step = wheel_step;
        }
        self
    }

    pub fn with_tick(mut self, tick: f32) -> Self {
        self.tick = Some(tick.clamp(self.min, self.max));
        self
    }

    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn span(&self) -> f32 {
        (self.max - self.min).max(f32::EPSILON)
    }

    pub fn fraction(&self) -> f32 {
        ((self.value - self.min) / self.span()).clamp(0.0, 1.0)
    }

    pub fn fraction_for(&self, val: f32) -> f32 {
        ((val - self.min) / self.span()).clamp(0.0, 1.0)
    }

    /// True when the slider is sitting at its minimum (used for volume mute indicators).
    pub fn is_at_min(&self) -> bool {
        (self.value - self.min).abs() < 1e-4
    }

    pub fn snap_and_clamp(&self, raw: f32) -> f32 {
        if !raw.is_finite() {
            return self.value;
        }
        let clamped = raw.clamp(self.min, self.max);
        let steps = ((clamped - self.min) / self.step).round();
        let snapped = self.min + steps * self.step;
        snapped.clamp(self.min, self.max)
    }

    pub fn set_value(&mut self, raw: f32) -> bool {
        if self.disabled {
            return false;
        }
        let next = self.snap_and_clamp(raw);
        if (next - self.value).abs() > 1e-5 {
            self.value = next;
            true
        } else {
            false
        }
    }

    pub fn set_from_fraction(&mut self, fraction: f32) -> bool {
        let clamped = fraction.clamp(0.0, 1.0);
        let raw = self.min + clamped * self.span();
        self.set_value(raw)
    }

    /// Moves by `notches` wheel steps, snapping to multiples of `wheel_step`.
    /// For example, with `wheel_step = 5`, scrolling up one notch from 53 lands on 55,
    /// and scrolling up again lands on 60.
    pub fn wheel_steps(&mut self, notches: i32) -> bool {
        if self.disabled || notches == 0 {
            return false;
        }
        let ws = self.wheel_step.max(f32::EPSILON);
        let scaled = self.value / ws;
        let eps = 1e-4_f32;
        let target = if notches > 0 {
            let next_mult = if (scaled - scaled.round()).abs() < eps {
                scaled.round() + notches as f32
            } else {
                scaled.ceil() + (notches - 1) as f32
            };
            next_mult * ws
        } else {
            let abs_n = (-notches) as f32;
            let next_mult = if (scaled - scaled.round()).abs() < eps {
                scaled.round() - abs_n
            } else {
                scaled.floor() - (abs_n - 1.0)
            };
            next_mult * ws
        };
        let clamped = target.clamp(self.min, self.max);
        if (clamped - self.value).abs() > 1e-5 {
            self.value = clamped;
            true
        } else {
            false
        }
    }

    pub fn step_by(&mut self, delta_steps: i32) -> bool {
        if self.disabled || delta_steps == 0 {
            return false;
        }
        self.set_value(self.value + self.step * delta_steps as f32)
    }

    pub fn reset_to_default(&mut self) -> bool {
        self.set_value(self.reset)
    }

    pub fn key_down(&mut self, key: &str) -> bool {
        match key {
            "left" | "down" => self.step_by(-1),
            "right" | "up" => self.step_by(1),
            "pageup" => self.step_by(10),
            "pagedown" => self.step_by(-10),
            "home" => self.set_value(self.min),
            "end" => self.set_value(self.max),
            _ => false,
        }
    }
}

type ValueCallback = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// Interactive GPUI slider supporting pointer drag outside bounds, wheel snapping without
/// scrolling underlying containers, keyboard stepping, and double-click reset.
pub struct Slider {
    pub focus_handle: FocusHandle,
    pub model: SliderModel,
    pub style: SliderStyle,
    /// Optional live fill fraction (0.0..=1.0) painted under the gate marker when `style == Gate`.
    pub live_level: Option<f32>,
    track_bounds: Option<Bounds<Pixels>>,
    dragging: bool,
    frame_seq: u64,
    last_emit_frame: u64,
    on_change: Option<ValueCallback>,
    on_commit: Option<ValueCallback>,
}

impl Slider {
    pub fn new(model: SliderModel, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            model,
            style: SliderStyle::Standard,
            live_level: None,
            track_bounds: None,
            dragging: false,
            frame_seq: 0,
            last_emit_frame: 0,
            on_change: None,
            on_commit: None,
        }
    }

    pub fn style(mut self, style: SliderStyle) -> Self {
        self.style = style;
        self
    }

    pub fn live_level(mut self, level: Option<f32>) -> Self {
        self.live_level = level;
        self
    }

    pub fn on_change(mut self, cb: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(cb));
        self
    }

    pub fn on_commit(mut self, cb: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_commit = Some(Rc::new(cb));
        self
    }

    pub fn value(&self) -> f32 {
        self.model.value
    }

    pub fn set_value(&mut self, value: f32, cx: &mut Context<Self>) {
        if self.model.set_value(value) {
            cx.notify();
        }
    }

    pub fn set_live_level(&mut self, level: Option<f32>, cx: &mut Context<Self>) {
        self.live_level = level;
        cx.notify();
    }

    fn fraction_from_x(&self, x: Pixels) -> f32 {
        let Some(bounds) = self.track_bounds else {
            return self.model.fraction();
        };
        let w = f32::from(bounds.size.width).max(1.0);
        ((f32::from(x) - f32::from(bounds.origin.x)) / w).clamp(0.0, 1.0)
    }

    fn emit_change_throttled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.last_emit_frame == self.frame_seq {
            return;
        }
        self.last_emit_frame = self.frame_seq;
        self.emit_change_now(window, cx);
    }

    fn emit_change_now(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_change {
            let cb = cb.clone();
            cb(self.model.value, window, cx);
        }
    }

    fn emit_commit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_commit {
            let cb = cb.clone();
            cb(self.model.value, window, cx);
        }
    }
}

impl Focusable for Slider {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Slider {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frame_seq = self.frame_seq.wrapping_add(1);

        let disabled = self.model.disabled;
        let focused = !disabled && self.focus_handle.is_focused(window);
        let frac = self.model.fraction();
        let tick_frac = self.model.tick.map(|t| self.model.fraction_for(t));
        let entity = cx.entity();

        let (track_h, thumb_w, thumb_h, hit_h) = match self.style {
            SliderStyle::Standard => (
                theme::SLIDER_TRACK_HEIGHT,
                theme::SLIDER_THUMB_SIZE,
                theme::SLIDER_THUMB_SIZE,
                22.0,
            ),
            SliderStyle::Video => (
                theme::SLIDER_TRACK_HEIGHT,
                theme::SLIDER_VIDEO_THUMB_SIZE,
                theme::SLIDER_VIDEO_THUMB_SIZE,
                20.0,
            ),
            SliderStyle::Gate => (
                theme::GATE_TRACK_HEIGHT,
                theme::GATE_MARKER_WIDTH,
                theme::GATE_MARKER_HEIGHT,
                24.0,
            ),
        };

        let bounds_and_capture = canvas(
            {
                let entity = entity.clone();
                move |bounds, window, cx| {
                    let resized = entity.update(cx, |this, _| {
                        let changed = match this.track_bounds {
                            None => true,
                            Some(prev) => {
                                (f32::from(prev.size.width) - f32::from(bounds.size.width)).abs()
                                    > 0.5
                            }
                        };
                        this.track_bounds = Some(bounds);
                        changed
                    });
                    if resized {
                        let weak = entity.downgrade();
                        window.defer(cx, move |_window, cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                    bounds
                }
            },
            move |_bounds, _, window, _cx| {
                // Always there, not only while dragging: a move and the release may come before the
                // frame after the press, and would find nobody.
                let move_entity = entity.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && move_entity.read(cx).dragging {
                        move_entity.update(cx, |this, cx| {
                            let f = this.fraction_from_x(e.position.x);
                            if this.model.set_from_fraction(f) {
                                this.emit_change_throttled(window, cx);
                                cx.notify();
                            }
                        });
                    }
                });
                window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && e.button == MouseButton::Left
                        && entity.read(cx).dragging
                    {
                        entity.update(cx, |this, cx| {
                            this.dragging = false;
                            this.emit_change_now(window, cx);
                            this.emit_commit(window, cx);
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let track_width = self
            .track_bounds
            .map_or(160.0, |b| f32::from(b.size.width).max(1.0));
        let fill_w = (track_width * frac).clamp(0.0, track_width);
        let thumb_left = (fill_w - thumb_w * 0.5).clamp(0.0, (track_width - thumb_w).max(0.0));
        let track_top = (hit_h - track_h) * 0.5;
        let thumb_top = (hit_h - thumb_h) * 0.5;

        let mut track_layer = div().relative().w_full().h(px(hit_h)).child(
            // Base track
            div()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .top(px(track_top))
                .h(px(track_h))
                .rounded_full()
                .bg(if self.style == SliderStyle::Gate {
                    theme::well()
                } else {
                    theme::surface()
                })
                .when(self.style == SliderStyle::Gate, |el| {
                    el.border_1().border_color(theme::hairline())
                }),
        );

        if self.style == SliderStyle::Gate {
            if let Some(level) = self.live_level {
                let lv = level.clamp(0.0, 1.0);
                let lv_w = track_width * lv;
                let lv_fill = if lv >= frac {
                    gpui::linear_gradient(
                        90.0,
                        gpui::linear_color_stop(theme::success(), 0.0),
                        gpui::linear_color_stop(theme::primary(), 1.0),
                    )
                } else {
                    gpui::Background::from(theme::text_3())
                };
                track_layer = track_layer.child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(track_top))
                        .w(px(lv_w))
                        .h(px(track_h))
                        .rounded_full()
                        .bg(lv_fill),
                );
            }
        } else {
            track_layer = track_layer.child(
                // Filled active portion
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(track_top))
                    .w(px(fill_w))
                    .h(px(track_h))
                    .rounded_full()
                    .bg(if disabled {
                        theme::text_muted()
                    } else {
                        theme::primary()
                    }),
            );
        }

        if let Some(tf) = tick_frac {
            let tick_x = (track_width * tf - 1.0).clamp(0.0, (track_width - 2.0).max(0.0));
            track_layer = track_layer.child(
                div()
                    .absolute()
                    .left(px(tick_x))
                    .top(px(track_top - 3.0))
                    .w(px(2.0))
                    .h(px(track_h + 6.0))
                    .rounded_full()
                    .bg(theme::text_3()),
            );
        }

        let thumb = match self.style {
            SliderStyle::Gate => div()
                .absolute()
                .left(px(thumb_left))
                .top(px(thumb_top))
                .w(px(thumb_w))
                .h(px(thumb_h))
                .rounded(px(4.0))
                .bg(if disabled {
                    theme::text_3()
                } else {
                    theme::danger()
                })
                .border_2()
                .border_color(if focused {
                    theme::focus_ring()
                } else {
                    theme::background()
                })
                .shadow(theme::shadow_1()),
            SliderStyle::Video => div()
                .absolute()
                .left(px(thumb_left))
                .top(px(thumb_top))
                .w(px(thumb_w))
                .h(px(thumb_h))
                .rounded_full()
                .bg(if disabled {
                    theme::text_3()
                } else {
                    gpui::rgb(0xffffff)
                })
                .when(focused, |el| {
                    el.border_2().border_color(theme::focus_ring())
                })
                .shadow(theme::shadow_1()),
            SliderStyle::Standard => div()
                .absolute()
                .left(px(thumb_left))
                .top(px(thumb_top))
                .w(px(thumb_w))
                .h(px(thumb_h))
                .rounded_full()
                .bg(if disabled {
                    theme::text_3()
                } else {
                    theme::primary()
                })
                .when(focused, |el| {
                    el.border_2().border_color(theme::focus_ring())
                })
                .shadow(theme::shadow_1()),
        };

        track_layer = track_layer
            .child(thumb.debug_selector(|| "pylon-slider-thumb".to_string()))
            .child(bounds_and_capture);

        let mut root = div()
            .id(("pylon-slider", cx.entity_id().as_u64()))
            .w_full()
            .h(px(hit_h))
            .flex()
            .items_center()
            .cursor(if disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            });

        if !disabled {
            root = root
                .track_focus(&self.focus_handle)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        cx.stop_propagation();
                        if e.click_count >= 2 {
                            this.dragging = false;
                            if this.model.reset_to_default() {
                                this.emit_change_now(window, cx);
                                this.emit_commit(window, cx);
                                cx.notify();
                            }
                        } else {
                            this.dragging = true;
                            let f = this.fraction_from_x(e.position.x);
                            if this.model.set_from_fraction(f) {
                                this.emit_change_now(window, cx);
                            }
                            cx.notify();
                        }
                    }),
                )
                .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                    cx.stop_propagation();
                    let dy = match e.delta {
                        ScrollDelta::Lines(pt) => pt.y,
                        ScrollDelta::Pixels(pt) => f32::from(pt.y) / 24.0,
                    };
                    let notches = if dy > 0.0 {
                        dy.ceil() as i32
                    } else if dy < 0.0 {
                        dy.floor() as i32
                    } else {
                        0
                    };
                    if this.model.wheel_steps(notches) {
                        this.emit_change_now(window, cx);
                        this.emit_commit(window, cx);
                        cx.notify();
                    }
                }))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    if this.model.key_down(&e.keystroke.key) {
                        cx.stop_propagation();
                        this.emit_change_now(window, cx);
                        this.emit_commit(window, cx);
                        cx.notify();
                    }
                }));
        }

        root.child(track_layer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{InputEvent as _, point};
    use std::cell::RefCell;

    #[test]
    fn peer_volume_wheel_snap_mute_and_reset() {
        let mut m = SliderModel::new(0.0, 200.0, 1.0, 53.0, 100.0)
            .with_wheel_step(5.0)
            .with_tick(100.0);

        // From 53, one wheel step up snaps to 55.
        assert!(m.wheel_steps(1));
        assert_eq!(m.value, 55.0);
        // Next step up moves to 60.
        assert!(m.wheel_steps(1));
        assert_eq!(m.value, 60.0);

        // Drag to 0 reports muted (at min).
        assert!(m.set_from_fraction(0.0));
        assert_eq!(m.value, 0.0);
        assert!(m.is_at_min());

        // Double-click reset restores 100 and unmuted.
        assert!(m.reset_to_default());
        assert_eq!(m.value, 100.0);
        assert!(!m.is_at_min());
    }

    #[test]
    fn keyboard_steps_page_and_home_end() {
        let mut m = SliderModel::new(0.0, 100.0, 2.0, 50.0, 50.0);
        assert!(m.key_down("right"));
        assert_eq!(m.value, 52.0);
        assert!(m.key_down("pageup"));
        assert_eq!(m.value, 72.0);
        assert!(m.key_down("pagedown"));
        assert_eq!(m.value, 52.0);
        assert!(m.key_down("home"));
        assert_eq!(m.value, 0.0);
        assert!(m.key_down("end"));
        assert_eq!(m.value, 100.0);
    }

    #[gpui::test]
    fn gpui_slider_drag_outside_wheel_and_double_click_reset(cx: &mut gpui::TestAppContext) {
        let changes = Rc::new(RefCell::new(Vec::<f32>::new()));
        let commits = Rc::new(RefCell::new(Vec::<f32>::new()));
        let ch_cb = changes.clone();
        let cm_cb = commits.clone();

        let (slider, cx) = cx.add_window_view(|_window, cx| {
            let model = SliderModel::new(0.0, 200.0, 1.0, 53.0, 100.0)
                .with_wheel_step(5.0)
                .with_tick(100.0);
            Slider::new(model, cx)
                .on_change(move |v, _, _| ch_cb.borrow_mut().push(v))
                .on_commit(move |v, _, _| cm_cb.borrow_mut().push(v))
        });
        cx.run_until_parked();

        // Wheel up from 53 snaps to 55.
        cx.simulate_event(ScrollEvent {
            position: point(px(50.0), px(10.0)),
            delta: ScrollDelta::Lines(point(0.0, 1.0)),
            ..Default::default()
        });
        assert_eq!(slider.read_with(cx, |s, _| s.value()), 55.0);

        // Press and drag far past the right edge (outside bounds), then release.
        cx.simulate_mouse_down(
            point(px(50.0), px(10.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(
            point(px(2000.0), px(100.0)),
            Some(MouseButton::Left),
            Default::default(),
        );
        cx.simulate_mouse_up(
            point(px(2000.0), px(100.0)),
            MouseButton::Left,
            Default::default(),
        );
        assert_eq!(slider.read_with(cx, |s, _| s.value()), 200.0);
        assert_eq!(commits.borrow().last().copied(), Some(200.0));

        // Double click resets to 100.
        cx.simulate_event(MouseDownEvent {
            position: point(px(50.0), px(10.0)),
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 2,
            first_mouse: false,
        });
        assert_eq!(slider.read_with(cx, |s, _| s.value()), 100.0);
        assert_eq!(commits.borrow().last().copied(), Some(100.0));
    }

    #[gpui::test]
    fn a_drag_that_is_over_before_the_next_frame_is_followed_to_its_end(
        cx: &mut gpui::TestAppContext,
    ) {
        let changes = Rc::new(RefCell::new(Vec::<f32>::new()));
        let commits = Rc::new(RefCell::new(Vec::<f32>::new()));
        let (told, let_go) = (changes.clone(), commits.clone());
        let (slider, cx) = cx.add_window_view(|_window, cx| {
            let model = SliderModel::new(0.0, 200.0, 1.0, 53.0, 100.0);
            Slider::new(model, cx)
                .on_change(move |v, _, _| told.borrow_mut().push(v))
                .on_commit(move |v, _, _| let_go.borrow_mut().push(v))
        });
        cx.run_until_parked();
        let left = MouseButton::Left;
        let moved = |x: f32, pressed_button| MouseMoveEvent {
            position: point(px(x), px(10.0)),
            pressed_button,
            modifiers: Default::default(),
        };

        // All in one update: the window draws nothing in between.
        cx.update(|window, cx| {
            let frame = slider.read(cx).frame_seq;
            let press = MouseDownEvent {
                position: point(px(50.0), px(10.0)),
                button: left,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            };
            window.dispatch_event(press.to_platform_input(), cx);
            window.dispatch_event(moved(2000.0, Some(left)).to_platform_input(), cx);
            assert_eq!(slider.read(cx).value(), 200.0, "the move was seen");
            let release = MouseUpEvent {
                position: point(px(2000.0), px(10.0)),
                button: left,
                modifiers: Default::default(),
                click_count: 1,
            };
            window.dispatch_event(release.to_platform_input(), cx);
            assert!(!slider.read(cx).dragging, "the release was seen");
            assert_eq!(slider.read(cx).frame_seq, frame, "no frame in between");
        });
        assert_eq!(commits.borrow()[..], [200.0]);
        assert_eq!(changes.borrow().last().copied(), Some(200.0));

        // The pointer passing by afterwards moves nothing.
        cx.run_until_parked();
        cx.simulate_event(moved(20.0, None));
        assert_eq!(slider.read_with(cx, |s, _| s.value()), 200.0);
        assert_eq!(commits.borrow().len(), 1);
    }

    #[gpui::test]
    fn gpui_slider_measures_real_width_and_positions_thumb_without_stale_default(
        cx: &mut gpui::TestAppContext,
    ) {
        struct WideHost {
            slider: gpui::Entity<Slider>,
        }
        impl Render for WideHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(420.0)).h(px(40.0)).child(self.slider.clone())
            }
        }

        let (host, cx) = cx.add_window_view(|_window, cx| {
            let model = SliderModel::new(0.0, 100.0, 1.0, 100.0, 100.0);
            let slider = cx.new(|cx| Slider::new(model, cx));
            WideHost { slider }
        });
        cx.run_until_parked();

        let measured_w = host.read_with(cx, |h, cx| {
            f32::from(
                h.slider
                    .read(cx)
                    .track_bounds
                    .expect("track bounds measured")
                    .size
                    .width,
            )
        });
        assert!(
            (measured_w - 420.0).abs() < 1.0,
            "expected measured track width ~420px, got {measured_w}"
        );

        let thumb_bounds = cx
            .debug_bounds("pylon-slider-thumb")
            .expect("slider thumb bounds");
        let expected_left = 420.0 - theme::SLIDER_THUMB_SIZE;
        assert!(
            (f32::from(thumb_bounds.origin.x) - expected_left).abs() < 1.5,
            "expected thumb left near {expected_left}px, got {}",
            f32::from(thumb_bounds.origin.x)
        );
    }
}
