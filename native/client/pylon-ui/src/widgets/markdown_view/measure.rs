//! The rows of a long text, found from the widths of its characters.
//!
//! Shaping is most of what a text costs, and a file of a megabyte would hold the window for as long as
//! that takes. So the characters of a long text are measured, each once, its rows are what fits by the
//! sum of the widths, and only the rows that are looked at are shaped. What the sum does not know is
//! that some letters stand closer beside others: less than a pixel in a row of most scripts, and for
//! those whose letters join a sample of the text tells how much.

use std::collections::HashMap;

use gpui::{FontId, Pixels, SharedString, TextRun, WindowTextSystem};
use pylon_highlight::Class;

use super::inline::{
    Fonts, Lettering, PieceKind, Stop, TextRow, breaks_between, is_hyphen, is_space, run, shape,
};
use super::prepared::{Line, PreparedMarkdown, Style, is_mark};

/// So many characters and emoji are measured for one layout. The others are guessed: a text with more
/// different ones is no language.
const MOST_MEASURED: usize = 500;

/// A row longer than this, in bytes, is shaped in stretches of about [`STRETCH`].
const LONG_ROW: usize = 2_048;
const STRETCH: usize = 512;

/// So many marks and other characters without a width of their own may follow each other. More of them
/// take room, or a row could hold any number.
const MOST_WITHOUT_WIDTH: usize = 4;
/// And so many marks stay with their letter.
const MOST_MARKS: usize = 32;

/// How wide a line is.
#[derive(Clone, Copy, Default)]
pub(super) struct Extent {
    /// In one row.
    pub width: f32,
    /// The widest part that is not broken as long as there is room for it.
    pub word: f32,
    /// And the widest that is not broken without room either.
    pub letter: f32,
}

/// The widths of the characters in one font and size.
struct Face {
    id: FontId,
    size: Pixels,
    run: TextRun,
    /// Not a number where it is not known yet.
    ascii: [f32; 128],
    others: HashMap<char, f32>,
    emoji: HashMap<String, f32>,
    /// By the block of 128 characters: how wide joined letters are, against each by itself.
    joined: HashMap<u32, f32>,
}

/// The faces of a lettering: of text and of code, each with its emoji, bold or not, leaning or not, and
/// that of mentions.
type Faces = [Option<Box<Face>>; 17];

pub(super) struct Widths<'a> {
    fonts: &'a Fonts,
    system: &'a WindowTextSystem,
    /// For each of the layout's letterings.
    faces: Vec<Faces>,
    left: usize,
}

impl<'a> Widths<'a> {
    pub fn new(fonts: &'a Fonts, system: &'a WindowTextSystem) -> Self {
        Self {
            fonts,
            system,
            faces: Vec::new(),
            left: MOST_MEASURED,
        }
    }

    /// Breaks a line into rows of `room`, or into one without it, and adds them to `rows`. `index` is the
    /// place of `lettering` among the layout's.
    #[allow(clippy::too_many_arguments)]
    pub fn cut(
        &mut self,
        prepared: &PreparedMarkdown,
        line: &Line,
        names: &[SharedString],
        (index, lettering): (usize, &Lettering),
        room: Option<f32>,
        rows: &mut Vec<TextRow>,
    ) -> Extent {
        if self.faces.len() <= index {
            self.faces.resize_with(index + 1, Faces::default);
        }
        let spans = &prepared.spans[line.spans.clone()];
        let kind_at = |i: usize| spans.get(i).map(|span| PieceKind::of(&span.style));
        let mut walk = Walk::new(line.range.start, room, rows);
        for (i, span) in spans.iter().enumerate() {
            let face = face(
                &mut self.faces[index],
                &span.style,
                lettering,
                self.fonts,
                self.system,
            );
            let (system, left) = (self.system, &mut self.left);
            let text = &prepared.text[span.range.clone()];
            let kind = PieceKind::of(&span.style);
            if let Some(pill) = span.style.pill {
                let name = names.get(pill as usize).map_or("", |name| name);
                let width: f32 = name
                    .char_indices()
                    .map(|(at, c)| face.width(c, &name[at..], left, system))
                    .sum();
                walk.whole(span.range.start, name, width + 2.0 * kind.padding());
                continue;
            }
            let opens = i == 0 || kind_at(i - 1) != Some(kind);
            let closes = kind_at(i + 1) != Some(kind);
            if span.style.emoji {
                let mut width = face.emoji(text, left, system);
                for _ in 0..usize::from(opens) + usize::from(closes) {
                    width += kind.padding();
                }
                walk.whole(span.range.start, text, width);
                continue;
            }
            let mut marks = 0;
            for (at, c) in text.char_indices() {
                let mut width = match c.is_ascii() {
                    true if !face.ascii[c as usize].is_nan() => face.ascii[c as usize],
                    _ => face.width(c, &text[at..], left, system),
                };
                let mark = is_mark(c);
                marks = if mark || width <= 0.0 { marks + 1 } else { 0 };
                if marks > MOST_WITHOUT_WIDTH {
                    width = width.max(f32::from(face.size) / 4.0);
                }
                if at == 0 && opens {
                    width += kind.padding();
                }
                if closes && at + c.len_utf8() == text.len() {
                    width += kind.padding();
                }
                let held = mark && marks <= MOST_MARKS;
                walk.step(span.range.start + at, c, width, held);
                walk.pass(c);
            }
        }
        walk.finish(line.range.end)
    }
}

