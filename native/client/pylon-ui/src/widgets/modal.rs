use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, SharedString, Window, deferred, div, prelude::*, px,
};

use crate::emoji_text::emoji_text;
use crate::motion::{DIALOG, GROUND, Moves, appears};
use crate::theme;

/// Plain-Rust model for a modal dialog's focus ring and scrim press-and-release cancel rule.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModalModel {
    pub open: bool,
    pub focusable_count: usize,
    pub focused_index: usize,
    pub scrim_press_started: bool,
}

impl ModalModel {
    pub fn new(focusable_count: usize) -> Self {
        Self {
            open: false,
            focusable_count,
            focused_index: 0,
            scrim_press_started: false,
        }
    }

    pub fn open(&mut self, initial_index: usize) {
        self.open = true;
        self.scrim_press_started = false;
        self.focused_index = if self.focusable_count == 0 {
            0
        } else {
            initial_index.min(self.focusable_count - 1)
        };
    }

    pub fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.scrim_press_started = false;
        true
    }

    pub fn tab_next(&mut self) -> Option<usize> {
        if !self.open || self.focusable_count == 0 {
            return None;
        }
        self.focused_index = (self.focused_index + 1) % self.focusable_count;
        Some(self.focused_index)
    }

    pub fn tab_prev(&mut self) -> Option<usize> {
        if !self.open || self.focusable_count == 0 {
            return None;
        }
        self.focused_index = (self.focused_index + self.focusable_count - 1) % self.focusable_count;
        Some(self.focused_index)
    }

    pub fn scrim_mouse_down(&mut self) {
        if self.open {
            self.scrim_press_started = true;
        }
    }

    pub fn content_mouse_down(&mut self) {
        self.scrim_press_started = false;
    }

    /// Cancels only when the pointer press began AND ended on the scrim.
    pub fn scrim_mouse_up(&mut self) -> bool {
        let should_cancel = self.open && self.scrim_press_started;
        self.scrim_press_started = false;
        if should_cancel {
            self.open = false;
        }
        should_cancel
    }
}

type CancelCallback = Rc<dyn Fn(&mut Window, &mut App)>;
type BodyBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// Modal dialog overlay with occluding scrim, Tab/Shift+Tab focus trap via `capture_key_down`,
/// Escape cancel, and press-and-release scrim cancel.
pub struct Modal {
    pub focus_handle: FocusHandle,
    pub model: ModalModel,
    pub title: SharedString,
    pub width: Pixels,
    focus_ring: Vec<FocusHandle>,
    return_focus: Option<FocusHandle>,
    body: Option<BodyBuilder>,
    footer: Option<BodyBuilder>,
    on_cancel: Option<CancelCallback>,
}

impl Modal {
    pub fn new(title: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            model: ModalModel::default(),
            title: title.into(),
            width: px(theme::DIALOG_WIDTH),
            focus_ring: Vec::new(),
            return_focus: None,
            body: None,
            footer: None,
            on_cancel: None,
        }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn focus_ring(mut self, handles: Vec<FocusHandle>) -> Self {
        self.model.focusable_count = handles.len();
        self.focus_ring = handles;
        self
    }

    /// Replaces what Tab goes through, for a dialog whose fields come and go.
    pub fn set_focus_ring(&mut self, handles: Vec<FocusHandle>) {
        self.model.focusable_count = handles.len();
        self.focus_ring = handles;
    }

    pub fn body(mut self, builder: impl Fn(&mut Window, &mut App) -> AnyElement + 'static) -> Self {
        self.body = Some(Rc::new(builder));
        self
    }

    pub fn footer(
        mut self,
        builder: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.footer = Some(Rc::new(builder));
        self
    }

