use super::super::model::Granularity;
use super::super::wrap::{MAX_LINES, visible_lines};
use super::*;

/// The caret after each of a row of moves, as the text with the caret marked.
fn walk(marked: &str, columns: usize, moves: &str) -> Vec<String> {
    let mut model = model(marked);
    let grid = Grid::new(&model, columns);
    moves
        .chars()
        .map(|key| {
            match key {
                'u' => model.move_up(&grid, false),
                'd' => model.move_down(&grid, false),
                'U' => model.move_up(&grid, true),
                'D' => model.move_down(&grid, true),
                'h' => model.move_row_start(&grid, false),
                'e' => model.move_row_end(&grid, false),
                'E' => model.move_row_end(&grid, true),
                'l' => model.move_left(false),
                _ => unreachable!(),
            }
            check(&model);
            show(&model)
        })
        .collect()
}

#[test]
fn up_and_down_keep_their_column_over_shorter_rows() {
    assert_eq!(
        walk("abcdef\nab\n\nabcdef‸", 20, "uuuddd"),
        [
            "abcdef\nab\n‸\nabcdef",
            "abcdef\nab‸\n\nabcdef",
            "abcdef‸\nab\n\nabcdef",
            "abcdef\nab‸\n\nabcdef",
            "abcdef\nab\n‸\nabcdef",
            "abcdef\nab\n\nabcdef‸",
        ]
    );
    // Any other move forgets the column.
    assert_eq!(
        walk("abcdef\nab\nabcdef‸", 20, "ulu"),
        [
            "abcdef\nab‸\nabcdef",
            "abcdef\na‸b\nabcdef",
            "a‸bcdef\nab\nabcdef"
        ]
    );
}

#[test]
fn up_and_down_go_through_the_rows_of_a_wrapped_line() {
    // Rows of four: abcd efgh ij | <@1>klm
    assert_eq!(
        walk("abcdefghij\n<@1>kl‸m", 4, "uuuu"),
        [
            "abcdefghij‸\n<@1>klm",
            "abcdefg‸hij\n<@1>klm",
            "abc‸defghij\n<@1>klm",
            "‸abcdefghij\n<@1>klm",
        ]
    );
    assert_eq!(
        walk("a‸bcdefghij\n<@1>klm", 4, "dddd"),
        [
            "abcde‸fghij\n<@1>klm",
            "abcdefghi‸j\n<@1>klm",
            "abcdefghij\n<@1>‸klm",
            "abcdefghij\n<@1>klm‸",
        ]
    );
}

#[test]
fn the_end_of_a_wrapped_row_and_the_start_of_the_next_are_two_places() {
    let mut model = model("abc‸defgh");
    let grid = Grid::new(&model, 4);
    model.move_row_end(&grid, false);
    assert_eq!(show(&model), "abcd‸efgh");
    assert_eq!(model.affinity(), Affinity::Upstream);
    // Still in the first row: again to its end, and to its start.
    model.move_row_end(&grid, false);
    assert_eq!(show(&model), "abcd‸efgh");
    model.move_row_start(&grid, false);
    assert_eq!(show(&model), "‸abcdefgh");
    // The same offset reached from the right belongs to the second row.
    model.move_down(&grid, false);
    assert_eq!(show(&model), "abcd‸efgh");
    assert_eq!(model.affinity(), Affinity::Downstream);
    model.move_row_end(&grid, false);
    assert_eq!(show(&model), "abcdefgh‸");
    // A column at the end of the row above keeps to that row.
    model.move_up(&grid, false);
    assert_eq!(grid.row_at(model.selection().head, model.affinity()), 0);
}

#[test]
fn moving_with_a_selection_starts_from_its_nearer_end() {
    assert_eq!(walk("ab\nc«d\nef»gh\nij", 9, "u"), ["a‸b\ncd\nefgh\nij"]);
    assert_eq!(walk("ab\nc«d\nef»gh\nij", 9, "d"), ["ab\ncd\nefgh\nij‸"]);
    let mut model = model("a«bc»d");
    model.move_left(false);
    assert_eq!(show(&model), "a‸bcd");
    let mut model = super::model("a»bc«d");
    model.move_right(false);
    assert_eq!(show(&model), "abc‸d");
}

#[test]
fn extending_keeps_the_other_end_and_can_turn_around() {
    assert_eq!(
        walk("ab\nc‸d\nef", 9, "UDDE"),
        [
            "a»b\nc«d\nef",
            "ab\nc‸d\nef",
            "ab\nc«d\ne»f",
            "ab\nc«d\nef»"
        ]
    );
    let mut model = model("ab‸");
    model.select_all();
    assert_eq!(show(&model), "«ab»");
}

