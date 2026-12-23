// DirectComposition tile placement and deferred-shrink state transitions.
//
// Because `IDCompositionDevice::Commit()` flushes every pending visual change on the device at
// once, shrinking or hiding a tile cannot mutate its visual until `commit_deferred()` runs after
// GPUI's `window.present()`. Otherwise another tile growing, appearing, or moving in the same
// frame would commit the earlier tile's shrink early, exposing the window background behind the
// still-large UI hole.
//
// Each tile therefore tracks its live visual placement separately from any deferred shrinking or
// hiding placement. Video-thread content/crop updates recompute against the live placement so a
// picture size change never applies a deferred shrink early.

use pylon_video_output::Rect;

use crate::layout::{
    PhysicalRect, SourceCrop, TilePlacement, clamp_source_crop, fit_picture, is_shrink,
    snap_physical,
};

/// 2D affine transform parameters applied to a DirectComposition visual (`Matrix3x2`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisualTransform {
    pub scale_x: f32,
    pub scale_y: f32,
    pub translate_x: f32,
    pub translate_y: f32,
}

/// Visual clip and transform update to apply to a DirectComposition tile visual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum VisualUpdate {
    /// Collapse the visual's clip to an empty rectangle so a hidden tile shows nothing.
    Hide,
    /// Clip to `crop` in source coordinates and map it onto `dst` in physical pixels.
    Show {
        dst: PhysicalRect,
        crop: SourceCrop,
        transform: VisualTransform,
    },
}

/// Outcome of `TileVisualState::place`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PlaceAction {
    /// Placement matched the tile's current desired placement.
    Unchanged,
    /// Placement shrinks or hides a currently visible tile; leave the visual untouched and wait
    /// for `commit_deferred()` after UI `present()`.
    Deferred,
    /// Non-shrinking update: apply `update` (if any) to this tile's visual and commit immediately.
    ApplyAndCommit(Option<VisualUpdate>),
}

/// Action and visibility transition produced by `TileVisualState::place`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlaceResult {
    pub action: PlaceAction,
    pub unhidden: bool,
}

/// Per-tile placement and deferred-shrink state machine shared by the Windows layer and its
/// cross-platform unit tests.
#[derive(Clone, Debug, Default)]
pub(crate) struct TileVisualState {
    /// Placement currently reflected on the DirectComposition visual.
    live_placement: Option<TilePlacement>,
    /// Physical rectangle currently shown on the DirectComposition visual (`None` if hidden/empty).
    live_phys: Option<PhysicalRect>,
    /// Shrinking or hiding placement held back until `commit_deferred()`.
    deferred_placement: Option<TilePlacement>,
    content_size: Option<(u32, u32)>,
    last_visible: Option<Rect>,
    has_content: bool,
}

fn placement_is_seen(p: TilePlacement) -> bool {
    p.visible && p.rect.width > 0.0 && p.rect.height > 0.0
}

fn compute_visual_update(
    p: TilePlacement,
    content_size: Option<(u32, u32)>,
    last_visible: Option<Rect>,
) -> Option<VisualUpdate> {
    if !placement_is_seen(p) {
        return Some(VisualUpdate::Hide);
    }
    let container = snap_physical(p.rect, p.scale);
    let (cw, ch) = content_size?;
    let vis = last_visible.unwrap_or(Rect {
        x: 0,
        y: 0,
        width: cw,
        height: ch,
    });
    let (dst, raw_crop) = fit_picture(container, vis, p.fit);
    if dst.width <= 0 || dst.height <= 0 {
        return None;
    }
    let crop = clamp_source_crop(raw_crop, cw, ch)?;
    let scale_x = dst.width as f32 / crop.width as f32;
    let scale_y = dst.height as f32 / crop.height as f32;
    let translate_x = dst.x as f32 - (crop.x as f32) * scale_x;
    let translate_y = dst.y as f32 - (crop.y as f32) * scale_y;
    Some(VisualUpdate::Show {
        dst,
        crop,
        transform: VisualTransform {
            scale_x,
            scale_y,
            translate_x,
            translate_y,
        },
    })
}

impl TileVisualState {
    fn desired_placement(&self) -> Option<TilePlacement> {
        self.deferred_placement.or(self.live_placement)
    }

    /// Whether the interface currently wants this tile visible.
    pub(crate) fn seen(&self) -> bool {
        self.desired_placement().is_some_and(placement_is_seen)
    }

