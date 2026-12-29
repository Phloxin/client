use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Anchor, AnyElement, AnyView, App, Bounds, Context, FocusHandle, Focusable, Global,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement, Window, anchored, deferred, div, point, prelude::*, px,
};

use crate::emoji_text::emoji_text;
use crate::fonts::ui_font;
use crate::motion::{MENU, Moves, TOOLTIP, appears};
use crate::theme;

/// Standard delay before a hovered tooltip appears.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

/// Vertical clearance between the pointer position and the visible tooltip pill so tooltips on
/// compact horizontal toolbars do not sit over the adjacent button.
pub const TOOLTIP_OFFSET_Y: f32 = theme::SPACE_5;

/// When the pointer was last pressed on something with a tooltip.
struct Pressed(Instant);

impl Global for Pressed {}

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
            .debug_selector(|| "tooltip".into())
            // A tooltip is drawn outside of the window's root and inherits no font from it.
            .font(ui_font())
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
                    .child(emoji_text(self.text.clone())),
            )
            .children(self.detail.clone().map(|d| {
                div()
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text_2())
                    .child(emoji_text(d))
            }))
    }
}

/// What a tooltip shows, until a press on its element takes it away.
struct UntilPressed {
    content: AnyView,
    built: Instant,
}

impl Render for UntilPressed {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Pressed while it was up, or while it was on its way: one that was asked for before a
        // press comes within the delay after it.
        let pressed = cx
            .try_global::<Pressed>()
            .is_some_and(|pressed| pressed.0 + TOOLTIP_DELAY > self.built);
        let content = (!pressed).then(|| self.content.clone());
        div()
            // Transparent vertical buffer keeps the visible pill clear of the pointer row whether
            // GPUI places the tooltip below the pointer or flips it above near the window bottom.
            .when(content.is_some(), |el| el.py(px(TOOLTIP_OFFSET_Y)))
            .children(content.map(|it| appears(it, "tooltip", TOOLTIP, Moves::Overlays)))
    }
}

/// Extension helper applying Pylon's tooltips with a 500 ms show delay. A press on the element
/// takes the tooltip away, also one that had not appeared yet: it would otherwise come up over
/// what the press opened.
pub trait PylonTooltipExt: StatefulInteractiveElement + Sized {
    /// The styled tooltip that says `text`.
    fn pylon_tooltip(self, text: impl Into<SharedString>) -> Self {
        self.pylon_tooltip_view(TooltipView::build(text))
    }

    /// A tooltip that draws what `build` makes.
    fn pylon_tooltip_view(
        self,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.capture_any_mouse_down(|_, _, cx| {
            let now = cx.background_executor().now();
            cx.set_global(Pressed(now));
        })
        .tooltip_show_delay(TOOLTIP_DELAY)
        .tooltip(move |window, cx| {
            let built = cx.background_executor().now();
            let content = build(window, cx);
            cx.new(|_| UntilPressed { content, built }).into()
        })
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
    flush: bool,
    priority: usize,
    target: Option<Bounds<Pixels>>,
    corner: Anchor,
    anchor: Anchor,
    gap: Option<Pixels>,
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
            flush: false,
            priority: 25,
            target: None,
            corner: Anchor::TopLeft,
            anchor: Anchor::BottomLeft,
            gap: None,
            return_focus: None,
            content: None,
            on_dismiss: None,
        }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    /// Leaves out the padding, for content that reaches the frame.
    pub fn flush(mut self) -> Self {
        self.flush = true;
        self
    }

    /// Stands over the dialogs, for a button in one of them. Else it is under them, over the panes.
    pub fn over_dialogs(mut self) -> Self {
        self.priority = 45;
        self
    }

    pub fn placement(mut self, target_corner: Anchor, popover_anchor: Anchor) -> Self {
        self.corner = target_corner;
        self.anchor = popover_anchor;
        self
    }

