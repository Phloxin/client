// DirectComposition tile placement, and what waits for the window's frame.
//
// Because `IDCompositionDevice::Commit()` flushes every pending visual change on the device at
// once, a change that uncovers a part of a tile's place cannot mutate its visual until
// `commit_deferred()` runs after GPUI's `window.present()`. Otherwise another tile growing or
// appearing in the same frame would commit it early, and the window, whose hole is still where it
// was, would be seen through there.
//
// Each tile therefore tracks its live visual placement separately from any deferred placement.
// Video-thread content/crop updates recompute against the live placement so a picture size change
// never applies a deferred placement early.
//
// That the window has presented its frame does not say that it is on the screen: that takes until the
// GPU is done with it, several refreshes for a large window. So what a tile leaves with that frame
// stays covered for a while longer, by a copy of its picture in the old place, below every tile:
// where the window has drawn over it nothing of it is seen. The same goes for a tile's content when
// pictures of another size need another swap chain: that one is empty until the GPU is done with
// its first picture, and the copy shows the last one through it.
//
// A sink goes before the window has heard of it, and until it has, it leaves the hole open: so the
// sink's last picture stays on its tile until the window hides the tile or takes it away, or the
// tile's next sink has a picture, but only for a short time.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use pylon_media::SinkId;
use pylon_video_output::Rect;

use crate::layout::{
    PhysicalRect, SourceCrop, TileId, TilePlacement, clamp_source_crop, fit_part, snap_physical,
    uncovers,
};

/// How long a tile's change waits for the window's frame, and how long the last picture of a sink
/// that is gone stays, both together when the one follows the other. A window that is not seen, or
/// whose thread is held up, draws none.
pub(crate) const WINDOW_FRAME_LIMIT: Duration = Duration::from_millis(250);

/// How long a place a tile has left stays covered after the window has drawn its frame without it,
/// and a tile whose content was replaced.
pub(crate) const FRAME_SHOWN_LIMIT: Duration = Duration::from_millis(100);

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
    /// Placement hides a currently visible tile or uncovers a part of its place; leave the visual
    /// untouched and wait for `commit_deferred()` after UI `present()`.
    Deferred,
    /// Nothing is uncovered: apply `update` (if any) to this tile's visual and commit immediately.
    ApplyAndCommit(Option<VisualUpdate>),
}

/// Action and visibility transition produced by `TileVisualState::place`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlaceResult {
    pub action: PlaceAction,
    pub unhidden: bool,
    pub z_changed: bool,
}

/// Per-tile placement state machine shared by the Windows layer and its cross-platform unit tests.
#[derive(Clone, Debug, Default)]
pub(crate) struct TileVisualState {
    /// Placement currently reflected on the DirectComposition visual.
    live_placement: Option<TilePlacement>,
    /// Physical rectangle currently shown on the DirectComposition visual (`None` if hidden/empty).
    live_phys: Option<PhysicalRect>,
    /// Hiding or uncovering placement held back until `commit_deferred()`.
    deferred_placement: Option<TilePlacement>,
    /// Since when it is.
    deferred_since: Option<Instant>,
    content_size: Option<(u32, u32)>,
    last_visible: Option<Rect>,
    /// The sink whose picture the visual's content is.
    showing: Option<SinkId>,
    /// Since when that picture waits for the window to do without it.
    ended: Option<Instant>,
}

