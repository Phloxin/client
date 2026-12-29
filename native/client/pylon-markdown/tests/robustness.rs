mod common;

use std::time::{Duration, Instant};

use common::rendered::RENDERED;
use common::{PIECES, Random, assert_offsets};
use pylon_markdown::{
    Node, markdown_ranges, normalize_blocks, parse, parse_inline, parse_with_positions,
    parse_without_diagrams, plain_preview,
};

/// Every entry point, with what can be checked of any input.
fn exercise(source: &str) {
    let positioned = parse_with_positions(source);
    assert_eq!(positioned.lost, 0, "{source:?}");
    assert_eq!(positioned.tree, parse(source), "{source:?}");
    for range in markdown_ranges(source) {
        assert_offsets(source, &range);
    }
    parse_inline(source);
    parse_without_diagrams(source);
    normalize_blocks(source);
    plain_preview(source, 7, |_| None);
}

/// The characters the dialect's rules look for, and some that are easy to get wrong.
const MARKERS: &[char] = &[
    '*', '*', '_', '_', '~', '~', '`', '`', '>', '#', '\\', '[', ']', '(', ')', '<', '|', '-', ':',
    '"', '\'', '.', '/', '@', '!', '=', '%', ' ', ' ', ' ', '\n', '\n', '\t', '\r', '\u{c}', 'a',
    'h', '1', 'é', '\u{301}', '漢', '😀', '\u{a0}', '\u{2028}', '\u{3000}', '\u{feff}',
];

#[test]
fn five_thousand_random_strings_of_marker_characters_do_no_harm() {
    let mut random = Random::new(1);
    for n in 0..5000 {
        let length = random.below(80);
        let source: String = (0..length)
            .map(|_| {
                if n % 2 == 0 {
                    MARKERS[random.below(MARKERS.len())].to_string()
                } else {
                    random.pick(PIECES).to_owned()
                }
            })
            .collect();
        exercise(&source);
    }
}

#[test]
fn every_prefix_of_every_recorded_input_does_no_harm() {
    let more = [
        "[**bold** link](https://x.test \"title\")",
        "> **bold\n> across**",
        "> ```\n> in quote\n> ```",
        "😀e\u{301} 漢字 **粗😀体** `é`",
        ">\t\tcode",
        "```mermaid\ngraph TD\n```",
        "a\r\nb\r\n**c**",
        "> a\u{2028}> **b**",
    ];
    for source in RENDERED.iter().map(|&(source, ..)| source).chain(more) {
        for (end, _) in source.char_indices() {
            exercise(&source[..end]);
        }
        exercise(source);
    }
}

/// Text and pattern of markers that open much and close little, `size` bytes of it.
fn hostile(size: usize) -> Vec<(String, String)> {
    let repeated = [
        "**a ",
        "__a ",
        "~~a ",
        "*a **",
        "_a __",
        "*",
        "_",
        "~",
        "`",
        "`a ``",
        "``` ",
        "```a\n",
        "```a\n\n",
        "````\n```\n",
        "[",
        "]",
        "[a](",
        "[a](<",
        "[a](b \"",
        "](",
        "[](",
        "(",
        "<",
        "<a:/",
        "<@",
        "http://",
        "http://.",
        "a:",
        "word",
        "\\",
        "> ",
        ">",
        "> a\n",
        "> a\n\n",
        "**_~~`[",
        "**a *b _c ~~d ",
        "[**a](",
        "# ",
        "# a\n",
        "|",
        "a|b\n-|-\n",
        "|a|\n|-|\n",
        "|a|\n|-|\n|",
        "|a|\n|-|\n| **b ",
        "|a|\n|-|\n|x| `|` \\| ",
        "|a|\n|-|\n|   ",
        " ",
        "  \n",
        "     \n",
        "     \n\n",
        "    a\n",
        "\n",
        "\t",
        "@everyone ",
    ];
    let mut out: Vec<(String, String)> = repeated
        .iter()
        .map(|p| ((*p).to_owned(), p.repeat(size / p.len())))
        .collect();
    // Markers that only nest: each level opens inside the one before.
    for (open, close) in [
        ("**_", "_**"),
        ("*a ", " a*"),
        ("[", "](a)"),
        ("~~*", "*~~"),
        ("> ", ""),
        ("", ")"),
    ] {
        let n = size / (open.len() + close.len());
        let source = format!("{}x{}", open.repeat(n), close.repeat(n));
        out.push((format!("{open}…{close}"), source));
    }
    out.push((
        "a…a:b".to_owned(),
        format!("{}:b", "a".repeat(size.saturating_sub(2))),
    ));
    out.push((
        "`…` `…`".to_owned(),
        (1..)
            .map(|n| format!("{}a", "`".repeat(n)))
            .scan(0, |total, run| {
                *total += run.len();
                (*total <= size).then_some(run)
            })
            .collect(),
    ));
    out
}