    /// How far it stands from its target, on whichever side of it that is. Without this it is moved down
    /// by 6 pixels, also from a target it stands above.
    pub fn gap(mut self, gap: Pixels) -> Self {
        self.gap = Some(gap);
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

/// `gap` in the direction in which something that has its `anchor` on a target's `corner` leaves the
/// target: up or down where it stands above or below, else to the side it stands on.
fn away(corner: Anchor, anchor: Anchor, gap: Pixels) -> Point<Pixels> {
    use Anchor::*;
    let top = |at| matches!(at, TopLeft | TopCenter | TopRight);
    let bottom = |at| matches!(at, BottomLeft | BottomCenter | BottomRight);
    let left = |at| matches!(at, TopLeft | LeftCenter | BottomLeft);
    let right = |at| matches!(at, TopRight | RightCenter | BottomRight);
    let none = px(0.0);
    if bottom(corner) && top(anchor) {
        point(none, gap)
    } else if top(corner) && bottom(anchor) {
        point(none, -gap)
    } else if right(corner) && left(anchor) {
        point(gap, none)
    } else if left(corner) && right(anchor) {
        point(-gap, none)
    } else {
        point(none, none)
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
            .debug_selector(|| "popover-panel".into())
            .track_focus(&self.focus_handle)
            .w(self.width)
            .when(!self.flush, |panel| panel.p(px(theme::SPACE_3)))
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
        let panel = appears(panel, "popover-appears", MENU, Moves::Overlays);

        let mut anchor_el = anchored()
            .anchor(self.anchor)
            .snap_to_window_with_margin(px(8.0));
        if let Some(target) = self.target {
            anchor_el = anchor_el
                .attach(target, self.corner)
                .offset(match self.gap {
                    Some(gap) => away(self.corner, self.anchor, gap),
                    None => point(px(0.0), px(6.0)),
                });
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

        deferred(backdrop)
            .with_priority(self.priority)
            .into_any_element()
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

    #[gpui::test]
    fn the_gap_lies_between_the_popover_and_the_side_of_its_target_it_stands_on(
        cx: &mut gpui::TestAppContext,
    ) {
        use Anchor::*;
        let target = Bounds::new(point(px(400.0), px(300.0)), size(px(120.0), px(30.0)));
        for (corner, anchor, gap) in [
            (BottomLeft, TopLeft, Some(10.0)),
            (TopLeft, BottomLeft, Some(10.0)),
            (TopRight, TopLeft, Some(10.0)),
            (TopLeft, TopRight, Some(10.0)),
            (BottomLeft, TopLeft, None),
            (TopLeft, BottomLeft, None),
        ] {
            let (popover, cx) = cx.add_window_view(|_, cx| {
                let popover = Popover::new(cx)
                    .width(px(200.0))
                    .placement(corner, anchor)
                    .content(|_, _| div().h(px(50.0)).into_any_element());
                match gap {
                    Some(gap) => popover.gap(px(gap)),
                    None => popover,
                }
            });
            cx.simulate_resize(size(px(1000.0), px(800.0)));
            cx.update(|window, cx| {
                popover.update(cx, |popover, cx| popover.open_for(target, None, window, cx));
            });
            cx.run_until_parked();
            let panel = cx.debug_bounds("popover-panel").expect("it is drawn");
            let below = panel.top() - target.bottom();
            let above = target.top() - panel.bottom();
            let (right, left) = (panel.left() - target.right(), target.left() - panel.right());
            let (found, wanted) = match (corner, anchor, gap) {
                (BottomLeft, _, Some(_)) => (below, 10.0),
                (TopLeft, BottomLeft, Some(_)) => (above, 10.0),
                (TopRight, _, _) => (right, 10.0),
                (_, TopRight, _) => (left, 10.0),
                (BottomLeft, _, None) => (below, 6.0),
                // Moved down over the target, which whoever does not ask for a gap allows for.
                _ => (above, -6.0),
            };
            assert_eq!(found, px(wanted), "{corner:?} {anchor:?} {gap:?}");
        }
    }

    /// A button with a tooltip which, pressed, puts something over itself, as a viewer does, or
    /// keeps the press to itself.
    #[derive(Default)]
    struct Opener {
        open: bool,
        gone: bool,
    }

    impl Render for Opener {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let button = div()
                .id("opener")
                .debug_selector(|| "opener".into())
                .w(px(100.0))
                .h(px(30.0))
                .pylon_tooltip("Open")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open = true;
                        cx.notify();
                    }),
                );
            div()
                .size_full()
                .when(!self.gone, |el| el.child(button))
                .when(self.open, |el| {
                    el.child(div().absolute().inset_0().size_full().occlude())
                })
        }
    }

