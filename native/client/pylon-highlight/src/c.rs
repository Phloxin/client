//! C, and the core that C++ shares with it.

use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

/// What came just before, as far as naming goes.
#[derive(Clone, Copy, PartialEq)]
enum Prev {
    Other,
    /// A type or name, so that a word with `(` after it is being declared.
    Type,
    /// After `struct`, `class` and the like.
    Declares,
    Dot,
}

pub(crate) fn scan(s: &mut Scanner) {
    run(s, false);
}

pub(crate) fn run(s: &mut Scanner, cpp: bool) {
    let numbers = Numbers {
        quote_separator: true,
    };
    let mut prev = Prev::Other;
    let mut line_start = true;
    while !s.done() {
        let b = s.cur();
        let first_on_line = line_start;
        if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            line_start = false;
        }
        match b {
            b'\n' => {
                s.pos += 1;
                line_start = true;
            }
            b' ' | b'\t' | b'\r' => s.pos += 1,
            b'/' if s.peek(1) == b'/' => s.line_comment(Class::Comment),
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'#' if first_on_line => preprocessor(s),
            b'"' | b'\'' => {
                s.string();
                prev = Prev::Other;
            }
            b'0'..=b'9' => {
                s.number(numbers);
                prev = Prev::Other;
            }
            b'.' if s.peek(1).is_ascii_digit() => s.number(numbers),
            b'.' => {
                s.pos += 1;
                prev = Prev::Dot;
            }
            b'-' if s.peek(1) == b'>' => {
                s.pos += 2;
                prev = Prev::Dot;
            }
            // Pointers, references and the end of a template type.
            b'*' | b'&' | b'>' => {
                s.pos += 1;
                if prev != Prev::Type {
                    prev = Prev::Other;
                }
            }
            b':' if s.peek(1) == b':' => s.pos += 2,
            _ if is_word_start(b) => prev = word(s, cpp, prev),
            _ => {
                s.pos += 1;
                prev = Prev::Other;
            }
        }
    }
}

/// A preprocessor line, with the lines a trailing backslash joins to it.
fn preprocessor(s: &mut Scanner) {
    let mut start = s.pos;
    s.pos = s.after_blanks(s.pos + 1);
    s.push(start, start + 1, Class::Meta);
    let from = s.pos;
    let directive = s.word(b"");
    s.push_from(from, Class::Keyword);
    let include = directive == "include";
    start = s.pos;
    while !s.done() && s.cur() != b'\n' {
        match s.cur() {
            b'/' if s.peek(1) == b'/' => {
                s.push_from(start, Class::Meta);
                s.line_comment(Class::Comment);
                return;
            }
            b'/' if s.peek(1) == b'*' => {
                s.push_from(start, Class::Meta);
                s.block_comment(2, "*/");
                start = s.pos;
            }
            b'\\' if s.peek(1) == b'\r' && s.peek(2) == b'\n' => s.pos += 3,
            b'\\' => s.skip_escape(),
            quote @ (b'"' | b'\'' | b'<') if quote != b'<' || include => {
                s.push_from(start, Class::Meta);
                let from = s.pos;
                let close = if quote == b'<' { b'>' } else { quote };
                s.pos += 1;
                // Unlike elsewhere, a quote left open here ends with the line:
                // `#error` takes any text.
                while !s.done() && s.cur() != b'\n' {
                    let b = s.cur();
                    if b == b'\\' {
                        s.skip_escape();
                        continue;
                    }
                    s.pos += 1;
                    if b == close {
                        break;
                    }
                }
                s.push_from(from, Class::String);
                start = s.pos;
            }
            _ => s.pos += 1,
        }
    }
    s.push_from(start, Class::Meta);
}

fn word(s: &mut Scanner, cpp: bool, prev: Prev) -> Prev {
    let start = s.pos;
    let w = s.word(b"");

    // `L"wide"`, `u8'c'`, and in C++ `R"(raw)"`.
    if matches!(s.cur(), b'"' | b'\'') {
        if cpp && s.cur() == b'"' && matches!(w, "R" | "LR" | "uR" | "UR" | "u8R") {
            crate::cpp::raw_string(s, start);
            return Prev::Other;
        }
        if matches!(w, "L" | "u" | "U" | "u8") {
            s.string_from(start);
            return Prev::Other;
        }
    }

    if prev != Prev::Dot {
        let found = if cpp { crate::cpp::reserved(w) } else { None };
        if let Some(class) = found.or_else(|| reserved(w)) {
            s.push_from(start, class);
            return match w {
                "struct" | "union" | "enum" => Prev::Declares,
                "class" | "namespace" | "concept" | "new" if cpp => Prev::Declares,
                _ if class == Class::Type => Prev::Type,
                "auto" | "constexpr" => Prev::Type,
                _ => Prev::Other,
            };
        }
        if w.ends_with("_t") {
            s.push_from(start, Class::Type);
            return Prev::Type;
        }
    }
    let call = s.at(s.after_blanks(s.pos)) == b'(';
    if prev == Prev::Declares || (call && prev == Prev::Type) {
        s.push_from(start, Class::Title);
        return Prev::Other;
    }
    Prev::Type
}

fn reserved(w: &str) -> Option<Class> {
    Some(match w {
        "break" | "case" | "continue" | "default" | "do" | "else" | "enum" | "for" | "goto"
        | "if" | "return" | "sizeof" | "struct" | "switch" | "typedef" | "union" | "while"
        | "_Alignas" | "_Alignof" | "_Atomic" | "_Generic" | "_Noreturn" | "_Static_assert"
        | "_Thread_local" => Class::Keyword,
        "auto" | "char" | "const" | "double" | "extern" | "float" | "inline" | "int" | "long"
        | "register" | "restrict" | "short" | "signed" | "static" | "unsigned" | "void"
        | "volatile" | "bool" | "_Bool" | "_Complex" | "FILE" => Class::Type,
        "true" | "false" | "NULL" => Class::Literal,
        "std" | "stdin" | "stdout" | "stderr" | "printf" | "fprintf" | "sprintf" | "snprintf"
        | "scanf" | "sscanf" | "puts" | "fputs" | "putchar" | "getchar" | "malloc" | "calloc"
        | "realloc" | "free" | "memcpy" | "memmove" | "memset" | "memcmp" | "strlen" | "strcmp"
        | "strncmp" | "strcpy" | "strncpy" | "strcat" | "strchr" | "strstr" | "fopen"
        | "fclose" | "fread" | "fwrite" | "fgets" | "exit" | "abort" | "assert" => Class::Builtin,
        _ => return None,
    })
}