#[test]
fn words_are_letters_and_digits_and_a_pill_is_a_word() {
    let mut model = model("one, two_3 <@1>四五\n(six)‸");
    let mut seen = Vec::new();
    for _ in 0..6 {
        model.move_word_left(false);
        seen.push(show(&model));
    }
    assert_eq!(
        seen,
        [
            "one, two_3 <@1>四五\n(‸six)",
            "one, two_3 <@1>‸四五\n(six)",
            "one, two_3 ‸<@1>四五\n(six)",
            "one, ‸two_3 <@1>四五\n(six)",
            "‸one, two_3 <@1>四五\n(six)",
            "‸one, two_3 <@1>四五\n(six)",
        ]
    );
    seen.clear();
    for _ in 0..5 {
        model.move_word_right(false);
        seen.push(show(&model));
    }
    assert_eq!(
        seen,
        [
            "one‸, two_3 <@1>四五\n(six)",
            "one, two_3‸ <@1>四五\n(six)",
            "one, two_3 <@1>‸四五\n(six)",
            "one, two_3 <@1>四五‸\n(six)",
            "one, two_3 <@1>四五\n(six‸)",
        ]
    );
}

#[test]
fn a_double_click_selects_a_word_and_a_drag_goes_on_by_words() {
    let mut model = model("one two <@1> four\nfive");
    let press = |model: &mut MultiLineInputModel, at, by| {
        model.press(at, Affinity::Downstream, by, false);
        show(model)
    };
    assert_eq!(
        press(&mut model, 5, Granularity::Word),
        "one «two» <@1> four\nfive"
    );
    model.drag(9, Affinity::Downstream);
    assert_eq!(show(&model), "one «two <@1>» four\nfive");
    model.drag(1, Affinity::Downstream);
    assert_eq!(show(&model), "»one two« <@1> four\nfive");
    model.release();
    model.drag(5, Affinity::Downstream);
    assert_eq!(show(&model), "»one two« <@1> four\nfive");
    // On the pill, on a space, at the end of the line, on an empty line.
    assert_eq!(
        press(&mut model, 8, Granularity::Word),
        "one two «<@1>» four\nfive"
    );
    assert_eq!(
        press(&mut model, 3, Granularity::Word),
        "one« »two <@1> four\nfive"
    );
    let end = model.text().find('\n').expect("two lines");
    assert_eq!(
        press(&mut model, end, Granularity::Word),
        "one two <@1> «four»\nfive"
    );
    assert_eq!(
        press(&mut super::model("\n\n"), 1, Granularity::Word),
        "\n‸\n"
    );
}

#[test]
fn a_triple_click_selects_a_line_and_shift_extends_to_the_click() {
    let mut model = model("one\ntwo two\nthree");
    model.press(5, Affinity::Downstream, Granularity::Line, false);
    assert_eq!(show(&model), "one\n«two two»\nthree");
    model.drag(14, Affinity::Downstream);
    assert_eq!(show(&model), "one\n«two two\nthree»");
    model.press(1, Affinity::Downstream, Granularity::Character, false);
    model.release();
    model.press(6, Affinity::Downstream, Granularity::Character, true);
    assert_eq!(show(&model), "o«ne\ntw»o two\nthree");
    model.drag(0, Affinity::Downstream);
    assert_eq!(show(&model), "»o«ne\ntwo two\nthree");
}

#[test]
fn the_editor_is_as_high_as_its_rows_up_to_ten() {
    assert_eq!(MAX_LINES, 10);
    for (wire, columns, rows, high) in [
        ("", 10, 1, 1),
        ("a", 10, 1, 1),
        ("a\n", 10, 2, 2),
        ("abcdefghijk", 5, 3, 3),
        ("1\n2\n3\n4\n5\n6\n7\n8\n9\n0", 10, 10, 10),
        ("1\n2\n3\n4\n5\n6\n7\n8\n9\nabcdefghijk", 5, 12, 10),
        (&"x".repeat(1000), 5, 200, 10),
    ] {
        let grid = Grid::new(&MultiLineInputModel::from_wire(wire), columns);
        assert_eq!(grid.row_count(), rows, "{wire:?}");
        assert_eq!(visible_lines(rows), high, "{wire:?}");
    }
}
