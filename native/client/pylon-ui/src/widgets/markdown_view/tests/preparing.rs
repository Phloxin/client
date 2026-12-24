use pylon_highlight::Class;

use super::super::prepared::{Block, MAX_TABLE_COLUMNS, TextKind};
use super::super::{MarkdownOptions, MarkdownSize, PreparedMarkdown};
use super::{check, name, prepare, spans};

fn pairs(source: &str) -> Vec<(String, String)> {
    let text = prepare(source);
    check(&text);
    spans(&text)
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(text, marks)| (text.to_string(), marks.to_string()))
        .collect()
}

fn copied(source: &str) -> String {
    prepare(source).plain_text(name)
}

fn is_send<T: Send + Sync>() {}

#[test]
fn a_prepared_text_can_be_made_on_another_thread() {
    is_send::<PreparedMarkdown>();
}

#[test]
fn every_inline_style_becomes_a_span_of_its_own() {
    assert_eq!(
        pairs("a **b** *c* __d__ ~~e~~ `f` **g *h***"),
        owned(&[
            ("a ", ""),
            ("b", "bold"),
            (" ", ""),
            ("c", "italic"),
            (" ", ""),
            ("d", "underline"),
            (" ", ""),
            ("e", "strike"),
            (" ", ""),
            ("f", "code"),
            (" ", ""),
            ("g ", "bold"),
            ("h", "bold+italic"),
        ])
    );
}

#[test]
fn a_link_keeps_its_address_and_a_refused_one_is_plain_text() {
    let text = prepare("[a **b**](https://e.org) [c](javascript:x) https://f.org");
    assert_eq!(
        spans(&text),
        owned(&[
            ("a ", "link0"),
            ("b", "bold+link0"),
            (" c ", ""),
            ("https://f.org", "link1"),
        ])
    );
    let links: Vec<_> = text
        .links
        .iter()
        .map(|(address, range)| (address.as_ref(), &text.text[range.clone()]))
        .collect();
    assert_eq!(
        links,
        [("https://e.org", "a b"), ("https://f.org", "https://f.org")]
    );
}

#[test]
fn mentions_show_the_name_of_the_moment() {
    let text = prepare("<@7> <@9> @everyone");
    assert_eq!(text.names(name), ["@ann", "@unknown", "@everyone"]);
    assert_eq!(text.plain_text(name), "@ann @unknown @everyone");
    assert_eq!(
        text.plain_text(|_| Some("x\ny".into())),
        "@x y @x y @everyone"
    );
}

#[test]
fn blocks_keep_their_kind_and_their_nesting() {
    let text =
        prepare("# one\n##### five\n\npara\nsecond\n\n> quote\n>\n> > inner\n\n```\ncode\n```");
    check(&text);
    let line = |i: usize| &text.text[text.lines[i].range.clone()];
    let mut seen = Vec::new();
    fn walk(
        blocks: &[Block],
        depth: usize,
        seen: &mut Vec<(usize, String, std::ops::Range<usize>)>,
    ) {
        for block in blocks {
            match block {
                Block::Text { kind, lines } => {
                    let kind = match kind {
                        TextKind::Heading(level) => format!("h{level}"),
                        TextKind::Paragraph => "p".into(),
                        TextKind::Loose => "loose".into(),
                    };
                    seen.push((depth, kind, lines.clone()));
                }
                Block::Code { lines } => seen.push((depth, "code".into(), lines.clone())),
                Block::Quote(content) => walk(content, depth + 1, seen),
                Block::Table { .. } => unreachable!(),
            }
        }
    }
    walk(&text.blocks, 0, &mut seen);
    let seen: Vec<_> = seen
        .into_iter()
        .map(|(depth, kind, lines)| {
            let text: Vec<&str> = lines.map(line).collect();
            (depth, kind, text.join("/"))
        })
        .collect();
    let wanted = [
        (0, "h1", "one"),
        (0, "h3", "five"),
        (0, "p", "para/second"),
        (1, "p", "quote"),
        (2, "p", "inner"),
        (0, "code", "code"),
    ];
    let wanted: Vec<_> = wanted
        .iter()
        .map(|(depth, kind, text)| (*depth, kind.to_string(), text.to_string()))
        .collect();
    assert_eq!(seen, wanted);
}

