//! Reading a text front to back: at each position the first rule that matches takes what it matched, and
//! reads the inside of it the same way. When positions are wanted each construct notes where it and its
//! syntax characters are.

use std::ops::Range;

use crate::block::{self, TableMatch};
use crate::fence::{Fence, FenceCache, match_fence};
use crate::inline::link::unescape_url;
use crate::inline::{Index, Token, code_text};
use crate::js;
use crate::position::{Map, Root};
use crate::ranges::RangeKind;
use crate::tree::{Link, LinkKind, Node, Table};
use crate::url::sanitize_url;

/// Constructs inside constructs beyond this depth are read as plain text, so that no input can use up the
/// stack of the thread that parses it or of one that walks the tree.
pub(crate) const MAX_DEPTH: usize = 32;

/// One construct's place in the root text.
#[derive(Debug)]
pub(crate) struct Noted {
    pub kind: Option<RangeKind>,
    pub pieces: Vec<Range<usize>>,
    pub markers: Vec<Range<usize>>,
}

/// What is collected when positions are wanted.
pub(crate) struct Tracker<'r> {
    root: &'r Root,
    pub noted: Vec<Noted>,
    /// Texts that did not read the same as the place they were taken from.
    pub lost: usize,
}

impl<'r> Tracker<'r> {
    pub fn new(root: &'r Root) -> Self {
        Self {
            root,
            noted: Vec::new(),
            lost: 0,
        }
    }
}

pub(crate) struct Parser<'r> {
    /// What was last read is nothing, or ends in a space.
    after_space: bool,
    depth: usize,
    /// A table row is being read: there a `|` ends a cell.
    in_table: bool,
    pub tracker: Option<Tracker<'r>>,
}

/// The syntax characters of a fenced block that opens on the line at `start`: the fence, the language
/// word and the closing fence, in the order they are written.
fn fence_markers(start: usize, fence: &Fence) -> Vec<Range<usize>> {
    let open = start + fence.indent;
    let opening = open..open + fence.ticks;
    let mut markers = vec![opening];
    markers.extend(fence.lang.map(|(from, to)| from..to));
    markers.push(fence.close..fence.close + fence.ticks);
    markers
}

/// After the closing fence of a block in a message comes a blank line.
fn block_fence_tail(text: &str, at: usize) -> Option<usize> {
    block::blank_line(text, at)
}

impl<'r> Parser<'r> {
    pub fn new(tracker: Option<Tracker<'r>>) -> Self {
        Self {
            after_space: true,
            depth: 0,
            in_table: false,
            tracker,
        }
    }

    fn read(&mut self, captured: &str) {
        self.after_space = captured.chars().next_back().is_none_or(js::is_space);
    }

    fn note(
        &mut self,
        map: Option<&Map>,
        kind: Option<RangeKind>,
        span: Range<usize>,
        markers: &[Range<usize>],
    ) {
        let (Some(tracker), Some(map)) = (self.tracker.as_mut(), map) else {
            return;
        };
        let mut noted = Noted {
            kind,
            pieces: Vec::new(),
            markers: Vec::new(),
        };
        map.to_root(span, &mut noted.pieces);
        for marker in markers {
            map.to_root(marker.clone(), &mut noted.markers);
        }
        tracker.noted.push(noted);
    }

    /// Checks that a text reads the same as the place it came from, before its positions are used.
    fn located(&mut self, text: &str, map: Map) -> Option<Map> {
        let tracker = self.tracker.as_mut()?;
        if map.matches(text, &tracker.root.text) {
            Some(map)
        } else {
            tracker.lost += 1;
            None
        }
    }

    /// The inline nodes of the part `range` of `text`.
    fn inner(&mut self, text: &str, map: Option<&Map>, range: (usize, usize)) -> Vec<Node> {
        let part = &text[range.0..range.1];
        let map = map.map(|map| map.slice(range.0..range.1));
        let map = map.and_then(|map| self.located(part, map));
        self.inline(part, map.as_ref())
    }

    pub fn inline(&mut self, text: &str, map: Option<&Map>) -> Vec<Node> {
        if self.depth >= MAX_DEPTH {
            return if text.is_empty() {
                Vec::new()
            } else {
                vec![Node::Text(text.to_owned())]
            };
        }
        self.depth += 1;
        let mut index = Index::new(text);
        let mut nodes = Vec::new();
        let mut at = 0;
        while at < text.len() {
            // A `|` inside bold, a link and the like cannot end a cell, and stays as it is written.
            let separator = self.separator(&text[at..]);
            let end = match separator {
                Some(length) => {
                    nodes.push(Node::Text(text[at..at + length].to_owned()));
                    at + length
                }
                None => {
                    let (token, end) = index.next(at, self.after_space);
                    nodes.push(self.token(text, map, token, at..end));
                    end
                }
            };
            self.read(&text[at..end]);
            at = end;
        }
        self.depth -= 1;
        nodes
    }

