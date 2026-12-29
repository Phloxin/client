mod common;

use std::collections::BTreeSet;

use common::{generated, kind_name};
use pylon_markdown::{
    Offsets, RangeKind, markdown_ranges, normalize_blocks, parse, parse_with_positions,
};

const SEED: u32 = 20_261_130;

fn inputs() -> Vec<String> {
    generated(3000, SEED)
}

#[test]
fn generated_inputs_parse_to_the_same_tree_with_positions_and_without() {
    for source in inputs() {
        assert_eq!(
            parse_with_positions(&source).tree,
            parse(&source),
            "{source:?}"
        );
        // Normalizing only adds lines, so doing it again adds none that change the parse.
        assert_eq!(
            parse(&normalize_blocks(&source)),
            parse(&source),
            "{source:?}"
        );
    }
}

/// What the syntax characters of each kind look like, given the construct's source (its stretches
/// joined) and its markers'. Judged on what the parser reads: it drops form feeds, so one can sit inside
/// any range.
fn assert_shape(kind: RangeKind, source: &str, marks: &[&str], message: &str) {
    let text = source.replace('\u{c}', "");
    let marks: Vec<String> = marks.iter().map(|m| m.replace('\u{c}', "")).collect();
    let open = marks.first().cloned().unwrap_or_default();
    let close = marks.last().cloned().unwrap_or_default();
    let all = |s: &str, c: char| !s.is_empty() && s.chars().all(|x| x == c);
    let paired = match kind {
        RangeKind::Strong => Some("**"),
        RangeKind::Underline => Some("__"),
        RangeKind::Strike => Some("~~"),
        _ => None,
    };
    if let Some(paired) = paired {
        assert_eq!(marks, [paired, paired], "{message}");
    } else if kind == RangeKind::Em {
        assert!(
            marks.len() == 2 && open == close && (open == "*" || open == "_"),
            "{message}"
        );
    } else if kind == RangeKind::InlineCode {
        assert!(
            marks.len() == 2 && open == close && all(&open, '`'),
            "{message}"
        );
    } else if kind == RangeKind::Link {
        if marks.is_empty() {
            let rest = text
                .strip_prefix("http://")
                .or_else(|| text.strip_prefix("https://"));
            assert!(
                rest.is_some_and(|r| !r.is_empty() && !r.contains(char::is_whitespace)),
                "{message}"
            );
        } else if open == "<" {
            assert_eq!(marks, ["<", ">"], "{message}");
        } else {
            assert!(
                open == "[" && close.starts_with("](") && close.ends_with(')'),
                "{message}"
            );
        }
    } else if kind == RangeKind::Heading {
        assert!(
            !text.contains('\n') && all(&open, '#') && open.len() <= 6,
            "{message}"
        );
        assert!(text.trim_start().starts_with(&open), "{message}");
        if marks.len() > 1 {
            assert!(all(&close, '#'), "{message}");
        }
    } else if kind == RangeKind::BlockQuote {
        assert!(
            !marks.is_empty() && marks.iter().all(|m| m == ">"),
            "{message}"
        );
        assert!(text.trim_start().starts_with('>'), "{message}");
    } else if kind == RangeKind::CodeBlock {
        if marks.is_empty() {
            // An indent of at least four, a tab counting four.
            let indent: usize = text
                .chars()
                .take_while(|&c| c == ' ' || c == '\t')
                .map(|c| if c == '\t' { 4 } else { 1 })
                .sum();
            assert!(indent >= 4, "{message}");
        } else {
            assert!(
                open.len() >= 3 && (all(&open, '`') || all(&open, '~')),
                "{message}"
            );
            assert_eq!(close, open, "{message}");
        }
    } else {
        panic!("unknown kind: {message}");
    }
    // The construct starts with its first marker (after a block's indent) and, where it has a closing
    // one, ends with it. A quote's markers start lines.
    if !marks.is_empty() {
        assert!(text.trim_start().starts_with(&open), "{message}");
    }
    if marks.len() > 1 && kind != RangeKind::BlockQuote {
        assert!(text.trim_end().ends_with(&close), "{message}");
    }
}

#[test]
fn generated_inputs_keep_ranges_in_bounds_and_markers_inside_their_construct_and_shaped_like_it() {
    let mut styled = 0;
    for source in inputs() {
        let message = format!("{source:?}");
        let positioned = parse_with_positions(&source);
        assert_eq!(positioned.lost, 0, "{message}");
        let mut total = 0;
        for construct in &positioned.constructs {
            let all: Vec<&Offsets> = construct.pieces.iter().chain(&construct.markers).collect();
            total += all.len();
            for at in &all {
                assert!(
                    at.bytes.start < at.bytes.end && source.get(at.bytes.clone()).is_some(),
                    "{message}"
                );
                assert_eq!(
                    source[..at.bytes.end].encode_utf16().count(),
                    at.utf16.end,
                    "{message}"
                );
            }
            let marks: Vec<&str> = construct
                .markers
                .iter()
                .map(|at| &source[at.bytes.clone()])
                .collect();
            let Some(kind) = construct.kind else {
                // An escape: its backslash alone.
                assert!(construct.pieces.is_empty(), "{message}");
                assert_eq!(marks, ["\\"], "{message}");
                continue;
            };
            styled += 1;
            for marker in &construct.markers {
                assert!(
                    construct.pieces.iter().any(|piece| {
                        piece.bytes.start <= marker.bytes.start
                            && marker.bytes.end <= piece.bytes.end
                    }),
                    "marker {marker:?} outside its {}: {message}",
                    kind_name(kind)
                );
            }
            let text: String = construct
                .pieces
                .iter()
                .map(|at| &source[at.bytes.clone()])
                .collect();
            assert_shape(
                kind,
                &text,
                &marks,
                &format!("{}: {message}", kind_name(kind)),
            );
        }
        assert_eq!(markdown_ranges(&source).len(), total, "{message}");
    }
    // The inputs reach the constructs at all.
    assert!(
        styled > 3000,
        "only {styled} constructs in the generated inputs"
    );
}

#[test]
fn generated_inputs_reach_every_kind() {
    let seen: BTreeSet<&str> = inputs()
        .iter()
        .flat_map(|source| markdown_ranges(source))
        .map(|range| kind_name(range.kind))
        .collect();
    assert_eq!(
        Vec::from_iter(seen),
        [
            "blockQuote",
            "codeBlock",
            "del",
            "em",
            "heading",
            "inlineCode",
            "link",
            "marker",
            "strong",
            "u"
        ]
    );
}
