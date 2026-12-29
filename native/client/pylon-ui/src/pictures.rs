//! Pictures from bytes: what kind they are, decoding within limits, PNG for the clipboard and the
//! square a profile picture is uploaded as.
//!
//! Everything here is a plain function on bytes that may take tens of milliseconds, so callers run
//! it away from the main thread. Pixels come out as GPUI wants them (BGRA, straight alpha).

use std::borrow::Cow;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use gpui::{DevicePixels, ImageFrame, RenderImage, Size};
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::{WebPDecoder, WebPEncoder};
use image::imageops::{FilterType, replace};
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, ExtendedColorType, Frame, ImageDecoder, ImageEncoder,
    ImageError, ImageFormat, ImageReader, Limits, RgbaImage,
};

use crate::widgets::cropper::{Crop, scaled_size};

/// Widest and tallest picture the feed decodes, and what the viewer scales larger ones down to.
pub const MAX_PICTURE_DIMENSION: u32 = 4096;
/// Most frames an animation may have before only its first is shown.
pub const MAX_ANIMATION_FRAMES: usize = 120;
/// Most decoded bytes an animation may hold before only its first frame is shown.
pub const MAX_ANIMATION_BYTES: u64 = 64 * 1024 * 1024;
/// Side of the square a profile picture is uploaded as.
pub const AVATAR_SIDE: u32 = 256;
/// JPEG quality of an opaque one.
const AVATAR_QUALITY: u8 = 90;

/// Decoder memory for a picture within [`MAX_PICTURE_DIMENSION`]: a GIF holds its canvas, the
/// frame being read and the composed result, 64 MiB each at the largest size.
const FEED_DECODE_BYTES: u64 = 256 * 1024 * 1024;
/// Decoder memory for one picture opened on its own, whatever its size.
const VIEWER_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// A still is kept at up to this many times the size it is shown at, so that it stays sharp when the
/// box grows and when the window moves to a denser display.
const STILL_OVERSAMPLE: u32 = 2;
/// An animation is kept at its box: every frame costs memory, and motion hides the difference.
const ANIMATION_OVERSAMPLE: u32 = 1;

/// Frames that ask for this or less are shown for [`UNSET_DELAY`] instead, as browsers do: files
/// carry 0 or 10 ms where the author set no speed.
const LONGEST_UNSET_DELAY: Duration = Duration::from_millis(10);
const UNSET_DELAY: Duration = Duration::from_millis(100);

/// The picture formats that are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PictureKind {
    Png,
    Jpeg,
    WebP,
    Gif,
}

impl PictureKind {
    /// The MIME type of the format.
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::WebP => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    const fn format(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::WebP => ImageFormat::WebP,
            Self::Gif => ImageFormat::Gif,
        }
    }
}

/// Why bytes gave no picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PictureError {
    /// None of the formats that are shown.
    NotAPicture,
    /// Wider, taller or heavier than allowed; found out before its pixels were allocated.
    TooLarge,
    /// Cut short or corrupt, with the decoder's words.
    Damaged(String),
}

impl std::fmt::Display for PictureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAPicture => f.write_str("not a picture"),
            Self::TooLarge => f.write_str("the picture is too large"),
            Self::Damaged(why) => write!(f, "the picture is damaged: {why}"),
        }
    }
}

impl std::error::Error for PictureError {}

impl From<ImageError> for PictureError {
    fn from(error: ImageError) -> Self {
        match error {
            ImageError::Limits(_) => Self::TooLarge,
            other => Self::Damaged(other.to_string()),
        }
    }
}

/// Does work on a picture's bytes, and takes a panic in it for a damaged picture: the file is
/// somebody else's, and a decoder that trips over it is to end nothing but this picture.
pub fn or_damaged<T>(work: impl FnOnce() -> Result<T, PictureError>) -> Result<T, PictureError> {
    catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(PictureError::Damaged("its decoder failed".into())))
}