#[test]
fn code_is_coloured_by_its_language_and_plain_without_one() {
    let text = prepare("```rust\nlet a = 1;\n// é\n```");
    let has = |text: &PreparedMarkdown, piece: &str, class: Class| {
        text.spans
            .iter()
            .any(|span| &text.text[span.range.clone()] == piece && span.style.class == Some(class))
    };
    assert!(has(&text, "let", Class::Keyword));
    assert!(has(&text, "1", Class::Number));
    assert!(has(&text, "// é", Class::Comment));
    for source in [
        "```\nlet a = 1;\n```",
        "```mermaid\nlet a = 1;\n```",
        "    let a = 1;\n",
    ] {
        let text = prepare(source);
        assert_eq!(spans(&text), owned(&[("let a = 1;", "")]), "{source}");
        assert!(matches!(text.blocks[0], Block::Code { .. }));
    }
}

#[test]
fn a_comment_over_several_lines_is_coloured_on_each() {
    let text = prepare("```rust\n/* a\n\nb */ c\n```");
    check(&text);
    assert_eq!(
        spans(&text),
        owned(&[("/* a", "Comment"), ("b */", "Comment"), (" c", "")])
    );
    assert_eq!(text.lines.len(), 3);
}

#[test]
fn each_emoji_is_one_span_and_the_spaces_between_are_not_part_of_it() {
    for emoji in [
        "😀",
        "👍🏽",
        "👨‍👩‍👧‍👦",
        "🇯🇵",
        "1️⃣",
        "#️⃣",
        "❤️",
        "❤️‍🔥",
        "🏴󠁧󠁢󠁥󠁮󠁧󠁿",
        "🏳️‍🌈",
        "©️",
    ] {
        assert_eq!(
            pairs(&format!("é {emoji} {emoji}{emoji} 中")),
            owned(&[
                ("é ", ""),
                (emoji, "emoji"),
                (" ", ""),
                (emoji, "emoji"),
                (emoji, "emoji"),
                (" 中", ""),
            ]),
            "{emoji}"
        );
    }
}

#[test]
fn every_emoji_of_the_picker_is_one_span() {
    for category in pylon_emoji::categories(false) {
        for emoji in category.emojis {
            let text = prepare(&format!("a {} b", emoji.emoji));
            let found: Vec<_> = text
                .spans
                .iter()
                .filter(|span| span.style.emoji)
                .map(|span| &text.text[span.range.clone()])
                .collect();
            assert_eq!(found, [emoji.emoji], "{}", emoji.name);
        }
    }
}

#[test]
fn signs_that_are_not_asked_to_be_emoji_stay_text() {
    for plain in ["12 #3 * 4", "a © b ™ c", "♥ ❤ ✈", "❤\u{fe0e}", "→ ↔"] {
        assert_eq!(pairs(plain), owned(&[(plain, "")]));
    }
    let options = MarkdownOptions {
        size: MarkdownSize::Medium,
        ..MarkdownOptions::default()
    };
    let text = PreparedMarkdown::new("❤ ✈", options);
    assert_eq!(
        spans(&text),
        owned(&[("❤", "emoji"), (" ", ""), ("✈", "emoji")])
    );
}

#[test]
fn a_table_has_a_line_for_each_cell_that_was_written() {
    let text = prepare("a | b | c\n:-- | :-: | --:\n**1** | <@7>\n1 | 2 | 3 | 4");
    check(&text);
    let Block::Table {
        columns,
        align,
        rows,
    } = &text.blocks[0]
    else {
        panic!("a table");
    };
    assert_eq!((*columns, align.len()), (4, 3));
    assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [3, 2, 4]);
    assert_eq!(text.plain_text(name), "a\tb\tc\n1\t@ann\n1\t2\t3\t4");
}

#[test]
fn a_table_of_too_many_columns_is_written_out() {
    let table = |columns: usize| {
        let row = |cell: &str| format!("|{}", format!(" {cell} |").repeat(columns));
        format!("{}\n{}\n{}", row("a"), row("---"), row("1"))
    };
    let most = prepare(&table(MAX_TABLE_COLUMNS));
    assert!(matches!(most.blocks[0], Block::Table { .. }));
    let source = table(MAX_TABLE_COLUMNS + 1);
    let over = prepare(&source);
    check(&over);
    assert!(matches!(over.blocks[0], Block::Text { .. }));
    assert_eq!(over.plain_text(name), source);
}

#[test]
fn a_copy_is_plain_text() {
    for (source, copy) in [
        ("**a** *b* __c__ ~~d~~ `e` \\*f\\*", "a b c d e *f*"),
        ("one\ntwo\n\nthree", "one\ntwo\nthree"),
        ("[text](https://e.org) https://f.org", "text https://f.org"),
        ("hi <@7>, @everyone", "hi @ann, @everyone"),
        ("# head\ntext", "head\ntext"),
        ("> a\n> b\n\nc", "a\nb\nc"),
        (
            "```js\nif (a) {\n  b\n}\n```\nafter",
            "if (a) {\n  b\n}\nafter",
        ),
        ("| a | b |\n|---|---|\n| 1 | 2 |", "a\tb\n1\t2"),
        ("😀 é 中", "😀 é 中"),
        ("", ""),
    ] {
        assert_eq!(copied(source), copy, "{source}");
    }
}

