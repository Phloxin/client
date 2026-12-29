use std::{rc::Rc, time::Duration};

use gpui::{
    App, Background, CursorStyle, ElementId, FocusHandle, FontWeight, Instant, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement, Pixels, RenderOnce,
    Rgba, SharedString, StatefulInteractiveElement, Styled, Transformation, Window, div,
    prelude::*, px, radians, size,
};

use crate::emoji_text::emoji_text;
use crate::icons::Icon;
use crate::motion::{EASE, Glide, Moves, Pace, moves, swung};
use crate::theme;

/// How long the plate takes to shrink under a press and to come back, and to lift.
const BOUNCE: Duration = Duration::from_millis(120);
/// How long an icon that has changed takes to pop.
const POP: Duration = Duration::from_millis(180);

/// Visual emphasis variants for buttons and icon buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    #[default]
    Secondary,
    Ghost,
    GhostDanger,
    Danger,
    Success,
}

/// Height and padding presets for buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    Sm,
    #[default]
    Md,
    Lg,
}

/// Plain-Rust press/hover state machine enforcing release-inside activation semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ButtonModel {
    pub pressed: bool,
    pub hovered: bool,
    pub disabled: bool,
}

impl ButtonModel {
    pub fn new(disabled: bool) -> Self {
        Self {
            pressed: false,
            hovered: false,
            disabled,
        }
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        if disabled {
            self.pressed = false;
        }
    }

    pub fn pointer_enter(&mut self) {
        self.hovered = true;
    }

    pub fn pointer_leave(&mut self) {
        self.hovered = false;
    }

    pub fn pointer_down(&mut self) {
        if !self.disabled {
            self.pressed = true;
            self.hovered = true;
        }
    }

    /// Completes a release inside the button bounds. Returns `true` when the click should fire.
    pub fn pointer_up_inside(&mut self) -> bool {
        let fire = !self.disabled && self.pressed && self.hovered;
        self.pressed = false;
        fire
    }

    /// Cancels an active press when the pointer is released outside the button bounds.
    pub fn pointer_up_outside(&mut self) -> bool {
        self.pressed = false;
        self.hovered = false;
        false
    }

    /// Handles Space or Enter activation when focused.
    pub fn key_activate(&mut self, key: &str) -> bool {
        !self.disabled && matches!(key, "enter" | "space" | " ")
    }
}

struct ButtonColors {
    bg: Background,
    bg_hover: Background,
    fg: Rgba,
    fg_hover: Rgba,
    border: Rgba,
    opacity: f32,
}