/// What a picture's header says, read without decoding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureHeader {
    pub kind: PictureKind,
    /// Size as shown, the camera's rotation applied.
    pub width: u32,
    pub height: u32,
}

/// A decoded picture.
#[derive(Clone, Debug)]
pub struct Picture {
    /// One frame, or all of an animation's; GPUI's `img` plays them.
    pub image: Arc<RenderImage>,
    pub kind: PictureKind,
    /// Size of the original as shown, whatever size `image` was decoded at.
    pub width: u32,
    pub height: u32,
}

impl Picture {
    pub fn is_animated(&self) -> bool {
        self.image.frame_count() > 1
    }
}

/// Bytes ready to be uploaded as a profile picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedAvatar {
    pub kind: PictureKind,
    pub bytes: Vec<u8>,
}

/// Tells a picture by its first bytes. A file's name and declared type play no part.
pub fn picture_kind(bytes: &[u8]) -> Option<PictureKind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(PictureKind::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(PictureKind::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(PictureKind::Gif)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(PictureKind::WebP)
    } else {
        None
    }
}

/// Reads a picture's kind and size without decoding it, for laying out its box.
pub fn picture_header(bytes: &[u8]) -> Result<PictureHeader, PictureError> {
    or_damaged(|| {
        let kind = picture_kind(bytes).ok_or(PictureError::NotAPicture)?;
        let mut decoder = open(bytes, kind, viewer_limits())?;
        let (width, height) = decoder.dimensions();
        let (width, height) = turned(decoder.orientation()?, width, height);
        Ok(PictureHeader {
            kind,
            width,
            height,
        })
    })
}

/// Decodes a picture for a place in the feed.
///
/// `shown_in` is the box, in device pixels, the picture will be fitted into, without the frame around
/// it. One that is larger is decoded at once or twice the size it then has on screen, a whole number of
/// times: the graphics card takes only the four nearest pixels of the copy for each it draws, so at any
/// other size it would pass over some of them, and fine lines would come and go in a pattern. A
/// smaller picture keeps its own size. Pictures over [`MAX_PICTURE_DIMENSION`] are refused.
pub fn decode_for_box(bytes: &[u8], shown_in: Size<DevicePixels>) -> Result<Picture, PictureError> {
    or_damaged(|| decode(bytes, feed_limits(), Fit::of(shown_in)))
}

impl Fit {
    /// The box of `shown_in` device pixels. A box has at least one pixel each way.
    fn of(shown_in: Size<DevicePixels>) -> Self {
        let side = |pixels: DevicePixels| u32::try_from(pixels.0).unwrap_or(0).max(1);
        Self::Box(side(shown_in.width), side(shown_in.height))
    }
}

/// The size [`decode_for_box`] gives the copy of a still picture of `width` x `height`, as shown, for
/// this box: a copy held at another size was made for another box, and would not be drawn as well.
pub fn still_size_for_box(width: u32, height: u32, shown_in: Size<DevicePixels>) -> (u32, u32) {
    Fit::of(shown_in).target(width.max(1), height.max(1), STILL_OVERSAMPLE)
}

/// Decodes a picture at its own size, for the viewer. One over [`MAX_PICTURE_DIMENSION`] is scaled
/// down to fit it.
pub fn decode_full(bytes: &[u8]) -> Result<Picture, PictureError> {
    or_damaged(|| decode(bytes, viewer_limits(), Fit::Full))
}

/// Decodes the first frame alone, at its own size, within the feed's limits.
#[cfg(test)]
pub(crate) fn decode_first_frame(bytes: &[u8]) -> Result<Arc<RenderImage>, PictureError> {
    or_damaged(|| {
        let (kind, bytes) = whole_picture(bytes, feed_limits())?;
        let bytes = bytes.as_ref();
        let still = Still::read(open(bytes, kind, feed_limits())?, FEED_DECODE_BYTES)?;
        Ok(Arc::new(RenderImage::from_frames([
            still.into_frame(Fit::Full)?
        ])))
    })
}

