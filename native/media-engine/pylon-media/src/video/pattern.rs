// The test pattern: frames drawn on the CPU as BGRx, on any system. The producer that
// hands them to the encoder is the system's own (`linux/pattern.rs`, `windows/pattern.rs`).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::font;
use crate::{
    Error,
    source::{check_fps, frame_time},
};

/// What both producers take: a frame rate `check_fps` allows and even sides of 16 to 4096.
pub(super) fn check_pattern(width: u32, height: u32, fps: u32) -> Result<(), Error> {
    check_fps(fps)?;
    if !(16..=4096).contains(&width) || !(16..=4096).contains(&height) || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(Error::invalid(format!("pattern size {width}x{height}: even, 16 to 4096")));
    }
    Ok(())
}

/// Seconds between full changes of the picture.
pub(super) const SCENE_SECONDS: u64 = 10;
/// Pixels the stress pattern's field moves each frame.
pub(super) const STEP: usize = 1;

/// The stress pattern's two pictures, BGRx, `width` by `height`, packed.
pub(super) struct Scenes {
    width: usize,
    height: usize,
    pictures: [Vec<u8>; 2],
}

/// A cheap integer hash for the pattern's noise.
fn hash(x: u32, y: u32, seed: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca77) ^ seed.wrapping_mul(0xc2b2_ae3d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h
}

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

impl Scenes {
    pub(super) fn new(width: usize, height: usize) -> Scenes {
        // Colours of the blocks of the first picture and the bands of the second, BGR.
        const BLOCKS: [[i32; 3]; 8] = [
            [200, 60, 40], [40, 180, 60], [40, 60, 200], [30, 200, 220],
            [200, 40, 200], [220, 200, 40], [120, 120, 120], [60, 130, 240],
        ];
        const BANDS: [[i32; 3]; 6] = [[250, 250, 250], [20, 20, 20], [40, 90, 250], [250, 140, 30], [90, 230, 90], [180, 40, 120]];
        let mut first = vec![0u8; width * height * 4];
        let mut second = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) * 4;
                let noise = (hash(x as u32, y as u32, 1) & 0x3f) as i32 - 32;
                // Blocks of 96 pixels with a fine grid every 16 and noise on top.
                let block = BLOCKS[(x / 96 + 3 * (y / 96)) % BLOCKS.len()];
                let grid = if x % 16 == 0 || y % 16 == 0 { -70 } else { 0 };
                for c in 0..3 {
                    first[i + c] = clamp(block[c] + noise + grid);
                }
                first[i + 3] = 255;

                // Diagonal bands with a 4 pixel checker and other noise.
                let noise = (hash(x as u32, y as u32, 2) & 0x3f) as i32 - 32;
                let band = BANDS[((x + 2 * y) / 64) % BANDS.len()];
                let checker = if (x / 4 + y / 4) % 2 == 0 { 30 } else { -30 };
                for c in 0..3 {
                    second[i + c] = clamp(band[c] + noise + checker);
                }
                second[i + 3] = 255;
            }
        }
        Scenes { width, height, pictures: [first, second] }
    }

    /// Copies scene `scene` moved left by `offset` pixels (wrapping) into a picture with `stride`.
    pub(super) fn copy(&self, scene: usize, offset: usize, picture: &mut [u8], stride: usize) {
        let row_bytes = self.width * 4;
        let cut = (offset % self.width) * 4;
        for y in 0..self.height {
            let source = &self.pictures[scene][y * row_bytes..(y + 1) * row_bytes];
            let line = &mut picture[y * stride..y * stride + row_bytes];
            line[..row_bytes - cut].copy_from_slice(&source[cut..]);
            line[row_bytes - cut..].copy_from_slice(&source[..cut]);
        }
    }
}

/// Which picture the pattern shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PatternKind {
    /// What a screen shows: still colour bars with a small moving box, and every 10
    /// seconds a cut to or from a page of text that scrolls slowly after 2 seconds.
    #[default]
    Screen,
    /// The hard one: a field of fine detail and noise moving every frame, a full change
    /// every 10 seconds.
    Stress,
}

/// The side of the moving box and how far it moves each frame.
const BOX: usize = 96;
const BOX_STEP: usize = 16;
/// The text page waits this long after a cut, then scrolls this many lines a frame.
const SCROLL_AFTER_S: u64 = 2;
const SCROLL_STEP: usize = 2;

