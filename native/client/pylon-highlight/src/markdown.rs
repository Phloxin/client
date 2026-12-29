//! Markdown source. Fenced code is one `Code` token whatever its tag says.

use std::collections::HashMap;

use crate::Class;
use crate::scan::{Scanner, is_word};

pub(crate) fn scan(s: &mut Scanner) {
    let mut after_blank = true;
    let mut in_code = false;
    let mut in_list = false;

    while !s.done() {
        let start = s.pos;
        let end = s.line_end(start);
        let next = (end + 1).min(s.bytes.len());
        let text = s.after_blanks(start);
        let indented = text - start >= 4 || s.at(start) == b'\t';

        if text >= end || s.src[text..end] == *"\r" {
            after_blank = true;
            s.pos = next;
            continue;
        }
        let first = s.at(text);
        let continues_code = indented && (after_blank || in_code) && !in_list;
        after_blank = false;
        in_code = continues_code;

        if continues_code {
            s.push(start, end, Class::Code);
        } else if let Some(end) = fence(s, text) {
            s.push(text, end, Class::Code);
            s.pos = (s.line_end(end) + 1).min(s.bytes.len());
            continue;
        } else if first == b'#' && is_heading(s, text) {
            s.push(text, end, Class::Section);
        } else if first == b'>' {
            s.push(text, end, Class::Quote);
        } else if is_rule(&s.src[text..end]) {
            // A thematic break stays plain.
        } else if let Some(marker) = bullet(s, text) {
            s.push(text, marker, Class::Bullet);
            in_list = true;
            inline(s, marker, end);
        } else if let Some(underline) = underline(s, next) {
            s.push(text, end, Class::Section);
            s.push(next, underline, Class::Section);
            s.pos = (underline + 1).min(s.bytes.len());
            continue;
        } else {
            if text == start {
                in_list = false;
            }
            inline(s, text, end);
        }
        s.pos = next;
    }
}

/// The end of the fenced block that opens at `from`, if one does.
fn fence(s: &Scanner, from: usize) -> Option<usize> {
    let mark = s.at(from);
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let count = |mut at: usize| {
        let start = at;
        while s.at(at) == mark {
            at += 1;
        }
        at - start
    };
    let opened = count(from);
    let mut line = s.line_end(from);
    // ``` `a` ``` on one line is inline code, not a fence.
    if opened < 3 || (mark == b'`' && s.src[from + opened..line].contains('`')) {
        return None;
    }
    while line < s.bytes.len() {
        let start = line + 1;
        let end = s.line_end(start);
        let text = s.after_blanks(start);
        let closing = count(text);
        if closing >= opened && s.src[text + closing..end].trim().is_empty() {
            return Some(end);
        }
        line = end;
    }
    Some(s.bytes.len())
}

fn is_heading(s: &Scanner, from: usize) -> bool {
    let mut at = from;
    while s.at(at) == b'#' {
        at += 1;
    }
    at - from <= 6 && matches!(s.at(at), b' ' | b'\t' | b'\r' | b'\n' | 0)
}

/// Three or more of one of `-`, `*`, `_`, with nothing else but spaces.
fn is_rule(line: &str) -> bool {
    let line = line.trim_end();
    let Some(mark) = line.bytes().next() else {
        return false;
    };
    matches!(mark, b'-' | b'*' | b'_')
        && line.bytes().all(|b| b == mark || b == b' ')
        && line.bytes().filter(|&b| b == mark).count() >= 3
}

/// The end of the list marker at `from`, if there is one.
fn bullet(s: &Scanner, from: usize) -> Option<usize> {
    let mut at = from;
    if matches!(s.at(at), b'-' | b'*' | b'+') {
        at += 1;
    } else {
        while s.at(at).is_ascii_digit() && at - from < 9 {
            at += 1;
        }
        if at == from || !matches!(s.at(at), b'.' | b')') {
            return None;
        }
        at += 1;
    }
    matches!(s.at(at), b' ' | b'\t').then_some(at)
}

/// The end of a heading's underline on the line at `from`, if that line is one.
fn underline(s: &Scanner, from: usize) -> Option<usize> {
    let mark = s.at(from);
    if mark != b'=' && mark != b'-' {
        return None;
    }
    let end = s.line_end(from);
    let line = s.src[from..end].trim_end();
    line.bytes().all(|b| b == mark).then_some(end)
}

/// The next place on a line where one kind of closing mark stands. Whether a
/// place can close does not depend on where the search began, so the answer is
/// kept and a line full of openers is still read only once.
#[derive(Default)]
struct Closer(Option<usize>);

