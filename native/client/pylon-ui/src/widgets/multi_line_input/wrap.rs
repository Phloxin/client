//! How lines wrap, as the model asks for it. The element answers from the shaped text.

use std::ops::Range;

/// The box grows to this many lines and then scrolls inside.
pub const MAX_LINES: usize = 10;

/// Which of two rows a caret belongs to where a line wraps: the offset is the same at the end of one row
/// and at the start of the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Affinity {
    /// The end of the row before.
    Upstream,
    /// The start of the row after.
    #[default]
    Downstream,
}

/// The rows a text is drawn in, from the top.
pub trait Wrap {
    fn row_count(&self) -> usize;

    /// The stretch of text drawn in `row`, without its line break.
    fn row_range(&self, row: usize) -> Range<usize>;

    fn row_at(&self, offset: usize, affinity: Affinity) -> usize;

    /// How far from the left edge a caret at `offset` stands.
    fn x_at(&self, offset: usize, affinity: Affinity) -> f32;

    /// The place in `row` closest to `x`.
    fn offset_at(&self, row: usize, x: f32) -> (usize, Affinity);
}

/// The number of lines the box is high for a text of `rows` rows.
pub fn visible_lines(rows: usize) -> usize {
    rows.clamp(1, MAX_LINES)
}