/// Encodes a decoded picture, an animation's first frame, as PNG for the clipboard.
pub fn encode_png(image: &RenderImage) -> Result<Vec<u8>, PictureError> {
    let size = image.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    let mut pixels = image
        .as_bytes(0)
        .ok_or_else(|| PictureError::Damaged("it has no frame".into()))?
        .to_vec();
    swap_red_and_blue(&mut pixels);
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(&pixels, width, height, ExtendedColorType::Rgba8)?;
    Ok(png)
}

/// Makes the bytes a profile picture is uploaded as: a GIF as it is, so that it keeps moving, and
/// anything else as the middle square at [`AVATAR_SIDE`]. That is a JPEG, which is much the smaller,
/// unless some of the square is transparent, which only the lossless WebP keeps.
pub fn prepare_avatar(bytes: &[u8]) -> Result<PreparedAvatar, PictureError> {
    or_damaged(|| avatar_of(bytes, None))
}

/// The same with the square that `crop` chooses. What of it the picture leaves free is transparent.
pub fn prepare_avatar_at(bytes: &[u8], crop: Crop) -> Result<PreparedAvatar, PictureError> {
    or_damaged(|| avatar_of(bytes, Some(crop)))
}

/// Decodes a picture, an animation's first frame, to choose that square on: at the size that fills
/// a frame of [`AVATAR_SIDE`] logical pixels, or twice that, so that it is sharp on a dense display.
pub fn decode_to_crop(bytes: &[u8]) -> Result<Picture, PictureError> {
    or_damaged(|| {
        let (kind, bytes) = whole_picture(bytes, viewer_limits())?;
        let decoder = open(bytes.as_ref(), kind, viewer_limits())?;
        let still = Still::read(decoder, VIEWER_DECODE_BYTES)?;
        let (width, height) = still.shown();
        let filling = scaled_size(width, height, AVATAR_SIDE as f32, 1.0);
        let side =
            |length: f32| (length.ceil() as u32).min(MAX_PICTURE_DIMENSION / STILL_OVERSAMPLE);
        let fit = Fit::Box(side(filling.0), side(filling.1));
        Ok(Picture {
            image: Arc::new(RenderImage::from_frames([still.into_frame(fit)?])),
            kind,
            width,
            height,
        })
    })
}

fn avatar_of(bytes: &[u8], crop: Option<Crop>) -> Result<PreparedAvatar, PictureError> {
    let (kind, bytes) = whole_picture(bytes, viewer_limits())?;
    let bytes = bytes.as_ref();
    let still = Still::read(open(bytes, kind, viewer_limits())?, VIEWER_DECODE_BYTES)?;
    if kind == PictureKind::Gif {
        return Ok(PreparedAvatar {
            kind,
            bytes: bytes.to_vec(),
        });
    }

    let (avatar, transparent) = match crop {
        None => still.middle(),
        Some(crop) => still.framed(crop),
    };
    let mut bytes = Vec::new();
    let kind = if transparent {
        WebPEncoder::new_lossless(&mut bytes).write_image(
            avatar.into_rgba8().as_raw(),
            AVATAR_SIDE,
            AVATAR_SIDE,
            ExtendedColorType::Rgba8,
        )?;
        PictureKind::WebP
    } else {
        JpegEncoder::new_with_quality(&mut bytes, AVATAR_QUALITY)
            .encode_image(&avatar.into_rgb8())?;
        PictureKind::Jpeg
    };
    Ok(PreparedAvatar { kind, bytes })
}

/// What size a picture is decoded to.
#[derive(Clone, Copy)]
enum Fit {
    /// Into a box of this many device pixels.
    Box(u32, u32),
    /// Its own size, up to [`MAX_PICTURE_DIMENSION`].
    Full,
}

