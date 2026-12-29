use super::super::history::MAX_STEPS;
use super::super::model::Format;
use super::*;

#[test]
fn typing_is_one_step_until_it_pauses() {
    let mut model = model("‸");
    type_in(&mut model, "hello");
    wait(&mut model, 600);
    model.type_text("!");
    assert_eq!(model.undo_depth(), 2);
    assert_eq!(undone(&mut model), "hello‸");
    assert_eq!(undone(&mut model), "‸");
    assert_eq!(redone(&mut model), "hello‸");
    assert_eq!(redone(&mut model), "hello!‸");
    assert!(!model.redo());
}

#[test]
fn typing_somewhere_else_is_another_step() {
    let mut model = model("one ‸two");
    type_in(&mut model, "x");
    model.move_text_start(false);
    type_in(&mut model, "y");
    assert_eq!(undone(&mut model), "‸one xtwo");
    assert_eq!(undone(&mut model), "one ‸two");
}

#[test]
fn deleting_joins_the_typing_it_follows() {
    let mut model = model("‸");
    type_in(&mut model, "helo");
    model.backspace();
    type_in(&mut model, "lo");
    assert_eq!(show(&model), "hello‸");
    assert_eq!(undone(&mut model), "‸");
}

#[test]
fn a_pick_an_emoji_a_format_and_a_whole_text_are_steps_apart_from_the_typing_around_them() {
    type Edit = fn(&mut MultiLineInputModel) -> bool;
    let edits: [(Edit, &str); 5] = [
        (|m| m.pick_mention(user("7")), "hi <@7> ‸"),
        (|m| m.insert_text("🎉"), "hi @bo🎉‸"),
        (|m| m.toggle(Format::Bold), "hi @bo**‸**"),
        (|m| m.set_wire("another <@3>"), "another <@3>‸"),
        (|m| m.insert_text("pasted\ntext"), "hi @bopasted\ntext‸"),
    ];
    for (edit, result) in edits {
        let mut model = model("hi ‸");
        type_in(&mut model, "@bo");
        tick(&mut model);
        assert!(edit(&mut model));
        assert_eq!(show(&model), result);
        type_in(&mut model, "yo");
        assert_eq!(model.undo_depth(), 3);
        assert_eq!(undone(&mut model), result);
        assert_eq!(undone(&mut model), "hi @bo‸");
        assert_eq!(undone(&mut model), "hi ‸");
        assert!(!model.undo());
    }
}

#[test]
fn undo_brings_the_selection_back_that_the_edit_replaced() {
    let mut model = model("a «bc» d");
    type_in(&mut model, "xy");
    assert_eq!(show(&model), "a xy‸ d");
    assert_eq!(undone(&mut model), "a «bc» d");
    assert_eq!(redone(&mut model), "a xy‸ d");
    let mut model = super::model("a »bc« d");
    assert!(model.toggle(Format::Bold));
    assert_eq!(undone(&mut model), "a »bc« d");
    assert_eq!(redone(&mut model), "a **»bc«** d");
}

#[test]
fn undoing_the_key_that_made_a_pill_takes_the_pill_with_it() {
    let mut model = model("hi ‸");
    type_in(&mut model, "@everyon");
    wait(&mut model, 1000);
    model.type_text("e");
    assert_eq!(mentioned(&model), ["everyone"]);
    assert_eq!(undone(&mut model), "hi @everyon‸");
    assert!(mentioned(&model).is_empty());
    assert_eq!(redone(&mut model), "hi @everyone‸");
    assert_eq!(mentioned(&model), ["everyone"]);
}

#[test]
fn undoing_the_key_that_broke_a_pill_brings_it_back() {
    let mut model = model("@everyone‸");
    type_in(&mut model, "!");
    assert!(mentioned(&model).is_empty());
    assert_eq!(undone(&mut model), "@everyone‸");
    assert_eq!(mentioned(&model), ["everyone"]);
}

#[test]
fn deleting_the_space_and_the_pill_before_it_comes_back_with_one_undo() {
    let mut model = model("‸");
    type_in(&mut model, "@al");
    assert!(model.pick_mention(user("5")));
    for _ in 0..2 {
        tick(&mut model);
        assert!(model.backspace());
    }
    assert_eq!(show(&model), "‸");
    assert_eq!(undone(&mut model), "<@5> ‸");
}

#[test]
fn an_edit_after_an_undo_leaves_nothing_to_redo() {
    let mut model = model("‸");
    type_in(&mut model, "a");
    model.undo();
    assert_eq!(model.redo_depth(), 1);
    type_in(&mut model, "b");
    assert_eq!(model.redo_depth(), 0);
    assert!(!model.redo());
}

#[test]
fn setting_the_text_that_is_there_is_no_step() {
    let mut model = model("a <@1>‸");
    assert!(!model.set_wire("a <@1>"));
    assert_eq!(model.undo_depth(), 0);
}

#[test]
fn the_oldest_steps_go_when_there_are_too_many() {
    let mut model = model("‸");
    for _ in 0..MAX_STEPS + 20 {
        wait(&mut model, 1000);
        model.type_text("x");
    }
    assert_eq!(model.undo_depth(), MAX_STEPS);
    while model.undo() {}
    assert_eq!(model.wire(), "x".repeat(20));
}
