use super::*;
use gpui::size;
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, Rgb, RgbImage, Rgba};

fn pixels_of(width: u32, height: u32) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        Rgba([(x * 7) as u8, (y * 11) as u8, (x ^ y) as u8, 255])
    })
}

fn encoded(image: &RgbaImage, kind: PictureKind) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    if kind == PictureKind::Jpeg {
        DynamicImage::ImageRgba8(image.clone())
            .into_rgb8()
            .write_to(&mut out, kind.format())
            .expect("a JPEG is written");
    } else {
        image
            .write_to(&mut out, kind.format())
            .expect("a picture is written");
    }
    out.into_inner()
}

fn gif(width: u32, height: u32, delays_ms: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new_with_speed(&mut out, 30);
        encoder.set_repeat(Repeat::Infinite).expect("repeat is set");
        for (i, ms) in delays_ms.iter().enumerate() {
            let shade = (i * 40 % 256) as u8;
            let frame = RgbaImage::from_pixel(width, height, Rgba([shade, 255 - shade, 60, 255]));
            encoder
                .encode_frame(Frame::from_parts(
                    frame,
                    0,
                    0,
                    Delay::from_numer_denom_ms(*ms, 1),
                ))
                .expect("a frame is written");
        }
    }
    out
}

fn chunk(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = name.to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// An animated WebP put together from lossless stills, since the encoder writes stills only.
fn webp_animation(width: u32, height: u32, delays_ms: &[u32]) -> Vec<u8> {
    let three = |value: u32| value.to_le_bytes()[..3].to_vec();
    let mut body = b"WEBP".to_vec();
    let mut header = vec![0b0000_0010, 0, 0, 0];
    header.extend(three(width - 1));
    header.extend(three(height - 1));
    body.extend(chunk(b"VP8X", &header));
    body.extend(chunk(b"ANIM", &[0; 6]));
    for (i, ms) in delays_ms.iter().enumerate() {
        let shade = (i * 40 % 256) as u8;
        let still = encoded(
            &RgbaImage::from_pixel(width, height, Rgba([shade, 255 - shade, 60, 255])),
            PictureKind::WebP,
        );
        let mut frame = vec![0; 6];
        frame.extend(three(width - 1));
        frame.extend(three(height - 1));
        frame.extend(three(*ms));
        frame.push(0b0000_0010);
        // What follows the still's own RIFF header is its image chunk.
        frame.extend(&still[12..]);
        body.extend(chunk(b"ANMF", &frame));
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

fn device(width: i32, height: i32) -> Size<DevicePixels> {
    size(DevicePixels(width), DevicePixels(height))
}

fn frame_size(picture: &Picture) -> (i32, i32) {
    let size = picture.image.size(0);
    (size.width.0, size.height.0)
}

const KINDS: [PictureKind; 4] = [
    PictureKind::Png,
    PictureKind::Jpeg,
    PictureKind::WebP,
    PictureKind::Gif,
];

/// A PNG header and nothing else that says it is `width` x `height`.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                (crc >> 1) ^ (0xedb8_8320 * (crc & 1))
            })
        })
    }
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(13u32.to_be_bytes());
    out.extend(&ihdr);
    out.extend(crc(&ihdr).to_be_bytes());
    // An empty data chunk: the decoder reads up to it before it calls the header complete.
    out.extend(0u32.to_be_bytes());
    out.extend(b"IDAT");
    out.extend(crc(b"IDAT").to_be_bytes());
    out
}

