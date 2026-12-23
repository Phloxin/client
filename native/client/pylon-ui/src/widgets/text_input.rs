use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, HighlightStyle, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, StyledText,
    TextLayout, UTF16Selection, UnderlineStyle, Window, actions, canvas, div, fill, point,
    prelude::*, px, rgba, size,
};

use crate::theme;

actions!(
    pylon_text_input,
    [
        Backspace,
        Delete,
        BackspaceWord,
        DeleteWord,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        SelectAll,
        Undo,
        Redo,
        Copy,
        Cut,
        Paste,
        Submit,
    ]
);

/// Registers keyboard bindings for single-line text inputs (`TextInput` key context).
pub fn register_key_bindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("TextInput")),
        KeyBinding::new("delete", Delete, Some("TextInput")),
        KeyBinding::new("ctrl-backspace", BackspaceWord, Some("TextInput")),
        KeyBinding::new("ctrl-delete", DeleteWord, Some("TextInput")),
        KeyBinding::new("left", Left, Some("TextInput")),
        KeyBinding::new("right", Right, Some("TextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("TextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("TextInput")),
        KeyBinding::new("ctrl-left", WordLeft, Some("TextInput")),
        KeyBinding::new("ctrl-right", WordRight, Some("TextInput")),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some("TextInput")),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, Some("TextInput")),
        KeyBinding::new("home", Home, Some("TextInput")),
        KeyBinding::new("end", End, Some("TextInput")),
        KeyBinding::new("shift-home", SelectHome, Some("TextInput")),
        KeyBinding::new("shift-end", SelectEnd, Some("TextInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("TextInput")),
        KeyBinding::new("ctrl-c", Copy, Some("TextInput")),
        KeyBinding::new("ctrl-x", Cut, Some("TextInput")),
        KeyBinding::new("ctrl-v", Paste, Some("TextInput")),
        KeyBinding::new("ctrl-z", Undo, Some("TextInput")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("TextInput")),
        KeyBinding::new("ctrl-y", Redo, Some("TextInput")),
        KeyBinding::new("enter", Submit, Some("TextInput")),
    ]);
}

const MAX_UNDO_HISTORY: usize = 200;
const MASK_CHAR: char = '•';
const SELECTION_BG_RGBA: u32 = 0xf0a63c4d;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    text: String,
    sel: Range<usize>,
    sel_reversed: bool,
}

/// Plain-Rust state machine for a single-line text input supporting UTF-16 IME offsets,
/// combining marks and emoji boundaries, word navigation, undo/redo, and password masking.
#[derive(Clone, Debug)]
pub struct TextInputModel {
    pub text: String,
    pub sel: Range<usize>,
    pub sel_reversed: bool,
    pub marked_range: Option<Range<usize>>,
    pub placeholder: String,
    pub masked: bool,
    pub disabled: bool,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
}

impl Default for TextInputModel {
    fn default() -> Self {
        Self::new()
    }
}

