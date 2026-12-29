use super::super::model::{EditorState, Format, Granularity};
use super::*;

const PIECES: &[&str] = &[
    "a",
    "b",
    " ",
    " ",
    "\n",
    "@",
    "@everyone",
    "everyone",
    "<@",
    "1",
    ">",
    "<@12>",
    "!",
    "\t",
    "é",
    "e",
    "\u{301}",
    "😀",
    "👨‍👩‍👧",
    "\u{200d}",
    "🇯",
    "🇵",
    "🏽",
    "中",
    "क",
    "\u{94d}",
    "\r\n",
    "\r",
    "**",
    "`",
    "\u{fffc}",
    "word word",
    "> q\n```\nx",
];

/// One random operation of every kind there is; says when it put in another text, which undo does not
/// cross.
fn step(model: &mut MultiLineInputModel, random: &mut Random) -> bool {
    wait(model, [10, 10, 10, 700][random.below(4)]);
    let len = model.text().len();
    // Offsets from outside may be anywhere, inside characters too.
    let at = |random: &mut Random| random.below(len + 2);
    let piece = random.pick(PIECES);
    let extend = random.below(3) == 0;
    let columns = 1 + random.below(12);
    match random.below(40) {
        0..=9 => {
            model.type_text(piece);
        }
        10 | 11 => {
            model.backspace();
        }
        12 => {
            model.delete();
        }
        13 => {
            model.backspace_word();
        }
        14 => {
            model.delete_word();
        }
        15 => {
            model.new_line();
        }
        16 => {
            model.insert_text(&piece.repeat(1 + random.below(3)));
        }
        17 | 18 => {
            model.toggle(Format::ALL[random.below(5)]);
        }
        19 => {
            let range = at(random)..at(random);
            let mention = [user("1"), user("007"), Mention::Everyone][random.below(3)].clone();
            model.insert_mention(range, mention);
        }
        20 => {
            model.pick_mention(user("3"));
        }
        21 => {
            model.cut(&|_| None);
        }
        22..=24 => {
            let range = extend.then(|| at(random)..at(random));
            let selected = (random.below(2) == 0).then(|| random.below(4)..random.below(4));
            model.compose(range, piece, selected);
        }
        25 => model.commit_composition(),
        26 => {
            let range = extend.then(|| at(random)..at(random));
            model.commit_text(range, piece);
        }
        27 | 28 => {
            model.undo();
        }
        29 => {
            model.redo();
        }
        30 => {
            if extend {
                model.set_wire(&format!("{piece} <@5>\n{}", model.wire()));
            }
        }
        31 => model.select(at(random), at(random)),
        32 => {
            let by = [Granularity::Character, Granularity::Word, Granularity::Line];
            model.press(at(random), Affinity::Upstream, by[random.below(3)], extend);
        }
        33 => model.drag(at(random), Affinity::Downstream),
        34 => {
            model.move_left(extend);
        }
        35 => model.move_right(extend),
        36 => {
            model.move_word_left(extend);
        }
        37 => model.move_word_right(extend),
        38 => {
            model.commit_composition();
            let grid = Grid::new(model, columns);
            match random.below(4) {
                0 => model.move_up(&grid, extend),
                1 => model.move_down(&grid, extend),
                2 => model.move_row_start(&grid, extend),
                _ => model.move_row_end(&grid, extend),
            }
        }
        _ => {
            // Out and back in again.
            let state = model.take_state();
            model.replace_state(state);
        }
    }
    len > 400
}

#[test]
fn twenty_thousand_random_steps_keep_every_text_whole_and_undo_leads_back_to_the_first() {
    let mut random = Random(0x0d0);
    let first = "start <@1>\nand @everyone 👨‍👩‍👧";
    let begin = || MultiLineInputModel::from_wire(first).with_unlimited_undo();
    let mut model = begin();
    let mut most_steps = 0;
    for i in 0..20_000 {
        let long = step(&mut model, &mut random);
        check(&model);
        // Now and then all the way back, and forward again; then on from a short text.
        if long || i % 997 == 0 || i == 19_999 {
            model.commit_composition();
            let last = model.wire();
            most_steps = most_steps.max(model.undo_depth());
            let mut back = 0;
            while model.undo() {
                check(&model);
                back += 1;
            }
            assert_eq!(model.wire(), first, "after {i} steps");
            for _ in 0..back {
                assert!(model.redo());
                check(&model);
            }
            assert_eq!(model.wire(), last, "after {i} steps");
            if long {
                model = begin();
            }
        }
    }
    assert!(
        most_steps > 100,
        "only {most_steps} steps were ever undone at once"
    );
}

#[test]
fn a_history_of_ordinary_length_survives_the_same_walk() {
    let mut random = Random(7);
    let mut model = MultiLineInputModel::from_wire("");
    for _ in 0..5_000 {
        if step(&mut model, &mut random) {
            model.replace_state(EditorState::default());
        }
        check(&model);
    }
}
