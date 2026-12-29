use pylon_emoji::search;

fn found(query: &str) -> Vec<&'static str> {
    search(query, false).iter().map(|e| e.emoji).collect()
}

#[test]
fn every_word_must_match_in_any_order() {
    assert_eq!(found("red heart"), ["❤️"]);
    assert_eq!(found("heart red"), ["❤️"]);
    assert_eq!(found("grinning big"), ["😃"]);
}

#[test]
fn the_case_of_the_query_and_extra_whitespace_do_not_matter() {
    assert_eq!(found("  GRINNING \t\n BIG "), ["😃"]);
}

#[test]
fn a_query_without_a_word_finds_nothing() {
    assert_eq!(found(""), [""; 0]);
    assert_eq!(found("  \t "), [""; 0]);
}

#[test]
fn a_word_no_name_or_slug_contains_finds_nothing() {
    assert_eq!(found("zzzz"), [""; 0]);
    assert_eq!(found("heart zzzz"), [""; 0]);
}

#[test]
fn a_word_may_match_inside_a_name_or_slug() {
    assert_eq!(found("thumbs"), ["👍", "👎"]);
    assert_eq!(found("umbs"), ["👍", "👎"]);
}

#[test]
fn a_word_may_match_the_slug_where_the_name_has_none_of_it() {
    // Only slugs hold underscores.
    assert_eq!(search("_face", false).len(), 98);
    // The names write these two with capitals.
    assert_eq!(found("united states"), ["🇺🇸"]);
}

#[test]
fn a_name_with_an_accented_capital_is_found_only_through_its_unaccented_slug() {
    assert_eq!(found("aland"), ["🇦🇽", "🇳🇿"]);
    assert_eq!(found("åland"), [""; 0]);
    assert_eq!(found("Åland"), [""; 0]);
}

#[test]
fn a_name_outside_ascii_is_matched_as_written() {
    assert_eq!(found("o’clock ten"), ["🕙"]);
}

#[test]
fn results_keep_the_order_of_the_categories() {
    assert_eq!(found("rainbow"), ["🌈", "🏳️‍🌈"]);
    let flags = found("flag");
    assert_eq!(flags.len(), 275);
    assert_eq!(flags[..6], ["⛳", "📫", "📪", "📬", "📭", "🏁"]);
}

#[test]
fn without_flag_glyphs_a_search_does_not_find_them() {
    let reduced = |query| {
        search(query, true)
            .iter()
            .map(|e| e.emoji)
            .collect::<Vec<_>>()
    };
    assert_eq!(found("england"), ["🏴󠁧󠁢󠁥󠁮󠁧󠁿"]);
    assert_eq!(reduced("england"), [""; 0]);
    assert_eq!(found("flag united"), ["🇦🇪", "🇬🇧", "🇺🇳", "🇺🇸"]);
    assert_eq!(reduced("flag united"), [""; 0]);
    assert_eq!(reduced("flag").len(), 13);
    assert_eq!(reduced("pirate"), ["🏴‍☠️"]);
}
