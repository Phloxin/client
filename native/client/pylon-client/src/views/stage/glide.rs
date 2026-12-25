// Where the stage's tiles are drawn: where they belong, or on their way there after one was focused
// or let go. Each of a tile's four edges is on a spring of its own.
//
// A tile's one rectangle is worked out as the tile is laid out. Its frame is drawn in it, and the
// hole and the place of its picture in the video layer follow from the frame, so in no frame of the
// window can they differ.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, Instant, IntoElement, LayoutId, Pixels, Position, Style, Window, point, px,
    relative, size,
};
use pylon_call_api::TileKey;
use pylon_client_state::stream_view::{GRID_GAP, layout_uniform_tiles};
use pylon_ui::motion::{Moves, Pace, SPRING, Swing, moves};
use pylon_video_layer::TileId;

use crate::stage_hole::StageHoles;

/// On whole pixels of the screen, as every layout is.
fn whole(edges: [f32; 4], scale: f32) -> Bounds<Pixels> {
    let whole = |edge: f32| px((edge * scale - 0.5).ceil() / scale);
    let [left, top, right, bottom] = edges.map(whole);
    let one = px(1.0 / scale);
    let far = point(right.max(left + one), bottom.max(top + one));
    Bounds::from_corners(point(left, top), far)
}

/// The place of a tile among `count` of one size in `area`.
fn in_grid(area: Bounds<Pixels>, index: usize, count: usize, scale: f32) -> Bounds<Pixels> {
    const LEAST: f32 = 64.0;
    let width = f32::from(area.size.width).max(LEAST);
    let height = f32::from(area.size.height).max(LEAST);
    let grid = layout_uniform_tiles(width, height, count, GRID_GAP);
    let Some(at) = grid.positions.get(index) else {
        return area;
    };
    let left = f32::from(area.left()) + at.left;
    let top = f32::from(area.top()) + at.top;
    let edges = [left, top, left + grid.tile_width, top + grid.tile_height];
    whole(edges, scale)
}

/// Which tile is where on the stage, however large the stage is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Arrangement {
    pub focused: Option<TileKey>,
    pub main: Vec<TileKey>,
    pub strip: Vec<TileKey>,
    pub collapsed: bool,
}

/// Where a tile belongs, and its left, top, right and bottom edge, there or on their way.
struct Place {
    belongs: Bounds<Pixels>,
    edges: [Swing; 4],
}

