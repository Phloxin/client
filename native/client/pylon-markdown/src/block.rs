//! Matchers of the block constructs. Each looks at `text`, which starts where the block would, and
//! answers with byte offsets into it.

use crate::js;
use crate::tree::Align;

/// A newline followed only by spaces and newlines, holding at least one more newline: the end of the run,
/// after its last newline. `at` is where the first newline must be.
pub(crate) fn blank_line(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'\n') {
        return None;
    }
    let mut last = at;
    for (i, &b) in bytes.iter().enumerate().skip(at + 1) {
        match b {
            b' ' => {}
            b'\n' => last = i,
            _ => break,
        }
    }
    (last > at).then_some(last + 1)
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |i| from + i)
}

/// Whether a line holds no character that ends a line by itself.
fn one_line(s: &str) -> bool {
    !s.contains(js::is_line_terminator)
}

#[derive(Debug)]
pub(crate) struct Heading {
    pub indent: usize,
    pub level: usize,
    /// The text of the heading, trimmed.
    pub content: (usize, usize),
    /// The closing `#`s, first to last, if there are any.
    pub closing: Option<(usize, usize)>,
    pub line_end: usize,
    pub end: usize,
}

/// Spaces, one to six `#`, the text, optional closing `#`s and a blank line.
pub(crate) fn heading(text: &str) -> Option<Heading> {
    let indent = js::run_end(text, 0, b' ');
    let hashes = js::run_end(text, indent, b'#') - indent;
    if hashes == 0 {
        return None;
    }
    let line_end = line_end(text, 0);
    let end = blank_line(text, line_end)?;
    let mut level = hashes.min(6);
    // The text needs a character: with nothing after the hashes the last of them is the text.
    if indent + level >= line_end {
        level -= 1;
        if level == 0 {
            return None;
        }
    }
    let start = indent + level;
    let without_closing = text[..line_end]
        .trim_end_matches(' ')
        .trim_end_matches('#')
        .len();
    let stop = without_closing.max(start + js::char_at(text, start)?.len_utf8());
    let raw = &text[start..stop];
    let content_start = start + (raw.len() - js::trim_start(raw).len());
    let content_end = content_start + js::trim(raw).len();
    let tail = &text[content_end..line_end];
    let closing = tail
        .find('#')
        .zip(tail.rfind('#'))
        .map(|(first, last)| (content_end + first, content_end + last + 1));
    Some(Heading {
        indent,
        level,
        content: (content_start, content_end),
        closing,
        line_end,
        end,
    })
}

/// Lines indented by four spaces, ended by a blank line.
pub(crate) fn indented_code(text: &str) -> Option<usize> {
    let mut at = 0;
    let mut matched = None;
    while text[at..].starts_with("    ") {
        let stop = line_end(text, at);
        if stop - at < 5 {
            break;
        }
        // Every line inside one run of blank lines and spaces ends at the same place, which is looked for
        // once: a line that is only spaces would otherwise walk the rest of the run again.
        if matched.is_none_or(|end| stop + 1 >= end) {
            matched = blank_line(text, stop).or(matched);
        }
        at = js::run_end(text, stop, b'\n');
    }
    matched
}

/// The code of an indented block: four spaces off every line, no newlines at the end.
pub(crate) fn indented_content(captured: &str) -> String {
    let mut out = String::with_capacity(captured.len());
    for line in captured.split_inclusive(js::is_line_terminator) {
        out.push_str(line.strip_prefix("    ").unwrap_or(line));
    }
    out.truncate(out.trim_end_matches('\n').len());
    out
}

/// A line starting `>` with something after it, every line after it that is not empty, and further such
/// groups after blank lines; ended by a blank line.
pub(crate) fn quote(text: &str) -> Option<usize> {
    let mut at = 0;
    let mut matched = None;
    loop {
        let angle = js::run_end(text, at, b' ');
        if text.as_bytes().get(angle) != Some(&b'>') {
            break;
        }
        let mut stop = line_end(text, angle);
        if stop == angle + 1 {
            break;
        }
        while stop + 1 < text.len() && text.as_bytes()[stop + 1] != b'\n' {
            stop = line_end(text, stop + 1);
        }
        let after = js::run_end(text, stop, b'\n');
        if after - stop >= 2 {
            matched = Some(after);
        }
        if after == stop {
            break;
        }
        at = after;
    }
    matched
}

/// A quote's text with the `>` prefix taken off each line.
#[derive(Debug)]
pub(crate) struct Stripped {
    pub content: String,
    /// The stretches kept, each inside one line: (offset in `content`, offset in the capture, length).
    pub kept: Vec<(usize, usize, usize)>,
    /// The offsets in the capture of the `>` taken off.
    pub angles: Vec<usize>,
}

