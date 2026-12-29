use pylon_video_output::Rect;

/// Identifier of one video tile managed by the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId(pub u64);

/// How a video picture fits inside its tile hole when aspect ratios differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScaleFit {
    /// Preserve full picture inside the tile hole (letterbox or pillarbox).
    #[default]
    Contain,
    /// Fill the entire tile hole, cropping the excess symmetrically.
    Cover,
}

/// Rectangle in logical UI pixels relative to the window's client area.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Rectangle in integer physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The part of a tile that is shown, spread over all of the tile: 0 to 1 of its width and height, the
/// black edges beside its picture included.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Part {
    pub const WHOLE: Part = Part {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    /// The smallest part, as a share of the tile's width and height.
    const SMALLEST: f32 = 1.0 / 64.0;

    /// This part moved and sized to lie inside the tile and to have a size; all of the tile when it
    /// is none at all.
    fn kept_inside(self) -> Part {
        if ![self.x, self.y, self.w, self.h]
            .iter()
            .all(|side| side.is_finite())
        {
            return Part::WHOLE;
        }
        let (w, h) = (
            self.w.clamp(Self::SMALLEST, 1.0),
            self.h.clamp(Self::SMALLEST, 1.0),
        );
        Part {
            x: self.x.clamp(0.0, 1.0 - w),
            y: self.y.clamp(0.0, 1.0 - h),
            w,
            h,
        }
    }
}

impl Default for Part {
    fn default() -> Self {
        Self::WHOLE
    }
}

/// Placement of a tile reported by GPUI's paint callback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TilePlacement {
    pub rect: LogicalRect,
    pub scale: f32,
    pub visible: bool,
    pub z_order: i32,
    pub fit: ScaleFit,
    /// What of the tile is shown in `rect`, larger than it is when it is not the whole.
    pub part: Part,
}

/// Source crop rectangle in floating-point pixel coordinates inside the coded surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceCrop {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Snaps a logical rectangle's four edges to integer physical pixels so fractional display scales
/// (1.25x, 1.5x, 1.75x) never leave a 1-pixel rounding gap at tile borders.
pub fn snap_physical(rect: LogicalRect, scale: f32) -> PhysicalRect {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let x0 = (rect.x * scale).round() as i32;
    let y0 = (rect.y * scale).round() as i32;
    let x1 = ((rect.x + rect.width) * scale).round() as i32;
    let y1 = ((rect.y + rect.height) * scale).round() as i32;
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0),
        height: (y1 - y0).max(0),
    }
}

/// `snap_physical` in logical pixels.
fn snap_logical(rect: LogicalRect, scale: f32) -> LogicalRect {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let snapped = snap_physical(rect, scale);
    LogicalRect {
        x: snapped.x as f32 / scale,
        y: snapped.y as f32 / scale,
        width: snapped.width as f32 / scale,
        height: snapped.height as f32 / scale,
    }
}

/// Computes destination rectangle (in the same coordinate units as `container`) and source crop
/// rectangle (in source pixels within `visible`) for `Contain` or `Cover`.
pub fn fit_picture(
    container: PhysicalRect,
    visible: Rect,
    fit: ScaleFit,
) -> (PhysicalRect, SourceCrop) {
    let full_src = SourceCrop {
        x: visible.x as f64,
        y: visible.y as f64,
        width: visible.width as f64,
        height: visible.height as f64,
    };
    if container.width <= 0 || container.height <= 0 || visible.width == 0 || visible.height == 0 {
        return (container, full_src);
    }

    let cw = container.width as f64;
    let ch = container.height as f64;
    let sw = visible.width as f64;
    let sh = visible.height as f64;
    let container_aspect = cw / ch;
    let src_aspect = sw / sh;

    match fit {
        ScaleFit::Contain => {
            let (dw, dh) = if src_aspect > container_aspect {
                (cw, (cw / src_aspect).round().clamp(1.0, ch))
            } else {
                ((ch * src_aspect).round().clamp(1.0, cw), ch)
            };
            let dw_i = dw as i32;
            let dh_i = dh as i32;
            let dx = container.x + (container.width - dw_i) / 2;
            let dy = container.y + (container.height - dh_i) / 2;
            (
                PhysicalRect {
                    x: dx,
                    y: dy,
                    width: dw_i,
                    height: dh_i,
                },
                full_src,
            )
        }
        ScaleFit::Cover => {
            if src_aspect > container_aspect {
                let crop_w = (sh * container_aspect).clamp(1.0, sw);
                let crop_x = visible.x as f64 + (sw - crop_w) * 0.5;
                (
                    container,
                    SourceCrop {
                        x: crop_x,
                        y: visible.y as f64,
                        width: crop_w,
                        height: sh,
                    },
                )
            } else {
                let crop_h = (sw / container_aspect).clamp(1.0, sh);
                let crop_y = visible.y as f64 + (sh - crop_h) * 0.5;
                (
                    container,
                    SourceCrop {
                        x: visible.x as f64,
                        y: crop_y,
                        width: sw,
                        height: crop_h,
                    },
                )
            }
        }
    }
}

/// One side of a picture of which a part of the tile is shown, by its start and length.
struct Side {
    /// Of the tile, in pixels of the screen.
    tile: (i32, i32),
    /// Of the picture when all of the tile is shown.
    whole: (i32, i32),
    /// Of what is shown of the picture then, in its own pixels.
    crop: (f64, f64),
    /// Of the part, 0 to 1 of the tile.
    part: (f32, f32),
}

/// What is left of a `Side`.
struct Cut {
    shown: (i32, i32),
    crop: (f64, f64),
    /// False when nothing of the picture is in the part, only the black edge beside it: `shown` is
    /// then a pixel at the edge the picture is behind.
    seen: bool,
}

