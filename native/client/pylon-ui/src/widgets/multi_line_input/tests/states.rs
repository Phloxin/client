use super::super::model::EditorState;
use super::*;

#[test]
fn a_state_taken_out_goes_on_as_it_was_when_it_is_put_back() {
    let mut model = model("‸");
    type_in(&mut model, "hi @al");
    assert!(model.pick_mention(user("5")));
    type_in(&mut model, "there");
    model.undo();
    model.select(0, 2);
    let shown = show(&model);
    assert_eq!(shown, "«hi» <@5> ‸".replace('‸', ""));

    let first = model.replace_state(EditorState::from_wire("other @everyone"));
    check(&model);
    assert_eq!(show(&model), "other @everyone‸");
    assert!(!model.undo(), "another text has no history of the first");
    type_in(&mut model, " x");

    let second = model.replace_state(first);
    check(&model);
    assert_eq!(show(&model), shown);
    assert_eq!(redone(&mut model), "hi <@5> there‸");
    assert_eq!(undone(&mut model), "hi <@5> ‸");
    assert_eq!(undone(&mut model), "hi @al‸");

    model.replace_state(second);
    assert_eq!(show(&model), "other @everyone x‸");
    assert_eq!(undone(&mut model), "other @everyone‸");
}

#[test]
fn a_state_put_back_starts_a_new_step() {
    let mut model = model("‸");
    type_in(&mut model, "a");
    let state = model.take_state();
    assert!(model.is_empty());
    assert_eq!(state.wire(), "a");
    model.replace_state(state);
    type_in(&mut model, "b");
    assert_eq!(undone(&mut model), "a‸");
}

#[test]
fn an_open_composition_is_kept_in_the_state_as_text() {
    let mut model = model("a‸");
    model.compose(None, "か", None);
    let state = model.take_state();
    assert!(!model.is_composing());
    assert_eq!(state.wire(), "aか");
}

#[test]
fn a_cleared_editor_has_nothing_to_undo_or_redo_and_records_again() {
    let mut model = model("‸");
    type_in(&mut model, "hi <@2> there");
    model.undo();
    model.redo();
    model.clear();
    assert_eq!(show(&model), "‸");
    assert!(!model.undo() && !model.redo());
    type_in(&mut model, "to <@5> ");
    assert_eq!(mentioned(&model), ["5"]);
    assert_eq!(undone(&mut model), "‸");
    assert!(!model.undo());
}