#[test]
fn a_picture_is_known_by_its_bytes_and_nothing_else_is_one() {
    for kind in KINDS {
        let bytes = encoded(&pixels_of(9, 5), kind);
        assert_eq!(picture_kind(&bytes), Some(kind));
        let header = picture_header(&bytes).expect("the header reads");
        assert_eq!((header.kind, header.width, header.height), (kind, 9, 5));
        assert_eq!(decode_full(&bytes).expect("it decodes").kind, kind);
    }
    for other in [
        &b""[..],
        b"photo.png",
        b"BM\x00\x00\x00\x00",
        b"RIFF\x00\x00\x00\x00WAVEfmt ",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    ] {
        assert_eq!(picture_kind(other), None);
        assert_eq!(
            decode_for_box(other, device(10, 10)).unwrap_err(),
            PictureError::NotAPicture
        );
        assert_eq!(decode_full(other).unwrap_err(), PictureError::NotAPicture);
    }
}

#[test]
fn the_feed_refuses_a_header_over_the_side_limit_through_the_decoders_limits() {
    for (width, height) in [(4097, 1), (1, 4097), (60_000, 60_000)] {
        let bytes = png_header(width, height);
        // The decoder is refused as it is opened, before there is anywhere to put pixels.
        let refused = open(&bytes, PictureKind::Png, feed_limits()).err();
        assert_eq!(refused, Some(PictureError::TooLarge), "{width}x{height}");
        assert_eq!(
            decode_for_box(&bytes, device(400, 300)).unwrap_err(),
            PictureError::TooLarge
        );
    }
    // The same header at the limit is let through and fails only for having no pixels.
    let at_limit = png_header(4096, 4096);
    assert!(open(&at_limit, PictureKind::Png, feed_limits()).is_ok());
    assert!(matches!(
        decode_for_box(&at_limit, device(400, 300)),
        Err(PictureError::Damaged(_))
    ));
}

#[test]
fn an_animation_over_the_side_limit_is_refused_by_its_header() {
    let mut bytes = gif(4, 4, &[100, 100]);
    bytes[6..8].copy_from_slice(&4097u16.to_le_bytes());
    assert_eq!(
        decode_for_box(&bytes, device(400, 300)).unwrap_err(),
        PictureError::TooLarge
    );
    let mut webp = webp_animation(4, 4, &[100, 100]);
    webp[24..27].copy_from_slice(&4096u32.to_le_bytes()[..3]);
    assert_eq!(
        decode_for_box(&webp, device(400, 300)).unwrap_err(),
        PictureError::TooLarge
    );
}

#[test]
fn the_viewer_scales_a_large_picture_to_fit_and_refuses_one_too_heavy_to_decode() {
    let wide = encoded(&pixels_of(5000, 10), PictureKind::Png);
    let picture = decode_full(&wide).expect("it decodes");
    assert_eq!(frame_size(&picture), (4096, 8));
    assert_eq!((picture.width, picture.height), (5000, 10));

    assert_eq!(
        decode_full(&png_header(60_000, 60_000)).unwrap_err(),
        PictureError::TooLarge
    );
}

#[test]
fn a_picture_is_decoded_at_once_or_twice_its_size_on_screen_with_its_proportions_kept() {
    let bytes = encoded(&pixels_of(1200, 600), PictureKind::Png);
    let cases = [
        // Limited by its width, then by its height.
        (device(100, 100), (200, 100)),
        (device(400, 50), (200, 100)),
        (device(600, 300), (1200, 600)),
        // Not twice as large as its box: exactly as it is shown, not somewhere in between.
        (device(601, 400), (601, 301)),
        (device(1199, 5000), (1199, 600)),
        // Within its box: left as it is, and never enlarged.
        (device(1200, 600), (1200, 600)),
        (device(5000, 5000), (1200, 600)),
        // A box of nothing still gives a picture.
        (device(0, 0), (2, 2)),
    ];
    for (shown_in, expected) in cases {
        let picture = decode_for_box(&bytes, shown_in).expect("it decodes");
        assert_eq!(frame_size(&picture), expected, "{shown_in:?}");
        assert_eq!((picture.width, picture.height), (1200, 600));
    }
}

/// Light where `line` says so, on dark.
fn lined(width: u32, height: u32, line: impl Fn(u32, u32) -> bool) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        let light = if line(x, y) { 240 } else { 20 };
        Rgba([light, light, light, 255])
    })
}