impl Fit {
    /// The size a picture of `width` x `height` comes out at: never larger than it is.
    fn target(self, width: u32, height: u32, oversample: u32) -> (u32, u32) {
        let (max_width, max_height) = match self {
            Self::Box(w, h) => (w, h),
            Self::Full => (MAX_PICTURE_DIMENSION, MAX_PICTURE_DIMENSION),
        };
        if width <= max_width && height <= max_height {
            return (width, height);
        }
        let scale = (f64::from(max_width) / f64::from(width))
            .min(f64::from(max_height) / f64::from(height));
        let scaled = |side: u32, max: u32| ((f64::from(side) * scale).round() as u32).clamp(1, max);
        let shown = (scaled(width, max_width), scaled(height, max_height));
        let times = match self {
            Self::Box(..) => oversample.min(width / shown.0).min(height / shown.1).max(1),
            Self::Full => 1,
        };
        (shown.0 * times, shown.1 * times)
    }
}

fn feed_limits() -> Limits {
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_PICTURE_DIMENSION);
    limits.max_image_height = Some(MAX_PICTURE_DIMENSION);
    limits.max_alloc = Some(FEED_DECODE_BYTES);
    limits
}

fn viewer_limits() -> Limits {
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(VIEWER_DECODE_BYTES);
    limits
}

/// Opens a decoder, which reads the header and refuses a picture outside `limits` or without a size.
fn open(
    bytes: &[u8],
    kind: PictureKind,
    limits: Limits,
) -> Result<impl ImageDecoder + '_, PictureError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), kind.format());
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    has_size(&decoder)?;
    Ok(decoder)
}

/// Refuses a picture that says it is nothing wide or nothing high, which decoders let through.
fn has_size(decoder: &impl ImageDecoder) -> Result<(), PictureError> {
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(PictureError::Damaged("it has no size".into()));
    }
    Ok(())
}

/// Tells the kind, and refuses a file that is cut where its decoder would not notice: the JPEG
/// one makes up what is missing, the WebP one takes an animation cut between two frames for a
/// shorter one. Gives the bytes to decode, which are the file's but for a JPEG's missing end marker.
fn whole_picture(
    bytes: &[u8],
    limits: Limits,
) -> Result<(PictureKind, Cow<'_, [u8]>), PictureError> {
    let kind = picture_kind(bytes).ok_or(PictureError::NotAPicture)?;
    let whole = match kind {
        PictureKind::Jpeg => {
            return Ok((kind, whole_jpeg(bytes, limits)?));
        }
        PictureKind::WebP => bytes[4..]
            .first_chunk()
            .is_some_and(|size| bytes.len() - 8 >= u32::from_le_bytes(*size) as usize),
        PictureKind::Png | PictureKind::Gif => true,
    };
    if whole {
        Ok((kind, Cow::Borrowed(bytes)))
    } else {
        Err(cut_short())
    }
}

fn cut_short() -> PictureError {
    PictureError::Damaged("the file ends early".into())
}

/// A JPEG that has all of its picture data, or an error. Its end marker says so. Some files lack
/// only that one, and browsers show them: such a file is decoded twice with different bytes put
/// after it. If data is missing the decoder takes those bytes for it and the two pictures differ;
/// if none is, it never gets to them. The file then gets the marker, without which the decoder may
/// leave the last blocks grey.
fn whole_jpeg(bytes: &[u8], limits: Limits) -> Result<Cow<'_, [u8]>, PictureError> {
    let scan = jpeg_scan(bytes).ok_or_else(cut_short)?;
    // Within the data this pair stands for nothing but the end. Before it, it may belong to a
    // thumbnail in the header.
    if bytes[scan.start..]
        .windows(2)
        .any(|pair| pair == END_OF_JPEG)
    {
        return Ok(Cow::Borrowed(bytes));
    }
    // A file that spreads its picture over several scans may have been cut between two of them,
    // which leaves a coarser picture that depends on nothing after it.
    if !scan.is_only_one {
        return Err(cut_short());
    }
    // Half of the end marker may be there.
    let data = bytes.strip_suffix(&[0xff]).unwrap_or(bytes);
    let decode_with = |filler: &[u8]| -> Result<DynamicImage, PictureError> {
        let filled = [data, filler, &END_OF_JPEG].concat();
        let decoder = open(&filled, PictureKind::Jpeg, limits.clone())?;
        let most = limits.max_alloc.unwrap_or(u64::MAX);
        Ok(Still::read(decoder, most)?.pixels)
    };
    // Every bit of one filler is the other's opposite, so they differ from the first missing bit.
    if decode_with(&[0x55; 16])? == decode_with(&[0xaa; 16])? {
        Ok(Cow::Owned([data, &END_OF_JPEG].concat()))
    } else {
        Err(cut_short())
    }
}