fn depth(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            Node::Paragraph(c)
            | Node::BlockQuote(c)
            | Node::Strong(c)
            | Node::Em(c)
            | Node::Underline(c)
            | Node::Strike(c)
            | Node::Heading { content: c, .. } => 1 + depth(c),
            Node::Link(link) => 1 + depth(&link.content),
            _ => 1,
        })
        .max()
        .unwrap_or(0)
}

#[test]
fn deep_nesting_stops_at_a_limit_and_the_rest_reads_as_text() {
    for source in [
        format!("{}a", "> ".repeat(50_000)),
        format!("{}x{}", "[".repeat(5_000), "](a)".repeat(5_000)),
        format!("{}x{}", "**_".repeat(5_000), "_**".repeat(5_000)),
    ] {
        // A thread with the small stack a worker may have.
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                assert!(depth(&parse(&source)) <= 34);
                assert!(depth(&parse_inline(&source)) <= 34);
                markdown_ranges(&source);
                plain_preview(&source, 120, |_| None);
            })
            .expect("a thread")
            .join()
            .expect("no overflow");
    }
}

type Call = (&'static str, fn(&str));

/// Each entry point's longest time over `inputs`, and which input took it.
fn slowest(inputs: &[(String, String)], rounds: usize) -> Vec<(&'static str, Duration, &str)> {
    let calls: [Call; 3] = [
        ("parse", |s| drop(parse(s))),
        ("markdown_ranges", |s| drop(markdown_ranges(s))),
        ("plain_preview", |s| drop(plain_preview(s, 120, |_| None))),
    ];
    calls
        .into_iter()
        .map(|(name, call)| {
            let (time, input) = inputs
                .iter()
                .map(|(label, source)| {
                    let time = (0..rounds)
                        .map(|_| {
                            let start = Instant::now();
                            call(source);
                            start.elapsed()
                        })
                        .min()
                        .unwrap_or_default();
                    (time, label.as_str())
                })
                .max()
                .unwrap_or_default();
            (name, time, input)
        })
        .collect()
}

#[test]
fn ten_kilobytes_of_nested_and_unclosed_markers_parse_quickly() {
    // The target is a few milliseconds in a release build; the bound here is loose so that a busy machine
    // or a debug build cannot fail it. Run with `--release --nocapture` to read the figures.
    for (name, time, input) in slowest(&hostile(10 * 1024), 5) {
        println!("10 KB, slowest {name}: {time:?} on {input:?}");
        assert!(
            time < Duration::from_millis(500),
            "{name}: {time:?} on {input:?}"
        );
    }
}

#[test]
fn time_grows_with_the_length_not_with_its_square() {
    // 200 KB: a step that walks the rest of the text again from each position would take minutes.
    for (name, time, input) in slowest(&hostile(200 * 1024), 1) {
        println!("200 KB, slowest {name}: {time:?} on {input:?}");
        assert!(
            time < Duration::from_secs(10),
            "{name}: {time:?} on {input:?}"
        );
    }
}
