//! XML and HTML. The contents of `script` and `style` elements are highlighted
//! as JavaScript and CSS.

use crate::scan::{Scanner, is_word_start};
use crate::{Class, Language};

pub(crate) fn scan(s: &mut Scanner) {
    while !s.done() {
        match s.cur() {
            b'<' if s.starts("<!--") => s.block_comment(4, "-->"),
            b'<' if s.starts("<![CDATA[") => s.pos = s.end_of(s.pos + 9, "]]>"),
            b'<' if matches!(s.peek(1), b'!' | b'?') => declaration(s),
            b'<' if is_word_start(s.peek(1)) => tag(s, false),
            b'<' if s.peek(1) == b'/' && is_word_start(s.peek(2)) => tag(s, true),
            b'&' => entity(s),
            _ => s.pos += 1,
        }
    }
}

/// `<!DOCTYPE ...>` and `<?xml ...?>`.
fn declaration(s: &mut Scanner) {
    let mut start = s.pos;
    s.pos += 2;
    while !s.done() {
        match s.cur() {
            b'"' | b'\'' => {
                s.push_from(start, Class::Meta);
                let from = s.pos;
                let quote = s.cur();
                s.pos += 1;
                s.skip_quoted(quote, false);
                s.push_from(from, Class::String);
                start = s.pos;
            }
            b'>' => {
                s.pos += 1;
                break;
            }
            _ => s.pos += 1,
        }
    }
    s.push_from(start, Class::Meta);
}

fn entity(s: &mut Scanner) {
    let start = s.pos;
    let mut at = start + 1;
    if s.at(at) == b'#' {
        at += 1;
    }
    let name = at;
    while at - name < 32 && s.at(at).is_ascii_alphanumeric() {
        at += 1;
    }
    if at > name && s.at(at) == b';' {
        s.pos = at + 1;
        s.push_from(start, Class::Symbol);
    } else {
        s.pos += 1;
    }
}

fn skip_name(s: &mut Scanner) {
    while !s.done() && !b" \t\r\n=<>/\"'".contains(&s.cur()) {
        s.pos += 1;
    }
}

fn tag(s: &mut Scanner, closing: bool) {
    s.pos += if closing { 2 } else { 1 };
    let start = s.pos;
    skip_name(s);
    let name = &s.src[start..s.pos];
    s.push_from(start, Class::Name);

    let mut value = false;
    while !s.done() {
        let from = s.pos;
        match s.cur() {
            b' ' | b'\t' | b'\r' | b'\n' => s.pos += 1,
            b'>' => {
                s.pos += 1;
                if !closing && s.at(from.wrapping_sub(1)) != b'/' {
                    embedded(s, name);
                }
                return;
            }
            b'<' => return,
            b'=' => {
                s.pos += 1;
                value = true;
            }
            b'"' | b'\'' => {
                let quote = s.cur();
                s.pos += 1;
                s.skip_quoted(quote, false);
                s.push_from(from, Class::String);
                value = false;
            }
            _ if value => {
                while !s.done() && !b" \t\r\n<>\"'".contains(&s.cur()) {
                    s.pos += 1;
                }
                s.push_from(from, Class::String);
                value = false;
            }
            b'/' => s.pos += 1,
            _ => {
                skip_name(s);
                s.push_from(from, Class::Attribute);
            }
        }
    }
}

/// What lies between `<script>` or `<style>` and its closing tag.
fn embedded(s: &mut Scanner, element: &str) {
    let language = if element.eq_ignore_ascii_case("script") {
        Language::JavaScript
    } else if element.eq_ignore_ascii_case("style") {
        Language::Css
    } else {
        return;
    };
    let start = s.pos;
    let mut end = start;
    while end < s.bytes.len() {
        let name = s.bytes.get(end + 2..end + 2 + element.len());
        if s.at(end) == b'<'
            && s.at(end + 1) == b'/'
            && name.is_some_and(|n| n.eq_ignore_ascii_case(element.as_bytes()))
        {
            break;
        }
        end += 1;
    }
    for mut token in crate::highlight(language, &s.src[start..end]) {
        token.range = token.range.start + start..token.range.end + start;
        s.tokens.push(token);
    }
    s.pos = end;
}
