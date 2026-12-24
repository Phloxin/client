// Stage-side bridge to `pylon_client_host::layer_glue` for painting opaque stage backgrounds
// around transparent video tile holes and placing tiles into `pylon-video-layer`.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use gpui::{App, Bounds, IntoElement, Pixels, Rgba, canvas, fill, prelude::*, px, rgba};
use pylon_client_host::layer_glue::{Holes, complement_rects, keep_holes_of, tile_bands};
use pylon_video_layer::{LogicalRect, Part, ScaleFit, TileId, TilePlacement, VideoLayerHandle};

/// What the holes need of the video layer.
pub trait Pictures {
    /// Puts the picture of `tile` where its hole is.
    fn place(&self, tile: TileId, placement: TilePlacement);
    /// The size of the picture `tile` shows, if it shows one.
    fn size_of(&self, tile: TileId) -> Option<(u32, u32)>;
}

impl Pictures for VideoLayerHandle {
    fn place(&self, tile: TileId, placement: TilePlacement) {
        VideoLayerHandle::place(self, tile, placement);
    }

    fn size_of(&self, tile: TileId) -> Option<(u32, u32)> {
        self.tile_content_size(tile)
    }
}

/// Shared hole bounds recorded during prepaint and consumed by the stage background canvas.
#[derive(Clone, Default)]
pub struct StageHoles {
    pub area_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub holes: Rc<RefCell<Holes>>,
    /// Which tile's picture lies over which, where tiles overlap on their way.
    order: Rc<RefCell<BTreeMap<TileId, i32>>>,
    /// The tile that shows a part of itself, and which.
    zoomed: Rc<Cell<Option<(TileId, Part)>>>,
}

impl StageHoles {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes any hole entries for tiles no longer laid out in this frame.
    pub fn retain_laid_out(&self, laid_out: &[TileId]) {
        keep_holes_of(&mut self.holes.borrow_mut(), laid_out);
        let mut order = self.order.borrow_mut();
        order.retain(|tile, _| laid_out.contains(tile));
    }

    /// Has `tile` show a part of itself from the next `tile_hole` on; every other tile is whole.
    pub fn zoom(&self, zoomed: Option<(TileId, Part)>) {
        self.zoomed.set(zoomed);
    }

    /// The part of itself that `tile` shows.
    pub fn part_of(&self, tile: TileId) -> Part {
        let zoomed = self.zoomed.get().filter(|(zoomed, _)| *zoomed == tile);
        zoomed.map_or(Part::WHOLE, |(_, part)| part)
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

    /// The holes of the tiles whose pictures lie over the one of `tile`.
    fn over(&self, tile: TileId) -> Vec<Bounds<Pixels>> {
        let order = self.order.borrow();
        let Some(own) = order.get(&tile) else {
            return Vec::new();
        };
        let holes = self.holes.borrow();
        let over = order.iter().filter(|(_, z)| *z > own);
        over.filter_map(|(tile, _)| holes.get(tile).copied())
            .collect()
    }

    /// The hole of a tile that is laid out: it fills its parent, puts the tile's picture there with
    /// `fit`, and paints black where the picture does not reach, but never over a tile that lies
    /// over this one.
    pub fn tile_hole(
        &self,
        tile_id: TileId,
        z_order: i32,
        fit: ScaleFit,
        layer: Option<Rc<dyn Pictures>>,
    ) -> impl IntoElement + use<> {
        let part = self.part_of(tile_id);
        let (measured, stage) = (self.clone(), self.clone());
        canvas(
            move |bounds, _, _| {
                measured.holes.borrow_mut().insert(tile_id, bounds);
                measured.order.borrow_mut().insert(tile_id, z_order);
            },
            move |bounds, (), window, _| {
                let scale = window.scale_factor();
                let rect = LogicalRect {
                    x: f32::from(bounds.origin.x),
                    y: f32::from(bounds.origin.y),
                    width: f32::from(bounds.size.width),
                    height: f32::from(bounds.size.height),
                };
                if let Some(layer) = &layer {
                    layer.place(
                        tile_id,
                        TilePlacement {
                            rect,
                            scale,
                            visible: true,
                            z_order,
                            fit,
                            part,
                        },
                    );
                }
                // Only a picture the layer shows leaves a part of the tile unpainted.
                let picture = layer.as_ref().and_then(|layer| layer.size_of(tile_id));
                let over = stage.over(tile_id);
                for band in tile_bands(bounds, picture, scale, fit, part) {
                    for rect in complement_rects(band, &over) {
                        window.paint_quad(fill(rect, rgba(0x000000ff)));
                    }
                }
            },
        )
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .size_full()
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
    fn a_picture_lies_under_the_ones_that_are_stacked_higher_and_are_still_there() {
        let holes = StageHoles::new();
        for (tile, z, x) in [(1, 0, 16.0), (2, 1, 226.0), (3, 2, 436.0)] {
            let place = sample_bounds(x, 400.0, 200.0, 112.0);
            holes.holes.borrow_mut().insert(TileId(tile), place);
            holes.order.borrow_mut().insert(TileId(tile), z);
        }
        let place = |tile| holes.holes.borrow()[&TileId(tile)];
        assert_eq!(holes.over(TileId(1)), [place(2), place(3)]);
        assert_eq!(holes.over(TileId(2)), [place(3)]);
        assert!(holes.over(TileId(3)).is_empty());
        holes.retain_laid_out(&[TileId(1), TileId(3)]);
        assert_eq!(holes.over(TileId(1)), [place(3)]);
    }

    #[test]
    fn only_the_tile_that_is_zoomed_shows_a_part_of_itself() {
        let holes = StageHoles::new();
        let part = Part {
            x: 0.25,
            y: 0.5,
            w: 0.5,
            h: 0.5,
        };
        holes.zoom(Some((TileId(2), part)));
        assert_eq!(holes.part_of(TileId(2)), part);
        assert_eq!(holes.part_of(TileId(1)), Part::WHOLE);
        holes.zoom(None);
        assert_eq!(holes.part_of(TileId(2)), Part::WHOLE);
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