    /// The length of the cell separator that `rest` starts with, inside a table. An escaped `\|` starts
    /// with its backslash and inline code with its backtick, so neither is one.
    fn separator(&self, rest: &str) -> Option<usize> {
        self.in_table.then(|| cell_separator(rest)).flatten()
    }

    fn token(&mut self, text: &str, map: Option<&Map>, token: Token, at: Range<usize>) -> Node {
        let Range { start, end } = at.clone();
        // One marker of `width` bytes at each end.
        let ends = |width: usize| [start..start + width, end - width..end];
        match token {
            Token::Text => Node::Text(text[at].to_owned()),
            Token::Br => Node::Br,
            Token::Everyone => Node::Everyone,
            Token::Mention { id } => Node::Mention {
                id: text[id.0..id.1].to_owned(),
            },
            Token::Escape(c) => {
                let backslash = start..start + 1;
                self.note(map, None, start..start, &[backslash]);
                Node::Text(c.to_string())
            }
            Token::Autolink { address } => {
                self.note(map, Some(RangeKind::Link), at, &ends(1));
                let address = &text[address.0..address.1];
                link_node(
                    LinkKind::Angle,
                    address,
                    None,
                    vec![Node::Text(address.to_owned())],
                )
            }
            Token::Url => {
                self.note(map, Some(RangeKind::Link), at.clone(), &[]);
                let address = &text[at];
                link_node(
                    LinkKind::Bare,
                    address,
                    None,
                    vec![Node::Text(address.to_owned())],
                )
            }
            Token::Link(found) => {
                let content = self.inner(text, map, found.text);
                let markers = [start..start + 1, found.text.1..end];
                self.note(map, Some(RangeKind::Link), at, &markers);
                let target = unescape_url(&text[found.url.0..found.url.1]);
                let title = found.title.map(|(from, to)| text[from..to].to_owned());
                link_node(LinkKind::Text, &target, title, content)
            }
            Token::Em { content } => {
                let content = self.inner(text, map, content);
                self.note(map, Some(RangeKind::Em), at, &ends(1));
                Node::Em(content)
            }
            Token::Strong { content } => {
                let content = self.inner(text, map, content);
                self.note(map, Some(RangeKind::Strong), at, &ends(2));
                Node::Strong(content)
            }
            Token::Underline { content } => {
                let content = self.inner(text, map, content);
                self.note(map, Some(RangeKind::Underline), at, &ends(2));
                Node::Underline(content)
            }
            Token::Strike { content } => {
                let content = self.inner(text, map, content);
                self.note(map, Some(RangeKind::Strike), at, &ends(2));
                Node::Strike(content)
            }
            Token::Code { ticks, content } => {
                self.note(map, Some(RangeKind::InlineCode), at, &ends(ticks));
                Node::InlineCode(code_text(&text[content.0..content.1]).to_owned())
            }
        }
    }

    /// The block nodes of a text that ends in a blank line.
    pub fn blocks(&mut self, text: &str, map: Option<&Map>) -> Vec<Node> {
        if self.depth >= MAX_DEPTH {
            return vec![Node::Text(text.to_owned())];
        }
        self.depth += 1;
        let mut nodes = Vec::new();
        let mut fences = FenceCache::default();
        let mut index = Index::new(text);
        let mut at = 0;
        while at < text.len() {
            let end = match self.block(text, map, at, &mut fences) {
                Some((node, end)) => {
                    nodes.push(node);
                    end
                }
                None => {
                    let (token, end) = index.next_any_mode(at, self.after_space);
                    nodes.push(self.token(text, map, token, at..end));
                    end
                }
            };
            self.read(&text[at..end]);
            at = end;
        }
        self.depth -= 1;
        nodes
    }

