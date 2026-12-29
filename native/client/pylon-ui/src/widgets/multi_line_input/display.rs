//! What is drawn for a line: pills as `@name`, tabs as spaces, everything else as it is.

use std::ops::Range;

use super::text::{Names, PILL_LEN, RichText};

/// Stands on both sides of a pill's name, so that its background reaches past the letters. Narrow, and
/// no line breaks at it.
const PILL_PADDING: char = '\u{202f}';
const NO_BREAK_SPACE: char = '\u{a0}';

/// A tab is drawn as this many spaces.
const TAB_WIDTH: usize = 4;

/// A stretch of the text drawn as something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stand {
    /// In the text, from the start of the line.
    pub text: Range<usize>,
    /// In the drawn line.
    pub drawn: Range<usize>,
    pub is_pill: bool,
}

/// One line of the text as it is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DrawnLine {
    /// Its place in the text, without the line break.
    pub range: Range<usize>,
    pub drawn: String,
    pub stands: Vec<Stand>,
}

impl DrawnLine {
    pub fn new(text: &RichText, range: Range<usize>, names: Names) -> Self {
        let source = &text.as_str()[range.clone()];
        let mut drawn = String::with_capacity(source.len());
        let mut stands = Vec::new();
        let mut done = 0;
        for (at, c) in source.char_indices() {
            let mention = (c.len_utf8() == PILL_LEN)
                .then(|| text.pill_at(range.start + at))
                .flatten();
            if mention.is_none() && !c.is_control() {
                continue;
            }
            drawn.push_str(&source[done..at]);
            done = at + c.len_utf8();
            let start = drawn.len();
            match mention {
                Some(mention) => {
                    drawn.push(PILL_PADDING);
                    drawn.push('@');
                    // Kept on one row as long as it fits one.
                    drawn.extend(mention.name(names).chars().map(|c| {
                        if c.is_whitespace() || c.is_control() {
                            NO_BREAK_SPACE
                        } else {
                            c
                        }
                    }));
                    drawn.push(PILL_PADDING);
                }
                None if c == '\t' => drawn.extend(std::iter::repeat_n(' ', TAB_WIDTH)),
                // Any other control character has no picture; this is the sign for "unknown".
                None => drawn.push('\u{fffd}'),
            }
            stands.push(Stand {
                text: at..done,
                drawn: start..drawn.len(),
                is_pill: mention.is_some(),
            });
        }
        drawn.push_str(&source[done..]);
        Self {
            range,
            drawn,
            stands,
        }
    }

    /// Where an offset of the text is in the drawn line.
    pub fn to_drawn(&self, at: usize) -> usize {
        let at = at.clamp(self.range.start, self.range.end) - self.range.start;
        match self
            .stands
            .partition_point(|stand| stand.text.start < at)
            .checked_sub(1)
        {
            Some(before) => {
                let stand = &self.stands[before];
                stand.drawn.end + at.saturating_sub(stand.text.end)
            }
            None => at,
        }
    }

    /// The offset of the text for a place in the drawn line. A place inside a pill or a tab goes to its
    /// nearer end.
    pub fn to_text(&self, drawn: usize) -> usize {
        let at = match self
            .stands
            .partition_point(|stand| stand.drawn.start < drawn)
            .checked_sub(1)
        {
            Some(before) => {
                let stand = &self.stands[before];
                if drawn >= stand.drawn.end {
                    stand.text.end + (drawn - stand.drawn.end)
                } else if drawn - stand.drawn.start < stand.drawn.end - drawn {
                    stand.text.start
                } else {
                    stand.text.end
                }
            }
            None => drawn,
        };
        self.range.start + at.min(self.range.len())
    }
}