const END_OF_JPEG: [u8; 2] = [0xff, 0xd9];

/// Where a JPEG's picture data begins.
struct JpegScan {
    start: usize,
    /// It is all of the picture, and not one of several passes or of several colour planes.
    is_only_one: bool,
}

/// Steps through a JPEG's header to its first scan. `None` when the file ends before that.
fn jpeg_scan(bytes: &[u8]) -> Option<JpegScan> {
    let mut at = 2;
    let mut planes_of_plain_frame = None;
    loop {
        let &[0xff, marker] = bytes.get(at..at + 2)? else {
            return None;
        };
        // Any number of 0xff may stand before a marker.
        if marker == 0xff {
            at += 1;
            continue;
        }
        let length = usize::from(u16::from_be_bytes(*bytes.get(at + 2..)?.first_chunk()?));
        let segment = bytes.get(at + 4..at + 2 + length)?;
        match marker {
            // Frames coded in one pass: baseline and extended. Their sixth byte counts the planes.
            0xc0 | 0xc1 => planes_of_plain_frame = segment.get(5).copied(),
            0xda => {
                return Some(JpegScan {
                    start: at + 2 + length,
                    is_only_one: planes_of_plain_frame.is_some()
                        && segment.first().copied() == planes_of_plain_frame,
                });
            }
            _ => {}
        }
        at += 2 + length;
    }
}

fn decode(bytes: &[u8], limits: Limits, fit: Fit) -> Result<Picture, PictureError> {
    let (kind, bytes) = whole_picture(bytes, limits.clone())?;
    let bytes = bytes.as_ref();
    let most = limits.max_alloc.unwrap_or(u64::MAX);

    let animation = match kind {
        PictureKind::Gif => {
            let mut decoder = GifDecoder::new(Cursor::new(bytes))?;
            decoder.set_limits(limits.clone())?;
            has_size(&decoder)?;
            Some(decoder.into_frames())
        }
        PictureKind::WebP => {
            let mut decoder = WebPDecoder::new(Cursor::new(bytes))?;
            decoder.set_limits(limits.clone())?;
            has_size(&decoder)?;
            if decoder.total_bytes() > most {
                return Err(PictureError::TooLarge);
            }
            decoder.has_animation().then(|| decoder.into_frames())
        }
        PictureKind::Png | PictureKind::Jpeg => None,
    };

    let (frames, width, height) = match animation {
        Some(frames) => decode_frames(frames, fit)?,
        None => {
            let still = Still::read(open(bytes, kind, limits)?, most)?;
            let (width, height) = (still.pixels.width(), still.pixels.height());
            let (width, height) = turned(still.orientation, width, height);
            (vec![still.into_frame(fit)?], width, height)
        }
    };
    Ok(Picture {
        image: Arc::new(RenderImage::from_frames(frames)),
        kind,
        width,
        height,
    })
}

