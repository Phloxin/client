use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, FontWeight, ImageFrame, IntoElement, ObjectFit, ParentElement, Pixels, RenderImage,
    RenderOnce, Styled, StyledImage, Window, div, img, px,
};
use image::ImageReader;

use crate::theme;

/// Maximum encoded avatar payload accepted for decoding (8 MiB).
pub const MAX_AVATAR_BYTES: usize = 8 * 1024 * 1024;
/// Maximum avatar width or height accepted before allocating pixel buffers.
pub const MAX_AVATAR_DIMENSION: u32 = 4096;
/// Maximum total pixel count accepted before allocating pixel buffers.
pub const MAX_AVATAR_PIXELS: u64 = 4096 * 4096;

/// Decodes a PNG, JPEG, WebP, or GIF image into a single-frame GPUI `RenderImage`.
///
/// Enforces byte and dimension bounds before allocating decoded pixels, takes the first frame
/// for animated GIFs, and swizzles RGBA8 pixels to BGRA8 for GPUI.
pub fn decode_avatar_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() || bytes.len() > MAX_AVATAR_BYTES {
        return None;
    }

    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > MAX_AVATAR_DIMENSION
        || height > MAX_AVATAR_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_AVATAR_PIXELS
    {
        tracing::warn!(
            width,
            height,
            "rejected avatar image outside dimension bounds"
        );
        return None;
    }

    let decoded = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let mut rgba = decoded.into_rgba8().into_raw();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }

    let frame = ImageFrame::from_bgra(width, height, rgba, Duration::ZERO).ok()?;
    Some(Arc::new(RenderImage::from_frames([frame])))
}

/// Extracts the uppercase fallback initial from a display name.
pub fn avatar_initial(name: &str) -> String {
    match name.chars().find(|ch| !ch.is_whitespace()) {
        Some(ch) => ch.to_uppercase().to_string(),
        None => "?".to_string(),
    }
}

/// Preset avatar diameters used across sidebar rows, call bar chips, and incoming call cards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AvatarSize {
    Xs,
    Sm,
    Md,
    Lg,
    Custom(f32),
}

impl AvatarSize {
    pub const fn pixels(self) -> f32 {
        match self {
            Self::Xs => 22.0,
            Self::Sm => 28.0,
            Self::Md => 36.0,
            Self::Lg => 44.0,
            Self::Custom(v) => v,
        }
    }
}

/// User presence indicator drawn as a corner dot on an avatar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Online,
    Idle,
    Dnd,
    Offline,
}

impl Presence {
    fn color(self) -> gpui::Rgba {
        match self {
            Self::Online => theme::success(),
            Self::Idle => theme::warning(),
            Self::Dnd => theme::danger(),
            Self::Offline => theme::text_3(),
        }
    }
}

/// Circular avatar showing a decoded image or an uppercase initial fallback, with optional
/// speaking ring and presence dot.
#[derive(IntoElement)]
pub struct Avatar {
    name: String,
    image: Option<Arc<RenderImage>>,
    size: AvatarSize,
    speaking: bool,
    presence: Option<Presence>,
    opaque_stack: bool,
}

impl Avatar {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            image: None,
            size: AvatarSize::Sm,
            speaking: false,
            presence: None,
            opaque_stack: false,
        }
    }

    pub fn image(mut self, image: Option<Arc<RenderImage>>) -> Self {
        self.image = image;
        self
    }

    pub fn size(mut self, size: AvatarSize) -> Self {
        self.size = size;
        self
    }

    pub fn speaking(mut self, speaking: bool) -> Self {
        self.speaking = speaking;
        self
    }

    pub fn presence(mut self, presence: Option<Presence>) -> Self {
        self.presence = presence;
        self
    }

    /// Uses the opaque stack background so overlapping avatars hide what sits behind them.
    pub fn opaque_stack(mut self, opaque: bool) -> Self {
        self.opaque_stack = opaque;
        self
    }
}

impl RenderOnce for Avatar {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let d = self.size.pixels();
        let diameter: Pixels = px(d);
        let font_size = px((d * 0.44).clamp(10.0, 20.0));
        let bg = if self.opaque_stack {
            theme::avatar_stack()
        } else {
            theme::avatar()
        };

