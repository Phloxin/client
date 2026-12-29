//! A message turned into lines of text with their styles, once, so that drawing parses nothing.

use std::collections::HashMap;
use std::ops::Range;

use gpui::SharedString;
use pylon_highlight::{Class, highlight, language_for_tag};
use pylon_markdown::{Align, Node, Table, parse, parse_inline};

use crate::emoji_text::emoji_ranges_of;

/// A table with more columns than this is written out with its pipes: nobody reads one, and a
/// message can ask for thousands.
pub const MAX_TABLE_COLUMNS: usize = 32;

/// Stands for a mention in the text: one character, whatever the name of the moment is.
pub(super) const PILL: char = '\u{fffc}';

/// How large the letters are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MarkdownSize {
    #[default]
    Normal,
    /// Two or three emoji and nothing else.
    Medium,
    /// One emoji and nothing else.
    Large,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MarkdownOptions {
    pub size: MarkdownSize,
    /// For a text that stands beside the name of who wrote it: no space above its first block, so
    /// that the first line is at the top.
    pub compact: bool,
}

/// How a stretch of text looks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Inline code. The lines of a code block are told by their block.
    pub code: bool,
    /// One whole emoji.
    pub emoji: bool,
    /// Which of the links.
    pub link: Option<u32>,
    /// Which of the mentions. The stretch is then one [`PILL`].
    pub pill: Option<u32>,
    pub class: Option<Class>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

