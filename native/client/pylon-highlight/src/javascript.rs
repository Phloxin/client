//! JavaScript, and the core that TypeScript shares with it.

use crate::Class;
use crate::scan::{Numbers, Scanner, is_word, is_word_start};

/// What the last token was, which decides what a `/`, a `<` or a word means.
#[derive(Clone, Copy, PartialEq)]
enum Prev {
    /// An expression may start here.
    Operator,
    /// As `Operator`, and a word before a `:` here is an object's key.
    Member,
    /// A word after a `.` is a property, never a keyword.
    Dot,
    /// A word that names a value; a quote right against it opens no string.
    Name,
    Value,
    /// The next word names a class or a function.
    Declares,
}

pub(crate) fn scan(s: &mut Scanner) {
    run(s, false);
}

pub(crate) fn run(s: &mut Scanner, ts: bool) {
    // One entry for each template substitution that is open: how many braces
    // are open inside it.
    let mut substitutions: Vec<u32> = Vec::new();
    let mut prev = Prev::Operator;
    // A line on which a regular expression failed to close is not tried again,
    // which keeps the scan linear.
    let mut no_regex_before = 0;

    if s.starts("#!") {
        s.line_comment(Class::Meta);
    }
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => s.pos += 1,
            b'/' if s.peek(1) == b'/' => s.line_comment(Class::Comment),
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'/' => {
                let expression =
                    matches!(prev, Prev::Operator | Prev::Member) && s.before() != b'<';
                if expression && start >= no_regex_before {
                    if let Some(end) = regex_end(s) {
                        s.pos = end;
                        s.push_from(start, Class::Regexp);
                        prev = Prev::Value;
                        continue;
                    }
                    no_regex_before = s.line_end(start);
                }
                s.pos += 1;
                prev = Prev::Operator;
            }
            // An apostrophe in the text of a JSX element is not a string.
            b'\'' | b'"' if prev == Prev::Name && is_word(s.before()) => s.pos += 1,
            b'\'' | b'"' => {
                s.string();
                prev = Prev::Value;
            }
            b'`' => {
                s.pos += 1;
                prev = template(s, start, &mut substitutions);
            }
            b'0'..=b'9' => {
                s.number(Numbers::default());
                prev = Prev::Value;
            }
            b'.' if s.peek(1).is_ascii_digit() => {
                s.number(Numbers::default());
                prev = Prev::Value;
            }
            b'@' if is_word_start(s.peek(1)) => {
                s.pos += 1;
                s.word(b"$.");
                s.push_from(start, Class::Meta);
                prev = Prev::Operator;
            }
            b'<' => prev = angle(s, prev),
            b'{' => {
                if let Some(depth) = substitutions.last_mut() {
                    *depth += 1;
                }
                s.pos += 1;
                prev = Prev::Member;
            }
            b'}' => {
                s.pos += 1;
                prev = Prev::Value;
                match substitutions.last_mut() {
                    Some(0) => {
                        substitutions.pop();
                        prev = template(s, s.pos, &mut substitutions);
                    }
                    Some(depth) => *depth -= 1,
                    None => {}
                }
            }
            b',' => {
                s.pos += 1;
                prev = Prev::Member;
            }
            b'.' if s.starts("...") => {
                s.pos += 3;
                prev = Prev::Operator;
            }
            b'.' => {
                s.pos += 1;
                prev = Prev::Dot;
            }
            b')' | b']' => {
                s.pos += 1;
                prev = Prev::Value;
            }
            b'+' | b'-' if s.peek(1) == b => s.pos += 2,
            b'*' if prev == Prev::Declares => s.pos += 1,
            b'!' if ts && matches!(prev, Prev::Name | Prev::Value) && s.peek(1) != b'=' => {
                s.pos += 1
            }
            _ if is_word_start(b) || b == b'$' => prev = word(s, ts, prev),
            b'#' => s.pos += 1,
            _ => {
                s.pos += 1;
                prev = Prev::Operator;
            }
        }
    }
}

/// The inside of a template string, up to its end or its next substitution.
fn template(s: &mut Scanner, start: usize, substitutions: &mut Vec<u32>) -> Prev {
    while !s.done() {
        match s.cur() {
            b'\\' => s.skip_escape(),
            b'`' => {
                s.pos += 1;
                break;
            }
            b'$' if s.peek(1) == b'{' => {
                s.push_from(start, Class::String);
                s.pos += 2;
                substitutions.push(0);
                return Prev::Operator;
            }
            _ => s.pos += 1,
        }
    }
    s.push_from(start, Class::String);
    Prev::Value
}

