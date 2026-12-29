#![allow(dead_code)]

use pylon_markdown::{
    Align, LinkKind, Node, RangeKind, StyledRange, markdown_ranges, parse_with_positions,
};

pub mod rendered;

fn names(id: &str) -> Option<&'static str> {
    (id == "123").then_some("alice")
}

/// A string as a JSON string literal.
pub fn json(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn optional(value: Option<&str>) -> String {
    value.map_or_else(|| "undefined".to_owned(), json)
}

fn cells(row: &[Vec<Node>]) -> String {
    let cells: Vec<String> = row.iter().map(|cell| show(cell)).collect();
    format!("[{}]", cells.join(" "))
}

/// A parse tree in one line: `type{attr=value …}content`, a text node as its JSON string.
pub fn show_node(node: &Node) -> String {
    match node {
        Node::Text(text) => json(text),
        Node::Paragraph(c) => format!("paragraph{}", show(c)),
        Node::Heading { level, content } => format!("heading{{level={level}}}{}", show(content)),
        Node::BlockQuote(c) => format!("blockQuote{}", show(c)),
        Node::CodeBlock { lang, code, fenced } => {
            let click = if *fenced {
                " onImageClick=fn:openImage"
            } else {
                ""
            };
            format!(
                "codeBlock{{lang={}{click}}}{}",
                optional(lang.as_deref()),
                json(code)
            )
        }
        Node::Table(table) => {
            let align: Vec<&str> = table
                .align
                .iter()
                .map(|a| match a {
                    None => "null",
                    Some(Align::Left) => "\"left\"",
                    Some(Align::Center) => "\"center\"",
                    Some(Align::Right) => "\"right\"",
                })
                .collect();
            let rows: Vec<String> = table.rows.iter().map(|row| cells(row)).collect();
            format!(
                "table{{align=[{}] cells=[{}] header={}}}",
                align.join(" "),
                rows.join(" "),
                cells(&table.header)
            )
        }
        Node::Newline => "newline".to_owned(),
        Node::Strong(c) => format!("strong{}", show(c)),
        Node::Em(c) => format!("em{}", show(c)),
        Node::Underline(c) => format!("u{}", show(c)),
        Node::Strike(c) => format!("del{}", show(c)),
        Node::InlineCode(code) => format!("inlineCode{}", json(code)),
        Node::Link(link) => {
            let target = link
                .target
                .as_deref()
                .map_or_else(|| "null".to_owned(), json);
            let title = match link.kind {
                LinkKind::Angle => String::new(),
                _ => format!(" title={}", optional(link.title.as_deref())),
            };
            format!("link{{target={target}{title}}}{}", show(&link.content))
        }
        Node::Br => "br".to_owned(),
        Node::Mention { id } => format!(
            "mention{{id={} name={}}}",
            json(id),
            json(names(id).unwrap_or("unknown"))
        ),
        Node::Everyone => "everyone".to_owned(),
    }
}

pub fn show(nodes: &[Node]) -> String {
    let nodes: Vec<String> = nodes.iter().map(show_node).collect();
    format!("[{}]", nodes.join(" "))
}

pub fn kind_name(kind: RangeKind) -> &'static str {
    match kind {
        RangeKind::Strong => "strong",
        RangeKind::Em => "em",
        RangeKind::Underline => "u",
        RangeKind::Strike => "del",
        RangeKind::InlineCode => "inlineCode",
        RangeKind::Link => "link",
        RangeKind::Heading => "heading",
        RangeKind::BlockQuote => "blockQuote",
        RangeKind::CodeBlock => "codeBlock",
        RangeKind::Marker => "marker",
    }
}

/// Checks that the two kinds of offset of a range name the same stretch of `source`, on character
/// boundaries.
pub fn assert_offsets(source: &str, range: &StyledRange) {
    let utf16: Vec<u16> = source.encode_utf16().collect();
    let slice = source
        .get(range.bytes.clone())
        .unwrap_or_else(|| panic!("{range:?} splits a character of {source:?}"));
    assert_eq!(
        String::from_utf16(&utf16[range.utf16.clone()])
            .ok()
            .as_deref(),
        Some(slice),
        "{source:?}"
    );
    assert_eq!(
        source[..range.bytes.start].encode_utf16().count(),
        range.utf16.start,
        "{source:?}"
    );
    assert!(range.bytes.start < range.bytes.end, "{source:?}");
}

/// The ranges as `kind from-to "source slice"` in UTF-16 offsets, in order, with the byte offsets
/// checked against them and no text lost.
pub fn ranges(source: &str) -> Vec<String> {
    assert_eq!(parse_with_positions(source).lost, 0, "{source:?}");
    markdown_ranges(source)
        .iter()
        .map(|range| {
            assert_offsets(source, range);
            format!(
                "{} {}-{} {}",
                kind_name(range.kind),
                range.utf16.start,
                range.utf16.end,
                json(&source[range.bytes.clone()])
            )
        })
        .collect()
}

/// mulberry32: the same inputs on every run.
pub struct Random(u32);

impl Random {
    pub fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let seed = self.0;
        let mut t = (seed ^ (seed >> 15)).wrapping_mul(1 | seed);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() * n as f64).floor() as usize
    }

    pub fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

pub const PIECES: &[&str] = &[
    "a",
    "b",
    "word",
    " ",
    " ",
    "  ",
    "\n",
    "\n",
    "\n\n",
    "*",
    "**",
    "_",
    "__",
    "~~",
    "~",
    "`",
    "``",
    "```",
    "~~~",
    ">",
    "> ",
    "#",
    "# ",
    "###",
    "####",
    "\\",
    "[",
    "]",
    "(",
    ")",
    "](",
    "http://a.b",
    "https://x.y/z.",
    "<",
    "<@1>",
    "<@123>",
    "@everyone",
    "|",
    "| - |",
    "-",
    ":",
    "\t",
    "\r\n",
    "\r",
    "\u{c}",
    "    ",
    "😀",
    "é",
    "!",
    ".",
    "1.",
    "\"t\"",
];

pub const LINE_STARTS: &[&str] = &[
    "", "", "> ", ">", "> > ", "# ", "## ", "```", "```js", "    ", "\t", "| ", "  ",
];

/// Random messages of those pieces: every other one a single string, the rest built line by line.
pub fn generated(count: usize, seed: u32) -> Vec<String> {
    let mut random = Random::new(seed);
    (0..count)
        .map(|n| {
            if n % 2 == 1 {
                let length = random.below(40);
                (0..length).map(|_| random.pick(PIECES)).collect()
            } else {
                let lines = 1 + random.below(8);
                let rows: Vec<String> = (0..lines)
                    .map(|_| {
                        let mut line = random.pick(LINE_STARTS).to_owned();
                        let length = random.below(8);
                        for _ in 0..length {
                            line.push_str(random.pick(PIECES));
                        }
                        line
                    })
                    .collect();
                rows.join("\n")
            }
        })
        .collect()
}
