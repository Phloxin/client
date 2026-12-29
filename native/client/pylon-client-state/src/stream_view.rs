use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use pylon_call_api::{
    ClientId, RemoteVideo, ShareState, SinkId, TileKey, VideoSource, ViewRole, WatchState,
};

/// Gap (in logical pixels) between uniform grid tiles on the stage.
pub const GRID_GAP: f32 = 12.0;

/// Aspect ratio of each uniform tile in the stage grid.
const TILE_ASPECT_RATIO: f32 = 16.0 / 9.0;

/// Delay before a watched tile without a picture yet displays "Loading…".
pub const LOADING_DELAY: Duration = Duration::from_millis(500);

/// How far the focused stream can be zoomed in, and by how much one step does.
pub const ZOOM_MAX: f32 = 8.0;
pub const ZOOM_STEP: f32 = 1.25;

/// How much larger the focused stream is than its tile, and which part of it the tile shows. Places
/// are 0 to 1 of the tile's width and height, the black edges beside the picture included.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    factor: f32,
    x: f32,
    y: f32,
}

impl Zoom {
    pub const NONE: Zoom = Zoom {
        factor: 1.0,
        x: 0.0,
        y: 0.0,
    };

    pub fn is_none(self) -> bool {
        self == Self::NONE
    }

    /// How many times as large the picture is.
    pub fn factor(self) -> f32 {
        self.factor
    }

    /// The upper left corner of what is shown, and its size, which is the same share of the width
    /// and of the height.
    pub fn shown(self) -> (f32, f32, f32) {
        (self.x, self.y, 1.0 / self.factor)
    }

    /// One step closer, or back. What is under `at` of the tile stays there, unless that would show
    /// something beyond an edge.
    pub fn stepped(self, closer: bool, at: (f32, f32)) -> Zoom {
        let by = if closer { ZOOM_STEP } else { 1.0 / ZOOM_STEP };
        let factor = (self.factor * by).clamp(1.0, ZOOM_MAX);
        // As many steps back as it was steps closer end where they began.
        if factor < 1.0 + 1e-3 {
            return Self::NONE;
        }
        let kept = |corner: f32, at: f32| corner + at / self.factor - at / factor;
        Self { factor, ..self }.moved_to(kept(self.x, at.0), kept(self.y, at.1))
    }

    /// With the upper left corner of what is shown there, or as close to it as the edges let it.
    pub fn moved_to(self, x: f32, y: f32) -> Zoom {
        let most = 1.0 - 1.0 / self.factor;
        let kept = |corner: f32| {
            if corner.is_finite() {
                corner.clamp(0.0, most)
            } else {
                0.0
            }
        };
        Self {
            factor: self.factor,
            x: kept(x),
            y: kept(y),
        }
    }

    /// With the middle of what is shown there, or as close to it as the edges let it.
    pub fn centered_on(self, x: f32, y: f32) -> Zoom {
        let half = 0.5 / self.factor;
        self.moved_to(x - half, y - half)
    }
}

/// Result of resolving which tile, if any, is focused on the stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusResolution {
    pub focused: Option<TileKey>,
    pub can_toggle_focus: bool,
    pub can_unfocus: bool,
}

/// Split of the stage tiles into the main viewing area and the thumbnail strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPartition {
    pub main: Vec<TileKey>,
    pub strip: Vec<TileKey>,
}

/// Position of a single uniform tile relative to the grid container's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TilePosition {
    pub left: f32,
    pub top: f32,
}

/// Uniform 16:9 grid layout computed for a set of tiles inside a container box.
#[derive(Debug, Clone, PartialEq)]
pub struct GridLayout {
    pub tile_width: f32,
    pub tile_height: f32,
    pub positions: Vec<TilePosition>,
}