/// What the graphics card makes of a copy drawn `to` pixels large, its corners on whole pixels: for
/// each pixel the four of the copy around its middle, weighted by how near they are.
fn drawn(copy: &RgbaImage, to: (u32, u32)) -> Vec<f32> {
    let around = |at: u32, to: u32, from: u32| {
        let middle = (at as f32 + 0.5) * from as f32 / to as f32 - 0.5;
        let middle = middle.clamp(0.0, from as f32 - 1.0);
        let first = middle as u32;
        let share = middle - first as f32;
        [(first, 1.0 - share), ((first + 1).min(from - 1), share)]
    };
    let mut out = Vec::new();
    for y in 0..to.1 {
        for x in 0..to.0 {
            let mut sum = 0.0;
            for (row, across) in around(y, to.1, copy.height()) {
                for (column, along) in around(x, to.0, copy.width()) {
                    sum += f32::from(copy.get_pixel(column, row).0[0]) * across * along;
                }
            }
            out.push(sum);
        }
    }
    out
}

/// The most a pixel is off from the average of all the original has there.
fn worst(copy: &RgbaImage, original: &DynamicImage, to: (u32, u32)) -> f32 {
    let right = shrink(original, to.0, to.1).into_rgba8();
    let off = drawn(copy, to).into_iter().zip(right.pixels());
    off.map(|(got, right)| (got - f32::from(right.0[0])).abs())
        .fold(0.0, f32::max)
}

/// Lines as thin as can be, at every scale of a display, for pictures of several shapes: also one that
/// is not twice as large as its box.
#[test]
fn fine_lines_are_drawn_from_the_copy_as_the_original_has_them() {
    for (width, height) in [(1024, 1024), (900, 1300), (1300, 420), (600, 500)] {
        let lines = lined(width, height, |x, y| {
            x % 16 < 2 || y % 16 < 2 || (x + 2 * y) % 24 < 3
        });
        let original = DynamicImage::ImageRgba8(lines.clone());
        let bytes = encoded(&lines, PictureKind::Png);
        for scale in [1.0_f32, 1.5, 2.0] {
            let room = device((378.0 * scale) as i32, (258.0 * scale) as i32);
            let picture = decode_for_box(&bytes, room).expect("it decodes");
            let mut pixels = picture.image.as_bytes(0).expect("a frame").to_vec();
            swap_red_and_blue(&mut pixels);
            let (copy_width, copy_height) = frame_size(&picture);
            let copy = RgbaImage::from_raw(copy_width as u32, copy_height as u32, pixels)
                .expect("it is whole");
            let fit = (room.width.0 as f32 / width as f32)
                .min(room.height.0 as f32 / height as f32)
                .min(1.0);
            let to = (
                (width as f32 * fit).round() as u32,
                (height as f32 * fit).round() as u32,
            );
            let off = worst(&copy, &original, to);
            assert!(off < 2.0, "{width} x {height} at {scale}: {off}");
        }
    }
    // The same measure sees a copy that is a little more than twice as large as it is drawn.
    let original = DynamicImage::ImageRgba8(lined(1024, 1024, |x, _| x % 16 < 2));
    let copy = shrink(&original, 520, 520).into_rgba8();
    assert!(worst(&copy, &original, (258, 258)) > 20.0);
}

