use super::*;

fn round_trip(text: &str) -> String {
    RichText::from_wire(text).wire()
}

fn ids(text: &str) -> Vec<String> {
    mentioned(&MultiLineInputModel::from_wire(text))
}

fn everyone(text: &str) -> usize {
    ids(text).iter().filter(|id| *id == "everyone").count()
}

fn standing_alone(text: &str) -> usize {
    text.split_whitespace()
        .filter(|token| *token == "@everyone")
        .count()
}

#[test]
fn an_id_of_digits_becomes_a_pill_and_everything_like_it_stays_text() {
    let model = MultiLineInputModel::from_wire("a <@1> b <@22>");
    assert_eq!(model.text(), "a \u{fffc} b \u{fffc}");
    assert_eq!(mentioned(&model), ["1", "22"]);
    for text in [
        "<@>",
        "<@abc>",
        "<@ 1>",
        "<@1 >",
        "<@-1>",
        "<@1",
        "@1>",
        "<1>",
        "<@everyone>",
    ] {
        let model = MultiLineInputModel::from_wire(text);
        assert_eq!(model.text(), text);
        assert_eq!(model.wire(), text);
    }
}

#[test]
fn an_id_is_kept_as_written_with_leading_zeros_and_at_any_length() {
    let long = "9".repeat(40);
    let text = format!("<@007> <@{long}>");
    assert_eq!(ids(&text), ["007", &long]);
    assert_eq!(round_trip(&text), text);
}

#[test]
fn tokens_side_by_side_are_pills_side_by_side() {
    assert_eq!(ids("<@1><@2>"), ["1", "2"]);
    for text in ["<@1><@2>", "<@1>\n<@2>", "<@<@1>", "<@1>>"] {
        assert_eq!(round_trip(text), text);
    }
}

#[test]
fn empty_lines_at_the_start_inside_and_at_the_end_are_kept() {
    for text in [
        "",
        "a\n",
        "a\n\n",
        "a\n\n\n",
        "\n",
        "\n\n",
        "<@1>\n",
        "@everyone\n\n",
        " \n",
        "\na",
        "\n\na",
        "a\n\nb",
        "a\n\n\n\nb\n",
    ] {
        assert_eq!(round_trip(text), text, "{text:?}");
    }
}

#[test]
fn both_other_line_endings_become_a_line_break_and_no_other_separator_does() {
    for (text, expected) in [
        ("a\r\nb\r\n", "a\nb\n"),
        ("a\rb", "a\nb"),
        ("a\r\n\r\nb", "a\n\nb"),
        ("a\u{2028}b\u{85}c", "a\u{2028}b\u{85}c"),
    ] {
        assert_eq!(round_trip(text), expected);
    }
}

#[test]
fn everyone_is_a_pill_exactly_when_it_stands_between_white_space_or_line_ends() {
    for text in [
        "@everyone",
        "@everyone hi",
        "hi @everyone",
        "a @everyone b",
        "a\n@everyone\nb",
        "@everyone\n",
        "\n@everyone",
        "\t@everyone\t",
        "  @everyone  ",
        "<@1> @everyone",
        "@everyone <@1>",
        "@everyone @everyone",
    ] {
        assert!(standing_alone(text) > 0);
        assert_eq!(everyone(text), standing_alone(text), "{text:?}");
        assert_eq!(round_trip(text), text);
    }
    for text in [
        "x@everyone",
        "@everyone!",
        "@everyones",
        "@everyone,",
        "(@everyone)",
        "**@everyone**",
        "`@everyone`",
        "@Everyone",
        "@EVERYONE",
        "@everyone@everyone",
        "<@1>@everyone",
        "@everyone<@1>",
        "@@everyone",
        "@everyone.",
    ] {
        assert_eq!(everyone(text), 0, "{text:?}");
        assert_eq!(round_trip(text), text);
    }
}

