//! The text shaped into rows of glyphs, line by line.

use std::ops::Range;

use gpui::{
    Bounds, Font, FontStyle, FontWeight, Hsla, Pixels, StrikethroughStyle, TextAlign, TextRun,
    UnderlineStyle, WindowTextSystem, WrapAffinity, WrappedLine, point, px, size,
};
use pylon_markdown::RangeKind;

use super::display::DrawnLine;
use super::style::Styles;
use super::text::{Names, RichText};
use super::wrap::{Affinity, Wrap};
use crate::emoji_text::with_emoji_runs;
use crate::theme;

/// The bar of a quote, and the space between it and the text.
pub(super) const QUOTE_BAR: f32 = 3.0;
const QUOTE_INSET: f32 = QUOTE_BAR + 12.0;
/// On both sides of the lines of a code block.
const CODE_INSET: f32 = 8.0;

/// The letters a text is drawn in.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Lettering {
    pub font: Font,
    pub code_font: Font,
    pub size: Pixels,
    pub line_height: Pixels,
}

/// What a line of the text is part of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Blocks {
    pub heading: bool,
    pub quote: bool,
    pub code: bool,
}

impl Blocks {
    fn left(self) -> f32 {
        let quote = if self.quote { QUOTE_INSET } else { 0.0 };
        quote + self.right()
    }

    fn right(self) -> f32 {
        if self.code { CODE_INSET } else { 0.0 }
    }
}

/// A line before it is shaped.
struct Draft {
    line: DrawnLine,
    blocks: Blocks,
    runs: Vec<TextRun>,
    code: Vec<Range<usize>>,
}

pub(super) struct ShapedLine {
    pub line: DrawnLine,
    pub blocks: Blocks,
    /// Stretches of the drawn line that are inline code.
    pub code: Vec<Range<usize>>,
    runs: Vec<TextRun>,
    pub shaped: WrappedLine,
    /// The first of its rows, among those of the whole text.
    pub first_row: usize,
    /// Where each of its rows after the first starts, in the drawn line.
    breaks: Vec<usize>,
    /// From the first to the last letter of the drawn line in each row, whatever order they are drawn in.
    reaches: Vec<Range<usize>>,
}

impl ShapedLine {
    pub fn rows(&self) -> usize {
        self.breaks.len() + 1
    }

    pub fn left(&self) -> f32 {
        self.blocks.left()
    }

    /// The stretch of the drawn line in one of its rows.
    fn drawn_row(&self, row: usize) -> Range<usize> {
        let start = row.checked_sub(1).map_or(0, |before| self.breaks[before]);
        let end = self
            .breaks
            .get(row)
            .copied()
            .unwrap_or(self.line.drawn.len());
        start..end
    }

    /// The parts of one of its rows that show `drawn`, from left to right. More than one where text runs
    /// in both directions.
    pub fn spans(&self, row: usize, drawn: &Range<usize>) -> Vec<Range<Pixels>> {
        let reach = &self.reaches[row];
        if reach.end <= drawn.start || drawn.end <= reach.start {
            return Vec::new();
        }
        let Some(visual) = self.shaped.rows().nth(row) else {
            return Vec::new();
        };
        let start = visual.start_x();
        let mut out: Vec<Range<Pixels>> = Vec::new();
        let mut open: Option<Pixels> = None;
        for glyph in visual.runs().flat_map(|(_, glyphs)| glyphs) {
            let x = glyph.position.x - start;
            match (drawn.contains(&glyph.index), open) {
                (true, None) => open = Some(x),
                (false, Some(from)) => {
                    out.push(from..x);
                    open = None;
                }
                _ => {}
            }
        }
        if let Some(from) = open {
            out.push(from..visual.width());
        }
        out
    }
}

/// The whole text in rows. All places are in pixels from the top left of the first row.
pub(super) struct Layout {
    pub lines: Vec<ShapedLine>,
    pub line_height: Pixels,
    pub width: Pixels,
    rows: usize,
}

