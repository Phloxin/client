#![allow(dead_code)]

use pylon_highlight::{Class, Language, highlight};

/// The tokens of a source as (text, class) pairs.
pub fn tokens(language: Language, source: &str) -> Vec<(&str, Class)> {
    highlight(language, source)
        .into_iter()
        .map(|t| (&source[t.range], t.class))
        .collect()
}

#[track_caller]
pub fn check(language: Language, source: &str, expected: &[(&str, Class)]) {
    assert_eq!(tokens(language, source), expected, "source: {source:?}");
}