fn colors_for(variant: ButtonVariant, disabled: bool, active: bool) -> ButtonColors {
    let transparent = gpui::rgba(0x00000000);
    let base = match variant {
        ButtonVariant::Primary => ButtonColors {
            bg: theme::gradient_primary(),
            bg_hover: theme::gradient_primary_hover(),
            fg: theme::on_primary(),
            fg_hover: theme::on_primary(),
            border: theme::primary(),
            opacity: 1.0,
        },
        ButtonVariant::Secondary => ButtonColors {
            bg: if active {
                theme::border_light()
            } else {
                theme::surface()
            }
            .into(),
            bg_hover: theme::border_light().into(),
            fg: theme::text(),
            fg_hover: theme::text(),
            border: theme::border(),
            opacity: 1.0,
        },
        ButtonVariant::Ghost => ButtonColors {
            bg: if active {
                theme::row_joined()
            } else {
                transparent
            }
            .into(),
            bg_hover: theme::row_hover().into(),
            fg: if active {
                theme::text()
            } else {
                theme::text_2()
            },
            fg_hover: theme::text(),
            border: transparent,
            opacity: 1.0,
        },
        ButtonVariant::GhostDanger => ButtonColors {
            bg: transparent.into(),
            bg_hover: theme::danger_tint().into(),
            fg: theme::text_2(),
            fg_hover: theme::danger(),
            border: transparent,
            opacity: 1.0,
        },
        ButtonVariant::Danger => ButtonColors {
            bg: if active {
                theme::danger()
            } else {
                theme::danger_tint()
            }
            .into(),
            bg_hover: if active {
                theme::danger()
            } else {
                theme::danger_tint_hover()
            }
            .into(),
            fg: if active {
                gpui::rgb(0xffffff)
            } else {
                theme::danger()
            },
            fg_hover: if active {
                gpui::rgb(0xffffff)
            } else {
                theme::danger()
            },
            border: if active {
                theme::danger()
            } else {
                theme::danger_tint_hover()
            },
            opacity: 1.0,
        },
        ButtonVariant::Success => ButtonColors {
            bg: if active {
                theme::success()
            } else {
                theme::success_tint()
            }
            .into(),
            bg_hover: if active {
                theme::success_hover()
            } else {
                theme::success_tint_hover()
            }
            .into(),
            fg: if active {
                gpui::rgb(0xffffff)
            } else {
                theme::success()
            },
            fg_hover: if active {
                gpui::rgb(0xffffff)
            } else {
                theme::success()
            },
            border: if active {
                theme::success()
            } else {
                theme::success_tint_hover()
            },
            opacity: 1.0,
        },
    };

    if disabled {
        let is_ghost = matches!(variant, ButtonVariant::Ghost | ButtonVariant::GhostDanger);
        ButtonColors {
            bg: if is_ghost {
                transparent
            } else {
                theme::surface()
            }
            .into(),
            bg_hover: if is_ghost {
                transparent
            } else {
                theme::surface()
            }
            .into(),
            fg: if is_ghost {
                theme::text_2()
            } else {
                theme::text_muted()
            },
            fg_hover: if is_ghost {
                theme::text_2()
            } else {
                theme::text_muted()
            },
            border: if is_ghost {
                transparent
            } else {
                theme::hairline()
            },
            opacity: if is_ghost { 0.35 } else { 1.0 },
        }
    } else {
        base
    }
}

struct ButtonState {
    model: ButtonModel,
    focus_handle: FocusHandle,
    /// The plate's scale and how far up it is.
    press: Glide,
    lift: Glide,
    /// The icon drawn last, and when it took another's place.
    icon: Option<(Icon, Option<Instant>)>,
}

/// What a button's plate does by itself, asked for in each frame.
#[derive(Clone, Copy)]
struct Play {
    press_scale: f32,
    lifts: bool,
    /// The icon to be drawn, which pops when it is another than before.
    pops: Option<Icon>,
    now: Instant,
    moves: bool,
}

/// How a button is drawn in this frame.
#[derive(Clone, Copy)]
struct Pose {
    scale: f32,
    up: f32,
    icon_scale: f32,
    icon_alpha: f32,
    moving: bool,
}

impl ButtonState {
    fn new(disabled: bool, focus_handle: FocusHandle) -> Self {
        Self {
            model: ButtonModel::new(disabled),
            focus_handle,
            press: Glide::resting(1.0),
            lift: Glide::resting(0.0),
            icon: None,
        }
    }