/// The face a style is drawn in, which is made the first time.
fn face<'f>(
    faces: &'f mut Faces,
    style: &Style,
    lettering: &Lettering,
    fonts: &Fonts,
    system: &WindowTextSystem,
) -> &'f mut Face {
    let code = style.code || lettering.code_block;
    let place = if style.pill.is_some() {
        16
    } else {
        // Emoji in inline code are as small as its letters.
        let family = usize::from(code) + 2 * usize::from(style.emoji);
        let bold = style.bold || matches!(style.class, Some(Class::Strong | Class::Section));
        let leans = style.italic || style.class == Some(Class::Emphasis);
        family * 4 + usize::from(bold) * 2 + usize::from(leans && !style.emoji)
    };
    faces[place].get_or_insert_with(|| {
        let run = run(0, style, lettering, fonts);
        Box::new(Face {
            id: system.resolve_font(&run.font),
            size: PieceKind::of(style).size(lettering),
            run,
            ascii: [f32::NAN; 128],
            others: HashMap::new(),
            emoji: HashMap::new(),
            joined: HashMap::new(),
        })
    })
}

impl Face {
    fn shaped(&self, text: &str, system: &WindowTextSystem) -> f32 {
        let run = TextRun {
            len: text.len(),
            ..self.run.clone()
        };
        f32::from(shape(system, text.to_string().into(), self.size, &[run]).width)
    }

    /// The width of `c`, at the start of `rest`.
    fn width(&mut self, c: char, rest: &str, left: &mut usize, system: &WindowTextSystem) -> f32 {
        if c.is_ascii() {
            let known = self.ascii[c as usize];
            if !known.is_nan() {
                return known;
            }
        }
        let c = like(c);
        if let Some(known) = self.others.get(&c) {
            return *known;
        }
        if *left == 0 {
            let part = if c >= '\u{2e80}' { 1.0 } else { 0.6 };
            return f32::from(self.size) * part;
        }
        *left -= 1;
        let mut width = if is_mark(c) {
            // By itself it would stand on a circle.
            (self.shaped(&format!("o{c}"), system) - self.shaped("o", system)).max(0.0)
        } else {
            f32::from(system.layout_width(self.id, self.size, c))
        };
        if c.is_ascii() {
            self.ascii[c as usize] = width;
            return width;
        }
        if joins(c) {
            width *= self.joined(c, rest, system);
        }
        self.others.insert(c, width);
        width
    }

    /// How much of their widths the letters of a script take beside each other, from the text itself.
    fn joined(&mut self, c: char, rest: &str, system: &WindowTextSystem) -> f32 {
        /// Characters of the text to go by.
        const SAMPLE: usize = 200;
        /// For the rows whose letters take more than those of the sample.
        const SPARE: f32 = 1.03;
        let block = c as u32 / 128;
        if let Some(known) = self.joined.get(&block) {
            return *known;
        }
        let end = rest
            .char_indices()
            .enumerate()
            .find(|&(i, (_, c))| i == SAMPLE || !(joins(c) || c == ' '))
            .map_or(rest.len(), |(_, (at, _))| at);
        let sample = &rest[..end];
        let mut widths = HashMap::new();
        let apart: f32 = sample
            .chars()
            .map(|c| {
                *widths
                    .entry(c)
                    .or_insert_with(|| f32::from(system.layout_width(self.id, self.size, c)))
            })
            .sum();
        let together = self.shaped(sample, system);
        let part = if apart > 0.0 {
            (together / apart * SPARE).min(1.0)
        } else {
            1.0
        };
        self.joined.insert(block, part);
        part
    }