impl Closer {
    fn find(&mut self, from: usize, end: usize, is_one: impl Fn(usize) -> bool) -> Option<usize> {
        if self.0.is_none_or(|at| at < from) {
            self.0 = Some((from..end).find(|&i| is_one(i)).unwrap_or(end));
        }
        self.0.filter(|&at| at < end)
    }
}

/// The lengths of the runs of backticks on a line, each with where the last run
/// of that length starts, so an opener with no partner is not searched for.
fn backtick_runs(s: &Scanner, from: usize, end: usize) -> HashMap<usize, usize> {
    let mut last = HashMap::new();
    let mut at = from;
    while at < end {
        let start = at;
        while at < end && s.at(at) == b'`' {
            at += 1;
        }
        if at > start {
            last.insert(at - start, start);
        } else {
            at += 1;
        }
    }
    last
}

fn inline(s: &mut Scanner, from: usize, end: usize) {
    let mut ticks: Option<HashMap<usize, usize>> = None;
    let mut closers: [Closer; 4] = Default::default();
    let mut bracket = Closer::default();
    let mut paren = Closer::default();
    let mut at = from;

    while at < end {
        let b = s.at(at);
        match b {
            b'\\' => at += 2,
            b'`' => {
                let mut after = at;
                while after < end && s.at(after) == b'`' {
                    after += 1;
                }
                let length = after - at;
                let runs = ticks.get_or_insert_with(|| backtick_runs(s, from, end));
                if runs.get(&length).is_some_and(|&last| last >= after) {
                    let mut close = after;
                    let mut run = 0;
                    while close < end {
                        if s.at(close) == b'`' {
                            run += 1;
                        } else if run == length {
                            break;
                        } else {
                            run = 0;
                        }
                        close += 1;
                    }
                    s.push(at, close, Class::Code);
                    after = close;
                }
                at = after;
            }
            b'*' | b'_' => {
                let double = s.at(at + 1) == b;
                let width = if double { 2 } else { 1 };
                let inside = at + width;
                // An underscore inside a word marks nothing.
                let word_before = b == b'_' && at > from && is_word(s.at(at - 1));
                if word_before || inside >= end || matches!(s.at(inside), b' ' | b'\t') {
                    at = inside;
                    continue;
                }
                let closes = |i: usize| {
                    s.at(i) == b
                        && !matches!(s.at(i - 1), b' ' | b'\t' | b'\\')
                        && s.at(i - 1) != b
                        && (!double || s.at(i + 1) == b)
                        && (double || s.at(i + 1) != b)
                        && !(b == b'_' && is_word(s.at(i + width)))
                };
                let kind = usize::from(double) * 2 + usize::from(b == b'_');
                match closers[kind].find(inside + 1, end, closes) {
                    Some(close) => {
                        let class = if double {
                            Class::Strong
                        } else {
                            Class::Emphasis
                        };
                        s.push(at, close + width, class);
                        at = close + width;
                    }
                    None => at = inside,
                }
            }
            b'[' => {
                let text = at + 1;
                let Some(close) = bracket.find(text, end, |i| s.at(i) == b']') else {
                    at = text;
                    continue;
                };
                match s.at(close + 1) {
                    b'(' => match paren.find(close + 2, end, |i| s.at(i) == b')') {
                        Some(last) => {
                            s.push(text, close, Class::String);
                            at = last + 1;
                        }
                        None => at = text,
                    },
                    b'[' => match bracket.find(close + 2, end, |i| s.at(i) == b']') {
                        Some(last) => {
                            s.push(text, close, Class::String);
                            s.push(close + 2, last, Class::Symbol);
                            at = last + 1;
                        }
                        None => at = text,
                    },
                    // A reference's definition.
                    b':' if at == from => {
                        s.push(text, close, Class::Symbol);
                        at = close + 2;
                    }
                    _ => at = text,
                }
            }
            b'<' => {
                let mut name = at + 1;
                if s.at(name) == b'/' {
                    name += 1;
                }
                let mut after = name;
                if s.at(name).is_ascii_alphabetic() {
                    while s.at(after).is_ascii_alphanumeric() || s.at(after) == b'-' {
                        after += 1;
                    }
                    // `<http://...>` is a link, not an element.
                    if matches!(s.at(after), b' ' | b'>' | b'/' | b'\r' | b'\n' | 0) {
                        s.push(name, after, Class::Name);
                    }
                }
                at = after.max(at + 1);
            }
            _ => at += 1,
        }
    }
}
