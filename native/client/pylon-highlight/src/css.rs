use crate::Class;
use crate::scan::{Numbers, Scanner, is_word, is_word_start};

pub(crate) fn scan(s: &mut Scanner) {
    // For each open block, whether it holds rules (as `@media` does) or
    // declarations.
    let mut blocks: Vec<bool> = Vec::new();
    // What the next `{` opens, when an at-rule has said.
    let mut opens_rules = false;

    while !s.done() {
        match s.cur() {
            b' ' | b'\t' | b'\r' | b'\n' | b';' => s.pos += 1,
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'{' => {
                blocks.push(opens_rules);
                opens_rules = false;
                s.pos += 1;
            }
            b'}' => {
                blocks.pop();
                s.pos += 1;
            }
            b'@' => opens_rules = at_rule(s),
            _ => {
                let in_declarations = blocks.last() == Some(&false);
                let end = statement_end(s);
                if s.at(end) != b'{' && (in_declarations || looks_like_declaration(s)) {
                    declaration(s, end);
                } else {
                    selector(s, end);
                }
            }
        }
    }
}

/// Where the statement that starts here ends: the next `{`, `;` or `}` that is
/// not inside a string, a comment or parentheses.
fn statement_end(s: &mut Scanner) -> usize {
    let start = s.pos;
    let mut parens = 0u32;
    let end = loop {
        if s.done() {
            break s.pos;
        }
        match s.cur() {
            b'{' | b';' | b'}' if parens == 0 => break s.pos,
            b'/' if s.peek(1) == b'*' => s.pos = s.end_of(s.pos + 2, "*/"),
            b'\'' | b'"' => {
                let quote = s.cur();
                s.pos += 1;
                s.skip_quoted(quote, true);
            }
            b'(' => {
                parens += 1;
                s.pos += 1;
            }
            b')' => {
                parens = parens.saturating_sub(1);
                s.pos += 1;
            }
            b'\\' => s.skip_escape(),
            _ => s.pos += 1,
        }
    };
    s.pos = start;
    end
}

fn is_name(b: u8) -> bool {
    is_word(b) || b == b'-'
}

/// `name: ` outside any block, as in a snippet of declarations.
fn looks_like_declaration(s: &Scanner) -> bool {
    let mut at = s.pos;
    while is_name(s.at(at)) {
        at += 1;
    }
    if at == s.pos {
        return false;
    }
    at = s.after_blanks(at);
    s.at(at) == b':' && matches!(s.at(at + 1), b' ' | b'\t' | b'\n' | b'\r' | 0)
}

/// A comment or string at this position, taken whole. False if there is none.
fn comment_or_string(s: &mut Scanner) -> bool {
    match s.cur() {
        b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
        b'\'' | b'"' => s.string(),
        _ => return false,
    }
    true
}

/// An at-rule and what follows up to its block. True if the block holds rules.
fn at_rule(s: &mut Scanner) -> bool {
    let start = s.pos;
    s.pos += 1;
    let name = s.word(b"-");
    s.push_from(start, Class::Keyword);
    let rules = matches!(
        name,
        "media" | "supports" | "layer" | "container" | "document" | "scope" | "starting-style"
    ) || name.ends_with("keyframes");
    let end = statement_end(s);
    value(s, end, true);
    rules
}

fn declaration(s: &mut Scanner, end: usize) {
    let start = s.pos;
    while s.pos < end && is_name(s.cur()) {
        s.pos += 1;
    }
    if s.pos > start && s.at(s.after_blanks(s.pos)) == b':' {
        s.push_from(start, Class::Attribute);
    }
    value(s, end, false);
}

/// The value of a declaration, or what an at-rule says before its block.
fn value(s: &mut Scanner, end: usize, prelude: bool) {
    while s.pos < end {
        if comment_or_string(s) {
            continue;
        }
        let b = s.cur();
        let start = s.pos;
        if s.starts_number() || (matches!(b, b'-' | b'+') && s.peek(1).is_ascii_digit()) {
            s.number(Numbers::default());
            if s.cur() == b'%' {
                s.pos += 1;
            }
            if let Some(token) = s.tokens.last_mut() {
                token.range.end = s.pos;
            }
        } else if b == b'#' && s.peek(1).is_ascii_hexdigit() {
            s.pos += 1;
            s.word(b"");
            s.push_from(start, Class::Number);
        } else if b == b'!' {
            s.pos += 1;
            s.word(b"");
            s.push_from(start, Class::Meta);
        } else if is_word_start(b) || b == b'-' {
            let w = s.word(b"-");
            if s.cur() == b'(' {
                s.push_from(start, Class::Builtin);
                if w.eq_ignore_ascii_case("url") {
                    bare_url(s, end);
                }
            } else if prelude && matches!(w, "and" | "not" | "or" | "only") {
                s.push_from(start, Class::Keyword);
            } else if prelude && s.at(s.after_blanks(s.pos)) == b':' {
                s.push_from(start, Class::Attribute);
            }
        } else {
            s.pos += 1;
        }
    }
}

/// The address in `url(...)` when it is written without quotes.
fn bare_url(s: &mut Scanner, end: usize) {
    s.pos += 1;
    let start = s.after_blanks(s.pos);
    if matches!(s.at(start), b'\'' | b'"') {
        return;
    }
    s.pos = start;
    while s.pos < end && !matches!(s.cur(), b')' | b'\n') {
        s.pos += 1;
    }
    s.push_from(start, Class::String);
}

fn selector(s: &mut Scanner, end: usize) {
    let mut in_brackets = false;
    // Where the current piece of an attribute selector began.
    let mut piece = 0;
    while s.pos < end {
        let b = s.cur();
        let start = s.pos;
        if in_brackets {
            match b {
                b'\'' | b'"' => {
                    s.push_from(piece, Class::SelectorAttr);
                    s.string();
                    piece = s.pos;
                }
                b']' => {
                    s.pos += 1;
                    s.push_from(piece, Class::SelectorAttr);
                    in_brackets = false;
                }
                _ => s.pos += 1,
            }
            continue;
        }
        if comment_or_string(s) {
            continue;
        }
        match b {
            b'[' => {
                in_brackets = true;
                piece = start;
                s.pos += 1;
            }
            b'.' | b'#' if is_name(s.peek(1)) && !s.peek(1).is_ascii_digit() => {
                s.pos += 1;
                s.word(b"-");
                let class = if b == b'.' {
                    Class::SelectorClass
                } else {
                    Class::SelectorId
                };
                s.push_from(start, class);
            }
            b':' => {
                s.pos += if s.peek(1) == b':' { 2 } else { 1 };
                if !s.word(b"-").is_empty() {
                    s.push_from(start, Class::SelectorPseudo);
                }
            }
            b'0'..=b'9' => {
                s.number(Numbers::default());
                if s.cur() == b'%' {
                    s.pos += 1;
                    if let Some(token) = s.tokens.last_mut() {
                        token.range.end = s.pos;
                    }
                }
            }
            _ if is_word_start(b) || b == b'-' => {
                s.word(b"-");
                s.push_from(start, Class::SelectorTag);
            }
            _ => s.pos += 1,
        }
    }
    if in_brackets {
        s.push_from(piece, Class::SelectorAttr);
    }
}