impl Side {
    fn cut(self) -> Cut {
        let (start, length) = (f64::from(self.tile.0), f64::from(self.tile.1));
        let end = start + length;
        let larger = 1.0 / f64::from(self.part.1);
        // The whole picture as large as it is now, much of it outside the tile.
        let from =
            start + (f64::from(self.whole.0) - start - f64::from(self.part.0) * length) * larger;
        let across = f64::from(self.whole.1) * larger;
        let (first, last) = (from.max(start).round(), (from + across).min(end).round());
        let seen = last > first;
        let first = first.clamp(start, end - 1.0);
        let last = last.clamp(first + 1.0, end);

        let (crop_start, crop_length) = self.crop;
        let crop_end = crop_start + crop_length;
        let least = crop_length.min(1.0);
        let at = |pixel: f64| crop_start + (pixel - from) / across * crop_length;
        let crop_first = at(first).clamp(crop_start, crop_end - least);
        let crop_last = at(last).clamp(crop_first + least, crop_end);
        Cut {
            shown: (first as i32, (last - first) as i32),
            crop: (crop_first, crop_last - crop_first),
            seen,
        }
    }
}

/// `fit_picture` when only `part` of the container is shown, as large as the container. The source
/// lies inside `visible` and is never empty; the last value is false when the picture is outside
/// the part.
fn cut_picture(
    container: PhysicalRect,
    visible: Rect,
    fit: ScaleFit,
    part: Part,
) -> (PhysicalRect, SourceCrop, bool) {
    let (dst, crop) = fit_picture(container, visible, fit);
    let part = part.kept_inside();
    let empty =
        container.width <= 0 || container.height <= 0 || visible.width == 0 || visible.height == 0;
    if part == Part::WHOLE || empty {
        return (dst, crop, true);
    }
    let across = Side {
        tile: (container.x, container.width),
        whole: (dst.x, dst.width),
        crop: (crop.x, crop.width),
        part: (part.x, part.w),
    }
    .cut();
    let down = Side {
        tile: (container.y, container.height),
        whole: (dst.y, dst.height),
        crop: (crop.y, crop.height),
        part: (part.y, part.h),
    }
    .cut();
    (
        PhysicalRect {
            x: across.shown.0,
            y: down.shown.0,
            width: across.shown.1,
            height: down.shown.1,
        },
        SourceCrop {
            x: across.crop.0,
            y: down.crop.0,
            width: across.crop.1,
            height: down.crop.1,
        },
        across.seen && down.seen,
    )
}

/// `fit_picture` when only `part` of the container is shown, as large as the container: exactly the
/// same for `Part::WHOLE`. The source lies inside `visible` and is never empty.
pub fn fit_part(
    container: PhysicalRect,
    visible: Rect,
    fit: ScaleFit,
    part: Part,
) -> (PhysicalRect, SourceCrop) {
    let (dst, crop, _) = cut_picture(container, visible, fit, part);
    (dst, crop)
}

/// Exclusive upper bound for dimensions representable in Wayland signed 24.8 fixed-point.
const WL_FIXED_MAX_INT: u32 = 1 << 23;
const WL_FIXED_SCALE: f64 = 256.0;

/// Validates and clamps a source crop strictly inside `(coded_width, coded_height)` so Wayland
/// `wp_viewport.set_source` and D3D11 source rects never receive out-of-bounds, zero, or
/// signed 24.8 fixed-point overflowing dimensions.
pub fn clamp_source_crop(
    crop: SourceCrop,
    coded_width: u32,
    coded_height: u32,
) -> Option<SourceCrop> {
    if coded_width == 0
        || coded_height == 0
        || coded_width >= WL_FIXED_MAX_INT
        || coded_height >= WL_FIXED_MAX_INT
    {
        return None;
    }
    let max_w = coded_width as f64;
    let max_h = coded_height as f64;
    if !crop.x.is_finite()
        || !crop.y.is_finite()
        || !crop.width.is_finite()
        || !crop.height.is_finite()
    {
        return None;
    }
    let x = crop.x.clamp(0.0, (max_w - 1.0).max(0.0));
    let y = crop.y.clamp(0.0, (max_h - 1.0).max(0.0));
    let w = crop.width.min(max_w - x);
    let h = crop.height.min(max_h - y);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let x_fixed = (x * WL_FIXED_SCALE) as i32;
    let y_fixed = (y * WL_FIXED_SCALE) as i32;
    let w_fixed = (w * WL_FIXED_SCALE) as i32;
    let h_fixed = (h * WL_FIXED_SCALE) as i32;
    if x_fixed < 0 || y_fixed < 0 || w_fixed <= 0 || h_fixed <= 0 {
        return None;
    }
    if x_fixed.checked_add(w_fixed).is_none() || y_fixed.checked_add(h_fixed).is_none() {
        return None;
    }
    Some(SourceCrop {
        x,
        y,
        width: w,
        height: h,
    })
}

/// Computes the fitted logical rectangle for `ScaleFit::Contain` snapped to the exact physical
/// pixel rectangle that the video layer uses, so opaque black letterbox/pillarbox bands align
/// seamlessly with the video surface at fractional display scales (1.25x, 1.5x, 1.75x).
pub fn fit_logical_contain(container: LogicalRect, content: (u32, u32), scale: f32) -> LogicalRect {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let phys_container = snap_physical(container, scale);
    let visible = Rect {
        x: 0,
        y: 0,
        width: content.0,
        height: content.1,
    };
    let (dst, _) = fit_picture(phys_container, visible, ScaleFit::Contain);
    logical(dst, scale)
}

fn logical(rect: PhysicalRect, scale: f32) -> LogicalRect {
    LogicalRect {
        x: rect.x as f32 / scale,
        y: rect.y as f32 / scale,
        width: rect.width as f32 / scale,
        height: rect.height as f32 / scale,
    }
}

/// Where the picture of a tile is that shows `part` of itself, snapped to the pixels the video layer
/// uses, as `fit_logical_contain` is for a whole one. None when nothing of the picture is in the
/// part.
pub fn fit_logical_part(
    container: LogicalRect,
    content: (u32, u32),
    scale: f32,
    fit: ScaleFit,
    part: Part,
) -> Option<LogicalRect> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let visible = Rect {
        x: 0,
        y: 0,
        width: content.0,
        height: content.1,
    };
    let (dst, _, seen) = cut_picture(snap_physical(container, scale), visible, fit, part);
    seen.then(|| logical(dst, scale))
}

