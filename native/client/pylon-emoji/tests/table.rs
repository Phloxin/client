use std::collections::HashSet;

use pylon_emoji::{Emoji, categories};

fn chars_of(emojis: &[Emoji]) -> Vec<&str> {
    emojis.iter().map(|e| e.emoji).collect()
}

#[test]
fn nine_categories_come_in_tab_order_with_their_names_icons_and_sizes() {
    let tabs: Vec<_> = categories(false)
        .iter()
        .map(|c| (c.slug, c.name, c.icon, c.emojis.len()))
        .collect();
    assert_eq!(
        tabs,
        [
            ("smileys_emotion", "Smileys & Emotion", "😀", 171),
            ("people_body", "People & Body", "👋", 388),
            ("animals_nature", "Animals & Nature", "🐵", 160),
            ("food_drink", "Food & Drink", "🍔", 131),
            ("travel_places", "Travel & Places", "✈️", 219),
            ("activities", "Activities", "⚽", 85),
            ("objects", "Objects", "💡", 266),
            ("symbols", "Symbols", "❤️", 224),
            ("flags", "Flags", "🏁", 270),
        ]
    );
}

#[test]
fn entries_keep_their_order_name_and_slug() {
    let first = &categories(false)[0].emojis[..3];
    assert_eq!(chars_of(first), ["😀", "😃", "😄"]);
    assert_eq!(first[1].name, "grinning face with big eyes");
    assert_eq!(first[1].slug, "grinning_face_with_big_eyes");
}

#[test]
fn no_emoji_and_no_slug_is_listed_twice_and_none_is_empty() {
    let mut emojis = HashSet::new();
    let mut slugs = HashSet::new();
    for e in categories(false).iter().flat_map(|c| c.emojis) {
        assert!(!e.emoji.is_empty() && !e.name.is_empty() && !e.slug.is_empty());
        assert!(emojis.insert(e.emoji), "{} twice", e.emoji);
        assert!(slugs.insert(e.slug), "{} twice", e.slug);
    }
    assert_eq!(emojis.len(), 1914);
}

#[test]
fn without_flag_glyphs_only_the_flags_that_need_no_letters_remain() {
    let flags = categories(true).last().unwrap();
    assert_eq!(flags.slug, "flags");
    assert_eq!(
        chars_of(flags.emojis),
        ["🏁", "🚩", "🎌", "🏴", "🏳️", "🏳️‍🌈", "🏳️‍⚧️", "🏴‍☠️"]
    );
}

#[test]
fn without_flag_glyphs_every_other_category_is_unchanged() {
    let full = categories(false);
    let reduced = categories(true);
    assert_eq!(full.len(), reduced.len());
    assert_eq!(full[..full.len() - 1], reduced[..reduced.len() - 1]);
}