#[test]
fn shrinking_averages_what_each_pixel_covers_and_ignores_the_colour_of_transparent_ones() {
    let mut image = RgbaImage::from_pixel(4, 2, Rgba([0, 0, 0, 255]));
    for y in 0..2 {
        image.put_pixel(0, y, Rgba([200, 100, 40, 255]));
        image.put_pixel(1, y, Rgba([100, 50, 20, 255]));
        image.put_pixel(2, y, Rgba([240, 10, 10, 255]));
        // White, but transparent: only the coverage may change.
        image.put_pixel(3, y, Rgba([255, 255, 255, 0]));
    }
    let small = shrink(&DynamicImage::ImageRgba8(image), 2, 1).into_rgba8();
    assert_eq!(small.get_pixel(0, 0), &Rgba([150, 75, 30, 255]));
    assert_eq!(small.get_pixel(1, 0), &Rgba([240, 10, 10, 128]));

    // Sides that do not divide evenly keep a flat colour flat, up to the last row and column.
    let flat = DynamicImage::ImageRgb8(RgbImage::from_pixel(101, 67, Rgb([12, 200, 99])));
    let small = shrink(&flat, 37, 23).into_rgba8();
    assert!(small.pixels().all(|p| p == &Rgba([12, 200, 99, 255])));
}

#[test]
fn an_animation_keeps_its_frames_and_their_delays() {
    for bytes in [
        gif(6, 4, &[50, 120, 300]),
        webp_animation(6, 4, &[50, 120, 300]),
    ] {
        let picture = decode_for_box(&bytes, device(6, 4)).expect("it decodes");
        assert!(picture.is_animated());
        assert_eq!(picture.image.frame_count(), 3);
        let delays: Vec<_> = (0..3)
            .map(|i| picture.image.frame_duration(i).as_millis())
            .collect();
        assert_eq!(delays, [50, 120, 300], "{:?}", picture.kind);
        // Each frame is its own picture, in playing order.
        let greens: Vec<_> = (0..3)
            .map(|i| picture.image.as_bytes(i).expect("a frame")[1])
            .collect();
        assert!(greens[0] > greens[1] && greens[1] > greens[2], "{greens:?}");
    }
}

#[test]
fn an_animation_is_decoded_at_its_box() {
    let picture = decode_for_box(&gif(80, 40, &[50, 50]), device(20, 20)).expect("it decodes");
    assert_eq!(picture.image.frame_count(), 2);
    for frame in 0..2 {
        assert_eq!(picture.image.size(frame), device(20, 10));
    }
    assert_eq!((picture.width, picture.height), (80, 40));
}

#[test]
fn a_frame_without_a_usable_delay_is_shown_for_a_tenth_of_a_second() {
    let picture = decode_full(&gif(2, 2, &[0, 10, 20])).expect("it decodes");
    let delays: Vec<_> = (0..3)
        .map(|i| picture.image.frame_duration(i).as_millis())
        .collect();
    assert_eq!(delays, [100, 100, 20]);
}

#[test]
fn an_animation_with_too_many_frames_shows_its_first() {
    let all = decode_full(&gif(2, 2, &[20; 120])).expect("it decodes");
    assert_eq!(all.image.frame_count(), 120);
    let first = decode_full(&gif(2, 2, &[20; 121])).expect("it decodes");
    assert_eq!(first.image.frame_count(), 1);
    assert_eq!(first.image.as_bytes(0), all.image.as_bytes(0));
    let webp = decode_full(&webp_animation(2, 2, &[20; 121])).expect("it decodes");
    assert_eq!(webp.image.frame_count(), 1);
}

#[test]
fn an_animation_too_heavy_at_the_size_it_is_kept_shows_its_first_frame() {
    // Five frames of 16 MB each: over the budget as they are, far under it in a small box.
    let bytes = gif(2000, 2000, &[50; 5]);
    let full = decode_full(&bytes).expect("it decodes");
    assert_eq!(full.image.frame_count(), 1);
    assert_eq!(frame_size(&full), (2000, 2000));
    let small = decode_for_box(&bytes, device(100, 100)).expect("it decodes");
    assert_eq!(small.image.frame_count(), 5);
}

