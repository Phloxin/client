//! One line of text with people in it. They stay ids until the line is drawn, so that a rename
//! changes no row.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pylon_chat_api::{ClientId, MessageId};
use pylon_markdown::plain_preview;

use super::build::Row;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinePart {
    Text(String),
    /// Somebody's name; `Unknown` once they have left.
    Name(ClientId),
    /// A mention: `@` and the name, or `@unknown`.
    Mention(ClientId),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line(pub Vec<LinePart>);

impl Line {
    pub(super) fn text(text: impl Into<String>) -> Self {
        Self(vec![LinePart::Text(text.into())])
    }

    pub(super) fn then(mut self, text: impl Into<String>) -> Self {
        self.0.push(LinePart::Text(text.into()));
        self
    }

    pub(super) fn name(client: &ClientId) -> Self {
        Self(vec![LinePart::Name(client.clone())])
    }

    /// The line with everybody's name in it.
    pub fn with_names(&self, name_of: impl Fn(&ClientId) -> Option<String>) -> String {
        let name = |id| name_of(id).filter(|name| !name.is_empty());
        let mut out = String::new();
        for part in &self.0 {
            match part {
                LinePart::Text(text) => out.push_str(text),
                LinePart::Name(id) => out.push_str(name(id).as_deref().unwrap_or("Unknown")),
                LinePart::Mention(id) => {
                    out.push('@');
                    out.push_str(name(id).as_deref().unwrap_or("unknown"));
                }
            }
        }
        out
    }

    /// A message's text on one line: the inline markdown the chat would draw is taken off, fenced
    /// code is named instead of shown, white space is collapsed and `<@id>` is a mention.
    pub(super) fn of_content(content: &str) -> Self {
        // A mention comes back as `@` and the token it was, to be found below: a line holds who is
        // meant and not their name.
        let preview = plain_preview(content, usize::MAX, |id| Some(format!("<@{id}>")));
        let mut text = preview.replace("@<@", "<@");
        let mut parts = Vec::new();
        let mut plain = 0;
        let mut from = 0;
        while let Some(found) = text[from..].find("<@") {
            let open = from + found;
            let digits = open + 2;
            let client = text[digits..]
                .find('>')
                .and_then(|len| ClientId::parse(&text[digits..digits + len]));
            match client {
                Some(client) => {
                    if plain < open {
                        parts.push(LinePart::Text(text[plain..open].to_owned()));
                    }
                    plain = digits + client.as_str().len() + 1;
                    from = plain;
                    parts.push(LinePart::Mention(client));
                }
                None => from = digits,
            }
        }
        if plain < text.len() {
            parts.push(LinePart::Text(text.split_off(plain)));
        }
        Self(parts)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn join(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }
}

/// The most of a text, in bytes, that goes into a line cut to one row: more than the widest window
/// has room for.
const LINE_BYTES: usize = 1024;

/// The start of a text, as much as a line is made of.
pub(super) fn shown_part(content: &str) -> &str {
    let content = content.trim_start();
    if content.len() <= LINE_BYTES {
        return content;
    }
    let mut end = LINE_BYTES;
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    &content[..end]
}

/// The lines of the messages replies answer, kept from one making of a list to the next: many
/// replies may answer one message, and a line costs more to read than all else in its row.
#[derive(Debug, Clone, Default)]
pub(super) struct OriginalLines {
    /// By message, with the text each was made from: an edited original has another.
    held: HashMap<MessageId, (String, Arc<Line>)>,
}

impl OriginalLines {
    /// The line for a message with this text.
    pub fn line(&mut self, message: &MessageId, content: &str) -> Arc<Line> {
        let content = shown_part(content);
        if let Some((from, line)) = self.held.get(message)
            && from == content
        {
            return Arc::clone(line);
        }
        let line = Arc::new(Line::of_content(content));
        let entry = (content.to_owned(), Arc::clone(&line));
        self.held.insert(message.clone(), entry);
        line
    }

    /// Forgets the lines of messages no row answers any more.
    pub fn keep_answered(&mut self, rows: &[Row]) {
        let replies = rows.iter().filter_map(|row| row.message()?.reply.as_ref());
        let answered: HashSet<&MessageId> = replies.map(|reply| &reply.message).collect();
        self.held.retain(|message, _| answered.contains(message));
    }
}

/// The words of a text with one space between them.
pub(super) fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split(is_space).filter(|word| !word.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}
