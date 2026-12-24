//! Character classes and string helpers with the meaning the dialect gives them, which is the meaning a
//! browser's regular expressions give them and not always the one `char`'s methods give.

/// Whitespace: the ASCII ones, the Unicode spaces, both line separators and the byte order mark.
/// U+0085 is not one.
pub(crate) fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

pub(crate) fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

pub(crate) fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(crate) fn trim(s: &str) -> &str {
    s.trim_matches(is_space)
}

pub(crate) fn trim_start(s: &str) -> &str {
    s.trim_start_matches(is_space)
}

pub(crate) fn trim_end(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// The character starting at byte `at`, which is a character boundary.
pub(crate) fn char_at(s: &str, at: usize) -> Option<char> {
    s.get(at..).and_then(|rest| rest.chars().next())
}

/// The end of the run of `byte` (ASCII) that starts at `at`; `at` when there is none.
pub(crate) fn run_end(s: &str, at: usize, byte: u8) -> usize {
    let bytes = s.as_bytes();
    let mut i = at;
    while i < bytes.len() && bytes[i] == byte {
        i += 1;
    }
    i
}

/// `\r\n` and a lone `\r` become a newline, form feeds go, a tab is four spaces.
pub(crate) fn preprocess(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\u{c}' => {}
            '\t' => out.push_str("    "),
            other => out.push(other),
        }
    }
    out
}

/// Every run of whitespace becomes one space, and none is left at either end.
pub(crate) fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split(is_space).filter(|word| !word.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}
