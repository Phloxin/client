//! What decoding a large photo for the feed costs: time, and the most memory held at once. Given a
//! photo's path, also how large it is as a profile picture, opaque and with a transparent pixel.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use gpui::{DevicePixels, size};
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

struct Counting;

static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

fn grew(bytes: usize) {
    MOST.fetch_max(HELD.fetch_add(bytes, Relaxed) + bytes, Relaxed);
}

// SAFETY: every call goes to the system allocator unchanged; only sizes are counted beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's guarantees are passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's guarantees are passed on.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Relaxed);
        // SAFETY: the caller's guarantees are passed on.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn main() {
    if let Some(path) = std::env::args().nth(1) {
        avatar_sizes(&std::fs::read(path).expect("the photo reads"));
    }
    let photo = RgbImage::from_fn(4096, 4096, |x, y| {
        let noise = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 27;
        Rgb([
            (x / 16) as u8,
            (y / 16) as u8,
            ((x + y) / 32) as u8 ^ noise as u8,
        ])
    });
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&photo)
        .expect("a JPEG is written");
    drop(photo);
    println!(
        "4096 x 4096 JPEG of {} KiB into 400 x 300:",
        jpeg.len() / 1024
    );
    for _ in 0..5 {
        let before = HELD.load(Relaxed);
        MOST.store(before, Relaxed);
        let begun = Instant::now();
        let picture =
            pylon_ui::decode_for_box(&jpeg, size(DevicePixels(400), DevicePixels(300))).unwrap();
        let took = begun.elapsed();
        println!(
            "{:.0} ms, at most {:.1} MiB held, kept at {:?}",
            took.as_secs_f64() * 1000.0,
            (MOST.load(Relaxed) - before) as f64 / f64::from(1 << 20),
            picture.image.size(0),
        );
    }
}

fn avatar_sizes(photo: &[u8]) {
    let opaque = pylon_ui::prepare_avatar(photo).unwrap();
    let mut image = image::load_from_memory(photo).unwrap().into_rgba8();
    let (width, height) = image.dimensions();
    image.get_pixel_mut(width / 2, height / 2).0[3] = 254;
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let transparent = pylon_ui::prepare_avatar(&png.into_inner()).unwrap();
    println!("a {width} x {height} photo as a profile picture:");
    for avatar in [opaque, transparent] {
        println!("{:?}: {} bytes", avatar.kind, avatar.bytes.len());
    }
}
