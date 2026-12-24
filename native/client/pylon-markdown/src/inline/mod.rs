//! Matching one inline construct at a position of a text. Rules are tried in the dialect's order; of
//! italic, bold and underline the longest match wins, italic over bold over underline on a tie.

mod code;
mod emphasis;
pub(crate) mod link;

pub(crate) use code::code_text;

use code::Backticks;
use emphasis::{Doubles, Singles, Tildes};
use link::{Angles, Brackets};

use crate::js;

/// What matched, with byte offsets into the text.
#[derive(Debug)]
pub(crate) enum Token {
    Escape(char),
    Everyone,
    Mention {
        id: (usize, usize),
    },
    Autolink {
        address: (usize, usize),
    },
    Url,
    Link(link::LinkMatch),
    Em {
        content: (usize, usize),
    },
    Strong {
        content: (usize, usize),
    },
    Underline {
        content: (usize, usize),
    },
    Strike {
        content: (usize, usize),
    },
    Code {
        ticks: usize,
        content: (usize, usize),
    },
    Br,
    Text,
}

/// The tables of one text, each made when a rule first needs it.
pub(crate) struct Index<'a> {
    text: &'a str,
    stops: Option<Vec<usize>>,
    strong: Option<Doubles>,
    underline: Option<Doubles>,
    strike: Option<Tildes>,
    stars: Option<Singles>,
    underscores: Option<Singles>,
    backticks: Option<Backticks>,
    angles: Option<Angles>,
    brackets: Option<Brackets>,
}

impl<'a> Index<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            stops: None,
            strong: None,
            underline: None,
            strike: None,
            stars: None,
            underscores: None,
            backticks: None,
            angles: None,
            brackets: None,
        }
    }

    /// The inline construct at `at`, and where it ends. `after_space` says that what was read before is
    /// nothing or ends in a space.
    pub fn next(&mut self, at: usize, after_space: bool) -> (Token, usize) {
        let text = self.text;
        let rest = &text[at..];
        let first = rest.as_bytes().first().copied().unwrap_or(0);

        if first == b'\\'
            && let Some(c) = js::char_at(text, at + 1)
            && !c.is_ascii_alphanumeric()
            && !js::is_space(c)
        {
            return (Token::Escape(c), at + 1 + c.len_utf8());
        }
        if let Some(found) = everyone(rest, after_space) {
            return (Token::Everyone, at + found);
        }
        match first {
            b'<' => {
                if let Some(digits) = rest.strip_prefix("<@") {
                    let count = digits.bytes().take_while(u8::is_ascii_digit).count();
                    if count > 0 && digits[count..].starts_with('>') {
                        let id = (at + 2, at + 2 + count);
                        return (Token::Mention { id }, id.1 + 1);
                    }
                }
                let angles = self.angles.get_or_insert_with(|| Angles::new(text));
                if let Some((address, end)) = angles.find(text, at) {
                    return (Token::Autolink { address }, end);
                }
            }
            b'h' => {
                if let Some(end) = link::bare_url(text, at) {
                    return (Token::Url, end);
                }
            }
            b'[' => {
                let brackets = self.brackets.get_or_insert_with(|| Brackets::new(text));
                if let Some(found) = brackets.find(text, at) {
                    let end = found.end;
                    return (Token::Link(found), end);
                }
            }
            b'*' | b'_' => {
                if let Some(found) = self.emphasis(at, first) {
                    return found;
                }
            }
            b'~' => {
                if rest.starts_with("~~") {
                    let strike = self.strike.get_or_insert_with(|| Tildes::new(text));
                    if let Some(close) = strike.close(text, at + 2) {
                        let content = (at + 2, close);
                        return (Token::Strike { content }, close + 2);
                    }
                }
            }
            b'`' => {
                let ticks = self.backticks.get_or_insert_with(|| Backticks::new(text));
                if let Some(code) = ticks.find(at) {
                    let token = Token::Code {
                        ticks: code.ticks,
                        content: code.content,
                    };
                    return (token, code.end);
                }
            }
            _ => {}
        }
        self.plain(at)
    }

    /// The rules that hold in any mode, for the block grammar to fall back on: `@everyone`, a hard break
    /// and plain text.
    pub fn next_any_mode(&mut self, at: usize, after_space: bool) -> (Token, usize) {
        match everyone(&self.text[at..], after_space) {
            Some(found) => (Token::Everyone, at + found),
            None => self.plain(at),
        }
    }

    fn plain(&mut self, at: usize) -> (Token, usize) {
        let text = self.text;
        let spaces = js::run_end(text, at, b' ');
        if spaces - at >= 2 && text.as_bytes().get(spaces) == Some(&b'\n') {
            return (Token::Br, spaces + 1);
        }
        let step = js::char_at(text, at).map_or(1, char::len_utf8);
        let stops = self.stops.get_or_insert_with(|| text_stops(text));
        (Token::Text, stops[at + step])
    }

    fn emphasis(&mut self, at: usize, marker: u8) -> Option<(Token, usize)> {
        let text = self.text;
        let double = text.as_bytes().get(at + 1) == Some(&marker);
        let star = marker == b'*';

        // Italic with `*` wants something other than a space right after it.
        let italic = if star && js::char_at(text, at + 1).is_none_or(js::is_space) {
            None
        } else if star {
            let stars = self.stars.get_or_insert_with(|| Singles::stars(text));
            stars.close(text, at + 1)
        } else {
            let underscores = self
                .underscores
                .get_or_insert_with(|| Singles::underscores(text));
            underscores.close(text, at + 1)
        };
        let pair = if !double {
            None
        } else if star {
            let strong = self.strong.get_or_insert_with(|| Doubles::new(text, b'*'));
            strong.close(at + 2)
        } else {
            let underline = self
                .underline
                .get_or_insert_with(|| Doubles::new(text, b'_'));
            underline.close(at + 2)
        };

        // The longer match wins; italic wins a tie.
        if let Some(close) = pair
            && italic.is_none_or(|single| close + 2 > single + 1)
        {
            let content = (at + 2, close);
            let token = if star {
                Token::Strong { content }
            } else {
                Token::Underline { content }
            };
            return Some((token, close + 2));
        }
        italic.map(|close| {
            let content = (at + 1, close);
            (Token::Em { content }, close + 1)
        })
    }
}

