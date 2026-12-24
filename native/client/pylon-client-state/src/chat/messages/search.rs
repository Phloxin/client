//! Search over the messages a chat holds; nothing is asked of the server.

use pylon_chat_api::{Message, MessageId, MessageKind};

use super::cursor::age;

/// One chat's search bar while it is open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Search {
    query: String,
    /// The match that is meant, by its message: pages that arrive move its place among the matches.
    /// Kept while nothing matches, so that rows loaded again do not begin at the first match.
    current: Option<MessageId>,
}

impl Search {
    pub fn query(&self) -> &str {
        &self.query
    }

    /// A new query starts at its first match.
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.current = None;
    }

    /// The messages holding the query, whatever the case, oldest first. A poll matches by its
    /// question too.
    pub fn matches(&self, rows: &[Message]) -> Vec<MessageId> {
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let holds = |text: &str| text.to_lowercase().contains(&query);
        rows.iter()
            .filter(|m| {
                holds(&m.content)
                    || (m.kind == MessageKind::Interactable
                        && m.label.as_deref().is_some_and(holds))
            })
            .map(|m| m.id.clone())
            .collect()
    }

    /// Where the current match is among `matches`, or else the nearest later one, or else the
    /// nearest earlier one.
    fn place(&self, matches: &[MessageId]) -> Option<usize> {
        let last = matches.len().checked_sub(1)?;
        let at = self.current.as_ref().map_or(0, |current| {
            matches.partition_point(|m| age(m) < age(current))
        });
        Some(at.min(last))
    }

    /// Which of `matches`, oldest first, is current.
    pub fn current<'a>(&self, matches: &'a [MessageId]) -> Option<&'a MessageId> {
        self.place(matches).map(|at| &matches[at])
    }

    /// The matches may be others now. The one that is current among them stays so from here on.
    pub fn settle(&mut self, matches: &[MessageId]) {
        if let Some(current) = self.current(matches) {
            self.current = Some(current.clone());
        }
    }

    /// Goes `delta` matches forward, around the ends.
    pub fn step(&mut self, delta: isize, matches: &[MessageId]) {
        if let Some(from) = self.place(matches) {
            let to = (from as i64 + delta as i64).rem_euclid(matches.len() as i64);
            self.current = Some(matches[to as usize].clone());
        }
    }

    /// "2/7" beside the box, nothing for a blank query.
    pub fn counter(&self, matches: &[MessageId]) -> Option<String> {
        if self.query.trim().is_empty() {
            return None;
        }
        let at = self.place(matches).map_or(0, |i| i + 1);
        Some(format!("{at}/{}", matches.len()))
    }
}
