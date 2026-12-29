use std::io::Cursor;
use std::sync::Arc;

use gpui::{Context, DevicePixels, RenderImage, Window, div, img, prelude::*, px, size};
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, DynamicImage, Frame, ImageFormat, Rgba, RgbaImage};
use pylon_ui::{Picture, decode_for_box, decode_full, theme};

use super::{flag, section};

/// Pictures made here, encoded and decoded again as an attachment's would be.
pub struct Pictures {
    moving: Picture,
    stills: Vec<(&'static str, Picture)>,
}

fn encode(image: &RgbaImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let image = DynamicImage::ImageRgba8(image.clone());
    let image = if format == ImageFormat::Jpeg {
        DynamicImage::ImageRgb8(image.into_rgb8())
    } else {
        image
    };
    image.write_to(&mut out, format).expect("it is encoded");
    out.into_inner()
}

/// Rings and a grid of thin lines, which show a careless downscale at once.
fn pattern(width: u32, height: u32) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        let (dx, dy) = (
            f64::from(x) - f64::from(width) / 2.0,
            f64::from(y) - f64::from(height) / 2.0,
        );
        let distance = dx.hypot(dy) / f64::from(width);
        let wave = ((distance * 60.0).sin() * 60.0 + 120.0) as u8;
        let line = x % (width / 16) < width / 400 || y % (width / 16) < width / 400;
        if line {
            Rgba([233, 237, 241, 255])
        } else {
            Rgba([wave, (wave / 2).saturating_add(40), 90, 255])
        }
    })
}

/// A face for avatars and tabs.
pub fn portrait() -> Arc<RenderImage> {
    let face = RgbaImage::from_fn(96, 96, |x, y| {
        let from = |cx: f32, cy: f32| (x as f32 - cx).hypot(y as f32 - cy);
        if from(34.0, 40.0) < 7.0 || from(62.0, 40.0) < 7.0 {
            Rgba([24, 30, 40, 255])
        } else if from(48.0, 48.0) < 36.0 {
            Rgba([240, 190, 140, 255])
        } else {
            Rgba([90, 120, 200, 255])
        }
    });
    decode_full(&encode(&face, ImageFormat::Png))
        .expect("it decodes")
        .image
}

/// A bar that crosses the picture in 24 frames of 80 ms.
fn moving_gif() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new_with_speed(&mut out, 20);
        encoder.set_repeat(Repeat::Infinite).expect("it repeats");
        for step in 0..24u32 {
            let frame = RgbaImage::from_fn(480, 270, |x, y| {
                if x / 20 == step {
                    Rgba([240, 166, 60, 255])
                } else if y / 27 % 2 == 0 {
                    Rgba([36, 44, 53, 255])
                } else {
                    Rgba([48, 58, 70, 255])
                }
            });
            encoder
                .encode_frame(Frame::from_parts(
                    frame,
                    0,
                    0,
                    Delay::from_numer_denom_ms(80, 1),
                ))
                .expect("a frame is encoded");
        }
    }
    out
}

impl Pictures {
    pub fn new(window: &mut Window, _: &mut Context<Self>) -> Self {
        let device = |side: f32| DevicePixels((side * window.scale_factor()).ceil() as i32);
        let shown_in = size(device(320.0), device(240.0));
        let decode = |bytes: &[u8]| decode_for_box(bytes, shown_in).expect("it decodes");
        let large = pattern(3200, 2000);
        let mut clear = pattern(640, 400);
        for (x, y, pixel) in clear.enumerate_pixels_mut() {
            let distance = (f64::from(x) - 320.0).hypot(f64::from(y) - 200.0);
            pixel.0[3] = (255.0 - distance).clamp(0.0, 255.0) as u8;
        }
        let stills = if flag("--measure") {
            Vec::new()
        } else {
            vec![
                (
                    "JPEG, 3200 x 2000",
                    decode(&encode(&large, ImageFormat::Jpeg)),
                ),
                (
                    "PNG, half transparent",
                    decode(&encode(&clear, ImageFormat::Png)),
                ),
                (
                    "WebP, smaller than its box",
                    decode(&encode(&pattern(160, 100), ImageFormat::WebP)),
                ),
            ]
        };
        Self {
            moving: decode(&moving_gif()),
            stills,
        }
    }
}

impl Render for Pictures {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let still = !flag("--still");
        let picture = |picture: &Picture| {
            let scale = (320.0 / picture.width as f32)
                .min(240.0 / picture.height as f32)
                .min(1.0);
            img(picture.image.clone())
                .w(px(picture.width as f32 * scale))
                .h(px(picture.height as f32 * scale))
                .rounded(px(theme::RADIUS_MD))
        };
        // An element with an id is what plays; without one the first frame stays.
        let moving = if still {
            picture(&self.moving).id("moving").into_any_element()
        } else {
            picture(&self.moving).into_any_element()
        };
        div()
            .flex()
            .flex_wrap()
            .gap(px(24.0))
            .py(px(16.0))
            .child(section("GIF, 24 frames of 80 ms").child(div().px(px(16.0)).child(moving)))
            .children(self.stills.iter().map(|(title, still)| {
                section(title).child(div().px(px(16.0)).child(picture(still)))
            }))
    }
}
