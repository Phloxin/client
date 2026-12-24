//! A text file as rows of one height: long lines are wrapped here, so that a list has to build only the
//! rows it shows, whatever the file looks like.

use std::ops::Range;

use gpui::{Font, FontStyle, FontWeight, Hsla, TextRun};
use pylon_highlight::{Class, Token};

use crate::code_colors;

const TAB_WIDTH: usize = 4;

/// The text as it is drawn: line breaks of one kind, and spaces to the next stop in place of a tab.
pub(super) fn drawn_text(text: &str) -> String {
    let mut drawn = String::with_capacity(text.len());
    let mut column = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                drawn.push('\n');
                column = 0;
            }
            '\t' => {
                let spaces = TAB_WIDTH - column % TAB_WIDTH;
                drawn.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
            }
            _ => {
                drawn.push(c);
                column += 1;
            }
        }
    }
    drawn
}

/// Rows of bytes of `text`, each as wide as `width` at most. A row ends after a space where there is
/// one, else wherever it is full. `cell` is the width of every ASCII character, `width_of` tells the
/// others'.
pub(super) fn wrap(
    text: &str,
    width: f32,
    cell: f32,
    mut width_of: impl FnMut(char) -> f32,
) -> Vec<Range<usize>> {
    // Widths are sums of rounded numbers: a row that is full to the last letter is not too long.
    let width = width + 0.01;
    let mut rows = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        if line.is_ascii() && line.len() as f32 * cell <= width {
            rows.push(start..end);
        } else {
            wrap_line(line, start, width, cell, &mut width_of, &mut rows);
        }
        start = end + 1;
    }
    // A final line break does not start another line.
    if text.ends_with('\n') {
        rows.pop();
    }
    rows
}

fn wrap_line(
    line: &str,
    offset: usize,
    width: f32,
    cell: f32,
    width_of: &mut impl FnMut(char) -> f32,
    rows: &mut Vec<Range<usize>>,
) {
    let mut row = 0;
    let mut x = 0.0;
    // After the last space of the row: where it is, and how far from the row's start.
    let mut space: Option<(usize, f32)> = None;
    for (at, c) in line.char_indices() {
        let advance = if c.is_ascii() { cell } else { width_of(c) };
        // Spaces at the end of a row hang over its edge and start no other.
        if c == ' ' {
            x += advance;
            space = Some((at + 1, x));
            continue;
        }
        if x + advance > width
            && let Some((after, reached)) = space.take()
        {
            rows.push(offset + row..offset + after);
            row = after;
            x -= reached;
        }
        if x + advance > width && at > row {
            rows.push(offset + row..offset + at);
            row = at;
            x = 0.0;
        }
        x += advance;
    }
    rows.push(offset + row..offset + line.len());
}

/// The colour, weight and slant of a class of token.
fn look(class: Class) -> (Hsla, FontWeight, FontStyle) {
    let weight = match class {
        Class::Section | Class::Strong => FontWeight::BOLD,
        _ => FontWeight::NORMAL,
    };
    let slant = match class {
        Class::Emphasis => FontStyle::Italic,
        _ => FontStyle::Normal,
    };
    (code_colors::of_class(class), weight, slant)
}

/// The runs that colour one row. `tokens` are those of the whole text, in order.
pub(super) fn runs(row: &Range<usize>, tokens: &[Token], font: &Font, plain: Hsla) -> Vec<TextRun> {
    let run = |len: usize, font: Font, color: Hsla| TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let mut runs = Vec::new();
    let mut at = row.start;
    let first = tokens.partition_point(|token| token.range.end <= row.start);
    for token in &tokens[first..] {
        if token.range.start >= row.end {
            break;
        }
        let start = token.range.start.max(row.start);
        let end = token.range.end.min(row.end);
        if start > at {
            runs.push(run(start - at, font.clone(), plain));
        }
        if end > start {
            let (color, weight, style) = look(token.class);
            let font = Font {
                weight,
                style,
                ..font.clone()
            };
            runs.push(run(end - start, font, color));
        }
        at = end;
    }
    if row.end > at {
        runs.push(run(row.end - at, font.clone(), plain));
    }
    runs
}
