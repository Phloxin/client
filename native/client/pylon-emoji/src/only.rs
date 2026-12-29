//! Whether a text is nothing but emoji, counted as they are seen.
//!
//! A text is split the way grapheme clusters split emoji: a base character, what attaches
//! to it (variation selectors, skin tones, tags, the keycap mark) and, between pictographs,
//! whatever a zero width joiner ties on. So a family, a toned hand or a sequence newer than
//! the table is one emoji. A cluster is an emoji when its base is a pictograph of the table
//! or half a flag, or when it asks for emoji presentation with U+FE0F.

use std::sync::OnceLock;

use crate::{is_regional_indicator, is_space, is_tag, table};

const JOINER: char = '\u{200d}';
const EMOJI_PRESENTATION: char = '\u{fe0f}';

/// The number of emoji in `text`, or `None` when it holds none or anything besides emoji
/// and whitespace.
pub fn emoji_only(text: &str) -> Option<usize> {
    let mut chars = text.chars().peekable();
    let mut count = 0;
    while let Some(base) = chars.next() {
        if is_space(base) {
            continue;
        }
        // Nothing attaches to an invisible control, so a selector after one cannot make it
        // an emoji.
        if is_invisible_control(base) {
            return None;
        }
        let regional = is_regional_indicator(base);
        if regional {
            // Two indicators make one flag; a third starts the next.
            chars.next_if(|&c| is_regional_indicator(c));
        }
        let pictograph = is_pictograph(base);
        let mut presented = base == EMOJI_PRESENTATION;
        // A joiner ties the next pictograph only when it follows a pictograph and what is
        // attached to that one: a second joiner, or anything else after it, unties it.
        let mut open = pictograph;
        let mut joining = false;
        while let Some(c) = chars.next_if(|&c| attaches(c) || (joining && is_pictograph(c))) {
            presented |= c == EMOJI_PRESENTATION;
            if c == JOINER {
                joining = open;
                open = false;
            } else {
                open |= joining && is_pictograph(c);
                joining = false;
            }
        }
        if !(pictograph || regional || presented) {
            return None;
        }
        count += 1;
    }
    (count > 0).then_some(count)
}

/// Controls and the format characters that stand alone: soft hyphen, zero width space,
/// direction marks and their kin.
fn is_invisible_control(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fff0}'..='\u{fffb}'
        )
}

/// Whether `c` belongs to the cluster of the character before it.
fn attaches(c: char) -> bool {
    matches!(
        c,
        JOINER
            | '\u{fe0e}'
            | EMOJI_PRESENTATION
            | '\u{20e3}' // keycap mark
            | '\u{1f3fb}'..='\u{1f3ff}' // skin tones
    ) || is_tag(c)
}

/// Whether `c` draws a picture of its own in one of the table's sequences. The digits and
/// signs of the keycaps and the two halves of flags do not count as such.
fn is_pictograph(c: char) -> bool {
    static PICTOGRAPHS: OnceLock<Vec<char>> = OnceLock::new();
    let pictographs = PICTOGRAPHS.get_or_init(|| {
        let mut all: Vec<char> = table::CATEGORIES
            .iter()
            .flat_map(|category| category.emojis)
            .flat_map(|e| e.emoji.chars())
            .filter(|&c| !c.is_ascii() && !attaches(c) && !is_regional_indicator(c))
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    });
    pictographs.binary_search(&c).is_ok()
}
