//! Where the styled constructs and their syntax characters are in the source, for styling a message while
//! it is typed. The same rules as for a sent message run over the same text.

use std::ops::Range;

use crate::parser::{Parser, Tracker};
use crate::position::{Map, Root};
use crate::tree::Node;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RangeKind {
    Strong,
    Em,
    Underline,
    Strike,
    InlineCode,
    Link,
    Heading,
    BlockQuote,
    CodeBlock,
    /// The syntax characters inside the others.
    Marker,
}

/// One stretch of the source, in both kinds of offset. Both ends fall on character boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offsets {
    /// UTF-8 byte offsets.
    pub bytes: Range<usize>,
    /// UTF-16 code unit offsets.
    pub utf16: Range<usize>,
}

/// One construct: its own stretches (several where quote prefixes interrupt it) and those of its syntax
/// characters. `kind` is `None` for an escaped character, which has only its backslash as a marker and no
/// stretch of its own. Never [`RangeKind::Marker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Construct {
    pub kind: Option<RangeKind>,
    pub pieces: Vec<Offsets>,
    pub markers: Vec<Offsets>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Positioned {
    /// The same tree as [`crate::parse`] gives.
    pub tree: Vec<Node>,
    /// Inner constructs come before the ones around them. Tables are not styled.
    pub constructs: Vec<Construct>,
    /// Texts whose place could not be found, inside which nothing is reported. Always 0.
    pub lost: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledRange {
    pub kind: RangeKind,
    pub bytes: Range<usize>,
    pub utf16: Range<usize>,
}

/// For every byte offset of `source` that is a character boundary, the UTF-16 offset.
fn utf16_offsets(source: &str) -> Vec<usize> {
    let mut out = vec![0; source.len() + 1];
    let mut units = 0;
    for (i, c) in source.char_indices() {
        out[i] = units;
        units += c.len_utf16();
    }
    out[source.len()] = units;
    out
}

/// The parse of a message with the place of every construct.
pub fn parse_with_positions(source: &str) -> Positioned {
    let root = Root::new(source);
    let map = Map::whole(root.text.len());
    let mut parser = Parser::new(Some(Tracker::new(&root)));
    let tree = parser.blocks(&root.text, Some(&map));
    let Some(tracker) = parser.tracker else {
        return Positioned {
            tree,
            constructs: Vec::new(),
            lost: 1,
        };
    };

    let utf16 = utf16_offsets(source);
    let back = |ranges: &[Range<usize>]| -> Vec<Offsets> {
        ranges
            .iter()
            .filter_map(|range| root.to_source(range))
            .map(|bytes| Offsets {
                utf16: utf16[bytes.start]..utf16[bytes.end],
                bytes,
            })
            .collect()
    };
    let constructs = tracker
        .noted
        .iter()
        .map(|noted| Construct {
            kind: noted.kind,
            pieces: back(&noted.pieces),
            markers: back(&noted.markers),
        })
        .filter(|c| !c.pieces.is_empty() || !c.markers.is_empty())
        .collect();
    Positioned {
        tree,
        constructs,
        lost: tracker.lost,
    }
}

/// Every styled stretch and every run of syntax characters of `source`, sorted by where it starts, the
/// longer first of two that start together.
pub fn markdown_ranges(source: &str) -> Vec<StyledRange> {
    let mut ranges = Vec::new();
    for construct in parse_with_positions(source).constructs {
        if let Some(kind) = construct.kind {
            ranges.extend(construct.pieces.into_iter().map(|at| styled(kind, at)));
        }
        ranges.extend(
            construct
                .markers
                .into_iter()
                .map(|at| styled(RangeKind::Marker, at)),
        );
    }
    ranges.sort_by(|a, b| {
        a.bytes
            .start
            .cmp(&b.bytes.start)
            .then(b.bytes.end.cmp(&a.bytes.end))
    });
    ranges
}

fn styled(kind: RangeKind, at: Offsets) -> StyledRange {
    StyledRange {
        kind,
        bytes: at.bytes,
        utf16: at.utf16,
    }
}
