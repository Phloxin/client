// The synthetic picture source, under --test-hooks only (PROTOCOL.md, "The synthetic picture
// source"): a moving test pattern drawn on the CPU, uploaded into a pool of NV12 surfaces and
// handed to a presenter of its own as a sink's decoded pictures are, which hands them out on the
// frame channel through the same output as a call's. So it runs the hand-out path, the channel
// and the window's import end to end with no call and no media, and measures them.
//
// Requests (one JSON line each, after `hello`):
//   {"test_video_source": {"sink": 901, "width": 1920, "height": 1080, "fps": 60,
//                          "coded_height": 1088, "surfaces": 16, "modifiers": [0],
//                          "pattern": "chroma-ramp"}}               starts one (all but the first
//                                                                    four optional)
//   {"test_video_source_stop": {"sink": 901}}                        stops it
//   {"test_video_source_stats": {}}                                  answers
//                         {"test_video_source_stats": {"sinks": [...], "channel_open", "held_total"}}
//
// The pattern (BT.709, limited range): 75 % colour bars over the top half, a row of range patches
// (black, 100 % white, mid grey), the frame number as 32 cells (white 1, black 0, most significant
// first) with its complement beneath, a white bar that moves 8 pixels a picture, the last two
// visible lines green, and the coded lines below the visible picture red.
//
// Every call that touches the GPU is watched: one that does not return within GPU_DEADLINE ends
// the process (GPU work that hangs has taken this machine's video engine down before).

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::TrySendError,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_media::{
    PlayedClocks, SenderReports, SinkId,
    video::{
        decode::{ColorDescription, DecodedFrame, GpuDevice, Nv12Picture, Nv12Planes, Rect, SINK_SURFACES, SurfaceLayout, UploadPool},
        present::{Follow, PictureSender, Presenter, SyncInputs},
    },
};
use serde_json::{Value, json};

use crate::frames::{FrameChannel, FrameChannelOutput, Named, SinkNames};

/// A GPU call that has not returned by then ends the process.
const GPU_DEADLINE: Duration = Duration::from_secs(3);

/// The LINEAR layout's DRM format modifier: the frame channel's on Linux, which Electron's import
/// of an NV12 DMA-BUF shows with the right colour.
const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// A source's own counters: what never reaches the presenter, and the uploads.
#[derive(Default)]
struct SourceCounters {
    dropped_no_surface: u64,
    late: u64,
    held_max: usize,
    upload_ms: Vec<f32>,
}

#[derive(Default)]
struct SourceStats {
    counters: Mutex<SourceCounters>,
}

impl SourceStats {
    fn with<T>(&self, f: impl FnOnce(&mut SourceCounters) -> T) -> T {
        f(&mut self.counters.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// When a GPU call of a source started (nanoseconds after the epoch), 0 while none runs.
struct Watched {
    since: AtomicU64,
    what: Mutex<&'static str>,
}

struct Source {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    stats: Arc<SourceStats>,
    /// Its GPU calls, on the watchdog's list until it has stopped.
    watched: Arc<Watched>,
    named: Named,
    width: u32,
    height: u32,
    coded_height: u32,
    fps: u32,
    surfaces: usize,
}

/// Every test source of the process, their presenter and the channel they hand out on.
pub struct TestSources {
    channel: FrameChannel,
    epoch: Instant,
    names: SinkNames,
    presenter: Option<Presenter>,
    sources: HashMap<u64, Source>,
    watched: Arc<Mutex<Vec<Arc<Watched>>>>,
    started_threads: bool,
}

impl TestSources {
    /// `epoch`: the process's start, the clock of `t_ms` and of each picture's `timestamp_us`.
    pub fn new(channel: FrameChannel, epoch: Instant) -> TestSources {
        TestSources { channel, epoch, names: SinkNames::default(), presenter: None, sources: HashMap::new(), watched: Arc::default(), started_threads: false }
    }

    /// The GPU watchdog, once.
    fn start_threads(&mut self) {
        if self.started_threads {
            return;
        }
        self.started_threads = true;
        let (watched, epoch) = (self.watched.clone(), self.epoch);
        let spawned = std::thread::Builder::new().name("pylon-media gpu watchdog".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let now = epoch.elapsed().as_nanos() as u64;
                for w in watched.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                    let since = w.since.load(Ordering::Acquire);
                    if since != 0 && now.saturating_sub(since) > GPU_DEADLINE.as_nanos() as u64 {
                        let what = *w.what.lock().unwrap_or_else(|e| e.into_inner());
                        tracing::error!(what, ms = (now - since) / 1_000_000, "a GPU call did not return in time: ending the process");
                        eprintln!("pylon-media-host: GPU DEADLINE: {what} did not return within {GPU_DEADLINE:?}");
                        std::process::abort();
                    }
                }
            }
        });
        if let Err(error) = spawned {
            tracing::error!(%error, "no thread for the GPU watchdog");
        }
    }