pub(crate) fn strip_quote(captured: &str) -> Stripped {
    let mut out = Stripped {
        content: String::with_capacity(captured.len()),
        kept: Vec::new(),
        angles: Vec::new(),
    };
    let mut at = 0;
    for line in captured.split_inclusive(js::is_line_terminator) {
        let mut skip = 0;
        let angle = js::run_end(line, 0, b' ');
        if line.as_bytes().get(angle) == Some(&b'>') {
            out.angles.push(at + angle);
            skip = angle + 1;
            if line.as_bytes().get(skip) == Some(&b' ') {
                skip += 1;
            }
        }
        let kept = &line[skip..];
        let length = kept.strip_suffix('\n').unwrap_or(kept).len();
        if length > 0 {
            let (there, here) = (out.content.len(), at + skip);
            // A line ended by something other than a newline, with no prefix after it, goes on.
            match out.kept.last_mut() {
                Some(last) if last.0 + last.2 == there && last.1 + last.2 == here => {
                    last.2 += length;
                }
                _ => out.kept.push((there, here, length)),
            }
        }
        out.content.push_str(kept);
        at += line.len();
    }
    out
}

/// Text up to the first blank line, which is consumed with it.
pub(crate) fn paragraph(text: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    loop {
        let newline = from + text[from..].find('\n')?;
        if newline > 0
            && let Some(end) = blank_line(text, newline)
        {
            return Some((newline, end));
        }
        if newline == 0 && blank_line(text, newline).is_some() {
            return None;
        }
        from = newline + 1;
    }
}

#[derive(Debug)]
pub(crate) struct TableMatch {
    pub header: (usize, usize),
    pub align: Vec<Option<Align>>,
    pub body: (usize, usize),
    pub end: usize,
}

/// A table with outer pipes: `| a |`, a separator line, rows that start with `|`.
pub(crate) fn piped_table(text: &str) -> Option<TableMatch> {
    let start = js::run_end(text, 0, b' ');
    let first_end = line_end(text, start);
    let header = &text[start..first_end];
    if first_end == text.len() || !header.starts_with('|') || header.len() < 2 || !one_line(header)
    {
        return None;
    }
    let pipe = js::run_end(text, first_end + 1, b' ');
    if text.as_bytes().get(pipe) != Some(&b'|') {
        return None;
    }
    let second_end = line_end(text, pipe);
    let separator = &text[pipe + 1..second_end];
    let marks = separator.trim_start_matches(' ');
    if second_end == text.len()
        || !marks.starts_with(['-', ':'])
        || !marks
            .bytes()
            .all(|b| matches!(b, b'-' | b'|' | b' ' | b':'))
    {
        return None;
    }
    let body_start = second_end + 1;
    let (body_end, end) = table_body(text, body_start, |line| {
        line.trim_start_matches(' ').starts_with('|')
    });
    Some(TableMatch {
        header: (start, first_end),
        align: alignments(strip_outer_pipes(separator)),
        body: (body_start, body_end),
        end,
    })
}

/// A table without outer pipes: `a | b`, `--- | ---`, rows that hold a `|`.
pub(crate) fn bare_table(text: &str) -> Option<TableMatch> {
    let start = js::run_end(text, 0, b' ');
    let first = js::char_at(text, start)?;
    let first_end = line_end(text, start);
    if js::is_space(first) || first_end == text.len() {
        return None;
    }
    let rest = &text[start + first.len_utf8()..first_end];
    if !rest.contains('|') || !one_line(rest) {
        return None;
    }
    let second = js::run_end(text, first_end + 1, b' ');
    let second_end = line_end(text, second);
    let separator = &text[second..second_end];
    let dashes = separator.len() - separator.trim_start_matches(['-', ':']).len();
    let after = separator[dashes..].trim_start_matches(' ');
    if second_end == text.len()
        || dashes == 0
        || !after.starts_with('|')
        || !after
            .bytes()
            .all(|b| matches!(b, b'-' | b'|' | b' ' | b':'))
    {
        return None;
    }
    let body_start = second_end + 1;
    let (body_end, end) = table_body(text, body_start, |line| line.contains('|'));
    Some(TableMatch {
        header: (start, first_end),
        align: alignments(strip_outer_pipes(separator)),
        body: (body_start, body_end),
        end,
    })
}

/// The end of the rows from `from`, and the end of the newlines after them.
fn table_body(text: &str, from: usize, is_row: impl Fn(&str) -> bool) -> (usize, usize) {
    let mut at = from;
    while at < text.len() {
        let stop = line_end(text, at);
        let line = &text[at..stop];
        if !is_row(line) || !one_line(line) {
            break;
        }
        at = (stop + 1).min(text.len());
    }
    (at, js::run_end(text, at, b'\n'))
}

fn strip_outer_pipes(separator: &str) -> &str {
    let mut out = separator;
    if let Some(rest) = out.trim_start_matches(' ').strip_prefix('|') {
        out = rest.trim_start_matches(' ');
    }
    if let Some(rest) = out.trim_end_matches(' ').strip_suffix('|') {
        out = rest.trim_end_matches(' ');
    }
    out
}

fn alignments(separator: &str) -> Vec<Option<Align>> {
    js::trim(separator)
        .split('|')
        .map(|cell| {
            let cell = cell.trim_matches(' ');
            let left = cell.strip_prefix(':');
            let dashes = left.unwrap_or(cell);
            let right = dashes.strip_suffix(':');
            let dashes = right.unwrap_or(dashes);
            if dashes.is_empty() || !dashes.bytes().all(|b| b == b'-') {
                return None;
            }
            match (left.is_some(), right.is_some()) {
                (false, true) => Some(Align::Right),
                (true, true) => Some(Align::Center),
                (true, false) => Some(Align::Left),
                (false, false) => None,
            }
        })
        .collect()
}