#[test]
fn the_white_space_around_everyone_is_the_server_s() {
    for white in [
        ' ', '\t', '\u{a0}', '\u{2003}', '\u{3000}', '\u{2028}', '\u{b}', '\u{c}', '\u{85}',
    ] {
        let text = format!("a{white}@everyone{white}b");
        assert_eq!(everyone(&text), 1, "{white:?}");
        assert_eq!(round_trip(&text), text);
    }
    for text in [
        "a\u{feff}@everyone",
        "@everyone\u{feff}",
        "@everyone\u{200b}",
    ] {
        assert_eq!(everyone(text), 0, "{text:?}");
    }
}

#[test]
fn white_space_alone_is_blank_and_a_pill_alone_is_not() {
    for text in [
        "", " ", "   ", "\n", "\n\n\n", "\t", " \n \t\n", "\u{a0}", "\u{3000}",
    ] {
        let model = MultiLineInputModel::from_wire(text);
        assert!(model.is_blank(), "{text:?}");
        assert_eq!(model.message(), "");
        assert_eq!(model.is_empty(), text.is_empty());
    }
    for text in [
        "x",
        " x ",
        "\n.\n",
        "<@1>",
        " <@1> ",
        "@everyone",
        "\n@everyone\n",
    ] {
        let model = MultiLineInputModel::from_wire(text);
        assert!(!model.is_blank(), "{text:?}");
        assert!(!model.is_empty());
        assert_eq!(model.message(), text.trim());
    }
}

#[test]
fn joined_pictures_and_other_scripts_come_back_as_they_were() {
    for cluster in CLUSTERS {
        for text in [
            cluster.to_string(),
            format!("{cluster}{cluster}"),
            format!("{cluster} @everyone {cluster}"),
            format!("<@1>{cluster}<@2>"),
            format!("{cluster}\n{cluster}"),
        ] {
            assert_eq!(round_trip(&text), text);
        }
    }
}

#[test]
fn generated_texts_come_back_and_their_everyone_pills_are_the_server_s_tokens() {
    const PIECES: &[&str] = &[
        "a",
        "b",
        "Z",
        "0",
        "7",
        "42",
        " ",
        " ",
        "  ",
        "\t",
        "\n",
        "\n",
        "\r\n",
        "\r",
        "@",
        "@",
        "<",
        ">",
        "<@",
        "<@1>",
        "<@123>",
        "<@007>",
        "<@>",
        "<@x>",
        "@everyone",
        "@everyone",
        "@everyones",
        "x@everyone",
        "@every",
        "one",
        "*",
        "**",
        "_",
        "__",
        "`",
        "~~",
        "\\",
        "!",
        ".",
        ",",
        "(",
        ")",
        "\u{a0}",
        "\u{85}",
        "\u{feff}",
        "\u{200b}",
        "\u{2028}",
        "é",
        "ß",
        "中",
        "😀",
        "👨‍👩‍👧",
        "🇯🇵",
        "👍🏽",
        "\u{301}",
        "\u{fffc}",
    ];
    let mut random = Random(0x5eed);
    for _ in 0..5000 {
        let count = random.below(24);
        let text: String = (0..count).map(|_| random.pick(PIECES)).collect();
        let normal = super::super::normalize_line_endings(&text);
        let read = RichText::from_wire(&text);
        assert_eq!(read.wire(), normal, "{text:?}");
        assert_eq!(RichText::from_wire(&read.wire()), read, "{text:?}");
        assert_eq!(everyone(&text), standing_alone(&text), "{text:?}");
    }
}

#[test]
fn a_loaded_message_starts_with_the_caret_after_its_last_character_and_nothing_to_undo() {
    for text in ["", "hello", "a\nb\n", "see <@999>"] {
        let mut model = MultiLineInputModel::from_wire(text);
        assert_eq!(show(&model), format!("{text}‸"));
        assert!(!model.undo());
    }
}