/// Decodes an animation, or its first frame alone when all of them would be too many or too heavy.
/// Gives the frames and the picture's own size.
fn decode_frames(
    mut frames: image::Frames<'_>,
    fit: Fit,
) -> Result<(Vec<ImageFrame>, u32, u32), PictureError> {
    let first = frames
        .next()
        .ok_or_else(|| PictureError::Damaged("it has no frame".into()))??;
    let (width, height) = first.buffer().dimensions();
    let (frame_width, frame_height) = fit.target(width, height, ANIMATION_OVERSAMPLE);
    let frame_bytes = u64::from(frame_width) * u64::from(frame_height) * 4;

    let mut kept = Vec::new();
    let mut too_much = false;
    for frame in frames {
        let frame = frame?;
        // The first frame is counted here as well: it is kept aside until it is known whether it
        // is one of many or the only one.
        let count = kept.len() + 2;
        if count > MAX_ANIMATION_FRAMES || frame_bytes * count as u64 > MAX_ANIMATION_BYTES {
            too_much = true;
            break;
        }
        kept.push(animation_frame(frame, frame_width, frame_height)?);
    }

    if too_much || kept.is_empty() {
        let still = Still {
            pixels: DynamicImage::ImageRgba8(first.into_buffer()),
            orientation: Orientation::NoTransforms,
        };
        return Ok((vec![still.into_frame(fit)?], width, height));
    }
    kept.insert(0, animation_frame(first, frame_width, frame_height)?);
    Ok((kept, width, height))
}

fn animation_frame(frame: Frame, width: u32, height: u32) -> Result<ImageFrame, PictureError> {
    let delay = Duration::from(frame.delay());
    let delay = if delay <= LONGEST_UNSET_DELAY {
        UNSET_DELAY
    } else {
        delay
    };
    let pixels = DynamicImage::ImageRgba8(frame.into_buffer());
    to_frame(shrink(&pixels, width, height), delay)
}

/// A decoded still, not yet turned the way the camera was held.
struct Still {
    pixels: DynamicImage,
    orientation: Orientation,
}

impl Still {
    fn read(mut decoder: impl ImageDecoder, most_bytes: u64) -> Result<Self, PictureError> {
        if decoder.total_bytes() > most_bytes {
            return Err(PictureError::TooLarge);
        }
        let orientation = decoder.orientation()?;
        Ok(Self {
            pixels: DynamicImage::from_decoder(decoder)?,
            orientation,
        })
    }

    /// Its size, turned the way the camera was held.
    fn shown(&self) -> (u32, u32) {
        turned(self.orientation, self.pixels.width(), self.pixels.height())
    }

    /// The square in its middle at [`AVATAR_SIDE`], and whether some of that is transparent.
    fn middle(&self) -> (DynamicImage, bool) {
        let (width, height) = (self.pixels.width(), self.pixels.height());
        let side = width.min(height);
        let (left, top) = ((width - side) / 2, (height - side) / 2);
        let square = self.pixels.crop_imm(left, top, side, side);
        let transparent =
            square.color().has_alpha() && square.to_rgba8().pixels().any(|pixel| pixel.0[3] < 255);
        let mut avatar = if side >= AVATAR_SIDE {
            shrink(&square, AVATAR_SIDE, AVATAR_SIDE)
        } else {
            square.resize_exact(AVATAR_SIDE, AVATAR_SIDE, FilterType::CatmullRom)
        };
        avatar.apply_orientation(self.orientation);
        (avatar, transparent)
    }

    /// The square that `crop` chooses at [`AVATAR_SIDE`], and whether some of it is transparent.
    fn framed(&self, crop: Crop) -> (DynamicImage, bool) {
        let shown = self.shown();
        let whole = scaled_size(shown.0, shown.1, AVATAR_SIDE as f32, crop.zoom);
        let x = Visible::of(shown.0, whole.0, crop.x);
        let y = Visible::of(shown.1, whole.1, crop.y);
        let mut square = RgbaImage::new(AVATAR_SIDE, AVATAR_SIDE);
        if let (Some(x), Some(y)) = (x, y) {
            // Cut and scaled before it is turned: that costs what is shown and not what was sent.
            let part = (x.from, y.from, x.count, y.count);
            let (left, top, width, height) = as_stored(self.orientation, shown, part);
            let part = self.pixels.crop_imm(left, top, width, height);
            let (width, height) = turned(self.orientation, x.drawn, y.drawn);
            let mut part = shrink(&part, width.min(part.width()), height.min(part.height()));
            if (part.width(), part.height()) != (width, height) {
                part = part.resize_exact(width, height, FilterType::CatmullRom);
            }
            part.apply_orientation(self.orientation);
            replace(&mut square, &part.into_rgba8(), x.at.into(), y.at.into());
        }
        let transparent = square.pixels().any(|pixel| pixel.0[3] < 255);
        (DynamicImage::ImageRgba8(square), transparent)
    }