    /// Active visible picture dimensions `(width, height)`, or `None` before the first frame.
    pub(crate) fn tile_content_size(&self) -> Option<(u32, u32)> {
        if !self.has_content {
            return None;
        }
        let (w, h) = self
            .last_visible
            .map(|v| (v.width, v.height))
            .or(self.content_size)?;
        if w > 0 && h > 0 { Some((w, h)) } else { None }
    }

    /// Processes a new logical placement from the UI thread.
    ///
    /// Computes the target physical geometry before mutating visual state: if it shrinks or hides
    /// a currently visible tile, records the placement as deferred and leaves the live visual
    /// untouched so immediate commits on other tiles cannot flush this shrink early.
    pub(crate) fn place(&mut self, placement: TilePlacement) -> PlaceResult {
        if self.desired_placement() == Some(placement) {
            return PlaceResult {
                action: PlaceAction::Unchanged,
                unhidden: false,
            };
        }
        let was_seen = self.seen();
        let unhidden = placement_is_seen(placement) && !was_seen;

        let update = compute_visual_update(placement, self.content_size, self.last_visible);
        let should_defer = match update {
            Some(VisualUpdate::Hide) => self.live_phys.is_some(),
            Some(VisualUpdate::Show { dst, .. }) => {
                self.has_content && is_shrink(self.live_phys, dst)
            }
            None => false,
        };

        if should_defer {
            self.deferred_placement = Some(placement);
            return PlaceResult {
                action: PlaceAction::Deferred,
                unhidden,
            };
        }

        self.deferred_placement = None;
        self.live_placement = Some(placement);
        match update {
            Some(VisualUpdate::Hide) => self.live_phys = None,
            Some(VisualUpdate::Show { dst, .. }) => self.live_phys = Some(dst),
            None => {}
        }
        PlaceResult {
            action: PlaceAction::ApplyAndCommit(update),
            unhidden,
        }
    }

    /// Promotes any pending deferred placement to live and returns the visual update to apply
    /// before the single deferred `dcomp.Commit()`. Returns `None` if nothing was deferred.
    pub(crate) fn apply_deferred(&mut self) -> Option<VisualUpdate> {
        let placement = self.deferred_placement.take()?;
        self.live_placement = Some(placement);
        let update = compute_visual_update(placement, self.content_size, self.last_visible);
        match update {
            Some(VisualUpdate::Hide) => self.live_phys = None,
            Some(VisualUpdate::Show { dst, .. }) => self.live_phys = Some(dst),
            None => {}
        }
        update
    }

    /// Records newly bound swap-chain content on the video thread and recomputes the visual update
    /// against `live_placement`, leaving any pending `deferred_placement` untouched until
    /// `commit_deferred()`.
    pub(crate) fn on_content_bound(
        &mut self,
        content_size: (u32, u32),
        visible: Rect,
    ) -> Option<VisualUpdate> {
        self.content_size = Some(content_size);
        self.last_visible = Some(visible);
        self.has_content = true;
        self.recompute_live_visual()
    }

    /// Updates the visible source rect on an existing swap chain if it changed, returning
    /// `Some(update)` computed against `live_placement` (preserving any pending
    /// `deferred_placement`). Returns `None` if `visible` was unchanged.
    pub(crate) fn on_visible_rect_changed(
        &mut self,
        visible: Rect,
    ) -> Option<Option<VisualUpdate>> {
        if self.last_visible == Some(visible) {
            return None;
        }
        self.last_visible = Some(visible);
        Some(self.recompute_live_visual())
    }

    /// Clears bound content when the tile's sink is removed or the layer tears down.
    pub(crate) fn on_content_detached(&mut self) {
        self.has_content = false;
        self.content_size = None;
        self.last_visible = None;
        self.live_phys = None;
        if let Some(p) = self.deferred_placement.take() {
            self.live_placement = Some(p);
        }
    }