/// Where the picture of a Wayland tile goes: the rectangle, in whole logical pixels of the window's
/// surface, that its subsurface is both placed at and scaled to, and the part of the picture shown.
///
/// It is the hole the interface leaves for the picture (`fit_logical_contain`; all of the tile for
/// `Cover`), its edges moved outward to whole pixels and `underlap_logical` further, under the
/// opaque edges around it: so nothing of the hole is left uncovered at a fractional scale.
pub fn video_destination(
    tile: LogicalRect,
    scale: f32,
    inset: (f32, f32),
    visible: Rect,
    fit: ScaleFit,
    underlap_logical: i32,
) -> (PhysicalRect, SourceCrop) {
    let hole = match fit {
        ScaleFit::Contain => fit_logical_contain(tile, (visible.width, visible.height), scale),
        ScaleFit::Cover => snap_logical(tile, scale),
    };
    let destination = over_hole(hole, inset, underlap_logical);
    let (_, crop) = fit_picture(destination, visible, fit);
    (destination, crop)
}

/// `video_destination` of a tile that shows `part` of itself: exactly the same for `Part::WHOLE`.
pub fn video_destination_of_part(
    tile: LogicalRect,
    scale: f32,
    inset: (f32, f32),
    visible: Rect,
    fit: ScaleFit,
    underlap_logical: i32,
    part: Part,
) -> (PhysicalRect, SourceCrop) {
    if part.kept_inside() == Part::WHOLE {
        return video_destination(tile, scale, inset, visible, fit, underlap_logical);
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let (dst, crop) = fit_part(snap_physical(tile, scale), visible, fit, part);
    let destination = over_hole(logical(dst, scale), inset, underlap_logical);
    (destination, crop)
}

/// The hole moved by `inset`, its edges outward to whole pixels and `underlap_logical` further.
fn over_hole(hole: LogicalRect, inset: (f32, f32), underlap_logical: i32) -> PhysicalRect {
    // An edge on a whole pixel but for the rounding of `f32` is on it.
    const ROUNDING: f32 = 1.0 / 256.0;
    let (x, y) = (hole.x + inset.0, hole.y + inset.1);
    let x0 = ((x + ROUNDING).floor() as i32 - underlap_logical).max(0);
    let y0 = ((y + ROUNDING).floor() as i32 - underlap_logical).max(0);
    let x1 = (x + hole.width - ROUNDING).ceil() as i32 + underlap_logical;
    let y1 = (y + hole.height - ROUNDING).ceil() as i32 + underlap_logical;
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0),
        height: (y1 - y0).max(0),
    }
}

/// Even-aligned NV12 copy region and swap-chain dimensions for a coded surface and visible rect.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Nv12CopyLayout {
    pub src_left: u32,
    pub src_top: u32,
    pub src_right: u32,
    pub src_bottom: u32,
    pub chain_size: (u32, u32),
    pub visible_in_chain: Rect,
}

/// Computes the even-aligned Tier 1 NV12 copy box, swap-chain size, and chain-local visible rect.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn nv12_copy_layout(vis: Rect, coded_w: u32, coded_h: u32) -> Option<Nv12CopyLayout> {
    if coded_w == 0
        || coded_h == 0
        || vis.width == 0
        || vis.height == 0
        || vis.x >= coded_w
        || vis.y >= coded_h
    {
        return None;
    }
    let vis_w = vis.width.min(coded_w - vis.x);
    let vis_h = vis.height.min(coded_h - vis.y);
    let src_left = vis.x & !1;
    let src_top = vis.y & !1;
    let vis_right = vis.x.saturating_add(vis_w);
    let vis_bottom = vis.y.saturating_add(vis_h);
    let src_right = (vis_right.saturating_add(1) & !1).min(coded_w);
    let src_bottom = (vis_bottom.saturating_add(1) & !1).min(coded_h);
    let copy_w = src_right.saturating_sub(src_left);
    let copy_h = src_bottom.saturating_sub(src_top);
    if copy_w == 0 || copy_h == 0 {
        return None;
    }
    let chain_w = copy_w.saturating_add(1) & !1;
    let chain_h = copy_h.saturating_add(1) & !1;
    Some(Nv12CopyLayout {
        src_left,
        src_top,
        src_right,
        src_bottom,
        chain_size: (chain_w, chain_h),
        visible_in_chain: Rect {
            x: vis.x - src_left,
            y: vis.y - src_top,
            width: vis_w,
            height: vis_h,
        },
    })
}

/// Normalized UV crop, luma/chroma texel-center clamps, and horizontal `LEFT` chroma siting shift
/// for the Tier 3 HLSL NV12-to-BGRA conversion shader.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HlslUvParams {
    pub uv_rect: [f32; 4],
    pub y_clamp: [f32; 4],
    pub uv_clamp: [f32; 4],
    pub chroma_shift_x: f32,
}

/// Computes Tier 3 HLSL UV sampling bounds for `vis` inside an NV12 texture of `tex_size`.
///
/// Shifts horizontal chroma sampling by `+0.5 / tex_width` to match DXGI `LEFT` chroma siting
/// (where chroma texel `c` at `(2c + 1) / tex_width` is co-sited with luma column `2c` at
/// `(2c + 0.5) / tex_width`) and clamps both luma and chroma coordinates strictly to visible texel
/// centers so linear filtering never bleeds padding rows or columns.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn hlsl_uv_params(vis: Rect, tex_size: (u32, u32)) -> Option<HlslUvParams> {
    let (tex_w, tex_h) = tex_size;
    if tex_w == 0
        || tex_h == 0
        || vis.width == 0
        || vis.height == 0
        || vis.x >= tex_w
        || vis.y >= tex_h
    {
        return None;
    }
    let vis_w = vis.width.min(tex_w - vis.x);
    let vis_h = vis.height.min(tex_h - vis.y);
    let tw = tex_w as f32;
    let th = tex_h as f32;
    let vx = vis.x as f32;
    let vy = vis.y as f32;
    let vw = vis_w as f32;
    let vh = vis_h as f32;

    let uv_rect = [vx / tw, vy / th, vw / tw, vh / th];

    let y_min_x = (vx + 0.5) / tw;
    let y_min_y = (vy + 0.5) / th;
    let y_max_x = ((vx + vw - 0.5) / tw).max(y_min_x);
    let y_max_y = ((vy + vh - 0.5) / th).max(y_min_y);

    let max_chroma_x = (tw - 1.0).max(0.0);
    let max_chroma_y = (th - 1.0).max(0.0);
    let uv_min_x = (vx + 1.0).min(max_chroma_x) / tw;
    let uv_min_y = (vy + 1.0).min(max_chroma_y) / th;
    let uv_max_x = ((vx + vw - 1.0) / tw).max(uv_min_x);
    let uv_max_y = ((vy + vh - 1.0) / th).max(uv_min_y);

    Some(HlslUvParams {
        uv_rect,
        y_clamp: [y_min_x, y_min_y, y_max_x, y_max_y],
        uv_clamp: [uv_min_x, uv_min_y, uv_max_x, uv_max_y],
        chroma_shift_x: 0.5 / tw,
    })
}

