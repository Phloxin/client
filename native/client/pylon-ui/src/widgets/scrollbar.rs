use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, ElementId, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, RenderOnce, ScrollHandle, Styled, Window, canvas, div,
    point, prelude::*, px,
};

use crate::theme;

/// Geometry calculation for a vertical scrollbar thumb.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarModel {
    pub viewport_len: f32,
    pub content_len: f32,
    pub scroll_offset: f32,
    pub track_len: f32,
    pub min_thumb_len: f32,
}

impl ScrollbarModel {
    pub fn new(viewport_len: f32, content_len: f32, scroll_offset: f32, track_len: f32) -> Self {
        Self {
            viewport_len: viewport_len.max(0.0),
            content_len: content_len.max(0.0),
            scroll_offset: scroll_offset.max(0.0),
            track_len: track_len.max(0.0),
            min_thumb_len: 24.0,
        }
    }

    pub fn max_scroll(&self) -> f32 {
        (self.content_len - self.viewport_len).max(0.0)
    }

    pub fn is_scrollable(&self) -> bool {
        self.max_scroll() > 0.5 && self.track_len > 1.0
    }

    /// Returns `(thumb_top, thumb_height)` in logical pixels along the track, or `None`
    /// when content fits inside the viewport.
    pub fn thumb_geometry(&self) -> Option<(f32, f32)> {
        if !self.is_scrollable() {
            return None;
        }
        let ratio = (self.viewport_len / self.content_len).clamp(0.0, 1.0);
        let thumb_h = (self.track_len * ratio)
            .max(self.min_thumb_len)
            .min(self.track_len);
        let travel = (self.track_len - thumb_h).max(0.0);
        let progress = (self.scroll_offset / self.max_scroll()).clamp(0.0, 1.0);
        Some((travel * progress, thumb_h))
    }

    /// Maps a desired thumb top coordinate back to a clamped positive scroll offset.
    pub fn offset_for_thumb_top(&self, thumb_top: f32) -> f32 {
        let Some((_, thumb_h)) = self.thumb_geometry() else {
            return 0.0;
        };
        let travel = self.track_len - thumb_h;
        if travel <= f32::EPSILON {
            return 0.0;
        }
        let frac = (thumb_top / travel).clamp(0.0, 1.0);
        frac * self.max_scroll()
    }
}

#[derive(Default)]
struct ScrollbarDragState {
    dragging: bool,
    grab_offset_y: f32,
    hovered: bool,
    track_bounds: Bounds<Pixels>,
}

/// 6 px vertical scrollbar overlay that appears on hover or while dragged and drives a
/// GPUI `ScrollHandle`.
#[derive(IntoElement)]
pub struct Scrollbar {
    id: ElementId,
    scroll_handle: ScrollHandle,
    parent_hovered: bool,
    always_visible: bool,
}

impl Scrollbar {
    pub fn new(id: impl Into<ElementId>, scroll_handle: ScrollHandle) -> Self {
        Self {
            id: id.into(),
            scroll_handle,
            parent_hovered: false,
            always_visible: false,
        }
    }

    /// Marks whether the owning scroll container is currently hovered.
    pub fn parent_hovered(mut self, hovered: bool) -> Self {
        self.parent_hovered = hovered;
        self
    }

    /// Keeps the thumb visible even when not hovered (useful in galleries and screenshots).
    pub fn always_visible(mut self, always: bool) -> Self {
        self.always_visible = always;
        self
    }
}

