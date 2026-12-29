use super::super::graphemes;
use super::*;

#[test]
fn every_kind_of_joined_character_is_one_caret_stop() {
    for cluster in CLUSTERS {
        let text = format!("a{cluster}b{cluster}{cluster}");
        let mut at = 0;
        let mut seen = Vec::new();
        while at < text.len() {
            let next = graphemes::next(&text, at);
            assert_eq!(graphemes::previous(&text, next), at, "{cluster}");
            seen.push(&text[at..next]);
            at = next;
        }
        assert_eq!(seen, ["a", cluster, "b", cluster, cluster]);
    }
}

#[test]
fn a_caret_may_stand_only_between_whole_characters() {
    for cluster in CLUSTERS {
        for inside in 1..cluster.len() {
            assert!(
                !graphemes::is_stop(cluster, inside),
                "{cluster} at {inside}"
            );
        }
        assert!(graphemes::is_stop(cluster, 0) && graphemes::is_stop(cluster, cluster.len()));
    }
}

#[test]
fn flags_pair_up_from_the_start_of_their_run() {
    let flags = "🇯🇵🇩🇪🇫🇷";
    let stops: Vec<usize> = (0..=flags.len())
        .filter(|&at| graphemes::is_stop(flags, at))
        .collect();
    assert_eq!(stops, [0, 8, 16, 24]);
}

#[test]
fn a_mark_typed_after_a_pill_does_not_join_the_pill() {
    let mut model = model("<@1>‸");
    type_in(&mut model, "\u{301}");
    check(&model);
    assert!(model.backspace());
    assert_eq!(show(&model), "<@1>‸");
}

#[test]
fn utf16_offsets_count_two_units_for_a_character_beyond_the_first_plane_and_one_for_a_pill() {
    let model = model("a😀<@123456>中e\u{301}");
    let text = model.text().to_string();
    let units: Vec<usize> = text
        .char_indices()
        .map(|(at, _)| model.offset_to_utf16(at))
        .collect();
    assert_eq!(units, [0, 1, 3, 4, 5, 6]);
    assert_eq!(model.offset_to_utf16(text.len()), 7);
    for (at, _) in text.char_indices() {
        assert_eq!(model.offset_from_utf16(model.offset_to_utf16(at)), at);
    }
    // Between the two units of the emoji there is no place: its start is given.
    assert_eq!(model.offset_from_utf16(2), 1);
    assert_eq!(model.offset_from_utf16(99), text.len());
}

#[test]
fn moving_and_deleting_take_a_joined_character_whole() {
    for cluster in CLUSTERS {
        let marked = format!("a{cluster}‸b");
        assert_eq!(after(&marked, MultiLineInputModel::backspace), "a‸b");
        let marked = format!("a‸{cluster}b");
        assert_eq!(after(&marked, MultiLineInputModel::delete), "a‸b");
        let mut moved = model(&marked);
        moved.move_right(false);
        assert_eq!(show(&moved), format!("a{cluster}‸b"));
        moved.move_left(true);
        assert_eq!(show(&moved), format!("a»{cluster}«b"));
    }
}

#[test]
fn a_deletion_that_joins_what_stood_apart_moves_the_caret_behind_it() {
    // A mark at the start of a line stands alone, until the line joins the one before.
    assert_eq!(
        after("e\n‸\u{301}y", MultiLineInputModel::backspace),
        "e\u{301}‸y"
    );
}