#[test]
fn a_cut_file_is_an_error_at_every_length() {
    let mut files: Vec<_> = [PictureKind::Png, PictureKind::WebP, PictureKind::Gif]
        .iter()
        .map(|kind| (*kind, encoded(&pixels_of(12, 9), *kind)))
        .collect();
    files.push((PictureKind::Gif, gif(6, 4, &[50, 120, 300])));
    files.push((PictureKind::WebP, webp_animation(6, 4, &[50, 120, 300])));
    for (kind, bytes) in files {
        // PNG: what follows the pixels is its closing chunk; GIF: one closing byte. Without
        // them every pixel is there.
        let closing = match kind {
            PictureKind::Png => 16,
            PictureKind::Gif => 1,
            PictureKind::Jpeg | PictureKind::WebP => 0,
        };
        for length in 0..bytes.len() {
            let cut = &bytes[..length];
            let results = [
                decode_for_box(cut, device(5, 5)).is_err(),
                decode_full(cut).is_err(),
                prepare_avatar(cut).is_err() || kind == PictureKind::Gif,
            ];
            let _ = picture_header(cut);
            if length < bytes.len() - closing {
                assert_eq!(
                    results,
                    [true; 3],
                    "{kind:?} cut at {length}/{}",
                    bytes.len()
                );
            }
        }
    }
}

/// JPEGs of several shapes: colour and grey, detailed and flat, sides that fill their last blocks
/// and that do not.
fn jpegs() -> Vec<Vec<u8>> {
    let flat = RgbaImage::from_pixel(40, 24, Rgba([90, 120, 30, 255]));
    let mut files: Vec<_> = [pixels_of(12, 9), pixels_of(16, 16), pixels_of(61, 35), flat]
        .iter()
        .map(|image| encoded(image, PictureKind::Jpeg))
        .collect();
    let grey = DynamicImage::ImageRgba8(pixels_of(33, 20)).into_luma8();
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 90)
        .encode_image(&grey)
        .expect("a grey JPEG is written");
    files.push(bytes);
    files
}

#[test]
fn a_jpeg_is_shown_without_its_end_marker_but_not_without_any_of_its_data() {
    for bytes in jpegs() {
        assert!(bytes.ends_with(&END_OF_JPEG));
        let data_ends = bytes.len() - 2;
        let whole = decode_full(&bytes).expect("it decodes");
        for length in 0..bytes.len() {
            let cut = &bytes[..length];
            let _ = picture_header(cut);
            let shown = decode_full(cut);
            if length < data_ends {
                assert!(shown.is_err(), "shown, cut at {length}/{}", bytes.len());
                assert!(decode_for_box(cut, device(5, 5)).is_err());
                assert!(prepare_avatar(cut).is_err());
            } else {
                let shown = shown.expect("only the end marker is missing");
                assert_eq!(frame_size(&shown), frame_size(&whole));
                assert_eq!(shown.image.as_bytes(0), whole.image.as_bytes(0));
            }
        }
    }
}

#[test]
fn a_thumbnail_in_the_header_does_not_make_a_cut_jpeg_whole() {
    let bytes = encoded(&pixels_of(61, 35), PictureKind::Jpeg);
    // The header block cameras put one in, here with nothing of it but its end marker.
    let mut with_thumbnail = bytes[..2].to_vec();
    with_thumbnail.extend([0xff, 0xe1, 0, 6, 0xff, 0xd9, 0, 0]);
    with_thumbnail.extend(&bytes[2..]);
    assert!(decode_full(&with_thumbnail).is_ok());
    let half = with_thumbnail.len() * 3 / 4;
    assert!(decode_full(&with_thumbnail[..half]).is_err());
}

#[test]
fn a_jpeg_in_several_passes_needs_its_end_marker() {
    let mut bytes = encoded(&pixels_of(16, 16), PictureKind::Jpeg);
    bytes.truncate(bytes.len() - 2);
    assert!(jpeg_scan(&bytes).expect("it has a scan").is_only_one);
    let frame = bytes
        .windows(2)
        .position(|pair| pair == [0xff, 0xc0])
        .expect("it has a frame header");
    // The marker of a progressive frame.
    bytes[frame + 1] = 0xc2;
    assert!(!jpeg_scan(&bytes).expect("it has a scan").is_only_one);
    assert!(decode_full(&bytes).is_err());
}

