use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

/// Where the scan is after `func`, on the way to the function's name.
#[derive(Clone, Copy)]
enum Func {
    No,
    /// Just after the keyword: a name or a receiver follows.
    Keyword,
    /// Inside the receiver, this many parentheses deep.
    Receiver(u32),
    /// Just after the receiver.
    Method,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut func = Func::No;
    let mut dot = false;
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        let was_dot = dot;
        // The dots of `...T` select nothing.
        dot = b == b'.' && s.before() != b'.';
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => s.pos += 1,
            b'/' if s.peek(1) == b'/' => s.line_comment(Class::Comment),
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'"' | b'\'' => s.string(),
            b'`' => {
                s.pos += 1;
                s.skip_quoted(b'`', false);
                s.push_from(start, Class::String);
            }
            b'0'..=b'9' => s.number(Numbers::default()),
            b'.' if s.peek(1).is_ascii_digit() => s.number(Numbers::default()),
            b'(' => {
                s.pos += 1;
                func = match func {
                    Func::Keyword => Func::Receiver(0),
                    Func::Receiver(depth) => Func::Receiver(depth + 1),
                    _ => Func::No,
                };
            }
            b')' => {
                s.pos += 1;
                func = match func {
                    Func::Receiver(0) => Func::Method,
                    Func::Receiver(depth) => Func::Receiver(depth - 1),
                    _ => Func::No,
                };
            }
            _ if is_word_start(b) => {
                let w = s.word(b"");
                if let Some(class) = reserved(w).filter(|_| !was_dot) {
                    s.push_from(start, class);
                    if w == "func" {
                        func = Func::Keyword;
                        continue;
                    }
                }
                let named = match func {
                    Func::Keyword => true,
                    // `func(int) error` has a result type here, not a name.
                    Func::Method => matches!(s.cur(), b'(' | b'['),
                    _ => false,
                };
                if named && reserved(w).is_none() {
                    s.push_from(start, Class::Title);
                }
                if !matches!(func, Func::Receiver(_)) {
                    func = Func::No;
                }
            }
            _ => {
                s.pos += 1;
                if !matches!(func, Func::Receiver(_)) {
                    func = Func::No;
                }
            }
        }
    }
}

fn reserved(w: &str) -> Option<Class> {
    Some(match w {
        "break" | "case" | "chan" | "const" | "continue" | "default" | "defer" | "else"
        | "fallthrough" | "for" | "func" | "go" | "goto" | "if" | "import" | "interface"
        | "map" | "package" | "range" | "return" | "select" | "struct" | "switch" | "type"
        | "var" => Class::Keyword,
        "true" | "false" | "nil" | "iota" => Class::Literal,
        "any" | "bool" | "byte" | "comparable" | "complex64" | "complex128" | "error"
        | "float32" | "float64" | "int" | "int8" | "int16" | "int32" | "int64" | "rune"
        | "string" | "uint" | "uint8" | "uint16" | "uint32" | "uint64" | "uintptr" => Class::Type,
        "append" | "cap" | "clear" | "close" | "complex" | "copy" | "delete" | "imag" | "len"
        | "make" | "max" | "min" | "new" | "panic" | "print" | "println" | "real" | "recover" => {
            Class::Builtin
        }
        _ => return None,
    })
}
