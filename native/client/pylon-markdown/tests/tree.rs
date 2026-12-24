mod common;

use common::rendered::RENDERED;
use common::show;
use pylon_markdown::{parse, parse_inline, parse_with_positions, parse_without_diagrams};

#[test]
fn a_message_parses_to_the_recorded_block_and_inline_trees() {
    for &(source, block, inline) in RENDERED {
        let tree = (!source.is_empty()).then(|| show(&parse(source)));
        assert_eq!(tree.as_deref(), block, "block tree of {source:?}");
        let tree = (!source.is_empty()).then(|| show(&parse_inline(source)));
        assert_eq!(tree.as_deref(), inline, "inline tree of {source:?}");
    }
}

#[test]
fn the_parse_with_positions_gives_the_same_tree_and_loses_no_text() {
    for &(source, ..) in RENDERED {
        let positioned = parse_with_positions(source);
        assert_eq!(positioned.tree, parse(source), "{source:?}");
        assert_eq!(positioned.lost, 0, "{source:?}");
    }
}

#[test]
fn without_diagrams_a_mermaid_fence_is_a_plain_code_block_quoted_or_not() {
    assert_eq!(
        show(&parse_without_diagrams("```mermaid\ngraph TD\n```")),
        r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"graph TD"]"#
    );
    assert_eq!(
        show(&parse_without_diagrams("```js\nx\n```")),
        r#"[codeBlock{lang="js" onImageClick=fn:openImage}"x"]"#
    );
    assert_eq!(
        show(&parse_without_diagrams("> ```mermaid\n> graph TD\n> ```")),
        r#"[blockQuote[codeBlock{lang=undefined onImageClick=fn:openImage}"graph TD"]]"#
    );
}

#[test]
fn the_crate_depends_on_nothing() {
    let manifest = include_str!("../Cargo.toml");
    let sections: Vec<&str> = manifest
        .lines()
        .filter(|line| line.starts_with('['))
        .collect();
    assert_eq!(sections, ["[package]", "[dependencies]"]);
    let after = manifest.split("[dependencies]").nth(1).unwrap_or("x");
    assert_eq!(after.trim(), "");
}