#[test]
fn a_corrupt_file_never_panics() {
    let mut files: Vec<_> = KINDS
        .iter()
        .map(|kind| encoded(&pixels_of(12, 9), *kind))
        .collect();
    files.push(gif(6, 4, &[50, 120, 300]));
    files.push(webp_animation(6, 4, &[50, 120, 300]));
    for bytes in files {
        for at in 0..bytes.len() {
            for flip in [0x01, 0xff] {
                let mut bad = bytes.clone();
                bad[at] ^= flip;
                let _ = picture_header(&bad);
                let _ = decode_for_box(&bad, device(5, 5));
            }
        }
    }
}

/// A GIF whose header gives this size, over a picture of one pixel. Its signature is right, which is
/// all that tells it from another file where it is uploaded.
fn gif_that_says(width: u16, height: u16) -> Vec<u8> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend(width.to_le_bytes());
    gif.extend(height.to_le_bytes());
    // Two colours, then the picture, and the end.
    gif.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    gif.extend([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3b]);
    gif
}

#[test]
fn a_picture_without_a_width_or_a_height_is_refused() {
    assert!(decode_full(&gif_that_says(1, 1)).is_ok());
    for (width, height) in [(0, 1000), (1000, 0), (0, 0)] {
        let gif = gif_that_says(width, height);
        let said = Err(PictureError::Damaged("it has no size".into()));
        assert_eq!(picture_header(&gif).map(|_| ()), said, "{width} x {height}");
        for shown_in in [device(378, 258), device(1, 1)] {
            assert_eq!(decode_for_box(&gif, shown_in).map(|_| ()), said);
        }
        assert_eq!(decode_full(&gif).map(|_| ()), said);
        assert_eq!(decode_first_frame(&gif).map(|_| ()), said);
        assert_eq!(prepare_avatar(&gif).map(|_| ()), said);
    }
}

#[test]
fn a_panic_over_a_pictures_bytes_is_a_damaged_picture() {
    let failed = or_damaged(|| -> Result<(), _> { panic!("a decoder that panics") });
    assert!(
        matches!(failed, Err(PictureError::Damaged(_))),
        "{failed:?}"
    );
    assert_eq!(or_damaged(|| Ok(7)), Ok(7));
}

#[test]
fn a_photo_is_turned_the_way_the_camera_was_held() {
    // Left half red, right half blue, and a tag that says to turn it a quarter clockwise.
    let photo = RgbImage::from_fn(32, 16, |x, _| {
        if x < 16 {
            Rgb([230, 20, 20])
        } else {
            Rgb([20, 20, 230])
        }
    });
    let mut tiff = b"II*\0\x08\0\0\0\x01\0".to_vec();
    tiff.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 95);
    encoder.set_exif_metadata(tiff).expect("the tag is taken");
    encoder
        .write_image(photo.as_raw(), 32, 16, ExtendedColorType::Rgb8)
        .expect("a JPEG is written");

    let header = picture_header(&bytes).expect("the header reads");
    assert_eq!((header.width, header.height), (16, 32));
    for shown_in in [device(16, 32), device(4, 100)] {
        let picture = decode_for_box(&bytes, shown_in).expect("it decodes");
        assert_eq!((picture.width, picture.height), (16, 32));
        let (width, height) = frame_size(&picture);
        assert_eq!(height, width * 2);
        let pixels = picture.image.as_bytes(0).expect("a frame");
        let (top, bottom) = (&pixels[..4], &pixels[pixels.len() - 4..]);
        assert!(top[2] > 180 && top[0] < 80, "red on top: {top:?}");
        assert!(bottom[0] > 180 && bottom[2] < 80, "blue below: {bottom:?}");
    }
}

