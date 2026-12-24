//! Where everything of a message is drawn. All places are in pixels from the top left corner of the view.

use std::collections::HashMap;
use std::ops::{Deref, Range};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{FontWeight, Hsla, SharedString, WindowTextSystem, px};
use pylon_markdown::Align;

use super::colors::*;
use super::inline::{Fonts, Fragment, Lettering, PieceKind, ShapedText, Stop, TextRow, letters};
use super::measure::{Extent, Widths};
use super::prepared::{Block, MarkdownSize, PreparedMarkdown, TextKind};
use crate::{code_colors, theme};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        (self.x..self.right()).contains(&x) && (self.y..self.bottom()).contains(&y)
    }
}

/// The place a text is drawn for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MarkdownLook {
    /// A message.
    #[default]
    Chat,
    /// What a person says about themselves on their page: larger text in the colour of the elements
    /// around it, smaller headings, and no space above the first block.
    Profile,
    /// A file: as a message, with code blocks as wide as the room.
    Document,
}

/// How a text is drawn, whatever it says.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Face {
    pub look: MarkdownLook,
    pub color: Hsla,
    /// The theme's, when it was laid out: its colours and letters are in the layout.
    version: u32,
}

impl Face {
    /// `around` is the text colour of the elements around the view.
    pub fn new(look: MarkdownLook, around: Hsla) -> Self {
        let color = match look {
            MarkdownLook::Profile => around,
            MarkdownLook::Chat | MarkdownLook::Document => theme::text_2().into(),
        };
        Self {
            look,
            color,
            version: theme::version(),
        }
    }
}

/// A background, a bar or a line of a block.
pub(super) struct Shape {
    pub rect: Rect,
    pub color: Hsla,
    pub radius: f32,
    /// A line of one pixel around it.
    pub border: Option<Hsla>,
}

/// Where the letters of a row stand, and the boxes behind some of them: from the top of the row.
#[derive(Clone, Copy, Default)]
pub(super) struct Metrics {
    pub baseline: f32,
    /// Top and height.
    pub code: (f32, f32),
    pub pill: (f32, f32),
}

pub(super) struct Row {
    pub top: f32,
    pub height: f32,
    pub left: f32,
    pub text: Range<usize>,
    pub width: f32,
    /// Its letters, unless they are shaped when they are asked for: see [`Layout::letters`].
    pub fragments: Vec<Fragment>,
    /// Which of the layout's letterings it is in.
    pub lettering: u16,
    /// Whether a line break follows, which is shown when it is selected.
    pub breaks: bool,
    /// Which points are closest to it among rows that stand side by side.
    pub reach: Range<f32>,
}

/// A part of the view that scrolls sideways.
pub(super) struct Area {
    /// What is seen of it.
    pub clip: Rect,
    /// How far it can be scrolled.
    pub max: f32,
    /// Where its scrollbar runs.
    pub track: Rect,
}

impl Area {
    /// The scrollbar's handle.
    pub fn thumb(&self, scroll: f32) -> Rect {
        let part = self.clip.width / (self.clip.width + self.max);
        let width = (self.track.width * part)
            .max(24.0)
            .min(self.track.width.max(0.0));
        let travel = self.track.width - width;
        Rect {
            x: self.track.x + travel * (scroll / self.max).clamp(0.0, 1.0),
            width,
            ..self.track
        }
    }

    /// How far it is scrolled when its handle starts at `x`.
    pub fn scroll_for_thumb(&self, x: f32) -> f32 {
        let travel = self.track.width - self.thumb(0.0).width;
        if travel <= 0.0 {
            return 0.0;
        }
        ((x - self.track.x) / travel).clamp(0.0, 1.0) * self.max
    }
}

/// Shapes and rows that are drawn together, all of them inside `area` if there is one.
pub(super) struct Section {
    pub shapes: Range<usize>,
    pub rows: Range<usize>,
    pub area: Option<usize>,
    pub top: f32,
    pub bottom: f32,
}

/// Something in the text that can be pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Link(u32),
    Mention(u32),
}

pub(super) struct Layout {
    pub prepared: Arc<PreparedMarkdown>,
    pub names: Vec<SharedString>,
    pub face: Face,
    /// The room it was laid out for.
    pub room: f32,
    /// How far its widest part reaches, scrolled parts by what is seen of them.
    pub widest: f32,
    pub height: f32,
    pub line_height: f32,
    pub sections: Vec<Section>,
    pub shapes: Vec<Shape>,
    pub rows: Vec<Row>,
    pub areas: Vec<Area>,
    letterings: Vec<(Lettering, Metrics)>,
    /// Whether the rows were found by measuring, and are shaped when they are asked for.
    measured: bool,
    /// Where the stretches of the very long rows start.
    stops: HashMap<usize, Vec<Stop>>,
    fonts: Fonts,
    system: Rc<WindowTextSystem>,
    section_heights: Heights,
    shape_heights: Heights,
    row_heights: Heights,
}

