//! Bold, italic, underline and strikethrough.
//!
//! Between its markers a construct is read as units (an escaped character, a single character, a pair such
//! as `**` inside italics), and there is only one way to read a given text. So the closing marker of every
//! opening one can be looked up in a list made once per text, instead of being searched for from each
//! opening marker again.

use crate::js;

/// Which bytes follow an odd number of backslashes, and so are spent as an escaped character.
fn escaped(text: &str) -> Vec<bool> {
    let mut out = vec![false; text.len() + 1];
    let mut odd = false;
    for (i, b) in text.bytes().enumerate() {
        out[i] = odd;
        odd = b == b'\\' && !odd;
    }
    out[text.len()] = odd;
    out
}

fn first_from(sorted: &[usize], from: usize) -> Option<usize> {
    sorted.get(sorted.partition_point(|&p| p < from)).copied()
}

/// Where `marker marker` may close: not escaped and not followed by a third marker.
#[derive(Debug)]
pub(crate) struct Doubles(Vec<usize>);

impl Doubles {
    pub fn new(text: &str, marker: u8) -> Self {
        let escaped = escaped(text);
        let b = text.as_bytes();
        Self(
            (0..b.len().saturating_sub(1))
                .filter(|&i| b[i] == marker && b[i + 1] == marker && !escaped[i])
                .filter(|&i| b.get(i + 2) != Some(&marker))
                .collect(),
        )
    }

    /// The closing marker for content starting at `start`, which holds at least one character.
    pub fn close(&self, start: usize) -> Option<usize> {
        first_from(&self.0, start + 1)
    }
}

/// Strikethrough: `~~`, something that is not a space, and no space right before the closing `~~`.
#[derive(Debug)]
pub(crate) struct Tildes {
    closers: Vec<usize>,
    escaped: Vec<bool>,
}

impl Tildes {
    pub fn new(text: &str) -> Self {
        let escaped = escaped(text);
        let b = text.as_bytes();
        let closers = (0..b.len().saturating_sub(1))
            .filter(|&i| b[i] == b'~' && b[i + 1] == b'~' && !escaped[i])
            .collect();
        Self { closers, escaped }
    }

    pub fn close(&self, text: &str, start: usize) -> Option<usize> {
        if js::char_at(text, start).is_none_or(js::is_space) || text[start..].starts_with("~~") {
            return None;
        }
        let close = first_from(&self.closers, start + 1)?;
        let (before, c) = text[..close].char_indices().next_back()?;
        (!(js::is_space(c) && !self.escaped[before])).then_some(close)
    }
}

/// The single markers that end an italic: the last of a run of odd length. `ok` is false where the run
/// stops the italic without closing it.
#[derive(Debug)]
pub(crate) struct Singles {
    marker: u8,
    ends: Vec<(usize, bool)>,
}

impl Singles {
    fn new(text: &str, marker: u8, ok: impl Fn(&str, usize, usize, &[bool]) -> bool) -> Self {
        let escaped = escaped(text);
        let mut ends = Vec::new();
        let mut at = 0;
        while let Some(found) = text.as_bytes()[at..].iter().position(|&b| b == marker) {
            let start = at + found;
            at = js::run_end(text, start, marker);
            let first = start + usize::from(escaped[start]);
            if (at - first) % 2 == 1 {
                ends.push((at - 1, ok(text, first, at - 1, &escaped)));
            }
        }
        Self { marker, ends }
    }

    /// `_text_`: the closing `_` is not followed by a letter, a digit or `_`.
    pub fn underscores(text: &str) -> Self {
        Self::new(text, b'_', |text, _, end, _| {
            !js::char_at(text, end + 1).is_some_and(js::is_word)
        })
    }

    /// `*text*`: a `*` on its own right after a space does not close.
    pub fn stars(text: &str) -> Self {
        Self::new(text, b'*', |text, first, end, escaped| {
            if first != end {
                return true;
            }
            match text[..first].char_indices().next_back() {
                Some((before, c)) => !(js::is_space(c) && !escaped[before]),
                None => true,
            }
        })
    }

    /// The closing marker for content starting at `start`.
    pub fn close(&self, text: &str, start: usize) -> Option<usize> {
        let mut from = start + 1;
        let run = js::run_end(text, start, self.marker);
        if run > start {
            // The content starts with the marker itself: in pairs it is content, and an odd one out ends
            // the construct, which needs content before it. The pairs are counted from `start`, not from
            // where the run of markers begins.
            if (run - start) % 2 == 1 {
                let closes = run - start > 1
                    && (self.marker == b'*' || !js::char_at(text, run).is_some_and(js::is_word));
                return closes.then_some(run - 1);
            }
            from = run;
        }
        let i = self.ends.partition_point(|&(p, _)| p < from);
        self.ends.get(i).and_then(|&(p, ok)| ok.then_some(p))
    }
}
