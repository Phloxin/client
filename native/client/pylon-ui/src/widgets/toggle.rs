use std::{rc::Rc, time::Duration};

use gpui::{
    App, CursorStyle, ElementId, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement, RenderOnce, Rgba, SharedString, Styled, Window, div, prelude::*,
    px,
};

use crate::motion::{Curve, EASE, Lit, Moves, Pace, swung};
use crate::theme;

/// How the knob goes to the other side, a little beyond it at first, and how the colours follow.
const KNOB: Pace = Pace::Curve(Duration::from_millis(180), Curve(0.2, 0.9, 0.3, 1.2));
const COLORS: Pace = Pace::Curve(Duration::from_millis(180), EASE);

/// The colour `t` of the way from one to another. Each is weighed by its opacity, as CSS does it.
fn mixed(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let a = from.a + (to.a - from.a) * t;
    let part = |from_part: f32, to_part: f32| {
        let weighed = from_part * from.a + (to_part * to.a - from_part * from.a) * t;
        if a > 0.0 { weighed / a } else { 0.0 }
    };
    Rgba {
        r: part(from.r, to.r),
        g: part(from.g, to.g),
        b: part(from.b, to.b),
        a,
    }
}

/// Plain-Rust model for a binary switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToggleModel {
    pub checked: bool,
    pub disabled: bool,
}

impl ToggleModel {
    pub fn new(checked: bool, disabled: bool) -> Self {
        Self { checked, disabled }
    }

    pub fn toggle(&mut self) -> Option<bool> {
        if self.disabled {
            return None;
        }
        self.checked = !self.checked;
        Some(self.checked)
    }

    pub fn key_down(&mut self, key: &str) -> Option<bool> {
        if matches!(key, "space" | " " | "enter") {
            self.toggle()
        } else {
            None
        }
    }
}

struct FocusState {
    focus_handle: FocusHandle,
}

type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// 40x22 switch control whose whole row is clickable and toggles on Space or Enter.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    checked: bool,
    disabled: bool,
    label: Option<SharedString>,
    description: Option<SharedString>,
    focus_handle: Option<FocusHandle>,
    on_change: Option<ToggleHandler>,
}

impl Toggle {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            disabled: false,
            label: None,
            description: None,
            focus_handle: None,
            on_change: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, cx| FocusState {
            focus_handle: self
                .focus_handle
                .clone()
                .unwrap_or_else(|| cx.focus_handle()),
        });
        let focus_handle = self
            .focus_handle
            .clone()
            .unwrap_or_else(|| state.read(cx).focus_handle.clone());
        let focused = !self.disabled && focus_handle.is_focused(window);

        let on = if self.checked { 1.0 } else { 0.0 };
        let mut follows = |what: &'static str, pace| {
            let id = (self.id.clone(), what);
            swung(id, on, pace, Moves::Always, window, cx)
        };
        let (knob, lit) = (follows("knob", KNOB), follows("colors", COLORS));

        let track_bg = if self.disabled {
            theme::surface()
        } else {
            mixed(theme::surface(), theme::primary(), lit)
        };

        let track_border = if focused {
            theme::focus_ring()
        } else if self.disabled {
            theme::border_light()
        } else {
            mixed(theme::border_light(), theme::primary(), lit)
        };

        let knob_bg = if self.disabled {
            theme::text_muted()
        } else {
            mixed(theme::text_2(), theme::on_primary(), lit)
        };

        let knob_left = px(2.0 + 18.0 * knob);

        let track = div()
            .debug_selector(|| "toggle-switch".into())
            .relative()
            .flex_none()
            .w(px(theme::TOGGLE_WIDTH))
            .h(px(theme::TOGGLE_HEIGHT))
            .rounded_full()
            .bg(track_bg)
            .border_1()
            .border_color(track_border)
            .child(
                div()
                    .debug_selector(|| "toggle-knob".into())
                    .absolute()
                    .top(px(2.0))
                    .left(knob_left)
                    .size(px(16.0))
                    .rounded_full()
                    .bg(knob_bg),
            );

        let mut row = div()
            .id(self.id)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .cursor(if self.disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            });

        if self.label.is_some() || self.description.is_some() {
            // As wide as the switch leaves room for, so that long words wrap instead of pushing it out.
            let mut text_col = div().flex_auto().min_w_0().flex().flex_col().gap(px(2.0));
            if let Some(lbl) = self.label {
                text_col = text_col.child(
                    div()
                        .text_size(px(theme::TEXT_BASE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if self.disabled {
                            theme::text_muted()
                        } else {
                            theme::text()
                        })
                        .child(lbl),
                );
            }
            if let Some(desc) = self.description {
                text_col = text_col.child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text_3())
                        .child(desc),
                );
            }
            row = row.child(text_col);
        }

        row = row.child(track);

        if !self.disabled {
            let checked = self.checked;
            let on_click = self.on_change.clone();
            let on_key = self.on_change.clone();
            let click_focus = focus_handle.clone();
            row = row
                .track_focus(&focus_handle)
                .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
                    window.focus(&click_focus, cx);
                    if let Some(cb) = &on_click {
                        cb(!checked, window, cx);
                    }
                })
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let mut m = ToggleModel::new(checked, false);
                    if let Some(next) = m.key_down(&e.keystroke.key) {
                        cx.stop_propagation();
                        if let Some(cb) = &on_key {
                            cb(next, window, cx);
                        }
                    }
                });
        }

        row
    }
}