    fn wait(cx: &mut gpui::VisualTestContext, ms: u64) {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
    }

    fn rest_on(cx: &mut gpui::VisualTestContext, x: f32) {
        cx.simulate_mouse_move(point(px(x), px(15.0)), None, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_tooltip_does_not_come_up_after_its_element_was_pressed(cx: &mut gpui::TestAppContext) {
        // Pressed before it appeared, and pressed while it was up.
        for before_press in [100, 600] {
            let (opener, cx) = cx.add_window_view(|_, _| Opener::default());
            wait(cx, 1000);
            rest_on(cx, 10.0);
            wait(cx, before_press);
            assert_eq!(cx.debug_bounds("tooltip").is_some(), before_press > 500);
            cx.simulate_click(point(px(10.0), px(15.0)), Default::default());
            cx.run_until_parked();
            assert!(opener.read_with(cx, |opener, _| opener.open));
            assert!(cx.debug_bounds("tooltip").is_none(), "{before_press}");
            wait(cx, 1000);
            assert!(cx.debug_bounds("tooltip").is_none(), "{before_press}");

            // Once the pointer has been elsewhere it says its name again.
            opener.update(cx, |opener, cx| {
                opener.open = false;
                cx.notify();
            });
            cx.run_until_parked();
            rest_on(cx, 300.0);
            rest_on(cx, 10.0);
            wait(cx, 600);
            assert!(cx.debug_bounds("tooltip").is_some(), "{before_press}");
        }
    }

    #[gpui::test]
    fn a_tooltip_goes_with_its_element(cx: &mut gpui::TestAppContext) {
        let (opener, cx) = cx.add_window_view(|_, _| Opener::default());
        rest_on(cx, 10.0);
        wait(cx, 600);
        assert!(cx.debug_bounds("tooltip").is_some());
        opener.update(cx, |opener, cx| {
            opener.gone = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("tooltip").is_none());
    }

    struct ToolbarPair;

    impl Render for ToolbarPair {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("top-a")
                                .w(px(30.0))
                                .h(px(30.0))
                                .pylon_tooltip("First button"),
                        )
                        .child(
                            div()
                                .id("top-b")
                                .debug_selector(|| "top-b".into())
                                .w(px(30.0))
                                .h(px(30.0)),
                        ),
                )
                .child(
                    div().flex().gap(px(4.0)).child(
                        div()
                            .id("bottom-a")
                            .debug_selector(|| "bottom-a".into())
                            .w(px(30.0))
                            .h(px(30.0))
                            .pylon_tooltip("Bottom button"),
                    ),
                )
        }
    }

    #[gpui::test]
    fn tooltip_clears_adjacent_toolbar_button_below_and_above(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| ToolbarPair);
        cx.simulate_resize(size(px(400.0), px(240.0)));
        cx.run_until_parked();

        // Top toolbar button: tooltip sits below the pointer and clears the neighboring button.
        cx.simulate_mouse_move(point(px(15.0), px(15.0)), None, Default::default());
        wait(cx, 600);
        let tip = cx.debug_bounds("tooltip").expect("top tooltip shown");
        let neighbor = cx.debug_bounds("top-b").expect("neighbor button");
        assert!(
            tip.top() >= px(15.0 + 1.0 + TOOLTIP_OFFSET_Y),
            "expected tooltip below pointer clearance, got {tip:?}"
        );
        assert!(
            tip.top() >= neighbor.bottom(),
            "tooltip {tip:?} overlapped adjacent button {neighbor:?}"
        );

        // Bottom toolbar button: GPUI flips upward and bottom padding keeps the pill clear above.
        cx.simulate_mouse_move(point(px(15.0), px(225.0)), None, Default::default());
        wait(cx, 600);
        let bottom_tip = cx.debug_bounds("tooltip").expect("bottom tooltip shown");
        let bottom_btn = cx.debug_bounds("bottom-a").expect("bottom button");
        assert!(
            bottom_tip.bottom() <= px(225.0 - 1.0 - TOOLTIP_OFFSET_Y),
            "expected tooltip above pointer clearance, got {bottom_tip:?}"
        );
        assert!(
            bottom_tip.bottom() <= bottom_btn.top(),
            "tooltip {bottom_tip:?} overlapped bottom button {bottom_btn:?}"
        );
    }
}
