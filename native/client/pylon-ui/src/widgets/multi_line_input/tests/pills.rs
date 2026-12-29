use std::time::Instant;

use super::*;

fn typed(marked: &str, text: &str) -> (String, Vec<String>) {
    let mut model = model(marked);
    for c in text.chars() {
        type_in(&mut model, c.encode_utf8(&mut [0; 4]));
        check(&model);
    }
    (show(&model), mentioned(&model))
}

#[test]
fn a_token_typed_by_hand_becomes_a_pill_with_the_caret_behind_it() {
    assert_eq!(
        typed("hi ‸", "@everyone"),
        ("hi @everyone‸".into(), vec!["everyone".into()])
    );
    assert_eq!(
        typed("see ‸", "<@123>"),
        ("see <@123>‸".into(), vec!["123".into()])
    );
    // The digit completes the token around the caret.
    let mut model = model("<@‸>");
    type_in(&mut model, "5");
    assert_eq!(show(&model), "<@5>‸");
    assert!(model.backspace());
    assert_eq!(show(&model), "‸");
}

#[test]
fn text_against_an_everyone_pill_makes_it_text_and_its_removal_makes_it_a_pill() {
    assert_eq!(typed("‸", "@everyones"), ("@everyones‸".into(), vec![]));
    assert_eq!(typed("@everyone‸", "!"), ("@everyone!‸".into(), vec![]));
    assert_eq!(
        typed("a ‸@everyone b", "x"),
        ("a x‸@everyone b".into(), vec![])
    );
    let mut model = model("x‸@everyone");
    assert!(model.backspace());
    assert_eq!(show(&model), "‸@everyone");
    assert_eq!(mentioned(&model), ["everyone"]);
}

#[test]
fn a_person_s_pill_takes_text_against_it() {
    assert_eq!(typed("<@1>‸", "x"), ("<@1>x‸".into(), vec!["1".into()]));
}

#[test]
fn a_new_line_beside_a_glued_everyone_sets_it_free() {
    let mut model = model("a‸@everyone");
    assert!(model.new_line());
    assert_eq!(show(&model), "a\n‸@everyone");
    assert_eq!(mentioned(&model), ["everyone"]);
    assert!(model.backspace());
    assert_eq!(show(&model), "a‸@everyone");
    assert!(mentioned(&model).is_empty());
}

#[test]
fn pasted_tokens_become_pills_on_every_line() {
    let mut model = model("hi ‸");
    assert!(model.insert_text("<@5> and @everyone\n<@6>"));
    assert_eq!(mentioned(&model), ["5", "everyone", "6"]);
    assert_eq!(show(&model), "hi <@5> and @everyone\n<@6>‸");
    // Halves that come together through a deletion.
    assert_eq!(after("<@«x»1>", MultiLineInputModel::delete), "<@1>‸");
}

#[test]
fn a_selection_never_ends_inside_a_pill() {
    let text = "a<@12345>b";
    let mut model = MultiLineInputModel::from_wire(text);
    for (anchor, head, shown) in [
        (0, 2, "«a»<@12345>b"),
        (0, 4, "«a<@12345>»b"),
        (3, 5, "a«<@12345>b»"),
        (4, 1, "a»<@12345>«b"),
    ] {
        model.select(anchor, head);
        check(&model);
        assert_eq!(show(&model), shown);
    }
}

#[test]
fn a_caret_steps_over_a_pill_in_one_key() {
    let mut model = model("a‸<@12345>b");
    model.move_right(false);
    assert_eq!(show(&model), "a<@12345>‸b");
    model.move_left(true);
    assert_eq!(show(&model), "a»<@12345>«b");
}

#[test]
fn a_pill_shows_the_name_of_the_moment_and_keeps_its_id() {
    let model = model("hi <@7> <@8> @everyone");
    let show = |name: &'static str| {
        model
            .rich_text()
            .with_names(&move |id| (id == "7").then(|| name.to_string()))
    };
    assert_eq!(show("ann"), "hi @ann @unknown @everyone");
    assert_eq!(show("anna"), "hi @anna @unknown @everyone");
    // A name that is empty is none.
    assert_eq!(show(""), "hi @unknown @unknown @everyone");
    assert_eq!(model.wire(), "hi <@7> <@8> @everyone");
}

#[test]
fn typing_in_a_very_long_line_stays_correct_and_quick() {
    let long = "x".repeat(50_000);
    let mut model = model(&format!("{long} ‸ {long}"));
    let text = "@everyone <@7> hello";
    let start = Instant::now();
    type_in(&mut model, text);
    let each = start.elapsed() / text.len() as u32;
    assert_eq!(show(&model), format!("{long} {text}‸ {long}"));
    assert_eq!(mentioned(&model), ["everyone", "7"]);
    // About a hundred times what it takes in a debug build.
    assert!(each < Duration::from_millis(50), "{each:?} for each key");
}

#[test]
fn typing_in_a_text_of_two_thousand_lines_changes_only_its_own_line() {
    let mut lines: Vec<String> = (0..2000).map(|i| format!("line {i} <@{i}>")).collect();
    lines[1000] = "line ‸1000 <@1000>".into();
    let mut model = model(&lines.join("\n"));
    type_in(&mut model, "@everyone ");
    lines[1000] = "line @everyone ‸1000 <@1000>".into();
    assert_eq!(show(&model), lines.join("\n"));
    assert_eq!(mentioned(&model).len(), 2001);
    check(&model);
}
