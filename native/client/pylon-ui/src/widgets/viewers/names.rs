//! A file's name and size as text.

use crate::emoji_text::emoji_ranges;

/// A name's base and its extension with the dot, or "". A name that starts with its only dot (`.env`)
/// is all name, and a trailing dot has nothing after it to call an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => name.split_at(dot),
        _ => (name, ""),
    }
}

/// What follows the last dot, in lower case.
pub(super) fn extension(name: &str) -> String {
    name.rfind('.')
        .map(|dot| name[dot + 1..].to_lowercase())
        .unwrap_or_default()
}

/// Marks that belong to the letter before them, so that a cut never leaves one without its letter or a
/// letter without its accent.
fn joins_the_letter_before(c: char) -> bool {
    matches!(c,
        '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{20d0}'..='\u{20ff}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{200d}' | '\u{1f3fb}'..='\u{1f3ff}')
}

/// The name cut in the middle, with its extension whole, to the longest that `fits`. When nothing but
/// the extension fits, that is what is left.
pub fn middle_ellipsis(name: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(name) {
        return name.to_owned();
    }
    let (base, ext) = split_extension(name);
    // Half of a flag or of a keycap is another sign: no cut falls inside an emoji.
    let emoji: Vec<_> = emoji_ranges(base).collect();
    let in_emoji = |at| emoji.iter().any(|one| one.start < at && at < one.end);
    let mut ends = Vec::with_capacity(base.len());
    let mut before = None;
    for (at, c) in base.char_indices() {
        if !joins_the_letter_before(c) && before != Some('\u{200d}') && !in_emoji(at) {
            ends.push(at);
        }
        before = Some(c);
    }
    let cut = |letters: usize| {
        let end = ends.get(letters).copied().unwrap_or(0);
        format!("{}…{ext}", &base[..end])
    };
    let (mut low, mut high) = (0, ends.len().saturating_sub(1));
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(&cut(middle)) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    cut(low)
}

/// A size as people read it.
pub fn size_text(bytes: u64) -> String {
    if bytes < 1 << 10 {
        return format!("{bytes} B");
    }
    let (unit_bytes, unit) = match bytes {
        0..0x10_0000 => (1u128 << 10, "KB"),
        0x10_0000..0x4000_0000 => (1 << 20, "MB"),
        _ => (1 << 30, "GB"),
    };
    // Whole numbers, half going up, so that no rounding of a float decides a digit.
    let bytes = u128::from(bytes);
    if bytes >= 100 * unit_bytes {
        format!("{} {unit}", (bytes + unit_bytes / 2) / unit_bytes)
    } else {
        let tenths = (bytes * 10 + unit_bytes / 2) / unit_bytes;
        format!("{}.{} {unit}", tenths / 10, tenths % 10)
    }
}