#[test]
fn a_part_of_a_copy_holds_whole_mentions_only() {
    let text = prepare("é <@7> x <@8>");
    let names = text.names(name);
    let pill = text.text.find('\u{fffc}').expect("a mention");
    assert_eq!(text.copy(0..pill, &names), "é ");
    assert_eq!(text.copy(pill..pill + 3, &names), "@ann");
    assert_eq!(
        text.copy(pill + 3..text.text.len(), &names),
        " x @Ben Pylon"
    );
}

#[test]
fn words_are_letters_spaces_or_signs_and_a_mention_is_one() {
    let text = prepare("héllo_1, <@7>x\nnext");
    let word = |at: usize| &text.text[text.word_at(at)];
    assert_eq!(word(0), "héllo_1");
    assert_eq!(word(3), "héllo_1");
    let comma = text.text.find(',').expect("a comma");
    assert_eq!(word(comma), ",");
    assert_eq!(word(comma + 1), " ");
    assert_eq!(word(comma + 2), "\u{fffc}");
    assert_eq!(word(comma + 5), "x");
    // The end of a line belongs to its last word.
    assert_eq!(word(comma + 6), "x");
    assert_eq!(word(text.text.len()), "next");
}

#[test]
fn matches_are_found_in_any_case_and_across_styles() {
    let text = prepare("Pylon **PY**lon `pylon` É é");
    let found = |query: &str| -> Vec<String> {
        text.matches(query, &text.names(name))
            .into_iter()
            .map(|range| text.text[range].to_string())
            .collect()
    };
    assert_eq!(found("pylon"), ["Pylon", "PYlon", "pylon"]);
    assert_eq!(found("é"), ["É", "é"]);
    assert_eq!(found("**"), [""; 0]);
    assert_eq!(found(""), [""; 0]);
}

#[test]
fn a_match_is_found_in_the_name_of_a_mention_and_not_in_its_id() {
    let text = prepare("7 <@7> and <@8> 8");
    assert_eq!(text.match_count("7", name), 1);
    assert_eq!(text.match_count("8", name), 1);
    // The whole mention is marked, once.
    assert_eq!(text.match_count("n", name), 3);
    let pill = text.matches("and @ben", &text.names(name));
    assert_eq!(&text.text[pill[0].clone()], "and \u{fffc}");
}

#[test]
fn a_match_does_not_reach_over_a_line() {
    assert_eq!(prepare("ab\nab").match_count("b\na", name), 0);
    assert_eq!(prepare("ab\nab").match_count("ab", name), 2);
}

#[test]
fn a_person_mentioned_many_times_is_looked_up_once() {
    let text = prepare("<@7> <@8> <@7> @everyone <@7> <@99> @everyone");
    let asked = std::cell::RefCell::new(Vec::new());
    let names = text.names(|id| {
        asked.borrow_mut().push(id.to_string());
        name(id)
    });
    assert_eq!(*asked.borrow(), ["7", "8", "99"]);
    let wanted = [
        "@ann",
        "@Ben Pylon",
        "@ann",
        "@everyone",
        "@ann",
        "@unknown",
        "@everyone",
    ];
    assert_eq!(names, wanted);
}

#[test]
fn an_inline_text_has_styled_words_and_no_blocks() {
    let inline = |source: &str| PreparedMarkdown::inline(source, MarkdownOptions::default());
    for source in [
        "# not a heading",
        "> not a quote",
        "| a | b |",
        "### a\nb",
        "| a |\n|---|\n| b |",
    ] {
        let text = inline(source);
        check(&text);
        assert_eq!(text.plain_text(name), source);
        let lines = source.lines().count();
        assert_eq!(text.lines.len(), lines, "{source:?}");
        assert!(matches!(
            &text.blocks[..],
            [Block::Text {
                kind: TextKind::Loose,
                ..
            }]
        ));
    }
    let text = inline("**b** *i* `c` [l](https://e.org) <@7> 😀");
    check(&text);
    let marks: Vec<String> = spans(&text).into_iter().map(|(_, mark)| mark).collect();
    let wanted = [
        "bold", "", "italic", "", "code", "", "link0", "", "mention0", "", "emoji",
    ];
    assert_eq!(marks, wanted);
    assert!(inline("").is_empty());
}
