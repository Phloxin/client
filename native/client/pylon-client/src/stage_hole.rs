// Stage-side bridge to `pylon_client_host::layer_glue` for painting opaque stage backgrounds
// around transparent video tile holes and placing tiles into `pylon-video-layer`.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui::{App, Bounds, IntoElement, Pixels, Rgba, canvas, fill, prelude::*, px, rgba};
use pylon_client_host::layer_glue::{
    CurrentLayer, Holes, complement_rects, keep_holes_of, tile_bands,
};
use pylon_video_layer::{LogicalRect, Part, ScaleFit, TileId, TilePlacement, VideoLayerHandle};

/// What the holes need of the video layer.
pub trait Pictures {
    /// Puts the picture of `tile` where its hole is.
    fn place(&self, tile: TileId, placement: TilePlacement);
    /// The size of the picture `tile` shows, if it shows one.
    fn size_of(&self, tile: TileId) -> Option<(u32, u32)>;
    /// Commits tile placement changes deferred until after GPUI presents the frame.
    fn commit_deferred(&self);
}

impl Pictures for VideoLayerHandle {
    fn place(&self, tile: TileId, placement: TilePlacement) {
        VideoLayerHandle::place(self, tile, placement);
    }

    fn size_of(&self, tile: TileId) -> Option<(u32, u32)> {
        self.tile_content_size(tile)
    }

    fn commit_deferred(&self) {
        VideoLayerHandle::commit_deferred(self);
    }
}

impl Pictures for CurrentLayer<VideoLayerHandle> {
    fn place(&self, tile: TileId, placement: TilePlacement) {
        if let Some(layer) = self.get() {
            VideoLayerHandle::place(&layer, tile, placement);
        }
    }

    fn size_of(&self, tile: TileId) -> Option<(u32, u32)> {
        self.get().and_then(|layer| layer.tile_content_size(tile))
    }

    fn commit_deferred(&self) {
        if let Some(layer) = self.get() {
            VideoLayerHandle::commit_deferred(&layer);
        }
    }
}