/// The screen pattern's two pictures: colour bars, and a page of text three screens tall.
pub(super) struct ScreenScenes {
    width: usize,
    height: usize,
    bars: Vec<u8>,
    page: Vec<u8>,
    page_height: usize,
}

/// Words for the page, drawn as lines of code.
const WORDS: [&str; 24] = [
    "let", "frame", "=", "encoder.encode(source,", "bitrate);", "if", "queue", ">", "limit", "{",
    "}", "return", "ok(packet);", "fn", "next_frame(control)", "->", "result", "match", "key",
    "self.meter.record(at,", "bytes);", "for", "row", "in",
];

impl ScreenScenes {
    pub(super) fn new(width: usize, height: usize) -> ScreenScenes {
        // 75 % bars, then a strip of the reverse bars, then the bottom blocks, BGR.
        const TOP: [[u8; 3]; 7] = [
            [191, 191, 191], [0, 191, 191], [191, 191, 0], [0, 191, 0], [191, 0, 191], [0, 0, 191], [191, 0, 0],
        ];
        const BOTTOM: [[u8; 3]; 4] = [[106, 33, 0], [255, 255, 255], [134, 0, 50], [16, 16, 16]];
        let mut bars = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let colour = if y < height * 2 / 3 {
                    TOP[x * 7 / width]
                } else if y < height * 3 / 4 {
                    TOP[6 - x * 7 / width]
                } else {
                    BOTTOM[x * 4 / width]
                };
                let i = (y * width + x) * 4;
                bars[i..i + 3].copy_from_slice(&colour);
                bars[i + 3] = 255;
            }
        }

        // White, a sidebar of coloured entries, lines of text in a few colours.
        const SIDEBAR: [[u8; 4]; 8] = [
            [200, 80, 40, 255], [60, 170, 60, 255], [40, 60, 200, 255], [30, 190, 220, 255],
            [190, 50, 190, 255], [220, 200, 40, 255], [120, 120, 120, 255], [60, 130, 240, 255],
        ];
        const INK: [[u8; 4]; 4] = [[30, 30, 30, 255], [170, 60, 20, 255], [30, 30, 170, 255], [20, 120, 20, 255]];
        let page_height = height * 3;
        let mut page = vec![255u8; width * page_height * 4];
        let stride = width * 4;
        let sidebar = (width / 16).max(8) * 2;
        let entry = (height / 8).max(1);
        for (n, colour) in (0..page_height / entry + 1).map(|n| (n, SIDEBAR[n % SIDEBAR.len()])) {
            font::fill(&mut page, stride, width, page_height, 0, n * entry + 2, sidebar.saturating_sub(4), entry.saturating_sub(4), colour);
        }
        let scale = (height / 540).max(1) * 2;
        let line = 9 * scale;
        let advance = 6 * scale;
        for row in 0..page_height / line {
            let indent = (hash(row as u32, 0, 7) % 4) as usize * 4;
            let count = 3 + (hash(row as u32, 1, 7) % 7) as usize;
            let mut x = sidebar + 2 * advance + indent * advance;
            for w in 0..count {
                let word = WORDS[(hash(row as u32, w as u32, 9) % WORDS.len() as u32) as usize];
                let ink = INK[(hash(row as u32, w as u32, 11) % INK.len() as u32) as usize];
                if x + word.len() * advance >= width {
                    break;
                }
                font::draw(&mut page, stride, width, page_height, x, row * line + scale, scale, word, ink);
                x += (word.len() + 1) * advance;
            }
        }
        ScreenScenes { width, height, bars, page, page_height }
    }

    /// Frame `n` of a segment: the bars with the box at its place, or the page scrolled.
    pub(super) fn draw(&self, text: bool, n: u64, fps: u32, picture: &mut [u8], stride: usize) {
        let row_bytes = self.width * 4;
        if text {
            let wait = SCROLL_AFTER_S * fps as u64;
            let offset = (n.saturating_sub(wait) as usize * SCROLL_STEP) % self.page_height;
            for y in 0..self.height {
                let source = ((y + offset) % self.page_height) * row_bytes;
                picture[y * stride..y * stride + row_bytes].copy_from_slice(&self.page[source..source + row_bytes]);
            }
            return;
        }
        for y in 0..self.height {
            picture[y * stride..y * stride + row_bytes].copy_from_slice(&self.bars[y * row_bytes..(y + 1) * row_bytes]);
        }
        let span = self.width.saturating_sub(BOX).max(1);
        let x = (n as usize * BOX_STEP) % span;
        font::fill(picture, stride, self.width, self.height, x, self.height / 2, BOX, BOX, [255, 255, 255, 255]);
    }
}