impl RenderOnce for Scrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_window, _cx| {
            ScrollbarDragState::default()
        });

        let bounds = self.scroll_handle.bounds();
        let viewport_h = f32::from(bounds.size.height);
        let max_scroll = f32::from(self.scroll_handle.max_offset().y).max(0.0);
        let scroll_y = (-f32::from(self.scroll_handle.offset().y)).clamp(0.0, max_scroll);
        let content_h = viewport_h + max_scroll;
        let track_h = (viewport_h - 4.0).max(0.0);

        let model = ScrollbarModel::new(viewport_h, content_h, scroll_y, track_h);
        let Some((thumb_top, thumb_h)) = model.thumb_geometry() else {
            return div().into_any_element();
        };

        let (dragging, bar_hovered) = {
            let st = state.read(cx);
            (st.dragging, st.hovered)
        };
        let visible = self.always_visible || self.parent_hovered || bar_hovered || dragging;

        let handle_for_drag = self.scroll_handle.clone();
        let state_for_canvas = state.clone();

        let capture = canvas(
            {
                let st = state.clone();
                move |b, _, cx| {
                    st.update(cx, |s, _| {
                        s.track_bounds = b;
                    });
                }
            },
            move |b, _, window, _| {
                if dragging {
                    let st_move = state_for_canvas.clone();
                    let h_move = handle_for_drag.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            let grab = st_move.read(cx).grab_offset_y;
                            let desired_top =
                                f32::from(e.position.y) - f32::from(b.origin.y) - grab;
                            let next_scroll = model.offset_for_thumb_top(desired_top);
                            let cur = h_move.offset();
                            h_move.set_offset(point(cur.x, px(-next_scroll)));
                            st_move.update(cx, |_, cx| cx.notify());
                        }
                    });
                    let st_up = state_for_canvas.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                            st_up.update(cx, |s, cx| {
                                s.dragging = false;
                                cx.notify();
                            });
                        }
                    });
                }
            },
        )
        .absolute()
        .size_full();

        let thumb_color = if dragging {
            theme::primary()
        } else if bar_hovered {
            theme::text_3()
        } else {
            theme::border_light()
        };

        let hover_state = state.clone();
        let down_state = state.clone();
        let down_handle = self.scroll_handle.clone();

        div()
            .id(self.id)
            .absolute()
            .top(px(2.0))
            .bottom(px(2.0))
            .right(px(2.0))
            .w(px(theme::SCROLLBAR_WIDTH + 4.0))
            .cursor(CursorStyle::PointingHand)
            .on_hover(move |is_hovered, _, cx| {
                hover_state.update(cx, |s, cx| {
                    s.hovered = *is_hovered;
                    cx.notify();
                });
            })
            .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let b = down_state.read(cx).track_bounds;
                let local_y = f32::from(e.position.y) - f32::from(b.origin.y);
                let in_thumb = local_y >= thumb_top && local_y <= thumb_top + thumb_h;
                let grab = if in_thumb {
                    local_y - thumb_top
                } else {
                    thumb_h * 0.5
                };
                if !in_thumb {
                    let next_scroll = model.offset_for_thumb_top(local_y - grab);
                    let cur = down_handle.offset();
                    down_handle.set_offset(point(cur.x, px(-next_scroll)));
                }
                down_state.update(cx, |s, cx| {
                    s.dragging = true;
                    s.grab_offset_y = grab;
                    cx.notify();
                });
            })
            .children(visible.then(|| {
                div()
                    .absolute()
                    .right(px(1.0))
                    .top(px(thumb_top))
                    .w(px(theme::SCROLLBAR_WIDTH))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(thumb_color)
            }))
            .child(capture)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_thumb_size_position_and_drag_mapping() {
        let fit = ScrollbarModel::new(200.0, 180.0, 0.0, 200.0);
        assert!(!fit.is_scrollable());
        assert!(fit.thumb_geometry().is_none());

        // Viewport 200 inside content 1000 -> thumb is 20% of 200 = 40 px.
        let m = ScrollbarModel::new(200.0, 1000.0, 0.0, 200.0);
        assert_eq!(m.thumb_geometry(), Some((0.0, 40.0)));

        // Halfway scrolled (400 / 800) -> thumb top is halfway through 160 px travel = 80 px.
        let mid = ScrollbarModel::new(200.0, 1000.0, 400.0, 200.0);
        assert_eq!(mid.thumb_geometry(), Some((80.0, 40.0)));
        assert!((mid.offset_for_thumb_top(80.0) - 400.0).abs() < 1e-3);

        // Very tall content clamps thumb to min_thumb_len (24 px).
        let tall = ScrollbarModel::new(200.0, 20_000.0, 19_800.0, 200.0);
        let (top, h) = tall.thumb_geometry().unwrap();
        assert_eq!(h, 24.0);
        assert!((top - 176.0).abs() < 1e-3);
        assert!((tall.offset_for_thumb_top(176.0) - 19_800.0).abs() < 1e-2);
    }
}
