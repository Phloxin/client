//! Tables: how a row is split into cells.

mod common;

use common::{ranges, show};
use pylon_markdown::{
    Align, Node, Table, markdown_ranges, parse, parse_with_positions, plain_preview,
};

/// The one table of `source`.
fn table(source: &str) -> Table {
    let tree = parse(source);
    let tables: Vec<&Table> = tree
        .iter()
        .filter_map(|node| match node {
            Node::Table(table) => Some(table),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "{source:?} gives {}", show(&tree));
    tables[0].clone()
}

/// The cells of a row, each shown as a tree.
fn row(cells: &[Vec<Node>]) -> Vec<String> {
    cells.iter().map(|cell| show(cell)).collect()
}

/// The header and the body rows.
fn rows(source: &str) -> Vec<Vec<String>> {
    let table = table(source);
    std::iter::once(&table.header)
        .chain(&table.rows)
        .map(|cells| row(cells))
        .collect()
}

#[test]
fn rows_are_split_at_pipes_with_the_outer_pipes_dropped_and_cells_trimmed() {
    let expected = [vec![r#"["a"]"#, r#"["b c"]"#], vec![r#"["1"]"#, r#"["2"]"#]];
    assert_eq!(rows("|  a  |b c|\n|---|---|\n|1|   2   |"), expected);
    assert_eq!(rows("a | b c\n--- | ---\n1 | 2"), expected);
    // A tab is four spaces.
    assert_eq!(rows("|\ta\t|\tb c\t|\n|---|---|\n|\t1\t|\t2\t|"), expected);
}

#[test]
fn a_row_may_have_fewer_or_more_cells_than_the_header() {
    let source = "| a | b |\n|---|---|\n| 1 |\n| 2 | 3 | 4 |";
    assert_eq!(
        rows(source),
        [
            vec![r#"["a"]"#, r#"["b"]"#],
            vec![r#"["1"]"#],
            vec![r#"["2"]"#, r#"["3"]"#, r#"["4"]"#],
        ]
    );
    assert_eq!(table(source).align, [None, None]);
}

#[test]
fn an_empty_cell_has_no_nodes() {
    assert_eq!(
        rows("| a | | c |\n|---|---|---|\n|| 2 ||\n|   |\n|"),
        [
            vec![r#"["a"]"#, "[]", r#"["c"]"#],
            vec!["[]", r#"["2"]"#, "[]"],
            vec!["[]"],
            vec!["[]"],
        ]
    );
    // A table with no rows under its separator has one row with one empty cell.
    assert_eq!(rows("| a |\n|---|\n"), [vec![r#"["a"]"#], vec!["[]"]]);
}

#[test]
fn inline_markdown_is_read_inside_each_cell() {
    let source =
        "| h | i | j | k |\n|-|-|-|-|\n| **bold** | [l](http://a.b) | <@123> | @everyone |";
    assert_eq!(
        rows(source)[1],
        [
            r#"[strong["bold"]]"#,
            r#"[link{target="http://a.b" title=undefined}["l"]]"#,
            r#"[mention{id="123" name="alice"}]"#,
            "[everyone]",
        ]
    );
}

#[test]
fn a_pipe_in_inline_code_or_after_a_backslash_does_not_split() {
    assert_eq!(
        rows("| `a|b` | c\\|d |\n|---|---|\n| ``|`` | \\| |").as_slice(),
        [
            vec![r#"[inlineCode"a|b"]"#, r#"["c" "|" "d"]"#],
            vec![r#"[inlineCode"|"]"#, r#"["|"]"#],
        ]
    );
}

#[test]
fn a_pipe_inside_another_construct_does_not_split_and_stays_as_written() {
    assert_eq!(
        rows("| **a | b** | [c|d](e) |\n|---|---|"),
        [
            vec![
                r#"[strong["a " "| " "b"]]"#,
                r#"[link{target="e" title=undefined}["c" "|" "d"]]"#
            ],
            vec!["[]"],
        ]
    );
    // A bare address takes the pipe that touches it.
    assert_eq!(
        rows("|http://a.b|c|\n|---|---|")[0],
        [r#"[link{target="http://a.b|c|" title=undefined}["http://a.b|c|"]]"#]
    );
}

#[test]
fn the_separator_row_sets_each_column_s_alignment() {
    let found = table("| a | b | c | d |\n|:--|:-:|--:|---|\n| 1 | 2 | 3 | 4 |");
    assert_eq!(
        found.align,
        [
            Some(Align::Left),
            Some(Align::Center),
            Some(Align::Right),
            None
        ]
    );
    let found = table("a | b\n:-: | --:\n1 | 2");
    assert_eq!(found.align, [Some(Align::Center), Some(Align::Right)]);
}

#[test]
fn a_table_directly_after_text_and_directly_before_text() {
    assert_eq!(
        show(&parse("before\n| a |\n|---|\n| 1 |\nafter")),
        r#"[paragraph["before"] table{align=[null] cells=[[["1"]]] header=[["a"]]} paragraph["after"]]"#
    );
    assert_eq!(
        show(&parse("> | a |\n> |---|\n> | 1 |")),
        r#"[blockQuote[table{align=[null] cells=[[["1"]]] header=[["a"]]}]]"#
    );
}

#[test]
fn a_line_that_looks_like_a_row_is_no_table_without_a_separator_row() {
    for source in ["| a | b |", "| a | b |\n| 1 | 2 |", "a | b\nc | d"] {
        let tree = parse(source);
        assert!(
            matches!(tree.as_slice(), [Node::Paragraph(_)]),
            "{source:?} gives {}",
            show(&tree)
        );
    }
}

#[test]
fn carriage_return_line_endings_split_the_same_but_hide_a_table_that_follows_text() {
    assert_eq!(
        rows("| a | b |\r\n|---|---|\r\n| 1 | 2 |\r\n"),
        [vec![r#"["a"]"#, r#"["b"]"#], vec![r#"["1"]"#, r#"["2"]"#],]
    );
    // The blank line that a table needs before it is only added when the separator row is seen as one,
    // and with a `\r` at its end it is not.
    let source = "text\r\n| a |\r\n|---|\r\n| 1 |";
    assert!(matches!(parse(source).as_slice(), [Node::Paragraph(_)]));
    assert_eq!(rows(&source.replace('\r', "")).len(), 2);
}

#[test]
fn nothing_inside_a_table_is_styled_and_the_preview_keeps_it_as_written() {
    let source = "| **a** | `b` |\n|---|---|\n| \\* | [c](d) |";
    assert_eq!(markdown_ranges(source), []);
    let positioned = parse_with_positions(source);
    assert_eq!(positioned.constructs, []);
    assert_eq!(positioned.lost, 0);
    assert_eq!(
        plain_preview(source, 120, |_| None),
        "| a | b | |---|---| | * | c |"
    );
    assert_eq!(
        ranges("| a |\n|---|\n| 1 |\n**x**")
            .first()
            .map(String::as_str),
        Some(r#"strong 18-23 "**x**""#)
    );
}

#[test]
fn outer_pipes_open_no_cell_under_a_separator_written_without_them() {
    let two = [vec![r#"["a"]"#, r#"["b"]"#], vec![r#"["1"]"#, r#"["2"]"#]];
    assert_eq!(rows("a | b\n--- | ---\n| 1 | 2 |"), two);
    assert_eq!(rows("| a | b |\n--- | ---\n1 | 2 |"), two);
    assert_eq!(rows("| a | b |\n--- | ---\n| 1 | 2"), two);
    // A pipe at the end of the separator row adds no column either.
    for source in [
        "a | b\n--- | --- |\n| 1 | 2 |",
        "| a | b |\n:-- | --: |\n| 1 | 2 |",
    ] {
        assert_eq!(rows(source), two, "{source:?}");
        assert_eq!(table(source).align.len(), 2, "{source:?}");
    }
    assert_eq!(
        rows("a |\n--- |\nb |"),
        [vec![r#"["a"]"#], vec![r#"["b"]"#]]
    );
    assert_eq!(table("a |\n--- |\nb |").align, [None]);
    // Only the outer ones go: an empty cell between two pipes stays.
    assert_eq!(rows("a | b\n--- | ---\n|| 2 |")[1], ["[]", r#"["2"]"#]);
}

#[test]
fn an_escaped_pipe_at_the_edge_of_a_row_is_text() {
    let cells = [r#"["|" " 1"]"#, r#"["2 " "|"]"#];
    assert_eq!(rows("a | b\n--- | ---\n\\| 1 | 2 \\|")[1], cells);
    assert_eq!(rows("\\| 1 | 2 \\|\n--- | ---")[0], cells);
    assert_eq!(rows("|a|b|\n|-|-|\n| \\| 1 | 2 \\| |")[1], cells);
}