    fn recompute_live_visual(&mut self) -> Option<VisualUpdate> {
        let placement = self.live_placement?;
        let update = compute_visual_update(placement, self.content_size, self.last_visible);
        match update {
            Some(VisualUpdate::Hide) => self.live_phys = None,
            Some(VisualUpdate::Show { dst, .. }) => self.live_phys = Some(dst),
            None => {}
        }
        update
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::layout::{LogicalRect, ScaleFit, TileId};

    fn whole(width: u32, height: u32) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    fn visible_placement(rect: LogicalRect) -> TilePlacement {
        TilePlacement {
            rect,
            scale: 1.0,
            visible: true,
            z_order: 0,
            fit: ScaleFit::Contain,
        }
    }

    fn hidden_placement() -> TilePlacement {
        TilePlacement {
            rect: LogicalRect::default(),
            scale: 1.0,
            visible: false,
            z_order: 0,
            fit: ScaleFit::Contain,
        }
    }

    #[derive(Default)]
    struct SimTile {
        state: TileVisualState,
        /// Geometry written to this tile's COM visual since the last device commit.
        staged: Option<PhysicalRect>,
        /// Source crop written to this tile's COM visual.
        staged_crop: Option<SourceCrop>,
        /// Geometry currently presented on screen (updated by every device commit).
        on_screen: Option<PhysicalRect>,
        /// Source crop currently presented on screen.
        on_screen_crop: Option<SourceCrop>,
    }

    impl SimTile {
        fn apply(&mut self, update: VisualUpdate) {
            match update {
                VisualUpdate::Hide => {
                    self.staged = None;
                    self.staged_crop = None;
                }
                VisualUpdate::Show { dst, crop, .. } => {
                    self.staged = Some(dst);
                    self.staged_crop = Some(crop);
                }
            }
        }
    }

    /// Simulates DirectComposition's device-wide commit semantics over the real `TileVisualState`.
    #[derive(Default)]
    struct SimDCompLayer {
        tiles: BTreeMap<TileId, SimTile>,
        deferred_shrink_commits: u64,
        immediate_commits: u64,
        /// Shrinks or hides that reached the screen before `commit_deferred()`.
        early_shrinks: Vec<TileId>,
    }

    impl SimDCompLayer {
        fn bind_picture(&mut self, tile: TileId, size: (u32, u32)) {
            let entry = self.tiles.entry(tile).or_default();
            if let Some(update) = entry.state.on_content_bound(size, whole(size.0, size.1)) {
                entry.apply(update);
            }
            self.commit_device(false);
        }

        fn update_visible_rect(&mut self, tile: TileId, visible: Rect) {
            let entry = self.tiles.entry(tile).or_default();
            if let Some(maybe_update) = entry.state.on_visible_rect_changed(visible) {
                if let Some(update) = maybe_update {
                    entry.apply(update);
                }
                self.commit_device(false);
            }
        }

        fn detach_content(&mut self, tile: TileId) {
            if let Some(entry) = self.tiles.get_mut(&tile) {
                entry.state.on_content_detached();
                entry.staged = None;
                entry.staged_crop = None;
            }
            self.commit_device(false);
        }

        fn remove_tile(&mut self, tile: TileId) {
            if self.tiles.remove(&tile).is_some() {
                self.commit_device(false);
            }
        }

        fn place(&mut self, tile: TileId, placement: TilePlacement) -> PlaceResult {
            let entry = self.tiles.entry(tile).or_default();
            let result = entry.state.place(placement);
            match result.action {
                PlaceAction::Unchanged | PlaceAction::Deferred => {}
                PlaceAction::ApplyAndCommit(update) => {
                    if let Some(update) = update {
                        entry.apply(update);
                    }
                    self.commit_device(false);
                }
            }
            result
        }

        fn commit_deferred(&mut self) -> Vec<TileId> {
            let mut any = false;
            for tile in self.tiles.values_mut() {
                if let Some(update) = tile.state.apply_deferred() {
                    tile.apply(update);
                    any = true;
                }
            }
            if any {
                self.commit_device(true);
                self.deferred_shrink_commits += 1;
            }
            std::mem::take(&mut self.early_shrinks)
        }

        fn commit_device(&mut self, is_deferred: bool) {
            if !is_deferred {
                self.immediate_commits += 1;
            }
            for (&id, tile) in &mut self.tiles {
                let prev = tile.on_screen;
                let next = tile.staged;
                let shrunk_or_hidden = match (prev, next) {
                    (Some(_), None) => true,
                    (Some(p), Some(n)) => is_shrink(Some(p), n),
                    _ => false,
                };
                if !is_deferred && shrunk_or_hidden {
                    self.early_shrinks.push(id);
                }
                tile.on_screen = next;
                tile.on_screen_crop = tile.staged_crop;
            }
        }
    }

    fn viewer_layout(mode: &str, n: usize, aw: f32, ah: f32) -> Vec<(TileId, LogicalRect)> {
        const GAP: f32 = 10.0;
        let rect = |x, y, width, height| LogicalRect {
            x,
            y,
            width,
            height,
        };
        let main = |h: f32| (TileId(1), rect(GAP, GAP, aw - 2.0 * GAP, h));
        match mode {
            "single" => vec![main(ah - 2.0 * GAP)],
            "grid" => {
                let cw = ((aw - GAP * 3.0) / 2.0).floor();
                let ch = ((ah - GAP * 3.0) / 2.0).floor();
                (0..n)
                    .map(|i| {
                        let (c, r) = ((i % 2) as f32, (i / 2) as f32);
                        let (x, y) = (GAP + c * (cw + GAP), GAP + r * (ch + GAP));
                        (TileId(i as u64 + 1), rect(x, y, cw, ch))
                    })
                    .collect()
            }
            _ => {
                let strip = (ah * 0.24).clamp(110.0, 200.0).floor();
                let main_h = (ah - strip - 3.0 * GAP).max(64.0);
                let sw = ((aw - GAP * n as f32) / (n - 1) as f32).floor();
                let mut out = vec![main(main_h)];
                for i in 0..n - 1 {
                    let x = GAP + i as f32 * (sw + GAP);
                    out.push((TileId(i as u64 + 2), rect(x, GAP * 2.0 + main_h, sw, strip)));
                }
                out
            }
        }
    }

    fn draw_frame(
        layer: &mut SimDCompLayer,
        tile_count: u64,
        laid_out: &[(TileId, LogicalRect)],
    ) -> Vec<TileId> {
        for raw in 1..=tile_count {
            let id = TileId(raw);
            if !laid_out.iter().any(|(tid, _)| *tid == id) {
                layer.place(id, hidden_placement());
            }
        }
        for &(id, rect) in laid_out {
            layer.place(id, visible_placement(rect));
        }
        layer.commit_deferred()
    }

    fn seeded_layer(tile_count: u64) -> SimDCompLayer {
        let mut layer = SimDCompLayer::default();
        for raw in 1..=tile_count {
            layer.bind_picture(TileId(raw), (1920, 1080));
        }
        layer
    }

    #[test]
    fn layout_switches_and_spotlight_resize_never_commit_a_shrink_before_present() {
        // Single -> Grid: tile 1 shrinks while tiles 2..=4 appear immediately.
        let mut layer = seeded_layer(4);
        draw_frame(&mut layer, 4, &viewer_layout("single", 4, 1280.0, 856.0));
        let single_tile1 = layer.tiles[&TileId(1)].on_screen.unwrap();
        let grid = viewer_layout("grid", 4, 1280.0, 856.0);
        for &(id, rect) in &grid {
            layer.place(id, visible_placement(rect));
        }
        // Before commit_deferred: tiles 2..=4 are already on screen, tile 1 is still at its single size.
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(single_tile1));
        for raw in 2..=4 {
            assert!(layer.tiles[&TileId(raw)].on_screen.is_some());
        }
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert!(layer.tiles[&TileId(1)].on_screen.unwrap().width < single_tile1.width);

        // Grid -> Single: tiles 2..=4 hide while tile 1 grows immediately.
        let grid_tile2 = layer.tiles[&TileId(2)].on_screen.unwrap();
        for raw in 2..=4 {
            layer.place(TileId(raw), hidden_placement());
        }
        let single = viewer_layout("single", 4, 1280.0, 856.0);
        layer.place(single[0].0, visible_placement(single[0].1));
        // Before commit_deferred: tile 1 already grew, tiles 2..=4 are still visible until present.
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(single_tile1));
        for raw in 2..=4 {
            assert_eq!(
                layer.tiles[&TileId(raw)].on_screen.unwrap().width,
                grid_tile2.width
            );
        }
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        for raw in 2..=4 {
            assert_eq!(layer.tiles[&TileId(raw)].on_screen, None);
        }

