use crate::Class;
use crate::scan::Scanner;

struct Yaml {
    /// How many `[` and `{` are open.
    flow: u32,
    /// A value may start here, so `-`, `&`, `!`, `|` and `>` mean something.
    node: bool,
    line_start: usize,
    /// The column a block scalar's lines must be indented past.
    indent: usize,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut y = Yaml {
        flow: 0,
        node: true,
        line_start: 0,
        indent: 0,
    };
    new_line(s, &mut y);
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b'\n' => {
                s.pos += 1;
                new_line(s, &mut y);
            }
            b' ' | b'\t' | b'\r' => s.pos += 1,
            b'#' if matches!(s.before(), 0 | b' ' | b'\t' | b'\n') => {
                s.line_comment(Class::Comment)
            }
            b'-' | b'?' if y.node && ends_token(s.peek(1)) => {
                s.pos += 1;
                if b == b'-' {
                    s.push_from(start, Class::Bullet);
                }
                y.indent = start - y.line_start;
            }
            b'&' | b'*' | b'!' if y.node => {
                skip_to_space(s, y.flow > 0);
                let class = if b == b'!' { Class::Type } else { Class::Meta };
                s.push_from(start, class);
            }
            b'"' | b'\'' => {
                quoted(s);
                let colon = s.after_blanks(s.pos);
                let class = if s.at(colon) == b':' && (y.flow > 0 || ends_token(s.at(colon + 1))) {
                    y.indent = start.saturating_sub(y.line_start);
                    Class::Attribute
                } else {
                    Class::String
                };
                s.push_from(start, class);
                y.node = false;
            }
            b'[' | b'{' if y.node || y.flow > 0 => {
                s.pos += 1;
                y.flow += 1;
                y.node = true;
            }
            b']' | b'}' if y.flow > 0 => {
                s.pos += 1;
                y.flow -= 1;
                y.node = false;
            }
            b',' if y.flow > 0 => {
                s.pos += 1;
                y.node = true;
            }
            b':' if y.flow > 0 || ends_token(s.peek(1)) => {
                s.pos += 1;
                y.node = true;
            }
            b'|' | b'>' if y.node && y.flow == 0 => {
                block_scalar(s, y.indent);
                y.node = false;
            }
            _ => plain(s, &mut y),
        }
    }
}

fn ends_token(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0)
}

fn is_flow_mark(b: u8) -> bool {
    matches!(b, b'[' | b']' | b'{' | b'}' | b',')
}

fn skip_to_space(s: &mut Scanner, flow: bool) {
    while !s.done() && !ends_token(s.cur()) && !(flow && is_flow_mark(s.cur())) {
        s.pos += 1;
    }
}

/// Document markers and directives, which only start a line.
fn new_line(s: &mut Scanner, y: &mut Yaml) {
    y.line_start = s.pos;
    if y.flow > 0 {
        return;
    }
    y.node = true;
    y.indent = s.after_blanks(s.pos) - s.pos;
    let start = s.pos;
    if (s.starts("---") || s.starts("...")) && ends_token(s.peek(3)) {
        s.pos += 3;
        s.push_from(start, Class::Meta);
    } else if s.cur() == b'%' {
        s.line_comment(Class::Meta);
    }
}

fn quoted(s: &mut Scanner) {
    let quote = s.cur();
    s.pos += 1;
    s.skip_quoted(quote, quote == b'"');
    // `''` inside a single-quoted string is one quote.
    while quote == b'\'' && s.cur() == b'\'' {
        s.pos += 1;
        s.skip_quoted(quote, false);
    }
}

/// `|` or `>`, and then every following line indented past `indent`.
fn block_scalar(s: &mut Scanner, indent: usize) {
    let start = s.pos;
    s.pos += 1;
    while matches!(s.cur(), b'0'..=b'9' | b'+' | b'-') {
        s.pos += 1;
    }
    s.push_from(start, Class::String);
    let header_end = s.line_end(s.pos);
    let rest = s.after_blanks(s.pos);
    if rest < header_end && s.at(rest) == b'#' {
        s.pos = rest;
        s.line_comment(Class::Comment);
    } else if rest < header_end && s.at(rest) != b'\r' {
        return;
    }
    let mut end = header_end;
    let mut line = header_end;
    while line < s.bytes.len() {
        let from = line + 1;
        let next = s.line_end(from);
        let mut text = from;
        while s.at(text) == b' ' {
            text += 1;
        }
        if text < next && s.at(text) != b'\r' {
            if text - from <= indent {
                break;
            }
            end = next;
        }
        line = next;
    }
    if end > header_end {
        s.push(header_end + 1, end, Class::String);
        s.pos = end;
    }
}

/// An unquoted scalar: a key if `:` follows, else a value.
fn plain(s: &mut Scanner, y: &mut Yaml) {
    let start = s.pos;
    let mut end = start;
    while !s.done() {
        let b = s.cur();
        if b == b'\n'
            || (b == b'#' && matches!(s.before(), b' ' | b'\t'))
            || (y.flow > 0 && is_flow_mark(b))
            || (b == b':' && (ends_token(s.peek(1)) || (y.flow > 0 && is_flow_mark(s.peek(1)))))
        {
            break;
        }
        s.pos += 1;
        if !matches!(b, b' ' | b'\t' | b'\r') {
            end = s.pos;
        }
    }
    y.node = false;
    if end == start {
        s.pos += 1;
        return;
    }
    let class = if s.cur() == b':' {
        y.indent = start - y.line_start;
        Class::Attribute
    } else {
        value_class(&s.src[start..end])
    };
    s.push(start, end, class);
}

fn value_class(value: &str) -> Class {
    match value {
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" | "yes" | "Yes" | "no" | "No"
        | "on" | "On" | "off" | "Off" | "null" | "Null" | "NULL" | "~" => Class::Literal,
        _ if is_number(value) || is_date(value) => Class::Number,
        _ => Class::String,
    }
}

fn is_number(value: &str) -> bool {
    let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
    if matches!(digits, ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN") {
        return true;
    }
    if let Some(hex) = digits.strip_prefix("0x") {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(octal) = digits.strip_prefix("0o") {
        return !octal.is_empty() && octal.bytes().all(|b| matches!(b, b'0'..=b'7'));
    }
    digits.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && digits.bytes().any(|b| b.is_ascii_digit())
        && digits
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'e' | b'E' | b'+' | b'-'))
        && digits.replace('_', "").parse::<f64>().is_ok()
}

/// `2020-01-31`, with or without a time after it.
fn is_date(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() >= 10
        && b[..10].iter().enumerate().all(|(i, &c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
        && b[10..]
            .iter()
            .all(|&c| c.is_ascii_digit() || b"Tt :.+-Z".contains(&c))
}
