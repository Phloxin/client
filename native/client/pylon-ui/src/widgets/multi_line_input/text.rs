//! The text of the editor: characters and mention pills, and its form on the wire.
//!
//! A pill is one character of the text, [`PILL`], with its mention kept beside it. That makes it one
//! caret stop that no selection edge can fall into, and one unit in every kind of offset.

use std::ops::Range;
use std::sync::Arc;

use super::graphemes;

/// Stands for a pill in the text. The same character pasted as text has no entry among the pills and
/// stays a character.
pub(super) const PILL: char = '\u{fffc}';
pub(super) const PILL_LEN: usize = PILL.len_utf8();

const EVERYONE: &str = "everyone";
const EVERYONE_TOKEN: &str = "@everyone";

/// Whom a pill mentions.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mention {
    Everyone,
    /// The person's id as its decimal digits, exactly as the wire has it.
    User(Arc<str>),
}

impl Mention {
    /// The mention for an id: `everyone`, or decimal digits. Anything else has no form on the wire.
    pub fn from_id(id: &str) -> Option<Self> {
        if id == EVERYONE {
            Some(Self::Everyone)
        } else if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            Some(Self::User(id.into()))
        } else {
            None
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Everyone => EVERYONE,
            Self::User(id) => id,
        }
    }

    /// What the server reads: `@everyone` or `<@id>`.
    pub fn token(&self) -> String {
        match self {
            Self::Everyone => EVERYONE_TOKEN.to_string(),
            Self::User(id) => format!("<@{id}>"),
        }
    }

    fn token_len(&self) -> usize {
        match self {
            Self::Everyone => EVERYONE_TOKEN.len(),
            Self::User(id) => id.len() + 3,
        }
    }

    /// The name a pill shows, without its `@`. Somebody `names` does not know reads as "unknown".
    pub fn name(&self, names: Names) -> String {
        match self {
            Self::Everyone => EVERYONE.to_string(),
            Self::User(id) => names(id)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "unknown".to_string()),
        }
    }
}

/// Looks up the name of a person by id.
pub type Names<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Pill {
    pub at: usize,
    pub mention: Mention,
}

/// `\r\n` and a lone `\r` become `\n`.
pub fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Characters and pills. Every offset is in UTF-8 bytes of `text`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RichText {
    text: String,
    /// In order of their place.
    pills: Vec<Pill>,
}

impl RichText {
    pub fn plain(text: &str) -> Self {
        Self {
            text: normalize_line_endings(text),
            pills: Vec::new(),
        }
    }

    pub fn pill(mention: Mention) -> Self {
        Self {
            text: PILL.to_string(),
            pills: vec![Pill { at: 0, mention }],
        }
    }

    /// Reads a message: `<@digits>` anywhere, and `@everyone` standing alone, become pills.
    pub fn from_wire(wire: &str) -> Self {
        let wire = normalize_line_endings(wire);
        let mut out = Self::default();
        for (i, line) in wire.split('\n').enumerate() {
            if i > 0 {
                out.text.push('\n');
            }
            out.push_wire_line(line);
        }
        out
    }

