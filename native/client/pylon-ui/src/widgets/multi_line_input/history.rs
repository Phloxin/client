//! Undo and redo as steps of changes.

use std::collections::VecDeque;
use std::ops::Range;
use std::time::Duration;

use super::model::Selection;
use super::text::{Change, RichText};

pub(super) const MAX_STEPS: usize = 200;

/// Typing that pauses for longer than this starts a new step.
pub(super) const TYPING_PAUSE: Duration = Duration::from_millis(500);

/// Whether an edit may join the step before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Join {
    /// Typing and deleting: joins when it comes soon and touches the place of the edit before it.
    Typing,
    /// A step of its own, apart from the edits before and after it.
    Alone,
}

#[derive(Clone, Debug)]
struct Step {
    changes: Vec<Change>,
    before: Selection,
    after: Selection,
}

/// The place and time of the last edit, while its step may still grow.
#[derive(Clone, Debug)]
struct Last {
    range: Range<usize>,
    at: Duration,
}

#[derive(Clone, Debug)]
pub(super) struct History {
    done: VecDeque<Step>,
    undone: Vec<Step>,
    last: Option<Last>,
    max_steps: usize,
}

impl Default for History {
    fn default() -> Self {
        Self {
            done: VecDeque::new(),
            undone: Vec::new(),
            last: None,
            max_steps: MAX_STEPS,
        }
    }
}

/// An edit to record: what changed, where it began (in the text before it) and what it left behind.
pub(super) struct Edit {
    pub changes: Vec<Change>,
    pub replaced: Range<usize>,
    pub left: Range<usize>,
    pub before: Selection,
    pub after: Selection,
    pub join: Join,
    pub at: Duration,
}

impl History {
    #[cfg(test)]
    pub fn unlimited() -> Self {
        Self {
            max_steps: usize::MAX,
            ..Self::default()
        }
    }

    pub fn undo_depth(&self) -> usize {
        self.done.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.undone.len()
    }

    pub fn record(&mut self, edit: Edit) {
        self.undone.clear();
        let joins = edit.join == Join::Typing
            && self.last.as_ref().is_some_and(|last| {
                edit.at.saturating_sub(last.at) <= TYPING_PAUSE
                    && edit.replaced.start <= last.range.end
                    && edit.replaced.end >= last.range.start
            });
        match self.done.back_mut() {
            Some(step) if joins => {
                for change in edit.changes {
                    append(&mut step.changes, change);
                }
                step.after = edit.after;
            }
            _ => {
                self.done.push_back(Step {
                    changes: edit.changes,
                    before: edit.before,
                    after: edit.after,
                });
                if self.done.len() > self.max_steps {
                    self.done.pop_front();
                }
            }
        }
        self.last = (edit.join == Join::Typing).then_some(Last {
            range: edit.left,
            at: edit.at,
        });
    }

    /// The next edit starts a step of its own.
    pub fn close_step(&mut self) {
        self.last = None;
    }

    /// Takes the last step back in `text`. `applied` hears of every replacement: where, how much went,
    /// how much came.
    pub fn undo(
        &mut self,
        text: &mut RichText,
        applied: &mut dyn FnMut(usize, usize, usize),
    ) -> Option<Selection> {
        let step = self.done.pop_back()?;
        for change in step.changes.iter().rev() {
            text.replace(
                change.at..change.at + change.inserted.len(),
                &change.removed,
            );
            applied(change.at, change.inserted.len(), change.removed.len());
        }
        self.last = None;
        let selection = step.before;
        self.undone.push(step);
        Some(selection)
    }

    pub fn redo(
        &mut self,
        text: &mut RichText,
        applied: &mut dyn FnMut(usize, usize, usize),
    ) -> Option<Selection> {
        let step = self.undone.pop()?;
        for change in &step.changes {
            text.replace(
                change.at..change.at + change.removed.len(),
                &change.inserted,
            );
            applied(change.at, change.removed.len(), change.inserted.len());
        }
        self.last = None;
        let selection = step.after;
        self.done.push_back(step);
        Some(selection)
    }
}

/// Adds a change to a step; text typed straight on becomes part of the insertion before it.
fn append(changes: &mut Vec<Change>, change: Change) {
    if let Some(last) = changes.last_mut()
        && change.removed.is_empty()
        && change.at == last.at + last.inserted.len()
    {
        last.inserted.push(&change.inserted);
    } else {
        changes.push(change);
    }
}
