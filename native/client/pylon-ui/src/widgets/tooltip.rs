use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Anchor, AnyElement, AnyView, App, Bounds, Context, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Render, SharedString, StatefulInteractiveElement, Window,
    anchored, deferred, div, point, prelude::*, px,
};

use crate::theme;

/// Standard delay before a hovered tooltip appears.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

/// Styled tooltip view for GPUI's `.tooltip(...)` attachment.
pub struct TooltipView {
    text: SharedString,
    detail: Option<SharedString>,
}

impl TooltipView {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            detail: None,
        }
    }

    pub fn with_detail(text: impl Into<SharedString>, detail: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            detail: Some(detail.into()),
        }
    }

    /// Builds a GPUI tooltip view closure suitable for `.tooltip(...)`.
    pub fn build(
        text: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let text = text.into();
        move |_window, cx| cx.new(|_| TooltipView::new(text.clone())).into()
    }
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border())
            .shadow(theme::floating_shadows())
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text())
                    .child(self.text.clone()),
            )
            .children(self.detail.clone().map(|d| {
                div()
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text_2())
                    .child(d)
            }))
    }
}

/// Extension helper applying Pylon's styled tooltip with a 500 ms show delay.
pub trait PylonTooltipExt: StatefulInteractiveElement + Sized {
    fn pylon_tooltip(self, text: impl Into<SharedString>) -> Self {
        self.tooltip_show_delay(TOOLTIP_DELAY)
            .tooltip(TooltipView::build(text))
    }
}

impl<E: StatefulInteractiveElement + Sized> PylonTooltipExt for E {}

type ContentBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;
type DismissCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Anchored floating popover displaying arbitrary studio-themed content with outside-click
/// and Escape dismissal.
pub struct Popover {
    pub focus_handle: FocusHandle,
    pub open: bool,
    pub width: Pixels,
    target: Option<Bounds<Pixels>>,
    corner: Anchor,
    anchor: Anchor,
    return_focus: Option<FocusHandle>,
    content: Option<ContentBuilder>,
    on_dismiss: Option<DismissCallback>,
}

impl Popover {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            open: false,
            width: px(280.0),
            target: None,
            corner: Anchor::TopLeft,
            anchor: Anchor::BottomLeft,
            return_focus: None,
            content: None,
            on_dismiss: None,
        }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn placement(mut self, target_corner: Anchor, popover_anchor: Anchor) -> Self {
        self.corner = target_corner;
        self.anchor = popover_anchor;
        self
    }

    pub fn content(
        mut self,
        builder: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.content = Some(Rc::new(builder));
        self
    }

    pub fn on_dismiss(mut self, cb: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_dismiss = Some(Rc::new(cb));
        self
    }

    pub fn open_for(
        &mut self,
        target: Bounds<Pixels>,
        return_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.target = Some(target);
        self.return_focus = return_focus;
        self.open = true;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub fn dismiss(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        if restore_focus && let Some(ref fh) = self.return_focus {
            window.focus(fh, cx);
        }
        if let Some(cb) = &self.on_dismiss {
            let cb = cb.clone();
            cb(window, cx);
        }
        cx.notify();
        true
    }
}

impl Focusable for Popover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Popover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }

        let inner = self.content.as_ref().map(|b| b(window, cx));
        let panel = div()
            .id(("pylon-popover-panel", cx.entity_id().as_u64()))
            .track_focus(&self.focus_handle)
            .w(self.width)
            .p(px(theme::SPACE_3))
            .rounded(px(theme::MENU_RADIUS))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border())
            .shadow(theme::floating_shadows())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.dismiss(true, window, cx);
                }
            }))
            .children(inner);

        let mut anchor_el = anchored()
            .anchor(self.anchor)
            .snap_to_window_with_margin(px(8.0));
        if let Some(target) = self.target {
            anchor_el = anchor_el
                .attach(target, self.corner)
                .offset(point(px(0.0), px(6.0)));
        }

        let backdrop = div()
            .id(("pylon-popover-backdrop", cx.entity_id().as_u64()))
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.dismiss(true, window, cx);
                }),
            )
            .child(anchor_el.child(panel));

        deferred(backdrop).with_priority(25).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[gpui::test]
    fn gpui_popover_opens_and_dismisses_on_escape(cx: &mut gpui::TestAppContext) {
        let (popover, cx) = cx.add_window_view(|_window, cx| {
            Popover::new(cx).content(|_, _| div().child("Connection info").into_any_element())
        });
        cx.update(|window, cx| {
            popover.update(cx, |p, cx| {
                p.open_for(
                    Bounds::new(point(px(40.0), px(40.0)), size(px(120.0), px(30.0))),
                    None,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(popover.read_with(cx, |p, _| p.open));

        cx.simulate_keystrokes("escape");
        assert!(!popover.read_with(cx, |p, _| p.open));
    }
}
