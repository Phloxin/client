//! A profile picture cut where its frame stands.

use image::{Rgb, RgbImage, Rgba};

use super::*;

fn png(image: impl Into<DynamicImage>) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let image: DynamicImage = image.into();
    image.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn cut(bytes: &[u8], zoom: f32, x: f32, y: f32) -> (PictureKind, RgbaImage) {
    let avatar = prepare_avatar_at(bytes, Crop { zoom, x, y }).unwrap();
    let image = image::load_from_memory(&avatar.bytes).unwrap().into_rgba8();
    assert_eq!(image.dimensions(), (AVATAR_SIDE, AVATAR_SIDE));
    (avatar.kind, image)
}

fn close(pixel: &Rgba<u8>, to: [u8; 3]) -> bool {
    let near = |at: usize| pixel.0[at].abs_diff(to[at]) <= 12;
    pixel.0[3] == 255 && (0..3).all(near)
}

const RED: [u8; 3] = [200, 20, 20];
const GREEN: [u8; 3] = [20, 200, 20];
const BLUE: [u8; 3] = [20, 20, 200];

/// Three squares side by side.
fn wide() -> RgbImage {
    RgbImage::from_fn(900, 300, |x, _| Rgb([RED, GREEN, BLUE][x as usize / 300]))
}

#[test]
fn the_square_is_cut_where_the_frame_stands() {
    let wide = png(wide());
    for (x, color) in [(256.0, RED), (0.0, GREEN), (-256.0, BLUE)] {
        let (kind, avatar) = cut(&wide, 1.0, x, 0.0);
        assert_eq!(kind, PictureKind::Jpeg);
        assert!(avatar.pixels().all(|pixel| close(pixel, color)), "{x}");
    }
    // Half of two of them.
    let (_, avatar) = cut(&wide, 1.0, 128.0, 0.0);
    assert!(close(avatar.get_pixel(100, 128), RED));
    assert!(close(avatar.get_pixel(156, 128), GREEN));
}

#[test]
fn what_a_picture_leaves_free_of_the_frame_is_transparent() {
    // 192 of the 256 pixels wide, a third of that high.
    let (kind, avatar) = cut(&png(wide()), 0.25, 0.0, 0.0);
    assert_eq!(kind, PictureKind::WebP);
    assert!(close(avatar.get_pixel(40, 128), RED));
    assert!(close(avatar.get_pixel(128, 128), GREEN));
    assert!(close(avatar.get_pixel(216, 128), BLUE));
    for (x, y) in [(30, 128), (226, 128), (128, 94), (128, 161), (0, 0)] {
        assert_eq!(avatar.get_pixel(x, y).0[3], 0, "{x} {y}");
    }
}

#[test]
fn a_picture_that_covers_the_frame_leaves_no_gap_at_any_zoom_and_place() {
    for (width, height) in [(3, 7), (255, 257), (1000, 333), (1, 400)] {
        let picture = png(RgbImage::from_pixel(width, height, Rgb(GREEN)));
        for zoom in [1.0, 1.013, 1.7, 3.99, 4.0] {
            for (x, y) in [(0.0, 0.0), (9999.0, -9999.0), (-9999.0, 9999.0), (3.3, 0.7)] {
                let crop = Crop { zoom, x, y }.kept_in(width, height, AVATAR_SIDE as f32);
                let avatar = prepare_avatar_at(&picture, crop).unwrap();
                assert_eq!(avatar.kind, PictureKind::Jpeg, "{width}x{height} {crop:?}");
            }
        }
    }
}

#[test]
fn a_part_of_a_turned_picture_is_found_in_what_is_stored() {
    let stored = RgbaImage::from_fn(7, 5, |x, y| Rgba([x as u8, y as u8, 9, 255]));
    for exif in 1..=8 {
        let orientation = Orientation::from_exif(exif).unwrap();
        let mut whole = DynamicImage::ImageRgba8(stored.clone());
        whole.apply_orientation(orientation);
        let shown = (whole.width(), whole.height());
        let part = (1, 2, 3, 2);
        let (left, top, width, height) = as_stored(orientation, shown, part);
        let cut = image::imageops::crop_imm(&stored, left, top, width, height).to_image();
        let mut cut = DynamicImage::ImageRgba8(cut);
        cut.apply_orientation(orientation);
        assert_eq!(cut, whole.crop_imm(1, 2, 3, 2), "{orientation:?}");
    }
}

#[test]
fn the_picture_to_choose_on_is_as_large_as_it_is_drawn_and_a_moving_one_stands_still() {
    let picture = decode_to_crop(&png(RgbImage::new(4000, 2000))).unwrap();
    assert_eq!((picture.width, picture.height), (4000, 2000));
    let held = picture.image.size(0);
    assert_eq!((held.width.0, held.height.0), (1024, 512));
    // One larger than what the feed takes, and a small one that is not blown up.
    assert!(decode_to_crop(&png(RgbImage::new(5000, 20))).is_ok());
    let small = decode_to_crop(&png(RgbImage::new(20, 10))).unwrap();
    assert_eq!(small.image.size(0).width.0, 20);
    assert_eq!(
        decode_to_crop(b"text").unwrap_err(),
        PictureError::NotAPicture
    );
}

#[test]
fn a_moving_picture_is_not_cut() {
    let mut gif = Vec::new();
    let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
    for shade in [10, 200] {
        let frame = RgbaImage::from_pixel(8, 6, Rgba([shade, 0, 0, 255]));
        encoder.encode_frame(Frame::new(frame)).unwrap();
    }
    drop(encoder);
    let crop = Crop {
        zoom: 2.0,
        ..Crop::default()
    };
    let avatar = prepare_avatar_at(&gif, crop).unwrap();
    assert_eq!((avatar.kind, avatar.bytes), (PictureKind::Gif, gif));
}
