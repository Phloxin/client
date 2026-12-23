// Stage-side bridge to `pylon_client_host::layer_glue` for painting opaque stage backgrounds
// around transparent video tile holes and placing tiles into `pylon-video-layer`.

use std::{cell::RefCell, rc::Rc};

use gpui::{App, Bounds, IntoElement, Pixels, Rgba, canvas, fill, prelude::*, px};
use pylon_client_host::layer_glue::{Holes, complement_rects, hole_element, keep_holes_of};
use pylon_video_layer::{ScaleFit, TileId, VideoLayerHandle};

/// Shared hole bounds recorded during prepaint and consumed by the stage background canvas.
#[derive(Clone, Default)]
pub struct StageHoles {
    pub area_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub holes: Rc<RefCell<Holes>>,
}

impl StageHoles {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes any hole entries for tiles no longer laid out in this frame.
    pub fn retain_laid_out(&self, laid_out: &[TileId]) {
        keep_holes_of(&mut self.holes.borrow_mut(), laid_out);
    }

    /// Returns the measured stage area bounds from the most recent prepaint pass.
    pub fn area(&self) -> Option<Bounds<Pixels>> {
        *self.area_bounds.borrow()
    }

    /// Paints `bg` across the entire stage area except where transparent video holes sit.
    #[allow(dead_code)]
    pub fn background_canvas(&self, bg: Rgba) -> impl IntoElement {
        self.background_canvas_on_resize(bg, |_, _| {})
    }

    /// Paints `bg` around all laid-out video holes and notifies `on_resize` whenever the measured
    /// stage area changes dimensions so uniform grid layouts recompute without continuous redraws.
    pub fn background_canvas_on_resize(
        &self,
        bg: Rgba,
        on_resize: impl Fn(Bounds<Pixels>, &mut App) + 'static,
    ) -> impl IntoElement {
        let area_bounds = Rc::clone(&self.area_bounds);
        let holes = Rc::clone(&self.holes);
        canvas(
            move |bounds, _, cx| {
                let prev = *area_bounds.borrow();
                *area_bounds.borrow_mut() = Some(bounds);
                let size_changed = match prev {
                    None => true,
                    Some(p) => {
                        (f32::from(p.size.width) - f32::from(bounds.size.width)).abs() > 0.5
                            || (f32::from(p.size.height) - f32::from(bounds.size.height)).abs()
                                > 0.5
                    }
                };
                if size_changed {
                    on_resize(bounds, cx);
                }
                bounds
            },
            move |_, bounds, window, _| {
                let active: Vec<Bounds<Pixels>> = holes.borrow().values().copied().collect();
                for rect in complement_rects(bounds, &active) {
                    window.paint_quad(fill(rect, bg));
                }
            },
        )
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .size_full()
    }

    /// Produces the transparent hole element for one laid-out video tile.
    pub fn tile_hole(
        &self,
        tile_id: TileId,
        z_order: i32,
        fit: ScaleFit,
        layer: Option<VideoLayerHandle>,
    ) -> impl IntoElement {
        hole_element(tile_id, z_order, fit, layer, Rc::clone(&self.holes))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::*;

    fn sample_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    #[test]
    fn retain_laid_out_drops_removed_tile_holes_and_keeps_active_ones() {
        let holes = StageHoles::new();
        {
            let mut map = holes.holes.borrow_mut();
            map.insert(TileId(1), sample_bounds(16.0, 16.0, 640.0, 360.0));
            map.insert(TileId(2), sample_bounds(16.0, 400.0, 200.0, 112.0));
            map.insert(TileId(3), sample_bounds(226.0, 400.0, 200.0, 112.0));
        }
        holes.retain_laid_out(&[TileId(1), TileId(3)]);
        let remaining: Vec<TileId> = holes.holes.borrow().keys().copied().collect();
        assert_eq!(remaining, vec![TileId(1), TileId(3)]);
    }

    #[test]
    fn area_tracks_latest_measured_stage_bounds() {
        let holes = StageHoles::new();
        assert!(holes.area().is_none());
        let expected = sample_bounds(240.0, 0.0, 1040.0, 800.0);
        *holes.area_bounds.borrow_mut() = Some(expected);
        assert_eq!(holes.area(), Some(expected));
    }
}
