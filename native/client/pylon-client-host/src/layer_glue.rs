// What stands between a GPUI window and the video layer under it: the window's handles the layer is
// opened with, the layer's output for the call, the active layer handle shared across recoveries,
// and the see-through holes in the interface that the layer's pictures show through.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{Arc, Mutex},
};

use gpui::{Bounds, IntoElement, Pixels, Window, canvas, fill, point, prelude::*, px, rgba, size};
use pylon_call_core::{
    CustomVideoOutput, DecodeAdapter, GpuDevice, VideoDevice, VideoOutputBuilder,
};
use pylon_video_layer::{
    LogicalRect, Part, ScaleFit, TileId, TilePlacement, VideoLayerConfig, VideoLayerHandle,
    fit_logical_contain, fit_logical_part,
};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

/// GPUI's native window and display handles, for opening the video layer on another thread.
#[derive(Clone, Copy)]
pub struct WindowHandles {
    pub window: RawWindowHandle,
    pub display: RawDisplayHandle,
}

// SAFETY: they are only passed on to `VideoLayerHandle::open`, which uses them from whichever
// thread calls it: libwayland's display and proxies are thread-safe with an event queue of our
// own, and DirectComposition takes a window of any thread of the process.
unsafe impl Send for WindowHandles {}
unsafe impl Sync for WindowHandles {}

impl WindowHandles {
    pub fn of(window: &Window) -> Self {
        Self {
            window: HasWindowHandle::window_handle(window)
                .expect("window handle")
                .as_raw(),
            display: HasDisplayHandle::display_handle(window)
                .expect("display handle")
                .as_raw(),
        }
    }

    /// # Safety
    /// The window must stay alive until this returned and the layer it opened was shut down.
    pub unsafe fn open_layer(self, cfg: VideoLayerConfig) -> Result<VideoLayerHandle, String> {
        // SAFETY: the caller keeps the window alive.
        unsafe { VideoLayerHandle::open(self.window, self.display, cfg) }
            .map_err(|err| err.to_string())
    }
}

/// The call's video output on `layer`.
pub fn output_on(layer: VideoLayerHandle) -> CustomVideoOutput {
    CustomVideoOutput {
        output: Box::new(layer.make_output()),
        device: layer.gpu_device(),
        layout: layer.surface_layout(),
        on_feedback: Some(Box::new(move |feedback| layer.set_feedback(feedback))),
    }
}

/// The video layer in use, or none while a lost one is being replaced: what the interface puts in
/// is what the call's thread takes its video output from.
pub struct CurrentLayer<L>(Arc<Mutex<Option<L>>>);

impl<L> Clone for CurrentLayer<L> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<L: Clone> CurrentLayer<L> {
    pub fn new(layer: Option<L>) -> Self {
        Self(Arc::new(Mutex::new(layer)))
    }

    pub fn get(&self) -> Option<L> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, layer: Option<L>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = layer;
    }
}

/// Gives the call core `output_of` the layer in use each time it asks.
pub fn video_output_builder<L: Clone + Send + 'static>(
    current: CurrentLayer<L>,
    output_of: impl Fn(L) -> CustomVideoOutput + Send + 'static,
) -> VideoOutputBuilder {
    Box::new(move |_probe: &_, _adapter: &_| {
        current
            .get()
            .map(&output_of)
            .ok_or_else(|| "there is no video layer".to_string())
    })
}

/// Installs `layer` as the current video layer before running `notify_restart` so the output
/// builder serves the replacement layer as soon as the call restarts video.
pub fn use_for_call<L: Clone>(current: &CurrentLayer<L>, layer: L, notify_restart: impl FnOnce()) {
    current.set(Some(layer));
    notify_restart();
}

/// What the call is told that a layer with `device`, opened for `adapter`, shows video from.
pub fn video_device(device: Option<&GpuDevice>, adapter: DecodeAdapter) -> VideoDevice {
    match device {
        Some(device) if !device.is_cpu_only() => VideoDevice::Adapter(adapter),
        _ => VideoDevice::SoftwareOnly,
    }
}

/// The see-through holes in the window's background, where the video layer under it shows.
pub type Holes = BTreeMap<TileId, Bounds<Pixels>>;

/// Takes out the holes of tiles that are not laid out in the frame being drawn, gone ones
/// included. The tiles that are put theirs in as they are measured.
pub fn keep_holes_of(holes: &mut Holes, laid_out: &[TileId]) {
    holes.retain(|tile, _| laid_out.contains(tile));
}