/// Where things that are drawn in order stand, to find those in sight without looking at all of them.
#[derive(Default)]
struct Heights {
    /// How far down what comes before each and itself reach. Empty for a few things.
    down: Vec<f32>,
    /// How far up it and what comes after it reach.
    up: Vec<f32>,
    /// Things so high that they would be in the way of finding the others.
    tall: Vec<usize>,
}

impl Heights {
    const FEW: usize = 256;
    const TALL: f32 = 4_000.0;

    /// `spans` are the top and the bottom of each.
    fn new(spans: impl ExactSizeIterator<Item = (f32, f32)>) -> Self {
        let mut out = Self::default();
        if spans.len() <= Self::FEW {
            return out;
        }
        let mut lowest = f32::NEG_INFINITY;
        for (i, (top, bottom)) in spans.enumerate() {
            if bottom - top > Self::TALL {
                out.tall.push(i);
                out.up.push(f32::INFINITY);
            } else {
                lowest = lowest.max(bottom);
                out.up.push(top);
            }
            out.down.push(lowest);
        }
        let mut highest = f32::INFINITY;
        for top in out.up.iter_mut().rev() {
            highest = highest.min(*top);
            *top = highest;
        }
        out
    }

    /// Those of `among` that may reach into `seen`, in their order.
    fn within(
        &self,
        among: Range<usize>,
        seen: &Range<f32>,
    ) -> impl Iterator<Item = usize> + use<> {
        let (mut before, mut after, mut near) = (Vec::new(), Vec::new(), among.clone());
        if !self.down.is_empty() {
            let first = self.down.partition_point(|down| *down < seen.start);
            let end = self.up.partition_point(|up| *up <= seen.end);
            near = first.clamp(among.start, among.end)..end.clamp(among.start, among.end);
            for &i in self.tall.iter().filter(|i| among.contains(i)) {
                if i < near.start {
                    before.push(i);
                } else if i >= near.end {
                    after.push(i);
                }
            }
        }
        before.into_iter().chain(near).chain(after)
    }
}

/// A row with its letters.
pub(super) struct Drawn<'a> {
    pub row: &'a Row,
    letters: Letters<'a>,
    pub width: f32,
}

enum Letters<'a> {
    Kept(&'a [Fragment]),
    Made(Vec<Fragment>),
}

impl Deref for Letters<'_> {
    type Target = [Fragment];

    fn deref(&self) -> &[Fragment] {
        match self {
            Self::Kept(fragments) => fragments,
            Self::Made(fragments) => fragments,
        }
    }
}

/// A text of more bytes is measured and not shaped. No message is as long; for a file, shaping as much
/// takes some milliseconds.
pub(super) const MOST_SHAPED: usize = 16 * 1024;

/// How thick the lines of a table are.
pub(super) const LINE: f32 = 1.0;

/// Room without end, to learn how wide a text would like to be.
pub(super) const UNBOUNDED: f32 = 1.0e6;

impl Layout {
    pub fn new(
        prepared: Arc<PreparedMarkdown>,
        names: Vec<SharedString>,
        face: Face,
        room: f32,
        fonts: &Fonts,
        system: &Rc<WindowTextSystem>,
    ) -> Self {
        let measured = prepared.text.len() > MOST_SHAPED;
        Self::found_by(measured, prepared, names, face, room, fonts, system)
    }

    /// As `new`, with the rows found by measuring or by shaping.
    pub fn found_by(
        measured: bool,
        prepared: Arc<PreparedMarkdown>,
        names: Vec<SharedString>,
        face: Face,
        room: f32,
        fonts: &Fonts,
        system: &Rc<WindowTextSystem>,
    ) -> Self {
        let (size, line_height) = match prepared.options.size {
            MarkdownSize::Normal => {
                let size = match face.look {
                    MarkdownLook::Profile => PROFILE_TEXT_SIZE,
                    MarkdownLook::Chat | MarkdownLook::Document => TEXT_SIZE,
                };
                (size, size * LINE_HEIGHT)
            }
            MarkdownSize::Medium => MEDIUM,
            MarkdownSize::Large => LARGE,
        };
        let mut flow = Flow {
            out: Self {
                prepared: prepared.clone(),
                names,
                face,
                room,
                widest: 0.0,
                height: 0.0,
                line_height,
                sections: Vec::new(),
                shapes: Vec::new(),
                rows: Vec::with_capacity(prepared.lines.len()),
                areas: Vec::new(),
                letterings: Vec::new(),
                measured,
                stops: HashMap::new(),
                fonts: fonts.clone(),
                system: system.clone(),
                section_heights: Heights::default(),
                shape_heights: Heights::default(),
                row_heights: Heights::default(),
            },
            y: 0.0,
            size,
            fonts,
            system,
            widths: Widths::new(fonts, system),
            broken: Vec::new(),
        };
        let place = Place {
            x: 0.0,
            width: room,
            color: face.color,
        };
        let space_above = !prepared.options.compact && face.look != MarkdownLook::Profile;
        flow.blocks(&prepared.blocks, place, space_above);
        flow.out.height = flow.y;
        let mut out = flow.out;
        out.section_heights = Heights::new(out.sections.iter().map(|s| (s.top, s.bottom)));
        let shapes = out.shapes.iter();
        out.shape_heights = Heights::new(shapes.map(|s| (s.rect.y, s.rect.bottom())));
        let rows = out.rows.iter();
        out.row_heights = Heights::new(rows.map(|row| (row.top, row.top + row.height)));
        out
    }