    fn pose(&mut self, play: Play) -> Pose {
        let Play { now, .. } = play;
        let ButtonModel {
            pressed,
            hovered,
            disabled,
        } = self.model;
        let scale = if pressed { play.press_scale } else { 1.0 };
        let up = if play.lifts && hovered && !pressed && !disabled {
            1.0
        } else {
            0.0
        };
        if let Some(icon) = play.pops {
            let changed = self.icon.is_some_and(|(before, _)| before != icon);
            if changed || self.icon.is_none() {
                self.icon = Some((icon, changed.then_some(now)));
            }
        }
        if !play.moves {
            self.press = Glide::resting(1.0);
            self.lift = Glide::resting(0.0);
            self.icon = self.icon.map(|(icon, _)| (icon, None));
            return Pose {
                scale: 1.0,
                up: 0.0,
                icon_scale: 1.0,
                icon_alpha: 1.0,
                moving: false,
            };
        }
        self.press.aim(scale, now, BOUNCE, EASE);
        self.lift.aim(up, now, BOUNCE, EASE);
        let (scale, shrinks) = self.press.at(now, BOUNCE, EASE);
        let (up, lifts) = self.lift.at(now, BOUNCE, EASE);
        let popping = self
            .icon
            .and_then(|(_, since)| since)
            .map(|since| now.saturating_duration_since(since))
            .filter(|gone| *gone < POP);
        let (pop, icon_alpha) = popping.map_or((1.0, 1.0), |gone| {
            popped(gone.as_secs_f32() / POP.as_secs_f32())
        });
        Pose {
            scale,
            up,
            icon_scale: scale * pop,
            icon_alpha,
            moving: shrinks || lifts || popping.is_some(),
        }
    }
}

/// The scale and the opacity of a popping icon when `t` of its time has gone: it grows past its size
/// and settles, each of the two stretches eased by itself, while the opacity has one.
fn popped(t: f32) -> (f32, f32) {
    const FROM: f32 = 0.6;
    const OVER: f32 = 1.12;
    /// Where the first stretch ends.
    const TURNS: f32 = 0.6;
    let scale = if t < TURNS {
        FROM + (OVER - FROM) * EASE.at(t / TURNS)
    } else {
        OVER + (1.0 - OVER) * EASE.at((t - TURNS) / (1.0 - TURNS))
    };
    (scale, 0.4 + 0.6 * EASE.at(t))
}

type ClickHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Text button with studio variants, release-inside click semantics, keyboard activation,
/// and non-focusable disabled state.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    variant: ButtonVariant,
    size: ButtonSize,
    icon: Option<Icon>,
    disabled: bool,
    active: bool,
    full_width: bool,
    press_scale: f32,
    focus_handle: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: ButtonVariant::Secondary,
            size: ButtonSize::Md,
            icon: None,
            disabled: false,
            active: false,
            full_width: false,
            press_scale: 0.97,
            focus_handle: None,
            on_click: None,
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn full_width(mut self, full_width: bool) -> Self {
        self.full_width = full_width;
        self
    }

    /// How small the ground under the words gets while the button is pressed. The words keep their
    /// size.
    pub fn press_scale(mut self, scale: f32) -> Self {
        self.press_scale = scale;
        self
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, cx| {
            let focus_handle = self.focus_handle.clone();
            ButtonState::new(
                self.disabled,
                focus_handle.unwrap_or_else(|| cx.focus_handle()),
            )
        });

        let play = Play {
            press_scale: self.press_scale,
            lifts: false,
            pops: None,
            now: cx.background_executor().now(),
            moves: moves(Moves::Always, cx),
        };
        let (focus_handle, pressed, hovered, pose) = state.update(cx, |st, _| {
            st.model.set_disabled(self.disabled);
            (
                self.focus_handle
                    .clone()
                    .unwrap_or_else(|| st.focus_handle.clone()),
                st.model.pressed,
                st.model.hovered,
                st.pose(play),
            )
        });
        if pose.moving {
            window.request_animation_frame();
        }

        let focused = !self.disabled && focus_handle.is_focused(window);
        let colors = colors_for(self.variant, self.disabled, self.active);
        let is_hot = !self.disabled && (pressed || hovered);
        let bg = if is_hot { colors.bg_hover } else { colors.bg };
        let fg = if is_hot { colors.fg_hover } else { colors.fg };

        let (height, pad_x, text_size, icon_size) = match self.size {
            ButtonSize::Sm => (px(28.0), px(10.0), px(theme::TEXT_SM), px(14.0)),
            ButtonSize::Md => (px(34.0), px(14.0), px(theme::TEXT_BASE), px(16.0)),
            ButtonSize::Lg => (px(38.0), px(18.0), px(theme::TEXT_MD), px(18.0)),
        };

        // Only the plate moves: the room, what takes the click, and the words stay.
        let selector = self.id.clone();
        let plate = div()
            .debug_selector(move || format!("{selector}-plate"))
            .absolute()
            .inset(height * ((1.0 - pose.scale) / 2.0))
            .rounded(px(theme::RADIUS_MD))
            .bg(bg)
            .border_1()
            .border_color(if focused {
                theme::focus_ring()
            } else {
                colors.border
            });
        let mut el = div()
            .id(self.id)
            .relative()
            .h(height)
            // The plate's edge has its pixel beside the padding.
            .px(pad_x + px(1.0))
            .opacity(colors.opacity)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(text_size)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .cursor(if self.disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            });

        if self.full_width {
            el = el.w_full();
        }

        el = el.child(plate);
        if let Some(ic) = self.icon {
            el = el.child(ic.render(icon_size, fg));
        }
        el = el.child(emoji_text(self.label));

        if !self.disabled {
            let hover_state = state.clone();
            let down_state = state.clone();
            let up_state = state.clone();
            let out_state = state.clone();
            let key_state = state.clone();
            let on_click_up = self.on_click.clone();
            let on_click_key = self.on_click.clone();
            let down_focus = focus_handle.clone();

            el = el
                .track_focus(&focus_handle)
                .on_hover(move |is_hovered, _window, cx| {
                    hover_state.update(cx, |st, cx| {
                        if *is_hovered {
                            st.model.pointer_enter();
                        } else {
                            st.model.pointer_leave();
                        }
                        cx.notify();
                    });
                })
                .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
                    window.focus(&down_focus, cx);
                    down_state.update(cx, |st, cx| {
                        st.model.pointer_down();
                        cx.notify();
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, window, cx| {
                    let fire = up_state.update(cx, |st, cx| {
                        let res = st.model.pointer_up_inside();
                        cx.notify();
                        res
                    });
                    if fire && let Some(cb) = &on_click_up {
                        cb(window, cx);
                    }
                })
                .on_mouse_up_out(MouseButton::Left, move |_: &MouseUpEvent, _window, cx| {
                    out_state.update(cx, |st, cx| {
                        st.model.pointer_up_outside();
                        cx.notify();
                    });
                })
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let fire =
                        key_state.update(cx, |st, _| st.model.key_activate(&e.keystroke.key));
                    if fire {
                        cx.stop_propagation();
                        if let Some(cb) = &on_click_key {
                            cb(window, cx);
                        }
                    }
                });
        }

        el
    }
}

