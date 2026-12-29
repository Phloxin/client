mod common;

use common::ranges;
use pylon_markdown::{RangeKind, markdown_ranges, parse_with_positions};

fn check(cases: &[(&str, &[&str])]) {
    for &(source, expected) in cases {
        assert_eq!(ranges(source), expected, "{source:?}");
    }
}

#[test]
fn every_kind_is_reported_with_its_syntax_characters() {
    check(&[
        (
            "**test**",
            &[
                r#"strong 0-8 "**test**""#,
                r#"marker 0-2 "**""#,
                r#"marker 6-8 "**""#,
            ],
        ),
        (
            "*em* and _em_",
            &[
                r#"em 0-4 "*em*""#,
                r#"marker 0-1 "*""#,
                r#"marker 3-4 "*""#,
                r#"em 9-13 "_em_""#,
                r#"marker 9-10 "_""#,
                r#"marker 12-13 "_""#,
            ],
        ),
        (
            "__u__",
            &[
                r#"u 0-5 "__u__""#,
                r#"marker 0-2 "__""#,
                r#"marker 3-5 "__""#,
            ],
        ),
        (
            "~~del~~",
            &[
                r#"del 0-7 "~~del~~""#,
                r#"marker 0-2 "~~""#,
                r#"marker 5-7 "~~""#,
            ],
        ),
        (
            "`code`",
            &[
                r#"inlineCode 0-6 "`code`""#,
                r#"marker 0-1 "`""#,
                r#"marker 5-6 "`""#,
            ],
        ),
        (
            "``a ` b``",
            &[
                r#"inlineCode 0-9 "``a ` b``""#,
                r#"marker 0-2 "``""#,
                r#"marker 7-9 "``""#,
            ],
        ),
        (
            "[text](https://example.com)",
            &[
                r#"link 0-27 "[text](https://example.com)""#,
                r#"marker 0-1 "[""#,
                r#"marker 5-27 "](https://example.com)""#,
            ],
        ),
        ("# h1", &[r##"heading 0-4 "# h1""##, r##"marker 0-1 "#""##]),
        (
            "> quote",
            &[r#"blockQuote 0-7 "> quote""#, r#"marker 0-1 ">""#],
        ),
        (
            "```js\nconst a = 1\n```",
            &[
                r#"codeBlock 0-21 "```js\nconst a = 1\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 3-5 "js""#,
                r#"marker 18-21 "```""#,
            ],
        ),
        // Indentation makes a code block too; it has no syntax characters to dim.
        (
            "    indented code",
            &[r#"codeBlock 0-17 "    indented code""#],
        ),
        ("\\*a\\*", &[r#"marker 0-1 "\\""#, r#"marker 3-4 "\\""#]),
    ]);
}

#[test]
fn nested_constructs_each_get_their_own_range_and_markers() {
    check(&[
        (
            "**a *b* c**",
            &[
                r#"strong 0-11 "**a *b* c**""#,
                r#"marker 0-2 "**""#,
                r#"em 4-7 "*b*""#,
                r#"marker 4-5 "*""#,
                r#"marker 6-7 "*""#,
                r#"marker 9-11 "**""#,
            ],
        ),
        (
            "__**x**__",
            &[
                r#"u 0-9 "__**x**__""#,
                r#"marker 0-2 "__""#,
                r#"strong 2-7 "**x**""#,
                r#"marker 2-4 "**""#,
                r#"marker 5-7 "**""#,
                r#"marker 7-9 "__""#,
            ],
        ),
        (
            "~~**x**~~",
            &[
                r#"del 0-9 "~~**x**~~""#,
                r#"marker 0-2 "~~""#,
                r#"strong 2-7 "**x**""#,
                r#"marker 2-4 "**""#,
                r#"marker 5-7 "**""#,
                r#"marker 7-9 "~~""#,
            ],
        ),
        // As it renders: italic around bold.
        (
            "***both***",
            &[
                r#"em 0-10 "***both***""#,
                r#"marker 0-1 "*""#,
                r#"strong 1-9 "**both**""#,
                r#"marker 1-3 "**""#,
                r#"marker 7-9 "**""#,
                r#"marker 9-10 "*""#,
            ],
        ),
    ]);
}

#[test]
fn unclosed_or_malformed_constructs_get_no_style_at_all() {
    for source in [
        "**a",
        "`a",
        "```\nnever closes",
        "* a *",
        "~~a",
        "__a",
        "_a b",
        "[a](",
        "snake_case_word",
        "mail <a@b.c>",
        "text\n#### four hashes after text",
        "1. list\n2. items",
        "---",
    ] {
        assert_eq!(ranges(source), [""; 0], "{source:?}");
    }
}

#[test]
fn markdown_inside_inline_code_or_a_fence_is_not_styled() {
    check(&[
        (
            "`**a** _b_`",
            &[
                r#"inlineCode 0-11 "`**a** _b_`""#,
                r#"marker 0-1 "`""#,
                r#"marker 10-11 "`""#,
            ],
        ),
        (
            "```\n**not bold**\n```",
            &[
                r#"codeBlock 0-20 "```\n**not bold**\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 17-20 "```""#,
            ],
        ),
        (
            "```\n# not heading\n> not quote\n```",
            &[
                r#"codeBlock 0-33 "```\n# not heading\n> not quote\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 30-33 "```""#,
            ],
        ),
    ]);
}

#[test]
fn an_escaping_backslash_is_a_marker_and_the_escaped_character_stays_plain() {
    check(&[
        (
            "**\\*\\***",
            &[
                r#"strong 0-8 "**\\*\\***""#,
                r#"marker 0-2 "**""#,
                r#"marker 2-3 "\\""#,
                r#"marker 4-5 "\\""#,
                r#"marker 6-8 "**""#,
            ],
        ),
        ("\\# not heading", &[r#"marker 0-1 "\\""#]),
        ("\\> not quote", &[r#"marker 0-1 "\\""#]),
    ]);
}

#[test]
fn links_with_a_title_bare_addresses_autolinks_and_links_inside_bold() {
    check(&[
        (
            "[**bold** link](https://x.test \"title\")",
            &[
                r#"link 0-39 "[**bold** link](https://x.test \"title\")""#,
                r#"marker 0-1 "[""#,
                r#"strong 1-9 "**bold**""#,
                r#"marker 1-3 "**""#,
                r#"marker 7-9 "**""#,
                r#"marker 14-39 "](https://x.test \"title\")""#,
            ],
        ),
        // The trailing full stop is not part of the address, as it renders.
        (
            "see https://example.com/path?q=1.",
            &[r#"link 4-32 "https://example.com/path?q=1""#],
        ),
        (
            "<https://example.com>",
            &[
                r#"link 0-21 "<https://example.com>""#,
                r#"marker 0-1 "<""#,
                r#"marker 20-21 ">""#,
            ],
        ),
        (
            "**<https://a.b>**",
            &[
                r#"strong 0-17 "**<https://a.b>**""#,
                r#"marker 0-2 "**""#,
                r#"link 2-15 "<https://a.b>""#,
                r#"marker 2-3 "<""#,
                r#"marker 14-15 ">""#,
                r#"marker 15-17 "**""#,
            ],
        ),
        // The same text and address: the markers are found by position, not by search.
        (
            "[a](a)",
            &[
                r#"link 0-6 "[a](a)""#,
                r#"marker 0-1 "[""#,
                r#"marker 2-6 "](a)""#,
            ],
        ),
        // There are no images; the "!" stays text and the rest is a link.
        (
            "![img](http://a.b/c.png)",
            &[
                r#"link 1-24 "[img](http://a.b/c.png)""#,
                r#"marker 1-2 "[""#,
                r#"marker 5-24 "](http://a.b/c.png)""#,
            ],
        ),
    ]);
}

#[test]
fn headings_of_one_to_four_hashes_after_text_and_with_closing_hashes() {
    check(&[
        (
            "## h2\ntext",
            &[r###"heading 0-5 "## h2""###, r###"marker 0-2 "##""###],
        ),
        (
            "### h3",
            &[r####"heading 0-6 "### h3""####, r####"marker 0-3 "###""####],
        ),
        // Four hashes on their own are a heading (it renders at the third size).
        (
            "#### h4",
            &[
                r#####"heading 0-7 "#### h4""#####,
                r#####"marker 0-4 "####""#####,
            ],
        ),
        (
            "text\n# heading after text",
            &[
                r##"heading 5-25 "# heading after text""##,
                r##"marker 5-6 "#""##,
            ],
        ),
        (
            "#nospace",
            &[r##"heading 0-8 "#nospace""##, r##"marker 0-1 "#""##],
        ),
        (
            "# trailing #",
            &[
                r##"heading 0-12 "# trailing #""##,
                r##"marker 0-1 "#""##,
                r##"marker 11-12 "#""##,
            ],
        ),
        (
            "  # indented",
            &[r##"heading 0-12 "  # indented""##, r##"marker 2-3 "#""##],
        ),
    ]);
}

#[test]
fn quotes_of_several_lines_after_text_across_a_blank_line_nested_and_with_a_heading() {
    check(&[
        (
            "> line one\n> line two",
            &[
                r#"blockQuote 0-21 "> line one\n> line two""#,
                r#"marker 0-1 ">""#,
                r#"marker 11-12 ">""#,
            ],
        ),
        (
            "text\n> quote after text",
            &[
                r#"blockQuote 5-23 "> quote after text""#,
                r#"marker 5-6 ">""#,
            ],
        ),
        // One quote holding two paragraphs, as it renders.
        (
            "> a\n\n> b",
            &[
                r#"blockQuote 0-8 "> a\n\n> b""#,
                r#"marker 0-1 ">""#,
                r#"marker 5-6 ">""#,
            ],
        ),
        (
            "> > nested",
            &[
                r#"blockQuote 0-10 "> > nested""#,
                r#"marker 0-1 ">""#,
                r#"blockQuote 2-10 "> nested""#,
                r#"marker 2-3 ">""#,
            ],
        ),
        (
            "> # quoted heading",
            &[
                r##"blockQuote 0-18 "> # quoted heading""##,
                r#"marker 0-1 ">""#,
                r##"heading 2-18 "# quoted heading""##,
                r##"marker 2-3 "#""##,
            ],
        ),
    ]);
}

#[test]
fn a_construct_spanning_quote_lines_leaves_out_the_next_line_s_quote_prefix() {
    check(&[
        (
            "> **bold\n> across**",
            &[
                r#"blockQuote 0-19 "> **bold\n> across**""#,
                r#"marker 0-1 ">""#,
                r#"strong 2-8 "**bold""#,
                r#"marker 2-4 "**""#,
                r#"marker 9-10 ">""#,
                r#"strong 11-19 "across**""#,
                r#"marker 17-19 "**""#,
            ],
        ),
        (
            "> `a\n> b`",
            &[
                r#"blockQuote 0-9 "> `a\n> b`""#,
                r#"marker 0-1 ">""#,
                r#"inlineCode 2-4 "`a""#,
                r#"marker 2-3 "`""#,
                r#"marker 5-6 ">""#,
                r#"inlineCode 7-9 "b`""#,
                r#"marker 8-9 "`""#,
            ],
        ),
        (
            "> ```\n> in quote\n> ```",
            &[
                r#"blockQuote 0-22 "> ```\n> in quote\n> ```""#,
                r#"marker 0-1 ">""#,
                r#"codeBlock 2-5 "```""#,
                r#"marker 2-5 "```""#,
                r#"marker 6-7 ">""#,
                r#"codeBlock 8-16 "in quote""#,
                r#"marker 17-18 ">""#,
                r#"codeBlock 19-22 "```""#,
                r#"marker 19-22 "```""#,
            ],
        ),
    ]);
}

#[test]
fn fences_after_text_with_blank_lines_in_a_row_closing_on_the_code_line_and_of_tildes() {
    check(&[
        (
            "```\ncode\n```",
            &[
                r#"codeBlock 0-12 "```\ncode\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 9-12 "```""#,
            ],
        ),
        (
            "text\n```\nfence after text\n```",
            &[
                r#"codeBlock 5-29 "```\nfence after text\n```""#,
                r#"marker 5-8 "```""#,
                r#"marker 26-29 "```""#,
            ],
        ),
        (
            "```\na\n\nb\n```",
            &[
                r#"codeBlock 0-12 "```\na\n\nb\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 9-12 "```""#,
            ],
        ),
        (
            "```\none\n```\n```\ntwo\n```",
            &[
                r#"codeBlock 0-11 "```\none\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 8-11 "```""#,
                r#"codeBlock 12-23 "```\ntwo\n```""#,
                r#"marker 12-15 "```""#,
                r#"marker 20-23 "```""#,
            ],
        ),
        (
            "```\nx```",
            &[
                r#"codeBlock 0-8 "```\nx```""#,
                r#"marker 0-3 "```""#,
                r#"marker 5-8 "```""#,
            ],
        ),
        (
            "~~~\ntilde\n~~~",
            &[
                r#"codeBlock 0-13 "~~~\ntilde\n~~~""#,
                r#"marker 0-3 "~~~""#,
                r#"marker 10-13 "~~~""#,
            ],
        ),
        (
            "```mermaid\ngraph TD\n```",
            &[
                r#"codeBlock 0-23 "```mermaid\ngraph TD\n```""#,
                r#"marker 0-3 "```""#,
                r#"marker 3-10 "mermaid""#,
                r#"marker 20-23 "```""#,
            ],
        ),
    ]);
}

#[test]
fn positions_come_back_through_carriage_returns_tabs_and_form_feeds() {
    check(&[
        (
            "a\r\nb\r\n**c**",
            &[
                r#"strong 6-11 "**c**""#,
                r#"marker 6-8 "**""#,
                r#"marker 9-11 "**""#,
            ],
        ),
        (
            "a\r**b**",
            &[
                r#"strong 2-7 "**b**""#,
                r#"marker 2-4 "**""#,
                r#"marker 5-7 "**""#,
            ],
        ),
        (
            "# head\r\n> quote\r\n",
            &[
                r##"heading 0-6 "# head""##,
                r##"marker 0-1 "#""##,
                r#"blockQuote 8-15 "> quote""#,
                r#"marker 8-9 ">""#,
            ],
        ),
        // A tab is four spaces to the parser, one character in the source.
        (
            "a\t**b**",
            &[
                r#"strong 2-7 "**b**""#,
                r#"marker 2-4 "**""#,
                r#"marker 5-7 "**""#,
            ],
        ),
        (
            "**a\tb**",
            &[
                r#"strong 0-7 "**a\tb**""#,
                r#"marker 0-2 "**""#,
                r#"marker 5-7 "**""#,
            ],
        ),
        // The quote strips one of the tab's four spaces; the tab stays outside the bold.
        (
            ">\t**x**",
            &[
                r#"blockQuote 0-7 ">\t**x**""#,
                r#"marker 0-1 ">""#,
                r#"strong 2-7 "**x**""#,
                r#"marker 2-4 "**""#,
                r#"marker 5-7 "**""#,
            ],
        ),
        // A leading tab is an indent of four: a code block, as it renders.
        ("\t**tab**", &[r#"codeBlock 0-8 "\t**tab**""#]),
        // The quote takes one of the first tab's spaces; the code block that starts inside that tab's
        // spaces starts with the whole tab.
        (
            ">\t\tcode",
            &[
                r#"blockQuote 0-7 ">\t\tcode""#,
                r#"marker 0-1 ">""#,
                r#"codeBlock 1-7 "\t\tcode""#,
            ],
        ),
        // The parser drops form feeds; one inside a range stays inside it.
        (
            "a\u{c}b **c**",
            &[
                r#"strong 4-9 "**c**""#,
                r#"marker 4-6 "**""#,
                r#"marker 7-9 "**""#,
            ],
        ),
        (
            "**a\u{c}b**",
            &[
                r#"strong 0-7 "**a\fb**""#,
                r#"marker 0-2 "**""#,
                r#"marker 5-7 "**""#,
            ],
        ),
        (
            "\u{c}**x**",
            &[
                r#"strong 1-6 "**x**""#,
                r#"marker 1-3 "**""#,
                r#"marker 4-6 "**""#,
            ],
        ),
    ]);
}

#[test]
fn utf16_offsets_count_code_units_after_emoji_and_other_astral_characters() {
    check(&[
        (
            "😀 **x**",
            &[
                r#"strong 3-8 "**x**""#,
                r#"marker 3-5 "**""#,
                r#"marker 6-8 "**""#,
            ],
        ),
        (
            "👨‍👩‍👧 `c`",
            &[
                r#"inlineCode 9-12 "`c`""#,
                r#"marker 9-10 "`""#,
                r#"marker 11-12 "`""#,
            ],
        ),
        (
            "𝒳 [l](http://a.b)",
            &[
                r#"link 3-18 "[l](http://a.b)""#,
                r#"marker 3-4 "[""#,
                r#"marker 5-18 "](http://a.b)""#,
            ],
        ),
    ]);
}

#[test]
fn mention_tokens_and_everyone_inside_bold_code_and_quotes_are_not_styled_themselves() {
    check(&[
        (
            "**<@123> and @everyone**",
            &[
                r#"strong 0-24 "**<@123> and @everyone**""#,
                r#"marker 0-2 "**""#,
                r#"marker 22-24 "**""#,
            ],
        ),
        (
            "`<@123> @everyone`",
            &[
                r#"inlineCode 0-18 "`<@123> @everyone`""#,
                r#"marker 0-1 "`""#,
                r#"marker 17-18 "`""#,
            ],
        ),
        (
            "> <@123> said @everyone",
            &[
                r#"blockQuote 0-23 "> <@123> said @everyone""#,
                r#"marker 0-1 ">""#,
            ],
        ),
        (
            "**@everyone**",
            &[
                r#"strong 0-13 "**@everyone**""#,
                r#"marker 0-2 "**""#,
                r#"marker 11-13 "**""#,
            ],
        ),
    ]);
}

#[test]
fn tables_are_not_styled_and_what_follows_a_table_is() {
    check(&[
        (
            "| a | b |\n| - | - |\n| 1 | **2** |\n\nafter **table**",
            &[
                r#"strong 41-50 "**table**""#,
                r#"marker 41-43 "**""#,
                r#"marker 48-50 "**""#,
            ],
        ),
        (
            "a | b\n- | -\n1 | **2**\nafter **x**",
            &[
                r#"strong 28-33 "**x**""#,
                r#"marker 28-30 "**""#,
                r#"marker 31-33 "**""#,
            ],
        ),
    ]);
}

#[test]
fn empty_blank_a_50_000_character_line_and_2_000_lines() {
    assert_eq!(markdown_ranges(""), []);
    assert_eq!(markdown_ranges(" "), []);
    assert_eq!(markdown_ranges(" \n\t\n\n  "), []);

    let long = format!("{}**end**", "word ".repeat(10_000));
    assert_eq!(long.len(), 50_007);
    assert_eq!(
        ranges(&long),
        [
            r#"strong 50000-50007 "**end**""#,
            r#"marker 50000-50002 "**""#,
            r#"marker 50005-50007 "**""#,
        ]
    );

    let lines: Vec<String> = (0..2000).map(|i| format!("line {i} **b**")).collect();
    let source = lines.join("\n");
    let strong: Vec<_> = markdown_ranges(&source)
        .into_iter()
        .filter(|r| r.kind == RangeKind::Strong)
        .collect();
    assert_eq!(strong.len(), 2000);
    let last = source.rfind("**b**").unwrap();
    let end = strong.last().unwrap();
    assert_eq!(end.bytes, last..last + 5);
    assert_eq!(end.utf16, last..last + 5);
    assert_eq!(parse_with_positions(&source).lost, 0);
}

#[test]
fn text_outside_ascii_gets_both_offsets_on_character_boundaries() {
    // An emoji of two UTF-16 units, a letter with a combining accent, and CJK.
    let source = "😀e\u{301} 漢字 **粗😀体** `é`";
    let found: Vec<_> = markdown_ranges(source)
        .into_iter()
        .map(|r| (r.kind, r.bytes, r.utf16))
        .collect();
    assert_eq!(
        found,
        [
            (RangeKind::Strong, 15..29, 8..16),
            (RangeKind::Marker, 15..17, 8..10),
            (RangeKind::Marker, 27..29, 14..16),
            (RangeKind::InlineCode, 30..34, 17..20),
            (RangeKind::Marker, 30..31, 17..18),
            (RangeKind::Marker, 33..34, 19..20),
        ]
    );
    assert_eq!(&source[15..29], "**粗😀体**");
    assert_eq!(ranges(source).len(), 6);
}