/// The hole of a tile that is laid out: it fills its parent, puts the tile there in the layer
/// with the requested `fit` (`Contain` for main/grid tiles, `Cover` for thumbnails), notes its
/// place in `holes`, and paints black where the picture does not reach.
pub fn hole_element(
    tile_id: TileId,
    z_order: i32,
    fit: ScaleFit,
    layer: Option<VideoLayerHandle>,
    holes: Rc<RefCell<Holes>>,
) -> impl IntoElement {
    hole_element_of_part(tile_id, z_order, fit, Part::WHOLE, layer, holes)
}

/// Video layer operations required to place a tile hole and commit deferred changes after paint.
pub trait HoleLayer {
    fn place(&self, tile: TileId, placement: TilePlacement);
    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)>;
    fn commit_deferred(&self);
}

impl HoleLayer for VideoLayerHandle {
    fn place(&self, tile: TileId, placement: TilePlacement) {
        VideoLayerHandle::place(self, tile, placement);
    }

    fn tile_content_size(&self, tile: TileId) -> Option<(u32, u32)> {
        VideoLayerHandle::tile_content_size(self, tile)
    }

    fn commit_deferred(&self) {
        VideoLayerHandle::commit_deferred(self);
    }
}

/// `hole_element` of a tile that shows `part` of itself, as large as the whole would be.
pub fn hole_element_of_part(
    tile_id: TileId,
    z_order: i32,
    fit: ScaleFit,
    part: Part,
    layer: Option<VideoLayerHandle>,
    holes: Rc<RefCell<Holes>>,
) -> impl IntoElement {
    hole_element_of_part_with(tile_id, z_order, fit, part, layer, holes)
}

/// `hole_element_of_part` generic over `HoleLayer` so tests can verify placement and deferred
/// commit scheduling without opening a platform video layer.
pub fn hole_element_of_part_with<L: HoleLayer + Clone + 'static>(
    tile_id: TileId,
    z_order: i32,
    fit: ScaleFit,
    part: Part,
    layer: Option<L>,
    holes: Rc<RefCell<Holes>>,
) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            holes.borrow_mut().insert(tile_id, bounds);
            bounds
        },
        move |_, bounds, window, cx| {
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
                // Flush deferred placements even when a view-local redraw skips `RootView`.
                let commit_layer = layer.clone();
                cx.defer(move |_| {
                    commit_layer.commit_deferred();
                });
            }
            // Only a picture the layer shows leaves a part of the tile unpainted.
            let content = layer.as_ref().and_then(|l| l.tile_content_size(tile_id));
            for band in tile_bands(bounds, content, scale, fit, part) {
                window.paint_quad(fill(band, rgba(0x000000ff)));
            }
        },
    )
    .absolute()
    .left(px(0.0))
    .top(px(0.0))
    .size_full()
}

/// What of a tile's `bounds` is to be painted black when it shows `part` of itself: where its
/// picture is not, and all of it while there is none or it is outside the part.
pub fn tile_bands(
    bounds: Bounds<Pixels>,
    content: Option<(u32, u32)>,
    scale: f32,
    fit: ScaleFit,
    part: Part,
) -> Vec<Bounds<Pixels>> {
    let zoomed = content.filter(|&(w, h)| w > 0 && h > 0 && part != Part::WHOLE);
    let Some(content) = zoomed else {
        return tile_letterbox_bands_for_fit(bounds, content, scale, fit);
    };
    let rect = LogicalRect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    };
    let picture = fit_logical_part(rect, content, scale, fit, part).map(|seen| Bounds {
        origin: point(px(seen.x), px(seen.y)),
        size: size(px(seen.width), px(seen.height)),
    });
    complement_rects(bounds, picture.as_slice())
}

/// Computes opaque black bands around a tile hole for either `Contain` or `Cover` scaling.
///
/// Until the first frame arrives (`content` is `None` or zero-sized), the entire tile is filled
/// black so nothing bleeds through. Once frames arrive, `Cover` fills the entire hole with zero
/// bands, while `Contain` paints letterbox/pillarbox margins.
pub fn tile_letterbox_bands_for_fit(
    bounds: Bounds<Pixels>,
    content: Option<(u32, u32)>,
    scale: f32,
    fit: ScaleFit,
) -> Vec<Bounds<Pixels>> {
    let Some((cw, ch)) = content.filter(|&(w, h)| w > 0 && h > 0) else {
        return vec![bounds];
    };
    if fit == ScaleFit::Cover {
        return Vec::new();
    }
    tile_letterbox_bands(bounds, Some((cw, ch)), scale)
}