/// Square icon-only button sharing the same release-inside and keyboard activation semantics.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    icon: Icon,
    variant: ButtonVariant,
    size: Pixels,
    icon_size: Pixels,
    rounded_full: bool,
    disabled: bool,
    active: bool,
    press_scale: f32,
    lifts: bool,
    icon_pops: bool,
    icon_turn: Option<(f32, Pace, Moves)>,
    focus_handle: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, icon: Icon) -> Self {
        Self {
            id: id.into(),
            icon,
            variant: ButtonVariant::Ghost,
            size: px(theme::DOCK_BUTTON_SIZE),
            icon_size: px(theme::DOCK_ICON_SIZE),
            rounded_full: false,
            disabled: false,
            active: false,
            press_scale: 0.90,
            lifts: false,
            icon_pops: false,
            icon_turn: None,
            focus_handle: None,
            on_click: None,
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    pub fn icon_size(mut self, icon_size: Pixels) -> Self {
        self.icon_size = icon_size;
        self
    }

    pub fn rounded_full(mut self, rounded_full: bool) -> Self {
        self.rounded_full = rounded_full;
        self
    }

    /// How small the button gets while it is pressed.
    pub fn press_scale(mut self, scale: f32) -> Self {
        self.press_scale = scale;
        self
    }

    /// It rises by a pixel while it is pointed at.
    pub fn lifts(mut self) -> Self {
        self.lifts = true;
        self
    }

    /// Its icon pops when it changes, not when it is drawn for the first time.
    pub fn icon_pops(mut self) -> Self {
        self.icon_pops = true;
        self
    }

    /// Its icon stands turned clockwise by this many degrees, and turns there whenever the number is
    /// another than before.
    pub fn icon_turn(mut self, degrees: f32, pace: Pace, what: Moves) -> Self {
        self.icon_turn = Some((degrees, pace, what));
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, cx| {
            let focus_handle = self.focus_handle.clone();
            ButtonState::new(
                self.disabled,
                focus_handle.unwrap_or_else(|| cx.focus_handle()),
            )
        });

        let play = Play {
            press_scale: self.press_scale,
            lifts: self.lifts,
            pops: self.icon_pops.then_some(self.icon),
            now: cx.background_executor().now(),
            moves: moves(Moves::Always, cx),
        };
        let (focus_handle, pressed, hovered, pose) = state.update(cx, |st, _| {
            st.model.set_disabled(self.disabled);
            (
                self.focus_handle
                    .clone()
                    .unwrap_or_else(|| st.focus_handle.clone()),
                st.model.pressed,
                st.model.hovered,
                st.pose(play),
            )
        });
        if pose.moving {
            window.request_animation_frame();
        }

        let focused = !self.disabled && focus_handle.is_focused(window);
        let colors = colors_for(self.variant, self.disabled, self.active);
        let is_hot = !self.disabled && (pressed || hovered);
        let bg = if is_hot { colors.bg_hover } else { colors.bg };
        let fg = if is_hot { colors.fg_hover } else { colors.fg };

        let icon = self.icon.render(self.icon_size, fg);
        let turn = self.icon_turn.map_or(0.0, |(degrees, pace, what)| {
            swung((self.id.clone(), "turn"), degrees, pace, what, window, cx)
        });
        let icon = if pose.icon_scale == 1.0 && pose.icon_alpha == 1.0 && turn == 0.0 {
            icon
        } else {
            let scale = size(pose.icon_scale, pose.icon_scale);
            icon.with_transformation(
                Transformation::scale(scale)
                    .with_alpha(pose.icon_alpha)
                    .with_rotation(radians(turn.to_radians())),
            )
        };
        // Only the plate moves: the room and what takes the click stay.
        let selector = self.id.clone();
        // Boxes are drawn at whole device pixels. The same number of them goes on every side, so that
        // the plate stays around its icon.
        let device = window.scale_factor();
        let inset = self.size * ((1.0 - pose.scale) / 2.0);
        let inset = px((f32::from(inset) * device).round() / device);
        let side = self.size - inset * 2.0;
        let plate = div()
            .debug_selector(move || format!("{selector}-plate"))
            .absolute()
            .left(inset)
            .top(inset - px(pose.up))
            .size(side)
            .rounded(if self.rounded_full {
                side * 0.5
            } else {
                px(theme::RADIUS_MD * pose.scale)
            })
            .bg(bg)
            .border_1()
            .border_color(if focused {
                theme::focus_ring()
            } else {
                colors.border
            })
            .flex()
            .items_center()
            .justify_center()
            .child(icon);
        let mut el = div()
            .id(self.id)
            .relative()
            .size(self.size)
            .opacity(colors.opacity)
            .cursor(if self.disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            })
            .child(plate);

        if !self.disabled {
            let hover_state = state.clone();
            let down_state = state.clone();
            let up_state = state.clone();
            let out_state = state.clone();
            let key_state = state.clone();
            let on_click_up = self.on_click.clone();
            let on_click_key = self.on_click.clone();
            let down_focus = focus_handle.clone();

            el = el
                .track_focus(&focus_handle)
                .on_hover(move |is_hovered, _window, cx| {
                    hover_state.update(cx, |st, cx| {
                        if *is_hovered {
                            st.model.pointer_enter();
                        } else {
                            st.model.pointer_leave();
                        }
                        cx.notify();
                    });
                })
                .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
                    window.focus(&down_focus, cx);
                    down_state.update(cx, |st, cx| {
                        st.model.pointer_down();
                        cx.notify();
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, window, cx| {
                    let fire = up_state.update(cx, |st, cx| {
                        let res = st.model.pointer_up_inside();
                        cx.notify();
                        res
                    });
                    if fire && let Some(cb) = &on_click_up {
                        cb(window, cx);
                    }
                })
                .on_mouse_up_out(MouseButton::Left, move |_: &MouseUpEvent, _window, cx| {
                    out_state.update(cx, |st, cx| {
                        st.model.pointer_up_outside();
                        cx.notify();
                    });
                })
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let fire =
                        key_state.update(cx, |st, _| st.model.key_activate(&e.keystroke.key));
                    if fire {
                        cx.stop_propagation();
                        if let Some(cb) = &on_click_key {
                            cb(window, cx);
                        }
                    }
                });
        }

        el
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{MotionSwitches, set_motion};
    use gpui::{Context, Render, point};
    use std::cell::Cell;

    #[test]
    fn press_leave_release_does_nothing() {
        let mut m = ButtonModel::new(false);
        m.pointer_enter();
        m.pointer_down();
        m.pointer_leave();
        assert!(!m.pointer_up_outside());
        assert!(!m.pressed);

        // Press and release inside succeeds.
        m.pointer_enter();
        m.pointer_down();
        assert!(m.pointer_up_inside());
    }

    #[test]
    fn disabled_button_rejects_pointer_and_keyboard() {
        let mut m = ButtonModel::new(true);
        m.pointer_down();
        assert!(!m.pointer_up_inside());
        assert!(!m.key_activate("enter"));
        assert!(!m.key_activate("space"));
    }

    struct ButtonHarness {
        clicks: Rc<Cell<u32>>,
        focus: FocusHandle,
        disabled: bool,
    }

    impl Render for ButtonHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div().size(px(300.0)).p(px(20.0)).child(
                Button::new("test-btn", "Press me")
                    .variant(ButtonVariant::Primary)
                    .disabled(self.disabled)
                    .focus_handle(self.focus.clone())
                    .on_click(move |_, _| {
                        clicks.set(clicks.get() + 1);
                    }),
            )
        }
    }

    #[gpui::test]
    fn gpui_button_release_inside_vs_outside_and_keyboard(cx: &mut gpui::TestAppContext) {
        let clicks = Rc::new(Cell::new(0u32));
        let (view, cx) = cx.add_window_view(|_window, cx| ButtonHarness {
            clicks: clicks.clone(),
            focus: cx.focus_handle(),
            disabled: false,
        });
        cx.run_until_parked();

        // Click inside fires.
        cx.simulate_click(point(px(60.0), px(35.0)), Default::default());
        assert_eq!(clicks.get(), 1);

        // Press inside, move outside, release outside does NOT fire.
        cx.simulate_mouse_down(
            point(px(60.0), px(35.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_move(
            point(px(260.0), px(260.0)),
            Some(MouseButton::Left),
            Default::default(),
        );
        cx.simulate_mouse_up(
            point(px(260.0), px(260.0)),
            MouseButton::Left,
            Default::default(),
        );
        assert_eq!(clicks.get(), 1);

        // Space and Enter activate when focused.
        cx.update(|window, cx| {
            let fh = view.read(cx).focus.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("space");
        assert_eq!(clicks.get(), 3);
    }

    /// A dock button, one with words, and one that can do nothing.
    struct Moving {
        clicks: Rc<Cell<u32>>,
        icon: Icon,
        disabled: bool,
    }

    impl Render for Moving {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (icons, words) = (self.clicks.clone(), self.clicks.clone());
            div()
                .p(px(20.0))
                .child(
                    div()
                        .debug_selector(|| "icon-room".to_string())
                        .size(px(32.0))
                        .child(
                            IconButton::new("icon", self.icon)
                                .size(px(32.0))
                                .press_scale(0.92)
                                .lifts()
                                .icon_pops()
                                .disabled(self.disabled)
                                .on_click(move |_, _| icons.set(icons.get() + 1)),
                        ),
                )
                .child(
                    div()
                        .debug_selector(|| "words-room".to_string())
                        .w(px(100.0))
                        .mt(px(20.0))
                        .child(
                            Button::new("words", "Words")
                                .full_width(true)
                                .disabled(self.disabled)
                                .on_click(move |_, _| words.set(words.get() + 1)),
                        ),
                )
        }
    }

    fn moving(
        disabled: bool,
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<Moving>,
        Rc<Cell<u32>>,
        &mut gpui::VisualTestContext,
    ) {
        cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
        let clicks = Rc::new(Cell::new(0));
        let (view, cx) = cx.add_window_view(|_, _| Moving {
            clicks: clicks.clone(),
            icon: Icon::Microphone,
            disabled,
        });
        cx.run_until_parked();
        (view, clicks, cx)
    }

    /// The next frame, `later` milliseconds on. Says whether anybody had asked for it.
    fn frame(later: u64, cx: &mut gpui::VisualTestContext) -> bool {
        cx.executor().advance_clock(Duration::from_millis(later));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        asked > 0
    }

    /// Boxes are drawn at whole device pixels, half a pixel wide here.
    fn near(got: gpui::Pixels, wanted: f32) -> bool {
        (f32::from(got) - wanted).abs() < 0.26
    }

    #[gpui::test]
    fn the_plate_lifts_and_shrinks_in_its_room_and_a_click_counts_on_release(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, clicks, cx) = moving(false, cx);
        let room = cx.debug_bounds("icon-room").unwrap();
        assert_eq!(cx.debug_bounds("icon-plate"), Some(room));
        let inside = room.center();

        cx.simulate_mouse_move(inside, None, Default::default());
        for (later, up) in [(0, 0.0), (30, 0.4085), (30, 0.8024), (60, 1.0)] {
            frame(later, cx);
            let plate = cx.debug_bounds("icon-plate").unwrap();
            assert!(near(room.top() - plate.top(), up), "{plate:?}, not {up}");
            assert_eq!(plate.size, room.size);
        }
        assert!(!frame(16, cx), "lifted, it asks for nothing");

        // Pressed, it goes down again while it shrinks.
        cx.simulate_mouse_down(inside, MouseButton::Left, Default::default());
        for (later, gone) in [(0, 0.0), (30, 0.4085), (30, 0.8024), (60, 1.0)] {
            frame(later, cx);
            let plate = cx.debug_bounds("icon-plate").unwrap();
            let gap = 32.0 * 0.04 * gone;
            assert!(
                near(plate.left() - room.left(), gap),
                "{plate:?}, not {gap}"
            );
            assert!(near(room.right() - plate.right(), gap));
            assert!(near(plate.center().x - inside.x, 0.0));
            assert!(near(inside.y - plate.center().y, 1.0 - gone));
            assert_eq!(cx.debug_bounds("icon-room"), Some(room));
        }
        assert!(!frame(16, cx), "held down, it asks for nothing");
        assert_eq!(clicks.get(), 0);

        // The corner is not on the plate now, and takes the release all the same.
        let corner = room.origin + point(px(0.5), px(0.5));
        cx.simulate_mouse_move(corner, Some(MouseButton::Left), Default::default());
        cx.simulate_mouse_up(corner, MouseButton::Left, Default::default());
        assert_eq!(clicks.get(), 1, "at once, not when the plate is back");
        assert!(frame(60, cx));
        frame(60, cx);
        assert!(!frame(80, cx), "back, it asks for nothing");
        let plate = cx.debug_bounds("icon-plate").unwrap();
        assert_eq!(plate.size, room.size);
    }

    #[gpui::test]
    fn the_ground_of_a_button_with_words_shrinks_by_the_same_on_every_side(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, clicks, cx) = moving(false, cx);
        let room = cx.debug_bounds("words-room").unwrap();
        assert_eq!(cx.debug_bounds("words-plate"), Some(room));
        cx.simulate_mouse_down(room.center(), MouseButton::Left, Default::default());
        frame(120, cx);
        let plate = cx.debug_bounds("words-plate").unwrap();
        for side in [
            plate.left() - room.left(),
            plate.top() - room.top(),
            room.right() - plate.right(),
            room.bottom() - plate.bottom(),
        ] {
            assert!(near(side, 0.51), "{plate:?} in {room:?}");
        }
        assert_eq!(cx.debug_bounds("words-room"), Some(room));
        cx.simulate_mouse_up(room.center(), MouseButton::Left, Default::default());
        assert_eq!(clicks.get(), 1);
    }

    #[gpui::test]
    fn a_disabled_button_and_one_with_motion_off_stand_still(cx: &mut gpui::TestAppContext) {
        for disabled in [true, false] {
            let (_, _, cx) = moving(disabled, cx);
            if !disabled {
                cx.update(|_, cx| {
                    let off = MotionSwitches {
                        enabled: false,
                        ..MotionSwitches::ALL_ON
                    };
                    set_motion(off, cx);
                });
            }
            let room = cx.debug_bounds("icon-room").unwrap();
            cx.simulate_mouse_move(room.center(), None, Default::default());
            cx.simulate_mouse_down(room.center(), MouseButton::Left, Default::default());
            for _ in 0..3 {
                assert!(!frame(60, cx));
                assert_eq!(cx.debug_bounds("icon-plate"), Some(room));
            }
        }
    }

    #[test]
    fn an_icon_pops_past_its_size_and_settles() {
        for (t, scale, alpha) in [
            (0.0, 0.6, 0.4),
            (0.3, 0.6 + 0.52 * 0.8024, 0.4 + 0.6 * EASE.at(0.3)),
            (0.6, 1.12, 0.4 + 0.6 * EASE.at(0.6)),
            (0.8, 1.12 - 0.12 * 0.8024, 0.4 + 0.6 * EASE.at(0.8)),
            (1.0, 1.0, 1.0),
        ] {
            let got = popped(t);
            assert!(
                (got.0 - scale).abs() < 0.001 && (got.1 - alpha).abs() < 0.001,
                "{got:?} at {t}"
            );
        }
    }

    #[gpui::test]
    fn an_icon_moves_when_it_changes_and_not_when_it_is_first_drawn(cx: &mut gpui::TestAppContext) {
        let (view, _, cx) = moving(false, cx);
        assert!(!frame(16, cx), "first drawn, it stands");
        view.update(cx, |view, cx| {
            view.icon = Icon::MicrophoneOff;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(frame(90, cx));
        assert!(frame(90, cx));
        assert!(!frame(16, cx), "popped, it asks for nothing");
    }

    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    #[gpui::test]
    fn a_label_with_a_keycap_is_drawn_with_its_emoji_apart(cx: &mut gpui::TestAppContext) {
        use crate::emoji_text::emoji_texts_made;

        struct Labelled(&'static str);

        impl Render for Labelled {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().child(Button::new("labelled", self.0))
            }
        }

        for (label, apart) in [("Join room 3", false), ("Join room 3️⃣", true)] {
            let before = emoji_texts_made();
            let _ = cx.add_window_view(|_, _| Labelled(label));
            cx.run_until_parked();
            assert_eq!(emoji_texts_made() > before, apart, "{label}");
        }
    }
}