impl Layout {
    /// Shapes `text`, taking over from `before` the lines that look the same.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        text: &RichText,
        styles: &Styles,
        marked: Option<Range<usize>>,
        names: Names,
        lettering: &Lettering,
        width: Pixels,
        system: &WindowTextSystem,
        before: Option<Self>,
    ) -> Self {
        let drafts = drafts(text, styles, marked, names, lettering);
        let mut old: Vec<Option<ShapedLine>> = before
            .filter(|before| before.width == width && before.line_height == lettering.line_height)
            .map(|before| before.lines.into_iter().map(Some).collect())
            .unwrap_or_default();
        let same = |draft: &Draft, old: &Option<ShapedLine>| {
            old.as_ref().is_some_and(|old| {
                old.line.drawn == draft.line.drawn
                    && old.blocks == draft.blocks
                    && old.runs == draft.runs
            })
        };
        let front = drafts
            .iter()
            .zip(&old)
            .take_while(|(draft, old)| same(draft, old))
            .count();
        let back = drafts[front..]
            .iter()
            .rev()
            .zip(old[front..].iter().rev())
            .take_while(|(draft, old)| same(draft, old))
            .count();
        let (count, old_count) = (drafts.len(), old.len());
        let mut rows = 0;
        let lines = drafts
            .into_iter()
            .enumerate()
            .map(|(i, draft)| {
                let reused = if i < front {
                    old[i].take()
                } else if i >= count - back {
                    old[old_count - (count - i)].take()
                } else {
                    None
                };
                let mut line = match reused {
                    Some(line) => ShapedLine {
                        line: draft.line,
                        code: draft.code,
                        ..line
                    },
                    None => shape(draft, lettering, width, system),
                };
                line.first_row = rows;
                rows += line.rows();
                line
            })
            .collect();
        Self {
            lines,
            line_height: lettering.line_height,
            width,
            rows,
        }
    }

    pub fn height(&self) -> Pixels {
        self.line_height * self.rows as f32
    }

    /// The family every occurrence of `sign` was shaped in, where it has a run of its own.
    #[cfg(test)]
    pub fn fonts_of(&self, sign: &str) -> Vec<gpui::SharedString> {
        let mut out = Vec::new();
        for line in &self.lines {
            let mut at = 0;
            for run in &line.runs {
                if &line.line.drawn[at..at + run.len] == sign {
                    out.push(run.font.family.clone());
                }
                at += run.len;
            }
        }
        out
    }

    /// The line an offset of the text is in.
    fn line_of(&self, offset: usize) -> &ShapedLine {
        let after = self
            .lines
            .partition_point(|line| line.line.range.start <= offset);
        &self.lines[after.max(1) - 1]
    }

    /// The line a row belongs to, and which of its rows it is.
    fn line_of_row(&self, row: usize) -> (&ShapedLine, usize) {
        let row = row.min(self.rows - 1);
        let after = self.lines.partition_point(|line| line.first_row <= row);
        let line = &self.lines[after.max(1) - 1];
        (line, row - line.first_row)
    }

    /// The row and column of a caret.
    fn caret(&self, offset: usize, affinity: Affinity) -> (usize, Pixels) {
        let line = self.line_of(offset);
        let drawn = line.line.to_drawn(offset);
        let affinity = match affinity {
            Affinity::Upstream => WrapAffinity::Upstream,
            Affinity::Downstream => WrapAffinity::Downstream,
        };
        let at = line
            .shaped
            .placed(self.line_height, TextAlign::Left, self.width)
            .position_for_index(drawn, affinity)
            .unwrap_or_default();
        let row = (at.y / self.line_height).round() as usize;
        (
            line.first_row + row.min(line.rows() - 1),
            at.x + px(line.left()),
        )
    }

    /// The box around a caret: as high as its row, without width.
    pub fn caret_bounds(&self, offset: usize, affinity: Affinity) -> Bounds<Pixels> {
        let (row, x) = self.caret(offset, affinity);
        Bounds::new(
            point(x, self.line_height * row as f32),
            size(px(0.0), self.line_height),
        )
    }

    /// The closest place for a caret to a point.
    pub fn offset_for(&self, x: Pixels, y: Pixels) -> (usize, Affinity) {
        let row = (y / self.line_height).floor().max(0.0) as usize;
        self.offset_at(row.min(self.rows - 1), f32::from(x))
    }
}