    /// The sections that reach into `seen`, from the top of the view.
    pub fn sections_in(&self, seen: Range<f32>) -> impl Iterator<Item = &Section> {
        let all = 0..self.sections.len();
        self.section_heights
            .within(all, &seen)
            .map(|i| &self.sections[i])
            .filter(move |section| section.bottom >= seen.start && section.top <= seen.end)
    }

    pub fn shapes_in(
        &self,
        section: &Section,
        seen: Range<f32>,
    ) -> impl Iterator<Item = &Shape> + use<'_> {
        self.shape_heights
            .within(section.shapes.clone(), &seen)
            .map(|i| &self.shapes[i])
            .filter(move |shape| shape.rect.bottom() >= seen.start && shape.rect.y <= seen.end)
    }

    /// The rows of `among` that reach into `seen`.
    pub fn rows_in(
        &self,
        among: Range<usize>,
        seen: Range<f32>,
    ) -> impl Iterator<Item = usize> + use<'_> {
        self.row_heights.within(among, &seen).filter(move |i| {
            let row = &self.rows[*i];
            row.top + row.height >= seen.start && row.top <= seen.end
        })
    }

    pub fn metrics(&self, row: &Row) -> &Metrics {
        &self.letterings[row.lettering as usize].1
    }

    /// A row with its letters, of a very long one those between `across`, from its left edge.
    pub fn letters(&self, row: usize, across: Range<f32>) -> Drawn<'_> {
        self.drawn(row, |stops| {
            let first = stops.partition_point(|stop| stop.x <= across.start);
            first..stops.partition_point(|stop| stop.x < across.end).max(first)
        })
    }

    /// A row with its letters, of a very long one those around the place `offset` in the text.
    fn letters_at(&self, row: usize, offset: usize) -> Drawn<'_> {
        self.drawn(row, |stops| {
            let at = stops.partition_point(|stop| stop.at <= offset);
            at..at
        })
    }

    /// `wanted` tells the first and the last of the wanted stretches by where all but the first start.
    fn drawn(&self, i: usize, wanted: impl FnOnce(&[Stop]) -> Range<usize>) -> Drawn<'_> {
        let row = &self.rows[i];
        if !self.measured {
            return Drawn {
                row,
                letters: Letters::Kept(&row.fragments),
                width: row.width,
            };
        }
        let lettering = &self.letterings[row.lettering as usize].0;
        let make = |text: Range<usize>| {
            let (names, fonts) = (&self.names, &self.fonts);
            letters(&self.prepared, text, names, lettering, fonts, &self.system)
        };
        let Some(stops) = self.stops.get(&i) else {
            let made = make(row.text.clone());
            let width = made.last().map_or(0.0, |part| part.x + part.width);
            return Drawn {
                row,
                letters: Letters::Made(made),
                width,
            };
        };
        let wanted = wanted(stops);
        let mut made = Vec::new();
        for stretch in wanted.start..=wanted.end {
            let from = stretch.checked_sub(1).and_then(|i| stops.get(i));
            let (start, x) = from.map_or((row.text.start, 0.0), |stop| (stop.at, stop.x));
            let end = stops.get(stretch).map_or(row.text.end, |stop| stop.at);
            made.extend(make(start..end).into_iter().map(|part| Fragment {
                x: part.x + x,
                ..part
            }));
        }
        Drawn {
            row,
            letters: Letters::Made(made),
            width: row.width,
        }
    }

    /// The first row that shows `offset`.
    pub fn row_at(&self, offset: usize) -> Option<usize> {
        let i = self.rows.partition_point(|row| row.text.end < offset);
        let row = self.rows.get(i)?;
        (row.text.start <= offset).then_some(i)
    }

    /// The area a row is in.
    fn area_of(&self, row: usize) -> Option<usize> {
        let after = self
            .sections
            .partition_point(|section| section.rows.end <= row);
        self.sections.get(after)?.area
    }

    /// How far a row is moved to the left by the scrolling of its area.
    fn scrolled(&self, row: usize, scroll: &[f32]) -> f32 {
        self.area_of(row)
            .and_then(|area| scroll.get(area).copied())
            .unwrap_or(0.0)
    }

    /// The place in the text closest to a point.
    pub fn offset_at(&self, x: f32, y: f32, scroll: &[f32]) -> usize {
        if y < 0.0 {
            return 0;
        }
        if y >= self.height {
            return self.prepared.text.len();
        }
        let away = |at: f32, range: Range<f32>| (range.start - at).max(at - range.end).max(0.0);
        let mut best: Option<(f32, f32, usize)> = None;
        // Whatever is closest is in sight from here once anything is.
        let mut around = 32.0;
        let all = 0..self.rows.len();
        while around < 2.0 * self.height
            && self
                .rows_in(all.clone(), y - around..y + around)
                .next()
                .is_none()
        {
            around *= 4.0;
        }
        for i in self.rows_in(all, y - around..y + around) {
            let row = &self.rows[i];
            let dy = away(y, row.top..row.top + row.height);
            if best.is_some_and(|best| dy > best.0) {
                continue;
            }
            let dx = away(x + self.scrolled(i, scroll), row.reach.clone());
            if best.is_none_or(|best| (dy, dx) < (best.0, best.1)) {
                best = Some((dy, dx, i));
            }
        }
        best.map_or(0, |(_, _, i)| {
            let x = x + self.scrolled(i, scroll) - self.rows[i].left;
            self.letters(i, x..x).offset_at(x)
        })
    }

    /// The link or mention under a point.
    pub fn target_at(&self, x: f32, y: f32, scroll: &[f32]) -> Option<Target> {
        let i = self.rows_in(0..self.rows.len(), y..y).find(|&i| {
            let row = &self.rows[i];
            let x = x + self.scrolled(i, scroll) - row.left;
            (row.top..row.top + row.height).contains(&y) && (0.0..row.width).contains(&x)
        })?;
        if let Some(area) = self.area_of(i)
            && !self.areas[area].clip.contains(x, y)
        {
            return None;
        }
        let x = x + self.scrolled(i, scroll) - self.rows[i].left;
        let row = self.letters(i, x..x);
        let fragment = row
            .fragments()
            .iter()
            .find(|part| (part.x..part.x + part.width).contains(&x))?;
        let offset = match fragment.kind {
            PieceKind::Pill => fragment.text.start,
            _ => {
                let at = px((x - fragment.x - fragment.inset).max(0.0));
                let last = fragment.text.len().saturating_sub(1);
                fragment.text.start + fragment.shaped.index_for_x(at).unwrap_or(last).min(last)
            }
        };
        let style = self.prepared.style_at(offset)?;
        match style.pill {
            Some(pill) => Some(Target::Mention(pill)),
            None => style.link.map(Target::Link),
        }
    }

    /// Where a mention is drawn, the first row of it if it is broken.
    pub fn place_of_mention(&self, pill: u32, scroll: &[f32]) -> Option<Rect> {
        let spans = &self.prepared.spans;
        let span = spans.iter().find(|span| span.style.pill == Some(pill))?;
        let start = span.range.start;
        // A row that ends right before it does not show it.
        let i = self.row_at(start + 1)?;
        let row = self.letters_at(i, start);
        let part = row.letters.iter().find(|part| part.text.start == start)?;
        let (top, height) = self.metrics(row.row).pill;
        Some(Rect {
            x: row.row.left + part.x - self.scrolled(i, scroll),
            y: row.row.top + top,
            width: part.width,
            height,
        })
    }

    /// The area under a point, its scrollbar included.
    pub fn area_at(&self, x: f32, y: f32) -> Option<usize> {
        self.areas
            .iter()
            .position(|area| area.clip.contains(x, y) || area.track.contains(x, y))
    }

    /// How far an area must be scrolled to show the place `offset` is drawn at.
    pub fn reveal(&self, offset: usize, scroll: &[f32]) -> Option<(usize, f32)> {
        let i = self.row_at(offset)?;
        let area = self.area_of(i)?;
        let now = *scroll.get(area)?;
        let clip = self.areas[area].clip;
        let x = self.rows[i].left + self.letters_at(i, offset).x_at(offset);
        let wanted = if x - now < clip.x + REVEAL_MARGIN {
            x - clip.x - REVEAL_MARGIN
        } else if x - now > clip.right() - REVEAL_MARGIN {
            x - clip.right() + REVEAL_MARGIN
        } else {
            return None;
        };
        let wanted = wanted.clamp(0.0, self.areas[area].max);
        (wanted != now).then_some((area, wanted))
    }
}

