//! Caret stops inside plain text: one stop per character as a person sees it (Unicode's extended
//! grapheme clusters), so a flag, a family emoji or a letter with its accents is one step.

use super::grapheme_table::{CONSONANT, CONTROL, EXTEND, PICTOGRAPH, PREPEND, SPACING_MARK};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Other,
    Control,
    Extend,
    Joiner,
    SpacingMark,
    Prepend,
    Flag,
    Pictograph,
    Consonant,
    HangulLead,
    HangulVowel,
    HangulTrail,
    HangulOpen,
    HangulClosed,
}

fn within(c: u32, table: &[(u32, u32)]) -> bool {
    let after = table.partition_point(|&(first, _)| first <= c);
    after > 0 && c <= table[after - 1].1
}

fn class(c: char) -> Class {
    let code = c as u32;
    match code {
        0x20..=0x7e => return Class::Other,
        0x00..=0x1f | 0x7f => return Class::Control,
        0x200d => return Class::Joiner,
        0x1100..=0x115f | 0xa960..=0xa97c => return Class::HangulLead,
        0x1160..=0x11a7 | 0xd7b0..=0xd7c6 | 0x16d63 | 0x16d67..=0x16d6a => {
            return Class::HangulVowel;
        }
        0x11a8..=0x11ff | 0xd7cb..=0xd7fb => return Class::HangulTrail,
        0xac00..=0xd7a3 => {
            return if (code - 0xac00).is_multiple_of(28) {
                Class::HangulOpen
            } else {
                Class::HangulClosed
            };
        }
        // Chinese characters and kana, by far the most common of what is left.
        0x4e00..=0x9fff | 0x3041..=0x3096 | 0x30a1..=0x30fa => return Class::Other,
        0x1f1e6..=0x1f1ff => return Class::Flag,
        _ => {}
    }
    for (table, class) in [
        (EXTEND, Class::Extend),
        (SPACING_MARK, Class::SpacingMark),
        (PICTOGRAPH, Class::Pictograph),
        (CONSONANT, Class::Consonant),
        (CONTROL, Class::Control),
        (PREPEND, Class::Prepend),
    ] {
        if within(code, table) {
            return class;
        }
    }
    Class::Other
}

/// The signs that join the consonants around them into one conjunct.
fn links_consonants(c: char) -> bool {
    matches!(
        c as u32,
        0x94d
            | 0x9cd
            | 0xacd
            | 0xb4d
            | 0xc4d
            | 0xd4d
            | 0x1039
            | 0x17d2
            | 0x1a60
            | 0x1b44
            | 0x1bab
            | 0x1cf5
            ..=0x1cf6
                | 0xa9c0
                | 0xaaf6
                | 0x10a3f
                | 0x11133
                | 0x113d0
                | 0x1193e
                | 0x11a3a
                | 0x11a47
                | 0x11a99
                | 0x11f42
    )
}

/// The end of the character that starts at `at`, which must itself be a caret stop.
pub(in crate::widgets) fn next(text: &str, at: usize) -> usize {
    let mut chars = text[at..].char_indices();
    let Some((_, first)) = chars.next() else {
        return text.len();
    };
    if text[at..].starts_with("\r\n") {
        return at + 2;
    }
    let mut before = class(first);
    let mut flags = usize::from(before == Class::Flag);
    // A picture followed only by marks so far: a joiner then glues the next picture on.
    let mut picture = before == Class::Pictograph;
    let mut joined_picture = false;
    // A consonant followed only by marks so far, and whether one of them links.
    let mut consonant = before == Class::Consonant;
    let mut linked = false;
    for (offset, c) in chars {
        let this = class(c);
        let joins = match (before, this) {
            (Class::Control, _) | (_, Class::Control) => false,
            (_, Class::Extend | Class::Joiner | Class::SpacingMark) => true,
            (Class::Prepend, _) => true,
            (
                Class::HangulLead,
                Class::HangulLead | Class::HangulVowel | Class::HangulOpen | Class::HangulClosed,
            )
            | (Class::HangulVowel | Class::HangulOpen, Class::HangulVowel | Class::HangulTrail)
            | (Class::HangulTrail | Class::HangulClosed, Class::HangulTrail) => true,
            (_, Class::Consonant) => consonant && linked,
            (Class::Joiner, Class::Pictograph) => joined_picture,
            (Class::Flag, Class::Flag) => flags % 2 == 1,
            _ => false,
        };
        if !joins {
            return at + offset;
        }
        flags = if this == Class::Flag { flags + 1 } else { 0 };
        joined_picture = this == Class::Joiner && picture;
        picture = this == Class::Pictograph || (picture && this == Class::Extend);
        match this {
            Class::Consonant => (consonant, linked) = (true, false),
            // The joiner that asks for no conjunct.
            Class::Extend if c == '\u{200c}' => consonant = false,
            Class::Extend | Class::Joiner => linked |= links_consonants(c),
            _ => consonant = false,
        }
        before = this;
    }
    text.len()
}

/// Whether a character always starts here, whatever stands before it (but a `Prepend` sign).
fn always_starts(class: Class) -> bool {
    matches!(class, Class::Other | Class::Control)
}

/// A caret stop at or before `at` that can be told without reading the whole text.
fn sure_stop(text: &str, at: usize) -> usize {
    let mut found = None;
    for (offset, c) in text[..at].char_indices().rev() {
        let this = class(c);
        if let Some(found) = found
            && this != Class::Prepend
            && c != '\r'
        {
            return found;
        }
        found = always_starts(this).then_some(offset);
    }
    0
}

/// The start of the character that ends at (or holds) `at`.
pub(in crate::widgets) fn previous(text: &str, at: usize) -> usize {
    let mut stop = sure_stop(text, at);
    loop {
        let end = next(text, stop);
        if end >= at || end == stop {
            return stop;
        }
        stop = end;
    }
}

/// Whether a caret may stand at `at`.
pub(in crate::widgets) fn is_stop(text: &str, at: usize) -> bool {
    if at == 0 || at == text.len() {
        return true;
    }
    text.is_char_boundary(at) && next(text, previous(text, at)) == at
}
