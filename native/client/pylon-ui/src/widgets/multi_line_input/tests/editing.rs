use super::super::model::{Copied, Format};
use super::*;

fn insert(text: &str) -> impl FnOnce(&mut MultiLineInputModel) -> bool + '_ {
    move |model| model.insert_text(text)
}

fn pick(id: &str) -> impl FnOnce(&mut MultiLineInputModel) -> bool + '_ {
    move |model| model.pick_mention(Mention::from_id(id).expect("an id"))
}

fn toggle(format: Format) -> impl FnOnce(&mut MultiLineInputModel) -> bool {
    move |model| model.toggle(format)
}

// ── Picking a mention ───────────────────────────────────────────────────────

#[test]
fn a_pick_replaces_exactly_the_typed_query_and_adds_one_space() {
    assert_eq!(after("hi @bo‸", pick("7")), "hi <@7> ‸");
    // A space that already follows is kept.
    assert_eq!(after("@bo‸ world", pick("7")), "<@7> ‸ world");
    // In the middle of a word only the part before the caret goes.
    assert_eq!(after("x @bo‸b y", pick("7")), "x <@7> ‸b y");
    assert_eq!(after("@ev‸", pick("everyone")), "@everyone ‸");
}

#[test]
fn two_picks_after_each_other_keep_their_own_ids() {
    let mut model = model("‸");
    type_in(&mut model, "@a");
    assert!(pick("1")(&mut model));
    type_in(&mut model, "@b");
    assert!(pick("2")(&mut model));
    assert_eq!(show(&model), "<@1> <@2> ‸");
}

#[test]
fn a_pick_needs_a_query_and_a_pill_is_not_put_over_a_line_break() {
    let mut model = model("hi bo‸");
    assert!(!pick("7")(&mut model));
    let mut model = super::model("a @b\nc‸");
    assert!(!model.insert_mention(2..6, user("7")));
    assert_eq!(show(&model), "a @b\nc‸");
}

#[test]
fn names_typed_out_stay_text() {
    let mut model = model("‸");
    let text = "@a.b @c++ @Mary Ann @(x)|[y]$\\ @bob ";
    type_in(&mut model, text);
    assert_eq!(model.wire(), text);
    assert!(mentioned(&model).is_empty());
}

// ── Deleting a pill ─────────────────────────────────────────────────────────

#[test]
fn one_key_from_either_side_deletes_a_pill_whole_and_one_undo_brings_it_back() {
    for (marked, forward, left) in [
        ("a <@1>‸ b", false, "a ‸ b"),
        ("a ‸<@1> b", true, "a ‸ b"),
        ("@everyone‸ x", false, "‸ x"),
        ("a\n<@1>‸\nb", false, "a\n‸\nb"),
        ("a\n‸<@1>\nb", true, "a\n‸\nb"),
        // Of two side by side, the nearer one goes.
        ("<@1><@2>‸", false, "<@1>‸"),
        ("‸<@1><@2>", true, "‸<@2>"),
    ] {
        let mut model = model(marked);
        assert!(if forward {
            model.delete()
        } else {
            model.backspace()
        });
        assert_eq!(show(&model), left);
        assert_eq!(undone(&mut model), marked);
    }
}

#[test]
fn deleting_a_word_takes_a_pill_as_a_word() {
    assert_eq!(
        after("hi there<@1>‸ b", MultiLineInputModel::backspace_word),
        "hi there‸ b"
    );
    assert_eq!(after("a ‸<@1>b", MultiLineInputModel::delete_word), "a ‸b");
    assert_eq!(
        after("one two  ‸", MultiLineInputModel::backspace_word),
        "one ‸"
    );
    assert_eq!(
        after("‸  one two", MultiLineInputModel::delete_word),
        "‸ two"
    );
}

#[test]
fn deleting_a_word_at_the_edge_of_a_line_takes_only_the_line_break() {
    assert_eq!(
        after("one\n‸two", MultiLineInputModel::backspace_word),
        "one‸two"
    );
    assert_eq!(
        after("one‸\ntwo", MultiLineInputModel::delete_word),
        "one‸two"
    );
    assert_eq!(
        after("one\n  ‸two", MultiLineInputModel::backspace_word),
        "one\n‸two"
    );
}