    fn into_frame(self, fit: Fit) -> Result<ImageFrame, PictureError> {
        let (width, height) = (self.pixels.width(), self.pixels.height());
        let (shown_width, shown_height) = turned(self.orientation, width, height);
        let (target_width, target_height) = fit.target(shown_width, shown_height, STILL_OVERSAMPLE);
        // Shrunk before it is turned, so that turning costs what is shown and not what was sent.
        let (target_width, target_height) = turned(self.orientation, target_width, target_height);
        let mut pixels = if (target_width, target_height) == (width, height) {
            self.pixels
        } else {
            shrink(&self.pixels, target_width, target_height)
        };
        pixels.apply_orientation(self.orientation);
        to_frame(pixels, Duration::ZERO)
    }
}

/// What the frame of a profile picture shows of one side of a picture: whole pixels, some of which may
/// reach over the frame's edges.
struct Visible {
    from: u32,
    count: u32,
    /// Where the first of them begins in the frame, and how long they are there.
    at: i32,
    drawn: u32,
}

impl Visible {
    /// Of a side of `length` pixels that is `scaled` long in the frame, its middle `offset` beside the
    /// frame's. `None`: it is wholly outside.
    fn of(length: u32, scaled: f32, offset: f32) -> Option<Self> {
        let (side, scaled) = (f64::from(AVATAR_SIDE), f64::from(scaled));
        let start = (side - scaled) / 2.0 + f64::from(offset);
        let scale = scaled / f64::from(length);
        let from = (-start / scale).floor().max(0.0);
        let to = ((side - start) / scale).ceil().min(f64::from(length));
        if from >= to {
            return None;
        }
        let place = |pixel: f64| (start + pixel * scale).round() as i32;
        let (at, end) = (place(from), place(to));
        Some(Self {
            from: from as u32,
            count: (to - from) as u32,
            at,
            drawn: end.abs_diff(at).max(1),
        })
    }
}

/// Where a part (left, top, width, height) of a picture as it is shown, `shown` large, lies in the
/// picture as it is stored, before `orientation` is applied.
fn as_stored(
    orientation: Orientation,
    shown: (u32, u32),
    (left, top, width, height): (u32, u32, u32, u32),
) -> (u32, u32, u32, u32) {
    let (right, bottom) = (shown.0 - left - width, shown.1 - top - height);
    match orientation {
        Orientation::NoTransforms => (left, top, width, height),
        Orientation::Rotate90 => (top, right, height, width),
        Orientation::Rotate180 => (right, bottom, width, height),
        Orientation::Rotate270 => (bottom, left, height, width),
        Orientation::FlipHorizontal => (right, top, width, height),
        Orientation::FlipVertical => (left, bottom, width, height),
        Orientation::Rotate90FlipH => (top, left, height, width),
        Orientation::Rotate270FlipH => (bottom, right, height, width),
    }
}

/// A size as it is after `orientation` is applied (or, being its own inverse, before).
fn turned(orientation: Orientation, width: u32, height: u32) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        Orientation::NoTransforms
        | Orientation::Rotate180
        | Orientation::FlipHorizontal
        | Orientation::FlipVertical => (width, height),
    }
}

fn to_frame(pixels: DynamicImage, delay: Duration) -> Result<ImageFrame, PictureError> {
    let (width, height) = (pixels.width(), pixels.height());
    let mut bytes = pixels.into_rgba8().into_raw();
    swap_red_and_blue(&mut bytes);
    ImageFrame::from_bgra(width, height, bytes, delay)
        .map_err(|error| PictureError::Damaged(error.to_string()))
}