    fn block(
        &mut self,
        text: &str,
        map: Option<&Map>,
        start: usize,
        fences: &mut FenceCache,
    ) -> Option<(Node, usize)> {
        let rest = &text[start..];
        let shifted = |(from, to): (usize, usize)| (start + from, start + to);

        if let Some(found) = block::heading(rest) {
            let content = self.inner(text, map, shifted(found.content));
            let hashes = start + found.indent..start + found.indent + found.level;
            let mut markers = vec![hashes];
            if let Some(closing) = found.closing {
                let (from, to) = shifted(closing);
                markers.push(from..to);
            }
            let span = start..start + found.line_end;
            self.note(map, Some(RangeKind::Heading), span, &markers);
            let level = found.level as u8;
            return Some((Node::Heading { level, content }, start + found.end));
        }
        if let Some(found) = block::bare_table(rest) {
            return Some((self.table(rest, &found), start + found.end));
        }
        if let Some(end) = block::indented_code(rest) {
            let captured = &rest[..end];
            let span = start..start + js::trim_end(captured).len();
            self.note(map, Some(RangeKind::CodeBlock), span, &[]);
            let node = Node::CodeBlock {
                lang: None,
                code: block::indented_content(captured),
                fenced: false,
            };
            return Some((node, start + end));
        }
        if let Some(fence) = match_fence(text, start, fences, block_fence_tail) {
            let span = start..fence.close + fence.ticks;
            self.note(
                map,
                Some(RangeKind::CodeBlock),
                span,
                &fence_markers(start, &fence),
            );
            let node = Node::CodeBlock {
                lang: fence.lang.map(|(from, to)| text[from..to].to_owned()),
                code: text[fence.body.0..fence.body.1].to_owned(),
                fenced: true,
            };
            return Some((node, fence.end));
        }
        if let Some(end) = block::quote(rest) {
            let captured = &rest[..end];
            let stripped = block::strip_quote(captured);
            let inner = map.map(|map| map.compose(start, &stripped.kept));
            let inner = inner.and_then(|inner| self.located(&stripped.content, inner));
            let content = self.blocks(&stripped.content, inner.as_ref());
            let markers: Vec<_> = stripped
                .angles
                .iter()
                .map(|&angle| start + angle..start + angle + 1)
                .collect();
            let span = start..start + js::trim_end(captured).len();
            self.note(map, Some(RangeKind::BlockQuote), span, &markers);
            return Some((Node::BlockQuote(content), start + end));
        }
        if let Some(found) = block::piped_table(rest) {
            return Some((self.table(rest, &found), start + found.end));
        }
        if rest.starts_with('\n') {
            // A lone newline, or everything up to the last one of a run of blank lines.
            let end = block::blank_line(rest, 0).unwrap_or(1);
            return Some((Node::Newline, start + end));
        }
        let (stop, end) = block::paragraph(rest)?;
        let content = self.inner(text, map, (start, start + stop));
        Some((Node::Paragraph(content), start + end))
    }

    /// A table's cells are read without positions: tables are not styled.
    fn table(&mut self, text: &str, found: &TableMatch) -> Node {
        self.in_table = true;
        let header = self.row(&text[found.header.0..found.header.1]);
        let rows = js::trim(&text[found.body.0..found.body.1])
            .split('\n')
            .map(|row| self.row(row))
            .collect();
        self.in_table = false;
        Node::Table(Table {
            header,
            align: found.align.clone(),
            rows,
        })
    }

    /// The cells of one row, each without spaces at its ends. A `|` at either end of the row opens no cell.
    fn row(&mut self, row: &str) -> Vec<Vec<Node>> {
        let row = js::trim(row);
        let mut index = Index::new(row);
        let mut cells = Vec::new();
        let mut cell: Vec<Node> = Vec::new();
        let mut at = 0;
        while at < row.len() {
            let end = match self.separator(&row[at..]) {
                Some(length) => {
                    let end = at + length;
                    trim_cell(&mut cell);
                    if at > 0 && end < row.len() {
                        cells.push(std::mem::take(&mut cell));
                    }
                    end
                }
                None => {
                    let (token, end) = index.next(at, self.after_space);
                    cell.push(self.token(row, None, token, at..end));
                    end
                }
            };
            self.read(&row[at..end]);
            at = end;
        }
        trim_cell(&mut cell);
        cells.push(cell);
        cells
    }
}

/// The length of ` *| *` at the start of `rest`.
fn cell_separator(rest: &str) -> Option<usize> {
    let pipe = js::run_end(rest, 0, b' ');
    (rest.as_bytes().get(pipe) == Some(&b'|')).then(|| js::run_end(rest, pipe + 1, b' '))
}

/// Takes the spaces off the end of a cell's last text.
fn trim_cell(cell: &mut [Node]) {
    if let Some(Node::Text(last)) = cell.last_mut() {
        last.truncate(last.trim_end_matches(' ').len());
    }
}

fn link_node(kind: LinkKind, target: &str, title: Option<String>, content: Vec<Node>) -> Node {
    Node::Link(Link {
        kind,
        target: sanitize_url(target).map(str::to_owned),
        title,
        content,
    })
}
