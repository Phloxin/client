//! Where the emoji of a text are, and any text with them drawn in colour.
//!
//! In [`ui_font`](crate::ui_font) alone some emoji come out wrong: Inter has glyphs of its own for
//! the first character of a keycap, the heart and a few more, and a font's own glyphs come before
//! its fallbacks'. Each emoji is therefore a stretch of its own in [`emoji_font`].

#[cfg(debug_assertions)]
use std::cell::Cell;
use std::ops::Range;

use gpui::{
    AnyElement, FontStyle, HighlightStyle, IntoElement as _, SharedString, StyledText, TextRun,
};

use crate::fonts::emoji_font;

const JOINER: char = '\u{200d}';
const COLOUR: char = '\u{fe0f}';
const PLAIN: char = '\u{fe0e}';
const KEYCAP: char = '\u{20e3}';

/// The characters that are emoji without anything asking for it.
#[rustfmt::skip]
const COLOURED: &[(u32, u32)] = &[
    (0x231a, 0x231b), (0x23e9, 0x23ec), (0x23f0, 0x23f0), (0x23f3, 0x23f3), (0x25fd, 0x25fe),
    (0x2614, 0x2615), (0x2648, 0x2653), (0x267f, 0x267f), (0x2693, 0x2693), (0x26a1, 0x26a1),
    (0x26aa, 0x26ab), (0x26bd, 0x26be), (0x26c4, 0x26c5), (0x26ce, 0x26ce), (0x26d4, 0x26d4),
    (0x26ea, 0x26ea), (0x26f2, 0x26f3), (0x26f5, 0x26f5), (0x26fa, 0x26fa), (0x26fd, 0x26fd),
    (0x2705, 0x2705), (0x270a, 0x270b), (0x2728, 0x2728), (0x274c, 0x274c), (0x274e, 0x274e),
    (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27b0, 0x27b0), (0x27bf, 0x27bf),
    (0x2b1b, 0x2b1c), (0x2b50, 0x2b50), (0x2b55, 0x2b55), (0x1f004, 0x1f004), (0x1f0cf, 0x1f0cf),
    (0x1f18e, 0x1f18e), (0x1f191, 0x1f19a), (0x1f1e6, 0x1f1ff), (0x1f201, 0x1f201),
    (0x1f21a, 0x1f21a), (0x1f22f, 0x1f22f), (0x1f232, 0x1f236), (0x1f238, 0x1f23a),
    (0x1f250, 0x1f251), (0x1f300, 0x1f320), (0x1f32d, 0x1f335), (0x1f337, 0x1f37c),
    (0x1f37e, 0x1f393), (0x1f3a0, 0x1f3ca), (0x1f3cf, 0x1f3d3), (0x1f3e0, 0x1f3f0),
    (0x1f3f4, 0x1f3f4), (0x1f3f8, 0x1f43e), (0x1f440, 0x1f440), (0x1f442, 0x1f4fc),
    (0x1f4ff, 0x1f53d), (0x1f54b, 0x1f54e), (0x1f550, 0x1f567), (0x1f57a, 0x1f57a),
    (0x1f595, 0x1f596), (0x1f5a4, 0x1f5a4), (0x1f5fb, 0x1f64f), (0x1f680, 0x1f6c5),
    (0x1f6cc, 0x1f6cc), (0x1f6d0, 0x1f6d2), (0x1f6d5, 0x1f6d8), (0x1f6dc, 0x1f6df),
    (0x1f6eb, 0x1f6ec), (0x1f6f4, 0x1f6fc), (0x1f7e0, 0x1f7eb), (0x1f7f0, 0x1f7f0),
    (0x1f90c, 0x1f93a), (0x1f93c, 0x1f945), (0x1f947, 0x1f9ff), (0x1fa70, 0x1faff),
];