        // Grid -> Spotlight: no early shrink commits.
        let mut layer = seeded_layer(4);
        draw_frame(&mut layer, 4, &viewer_layout("grid", 4, 1280.0, 856.0));
        assert!(
            draw_frame(&mut layer, 4, &viewer_layout("spotlight", 4, 1280.0, 856.0)).is_empty()
        );

        // Single, Grid, and Spotlight resized 160 px lower in 40 steps: zero early shrinks.
        for mode in ["single", "grid", "spotlight"] {
            let mut layer = seeded_layer(3);
            draw_frame(&mut layer, 3, &viewer_layout(mode, 3, 1280.0, 1000.0));
            let before_deferred = layer.deferred_shrink_commits;
            for step in 1..=40 {
                let height = 1000.0 - 4.0 * step as f32;
                let early = draw_frame(&mut layer, 3, &viewer_layout(mode, 3, 1280.0, height));
                assert!(
                    early.is_empty(),
                    "{mode} step {step} committed early: {early:?}"
                );
            }
            if mode == "spotlight" {
                assert_eq!(
                    layer.deferred_shrink_commits - before_deferred,
                    25,
                    "spotlight main tile shrinks on 25 steps while strip moves only"
                );
            }
        }

        // Height-constrained Single resize: every step shrinks and defers cleanly.
        let mut layer = seeded_layer(1);
        draw_frame(&mut layer, 1, &viewer_layout("single", 1, 1280.0, 700.0));
        let before_deferred = layer.deferred_shrink_commits;
        for step in 1..=10 {
            let height = 700.0 - 10.0 * step as f32;
            let early = draw_frame(&mut layer, 1, &viewer_layout("single", 1, 1280.0, height));
            assert!(
                early.is_empty(),
                "single step {step} committed early: {early:?}"
            );
        }
        assert_eq!(layer.deferred_shrink_commits - before_deferred, 10);
    }

    #[test]
    fn shrink_then_grow_on_same_tile_cancels_deferral_and_commits_immediately() {
        let mut layer = seeded_layer(1);
        let base = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 800.0,
            height: 600.0,
        };
        let smaller = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 400.0,
            height: 300.0,
        };
        let medium = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 600.0,
            height: 450.0,
        };
        let larger = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 1000.0,
            height: 750.0,
        };

        layer.place(TileId(1), visible_placement(base));
        assert!(layer.commit_deferred().is_empty());
        let base_phys = layer.tiles[&TileId(1)].on_screen.unwrap();

        // Shrink then partial regrow (still smaller than live visual): stays deferred.
        assert_eq!(
            layer.place(TileId(1), visible_placement(smaller)).action,
            PlaceAction::Deferred
        );
        assert_eq!(
            layer.place(TileId(1), visible_placement(medium)).action,
            PlaceAction::Deferred
        );
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(base_phys));

        // Grow past the live visual before commit_deferred: cancels deferral and commits now.
        assert!(matches!(
            layer.place(TileId(1), visible_placement(larger)).action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        let larger_phys = layer.tiles[&TileId(1)].on_screen.unwrap();
        assert!(larger_phys.width > base_phys.width);

        // commit_deferred has nothing left to commit.
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred);

        // Shrink then restore to exact live size before commit_deferred: also cancels deferral.
        assert_eq!(
            layer.place(TileId(1), visible_placement(smaller)).action,
            PlaceAction::Deferred
        );
        assert!(matches!(
            layer.place(TileId(1), visible_placement(larger)).action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(larger_phys));
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred);
    }

    #[test]
    fn hide_then_show_handles_cancelled_and_committed_hides() {
        let mut layer = seeded_layer(1);
        let base = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 800.0,
            height: 600.0,
        };
        let smaller = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 400.0,
            height: 300.0,
        };
        let larger = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 960.0,
            height: 720.0,
        };

        layer.place(TileId(1), visible_placement(base));
        let base_phys = layer.tiles[&TileId(1)].on_screen.unwrap();

        // Hide is deferred; live visual stays up until present, while seen() becomes false.
        let hide_res = layer.place(TileId(1), hidden_placement());
        assert_eq!(hide_res.action, PlaceAction::Deferred);
        assert!(!hide_res.unhidden);
        assert!(!layer.tiles[&TileId(1)].state.seen());
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(base_phys));

        // Showing smaller before commit_deferred: still shrinks relative to live visual, so
        // stays deferred, while reporting unhidden so the video thread resumes.
        let show_small = layer.place(TileId(1), visible_placement(smaller));
        assert_eq!(show_small.action, PlaceAction::Deferred);
        assert!(show_small.unhidden);
        assert!(layer.tiles[&TileId(1)].state.seen());
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(base_phys));

        // Hide again, then show larger before commit_deferred: cancels deferral and commits now.
        layer.place(TileId(1), hidden_placement());
        let show_large = layer.place(TileId(1), visible_placement(larger));
        assert!(matches!(
            show_large.action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        assert!(show_large.unhidden);
        assert!(layer.tiles[&TileId(1)].on_screen.unwrap().width > base_phys.width);
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred);

        // Hide and commit_deferred, then show smaller in a later frame: appears immediately.
        layer.place(TileId(1), hidden_placement());
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert_eq!(layer.tiles[&TileId(1)].on_screen, None);

        let reappear = layer.place(TileId(1), visible_placement(smaller));
        assert!(matches!(
            reappear.action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        assert!(reappear.unhidden);
        assert!(layer.tiles[&TileId(1)].on_screen.is_some());
    }

    #[test]
    fn video_thread_size_change_while_shrink_is_deferred_keeps_live_size_until_present() {
        let mut layer = seeded_layer(1);
        let large = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 1260.0,
            height: 836.0,
        };
        let small = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 625.0,
            height: 413.0,
        };
        layer.place(TileId(1), visible_placement(large));
        assert!(layer.commit_deferred().is_empty());
        let before = layer.tiles[&TileId(1)].on_screen.unwrap();
        assert_eq!(
            layer.tiles[&TileId(1)].state.tile_content_size(),
            Some((1920, 1080))
        );

        // UI shrinks the tile; shrink stays deferred until commit_deferred().
        layer.place(TileId(1), visible_placement(small));
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(before));

        // Before GPUI presents, the video thread binds a new resolution swap chain.
        layer.bind_picture(TileId(1), (1280, 720));
        // Screen keeps the large live rect while updating crop to the new 1280x720 source.
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(before));
        assert_eq!(
            layer.tiles[&TileId(1)].on_screen_crop.unwrap().width,
            1280.0
        );
        assert_eq!(
            layer.tiles[&TileId(1)].state.tile_content_size(),
            Some((1280, 720))
        );

        // Visible rect update on the video thread also recomputes against the live placement.
        let cropped = Rect {
            x: 0,
            y: 0,
            width: 1200,
            height: 675,
        };
        layer.update_visible_rect(TileId(1), cropped);
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(before));
        assert_eq!(
            layer.tiles[&TileId(1)].on_screen_crop.unwrap().width,
            1200.0
        );

        // After GPUI presents, commit_deferred() applies the deferred shrink using the new source.
        let before_deferred = layer.deferred_shrink_commits;
        let early = layer.commit_deferred();
        assert!(
            early.is_empty(),
            "video thread committed shrink early: {early:?}"
        );
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert!(layer.tiles[&TileId(1)].on_screen.unwrap().width < before.width);
        assert_eq!(
            layer.tiles[&TileId(1)].on_screen_crop.unwrap().width,
            1200.0
        );

        // A video-thread update racing with a deferred hide also keeps the live visual up until
        // commit_deferred() runs.
        let live_now = layer.tiles[&TileId(1)].on_screen.unwrap();
        layer.place(TileId(1), hidden_placement());
        layer.bind_picture(TileId(1), (1920, 1080));
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(live_now));
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.tiles[&TileId(1)].on_screen, None);
    }

    #[test]
    fn removing_or_detaching_another_tile_does_not_flush_a_deferred_shrink() {
        let mut layer = seeded_layer(2);
        let large = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 800.0,
            height: 600.0,
        };
        let small = LogicalRect {
            x: 10.0,
            y: 10.0,
            width: 400.0,
            height: 300.0,
        };
        layer.place(TileId(1), visible_placement(large));
        layer.place(TileId(2), visible_placement(large));
        let tile1_large = layer.tiles[&TileId(1)].on_screen.unwrap();

        // Defer shrink on tile 1, then remove tile 2 (which issues an immediate device commit).
        layer.place(TileId(1), visible_placement(small));
        layer.remove_tile(TileId(2));
        assert_eq!(layer.tiles[&TileId(1)].on_screen, Some(tile1_large));
        assert!(layer.early_shrinks.is_empty());

        // Detaching content on tile 1 itself clears its content and pending deferral cleanly.
        layer.detach_content(TileId(1));
        assert_eq!(layer.tiles[&TileId(1)].state.tile_content_size(), None);
        let before_deferred = layer.deferred_shrink_commits;
        let _ = layer.commit_deferred();
        assert_eq!(layer.deferred_shrink_commits, before_deferred);
    }
}