/// Between a selection's moving end and the edge of the area it is scrolled into.
const REVEAL_MARGIN: f32 = 12.0;

#[cfg(test)]
impl Row {
    /// The stretches of a row whose letters are kept.
    pub fn spans(&self, range: &Range<usize>) -> Vec<Range<f32>> {
        spans(&self.fragments, range)
    }
}

impl Drawn<'_> {
    pub fn fragments(&self) -> &[Fragment] {
        &self.letters
    }

    /// The stretches of the row that show `range`, from its left edge. More than one where text runs in
    /// both directions.
    pub fn spans(&self, range: &Range<usize>) -> Vec<Range<f32>> {
        spans(&self.letters, range)
    }

    /// The place in its text closest to `x`, from its left edge.
    fn offset_at(&self, x: f32) -> usize {
        let Some(part) = self
            .letters
            .iter()
            .find(|part| x < part.x + part.width)
            .or(self.letters.last())
        else {
            return self.row.text.start;
        };
        if part.kind == PieceKind::Pill {
            return if x < part.x + part.width / 2.0 {
                part.text.start
            } else {
                part.text.end
            };
        }
        let letters = f32::from(part.shaped.width);
        let at = (x - part.x - part.inset).clamp(0.0, letters);
        part.text.start + part.shaped.closest_index_for_x(px(at))
    }

    fn x_at(&self, offset: usize) -> f32 {
        for part in self.letters.iter() {
            if offset <= part.text.start {
                return part.x;
            }
            if offset < part.text.end {
                let at = part.shaped.x_for_index(offset - part.text.start);
                return part.x + part.inset + f32::from(at);
            }
        }
        self.width
    }
}

