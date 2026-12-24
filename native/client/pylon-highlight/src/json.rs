//! JSON, with the comments that JSONC allows.

use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

pub(crate) fn scan(s: &mut Scanner) {
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b'/' if s.peek(1) == b'/' => s.line_comment(Class::Comment),
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'"' => {
                s.pos += 1;
                s.skip_quoted(b'"', true);
                let mut next = s.pos;
                while matches!(s.at(next), b' ' | b'\t' | b'\r' | b'\n') {
                    next += 1;
                }
                let class = if s.at(next) == b':' {
                    Class::Attribute
                } else {
                    Class::String
                };
                s.push_from(start, class);
            }
            b'0'..=b'9' => s.number(Numbers::default()),
            b'-' if s.peek(1).is_ascii_digit() => s.number(Numbers::default()),
            _ if is_word_start(b) => {
                if matches!(s.word(b""), "true" | "false" | "null") {
                    s.push_from(start, Class::Literal);
                }
            }
            _ => s.pos += 1,
        }
    }
}
