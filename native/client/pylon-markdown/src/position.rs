//! Where each character the parser reads came from in the source. The parser reads a changed text (tabs
//! as four spaces, `\r\n` as one newline, no form feeds, added blank lines, quote prefixes taken off), and
//! everything reported back is in the source as written.

use std::ops::Range;

use crate::normalize::normalize_lines;

const ADDED: usize = usize::MAX;

/// The text the block grammar reads, with for each byte the range of the source it came from.
#[derive(Debug)]
pub(crate) struct Root {
    pub text: String,
    begin: Vec<usize>,
    end: Vec<usize>,
    source_len: usize,
}

impl Root {
    pub fn new(source: &str) -> Self {
        let lines: Vec<&str> = source.split('\n').collect();
        let mut starts = Vec::with_capacity(lines.len());
        let mut at = 0;
        for line in &lines {
            starts.push(at);
            at += line.len() + 1;
        }

        // The normalized text and the blank lines that end the block input, each byte with its source
        // offset.
        let mut read: Vec<(char, usize)> = Vec::with_capacity(source.len() + 8);
        let out = normalize_lines(&lines);
        for (j, &line) in out.iter().enumerate() {
            if let Some(line) = line {
                read.extend(
                    lines[line]
                        .char_indices()
                        .map(|(i, c)| (c, starts[line] + i)),
                );
            }
            if j + 1 < out.len() {
                let newline = match line {
                    Some(line) if line + 1 < lines.len() => starts[line] + lines[line].len(),
                    _ => ADDED,
                };
                read.push(('\n', newline));
            }
        }
        read.extend([('\n', ADDED); 4]);

        let mut root = Self {
            text: String::with_capacity(read.len()),
            begin: Vec::with_capacity(read.len()),
            end: Vec::with_capacity(read.len()),
            source_len: source.len(),
        };
        let mut chars = read.into_iter().peekable();
        while let Some((c, from)) = chars.next() {
            let mapped = |from: usize| (from != ADDED).then_some(from);
            match c {
                '\r' => {
                    let newline = chars
                        .next_if(|&(n, _)| n == '\n')
                        .and_then(|(_, at)| mapped(at));
                    let begin = mapped(from).or(newline).unwrap_or(ADDED);
                    let end = newline.or(mapped(from)).map_or(ADDED, |at| at + 1);
                    root.push('\n', begin, end);
                }
                '\u{c}' => {}
                '\t' => {
                    for _ in 0..4 {
                        root.push(' ', from, mapped(from).map_or(ADDED, |at| at + 1));
                    }
                }
                other => match mapped(from) {
                    Some(at) => {
                        root.text.push(other);
                        let width = other.len_utf8();
                        root.begin.extend(at..at + width);
                        root.end.extend(at + 1..at + width + 1);
                    }
                    None => root.push(other, ADDED, ADDED),
                },
            }
        }
        root
    }

    fn push(&mut self, c: char, begin: usize, end: usize) {
        self.text.push(c);
        for _ in 0..c.len_utf8() {
            self.begin.push(begin);
            self.end.push(end);
        }
    }

    /// The source range behind a range of the text, or `None` if none of it is in the source.
    pub fn to_source(&self, range: &Range<usize>) -> Option<Range<usize>> {
        let from = self.begin[range.start.min(self.begin.len())..]
            .iter()
            .copied()
            .find(|&b| b != ADDED)
            .unwrap_or(self.source_len);
        let to = self.end[..range.end.min(self.end.len())]
            .iter()
            .rev()
            .copied()
            .find(|&e| e != ADDED)
            .unwrap_or(0);
        (from < to).then_some(from..to)
    }
}

#[derive(Debug, Clone, Copy)]
struct Segment {
    at: usize,
    len: usize,
    root: usize,
}

/// Where a text the parser is reading sits in the root text: stretches, in order. A quote's text has one
/// for each line, so that nothing reported ever covers a quote prefix.
#[derive(Debug, Clone)]
pub(crate) struct Map(Vec<Segment>);

impl Map {
    pub fn whole(len: usize) -> Self {
        Self(vec![Segment {
            at: 0,
            len,
            root: 0,
        }])
    }

    fn overlapping(
        &self,
        range: &Range<usize>,
    ) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        let Range { start, end } = *range;
        let first = self.0.partition_point(|s| s.at + s.len <= start);
        self.0[first..]
            .iter()
            .take_while(move |s| s.at < end)
            .filter_map(move |s| {
                let from = start.max(s.at);
                let to = end.min(s.at + s.len);
                (from < to).then(|| (from, to - from, s.root + from - s.at))
            })
    }

    /// Appends the root ranges behind `range`.
    pub fn to_root(&self, range: Range<usize>, out: &mut Vec<Range<usize>>) {
        out.extend(
            self.overlapping(&range)
                .map(|(_, len, root)| root..root + len),
        );
    }

    /// The map of the part `range` of this text.
    pub fn slice(&self, range: Range<usize>) -> Self {
        Self(
            self.overlapping(&range)
                .map(|(at, len, root)| Segment {
                    at: at - range.start,
                    len,
                    root,
                })
                .collect(),
        )
    }

    /// The map of a text put together from parts of this one: (offset there, offset here, length).
    pub fn compose(&self, base: usize, parts: &[(usize, usize, usize)]) -> Self {
        let mut out = Vec::with_capacity(parts.len());
        for &(there, here, len) in parts {
            let here = base + here;
            out.extend(
                self.overlapping(&(here..here + len))
                    .map(|(at, len, root)| Segment {
                        at: there + at - here,
                        len,
                        root,
                    }),
            );
        }
        Self(out)
    }

    /// Whether `text` reads the same as the parts of `root` it is mapped to.
    pub fn matches(&self, text: &str, root: &str) -> bool {
        self.0.iter().all(|s| {
            let there = text.as_bytes().get(s.at..s.at + s.len);
            there.is_some() && there == root.as_bytes().get(s.root..s.root + s.len)
        })
    }
}