    fn push_wire_line(&mut self, line: &str) {
        let mut done = 0;
        for (range, mention) in tokens(line) {
            self.text.push_str(&line[done..range.start]);
            self.pills.push(Pill {
                at: self.text.len(),
                mention,
            });
            self.text.push(PILL);
            done = range.end;
        }
        self.text.push_str(&line[done..]);
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn pills(&self) -> &[Pill] {
        &self.pills
    }

    fn pills_in(&self, range: &Range<usize>) -> Range<usize> {
        let first = self.pills.partition_point(|pill| pill.at < range.start);
        let last = self.pills.partition_point(|pill| pill.at < range.end);
        first..last.max(first)
    }

    pub fn pill_at(&self, at: usize) -> Option<&Mention> {
        self.pills
            .binary_search_by_key(&at, |pill| pill.at)
            .ok()
            .map(|i| &self.pills[i].mention)
    }

    pub fn pill_ending_at(&self, at: usize) -> Option<&Mention> {
        self.pill_at(at.checked_sub(PILL_LEN)?)
    }

    pub fn slice(&self, range: Range<usize>) -> Self {
        Self {
            text: self.text[range.clone()].to_string(),
            pills: self.pills[self.pills_in(&range)]
                .iter()
                .map(|pill| Pill {
                    at: pill.at - range.start,
                    mention: pill.mention.clone(),
                })
                .collect(),
        }
    }

    pub fn push(&mut self, other: &Self) {
        let end = self.len();
        self.replace(end..end, other);
    }

    /// Puts `with` in place of `range` and gives back what stood there.
    pub fn replace(&mut self, range: Range<usize>, with: &Self) -> Self {
        let removed = self.slice(range.clone());
        let inside = self.pills_in(&range);
        for pill in &mut self.pills[inside.end..] {
            pill.at = pill.at - range.len() + with.len();
        }
        self.pills.splice(
            inside,
            with.pills.iter().map(|pill| Pill {
                at: pill.at + range.start,
                mention: pill.mention.clone(),
            }),
        );
        self.text.replace_range(range, &with.text);
        removed
    }

    /// The message as the server reads it.
    pub fn wire(&self) -> String {
        self.with_pills_as(|mention| mention.token())
    }

    /// The text with every pill written as `@name`.
    pub fn with_names(&self, names: Names) -> String {
        self.with_pills_as(|mention| format!("@{}", mention.name(names)))
    }

    fn with_pills_as(&self, write: impl Fn(&Mention) -> String) -> String {
        let mut out = String::with_capacity(self.text.len());
        let mut done = 0;
        for pill in &self.pills {
            out.push_str(&self.text[done..pill.at]);
            out.push_str(&write(&pill.mention));
            done = pill.at + PILL_LEN;
        }
        out.push_str(&self.text[done..]);
        out
    }

    /// The line `at` stands in, without its line break.
    pub fn line_at(&self, at: usize) -> Range<usize> {
        let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[at..].find('\n').map_or(self.len(), |i| at + i);
        start..end
    }

    /// The stretch around `at` that holds no pill; a pill joins no character beside it.
    fn between_pills(&self, at: usize) -> Range<usize> {
        let after = self.pills.partition_point(|pill| pill.at < at);
        let start = after
            .checked_sub(1)
            .map_or(0, |before| self.pills[before].at + PILL_LEN);
        let end = self.pills.get(after).map_or(self.len(), |pill| pill.at);
        start..end
    }

    /// `at`, or the start of the character it falls into.
    pub fn char_floor(&self, at: usize) -> usize {
        let mut at = at.min(self.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    pub fn next_stop(&self, at: usize) -> usize {
        if at >= self.len() {
            return self.len();
        }
        if self.pill_at(at).is_some() {
            return at + PILL_LEN;
        }
        let around = self.between_pills(at);
        around.start + graphemes::next(&self.text[around.clone()], at - around.start)
    }

    pub fn previous_stop(&self, at: usize) -> usize {
        if at == 0 {
            return 0;
        }
        if self.pill_ending_at(at).is_some() {
            return at - PILL_LEN;
        }
        let around = self.between_pills(at);
        around.start + graphemes::previous(&self.text[around.clone()], at - around.start)
    }

    pub fn is_stop(&self, at: usize) -> bool {
        if at > self.len() || !self.text.is_char_boundary(at) {
            return false;
        }
        let around = self.between_pills(at);
        graphemes::is_stop(&self.text[around.clone()], at - around.start)
    }

    /// `at`, or the first caret stop after it when a caret may not stand there.
    pub fn stop_from(&self, at: usize) -> usize {
        let at = self.char_floor(at);
        if self.is_stop(at) {
            at
        } else {
            self.next_stop(self.previous_stop(at))
        }
    }

    pub fn offset_to_utf16(&self, at: usize) -> usize {
        self.text[..self.char_floor(at)]
            .chars()
            .map(char::len_utf16)
            .sum()
    }

    /// The offset of a count of UTF-16 units. Inside a character of two units: its start.
    pub fn offset_from_utf16(&self, units: usize) -> usize {
        let mut seen = 0;
        for (at, c) in self.text.char_indices() {
            seen += c.len_utf16();
            if seen > units {
                return at;
            }
        }
        self.len()
    }
}

/// The mention tokens of one line of a message, in order.
///
/// `@everyone` counts only between white space or the line's ends, which is what the server pings on.
fn tokens(line: &str) -> Vec<(Range<usize>, Mention)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = line[from..].find(['<', '@']) {
        let at = from + found;
        let rest = &line[at..];
        if let Some(digits) = rest.strip_prefix("<@") {
            let count = digits.bytes().take_while(u8::is_ascii_digit).count();
            if count > 0 && digits[count..].starts_with('>') {
                let end = at + count + 3;
                out.push((at..end, Mention::User(digits[..count].into())));
                from = end;
                continue;
            }
        } else if let Some(after) = rest.strip_prefix(EVERYONE_TOKEN)
            && line[..at]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
            && after.chars().next().is_none_or(char::is_whitespace)
        {
            let end = at + EVERYONE_TOKEN.len();
            out.push((at..end, Mention::Everyone));
            from = end;
            continue;
        }
        from = at + 1;
    }
    out
}

/// Where offsets of a text fall in its wire form, and back.
pub(super) struct WireMap {
    /// Per pill: its place in the text, its place on the wire, the length of its token.
    pills: Vec<(usize, usize, usize)>,
}

impl WireMap {
    pub fn new(text: &RichText) -> Self {
        let mut grown = 0;
        Self {
            pills: text
                .pills
                .iter()
                .map(|pill| {
                    let token = pill.mention.token_len();
                    let entry = (pill.at, pill.at + grown, token);
                    grown += token - PILL_LEN;
                    entry
                })
                .collect(),
        }
    }

    pub fn to_wire(&self, at: usize) -> usize {
        match self
            .pills
            .partition_point(|pill| pill.0 < at)
            .checked_sub(1)
        {
            Some(before) => {
                let (pill, wire, token) = self.pills[before];
                wire + token + (at - pill - PILL_LEN)
            }
            None => at,
        }
    }

    /// The place of a wire offset. One inside a mention's token goes before the pill, or after it when
    /// `after` is set.
    pub fn to_text(&self, wire_at: usize, after: bool) -> usize {
        match self
            .pills
            .partition_point(|pill| pill.1 < wire_at)
            .checked_sub(1)
        {
            Some(before) => {
                let (pill, wire, token) = self.pills[before];
                if wire_at >= wire + token {
                    pill + PILL_LEN + (wire_at - wire - token)
                } else if after {
                    pill + PILL_LEN
                } else {
                    pill
                }
            }
            None => wire_at,
        }
    }
}

/// One replacement: at `at`, `removed` gave way to `inserted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub at: usize,
    pub removed: RichText,
    pub inserted: RichText,
}

/// The smallest single replacement that turns `before` into `after`, or `None` when they are equal.
pub(super) fn difference(before: &RichText, after: &RichText) -> Option<Change> {
    if before == after {
        return None;
    }
    let same = |a: usize, b: usize| before.pill_at(a) == after.pill_at(b);
    let mut start = 0;
    for ((i, a), b) in before.text.char_indices().zip(after.text.chars()) {
        if a != b || (a == PILL && !same(i, i)) {
            break;
        }
        start = i + a.len_utf8();
    }
    let (mut end_before, mut end_after) = (before.len(), after.len());
    for (a, b) in before.text[start..]
        .chars()
        .rev()
        .zip(after.text[start..].chars().rev())
    {
        let (at_before, at_after) = (end_before - a.len_utf8(), end_after - b.len_utf8());
        if a != b || (a == PILL && !same(at_before, at_after)) {
            break;
        }
        (end_before, end_after) = (at_before, at_after);
    }
    Some(Change {
        at: start,
        removed: before.slice(start..end_before),
        inserted: after.slice(start..end_after),
    })
}

/// The change that brings one line into the form [`RichText::from_wire`] gives its wire text, or `None`
/// when it has it already.
pub(super) fn normalize_line(text: &RichText, line: Range<usize>) -> Option<Change> {
    let source = &text.text[line.clone()];
    if text.pills_in(&line).is_empty() && !source.contains(['<', '@']) {
        return None;
    }
    let now = text.slice(line.clone());
    let mut normal = RichText::default();
    normal.push_wire_line(&now.wire());
    let mut change = difference(&now, &normal)?;
    change.at += line.start;
    Some(change)
}