    /// Answers one request of `REQUESTS`: the line to write back, if any, or an error message.
    pub fn request(&mut self, name: &str, body: &Value) -> Result<Option<String>, String> {
        match name {
            "test_video_source" => self.start(body).map(|()| None),
            "test_video_source_stop" => {
                let sink = body.get("sink").and_then(Value::as_u64).ok_or("test_video_source_stop: sink")?;
                let source = self.sources.remove(&sink).ok_or_else(|| format!("test_video_source_stop: no source {sink}"))?;
                self.end(source);
                // Its pictures waiting go, and the window's are let go: the sidecar waits for no
                // release of a sink removed.
                if let Some(presenter) = &self.presenter {
                    presenter.remove_sink(SinkId(sink));
                }
                Ok(None)
            }
            "test_video_source_stats" => Ok(Some(json!({"test_video_source_stats": self.stats()}).to_string())),
            _ => Err(format!("{name}: unknown")),
        }
    }

    fn start(&mut self, body: &Value) -> Result<(), String> {
        let field = |key: &str| body.get(key).and_then(Value::as_u64);
        let sink = field("sink").ok_or("test_video_source: sink")?;
        let width = field("width").ok_or("test_video_source: width")? as u32;
        let height = field("height").ok_or("test_video_source: height")? as u32;
        let fps = field("fps").ok_or("test_video_source: fps")? as u32;
        let coded_height = field("coded_height").map(|h| h as u32).unwrap_or(height.div_ceil(16) * 16);
        // A diagnostic picture whose chroma says where it is: Cb a ramp across, Cr a ramp down.
        let ramp = body.get("pattern").and_then(Value::as_str) == Some("chroma-ramp");
        // The surfaces' layout, as DRM format modifiers the driver may choose from: absent, LINEAR
        // (the frame channel's layout); an empty list leaves it to the driver.
        let modifier = |v: &Value| v.as_u64().or_else(|| v.as_str().and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok()));
        let modifiers: Vec<u64> = match body.get("modifiers").and_then(Value::as_array) {
            Some(list) => list.iter().filter_map(modifier).collect(),
            None => vec![DRM_FORMAT_MOD_LINEAR],
        };
        let surfaces = field("surfaces").map(|s| s as usize).unwrap_or(SINK_SURFACES);
        if !(16..=7680).contains(&width) || !(16..=4320).contains(&height) || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(format!("test_video_source: a {width}x{height} picture"));
        }
        if !(Pattern { width: width as usize, visible: height as usize, coded: height as usize, ramp }).fits() {
            return Err(format!("test_video_source: a {width}x{height} picture is too small for the pattern"));
        }
        if coded_height < height || !coded_height.is_multiple_of(2) || !(1..=240).contains(&fps) || !(1..=64).contains(&surfaces) {
            return Err("test_video_source: coded_height, fps or surfaces out of range".into());
        }
        if self.sources.contains_key(&sink) {
            return Err(format!("test_video_source: sink {sink} exists"));
        }
        if self.presenter.is_none() {
            // Nothing to follow: every picture on its own timing.
            let sync = SyncInputs { played: PlayedClocks::new(1), reports: SenderReports::default() };
            let output = FrameChannelOutput::new(self.channel.clone(), self.names.clone());
            self.presenter = Some(Presenter::start(Box::new(output), sync, self.epoch).map_err(|e| format!("test_video_source: {e}"))?);
        }
        self.start_threads();
        let presenter = self.presenter.as_ref().ok_or("test_video_source: no presenter")?;
        let named = Named::new(sink, Some(fps));
        self.names.insert(SinkId(sink), named.clone());
        let pictures = presenter.add_sink(SinkId(sink), Follow::Own);
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(SourceStats::default());
        let watched = Arc::new(Watched { since: AtomicU64::new(0), what: Mutex::new("") });
        self.watched.lock().unwrap_or_else(|e| e.into_inner()).push(watched.clone());
        let kept = watched.clone();
        let run = Run { sink, width, height, coded_height, fps, surfaces, ramp, modifiers, pictures, epoch: self.epoch, stop: stop.clone(), stats: stats.clone(), watched };
        let thread = std::thread::Builder::new()
            .name(format!("pylon-media test source {sink}"))
            .spawn(move || {
                if let Err(e) = run.run() {
                    tracing::error!(sink, error = %e, "test video source stopped");
                }
            })
            .map_err(|e| format!("test_video_source: {e}"))?;
        self.sources.insert(sink, Source { stop, thread: Some(thread), stats, watched: kept, named, width, height, coded_height, fps, surfaces });
        tracing::info!(sink, width, height, coded_height, fps, surfaces, "test video source");
        Ok(())
    }

    fn stats(&self) -> Value {
        let mut sinks: Vec<Value> = self
            .sources
            .iter()
            .map(|(sink, source)| {
                let held = self.channel.held_of(SinkId(*sink));
                let mut channel = source.named.counters();
                source.stats.with(|c| {
                    let row = json!({
                        "sink": sink,
                        "width": source.width,
                        "height": source.height,
                        "coded_height": source.coded_height,
                        "fps": source.fps,
                        "surfaces": source.surfaces,
                        "handed_out": channel.handed_out,
                        "dropped_no_surface": c.dropped_no_surface,
                        "dropped_behind": channel.dropped_behind,
                        "dropped_closed": channel.dropped_closed,
                        "late": c.late,
                        "released": channel.released,
                        "held": held,
                        "held_max": c.held_max,
                        "release_ms": summary(&mut channel.release_ms),
                        "upload_ms": summary(&mut c.upload_ms),
                        "export_ms": summary(&mut channel.export_ms),
                        "send_ms": summary(&mut channel.send_ms),
                    });
                    // Each call reports what came since the last one.
                    channel.release_ms.clear();
                    channel.export_ms.clear();
                    channel.send_ms.clear();
                    c.upload_ms.clear();
                    c.held_max = held;
                    row
                })
            })
            .collect();
        sinks.sort_by_key(|row| row["sink"].as_u64());
        // On the host's clock, rounded as its other messages' `t_ms`.
        let t_ms = (self.epoch.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0;
        json!({"sinks": sinks, "channel_open": self.channel.is_open(), "held_total": self.channel.held(), "t_ms": t_ms})
    }

    /// Stops `source`, then takes its GPU calls off the watchdog's list: its thread has ended by
    /// then (one stuck in a GPU call is still watched while `stop` waits for it).
    fn end(&self, source: Source) {
        let watched = source.watched.clone();
        stop(source);
        self.watched.lock().unwrap_or_else(|e| e.into_inner()).retain(|w| !Arc::ptr_eq(w, &watched));
    }

    /// Stops every source and their presenter.
    pub fn close(&mut self) {
        let sources: Vec<Source> = self.sources.drain().map(|(_, source)| source).collect();
        for source in sources {
            self.end(source);
        }
        if let Some(presenter) = self.presenter.take() {
            presenter.stop();
        }
    }
}

