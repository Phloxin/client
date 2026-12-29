//! Where one character as a person sees it ends, for cutting text short.
//!
//! This is not the whole Unicode rule. It keeps together: a base with the combining marks listed below,
//! variation selectors, skin tones, tags and keycaps; symbols joined by a zero width joiner; the two
//! letters of a flag; `\r\n`; and the parts of a Hangul syllable. Marks of scripts not listed can be cut
//! from their base.

/// Characters that always belong to the one before them.
fn extends(c: char) -> bool {
    matches!(
        c as u32,
        // Latin, Greek and Cyrillic combining marks.
        0x0300..=0x036f | 0x0483..=0x0489 | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff
        | 0xfe20..=0xfe2f
        // Hebrew and Arabic points.
        | 0x0591..=0x05bd | 0x05bf | 0x05c1..=0x05c2 | 0x05c4..=0x05c5 | 0x05c7 | 0x0610..=0x061a
        | 0x064b..=0x065f | 0x0670 | 0x06d6..=0x06dc | 0x06df..=0x06e4 | 0x06e7..=0x06e8
        | 0x06ea..=0x06ed
        // Devanagari and Bengali vowel signs.
        | 0x0900..=0x0903 | 0x093a..=0x093c | 0x093e..=0x094f | 0x0951..=0x0957 | 0x0962..=0x0963
        | 0x0981..=0x0983 | 0x09bc | 0x09be..=0x09cd | 0x09d7
        // Thai and Lao.
        | 0x0e31 | 0x0e33..=0x0e3a | 0x0e47..=0x0e4e | 0x0eb1 | 0x0eb3..=0x0ebc | 0x0ec8..=0x0ecd
        // Kana voicing marks, joiners, variation selectors, skin tones and tags.
        | 0x3099..=0x309a | 0x200c..=0x200d | 0xfe00..=0xfe0f | 0x1f3fb..=0x1f3ff
        | 0xe0020..=0xe007f | 0xe0100..=0xe01ef
    )
}

fn is_flag_letter(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

/// What a zero width joiner glues to what came before it.
fn is_pictograph(c: char) -> bool {
    matches!(c as u32, 0x2194..=0x2bff | 0x1f000..=0x1faff)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Jamo {
    Lead,
    Vowel,
    Trail,
    Open,
    Closed,
}

fn jamo(c: char) -> Option<Jamo> {
    match c as u32 {
        0x1100..=0x115f | 0xa960..=0xa97f => Some(Jamo::Lead),
        0x1160..=0x11a7 | 0xd7b0..=0xd7c6 => Some(Jamo::Vowel),
        0x11a8..=0x11ff | 0xd7cb..=0xd7fb => Some(Jamo::Trail),
        code @ 0xac00..=0xd7a3 => Some(if (code - 0xac00).is_multiple_of(28) {
            Jamo::Open
        } else {
            Jamo::Closed
        }),
        _ => None,
    }
}

fn same_syllable(before: Jamo, after: Jamo) -> bool {
    use Jamo::{Closed, Lead, Open, Trail, Vowel};
    match before {
        Lead => matches!(after, Lead | Vowel | Open | Closed),
        Vowel | Open => matches!(after, Vowel | Trail),
        Trail | Closed => after == Trail,
    }
}

/// The byte offset at which each character ends, in order.
pub(crate) fn ends(text: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, first)) = chars.next() {
        let mut last = first;
        let mut end = start + first.len_utf8();
        let mut flag_letters = usize::from(is_flag_letter(first));
        while let Some(&(at, c)) = chars.peek() {
            let joined = (last == '\r' && c == '\n')
                || (extends(c) && !matches!(first, '\r' | '\n'))
                || (last == '\u{200d}' && is_pictograph(c))
                || (flag_letters == 1 && is_flag_letter(c))
                || jamo(last)
                    .zip(jamo(c))
                    .is_some_and(|(a, b)| same_syllable(a, b));
            if !joined {
                break;
            }
            flag_letters = if is_flag_letter(c) {
                flag_letters + 1
            } else {
                0
            };
            last = c;
            end = at + c.len_utf8();
            chars.next();
        }
        ends.push(end);
    }
    ends
}
