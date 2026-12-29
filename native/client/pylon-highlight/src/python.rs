use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

/// A string that can be left for a `{...}` field and come back to.
#[derive(Clone, Copy)]
struct Quoted {
    quote: u8,
    triple: bool,
    formatted: bool,
}

struct Field {
    string: Quoted,
    braces: u32,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut fields: Vec<Field> = Vec::new();
    let mut line_start = true;
    // Set after `def` and `class`: the next word is the name.
    let mut naming = false;
    let mut dot = false;

    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        let first_on_line = line_start;
        if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            line_start = false;
        }
        let was_dot = dot;
        dot = b == b'.';
        match b {
            b'\n' => {
                s.pos += 1;
                line_start = true;
            }
            b'#' => s.line_comment(Class::Comment),
            b'\'' | b'"' => open_string(s, start, false, &mut fields),
            b'0'..=b'9' => s.number(Numbers::default()),
            b'.' if s.peek(1).is_ascii_digit() => s.number(Numbers::default()),
            b'@' if first_on_line && is_word_start(s.peek(1)) => {
                s.pos += 1;
                s.word(b".");
                s.push_from(start, Class::Meta);
            }
            b'{' => {
                if let Some(field) = fields.last_mut() {
                    field.braces += 1;
                }
                s.pos += 1;
            }
            b'}' => {
                s.pos += 1;
                match fields.last_mut() {
                    Some(Field { braces: 0, string }) => {
                        let string = *string;
                        fields.pop();
                        body(s, s.pos, string, &mut fields);
                    }
                    Some(field) => field.braces -= 1,
                    None => {}
                }
            }
            _ if is_word_start(b) => {
                let w = s.word(b"");
                if matches!(s.cur(), b'\'' | b'"') && is_prefix(w) {
                    let formatted = w.bytes().any(|c| c.eq_ignore_ascii_case(&b'f'));
                    open_string(s, start, formatted, &mut fields);
                } else if naming {
                    s.push_from(start, Class::Title);
                    naming = false;
                } else if was_dot {
                    // An attribute, whatever it is called.
                } else if matches!(w, "match" | "case") {
                    // Ordinary names elsewhere.
                    if first_on_line && opens_statement(s) {
                        s.push_from(start, Class::Keyword);
                    }
                } else if let Some(class) = reserved(w) {
                    s.push_from(start, class);
                    naming = matches!(w, "def" | "class");
                }
            }
            _ => s.pos += 1,
        }
    }
}

fn is_prefix(w: &str) -> bool {
    w.len() <= 2
        && w.bytes()
            .all(|c| matches!(c.to_ascii_lowercase(), b'r' | b'b' | b'u' | b'f'))
}

/// Whether the word just read, the first on its line, heads a `match` or `case`
/// statement: something follows it after a space that could start a subject or
/// pattern, and the line has a colon.
fn opens_statement(s: &Scanner) -> bool {
    let next = s.at(s.after_blanks(s.pos));
    s.cur() == b' '
        && !b"=.,:)]}+/%<>&|^".contains(&next)
        && s.bytes[s.pos..s.line_end(s.pos)].contains(&b':')
}

fn open_string(s: &mut Scanner, start: usize, formatted: bool, fields: &mut Vec<Field>) {
    let quote = s.cur();
    let triple = s.peek(1) == quote && s.peek(2) == quote;
    s.pos += if triple { 3 } else { 1 };
    let string = Quoted {
        quote,
        triple,
        formatted,
    };
    body(s, start, string, fields);
}

/// The inside of a string, up to its end or its next replacement field.
fn body(s: &mut Scanner, start: usize, string: Quoted, fields: &mut Vec<Field>) {
    while !s.done() {
        let b = s.cur();
        if b == b'\\' {
            s.skip_escape();
        } else if b == string.quote && (!string.triple || (s.peek(1) == b && s.peek(2) == b)) {
            s.pos += if string.triple { 3 } else { 1 };
            break;
        } else if b == b'{' && string.formatted {
            if s.peek(1) == b'{' {
                s.pos += 2;
                continue;
            }
            s.push_from(start, Class::String);
            s.pos += 1;
            fields.push(Field { string, braces: 0 });
            return;
        } else {
            s.pos += 1;
        }
    }
    s.push_from(start, Class::String);
}

fn reserved(w: &str) -> Option<Class> {
    Some(match w {
        "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue" | "def"
        | "del" | "elif" | "else" | "except" | "finally" | "for" | "from" | "global" | "if"
        | "import" | "in" | "is" | "lambda" | "nonlocal" | "not" | "or" | "pass" | "raise"
        | "return" | "try" | "while" | "with" | "yield" | "self" => Class::Keyword,
        "True" | "False" | "None" | "Ellipsis" | "NotImplemented" => Class::Literal,
        "Any" | "Callable" | "ClassVar" | "Dict" | "List" | "Literal" | "Optional" | "Sequence"
        | "Set" | "Tuple" | "Type" | "Union" => Class::Type,
        "abs" | "all" | "any" | "bin" | "bool" | "bytearray" | "bytes" | "callable" | "chr"
        | "classmethod" | "dict" | "dir" | "divmod" | "enumerate" | "eval" | "exec" | "filter"
        | "float" | "format" | "frozenset" | "getattr" | "globals" | "hasattr" | "hash" | "hex"
        | "id" | "input" | "int" | "isinstance" | "issubclass" | "iter" | "len" | "list"
        | "locals" | "map" | "max" | "min" | "next" | "object" | "oct" | "open" | "ord" | "pow"
        | "print" | "property" | "range" | "repr" | "reversed" | "round" | "set" | "setattr"
        | "slice" | "sorted" | "staticmethod" | "str" | "sum" | "super" | "tuple" | "type"
        | "vars" | "zip" | "__import__" => Class::Builtin,
        _ => return None,
    })
}
