//! Times the NV12 to XRGB8888 conversion of the `wl_shm` path on one thread: the scalar code and
//! the function the layer calls, one after the other on each picture of moving content.
//!
//! ```text
//! cargo run --release -p pylon-video-layer --example color_bench -- [pictures] [raw.csv]
//! ```
//!
//! `pictures` per size is 300 by default. The CSV gets one line per size and picture with both
//! times in microseconds.

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

/// The source file itself, so that its scalar code can be timed without being public.
#[allow(dead_code)]
#[path = "../src/color.rs"]
mod color;

use color::{ColorMatrix, ColorRange, ResolvedColor};

const SIZES: [(usize, usize); 4] = [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
/// Buffers written in turn, as many as a tile of the layer has.
const SLOTS: usize = 3;
/// How far the content moves per picture, and the room it has to move in.
const STEP: usize = 6;
const ROOM: usize = 512;

/// Smooth gradients with noise on them, larger than the picture, for a window to move over.
struct Scene {
    stride: usize,
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Scene {
    fn new(width: usize, height: usize) -> Self {
        let stride = width + ROOM;
        let mut state = 0x2545_f491_u32;
        let mut noise = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as usize
        };
        let y = (0..stride * (height + ROOM))
            .map(|i| (16 + (i % stride / 9 + i / stride / 5) % 190 + noise() % 30) as u8)
            .collect();
        let uv = (0..stride * (height + ROOM) / 2)
            .map(|i| (16 + (i % stride / 14 + i / stride / 3) % 200 + noise() % 24) as u8)
            .collect();
        Self { stride, y, uv }
    }

    /// Copies the window of picture `n` into the planes a decoder would have filled.
    fn draw(&self, n: usize, picture: &mut Picture) {
        let at = (n * STEP % ROOM) & !1;
        for row in 0..picture.height {
            picture.y[row * picture.stride..][..picture.width]
                .copy_from_slice(&self.y[(at + row) * self.stride + at..][..picture.width]);
        }
        for row in 0..picture.height / 2 {
            picture.uv[row * picture.stride..][..picture.width]
                .copy_from_slice(&self.uv[(at / 2 + row) * self.stride + at..][..picture.width]);
        }
    }
}

struct Picture {
    width: usize,
    height: usize,
    stride: usize,
    y: Vec<u8>,
    uv: Vec<u8>,
}

type Convert = fn(&[u8], usize, &[u8], usize, usize, usize, usize, usize, ResolvedColor, &mut [u8]);

fn time(convert: Convert, picture: &Picture, dst: &mut [u8]) -> f64 {
    let color = ResolvedColor {
        matrix: ColorMatrix::Bt709,
        range: ColorRange::Limited,
    };
    let start = Instant::now();
    convert(
        black_box(&picture.y),
        picture.stride,
        black_box(&picture.uv),
        picture.stride,
        0,
        0,
        picture.width,
        picture.height,
        color,
        dst,
    );
    black_box(&*dst);
    start.elapsed().as_secs_f64() * 1e3
}

fn percentile(times: &[f64], percent: usize) -> f64 {
    let mut sorted = times.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[((sorted.len() * percent).div_ceil(100)).clamp(1, sorted.len()) - 1]
}

fn main() {
    let mut args = std::env::args().skip(1);
    let pictures: usize = args.next().map_or(300, |a| {
        a.parse()
            .ok()
            .filter(|&n| n > 0)
            .expect("[pictures] must be a number above 0")
    });
    let csv_path = args.next();
    let mut csv = String::from("width,height,picture,scalar_us,layer_us\n");

    #[cfg(target_arch = "x86_64")]
    println!(
        "AVX2 detected: {}",
        std::arch::is_x86_feature_detected!("avx2")
    );
    println!("{pictures} pictures per size, times in ms");
    println!("size        scalar median    p95   layer median    p95   times faster (median)");
    for (width, height) in SIZES {
        let scene = Scene::new(width, height);
        let stride = width.next_multiple_of(64) + 64;
        let mut picture = Picture {
            width,
            height,
            stride,
            y: vec![0; stride * height],
            uv: vec![0; stride * height / 2],
        };
        let buffers =
            || -> [Vec<u8>; SLOTS] { std::array::from_fn(|_| vec![0x55; width * height * 4]) };
        let (mut scalar_out, mut layer_out) = (buffers(), buffers());
        let (mut scalar, mut layer) = (Vec::new(), Vec::new());
        for n in 0..pictures {
            scene.draw(n, &mut picture);
            let scalar_dst = &mut scalar_out[n % SLOTS];
            let layer_dst = &mut layer_out[n % SLOTS];
            // In turn first, so that neither always finds the planes warmed by the other.
            if n % 2 == 0 {
                scalar.push(time(color::nv12_to_xrgb8888_scalar, &picture, scalar_dst));
                layer.push(time(color::nv12_to_xrgb8888, &picture, layer_dst));
            } else {
                layer.push(time(color::nv12_to_xrgb8888, &picture, layer_dst));
                scalar.push(time(color::nv12_to_xrgb8888_scalar, &picture, scalar_dst));
            }
            let _ = writeln!(
                csv,
                "{width},{height},{n},{:.1},{:.1}",
                scalar[n] * 1e3,
                layer[n] * 1e3
            );
        }
        assert!(scalar_out == layer_out, "the two conversions differ");
        let (s, l) = (percentile(&scalar, 50), percentile(&layer, 50));
        println!(
            "{:<11} {s:>13.3} {:>6.3} {l:>14.3} {:>6.3} {:>14.1}",
            format!("{width}x{height}"),
            percentile(&scalar, 95),
            percentile(&layer, 95),
            s / l
        );
    }
    if let Some(path) = csv_path {
        std::fs::write(&path, csv).expect("write the CSV");
        println!("raw times: {path}");
    }
}
