//! The colours and sizes the theme does not have.

use gpui::Rgba;

use crate::theme;

/// The text of a message, in pixels.
pub(super) const TEXT_SIZE: f32 = theme::TEXT_MD;
/// And on a person's page.
pub(super) const PROFILE_TEXT_SIZE: f32 = theme::TEXT_LG;
/// Against the size of the letters.
pub(super) const LINE_HEIGHT: f32 = 1.5;
/// Letters and lines of a message of two or three emoji, and of a single one.
pub(super) const MEDIUM: (f32, f32) = (32.0, 32.0 * 1.3);
pub(super) const LARGE: (f32, f32) = (48.0, 48.0 * 1.25);
/// Of the three headings, against the text around them.
pub(super) const HEADING_SCALE: [f32; 3] = [1.35, 1.2, 1.05];
/// On a person's page they are smaller, so that none outshouts the name above.
pub(super) const PROFILE_HEADING_SCALE: [f32; 3] = [1.15, 1.08, 1.0];
pub(super) const HEADING_LINE_HEIGHT: f32 = 1.3;
pub(super) const HEADING_MARGINS: (f32, f32) = (6.0, 2.0);
/// Between two paragraphs.
pub(super) const PARAGRAPH_GAP: f32 = 4.0;

pub(super) const CODE_SCALE: f32 = 0.85;
/// Inside the box of inline code, its line of one pixel included.
pub(super) const CODE_PADDING: (f32, f32) = (6.0, 2.0);
pub(super) const CODE_RADIUS: f32 = 4.0;
pub(super) const PILL_PADDING: f32 = 3.0;

/// Code blocks and tables.
pub(super) const SMALL_SIZE: f32 = theme::TEXT_SM;
pub(super) const SMALL_LINE_HEIGHT: f32 = SMALL_SIZE * 1.5;
pub(super) const BLOCK_MARGIN: f32 = 6.0;
pub(super) const CODE_BLOCK_PADDING: (f32, f32) = (12.0, 10.0);
pub(super) const CODE_BLOCK_WIDTH: f32 = 640.0;
pub(super) const CELL_PADDING: (f32, f32) = (10.0, 4.0);

pub(super) const QUOTE_MARGIN: f32 = 4.0;
pub(super) const QUOTE_BAR: f32 = 3.0;
pub(super) const QUOTE_PADDING: (f32, f32) = (12.0, 2.0);

/// The space a sideways scrollbar takes under what it scrolls.
pub(super) const BAR_SPACE: f32 = 10.0;

/// A selected line break is shown this wide.
pub(super) const BREAK_WIDTH: f32 = 5.0;

pub(super) fn selection() -> Rgba {
    theme::selection()
}

pub(super) fn found() -> Rgba {
    theme::faded(theme::primary(), 0.20)
}

pub(super) fn found_current() -> Rgba {
    theme::faded(theme::primary(), 0.45)
}
