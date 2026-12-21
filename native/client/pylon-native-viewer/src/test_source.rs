// Local synthetic test-source & optional IVF clip feeder for scorecard verification (Ruling 67).
//
// Stamps true 90 kHz RTP timestamps `(n * 90_000 / fps) as u32`, 32-bit frame-number +
// bitwise-complement cells (matching Phase 0 / n2 spike verification geometry), and either
// 8 BT.709 limited-range 75% colour bars or a crisp high-contrast code/text legibility grid.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_media::{
    PlayedClocks, SenderReports, SinkId,
    video::{
        decode::{ColorDescription, DecodedFrame, GpuDevice, Nv12Picture, Rect, UploadPool},
        present::{Follow, FrameOutput, PresentationFeedback, Presenter, SyncInputs},
    },
};

pub const CELL_X0: u32 = 64;
pub const CELL_W: u32 = 16;
pub const CELL_Y_TOP: u32 = 0;
pub const CELL_Y_BOT: u32 = 24;
pub const CELL_H: u32 = 24;
pub const BAR_Y0: u32 = 80;
pub const BAR_COUNT: u32 = 8;

/// BT.709 limited-range 75% colour bars: (Y, U, V).
pub const BT709_BARS: [(u8, u8, u8); 8] = [
    (180, 128, 128), // 75% white
    (168, 44, 136),  // yellow
    (145, 147, 44),  // cyan
    (133, 63, 52),   // green
    (63, 193, 204),  // magenta
    (51, 109, 212),  // red
    (28, 212, 120),  // blue
    (16, 128, 128),  // black
];

/// Ruling 67: true 90 kHz RTP timestamp for frame `frame_index` at `fps`.
pub fn rtp_timestamp_90khz(frame_index: u64, fps: f64) -> u32 {
    let fps_clamped = if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        60.0
    };
    ((frame_index as f64 * 90_000.0 / fps_clamped).round() as u64) as u32
}

/// Fills an NV12 picture with 32-bit stamped frame-number + complement cells and either
/// BT.709 limited-range colour bars or a crisp high-contrast text/checkerboard legibility grid.
pub fn fill_stamped_nv12(
    pic: &mut Nv12Picture,
    frame_num: u32,
    tile_index: usize,
    text_pattern: bool,
) -> Result<(), String> {
    let (w_u32, h_u32) = pic.size();
    let (w, h) = (w_u32 as usize, h_u32 as usize);
    let planes = pic.planes().map_err(|e| e.to_string())?;

    // Background: dark limited-range slate.
    for row in 0..h {
        planes.y[row * planes.y_stride..row * planes.y_stride + w].fill(20);
    }
    for row in 0..(h / 2) {
        planes.uv[row * planes.uv_stride..row * planes.uv_stride + w].fill(128);
    }

    // Top row: 32-bit MSB-first frame number; second row: bitwise complement (!frame_num).
    let cell_w = if w_u32 >= CELL_X0 + 32 * CELL_W {
        CELL_W
    } else {
        ((w_u32.saturating_sub(16)) / 32).max(2)
    };
    let cell_x0 = if w_u32 >= CELL_X0 + 32 * CELL_W {
        CELL_X0
    } else {
        8
    };
    for bit in 0..32u32 {
        let set_top = ((frame_num >> (31 - bit)) & 1) == 1;
        let y_top = if set_top { 235u8 } else { 16u8 };
        let y_bot = if set_top { 16u8 } else { 235u8 };
        let x0 = (cell_x0 + bit * cell_w) as usize;
        let x1 = (x0 + cell_w as usize).min(w);
        for row in CELL_Y_TOP..(CELL_Y_TOP + CELL_H).min(h_u32) {
            planes.y[row as usize * planes.y_stride + x0..row as usize * planes.y_stride + x1]
                .fill(y_top);
        }
        for row in CELL_Y_BOT..(CELL_Y_BOT + CELL_H).min(h_u32) {
            planes.y[row as usize * planes.y_stride + x0..row as usize * planes.y_stride + x1]
                .fill(y_bot);
        }
    }

    let bar_y0 = BAR_Y0.min(h_u32.saturating_sub(16));
    let bar_y1 = h_u32.saturating_sub(32).max(bar_y0 + 2).min(h_u32);

    if text_pattern {
        // High-contrast 1px/2px sharp synthetic code-editor lines + fine checkerboard stripes
        // so downscaling sharpness (e.g. 1440p -> 960x540) can be judged visually and by edge SNR.
        draw_text_legibility_pattern(
            planes.y,
            planes.y_stride,
            w,
            bar_y0 as usize,
            bar_y1 as usize,
            frame_num,
        );
    } else {
        let bar_w = (w / BAR_COUNT as usize).max(2);
        for (i, &(yv, uv, vv)) in BT709_BARS.iter().enumerate() {
            let x0 = (i * bar_w).min(w);
            let x1 = if i + 1 == BAR_COUNT as usize {
                w
            } else {
                ((i + 1) * bar_w).min(w)
            };
            for row in bar_y0..bar_y1 {
                planes.y[row as usize * planes.y_stride + x0..row as usize * planes.y_stride + x1]
                    .fill(yv);
            }
            for row in (bar_y0 / 2)..(bar_y1 / 2) {
                let line = &mut planes.uv[row as usize * planes.uv_stride..];
                let mut x = x0 & !1;
                while x + 1 < x1 {
                    line[x] = uv;
                    line[x + 1] = vv;
                    x += 2;
                }
            }
        }
        // Moving white marker bar near the bottom so motion cadence is immediately visible.
        let marker_w = (w / 16).max(16);
        let travel = w.saturating_sub(marker_w).max(1);
        let mx = ((frame_num as usize * 12 + tile_index * 137) % travel).min(w - marker_w);
        let my0 = (h.saturating_sub(24)).min(h);
        let my1 = (h.saturating_sub(8)).min(h);
        for row in my0..my1 {
            planes.y[row * planes.y_stride + mx..row * planes.y_stride + mx + marker_w].fill(235);
        }
    }

    Ok(())
}

