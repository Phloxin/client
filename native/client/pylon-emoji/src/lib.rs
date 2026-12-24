//! The emoji the client knows: the picker's categories, its search, and the test for a
//! message that is nothing but emoji.

use std::sync::OnceLock;

mod only;
// Generated: formatting it would make it differ from what the generator writes.
#[rustfmt::skip]
mod table;

pub use only::emoji_only;

/// One emoji the picker offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Emoji {
    /// The characters to insert.
    pub emoji: &'static str,
    /// What the picker calls it, such as `grinning face`.
    pub name: &'static str,
    /// Its identifier, such as `grinning_face`; no two entries share one.
    pub slug: &'static str,
}

/// A tab of the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Category {
    pub slug: &'static str,
    pub name: &'static str,
    /// The emoji shown on the tab.
    pub icon: &'static str,
    pub emojis: &'static [Emoji],
}

const fn entry(emoji: &'static str, name: &'static str, slug: &'static str) -> Emoji {
    Emoji { emoji, name, slug }
}

/// The picker's categories in the order of its tabs.
///
/// `without_flag_glyphs` is for a system whose emoji font draws country and subdivision
/// flags as letters (Windows): those flags are then left out.
pub fn categories(without_flag_glyphs: bool) -> &'static [Category] {
    if !without_flag_glyphs {
        return table::CATEGORIES;
    }
    static FLAGS: OnceLock<Vec<Emoji>> = OnceLock::new();
    static CATEGORIES: OnceLock<Vec<Category>> = OnceLock::new();
    CATEGORIES.get_or_init(|| {
        table::CATEGORIES
            .iter()
            .map(|&category| {
                if category.slug != "flags" {
                    return category;
                }
                let emojis = FLAGS.get_or_init(|| {
                    let drawable = |e: &&Emoji| !e.emoji.chars().any(is_flag_letter);
                    category.emojis.iter().filter(drawable).copied().collect()
                });
                Category { emojis, ..category }
            })
            .collect()
    })
}

/// The emoji whose name or slug contains every whitespace-separated word of `query`, in
/// the picker's order. A query without a word finds nothing.
///
/// The query is lowercased; names and slugs are compared as they are written, so a capital
/// letter in a name is matched only through the slug.
pub fn search(query: &str, without_flag_glyphs: bool) -> Vec<&'static Emoji> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split(is_space).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Vec::new();
    }
    categories(without_flag_glyphs)
        .iter()
        .flat_map(|category| category.emojis)
        .filter(|e| {
            words
                .iter()
                .all(|word| e.name.contains(word) || e.slug.contains(word))
        })
        .collect()
}

/// A regional indicator (half of a country flag) or a tag character (the region of a
/// subdivision flag).
fn is_flag_letter(c: char) -> bool {
    is_regional_indicator(c) || is_tag(c)
}

fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

fn is_tag(c: char) -> bool {
    matches!(c, '\u{e0020}'..='\u{e007f}')
}

/// Whitespace as the message and search rules count it: the byte order mark is one, the
/// next-line control is not.
fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}
