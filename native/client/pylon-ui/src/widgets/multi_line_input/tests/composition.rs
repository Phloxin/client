use super::*;

#[test]
fn composed_text_is_replaced_until_it_is_committed_and_is_one_undo_step() {
    let mut model = model("ab «cd» e");
    assert!(model.compose(None, "n", Some(1..1)));
    check(&model);
    assert_eq!(show(&model), "ab n‸ e");
    assert!(model.compose(None, "に", Some(1..1)));
    assert!(model.compose(None, "にほ", Some(0..2)));
    check(&model);
    assert_eq!(show(&model), "ab «にほ» e");
    assert_eq!(model.marked(), Some(3..9));
    assert!(model.type_text("日本"));
    check(&model);
    assert!(!model.is_composing());
    assert_eq!(show(&model), "ab 日本‸ e");
    assert_eq!(model.undo_depth(), 1);
    assert_eq!(undone(&mut model), "ab «cd» e");
    assert_eq!(redone(&mut model), "ab 日本‸ e");
}

#[test]
fn a_cancelled_composition_leaves_no_step_but_a_selection_it_replaced_comes_back_with_undo() {
    let mut model = model("ab‸");
    model.compose(None, "xyz", None);
    assert!(model.compose(None, "", None));
    check(&model);
    assert_eq!((show(&model).as_str(), model.undo_depth()), ("ab‸", 0));

    let mut model = super::model("a«b»c");
    model.compose(None, "xyz", None);
    assert!(model.type_text(""));
    assert_eq!(show(&model), "a‸c");
    assert_eq!(undone(&mut model), "a«b»c");
}

#[test]
fn tokens_become_pills_only_when_the_composition_ends() {
    let mut model = model("a\nhi ‸\nb");
    let mut so_far = String::new();
    for c in "@everyone".chars() {
        so_far.push(c);
        model.compose(None, &so_far, None);
        assert!(mentioned(&model).is_empty());
    }
    assert_eq!(model.wire(), "a\nhi @everyone\nb");
    model.commit_composition();
    check(&model);
    assert_eq!(mentioned(&model), ["everyone"]);
    assert_eq!(show(&model), "a\nhi @everyone‸\nb");
    assert_eq!(undone(&mut model), "a\nhi ‸\nb");
}

#[test]
fn an_everyone_pill_that_is_composed_against_turns_into_text_afterwards() {
    let mut model = model("@everyone‸");
    model.compose(None, "ね", None);
    assert_eq!(mentioned(&model), ["everyone"]);
    model.type_text("ね");
    assert!(mentioned(&model).is_empty());
    assert_eq!(show(&model), "@everyoneね‸");
    check(&model);
}

#[test]
fn any_other_edit_and_any_move_first_keeps_what_was_composed() {
    let mut model = model("a‸");
    model.compose(None, "か", None);
    assert!(model.new_line());
    assert_eq!(show(&model), "aか\n‸");
    model.compose(None, "き", None);
    model.move_left(false);
    assert!(!model.is_composing());
    assert_eq!(show(&model), "aか\n‸き");
    model.compose(None, "く", None);
    assert!(model.undo());
    assert_eq!(show(&model), "aか\n‸き");
}

#[test]
fn the_range_an_input_method_names_is_widened_to_whole_characters() {
    let mut model = model("a😀b<@1>c‸");
    // From inside the emoji to inside the pill.
    assert!(model.compose(Some(2..7), "x", None));
    check(&model);
    assert_eq!(model.wire(), "axc");
    model.commit_composition();
    check(&model);
}

#[test]
fn the_selection_inside_composed_text_is_counted_in_utf16_units_of_it() {
    let mut model = model("é‸");
    model.compose(None, "😀中", Some(2..3));
    assert_eq!(show(&model), "é😀«中»");
    // Past its end, and inside a character.
    model.compose(None, "😀", Some(1..9));
    assert_eq!(show(&model), "é«😀»");
}

#[test]
fn committed_text_without_a_composition_is_typed() {
    let mut model = model("a‸");
    assert!(model.commit_text(None, "か"));
    assert!(model.commit_text(None, "な"));
    assert_eq!((show(&model).as_str(), model.undo_depth()), ("aかな‸", 1));
    assert!(model.commit_text(Some(1..4), "x"));
    assert_eq!(show(&model), "ax‸な");
}
