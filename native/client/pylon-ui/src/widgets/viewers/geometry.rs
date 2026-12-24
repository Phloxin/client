//! Where pictures go: the box of an inline one, the fit in the viewer, zooming and panning.

use gpui::{Bounds, Pixels, Point, Size, point, px, size};

/// The largest box of a picture in the chat, its frame included.
pub const INLINE_MAX_WIDTH: f32 = 380.0;
pub const INLINE_MAX_HEIGHT: f32 = 260.0;

const MIN_ZOOM: f32 = 1.0;
/// How far the viewer zooms in, from the fitted picture.
pub const MAX_ZOOM: f32 = 8.0;
/// The share by which one pixel of wheel travel zooms.
const ZOOM_PER_PIXEL: f32 = 0.0015;

/// The size of a picture within `room`, its proportions kept. A picture is never enlarged.
pub(super) fn fit(picture: Size<f32>, room: Size<f32>) -> Size<f32> {
    if picture.width <= 0.0 || picture.height <= 0.0 {
        return size(0.0, 0.0);
    }
    let scale = (room.width / picture.width)
        .min(room.height / picture.height)
        .clamp(0.0, 1.0);
    size(picture.width * scale, picture.height * scale)
}

/// The box a picture of `pixels` takes in the chat, its frame of one pixel included. Before the size is
/// known it is the largest box, so that a picture can only take room away when it arrives.
pub fn inline_box(pixels: Option<(u32, u32)>) -> Size<Pixels> {
    let Some((width, height)) = pixels.filter(|(width, height)| *width > 0 && *height > 0) else {
        return size(px(INLINE_MAX_WIDTH), px(INLINE_MAX_HEIGHT));
    };
    let inner = fit(
        size(width as f32, height as f32),
        size(INLINE_MAX_WIDTH - 2.0, INLINE_MAX_HEIGHT - 2.0),
    );
    // A sliver of a picture keeps at least one pixel inside its frame.
    size(
        px(inner.width.max(1.0) + 2.0),
        px(inner.height.max(1.0) + 2.0),
    )
}

/// The factor by which `travel` pixels of wheel zoom; away from the user zooms in. Travel one way and
/// back again ends at the zoom it began with.
pub(super) fn wheel_factor(travel: f32) -> f32 {
    (travel * ZOOM_PER_PIXEL).exp()
}

/// How the fitted picture is enlarged and moved: `offset` is from the middle of the stage to the middle
/// of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ZoomPan {
    pub scale: f32,
    pub offset: Point<f32>,
}

impl Default for ZoomPan {
    fn default() -> Self {
        Self {
            scale: MIN_ZOOM,
            offset: point(0.0, 0.0),
        }
    }
}

impl ZoomPan {
    pub fn is_at_rest(&self) -> bool {
        *self == Self::default()
    }

    /// How far the picture may be moved either way: it always covers the place it has unzoomed. So
    /// every corner can be brought into view, and none can be pushed further in than it stands at rest.
    pub fn reach(scale: f32, fitted: Size<f32>) -> Point<f32> {
        let share = (scale - MIN_ZOOM).max(0.0) / 2.0;
        point(fitted.width * share, fitted.height * share)
    }

    /// Zooms by `factor`, keeping what is under `pointer` there. `pointer` is measured from the middle
    /// of the stage.
    pub fn zoomed(self, factor: f32, pointer: Point<f32>, fitted: Size<f32>) -> Self {
        let scale = (self.scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = scale / self.scale;
        let kept = |offset: f32, pointer: f32| pointer - (pointer - offset) * ratio;
        Self {
            scale,
            offset: point(
                kept(self.offset.x, pointer.x),
                kept(self.offset.y, pointer.y),
            ),
        }
        .within_reach(fitted)
    }

    pub fn moved_to(self, offset: Point<f32>, fitted: Size<f32>) -> Self {
        Self { offset, ..self }.within_reach(fitted)
    }

    pub fn within_reach(self, fitted: Size<f32>) -> Self {
        let reach = Self::reach(self.scale, fitted);
        let held = |offset: f32, reach: f32| offset.clamp(-reach, reach);
        Self {
            offset: point(held(self.offset.x, reach.x), held(self.offset.y, reach.y)),
            ..self
        }
    }

    /// Where the picture is drawn on a stage whose middle is at `middle`.
    pub fn picture(self, middle: Point<Pixels>, fitted: Size<f32>) -> Bounds<Pixels> {
        let drawn = size(
            px(fitted.width * self.scale),
            px(fitted.height * self.scale),
        );
        Bounds::new(
            point(
                middle.x + px(self.offset.x) - drawn.width / 2.0,
                middle.y + px(self.offset.y) - drawn.height / 2.0,
            ),
            drawn,
        )
    }
}
