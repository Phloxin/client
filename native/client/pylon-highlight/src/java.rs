use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

/// What came just before, as far as naming goes.
#[derive(Clone, Copy, PartialEq)]
enum Prev {
    Other,
    /// A type or name, so that a word with `(` after it is being declared.
    Type,
    /// After `class`, `extends` and the like.
    Declares,
    Dot,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut prev = Prev::Other;
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => s.pos += 1,
            b'/' if s.peek(1) == b'/' => s.line_comment(Class::Comment),
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'"' if s.starts("\"\"\"") => {
                text_block(s);
                prev = Prev::Other;
            }
            b'"' | b'\'' => {
                s.string();
                prev = Prev::Other;
            }
            b'0'..=b'9' => {
                s.number(Numbers::default());
                prev = Prev::Other;
            }
            b'.' if s.peek(1).is_ascii_digit() => s.number(Numbers::default()),
            b'@' if is_word_start(s.peek(1)) => {
                s.pos += 1;
                let name = s.word(b".");
                let class = if name == "interface" {
                    prev = Prev::Declares;
                    Class::Keyword
                } else {
                    prev = Prev::Other;
                    Class::Meta
                };
                s.push_from(start, class);
            }
            b'.' => {
                s.pos += 1;
                prev = Prev::Dot;
            }
            // Ends of generic and array types.
            b'>' | b']' | b'[' => {
                s.pos += 1;
                prev = Prev::Type;
            }
            _ if is_word_start(b) => prev = word(s, prev),
            _ => {
                s.pos += 1;
                prev = Prev::Other;
            }
        }
    }
}

fn text_block(s: &mut Scanner) {
    let start = s.pos;
    s.pos += 3;
    while !s.done() && !s.starts("\"\"\"") {
        if s.cur() == b'\\' {
            s.skip_escape();
        } else {
            s.pos += 1;
        }
    }
    s.pos = (s.pos + 3).min(s.bytes.len());
    s.push_from(start, Class::String);
}

fn word(s: &mut Scanner, prev: Prev) -> Prev {
    let start = s.pos;
    let w = s.word(b"$");
    if prev != Prev::Dot
        && let Some(class) = reserved(w)
    {
        s.push_from(start, class);
        return match w {
            "class" | "interface" | "enum" | "record" | "extends" | "implements" | "new" => {
                Prev::Declares
            }
            _ if class == Class::Type => Prev::Type,
            _ => Prev::Other,
        };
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
        "abstract" | "assert" | "break" | "case" | "catch" | "class" | "const" | "continue"
        | "default" | "do" | "else" | "enum" | "extends" | "final" | "finally" | "for" | "goto"
        | "if" | "implements" | "import" | "instanceof" | "interface" | "native" | "new"
        | "non-sealed" | "package" | "permits" | "private" | "protected" | "public" | "record"
        | "return" | "sealed" | "static" | "strictfp" | "switch" | "synchronized" | "throw"
        | "throws" | "transient" | "try" | "var" | "volatile" | "while" | "yield" => Class::Keyword,
        "boolean" | "byte" | "char" | "double" | "float" | "int" | "long" | "short" | "void" => {
            Class::Type
        }
        "true" | "false" | "null" => Class::Literal,
        "this" | "super" => Class::Builtin,
        _ => return None,
    })
}