/// The length of `@everyone` standing alone between spaces.
fn everyone(rest: &str, after_space: bool) -> Option<usize> {
    let after = rest.strip_prefix("@everyone")?;
    (after_space && after.chars().next().is_none_or(js::is_space)).then_some("@everyone".len())
}

/// For each position, the next one at which a run of plain text must end: before punctuation, a blank
/// line, a hard break or a `word:` that may start a link.
fn text_stops(text: &str) -> Vec<usize> {
    let mut stops = vec![text.len(); text.len() + 1];
    let b = text.as_bytes();
    // Whether the word running from here is followed by a colon and more.
    let mut word_colon = false;
    // Spaces from here, and whether a newline follows them.
    let mut spaces = 0;
    let mut before_newline = false;
    let mut next_char: Option<char> = None;
    for (i, c) in text.char_indices().rev() {
        if c == ' ' {
            if spaces == 0 {
                before_newline = next_char == Some('\n');
            }
            spaces += 1;
        } else {
            spaces = 0;
        }
        word_colon = js::is_word(c)
            && match next_char {
                Some(':') => js::char_at(text, i + 2).is_some_and(|n| !js::is_space(n)),
                Some(n) if js::is_word(n) => word_colon,
                _ => false,
            };
        let special = c < '\u{c0}' && !c.is_ascii_alphanumeric() && !js::is_space(c);
        let stop = special
            || (c == '\n' && b.get(i + 1) == Some(&b'\n'))
            || (spaces >= 2 && before_newline)
            || word_colon;
        stops[i] = if stop { i } else { stops[i + c.len_utf8()] };
        next_char = Some(c);
    }
    stops
}
