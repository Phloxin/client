use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

/// A string that can be left for a `{...}` hole and come back to.
#[derive(Clone, Copy)]
struct Quoted {
    /// `@"..."`: a quote is doubled and a backslash is just a character.
    verbatim: bool,
    interpolated: bool,
}

struct Hole {
    string: Quoted,
    braces: u32,
}

/// What came just before, as far as naming goes.
#[derive(Clone, Copy, PartialEq)]
enum Prev {
    Other,
    /// A type or name, so that a word with `(` after it is being declared.
    Type,
    /// After `class`, `record` and the like.
    Declares,
    Dot,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut holes: Vec<Hole> = Vec::new();
    let mut prev = Prev::Other;
    let mut line_start = true;
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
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
            b'#' if first_on_line => {
                s.pos = s.after_blanks(s.pos + 1);
                s.push(start, start + 1, Class::Meta);
                let from = s.pos;
                s.word(b"");
                s.push_from(from, Class::Keyword);
                s.line_comment(Class::Meta);
            }
            b'"' | b'@' | b'$' => {
                if !string(s, &mut holes) {
                    s.pos += 1;
                }
                prev = Prev::Other;
            }
            b'\'' => {
                s.string();
                prev = Prev::Other;
            }
            b'0'..=b'9' => {
                s.number(Numbers::default());
                prev = Prev::Other;
            }
            b'.' if s.peek(1).is_ascii_digit() => s.number(Numbers::default()),
            b'{' => {
                if let Some(hole) = holes.last_mut() {
                    hole.braces += 1;
                }
                s.pos += 1;
                prev = Prev::Other;
            }
            b'}' => {
                s.pos += 1;
                prev = Prev::Other;
                match holes.last_mut() {
                    Some(Hole { braces: 0, string }) => {
                        let string = *string;
                        holes.pop();
                        body(s, s.pos, string, &mut holes);
                    }
                    Some(hole) => hole.braces -= 1,
                    None => {}
                }
            }
            b'.' => {
                s.pos += 1;
                // A namespace's name goes on past its dots.
                if prev != Prev::Declares {
                    prev = Prev::Dot;
                }
            }
            b'>' | b']' | b'[' | b'?' => {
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

/// Any form of string that starts here. False if the `@` or `$` starts none.
fn string(s: &mut Scanner, holes: &mut Vec<Hole>) -> bool {
    let start = s.pos;
    let mut at = s.pos;
    let (mut verbatim, mut dollars) = (false, 0);
    loop {
        match s.at(at) {
            b'@' if !verbatim => verbatim = true,
            b'$' => dollars += 1,
            _ => break,
        }
        at += 1;
    }
    if s.at(at) != b'"' {
        // Past the whole run, so it is not looked at again byte by byte.
        s.pos = at.max(start + 1) - 1;
        return false;
    }
    let mut quotes = 0;
    while s.at(at + quotes) == b'"' {
        quotes += 1;
    }
    if quotes >= 3 && !verbatim {
        raw(s, start, at + quotes, quotes);
        return true;
    }
    s.pos = at + 1;
    let string = Quoted {
        verbatim,
        interpolated: dollars > 0,
    };
    body(s, start, string, holes);
    true
}

/// A raw string: closed by as many quotes as opened it.
fn raw(s: &mut Scanner, start: usize, from: usize, quotes: usize) {
    let mut at = from;
    let mut run = 0;
    while at < s.bytes.len() && run < quotes {
        run = if s.bytes[at] == b'"' { run + 1 } else { 0 };
        at += 1;
    }
    s.pos = at;
    s.push_from(start, Class::String);
}

/// The inside of a string, up to its end or its next hole.
fn body(s: &mut Scanner, start: usize, string: Quoted, holes: &mut Vec<Hole>) {
    while !s.done() {
        match s.cur() {
            b'\\' if !string.verbatim => s.skip_escape(),
            b'"' if string.verbatim && s.peek(1) == b'"' => s.pos += 2,
            b'"' => {
                s.pos += 1;
                break;
            }
            b'{' if string.interpolated && s.peek(1) == b'{' => s.pos += 2,
            b'{' if string.interpolated => {
                s.push_from(start, Class::String);
                s.pos += 1;
                holes.push(Hole { string, braces: 0 });
                return;
            }
            _ => s.pos += 1,
        }
    }
    s.push_from(start, Class::String);
}

fn word(s: &mut Scanner, prev: Prev) -> Prev {
    let start = s.pos;
    let w = s.word(b"");
    if prev != Prev::Dot
        && let Some(class) = reserved(w)
    {
        s.push_from(start, class);
        return match w {
            "class" | "struct" | "interface" | "enum" | "record" | "namespace" | "new" => {
                Prev::Declares
            }
            _ if class == Class::Builtin => Prev::Type,
            _ => Prev::Other,
        };
    }
    if prev == Prev::Declares {
        s.push_from(start, Class::Title);
        // `namespace A.B` names both parts.
        return if s.cur() == b'.' {
            Prev::Declares
        } else {
            Prev::Other
        };
    }
    if prev == Prev::Type && s.at(s.after_blanks(s.pos)) == b'(' {
        s.push_from(start, Class::Title);
        return Prev::Other;
    }
    Prev::Type
}

fn reserved(w: &str) -> Option<Class> {
    Some(match w {
        "abstract" | "add" | "alias" | "as" | "async" | "await" | "base" | "break" | "case"
        | "catch" | "checked" | "class" | "const" | "continue" | "default" | "delegate" | "do"
        | "else" | "enum" | "event" | "explicit" | "extern" | "finally" | "fixed" | "for"
        | "foreach" | "get" | "global" | "goto" | "if" | "implicit" | "in" | "init"
        | "interface" | "internal" | "is" | "lock" | "namespace" | "new" | "operator" | "out"
        | "override" | "params" | "partial" | "private" | "protected" | "public" | "readonly"
        | "record" | "ref" | "remove" | "required" | "return" | "sealed" | "set" | "sizeof"
        | "stackalloc" | "static" | "struct" | "switch" | "this" | "throw" | "try" | "typeof"
        | "unchecked" | "unsafe" | "using" | "var" | "virtual" | "volatile" | "when" | "where"
        | "while" | "with" | "yield" => Class::Keyword,
        "bool" | "byte" | "char" | "decimal" | "double" | "dynamic" | "float" | "int" | "long"
        | "nint" | "nuint" | "object" | "sbyte" | "short" | "string" | "uint" | "ulong"
        | "ushort" | "void" => Class::Builtin,
        "true" | "false" | "null" => Class::Literal,
        _ => return None,
    })
}