fn spans(fragments: &[Fragment], range: &Range<usize>) -> Vec<Range<f32>> {
    let mut out: Vec<Range<f32>> = Vec::new();
    let mut add = |span: Range<f32>| match out.last_mut() {
        Some(last) if (last.end - span.start).abs() < 0.01 => last.end = span.end,
        _ => out.push(span),
    };
    for part in fragments {
        let (start, end) = (
            range.start.max(part.text.start),
            range.end.min(part.text.end),
        );
        if start >= end {
            continue;
        }
        if part.kind == PieceKind::Pill || (start..end) == part.text {
            add(part.x..part.x + part.width);
            continue;
        }
        let wanted = start - part.text.start..end - part.text.start;
        let left = part.x + part.inset;
        let mut open: Option<f32> = None;
        for glyph in part.shaped.runs.iter().flat_map(|run| run.glyphs.iter()) {
            let x = left + f32::from(glyph.position.x);
            match (wanted.contains(&glyph.index), open) {
                (true, None) => open = Some(x),
                (false, Some(from)) => {
                    add(from..x);
                    open = None;
                }
                _ => {}
            }
        }
        if let Some(from) = open {
            add(from..left + f32::from(part.shaped.width));
        }
    }
    out
}

/// The room for a block and the colour of its text.
#[derive(Clone, Copy)]
struct Place {
    x: f32,
    width: f32,
    color: Hsla,
}

struct Flow<'a> {
    out: Layout,
    y: f32,
    size: f32,
    fonts: &'a Fonts,
    system: &'a WindowTextSystem,
    widths: Widths<'a>,
    /// The rows of the line at hand, kept so that a line makes no list of its own.
    broken: Vec<TextRow>,
}

/// A cell whose rows are not yet known.
enum Cell {
    Shaped(Box<ShapedText>),
    Measured { line: usize, extent: Extent },
}

impl Cell {
    fn extent(&self) -> Extent {
        match self {
            Self::Shaped(text) => Extent {
                width: text.width,
                word: text.widest_word(),
                letter: text.widest_letter(),
            },
            Self::Measured { extent, .. } => *extent,
        }
    }
}