/// Whether the window has had its time since `since`.
fn overdue(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= WINDOW_FRAME_LIMIT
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
    let (dst, raw_crop) = fit_part(container, vis, p.fit, p.part);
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

    /// Whether the visual has content, seen or not.
    pub(crate) fn has_content(&self) -> bool {
        self.showing.is_some()
    }

    /// Active visible picture dimensions `(width, height)`, or `None` before the first frame.
    /// `bound` is the sink the tile is of now.
    pub(crate) fn tile_content_size(&self, bound: Option<SinkId>) -> Option<(u32, u32)> {
        // What is left of a sink that is gone may be taken off any time once the tile has another:
        // the window is not to leave a hole for it.
        if self.showing.is_none() || self.ended.is_some() && self.showing != bound {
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
    /// Computes the target physical geometry before mutating visual state: if it hides a currently
    /// visible tile or uncovers a part of its place, records the placement as deferred and leaves
    /// the live visual untouched so immediate commits on other tiles cannot flush it early.
    pub(crate) fn place(&mut self, placement: TilePlacement, now: Instant) -> PlaceResult {
        let prev_desired = self.desired_placement();
        if prev_desired == Some(placement) {
            return PlaceResult {
                action: PlaceAction::Unchanged,
                unhidden: false,
                z_changed: false,
            };
        }
        let z_changed = prev_desired.is_none_or(|p| p.z_order != placement.z_order);
        let was_seen = self.seen();
        let unhidden = placement_is_seen(placement) && !was_seen;

        let update = compute_visual_update(placement, self.content_size, self.last_visible);
        let prev_live_update = self
            .live_placement
            .and_then(|p| compute_visual_update(p, self.content_size, self.last_visible));
        let visual_same = self.deferred_placement.is_none()
            && self.live_placement.is_some()
            && update == prev_live_update;
        // Skip COM calls and commits when sub-pixel float jitter snaps to the identical update
        // and z-order is unchanged.
        if visual_same && !z_changed {
            self.live_placement = Some(placement);
            return PlaceResult {
                action: PlaceAction::Unchanged,
                unhidden,
                z_changed: false,
            };
        }
        let should_defer = match update {
            Some(VisualUpdate::Hide) => self.live_phys.is_some(),
            Some(VisualUpdate::Show { dst, .. }) => {
                self.has_content() && uncovers(self.live_phys, dst)
            }
            None => false,
        };

        if should_defer {
            self.deferred_placement = Some(placement);
            self.deferred_since = Some(now);
            return PlaceResult {
                action: PlaceAction::Deferred,
                unhidden,
                z_changed,
            };
        }

        self.deferred_placement = None;
        self.deferred_since = None;
        self.live_placement = Some(placement);
        match update {
            Some(VisualUpdate::Hide) => self.live_phys = None,
            Some(VisualUpdate::Show { dst, .. }) => self.live_phys = Some(dst),
            None => {}
        }
        PlaceResult {
            action: PlaceAction::ApplyAndCommit(if visual_same { None } else { update }),
            unhidden,
            z_changed,
        }
    }

    /// Promotes any pending deferred placement to live and returns `(update, z_changed)` to apply
    /// before the single deferred `dcomp.Commit()`. Returns `None` if nothing was deferred.
    pub(crate) fn apply_deferred(&mut self) -> Option<(Option<VisualUpdate>, bool)> {
        self.deferred_since = None;
        let placement = self.deferred_placement.take()?;
        let z_changed = self
            .live_placement
            .is_none_or(|p| p.z_order != placement.z_order);
        self.live_placement = Some(placement);
        let update = compute_visual_update(placement, self.content_size, self.last_visible);
        match update {
            Some(VisualUpdate::Hide) => self.live_phys = None,
            Some(VisualUpdate::Show { dst, .. }) => self.live_phys = Some(dst),
            None => {}
        }
        Some((update, z_changed))
    }

    /// Records newly bound swap-chain content with a picture of `sink` on the video thread and
    /// recomputes the visual update against `live_placement`, leaving any pending
    /// `deferred_placement` untouched until `commit_deferred()`.
    pub(crate) fn on_content_bound(
        &mut self,
        sink: SinkId,
        content_size: (u32, u32),
        visible: Rect,
    ) -> Option<VisualUpdate> {
        self.showing = Some(sink);
        self.ended = None;
        self.content_size = Some(content_size);
        self.last_visible = Some(visible);
        self.recompute_live_visual()
    }

    /// Records a picture of `sink` presented to the content the visual has already. Returns
    /// `Some(update)`, computed against `live_placement` (preserving any pending
    /// `deferred_placement`), when its visible source rect is another, and `None` otherwise.
    pub(crate) fn on_picture(
        &mut self,
        sink: SinkId,
        visible: Rect,
    ) -> Option<Option<VisualUpdate>> {
        self.showing = Some(sink);
        self.ended = None;
        if self.last_visible == Some(visible) {
            return None;
        }
        self.last_visible = Some(visible);
        Some(self.recompute_live_visual())
    }

    /// The picture shown is no more than what is left of its sink or its tile: the window has its
    /// time from `now` on, or from when that was so already.
    fn end(&mut self, now: Instant) {
        self.ended.get_or_insert(now);
    }

    /// Whether what is left of a sink or a tile is to be taken off: it is not on the screen, or the
    /// window has had its time.
    fn to_be_taken_off(&self, now: Instant) -> bool {
        self.ended
            .is_some_and(|since| self.live_phys.is_none() || overdue(since, now))
    }

    /// Whether a change of the tile's place waits for the window.
    fn waits(&self) -> bool {
        self.deferred_placement.is_some()
    }

    /// Since when the tile waits for the window, if it does.
    fn waiting_since(&self) -> Option<Instant> {
        [self.ended, self.deferred_since]
            .into_iter()
            .flatten()
            .min()
    }

    /// Clears live content association when `sink` is rebound to another tile.
    /// Leaves dead-sink placeholders untouched so placeholder handover still completes.
    pub(crate) fn on_sink_moved_away(&mut self, sink: SinkId) {
        if self.showing == Some(sink) && self.ended.is_none() {
            self.showing = None;
            self.last_visible = None;
        }
    }

    /// Whether binding `content_size`/`visible` against the live placement would uncover part of
    /// the currently shown rectangle (for example, after a mid-stream aspect-ratio shrink).
    pub(crate) fn will_uncover_with(&self, content_size: (u32, u32), visible: Rect) -> bool {
        let Some(placement) = self.live_placement else {
            return false;
        };
        matches!(
            compute_visual_update(placement, Some(content_size), Some(visible)),
            Some(VisualUpdate::Show { dst, .. }) if uncovers(self.live_phys, dst)
        )
    }

    /// Whether updating the current content's visible rect would uncover part of the live region.
    pub(crate) fn will_uncover_visible(&self, visible: Rect) -> bool {
        let Some(content_size) = self.content_size else {
            return false;
        };
        self.will_uncover_with(content_size, visible)
    }

    /// Clears bound content when it was taken off the visual or the layer tears down.
    pub(crate) fn on_content_detached(&mut self) {
        self.showing = None;
        self.ended = None;
        self.content_size = None;
        self.last_visible = None;
        self.live_phys = None;
        self.deferred_since = None;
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

/// A tile's visual in the composition. What is asked of it shows at the device's next commit.
pub(crate) trait Visual {
    fn apply(&mut self, update: VisualUpdate) -> Result<(), String>;
    /// Takes its content off.
    fn clear(&mut self);
    /// Takes it, and its content, out of the composition.
    fn remove(&mut self);
    /// Another visual that shows what this one does, below those of all tiles and above the copies
    /// there are. None when it cannot be made.
    fn copy_below(&self) -> Option<Self>
    where
        Self: Sized;
}

/// The copy of a tile's picture that covers the place it has left.
struct Left<V> {
    content: u64,
    visual: V,
    until: Instant,
    /// True when the cover protects an uncovered band from a video-thread aspect-ratio shrink
    /// until the window draws its next frame (or `WINDOW_FRAME_LIMIT` elapses).
    awaiting_window: bool,
}

pub(crate) struct Tile<V> {
    /// Never the same for two tiles of the layer, those of one id included.
    pub instance: u64,
    /// The number of the content its visual has, of `Tiles::new_content`.
    pub content: Option<u64>,
    pub visual: V,
    pub state: TileVisualState,
}

impl<V: Visual> Tile<V> {
    fn clear(&mut self) {
        self.visual.clear();
        self.content = None;
        self.state.on_content_detached();
    }
}

fn cover_for<V: Visual>(
    t: &Tile<V>,
    now: Instant,
    limit: Duration,
    awaiting_window: bool,
) -> Option<Left<V>> {
    let content = t.content.filter(|_| t.state.live_phys.is_some())?;
    let mut until = now + limit;
    if let Some(ended) = t.state.ended {
        until = until.min(ended + WINDOW_FRAME_LIMIT);
    }
    Some(Left {
        content,
        visual: t.visual.copy_below()?,
        until,
        awaiting_window,
    })
}

/// What `Tiles::commit_deferred` changed; it is to be committed when anything was.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct DeferredChanges {
    pub any: bool,
    pub z_changed: bool,
    pub error: Option<String>,
}

/// Orders tile IDs from lowest to highest `z_order`, breaking ties by `TileId`.
pub(crate) fn sorted_z_order(entries: impl IntoIterator<Item = (TileId, i32)>) -> Vec<TileId> {
    let mut ordered: Vec<(i32, TileId)> = entries.into_iter().map(|(id, z)| (z, id)).collect();
    ordered.sort();
    ordered.into_iter().map(|(_, id)| id).collect()
}

/// The tiles of a layer, and those that are gone but whose picture the window still has a hole for.
pub(crate) struct Tiles<V> {
    tiles: BTreeMap<TileId, Tile<V>>,
    /// Tiles that are gone and were on the screen: each stays until the window has drawn its frame
    /// without it.
    leaving: Vec<Tile<V>>,
    left: Vec<Left<V>>,
    /// Tiles made so far.
    instances: u64,
    /// Contents made so far.
    contents: u64,
}

impl<V: Visual> Tiles<V> {
    pub(crate) fn new() -> Self {
        Self {
            tiles: BTreeMap::new(),
            leaving: Vec::new(),
            left: Vec::new(),
            instances: 0,
            contents: 0,
        }
    }

    pub(crate) fn get(&self, tile: TileId) -> Option<&Tile<V>> {
        self.tiles.get(&tile)
    }

    pub(crate) fn get_mut(&mut self, tile: TileId) -> Option<&mut Tile<V>> {
        self.tiles.get_mut(&tile)
    }

    /// Live tiles ordered from lowest to highest `z_order` (bottom to top among video tiles).
    pub(crate) fn z_order_list(&self) -> Vec<TileId> {
        sorted_z_order(
            self.tiles
                .iter()
                .map(|(&id, t)| (id, t.state.live_placement.map_or(0, |p| p.z_order))),
        )
    }

    pub(crate) fn insert(&mut self, tile: TileId, visual: V) {
        let made = Tile {
            instance: self.instances,
            content: None,
            visual,
            state: TileVisualState::default(),
        };
        self.instances += 1;
        self.tiles.insert(tile, made);
    }

    /// A number for a content made for a tile.
    pub(crate) fn new_content(&mut self) -> u64 {
        self.contents += 1;
        self.contents
    }

    /// Whether a visual has the content of this number.
    pub(crate) fn uses(&self, content: u64) -> bool {
        let mut all = self.tiles.values().chain(&self.leaving);
        all.any(|t| t.content == Some(content)) || self.left.iter().any(|l| l.content == content)
    }

    /// The visual of `tile` is about to be given another content of `(content_size, visible)`.
    /// Keeps the cover for `WINDOW_FRAME_LIMIT` (shortened on the next `commit_deferred()`) when
    /// the new destination uncovers part of the previous live rectangle.
    pub(crate) fn content_changes_with_size(
        &mut self,
        tile: TileId,
        content_size: (u32, u32),
        visible: Rect,
        now: Instant,
    ) {
        if let Some(t) = self.tiles.get(&tile) {
            let shrinks = t.state.will_uncover_with(content_size, visible);
            let limit = if shrinks {
                WINDOW_FRAME_LIMIT
            } else {
                FRAME_SHOWN_LIMIT
            };
            self.left.extend(cover_for(t, now, limit, shrinks));
        }
    }

    /// Leaves a cover below `tile` when updating its visible rect on the same swap chain would
    /// uncover part of its previous live rectangle.
    pub(crate) fn cover_if_picture_shrinks(&mut self, tile: TileId, visible: Rect, now: Instant) {
        if let Some(t) = self.tiles.get(&tile)
            && t.state.will_uncover_visible(visible)
        {
            self.left
                .extend(cover_for(t, now, WINDOW_FRAME_LIMIT, true));
        }
    }

    /// Takes `tile` away, at the window's next frame if it is on the screen. True when there is
    /// something to commit now.
    pub(crate) fn remove(&mut self, tile: TileId, now: Instant) -> bool {
        let Some(mut t) = self.tiles.remove(&tile) else {
            return false;
        };
        if t.state.has_content() && t.state.live_phys.is_some() {
            t.state.end(now);
            self.leaving.push(t);
            return false;
        }
        t.visual.remove();
        true
    }

    /// `sink` is gone. The picture of it on the screen stays until the window has the tile without
    /// it; one that is not on the screen is taken off. True when there is something to commit now.
    pub(crate) fn sink_gone(&mut self, sink: SinkId, now: Instant) -> bool {
        let mut cleared = false;
        for t in self.tiles.values_mut() {
            if t.state.showing == Some(sink) {
                t.state.end(now);
                if t.state.to_be_taken_off(now) {
                    t.clear();
                    cleared = true;
                }
            }
        }
        cleared
    }

    /// The window has drawn a frame: applies what waited for it, and covers what is left by it.
    pub(crate) fn commit_deferred(&mut self, now: Instant) -> DeferredChanges {
        let mut changes = DeferredChanges::default();
        for l in &mut self.left {
            if l.awaiting_window {
                l.awaiting_window = false;
                l.until = l.until.min(now + FRAME_SHOWN_LIMIT);
            }
        }
        for t in self.tiles.values_mut() {
            if !t.state.waits() {
                continue;
            }
            self.left
                .extend(cover_for(t, now, FRAME_SHOWN_LIMIT, false));
            if let Some((maybe_update, z_changed)) = t.state.apply_deferred() {
                if z_changed {
                    changes.z_changed = true;
                    changes.any = true;
                }
                if let Some(update) = maybe_update {
                    changes.any = true;
                    if let Err(err) = t.visual.apply(update) {
                        changes.error.get_or_insert(err);
                    }
                }
                if t.state.to_be_taken_off(now) {
                    t.clear();
                    changes.any = true;
                }
            }
        }
        for mut t in self.leaving.drain(..) {
            self.left
                .extend(cover_for(&t, now, FRAME_SHOWN_LIMIT, false));
            t.visual.remove();
            changes.any = true;
        }
        changes
    }

    /// Does without the window what has waited too long for it; how many tiles that were. They are
    /// to be committed when there were any.
    pub(crate) fn apply_overdue(&mut self, now: Instant) -> u64 {
        let mut tiles = 0;
        for t in self.tiles.values_mut() {
            if !t
                .state
                .waiting_since()
                .is_some_and(|since| overdue(since, now))
            {
                continue;
            }
            if t.state.to_be_taken_off(now) {
                t.clear();
            } else if let Some((Some(update), _)) = t.state.apply_deferred()
                && let Err(err) = t.visual.apply(update)
            {
                tracing::warn!(%err, "a tile's change could not be shown");
            }
            tiles += 1;
        }
        for mut t in self
            .leaving
            .extract_if(.., |t| t.state.to_be_taken_off(now))
        {
            t.visual.remove();
            tiles += 1;
        }
        tiles
    }

    /// Takes off the copies whose time is over. True when there were any, to be committed.
    pub(crate) fn uncover_left(&mut self, now: Instant) -> bool {
        let before = self.left.len();
        for mut l in self.left.extract_if(.., |l| l.until <= now) {
            l.visual.remove();
        }
        self.left.len() < before
    }

    /// When the first of what waits for the window has waited too long.
    pub(crate) fn next_overdue(&self) -> Option<Instant> {
        let all = self.tiles.values().chain(&self.leaving);
        let since = all.filter_map(|t| t.state.waiting_since()).min()?;
        Some(since + WINDOW_FRAME_LIMIT)
    }

    /// When there is something to do again for `apply_overdue` or `uncover_left`.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        let left = self.left.iter().map(|l| l.until);
        left.chain(self.next_overdue()).min()
    }

    /// Takes the content off every visual, those of tiles that are gone included.
    pub(crate) fn clear_all(&mut self) {
        for t in self.tiles.values_mut().chain(&mut self.leaving) {
            t.clear();
        }
        self.remove_left();
    }

    fn remove_left(&mut self) {
        for mut l in self.left.drain(..) {
            l.visual.remove();
        }
    }

    /// Takes every tile out of the composition.
    pub(crate) fn remove_all(&mut self) {
        let tiles = std::mem::take(&mut self.tiles).into_values();
        for mut t in tiles.chain(self.leaving.drain(..)) {
            t.visual.remove();
        }
        self.remove_left();
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;
    use crate::layout::{LogicalRect, Part, ScaleFit, fit_picture};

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
            part: Part::WHOLE,
        }
    }

    fn hidden_placement() -> TilePlacement {
        TilePlacement {
            rect: LogicalRect::default(),
            scale: 1.0,
            visible: false,
            z_order: 0,
            fit: ScaleFit::Contain,
            part: Part::WHOLE,
        }
    }

    /// A picture's place and the crop of it that is shown there.
    type Shown = Option<(PhysicalRect, SourceCrop)>;

    /// A visual whose changes show at the next commit of its device.
    #[derive(Default)]
    struct SimVisual {
        content: bool,
        removed: bool,
        /// What the visual was last given.
        staged: Shown,
        /// What the last commit put on the screen.
        shown: Rc<Cell<Shown>>,
    }

    impl Visual for SimVisual {
        fn apply(&mut self, update: VisualUpdate) -> Result<(), String> {
            self.staged = match update {
                VisualUpdate::Hide => None,
                VisualUpdate::Show { dst, crop, .. } => Some((dst, crop)),
            };
            Ok(())
        }

        fn clear(&mut self) {
            self.content = false;
        }

        fn remove(&mut self) {
            self.clear();
            self.removed = true;
        }

        fn copy_below(&self) -> Option<Self> {
            Some(Self {
                content: self.content,
                staged: self.staged,
                ..Self::default()
            })
        }
    }

    impl SimVisual {
        fn commit(&self) {
            let shown = self.staged.filter(|_| self.content && !self.removed);
            self.shown.set(shown);
        }
    }

    const SINK: SinkId = SinkId(7);

    /// Simulates DirectComposition's device-wide commit semantics over the real `Tiles`, driven as
    /// the Windows layer drives them.
    struct SimDCompLayer {
        tiles: Tiles<SimVisual>,
        /// Every visual made, also of tiles that are gone.
        screens: Vec<(TileId, Rc<Cell<Shown>>)>,
        deferred_shrink_commits: u64,
        /// Tiles a part of whose place was uncovered on the screen before `commit_deferred()`.
        early: Vec<TileId>,
        now: Instant,
    }

    impl Default for SimDCompLayer {
        fn default() -> Self {
            Self {
                tiles: Tiles::new(),
                screens: Vec::new(),
                deferred_shrink_commits: 0,
                early: Vec::new(),
                now: Instant::now(),
            }
        }
    }

    impl SimDCompLayer {
        fn tile(&mut self, tile: TileId) -> &mut Tile<SimVisual> {
            if self.tiles.get(tile).is_none() {
                let visual = SimVisual::default();
                self.screens.push((tile, visual.shown.clone()));
                self.tiles.insert(tile, visual);
            }
            self.tiles.get_mut(tile).unwrap()
        }

        fn state(&self, tile: TileId) -> &TileVisualState {
            &self.tiles.get(tile).unwrap().state
        }

        fn shown(&self, tile: TileId) -> Shown {
            let mut of_tile = self.screens.iter().filter(|(id, _)| *id == tile);
            of_tile.find_map(|(_, shown)| shown.get())
        }

        /// The place of the picture of `tile`, there or gone, that is on the screen.
        fn on_screen(&self, tile: TileId) -> Option<PhysicalRect> {
            self.shown(tile).map(|(dst, _)| dst)
        }

        fn on_screen_crop(&self, tile: TileId) -> Option<SourceCrop> {
            self.shown(tile).map(|(_, crop)| crop)
        }

        fn bind_picture_of(&mut self, tile: TileId, sink: SinkId, size: (u32, u32)) {
            self.tile(tile);
            let visible = whole(size.0, size.1);
            self.tiles
                .content_changes_with_size(tile, size, visible, self.now);
            let content = self.tiles.new_content();
            let t = self.tile(tile);
            t.content = Some(content);
            t.visual.content = true;
            if let Some(update) = t.state.on_content_bound(sink, size, visible) {
                t.visual.apply(update).unwrap();
            }
            self.commit_device(false);
        }

        fn bind_picture(&mut self, tile: TileId, size: (u32, u32)) {
            self.bind_picture_of(tile, SINK, size);
        }

        fn update_visible_rect(&mut self, tile: TileId, visible: Rect) {
            self.tiles.cover_if_picture_shrinks(tile, visible, self.now);
            let t = self.tile(tile);
            if let Some(maybe_update) = t.state.on_picture(SINK, visible) {
                if let Some(update) = maybe_update {
                    t.visual.apply(update).unwrap();
                }
                self.commit_device(false);
            }
        }

        fn sink_gone(&mut self, sink: SinkId) {
            if self.tiles.sink_gone(sink, self.now) {
                self.commit_device(false);
            }
        }

        fn remove_tile(&mut self, tile: TileId) {
            if self.tiles.remove(tile, self.now) {
                self.commit_device(false);
            }
        }

        /// The layer's thread looks after `later`; how much it did without the window.
        fn thread_looks_after(&mut self, later: Duration) -> u64 {
            self.now += later;
            let overdue = self.tiles.apply_overdue(self.now);
            if self.tiles.uncover_left(self.now) || overdue > 0 {
                self.commit_device(true);
            }
            overdue
        }

        /// The places that copies cover, the topmost last.
        fn covered(&self) -> Vec<PhysicalRect> {
            let copies = self.tiles.left.iter().filter_map(|l| l.visual.shown.get());
            copies.map(|(dst, _)| dst).collect()
        }

        fn place(&mut self, tile: TileId, placement: TilePlacement) -> PlaceResult {
            let now = self.now;
            let t = self.tile(tile);
            let result = t.state.place(placement, now);
            if let PlaceAction::ApplyAndCommit(update) = result.action {
                if let Some(update) = update {
                    t.visual.apply(update).unwrap();
                }
                self.commit_device(false);
            }
            result
        }

        fn commit_deferred(&mut self) -> Vec<TileId> {
            if self.tiles.commit_deferred(self.now).any {
                self.commit_device(true);
                self.deferred_shrink_commits += 1;
            }
            std::mem::take(&mut self.early)
        }

        fn commit_device(&mut self, in_time: bool) {
            let before: Vec<_> = self.screens.iter().map(|(_, s)| s.get()).collect();
            // A visual that is out of the composition is gone from the screen with this commit.
            for (_, screen) in &self.screens {
                screen.set(None);
            }
            for t in self.tiles.tiles.values().chain(&self.tiles.leaving) {
                t.visual.commit();
            }
            for l in &self.tiles.left {
                l.visual.commit();
            }
            for ((id, screen), before) in self.screens.iter().zip(before) {
                let uncovered = match (before, screen.get()) {
                    (Some(_), None) => true,
                    (Some((prev, _)), Some((next, _))) => uncovers(Some(prev), next),
                    _ => false,
                };
                if !in_time && uncovered {
                    self.early.push(*id);
                }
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
    fn layout_switches_and_spotlight_resize_uncover_nothing_before_present() {
        // Single -> Grid: tile 1 shrinks while tiles 2..=4 appear immediately.
        let mut layer = seeded_layer(4);
        draw_frame(&mut layer, 4, &viewer_layout("single", 4, 1280.0, 856.0));
        let single_tile1 = layer.on_screen(TileId(1)).unwrap();
        let grid = viewer_layout("grid", 4, 1280.0, 856.0);
        for &(id, rect) in &grid {
            layer.place(id, visible_placement(rect));
        }
        // Before commit_deferred: tiles 2..=4 are already on screen, tile 1 is still at its single size.
        assert_eq!(layer.on_screen(TileId(1)), Some(single_tile1));
        for raw in 2..=4 {
            assert!(layer.on_screen(TileId(raw)).is_some());
        }
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert!(layer.on_screen(TileId(1)).unwrap().width < single_tile1.width);

        // Grid -> Single: tiles 2..=4 hide while tile 1 grows, off the upper edge of its place.
        let grid_tile1 = layer.on_screen(TileId(1)).unwrap();
        let grid_tile2 = layer.on_screen(TileId(2)).unwrap();
        for raw in 2..=4 {
            layer.place(TileId(raw), hidden_placement());
        }
        let single = viewer_layout("single", 4, 1280.0, 856.0);
        layer.place(single[0].0, visible_placement(single[0].1));
        // Before commit_deferred: every tile is still where the grid has it.
        assert_eq!(layer.on_screen(TileId(1)), Some(grid_tile1));
        for raw in 2..=4 {
            assert_eq!(
                layer.on_screen(TileId(raw)).unwrap().width,
                grid_tile2.width
            );
        }
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert_eq!(layer.on_screen(TileId(1)), Some(single_tile1));
        for raw in 2..=4 {
            assert_eq!(layer.on_screen(TileId(raw)), None);
        }

        // Grid -> Spotlight: nothing early.
        let mut layer = seeded_layer(4);
        draw_frame(&mut layer, 4, &viewer_layout("grid", 4, 1280.0, 856.0));
        assert!(
            draw_frame(&mut layer, 4, &viewer_layout("spotlight", 4, 1280.0, 856.0)).is_empty()
        );

        // Single, Grid, and Spotlight resized 160 px lower in 40 steps: nothing early.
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
                    40,
                    "the spotlight's strip moves on every step, also where its main tile stays"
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
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 600.0,
        };

        layer.place(TileId(1), visible_placement(base));
        assert!(layer.commit_deferred().is_empty());
        let base_phys = layer.on_screen(TileId(1)).unwrap();

        // Shrink then partial regrow (still smaller than live visual): stays deferred.
        assert_eq!(
            layer.place(TileId(1), visible_placement(smaller)).action,
            PlaceAction::Deferred
        );
        assert_eq!(
            layer.place(TileId(1), visible_placement(medium)).action,
            PlaceAction::Deferred
        );
        assert_eq!(layer.on_screen(TileId(1)), Some(base_phys));

        // Grow past the live visual before commit_deferred: cancels deferral and commits now.
        assert!(matches!(
            layer.place(TileId(1), visible_placement(larger)).action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        let larger_phys = layer.on_screen(TileId(1)).unwrap();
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
        assert_eq!(layer.on_screen(TileId(1)), Some(larger_phys));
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
            height: 560.0,
        };

        layer.place(TileId(1), visible_placement(base));
        let base_phys = layer.on_screen(TileId(1)).unwrap();

        // Hide is deferred; live visual stays up until present, while seen() becomes false.
        let hide_res = layer.place(TileId(1), hidden_placement());
        assert_eq!(hide_res.action, PlaceAction::Deferred);
        assert!(!hide_res.unhidden);
        assert!(!layer.state(TileId(1)).seen());
        assert_eq!(layer.on_screen(TileId(1)), Some(base_phys));

        // Showing smaller before commit_deferred: still shrinks relative to live visual, so
        // stays deferred, while reporting unhidden so the video thread resumes.
        let show_small = layer.place(TileId(1), visible_placement(smaller));
        assert_eq!(show_small.action, PlaceAction::Deferred);
        assert!(show_small.unhidden);
        assert!(layer.state(TileId(1)).seen());
        assert_eq!(layer.on_screen(TileId(1)), Some(base_phys));

        // Hide again, then show larger before commit_deferred: cancels deferral and commits now.
        layer.place(TileId(1), hidden_placement());
        let show_large = layer.place(TileId(1), visible_placement(larger));
        assert!(matches!(
            show_large.action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        assert!(show_large.unhidden);
        assert!(layer.on_screen(TileId(1)).unwrap().width > base_phys.width);
        let before_deferred = layer.deferred_shrink_commits;
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred);

        // Hide and commit_deferred, then show smaller in a later frame: appears immediately.
        layer.place(TileId(1), hidden_placement());
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert_eq!(layer.on_screen(TileId(1)), None);

        let reappear = layer.place(TileId(1), visible_placement(smaller));
        assert!(matches!(
            reappear.action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));
        assert!(reappear.unhidden);
        assert!(layer.on_screen(TileId(1)).is_some());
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
        let before = layer.on_screen(TileId(1)).unwrap();
        assert_eq!(
            layer.state(TileId(1)).tile_content_size(Some(SINK)),
            Some((1920, 1080))
        );

        // UI shrinks the tile; shrink stays deferred until commit_deferred().
        layer.place(TileId(1), visible_placement(small));
        assert_eq!(layer.on_screen(TileId(1)), Some(before));

        // Before GPUI presents, the video thread binds a new resolution swap chain.
        layer.bind_picture(TileId(1), (1280, 720));
        // Screen keeps the large live rect while updating crop to the new 1280x720 source.
        assert_eq!(layer.on_screen(TileId(1)), Some(before));
        assert_eq!(layer.on_screen_crop(TileId(1)).unwrap().width, 1280.0);
        assert_eq!(
            layer.state(TileId(1)).tile_content_size(Some(SINK)),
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
        assert_eq!(layer.on_screen(TileId(1)), Some(before));
        assert_eq!(layer.on_screen_crop(TileId(1)).unwrap().width, 1200.0);

        // After GPUI presents, commit_deferred() applies the deferred shrink using the new source.
        let before_deferred = layer.deferred_shrink_commits;
        let early = layer.commit_deferred();
        assert!(
            early.is_empty(),
            "video thread committed shrink early: {early:?}"
        );
        assert_eq!(layer.deferred_shrink_commits, before_deferred + 1);
        assert!(layer.on_screen(TileId(1)).unwrap().width < before.width);
        assert_eq!(layer.on_screen_crop(TileId(1)).unwrap().width, 1200.0);

        // A video-thread update racing with a deferred hide also keeps the live visual up until
        // commit_deferred() runs.
        let live_now = layer.on_screen(TileId(1)).unwrap();
        layer.place(TileId(1), hidden_placement());
        layer.bind_picture(TileId(1), (1920, 1080));
        assert_eq!(layer.on_screen(TileId(1)), Some(live_now));
        assert!(layer.commit_deferred().is_empty());
        assert_eq!(layer.on_screen(TileId(1)), None);
    }

    #[test]
    fn a_commit_for_another_tile_does_not_flush_what_waits_for_the_window() {
        let mut layer = seeded_layer(4);
        for raw in 1..=3 {
            layer.place(TileId(raw), visible_placement(PLACE));
        }
        let shown = layer.on_screen(TileId(1));

        // One shrinks, one is hidden, one is taken away; the fourth, never placed, goes at once.
        layer.place(TileId(1), visible_placement(SMALLER));
        layer.place(TileId(2), hidden_placement());
        layer.remove_tile(TileId(3));
        layer.remove_tile(TileId(4));
        layer.bind_picture(TileId(5), (1920, 1080));
        for raw in 1..=3 {
            assert_eq!(layer.on_screen(TileId(raw)), shown);
        }
        assert!(layer.commit_deferred().is_empty());
        assert!(layer.on_screen(TileId(1)).unwrap().width < shown.unwrap().width);
        assert_eq!(layer.on_screen(TileId(2)), None);
        assert_eq!(layer.on_screen(TileId(3)), None);

        // Nothing is left to wait for when the layer lets go of everything.
        layer.place(TileId(1), hidden_placement());
        layer.tiles.clear_all();
        assert_eq!(layer.state(TileId(1)).tile_content_size(Some(SINK)), None);
        let before_deferred = layer.deferred_shrink_commits;
        layer.commit_deferred();
        assert_eq!(layer.deferred_shrink_commits, before_deferred);
    }

    const PLACE: LogicalRect = LogicalRect {
        x: 10.0,
        y: 10.0,
        width: 800.0,
        height: 600.0,
    };
    const SMALLER: LogicalRect = LogicalRect {
        width: 400.0,
        height: 300.0,
        ..PLACE
    };
    const TILE: TileId = TileId(1);
    const A_MOMENT: Duration = Duration::from_millis(1);

    /// `TILE` with a picture of `SINK` on the screen, and where it is.
    fn shown_tile() -> (SimDCompLayer, Option<PhysicalRect>) {
        let mut layer = seeded_layer(1);
        layer.place(TILE, visible_placement(PLACE));
        layer.commit_deferred();
        let shown = layer.on_screen(TILE);
        assert!(shown.is_some());
        (layer, shown)
    }

    fn take_from_window(layer: &mut SimDCompLayer, taken_away: bool) {
        if taken_away {
            layer.remove_tile(TILE);
        } else {
            layer.place(TILE, hidden_placement());
        }
    }

    #[test]
    fn a_tile_that_uncovers_a_part_of_its_place_waits_for_the_window_and_one_that_does_not_does_not()
     {
        let elsewhere = [
            LogicalRect { x: 60.0, ..PLACE },
            LogicalRect { y: 0.0, ..PLACE },
            // As a picture does in a window that grows: larger, and further down.
            LogicalRect {
                width: 900.0,
                height: 1000.0,
                ..PLACE
            },
        ];
        for rect in elsewhere {
            let (mut layer, shown) = shown_tile();
            let placed = layer.place(TILE, visible_placement(rect));
            assert_eq!(placed.action, PlaceAction::Deferred);
            assert_eq!(layer.on_screen(TILE), shown);
            assert!(layer.commit_deferred().is_empty());
            assert_ne!(layer.on_screen(TILE), shown);
        }

        let (mut layer, shown) = shown_tile();
        let over_all_of_it = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 600.0,
        };
        layer.place(TILE, visible_placement(over_all_of_it));
        assert_ne!(layer.on_screen(TILE), shown);
        assert!(layer.early.is_empty());
    }

    #[test]
    fn the_last_picture_of_a_sink_that_is_gone_stays_until_the_window_draws_without_its_tile() {
        for taken_away in [false, true] {
            let (mut layer, shown) = shown_tile();
            let content = layer.tile(TILE).content.unwrap();
            layer.sink_gone(SINK);
            // A frame the window draws before it has heard of it still has the hole.
            layer.place(TILE, visible_placement(PLACE));
            layer.commit_deferred();
            assert_eq!(layer.on_screen(TILE), shown);
            assert!(layer.state(TILE).tile_content_size(Some(SINK)).is_some());

            take_from_window(&mut layer, taken_away);
            // The interface hides also what it has taken away.
            layer.place(TILE, hidden_placement());
            layer.bind_picture(TileId(2), (1280, 720));
            assert_eq!(layer.on_screen(TILE), shown);
            assert!(layer.tiles.uses(content));

            assert!(layer.commit_deferred().is_empty());
            assert_eq!(layer.on_screen(TILE), None);
            assert_eq!(layer.tiles.next_overdue(), None);
            assert_eq!(layer.covered(), Vec::from_iter(shown));
            assert!(layer.tiles.uses(content));
            assert_eq!(layer.thread_looks_after(FRAME_SHOWN_LIMIT), 0);
            assert_eq!(layer.covered(), []);
            assert!(!layer.tiles.uses(content));
        }
    }

    #[test]
    fn the_last_picture_of_a_sink_that_is_gone_is_taken_off_when_the_window_leaves_it_there() {
        let (mut layer, shown) = shown_tile();
        let content = layer.tile(TILE).content.unwrap();
        layer.sink_gone(SINK);
        assert_eq!(
            layer.tiles.next_overdue(),
            Some(layer.now + WINDOW_FRAME_LIMIT)
        );
        assert_eq!(layer.thread_looks_after(WINDOW_FRAME_LIMIT - A_MOMENT), 0);
        assert_eq!(layer.on_screen(TILE), shown);
        assert_eq!(layer.thread_looks_after(A_MOMENT), 1);
        assert_eq!(layer.on_screen(TILE), None);
        assert_eq!(layer.state(TILE).tile_content_size(Some(SINK)), None);
        assert!(!layer.tiles.uses(content));
        assert_eq!(layer.tiles.next_overdue(), None);
    }

    #[test]
    fn hiding_the_tile_of_a_sink_that_is_gone_gives_its_picture_no_more_time() {
        for taken_away in [false, true] {
            let (mut layer, shown) = shown_tile();
            layer.sink_gone(SINK);
            layer.thread_looks_after(WINDOW_FRAME_LIMIT - A_MOMENT);
            take_from_window(&mut layer, taken_away);
            assert_eq!(layer.on_screen(TILE), shown);
            assert_eq!(layer.thread_looks_after(A_MOMENT), 1);
            assert_eq!(layer.on_screen(TILE), None);
        }
    }

    #[test]
    fn a_tile_taken_away_with_its_sink_alive_is_off_the_screen_when_the_window_has_had_its_time() {
        let (mut layer, shown) = shown_tile();
        layer.remove_tile(TILE);
        assert_eq!(layer.thread_looks_after(WINDOW_FRAME_LIMIT - A_MOMENT), 0);
        assert_eq!(layer.on_screen(TILE), shown);
        // Its sink goes too, which gives it no more time.
        layer.sink_gone(SINK);
        assert_eq!(layer.thread_looks_after(A_MOMENT), 1);
        assert_eq!(layer.on_screen(TILE), None);
    }

    #[test]
    fn a_new_sinks_picture_takes_the_place_of_the_last_one_of_a_sink_that_is_gone() {
        let next = SinkId(8);
        // The new one's pictures have the size of the old one's, and so its content, or another.
        for same_content in [false, true] {
            let (mut layer, shown) = shown_tile();
            layer.sink_gone(SINK);
            assert_eq!(layer.on_screen(TILE), shown);
            assert_eq!(
                layer.state(TILE).tile_content_size(Some(next)),
                None,
                "the window leaves no hole for what may go any time"
            );
            if same_content {
                let state = &mut layer.tile(TILE).state;
                assert_eq!(state.on_picture(next, whole(1920, 1080)), None);
            } else {
                layer.bind_picture_of(TILE, next, (1280, 720));
            }
            assert!(layer.state(TILE).tile_content_size(Some(next)).is_some());
            assert_eq!(layer.thread_looks_after(WINDOW_FRAME_LIMIT), 0);
            // The one that is gone is heard of late, or twice.
            layer.sink_gone(SINK);
            assert_eq!(layer.thread_looks_after(WINDOW_FRAME_LIMIT), 0);
            assert_eq!(layer.on_screen(TILE), shown);
        }
    }

    #[test]
    fn nothing_is_kept_of_a_sink_that_goes_while_its_tile_is_hidden() {
        let (mut layer, _) = shown_tile();
        let content = layer.tile(TILE).content.unwrap();
        layer.place(TILE, hidden_placement());
        layer.commit_deferred();
        layer.thread_looks_after(FRAME_SHOWN_LIMIT);
        assert!(layer.tiles.uses(content));
        layer.sink_gone(SINK);
        assert!(!layer.tiles.uses(content));
        assert_eq!(layer.tiles.next_overdue(), None);
    }

    #[test]
    fn taking_every_tile_out_takes_those_that_wait_for_the_window_too() {
        let (mut layer, _) = shown_tile();
        layer.remove_tile(TILE);
        layer.place(TileId(2), visible_placement(PLACE));
        layer.bind_picture(TileId(2), (1920, 1080));
        assert!(layer.on_screen(TILE).is_some());
        layer.tiles.remove_all();
        layer.commit_device(true);
        assert_eq!(layer.on_screen(TILE), None);
        assert_eq!(layer.on_screen(TileId(2)), None);
        assert_eq!(layer.tiles.next_overdue(), None);
    }

    #[test]
    fn a_change_the_window_draws_no_frame_for_is_shown_when_the_window_has_had_its_time() {
        let mut hidden = visible_placement(PLACE);
        hidden.visible = false;
        for placement in [visible_placement(SMALLER), hidden] {
            let (mut layer, shown) = shown_tile();
            layer.place(TILE, visible_placement(LogicalRect { x: 60.0, ..PLACE }));
            // Another change on top of it: the window has its time for that one.
            layer.thread_looks_after(WINDOW_FRAME_LIMIT - A_MOMENT);
            layer.place(TILE, placement);
            assert_eq!(
                layer.tiles.next_overdue(),
                Some(layer.now + WINDOW_FRAME_LIMIT)
            );
            assert_eq!(layer.thread_looks_after(WINDOW_FRAME_LIMIT - A_MOMENT), 0);
            assert_eq!(layer.on_screen(TILE), shown);
            assert_eq!(layer.thread_looks_after(A_MOMENT), 1);
            assert_ne!(layer.on_screen(TILE), shown);
            assert_eq!(layer.on_screen(TILE).is_some(), placement.visible);
            assert_eq!(layer.tiles.next_overdue(), None);

            // The frame that comes after all has nothing left to do.
            let before_deferred = layer.deferred_shrink_commits;
            layer.commit_deferred();
            assert_eq!(layer.deferred_shrink_commits, before_deferred);
        }
    }

    #[test]
    fn a_place_a_tile_leaves_stays_covered_until_the_windows_frame_is_surely_shown() {
        let elsewhere = visible_placement(LogicalRect { x: 60.0, ..PLACE });
        for placement in [visible_placement(SMALLER), elsewhere, hidden_placement()] {
            let (mut layer, shown) = shown_tile();
            layer.place(TILE, placement);
            assert_eq!(layer.covered(), [], "the tile itself is there still");
            layer.commit_deferred();
            assert_ne!(layer.on_screen(TILE), shown);
            assert_eq!(layer.covered(), Vec::from_iter(shown));
            assert_eq!(layer.tiles.next_due(), Some(layer.now + FRAME_SHOWN_LIMIT));

            // Frames that change nothing leave it as it is.
            layer.place(TILE, placement);
            layer.commit_deferred();
            layer.thread_looks_after(FRAME_SHOWN_LIMIT - A_MOMENT);
            assert_eq!(layer.covered(), Vec::from_iter(shown));
            layer.thread_looks_after(A_MOMENT);
            assert_eq!(layer.covered(), []);
            assert_eq!(layer.tiles.next_due(), None);
        }
    }

    #[test]
    fn every_place_of_a_tile_that_goes_on_moving_is_covered_for_its_own_time() {
        let (mut layer, shown) = shown_tile();
        let mut left = Vec::from_iter(shown);
        for step in 1..=3 {
            let x = PLACE.x + 10.0 * step as f32;
            layer.place(TILE, visible_placement(LogicalRect { x, ..PLACE }));
            layer.commit_deferred();
            assert_eq!(layer.covered(), left);
            left.extend(layer.on_screen(TILE));
            layer.thread_looks_after(A_MOMENT);
        }
        layer.thread_looks_after(FRAME_SHOWN_LIMIT - A_MOMENT * 3);
        assert_eq!(layer.covered(), left[1..3]);
    }

    #[test]
    fn the_copy_of_a_sink_that_is_gone_gets_no_more_than_the_windows_time() {
        let (mut layer, _) = shown_tile();
        layer.sink_gone(SINK);
        layer.thread_looks_after(WINDOW_FRAME_LIMIT - A_MOMENT);
        layer.remove_tile(TILE);
        layer.commit_deferred();
        assert_eq!(layer.covered().len(), 1);
        layer.thread_looks_after(A_MOMENT);
        assert_eq!(layer.covered(), []);
    }

    #[test]
    fn a_tile_made_again_under_its_id_is_another_and_does_not_get_the_content_of_the_first() {
        let (mut layer, shown) = shown_tile();
        let (instance, content) = (layer.tile(TILE).instance, layer.tile(TILE).content);
        layer.remove_tile(TILE);
        layer.place(TILE, visible_placement(PLACE));
        assert_ne!(layer.tile(TILE).instance, instance);
        assert_eq!(layer.tile(TILE).content, None);
        assert_eq!(layer.on_screen(TILE), shown, "the first is there still");
        layer.bind_picture(TILE, (1920, 1080));
        assert_ne!(layer.tile(TILE).content, content);
        assert!(layer.tiles.uses(content.unwrap()));
    }

    #[test]
    fn the_last_content_stays_below_the_one_that_replaces_it_until_that_is_surely_shown() {
        let (mut layer, shown) = shown_tile();
        let first = layer.tile(TILE).content.unwrap();
        layer.bind_picture(TILE, (1280, 720));
        let second = layer.tile(TILE).content.unwrap();
        assert_ne!(first, second);
        assert_eq!(layer.on_screen(TILE), shown);
        assert_eq!(layer.covered(), Vec::from_iter(shown));
        assert!(layer.tiles.uses(first));
        layer.thread_looks_after(FRAME_SHOWN_LIMIT);
        assert_eq!(layer.covered(), []);
        assert!(!layer.tiles.uses(first));
        assert!(layer.tiles.uses(second));

        // Nothing is kept below a tile that is not on the screen.
        layer.place(TILE, hidden_placement());
        layer.commit_deferred();
        layer.thread_looks_after(FRAME_SHOWN_LIMIT);
        layer.bind_picture(TILE, (1920, 1080));
        assert_eq!(layer.covered(), []);
        assert!(!layer.tiles.uses(second));
    }

    /// The tile showing a quarter of its width and height from `x` and `y` on.
    fn zoomed(rect: LogicalRect, x: f32, y: f32) -> TilePlacement {
        TilePlacement {
            part: Part {
                x,
                y,
                w: 0.25,
                h: 0.25,
            },
            ..visible_placement(rect)
        }
    }

    #[test]
    fn a_tile_shown_whole_has_the_transform_of_its_fitted_picture() {
        for (width, height) in [(1920, 1080), (600, 600), (1080, 1920)] {
            for scale in [1.0, 1.25, 1.5] {
                let rect = LogicalRect {
                    x: 10.3,
                    y: 54.0,
                    width: 1260.0,
                    height: 656.5,
                };
                let placement = TilePlacement {
                    scale,
                    ..visible_placement(rect)
                };
                let coded = (width + 8, height + 8);
                let update =
                    compute_visual_update(placement, Some(coded), Some(whole(width, height)));
                let (dst, crop) = fit_picture(
                    snap_physical(rect, scale),
                    whole(width, height),
                    ScaleFit::Contain,
                );
                let (scale_x, scale_y) = (
                    dst.width as f32 / crop.width as f32,
                    dst.height as f32 / crop.height as f32,
                );
                let transform = VisualTransform {
                    scale_x,
                    scale_y,
                    translate_x: dst.x as f32 - (crop.x as f32) * scale_x,
                    translate_y: dst.y as f32 - (crop.y as f32) * scale_y,
                };
                assert_eq!(
                    update,
                    Some(VisualUpdate::Show {
                        dst,
                        crop,
                        transform
                    })
                );
            }
        }
    }

    #[test]
    fn a_zoomed_tile_clips_its_part_and_maps_it_onto_its_place_and_a_pan_waits_for_nothing() {
        let rect = LogicalRect {
            x: 100.0,
            y: 50.0,
            width: 1600.0,
            height: 900.0,
        };
        let now = Instant::now();
        let mut state = TileVisualState::default();
        state.place(visible_placement(rect), now);
        state.on_content_bound(SinkId(1), (1920, 1088), whole(1920, 1080));
        for (x, y) in [(0.0, 0.0), (0.5, 0.25), (0.75, 0.75)] {
            let result = state.place(zoomed(rect, x, y), now);
            let PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show {
                dst,
                crop,
                transform,
            })) = result.action
            else {
                panic!("{result:?}");
            };
            assert_eq!(dst, snap_physical(rect, 1.0));
            assert_eq!(
                (crop.x, crop.y),
                (f64::from(x) * 1920.0, f64::from(y) * 1080.0)
            );
            assert_eq!((crop.width, crop.height), (480.0, 270.0));
            // The corners of the clip land on those of the tile.
            let at = |v: f64, scale: f32, by: f32| v as f32 * scale + by;
            let left = at(crop.x, transform.scale_x, transform.translate_x);
            let right = at(
                crop.x + crop.width,
                transform.scale_x,
                transform.translate_x,
            );
            assert!((left - 100.0).abs() < 0.01 && (right - 1700.0).abs() < 0.01);
        }
    }

    #[test]
    fn a_zoom_that_uncovers_a_part_of_the_tile_waits_for_the_window() {
        // The picture is 300 to 900 of the 1200.
        let rect = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 600.0,
        };
        let now = Instant::now();
        let mut state = TileVisualState::default();
        state.place(visible_placement(rect), now);
        state.on_content_bound(SinkId(1), (600, 600), whole(600, 600));
        let grown = state.place(zoomed(rect, 0.375, 0.0), now);
        assert!(matches!(grown.action, PlaceAction::ApplyAndCommit(_)));
        // Half of the tile shows the black edge beside the picture now.
        let result = state.place(zoomed(rect, 0.125, 0.0), now);
        assert_eq!(result.action, PlaceAction::Deferred);
        let Some((Some(VisualUpdate::Show { dst, .. }), _)) = state.apply_deferred() else {
            panic!("it is shown");
        };
        assert_eq!((dst.x, dst.width), (600, 600));
    }

    #[test]
    fn mid_stream_aspect_ratio_shrink_keeps_cover_until_window_frame_or_limit() {
        let wide = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 600.0,
        };
        let mut layer = SimDCompLayer::default();
        layer.place(TILE, visible_placement(wide));
        layer.bind_picture(TILE, (1200, 600));
        let before = layer.on_screen(TileId(1)).unwrap();
        assert_eq!(before.width, 1200);

        // Aspect ratio shrinks from 2:1 to 1:2: new destination uncovers left/right pillarbox bands.
        layer.bind_picture(TILE, (300, 600));
        let after = layer.on_screen(TileId(1)).unwrap();
        assert!(after.width < before.width, "{after:?} vs {before:?}");
        assert_eq!(layer.covered(), vec![before]);

        // Cover stays alive past FRAME_SHOWN_LIMIT while the window has not yet repainted chrome.
        layer.thread_looks_after(FRAME_SHOWN_LIMIT);
        assert_eq!(
            layer.covered(),
            vec![before],
            "aspect-ratio shrink cover vanished before window painted pillarbox bands"
        );

        // Once the window presents its frame, cover shortens to FRAME_SHOWN_LIMIT and clears.
        layer.commit_deferred();
        assert_eq!(layer.covered(), vec![before]);
        layer.thread_looks_after(FRAME_SHOWN_LIMIT);
        assert_eq!(layer.covered(), []);

        // Same-chain visible rect aspect-ratio shrink also leaves a cover below.
        layer.place(TILE, visible_placement(wide));
        layer.bind_picture(TILE, (1200, 600));
        let before_vis = layer.on_screen(TileId(1)).unwrap();
        layer.thread_looks_after(WINDOW_FRAME_LIMIT);
        assert_eq!(layer.covered(), []);
        layer.update_visible_rect(
            TILE,
            Rect {
                x: 0,
                y: 0,
                width: 300,
                height: 600,
            },
        );
        assert_eq!(
            layer.covered(),
            vec![before_vis],
            "on_picture aspect-ratio shrink uncovered old region without a cover"
        );
        layer.thread_looks_after(WINDOW_FRAME_LIMIT);
        assert_eq!(layer.covered(), []);
    }

    #[test]
    fn on_sink_moved_away_clears_live_content_but_preserves_dead_placeholder() {
        let now = Instant::now();
        let rect = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 360.0,
        };
        let mut live = TileVisualState::default();
        live.place(visible_placement(rect), now);
        live.on_content_bound(SinkId(7), (640, 360), whole(640, 360));
        assert_eq!(live.tile_content_size(Some(SinkId(7))), Some((640, 360)));
        live.on_sink_moved_away(SinkId(7));
        assert_eq!(live.tile_content_size(Some(SinkId(7))), None);
        assert!(!live.has_content());

        let mut dead = TileVisualState::default();
        dead.place(visible_placement(rect), now);
        dead.on_content_bound(SinkId(7), (640, 360), whole(640, 360));
        dead.end(now);
        dead.on_sink_moved_away(SinkId(7));
        assert!(dead.has_content());
        assert_eq!(dead.tile_content_size(Some(SinkId(7))), Some((640, 360)));
        assert_eq!(dead.tile_content_size(Some(SinkId(8))), None);
    }

    #[test]
    fn sub_pixel_jitter_with_identical_snapped_rect_and_z_order_is_unchanged() {
        let mut layer = SimDCompLayer::default();
        let tile = TileId(1);
        layer.bind_picture(tile, (1280, 720));
        let first = visible_placement(LogicalRect {
            x: 100.1,
            y: 50.1,
            width: 320.1,
            height: 180.1,
        });
        assert!(matches!(
            layer.place(tile, first).action,
            PlaceAction::ApplyAndCommit(Some(VisualUpdate::Show { .. }))
        ));

        let jittered = visible_placement(LogicalRect {
            x: 100.2,
            y: 50.2,
            width: 320.2,
            height: 180.2,
        });
        assert_eq!(
            layer.place(tile, jittered).action,
            PlaceAction::Unchanged,
            "sub-pixel jitter snapping to the exact same VisualUpdate must short-circuit"
        );
    }

    #[test]
    fn z_order_list_orders_tiles_ascending_and_flags_z_order_changes() {
        let mut layer = SimDCompLayer::default();
        let rect = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 180.0,
        };
        let with_z = |z_order| TilePlacement {
            rect,
            scale: 1.0,
            visible: true,
            z_order,
            fit: ScaleFit::Contain,
            part: Part::WHOLE,
        };
        layer.bind_picture(TileId(1), (1280, 720));
        layer.bind_picture(TileId(2), (1280, 720));
        layer.bind_picture(TileId(3), (1280, 720));

        assert!(layer.place(TileId(1), with_z(10)).z_changed);
        assert!(layer.place(TileId(2), with_z(0)).z_changed);
        assert!(layer.place(TileId(3), with_z(5)).z_changed);
        assert_eq!(
            layer.tiles.z_order_list(),
            vec![TileId(2), TileId(3), TileId(1)]
        );

        let r = layer.place(TileId(2), with_z(20));
        assert!(r.z_changed);
        assert_eq!(r.action, PlaceAction::ApplyAndCommit(None));
        assert_eq!(
            layer.tiles.z_order_list(),
            vec![TileId(3), TileId(1), TileId(2)]
        );
    }
}