impl Wrap for Layout {
    fn row_count(&self) -> usize {
        self.rows
    }

    fn row_range(&self, row: usize) -> Range<usize> {
        let (line, row) = self.line_of_row(row);
        let drawn = line.drawn_row(row);
        line.line.to_text(drawn.start)..line.line.to_text(drawn.end)
    }

    fn row_at(&self, offset: usize, affinity: Affinity) -> usize {
        self.caret(offset, affinity).0
    }

    fn x_at(&self, offset: usize, affinity: Affinity) -> f32 {
        f32::from(self.caret(offset, affinity).1)
    }

    fn offset_at(&self, row: usize, x: f32) -> (usize, Affinity) {
        let (line, row) = self.line_of_row(row);
        let at = point(px(x - line.left()), self.line_height * (row as f32 + 0.5));
        let (Ok(drawn) | Err(drawn)) = line
            .shaped
            .placed(self.line_height, TextAlign::Left, self.width)
            .closest_index_for_position(at);
        // The end of a row is the start of the next one: the caret stays where the point is.
        let affinity = if row + 1 < line.rows() && drawn >= line.drawn_row(row).end {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        };
        (line.line.to_text(drawn), affinity)
    }
}

fn shape(
    draft: Draft,
    lettering: &Lettering,
    width: Pixels,
    system: &WindowTextSystem,
) -> ShapedLine {
    let Draft {
        line,
        blocks,
        runs,
        code,
    } = draft;
    // Never so narrow that nothing fits: a box can be squeezed to nothing while its window opens.
    let room = (width - px(blocks.left() + blocks.right())).max(lettering.size);
    let shaped = system
        .shape_text(
            line.drawn.clone().into(),
            lettering.size,
            &runs,
            Some(room),
            None,
        )
        .ok()
        .and_then(|lines| lines.into_iter().next())
        .unwrap_or_default();
    let reaches: Vec<Range<usize>> = shaped
        .rows()
        .map(|row| {
            let glyphs = || {
                row.runs()
                    .flat_map(|(_, glyphs)| glyphs)
                    .map(|glyph| glyph.index)
            };
            glyphs().min().unwrap_or(0)..glyphs().max().map_or(0, |last| last + 1)
        })
        .collect();
    let breaks = reaches[1..].iter().map(|reach| reach.start).collect();
    ShapedLine {
        line,
        blocks,
        code,
        runs,
        shaped,
        first_row: 0,
        breaks,
        reaches,
    }
}

/// Which styles hold between two places of a line.
#[derive(Clone, Copy, Default)]
struct Active([u32; 7]);

impl Active {
    fn slot(kind: RangeKind) -> Option<usize> {
        Some(match kind {
            RangeKind::Strong => 0,
            RangeKind::Em => 1,
            RangeKind::Underline => 2,
            RangeKind::Strike => 3,
            RangeKind::InlineCode => 4,
            RangeKind::Link => 5,
            RangeKind::Marker => 6,
            RangeKind::Heading | RangeKind::BlockQuote | RangeKind::CodeBlock => return None,
        })
    }

    fn has(self, kind: RangeKind) -> bool {
        Self::slot(kind).is_some_and(|slot| self.0[slot] > 0)
    }
}