    fn emoji(&mut self, text: &str, left: &mut usize, system: &WindowTextSystem) -> f32 {
        if let Some(known) = self.emoji.get(text) {
            return *known;
        }
        let known = if *left == 0 { "😀" } else { text };
        *left = left.saturating_sub(1);
        let width = self.shaped(known, system);
        self.emoji.insert(text.to_string(), width);
        width
    }
}

/// A character as wide as `c`, the same for all of a script whose signs are equally wide.
fn like(c: char) -> char {
    match c {
        '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' => '\u{4e2d}',
        '\u{ac00}'..='\u{d7a3}' => '\u{ac00}',
        '\u{20000}'..='\u{3fffd}' => '\u{20000}',
        _ => c,
    }
}

/// Letters whose shape and width depend on the ones beside them.
fn joins(c: char) -> bool {
    matches!(c,
        '\u{590}'..='\u{109f}' | '\u{1780}'..='\u{18af}' | '\u{1900}'..='\u{1cff}'
        | '\u{a800}'..='\u{abff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefe}')
}

/// Goes along a line and ends its rows.
struct Walk<'a> {
    limit: f32,
    rows: &'a mut Vec<TextRow>,
    row_start: usize,
    /// From the start of the row.
    x: f32,
    /// The last place the row could end, and where it is.
    best: Option<(usize, f32)>,
    previous: Option<char>,
    /// Whether that is a hyphen after a letter.
    ends_part: bool,
    stops: Vec<Stop>,
    /// Where the stretch at hand started.
    stretch: usize,
    word: f32,
    extent: Extent,
}

impl<'a> Walk<'a> {
    fn new(start: usize, room: Option<f32>, rows: &'a mut Vec<TextRow>) -> Self {
        Self {
            // Widths are sums of rounded numbers: a text must fit in the width it was measured to have.
            limit: room.map_or(f32::INFINITY, |room| room + 0.05),
            rows,
            row_start: start,
            x: 0.0,
            best: None,
            previous: None,
            ends_part: false,
            stops: Vec::new(),
            stretch: start,
            word: 0.0,
            extent: Extent::default(),
        }
    }

    /// Something drawn as `text` that no row breaks.
    fn whole(&mut self, at: usize, text: &str, width: f32) {
        if let Some(first) = text.chars().next() {
            self.step(at, first, width, false);
        }
        for c in text.chars() {
            self.pass(c);
        }
    }

    fn pass(&mut self, c: char) {
        self.ends_part = is_hyphen(c) && self.previous.is_some_and(char::is_alphanumeric);
        self.previous = Some(c);
    }

    /// `held` is whether it stays with what is before it.
    #[inline]
    fn step(&mut self, at: usize, c: char, width: f32, held: bool) {
        let may_break = breaks_between(self.previous, self.ends_part, c);
        let space = is_space(c);
        self.extent.width += width;
        if may_break {
            self.word = 0.0;
        }
        self.word += width;
        if !space {
            self.extent.word = self.extent.word.max(self.word);
        }
        self.extent.letter = self.extent.letter.max(width);
        if at > self.row_start {
            if may_break {
                self.best = Some((at, self.x));
            }
            // Spaces at the end of a row reach past it.
            if self.x + width > self.limit && !space && !held {
                let (end, before) = self.best.take().unwrap_or((at, self.x));
                self.end(end, before);
                // A word longer than a row that began after spaces.
                if self.x + width > self.limit && at > self.row_start {
                    self.end(at, self.x);
                }
            }
            if at - self.stretch >= STRETCH && !held {
                self.stops.push(Stop { at, x: self.x });
                self.stretch = at;
            }
        }
        self.x += width;
    }

    fn end(&mut self, at: usize, width: f32) {
        let mut stops = Vec::new();
        self.stretch = at;
        if !self.stops.is_empty() {
            let inside = self.stops.partition_point(|stop| stop.at < at);
            let after = self.stops.split_off(inside);
            stops = std::mem::take(&mut self.stops);
            // What is left begins the next row.
            for stop in after.into_iter().filter(|stop| stop.at > at) {
                self.stretch = stop.at;
                self.stops.push(Stop {
                    x: stop.x - width,
                    ..stop
                });
            }
        }
        if at - self.row_start <= LONG_ROW {
            stops = Vec::new();
        }
        self.rows.push(TextRow {
            text: self.row_start..at,
            width,
            fragments: Vec::new(),
            stops,
        });
        self.row_start = at;
        self.x -= width;
    }

    fn finish(mut self, end: usize) -> Extent {
        self.end(end, self.x);
        self.extent
    }
}