/// Those that are drawn as plain signs unless U+FE0F, a skin tone or a joiner follows them.
#[rustfmt::skip]
const PLAIN_BY_ITSELF: &[(u32, u32)] = &[
    (0xa9, 0xa9), (0xae, 0xae), (0x203c, 0x203c), (0x2049, 0x2049), (0x2122, 0x2122),
    (0x2139, 0x2139), (0x2194, 0x2199), (0x21a9, 0x21aa), (0x2328, 0x2328), (0x2388, 0x2388),
    (0x23cf, 0x23cf), (0x23ed, 0x23f3), (0x23f8, 0x23fa), (0x24c2, 0x24c2), (0x25aa, 0x25ab),
    (0x25b6, 0x25b6), (0x25c0, 0x25c0), (0x25fb, 0x25fc), (0x2600, 0x2605), (0x2607, 0x2612),
    (0x2616, 0x2685), (0x2690, 0x2704), (0x2708, 0x2712), (0x2714, 0x2714), (0x2716, 0x2716),
    (0x271d, 0x271d), (0x2721, 0x2721), (0x2733, 0x2734), (0x2744, 0x2744), (0x2747, 0x2747),
    (0x2763, 0x2767), (0x27a1, 0x27a1), (0x2934, 0x2935), (0x2b05, 0x2b07), (0x3030, 0x3030),
    (0x303d, 0x303d), (0x3297, 0x3297), (0x3299, 0x3299), (0x1f000, 0x1f0ff), (0x1f10d, 0x1f10f),
    (0x1f12f, 0x1f12f), (0x1f16c, 0x1f171), (0x1f17e, 0x1f17f), (0x1f202, 0x1f20f),
    (0x1f237, 0x1f237), (0x1f321, 0x1f6ff), (0x1f774, 0x1f77f), (0x1f7d5, 0x1f7ff),
    (0x1f900, 0x1faff), (0x1fc00, 0x1fffd),
];

fn within(c: char, table: &[(u32, u32)]) -> bool {
    let after = table.partition_point(|&(first, _)| first <= c as u32);
    after > 0 && c as u32 <= table[after - 1].1
}

/// A character that can be an emoji, whether or not it is one by itself.
pub(crate) fn is_pictograph(c: char) -> bool {
    c >= '\u{a9}' && (within(c, COLOURED) || within(c, PLAIN_BY_ITSELF))
}

fn is_flag_half(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

fn is_tone(c: char) -> bool {
    matches!(c, '\u{1f3fb}'..='\u{1f3ff}')
}

/// The end of the emoji that starts at `at`, with everything that belongs to it: the other half of
/// a flag, a skin tone, whatever joiners tie on. `None` when no emoji starts there.
///
/// Signs such as the heart and the arrows are emoji only when the text asks for one; with `any`,
/// for a text of nothing but emoji, they always are.
pub(crate) fn emoji_end(text: &str, at: usize, any: bool) -> Option<usize> {
    let mut chars = text[at..].chars();
    let first = chars.next()?;
    let mut end = at + first.len_utf8();
    let mut rest = chars.clone();
    if matches!(first, '0'..='9' | '#' | '*') {
        let mut next = rest.next();
        if next == Some(COLOUR) {
            end += COLOUR.len_utf8();
            next = rest.next();
        }
        return (next == Some(KEYCAP)).then(|| end + KEYCAP.len_utf8());
    }
    if !is_pictograph(first) {
        return None;
    }
    if is_flag_half(first) {
        return Some(match rest.next() {
            Some(second) if is_flag_half(second) => end + second.len_utf8(),
            _ => end,
        });
    }
    let next = rest.next();
    let asked = match next {
        Some(PLAIN) => return None,
        Some(COLOUR) => true,
        Some(JOINER) => rest.next().is_some_and(is_pictograph),
        Some(tone) => is_tone(tone),
        None => false,
    };
    if !(any || asked || within(first, COLOURED)) {
        return None;
    }
    let mut chars = chars.peekable();
    loop {
        while let Some(mark) = chars.next_if(|&c| {
            c == COLOUR || c == KEYCAP || is_tone(c) || matches!(c, '\u{e0020}'..='\u{e007f}')
        }) {
            end += mark.len_utf8();
        }
        if chars.next_if_eq(&JOINER).is_none() {
            return Some(end);
        }
        let Some(tied) = chars.next_if(|&c| is_pictograph(c)) else {
            return Some(end);
        };
        end += JOINER.len_utf8() + tied.len_utf8();
    }
}

/// Walks over the emoji of a text. See [`emoji_ranges`].
#[derive(Clone, Debug)]
pub struct EmojiRanges<'a> {
    text: &'a str,
    at: usize,
    any: bool,
}

impl Iterator for EmojiRanges<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        while let Some(&byte) = self.text.as_bytes().get(self.at) {
            let at = self.at;
            // Only the emoji of keycaps begin with an ASCII character.
            if byte.is_ascii() && !matches!(byte, b'0'..=b'9' | b'#' | b'*') {
                self.at += 1;
                continue;
            }
            if let Some(end) = emoji_end(self.text, at, self.any) {
                self.at = end;
                return Some(at..end);
            }
            self.at += self.text[at..].chars().next().map_or(1, char::len_utf8);
        }
        None
    }
}