/// What a producer draws of its picture for a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Redraw {
    All,
    Flash,
    Nothing,
}

/// The pattern of one size and kind as each system's producer draws it: which scene frame `n`
/// shows, drawn with the overlay into a BGRx picture, and the flash when it is on.
pub(super) struct PatternDrawing {
    width: usize,
    height: usize,
    fps: u32,
    stress: Option<Scenes>,
    screen: Option<ScreenScenes>,
    /// The epoch the flash keeps to, while it is on.
    flash: Option<Instant>,
}

impl PatternDrawing {
    pub(super) fn new(width: usize, height: usize, fps: u32, kind: PatternKind) -> PatternDrawing {
        let (stress, screen) = match kind {
            PatternKind::Stress => (Some(Scenes::new(width, height)), None),
            PatternKind::Screen => (None, Some(ScreenScenes::new(width, height))),
        };
        PatternDrawing { width, height, fps, stress, screen, flash: None }
    }

    /// Turns the flash on, lit from each whole second after `epoch`.
    pub(super) fn flash_from(&mut self, epoch: Instant) {
        self.flash = Some(epoch);
    }

    /// Whether the flash is lit for a frame captured at `at`, `None` while it is off.
    pub(super) fn flash_lit(&self, at: Instant) -> Option<bool> {
        self.flash.map(|epoch| flash_lit(epoch, at))
    }

    pub(super) fn flashing(&self) -> bool {
        self.flash.is_some()
    }

    /// Where the producer's frame clock starts when its first frame is asked for at `now`, as
    /// `(start, first)`: its frame `n` is captured at `frame_time(start, first + n, fps)`. Without
    /// the flash that is `(now, 0)`, a grid of its own. While it flashes it is the epoch's grid,
    /// from the frame due at or after `now`, so the first lit frame of each second is captured on
    /// the whole second, as the tone's pulse starts.
    pub(super) fn frame_clock(&self, now: Instant) -> (Instant, u64) {
        match self.flash {
            None => (now, 0),
            Some(epoch) => {
                let since = now.saturating_duration_since(epoch).as_nanos();
                let first = (since * u128::from(self.fps)).div_ceil(1_000_000_000);
                (epoch, first as u64)
            }
        }
    }

    /// Returns `(frame, at)` for the next frame slot at wall-clock `now`. When on time (earlier
    /// than the following frame's slot), returns `(frame, at)` unchanged. When at least one frame
    /// behind, jumps directly to the current wall-clock slot without going backwards so capture
    /// timestamps and flash timing stay aligned with real time instead of accumulating drift.
    pub(super) fn advance_slot(&self, start: Instant, first: u64, frame: u64, now: Instant) -> (u64, Instant) {
        let at = frame_time(start, first + frame, self.fps);
        let next_slot = frame_time(start, first + frame + 1, self.fps);
        if now >= next_slot {
            let mut current = (now.saturating_duration_since(start).as_nanos() * u128::from(self.fps) / 1_000_000_000) as u64;
            if now >= frame_time(start, current + 1, self.fps) {
                current += 1;
            }
            let next = current.saturating_sub(first).max(frame);
            return (next, frame_time(start, first + next, self.fps));
        }
        (frame, at)
    }

    /// What of the picture to draw for frame `n` captured at `at`, when the picture shows the flash
    /// as `shown` (`flash_lit` of the frame before): all of it for a moving pattern and the first
    /// frame, only the flash's square for a still pattern whose flash changed, else nothing.
    pub(super) fn redraw(&self, still: bool, n: u64, at: Instant, shown: Option<bool>) -> Redraw {
        if !still || n == 0 {
            Redraw::All
        } else if self.flash_lit(at) != shown {
            Redraw::Flash
        } else {
            Redraw::Nothing
        }
    }