/// What an uploaded profile picture shows.
fn uploaded(avatar: &PreparedAvatar) -> RgbaImage {
    assert_eq!(picture_kind(&avatar.bytes), Some(avatar.kind));
    let decoded = image::load_from_memory(&avatar.bytes).expect("the upload decodes");
    assert_eq!((decoded.width(), decoded.height()), (256, 256));
    decoded.into_rgba8()
}

#[test]
fn a_profile_picture_is_the_middle_square_at_its_upload_size() {
    // Red, a green square in the middle, red.
    let wide = RgbaImage::from_fn(900, 300, |x, _| {
        if (300..600).contains(&x) {
            Rgba([10, 200, 30, 255])
        } else {
            Rgba([200, 10, 10, 255])
        }
    });
    let small = RgbaImage::from_pixel(20, 31, Rgba([10, 200, 30, 255]));
    for image in [wide, small] {
        let avatar = prepare_avatar(&encoded(&image, PictureKind::Png)).expect("it is prepared");
        for pixel in uploaded(&avatar).pixels() {
            let close = |at: usize, value: u8| pixel.0[at].abs_diff(value) <= 3;
            assert!(close(0, 10) && close(1, 200) && close(2, 30), "{pixel:?}");
        }
    }

    let moving = gif(30, 20, &[50, 50]);
    let avatar = prepare_avatar(&moving).expect("it is prepared");
    assert_eq!((avatar.kind, avatar.bytes), (PictureKind::Gif, moving));
    assert_eq!(
        prepare_avatar(b"hello").unwrap_err(),
        PictureError::NotAPicture
    );
}

#[test]
fn a_profile_picture_is_a_jpeg_unless_some_of_it_is_transparent() {
    // Without an alpha channel, and with one that hides nothing.
    let mut image = pixels_of(500, 300);
    for kind in [PictureKind::Jpeg, PictureKind::Png] {
        let avatar = prepare_avatar(&encoded(&image, kind)).expect("it is prepared");
        assert_eq!(avatar.kind, PictureKind::Jpeg, "from {kind:?}");
        uploaded(&avatar);
    }

    // One pixel, too little to be seen in the smaller picture, still counts.
    image.put_pixel(250, 150, Rgba([0, 0, 0, 254]));
    let avatar = prepare_avatar(&encoded(&image, PictureKind::Png)).expect("it is prepared");
    assert_eq!(avatar.kind, PictureKind::WebP);
    uploaded(&avatar);

    let clear = RgbaImage::from_pixel(300, 300, Rgba([10, 200, 30, 0]));
    let avatar = prepare_avatar(&encoded(&clear, PictureKind::Png)).expect("it is prepared");
    assert_eq!(avatar.kind, PictureKind::WebP);
    assert!(uploaded(&avatar).pixels().all(|pixel| pixel.0[3] == 0));
}

#[test]
fn a_picture_survives_being_written_as_png() {
    let mut image = pixels_of(23, 17);
    image.put_pixel(3, 3, Rgba([90, 60, 30, 77]));
    let decoded = decode_full(&encoded(&image, PictureKind::WebP)).expect("it decodes");
    let png = encode_png(&decoded.image).expect("it is written");
    assert_eq!(picture_kind(&png), Some(PictureKind::Png));
    let back = image::load_from_memory(&png)
        .expect("the PNG decodes")
        .into_rgba8();
    assert_eq!(back, image);
}

#[test]
fn the_size_told_for_a_box_is_the_size_a_still_is_decoded_to() {
    for (width, height) in [(1200, 1200), (600, 500), (40, 30), (900, 1300)] {
        let bytes = encoded(&RgbaImage::new(width, height), PictureKind::Png);
        for room in [
            device(378, 258),
            device(568, 388),
            device(756, 516),
            device(40, 40),
        ] {
            let picture = decode_for_box(&bytes, room).expect("it decodes");
            let (told_width, told_height) = still_size_for_box(width, height, room);
            let told = (told_width as i32, told_height as i32);
            assert_eq!(frame_size(&picture), told, "{width} x {height} in {room:?}");
        }
    }
}
