//! The editor without a window: text and pills, caret and selection, undo, composition.

use std::ops::Range;
use std::time::Duration;

use super::history::{Edit, History, Join};
use super::text::{
    Change, Mention, Names, PILL, PILL_LEN, RichText, WireMap, difference, normalize_line,
    normalize_line_endings,
};
use super::wrap::{Affinity, Wrap};

/// The caret (`head`) and the other end of the selection. Offsets are UTF-8 bytes of
/// [`MultiLineInputModel::text`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// The caret stands at the start of the selection.
    pub fn is_reversed(self) -> bool {
        self.head < self.anchor
    }
}

/// What a format key puts around the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Bold,
    Italic,
    Underline,
    Code,
    Strike,
}

impl Format {
    pub const ALL: [Self; 5] = [
        Self::Bold,
        Self::Italic,
        Self::Underline,
        Self::Code,
        Self::Strike,
    ];

    pub fn marker(self) -> &'static str {
        match self {
            Self::Bold => "**",
            Self::Italic => "*",
            Self::Underline => "__",
            Self::Code => "`",
            Self::Strike => "~~",
        }
    }
}

/// An `@` being typed: where it stands and what follows it up to the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedMention {
    pub at: usize,
    pub query: String,
}

/// Text taken out by copy or cut: as other programs get it, and as this one can put it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copied {
    /// Pills as `@name`.
    pub plain: String,
    /// Pills as their tokens.
    pub wire: String,
}

/// What one gesture of the mouse selects by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granularity {
    Character,
    Word,
    Line,
}

/// Everything that belongs to one text: characters, pills, selection and undo history. Taken out of one
/// editor and put back, it goes on as it was.
#[derive(Clone, Debug, Default)]
pub struct EditorState {
    pub(super) text: RichText,
    selection: Selection,
    affinity: Affinity,
    history: History,
}

impl EditorState {
    /// A message or a draft, with the caret after its last character and nothing to undo.
    pub fn from_wire(wire: &str) -> Self {
        let text = RichText::from_wire(wire);
        Self {
            selection: Selection::caret(text.len()),
            text,
            ..Self::default()
        }
    }

    pub fn wire(&self) -> String {
        self.text.wire()
    }
}

/// An open composition of an input method.
#[derive(Clone, Debug)]
struct Composition {
    /// The text and selection as they were before it, to make it one undo step.
    before: RichText,
    selection_before: Selection,
}

/// A replacement as offsets only, for whatever follows the text along: at `at`, `removed` bytes gave way
/// to `inserted` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shift {
    pub at: usize,
    pub removed: usize,
    pub inserted: usize,
}

