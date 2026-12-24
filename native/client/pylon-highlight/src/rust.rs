use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

/// What the word before says about the next one.
#[derive(Clone, Copy, PartialEq)]
enum Expect {
    Nothing,
    /// After `fn`, `struct` and the like.
    Name,
    /// After `let`.
    Binding,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut expect = Expect::Nothing;
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => s.pos += 1,
            _ if is_word_start(b) => expect = word(s, expect),
            _ => {
                expect = Expect::Nothing;
                match b {
                    b'/' if s.peek(1) == b'/' => s.line_comment(Class::Comment),
                    b'/' if s.peek(1) == b'*' => nested_comment(s),
                    b'#' if s.peek(1) == b'[' || (s.peek(1) == b'!' && s.peek(2) == b'[') => {
                        attribute(s)
                    }
                    b'"' => s.string(),
                    b'\'' => quote(s, start),
                    b'0'..=b'9' => s.number(Numbers::default()),
                    _ => s.pos += 1,
                }
            }
        }
    }
}

fn nested_comment(s: &mut Scanner) {
    let start = s.pos;
    let mut depth = 0u32;
    while !s.done() {
        if s.starts("/*") {
            depth += 1;
            s.pos += 2;
        } else if s.starts("*/") {
            depth -= 1;
            s.pos += 2;
            if depth == 0 {
                break;
            }
        } else {
            s.pos += 1;
        }
    }
    s.push_from(start, Class::Comment);
}

fn attribute(s: &mut Scanner) {
    let mut start = s.pos;
    let mut depth = 0u32;
    while !s.done() {
        match s.cur() {
            b'"' => {
                s.push_from(start, Class::Meta);
                s.string();
                start = s.pos;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    s.pos += 1;
                    break;
                }
            }
            _ => {}
        }
        s.pos += 1;
    }
    s.push_from(start, Class::Meta);
}

/// A `'`: a character literal, or else a lifetime or loop label. `start` is
/// where the token begins, before any prefix.
fn quote(s: &mut Scanner, start: usize) {
    let inside = s.pos + 1;
    if s.at(inside) == b'\\' {
        // The longest escape is `\u{10FFFF}`. The byte after the backslash
        // is part of it even when it is a quote.
        let close = (inside + 2..inside + 12).find(|&i| s.at(i) == b'\'');
        if let Some(close) = close {
            s.pos = close + 1;
            s.push_from(start, Class::String);
            return;
        }
    } else if let Some(c) = s.src.get(inside..).and_then(|rest| rest.chars().next()) {
        let close = inside + c.len_utf8();
        if c != '\'' && c != '\n' && s.at(close) == b'\'' {
            s.pos = close + 1;
            s.push_from(start, Class::String);
            return;
        }
        if is_word_start(s.at(inside)) {
            s.pos = inside;
            s.word(b"");
            s.push_from(start, Class::Symbol);
            return;
        }
    }
    s.pos = inside;
}

/// `r"..."`, `r#"..."#` and their byte and C forms: no escapes, closed by a
/// quote and as many `#` as opened it. False for a raw identifier.
fn raw_string(s: &mut Scanner, start: usize) -> bool {
    let mut at = s.pos;
    while s.at(at) == b'#' {
        at += 1;
    }
    let hashes = at - s.pos;
    if s.at(at) != b'"' {
        return false;
    }
    at += 1;
    while at < s.bytes.len() {
        if s.bytes[at] == b'"' {
            let found = s.bytes[at + 1..]
                .iter()
                .take(hashes)
                .take_while(|&&b| b == b'#')
                .count();
            if found == hashes {
                at += 1 + hashes;
                break;
            }
        }
        at += 1;
    }
    s.pos = at.min(s.bytes.len());
    s.push_from(start, Class::String);
    true
}

fn word(s: &mut Scanner, expect: Expect) -> Expect {
    let start = s.pos;
    let w = s.word(b"");

    match (w, s.cur()) {
        ("r" | "br" | "cr", b'"' | b'#') => {
            if raw_string(s, start) {
                return Expect::Nothing;
            }
            // A raw identifier: a name, though it may spell a keyword.
            if w == "r" && is_word_start(s.peek(1)) {
                s.pos += 1;
                s.word(b"");
                return Expect::Nothing;
            }
        }
        ("b" | "c", b'"') => {
            s.string_from(start);
            return Expect::Nothing;
        }
        ("b", b'\'') => {
            quote(s, start);
            return Expect::Nothing;
        }
        _ => {}
    }

    // A macro call: the `!` belongs to the name.
    if s.cur() == b'!' && s.peek(1) != b'=' {
        let next = s.after_blanks(s.pos + 1);
        if matches!(s.at(next), b'(' | b'[' | b'{') || w == "macro_rules" {
            s.pos += 1;
            s.push_from(start, Class::Builtin);
            return Expect::Name;
        }
    }

    if let Some(class) = reserved(w) {
        s.push_from(start, class);
        return match w {
            "fn" | "struct" | "enum" | "trait" | "type" | "union" => Expect::Name,
            "let" => Expect::Binding,
            "mut" => expect,
            _ => Expect::Nothing,
        };
    }
    let next = s.at(s.after_blanks(s.pos));
    if expect == Expect::Name || next == b'(' {
        s.push_from(start, Class::Title);
    } else if expect == Expect::Binding && is_bound(s) {
        s.push_from(start, Class::Variable);
    }
    Expect::Nothing
}

/// What follows is `=`, `;` or a type: the word before is a new variable, not
/// part of a pattern or a path.
fn is_bound(s: &Scanner) -> bool {
    let at = s.after_blanks(s.pos);
    matches!(s.at(at), b'=' | b';') || (s.at(at) == b':' && s.at(at + 1) != b':')
}

fn reserved(w: &str) -> Option<Class> {
    Some(match w {
        "as" | "async" | "await" | "break" | "const" | "continue" | "crate" | "dyn" | "else"
        | "enum" | "extern" | "fn" | "for" | "if" | "impl" | "in" | "let" | "loop" | "match"
        | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "self" | "Self" | "static"
        | "struct" | "super" | "trait" | "type" | "union" | "unsafe" | "use" | "where"
        | "while" | "yield" => Class::Keyword,
        "true" | "false" | "Some" | "None" | "Ok" | "Err" => Class::Literal,
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
        | "usize" | "f32" | "f64" | "bool" | "char" | "str" | "String" | "Vec" | "Option"
        | "Result" | "Box" => Class::Type,
        "Copy" | "Send" | "Sized" | "Sync" | "Unpin" | "Drop" | "Fn" | "FnMut" | "FnOnce"
        | "Clone" | "Debug" | "Default" | "PartialEq" | "PartialOrd" | "Eq" | "Ord" | "Hash"
        | "AsRef" | "AsMut" | "Into" | "From" | "Iterator" | "IntoIterator" | "Extend"
        | "ToOwned" | "ToString" | "drop" => Class::Builtin,
        _ => return None,
    })
}
