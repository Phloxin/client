// What the views of attached files share: the inline file of a message, its menu, the viewers and the
// Files tab.

pub(crate) mod calls;
pub(crate) mod memory;

#[cfg(test)]
pub(crate) mod tests;

use gpui::{DevicePixels, Pixels, Size, size};
use pylon_chat_api::{Attachment, AttachmentKind};
use pylon_client_state::{
    ClientModel,
    chat::desk::{PreviewKind, preview_kind},
};
use pylon_ui::widgets::viewers::{Download, FileGlyph, INLINE_MAX_HEIGHT, INLINE_MAX_WIDTH};

/// Whether the file viewer can show it, and as what.
pub(crate) fn text_kind(file: &Attachment) -> Option<PreviewKind> {
    // By its name alone a film (`.ts`) can look like source code.
    (file.kind == AttachmentKind::File)
        .then(|| preview_kind(&file.filename, &file.content_type))
        .flatten()
}

/// Whether one of the two viewers can show it.
pub(crate) fn has_viewer(file: &Attachment) -> bool {
    file.kind == AttachmentKind::Image || text_kind(file).is_some()
}

pub(crate) fn glyph_of(file: &Attachment) -> FileGlyph {
    match file.kind {
        AttachmentKind::Image => FileGlyph::Picture,
        AttachmentKind::Video => FileGlyph::Video,
        AttachmentKind::Audio => FileGlyph::Audio,
        AttachmentKind::File if text_kind(file).is_some() => FileGlyph::Text,
        AttachmentKind::File => FileGlyph::Other,
    }
}

/// How far a file is on its way to the disk.
pub(crate) fn download_of(m: &ClientModel, url: &str) -> Download {
    let Some(transfer) = m.chat.downloads.values().find(|held| held.url == url) else {
        return Download::Idle;
    };
    let total = transfer.total.filter(|&total| total > 0);
    Download::Running(total.map(|total| (transfer.received as f64 / total as f64) as f32))
}

/// A box of the layout in the screen's own pixels.
pub(crate) fn on_screen(room: Size<Pixels>, scale: f32) -> Size<DevicePixels> {
    let side = |side: Pixels| DevicePixels((f32::from(side) * scale).ceil() as i32);
    size(side(room.width), side(room.height))
}

/// The room inside the frame of a feed's picture as the window draws it. The window snaps the box
/// and its frame of one logical pixel to whole device pixels each, so at a fractional scale the room
/// is not the box less two logical pixels at that scale: a copy made for that is drawn at another
/// size than it was made for, which lays a pattern over fine lines.
pub(crate) fn feed_picture_room(scale: f32) -> Size<DevicePixels> {
    // To the nearest device pixel, a half towards nothing.
    let snapped = |logical: f32| (logical * scale - 0.5).ceil() as i32;
    let frames = 2 * snapped(1.0).max(1);
    size(
        DevicePixels(snapped(INLINE_MAX_WIDTH) - frames),
        DevicePixels(snapped(INLINE_MAX_HEIGHT) - frames),
    )
}