#[test]
fn at_the_edges_of_the_text_there_is_nothing_to_delete() {
    assert!(!model("‸a").backspace());
    assert!(!model("a‸").delete());
    assert!(!model("‸").backspace_word());
    assert!(!model("‸").delete_word());
}

// ── Inserting and pasting ───────────────────────────────────────────────────

#[test]
fn an_inserted_emoji_stays_one_character_with_the_caret_behind_it() {
    for cluster in CLUSTERS {
        assert_eq!(after("a ‸ b", insert(cluster)), format!("a {cluster}‸ b"));
    }
}

#[test]
fn inserting_replaces_the_selection_with_the_pills_in_it() {
    assert_eq!(after("a«b <@1> c»d", insert("X")), "aX‸d");
    assert_eq!(after("«a\n<@1>\nb»", insert("X")), "X‸");
    assert!(!model("a‸").insert_text(""));
}

#[test]
fn a_paste_keeps_every_line_and_tab_and_turns_line_endings_into_line_breaks() {
    let lines: Vec<String> = (1..=40).map(|i| format!("line {i}")).collect();
    for text in [
        lines.join("\n"),
        lines.join("\n") + "\n\n",
        "a\n\n\nb".to_string(),
        "\tindented\n\t\tdeeper\tand\tinner\t".to_string(),
    ] {
        assert_eq!(after("‸", insert(&text)), format!("{text}‸"));
    }
    assert_eq!(
        after("‸", insert("one\r\ntwo\r\n\r\nfour\rfive\r\n")),
        "one\ntwo\n\nfour\nfive\n‸"
    );
}

#[test]
fn a_paste_inside_a_line_joins_its_first_and_last_lines_to_it() {
    assert_eq!(after("ab‸cd", insert("x\ny")), "abx\ny‸cd");
    assert_eq!(after("ab‸cd", insert("x\n")), "abx\n‸cd");
    assert_eq!(after("ab‸cd", insert("\nx")), "ab\nx‸cd");
    assert_eq!(after("<@1>‸<@2>", insert("x\ny")), "<@1>x\ny‸<@2>");
    let mut model = model("a«b\n<@1>\nc»d");
    assert!(model.insert_text("X\nY\n"));
    assert_eq!(show(&model), "aX\nY\n‸d");
    assert_eq!(undone(&mut model), "a«b\n<@1>\nc»d");
}

#[test]
fn one_very_long_line_goes_in_as_it_is() {
    let long = "x".repeat(50_000);
    assert_eq!(after("a‸b", insert(&long)), format!("a{long}‸b"));
}

#[test]
fn a_paste_is_too_long_when_the_message_with_it_has_more_characters_than_the_limit() {
    const LIMIT: usize = 16384;
    for (there, pasted, too_long) in [
        ("", "x".repeat(LIMIT), false),
        ("", "x".repeat(LIMIT + 1), true),
        ("hello", "x".repeat(LIMIT - 5), false),
        ("hello", "x".repeat(LIMIT - 4), true),
        // The message is measured as it would be sent: trimmed, with the tokens of its pills.
        ("  hi\n\n", "x".repeat(LIMIT - 2), false),
        ("<@12>", "x".repeat(LIMIT - 5), false),
        ("<@12>", "x".repeat(LIMIT - 4), true),
        // A character counts once, however many units or bytes it has.
        ("", "😂".repeat(LIMIT), false),
        ("", "x\r\n".repeat(LIMIT / 2), false),
    ] {
        assert_eq!(model(there).paste_too_long(&pasted, Some(LIMIT)), too_long);
    }
    assert!(!model("").paste_too_long(&"x".repeat(10 * LIMIT), None));
}