/// The emoji of a text, each with everything that belongs to it, from its start to its end. Signs
/// such as a plain heart or an arrow are not among them unless the text asks for the emoji.
pub fn emoji_ranges(text: &str) -> EmojiRanges<'_> {
    emoji_ranges_of(text, false)
}

/// The same; with `any`, for a text of nothing but emoji, signs that can be one are too.
pub(crate) fn emoji_ranges_of(text: &str, any: bool) -> EmojiRanges<'_> {
    // No emoji is of ASCII alone.
    let at = if text.is_ascii() { text.len() } else { 0 };
    EmojiRanges { text, at, any }
}

#[cfg(debug_assertions)]
thread_local! {
    static MADE: Cell<u64> = const { Cell::new(0) };
}

/// How many texts with emoji [`emoji_text`] has made on this thread. The tests' text system has one
/// font, so that what is drawn does not show which font a sign is in: this does show that a view
/// draws a text as `emoji_text` does.
/// Only a build with debug assertions keeps the count, as tests are built: a shipped one has none.
#[cfg(debug_assertions)]
pub fn emoji_texts_made() -> u64 {
    MADE.get()
}

/// A name, a title or any other plain text as a view's child, with its emoji in colour. It is laid
/// out, cut off and wrapped as the text alone would be, in the letters of what it stands in.
///
/// Instead of `.child(name)`: `.child(emoji_text(name))`.
pub fn emoji_text(text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    if emoji_ranges(&text).next().is_none() {
        return text.into_any_element();
    }
    #[cfg(debug_assertions)]
    MADE.set(MADE.get() + 1);
    highlighted(text, Vec::new()).into_any_element()
}

/// A text with styled stretches, and its emoji in colour within them and around them. Stretches may
/// overlap: a later one wins where both say something.
pub(crate) fn highlighted(
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
) -> StyledText {
    let emoji: Vec<Range<usize>> = emoji_ranges(&text).collect();
    let pieces = pieces(&emoji, &highlights);
    let family = emoji_font().family;
    StyledText::new(text)
        .with_highlights(pieces)
        .with_font_family_overrides(emoji.into_iter().map(|range| (range, family.clone())))
}

/// The stretches that differ from the text around them, in order and apart from each other. Each is
/// inside an emoji or outside of all of them.
fn pieces(
    emoji: &[Range<usize>],
    highlights: &[(Range<usize>, HighlightStyle)],
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut cuts: Vec<usize> = highlights
        .iter()
        .map(|(range, _)| range)
        .chain(emoji)
        .flat_map(|range| [range.start, range.end])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let within = |outer: &Range<usize>, piece: &Range<usize>| {
        outer.start <= piece.start && piece.end <= outer.end
    };
    let pieces = cuts.windows(2).filter_map(|cut| {
        let piece = cut[0]..cut[1];
        let mut style: Option<HighlightStyle> = None;
        for (range, over) in highlights {
            if within(range, &piece) {
                style = Some(style.map_or(*over, |style| style.highlight(*over)));
            }
        }
        let next = emoji.partition_point(|range| range.end <= piece.start);
        if emoji.get(next).is_some_and(|range| within(range, &piece)) {
            // An emoji leans in no font.
            style.get_or_insert_default().font_style = Some(FontStyle::Normal);
        }
        Some((piece, style?))
    });
    pieces.collect()
}

/// Cuts the runs of a text so that each of its emoji is in a run in the emoji font, whatever the
/// letters around it are drawn in. Gives them back as they are when there is none.
pub fn with_emoji_runs(text: &str, runs: Vec<TextRun>) -> Vec<TextRun> {
    let mut emoji = emoji_ranges(text).peekable();
    if emoji.peek().is_none() {
        return runs;
    }
    let font = emoji_font();
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        while start < end {
            while emoji.next_if(|range| range.end <= start).is_some() {}
            let (piece_end, is_emoji) = match emoji.peek() {
                Some(range) if range.start <= start => (range.end.min(end), true),
                Some(range) => (range.start.min(end), false),
                None => (end, false),
            };
            let mut piece = TextRun {
                len: piece_end - start,
                ..run.clone()
            };
            if is_emoji {
                piece.font = gpui::Font {
                    weight: run.font.weight,
                    ..font.clone()
                };
            }
            out.push(piece);
            start = piece_end;
        }
    }
    out
}

#[cfg(test)]
mod tests;
