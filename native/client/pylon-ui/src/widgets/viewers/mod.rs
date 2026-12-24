//! Pictures and files as a chat shows them: the inline element, the picture viewer, the file viewer.
//!
//! They draw what they are given and tell what was done with it. Whoever owns them fetches the bytes,
//! decodes them off the main thread, keeps the results and answers the events.

mod attachment;
mod controls;
mod file_viewer;
mod geometry;
mod image_viewer;
mod names;
mod rows;

#[cfg(test)]
mod tests;

pub use attachment::{
    AttachmentBody, AttachmentEvent, AttachmentItem, AttachmentView, Download, FileGlyph,
    PREVIEW_LINES, PictureState, PreviewText, TextPreview,
};
pub use file_viewer::{FileContents, FileKind, FileViewer, FileViewerEvent, HIGHLIGHT_MAX_UNITS};
pub use geometry::{INLINE_MAX_HEIGHT, INLINE_MAX_WIDTH, MAX_ZOOM, inline_box};
pub use image_viewer::{GalleryMove, ImageItem, ImageViewer, ImageViewerEvent};
pub use names::{middle_ellipsis, size_text};