impl TextInputModel {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            sel: 0..0,
            sel_reversed: false,
            marked_range: None,
            placeholder: String::new(),
            masked: false,
            disabled: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        let single_line = sanitize_single_line(&text.into());
        let len = single_line.len();
        self.text = single_line;
        self.sel = len..len;
        self
    }

    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn with_masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = sanitize_single_line(&text.into());
        let end = self.text.len();
        self.sel = end..end;
        self.sel_reversed = false;
        self.marked_range = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn set_masked(&mut self, masked: bool) {
        self.masked = masked;
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn cursor(&self) -> usize {
        if self.sel_reversed {
            self.sel.start
        } else {
            self.sel.end
        }
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(Snapshot {
            text: self.text.clone(),
            sel: self.sel.clone(),
            sel_reversed: self.sel_reversed,
        });
        if self.undo_stack.len() > MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn clear_undo_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn prev_boundary(&self, offset: usize) -> usize {
        let mut p = offset.min(self.text.len());
        if p == 0 {
            return 0;
        }
        p = prev_char_boundary(&self.text, p);
        // Step past trailing combining marks / variation selectors so base + marks move together.
        while p > 0 {
            let Some(ch) = self.text[p..].chars().next() else {
                break;
            };
            if is_combining_or_modifier(ch) {
                p = prev_char_boundary(&self.text, p);
            } else {
                break;
            }
        }
        p
    }

    pub fn next_boundary(&self, offset: usize) -> usize {
        let len = self.text.len();
        let mut n = offset.min(len);
        if n >= len {
            return len;
        }
        n = next_char_boundary(&self.text, n);
        while n < len {
            let Some(ch) = self.text[n..].chars().next() else {
                break;
            };
            if is_combining_or_modifier(ch) {
                n = next_char_boundary(&self.text, n);
            } else {
                break;
            }
        }
        n
    }

    pub fn prev_word_boundary(&self, offset: usize) -> usize {
        let mut pos = offset.min(self.text.len());
        while pos > 0 {
            let prev = self.prev_boundary(pos);
            let ch = self.text[prev..].chars().next().unwrap_or(' ');
            if !is_word_char(ch) {
                pos = prev;
            } else {
                break;
            }
        }
        while pos > 0 {
            let prev = self.prev_boundary(pos);
            let ch = self.text[prev..].chars().next().unwrap_or(' ');
            if is_word_char(ch) {
                pos = prev;
            } else {
                break;
            }
        }
        pos
    }

    pub fn next_word_boundary(&self, offset: usize) -> usize {
        let len = self.text.len();
        let mut pos = offset.min(len);
        while pos < len {
            let ch = self.text[pos..].chars().next().unwrap_or(' ');
            if !is_word_char(ch) {
                pos = self.next_boundary(pos);
            } else {
                break;
            }
        }
        while pos < len {
            let ch = self.text[pos..].chars().next().unwrap_or(' ');
            if is_word_char(ch) {
                pos = self.next_boundary(pos);
            } else {
                break;
            }
        }
        pos
    }

    /// Selects the word (or contiguous punctuation/whitespace run) containing `offset`.
    pub fn word_range_at(&self, offset: usize) -> Range<usize> {
        let len = self.text.len();
        if len == 0 {
            return 0..0;
        }
        let mut probe = offset.min(len);
        if probe == len {
            probe = self.prev_boundary(probe);
        } else if !self.text.is_char_boundary(probe) {
            probe = prev_char_boundary(&self.text, probe);
        }
        let ch = self.text[probe..].chars().next().unwrap_or(' ');
        let kind = char_class(ch);
        let mut start = probe;
        while start > 0 {
            let prev = self.prev_boundary(start);
            let pch = self.text[prev..].chars().next().unwrap_or(' ');
            if char_class(pch) == kind {
                start = prev;
            } else {
                break;
            }
        }
        let mut end = self.next_boundary(probe);
        while end < len {
            let nch = self.text[end..].chars().next().unwrap_or(' ');
            if char_class(nch) == kind {
                end = self.next_boundary(end);
            } else {
                break;
            }
        }
        start..end
    }

    pub fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for ch in self.text.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        utf8
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16 = 0;
        let mut utf8 = 0;
        for ch in self.text.chars() {
            if utf8 >= offset {
                break;
            }
            utf8 += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        utf16
    }

    /// Converts a UTF-8 byte offset in `self.text` to the corresponding byte offset in
    /// `self.display_text()` (identical when unmasked, bullet-scaled when masked).
    pub fn real_to_display_offset(&self, real: usize) -> usize {
        let clamped = clamp_to_char_boundary(&self.text, real);
        if !self.masked {
            return clamped;
        }
        self.text[..clamped].chars().count() * MASK_CHAR.len_utf8()
    }

    /// Converts a UTF-8 byte offset in `self.display_text()` back to `self.text`.
    pub fn display_to_real_offset(&self, display: usize) -> usize {
        if !self.masked {
            return clamp_to_char_boundary(&self.text, display);
        }
        let bullet_len = MASK_CHAR.len_utf8();
        let char_ix = display / bullet_len;
        self.text
            .char_indices()
            .nth(char_ix)
            .map_or(self.text.len(), |(byte_ix, _)| byte_ix)
    }

    pub fn display_text(&self) -> String {
        if self.masked {
            std::iter::repeat_n(MASK_CHAR, self.text.chars().count()).collect()
        } else {
            self.text.clone()
        }
    }

    pub fn replace_utf8_range(&mut self, range: Range<usize>, replacement: &str) {
        let start = clamp_to_char_boundary(&self.text, range.start);
        let end = clamp_to_char_boundary(&self.text, range.end).max(start);
        let single_line = sanitize_single_line(replacement);
        self.text.replace_range(start..end, &single_line);
        let caret = start + single_line.len();
        self.sel = caret..caret;
        self.sel_reversed = false;
    }

    pub fn insert_text(&mut self, s: &str) -> bool {
        if self.disabled {
            return false;
        }
        let range = self.marked_range.take().unwrap_or_else(|| self.sel.clone());
        self.push_undo();
        self.replace_utf8_range(range, s);
        true
    }

    pub fn paste_text(&mut self, raw: &str) -> bool {
        if self.disabled {
            return false;
        }
        let cleaned = sanitize_single_line(raw);
        self.insert_text(&cleaned)
    }

    pub fn set_marked_text(
        &mut self,
        range_utf8: Option<Range<usize>>,
        new_text: &str,
        new_selected_utf16: Option<Range<usize>>,
    ) -> bool {
        if self.disabled {
            return false;
        }
        let range = range_utf8
            .or_else(|| self.marked_range.take())
            .unwrap_or_else(|| self.sel.clone());
        let start = clamp_to_char_boundary(&self.text, range.start);
        let single_line = sanitize_single_line(new_text);
        self.replace_utf8_range(start..range.end, &single_line);
        if !single_line.is_empty() {
            self.marked_range = Some(start..start + single_line.len());
        } else {
            self.marked_range = None;
        }
        if let Some(sr) = new_selected_utf16 {
            let base_u16 = self.offset_to_utf16(start);
            let s = self.offset_from_utf16(base_u16 + sr.start);
            let e = self.offset_from_utf16(base_u16 + sr.end);
            self.sel = s.min(e)..s.max(e);
            self.sel_reversed = false;
        }
        true
    }

    pub fn unmark_text(&mut self) {
        self.marked_range = None;
    }

    pub fn move_to(&mut self, offset: usize) {
        let clamped = clamp_to_char_boundary(&self.text, offset);
        self.sel = clamped..clamped;
        self.sel_reversed = false;
    }

    pub fn select_to(&mut self, offset: usize) {
        let clamped = clamp_to_char_boundary(&self.text, offset);
        if self.sel_reversed {
            self.sel.start = clamped;
        } else {
            self.sel.end = clamped;
        }
        if self.sel.end < self.sel.start {
            self.sel_reversed = !self.sel_reversed;
            self.sel = self.sel.end..self.sel.start;
        }
    }

    pub fn move_left(&mut self, extend: bool) {
        if extend {
            let to = self.prev_boundary(self.cursor());
            self.select_to(to);
        } else if self.sel.is_empty() {
            let to = self.prev_boundary(self.cursor());
            self.move_to(to);
        } else {
            self.move_to(self.sel.start);
        }
    }

    pub fn move_right(&mut self, extend: bool) {
        if extend {
            let to = self.next_boundary(self.cursor());
            self.select_to(to);
        } else if self.sel.is_empty() {
            let to = self.next_boundary(self.cursor());
            self.move_to(to);
        } else {
            self.move_to(self.sel.end);
        }
    }

    pub fn move_word_left(&mut self, extend: bool) {
        let to = self.prev_word_boundary(self.cursor());
        if extend {
            self.select_to(to);
        } else {
            self.move_to(to);
        }
    }

    pub fn move_word_right(&mut self, extend: bool) {
        let to = self.next_word_boundary(self.cursor());
        if extend {
            self.select_to(to);
        } else {
            self.move_to(to);
        }
    }

    pub fn move_home(&mut self, extend: bool) {
        if extend {
            self.select_to(0);
        } else {
            self.move_to(0);
        }
    }

    pub fn move_end(&mut self, extend: bool) {
        let end = self.text.len();
        if extend {
            self.select_to(end);
        } else {
            self.move_to(end);
        }
    }

    pub fn select_all(&mut self) {
        self.sel = 0..self.text.len();
        self.sel_reversed = false;
    }

    pub fn select_word_at(&mut self, offset: usize) {
        self.sel = self.word_range_at(offset);
        self.sel_reversed = false;
    }

    pub fn backspace(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let range = if self.sel.is_empty() {
            let c = self.cursor();
            let prev = self.prev_boundary(c);
            if prev == c {
                return false;
            }
            prev..c
        } else {
            self.sel.clone()
        };
        self.push_undo();
        self.marked_range = None;
        self.replace_utf8_range(range, "");
        true
    }

    pub fn delete(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let range = if self.sel.is_empty() {
            let c = self.cursor();
            let next = self.next_boundary(c);
            if next == c {
                return false;
            }
            c..next
        } else {
            self.sel.clone()
        };
        self.push_undo();
        self.marked_range = None;
        self.replace_utf8_range(range, "");
        true
    }

    pub fn backspace_word(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let range = if self.sel.is_empty() {
            let c = self.cursor();
            let prev = self.prev_word_boundary(c);
            if prev == c {
                return false;
            }
            prev..c
        } else {
            self.sel.clone()
        };
        self.push_undo();
        self.marked_range = None;
        self.replace_utf8_range(range, "");
        true
    }

    pub fn delete_word(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let range = if self.sel.is_empty() {
            let c = self.cursor();
            let next = self.next_word_boundary(c);
            if next == c {
                return false;
            }
            c..next
        } else {
            self.sel.clone()
        };
        self.push_undo();
        self.marked_range = None;
        self.replace_utf8_range(range, "");
        true
    }

    pub fn undo(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(Snapshot {
            text: self.text.clone(),
            sel: self.sel.clone(),
            sel_reversed: self.sel_reversed,
        });
        self.text = prev.text;
        self.sel = prev.sel;
        self.sel_reversed = prev.sel_reversed;
        self.marked_range = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(Snapshot {
            text: self.text.clone(),
            sel: self.sel.clone(),
            sel_reversed: self.sel_reversed,
        });
        self.text = next.text;
        self.sel = next.sel;
        self.sel_reversed = next.sel_reversed;
        self.marked_range = None;
        true
    }

    /// Returns the selected text to copy, or `None` when masked or when selection is empty.
    pub fn copy_text(&self) -> Option<String> {
        if self.masked || self.sel.is_empty() {
            return None;
        }
        Some(self.text[self.sel.clone()].to_string())
    }

    /// Cuts and returns the selected text, or `None` when masked, disabled, or empty.
    pub fn cut_text(&mut self) -> Option<String> {
        if self.masked || self.disabled || self.sel.is_empty() {
            return None;
        }
        let cut = self.text[self.sel.clone()].to_string();
        self.push_undo();
        let range = self.sel.clone();
        self.marked_range = None;
        self.replace_utf8_range(range, "");
        Some(cut)
    }

    /// Attempts to submit the field. Returns `None` while IME marked text is active or disabled.
    /// Clears undo history when masked so secrets cannot be recovered after submission.
    pub fn submit(&mut self) -> Option<String> {
        if self.disabled || self.marked_range.is_some() {
            return None;
        }
        let value = self.text.clone();
        if self.masked {
            self.clear_undo_history();
        }
        Some(value)
    }
}

fn sanitize_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn clamp_to_char_boundary(s: &str, offset: usize) -> usize {
    let mut p = offset.min(s.len());
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

fn prev_char_boundary(s: &str, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let mut p = offset.min(s.len()) - 1;
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

fn next_char_boundary(s: &str, offset: usize) -> usize {
    let len = s.len();
    if offset >= len {
        return len;
    }
    let mut n = offset + 1;
    while n < len && !s.is_char_boundary(n) {
        n += 1;
    }
    n
}

fn is_combining_or_modifier(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
    )
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Punct,
}

fn char_class(ch: char) -> CharClass {
    if is_word_char(ch) {
        CharClass::Word
    } else if ch.is_whitespace() {
        CharClass::Space
    } else {
        CharClass::Punct
    }
}

/// Computes the new horizontal scroll offset to keep `caret_x` inside `[0, viewport_w]`.
pub fn adjust_horizontal_scroll(current_scroll: f32, caret_x: f32, viewport_w: f32) -> f32 {
    if viewport_w <= 4.0 {
        return 0.0;
    }
    let margin = 4.0_f32.min(viewport_w * 0.25);
    let mut scroll = current_scroll.max(0.0);
    if caret_x < scroll + margin {
        scroll = (caret_x - margin).max(0.0);
    } else if caret_x > scroll + viewport_w - margin {
        scroll = (caret_x - (viewport_w - margin)).max(0.0);
    }
    scroll
}

type ChangeCallback = Rc<dyn Fn(&str, &mut Window, &mut App)>;
type SubmitCallback = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Single-line GPUI text field backed by `TextInputModel` and `EntityInputHandler`.
pub struct TextInput {
    pub focus_handle: FocusHandle,
    pub model: TextInputModel,
    layout: Option<TextLayout>,
    viewport_bounds: Option<Bounds<Pixels>>,
    scroll_x: f32,
    is_selecting: bool,
    embedded: bool,
    trailing_pad: f32,
    on_change: Option<ChangeCallback>,
    on_submit: Option<SubmitCallback>,
}

impl TextInput {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            model: TextInputModel::new(),
            layout: None,
            viewport_bounds: None,
            scroll_x: 0.0,
            is_selecting: false,
            embedded: false,
            trailing_pad: 10.0,
            on_change: None,
            on_submit: None,
        }
    }

    pub fn with_model(mut self, model: TextInputModel) -> Self {
        self.model = model;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.model.placeholder = placeholder.into();
        self
    }

    pub fn masked(mut self, masked: bool) -> Self {
        self.model.masked = masked;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.model.disabled = disabled;
        self
    }

    pub fn embedded(mut self, embedded: bool) -> Self {
        self.embedded = embedded;
        self
    }

    pub fn trailing_pad(mut self, px_val: f32) -> Self {
        self.trailing_pad = px_val;
        self
    }

    pub fn on_change(mut self, callback: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(callback));
        self
    }

    pub fn on_submit(mut self, callback: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_submit = Some(Rc::new(callback));
        self
    }

    pub fn text(&self) -> &str {
        self.model.text()
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.model.set_text(text);
        self.scroll_x = 0.0;
        cx.notify();
    }

    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        self.model.set_masked(masked);
        cx.notify();
    }

    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        self.model.set_disabled(disabled);
        cx.notify();
    }

    fn emit_change(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_change {
            let cb = cb.clone();
            let text = self.model.text.clone();
            cb(&text, window, cx);
        }
    }

    fn index_for_mouse(&self, pos: Point<Pixels>) -> usize {
        let Some(ref layout) = self.layout else {
            return self.model.text.len();
        };
        let display_ix = match layout.index_for_position(pos) {
            Ok(i) | Err(i) => i,
        };
        self.model.display_to_real_offset(display_ix)
    }

    fn sync_scroll(&mut self) {
        let (Some(layout), Some(vp)) = (&self.layout, self.viewport_bounds) else {
            return;
        };
        let caret_display = self.model.real_to_display_offset(self.model.cursor());
        let text_origin_x = f32::from(layout.bounds().origin.x);
        let caret_x = layout
            .position_for_index(caret_display)
            .map_or(0.0, |pt| (f32::from(pt.x) - text_origin_x).max(0.0));
        self.scroll_x = adjust_horizontal_scroll(self.scroll_x, caret_x, f32::from(vp.size.width));
    }

    fn on_backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.backspace() {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.delete() {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_backspace_word(
        &mut self,
        _: &BackspaceWord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.backspace_word() {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_delete_word(&mut self, _: &DeleteWord, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.delete_word() {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_left(false);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_right(false);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_left(true);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_right(true);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_word_left(false);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_word_right(false);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.move_word_left(true);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.move_word_right(true);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_home(false);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_end(false);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_home(true);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_end(true);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.model.select_all();
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.undo() {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.redo() {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selected) = self.model.copy_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected));
        }
    }

    fn on_cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cut) = self.model.cut_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(cut));
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(txt) = cx.read_from_clipboard().and_then(|c| c.text())
            && self.model.paste_text(&txt)
        {
            window.notify_text_input_changed(&self.focus_handle);
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn on_submit_action(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(value) = self.model.submit() {
            if let Some(cb) = &self.on_submit {
                let cb = cb.clone();
                cb(&value, window, cx);
            }
            cx.notify();
        }
    }

    fn build_highlights(&self) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut hl = Vec::new();
        if let Some(marked) = &self.model.marked_range {
            let s = self.model.real_to_display_offset(marked.start);
            let e = self.model.real_to_display_offset(marked.end);
            if s < e {
                hl.push((
                    s..e,
                    HighlightStyle {
                        underline: Some(UnderlineStyle {
                            thickness: px(1.0),
                            color: Some(theme::primary().into()),
                            wavy: false,
                        }),
                        ..Default::default()
                    },
                ));
            }
        }
        if !self.model.sel.is_empty() {
            let s = self.model.real_to_display_offset(self.model.sel.start);
            let e = self.model.real_to_display_offset(self.model.sel.end);
            if s < e {
                hl.push((
                    s..e,
                    HighlightStyle {
                        background_color: Some(rgba(SELECTION_BG_RGBA).into()),
                        ..Default::default()
                    },
                ));
            }
        }
        hl.sort_by_key(|(r, _)| r.start);
        hl
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let s = self.model.offset_from_utf16(range_utf16.start);
        let e = self.model.offset_from_utf16(range_utf16.end);
        actual_range.replace(self.model.offset_to_utf16(s)..self.model.offset_to_utf16(e));
        Some(self.model.text[s..e].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.model.offset_to_utf16(self.model.sel.start)
                ..self.model.offset_to_utf16(self.model.sel.end),
            reversed: self.model.sel_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.model
            .marked_range
            .as_ref()
            .map(|r| self.model.offset_to_utf16(r.start)..self.model.offset_to_utf16(r.end))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.model.unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.disabled {
            return;
        }
        let range = range_utf16
            .map(|r| self.model.offset_from_utf16(r.start)..self.model.offset_from_utf16(r.end))
            .or_else(|| self.model.marked_range.take())
            .unwrap_or_else(|| self.model.sel.clone());
        self.model.push_undo();
        self.model.replace_utf8_range(range, new_text);
        self.emit_change(window, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .map(|r| self.model.offset_from_utf16(r.start)..self.model.offset_from_utf16(r.end));
        if self
            .model
            .set_marked_text(range, new_text, new_selected_range_utf16)
        {
            self.emit_change(window, cx);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let real = self.model.offset_from_utf16(range_utf16.start);
        let disp = self.model.real_to_display_offset(real);
        let pos = layout.position_for_index(disp).unwrap_or(bounds.origin);
        Some(Bounds::new(pos, size(px(2.0), layout.line_height())))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let real = self.index_for_mouse(point);
        Some(self.model.offset_to_utf16(real))
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        !self.model.disabled
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_scroll();

        let is_empty = self.model.text.is_empty();
        let disabled = self.model.disabled;
        let display_str: SharedString = if is_empty {
            self.model.placeholder.clone().into()
        } else {
            self.model.display_text().into()
        };

        let hl = if is_empty {
            vec![(
                0..display_str.len(),
                HighlightStyle {
                    color: Some(theme::text_3().into()),
                    ..Default::default()
                },
            )]
        } else {
            self.build_highlights()
        };

        let styled = StyledText::new(display_str).with_highlights(hl);
        let text_layout = styled.layout().clone();
        self.layout = Some(text_layout.clone());

        let focus_handle = self.focus_handle.clone();
        let entity: Entity<TextInput> = cx.entity();
        let focused = !disabled && focus_handle.is_focused(window);
        let show_caret = focused && self.model.sel.is_empty();
        let caret_display = self.model.real_to_display_offset(self.model.cursor());
        let text_is_empty = self.model.text.is_empty();
        let scroll_x = self.scroll_x;
        let is_selecting = self.is_selecting;

        let overlay = canvas(
            {
                let entity = entity.clone();
                move |bounds, _window, cx| {
                    entity.update(cx, |this, _| {
                        this.viewport_bounds = Some(bounds);
                    });
                    bounds
                }
            },
            move |bounds, _, window, cx| {
                if !disabled {
                    window.handle_input(
                        &focus_handle,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
                if is_selecting {
                    let move_entity = entity.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            move_entity.update(cx, |this, cx| {
                                if this.is_selecting {
                                    let ix = this.index_for_mouse(e.position);
                                    this.model.select_to(ix);
                                    window.notify_text_selection_changed(&this.focus_handle);
                                    cx.notify();
                                }
                            });
                        }
                    });
                    let up_entity = entity.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, _window, cx| {
                        if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                            up_entity.update(cx, |this, cx| {
                                if this.is_selecting {
                                    this.is_selecting = false;
                                    cx.notify();
                                }
                            });
                        }
                    });
                }
                if show_caret {
                    let lh = text_layout.line_height().max(px(18.0));
                    let pos = if text_is_empty {
                        bounds.origin
                    } else {
                        text_layout
                            .position_for_index(caret_display)
                            .unwrap_or(bounds.origin)
                    };
                    let caret_x = pos.x.clamp(bounds.left(), bounds.right() - px(2.0));
                    window.paint_quad(fill(
                        Bounds::new(point(caret_x, bounds.origin.y + px(1.0)), size(px(2.0), lh)),
                        theme::primary(),
                    ));
                }
            },
        )
        .absolute()
        .size_full();

        let border_color = if self.embedded {
            gpui::rgba(0x00000000)
        } else if disabled {
            theme::hairline()
        } else if focused {
            theme::focus_ring()
        } else {
            theme::border()
        };

        let mut root = div()
            .id(("pylon-text-input", cx.entity_id().as_u64()))
            .key_context("TextInput")
            .w_full()
            .h(px(if self.embedded { 28.0 } else { 34.0 }))
            .pl(px(if self.embedded { 0.0 } else { 10.0 }))
            .pr(px(if self.embedded {
                4.0
            } else {
                self.trailing_pad
            }))
            .rounded(px(theme::RADIUS_SM))
            .bg(if self.embedded {
                gpui::rgba(0x00000000)
            } else {
                theme::well()
            })
            .when(!self.embedded, |el| {
                el.border_1().border_color(border_color)
            })
            .flex()
            .items_center()
            .text_size(px(if self.embedded {
                theme::TEXT_SM
            } else {
                theme::TEXT_BASE
            }))
            .line_height(px(20.0))
            .text_color(if disabled {
                theme::text_muted()
            } else {
                theme::text()
            })
            .cursor(if disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::IBeam
            });

        if !disabled {
            root = root
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(Self::on_backspace))
                .on_action(cx.listener(Self::on_delete))
                .on_action(cx.listener(Self::on_backspace_word))
                .on_action(cx.listener(Self::on_delete_word))
                .on_action(cx.listener(Self::on_left))
                .on_action(cx.listener(Self::on_right))
                .on_action(cx.listener(Self::on_select_left))
                .on_action(cx.listener(Self::on_select_right))
                .on_action(cx.listener(Self::on_word_left))
                .on_action(cx.listener(Self::on_word_right))
                .on_action(cx.listener(Self::on_select_word_left))
                .on_action(cx.listener(Self::on_select_word_right))
                .on_action(cx.listener(Self::on_home))
                .on_action(cx.listener(Self::on_end))
                .on_action(cx.listener(Self::on_select_home))
                .on_action(cx.listener(Self::on_select_end))
                .on_action(cx.listener(Self::on_select_all))
                .on_action(cx.listener(Self::on_undo))
                .on_action(cx.listener(Self::on_redo))
                .on_action(cx.listener(Self::on_copy))
                .on_action(cx.listener(Self::on_cut))
                .on_action(cx.listener(Self::on_paste))
                .on_action(cx.listener(Self::on_submit_action))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        let ix = this.index_for_mouse(e.position);
                        if e.click_count >= 3 {
                            this.model.select_all();
                            this.is_selecting = false;
                        } else if e.click_count == 2 {
                            this.model.select_word_at(ix);
                            this.is_selecting = false;
                        } else {
                            this.is_selecting = true;
                            if e.modifiers.shift {
                                this.model.select_to(ix);
                            } else {
                                this.model.move_to(ix);
                            }
                        }
                        window.notify_text_selection_changed(&this.focus_handle);
                        cx.notify();
                    }),
                );
        }

        root.child(
            div()
                .relative()
                .flex_1()
                .h(px(20.0))
                .overflow_hidden()
                .child(div().whitespace_nowrap().ml(px(-scroll_x)).child(styled))
                .child(overlay),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn utf16_roundtrip_and_boundaries_handle_emoji_and_combining_marks() {
        let mut m = TextInputModel::new().with_text("a🎉e\u{0301}z");
        // Verify UTF-16 <-> UTF-8 round-trips for every scalar boundary.
        for (byte_ix, _) in m.text.char_indices() {
            let u16_off = m.offset_to_utf16(byte_ix);
            assert_eq!(m.offset_from_utf16(u16_off), byte_ix);
        }
        let end_u16 = m.offset_to_utf16(m.text.len());
        assert_eq!(m.offset_from_utf16(end_u16), m.text.len());

        // Caret starts at end (after 'z').
        m.move_left(false); // before 'z'
        assert_eq!(m.cursor(), m.text.len() - 1);
        m.move_left(false); // skips over combining acute + 'e' together
        assert_eq!(&m.text[m.cursor()..], "e\u{0301}z");
        m.move_left(false); // skips over 4-byte emoji
        assert_eq!(&m.text[m.cursor()..], "🎉e\u{0301}z");
        m.move_right(false);
        assert_eq!(&m.text[m.cursor()..], "e\u{0301}z");
        m.move_right(false);
        assert_eq!(&m.text[m.cursor()..], "z");

        // Backspace removes the whole combining sequence `e\u{0301}`.
        assert!(m.backspace());
        assert_eq!(m.text(), "a🎉z");
        assert!(m.undo());
        assert_eq!(m.text(), "a🎉e\u{0301}z");
        assert!(m.redo());
        assert_eq!(m.text(), "a🎉z");
    }

    #[test]
    fn word_navigation_selection_and_pasted_newlines() {
        let mut m = TextInputModel::new();
        assert!(m.paste_text("hello\r\nworld\nthree\rfour"));
        assert_eq!(m.text(), "hello world three four");

        m.move_word_left(false);
        assert_eq!(&m.text[m.cursor()..], "four");
        m.move_word_left(true);
        assert_eq!(&m.text[m.sel.clone()], "three ");
        m.select_word_at(7); // inside "world"
        assert_eq!(&m.text[m.sel.clone()], "world");
        m.move_home(false);
        assert_eq!(m.cursor(), 0);
        m.move_end(true);
        assert_eq!(m.sel, 0..m.text.len());
    }

    #[test]
    fn masked_field_blocks_copy_cut_and_clears_undo_on_submit() {
        let mut m = TextInputModel::new().with_masked(true);
        m.insert_text("secret");
        m.insert_text("42");
        assert_eq!(m.display_text(), "••••••••");
        assert_eq!(m.real_to_display_offset(3), 9);
        assert_eq!(m.display_to_real_offset(9), 3);

        m.select_all();
        assert!(m.copy_text().is_none());
        assert!(m.cut_text().is_none());
        assert_eq!(m.text(), "secret42");
        assert!(m.undo_depth() > 0);

        let submitted = m.submit();
        assert_eq!(submitted.as_deref(), Some("secret42"));
        assert_eq!(m.undo_depth(), 0);
        assert!(!m.undo());
    }

    #[test]
    fn marked_text_blocks_submit_until_unmarked() {
        let mut m = TextInputModel::new();
        m.set_marked_text(None, "ni", Some(2..2));
        assert!(m.marked_range.is_some());
        assert!(m.submit().is_none());
        m.unmark_text();
        assert_eq!(m.submit().as_deref(), Some("ni"));
    }

    #[test]
    fn horizontal_scroll_tracks_caret_in_viewport() {
        assert_eq!(adjust_horizontal_scroll(0.0, 20.0, 100.0), 0.0);
        assert_eq!(adjust_horizontal_scroll(0.0, 140.0, 100.0), 44.0);
        assert_eq!(adjust_horizontal_scroll(44.0, 10.0, 100.0), 6.0);
    }

    #[gpui::test]
    fn gpui_text_input_typing_selection_clipboard_and_submit(cx: &mut gpui::TestAppContext) {
        cx.update(register_key_bindings);
        let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
        let submitted_cb = submitted.clone();

        let (input, cx) = cx.add_window_view(|_window, cx| {
            TextInput::new(cx).on_submit(move |val, _, _| {
                submitted_cb.borrow_mut().push(val.to_string());
            })
        });

        cx.update(|window, cx| {
            let fh = input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        cx.simulate_input("hello world");
        assert_eq!(
            input.read_with(cx, |i, _| i.text().to_string()),
            "hello world"
        );

        cx.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("hello world")
        );

        cx.simulate_keystrokes("backspace");
        assert_eq!(input.read_with(cx, |i, _| i.text().to_string()), "");

        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(
            input.read_with(cx, |i, _| i.text().to_string()),
            "hello world"
        );

        cx.simulate_keystrokes("enter");
        assert_eq!(submitted.borrow().as_slice(), &["hello world".to_string()]);
    }

    #[gpui::test]
    fn gpui_masked_text_input_leaves_clipboard_untouched(cx: &mut gpui::TestAppContext) {
        cx.update(register_key_bindings);
        cx.write_to_clipboard(ClipboardItem::new_string("existing".to_string()));

        let (input, cx) = cx.add_window_view(|_window, cx| TextInput::new(cx).masked(true));
        cx.update(|window, cx| {
            let fh = input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        cx.simulate_input("topsecret");
        cx.simulate_keystrokes("ctrl-a ctrl-c ctrl-x");

        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("existing")
        );
        assert_eq!(
            input.read_with(cx, |i, _| i.text().to_string()),
            "topsecret"
        );
    }
}
