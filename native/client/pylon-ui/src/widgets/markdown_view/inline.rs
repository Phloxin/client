//! One line of a message shaped into letters and cut into rows.
//!
//! Inline code is smaller than the text around it, and it and mentions have room at their ends. A
//! line is therefore made of pieces that are shaped apart and set side by side on one baseline.

use std::ops::Range;

use gpui::{
    Font, FontStyle, FontWeight, Hsla, Pixels, ShapedLine, ShapedLineCursor, SharedString,
    StrikethroughStyle, TextRun, UnderlineStyle, WindowTextSystem, px,
};

use super::colors;
use super::prepared::{Line, PreparedMarkdown, Style};
use crate::emoji_text::is_pictograph;
use crate::fonts::{emoji_font, ui_font};
use crate::{code_colors, theme};

/// The fonts of a view, found once.
#[derive(Clone)]
pub(super) struct Fonts {
    pub text: Font,
    pub code: Font,
    pub emoji: Font,
}

impl Fonts {
    pub fn new(cx: &gpui::App) -> Self {
        Self {
            text: ui_font(),
            code: crate::fonts::code_font(cx),
            emoji: emoji_font(),
        }
    }
}

/// The letters of a block.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Lettering {
    pub size: f32,
    pub line_height: f32,
    pub color: Hsla,
    pub weight: FontWeight,
    pub code_block: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PieceKind {
    Text,
    Code,
    Pill,
}

impl PieceKind {
    pub fn of(style: &Style) -> Self {
        match (style.pill, style.code) {
            (Some(_), _) => Self::Pill,
            (None, true) => Self::Code,
            (None, false) => Self::Text,
        }
    }

    /// The size of its letters.
    pub fn size(self, lettering: &Lettering) -> Pixels {
        match self {
            Self::Code => px(lettering.size * colors::CODE_SCALE),
            Self::Text | Self::Pill => px(lettering.size),
        }
    }

