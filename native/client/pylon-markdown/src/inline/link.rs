//! Links: `[text](url "title")`, `<scheme:/address>` and bare `http(s)` addresses.
//!
//! The first two are decided from tables made once per text, so that many unclosed brackets cost no more
//! than one.

use crate::js;

const NONE: usize = usize::MAX;

/// The end of `<scheme:/rest>` at `start`: the places a scheme or an address can stop.
#[derive(Debug)]
pub(crate) struct Angles {
    scheme_stops: Vec<usize>,
    rest_stops: Vec<usize>,
}

impl Angles {
    pub fn new(text: &str) -> Self {
        let find = |stops: &[u8]| {
            text.bytes()
                .enumerate()
                .filter(|(_, b)| stops.contains(b))
                .map(|(i, _)| i)
                .collect()
        };
        Self {
            scheme_stops: find(b": >"),
            rest_stops: find(b" >"),
        }
    }

    /// `(address, end)` of the autolink at `start`, a `<`.
    pub fn find(&self, text: &str, start: usize) -> Option<((usize, usize), usize)> {
        let next = |sorted: &[usize], from: usize| {
            sorted.get(sorted.partition_point(|&p| p < from)).copied()
        };
        let address = start + 1;
        let colon = next(&self.scheme_stops, address)?;
        if colon == address || !text[colon..].starts_with(":/") {
            return None;
        }
        let close = next(&self.rest_stops, colon + 2)?;
        (close > colon + 2 && text.as_bytes()[close] == b'>')
            .then_some(((address, close), close + 1))
    }
}

/// The end of the bare address at `start`: the run up to a space or `<`, less trailing punctuation.
pub(crate) fn bare_url(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start..];
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|s| rest.starts_with(s))?;
    let from = start + scheme.len();
    let to = text[from..]
        .find(|c| js::is_space(c) || c == '<')
        .map_or(text.len(), |i| from + i);
    let address = text[from..to].trim_end_matches(['.', ',', ':', ';', '"', '\'', ')', ']']);
    // Two units: a character outside the basic plane counts as two.
    let units: usize = address.chars().take(2).map(char::len_utf16).sum();
    (units >= 2).then_some(from + address.len())
}

#[derive(Debug, Clone, Copy)]
struct Tail {
    title: Option<(usize, usize)>,
    end: usize,
}

/// `[text](url "title")` within one text.
#[derive(Debug)]
pub(crate) struct Brackets {
    /// The next position from each one that is not a space.
    solid: Vec<usize>,
    /// Quotes that can end a title: followed by the closing parenthesis.
    title_ends: Vec<usize>,
    /// Where an address starting at each position ends.
    url_end: Vec<usize>,
    /// For link text starting at each position, the `]` that ends it.
    text_end: Vec<usize>,
}

#[derive(Debug)]
pub(crate) struct LinkMatch {
    pub text: (usize, usize),
    pub url: (usize, usize),
    pub title: Option<(usize, usize)>,
    pub end: usize,
}

impl Brackets {
    pub fn new(text: &str) -> Self {
        let len = text.len();
        let b = text.as_bytes();

        let mut solid = vec![len; len + 1];
        for (i, c) in text.char_indices().rev() {
            solid[i] = if js::is_space(c) {
                solid[i + c.len_utf8()]
            } else {
                i
            };
        }
        let title_ends = (0..len)
            .filter(|&i| matches!(b[i], b'"' | b'\'') && b.get(solid[i + 1]) == Some(&b')'))
            .collect();

        let mut this = Self {
            solid,
            title_ends,
            url_end: vec![NONE; len + 1],
            text_end: vec![NONE; len + 1],
        };

        // Addresses, from the back: stop here if the rest of the link follows, else take one more piece.
        let mut paren = NONE;
        for (i, c) in text.char_indices().rev() {
            let next = i + c.len_utf8();
            let mut found = if this.tail(text, i).is_some() {
                i
            } else {
                NONE
            };
            if found == NONE && c == '(' && paren != NONE {
                found = this.url_end[paren + 1];
            }
            if found == NONE && c != '\\' && !js::is_space(c) {
                found = this.url_end[next];
            }
            if found == NONE
                && c == '\\'
                && let Some(escaped) = js::char_at(text, next)
                && !js::is_line_terminator(escaped)
            {
                found = this.url_end[next + escaped.len_utf8()];
            }
            this.url_end[i] = found;
            if c == ')' {
                paren = i;
            }
        }

        // Link text, from the back. It is made of characters, `[...]` groups, and a `]` whose next bracket
        // is another `]`; of the places it can reach, the last one followed by a whole link wins.
        let mut close = NONE;
        let mut bracket = 0u8;
        for (i, c) in text.char_indices().rev() {
            let next = match c {
                '[' if close != NONE => close + 1,
                '[' => NONE,
                ']' if bracket == b']' => i + 1,
                ']' => NONE,
                other => i + other.len_utf8(),
            };
            let further = if next == NONE {
                NONE
            } else {
                this.text_end[next]
            };
            this.text_end[i] = if further != NONE {
                further
            } else if text[i..].starts_with("](") && this.href(text, i + 2).is_some() {
                i
            } else {
                NONE
            };
            if c == ']' {
                close = i;
                bracket = b']';
            } else if c == '[' {
                bracket = b'[';
            }
        }
        this
    }

    /// What may follow an address at `at`: an optional `>`, an optional quoted title after a space, and
    /// the closing parenthesis.
    fn tail(&self, text: &str, at: usize) -> Option<Tail> {
        let b = text.as_bytes();
        let at = at + usize::from(b.get(at) == Some(&b'>'));
        let solid = self.solid[at.min(text.len())];
        if solid > at && matches!(b.get(solid), Some(b'"' | b'\'')) {
            let i = self.title_ends.partition_point(|&p| p <= solid);
            if let Some(&quote) = self.title_ends.get(i) {
                return Some(Tail {
                    title: Some((solid + 1, quote)),
                    end: self.solid[quote + 1] + 1,
                });
            }
        }
        (b.get(solid) == Some(&b')')).then_some(Tail {
            title: None,
            end: solid + 1,
        })
    }

    /// The address, title and end of a link whose `(` is just before `at`.
    fn href(&self, text: &str, at: usize) -> Option<((usize, usize), Tail)> {
        let solid = self.solid[at];
        let done = |from: usize| {
            let to = *self.url_end.get(from)?;
            (to != NONE).then(|| self.tail(text, to).map(|tail| ((from, to), tail)))?
        };
        if text.as_bytes().get(solid) == Some(&b'<')
            && let Some(found) = done(solid + 1)
        {
            return Some(found);
        }
        done(solid).or_else(|| {
            // An empty address before the spaces that lead to a title or the parenthesis.
            let space = text[at..solid].chars().next_back()?;
            done(solid - space.len_utf8())
        })
    }

    /// The link at `start`, a `[`.
    pub fn find(&self, text: &str, start: usize) -> Option<LinkMatch> {
        let close = *self.text_end.get(start + 1)?;
        if close == NONE {
            return None;
        }
        let (url, tail) = self.href(text, close + 2)?;
        Some(LinkMatch {
            text: (start + 1, close),
            url,
            title: tail.title,
            end: tail.end,
        })
    }
}

/// A backslash before punctuation in an address stands for the punctuation.
pub(crate) fn unescape_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    let mut chars = url.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next_if(|&n| !n.is_ascii_alphanumeric() && !js::is_space(n))
        {
            out.push(next);
        } else {
            out.push(c);
        }
    }
    out
}