/// Every line with the letters of each of its stretches.
fn drafts(
    text: &RichText,
    styles: &Styles,
    marked: Option<Range<usize>>,
    names: Names,
    lettering: &Lettering,
) -> Vec<Draft> {
    // The places a style begins or ends, in order; the lines are walked along them.
    let mut edges: Vec<(usize, usize, bool)> = styles
        .spans
        .iter()
        .filter_map(|(range, kind)| Some((range, Active::slot(*kind)?)))
        .flat_map(|(range, slot)| [(range.start, slot, true), (range.end, slot, false)])
        .collect();
    edges.sort_unstable();
    let mut edges = edges.into_iter().peekable();
    let mut active = Active::default();

    let mut out = Vec::new();
    let mut start = 0;
    for source in text.as_str().split('\n') {
        let range = start..start + source.len();
        start = range.end + 1;
        let mut blocks = Blocks::default();
        for kind in styles.blocks_of(&range) {
            match kind {
                RangeKind::Heading => blocks.heading = true,
                RangeKind::BlockQuote => blocks.quote = true,
                _ => blocks.code = true,
            }
        }
        let line = DrawnLine::new(text, range.clone(), names);

        // Where the letters may change: at style edges, pills and the composition.
        let mut cuts: Vec<usize> = vec![range.start, range.end];
        for stand in line.stands.iter().filter(|stand| stand.is_pill) {
            cuts.push(range.start + stand.text.start);
            cuts.push(range.start + stand.text.end);
        }
        if let Some(marked) = &marked {
            cuts.extend(
                [marked.start, marked.end]
                    .into_iter()
                    .filter(|at| range.contains(at)),
            );
        }
        let mut line_edges = Vec::new();
        while let Some(edge) = edges.next_if(|edge| edge.0 <= range.end) {
            cuts.push(edge.0.max(range.start));
            line_edges.push(edge);
        }
        cuts.sort_unstable();
        cuts.dedup();

        let mut runs: Vec<TextRun> = Vec::new();
        let mut code: Vec<Range<usize>> = Vec::new();
        let mut line_edges = line_edges.into_iter().peekable();
        for piece in cuts.windows(2).map(|cut| cut[0]..cut[1]) {
            while let Some((_, slot, begins)) = line_edges.next_if(|edge| edge.0 <= piece.start) {
                active.0[slot] = if begins {
                    active.0[slot] + 1
                } else {
                    active.0[slot].saturating_sub(1)
                };
            }
            let drawn = line.to_drawn(piece.start)..line.to_drawn(piece.end);
            let is_pill = text.pill_at(piece.start).is_some();
            let is_marked = marked
                .as_ref()
                .is_some_and(|marked| marked.start <= piece.start && piece.end <= marked.end);
            let run = letters(drawn.len(), active, blocks, is_pill, is_marked, lettering);
            if active.has(RangeKind::InlineCode) && !is_pill {
                match code.last_mut() {
                    Some(last) if last.end == drawn.start => last.end = drawn.end,
                    _ => code.push(drawn),
                }
            }
            match runs.last_mut() {
                Some(last) if looks_like(last, &run) => last.len += run.len,
                _ => runs.push(run),
            }
        }
        for (_, slot, begins) in line_edges {
            active.0[slot] = if begins {
                active.0[slot] + 1
            } else {
                active.0[slot].saturating_sub(1)
            };
        }
        let runs = with_emoji_runs(&line.drawn, runs);
        out.push(Draft {
            line,
            blocks,
            runs,
            code,
        });
    }
    out
}

fn looks_like(a: &TextRun, b: &TextRun) -> bool {
    a.font == b.font
        && a.color == b.color
        && a.underline == b.underline
        && a.strikethrough == b.strikethrough
}

fn letters(
    len: usize,
    active: Active,
    blocks: Blocks,
    is_pill: bool,
    is_marked: bool,
    lettering: &Lettering,
) -> TextRun {
    let is_code = !is_pill && (active.has(RangeKind::InlineCode) || blocks.code);
    let mut font = if is_code {
        lettering.code_font.clone()
    } else {
        lettering.font.clone()
    };
    if is_pill {
        font.weight = FontWeight::SEMIBOLD;
    } else if active.has(RangeKind::Strong) || blocks.heading {
        font.weight = FontWeight::BOLD;
    }
    if active.has(RangeKind::Em) {
        font.style = FontStyle::Italic;
    }
    let color: Hsla = if is_pill {
        theme::mention()
    } else if active.has(RangeKind::Marker) {
        theme::text_muted()
    } else if active.has(RangeKind::Link) {
        theme::primary()
    } else if blocks.quote && !blocks.heading {
        theme::text_3()
    } else {
        theme::text()
    }
    .into();
    let underline = if is_marked {
        Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(theme::primary().into()),
            wavy: false,
        })
    } else {
        active.has(RangeKind::Underline).then(|| UnderlineStyle {
            thickness: px(1.0),
            color: None,
            wavy: false,
        })
    };
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline,
        strikethrough: active.has(RangeKind::Strike).then(|| StrikethroughStyle {
            thickness: px(1.0),
            color: None,
        }),
    }
}
