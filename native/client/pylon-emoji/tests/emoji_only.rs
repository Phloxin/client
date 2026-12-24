use pylon_emoji::{categories, emoji_only};

/// Asserts each text's count, naming the text that differs.
fn check(cases: &[(&str, Option<usize>)]) {
    for &(text, expected) in cases {
        assert_eq!(emoji_only(text), expected, "{text:?}");
    }
}

#[test]
fn one_to_four_emoji_are_counted() {
    check(&[
        ("😀", Some(1)),
        ("😀😀", Some(2)),
        ("😀🎉🍕", Some(3)),
        ("😀😀😀😀", Some(4)),
    ]);
}

#[test]
fn whitespace_between_and_around_emoji_is_allowed() {
    check(&[
        ("😀 😀 😀", Some(3)),
        ("\n😀\t", Some(1)),
        ("\r\n😀\r\n😀", Some(2)),
        (" 😀\u{feff}", Some(1)),
        ("😀\u{a0}\u{3000}😀", Some(2)),
    ]);
}

#[test]
fn a_text_without_an_emoji_is_not_emoji_only() {
    check(&[
        ("", None),
        ("   ", None),
        (" \n\t ", None),
        ("hi", None),
        ("1", None),
        ("#", None),
        (":)", None),
        ("\u{200d}", None),
    ]);
}

#[test]
fn any_other_character_beside_an_emoji_rules_it_out() {
    check(&[
        ("😀a", None),
        ("a😀", None),
        ("😀.", None),
        ("**😀**", None),
        ("<@5> 😀", None),
        ("😀\u{200b}", None),
        ("😀\u{85}", None),
        ("😀\u{200d}a", None),
    ]);
}

#[test]
fn a_skin_tone_belongs_to_the_emoji_before_it() {
    check(&[
        ("👍🏽", Some(1)),
        ("👍🏽👎🏿", Some(2)),
        ("🍕🏽", Some(1)),
        ("👩🏻‍💻", Some(1)),
        ("🫱🏻‍🫲🏿", Some(1)),
        ("👩🏻‍🤝‍👨🏿", Some(1)),
        ("🧑🏻‍❤️‍💋‍🧑🏿", Some(1)),
        ("🏻", None),
        (" 🏽", None),
    ]);
}

#[test]
fn a_sequence_tied_by_joiners_is_one_emoji_whether_or_not_it_is_listed() {
    check(&[
        ("👨‍👩‍👧‍👦", Some(1)),
        ("👨‍👩‍👧‍👦👩‍💻", Some(2)),
        ("👨‍👨‍👨‍👨‍👨", Some(1)),
        ("😀\u{200d}", Some(1)),
        ("🦰", Some(1)),
    ]);
}

#[test]
fn a_joiner_ties_only_pictographs() {
    check(&[
        ("😀\u{200d}1️⃣", Some(2)),
        ("1️⃣\u{200d}😀", Some(2)),
        ("😀\u{200d}🇺🇸", Some(2)),
        ("🇺🇸\u{200d}😀", Some(2)),
        ("\u{200d}😀", None),
    ]);
}

#[test]
fn a_second_joiner_or_a_selector_after_the_joiner_leaves_two_pictographs_apart() {
    check(&[
        ("😀\u{200d}\u{200d}😀", Some(2)),
        ("😀\u{200d}\u{fe0f}\u{200d}😀", Some(2)),
        ("😀\u{fe0f}\u{200d}😀", Some(1)),
    ]);
}

#[test]
fn regional_indicators_pair_into_flags_and_a_single_one_counts() {
    check(&[
        ("🇺🇸", Some(1)),
        ("🇺🇸🇬🇧", Some(2)),
        ("🇺🇸🇬", Some(2)),
        ("🇺", Some(1)),
        ("🏴󠁧󠁢󠁥󠁮󠁧󠁿", Some(1)),
    ]);
}

#[test]
fn a_keycap_is_an_emoji_only_with_its_presentation_selector() {
    check(&[
        ("1️⃣", Some(1)),
        ("#️⃣*️⃣", Some(2)),
        ("🔟", Some(1)),
        ("1\u{20e3}", None),
        ("12", None),
    ]);
}

#[test]
fn a_pictograph_counts_with_either_variation_selector_or_none() {
    check(&[
        ("❤️", Some(1)),
        ("❤", Some(1)),
        ("❤\u{fe0e}", Some(1)),
        ("©", Some(1)),
        ("™", Some(1)),
    ]);
}

#[test]
fn the_emoji_presentation_selector_makes_any_character_count() {
    check(&[
        ("1\u{fe0f}", Some(1)),
        ("a\u{fe0f}", Some(1)),
        ("\u{fe0f}", Some(1)),
        (" \u{fe0f}", Some(1)),
    ]);
}

#[test]
fn a_selector_after_an_invisible_control_does_not_make_it_count() {
    check(&[
        ("\u{200b}\u{fe0f}", None),
        ("😀\u{200b}\u{fe0f}", None),
        ("\u{ad}\u{fe0f}", None),
    ]);
}

#[test]
fn a_symbol_the_table_does_not_list_is_text() {
    check(&[("★", None)]);
}

#[test]
fn every_entry_of_the_table_is_one_emoji() {
    for e in categories(false).iter().flat_map(|c| c.emojis) {
        assert_eq!(emoji_only(e.emoji), Some(1), "{}", e.name);
    }
}

#[test]
fn every_entry_but_a_keycap_is_one_emoji_without_its_presentation_selectors() {
    let all = categories(false).iter().flat_map(|c| c.emojis);
    for e in all.filter(|e| !e.emoji.contains('\u{20e3}')) {
        let bare: String = e.emoji.chars().filter(|&c| c != '\u{fe0f}').collect();
        assert_eq!(emoji_only(&bare), Some(1), "{}", e.name);
    }
}
