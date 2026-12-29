// What is remembered of the files in the feeds beyond the row that draws them: rows come and go with
// scrolling, and an opened text is still open when its row comes back. One for the window, since the
// functions that draw a file keep nothing.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use gpui::{App, Global};
use pylon_chat_api::FileId;
use pylon_client_state::files::{FileText, TEXTS_KEPT};
use pylon_ui::widgets::viewers::PreviewText;

#[derive(Default)]
struct Memory {
    /// The texts shown whole.
    opened: HashSet<FileId>,
    lines: HashMap<FileId, Lines>,
    /// The file whose lines were made first comes first.
    order: VecDeque<FileId>,
}

struct Lines {
    /// What they were made from: the model may have fetched the file anew.
    of: Arc<str>,
    text: Arc<PreviewText>,
}

impl Global for Memory {}

pub(crate) fn is_opened(file: &FileId, cx: &App) -> bool {
    cx.try_global::<Memory>()
        .is_some_and(|memory| memory.opened.contains(file))
}

pub(crate) fn set_opened(file: &FileId, opened: bool, cx: &mut App) {
    let memory = cx.default_global::<Memory>();
    if opened {
        memory.opened.insert(file.clone());
    } else {
        memory.opened.remove(file);
    }
}

/// The lines of a text file's beginning, made once for as many files as the model keeps texts of.
pub(crate) fn lines_of(file: &FileId, text: &FileText, cx: &mut App) -> Arc<PreviewText> {
    let memory = cx.default_global::<Memory>();
    if let Some(held) = memory.lines.get(file)
        && Arc::ptr_eq(&held.of, &text.text)
    {
        return Arc::clone(&held.text);
    }
    let made = Arc::new(PreviewText::new(&text.text, text.cut));
    let lines = Lines {
        of: Arc::clone(&text.text),
        text: Arc::clone(&made),
    };
    if memory.lines.insert(file.clone(), lines).is_none() {
        memory.order.push_back(file.clone());
    }
    while memory.order.len() > TEXTS_KEPT {
        if let Some(oldest) = memory.order.pop_front() {
            memory.lines.remove(&oldest);
        }
    }
    made
}