    /// Draws frame `n`, captured at `at`, into `picture`, `height` lines of `stride` bytes.
    pub(super) fn draw(&self, n: u64, at: Instant, picture: &mut [u8], stride: usize) {
        let segment_frames = SCENE_SECONDS * self.fps as u64;
        let segment = (n / segment_frames) % 2;
        if let Some(scenes) = &self.stress {
            scenes.copy(segment as usize, n as usize * STEP, picture, stride);
        }
        if let Some(screen) = &self.screen {
            let text = segment == 1;
            screen.draw(text, if text { n % segment_frames } else { n }, self.fps, picture, stride);
        }
        draw_overlay(picture, stride, self.width, self.height, n, &clock_text(SystemTime::now()));
        self.draw_flash(at, picture, stride);
    }

    /// Draws only the flash's square for a frame captured at `at`, while the flash is on.
    pub(super) fn draw_flash(&self, at: Instant, picture: &mut [u8], stride: usize) {
        if let Some(lit) = self.flash_lit(at) {
            let (x, y, side) = flash_square(self.width, self.height);
            let colour = if lit { [255, 255, 255, 255] } else { [0, 0, 0, 255] };
            font::fill(picture, stride, self.width, self.height, x, y, side, side, colour);
        }
    }
}

/// How long the flash stays lit from each whole second after its epoch: as long as the test tone's
/// pulse (audio/tone.rs), which starts on the same seconds.
pub(super) const FLASH_LIT: Duration = Duration::from_millis(50);

/// Whether a frame captured at `at` shows the flash lit: in the first 50 ms of a whole second after
/// `epoch`, never before it.
pub(super) fn flash_lit(epoch: Instant, at: Instant) -> bool {
    at.checked_duration_since(epoch).is_some_and(|since| Duration::from_nanos(u64::from(since.subsec_nanos())) < FLASH_LIT)
}

/// The flash's square in a `width` by `height` picture, as `(x, y, side)` from its top left
/// corner: `side` is `height / 8` rounded down to even, at least 16; the square sits at the bottom
/// right, `pad` from both edges, where `pad` is the overlay's (`2 * max(height / 120, 2)`), so
/// `x = width - pad - side` and `y = height - pad - side` (0 where that would be less). White
/// while lit, black otherwise, on every frame while the flash is on.
pub(super) fn flash_square(width: usize, height: usize) -> (usize, usize, usize) {
    let side = (height / 8 / 2 * 2).max(16);
    let pad = 2 * (height / 120).max(2);
    (width.saturating_sub(pad + side), height.saturating_sub(pad + side), side)
}