impl Shift {
    /// Where an offset goes. One inside what was removed, or right at an insertion, goes to its end when
    /// `after` is set, otherwise to its start.
    pub fn map(self, offset: usize, after: bool) -> usize {
        if offset < self.at || (offset == self.at && !after) {
            offset
        } else if offset > self.at + self.removed || (offset == self.at + self.removed && after) {
            offset - self.removed + self.inserted
        } else if after {
            self.at + self.inserted
        } else {
            self.at
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum TextEvent {
    Shifted(Shift),
    /// Another text altogether.
    Replaced,
}

/// Plain-Rust state machine of the several-line editor.
///
/// Outside a composition the text always has the form its wire text reads back as: a stand-alone
/// `@everyone` and every `<@digits>` is a pill, nothing else is.
#[derive(Clone, Debug, Default)]
pub struct MultiLineInputModel {
    state: EditorState,
    composition: Option<Composition>,
    marked: Option<Range<usize>>,
    /// The column Up and Down keep while they are pressed in a row.
    goal_x: Option<f32>,
    /// What the running mouse gesture started on.
    gesture: Option<(Range<usize>, Granularity)>,
    now: Duration,
    revision: u64,
    events: Vec<TextEvent>,
    /// Nothing typed becomes a pill, and a line break is a space.
    plain: bool,
}

impl MultiLineInputModel {
    pub fn from_wire(wire: &str) -> Self {
        Self {
            state: EditorState::from_wire(wire),
            ..Self::default()
        }
    }

    /// Words that stay as they are typed, on one line.
    pub fn plain(text: &str) -> Self {
        let mut model = Self {
            plain: true,
            ..Self::default()
        };
        let text = model.taken(text);
        model.state.selection = Selection::caret(text.len());
        model.state.text = text;
        model
    }

    pub fn is_plain(&self) -> bool {
        self.plain
    }

    fn taken(&self, text: &str) -> RichText {
        let text = RichText::plain(text);
        if self.plain && text.as_str().contains('\n') {
            return RichText::plain(&text.as_str().replace('\n', " "));
        }
        text
    }

    #[cfg(test)]
    pub(super) fn with_unlimited_undo(mut self) -> Self {
        self.state.history = History::unlimited();
        self
    }

    /// The time the edits that follow happen at, on any clock that only runs forward.
    pub fn set_now(&mut self, now: Duration) {
        self.now = now;
    }

    // ── Reading ─────────────────────────────────────────────────────────────

    /// The characters, every pill as one U+FFFC.
    pub fn text(&self) -> &str {
        self.state.text.as_str()
    }

    pub(super) fn rich_text(&self) -> &RichText {
        &self.state.text
    }

    /// Changes with every change of the text.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn wire(&self) -> String {
        self.state.text.wire()
    }

    /// The text to send: the wire text without white space at its ends.
    pub fn message(&self) -> String {
        self.wire().trim().to_string()
    }

    /// Nothing to send. A pill alone is something.
    pub fn is_blank(&self) -> bool {
        self.text().trim().is_empty()
    }

    /// No content at all, not even white space.
    pub fn is_empty(&self) -> bool {
        self.state.text.is_empty()
    }

    pub fn selection(&self) -> Selection {
        self.state.selection
    }

    pub fn affinity(&self) -> Affinity {
        self.state.affinity
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn is_composing(&self) -> bool {
        self.composition.is_some()
    }

    pub fn undo_depth(&self) -> usize {
        self.state.history.undo_depth()
    }

    pub fn redo_depth(&self) -> usize {
        self.state.history.redo_depth()
    }

    /// The pills in order: where each stands and whom it mentions.
    pub fn mentions(&self) -> impl Iterator<Item = (usize, &Mention)> {
        let pills = self.state.text.pills();
        pills.iter().map(|pill| (pill.at, &pill.mention))
    }

    pub fn offset_to_utf16(&self, at: usize) -> usize {
        self.state.text.offset_to_utf16(at)
    }

    pub fn offset_from_utf16(&self, units: usize) -> usize {
        self.state.text.offset_from_utf16(units)
    }

    /// `at`, or the next place a caret may stand.
    pub fn stop_from(&self, at: usize) -> usize {
        self.state.text.stop_from(at)
    }

    pub fn is_stop(&self, at: usize) -> bool {
        self.state.text.is_stop(at)
    }

    /// The `@` query the caret stands at the end of. It starts at the start of a line or after white
    /// space, and holds no white space, no other `@` and no pill.
    pub fn typed_mention(&self) -> Option<TypedMention> {
        if !self.state.selection.is_empty() && !self.is_composing() {
            return None;
        }
        let text = self.text();
        let caret = self.state.selection.head;
        let white = |c: char| c.is_whitespace() || c == '\u{feff}';
        let mut before = text[..caret].char_indices().rev();
        let at = loop {
            match before.next() {
                Some((at, '@')) => break at,
                Some((_, c)) if !white(c) && c != PILL => {}
                _ => return None,
            }
        };
        before
            .next()
            .is_none_or(|(_, c)| white(c))
            .then(|| TypedMention {
                at,
                query: text[at + 1..caret].to_string(),
            })
    }

    /// Whether pasting `pasted` would take the message past `limit` characters. A selection the paste
    /// replaces still counts, so this can be a little high.
    pub fn paste_too_long(&self, pasted: &str, limit: Option<usize>) -> bool {
        limit.is_some_and(|limit| {
            let there = self.wire().trim().chars().count();
            there + normalize_line_endings(pasted).chars().count() > limit
        })
    }

    pub(super) fn take_events(&mut self) -> Vec<TextEvent> {
        std::mem::take(&mut self.events)
    }

    // ── Whole texts ─────────────────────────────────────────────────────────

    /// Takes the text out, history and selection with it, and leaves an empty editor.
    pub fn take_state(&mut self) -> EditorState {
        self.replace_state(EditorState::default())
    }

    /// Puts a text in, and gives back the one that was there.
    pub fn replace_state(&mut self, state: EditorState) -> EditorState {
        self.commit_composition();
        self.goal_x = None;
        self.gesture = None;
        self.revision += 1;
        self.events.clear();
        self.events.push(TextEvent::Replaced);
        let mut before = std::mem::replace(&mut self.state, state);
        before.history.close_step();
        before
    }

    /// Replaces the whole text as one undo step; the caret goes to its end.
    pub fn set_wire(&mut self, wire: &str) -> bool {
        self.commit_composition();
        let with = RichText::from_wire(wire);
        if with == self.state.text {
            return false;
        }
        self.edit(Join::Alone, |edit| {
            let all = 0..edit.model.state.text.len();
            let end = with.len();
            edit.replace(all, with);
            edit.select(Selection::caret(end));
        })
    }

    /// Empties the editor with nothing left to undo, so that a sent message cannot be brought back and
    /// sent again.
    pub fn clear(&mut self) {
        self.replace_state(EditorState::default());
    }

    // ── Editing ─────────────────────────────────────────────────────────────

    /// Runs one edit: afterwards the lines it touched are in wire form, the caret stands where a caret
    /// may, and the whole is recorded for undo. Says whether anything changed.
    fn edit(&mut self, join: Join, f: impl FnOnce(&mut Editing)) -> bool {
        self.commit_composition();
        let before = self.state.selection;
        let mut editing = Editing {
            model: self,
            changes: Vec::new(),
            touched: None,
            replaced: None,
        };
        f(&mut editing);
        let Editing {
            mut changes,
            touched,
            replaced,
            ..
        } = editing;
        let (Some(touched), Some(replaced)) = (touched, replaced) else {
            return false;
        };
        let left = self.normalize(touched, &mut changes);
        self.settle();
        self.state.history.record(Edit {
            changes,
            replaced,
            left,
            before,
            after: self.state.selection,
            join,
            at: self.now,
        });
        true
    }

    /// Brings the lines `range` reaches into wire form. The selection keeps its place in the wire text;
    /// an end inside a token that became a pill moves to just after it. Gives back where `range` went.
    fn normalize(&mut self, range: Range<usize>, changes: &mut Vec<Change>) -> Range<usize> {
        if self.plain {
            return range;
        }
        let mut range = range;
        let mut line = self.state.text.line_at(range.end);
        loop {
            if let Some(change) = normalize_line(&self.state.text, line.clone()) {
                let place = |model: &Self| WireMap::new(&model.state.text);
                let selection = self.state.selection;
                let wire = place(self);
                let (anchor, head) = (wire.to_wire(selection.anchor), wire.to_wire(selection.head));
                let shift = self.apply(&change);
                let wire = place(self);
                self.state.selection = Selection {
                    anchor: wire.to_text(anchor, true),
                    head: wire.to_text(head, true),
                };
                range = shift.map(range.start, false).min(shift.at)
                    ..shift.map(range.end, true).max(shift.at + shift.inserted);
                changes.push(change);
            }
            if line.start == 0 || line.start <= range.start {
                return range;
            }
            line = self.state.text.line_at(line.start - 1);
        }
    }

    fn apply(&mut self, change: &Change) -> Shift {
        let shift = Shift {
            at: change.at,
            removed: change.removed.len(),
            inserted: change.inserted.len(),
        };
        self.state
            .text
            .replace(shift.at..shift.at + shift.removed, &change.inserted);
        self.shifted(shift);
        shift
    }

    fn shifted(&mut self, shift: Shift) {
        self.revision += 1;
        // Whoever follows the text along may not be there to take these.
        if self.events.len() >= 256 {
            self.events.clear();
            self.events.push(TextEvent::Replaced);
        }
        self.events.push(TextEvent::Shifted(shift));
    }

    /// Puts both ends of the selection where a caret may stand, after an edit.
    fn settle(&mut self) {
        let Selection { anchor, head } = self.state.selection;
        self.state.selection = Selection {
            anchor: self.state.text.stop_from(anchor),
            head: self.state.text.stop_from(head),
        };
        self.state.affinity = Affinity::Downstream;
        self.goal_x = None;
        self.gesture = None;
    }

    /// Text from the keyboard, or committed by an input method: replaces the composition or the
    /// selection.
    pub fn type_text(&mut self, text: &str) -> bool {
        if let Some(marked) = self.marked.clone() {
            self.replace_composed(marked, text);
            self.commit_composition();
            return true;
        }
        self.type_over(self.state.selection.range(), text)
    }

    /// Like [`Self::type_text`], for a stretch the input method names.
    pub fn type_over(&mut self, range: Range<usize>, text: &str) -> bool {
        let range = self.cover(range);
        if range.is_empty() && text.is_empty() {
            return false;
        }
        let text = self.taken(text);
        self.edit(Join::Typing, |edit| edit.replace_and_follow(range, text))
    }

    /// Emoji, pasted text: replaces the selection as an undo step of its own.
    pub fn insert_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        self.commit_composition();
        let text = self.taken(text);
        let range = self.state.selection.range();
        self.edit(Join::Alone, |edit| edit.replace_and_follow(range, text))
    }

    pub fn new_line(&mut self) -> bool {
        self.commit_composition();
        self.type_over(self.state.selection.range(), "\n")
    }

    /// Puts a pill and one space in place of `range`, the caret after the space. A space that already
    /// follows is kept. Nothing happens when `range` holds a line break.
    pub fn insert_mention(&mut self, range: Range<usize>, mention: Mention) -> bool {
        self.commit_composition();
        let range = self.cover(range);
        if self.text()[range.clone()].contains('\n') {
            return false;
        }
        let mut with = RichText::pill(mention);
        with.push(&RichText::plain(" "));
        self.edit(Join::Alone, |edit| edit.replace_and_follow(range, with))
    }

    /// Replaces the `@` query at the caret with a pill.
    pub fn pick_mention(&mut self, mention: Mention) -> bool {
        let Some(TypedMention { at, query }) = self.typed_mention() else {
            return false;
        };
        self.commit_composition();
        let range = at..at + 1 + query.len();
        // The end of a composition can have made a pill of it.
        if self.text().get(range.clone()) != Some(&format!("@{query}")) {
            return false;
        }
        self.insert_mention(range, mention)
    }

    /// Wraps the selection in the format's marker, or takes the marker away when it stands directly
    /// outside both ends. The selection stays on the same text, in the same direction.
    pub fn toggle(&mut self, format: Format) -> bool {
        self.commit_composition();
        let marker = format.marker();
        let selection = self.state.selection;
        let range = selection.range();
        let wrapped = self.text()[..range.start].ends_with(marker)
            && self.text()[range.end..].starts_with(marker);
        self.edit(Join::Alone, |edit| {
            let start = if wrapped {
                edit.replace(range.end..range.end + marker.len(), RichText::default());
                edit.replace(range.start - marker.len()..range.start, RichText::default());
                range.start - marker.len()
            } else {
                edit.replace(range.end..range.end, RichText::plain(marker));
                edit.replace(range.start..range.start, RichText::plain(marker));
                range.start + marker.len()
            };
            let end = start + range.len();
            edit.select(if selection.is_reversed() {
                Selection {
                    anchor: end,
                    head: start,
                }
            } else {
                Selection {
                    anchor: start,
                    head: end,
                }
            });
        })
    }

    fn delete_to(&mut self, stop: impl FnOnce(&Self, usize) -> usize) -> bool {
        self.commit_composition();
        let mut range = self.state.selection.range();
        if range.is_empty() {
            let to = stop(self, range.start);
            range = range.start.min(to)..range.end.max(to);
        }
        self.type_over(range, "")
    }

    /// Deletes the selection, or the character or pill before the caret.
    pub fn backspace(&mut self) -> bool {
        self.delete_to(|model, at| model.state.text.previous_stop(at))
    }

    /// Deletes the selection, or the character or pill after the caret.
    pub fn delete(&mut self) -> bool {
        self.delete_to(|model, at| model.state.text.next_stop(at))
    }

    /// Deletes to the start of the word before the caret; at the start of a line, only the line break.
    pub fn backspace_word(&mut self) -> bool {
        self.delete_to(|model, at| {
            let line = model.state.text.line_at(at).start;
            if line == at {
                model.state.text.previous_stop(at)
            } else {
                model.previous_word(at).max(line)
            }
        })
    }

    /// Deletes to the end of the word after the caret; at the end of a line, only the line break.
    pub fn delete_word(&mut self) -> bool {
        self.delete_to(|model, at| {
            let line = model.state.text.line_at(at).end;
            if line == at {
                model.state.text.next_stop(at)
            } else {
                model.next_word(at).min(line)
            }
        })
    }

    /// What an input method commits: `range` when it names one, otherwise its composition or the selection.
    pub fn commit_text(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        match range {
            Some(range) if self.marked.as_ref() != Some(&range) => {
                self.commit_composition();
                self.type_over(range, text)
            }
            _ => self.type_text(text),
        }
    }

    /// The selected text, or `None` when nothing is selected.
    pub fn copy(&self, names: Names) -> Option<Copied> {
        let range = self.state.selection.range();
        (!range.is_empty()).then(|| {
            let slice = self.state.text.slice(range);
            Copied {
                plain: slice.with_names(names),
                wire: slice.wire(),
            }
        })
    }

    pub fn cut(&mut self, names: Names) -> Option<Copied> {
        self.commit_composition();
        let copied = self.copy(names)?;
        let range = self.state.selection.range();
        self.edit(Join::Alone, |edit| {
            edit.replace_and_follow(range, RichText::default());
        });
        Some(copied)
    }

    pub fn undo(&mut self) -> bool {
        self.travel(History::undo)
    }

    pub fn redo(&mut self) -> bool {
        self.travel(History::redo)
    }

    fn travel(
        &mut self,
        step: impl FnOnce(
            &mut History,
            &mut RichText,
            &mut dyn FnMut(usize, usize, usize),
        ) -> Option<Selection>,
    ) -> bool {
        self.commit_composition();
        let mut shifts = Vec::new();
        let state = &mut self.state;
        let Some(selection) = step(
            &mut state.history,
            &mut state.text,
            &mut |at, removed, inserted| {
                shifts.push(Shift {
                    at,
                    removed,
                    inserted,
                });
            },
        ) else {
            return false;
        };
        for shift in shifts {
            self.shifted(shift);
        }
        self.state.selection = selection;
        self.settle();
        true
    }

    // ── Composition ─────────────────────────────────────────────────────────

    /// Shows text an input method is still composing in place of `range`, of the composition so far, or
    /// of the selection. `selected` is in UTF-16 units of `text`. Empty text ends the composition.
    pub fn compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        let range = range
            .map(|range| self.cover(range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.state.selection.range());
        if range.is_empty() && text.is_empty() {
            return false;
        }
        if self.composition.is_none() {
            self.composition = Some(Composition {
                before: self.state.text.clone(),
                selection_before: self.state.selection,
            });
        }
        let start = range.start;
        self.replace_composed(range, text);
        let end = self.state.selection.head;
        if start == end {
            self.commit_composition();
            return true;
        }
        self.marked = Some(start..end);
        if let Some(selected) = selected {
            let base = self.offset_to_utf16(start);
            let place = |units: usize| self.offset_from_utf16(base + units).clamp(start, end);
            let (anchor, head) = (place(selected.start), place(selected.end));
            self.state.selection = Selection { anchor, head };
        }
        true
    }

    /// Changes the text under an open composition: nothing is rewritten and nothing recorded until it
    /// ends.
    fn replace_composed(&mut self, range: Range<usize>, text: &str) {
        let inserted = RichText::plain(text);
        let caret = range.start + inserted.len();
        self.apply(&Change {
            at: range.start,
            removed: self.state.text.slice(range),
            inserted,
        });
        self.state.selection = Selection::caret(caret);
        self.state.affinity = Affinity::Downstream;
        self.goal_x = None;
        self.gesture = None;
    }

    /// Ends the composition with the text it shows. It is one undo step, and only now do typed tokens in
    /// it become pills.
    pub fn commit_composition(&mut self) {
        self.marked = None;
        let Some(Composition {
            before,
            selection_before,
        }) = self.composition.take()
        else {
            return;
        };
        // Input methods select the part they are converting; that is over with the composition.
        self.state.selection = Selection::caret(self.state.selection.head);
        let Some(composed) = difference(&before, &self.state.text) else {
            self.settle();
            return;
        };
        let touched = composed.at..composed.at + composed.inserted.len();
        let replaced = composed.at..composed.at + composed.removed.len();
        let mut changes = vec![composed];
        let left = self.normalize(touched, &mut changes);
        self.settle();
        self.state.history.record(Edit {
            changes,
            replaced,
            left,
            before: selection_before,
            after: self.state.selection,
            join: Join::Alone,
            at: self.now,
        });
    }

    // ── Moving and selecting ────────────────────────────────────────────────

    /// `range` widened to whole characters, and put in order.
    fn cover(&self, range: Range<usize>) -> Range<usize> {
        let text = &self.state.text;
        let start = text.char_floor(range.start.min(range.end));
        let mut end = text.char_floor(range.start.max(range.end));
        if end < range.end.min(text.len()) {
            end = text.next_stop(end);
        }
        start..end
    }

    /// Moves the caret, dragging the selection's other end along unless `extend` is set.
    pub fn move_to(&mut self, at: usize, affinity: Affinity, extend: bool) {
        self.commit_composition();
        let head = self.state.text.stop_from(at);
        self.state.selection = Selection {
            anchor: if extend {
                self.state.selection.anchor
            } else {
                head
            },
            head,
        };
        self.state.affinity = affinity;
        self.goal_x = None;
    }

    /// Selects a stretch the input method names, without ending its composition.
    pub fn select(&mut self, anchor: usize, head: usize) {
        self.state.selection = Selection {
            anchor: self.state.text.stop_from(anchor),
            head: self.state.text.stop_from(head),
        };
        self.state.affinity = Affinity::Downstream;
        self.goal_x = None;
    }

    pub fn select_all(&mut self) {
        self.commit_composition();
        self.select(0, self.state.text.len());
    }

    pub fn move_left(&mut self, extend: bool) {
        let selection = self.state.selection;
        let to = if extend || selection.is_empty() {
            self.state.text.previous_stop(selection.head)
        } else {
            selection.range().start
        };
        self.move_to(to, Affinity::Downstream, extend);
    }

    pub fn move_right(&mut self, extend: bool) {
        let selection = self.state.selection;
        let to = if extend || selection.is_empty() {
            self.state.text.next_stop(selection.head)
        } else {
            selection.range().end
        };
        self.move_to(to, Affinity::Downstream, extend);
    }

    pub fn move_word_left(&mut self, extend: bool) {
        let to = self.previous_word(self.state.selection.head);
        self.move_to(to, Affinity::Downstream, extend);
    }

    pub fn move_word_right(&mut self, extend: bool) {
        let to = self.next_word(self.state.selection.head);
        self.move_to(to, Affinity::Downstream, extend);
    }

    /// To the start of the row the caret is drawn in.
    pub fn move_row_start(&mut self, wrap: &dyn Wrap, extend: bool) {
        self.commit_composition();
        let row = wrap.row_at(self.state.selection.head, self.state.affinity);
        self.move_to(wrap.row_range(row).start, Affinity::Downstream, extend);
    }

    /// To the end of the row the caret is drawn in.
    pub fn move_row_end(&mut self, wrap: &dyn Wrap, extend: bool) {
        self.commit_composition();
        let row = wrap.row_at(self.state.selection.head, self.state.affinity);
        self.move_to(wrap.row_range(row).end, Affinity::Upstream, extend);
    }

    pub fn move_text_start(&mut self, extend: bool) {
        self.move_to(0, Affinity::Downstream, extend);
    }

    pub fn move_text_end(&mut self, extend: bool) {
        self.move_to(self.state.text.len(), Affinity::Downstream, extend);
    }

    /// One row up. The caret keeps its column over shorter rows; from the first row it goes to the start.
    pub fn move_up(&mut self, wrap: &dyn Wrap, extend: bool) {
        self.move_row(wrap, extend, true);
    }

    /// One row down. The caret keeps its column over shorter rows; from the last row it goes to the end.
    pub fn move_down(&mut self, wrap: &dyn Wrap, extend: bool) {
        self.move_row(wrap, extend, false);
    }

    fn move_row(&mut self, wrap: &dyn Wrap, extend: bool, up: bool) {
        self.commit_composition();
        let selection = self.state.selection;
        let (from, affinity) = if extend || selection.is_empty() {
            (selection.head, self.state.affinity)
        } else if up {
            (selection.range().start, Affinity::Downstream)
        } else {
            (selection.range().end, Affinity::Downstream)
        };
        let row = wrap.row_at(from, affinity);
        let to = if up {
            row.checked_sub(1)
        } else {
            Some(row + 1).filter(|&row| row < wrap.row_count())
        };
        match to {
            Some(to) => {
                let x = self.goal_x.unwrap_or_else(|| wrap.x_at(from, affinity));
                let (at, affinity) = wrap.offset_at(to, x);
                self.move_to(at, affinity, extend);
                self.goal_x = Some(x);
            }
            None if up => self.move_text_start(extend),
            None => self.move_text_end(extend),
        }
    }

    // ── Words ───────────────────────────────────────────────────────────────

    fn class_at(&self, at: usize) -> CharClass {
        if self.state.text.pill_at(at).is_some() {
            return CharClass::Pill;
        }
        match self.text()[at..].chars().next() {
            Some('\n') | None => CharClass::Break,
            Some(c) if c.is_alphanumeric() || c == '_' => CharClass::Word,
            Some(c) if c.is_whitespace() => CharClass::Space,
            Some(_) => CharClass::Punctuation,
        }
    }

    /// The start of the word, or the pill, before `at`.
    pub fn previous_word(&self, at: usize) -> usize {
        let text = &self.state.text;
        let mut at = at;
        while at > 0 {
            let start = text.previous_stop(at);
            match self.class_at(start) {
                CharClass::Pill => return start,
                CharClass::Word => break,
                _ => at = start,
            }
        }
        while at > 0 {
            let start = text.previous_stop(at);
            if self.class_at(start) != CharClass::Word {
                break;
            }
            at = start;
        }
        at
    }

    /// The end of the word, or the pill, after `at`.
    pub fn next_word(&self, at: usize) -> usize {
        let text = &self.state.text;
        let mut at = at;
        while at < text.len() {
            match self.class_at(at) {
                CharClass::Pill => return at + PILL_LEN,
                CharClass::Word => break,
                _ => at = text.next_stop(at),
            }
        }
        while at < text.len() && self.class_at(at) == CharClass::Word {
            at = text.next_stop(at);
        }
        at
    }

    /// The word, pill, or run of spaces or punctuation at `at`.
    pub fn word_at(&self, at: usize) -> Range<usize> {
        let text = &self.state.text;
        let line = text.line_at(at);
        if line.is_empty() {
            return line;
        }
        let at = if at == line.end {
            text.previous_stop(at)
        } else {
            at
        };
        let class = self.class_at(at);
        let (mut start, mut end) = (at, text.next_stop(at));
        if class == CharClass::Pill {
            return start..end;
        }
        while start > line.start {
            let before = text.previous_stop(start);
            if self.class_at(before) != class {
                break;
            }
            start = before;
        }
        while end < line.end && self.class_at(end) == class {
            end = text.next_stop(end);
        }
        start..end
    }

    // ── The mouse ───────────────────────────────────────────────────────────

    /// The button goes down at `at`: selects there by `by`, or drags the selection's end there when
    /// `extend` is set.
    pub fn press(&mut self, at: usize, affinity: Affinity, by: Granularity, extend: bool) {
        self.commit_composition();
        let at = self.state.text.stop_from(at);
        if extend {
            let anchor = self.state.selection.anchor;
            self.gesture = Some((anchor..anchor, Granularity::Character));
            self.move_to(at, affinity, true);
            return;
        }
        let unit = self.unit_at(at, by);
        self.move_to(unit.start, Affinity::Downstream, false);
        self.move_to(
            unit.end,
            if unit.is_empty() {
                affinity
            } else {
                Affinity::Upstream
            },
            true,
        );
        self.gesture = Some((unit, by));
    }

    /// The mouse moves to `at` with the button down.
    pub fn drag(&mut self, at: usize, affinity: Affinity) {
        let Some((origin, by)) = self.gesture.clone() else {
            return;
        };
        let unit = self.unit_at(self.state.text.stop_from(at), by);
        let (anchor, head) = if unit.start < origin.start {
            (origin.end, unit.start)
        } else {
            (origin.start, unit.end.max(origin.end))
        };
        self.state.selection = Selection { anchor, head };
        self.state.affinity = affinity;
        self.goal_x = None;
    }

    pub fn release(&mut self) {
        self.gesture = None;
    }

    pub fn is_dragging(&self) -> bool {
        self.gesture.is_some()
    }

    fn unit_at(&self, at: usize, by: Granularity) -> Range<usize> {
        match by {
            Granularity::Character => at..at,
            Granularity::Word => self.word_at(at),
            Granularity::Line => self.state.text.line_at(at),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Pill,
    Word,
    Space,
    Punctuation,
    Break,
}

/// The replacements of one edit, gathered while it runs.
struct Editing<'a> {
    model: &'a mut MultiLineInputModel,
    changes: Vec<Change>,
    /// What the replacements left behind, in the text as it is now.
    touched: Option<Range<usize>>,
    /// The stretch they replaced, in the text as it was.
    replaced: Option<Range<usize>>,
}

impl Editing<'_> {
    fn replace(&mut self, range: Range<usize>, with: RichText) {
        if range.is_empty() && with.is_empty() {
            return;
        }
        let change = Change {
            at: range.start,
            removed: self.model.state.text.slice(range.clone()),
            inserted: with,
        };
        let shift = self.model.apply(&change);
        let new = shift.at..shift.at + shift.inserted;
        self.touched = Some(match self.touched.take() {
            Some(old) => {
                shift.map(old.start, false).min(new.start)..shift.map(old.end, true).max(new.end)
            }
            None => new,
        });
        // Only edits with a single replacement ever join a step, so the first one's place will do.
        self.replaced.get_or_insert(range);
        self.changes.push(change);
    }

    fn select(&mut self, selection: Selection) {
        self.model.state.selection = selection;
    }

    /// Replaces `range` and puts the caret after what came.
    fn replace_and_follow(&mut self, range: Range<usize>, with: RichText) {
        let caret = range.start + with.len();
        self.replace(range, with);
        self.select(Selection::caret(caret));
    }
}