fn swap_red_and_blue(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

/// Scales a picture down by averaging the area each new pixel covers. Colours are weighted by
/// their alpha, so that what is transparent does not bleed into the edges. Neither side may grow.
fn shrink(pixels: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    let from = (pixels.width(), pixels.height());
    let to = (width, height);
    if from == to {
        return pixels.clone();
    }
    DynamicImage::ImageRgba8(match pixels {
        DynamicImage::ImageRgb8(rgb) => shrink_rows::<3>(rgb.as_raw(), from, to),
        DynamicImage::ImageRgba8(rgba) => shrink_rows::<4>(rgba.as_raw(), from, to),
        other => shrink_rows::<4>(other.to_rgba8().as_raw(), from, to),
    })
}

/// How one source row or column divides between the one or two target ones it falls into.
#[derive(Clone, Copy)]
struct Share {
    at: usize,
    here: f32,
    next: f32,
}

fn shares(from: u32, to: u32) -> Vec<Share> {
    let ratio = f64::from(to) / f64::from(from);
    (0..from)
        .map(|i| {
            let start = f64::from(i) * ratio;
            let end = f64::from(i + 1) * ratio;
            let at = (start as u32).min(to - 1);
            let next = (end - f64::from(at + 1)).max(0.0);
            Share {
                at: at as usize,
                here: (end - start - next) as f32,
                next: next as f32,
            }
        })
        .collect()
}

/// Averages rows of `CHANNELS` bytes a pixel (3: opaque, 4: with alpha) into a smaller picture,
/// holding two target rows at a time.
fn shrink_rows<const CHANNELS: usize>(
    pixels: &[u8],
    from: (u32, u32),
    to: (u32, u32),
) -> RgbaImage {
    let columns = shares(from.0, to.0);
    let lines = shares(from.1, to.1);
    // One pixel past the end takes the zero share the last column hands on.
    let width = to.0 as usize + 1;
    let mut row_sum = vec![[0f32; 4]; width];
    let mut line_sum = vec![[0f32; 4]; width];
    let mut next_sum = vec![[0f32; 4]; width];
    let mut out = Vec::with_capacity(to.0 as usize * to.1 as usize * 4);

    let mut flush = |sum: &mut [[f32; 4]]| {
        for [r, g, b, a] in &sum[..width - 1] {
            let colour = |c: f32| if *a > 0.0 { (c / a + 0.5) as u8 } else { 0 };
            out.extend([colour(*r), colour(*g), colour(*b), (a * 255.0 + 0.5) as u8]);
        }
        sum.fill([0.0; 4]);
    };

    let mut current = 0;
    for (row, line) in pixels.chunks_exact(from.0 as usize * CHANNELS).zip(&lines) {
        if line.at != current {
            flush(&mut line_sum);
            std::mem::swap(&mut line_sum, &mut next_sum);
            current = line.at;
        }
        row_sum.fill([0.0; 4]);
        for (pixel, column) in row.as_chunks::<CHANNELS>().0.iter().zip(&columns) {
            let alpha = if CHANNELS == 4 {
                f32::from(pixel[3]) / 255.0
            } else {
                1.0
            };
            let weighted = [
                f32::from(pixel[0]) * alpha,
                f32::from(pixel[1]) * alpha,
                f32::from(pixel[2]) * alpha,
                alpha,
            ];
            for (sum, value) in row_sum[column.at].iter_mut().zip(weighted) {
                *sum += value * column.here;
            }
            for (sum, value) in row_sum[column.at + 1].iter_mut().zip(weighted) {
                *sum += value * column.next;
            }
        }
        for ((here, next), row) in line_sum.iter_mut().zip(&mut next_sum).zip(&row_sum) {
            for c in 0..4 {
                here[c] += row[c] * line.here;
                next[c] += row[c] * line.next;
            }
        }
    }
    flush(&mut line_sum);
    RgbaImage::from_raw(to.0, to.1, out).expect("one pixel was written for each of the target's")
}

#[cfg(test)]
mod crop_tests;
#[cfg(test)]
mod tests;
