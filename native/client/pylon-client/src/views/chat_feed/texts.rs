// The texts of a feed's messages, made ready to be drawn once for each version of a message, and the
// one selection of a window.

use std::{collections::HashMap, sync::Arc};

use gpui::{App, Global};
use pylon_client_state::chat::rows::EmojiSize;
use pylon_ui::widgets::markdown_view::{
    MarkdownOptions, MarkdownSelection, MarkdownSize, PreparedMarkdown,
};

/// How many are kept. The one drawn longest ago goes first.
const KEPT: usize = 1000;

/// A version of a message, and whether its text stands beside the author's name.
type Key = (u64, bool);

struct Held {
    text: Arc<PreparedMarkdown>,
    /// When it was last asked for.
    turn: u64,
}

#[derive(Default)]
pub(super) struct Texts {
    held: HashMap<Key, Held>,
    turn: u64,
    /// How many were made.
    #[cfg(test)]
    pub made: usize,
}

impl Texts {
    /// The text of the message version `fingerprint`; `source` is asked for only when it is new.
    pub fn get(
        &mut self,
        fingerprint: u64,
        beside: bool,
        emoji: EmojiSize,
        source: impl FnOnce() -> String,
    ) -> Arc<PreparedMarkdown> {
        self.turn += 1;
        let key = (fingerprint, beside);
        if let Some(held) = self.held.get_mut(&key) {
            held.turn = self.turn;
            return Arc::clone(&held.text);
        }
        if self.held.len() >= KEPT {
            let oldest = self.held.iter().min_by_key(|(_, held)| held.turn);
            if let Some(oldest) = oldest.map(|(key, _)| *key) {
                self.held.remove(&oldest);
            }
        }
        let options = MarkdownOptions {
            size: match emoji {
                EmojiSize::Normal => MarkdownSize::Normal,
                EmojiSize::Medium => MarkdownSize::Medium,
                EmojiSize::Large => MarkdownSize::Large,
            },
            compact: beside,
        };
        let text = Arc::new(PreparedMarkdown::new(&source(), options));
        #[cfg(test)]
        {
            self.made += 1;
        }
        let held = Held {
            text: Arc::clone(&text),
            turn: self.turn,
        };
        self.held.insert(key, held);
        text
    }
}

struct WindowSelection(MarkdownSelection);

impl Global for WindowSelection {}

/// The selection every text of the window shares, so that there is never more than one.
pub(crate) fn selection(cx: &mut App) -> MarkdownSelection {
    if let Some(WindowSelection(selection)) = cx.try_global() {
        return selection.clone();
    }
    let selection = MarkdownSelection::new(cx);
    cx.set_global(WindowSelection(selection.clone()));
    selection
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_made_once_and_the_one_unused_longest_goes_when_there_are_too_many() {
        let mut texts = Texts::default();
        let mut ask = |version: u64| {
            texts.get(version, false, EmojiSize::Normal, || {
                format!("text {version}")
            });
            texts.made
        };
        for version in 0..1000 {
            assert_eq!(ask(version), version as usize + 1);
        }
        assert_eq!(ask(0), 1000);
        // One too many: the second goes, since the first was asked for again.
        assert_eq!(ask(1000), 1001);
        assert_eq!(ask(0), 1001);
        assert_eq!(ask(1), 1002);
        assert_eq!(texts.held.len(), 1000);
    }
}