fn stop(mut source: Source) {
    source.stop.store(true, Ordering::Release);
    if let Some(thread) = source.thread.take() {
        let _ = thread.join();
    }
}

/// Median, 95th and 99th percentile, maximum and count, in ms.
fn summary(samples: &mut [f32]) -> Value {
    if samples.is_empty() {
        return Value::Null;
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let at = |p: f32| samples[((samples.len() - 1) as f32 * p).round() as usize];
    json!({"p50": at(0.5), "p95": at(0.95), "p99": at(0.99), "max": samples[samples.len() - 1], "count": samples.len()})
}

/// One source's thread.
struct Run {
    sink: u64,
    width: u32,
    height: u32,
    coded_height: u32,
    fps: u32,
    surfaces: usize,
    ramp: bool,
    modifiers: Vec<u64>,
    pictures: PictureSender,
    epoch: Instant,
    stop: Arc<AtomicBool>,
    stats: Arc<SourceStats>,
    watched: Arc<Watched>,
}

/// BT.709, limited range: what the pattern is drawn in.
const BT709: ColorDescription = ColorDescription { primaries: 1, transfer: 1, matrix: 1, full_range: false };

impl Run {
    /// Runs `f`, a GPU call named `what`, under the watchdog.
    fn watched<T>(&self, what: &'static str, f: impl FnOnce() -> T) -> T {
        *self.watched.what.lock().unwrap_or_else(|e| e.into_inner()) = what;
        self.watched.since.store(self.epoch.elapsed().as_nanos().max(1) as u64, Ordering::Release);
        let out = f();
        self.watched.since.store(0, Ordering::Release);
        out
    }

    fn run(self) -> Result<(), String> {
        // A unit test must be able to start a source without opening a display: there its thread
        // ends here, before the device.
        if cfg!(test) {
            return Err("no GPU in a unit test".into());
        }
        // The source's own device; its surfaces take the request's modifier list, whatever the
        // device's layout.
        let device = self.watched("open the device", || GpuDevice::open(SurfaceLayout::DriverDefault)).map_err(|e| format!("{e:?}"))?;
        let pool = self
            .watched("make the surfaces", || UploadPool::with_modifiers(&device, self.width, self.coded_height, self.surfaces, &self.modifiers))
            .map_err(|e| e.to_string())?;
        let mut picture = Nv12Picture::new(self.width, self.coded_height).map_err(|e| e.to_string())?;
        let pattern = Pattern { width: self.width as usize, visible: self.height as usize, coded: self.coded_height as usize, ramp: self.ramp };
        pattern.draw_static(&mut picture.planes().map_err(|e| e.to_string())?);
        let interval = Duration::from_nanos(1_000_000_000 / self.fps as u64);
        let start = Instant::now();
        let mut n: u64 = 0;
        while !self.stop.load(Ordering::Acquire) {
            let due = start + interval * n as u32;
            let now = Instant::now();
            if now < due {
                std::thread::sleep(due - now);
            } else if now - due > interval {
                // Behind by more than a picture: skip to the one due now.
                let skip = ((now - due).as_nanos() / interval.as_nanos()) as u64;
                self.stats.with(|c| c.late += skip);
                n += skip;
                continue;
            }
            pattern.draw_frame(&mut picture.planes().map_err(|e| e.to_string())?, n);
            if !self.hand_on(&pool, &picture, n)? {
                return Ok(());
            }
            n += 1;
        }
        Ok(())
    }

    /// Uploads picture `n` and hands it to the presenter; false once the presenter is gone.
    fn hand_on(&self, pool: &UploadPool, picture: &Nv12Picture, n: u64) -> Result<bool, String> {
        let began = Instant::now();
        let Some(surface) = self.watched("upload", || pool.upload(picture)).map_err(|e| e.to_string())? else {
            self.stats.with(|c| c.dropped_no_surface += 1);
            return Ok(true);
        };
        let uploaded = Instant::now();
        let held = pool.held();
        let decoded = DecodedFrame {
            sink: SinkId(self.sink),
            surface,
            width: self.width,
            height: self.coded_height,
            visible: Rect { x: 0, y: 0, width: self.width, height: self.height },
            color: BT709,
            key: n == 0,
            // The pattern's own number, which the picture's `test` carries. That is one RTP tick a
            // picture, where the presenter reads 90 kHz: it holds none of these pictures to their own
            // timing and hands each out as it arrives.
            rtp_time: n as u32,
            capture_time: None,
            arrival: began,
            decoded: uploaded,
            decode_time: uploaded - began,
        };
        let handed = self.pictures.try_send(decoded);
        self.stats.with(|c| {
            c.upload_ms.push((uploaded - began).as_secs_f32() * 1000.0);
            c.held_max = c.held_max.max(held);
            if matches!(handed, Err(TrySendError::Full(_))) {
                // The presenter is behind: the picture would be late.
                c.late += 1;
            }
        });
        Ok(!matches!(handed, Err(TrySendError::Disconnected(_))))
    }
}

/// BT.709 limited range Y, Cb, Cr of R'G'B' in 0..1.
fn ycbcr(r: f32, g: f32, b: f32) -> (u8, u8, u8) {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let to = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (to(16.0 + 219.0 * y), to(128.0 + 224.0 * (b - y) / 1.8556), to(128.0 + 224.0 * (r - y) / 1.5748))
}

/// The 75 % bars, left to right: white, yellow, cyan, green, magenta, red, blue, black.
pub const BARS: [(f32, f32, f32); 8] =
    [(0.75, 0.75, 0.75), (0.75, 0.75, 0.0), (0.0, 0.75, 0.75), (0.0, 0.75, 0.0), (0.75, 0.0, 0.75), (0.75, 0.0, 0.0), (0.0, 0.0, 0.75), (0.0, 0.0, 0.0)];

/// Where the pattern's parts are, for a picture `width` wide with `visible` lines shown of `coded`.
struct Pattern {
    width: usize,
    visible: usize,
    coded: usize,
    ramp: bool,
}

impl Pattern {
    fn cell(&self) -> usize {
        (self.width / 48).max(4) & !1
    }
    fn bits_top(&self) -> usize {
        (self.visible * 55 / 100) & !1
    }
    fn band(&self) -> (usize, usize) {
        ((self.visible * 72 / 100) & !1, (self.visible * 82 / 100) & !1)
    }

    /// Whether the pattern is drawn right at this size: the frame number's 32 cells, which start a
    /// cell in from the left, end inside the width (leaving the moving bar room to move too), and
    /// their two rows end where the moving bar's band starts.
    fn fits(&self) -> bool {
        33 * self.cell() <= self.width && self.bits_top() + 2 * self.cell() <= self.band().0
    }

    /// Fills rows `rows` from column `x0` to `x1` with one colour.
    fn fill(planes: &mut Nv12Planes<'_>, rows: std::ops::Range<usize>, x0: usize, x1: usize, (y, cb, cr): (u8, u8, u8)) {
        for row in rows.clone() {
            planes.y[row * planes.y_stride + x0..row * planes.y_stride + x1].fill(y);
        }
        for row in (rows.start / 2)..rows.end.div_ceil(2) {
            let line = &mut planes.uv[row * planes.uv_stride + (x0 & !1)..row * planes.uv_stride + x1.next_multiple_of(2)];
            for pair in line.as_chunks_mut::<2>().0 {
                *pair = [cb, cr];
            }
        }
    }

    fn draw_static(&self, planes: &mut Nv12Planes<'_>) {
        let black = ycbcr(0.0, 0.0, 0.0);
        Self::fill(planes, 0..self.coded, 0, self.width, black);
        if self.ramp {
            // Luma mid grey; Cb 96..160 across the chroma columns, Cr 96..160 down its rows (narrow
            // enough that no colour clips).
            for row in 0..self.coded {
                planes.y[row * planes.y_stride..row * planes.y_stride + self.width].fill(126);
            }
            let (cols, rows) = (self.width / 2, self.coded / 2);
            for row in 0..rows {
                let cr = (96 + row * 64 / rows) as u8;
                for col in 0..cols {
                    planes.uv[row * planes.uv_stride + 2 * col] = (96 + col * 64 / cols) as u8;
                    planes.uv[row * planes.uv_stride + 2 * col + 1] = cr;
                }
            }
            return;
        }
        let bar_rows = 0..(self.visible / 2) & !1;
        for (i, &(r, g, b)) in BARS.iter().enumerate() {
            let (x0, x1) = ((self.width * i / 8) & !1, (self.width * (i + 1) / 8) & !1);
            Self::fill(planes, bar_rows.clone(), x0, x1, ycbcr(r, g, b));
        }
        // Range patches under the bars: black, 100 % white, mid grey (Y 128).
        let patch_rows = (self.visible / 2) & !1..(self.visible * 52 / 100) & !1;
        let third = (self.width / 3) & !1;
        Self::fill(planes, patch_rows.clone(), 0, third, black);
        Self::fill(planes, patch_rows.clone(), third, 2 * third, ycbcr(1.0, 1.0, 1.0));
        Self::fill(planes, patch_rows, 2 * third, self.width, (128, 128, 128));
        // The last two visible lines green, the coded lines beneath red.
        Self::fill(planes, self.visible - 2..self.visible, 0, self.width, ycbcr(0.0, 0.75, 0.0));
        if self.coded > self.visible {
            Self::fill(planes, self.visible..self.coded, 0, self.width, ycbcr(1.0, 0.0, 0.0));
        }
    }

    fn draw_frame(&self, planes: &mut Nv12Planes<'_>, n: u64) {
        if self.ramp {
            return;
        }
        let (cell, top) = (self.cell(), self.bits_top());
        let (white, black) = (ycbcr(1.0, 1.0, 1.0), ycbcr(0.0, 0.0, 0.0));
        for bit in 0..32 {
            let one = (n >> (31 - bit)) & 1 == 1;
            let x0 = cell + bit * cell;
            Self::fill(planes, top..top + cell, x0, x0 + cell, if one { white } else { black });
            Self::fill(planes, top + cell..top + 2 * cell, x0, x0 + cell, if one { black } else { white });
        }
        let (b0, b1) = self.band();
        Self::fill(planes, b0..b1, 0, self.width, black);
        let x = ((n as usize * 8) % (self.width - 16)) & !1;
        Self::fill(planes, b0..b1, x, x + 16, white);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bars_have_bt709_limited_range_values() {
        assert_eq!(ycbcr(0.0, 0.0, 0.0), (16, 128, 128));
        assert_eq!(ycbcr(1.0, 1.0, 1.0), (235, 128, 128));
        // 75 % cyan and red, as BT.709 gives them.
        assert_eq!(ycbcr(0.0, 0.75, 0.75), (145, 147, 44));
        assert_eq!(ycbcr(0.75, 0.0, 0.0), (51, 109, 212));
    }

    fn sources() -> TestSources {
        TestSources::new(FrameChannel::new(), Instant::now())
    }

    /// What the padding of the lines is filled with before a drawing, which the drawing must not
    /// touch.
    const UNTOUCHED: u8 = 0xa5;
    /// A number with ones and zeros all along its 32 cells.
    const NUMBER: u64 = 0x5555_5555;

    /// Pictures 0 and `NUMBER` of a `width` by `height` source drawn as its thread draws them, into
    /// planes whose lines are 256 bytes longer than the picture: whether every byte drawn is inside
    /// its own line, and the frame number's cells, each whole, say `NUMBER` with its complement
    /// beneath. What went wrong, if anything did.
    fn drawn_right(width: u32, height: u32) -> Result<(), String> {
        let (w, h) = (width as usize, height as usize);
        let coded = h.div_ceil(16) * 16;
        let stride = w + 256;
        let (mut y, mut uv) = (vec![UNTOUCHED; stride * coded], vec![UNTOUCHED; stride * coded / 2]);
        let pattern = Pattern { width: w, visible: h, coded, ramp: false };
        let drew = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut planes = Nv12Planes { y: &mut y, y_stride: stride, uv: &mut uv, uv_stride: stride };
            pattern.draw_static(&mut planes);
            pattern.draw_frame(&mut planes, 0);
            pattern.draw_frame(&mut planes, NUMBER);
        }));
        if let Err(panic) = drew {
            let said = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
            return Err(format!("panicked: {}", said.unwrap_or_default()));
        }
        for (plane, bytes) in [("luma", &y), ("chroma", &uv)] {
            if let Some(line) = bytes.chunks(stride).position(|line| line[w..].iter().any(|b| *b != UNTOUCHED)) {
                return Err(format!("{plane} line {line} written past its end"));
            }
        }
        let (cell, top) = (pattern.cell(), pattern.bits_top());
        let (white, black) = (ycbcr(1.0, 1.0, 1.0).0, ycbcr(0.0, 0.0, 0.0).0);
        for bit in 0..32 {
            let one = (NUMBER >> (31 - bit)) & 1 == 1;
            let x0 = cell + bit * cell;
            let (upper, lower) = if one { (white, black) } else { (black, white) };
            for (rows, value) in [(top..top + cell, upper), (top + cell..top + 2 * cell, lower)] {
                for row in rows {
                    let whole = y.get(row * stride + x0..row * stride + x0 + cell).is_some_and(|run| run.iter().all(|b| *b == value));
                    if !whole {
                        return Err(format!("the cell of bit {bit} is not whole at line {row}"));
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_source_is_started_exactly_at_the_sizes_its_pattern_is_drawn_right_at() {
        let mut sources = sources();
        let mut sink = 0;
        let mut taken = |width: u32, height: u32| {
            sink += 1;
            let started = sources.request("test_video_source", &json!({"sink": sink, "width": width, "height": height, "fps": 30}));
            if let Err(message) = &started {
                assert_eq!(message, &format!("test_video_source: a {width}x{height} picture is too small for the pattern"));
            }
            started == Ok(None)
        };
        // Refused, and drawn wrong: cells past the line's end (into the next lines where a line has
        // no padding), a division by zero, cells below the picture.
        for (width, height) in [(16, 16), (16, 64), (64, 16), (64, 64), (130, 130), (1920, 16), (7680, 16)] {
            assert!(!taken(width, height), "{width}x{height} taken");
            assert!(drawn_right(width, height).is_err(), "{width}x{height} drawn right");
        }
        // No picture narrower than 132 is taken, even at the most lines.
        for width in (16..132).step_by(2) {
            assert!(!taken(width, 4320), "{width}x4320 taken");
        }
        // At the edges: across the narrowest widths, and up every width's lowest heights to some
        // lines past the lowest taken, a size is taken exactly when its pattern is drawn right.
        for width in (120..=200).step_by(2) {
            assert_eq!(taken(width, 360), drawn_right(width, 360).is_ok(), "{width}x360: {:?}", drawn_right(width, 360));
        }
        let mut lowest = Vec::new();
        for width in [132, 190, 192, 320, 1920, 7680] {
            let first = (16..=4320).step_by(2).find(|&height| Pattern { width, visible: height, coded: height, ramp: false }.fits()).unwrap();
            let from = if width <= 320 { 16 } else { first - 10 };
            for height in (from..=first + 10).step_by(2) {
                let right = drawn_right(width as u32, height as u32);
                assert_eq!(taken(width as u32, height as u32), right.is_ok(), "{width}x{height}: {right:?}");
            }
            lowest.push((width, first));
        }
        assert_eq!(lowest, [(132, 42), (190, 42), (192, 42), (320, 64), (1920, 464), (7680, 1876)]);
        // Taken and drawn right: the largest, and every size the harnesses start.
        for (width, height) in [(132, 4320), (7680, 4320), (320, 180), (600, 360), (640, 360), (1280, 720), (1920, 1080), (2560, 1440)] {
            assert!(taken(width, height), "{width}x{height} refused");
            assert_eq!(drawn_right(width, height), Ok(()), "{width}x{height}");
        }
        sources.close();
    }

    #[test]
    fn a_stopped_source_leaves_nothing_for_the_gpu_watchdog_to_watch() {
        let mut sources = sources();
        for _ in 0..3 {
            assert_eq!(sources.request("test_video_source", &json!({"sink": 1, "width": 640, "height": 360, "fps": 30})), Ok(None));
            assert_eq!(sources.request("test_video_source_stop", &json!({"sink": 1})), Ok(None));
        }
        let watched = sources.watched.lock().unwrap().len();
        sources.close();
        assert_eq!(watched, 0, "the watchdog's list after three sources started and stopped");
    }
}