    pub fn padding(self) -> f32 {
        match self {
            Self::Text => 0.0,
            Self::Code => colors::CODE_PADDING.0,
            Self::Pill => colors::PILL_PADDING,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many bytes this thread has had shaped.
    pub(super) static SHAPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// All shaping of the view goes through here, so that the tests can tell how much there is.
pub(super) fn shape(
    system: &WindowTextSystem,
    text: SharedString,
    size: Pixels,
    runs: &[TextRun],
) -> ShapedLine {
    #[cfg(test)]
    SHAPED.set(SHAPED.get() + text.len());
    system.shape_line(text, size, runs, None)
}

struct Piece {
    kind: PieceKind,
    /// The text it stands for. A mention's is one character, whatever name is drawn.
    text: Range<usize>,
    drawn: SharedString,
    runs: Vec<TextRun>,
    size: Pixels,
    shaped: ShapedLine,
    /// Whether the letters are drawn in the order they are written in.
    in_order: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Break {
    /// Only where a row has nothing better.
    Forced,
    Word,
}

/// Letters that stay together, in the order they are written in.
struct Cluster {
    piece: u32,
    /// Where it starts in what the piece draws.
    at: u32,
    /// With the room at the end of its piece.
    advance: f32,
    /// Whether a row may start with it.
    before: Break,
    is_space: bool,
}

/// A line whose letters are shaped and whose rows are not yet known.
pub(super) struct ShapedText {
    pieces: Vec<Piece>,
    clusters: Vec<Cluster>,
    text: Range<usize>,
    /// Its width in one row.
    pub width: f32,
}

/// A piece, or a part of one, in a row.
pub(super) struct Fragment {
    pub kind: PieceKind,
    /// From the left edge of the row.
    pub x: f32,
    pub width: f32,
    /// Between its left edge and its first letter.
    pub inset: f32,
    pub text: Range<usize>,
    pub shaped: ShapedLine,
    /// Whether the piece starts and ends in this row.
    pub first: bool,
    pub last: bool,
}

pub(super) struct TextRow {
    pub text: Range<usize>,
    pub width: f32,
    /// None where the row was measured and not shaped.
    pub fragments: Vec<Fragment>,
    /// Where the stretches of a very long measured row start, after the first.
    pub stops: Vec<Stop>,
}

/// Where a stretch of a row starts.
#[derive(Clone, Copy)]
pub(super) struct Stop {
    pub at: usize,
    /// From the left edge of the row.
    pub x: f32,
}

impl ShapedText {
    pub fn new(
        prepared: &PreparedMarkdown,
        line: &Line,
        names: &[SharedString],
        lettering: &Lettering,
        fonts: &Fonts,
        system: &WindowTextSystem,
    ) -> Self {
        let spans = &prepared.spans[line.spans.clone()];
        let mut pieces: Vec<Piece> = Vec::new();
        let mut first = 0;
        while let Some(span) = spans.get(first) {
            let kind = PieceKind::of(&span.style);
            let mut end = first + 1;
            while kind != PieceKind::Pill
                && spans
                    .get(end)
                    .is_some_and(|next| PieceKind::of(&next.style) == kind)
            {
                end += 1;
            }
            let text = span.range.start..spans[end - 1].range.end;
            let size = kind.size(lettering);
            let (drawn, runs): (SharedString, Vec<TextRun>) = match span.style.pill {
                Some(pill) => {
                    let name = names.get(pill as usize).cloned().unwrap_or_default();
                    let run = run(name.len(), &span.style, lettering, fonts);
                    (name, vec![run])
                }
                None => {
                    let runs = spans[first..end]
                        .iter()
                        .map(|span| run(span.range.len(), &span.style, lettering, fonts))
                        .collect();
                    (prepared.text[text.clone()].to_string().into(), runs)
                }
            };
            let shaped = shape(system, drawn.clone(), size, &runs);
            pieces.push(Piece {
                kind,
                text,
                drawn,
                runs,
                size,
                in_order: in_order(&shaped),
                shaped,
            });
            first = end;
        }
        let clusters = clusters(&pieces);
        Self {
            width: clusters.iter().map(|cluster| cluster.advance).sum(),
            pieces,
            clusters,
            text: line.range.clone(),
        }
    }

    /// The widest part that is not broken as long as there is room for it.
    pub fn widest_word(&self) -> f32 {
        let (mut widest, mut word) = (0.0_f32, 0.0);
        for cluster in &self.clusters {
            if cluster.before == Break::Word {
                word = 0.0;
            }
            word += cluster.advance;
            if !cluster.is_space {
                widest = widest.max(word);
            }
        }
        widest
    }

    /// The widest part that is not broken even when there is no room for it.
    pub fn widest_letter(&self) -> f32 {
        let widths = self.clusters.iter().map(|cluster| cluster.advance);
        widths.fold(0.0, f32::max)
    }

    /// The rows of this line in `width`, or its only row without one.
    pub fn rows(&self, width: Option<f32>, system: &WindowTextSystem) -> Vec<TextRow> {
        // Widths are sums of rounded numbers: a text must fit in the width it was measured to have.
        let width = width.map(|width| width + 0.05);
        let mut starts = vec![0];
        if let Some(width) = width.filter(|width| self.width > *width) {
            let mut row_start = 0;
            let mut x = 0.0;
            // The last place the row could end, and where it is.
            let mut best: Option<(usize, f32)> = None;
            for (i, cluster) in self.clusters.iter().enumerate() {
                if i > row_start && cluster.before == Break::Word {
                    best = Some((i, x));
                }
                // Spaces at the end of a row reach past it.
                if x + cluster.advance > width && i > row_start && !cluster.is_space {
                    let (at, before) = best.take().unwrap_or((i, x));
                    starts.push(at);
                    row_start = at;
                    x -= before;
                    // A word longer than a row that began after spaces.
                    if x + cluster.advance > width && i > row_start {
                        starts.push(i);
                        row_start = i;
                        x = 0.0;
                    }
                }
                x += cluster.advance;
            }
        }
        starts.push(self.clusters.len());
        let mut cut = Cut::default();
        starts
            .windows(2)
            .map(|row| self.row(row[0]..row[1], &mut cut, system))
            .collect()
    }

    fn row<'a>(
        &'a self,
        range: Range<usize>,
        cut: &mut Cut<'a>,
        system: &WindowTextSystem,
    ) -> TextRow {
        let mut fragments = Vec::new();
        let mut x = 0.0;
        let mut at = range.start;
        while at < range.end {
            let index = self.clusters[at].piece;
            let mut end = at;
            let mut width = 0.0;
            while end < range.end && self.clusters[end].piece == index {
                width += self.clusters[end].advance;
                end += 1;
            }
            let piece = &self.pieces[index as usize];
            let first = self.clusters[at].at == 0;
            let last = self
                .clusters
                .get(end)
                .is_none_or(|next| next.piece != index);
            let drawn = self.clusters[at].at as usize..if last {
                piece.drawn.len()
            } else {
                self.clusters[end].at as usize
            };
            let text = if piece.kind == PieceKind::Pill {
                piece.text.clone()
            } else {
                piece.text.start + drawn.start..piece.text.start + drawn.end
            };
            fragments.push(Fragment {
                kind: piece.kind,
                x,
                width,
                inset: if first { piece.kind.padding() } else { 0.0 },
                text,
                shaped: if first && last {
                    piece.shaped.clone()
                } else {
                    cut.take(piece, index, drawn, system)
                },
                first,
                last,
            });
            x += width;
            at = end;
        }
        // Between two clusters a mention that is broken belongs to both rows.
        let text = match (fragments.first(), fragments.last()) {
            (Some(first), Some(last)) => first.text.start..last.text.end,
            _ => self.text.clone(),
        };
        TextRow {
            text,
            width: x,
            fragments,
            stops: Vec::new(),
        }
    }
}

/// Cuts pieces into their rows from left to right.
#[derive(Default)]
struct Cut<'a> {
    /// The piece at hand, up to where it is cut, and what cuts it. Splitting off a row and keeping the
    /// rest would copy all that is left of a paragraph for every one of its rows.
    rest: Option<(u32, usize, ShapedLineCursor<'a>)>,
}

impl<'a> Cut<'a> {
    fn take(
        &mut self,
        piece: &'a Piece,
        index: u32,
        range: Range<usize>,
        system: &WindowTextSystem,
    ) -> ShapedLine {
        if !piece.in_order {
            // Text that runs from right to left is ordered anew within each row.
            return shape(
                system,
                piece.drawn[range.clone()].to_string().into(),
                piece.size,
                &runs_within(&piece.runs, range),
            );
        }
        let mut rest = match self.rest.take() {
            Some((of, at, rest)) if of == index && at == range.start => rest,
            _ => {
                let mut whole = piece.shaped.cursor();
                whole.take_until(range.start);
                whole
            }
        };
        let row = rest.take_until(range.end);
        self.rest = Some((index, range.end, rest));
        row
    }
}

/// The letters of a part of a line, for a text whose rows were found without shaping it. `text` begins
/// and ends in the same line, and within no mention or emoji.
pub(super) fn letters(
    prepared: &PreparedMarkdown,
    text: Range<usize>,
    names: &[SharedString],
    lettering: &Lettering,
    fonts: &Fonts,
    system: &WindowTextSystem,
) -> Vec<Fragment> {
    let mut out = Vec::new();
    let Some(line) = prepared.line_at(text.start) else {
        return out;
    };
    let spans = &prepared.spans[..line.spans.end];
    let kind_at = |i: usize| {
        let span = spans.get(i).filter(|_| i >= line.spans.start);
        span.map(|span| PieceKind::of(&span.style))
    };
    let mut i = prepared.span_at(text.start).max(line.spans.start);
    let mut x = 0.0;
    while let Some(span) = spans.get(i).filter(|span| span.range.start < text.end) {
        let kind = PieceKind::of(&span.style);
        let start = span.range.start.max(text.start);
        if let Some(pill) = span.style.pill {
            let name = names.get(pill as usize).cloned().unwrap_or_default();
            let runs = [run(name.len(), &span.style, lettering, fonts)];
            let shaped = shape(system, name, kind.size(lettering), &runs);
            let width = f32::from(shaped.width) + 2.0 * kind.padding();
            out.push(Fragment {
                kind,
                x,
                width,
                inset: kind.padding(),
                text: span.range.clone(),
                shaped,
                first: true,
                last: true,
            });
            x += width;
            i += 1;
            continue;
        }
        let first = start == span.range.start && (i == 0 || kind_at(i - 1) != Some(kind));
        let mut runs = Vec::new();
        let mut end = start;
        while let Some(span) = spans
            .get(i)
            .filter(|span| span.range.start < text.end && PieceKind::of(&span.style) == kind)
        {
            let upto = span.range.end.min(text.end);
            runs.push(run(upto - end, &span.style, lettering, fonts));
            end = upto;
            i += 1;
        }
        let last = end == spans[i - 1].range.end && kind_at(i) != Some(kind);
        let shaped = shape(
            system,
            prepared.text[start..end].to_string().into(),
            kind.size(lettering),
            &runs,
        );
        let inset = if first { kind.padding() } else { 0.0 };
        let after = if last { kind.padding() } else { 0.0 };
        let width = inset + f32::from(shaped.width) + after;
        out.push(Fragment {
            kind,
            x,
            width,
            inset,
            text: start..end,
            shaped,
            first,
            last,
        });
        x += width;
    }
    out
}

fn runs_within(runs: &[TextRun], range: Range<usize>) -> Vec<TextRun> {
    let mut start = 0;
    runs.iter()
        .filter_map(|run| {
            let end = start + run.len;
            let len = end.min(range.end).saturating_sub(start.max(range.start));
            start = end;
            (len > 0).then(|| TextRun { len, ..run.clone() })
        })
        .collect()
}

fn in_order(shaped: &ShapedLine) -> bool {
    shaped
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .is_sorted_by_key(|glyph| glyph.index)
}

fn clusters(pieces: &[Piece]) -> Vec<Cluster> {
    let mut out: Vec<Cluster> = Vec::new();
    // The character before the cluster at hand, whatever piece it is in.
    let mut previous: Option<char> = None;
    // Whether that is a hyphen after a letter: one that begins a word, as options do, stays with it.
    let mut ends_part = false;
    let mut widths: Vec<(usize, f32)> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        widths.clear();
        let mut glyphs = piece
            .shaped
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .peekable();
        while let Some(glyph) = glyphs.next() {
            let end = glyphs
                .peek()
                .map_or(piece.shaped.width, |next| next.position.x);
            let width = f32::from(end - glyph.position.x);
            match widths.last_mut() {
                Some(last) if last.0 == glyph.index => last.1 += width,
                _ => widths.push((glyph.index, width)),
            }
        }
        if !piece.in_order {
            widths.sort_by_key(|&(at, _)| at);
            widths.dedup_by(|next, kept| {
                let same = next.0 == kept.0;
                if same {
                    kept.1 += next.1;
                }
                same
            });
        }
        // Letters without a shape of their own at the start belong to the first that has one.
        match widths.first_mut() {
            Some(first) => first.0 = 0,
            None => widths.push((0, 0.0)),
        }
        let count = widths.len();
        for (i, &(at, width)) in widths.iter().enumerate() {
            let end = widths.get(i + 1).map_or(piece.drawn.len(), |next| next.0);
            let text = piece.drawn.get(at..end).unwrap_or_default();
            let next = text.chars().next();
            let may_break = next.is_some_and(|next| breaks_between(previous, ends_part, next));
            let mut advance = width;
            if i == 0 {
                advance += piece.kind.padding();
            }
            if i + 1 == count {
                advance += piece.kind.padding();
            }
            out.push(Cluster {
                piece: index as u32,
                at: at as u32,
                advance,
                before: if may_break {
                    Break::Word
                } else {
                    Break::Forced
                },
                is_space: next.is_some_and(is_space),
            });
            for c in text.chars() {
                ends_part = is_hyphen(c) && previous.is_some_and(char::is_alphanumeric);
                previous = Some(c);
            }
        }
    }
    out
}

/// Whether a row may end before `next`. `ends_part` is whether the character before it is a hyphen after a
/// letter.
pub(super) fn breaks_between(previous: Option<char>, ends_part: bool, next: char) -> bool {
    match previous {
        Some(previous) if is_hyphen(previous) => ends_part && next.is_alphabetic(),
        Some(previous) => may_break(previous, next),
        None => false,
    }
}

/// White space a row may end after.
pub(super) fn is_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{202f}')
}

pub(super) fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{2010}' | '\u{2013}' | '\u{2014}')
}