        let inner = match self.image {
            Some(render_image) => div()
                .size(diameter)
                .rounded_full()
                .overflow_hidden()
                .bg(bg)
                .child(
                    img(render_image)
                        .size(diameter)
                        .object_fit(ObjectFit::Cover)
                        .rounded_full(),
                ),
            None => div()
                .size(diameter)
                .rounded_full()
                .overflow_hidden()
                .bg(bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(font_size)
                .font_weight(FontWeight::BOLD)
                .text_color(theme::avatar_text())
                .child(avatar_initial(&self.name)),
        };

        let inner_dot = if d <= 24.0 {
            9.0
        } else {
            (d * 0.30).clamp(9.0, 12.0)
        };
        let outer_dot = inner_dot + 4.0;
        let presence_dot = self.presence.map(|p| {
            let core = match p {
                Presence::Offline => div()
                    .size(px(inner_dot))
                    .rounded_full()
                    .bg(theme::background())
                    .border_2()
                    .border_color(theme::text_muted()),
                Presence::Dnd => div()
                    .size(px(inner_dot))
                    .rounded_full()
                    .bg(p.color())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px((inner_dot - 4.0).max(3.0)))
                            .h(px(2.0))
                            .rounded_full()
                            .bg(theme::background()),
                    ),
                Presence::Online | Presence::Idle => {
                    div().size(px(inner_dot)).rounded_full().bg(p.color())
                }
            };
            div()
                .absolute()
                .right(px(-2.0))
                .bottom(px(-2.0))
                .size(px(outer_dot))
                .rounded_full()
                .bg(theme::background())
                .flex()
                .items_center()
                .justify_center()
                .child(core)
        });

        let ring = self.speaking.then(|| {
            div()
                .absolute()
                .inset(px(-2.0))
                .rounded_full()
                .border_2()
                .border_color(theme::success())
        });

        div()
            .relative()
            .flex_none()
            .size(diameter)
            .child(inner)
            .children(ring)
            .children(presence_dot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};

    fn encode_test_image(width: u32, height: u32, rgba: [u8; 4], format: ImageFormat) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        if format == ImageFormat::Jpeg {
            let img = RgbImage::from_pixel(width, height, Rgb([rgba[0], rgba[1], rgba[2]]));
            img.write_to(&mut buf, format).expect("encode test JPEG");
        } else {
            let img = RgbaImage::from_pixel(width, height, Rgba(rgba));
            img.write_to(&mut buf, format).expect("encode test image");
        }
        buf.into_inner()
    }

    #[test]
    fn decode_png_swizzles_rgba_to_bgra() {
        let png = encode_test_image(4, 3, [0x12, 0x34, 0x56, 0xfe], ImageFormat::Png);
        let decoded = decode_avatar_image(&png).expect("valid PNG decodes");
        assert_eq!(decoded.frame_count(), 1);
        let size = decoded.size(0);
        assert_eq!(i32::from(size.width), 4);
        assert_eq!(i32::from(size.height), 3);
        let bytes = decoded.as_bytes(0).expect("frame 0 bytes");
        assert_eq!(&bytes[..4], &[0x56, 0x34, 0x12, 0xfe]);
    }

    #[test]
    fn decode_jpeg_webp_and_gif_succeed() {
        for format in [ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Gif] {
            let encoded = encode_test_image(8, 8, [0xe0, 0x90, 0x20, 0xff], format);
            let decoded = decode_avatar_image(&encoded).expect("format should decode");
            assert_eq!(decoded.frame_count(), 1);
            let size = decoded.size(0);
            assert_eq!(i32::from(size.width), 8);
            assert_eq!(i32::from(size.height), 8);
        }
    }

    #[test]
    fn decode_rejects_empty_corrupt_and_oversized_payloads() {
        assert!(decode_avatar_image(&[]).is_none());
        assert!(decode_avatar_image(b"not an image").is_none());
        let oversized = vec![0u8; MAX_AVATAR_BYTES + 1];
        assert!(decode_avatar_image(&oversized).is_none());
    }

    #[test]
    fn decode_rejects_dimensions_above_bound() {
        // Minimal PNG header claiming 5000x10 so into_dimensions rejects before decoding.
        let mut png = encode_test_image(2, 2, [0, 0, 0, 255], ImageFormat::Png);
        // IHDR width sits at bytes 16..20 in a standard PNG.
        png[16..20].copy_from_slice(&(MAX_AVATAR_DIMENSION + 1).to_be_bytes());
        assert!(decode_avatar_image(&png).is_none());
    }

    #[test]
    fn initial_extracts_first_non_whitespace_uppercase() {
        assert_eq!(avatar_initial("chris"), "C");
        assert_eq!(avatar_initial("  mia"), "M");
        assert_eq!(avatar_initial("   "), "?");
        assert_eq!(avatar_initial(""), "?");
        assert_eq!(avatar_initial("über"), "Ü");
    }
}
