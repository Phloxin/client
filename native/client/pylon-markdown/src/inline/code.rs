//! Inline code: a run of backticks, closed by a run of the same length.

use std::collections::BTreeMap;

use crate::js;

/// The runs of backticks in one text.
#[derive(Debug)]
pub(crate) struct Backticks {
    /// For each backtick, where its run ends.
    ends: BTreeMap<usize, usize>,
    /// The starts of the runs of each length, in order.
    by_length: BTreeMap<usize, Vec<usize>>,
}

#[derive(Debug)]
pub(crate) struct Code {
    pub ticks: usize,
    pub content: (usize, usize),
    pub end: usize,
}

impl Backticks {
    pub fn new(text: &str) -> Self {
        let mut ends = BTreeMap::new();
        let mut by_length: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut at = 0;
        while let Some(found) = text[at..].find('`') {
            let start = at + found;
            at = js::run_end(text, start, b'`');
            ends.insert(start, at);
            by_length.entry(at - start).or_default().push(start);
        }
        Self { ends, by_length }
    }

    /// The code span opening at `start`, a backtick. The longest opening that something closes wins: the
    /// whole run, else a part of it with the rest as content.
    pub fn find(&self, start: usize) -> Option<Code> {
        let (_, &run_end) = self.ends.range(..=start).next_back()?;
        let opening = run_end.checked_sub(start)?;
        // Only a distinct length can close, so only those are tried, longest first.
        for (&ticks, starts) in self.by_length.range(..=opening).rev() {
            let next = starts.partition_point(|&p| p <= run_end);
            if let Some(&close) = starts.get(next) {
                return Some(Code {
                    ticks,
                    content: (start + ticks, close),
                    end: close + ticks,
                });
            }
        }
        None
    }
}

/// One space is padding where it separates the content from a backtick.
pub(crate) fn code_text(content: &str) -> &str {
    let mut from = 0;
    let mut to = content.len();
    if let Some(rest) = content.strip_prefix(' ')
        && rest.trim_start_matches(' ').starts_with('`')
    {
        from = 1;
    }
    if let Some(rest) = content.strip_suffix(' ') {
        let kept = rest.trim_end_matches(' ');
        if kept.ends_with('`') && kept.len() > from {
            to -= 1;
        }
    }
    &content[from..to.max(from)]
}