/// Whether a row may end between two characters. A rough reading of Unicode's rules: after spaces, and
/// around the characters of scripts that are written without spaces, except where a
/// closing sign would start a row or an opening one end it.
fn may_break(before: char, after: char) -> bool {
    if is_space(after) {
        return false;
    }
    if is_space(before) || before == '\u{200b}' {
        return true;
    }
    if !(stands_alone(before) || stands_alone(after)) {
        return false;
    }
    !(opens(before) || never_first(after))
}

fn stands_alone(c: char) -> bool {
    matches!(c,
        '\u{2e80}'..='\u{2fff}' | '\u{3001}'..='\u{30ff}' | '\u{3100}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}'
        | '\u{ff01}'..='\u{ff9f}' | '\u{20000}'..='\u{3fffd}')
        || c >= '\u{1f000}' && is_pictograph(c)
}

fn opens(c: char) -> bool {
    matches!(
        c,
        '(' | '['
            | '{'
            | '"'
            | '\''
            | '\u{201c}'
            | '\u{2018}'
            | '（'
            | '「'
            | '『'
            | '【'
            | '〈'
            | '《'
            | '〔'
            | '［'
            | '｛'
            | '\u{2060}'
            | '\u{200d}'
            | '\u{a0}'
            | '\u{202f}'
            | '\u{feff}'
    )
}