/// Option item inside a segmented choice bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentedOption {
    pub id: String,
    pub label: SharedString,
    pub disabled: bool,
}

impl SegmentedOption {
    pub fn new(id: impl Into<String>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Plain-Rust model for a segmented choice control with arrow-key navigation.
#[derive(Clone, Debug)]
pub struct SegmentedChoiceModel {
    pub options: Vec<SegmentedOption>,
    pub selected: usize,
    pub disabled: bool,
}

impl SegmentedChoiceModel {
    pub fn new(options: Vec<SegmentedOption>, selected: usize) -> Self {
        let clamped = if options.is_empty() {
            0
        } else {
            selected.min(options.len() - 1)
        };
        Self {
            options,
            selected: clamped,
            disabled: false,
        }
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.options.get(self.selected).map(|o| o.id.as_str())
    }

    pub fn select(&mut self, ix: usize) -> Option<usize> {
        if self.disabled {
            return None;
        }
        let opt = self.options.get(ix)?;
        if opt.disabled || ix == self.selected {
            return None;
        }
        self.selected = ix;
        Some(ix)
    }

    pub fn move_next(&mut self) -> Option<usize> {
        if self.disabled || self.options.is_empty() {
            return None;
        }
        let len = self.options.len();
        for step in 1..=len {
            let cand = (self.selected + step) % len;
            if !self.options[cand].disabled && cand != self.selected {
                self.selected = cand;
                return Some(cand);
            }
        }
        None
    }

    pub fn move_prev(&mut self) -> Option<usize> {
        if self.disabled || self.options.is_empty() {
            return None;
        }
        let len = self.options.len();
        for step in 1..=len {
            let cand = (self.selected + len - step) % len;
            if !self.options[cand].disabled && cand != self.selected {
                self.selected = cand;
                return Some(cand);
            }
        }
        None
    }

    pub fn move_home(&mut self) -> Option<usize> {
        if self.disabled {
            return None;
        }
        let ix = self.options.iter().position(|o| !o.disabled)?;
        if ix != self.selected {
            self.selected = ix;
            Some(ix)
        } else {
            None
        }
    }

    pub fn move_end(&mut self) -> Option<usize> {
        if self.disabled {
            return None;
        }
        let ix = self.options.iter().rposition(|o| !o.disabled)?;
        if ix != self.selected {
            self.selected = ix;
            Some(ix)
        } else {
            None
        }
    }

    pub fn key_down(&mut self, key: &str) -> Option<usize> {
        match key {
            "right" | "down" => self.move_next(),
            "left" | "up" => self.move_prev(),
            "home" => self.move_home(),
            "end" => self.move_end(),
            _ => None,
        }
    }
}

type SegmentedHandler = Rc<dyn Fn(usize, &str, &mut Window, &mut App)>;

/// Horizontal segmented choice control navigable by clicks and arrow keys.
#[derive(IntoElement)]
pub struct SegmentedChoice {
    id: ElementId,
    options: Vec<SegmentedOption>,
    selected: usize,
    disabled: bool,
    focus_handle: Option<FocusHandle>,
    on_change: Option<SegmentedHandler>,
}

impl SegmentedChoice {
    pub fn new(id: impl Into<ElementId>, options: Vec<SegmentedOption>, selected: usize) -> Self {
        Self {
            id: id.into(),
            options,
            selected,
            disabled: false,
            focus_handle: None,
            on_change: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn on_change(
        mut self,
        handler: impl Fn(usize, &str, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for SegmentedChoice {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, cx| FocusState {
            focus_handle: self
                .focus_handle
                .clone()
                .unwrap_or_else(|| cx.focus_handle()),
        });
        let focus_handle = self
            .focus_handle
            .clone()
            .unwrap_or_else(|| state.read(cx).focus_handle.clone());
        let focused = !self.disabled && focus_handle.is_focused(window);

        let lit = Lit::new(
            (self.id.clone(), "lit"),
            self.options.len(),
            Some(self.selected),
            window,
            cx,
        );

        let mut bar = div()
            .id(self.id)
            .relative()
            .child(lit.bar())
            .children(lit.field().map(|field| {
                field
                    .top(px(3.0))
                    .h(px(26.0))
                    .rounded(px(7.0))
                    .bg(theme::surface())
                    .shadow(theme::shadow_1())
            }))
            .p(px(3.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(theme::ground(theme::Ground::Choice))
            .border_1()
            .border_color(if focused {
                theme::focus_ring()
            } else {
                theme::hairline()
            })
            .flex()
            .items_center()
            .gap(px(2.0));

        if !self.disabled {
            let options_for_key = self.options.clone();
            let selected_for_key = self.selected;
            let on_key = self.on_change.clone();
            bar =
                bar.track_focus(&focus_handle)
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        let mut m =
                            SegmentedChoiceModel::new(options_for_key.clone(), selected_for_key);
                        if let Some(next) = m.key_down(&e.keystroke.key) {
                            cx.stop_propagation();
                            if let Some(cb) = &on_key {
                                cb(next, &m.options[next].id, window, cx);
                            }
                        }
                    });
        }

        for (ix, opt) in self.options.iter().enumerate() {
            let is_selected = ix == self.selected;
            let item_disabled = self.disabled || opt.disabled;
            let is_lit = lit.is_on(ix);
            let bg = if is_lit {
                theme::surface()
            } else {
                gpui::rgba(0x00000000)
            };
            let fg = if item_disabled {
                theme::text_muted()
            } else if is_selected {
                theme::text()
            } else {
                theme::text_2()
            };

            let mut seg = div()
                .id(("pylon-seg", ix))
                .px(px(12.0))
                .h(px(26.0))
                .rounded(px(7.0))
                .bg(bg)
                .relative()
                .when(is_lit && !item_disabled, |el| el.shadow(theme::shadow_1()))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(theme::TEXT_SM))
                .font_weight(if is_selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .cursor(if item_disabled {
                    CursorStyle::Arrow
                } else {
                    CursorStyle::PointingHand
                })
                .child(lit.segment(ix))
                .child(opt.label.clone());

            if !item_disabled {
                let on_click = self.on_change.clone();
                let opt_id = opt.id.clone();
                let click_focus = focus_handle.clone();
                seg =
                    seg.on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
                        window.focus(&click_focus, cx);
                        if let Some(cb) = &on_click {
                            cb(ix, &opt_id, window, cx);
                        }
                    });
            }

            bar = bar.child(seg);
        }

        bar
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, point};

    #[test]
    fn toggle_model_flips_unless_disabled() {
        let mut m = ToggleModel::new(false, false);
        assert_eq!(m.key_down("space"), Some(true));
        assert_eq!(m.toggle(), Some(false));
        m.disabled = true;
        assert_eq!(m.toggle(), None);
        assert_eq!(m.key_down("space"), None);
    }

    #[test]
    fn segmented_choice_arrows_wrap_and_skip_disabled() {
        let mut m = SegmentedChoiceModel::new(
            vec![
                SegmentedOption::new("vad", "Voice"),
                SegmentedOption::new("ptt", "PTT").disabled(true),
                SegmentedOption::new("ttt", "Toggle"),
            ],
            0,
        );
        assert_eq!(m.key_down("right"), Some(2));
        assert_eq!(m.selected_id(), Some("ttt"));
        assert_eq!(m.key_down("right"), Some(0));
        assert_eq!(m.key_down("left"), Some(2));
        assert_eq!(m.key_down("home"), Some(0));
        assert_eq!(m.key_down("end"), Some(2));
    }

    struct ToggleHarness {
        checked: bool,
        selected: usize,
        toggle_focus: FocusHandle,
        seg_focus: FocusHandle,
    }

    impl Render for ToggleHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity();
            let seg_entity = cx.entity();
            div()
                .size(px(360.0))
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(16.0))
                .child(
                    Toggle::new("t1", self.checked)
                        .label("Voice gate")
                        .focus_handle(self.toggle_focus.clone())
                        .on_change(move |val, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.checked = val;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    SegmentedChoice::new(
                        "s1",
                        vec![
                            SegmentedOption::new("a", "Voice Activity"),
                            SegmentedOption::new("b", "Push to Talk"),
                            SegmentedOption::new("c", "Toggle to Talk"),
                        ],
                        self.selected,
                    )
                    .focus_handle(self.seg_focus.clone())
                    .on_change(move |ix, _, _, cx| {
                        seg_entity.update(cx, |this, cx| {
                            this.selected = ix;
                            cx.notify();
                        });
                    }),
                )
        }
    }

    #[gpui::test]
    fn gpui_toggle_click_space_and_segmented_arrows(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_window, cx| ToggleHarness {
            checked: false,
            selected: 0,
            toggle_focus: cx.focus_handle(),
            seg_focus: cx.focus_handle(),
        });
        cx.run_until_parked();

        // Clicking anywhere on the toggle row flips it.
        cx.simulate_mouse_down(
            point(px(40.0), px(24.0)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(view.read_with(cx, |v, _| v.checked));

        // Space flips while focused.
        cx.simulate_keystrokes("space");
        assert!(!view.read_with(cx, |v, _| v.checked));

        // Focus segmented choice and navigate with arrows.
        cx.update(|window, cx| {
            let fh = view.read(cx).seg_focus.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("right");
        assert_eq!(view.read_with(cx, |v, _| v.selected), 1);
        cx.simulate_keystrokes("right");
        assert_eq!(view.read_with(cx, |v, _| v.selected), 2);
        cx.simulate_keystrokes("left");
        assert_eq!(view.read_with(cx, |v, _| v.selected), 1);
    }

    struct Described(bool);

    impl Render for Described {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let this = cx.entity();
            let toggle = Toggle::new("described", self.0)
                .label("A label")
                .description("words ".repeat(40))
                .on_change(move |on, _, cx| {
                    this.update(cx, |this, cx| {
                        this.0 = on;
                        cx.notify();
                    });
                });
            let room = div()
                .debug_selector(|| "room".into())
                .w(px(300.0))
                .child(toggle);
            div().size_full().flex().flex_col().child(room)
        }
    }

    #[gpui::test]
    fn a_long_description_wraps_beside_the_switch_and_all_its_rows_are_clickable(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| Described(false));
        cx.run_until_parked();
        let bounds = |cx: &mut gpui::VisualTestContext, of: &'static str| {
            cx.debug_bounds(of).expect("it is drawn")
        };
        let (room, switch) = (bounds(cx, "room"), bounds(cx, "toggle-switch"));
        assert_eq!(switch.right(), room.right());
        assert_eq!(switch.size.width, px(theme::TOGGLE_WIDTH));
        // 240 letters, of which no 40 fit beside the switch.
        assert!(room.size.height > px(6.0 * theme::TEXT_SM));
        let last_row = point(room.left() + px(5.0), room.bottom() - px(5.0));
        cx.simulate_click(last_row, Default::default());
        assert!(view.read_with(cx, |view, _| view.0));
    }
}