/// Where the regular expression that starts here ends, if it closes on its line.
fn regex_end(s: &Scanner) -> Option<usize> {
    let mut i = s.pos + 1;
    let mut in_set = false;
    while i < s.bytes.len() && s.bytes[i] != b'\n' {
        match s.bytes[i] {
            b'\\' if s.at(i + 1) != b'\n' => i += 1,
            b'[' => in_set = true,
            b']' => in_set = false,
            b'/' if !in_set => {
                i += 1;
                while s.at(i).is_ascii_lowercase() {
                    i += 1;
                }
                return Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// `<`: the start of a JSX tag or a comparison.
fn angle(s: &mut Scanner, prev: Prev) -> Prev {
    let closing = s.peek(1) == b'/' && is_word_start(s.peek(2));
    // Capitals right after `<` are as often type parameters as components.
    let opening = matches!(prev, Prev::Operator | Prev::Member) && s.peek(1).is_ascii_lowercase();
    if !closing && !opening {
        s.pos += 1;
        return Prev::Operator;
    }
    s.pos += if closing { 2 } else { 1 };
    let start = s.pos;
    s.word(b"-.:");
    s.push_from(start, Class::Name);
    Prev::Value
}

fn word(s: &mut Scanner, ts: bool, prev: Prev) -> Prev {
    let start = s.pos;
    let w = s.word(b"$");
    let next = s.after_blanks(s.pos);
    let call = s.at(next) == b'(';

    if prev == Prev::Dot {
        if call {
            s.push_from(start, Class::Title);
        }
        return Prev::Name;
    }
    let colon = s.at(next) == b':' || (s.at(next) == b'?' && s.at(next + 1) == b':');
    if prev == Prev::Member && colon {
        s.push_from(start, Class::Attribute);
        return Prev::Value;
    }
    // Words that are keywords only in some places are names when assigned to.
    let assigned = s.at(next) == b'=' && s.at(next + 1) != b'=';
    let contextual = matches!(w, "as" | "async" | "from" | "get" | "of" | "set" | "static")
        || (ts && matches!(w, "type" | "namespace" | "module" | "is" | "infer"));

    if !(contextual && (assigned || call))
        && let Some((class, after)) = reserved(w, ts)
    {
        s.push_from(start, class);
        return after;
    }
    if prev == Prev::Declares || call {
        s.push_from(start, Class::Title);
        return Prev::Value;
    }
    Prev::Name
}

/// The class of a word the language gives a meaning, and what may follow it.
fn reserved(w: &str, ts: bool) -> Option<(Class, Prev)> {
    let found = match w {
        "class" | "extends" | "new" | "function" => (Class::Keyword, Prev::Declares),
        "return" | "typeof" | "instanceof" | "in" | "of" | "delete" | "void" | "throw" | "case"
        | "do" | "else" | "yield" | "await" | "default" | "export" | "import" | "from" | "as" => {
            (Class::Keyword, Prev::Operator)
        }
        "async" | "break" | "catch" | "const" | "continue" | "debugger" | "finally" | "for"
        | "if" | "let" | "static" | "switch" | "try" | "var" | "while" | "with" | "get" | "set" => {
            (Class::Keyword, Prev::Value)
        }
        "this" | "super" | "arguments" | "console" | "window" | "document" | "module"
        | "globalThis" => (Class::Keyword, Prev::Value),
        "true" | "false" | "null" | "undefined" | "NaN" | "Infinity" => {
            (Class::Literal, Prev::Value)
        }
        "Array" | "Boolean" | "Date" | "Error" | "JSON" | "Map" | "Math" | "Number" | "Object"
        | "Promise" | "Proxy" | "Reflect" | "RegExp" | "Set" | "String" | "Symbol" | "WeakMap"
        | "WeakSet" | "parseFloat" | "parseInt" | "require" | "setInterval" | "setTimeout"
        | "clearInterval" | "clearTimeout" | "isNaN" | "isFinite" => (Class::Builtin, Prev::Value),
        _ if ts => match w {
            "interface" | "implements" | "enum" | "namespace" => (Class::Keyword, Prev::Declares),
            "keyof" | "infer" | "is" | "asserts" | "satisfies" => (Class::Keyword, Prev::Operator),
            "abstract" | "declare" | "private" | "protected" | "public" | "readonly"
            | "override" | "type" => (Class::Keyword, Prev::Value),
            "any" | "bigint" | "boolean" | "never" | "number" | "object" | "string" | "symbol"
            | "unknown" => (Class::Builtin, Prev::Value),
            _ => return None,
        },
        _ => return None,
    };
    Some(found)
}
