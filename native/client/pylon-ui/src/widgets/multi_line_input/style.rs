//! The markdown styling of the text as it is typed, and when it is worked out.
//!
//! A pass reads the whole wire text. One that takes too long is not repeated on every key: the styles
//! then only move along with the text, and the next pass waits for a pause in the typing.

use std::ops::Range;
use std::time::Duration;

use pylon_markdown::{RangeKind, StyledRange, markdown_ranges};

use super::model::{Shift, TextEvent};
use super::text::{RichText, WireMap};

/// A pass that takes longer than this is not run while typing.
pub const PASS_BUDGET: Duration = Duration::from_millis(8);
/// How long typing must pause before a pass that takes too long runs.
pub const TYPING_REST: Duration = Duration::from_millis(120);
/// A text longer than this (in bytes on the wire) is taken to be slow without trying.
const SLOW_LENGTH: usize = 32 * 1024;

/// The styled stretches of a text, in its own offsets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Styles {
    /// Bold, code, links and the others that style characters, and the markers.
    pub spans: Vec<(Range<usize>, RangeKind)>,
    /// Headings, quotes and code blocks: they style every line they reach.
    pub blocks: Vec<(Range<usize>, RangeKind)>,
}

impl Styles {
    fn new(text: &RichText, ranges: Vec<StyledRange>) -> Self {
        let wire = WireMap::new(text);
        let mut out = Self::default();
        for StyledRange { kind, bytes, .. } in ranges {
            // A mention's token is never cut by a range; if it were, the pill would count as inside.
            let range = wire.to_text(bytes.start, false)..wire.to_text(bytes.end, true);
            match kind {
                RangeKind::Heading | RangeKind::BlockQuote | RangeKind::CodeBlock => {
                    out.blocks.push((range, kind));
                }
                _ if range.is_empty() => {}
                _ => out.spans.push((range, kind)),
            }
        }
        out
    }

    fn shift(&mut self, shift: Shift) {
        // Text typed at the edge of a styled stretch is not part of it, but text at the edge of a line
        // is part of the line.
        for (range, _) in &mut self.spans {
            let start = shift.map(range.start, true);
            *range = start..shift.map(range.end, false).max(start);
        }
        self.spans.retain(|(range, _)| !range.is_empty());
        for (range, _) in &mut self.blocks {
            *range = shift.map(range.start, false)..shift.map(range.end, true);
        }
    }

    /// The block kinds of a line of the text.
    pub fn blocks_of(&self, line: &Range<usize>) -> impl Iterator<Item = RangeKind> {
        self.blocks
            .iter()
            .filter(|(range, _)| {
                range.start <= line.end && line.start < range.end.max(range.start + 1)
            })
            .map(|&(_, kind)| kind)
    }
}

/// What becomes of the pass that waits, after the text was looked at again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// Leave it as it is, if there is one.
    Keep,
    /// None is due: the styles are those of the text, or an input method is composing.
    Cancel,
    /// One is due once this much time has gone by without another change.
    After(Duration),
}

/// Keeps the styles of one text.
#[derive(Debug, Default)]
pub(super) struct Styler {
    styles: Styles,
    /// Changes with every change of the styles.
    revision: u64,
    /// The last pass took longer than the budget.
    slow: bool,
    /// A pass waits for a composition to end.
    held: bool,
    longest: Duration,
    passes: u64,
}

impl Styler {
    pub fn styles(&self) -> &Styles {
        &self.styles
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The longest pass so far that ran while the caller waited, and how many passes there were.
    pub fn figures(&self) -> (Duration, u64) {
        (self.longest, self.passes)
    }

    /// Follows the changes of the text: moves the styles along, and works them out anew when that is
    /// quick and no input method is composing. `clock` only runs forward.
    pub fn follow(
        &mut self,
        text: &RichText,
        events: Vec<TextEvent>,
        composing: bool,
        clock: &mut dyn FnMut() -> Duration,
    ) -> Next {
        if events.is_empty() && (!self.held || composing) {
            return Next::Keep;
        }
        let mut replaced = false;
        for event in events {
            match event {
                TextEvent::Shifted(shift) => self.styles.shift(shift),
                TextEvent::Replaced => {
                    self.styles = Styles::default();
                    self.slow = false;
                    replaced = true;
                }
            }
        }
        self.revision += 1;
        self.held = composing;
        if composing {
            return Next::Cancel;
        }
        if !self.slow && text.len() <= SLOW_LENGTH {
            self.run(text, clock);
            return Next::Cancel;
        }
        Next::After(if replaced {
            Duration::ZERO
        } else {
            TYPING_REST
        })
    }

    fn run(&mut self, text: &RichText, clock: &mut dyn FnMut() -> Duration) {
        let start = clock();
        self.styles = Styles::new(text, markdown_ranges(&text.wire()));
        let took = clock().saturating_sub(start);
        self.longest = self.longest.max(took);
        self.finish(took);
    }

    fn finish(&mut self, took: Duration) {
        self.slow = took > PASS_BUDGET;
        self.revision += 1;
        self.passes += 1;
    }

    /// Takes the result of a pass that ran elsewhere over the text as it still is.
    pub fn take(&mut self, text: &RichText, ranges: Vec<StyledRange>, took: Duration) {
        self.styles = Styles::new(text, ranges);
        self.finish(took);
    }
}