/// Shared hole bounds recorded during prepaint and consumed by the stage background canvas.
#[derive(Clone, Default)]
pub struct StageHoles {
    pub area_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub holes: Rc<RefCell<Holes>>,
    /// Which tile's picture lies over which, where tiles overlap on their way.
    order: Rc<RefCell<BTreeMap<TileId, i32>>>,
    /// Tiles currently gliding between places; they keep `ScaleFit::Contain` until settled so a
    /// tile leaving the main area does not jump to `Cover` zoom on its first frame.
    gliding: Rc<RefCell<BTreeSet<TileId>>>,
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
        let mut gliding = self.gliding.borrow_mut();
        gliding.retain(|tile| laid_out.contains(tile));
    }

    /// Marks whether `tile` is currently gliding between positions.
    pub fn set_gliding(&self, tile: TileId, moving: bool) {
        let mut gliding = self.gliding.borrow_mut();
        if moving {
            gliding.insert(tile);
        } else {
            gliding.remove(&tile);
        }
    }

    /// Whether `tile` is currently gliding between positions.
    pub fn is_gliding(&self, tile: TileId) -> bool {
        self.gliding.borrow().contains(&tile)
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
        let on_resize = Rc::new(on_resize);
        canvas(
            move |bounds, window, cx| {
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
                    // Defer out of prepaint so a view notify inside `on_resize` marks the window
                    // dirty instead of being dropped during layout.
                    let on_resize = Rc::clone(&on_resize);
                    window.defer(cx, move |_, cx| {
                        on_resize(bounds, cx);
                    });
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

    /// The full frame bounds (including the 1 px border) of tiles stacked above `tile`.
    pub fn over_frames(&self, tile: TileId) -> Vec<Bounds<Pixels>> {
        self.over(tile)
            .into_iter()
            .map(|hole| hole.dilate(px(1.0)))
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
            move |bounds, (), window, cx| {
                let scale = window.scale_factor();
                let rect = LogicalRect {
                    x: f32::from(bounds.origin.x),
                    y: f32::from(bounds.origin.y),
                    width: f32::from(bounds.size.width),
                    height: f32::from(bounds.size.height),
                };
                let effective_fit = if stage.is_gliding(tile_id) {
                    ScaleFit::Contain
                } else {
                    fit
                };
                if let Some(layer) = &layer {
                    layer.place(
                        tile_id,
                        TilePlacement {
                            rect,
                            scale,
                            visible: true,
                            z_order,
                            fit: effective_fit,
                            part,
                        },
                    );
                    // Flush deferred placements even when a view-local redraw skips `RootView`.
                    let commit_layer = Rc::clone(layer);
                    cx.defer(move |_| {
                        commit_layer.commit_deferred();
                    });
                }
                // Only a picture the layer shows leaves a part of the tile unpainted.
                let picture = layer.as_ref().and_then(|layer| layer.size_of(tile_id));
                let over = stage.over(tile_id);
                for band in tile_bands(bounds, picture, scale, effective_fit, part) {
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

    #[derive(Clone, Default)]
    struct RecordingLayer {
        placed: Rc<RefCell<Vec<(TileId, TilePlacement)>>>,
        commits: Rc<Cell<usize>>,
    }

    impl Pictures for RecordingLayer {
        fn place(&self, tile: TileId, placement: TilePlacement) {
            self.placed.borrow_mut().push((tile, placement));
        }

        fn size_of(&self, _: TileId) -> Option<(u32, u32)> {
            Some((1280, 720))
        }

        fn commit_deferred(&self) {
            self.commits.set(self.commits.get() + 1);
        }
    }

    impl pylon_client_host::layer_glue::HoleLayer for RecordingLayer {
        fn place(&self, tile: TileId, placement: TilePlacement) {
            self.placed.borrow_mut().push((tile, placement));
        }

        fn tile_content_size(&self, _: TileId) -> Option<(u32, u32)> {
            Some((1280, 720))
        }

        fn commit_deferred(&self) {
            self.commits.set(self.commits.get() + 1);
        }
    }

    struct HoleView {
        holes: StageHoles,
        layer: RecordingLayer,
        use_layer_glue: bool,
    }

    impl gpui::Render for HoleView {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let child = if self.use_layer_glue {
                pylon_client_host::layer_glue::hole_element_of_part_with(
                    TileId(1),
                    0,
                    ScaleFit::Contain,
                    Part::WHOLE,
                    Some(self.layer.clone()),
                    Rc::clone(&self.holes.holes),
                )
                .into_any_element()
            } else {
                self.holes
                    .tile_hole(
                        TileId(1),
                        0,
                        ScaleFit::Contain,
                        Some(Rc::new(self.layer.clone()) as Rc<dyn Pictures>),
                    )
                    .into_any_element()
            };
            gpui::div().relative().size_full().child(child)
        }
    }

    #[gpui::test]
    fn tile_hole_schedules_commit_deferred_on_view_local_redraw(cx: &mut gpui::TestAppContext) {
        let layer = RecordingLayer::default();
        let layer_for_view = layer.clone();
        let (_view, cx) = cx.add_window_view(|window, _| {
            window.resize(size(px(800.0), px(600.0)));
            HoleView {
                holes: StageHoles::new(),
                layer: layer_for_view,
                use_layer_glue: false,
            }
        });
        cx.run_until_parked();
        assert!(!layer.placed.borrow().is_empty());
        assert_eq!(layer.commits.get(), 1);
    }

    #[gpui::test]
    fn hole_element_of_part_schedules_commit_deferred_on_view_local_redraw(
        cx: &mut gpui::TestAppContext,
    ) {
        let layer = RecordingLayer::default();
        let layer_for_view = layer.clone();
        let (_view, cx) = cx.add_window_view(|window, _| {
            window.resize(size(px(800.0), px(600.0)));
            HoleView {
                holes: StageHoles::new(),
                layer: layer_for_view,
                use_layer_glue: true,
            }
        });
        cx.run_until_parked();
        assert!(!layer.placed.borrow().is_empty());
        assert_eq!(layer.commits.get(), 1);
    }

    struct ResizeNotifyView {
        holes: StageHoles,
        renders: Rc<Cell<usize>>,
        resize_calls: Rc<Cell<usize>>,
    }

    impl gpui::Render for ResizeNotifyView {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let weak = cx.weak_entity();
            let resize_calls = Rc::clone(&self.resize_calls);
            gpui::div()
                .relative()
                .size_full()
                .child(
                    self.holes
                        .background_canvas_on_resize(rgba(0x111111ff), move |_, cx| {
                            resize_calls.set(resize_calls.get() + 1);
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        }),
                )
        }
    }

    #[gpui::test]
    fn resize_callback_is_deferred_so_view_notify_triggers_redraw(cx: &mut gpui::TestAppContext) {
        let renders = Rc::new(Cell::new(0));
        let resize_calls = Rc::new(Cell::new(0));
        let renders_view = Rc::clone(&renders);
        let resize_calls_view = Rc::clone(&resize_calls);
        let (_view, cx) = cx.add_window_view(|window, _| {
            window.resize(size(px(800.0), px(600.0)));
            ResizeNotifyView {
                holes: StageHoles::new(),
                renders: renders_view,
                resize_calls: resize_calls_view,
            }
        });
        cx.run_until_parked();
        assert_eq!(resize_calls.get(), 1);
        assert!(
            renders.get() >= 2,
            "notify inside on_resize must trigger a follow-up render, got {}",
            renders.get()
        );
    }
}
