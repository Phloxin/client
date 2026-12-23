use std::rc::Rc;

use gpui::{
    App, Background, CursorStyle, ElementId, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseUpEvent, ParentElement, Pixels, RenderOnce, Rgba,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::*, px,
};

use crate::icons::Icon;
use crate::theme;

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
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, cx| ButtonState {
            model: ButtonModel::new(self.disabled),
            focus_handle: self
                .focus_handle
                .clone()
                .unwrap_or_else(|| cx.focus_handle()),
        });

        let (focus_handle, pressed, hovered) = state.update(cx, |st, _| {
            st.model.set_disabled(self.disabled);
            (
                self.focus_handle
                    .clone()
                    .unwrap_or_else(|| st.focus_handle.clone()),
                st.model.pressed,
                st.model.hovered,
            )
        });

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

        let mut el = div()
            .id(self.id)
            .h(height)
            .px(pad_x)
            .rounded(px(theme::RADIUS_MD))
            .bg(bg)
            .opacity(colors.opacity)
            .border_1()
            .border_color(if focused {
                theme::focus_ring()
            } else {
                colors.border
            })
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

        if let Some(ic) = self.icon {
            el = el.child(ic.render(icon_size, fg));
        }
        el = el.child(self.label);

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
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, cx| ButtonState {
            model: ButtonModel::new(self.disabled),
            focus_handle: self
                .focus_handle
                .clone()
                .unwrap_or_else(|| cx.focus_handle()),
        });

        let (focus_handle, pressed, hovered) = state.update(cx, |st, _| {
            st.model.set_disabled(self.disabled);
            (
                self.focus_handle
                    .clone()
                    .unwrap_or_else(|| st.focus_handle.clone()),
                st.model.pressed,
                st.model.hovered,
            )
        });

        let focused = !self.disabled && focus_handle.is_focused(window);
        let colors = colors_for(self.variant, self.disabled, self.active);
        let is_hot = !self.disabled && (pressed || hovered);
        let bg = if is_hot { colors.bg_hover } else { colors.bg };
        let fg = if is_hot { colors.fg_hover } else { colors.fg };

        let mut el = div()
            .id(self.id)
            .size(self.size)
            .rounded(if self.rounded_full {
                self.size * 0.5
            } else {
                px(theme::RADIUS_MD)
            })
            .bg(bg)
            .opacity(colors.opacity)
            .border_1()
            .border_color(if focused {
                theme::focus_ring()
            } else {
                colors.border
            })
            .flex()
            .items_center()
            .justify_center()
            .cursor(if self.disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            })
            .child(self.icon.render(self.icon_size, fg));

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
}