/// A line as it was written, before it is wrapped.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Line {
    pub range: Range<usize>,
    /// Which of the spans it is made of.
    pub spans: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextKind {
    Paragraph,
    /// Text outside of any paragraph: no space above or below.
    Loose,
    /// 1 to 3.
    Heading(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Block {
    Text {
        kind: TextKind,
        lines: Range<usize>,
    },
    Quote(Vec<Block>),
    Code {
        lines: Range<usize>,
    },
    Table {
        columns: usize,
        align: Vec<Option<Align>>,
        /// The line of each cell. The first row is the header; a row may be short of cells.
        rows: Vec<Vec<usize>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Mention {
    Everyone,
    Person(SharedString),
}

/// A message's text, ready to be drawn by a [`MarkdownView`](super::MarkdownView). Made once for each
/// version of a message, on any thread, and kept.
///
/// Mentions are kept by id: a new name shows without preparing the text again.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedMarkdown {
    /// The text as it is copied, but for the names: lines end with a line break, cells with a tab.
    pub(super) text: String,
    pub(super) spans: Vec<Span>,
    pub(super) lines: Vec<Line>,
    pub(super) blocks: Vec<Block>,
    /// What a triple click selects: a paragraph, a heading, a code block, a cell.
    pub(super) units: Vec<Range<usize>>,
    /// Where each link leads and the text it covers.
    pub(super) links: Vec<(SharedString, Range<usize>)>,
    pub(super) mentions: Vec<Mention>,
    /// For each mention the first one of the same person. Names are asked for in every frame, and a
    /// long text may mention somebody thousands of times.
    first_mentions: Vec<u32>,
    pub(super) options: MarkdownOptions,
}

impl PreparedMarkdown {
    pub fn new(source: &str, options: MarkdownOptions) -> Self {
        Self::from_nodes(&parse(source), options)
    }

    /// A text of which only words are styled: bold, italic, code, links, mentions, emoji. What would be a
    /// heading, a quote, a table or a code block in a message is text as it is written.
    pub fn inline(source: &str, options: MarkdownOptions) -> Self {
        Self::from_nodes(&parse_inline(source), options)
    }

    pub fn from_nodes(nodes: &[Node], options: MarkdownOptions) -> Self {
        let mut builder = Builder {
            in_cell: false,
            people: HashMap::new(),
            out: Self {
                text: String::new(),
                spans: Vec::new(),
                lines: Vec::new(),
                blocks: Vec::new(),
                units: Vec::new(),
                links: Vec::new(),
                mentions: Vec::new(),
                first_mentions: Vec::new(),
                options,
            },
        };
        builder.out.blocks = builder.blocks(nodes);
        builder.out
    }

    /// Whether there is nothing to draw.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The whole text as it is copied.
    pub fn plain_text(&self, names: impl Fn(&str) -> Option<String>) -> String {
        self.copy(0..self.text.len(), &self.names(names))
    }

    /// How many matches of `query` [`MarkdownView::highlight`](super::MarkdownView::highlight) marks.
    pub fn match_count(&self, query: &str, names: impl Fn(&str) -> Option<String>) -> usize {
        self.matches(query, &self.names(names)).len()
    }

    /// What each mention shows.
    pub(super) fn names(&self, names: impl Fn(&str) -> Option<String>) -> Vec<SharedString> {
        let mut out: Vec<SharedString> = Vec::with_capacity(self.mentions.len());
        for (mention, first) in self.mentions.iter().zip(&self.first_mentions) {
            let name = match (out.get(*first as usize), mention) {
                (Some(known), _) => known.clone(),
                (None, Mention::Everyone) => "@everyone".into(),
                (None, Mention::Person(id)) => match names(id) {
                    Some(name) => format!("@{}", on_one_line(&name)).into(),
                    None => "@unknown".into(),
                },
            };
            out.push(name);
        }
        out
    }

    /// A stretch of the text with the names in it.
    pub(super) fn copy(&self, range: Range<usize>, names: &[SharedString]) -> String {
        let mut out = String::with_capacity(range.len());
        let mut from = range.start;
        for (span, name) in self.spans[self.span_at(range.start)..]
            .iter()
            .take_while(|span| span.range.start < range.end)
            .filter_map(|span| Some((span, names.get(span.style.pill? as usize)?)))
        {
            out.push_str(&self.text[from..span.range.start]);
            out.push_str(name);
            from = span.range.end;
        }
        out.push_str(&self.text[from..range.end]);
        out
    }

    /// The first span that ends after `offset`.
    pub(super) fn span_at(&self, offset: usize) -> usize {
        self.spans.partition_point(|span| span.range.end <= offset)
    }

    /// The style of the character at `offset`; none between two lines.
    pub(super) fn style_at(&self, offset: usize) -> Option<Style> {
        let span = self.spans.get(self.span_at(offset))?;
        (span.range.start <= offset).then_some(span.style)
    }

    /// The word a double click at `offset` selects: letters and digits, or spaces, or signs. A
    /// mention is a word of its own.
    pub(super) fn word_at(&self, offset: usize) -> Range<usize> {
        #[derive(PartialEq)]
        enum Kind {
            Word,
            Space,
            Sign,
        }
        let kind = |c: char| {
            if c.is_alphanumeric() || c == '_' || is_mark(c) {
                Kind::Word
            } else if c.is_whitespace() {
                Kind::Space
            } else {
                Kind::Sign
            }
        };
        let Some(line) = self.line_at(offset) else {
            return offset..offset;
        };
        let text = &self.text[line.range.clone()];
        let mut at = offset - line.range.start;
        // Past the last character, the word before is meant.
        if at == text.len() {
            at -= text.chars().next_back().map_or(0, char::len_utf8);
        }
        let Some(c) = text[at..].chars().next() else {
            return offset..offset;
        };
        let (mut start, mut end) = (at, at + c.len_utf8());
        if c != PILL {
            let wanted = kind(c);
            let same = |c: &char| *c != PILL && kind(*c) == wanted;
            start -= text[..at]
                .chars()
                .rev()
                .take_while(same)
                .map(char::len_utf8)
                .sum::<usize>();
            end = at
                + text[at..]
                    .chars()
                    .take_while(same)
                    .map(char::len_utf8)
                    .sum::<usize>();
        }
        line.range.start + start..line.range.start + end
    }

    /// The block a triple click at `offset` selects.
    pub(super) fn unit_at(&self, offset: usize) -> Range<usize> {
        let after = self.units.partition_point(|unit| unit.end < offset);
        match self.units.get(after) {
            Some(unit) if unit.start <= offset => unit.clone(),
            _ => offset..offset,
        }
    }

    /// The line `offset` is in, its end included.
    pub(super) fn line_at(&self, offset: usize) -> Option<&Line> {
        let after = self.lines.partition_point(|line| line.range.end < offset);
        self.lines
            .get(after)
            .filter(|line| line.range.start <= offset)
    }

    /// Every stretch that reads as `query`, in any case, in the text as it is drawn. A match that
    /// touches a mention's name covers the whole mention.
    pub(super) fn matches(&self, query: &str, names: &[SharedString]) -> Vec<Range<usize>> {
        let wanted: String = query.chars().flat_map(char::to_lowercase).collect();
        let mut out: Vec<Range<usize>> = Vec::new();
        if wanted.is_empty() {
            return out;
        }
        // The line in lower case, and for each byte of it the character it came from.
        let (mut folded, mut from) = (String::new(), Vec::<Range<usize>>::new());
        for line in &self.lines {
            folded.clear();
            from.clear();
            let mut push = |c: char, range: Range<usize>| {
                folded.extend(c.to_lowercase());
                from.resize(folded.len(), range);
            };
            for span in &self.spans[line.spans.clone()] {
                match span.style.pill {
                    Some(pill) => {
                        for c in names.get(pill as usize).map_or("", |name| name).chars() {
                            push(c, span.range.clone());
                        }
                    }
                    None => {
                        for (at, c) in self.text[span.range.clone()].char_indices() {
                            let at = span.range.start + at;
                            push(c, at..at + c.len_utf8());
                        }
                    }
                }
            }
            for (at, found) in folded.match_indices(&wanted) {
                let range = from[at].start..from[at + found.len() - 1].end;
                if out.last() != Some(&range) {
                    out.push(range);
                }
            }
        }
        out
    }
}

/// Marks that belong to the letter before them.
pub(super) fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{200d}' | '\u{fe0f}')
}

/// What ends a line for the text system would end it in the middle of a line of ours.
fn is_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn on_one_line(text: &str) -> String {
    text.chars()
        .map(|c| if is_break(c) || c == '\t' { ' ' } else { c })
        .collect()
}

struct Builder {
    out: PreparedMarkdown,
    /// In a table a line break is a space: a cell is one line.
    in_cell: bool,
    /// The first mention of each person, and of everyone.
    people: HashMap<Mention, u32>,
}

impl Builder {
    fn blocks(&mut self, nodes: &[Node]) -> Vec<Block> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(node) = nodes.get(at) {
            at += 1;
            match node {
                Node::Newline => {}
                Node::Paragraph(content) => {
                    out.push(self.text_block(TextKind::Paragraph, content));
                }
                Node::Heading { level, content } => {
                    let level = (*level).clamp(1, 3);
                    out.push(self.text_block(TextKind::Heading(level), content));
                }
                Node::BlockQuote(content) => {
                    let mut content = self.blocks(content);
                    if content.is_empty() {
                        content.push(self.text_block(TextKind::Loose, &[]));
                    }
                    out.push(Block::Quote(content));
                }
                Node::CodeBlock { lang, code, .. } => {
                    out.push(self.code(lang.as_deref(), code));
                }
                Node::Table(table) => out.push(self.table(table)),
                _ => {
                    let first = at - 1;
                    while nodes.get(at).is_some_and(is_inline) {
                        at += 1;
                    }
                    out.push(self.text_block(TextKind::Loose, &nodes[first..at]));
                }
            }
        }
        out
    }

    fn text_block(&mut self, kind: TextKind, content: &[Node]) -> Block {
        let first = self.out.lines.len();
        self.begin_line('\n');
        self.inline(content, Style::default());
        // The line break before the end of a block opens no line.
        if self.out.lines.len() > first + 1
            && self.out.lines.last().is_some_and(|l| l.range.is_empty())
        {
            self.out.lines.pop();
            self.out.text.pop();
        }
        self.unit(first);
        Block::Text {
            kind,
            lines: first..self.out.lines.len(),
        }
    }

    fn code(&mut self, lang: Option<&str>, code: &str) -> Block {
        let code = code.strip_suffix('\n').unwrap_or(code);
        let tokens = lang
            .and_then(language_for_tag)
            .map(|language| highlight(language, code))
            .unwrap_or_default();
        let first = self.out.lines.len();
        self.begin_line('\n');
        let mut from = 0;
        for token in tokens {
            self.push(&code[from..token.range.start], Style::default());
            let style = Style {
                class: Some(token.class),
                ..Style::default()
            };
            self.push(&code[token.range.clone()], style);
            from = token.range.end;
        }
        self.push(&code[from..], Style::default());
        self.unit(first);
        Block::Code {
            lines: first..self.out.lines.len(),
        }
    }

    fn table(&mut self, table: &Table) -> Block {
        let rows = || std::iter::once(&table.header).chain(&table.rows);
        let longest = rows().map(Vec::len).max().unwrap_or(0);
        let columns = longest.max(table.align.len()).max(1);
        if columns > MAX_TABLE_COLUMNS {
            return self.written_out(table);
        }
        self.in_cell = true;
        let mut lines = Vec::new();
        for row in rows() {
            let mut cells = Vec::new();
            for (i, cell) in row.iter().enumerate() {
                let line = self.out.lines.len();
                self.begin_line(if i == 0 { '\n' } else { '\t' });
                self.inline(cell, Style::default());
                self.unit(line);
                cells.push(line);
            }
            lines.push(cells);
        }
        self.in_cell = false;
        Block::Table {
            columns,
            align: table.align.clone(),
            rows: lines,
        }
    }

    /// The table as it is typed, a line for each row.
    fn written_out(&mut self, table: &Table) -> Block {
        self.in_cell = true;
        let first = self.out.lines.len();
        let plain = Style::default();
        let mut row = |cells: &[Vec<Node>]| {
            self.begin_line('\n');
            self.push("|", plain);
            for cell in cells {
                self.push(" ", plain);
                self.inline(cell, plain);
                self.push(" |", plain);
            }
        };
        row(&table.header);
        let separators: Vec<Vec<Node>> = table
            .align
            .iter()
            .map(|align| {
                let dashes = match align {
                    None => "---",
                    Some(Align::Left) => ":--",
                    Some(Align::Center) => ":-:",
                    Some(Align::Right) => "--:",
                };
                vec![Node::Text(dashes.into())]
            })
            .collect();
        row(&separators);
        for cells in &table.rows {
            row(cells);
        }
        self.in_cell = false;
        self.unit(first);
        Block::Text {
            kind: TextKind::Paragraph,
            lines: first..self.out.lines.len(),
        }
    }

    fn inline(&mut self, nodes: &[Node], style: Style) {
        for node in nodes {
            match node {
                Node::Text(text) => self.push(text, style),
                Node::Strong(content) => self.inline(
                    content,
                    Style {
                        bold: true,
                        ..style
                    },
                ),
                Node::Em(content) => self.inline(
                    content,
                    Style {
                        italic: true,
                        ..style
                    },
                ),
                Node::Underline(content) => self.inline(
                    content,
                    Style {
                        underline: true,
                        ..style
                    },
                ),
                Node::Strike(content) => self.inline(
                    content,
                    Style {
                        strike: true,
                        ..style
                    },
                ),
                Node::InlineCode(code) => self.push(
                    code,
                    Style {
                        code: true,
                        ..style
                    },
                ),
                Node::Link(link) => {
                    let target = link.target.as_deref().filter(|target| !target.is_empty());
                    let start = self.out.text.len();
                    let index = self.out.links.len();
                    let link_style = Style {
                        link: target.map(|_| index as u32),
                        ..style
                    };
                    if let Some(target) = target {
                        let range = start..start;
                        self.out.links.push((target.to_string().into(), range));
                    }
                    self.inline(&link.content, link_style);
                    if target.is_some() {
                        self.out.links[index].1.end = self.out.text.len();
                    }
                }
                Node::Br => self.push("\n", style),
                Node::Mention { id } => {
                    self.mention(Mention::Person(id.clone().into()), style);
                }
                Node::Everyone => self.mention(Mention::Everyone, style),
                Node::Newline => {}
                // Blocks do not occur inside a line; their text is kept if one does.
                Node::Paragraph(content)
                | Node::BlockQuote(content)
                | Node::Heading { content, .. } => self.inline(content, style),
                Node::CodeBlock { code, .. } => self.push(code, style),
                Node::Table(_) => {}
            }
        }
    }

    fn mention(&mut self, mention: Mention, style: Style) {
        let index = self.out.mentions.len() as u32;
        let first = *self.people.entry(mention.clone()).or_insert(index);
        self.out.first_mentions.push(first);
        self.out.mentions.push(mention);
        let start = self.out.text.len();
        self.out.text.push(PILL);
        self.span(
            start,
            Style {
                pill: Some(index),
                ..style
            },
        );
    }

    fn begin_line(&mut self, separator: char) {
        if !self.out.lines.is_empty() {
            self.out.text.push(separator);
        }
        let at = self.out.text.len();
        let span = self.out.spans.len();
        self.out.lines.push(Line {
            range: at..at,
            spans: span..span,
        });
    }

    /// Adds text to the last line, and a line for each line break in it.
    fn push(&mut self, text: &str, style: Style) {
        for (i, piece) in text.split('\n').enumerate() {
            if i > 0 {
                if self.in_cell {
                    self.push_plain(" ", style);
                } else {
                    self.begin_line('\n');
                }
            }
            let mut from = 0;
            let any = self.out.options.size != MarkdownSize::Normal;
            for emoji in emoji_ranges_of(piece, any) {
                self.push_plain(&piece[from..emoji.start], style);
                let start = self.out.text.len();
                self.out.text.push_str(&piece[emoji.clone()]);
                self.span(
                    start,
                    Style {
                        emoji: true,
                        ..style
                    },
                );
                from = emoji.end;
            }
            self.push_plain(&piece[from..], style);
        }
    }

    fn push_plain(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        let start = self.out.text.len();
        if text
            .chars()
            .any(|c| c == '\t' || c == PILL || is_break(c) || c == '\0')
        {
            for c in text.chars() {
                match c {
                    '\t' => self.out.text.push_str("    "),
                    PILL | '\0' => self.out.text.push('\u{fffd}'),
                    c if is_break(c) => self.out.text.push(' '),
                    c => self.out.text.push(c),
                }
            }
        } else {
            self.out.text.push_str(text);
        }
        self.span(start, style);
    }

    /// Gives the text from `start` on its style, as part of the last line.
    fn span(&mut self, start: usize, style: Style) {
        let end = self.out.text.len();
        let Some(line) = self.out.lines.last_mut() else {
            return;
        };
        line.range.end = end;
        let whole = style.emoji || style.pill.is_some();
        match self.out.spans.last_mut() {
            // An emoji is always a span of its own.
            Some(last) if !whole && !line.spans.is_empty() && last.style == style => {
                last.range.end = end;
            }
            _ => {
                self.out.spans.push(Span {
                    range: start..end,
                    style,
                });
                line.spans.end = self.out.spans.len();
            }
        }
    }

    fn unit(&mut self, first_line: usize) {
        let lines = &self.out.lines[first_line..];
        if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
            self.out.units.push(first.range.start..last.range.end);
        }
    }
}

fn is_inline(node: &Node) -> bool {
    !matches!(
        node,
        Node::Newline
            | Node::Paragraph(_)
            | Node::Heading { .. }
            | Node::BlockQuote(_)
            | Node::CodeBlock { .. }
            | Node::Table(_)
    )
}