#[test]
fn a_copy_names_the_people_and_keeps_their_ids_beside_it() {
    let names = |id: &str| (id == "1").then(|| "Mary Ann".to_string());
    let mut model = model("a «<@1> <@2>\n@everyone» b");
    let copied = Copied {
        plain: "@Mary Ann @unknown\n@everyone".to_string(),
        wire: "<@1> <@2>\n@everyone".to_string(),
    };
    assert_eq!(model.copy(&names), Some(copied.clone()));
    assert_eq!(model.cut(&names), Some(copied.clone()));
    assert_eq!(show(&model), "a ‸ b");
    assert_eq!(model.copy(&names), None);
    assert_eq!(model.cut(&names), None);
    assert!(model.insert_text(&copied.wire));
    assert_eq!(show(&model), "a <@1> <@2>\n@everyone‸ b");
    assert_eq!(mentioned(&model), ["1", "2", "everyone"]);
}

// ── Formats ─────────────────────────────────────────────────────────────────

#[test]
fn each_format_wraps_in_its_marker_and_takes_it_away_again() {
    let markers = Format::ALL.map(Format::marker);
    assert_eq!(markers, ["**", "*", "__", "`", "~~"]);
    for format in Format::ALL {
        let marker = format.marker();
        let mut model = model("x «hello» y");
        assert!(model.toggle(format));
        assert_eq!(show(&model), format!("x {marker}«hello»{marker} y"));
        assert!(model.toggle(format));
        assert_eq!(show(&model), "x «hello» y");
    }
}

#[test]
fn a_format_without_a_selection_puts_the_caret_between_its_markers() {
    assert_eq!(after("a‸", toggle(Format::Bold)), "a**‸**");
    assert_eq!(after("a**‸**", toggle(Format::Bold)), "a‸");
}

#[test]
fn a_format_goes_around_pills_and_lines_and_keeps_the_direction_of_the_selection() {
    for (marked, format, wrapped) in [
        ("«x <@1> y»", Format::Underline, "__«x <@1> y»__"),
        ("«<@1>»", Format::Italic, "*«<@1>»*"),
        ("a «<@1> b»", Format::Strike, "a ~~«<@1> b»~~"),
        ("a«b\nc»d", Format::Bold, "a**«b\nc»**d"),
        ("a »bc« d", Format::Bold, "a **»bc«** d"),
        ("«a\nb»", Format::Bold, "**«a\nb»**"),
    ] {
        assert_eq!(after(marked, toggle(format)), wrapped);
        assert_eq!(after(wrapped, toggle(format)), marked);
    }
}

#[test]
fn only_a_marker_directly_outside_both_ends_counts_as_wrapped() {
    for (marked, format, result) in [
        ("*<@1>«x»<@2>*", Format::Bold, "*<@1>**«x»**<@2>*"),
        ("a**\n«b»**", Format::Bold, "a**\n**«b»****"),
        ("**«b»\n**", Format::Bold, "****«b»**\n**"),
        // One star of a bold pair is an italic marker.
        ("**«x»**", Format::Italic, "*«x»*"),
    ] {
        assert_eq!(after(marked, toggle(format)), result);
    }
}

#[test]
fn a_format_around_everyone_makes_it_text_and_taking_it_away_makes_it_a_pill() {
    let mut model = model("«@everyone»");
    assert_eq!(mentioned(&model), ["everyone"]);
    assert!(model.toggle(Format::Bold));
    assert_eq!(show(&model), "**«@everyone»**");
    assert!(mentioned(&model).is_empty());
    assert!(model.toggle(Format::Bold));
    assert_eq!(show(&model), "«@everyone»");
    assert_eq!(mentioned(&model), ["everyone"]);
}

// ── New lines ───────────────────────────────────────────────────────────────

#[test]
fn a_new_line_splits_at_the_caret_and_replaces_the_selection() {
    for (marked, result) in [
        ("a‸", "a\n‸"),
        ("ab‸cd", "ab\n‸cd"),
        ("‸ab", "\n‸ab"),
        ("<@1>‸<@2>", "<@1>\n‸<@2>"),
        ("a«bc»d", "a\n‸d"),
        ("a«b\nc»d", "a\n‸d"),
        ("a«<@1>»b", "a\n‸b"),
        ("«a\nb»", "\n‸"),
    ] {
        assert_eq!(after(marked, MultiLineInputModel::new_line), result);
    }
}
