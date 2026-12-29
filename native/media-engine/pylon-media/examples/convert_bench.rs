//! Times what a picture in memory goes through before it is encoded in software, on one thread:
//! the conversion of a packed picture to a planar one, at its size or smaller, and a camera's
//! small layer made from its large one. The scalar code and the code that runs on this processor
//! take turns on each picture of moving content, and their output is compared.
//!
//! ```text
//! cargo run --release -p pylon-media --features encode --example convert_bench -- [pictures] [raw.csv]
//! ```
//!
//! `pictures` per size is 300 by default. The CSV gets one line per size and picture with both
//! times in microseconds.

use std::{
    fmt::Write as _,
    hint::black_box,
    time::{Duration, Instant},
};

use pylon_media::video::software::{
    convert::Converter,
    picture::{I420, MemoryFrame, PackedFormat, PicturePool},
    scale::{Shrinker, quarter_size},
};

/// Captured size and encoded size.
const CONVERSIONS: [((u32, u32), (u32, u32)); 7] = [
    ((1280, 720), (1280, 720)),
    ((1920, 1080), (1920, 1080)),
    ((1920, 1080), (1280, 720)),
    ((2560, 1440), (2560, 1440)),
    ((2560, 1440), (1920, 1080)),
    ((3840, 2160), (1920, 1080)),
    ((3840, 2160), (1280, 720)),
];
const CAMERA: (u32, u32) = (1280, 720);
/// How far the content moves per picture, and the room it has to move in.
const STEP: usize = 6;
const ROOM: usize = 256;

/// Smooth gradients with noise on them, larger than the picture, for a window to move over.
struct Scene {
    stride: usize,
    bytes: Vec<u8>,
}

impl Scene {
    fn new(width: u32, height: u32) -> Scene {
        let (width, height) = (width as usize + ROOM, height as usize + ROOM);
        let mut state = 0x2545_f491_u32;
        let mut noise = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as usize
        };
        let bytes = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                [(x / 9 + y / 5) % 220 + noise() % 30, (x / 14 + y / 3) % 230 + noise() % 24, (x / 5 + y / 11) % 200 + noise() % 40, 255].map(|value| value as u8)
            })
            .collect();
        Scene { stride: width * 4, bytes }
    }

    /// Picture `n`, copied into memory as a capture does.
    fn picture(&self, pool: &PicturePool, (width, height): (u32, u32), n: usize) -> MemoryFrame {
        let stride = width as usize * 4;
        let mut picture = MemoryFrame::new(pool, width, height, PackedFormat::Bgrx, stride, Instant::now()).expect("a picture");
        let at = n * STEP % ROOM;
        for (row, line) in picture.bytes_mut().chunks_mut(stride).enumerate() {
            line.copy_from_slice(&self.bytes[(at + row) * self.stride + at * 4..][..stride]);
        }
        picture
    }
}

fn percentile(times: &[f64], percent: usize) -> f64 {
    let mut sorted = times.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[(sorted.len() * percent).div_ceil(100).clamp(1, sorted.len()) - 1]
}

fn same(a: &I420, b: &I420) -> bool {
    a.planes().iter().zip(b.planes()).all(|(a, b)| (0..a.height).all(|y| a.line(y) == b.line(y)))
}

/// Runs `work` for each picture with the scalar code (`true`) and with this processor's, in turn
/// first, so that neither always finds the picture warmed by the other. Prints a line.
fn measure(name: &str, pictures: usize, csv: &mut String, mut work: impl FnMut(usize, bool) -> (Duration, I420)) {
    let mut times = [Vec::new(), Vec::new()];
    for n in 0..pictures {
        let first = n % 2 == 0;
        let (first_time, first_out) = work(n, first);
        let (second_time, second_out) = work(n, !first);
        assert!(same(&first_out, &second_out), "{name}: the two outputs differ");
        let (scalar, vector) = if first { (first_time, second_time) } else { (second_time, first_time) };
        for (times, time) in times.iter_mut().zip([scalar, vector]) {
            times.push(time.as_secs_f64() * 1e3);
        }
        let _ = writeln!(csv, "{name},{n},{:.1},{:.1}", times[0][n] * 1e3, times[1][n] * 1e3);
    }
    let [scalar, vector] = times;
    let (s, v) = (percentile(&scalar, 50), percentile(&vector, 50));
    println!("{name:<24} {s:>13.3} {:>7.3} {v:>13.3} {:>7.3} {:>12.1}", percentile(&scalar, 95), percentile(&vector, 95), s / v);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let pictures: usize = args.next().map_or(300, |a| a.parse().ok().filter(|&n| n > 0).expect("[pictures] must be a number above 0"));
    let csv_path = args.next();
    let mut csv = String::from("what,picture,scalar_us,used_us\n");

    #[cfg(target_arch = "x86_64")]
    println!("AVX2 detected: {}", std::arch::is_x86_feature_detected!("avx2"));
    println!("{pictures} pictures per size, times in ms");
    println!("what                     scalar median     p95   used median     p95 times faster");
    for (from, to) in CONVERSIONS {
        let scene = Scene::new(from.0, from.1);
        let (packed, planar) = (PicturePool::new(), PicturePool::new());
        let (mut scalar, mut used) = (Converter::scalar(), Converter::new());
        measure(&format!("{}x{} to {}x{}", from.0, from.1, to.0, to.1), pictures, &mut csv, |n, with_scalar| {
            let picture = scene.picture(&packed, from, n);
            let mut out = I420::new(&planar, to.0, to.1).expect("even sizes");
            let converter = if with_scalar { &mut scalar } else { &mut used };
            let start = Instant::now();
            converter.convert(black_box(&picture.packed()), &mut out).expect("a conversion");
            black_box(&out);
            (start.elapsed(), out)
        });
    }

    let scene = Scene::new(CAMERA.0, CAMERA.1);
    let (packed, planar) = (PicturePool::new(), PicturePool::new());
    let (width, height) = quarter_size(CAMERA.0, CAMERA.1);
    let (mut scalar, mut used, mut converter) = (Shrinker::scalar(), Shrinker::new(), Converter::new());
    measure(&format!("layer {}x{} to {width}x{height}", CAMERA.0, CAMERA.1), pictures, &mut csv, |n, with_scalar| {
        let picture = scene.picture(&packed, CAMERA, n);
        let mut large = I420::new(&planar, CAMERA.0, CAMERA.1).expect("even sizes");
        converter.convert(&picture.packed(), &mut large).expect("a conversion");
        let mut out = I420::new(&planar, width, height).expect("even sizes");
        let shrinker = if with_scalar { &mut scalar } else { &mut used };
        let start = Instant::now();
        shrinker.shrink(black_box(&large), &mut out).expect("a smaller picture");
        black_box(&out);
        (start.elapsed(), out)
    });

    if let Some(path) = csv_path {
        std::fs::write(&path, csv).expect("write the CSV");
        println!("raw times: {path}");
    }
}