fn never_first(c: char) -> bool {
    matches!(c,
        ')' | ']' | '}' | '"' | '\'' | '!' | '?' | ',' | '.' | ':' | ';' | '%' | '\u{201d}' | '\u{2019}'
        | '\u{2026}' | '、' | '。' | '，' | '．' | '・' | '：' | '；' | '？' | '！' | '）' | '」' | '』'
        | '】' | '〉' | '》' | '〕' | '］' | '｝' | 'ー' | '々' | '〜' | 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ'
        | 'ぉ' | 'っ' | 'ゃ' | 'ゅ' | 'ょ' | 'ゎ' | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ッ' | 'ャ'
        | 'ュ' | 'ョ' | 'ヮ' | 'ヵ' | 'ヶ' | '\u{2060}' | '\u{200d}' | '\u{a0}' | '\u{202f}'
        | '\u{feff}' | '\u{fe0f}' | '\u{300}'..='\u{36f}' | '\u{3099}'..='\u{309c}'
        | '\u{1f3fb}'..='\u{1f3ff}')
}

pub(super) fn run(len: usize, style: &Style, lettering: &Lettering, fonts: &Fonts) -> TextRun {
    use pylon_highlight::Class;
    let is_pill = style.pill.is_some();
    let mut font = if style.emoji {
        fonts.emoji.clone()
    } else if !is_pill && (style.code || lettering.code_block) {
        fonts.code.clone()
    } else {
        fonts.text.clone()
    };
    font.weight = if is_pill {
        FontWeight::SEMIBOLD
    } else if style.bold || matches!(style.class, Some(Class::Strong | Class::Section)) {
        FontWeight::BOLD
    } else {
        lettering.weight
    };
    // An emoji leans in no font.
    if (style.italic || style.class == Some(Class::Emphasis)) && !style.emoji {
        font.style = FontStyle::Italic;
    }
    let color = if is_pill {
        theme::mention().into()
    } else if style.code {
        theme::text().into()
    } else if style.link.is_some() {
        theme::primary().into()
    } else {
        style.class.map_or(lettering.color, code_colors::of_class)
    };
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: style.underline.then(|| UnderlineStyle {
            thickness: px(1.0),
            color: Some(color),
            wavy: false,
        }),
        strikethrough: style.strike.then(|| StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color),
        }),
    }
}