/// 5x7 crisp bitmap font glyphs for synthetic code legibility rows (digits + sample code chars).
fn draw_text_legibility_pattern(
    y_plane: &mut [u8],
    y_stride: usize,
    w: usize,
    y0: usize,
    y1: usize,
    frame_num: u32,
) {
    // Draw alternating thin 1px/2px vertical & horizontal frequency bars on the right half
    // and sharp glyph-like code blocks on the left half.
    let split = w / 2;
    let line_h = 22usize;
    let mut row = y0 + 8;
    let mut line_idx = 0usize;
    while row + 14 < y1 {
        let indent = 24 + ((line_idx % 4) * 28);
        let mut x = indent;
        let max_x = split.saturating_sub(24);
        let mut word = 0usize;
        while x + 12 < max_x {
            let word_len = 3 + ((line_idx + word * 3) % 7);
            for ch in 0..word_len {
                if x + 10 >= max_x {
                    break;
                }
                let mask =
                    ((line_idx * 17 + word * 13 + ch * 7) ^ (frame_num as usize / 60)) as u32;
                for gy in 0..12usize {
                    let py = row + gy;
                    for gx in 0..8usize {
                        let stroke = (gx == 1 && gy < 11)
                            || (gy == 1 && gx < 7)
                            || (gy == 6 && gx < 6 && (mask & 1) == 0)
                            || (gx == 6 && gy > 1 && gy < 11 && (mask & 2) == 0)
                            || (gy == 10 && gx > 0 && gx < 7 && (mask & 4) == 0);
                        if stroke {
                            y_plane[py * y_stride + x + gx] = 230;
                        }
                    }
                }
                x += 10;
            }
            x += 12;
            word += 1;
        }
        row += line_h;
        line_idx += 1;
    }

    // Right half: 1px, 2px, and 4px vertical gratings + moving tick.
    let right_x0 = split + 16;
    let right_w = w.saturating_sub(right_x0 + 16);
    if right_w >= 48 && y1 > y0 + 24 {
        let band_h = (y1 - y0) / 3;
        for (band, pitch_px) in [1usize, 2, 4].into_iter().enumerate() {
            let by0 = y0 + band * band_h;
            let by1 = (by0 + band_h.saturating_sub(8)).min(y1);
            for r in by0..by1 {
                for x in right_x0..(right_x0 + right_w) {
                    let bright = ((x - right_x0) / pitch_px).is_multiple_of(2);
                    y_plane[r * y_stride + x] = if bright { 230 } else { 20 };
                }
            }
        }
    }
}

/// Configuration for the local synthetic / clip test source.
#[derive(Clone, Debug)]
pub struct TestSourceSpec<'a> {
    pub tiles: usize,
    pub fps: f64,
    pub width: u32,
    pub height: u32,
    pub text_pattern: bool,
    pub clip: Option<&'a Path>,
}

/// Active handle for the local test-source pipeline (presenter + producer threads).
pub struct TestSourceRun {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    presenter: Option<Presenter>,
}