    pub fn on_cancel(mut self, cb: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(cb));
        self
    }

    pub fn is_open(&self) -> bool {
        self.model.open
    }

    pub fn open(
        &mut self,
        initial_focus_index: usize,
        return_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.focusable_count = self.focus_ring.len();
        self.return_focus = return_focus;
        self.model.open(initial_focus_index);
        if let Some(target) = self.focus_ring.get(self.model.focused_index) {
            window.focus(target, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub fn close(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.model.close() {
            return false;
        }
        if restore_focus && let Some(ref fh) = self.return_focus {
            window.focus(fh, cx);
        }
        cx.notify();
        true
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        if let Some(ref fh) = self.return_focus {
            window.focus(fh, cx);
        }
        if let Some(cb) = &self.on_cancel {
            let cb = cb.clone();
            cb(window, cx);
        }
        cx.notify();
    }

    fn sync_focused_index(&mut self, window: &Window) {
        if let Some(ix) = self.focus_ring.iter().position(|fh| fh.is_focused(window)) {
            self.model.focused_index = ix;
        }
    }
}

impl Focusable for Modal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Modal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.model.open {
            return div().into_any_element();
        }

        let body_el = self.body.as_ref().map(|builder| builder(window, cx));
        let footer_el = self.footer.as_ref().map(|builder| builder(window, cx));
        // One without a title begins with what it says.
        let titled = !self.title.is_empty();

        let dialog = div()
            .id(("pylon-modal-dialog", cx.entity_id().as_u64()))
            .debug_selector(|| "modal-dialog".into())
            .w_full()
            .max_w(self.width.min(px(560.0)))
            .min_w_0()
            .overflow_hidden()
            .rounded(px(theme::DIALOG_RADIUS))
            .bg(theme::gradient_surface())
            .border_1()
            .border_color(theme::border_light())
            .shadow(theme::floating_shadows())
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.model.content_mouse_down();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .when(titled, |dialog| {
                dialog.child(
                    div()
                        .px(px(18.0))
                        .pt(px(18.0))
                        .text_size(px(theme::TEXT_LG))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(emoji_text(self.title.clone())),
                )
            })
            .children(body_el.map(|body| {
                div()
                    .px(px(18.0))
                    .pt(px(if titled { theme::SPACE_2 } else { 18.0 }))
                    .pb(px(18.0))
                    .child(body)
            }))
            .children(footer_el.map(|footer| {
                div()
                    .w_full()
                    .px(px(16.0))
                    .py(px(12.0))
                    .bg(theme::faded(theme::well(), 0.40))
                    .border_t_1()
                    .border_color(theme::hairline())
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(theme::SPACE_2))
                    .child(footer)
            }));

        let scrim = div()
            .id(("pylon-modal-scrim", cx.entity_id().as_u64()))
            .track_focus(&self.focus_handle)
            .absolute()
            .inset_0()
            .size_full()
            .p(px(theme::SPACE_4))
            .bg(theme::scrim())
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "tab" => {
                        cx.stop_propagation();
                        this.sync_focused_index(window);
                        let next = if e.keystroke.modifiers.shift {
                            this.model.tab_prev()
                        } else {
                            this.model.tab_next()
                        };
                        if let Some(ix) = next
                            && let Some(fh) = this.focus_ring.get(ix)
                        {
                            window.focus(fh, cx);
                        }
                        cx.notify();
                    }
                    "escape" => {
                        cx.stop_propagation();
                        this.cancel(window, cx);
                    }
                    _ => {}
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, _| {
                    this.model.scrim_mouse_down();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    if this.model.scrim_mouse_up() {
                        if let Some(ref fh) = this.return_focus {
                            window.focus(fh, cx);
                        }
                        if let Some(cb) = &this.on_cancel {
                            let cb = cb.clone();
                            cb(window, cx);
                        }
                        cx.notify();
                    }
                }),
            )
            .child(appears(dialog, "dialog-appears", DIALOG, Moves::Overlays));
        let scrim = appears(scrim, "ground-appears", GROUND, Moves::Overlays);

        deferred(scrim).with_priority(40).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::button::{Button, ButtonVariant};
    use gpui::{Entity, point};
    use std::cell::Cell;

    #[test]
    fn focus_ring_wraps_and_press_inside_release_on_scrim_does_not_cancel() {
        let mut m = ModalModel::new(3);
        m.open(1);
        assert_eq!(m.focused_index, 1);
        assert_eq!(m.tab_next(), Some(2));
        assert_eq!(m.tab_next(), Some(0));
        assert_eq!(m.tab_prev(), Some(2));

        // Press inside dialog, release on scrim -> stays open.
        m.content_mouse_down();
        assert!(!m.scrim_mouse_up());
        assert!(m.open);

        // Press on scrim, release on scrim -> cancels.
        m.scrim_mouse_down();
        assert!(m.scrim_mouse_up());
        assert!(!m.open);
    }

    struct ModalHost {
        modal: Entity<Modal>,
        outside_focus: FocusHandle,
        btn_a: FocusHandle,
        btn_b: FocusHandle,
    }

    impl Render for ModalHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size(px(600.0))
                .track_focus(&self.outside_focus)
                .child(self.modal.clone())
        }
    }

    #[gpui::test]
    fn gpui_modal_tab_trap_scrim_cancel_and_escape(cx: &mut gpui::TestAppContext) {
        let cancelled = Rc::new(Cell::new(0u32));
        let cancel_cb = cancelled.clone();

        let (host, cx) = cx.add_window_view(|_window, cx| {
            let outside_focus = cx.focus_handle();
            let btn_a = cx.focus_handle();
            let btn_b = cx.focus_handle();
            let fa = btn_a.clone();
            let fb = btn_b.clone();
            let modal = cx.new(|cx| {
                Modal::new("Leave call?", cx)
                    .focus_ring(vec![fa.clone(), fb.clone()])
                    .body(move |_w, _cx| {
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                Button::new("cancel-btn", "Cancel")
                                    .variant(ButtonVariant::Secondary)
                                    .focus_handle(fa.clone()),
                            )
                            .child(
                                Button::new("ok-btn", "Leave")
                                    .variant(ButtonVariant::Danger)
                                    .focus_handle(fb.clone()),
                            )
                            .into_any_element()
                    })
                    .on_cancel(move |_, _| {
                        cancel_cb.set(cancel_cb.get() + 1);
                    })
            });
            ModalHost {
                modal,
                outside_focus,
                btn_a,
                btn_b,
            }
        });

        cx.update(|window, cx| {
            let outside = host.read(cx).outside_focus.clone();
            let modal = host.read(cx).modal.clone();
            window.focus(&outside, cx);
            modal.update(cx, |m, cx| {
                m.open(0, Some(outside), window, cx);
            });
        });
        cx.run_until_parked();

        // Initial focus is btn_a; Tab cycles btn_a -> btn_b -> btn_a, Shift+Tab goes back to btn_b.
        cx.update(|window, cx| {
            assert!(host.read(cx).btn_a.is_focused(window));
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            assert!(host.read(cx).btn_b.is_focused(window));
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            assert!(host.read(cx).btn_a.is_focused(window));
        });
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, cx| {
            assert!(host.read(cx).btn_b.is_focused(window));
        });

        // Press inside dialog (center 300,300), drag to scrim (10,10), release -> stays open.
        cx.simulate_mouse_down(
            point(px(300.0), px(300.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            point(px(10.0), px(10.0)),
            MouseButton::Left,
            Default::default(),
        );
        assert!(host.read_with(cx, |h, cx| h.modal.read(cx).is_open()));
        assert_eq!(cancelled.get(), 0);

        // Press and release on scrim -> cancels and restores outside focus.
        cx.simulate_click(point(px(10.0), px(10.0)), Default::default());
        assert!(!host.read_with(cx, |h, cx| h.modal.read(cx).is_open()));
        assert_eq!(cancelled.get(), 1);
        cx.update(|window, cx| {
            assert!(host.read(cx).outside_focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn modal_keeps_viewport_margins_on_narrow_window_and_requested_width_on_wide(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::size;

        let (modal, cx) = cx.add_window_view(|_, cx| {
            Modal::new("End activity?", cx)
                .width(px(theme::DIALOG_WIDTH))
                .body(|_, _| {
                    div()
                        .child("Everyone watching will return to the channel.")
                        .into_any_element()
                })
        });
        cx.update(|window, cx| {
            modal.update(cx, |m, cx| m.open(0, None, window, cx));
        });

        cx.simulate_resize(size(px(360.0), px(240.0)));
        cx.run_until_parked();
        let narrow = cx.debug_bounds("modal-dialog").expect("dialog rendered");
        assert!(
            narrow.left() >= px(12.0),
            "left margin too small: {:?}",
            narrow.left()
        );
        let right_margin = px(360.0) - narrow.right();
        assert!(
            right_margin >= px(12.0),
            "right margin too small: {:?}",
            right_margin
        );
        assert_eq!(narrow.size.width, px(360.0 - 2.0 * theme::SPACE_4));

        cx.simulate_resize(size(px(1280.0), px(800.0)));
        cx.run_until_parked();
        let wide = cx.debug_bounds("modal-dialog").expect("dialog rendered");
        assert_eq!(wide.size.width, px(theme::DIALOG_WIDTH));
        assert_eq!(wide.left(), px((1280.0 - theme::DIALOG_WIDTH) / 2.0));
    }
}