/// Visual state of a single tile on the stage, ready for rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileVisualState {
    /// Video frames are available and not paused.
    Playing,
    /// Video is paused by its owner (show darkened last frame + "Paused").
    Paused,
    /// Tile is watched (`Asked`, or `Yes` before the first picture size arrived).
    /// `show_loading` becomes true 500 ms after watching began.
    Waiting { show_loading: bool },
    /// Tile is not watched (show placeholder tint, initial, and play button).
    Unwatched,
    /// Watch request was refused by the server.
    Refused(String),
    /// Decoding or receiving failed.
    Failed(String),
    /// Local video is unavailable (safe mode or graphics failure).
    VideoOff,
}

/// Full stage tile descriptor for views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageTile {
    pub key: TileKey,
    pub is_self: bool,
    pub name: String,
    pub avatar: Option<String>,
    pub sink: Option<SinkId>,
    pub watched: bool,
    pub paused: bool,
    pub visual: TileVisualState,
    pub audio_muted: bool,
    pub viewer_count: usize,
    pub codec: Option<String>,
}

/// Resolves which tile is focused on the stage.
///
/// A sole tile is always focused and cannot be unfocused. With two or more tiles, an explicit live
/// selection wins; otherwise, if exactly one tile is watched, it is automatically focused and
/// cannot be unfocused (since unfocusing would still leave only that tile in the main area). Two
/// or more watched tiles (or zero watched tiles) show as a grid when nothing is selected.
pub fn resolve_stream_focus(
    tiles: &[TileKey],
    selected: Option<&TileKey>,
    watched: &BTreeSet<TileKey>,
) -> FocusResolution {
    if tiles.is_empty() {
        return FocusResolution {
            focused: None,
            can_toggle_focus: false,
            can_unfocus: false,
        };
    }
    if tiles.len() == 1 {
        return FocusResolution {
            focused: Some(tiles[0].clone()),
            can_toggle_focus: false,
            can_unfocus: false,
        };
    }

    let watched_live: Vec<&TileKey> = tiles.iter().filter(|t| watched.contains(*t)).collect();
    let selected_live = selected.filter(|sel| tiles.iter().any(|t| t == *sel));

    let focused = if let Some(sel) = selected_live {
        Some(sel.clone())
    } else if watched_live.len() == 1 {
        Some(watched_live[0].clone())
    } else {
        None
    };

    let only_watched =
        watched_live.len() == 1 && focused.as_ref().is_some_and(|f| f == watched_live[0]);

    FocusResolution {
        focused: focused.clone(),
        can_toggle_focus: true,
        can_unfocus: focused.is_some() && !only_watched,
    }
}

/// Partitions `tiles` into main-area tiles and thumbnail-strip tiles, preserving input order.
///
/// With a focused tile, that tile alone fills the main area and every other tile sits in the
/// strip. Without focus, all watched tiles share the main area and unwatched tiles sit in the
/// strip — unless nothing is watched, in which case all tiles stay in the main area as
/// placeholders and the strip is empty.
pub fn partition_stream_view(
    tiles: &[TileKey],
    watched: &BTreeSet<TileKey>,
    focused: Option<&TileKey>,
) -> StreamPartition {
    if let Some(f) = focused {
        let main = tiles.iter().filter(|t| *t == f).cloned().collect();
        let strip = tiles.iter().filter(|t| *t != f).cloned().collect();
        return StreamPartition { main, strip };
    }

    let main: Vec<TileKey> = tiles
        .iter()
        .filter(|t| watched.contains(*t))
        .cloned()
        .collect();
    if main.is_empty() {
        return StreamPartition {
            main: tiles.to_vec(),
            strip: Vec::new(),
        };
    }
    let strip = tiles
        .iter()
        .filter(|t| !watched.contains(*t))
        .cloned()
        .collect();
    StreamPartition { main, strip }
}

