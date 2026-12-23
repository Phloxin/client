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

/// Placement of a tile reported by GPUI's paint callback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TilePlacement {
    pub rect: LogicalRect,
    pub scale: f32,
    pub visible: bool,
    pub z_order: i32,
    pub fit: ScaleFit,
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

/// Validates and clamps a source crop strictly inside `(coded_width, coded_height)` so Wayland
/// `wp_viewport.set_source` and D3D11 source rects never receive out-of-bounds or zero dimensions.
pub fn clamp_source_crop(
    crop: SourceCrop,
    coded_width: u32,
    coded_height: u32,
) -> Option<SourceCrop> {
    if coded_width == 0 || coded_height == 0 {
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
    LogicalRect {
        x: dst.x as f32 / scale,
        y: dst.y as f32 / scale,
        width: dst.width as f32 / scale,
        height: dst.height as f32 / scale,
    }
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
    // An edge on a whole pixel but for the rounding of `f32` is on it.
    const ROUNDING: f32 = 1.0 / 256.0;
    let (x, y) = (hole.x + inset.0, hole.y + inset.1);
    let x0 = (x + ROUNDING).floor() as i32 - underlap_logical;
    let y0 = (y + ROUNDING).floor() as i32 - underlap_logical;
    let x1 = (x + hole.width - ROUNDING).ceil() as i32 + underlap_logical;
    let y1 = (y + hole.height - ROUNDING).ceil() as i32 + underlap_logical;
    let destination = PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0),
        height: (y1 - y0).max(0),
    };
    let (_, crop) = fit_picture(destination, visible, fit);
    (destination, crop)
}

/// Returns true when moving from `prev` to `next` shrinks either dimension of a visible tile.
pub fn is_shrink(prev: Option<PhysicalRect>, next: PhysicalRect) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    next.width < prev.width || next.height < prev.height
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
    fn shrink_detection_distinguishes_grow_move_and_shrink() {
        let base = PhysicalRect {
            x: 10,
            y: 10,
            width: 800,
            height: 600,
        };
        assert!(!is_shrink(None, base));
        assert!(!is_shrink(
            Some(base),
            PhysicalRect {
                x: 50,
                y: 30,
                width: 800,
                height: 600
            }
        ));
        assert!(!is_shrink(
            Some(base),
            PhysicalRect {
                x: 10,
                y: 10,
                width: 900,
                height: 700
            }
        ));
        assert!(is_shrink(
            Some(base),
            PhysicalRect {
                x: 10,
                y: 10,
                width: 799,
                height: 600
            }
        ));
        assert!(is_shrink(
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
}