/// The wall clock as `HH:MM:SS.mmm`, UTC.
pub(super) fn clock_text(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let ms = since.as_millis() % 86_400_000;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Draws the frame counter and the clock in a black box at the top left.
pub(super) fn draw_overlay(picture: &mut [u8], stride: usize, width: usize, height: usize, frame: u64, clock: &str) {
    let scale = (height / 120).max(2);
    let counter = format!("F {frame:07}");
    let (w1, h1) = font::text_size(&counter, scale);
    let (w2, h2) = font::text_size(clock, scale);
    let pad = 2 * scale;
    let (x, y) = (2 * pad, 2 * pad);
    font::fill(picture, stride, width, height, x, y, w1.max(w2) + 2 * pad, h1 + h2 + 3 * pad, [0, 0, 0, 255]);
    font::draw(picture, stride, width, height, x + pad, y + pad, scale, &counter, [255, 255, 255, 255]);
    font::draw(picture, stride, width, height, x + pad, y + 2 * pad + h1, scale, clock, [255, 255, 255, 255]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock() {
        let at = UNIX_EPOCH + std::time::Duration::from_millis(86_400_000 * 3 + 13 * 3_600_000 + 5 * 60_000 + 7_042);
        assert_eq!(clock_text(at), "13:05:07.042");
    }

    #[test]
    fn scenes_move_and_differ() {
        let scenes = Scenes::new(64, 8);
        let stride = 64 * 4 + 16;
        let mut a = vec![0u8; stride * 8];
        let mut b = vec![0u8; stride * 8];
        scenes.copy(0, 0, &mut a, stride);
        scenes.copy(0, 1, &mut b, stride);
        // Moved by one pixel, wrapping around.
        assert_eq!(&a[4..64 * 4], &b[..63 * 4]);
        assert_eq!(&a[..4], &b[63 * 4..64 * 4]);
        let mut c = vec![0u8; stride * 8];
        scenes.copy(1, 0, &mut c, stride);
        let same = (0..64 * 8).filter(|p| a[(p / 64) * stride + (p % 64) * 4..][..3] == c[(p / 64) * stride + (p % 64) * 4..][..3]).count();
        assert!(same < 8, "{same} pixels alike");
    }

    #[test]
    fn smallest_sizes_draw() {
        // The sizes the protocol lets through, drawn on the CPU (a debug build checks overflow).
        for (w, h) in [(16, 16), (16, 30), (30, 16), (16, 4096), (4096, 16)] {
            let stride = w * 4;
            let mut picture = vec![0u8; stride * h];
            let screen = ScreenScenes::new(w, h);
            screen.draw(false, 7, 60, &mut picture, stride);
            screen.draw(true, 1000, 60, &mut picture, stride);
            Scenes::new(w, h).copy(1, 5, &mut picture, stride);
            draw_overlay(&mut picture, stride, w, h, 1234567, "23:59:59.999");
        }
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_flash_is_lit_for_the_first_50ms_of_each_second_after_its_epoch() {
        let epoch = Instant::now() + Duration::from_secs(10);
        let lit = |ms: u64| flash_lit(epoch, epoch + Duration::from_millis(ms));
        assert!(lit(0) && lit(16) && lit(49));
        assert!(flash_lit(epoch, epoch + Duration::from_micros(49_999)));
        assert!(!lit(50) && !lit(500) && !lit(999));
        assert!(lit(1000) && lit(1033) && !lit(1050) && lit(7016));
        // Never before the epoch.
        assert!(!flash_lit(epoch, epoch - MS));
        assert!(!flash_lit(epoch, epoch - Duration::from_secs(1)));
    }

    #[test]
    fn without_the_flash_the_frame_clock_starts_at_the_first_frame_and_with_it_on_the_epochs_grid() {
        use crate::source::frame_time;
        // Without the flash: from the moment the first frame is asked for, as always.
        let now = Instant::now() + Duration::from_secs(10);
        let plain = PatternDrawing::new(64, 64, 60, PatternKind::Screen);
        assert_eq!(plain.frame_clock(now), (now, 0));
        for fps in [60, 30, 24, 50, 144] {
            for after in [Duration::ZERO, Duration::from_nanos(1), 7 * MS, Duration::from_millis(1234) + Duration::from_nanos(567), Duration::from_secs(3600)] {
                let epoch = Instant::now() + Duration::from_secs(10);
                let mut drawing = PatternDrawing::new(64, 64, fps, PatternKind::Screen);
                drawing.flash_from(epoch);
                let now = epoch + after;
                let (start, first) = drawing.frame_clock(now);
                assert_eq!(start, epoch);
                // The first frame is the one due at or after `now`, within a frame of it.
                let at = frame_time(start, first, fps);
                assert!(at >= now && at - now < Duration::from_nanos(1_000_000_000 / u64::from(fps) + 1), "{fps} fps, {after:?}: {:?}", at - now);
                // Over the next three seconds: the first lit frame of each is captured on the whole
                // second exactly, the frame before it is unlit, and as many are lit as fit 50 ms.
                let frames: Vec<Instant> = (0..3 * u64::from(fps)).map(|n| frame_time(start, first + n, fps)).collect();
                let mut whole = 0;
                for (n, at) in frames.iter().enumerate() {
                    let since = *at - epoch;
                    if since.subsec_nanos() == 0 {
                        whole += 1;
                        assert!(flash_lit(epoch, *at));
                        if n > 0 {
                            assert!(!flash_lit(epoch, frames[n - 1]), "{fps} fps: the frame before {since:?} is lit");
                        }
                    }
                }
                assert!(whole >= 2, "{fps} fps, {after:?}: {whole} frames on a whole second");
                let lit = frames.iter().filter(|at| flash_lit(epoch, **at)).count();
                let per_second = (50 * u64::from(fps)).div_ceil(1000) as usize;
                assert!(lit.abs_diff(3 * per_second) <= per_second, "{fps} fps: {lit} lit");
            }
        }
    }

    #[test]
    fn the_flash_square_sits_at_the_bottom_right_inside_the_overlays_pad() {
        // height / 8 rounded down to even, the overlay's pad of 2 * max(height / 120, 2).
        assert_eq!(flash_square(1920, 1080), (1768, 928, 134));
        assert_eq!(flash_square(1280, 720), (1178, 618, 90));
        assert_eq!(flash_square(2560, 1440), (2356, 1236, 180));
        // At least 16, inside the picture where it fits.
        assert_eq!(flash_square(64, 64), (44, 44, 16));
        assert_eq!(flash_square(16, 16), (0, 0, 16));
    }

    /// Whether every pixel of the square is `value` in its three colours.
    fn square_is(picture: &[u8], stride: usize, (x, y, side): (usize, usize, usize), value: u8) -> bool {
        (y..y + side).all(|row| picture[row * stride + x * 4..row * stride + (x + side) * 4].chunks(4).all(|p| p[..3] == [value; 3]))
    }

    #[test]
    fn the_flash_square_is_white_while_lit_black_otherwise_and_nothing_else_changes() {
        let (w, h) = (320, 240);
        let stride = w * 4 + 32;
        let epoch = Instant::now() + Duration::from_secs(10);
        let mut drawing = PatternDrawing::new(w, h, 60, PatternKind::Screen);
        let square = flash_square(w, h);

        // Off: the picture is drawn as it always was, and the flash draws nothing.
        let mut off = vec![0u8; stride * h];
        drawing.draw(7, epoch, &mut off, stride);
        let before = off.clone();
        drawing.draw_flash(epoch, &mut off, stride);
        assert_eq!(off, before);
        assert_eq!(drawing.flash_lit(epoch), None);
        assert!(!drawing.flashing());
        // The bars there are not black or white (the square's place shows the scene).
        assert!(!square_is(&off, stride, square, 0) && !square_is(&off, stride, square, 255));

        drawing.flash_from(epoch);
        assert!(drawing.flashing());
        for (at, value) in [(epoch, 255), (epoch + 20 * MS, 255), (epoch + 60 * MS, 0), (epoch - MS, 0)] {
            let mut on = vec![0u8; stride * h];
            drawing.draw(7, at, &mut on, stride);
            assert!(square_is(&on, stride, square, value), "{value}");
            // Below the overlay (its clock may have moved on), everything but the square is as off.
            let (x, y, side) = square;
            for row in h / 2..h {
                for column in 0..w {
                    let inside = (y..y + side).contains(&row) && (x..x + side).contains(&column);
                    let i = row * stride + column * 4;
                    assert!(inside || on[i..i + 4] == off[i..i + 4], "{row},{column}");
                }
            }
            // The square alone, on the kept picture.
            let mut kept = off.clone();
            drawing.draw_flash(at, &mut kept, stride);
            assert!(square_is(&kept, stride, square, value));
        }
    }

    #[test]
    fn a_still_pattern_redraws_only_its_flash_and_only_when_it_changes() {
        let epoch = Instant::now() + Duration::from_secs(10);
        let mut drawing = PatternDrawing::new(64, 64, 60, PatternKind::Screen);
        // Without the flash: all of a moving pattern, the first frame of a still one, then nothing.
        assert_eq!(drawing.redraw(false, 5, epoch, None), Redraw::All);
        assert_eq!(drawing.redraw(true, 0, epoch, None), Redraw::All);
        assert_eq!(drawing.redraw(true, 1, epoch, None), Redraw::Nothing);
        drawing.flash_from(epoch);
        // With it, a still pattern's frames at 60 a second from just before the epoch: the square
        // when it lights and when it goes out, nothing between.
        let mut shown = None;
        let mut redrawn = Vec::new();
        for n in 0..70u64 {
            let at = epoch - 10 * MS + Duration::from_nanos(n * 1_000_000_000 / 60);
            redrawn.push(drawing.redraw(true, n, at, shown));
            shown = drawing.flash_lit(at);
        }
        let changes: Vec<(usize, Redraw)> = redrawn.iter().copied().enumerate().filter(|(_, r)| *r != Redraw::Nothing).collect();
        // Frame 0 all; lit at frame 1 (6.7 ms after the epoch) to frame 3 (40 ms), out at frame 4
        // (56.7 ms); lit again at frame 61 (1006.7 ms).
        assert_eq!(changes, vec![(0, Redraw::All), (1, Redraw::Flash), (4, Redraw::Flash), (61, Redraw::Flash), (64, Redraw::Flash)]);
        // A moving pattern draws everything, flash or not.
        assert_eq!(drawing.redraw(false, 3, epoch, Some(false)), Redraw::All);
    }

    #[test]
    fn overlay_fits_1080p() {
        let (w, h) = (1920, 1080);
        let mut picture = vec![7u8; w * h * 4];
        draw_overlay(&mut picture, w * 4, w, h, 1234567, "23:59:59.999");
        // The box starts at 36,36 for a scale of 9 and is black there.
        assert_eq!(&picture[(36 * w + 36) * 4..][..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn advance_slot_steps_sequentially_when_on_time() {
        for fps in [24, 30, 50, 60, 144] {
            let start = Instant::now();
            let drawing = PatternDrawing::new(64, 64, fps, PatternKind::Screen);
            let mut frame = 0;
            for expected in 0..10u64 {
                let nominal = frame_time(start, expected, fps);
                // Slightly early and slightly late (still within the same frame slot) both stay sequential.
                let now = if expected % 2 == 0 {
                    nominal.checked_sub(Duration::from_micros(500)).unwrap_or(nominal)
                } else {
                    nominal + Duration::from_micros(500)
                };
                let (got, at) = drawing.advance_slot(start, 0, frame, now);
                assert_eq!((got, at), (expected, nominal), "{fps} fps, frame {expected}");
                frame = got + 1;
            }
        }
    }

    #[test]
    fn advance_slot_skips_directly_to_current_slot_when_behind() {
        for fps in [24, 30, 60, 144] {
            let start = Instant::now();
            let drawing = PatternDrawing::new(64, 64, fps, PatternKind::Screen);
            // Fall 250 ms behind from frame 0: jumps directly to the current wall-clock slot.
            let now = start + Duration::from_millis(250);
            let (frame, at) = drawing.advance_slot(start, 0, 0, now);
            let expected = (250_000_000u128 * u128::from(fps) / 1_000_000_000) as u64;
            assert_eq!(frame, expected, "{fps} fps");
            assert!(at <= now, "{fps} fps: {at:?} > {now:?}");
            assert!(now < frame_time(start, frame + 1, fps), "{fps} fps: trailed by >= 1 frame");

            // Never goes backwards if `now` is earlier than the next frame's slot.
            let (mono, mono_at) = drawing.advance_slot(start, 0, frame + 1, now);
            assert_eq!(mono, frame + 1, "{fps} fps");
            assert_eq!(mono_at, frame_time(start, frame + 1, fps), "{fps} fps");

            // Exact slot boundary (including non-integer nanosecond intervals like 60 fps slot 2)
            // never trails by a full frame.
            for slot in 1..20u64 {
                let boundary = frame_time(start, slot, fps);
                let (got, got_at) = drawing.advance_slot(start, 0, 0, boundary);
                assert_eq!(got, slot, "{fps} fps boundary slot {slot}");
                assert_eq!(got_at, boundary, "{fps} fps boundary slot {slot}");
            }
        }
    }

    #[test]
    fn advance_slot_keeps_flash_aligned_with_wall_clock_seconds_after_stalls() {
        let epoch = Instant::now();
        let mut drawing = PatternDrawing::new(64, 64, 60, PatternKind::Screen);
        drawing.flash_from(epoch);
        let (start, first) = drawing.frame_clock(epoch + Duration::from_millis(120));
        let mut frame = 0;

        // Simulate repeated producer stalls across multiple seconds; the flash state of each
        // produced slot matches the wall-clock second without accumulating debt.
        for (offset_ms, expect_lit) in [
            (120, false),
            (370, false),  // 250 ms stall
            (1000, true),  // jump straight to the next whole-second flash
            (1020, true),  // still inside the 50 ms flash window
            (1060, false), // past the 50 ms flash window
            (2005, true),  // another stall landing inside second 2's flash
            (2300, false), // 295 ms stall past second 2's flash
        ] {
            let now = epoch + Duration::from_millis(offset_ms);
            let (next, at) = drawing.advance_slot(start, first, frame, now);
            assert!(now < frame_time(start, first + next + 1, 60), "at {offset_ms} ms: trailed by >= 1 frame");
            assert_eq!(drawing.flash_lit(at), Some(expect_lit), "at {offset_ms} ms (slot {next})");
            frame = next + 1;
        }
    }
}
