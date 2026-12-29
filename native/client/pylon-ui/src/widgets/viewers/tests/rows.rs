use gpui::{FontWeight, black, font, rgb};
use pylon_highlight::{Class, Language, Token, highlight};

use super::super::rows::{drawn_text, runs, wrap};

/// The rows of a text whose every letter is one wide, but for `é`, which is two.
fn wrapped(text: &str, width: f32) -> Vec<&str> {
    let rows = wrap(text, width, 1.0, |c| if c == 'é' { 2.0 } else { 1.0 });
    rows.into_iter().map(|row| &text[row]).collect()
}

#[test]
fn line_breaks_and_tabs_are_drawn_as_the_editor_that_wrote_them_shows_them() {
    assert_eq!(drawn_text("a\r\nb\rc\nd"), "a\nb\nc\nd");
    assert_eq!(drawn_text("\tx\n12\ty\n1234\tz"), "    x\n12  y\n1234    z");
}

#[test]
fn a_line_that_fits_is_one_row_and_empty_lines_are_rows() {
    assert_eq!(wrapped("abc\n\nde", 3.0), ["abc", "", "de"]);
    // A final line break ends the last line and starts none.
    assert_eq!(wrapped("abc\n", 3.0), ["abc"]);
    assert_eq!(wrapped("\n\n", 3.0), ["", ""]);
}

#[test]
fn a_long_line_breaks_after_a_space_or_where_it_is_full() {
    assert_eq!(wrapped("one two three", 8.0), ["one two ", "three"]);
    assert_eq!(wrapped("abcdefgh", 3.0), ["abc", "def", "gh"]);
    assert_eq!(wrapped("a bcdefgh", 3.0), ["a ", "bcd", "efg", "h"]);
    // Spaces hang over the edge.
    assert_eq!(wrapped("abc   def", 3.0), ["abc   ", "def"]);
    // Letters of another width count as wide as they are.
    assert_eq!(wrapped("éééa", 4.0), ["éé", "éa"]);
}

#[test]
fn rows_leave_nothing_out_and_are_never_too_long() {
    let text = "fn main() { let greeting = \"é é éééééééééé\"; }  \n\n   x".repeat(5);
    for width in 2..30 {
        let rows = wrap(&text, width as f32, 1.0, |_| 2.0);
        let mut at = 0;
        for row in &rows {
            assert!(row.start == at || row.start == at + 1 && text.as_bytes()[at] == b'\n');
            let wide: f32 = text[row.clone()]
                .trim_end_matches(' ')
                .chars()
                .map(|c| if c.is_ascii() { 1.0 } else { 2.0 })
                .sum();
            assert!(wide <= width as f32, "{:?} in {width}", &text[row.clone()]);
            at = row.end;
        }
        assert_eq!(at, text.len());
    }
}

#[test]
fn the_runs_of_a_row_cover_it_and_colour_what_reaches_into_it() {
    let token = |range, class| Token { range, class };
    let tokens = [
        token(0..4, Class::Keyword),
        token(6..12, Class::Strong),
        token(12..14, Class::Number),
    ];
    let font = font("Code");
    let row = runs(&(2..13), &tokens, &font, black());
    let lengths: Vec<_> = row.iter().map(|run| run.len).collect();
    assert_eq!(lengths, [2, 2, 6, 1]);
    assert_eq!(row[0].color, rgb(0xff7b72).into());
    assert_eq!(row[1].color, black());
    assert_eq!(row[2].font.weight, FontWeight::BOLD);
    assert_eq!(row[3].color, rgb(0x79c0ff).into());
    // Beyond the last token, before the first, and nothing at all.
    assert_eq!(runs(&(20..25), &tokens, &font, black()).len(), 1);
    assert!(runs(&(5..5), &tokens, &font, black()).is_empty());
}

#[test]
fn every_row_of_real_code_is_covered_by_its_runs() {
    let text = drawn_text(&include_str!("../geometry.rs").replace("the", "thé"));
    let tokens = highlight(Language::Rust, &text);
    for row in wrap(&text, 40.0, 1.0, |_| 1.0) {
        let covered: usize = runs(&row, &tokens, &font("Code"), black())
            .iter()
            .map(|run| run.len)
            .sum();
        assert_eq!(covered, row.len());
    }
}