/// Returns true when a visible tile that goes from `prev` to `next` leaves a part of `prev`
/// uncovered.
pub fn uncovers(prev: Option<PhysicalRect>, next: PhysicalRect) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    next.x > prev.x
        || next.y > prev.y
        || next.x + next.width < prev.x + prev.width
        || next.y + next.height < prev.y + prev.height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_physical_snaps_edges_at_fractional_scales() {
        let rect = LogicalRect {
            x: 216.0,
            y: 64.0,
            width: 1032.0,
            height: 624.0,
        };
        assert_eq!(
            snap_physical(rect, 1.25),
            PhysicalRect {
                x: 270,
                y: 80,
                width: 1290,
                height: 780
            }
        );
        let frac = LogicalRect {
            x: 10.3,
            y: 20.3,
            width: 100.4,
            height: 50.4,
        };
        let p = snap_physical(frac, 1.5);
        assert_eq!(p.x, (10.3_f32 * 1.5).round() as i32);
        assert_eq!(p.x + p.width, (110.7_f32 * 1.5).round() as i32);
        assert_eq!(p.y + p.height, (70.7_f32 * 1.5).round() as i32);
    }

    #[test]
    fn fit_picture_contain_letterboxes_and_pillarboxes_centered() {
        let visible = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        // Tall container -> letterbox top/bottom.
        let (dst, src) = fit_picture(
            PhysicalRect {
                x: 10,
                y: 20,
                width: 800,
                height: 800,
            },
            visible,
            ScaleFit::Contain,
        );
        assert_eq!(dst.x, 10);
        assert_eq!(dst.width, 800);
        assert_eq!(dst.height, 450);
        assert_eq!(dst.y, 20 + (800 - 450) / 2);
        assert_eq!(src.width, 1920.0);
        assert_eq!(src.height, 1080.0);

        // Wide container -> pillarbox left/right.
        let (dst, _) = fit_picture(
            PhysicalRect {
                x: 0,
                y: 0,
                width: 1600,
                height: 450,
            },
            visible,
            ScaleFit::Contain,
        );
        assert_eq!(dst.width, 800);
        assert_eq!(dst.height, 450);
        assert_eq!(dst.x, 400);
        assert_eq!(dst.y, 0);
    }

    #[test]
    fn fit_picture_cover_crops_symmetrically() {
        let visible = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let container = PhysicalRect {
            x: 0,
            y: 0,
            width: 500,
            height: 500,
        };
        let (dst, src) = fit_picture(container, visible, ScaleFit::Cover);
        assert_eq!(dst, container);
        assert!((src.height - 1080.0).abs() < 1e-6);
        assert!((src.width - 1080.0).abs() < 1e-6);
        assert!((src.x - 420.0).abs() < 1e-6);
        assert_eq!(src.y, 0.0);
    }

    #[test]
    fn clamp_source_crop_rejects_empty_and_clamps_to_coded_bounds() {
        assert!(
            clamp_source_crop(
                SourceCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0
                },
                0,
                100
            )
            .is_none()
        );
        let clamped = clamp_source_crop(
            SourceCrop {
                x: -5.0,
                y: 2.0,
                width: 2000.0,
                height: 1090.0,
            },
            1920,
            1088,
        )
        .unwrap();
        assert_eq!(clamped.x, 0.0);
        assert_eq!(clamped.y, 2.0);
        assert_eq!(clamped.width, 1920.0);
        assert_eq!(clamped.height, 1086.0);
    }

    #[test]
    fn a_tile_uncovers_a_part_of_its_place_when_it_moves_or_shrinks_but_not_when_it_grows() {
        let base = PhysicalRect {
            x: 10,
            y: 10,
            width: 800,
            height: 600,
        };
        assert!(!uncovers(None, base));
        assert!(uncovers(
            Some(base),
            PhysicalRect {
                x: 50,
                y: 30,
                width: 800,
                height: 600
            }
        ));
        assert!(!uncovers(
            Some(base),
            PhysicalRect {
                x: 10,
                y: 10,
                width: 900,
                height: 700
            }
        ));
        // Larger, but not over all of where it was.
        assert!(uncovers(
            Some(base),
            PhysicalRect {
                x: 10,
                y: 40,
                width: 900,
                height: 700
            }
        ));
        assert!(uncovers(
            Some(base),
            PhysicalRect {
                x: 10,
                y: 10,
                width: 799,
                height: 600
            }
        ));
        assert!(uncovers(
            Some(base),
            PhysicalRect {
                x: 10,
                y: 10,
                width: 800,
                height: 599
            }
        ));
    }

    #[test]
    fn fit_logical_contain_matches_snapped_physical_contain_at_fractional_scale() {
        let wide = LogicalRect {
            x: 10.0,
            y: 54.0,
            width: 1260.0,
            height: 656.0,
        };
        let scale = 1.25;
        let fitted = fit_logical_contain(wide, (1920, 1080), scale);
        let expected_phys = fit_picture(
            snap_physical(wide, scale),
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            ScaleFit::Contain,
        )
        .0;
        assert_eq!(snap_physical(fitted, scale), expected_phys);
        // Wide container must leave symmetric left/right pillarbox margins inside `wide`.
        assert!(fitted.x > wide.x);
        assert!(fitted.x + fitted.width < wide.x + wide.width);
        assert!((fitted.height - wide.height).abs() <= 1.0 / scale);

        // Tall container must leave symmetric top/bottom letterbox margins inside `tall`.
        let tall = LogicalRect {
            x: 10.0,
            y: 54.0,
            width: 500.0,
            height: 800.0,
        };
        let fitted_tall = fit_logical_contain(tall, (1920, 1080), 1.5);
        assert!(fitted_tall.y > tall.y);
        assert!(fitted_tall.y + fitted_tall.height < tall.y + tall.height);
        assert!((fitted_tall.width - tall.width).abs() <= 1.0 / 1.5);
    }

    const SCALES: [f32; 6] = [1.0, 1.25, 1.5, 1.67, 1.75, 2.0];
    const PICTURES: [(u32, u32); 6] = [
        (1920, 1080),
        (1080, 1920),
        (640, 480),
        (3440, 1440),
        (1279, 719),
        (64, 64),
    ];

    /// Tiles of many places and sizes, their edges on whole pixels and between them.
    fn tiles() -> impl Iterator<Item = LogicalRect> {
        (0..40u32).flat_map(|n| {
            (0..40u32).map(move |m| LogicalRect {
                x: 10.0 + n as f32 * 7.31,
                y: 54.0 + m as f32 * 3.17,
                width: 121.0 + n as f32 * 40.0 + (m % 4) as f32 * 0.25,
                height: 91.0 + m as f32 * 23.0 + (n % 5) as f32 * 0.2,
            })
        })
    }

    fn whole(width: u32, height: u32) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    fn holds(outer: PhysicalRect, x: f32, y: f32, width: f32, height: f32) -> bool {
        outer.x as f32 <= x
            && outer.y as f32 <= y
            && (outer.x + outer.width) as f32 >= x + width
            && (outer.y + outer.height) as f32 >= y + height
    }

    #[test]
    fn a_destination_covers_its_hole_and_reaches_past_the_tile_by_the_underlap_at_most() {
        for scale in SCALES {
            for tile in tiles() {
                let all = snap_logical(tile, scale);
                for (w, h) in PICTURES {
                    for (inset, fit) in [
                        ((0.0, 0.0), ScaleFit::Contain),
                        ((12.0, 24.0), ScaleFit::Contain),
                        ((12.0, 24.0), ScaleFit::Cover),
                    ] {
                        let (dst, _) = video_destination(tile, scale, inset, whole(w, h), fit, 1);
                        let hole = match fit {
                            ScaleFit::Contain => fit_logical_contain(tile, (w, h), scale),
                            ScaleFit::Cover => all,
                        };
                        let case = format!("{tile:?} at {scale}, {w}x{h}, {inset:?}: {dst:?}");
                        let (x, y) = (hole.x + inset.0, hole.y + inset.1);
                        assert!(holds(dst, x, y, hole.width, hole.height), "{case}");

                        // The tile outward to whole pixels, and one more.
                        let (x, y) = (all.x + inset.0, all.y + inset.1);
                        let reach = [
                            x - dst.x as f32,
                            y - dst.y as f32,
                            (dst.x + dst.width) as f32 - (x + all.width),
                            (dst.y + dst.height) as f32 - (y + all.height),
                        ];
                        assert!(reach.iter().all(|&r| r < 2.0), "{case} {reach:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_destination_on_whole_pixels_is_moved_by_the_inset_and_reaches_one_pixel_further() {
        let tile = LogicalRect {
            x: 100.0,
            y: 50.0,
            width: 400.0,
            height: 300.0,
        };
        for scale in [1.0, 1.5, 2.0] {
            for fit in [ScaleFit::Contain, ScaleFit::Cover] {
                let (dst, crop) =
                    video_destination(tile, scale, (12.0, 24.0), whole(640, 480), fit, 1);
                let expected = PhysicalRect {
                    x: 111,
                    y: 73,
                    width: 402,
                    height: 302,
                };
                assert_eq!(dst, expected);
                assert!(crop.width > 638.0 && crop.height > 478.0, "{crop:?}");
            }
        }
    }

    #[test]
    fn a_picture_fitted_in_physical_pixels_is_exactly_the_hole_left_for_it() {
        for scale in SCALES {
            for tile in tiles() {
                for (w, h) in PICTURES {
                    let physical = snap_physical(tile, scale);
                    let (dst, _) = fit_picture(physical, whole(w, h), ScaleFit::Contain);
                    let hole = fit_logical_contain(tile, (w, h), scale);
                    assert_eq!(snap_physical(hole, scale), dst, "{tile:?} at {scale}");
                }
            }
        }
    }

    /// Numbers that are the same in every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn between(&mut self, low: f32, high: f32) -> f32 {
            low + (high - low) * (self.below(1 << 20) as f32 / (1 << 20) as f32)
        }
    }

    #[test]
    fn a_tile_shown_whole_is_placed_exactly_as_without_parts() {
        for scale in SCALES {
            for tile in tiles() {
                for (w, h) in PICTURES {
                    for fit in [ScaleFit::Contain, ScaleFit::Cover] {
                        let container = snap_physical(tile, scale);
                        assert_eq!(
                            fit_part(container, whole(w, h), fit, Part::WHOLE),
                            fit_picture(container, whole(w, h), fit)
                        );
                        let inset = (12.0, 24.0);
                        assert_eq!(
                            video_destination_of_part(
                                tile,
                                scale,
                                inset,
                                whole(w, h),
                                fit,
                                1,
                                Part::WHOLE
                            ),
                            video_destination(tile, scale, inset, whole(w, h), fit, 1)
                        );
                    }
                    assert_eq!(
                        fit_logical_part(tile, (w, h), scale, ScaleFit::Contain, Part::WHOLE),
                        Some(fit_logical_contain(tile, (w, h), scale))
                    );
                }
            }
        }
    }

    #[test]
    fn a_part_shows_that_much_of_the_picture_as_large_as_the_tile() {
        let container = PhysicalRect {
            x: 100,
            y: 50,
            width: 1600,
            height: 900,
        };
        let part = Part {
            x: 0.5,
            y: 0.25,
            w: 0.25,
            h: 0.25,
        };
        let (dst, crop) = fit_part(container, whole(1920, 1080), ScaleFit::Contain, part);
        assert_eq!(dst, container);
        let expected = SourceCrop {
            x: 960.0,
            y: 270.0,
            width: 480.0,
            height: 270.0,
        };
        assert_eq!(crop, expected);

        // A picture whose first pixels are not visible.
        let visible = Rect {
            x: 16,
            y: 8,
            width: 1920,
            height: 1080,
        };
        let (_, crop) = fit_part(container, visible, ScaleFit::Contain, part);
        assert_eq!((crop.x, crop.y), (976.0, 278.0));
    }

    #[test]
    fn the_black_edges_beside_a_picture_grow_with_it_and_go_out_of_the_tile() {
        // The picture is 300 to 900 of the 1200.
        let container = PhysicalRect {
            x: 0,
            y: 0,
            width: 1200,
            height: 600,
        };
        let part = |x| Part {
            x,
            y: 0.0,
            w: 0.5,
            h: 0.5,
        };
        let shown = |x| fit_part(container, whole(600, 600), ScaleFit::Contain, part(x));
        let (dst, crop) = shown(0.0);
        assert_eq!((dst.x, dst.width), (600, 600));
        assert_eq!((crop.x, crop.width), (0.0, 300.0));
        let (dst, crop) = shown(0.25);
        assert_eq!((dst.x, dst.width), (0, 1200));
        assert_eq!((crop.x, crop.width), (0.0, 600.0));
        let (dst, crop) = shown(0.5);
        assert_eq!((dst.x, dst.width), (0, 600));
        assert_eq!((crop.x, crop.width), (300.0, 300.0));
    }

    #[test]
    fn a_part_beside_the_picture_leaves_no_hole_and_still_has_a_source() {
        let tile = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 600.0,
        };
        for (x, at) in [(0.0, 1199), (0.875, 0)] {
            let part = Part {
                x,
                y: 0.5,
                w: 0.125,
                h: 0.125,
            };
            let hole = fit_logical_part(tile, (600, 600), 1.0, ScaleFit::Contain, part);
            assert_eq!(hole, None);
            let (dst, crop) = fit_part(
                snap_physical(tile, 1.0),
                whole(600, 600),
                ScaleFit::Contain,
                part,
            );
            assert_eq!((dst.x, dst.width), (at, 1));
            assert!(crop.width >= 1.0, "{crop:?}");
        }
    }

    #[test]
    fn no_zoom_pan_or_size_gives_a_source_outside_its_picture_or_an_empty_one() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let (mut zoom, mut x, mut y) = (1.0_f32, 0.0_f32, 0.0_f32);
        let mut tile = LogicalRect {
            x: 10.0,
            y: 54.0,
            width: 1260.0,
            height: 656.0,
        };
        let mut visible = whole(1920, 1080);
        let mut scale = 1.0;
        let mut zoomed = 0;
        for step in 0..10_000 {
            match rng.below(8) {
                0..=2 => {
                    let by = [1.25, 0.8][rng.below(2) as usize];
                    zoom = (zoom * by).clamp(1.0, 8.0);
                }
                3 | 4 => {
                    // Past the edges too, as a drag asks for.
                    x = rng.between(-0.2, 1.2);
                    y = rng.between(-0.2, 1.2);
                }
                5 => {
                    tile = LogicalRect {
                        x: rng.between(-50.0, 400.0),
                        y: rng.between(-50.0, 400.0),
                        width: rng.between(0.2, 3900.0),
                        height: rng.between(0.2, 2200.0),
                    };
                }
                6 => scale = SCALES[rng.below(6) as usize],
                _ => {
                    visible = Rect {
                        x: rng.below(9) as u32,
                        y: rng.below(9) as u32,
                        width: 1 + rng.below(3840) as u32,
                        height: 1 + rng.below(2160) as u32,
                    };
                }
            }
            let part = Part {
                x,
                y,
                w: 1.0 / zoom,
                h: 1.0 / zoom,
            };
            zoomed += usize::from(part.w < 1.0);
            // A decoder's surface is as large as the picture or larger.
            let coded = (
                visible.x + visible.width + rng.below(17) as u32,
                visible.y + visible.height + rng.below(17) as u32,
            );
            let container = snap_physical(tile, scale);
            for fit in [ScaleFit::Contain, ScaleFit::Cover] {
                let physical = fit_part(container, visible, fit, part);
                let logical =
                    video_destination_of_part(tile, scale, (12.0, 24.0), visible, fit, 1, part);
                for (is_logical, (dst, crop)) in [(false, physical), (true, logical)] {
                    let case = format!("{step}: {tile:?} at {scale}, {visible:?}, {part:?}");
                    if dst.width <= 0 || dst.height <= 0 {
                        let clipped_off_origin = is_logical && {
                            let x_end = (physical.0.x as f32 / scale
                                + 12.0
                                + physical.0.width as f32 / scale)
                                .ceil() as i32
                                + 1;
                            let y_end = (physical.0.y as f32 / scale
                                + 24.0
                                + physical.0.height as f32 / scale)
                                .ceil() as i32
                                + 1;
                            x_end <= 0 || y_end <= 0
                        };
                        assert!(
                            container.width <= 0 || container.height <= 0 || clipped_off_origin,
                            "{case}"
                        );
                        continue;
                    }
                    const ROUNDING: f64 = 1e-6;
                    let (left, top) = (f64::from(visible.x), f64::from(visible.y));
                    assert!(crop.x >= left && crop.y >= top, "{case} {crop:?}");
                    let right = left + f64::from(visible.width) + ROUNDING;
                    let bottom = top + f64::from(visible.height) + ROUNDING;
                    assert!(crop.x + crop.width <= right, "{case} {crop:?}");
                    assert!(crop.y + crop.height <= bottom, "{case} {crop:?}");
                    let least = 1.0 - ROUNDING;
                    assert!(
                        crop.width >= least && crop.height >= least,
                        "{case} {crop:?}"
                    );

                    let kept = clamp_source_crop(crop, coded.0, coded.1).expect(&case);
                    // As the protocol carries it: in 256ths of a pixel, cut off.
                    let sent = |v: f64| (v * 256.0) as i64;
                    assert!(sent(kept.width) > 0 && sent(kept.height) > 0, "{case}");
                    let end = sent(kept.x) + sent(kept.width);
                    assert!(end <= i64::from(coded.0) * 256, "{case} {kept:?}");
                    let end = sent(kept.y) + sent(kept.height);
                    assert!(end <= i64::from(coded.1) * 256, "{case} {kept:?}");
                }
                // What is drawn lies on the tile.
                let (dst, _) = physical;
                if container.width > 0 && container.height > 0 {
                    assert!(dst.x >= container.x && dst.y >= container.y);
                    assert!(dst.x + dst.width <= container.x + container.width);
                    assert!(dst.y + dst.height <= container.y + container.height);
                }
            }
        }
        assert!(zoomed > 5_000, "{zoomed}");
    }

    #[test]
    fn a_part_that_is_none_is_the_whole_and_one_past_an_edge_ends_there() {
        let container = PhysicalRect {
            x: 0,
            y: 0,
            width: 800,
            height: 450,
        };
        let shown = |x, w| {
            let part = Part { x, y: 0.0, w, h: w };
            fit_part(container, whole(1600, 900), ScaleFit::Contain, part)
        };
        assert_eq!(shown(f32::NAN, 0.5), shown(0.0, 1.0));
        assert_eq!(shown(0.0, f32::INFINITY), shown(0.0, 1.0));
        assert_eq!(shown(3.0, 0.5), shown(0.5, 0.5));
        assert_eq!(shown(-1.0, 0.5), shown(0.0, 0.5));
        assert!(shown(0.0, 0.0).1.width > 0.0);
    }

    #[test]
    fn the_hole_of_a_part_is_covered_by_the_destination_of_the_layer() {
        let mut rng = Rng(77);
        for tile in tiles().step_by(7) {
            let scale = SCALES[rng.below(6) as usize];
            let (w, h) = PICTURES[rng.below(6) as usize];
            let size = 1.0 / rng.between(1.0, 8.0);
            let part = Part {
                x: rng.between(0.0, 1.0 - size),
                y: rng.between(0.0, 1.0 - size),
                w: size,
                h: size,
            };
            let hole = fit_logical_part(tile, (w, h), scale, ScaleFit::Contain, part);
            let Some(hole) = hole else { continue };
            let (dst, _) = video_destination_of_part(
                tile,
                scale,
                (0.0, 0.0),
                whole(w, h),
                ScaleFit::Contain,
                1,
                part,
            );
            assert!(
                holds(dst, hole.x, hole.y, hole.width, hole.height),
                "{tile:?} at {scale}, {part:?}: {dst:?} {hole:?}"
            );
            let (physical, _) = fit_part(
                snap_physical(tile, scale),
                whole(w, h),
                ScaleFit::Contain,
                part,
            );
            assert_eq!(snap_physical(hole, scale), physical);
        }
    }

    #[test]
    fn nv12_copy_layout_excludes_padding_rows_and_aligns_odd_visible_offsets() {
        // AV1 1080p in a 1920x1152 coded surface has zero padding rows in the swap chain.
        let vis = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            nv12_copy_layout(vis, 1920, 1152),
            Some(Nv12CopyLayout {
                src_left: 0,
                src_top: 0,
                src_right: 1920,
                src_bottom: 1080,
                chain_size: (1920, 1080),
                visible_in_chain: vis,
            })
        );

        // H.264 1080p in 1920x1088 excludes the 8 padding rows.
        assert_eq!(
            nv12_copy_layout(vis, 1920, 1088).unwrap().chain_size,
            (1920, 1080)
        );

        // 720p visible picture inside a 1920x1088 surface crops tightly to 1280x720.
        let vis_720 = Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        assert_eq!(
            nv12_copy_layout(vis_720, 1920, 1088),
            Some(Nv12CopyLayout {
                src_left: 0,
                src_top: 0,
                src_right: 1280,
                src_bottom: 720,
                chain_size: (1280, 720),
                visible_in_chain: vis_720,
            })
        );

        // Odd origin and dimensions expand outward to even NV12 boundaries and shift visible rect.
        let odd_vis = Rect {
            x: 3,
            y: 5,
            width: 1278,
            height: 718,
        };
        assert_eq!(
            nv12_copy_layout(odd_vis, 1920, 1088),
            Some(Nv12CopyLayout {
                src_left: 2,
                src_top: 4,
                src_right: 1282,
                src_bottom: 724,
                chain_size: (1280, 720),
                visible_in_chain: Rect {
                    x: 1,
                    y: 1,
                    width: 1278,
                    height: 718,
                },
            })
        );

        // Odd coded dimensions clamp the copy box to coded bounds while keeping chain size even.
        let odd_coded = Rect {
            x: 0,
            y: 0,
            width: 101,
            height: 51,
        };
        assert_eq!(
            nv12_copy_layout(odd_coded, 101, 51),
            Some(Nv12CopyLayout {
                src_left: 0,
                src_top: 0,
                src_right: 101,
                src_bottom: 51,
                chain_size: (102, 52),
                visible_in_chain: odd_coded,
            })
        );

        // Out-of-bounds origins are rejected.
        assert_eq!(
            nv12_copy_layout(
                Rect {
                    x: 1920,
                    y: 0,
                    width: 16,
                    height: 16,
                },
                1920,
                1080
            ),
            None
        );
    }

    #[test]
    fn hlsl_uv_params_clamp_inside_visible_texel_centers_and_shift_left_chroma_siting() {
        // Padded 1920x1152 texture with 1920x1080 visible picture: chroma row 540 starts at
        // (2 * 540 + 1) / 1152 = 1081 / 1152; clamping to 1079 / 1152 keeps sampling strictly on
        // visible chroma row 539 with zero bleed from padding row 540.
        let vis = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let p = hlsl_uv_params(vis, (1920, 1152)).unwrap();
        let (tw, th) = (1920.0_f32, 1152.0_f32);
        assert_eq!(p.uv_rect, [0.0, 0.0, 1.0, 1080.0 / th]);
        assert_eq!(p.y_clamp, [0.5 / tw, 0.5 / th, 1919.5 / tw, 1079.5 / th]);
        assert_eq!(p.uv_clamp, [1.0 / tw, 1.0 / th, 1919.0 / tw, 1079.0 / th]);
        assert_eq!(p.chroma_shift_x, 0.5 / tw);

        // At the last visible luma row (1079) and column (1919), shifted and clamped chroma UV
        // lands exactly on chroma sample (959, 539) rather than bleeding into row 540 or col 960.
        let last_u = (1919.5 / tw + p.chroma_shift_x).clamp(p.uv_clamp[0], p.uv_clamp[2]);
        let last_v = (1079.5 / th).clamp(p.uv_clamp[1], p.uv_clamp[3]);
        assert_eq!(last_u, (2.0 * 959.0 + 1.0) / tw);
        assert_eq!(last_v, (2.0 * 539.0 + 1.0) / th);
        assert!(last_v < (2.0 * 540.0 + 1.0) / th);

        // At even luma column 2*c, LEFT siting shift lands on exact chroma sample c center.
        let luma_c0 = 0.5 / tw;
        assert_eq!(
            (luma_c0 + p.chroma_shift_x).clamp(p.uv_clamp[0], p.uv_clamp[2]),
            (2.0 * 0.0 + 1.0) / tw
        );
        // At odd luma column 2*c+1, shifted UV lands halfway between chroma samples c and c+1.
        let luma_c1 = 1.5 / tw;
        assert_eq!(
            (luma_c1 + p.chroma_shift_x).clamp(p.uv_clamp[0], p.uv_clamp[2]),
            0.5 * ((2.0 * 0.0 + 1.0) / tw + (2.0 * 1.0 + 1.0) / tw)
        );

        // 720p visible inside 1920x1088 clamps strictly before chroma col 640 and chroma row 360.
        let vis_720 = Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        let p720 = hlsl_uv_params(vis_720, (1920, 1088)).unwrap();
        assert_eq!(p720.uv_rect, [0.0, 0.0, 1280.0 / 1920.0, 720.0 / 1088.0]);
        assert_eq!(p720.uv_clamp[2], 1279.0 / 1920.0);
        assert_eq!(p720.uv_clamp[3], 719.0 / 1088.0);
        assert!(p720.uv_clamp[2] < 1281.0 / 1920.0);
        assert!(p720.uv_clamp[3] < 721.0 / 1088.0);

        // Tiny visible rects (width/height <= 2) keep min <= max without inversion.
        for size in [(1, 1), (2, 1), (1, 2), (2, 2)] {
            let tiny = hlsl_uv_params(
                Rect {
                    x: 0,
                    y: 0,
                    width: size.0,
                    height: size.1,
                },
                (16, 16),
            )
            .unwrap();
            assert!(tiny.y_clamp[0] <= tiny.y_clamp[2]);
            assert!(tiny.y_clamp[1] <= tiny.y_clamp[3]);
            assert!(tiny.uv_clamp[0] <= tiny.uv_clamp[2]);
            assert!(tiny.uv_clamp[1] <= tiny.uv_clamp[3]);
        }

        // Tiny visible rect at the right/bottom edge stays at a valid chroma texel center.
        let edge = hlsl_uv_params(
            Rect {
                x: 3,
                y: 3,
                width: 1,
                height: 1,
            },
            (4, 4),
        )
        .unwrap();
        assert!(edge.uv_clamp[0] <= 3.0 / 4.0);
        assert!(edge.uv_clamp[1] <= 3.0 / 4.0);
        assert!(edge.uv_clamp[0] <= edge.uv_clamp[2]);
        assert!(edge.uv_clamp[1] <= edge.uv_clamp[3]);
    }

    #[test]
    fn clamp_source_crop_rejects_sub_fixed_point_sizes_and_24_8_overflow_dimensions() {
        // Smaller than 1/256 pixel truncates to 0 in Wayland signed 24.8 fixed-point.
        assert_eq!(
            clamp_source_crop(
                SourceCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0 / 512.0,
                    height: 10.0,
                },
                1920,
                1080,
            ),
            None
        );
        assert_eq!(
            clamp_source_crop(
                SourceCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 0.002,
                },
                1920,
                1080,
            ),
            None
        );
        // Exact smallest positive 24.8 fixed-point value (1/256) is accepted.
        assert!(
            clamp_source_crop(
                SourceCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0 / 256.0,
                    height: 1.0 / 256.0,
                },
                1920,
                1080,
            )
            .is_some()
        );

        // Coded dimensions >= 1 << 23 overflow signed 24.8 fixed-point i32.
        assert_eq!(
            clamp_source_crop(
                SourceCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                },
                1 << 23,
                1080,
            ),
            None
        );
        assert_eq!(
            clamp_source_crop(
                SourceCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                },
                1920,
                1 << 23,
            ),
            None
        );
        // Largest integer strictly below 1 << 23 fits in signed 24.8 fixed-point.
        let max_dim = (1 << 23) - 1;
        let accepted = clamp_source_crop(
            SourceCrop {
                x: 0.0,
                y: 0.0,
                width: max_dim as f64,
                height: 1.0,
            },
            max_dim,
            1080,
        )
        .unwrap();
        assert_eq!(accepted.width, max_dim as f64);
    }

    #[test]
    fn over_hole_clamps_origin_to_window_edge_while_keeping_interior_underlap() {
        let at_origin = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 200.0,
        };
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for fit in [ScaleFit::Contain, ScaleFit::Cover] {
                let (dst, _) =
                    video_destination(at_origin, scale, (0.0, 0.0), whole(640, 480), fit, 1);
                assert!(
                    dst.x >= 0 && dst.y >= 0,
                    "origin tile protruded past window edge at scale {scale} ({fit:?}): {dst:?}"
                );
            }
        }
        // Interior tile still underlaps by 1 logical pixel on all four sides.
        let interior = LogicalRect {
            x: 100.0,
            y: 50.0,
            width: 400.0,
            height: 300.0,
        };
        let (dst, _) = video_destination(
            interior,
            1.0,
            (0.0, 0.0),
            whole(640, 480),
            ScaleFit::Contain,
            1,
        );
        assert_eq!(
            dst,
            PhysicalRect {
                x: 99,
                y: 49,
                width: 402,
                height: 302,
            }
        );
    }
}