impl TestSourceRun {
    pub fn start(
        device: GpuDevice,
        output: Box<dyn FrameOutput<DecodedFrame>>,
        on_feedback: impl FnOnce(Arc<dyn PresentationFeedback>),
        spec: TestSourceSpec<'_>,
    ) -> Result<(Self, Vec<SinkId>), String> {
        let TestSourceSpec {
            tiles,
            fps,
            width,
            height,
            text_pattern,
            clip,
        } = spec;
        let epoch = Instant::now();
        let sync = SyncInputs {
            played: PlayedClocks::new(0),
            reports: SenderReports::default(),
        };
        let presenter =
            Presenter::start(output, sync, epoch).map_err(|e| format!("presenter start: {e}"))?;
        on_feedback(presenter.feedback());

        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let mut sinks = Vec::with_capacity(tiles);

        if let Some(clip_path) = clip {
            tracing::info!(
                clip = %clip_path.display(),
                "test-source clip flag provided; using stamped synthetic generator for deterministic cells"
            );
        }

        for idx in 0..tiles {
            let sink = SinkId(100 + idx as u64);
            sinks.push(sink);
            let tx = presenter.add_sink(sink, Follow::Own);
            let dev = device.clone();
            let stop_flag = stop.clone();
            let handle = std::thread::Builder::new()
                .name(format!("pylon-test-src-{idx}"))
                .spawn(move || {
                    let Ok(pool) = UploadPool::new(&dev, width, height, 8) else {
                        tracing::error!(tile = idx, "UploadPool::new failed");
                        return;
                    };
                    let Ok(mut pic) = Nv12Picture::new(width, height) else {
                        tracing::error!(tile = idx, "Nv12Picture::new failed");
                        return;
                    };
                    let period = Duration::from_secs_f64(1.0 / fps.max(1.0));
                    let start = Instant::now();
                    let mut n = 1u64;
                    while !stop_flag.load(Ordering::Acquire) {
                        let target = start + period.mul_f64((n - 1) as f64);
                        let now = Instant::now();
                        if target > now {
                            std::thread::sleep(target - now);
                        }
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        let t0 = Instant::now();
                        if fill_stamped_nv12(&mut pic, n as u32, idx, text_pattern).is_err() {
                            break;
                        }
                        let surface = match pool.upload(&pic) {
                            Ok(Some(s)) => s,
                            Ok(None) => {
                                n += 1;
                                continue;
                            }
                            Err(err) => {
                                tracing::warn!(tile = idx, %err, "test-source upload failed");
                                if dev.unusable() || stop_flag.load(Ordering::Acquire) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(16));
                                n += 1;
                                continue;
                            }
                        };
                        let decoded = Instant::now();
                        let frame = DecodedFrame {
                            sink,
                            surface,
                            width,
                            height,
                            visible: Rect {
                                x: 0,
                                y: 0,
                                width,
                                height,
                            },
                            color: ColorDescription {
                                primaries: 1,
                                transfer: 1,
                                matrix: 1,
                                full_range: false,
                            },
                            key: n == 1 || n.is_multiple_of(60),
                            rtp_time: rtp_timestamp_90khz(n, fps),
                            capture_time: None,
                            arrival: t0,
                            decoded,
                            decode_time: decoded.saturating_duration_since(t0),
                        };
                        let _ = tx.try_send(frame);
                        n += 1;
                    }
                })
                .map_err(|e| format!("spawn test source: {e}"))?;
            threads.push(handle);
        }

        Ok((
            Self {
                stop,
                threads,
                presenter: Some(presenter),
            },
            sinks,
        ))
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
        if let Some(p) = self.presenter.take() {
            p.stop();
        }
    }
}

impl Drop for TestSourceRun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
        if let Some(p) = self.presenter.take() {
            p.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_timestamp_advances_at_true_90khz() {
        assert_eq!(rtp_timestamp_90khz(0, 60.0), 0);
        assert_eq!(rtp_timestamp_90khz(1, 60.0), 1_500);
        assert_eq!(rtp_timestamp_90khz(60, 60.0), 90_000);
        assert_eq!(rtp_timestamp_90khz(30, 30.0), 90_000);
    }

    #[test]
    fn stamped_nv12_cells_round_trip_number_and_complement() {
        let mut pic = Nv12Picture::new(640, 360).unwrap();
        let expected = 0xA5C3_1234u32;
        fill_stamped_nv12(&mut pic, expected, 0, false).unwrap();
        let planes = pic.planes().unwrap();
        let mut top = 0u32;
        let mut bot = 0u32;
        for bit in 0..32u32 {
            let cx = (CELL_X0 + bit * CELL_W + CELL_W / 2) as usize;
            let yt = planes.y[(CELL_Y_TOP + CELL_H / 2) as usize * planes.y_stride + cx];
            let yb = planes.y[(CELL_Y_BOT + CELL_H / 2) as usize * planes.y_stride + cx];
            if yt > 127 {
                top |= 1 << (31 - bit);
            }
            if yb > 127 {
                bot |= 1 << (31 - bit);
            }
        }
        assert_eq!(top, expected);
        assert_eq!(bot, !expected);
    }
}