pub fn tile_letterbox_bands(
    bounds: Bounds<Pixels>,
    content: Option<(u32, u32)>,
    scale: f32,
) -> Vec<Bounds<Pixels>> {
    let Some((cw, ch)) = content.filter(|&(w, h)| w > 0 && h > 0) else {
        return vec![bounds];
    };
    let rect = LogicalRect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    };
    let fitted = fit_logical_contain(rect, (cw, ch), scale);
    let fitted_bounds = Bounds {
        origin: point(px(fitted.x), px(fitted.y)),
        size: size(px(fitted.width), px(fitted.height)),
    };
    complement_rects(bounds, &[fitted_bounds])
}

/// Computes opaque fill rectangles covering `area` minus transparent video `holes`.
pub fn complement_rects(area: Bounds<Pixels>, holes: &[Bounds<Pixels>]) -> Vec<Bounds<Pixels>> {
    let (ax0, ay0) = (f32::from(area.origin.x), f32::from(area.origin.y));
    let (ax1, ay1) = (
        ax0 + f32::from(area.size.width),
        ay0 + f32::from(area.size.height),
    );
    let rects: Vec<(f32, f32, f32, f32)> = holes
        .iter()
        .map(|h| {
            let (x0, y0) = (f32::from(h.origin.x), f32::from(h.origin.y));
            (
                x0.max(ax0),
                y0.max(ay0),
                (x0 + f32::from(h.size.width)).min(ax1),
                (y0 + f32::from(h.size.height)).min(ay1),
            )
        })
        .filter(|r| r.0 < r.2 && r.1 < r.3)
        .collect();
    let mut ys = vec![ay0, ay1];
    for r in &rects {
        ys.push(r.1);
        ys.push(r.3);
    }
    ys.sort_by(f32::total_cmp);
    ys.dedup();
    let mut out = Vec::new();
    for band in ys.windows(2) {
        let (y0, y1) = (band[0], band[1]);
        let mut covered: Vec<(f32, f32)> = rects
            .iter()
            .filter(|r| r.1 <= y0 && r.3 >= y1)
            .map(|r| (r.0, r.2))
            .collect();
        covered.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut x = ax0;
        for (c0, c1) in covered {
            if c0 > x {
                out.push(Bounds {
                    origin: point(px(x), px(y0)),
                    size: size(px(c0 - x), px(y1 - y0)),
                });
            }
            x = x.max(c1);
        }
        if x < ax1 {
            out.push(Bounds {
                origin: point(px(x), px(y0)),
                size: size(px(ax1 - x), px(y1 - y0)),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use pylon_call_core::{
        CallCommand, DecodeProbe, DecodedFrame, FrameOutput, SinkId, SurfaceLayout,
    };
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    fn square(at: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(at), px(at)),
            size: size(px(50.0), px(50.0)),
        }
    }

    #[test]
    fn a_tile_that_is_there_and_not_laid_out_has_no_hole() {
        let mut holes = Holes::from([(TileId(1), square(0.0)), (TileId(2), square(60.0))]);
        keep_holes_of(&mut holes, &[TileId(2)]);
        assert_eq!(holes, Holes::from([(TileId(2), square(60.0))]));
    }

    #[test]
    fn complement_rects_punches_single_hole_into_four_bands() {
        let area = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1000.0), px(600.0)),
        };
        let hole = Bounds {
            origin: point(px(100.0), px(50.0)),
            size: size(px(800.0), px(500.0)),
        };
        let rects = complement_rects(area, &[hole]);
        assert_eq!(rects.len(), 4);
        let total_area: f32 = rects
            .iter()
            .map(|r| f32::from(r.size.width) * f32::from(r.size.height))
            .sum();
        assert!((total_area - (1000.0 * 600.0 - 800.0 * 500.0)).abs() < 1e-3);
    }

    #[test]
    fn tile_letterbox_bands_fill_full_tile_until_first_frame_and_margins_after() {
        let tile = Bounds {
            origin: point(px(10.0), px(54.0)),
            size: size(px(1260.0), px(656.0)),
        };
        // No frame yet -> entire tile is opaque black.
        assert_eq!(tile_letterbox_bands(tile, None, 1.0), vec![tile]);

        // 16:9 video in wider tile -> left and right pillarbox bands only.
        let bands = tile_letterbox_bands(tile, Some((1920, 1080)), 1.0);
        assert_eq!(bands.len(), 2);
        let band_area: f32 = bands
            .iter()
            .map(|b| f32::from(b.size.width) * f32::from(b.size.height))
            .sum();
        let expected_video_w = (656.0_f64 * 16.0 / 9.0).round() as f32;
        assert!((band_area - (1260.0 - expected_video_w) * 656.0).abs() < 1.0);

        // 16:9 video in taller tile -> top and bottom letterbox bands only.
        let tall = Bounds {
            origin: point(px(10.0), px(54.0)),
            size: size(px(640.0), px(720.0)),
        };
        let tall_bands = tile_letterbox_bands(tall, Some((1920, 1080)), 1.0);
        assert_eq!(tall_bands.len(), 2);
        let tall_area: f32 = tall_bands
            .iter()
            .map(|b| f32::from(b.size.width) * f32::from(b.size.height))
            .sum();
        assert!((tall_area - 640.0 * (720.0 - 360.0)).abs() < 1.0);

        // Exact 16:9 tile -> zero letterbox bands.
        let exact = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(720.0)),
        };
        assert!(tile_letterbox_bands(exact, Some((1920, 1080)), 1.0).is_empty());
    }

    #[test]
    fn cover_fit_fills_entire_tile_once_first_frame_arrives() {
        let thumb = Bounds {
            origin: point(px(16.0), px(400.0)),
            size: size(px(200.0), px(112.0)),
        };
        // No picture yet -> whole thumbnail is painted opaque black.
        assert_eq!(
            tile_letterbox_bands_for_fit(thumb, None, 1.0, ScaleFit::Cover),
            vec![thumb]
        );
        // Any non-zero frame size with Cover leaves zero letterbox bands.
        assert!(
            tile_letterbox_bands_for_fit(thumb, Some((1280, 960)), 1.0, ScaleFit::Cover).is_empty()
        );
        assert!(
            tile_letterbox_bands_for_fit(thumb, Some((1080, 1920)), 1.5, ScaleFit::Cover)
                .is_empty()
        );
    }

    #[test]
    fn a_tile_shown_whole_has_the_bands_of_its_fit_and_a_part_of_it_those_the_picture_leaves() {
        let tile = Bounds {
            origin: point(px(10.0), px(54.0)),
            size: size(px(1200.0), px(600.0)),
        };
        let content = Some((600, 600));
        for fit in [ScaleFit::Contain, ScaleFit::Cover] {
            for content in [None, content, Some((1920, 1080))] {
                assert_eq!(
                    tile_bands(tile, content, 1.25, fit, Part::WHOLE),
                    tile_letterbox_bands_for_fit(tile, content, 1.25, fit)
                );
            }
        }
        let quarter = |x, y| Part {
            x,
            y,
            w: 0.25,
            h: 0.25,
        };
        let bands = |part| tile_bands(tile, content, 1.0, ScaleFit::Contain, part);
        // The picture is 300 to 900 of the 1200: a quarter in its middle shows nothing else.
        assert!(bands(quarter(0.375, 0.3)).is_empty());
        // A quarter over its left edge, half of it beside the picture.
        let left = Bounds {
            origin: tile.origin,
            size: size(px(600.0), px(600.0)),
        };
        assert_eq!(bands(quarter(0.125, 0.0)), vec![left]);
        // And one wholly beside it.
        assert_eq!(bands(quarter(0.0, 0.5)), vec![tile]);
    }

    /// An output of `layer`, told by its layout.
    fn output_of(layer: SurfaceLayout) -> CustomVideoOutput {
        struct Nothing;
        impl FrameOutput<DecodedFrame> for Nothing {
            fn present(&mut self, _frame: pylon_media::video::present::PresentedFrame) {}
            fn sink_removed(&mut self, _sink: SinkId) {}
        }
        CustomVideoOutput {
            output: Box::new(Nothing),
            device: None,
            layout: layer,
            on_feedback: None,
        }
    }

    #[test]
    fn after_a_recovery_the_call_is_told_and_gets_the_output_of_the_new_layer() {
        let (first, second) = (SurfaceLayout::Linear, SurfaceLayout::DriverDefault);
        let current = CurrentLayer::new(Some(first));
        let mut builder = video_output_builder(current.clone(), output_of);
        let mut ask = || {
            let probe = DecodeProbe {
                decode: Vec::new(),
                surfaces: true,
            };
            builder(&probe, &DecodeAdapter::System).map(|output| output.layout)
        };
        assert_eq!(ask(), Ok(first));

        let (commands, mut told) = unbounded_channel();
        use_for_call(&current, second, || {
            let _ = commands.send(CallCommand::RestartVideo);
        });
        assert_eq!(ask(), Ok(second));
        assert!(matches!(told.try_recv(), Ok(CallCommand::RestartVideo)));

        // While a lost layer has no successor there is no output, rather than a dead one.
        current.set(None);
        assert!(ask().is_err());
    }

    #[test]
    fn a_layer_without_a_gpu_has_video_decoded_in_software() {
        let adapter = || DecodeAdapter::Named("/dev/dri/renderD129".into());
        let cpu = GpuDevice::software_only();
        assert_eq!(
            video_device(Some(&cpu), adapter()),
            VideoDevice::SoftwareOnly
        );
        assert_eq!(video_device(None, adapter()), VideoDevice::SoftwareOnly);
    }
}