fn edges_of(bounds: Bounds<Pixels>) -> [f32; 4] {
    [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(f32::from)
}

impl Place {
    fn resting(belongs: Bounds<Pixels>) -> Self {
        Self {
            belongs,
            edges: edges_of(belongs).map(Swing::resting),
        }
    }

    fn aim(&mut self, belongs: Bounds<Pixels>, now: Instant) {
        self.belongs = belongs;
        for (edge, to) in self.edges.iter_mut().zip(edges_of(belongs)) {
            edge.aim(to, now, Pace::Spring(SPRING));
        }
    }

    /// Where the tile is drawn now, and whether it is still on its way.
    fn at(
        &self,
        now: Instant,
        stage: Option<Bounds<Pixels>>,
        scale: f32,
    ) -> (Bounds<Pixels>, bool) {
        let edges = self.edges.map(|edge| edge.at(now));
        if edges.iter().all(|(_, moving)| !moving) {
            return (self.belongs, false);
        }
        let mut at = edges.map(|(at, _)| at);
        // A spring goes a little too far. That does not take a tile out of the stage.
        if let Some([left, top, right, bottom]) = stage.map(edges_of) {
            let to = edges_of(self.belongs);
            if to[0] >= left && to[1] >= top && to[2] <= right && to[3] <= bottom {
                at[0] = at[0].max(left);
                at[1] = at[1].max(top);
                at[2] = at[2].min(right);
                at[3] = at[3].min(bottom);
            }
        }
        (whole(at, scale), true)
    }
}

/// How the stage was drawn in the frame before. A stage that was not in it has nothing here.
#[derive(Default)]
struct Kept {
    arrangement: Option<Arrangement>,
    places: BTreeMap<TileKey, Place>,
}

/// What the tiles of one frame have in common.
#[derive(Clone)]
pub(super) struct TileGlide {
    kept: Rc<RefCell<Kept>>,
    holes: StageHoles,
    /// The stage's own place in the frame before.
    stage: Option<Bounds<Pixels>>,
    changed: bool,
    moves: bool,
    now: Instant,
}

impl TileGlide {
    /// For the frame being drawn. A tile glides to its new place when the arrangement is another
    /// than in the frame before, and takes it at once otherwise: a resize is followed, not chased.
    pub(super) fn new(
        arrangement: Arrangement,
        holes: &StageHoles,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let kept = window.use_keyed_state("stage-tile-places", cx, |_, _| {
            Rc::new(RefCell::new(Kept::default()))
        });
        let kept = Rc::clone(kept.read(cx));
        let changed = {
            let mut before = kept.borrow_mut();
            before.places.retain(|tile, _| {
                let in_strip = !arrangement.collapsed && arrangement.strip.contains(tile);
                in_strip || arrangement.main.contains(tile)
            });
            let changed = before.arrangement.as_ref() != Some(&arrangement);
            before.arrangement = Some(arrangement);
            changed
        };
        Self {
            kept,
            holes: holes.clone(),
            stage: holes.area(),
            changed,
            moves: moves(Moves::StreamFocus, cx),
            now: cx.background_executor().now(),
        }
    }

    /// `child` as the tile `key`. It fills the element it is in, or is on its way there.
    pub(super) fn tile(
        &self,
        key: &TileKey,
        tile_id: Option<TileId>,
        child: impl IntoElement,
    ) -> GlidingTile {
        GlidingTile {
            key: key.clone(),
            tile_id,
            child: child.into_any_element(),
            glide: self.clone(),
            grid: None,
        }
    }

    /// The same for the tile `index` of `count` that share the element they are in. Its place is
    /// worked out from what that element measures in this very frame, so it follows a resize too.
    pub(super) fn tile_in_grid(
        &self,
        key: &TileKey,
        tile_id: Option<TileId>,
        (index, count): (usize, usize),
        child: impl IntoElement,
    ) -> GlidingTile {
        GlidingTile {
            grid: Some((index, count)),
            ..self.tile(key, tile_id, child)
        }
    }

    fn place(&self, key: &TileKey, belongs: Bounds<Pixels>, scale: f32) -> (Bounds<Pixels>, bool) {
        // Measured in this frame already: the stage's ground is laid out before its tiles.
        let stage = self.holes.area();
        let follows = !self.moves || stage != self.stage;
        let mut places = self.kept.borrow_mut();
        let places = &mut places.places;
        let before = places.remove(key).filter(|_| !follows);
        let mut place = before.unwrap_or_else(|| Place::resting(belongs));
        if place.belongs != belongs {
            if self.changed {
                place.aim(belongs, self.now);
            } else {
                place = Place::resting(belongs);
            }
        }
        let drawn = place.at(self.now, stage, scale);
        places.insert(key.clone(), place);
        drawn
    }
}

/// A tile, laid out in the size it is drawn in.
pub(super) struct GlidingTile {
    key: TileKey,
    tile_id: Option<TileId>,
    child: AnyElement,
    glide: TileGlide,
    /// Which of how many share the element it is in.
    grid: Option<(usize, usize)>,
}

impl Element for GlidingTile {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        if self.grid.is_some() {
            style.position = Position::Absolute;
            style.inset.left = px(0.0).into();
            style.inset.top = px(0.0).into();
        }
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let scale = window.scale_factor();
        let belongs = match self.grid {
            Some((index, count)) => in_grid(bounds, index, count, scale),
            None => bounds,
        };
        let (at, moving) = self.glide.place(&self.key, belongs, scale);
        if let Some(id) = self.tile_id {
            self.glide.holes.set_gliding(id, moving);
        }
        if moving {
            window.request_animation_frame();
        }
        let room = size(
            AvailableSpace::Definite(at.size.width),
            AvailableSpace::Definite(at.size.height),
        );
        self.child.prepaint_as_root(at.origin, room, window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests;