impl Flow<'_> {
    /// `space_above` is whether the first block keeps the space it wants above it. Between two blocks the
    /// larger of their spaces counts, not both.
    fn blocks(&mut self, blocks: &[Block], place: Place, space_above: bool) {
        let mut below = 0.0_f32;
        let mut after_paragraph = false;
        for (i, block) in blocks.iter().enumerate() {
            let is_paragraph = matches!(
                block,
                Block::Text {
                    kind: TextKind::Paragraph,
                    ..
                }
            );
            let (above, next_below) = match block {
                Block::Text { kind, .. } => match kind {
                    TextKind::Heading(_) => HEADING_MARGINS,
                    TextKind::Paragraph if after_paragraph => (PARAGRAPH_GAP, 0.0),
                    TextKind::Paragraph | TextKind::Loose => (0.0, 0.0),
                },
                Block::Quote(_) => (QUOTE_MARGIN, QUOTE_MARGIN),
                Block::Code { .. } | Block::Table { .. } => (BLOCK_MARGIN, BLOCK_MARGIN),
            };
            if i > 0 || space_above {
                self.y += below.max(above);
            }
            below = next_below;
            after_paragraph = is_paragraph;
            self.block(block, place);
        }
        self.y += below;
    }

    fn block(&mut self, block: &Block, place: Place) {
        match block {
            Block::Text { kind, lines } => {
                let mut lettering = Lettering {
                    size: self.size,
                    line_height: self.out.line_height,
                    color: place.color,
                    weight: FontWeight::NORMAL,
                    code_block: false,
                };
                if let TextKind::Heading(level) = kind {
                    let scale = match self.out.face.look {
                        MarkdownLook::Profile => PROFILE_HEADING_SCALE,
                        MarkdownLook::Chat | MarkdownLook::Document => HEADING_SCALE,
                    };
                    lettering.size *= scale[(*level as usize).clamp(1, scale.len()) - 1];
                    lettering.line_height = lettering.size * HEADING_LINE_HEIGHT;
                    lettering.color = theme::text().into();
                    lettering.weight = FontWeight::BOLD;
                }
                self.text(lines.clone(), place, &lettering);
            }
            Block::Quote(content) => {
                let top = self.y;
                self.y += QUOTE_PADDING.1;
                let inset = QUOTE_BAR + QUOTE_PADDING.0;
                let inner = Place {
                    x: place.x + inset,
                    width: place.width - inset - QUOTE_PADDING.0,
                    color: theme::text_3().into(),
                };
                self.blocks(content, inner, true);
                self.y += QUOTE_PADDING.1;
                self.out.widest = self.out.widest.max(place.x + inset + QUOTE_PADDING.0);
                let bar = Rect {
                    x: place.x,
                    y: top,
                    width: QUOTE_BAR,
                    height: self.y - top,
                };
                self.background(bar, theme::border_light().into(), 0.0, None);
            }
            Block::Code { lines } => self.code(lines.clone(), place),
            Block::Table {
                columns,
                align,
                rows,
            } => self.table(*columns, align, rows, place),
        }
    }

    fn text(&mut self, lines: Range<usize>, place: Place, lettering: &Lettering) {
        let index = self.lettering(lettering);
        let first = self.out.rows.len();
        let top = self.y;
        let width = place.width.max(lettering.size);
        for line in lines {
            let mut rows = std::mem::take(&mut self.broken);
            self.break_line(line, index, Some(width), &mut rows);
            let count = rows.len();
            for (i, row) in rows.drain(..).enumerate() {
                self.out.widest = self.out.widest.max(place.x + row.width);
                let reach = place.x..place.x + width;
                self.row(row, place.x, reach, i + 1 == count, index);
            }
            self.broken = rows;
        }
        self.section(self.out.shapes.len(), first, None, top);
    }

    fn code(&mut self, lines: Range<usize>, place: Place) {
        let lettering = Lettering {
            size: SMALL_SIZE,
            line_height: SMALL_LINE_HEIGHT,
            color: code_colors::plain(),
            weight: FontWeight::NORMAL,
            code_block: true,
        };
        let index = self.lettering(&lettering);
        // Each line is a row.
        let mut rows = Vec::with_capacity(lines.len());
        for line in lines {
            self.break_line(line, index, None, &mut rows);
        }
        let (pad_x, pad_y) = CODE_BLOCK_PADDING;
        let natural = rows.iter().map(|row| row.width).fold(0.0, f32::max) + 2.0 * pad_x;
        let widest = match self.out.face.look {
            MarkdownLook::Chat => CODE_BLOCK_WIDTH,
            MarkdownLook::Profile | MarkdownLook::Document => f32::INFINITY,
        };
        let mut width = place.width.clamp(2.0 * (pad_x + 1.0), widest);
        if place.width > UNBOUNDED / 2.0 {
            width = width.min(natural + 2.0);
        }
        let max = natural - (width - 2.0);
        let scrolls = max > 0.5;
        let height = rows.len() as f32 * lettering.line_height + 2.0 * pad_y;
        let frame = Rect {
            x: place.x,
            y: self.y,
            width,
            height: height + 2.0 + if scrolls { BAR_SPACE } else { 0.0 },
        };
        self.background(
            frame,
            theme::well().into(),
            theme::RADIUS_MD,
            Some(theme::hairline().into()),
        );
        self.out.widest = self.out.widest.max(frame.right());
        let clip = Rect {
            x: frame.x + 1.0,
            y: frame.y + 1.0,
            width: width - 2.0,
            height,
        };
        let area = scrolls.then(|| self.area(clip, max));
        let first = self.out.rows.len();
        self.y = clip.y + pad_y;
        for row in rows {
            let reach = clip.x..clip.right().max(clip.x + natural);
            self.row(row, clip.x + pad_x, reach, true, index);
        }
        self.y = frame.bottom();
        self.section(self.out.shapes.len(), first, area, frame.y);
    }

    fn table(
        &mut self,
        columns: usize,
        align: &[Option<Align>],
        rows: &[Vec<usize>],
        place: Place,
    ) {
        let body = Lettering {
            size: SMALL_SIZE,
            line_height: SMALL_LINE_HEIGHT,
            color: place.color,
            weight: FontWeight::NORMAL,
            code_block: false,
        };
        let header = Lettering {
            color: theme::text().into(),
            weight: FontWeight::SEMIBOLD,
            ..body
        };
        let (pad_x, pad_y) = CELL_PADDING;
        let indices = (self.lettering(&header), self.lettering(&body));
        let index_of = |row: usize| if row == 0 { indices.0 } else { indices.1 };
        // The cells of all rows, one after another.
        let mut cells: Vec<Cell> = Vec::with_capacity(rows.iter().map(Vec::len).sum());
        for (i, row) in rows.iter().enumerate() {
            for &line in row {
                cells.push(self.cell(line, index_of(i)));
            }
        }
        let mut natural = vec![0.0_f32; columns];
        let mut least = vec![0.0_f32; columns];
        let mut every = cells.iter();
        for row in rows {
            for (column, cell) in every.by_ref().take(row.len()).enumerate() {
                let extent = cell.extent();
                natural[column] = natural[column].max(extent.width.ceil());
                // On a person's page even a word is broken before a table scrolls.
                let unbroken = match self.out.face.look {
                    MarkdownLook::Profile => extent.letter,
                    MarkdownLook::Chat | MarkdownLook::Document => extent.word,
                };
                least[column] = least[column].max(unbroken.ceil());
            }
        }
        let around = columns as f32 * (2.0 * pad_x + 1.0) + 1.0;
        let widths = share(&natural, &least, place.width - around);
        let total = around + widths.iter().sum::<f32>();
        let top = self.y;
        let first_shape = self.out.shapes.len();
        let first_row = self.out.rows.len();

        let line = |rect: Rect| Shape {
            rect,
            color: theme::border_light().into(),
            radius: 0.0,
            border: None,
        };
        let mut every = cells.iter();
        // The rows of a row's cells one after another, and how many each cell has.
        let (mut wrapped, mut counts) = (Vec::new(), Vec::new());
        for (i, row) in rows.iter().enumerate() {
            let (index, line_height) = (index_of(i), body.line_height);
            counts.clear();
            for (cell, width) in every.by_ref().take(row.len()).zip(&widths) {
                let before = wrapped.len();
                self.break_cell(cell, index, *width, &mut wrapped);
                counts.push(wrapped.len() - before);
            }
            let tallest = counts.iter().copied().max().unwrap_or(1).max(1);
            let height = tallest as f32 * line_height;
            let row_top = self.y;
            if i == 0 {
                self.out.shapes.push(Shape {
                    color: theme::well().into(),
                    ..line(Rect {
                        x: place.x,
                        y: row_top,
                        width: total,
                        height: height + 2.0 * pad_y + 2.0,
                    })
                });
            }
            self.out.shapes.push(line(Rect {
                x: place.x,
                y: row_top,
                width: total,
                height: LINE,
            }));
            let mut left = place.x + 1.0;
            let mut lines = wrapped.drain(..);
            for (column, &count) in counts.iter().enumerate() {
                let width = widths[column];
                let align = align.get(column).copied().flatten();
                let align = align.unwrap_or(if i == 0 { Align::Center } else { Align::Left });
                let spare = (tallest - count) as f32 * line_height;
                self.y = row_top + 1.0 + pad_y + spare / 2.0;
                for text in lines.by_ref().take(count) {
                    let shift = match align {
                        Align::Left => 0.0,
                        Align::Center => (width - text.width).max(0.0) / 2.0,
                        Align::Right => (width - text.width).max(0.0),
                    };
                    let reach = left..left + width + 2.0 * pad_x;
                    self.row(text, left + pad_x + shift, reach, false, index);
                }
                left += width + 2.0 * pad_x + 1.0;
            }
            self.y = row_top + 1.0 + height + 2.0 * pad_y;
        }
        self.out.shapes.push(line(Rect {
            x: place.x,
            y: self.y,
            width: total,
            height: LINE,
        }));
        self.y += 1.0;
        let mut x = place.x;
        for column in 0..=columns {
            self.out.shapes.push(line(Rect {
                x,
                y: top,
                width: LINE,
                height: self.y - top,
            }));
            x += widths.get(column).map_or(0.0, |w| w + 2.0 * pad_x + 1.0);
        }
        let seen = total.min(place.width.max(1.0));
        self.out.widest = self.out.widest.max(place.x + seen);
        let area = (total - seen > 0.5).then(|| {
            let clip = Rect {
                x: place.x,
                y: top,
                width: seen,
                height: self.y - top,
            };
            self.y += BAR_SPACE;
            self.area(clip, total - seen)
        });
        self.section(first_shape, first_row, area, top);
    }

    fn shape(&self, line: usize, index: u16) -> ShapedText {
        ShapedText::new(
            &self.out.prepared,
            &self.out.prepared.lines[line],
            &self.out.names,
            &self.out.letterings[index as usize].0,
            self.fonts,
            self.system,
        )
    }

    /// Adds the rows of a line in `room` to `rows`, or its only one without it.
    fn break_line(
        &mut self,
        line: usize,
        index: u16,
        room: Option<f32>,
        rows: &mut Vec<TextRow>,
    ) -> Extent {
        if !self.out.measured {
            rows.extend(self.shape(line, index).rows(room, self.system));
            return Extent::default();
        }
        let out = &self.out;
        let lettering = (index as usize, &out.letterings[index as usize].0);
        let line = &out.prepared.lines[line];
        self.widths
            .cut(&out.prepared, line, &out.names, lettering, room, rows)
    }

    fn cell(&mut self, line: usize, index: u16) -> Cell {
        if !self.out.measured {
            return Cell::Shaped(Box::new(self.shape(line, index)));
        }
        let mut rows = std::mem::take(&mut self.broken);
        let extent = self.break_line(line, index, None, &mut rows);
        rows.clear();
        self.broken = rows;
        Cell::Measured { line, extent }
    }

    fn break_cell(&mut self, cell: &Cell, index: u16, width: f32, rows: &mut Vec<TextRow>) {
        match cell {
            Cell::Shaped(text) => rows.extend(text.rows(Some(width), self.system)),
            Cell::Measured { line, .. } => {
                self.break_line(*line, index, Some(width), rows);
            }
        }
    }

    /// The place of a lettering among the layout's, where it is put the first time.
    fn lettering(&mut self, lettering: &Lettering) -> u16 {
        let known = &self.out.letterings;
        let place = known.iter().position(|(known, _)| known == lettering);
        place.unwrap_or_else(|| {
            let metrics = self.metrics(lettering);
            self.out.letterings.push((*lettering, metrics));
            self.out.letterings.len() - 1
        }) as u16
    }

    fn metrics(&self, lettering: &Lettering) -> Metrics {
        let of = |font: &gpui::Font, size: f32| {
            let id = self.system.resolve_font(font);
            let ascent = f32::from(self.system.ascent(id, px(size)));
            let descent = f32::from(self.system.descent(id, px(size))).abs();
            (ascent, descent)
        };
        let font = if lettering.code_block {
            &self.fonts.code
        } else {
            &self.fonts.text
        };
        let (ascent, descent) = of(font, lettering.size);
        let baseline = (lettering.line_height - ascent - descent) / 2.0 + ascent;
        let boxed = |(ascent, descent): (f32, f32), pad: f32| {
            let (ascent, descent) = (ascent.round(), descent.round());
            (baseline - ascent - pad, ascent + descent + 2.0 * pad)
        };
        Metrics {
            baseline,
            code: boxed(
                of(&self.fonts.code, lettering.size * CODE_SCALE),
                CODE_PADDING.1,
            ),
            pill: boxed(of(&self.fonts.text, lettering.size), 0.0),
        }
    }

    fn row(&mut self, row: TextRow, left: f32, reach: Range<f32>, breaks: bool, lettering: u16) {
        let height = self.out.letterings[lettering as usize].0.line_height;
        if !row.stops.is_empty() {
            self.out.stops.insert(self.out.rows.len(), row.stops);
        }
        self.out.rows.push(Row {
            top: self.y,
            height,
            left,
            text: row.text,
            width: row.width,
            fragments: row.fragments,
            lettering,
            breaks,
            reach,
        });
        self.y += height;
    }

    /// A shape that no area cuts off.
    fn background(&mut self, rect: Rect, color: Hsla, radius: f32, border: Option<Hsla>) {
        let first = self.out.shapes.len();
        self.out.shapes.push(Shape {
            rect,
            color,
            radius,
            border,
        });
        let rows = self.out.rows.len();
        self.out.sections.push(Section {
            shapes: first..first + 1,
            rows: rows..rows,
            area: None,
            top: rect.y,
            bottom: rect.bottom(),
        });
    }

    /// Everything since `first_shape` and `first_row`, from `top` down to here.
    fn section(&mut self, first_shape: usize, first_row: usize, area: Option<usize>, top: f32) {
        self.out.sections.push(Section {
            shapes: first_shape..self.out.shapes.len(),
            rows: first_row..self.out.rows.len(),
            area,
            top,
            bottom: self.y,
        });
    }

    fn area(&mut self, clip: Rect, max: f32) -> usize {
        let thickness = theme::SCROLLBAR_WIDTH;
        self.out.areas.push(Area {
            clip,
            max,
            track: Rect {
                x: clip.x + 2.0,
                y: clip.bottom() + (BAR_SPACE - thickness) / 2.0,
                width: clip.width - 4.0,
                height: thickness,
            },
        });
        self.out.areas.len() - 1
    }
}

/// The widths of a table's columns in `room`: what each would like, or as much less as its longest word
/// allows, or that when even this is too wide.
fn share(natural: &[f32], least: &[f32], room: f32) -> Vec<f32> {
    let (all, needed): (f32, f32) = (natural.iter().sum(), least.iter().sum());
    if all <= room {
        return natural.to_vec();
    }
    if needed >= room {
        return least.to_vec();
    }
    let part = (room - needed) / (all - needed);
    natural
        .iter()
        .zip(least)
        .map(|(natural, least)| least + ((natural - least) * part).floor())
        .collect()
}