/// Places `count` uniform 16:9 tiles inside a `width` × `height` box so every tile fits at the
/// largest possible uniform size, centred on both axes with any partial last row centred beneath
/// the full rows.
pub fn layout_uniform_tiles(width: f32, height: f32, count: usize, gap: f32) -> GridLayout {
    let empty = || GridLayout {
        tile_width: 0.0,
        tile_height: 0.0,
        positions: vec![
            TilePosition {
                left: 0.0,
                top: 0.0
            };
            count
        ],
    };

    if count == 0 || !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return empty();
    }
    let gap = if gap.is_finite() && gap >= 0.0 {
        gap
    } else {
        0.0
    };

    let mut best = 0.0_f64;
    let w_f64 = f64::from(width);
    let h_f64 = f64::from(height);
    let gap_f64 = f64::from(gap);
    let ar = f64::from(TILE_ASPECT_RATIO);

    for cols in 1..=count {
        let rows = count.div_ceil(cols);
        let w_by_width = (w_f64 - (cols - 1) as f64 * gap_f64) / cols as f64;
        let w_by_height = ((h_f64 - (rows - 1) as f64 * gap_f64) / rows as f64) * ar;
        let candidate = w_by_width.min(w_by_height);
        if candidate > best {
            best = candidate;
        }
    }

    let tile_width_f64 = best.floor();
    if tile_width_f64 <= 0.0 {
        return empty();
    }

    let tile_height_f64 = tile_width_f64 / ar;
    let cols_fit = ((w_f64 + gap_f64) / (tile_width_f64 + gap_f64)).floor() as usize;
    let cols = count.min(cols_fit.max(1));
    let rows = count.div_ceil(cols);
    let total_h = rows as f64 * tile_height_f64 + (rows - 1) as f64 * gap_f64;
    let top0 = ((h_f64 - total_h) / 2.0).floor();

    let mut positions = Vec::with_capacity(count);
    for r in 0..rows {
        let in_row = cols.min(count - r * cols);
        let row_w = in_row as f64 * tile_width_f64 + (in_row - 1) as f64 * gap_f64;
        let left0 = ((w_f64 - row_w) / 2.0).floor();
        for c in 0..in_row {
            positions.push(TilePosition {
                left: (left0 + c as f64 * (tile_width_f64 + gap_f64)) as f32,
                top: (top0 + r as f64 * (tile_height_f64 + gap_f64)) as f32,
            });
        }
    }

    GridLayout {
        tile_width: tile_width_f64 as f32,
        tile_height: tile_height_f64 as f32,
        positions,
    }
}

/// Orders tiles with remote tiles before our own, grouping each client's tiles at the position
/// of its first appearance and placing screen shares before cameras.
pub fn sort_tiles(tiles: &[TileKey], self_id: Option<&ClientId>) -> Vec<TileKey> {
    let mut client_order: BTreeMap<&ClientId, usize> = BTreeMap::new();
    for (idx, tile) in tiles.iter().enumerate() {
        client_order.entry(&tile.client).or_insert(idx);
    }

    let mut out = tiles.to_vec();
    out.sort_by_key(|t| {
        let is_self = self_id.is_some_and(|me| me == &t.client);
        let order = client_order.get(&t.client).copied().unwrap_or(usize::MAX);
        let source_rank = match t.source {
            VideoSource::Screen => 0_u8,
            VideoSource::Camera => 1_u8,
        };
        (is_self, order, source_rank)
    });
    out
}

/// Preferred tile to jump to when clicking a client's streaming icon: screen share first, else
/// camera.
pub fn preferred_tile_of(tiles: &[TileKey], client: &ClientId) -> Option<TileKey> {
    tiles
        .iter()
        .find(|t| &t.client == client && t.source == VideoSource::Screen)
        .or_else(|| {
            tiles
                .iter()
                .find(|t| &t.client == client && t.source == VideoSource::Camera)
        })
        .cloned()
}

