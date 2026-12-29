//! Behaviour of the dialect at its edges. Where an answer looks odd, it is what the message has always
//! looked like.

mod common;

use common::{ranges, show};
use pylon_markdown::{parse, parse_inline, sanitize_url};

#[test]
fn a_marker_at_the_start_of_italic_content_counts_in_pairs_from_there() {
    assert_eq!(show(&parse("****")), r#"[paragraph[em["*" "*"]]]"#);
    assert_eq!(show(&parse("____")), r#"[paragraph[em["_" "_"]]]"#);
    assert_eq!(show(&parse("**a*")), r#"[paragraph["*" em["a"]]]"#);
    assert_eq!(show(&parse("___")), r#"[paragraph["_" "_" "_"]]"#);
    assert_eq!(show(&parse("_____")), r#"[paragraph[u["_"]]]"#);
}

#[test]
fn a_link_to_a_script_or_data_keeps_its_text_and_has_no_target() {
    for source in [
        "[x](javascript:alert)",
        "[x](JavaScript%3Aalert)",
        "[x](vbscript:a)",
        "[x](%zz)",
    ] {
        assert_eq!(
            show(&parse_inline(source)),
            r#"[link{target=null title=undefined}["x"]]"#,
            "{source:?}"
        );
    }
    assert_eq!(
        show(&parse_inline("<data:/x>")),
        r#"[link{target=null}["data:/x"]]"#
    );
    assert_eq!(
        sanitize_url("https://a.b/%C3%A9"),
        Some("https://a.b/%C3%A9")
    );
    // A byte that is not valid UTF-8 on its own.
    assert_eq!(sanitize_url("https://a.b/%A9"), None);
}

#[test]
fn an_escaped_character_outside_the_basic_plane_stays_whole() {
    assert_eq!(show(&parse_inline("\\😀a")), r#"["😀" "a"]"#);
    assert_eq!(ranges("\\😀"), [r#"marker 0-1 "\\""#]);
}

#[test]
fn a_line_separator_inside_a_quote_keeps_the_positions_exact() {
    assert_eq!(
        ranges("> a\u{2028}> **b**"),
        [
            "blockQuote 0-11 \"> a\u{2028}> **b**\"",
            r#"marker 0-1 ">""#,
            r#"marker 4-5 ">""#,
            r#"strong 6-11 "**b**""#,
            r#"marker 6-8 "**""#,
            r#"marker 9-11 "**""#,
        ]
    );
}
