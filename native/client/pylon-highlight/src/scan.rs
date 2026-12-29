//! The cursor every language scanner reads with.
//!
//! Positions are byte offsets. Scanners only test for ASCII bytes and treat
//! every byte of a longer character as part of a word, so a token never starts
//! or ends inside a character. The one place that could break this, a backslash
//! before a longer character, goes through [`Scanner::skip_escape`].

use crate::{Class, Token};

pub(crate) struct Scanner<'a> {
    pub src: &'a str,
    pub bytes: &'a [u8],
    pub pos: usize,
    pub tokens: Vec<Token>,
}

pub(crate) fn is_word_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

pub(crate) fn is_word(b: u8) -> bool {
    is_word_start(b) || b.is_ascii_digit()
}

/// How a language writes numbers, where they differ.
#[derive(Clone, Copy, Default)]
pub(crate) struct Numbers {
    /// `1'000'000`.
    pub quote_separator: bool,
}

impl<'a> Scanner<'a> {
    pub fn new(src: &'a str) -> Self {
        Scanner {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            tokens: Vec::new(),
        }
    }

    pub fn done(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// The byte at `i`, or 0 past the end.
    pub fn at(&self, i: usize) -> u8 {
        self.bytes.get(i).copied().unwrap_or(0)
    }

    pub fn cur(&self) -> u8 {
        self.at(self.pos)
    }

    /// The byte `n` after the current one.
    pub fn peek(&self, n: usize) -> u8 {
        self.at(self.pos + n)
    }

    /// The byte before the current one, or 0 at the start.
    pub fn before(&self) -> u8 {
        if self.pos == 0 {
            0
        } else {
            self.at(self.pos - 1)
        }
    }

    pub fn starts(&self, prefix: &str) -> bool {
        self.bytes
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(prefix.as_bytes()))
    }

    pub fn push(&mut self, start: usize, end: usize, class: Class) {
        let end = end.min(self.bytes.len());
        if start < end {
            self.tokens.push(Token {
                range: start..end,
                class,
            });
        }
    }

    /// Gives `start..` the current position a class.
    pub fn push_from(&mut self, start: usize, class: Class) {
        self.push(start, self.pos, class);
    }

    /// Steps over a backslash and the whole character after it.
    pub fn skip_escape(&mut self) {
        self.pos += 1;
        if !self.done() {
            self.pos += 1;
            while !self.src.is_char_boundary(self.pos) {
                self.pos += 1;
            }
        }
    }

    /// The position of the next newline at or after `from`, or the end.
    pub fn line_end(&self, from: usize) -> usize {
        self.bytes[from.min(self.bytes.len())..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(self.bytes.len(), |n| from + n)
    }

    /// The first position at or after `from` that is not a space or tab.
    pub fn after_blanks(&self, mut from: usize) -> usize {
        while matches!(self.at(from), b' ' | b'\t') {
            from += 1;
        }
        from
    }

    /// Takes the rest of the line as one token.
    pub fn line_comment(&mut self, class: Class) {
        let start = self.pos;
        self.pos = self.line_end(start);
        self.push_from(start, class);
    }

    /// The end of the first `close` at or after `from`, or the end of the source.
    pub fn end_of(&self, from: usize, close: &str) -> usize {
        self.src
            .get(from..)
            .and_then(|rest| rest.find(close))
            .map_or(self.bytes.len(), |n| from + n + close.len())
    }

    /// A comment from here through `close`, which is looked for after the
    /// `open` bytes that start the comment.
    pub fn block_comment(&mut self, open: usize, close: &str) {
        let start = self.pos;
        self.pos = self.end_of(start + open, close);
        self.push_from(start, Class::Comment);
    }

    /// Moves from just inside a quoted run to just after its closing quote.
    pub fn skip_quoted(&mut self, quote: u8, backslash: bool) {
        while !self.done() {
            let b = self.cur();
            if b == b'\\' && backslash {
                self.skip_escape();
            } else {
                self.pos += 1;
                if b == quote {
                    return;
                }
            }
        }
    }

    /// A string whose opening quote is here, with backslash escapes. `start` is
    /// where the token begins, before any prefix.
    pub fn string_from(&mut self, start: usize) {
        let quote = self.cur();
        self.pos += 1;
        self.skip_quoted(quote, true);
        self.push_from(start, Class::String);
    }

    pub fn string(&mut self) {
        self.string_from(self.pos);
    }

    /// Reads the word here; `extra` are further bytes that belong to words.
    pub fn word(&mut self, extra: &[u8]) -> &'a str {
        let start = self.pos;
        while !self.done() && (is_word(self.cur()) || extra.contains(&self.cur())) {
            self.pos += 1;
        }
        &self.src[start..self.pos]
    }

    pub fn starts_number(&self) -> bool {
        self.cur().is_ascii_digit() || (self.cur() == b'.' && self.peek(1).is_ascii_digit())
    }

    /// A numeric literal with its base prefix, separators, exponent and suffix.
    pub fn number(&mut self, style: Numbers) {
        let start = self.pos;
        let hex = self.cur() == b'0' && matches!(self.peek(1), b'x' | b'X');
        let mut dot = self.cur() == b'.';
        self.pos += 1;
        while !self.done() {
            let b = self.cur();
            if b.is_ascii_alphanumeric() || b == b'_' {
                let exponent = if hex {
                    matches!(b, b'p' | b'P')
                } else {
                    matches!(b, b'e' | b'E')
                };
                self.pos += 1;
                if exponent && matches!(self.cur(), b'+' | b'-') && self.peek(1).is_ascii_digit() {
                    self.pos += 1;
                }
            } else if b == b'.' && !dot && self.peek(1) != b'.' && !is_word_start(self.peek(1)) {
                dot = true;
                self.pos += 1;
            } else if b == b'\'' && style.quote_separator && self.peek(1).is_ascii_alphanumeric() {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.push_from(start, Class::Number);
    }
}