/// Builds the sorted list of all live tiles in the active call (remote video sources plus our own
/// live screen share and camera).
pub fn collect_call_tiles(
    remote: &[RemoteVideo],
    share: &ShareState,
    camera: &ShareState,
    self_id: Option<&ClientId>,
) -> Vec<TileKey> {
    let mut raw: Vec<TileKey> = remote.iter().map(|rv| rv.tile.clone()).collect();
    if let Some(me) = self_id {
        if matches!(share, ShareState::Live { .. }) {
            let key = TileKey {
                client: me.clone(),
                source: VideoSource::Screen,
            };
            if !raw.contains(&key) {
                raw.push(key);
            }
        }
        if matches!(camera, ShareState::Live { .. }) {
            let key = TileKey {
                client: me.clone(),
                source: VideoSource::Camera,
            };
            if !raw.contains(&key) {
                raw.push(key);
            }
        }
    }
    sort_tiles(&raw, self_id)
}

/// Computes the set of tiles currently watched (remote tiles in `Asked` or `Yes`, plus our own
/// live share/camera tiles whose local preview is enabled).
pub fn watched_tiles(
    remote: &[RemoteVideo],
    share: &ShareState,
    camera: &ShareState,
    self_id: Option<&ClientId>,
    self_preview_enabled: &BTreeMap<VideoSource, bool>,
) -> BTreeSet<TileKey> {
    let mut set = BTreeSet::new();
    for rv in remote {
        if matches!(rv.watch, WatchState::Asked | WatchState::Yes) {
            set.insert(rv.tile.clone());
        }
    }
    if let Some(me) = self_id {
        if matches!(share, ShareState::Live { .. })
            && *self_preview_enabled
                .get(&VideoSource::Screen)
                .unwrap_or(&true)
        {
            set.insert(TileKey {
                client: me.clone(),
                source: VideoSource::Screen,
            });
        }
        if matches!(camera, ShareState::Live { .. })
            && *self_preview_enabled
                .get(&VideoSource::Camera)
                .unwrap_or(&true)
        {
            set.insert(TileKey {
                client: me.clone(),
                source: VideoSource::Camera,
            });
        }
    }
    set
}

/// Computes the `ViewRole` assignment for every visible watched (or previewed) tile.
///
/// Any tile not returned is implicitly `ViewRole::Hidden`.
pub fn compute_view_roles(
    stage_visible: bool,
    partition: &StreamPartition,
    focused: Option<&TileKey>,
    strip_collapsed: bool,
    watched: &BTreeSet<TileKey>,
) -> Vec<(TileKey, ViewRole)> {
    if !stage_visible {
        return Vec::new();
    }

    let mut roles = Vec::new();
    for tile in &partition.main {
        if !watched.contains(tile) {
            continue;
        }
        let role = if focused.is_some_and(|f| f == tile) {
            ViewRole::Focused
        } else {
            ViewRole::Grid
        };
        roles.push((tile.clone(), role));
    }

    if !strip_collapsed {
        for tile in &partition.strip {
            if !watched.contains(tile) {
                continue;
            }
            roles.push((tile.clone(), ViewRole::Thumbnail));
        }
    }

    roles
}

/// Computes the visual state for a remote tile.
pub fn remote_tile_visual_state(
    rv: &RemoteVideo,
    video_off: bool,
    has_picture_size: bool,
    loading_since: Option<Instant>,
    now: Instant,
) -> TileVisualState {
    if video_off {
        return TileVisualState::VideoOff;
    }
    match &rv.watch {
        WatchState::No => TileVisualState::Unwatched,
        WatchState::Refused(reason) => TileVisualState::Refused(reason.clone()),
        WatchState::Failed(reason) => TileVisualState::Failed(reason.clone()),
        WatchState::Asked => {
            let show_loading = loading_since
                .is_some_and(|started| now.saturating_duration_since(started) >= LOADING_DELAY);
            TileVisualState::Waiting { show_loading }
        }
        WatchState::Yes => {
            if rv.paused {
                TileVisualState::Paused
            } else if rv.sink.is_some() && has_picture_size {
                TileVisualState::Playing
            } else {
                let show_loading = loading_since
                    .is_some_and(|started| now.saturating_duration_since(started) >= LOADING_DELAY);
                TileVisualState::Waiting { show_loading }
            }
        }
    }
}
