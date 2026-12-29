//! The editor as an entity of a window: keys, the clipboard, input methods, and what it tells its owner.

use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ClipboardEntry, ClipboardItem, Context, CursorStyle, EntityInputHandler,
    EventEmitter, ExternalPaths, FocusHandle, Focusable, Global, Image, KeyBinding, Pixels, Point,
    SharedString, Subscription, Task, UTF16Selection, Window, actions, div, point, prelude::*, px,
    size,
};
use pylon_markdown::markdown_ranges;

use super::element::EditorElement;
use super::layout::{Layout, Lettering};
use super::model::{Copied, EditorState, Format, Granularity, MultiLineInputModel, TextEvent};
use super::style::{Next, Styler};
use super::text::{Mention, normalize_line_endings};
use super::wrap::{Affinity, Wrap, visible_lines};
use crate::fonts::code_font;
use crate::theme;

actions!(
    pylon_multi_line_input,
    [
        Backspace,
        Delete,
        BackspaceWord,
        DeleteWord,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        RowStart,
        RowEnd,
        SelectRowStart,
        SelectRowEnd,
        TextStart,
        TextEnd,
        SelectTextStart,
        SelectTextEnd,
        SelectAll,
        Undo,
        Redo,
        Copy,
        Cut,
        Paste,
        NewLine,
        Submit,
        Escape,
        Bold,
        Italic,
        Underline,
        Code,
        Strike,
        PopupUp,
        PopupDown,
        PopupPick,
        PopupClose,
    ]
);

const CONTEXT: &str = "MultiLineInput";
/// Set beside [`CONTEXT`] while the owner shows a popup for the mention being typed.
const POPUP_CONTEXT: &str = "MultiLineInput && mention_popup";

/// Registers the keys of the several-line editor.
pub fn register_key_bindings(cx: &mut App) {
    let here = Some(CONTEXT);
    let popup = Some(POPUP_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, here),
        KeyBinding::new("shift-backspace", Backspace, here),
        KeyBinding::new("delete", Delete, here),
        KeyBinding::new("shift-delete", Delete, here),
        KeyBinding::new("ctrl-backspace", BackspaceWord, here),
        KeyBinding::new("ctrl-delete", DeleteWord, here),
        KeyBinding::new("left", Left, here),
        KeyBinding::new("right", Right, here),
        KeyBinding::new("up", Up, here),
        KeyBinding::new("down", Down, here),
        KeyBinding::new("shift-left", SelectLeft, here),
        KeyBinding::new("shift-right", SelectRight, here),
        KeyBinding::new("shift-up", SelectUp, here),
        KeyBinding::new("shift-down", SelectDown, here),
        KeyBinding::new("ctrl-left", WordLeft, here),
        KeyBinding::new("ctrl-right", WordRight, here),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, here),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, here),
        KeyBinding::new("home", RowStart, here),
        KeyBinding::new("end", RowEnd, here),
        KeyBinding::new("shift-home", SelectRowStart, here),
        KeyBinding::new("shift-end", SelectRowEnd, here),
        KeyBinding::new("ctrl-home", TextStart, here),
        KeyBinding::new("ctrl-end", TextEnd, here),
        KeyBinding::new("ctrl-shift-home", SelectTextStart, here),
        KeyBinding::new("ctrl-shift-end", SelectTextEnd, here),
        KeyBinding::new("ctrl-a", SelectAll, here),
        KeyBinding::new("ctrl-c", Copy, here),
        KeyBinding::new("ctrl-x", Cut, here),
        KeyBinding::new("ctrl-v", Paste, here),
        KeyBinding::new("ctrl-z", Undo, here),
        KeyBinding::new("ctrl-shift-z", Redo, here),
        KeyBinding::new("ctrl-y", Redo, here),
        KeyBinding::new("shift-enter", NewLine, here),
        KeyBinding::new("enter", Submit, here),
        KeyBinding::new("ctrl-enter", Submit, here),
        KeyBinding::new("alt-enter", Submit, here),
        KeyBinding::new("escape", Escape, here),
        KeyBinding::new("ctrl-b", Bold, here),
        KeyBinding::new("ctrl-i", Italic, here),
        KeyBinding::new("ctrl-u", Underline, here),
        KeyBinding::new("ctrl-e", Code, here),
        KeyBinding::new("ctrl-shift-x", Strike, here),
        // After the editor's own, so that these win while the popup is open.
        KeyBinding::new("up", PopupUp, popup),
        KeyBinding::new("down", PopupDown, popup),
        KeyBinding::new("enter", PopupPick, popup),
        KeyBinding::new("ctrl-enter", PopupPick, popup),
        KeyBinding::new("alt-enter", PopupPick, popup),
        KeyBinding::new("tab", PopupPick, popup),
        KeyBinding::new("escape", PopupClose, popup),
    ]);
}

/// An `@` being typed, for the popup its owner shows.
#[derive(Clone, Debug, PartialEq)]
pub struct MentionQuery {
    /// What follows the `@` up to the caret; empty right after the `@`.
    pub query: String,
    /// The box around the typed `@query`, in the window.
    pub anchor: Bounds<Pixels>,
}

/// A key for the popup the owner shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupKey {
    Up,
    Down,
    /// Enter or Tab: pick the highlighted row.
    Pick,
}

#[derive(Clone, Debug)]
pub enum MultiLineInputEvent {
    /// The text is another one, by whatever way.
    Changed,
    /// Enter. Not sent while an input method is composing.
    Submit,
    MentionQueryStarted(MentionQuery),
    MentionQueryChanged(MentionQuery),
    /// The `@` query is over, or Escape closed its popup.
    MentionQueryEnded,
    /// Only after [`MultiLineInput::set_popup_open`].
    PopupKey(PopupKey),
    /// Pictures were pasted; nothing was inserted.
    PasteImages(Vec<Image>),
    /// Files copied in a file manager were pasted; nothing was inserted.
    PasteFiles(ExternalPaths),
    /// Text was pasted that would take the message past the limit; nothing was inserted.
    PasteLongText(String),
    /// Up, in an editor without any content.
    ArrowUpInEmpty,
    Escape,
    Focused,
    Blurred,
}

/// The last text this program copied that holds pills, so that pasting it brings the pills back.
struct CopiedPills(Copied);

impl Global for CopiedPills {}

/// Puts text on the clipboard: other programs get `plain`, an editor of this program gets `wire`, with
/// its mentions, for as long as the clipboard still holds `plain`.
pub fn copy_with_mentions(copied: Copied, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(copied.plain.clone()));
    cx.set_global(CopiedPills(copied));
}

/// What to insert for `text` from the clipboard.
fn pasted_wire(text: &str, cx: &App) -> String {
    let text = normalize_line_endings(text);
    match cx.try_global::<CopiedPills>() {
        Some(CopiedPills(copied)) if normalize_line_endings(&copied.plain) == text => {
            copied.wire.clone()
        }
        _ => text,
    }
}

type NameSource = Rc<dyn Fn(&str) -> Option<String>>;

/// What a laid out text depends on.
#[derive(Clone, Debug, PartialEq)]
struct LayoutKey {
    text: u64,
    styles: u64,
    marked: Option<Range<usize>>,
    names: u64,
    lettering: Lettering,
    width: Pixels,
    /// The theme's, whose colours are in the shaped lines.
    look: u32,
}

/// A several-line editor that grows with its text up to ten lines and then scrolls. It has no frame and
/// no padding of its own.
pub struct MultiLineInput {
    focus_handle: FocusHandle,
    model: MultiLineInputModel,
    names: NameSource,
    names_revision: u64,
    placeholder: SharedString,
    disabled: bool,
    paste_limit: Option<usize>,

    styler: Styler,
    style_pass: Option<Task<()>>,

    lettering: Lettering,
    layout: Option<(LayoutKey, Layout)>,
    /// Where the text was last drawn: the visible part, in the window.
    viewport: Option<Bounds<Pixels>>,
    scroll: Pixels,
    pointer: Point<Pixels>,

    query: Option<(usize, String)>,
    /// The `@` whose popup Escape closed. It stays closed while that `@` is being typed on.
    dismissed: Option<usize>,
    popup_open: bool,

    started: Instant,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<MultiLineInputEvent> for MultiLineInput {}

impl Focusable for MultiLineInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MultiLineInput {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let subscriptions = [
            cx.on_focus(&focus_handle, window, |this, window, cx| {
                cx.emit(MultiLineInputEvent::Focused);
                this.follow_query(window, cx);
                cx.notify();
            }),
            cx.on_blur(&focus_handle, window, |this, window, cx| {
                this.model.release();
                this.model.commit_composition();
                this.settle(window, cx);
                cx.emit(MultiLineInputEvent::Blurred);
            }),
        ];
        let text_size = theme::TEXT_MD;
        Self {
            focus_handle,
            model: MultiLineInputModel::default(),
            names: Rc::new(|_| None),
            names_revision: 0,
            placeholder: SharedString::default(),
            disabled: false,
            paste_limit: None,
            styler: Styler::default(),
            style_pass: None,
            lettering: Lettering {
                font: window.text_style().font(),
                code_font: code_font(cx),
                size: px(text_size),
                line_height: theme::line_height_for(text_size, 1.45),
            },
            layout: None,
            viewport: None,
            scroll: px(0.0),
            pointer: Point::default(),
            query: None,
            dismissed: None,
            popup_open: false,
            started: cx.background_executor().now(),
            _subscriptions: subscriptions,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// How names are looked up for the pills; see [`Self::set_names`].
    pub fn names(mut self, names: impl Fn(&str) -> Option<String> + 'static) -> Self {
        self.names = Rc::new(names);
        self
    }

    /// The text to start with, the caret after its end.
    pub fn with_wire(mut self, wire: &str) -> Self {
        self.model.replace_state(EditorState::from_wire(wire));
        self
    }

    /// For words that are drawn as they were typed: no markdown is styled, nothing becomes a pill, and a
    /// line break is a space. `text` is what it starts with, `size` the letters' in pixels.
    pub fn plain(mut self, text: &str, size: f32) -> Self {
        self.lettering.size = px(size);
        self.lettering.line_height = theme::line_height_for(size, 1.45);
        self.model = MultiLineInputModel::plain(text);
        self
    }

    // ── What the owner reads ────────────────────────────────────────────────

    pub fn model(&self) -> &MultiLineInputModel {
        &self.model
    }

    /// The text as the server reads it, untrimmed: what a draft keeps.
    pub fn wire(&self) -> String {
        self.model.wire()
    }

    /// The text to send.
    pub fn message(&self) -> String {
        self.model.message()
    }

    /// Nothing to send.
    pub fn is_blank(&self) -> bool {
        self.model.is_blank()
    }

    /// No content at all.
    pub fn is_empty(&self) -> bool {
        self.model.is_empty()
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// The mention being typed, with its place as last drawn. The owner reads it while it draws the
    /// popup, as the text may have moved since the event.
    pub fn mention_query(&self) -> Option<MentionQuery> {
        let (at, query) = self.query.clone()?;
        Some(MentionQuery {
            anchor: self.anchor(at),
            query,
        })
    }

    /// The visible part of the text as last drawn, in the window.
    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.viewport
    }

    /// The number of rows the whole text takes, and the number of them the editor is high.
    pub fn rows(&self) -> (usize, usize) {
        let rows = self
            .layout
            .as_ref()
            .map_or(1, |(_, layout)| layout.row_count());
        (rows, visible_lines(rows))
    }

    /// How far the text is scrolled inside the editor.
    pub fn scroll_offset(&self) -> Pixels {
        self.scroll
    }

    /// The longest styling pass that ran on the window's thread so far, and the number of all passes.
    pub fn styling_figures(&self) -> (Duration, u64) {
        self.styler.figures()
    }

    // ── What the owner sets ─────────────────────────────────────────────────

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.disabled {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Replaces the lookup of names. Called again whenever a name may have changed, it relabels the
    /// pills that are there. Not an edit.
    pub fn set_names(
        &mut self,
        names: impl Fn(&str) -> Option<String> + 'static,
        cx: &mut Context<Self>,
    ) {
        self.names = Rc::new(names);
        self.names_revision += 1;
        cx.notify();
    }

    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        cx.notify();
    }

    /// A disabled editor shows its text faintly and takes no input. Not an edit.
    pub fn set_disabled(&mut self, disabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled == disabled {
            return;
        }
        self.disabled = disabled;
        if disabled {
            self.model.release();
            self.model.commit_composition();
            if self.focus_handle.is_focused(window) {
                window.blur(cx);
            }
        }
        self.settle(window, cx);
    }

    /// The most characters (Unicode code points) a message may have; a paste that would go past it is
    /// handed to the owner instead.
    pub fn set_paste_limit(&mut self, limit: Option<usize>) {
        self.paste_limit = limit;
    }

    /// While the owner shows a popup for the mention being typed, the arrows, Enter and Tab go to it as
    /// [`MultiLineInputEvent::PopupKey`] and Escape closes it. Ends by itself with the query.
    pub fn set_popup_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.popup_open = open && self.query.is_some();
        cx.notify();
    }

    /// Replaces the typed `@query` with a pill and a space.
    pub fn pick_mention(&mut self, mention: Mention, window: &mut Window, cx: &mut Context<Self>) {
        self.change(window, cx, |model| model.pick_mention(mention));
    }

    /// Replaces the selection, as an undo step of its own: an emoji from the picker.
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.change(window, cx, |model| model.insert_text(text));
    }

    /// Replaces the whole text as one undo step.
    pub fn set_wire(&mut self, wire: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.change_always(window, cx, |model| model.set_wire(wire));
    }

    /// Empties the editor with nothing left to undo: after a send.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change_always(window, cx, |model| {
            let had_text = !model.is_empty();
            model.clear();
            had_text
        });
    }

    /// Puts another text in, with its own selection and undo history, and gives back the one that was
    /// there: a switch to another channel. Not an edit, so [`MultiLineInputEvent::Changed`] is not sent.
    pub fn replace_state(
        &mut self,
        state: EditorState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EditorState {
        let before = self.model.replace_state(state);
        self.settle(window, cx);
        before
    }

    // ── After every change ──────────────────────────────────────────────────

    /// An edit by the user.
    fn change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut MultiLineInputModel) -> bool,
    ) {
        if !self.disabled {
            self.change_always(window, cx, edit);
        }
    }

    fn change_always(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut MultiLineInputModel) -> bool,
    ) {
        let now = cx.background_executor().now();
        self.model.set_now(now.duration_since(self.started));
        // A composition that ends without an edit after it can still turn typed tokens into pills.
        let revision = self.model.revision();
        let edited = edit(&mut self.model);
        if edited || self.model.revision() != revision {
            window.notify_text_input_changed(&self.focus_handle);
            cx.emit(MultiLineInputEvent::Changed);
        }
        self.settle(window, cx);
    }

    /// A move of the caret or the selection.
    fn step(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        step: impl FnOnce(&mut MultiLineInputModel, &dyn Wrap),
    ) {
        self.lay_out_as_before(window);
        let Some((_, layout)) = &self.layout else {
            return;
        };
        let revision = self.model.revision();
        step(&mut self.model, layout);
        if self.model.revision() != revision {
            cx.emit(MultiLineInputEvent::Changed);
        }
        window.notify_text_selection_changed(&self.focus_handle);
        self.settle(window, cx);
    }

    /// Brings everything that hangs on the text and the caret up to date.
    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_text(cx);
        self.lay_out_as_before(window);
        self.reveal_caret();
        self.follow_query(window, cx);
        cx.notify();
    }

    fn follow_text(&mut self, cx: &mut Context<Self>) {
        let events = self.model.take_events();
        if self.model.is_plain() {
            return;
        }
        for event in &events {
            self.dismissed = match event {
                TextEvent::Shifted(shift) => self.dismissed.map(|at| shift.map(at, true)),
                TextEvent::Replaced => None,
            };
        }
        let (executor, started) = (cx.background_executor().clone(), self.started);
        let mut clock = || executor.now().duration_since(started);
        let next = self.styler.follow(
            self.model.rich_text(),
            events,
            self.model.is_composing(),
            &mut clock,
        );
        match next {
            Next::Keep => {}
            Next::Cancel => self.style_pass = None,
            Next::After(rest) => self.style_pass = Some(self.style_later(rest, cx)),
        }
    }

    /// A pass that is too slow to run between two keys: after a rest, and off the window's thread. A
    /// change of the text in the meantime drops it.
    fn style_later(&self, rest: Duration, cx: &mut Context<Self>) -> Task<()> {
        let revision = self.model.revision();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let Ok(wire) = this.update(cx, |this, _| this.model.wire()) else {
                return;
            };
            let executor = cx.background_executor().clone();
            let (ranges, took) = cx
                .background_spawn(async move {
                    let start = executor.now();
                    let ranges = markdown_ranges(&wire);
                    (ranges, executor.now().duration_since(start))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.model.revision() == revision && !this.model.is_composing() {
                    this.styler.take(this.model.rich_text(), ranges, took);
                    cx.notify();
                }
            })
            .ok();
        })
    }

    fn follow_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reads = !self.disabled && !self.model.is_plain();
        let typed = (reads && self.focus_handle.is_focused(window))
            .then(|| self.model.typed_mention())
            .flatten();
        if let Some(typed) = &typed
            && self.dismissed != Some(typed.at)
        {
            self.dismissed = None;
        }
        let now = typed
            .filter(|_| self.dismissed.is_none())
            .map(|typed| (typed.at, typed.query));
        if now == self.query {
            return;
        }
        let before = std::mem::replace(&mut self.query, now);
        let event = match self.mention_query() {
            None => {
                self.popup_open = false;
                MultiLineInputEvent::MentionQueryEnded
            }
            // A caret that jumps to another `@` is a query of its own.
            Some(query)
                if before.map(|before| before.0) == self.query.as_ref().map(|now| now.0) =>
            {
                MultiLineInputEvent::MentionQueryChanged(query)
            }
            Some(query) => MultiLineInputEvent::MentionQueryStarted(query),
        };
        cx.emit(event);
    }

    fn anchor(&self, at: usize) -> Bounds<Pixels> {
        let origin = self
            .viewport
            .map(|bounds| bounds.origin)
            .unwrap_or_default();
        let Some((_, layout)) = &self.layout else {
            return Bounds::new(origin, size(px(0.0), self.lettering.line_height));
        };
        let start = layout.caret_bounds(at, Affinity::Downstream);
        let caret = layout.caret_bounds(self.model.selection().head, self.model.affinity());
        // A query that wraps is anchored to its first row.
        let width = if caret.origin.y == start.origin.y {
            (caret.origin.x - start.origin.x).max(px(0.0))
        } else {
            layout.width - start.origin.x
        };
        Bounds::new(
            origin + start.origin - point(px(0.0), self.scroll),
            size(width, start.size.height),
        )
    }

    // ── Layout and scrolling ────────────────────────────────────────────────

    pub(super) fn set_font(&mut self, font: gpui::Font) {
        self.lettering.font = font;
    }

    /// The rows for a width; shaped again only when something they depend on is different.
    pub(super) fn lay_out(&mut self, width: Pixels, window: &Window) -> &Layout {
        let key = LayoutKey {
            text: self.model.revision(),
            styles: self.styler.revision(),
            marked: self.model.marked(),
            names: self.names_revision,
            lettering: self.lettering.clone(),
            width,
            look: theme::version(),
        };
        let before = match self.layout.take() {
            Some((before, layout)) if before == key => {
                return &self.layout.insert((key, layout)).1;
            }
            // Lines are only taken over when they were shaped with the same letters.
            Some((before, layout)) if before.lettering == key.lettering => Some(layout),
            _ => None,
        };
        let layout = Layout::new(
            self.model.rich_text(),
            self.styler.styles(),
            self.model.marked(),
            &*self.names,
            &self.lettering,
            width,
            window.text_system(),
            before,
        );
        &self.layout.insert((key, layout)).1
    }

    /// Lays the text out for the width it was last drawn in. Before it was ever drawn no line wraps.
    fn lay_out_as_before(&mut self, window: &Window) {
        let width = self
            .layout
            .as_ref()
            .map_or(px(10_000.0), |(key, _)| key.width);
        self.lay_out(width, window);
    }

    /// The height of the visible part.
    fn visible_height(&self) -> Pixels {
        self.lettering.line_height * self.rows().1 as f32
    }

    pub(super) fn max_scroll(&self) -> Pixels {
        let height = self
            .layout
            .as_ref()
            .map_or(px(0.0), |(_, layout)| layout.height());
        (height - self.visible_height()).max(px(0.0))
    }

    /// Scrolls just as far as it takes for the caret's row to be in view.
    fn reveal_caret(&mut self) {
        let Some((_, layout)) = &self.layout else {
            return;
        };
        let caret = layout.caret_bounds(self.model.selection().head, self.model.affinity());
        let lowest = caret.origin.y;
        let highest = caret.bottom() - self.visible_height();
        self.scroll = self.scroll.min(lowest).max(highest);
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.min(self.max_scroll()).max(px(0.0));
    }

    /// Takes the place the text is drawn in. While the mouse drags a selection past its edge, the text
    /// scrolls on under it; says whether it does.
    pub(super) fn place(&mut self, viewport: Bounds<Pixels>, window: &Window) -> bool {
        let resized = self
            .viewport
            .is_none_or(|before| before.size.width != viewport.size.width);
        self.viewport = Some(viewport);
        self.lay_out(viewport.size.width, window);
        if resized {
            self.reveal_caret();
        } else {
            self.clamp_scroll();
        }
        if !self.model.is_dragging() {
            return false;
        }
        let past = if self.pointer.y < viewport.top() {
            self.pointer.y - viewport.top()
        } else if self.pointer.y > viewport.bottom() {
            self.pointer.y - viewport.bottom()
        } else {
            return false;
        };
        let before = self.scroll;
        self.scroll += (past / 4.0).max(px(-20.0)).min(px(20.0));
        self.clamp_scroll();
        if self.scroll == before {
            return false;
        }
        let (at, affinity) = self.offset_for(self.pointer);
        self.model.drag(at, affinity);
        true
    }

    /// Scrolls by a turn of the wheel; says whether the text moved.
    pub(super) fn scroll_by(&mut self, delta: Pixels, cx: &mut Context<Self>) -> bool {
        let before = self.scroll;
        self.scroll -= delta;
        self.clamp_scroll();
        let moved = self.scroll != before;
        if moved {
            cx.notify();
        }
        moved
    }

    pub(super) fn drawn(&self) -> Option<(&Layout, &MultiLineInputModel)> {
        self.layout
            .as_ref()
            .map(|(_, layout)| (layout, &self.model))
    }

    pub(super) fn placeholder_text(&self) -> Option<SharedString> {
        (self.model.is_empty() && !self.placeholder.is_empty()).then(|| self.placeholder.clone())
    }

    pub(super) fn lettering(&self) -> &Lettering {
        &self.lettering
    }

    // ── The mouse ───────────────────────────────────────────────────────────

    fn offset_for(&self, position: Point<Pixels>) -> (usize, Affinity) {
        let (Some((_, layout)), Some(viewport)) = (&self.layout, self.viewport) else {
            return (self.model.text().len(), Affinity::Downstream);
        };
        let at = position - viewport.origin;
        layout.offset_for(at.x, at.y + self.scroll)
    }

    pub(super) fn mouse_down(
        &mut self,
        position: Point<Pixels>,
        clicks: usize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.pointer = position;
        let (at, affinity) = self.offset_for(position);
        let by = match clicks {
            0 | 1 => Granularity::Character,
            2 => Granularity::Word,
            _ => Granularity::Line,
        };
        self.step(window, cx, |model, _| {
            model.press(at, affinity, by, extend);
        });
    }

    pub(super) fn mouse_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pointer = position;
        let (at, affinity) = self.offset_for(position);
        // Past an edge the text scrolls at its own pace, frame by frame.
        let scroll = self.scroll;
        self.step(window, cx, |model, _| model.drag(at, affinity));
        self.scroll = scroll;
    }

    pub(super) fn mouse_up(&mut self, cx: &mut Context<Self>) {
        self.model.release();
        cx.notify();
    }

    // ── The clipboard ───────────────────────────────────────────────────────

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(copied) = self.model.copy(&*self.names) {
            copy_with_mentions(copied, cx);
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        let names = self.names.clone();
        let mut copied = None;
        self.change(window, cx, |model| {
            copied = model.cut(&*names);
            copied.is_some()
        });
        if let Some(copied) = copied {
            copy_with_mentions(copied, cx);
        }
    }

    fn paste_item(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        let mut images = Vec::new();
        let mut files = None;
        let mut text = String::new();
        for entry in item.into_entries() {
            match entry {
                ClipboardEntry::Image(image) => images.push(image),
                ClipboardEntry::ExternalPaths(paths) => files = Some(paths),
                ClipboardEntry::String(string) => text.push_str(&string.text),
            }
        }
        if !images.is_empty() {
            cx.emit(MultiLineInputEvent::PasteImages(images));
        } else if let Some(files) = files {
            cx.emit(MultiLineInputEvent::PasteFiles(files));
        } else if !text.is_empty() {
            if self.model.is_plain() {
                self.insert_text(&text, window, cx);
                return;
            }
            let wire = pasted_wire(&text, cx);
            if self.model.paste_too_long(&wire, self.paste_limit) {
                cx.emit(MultiLineInputEvent::PasteLongText(normalize_line_endings(
                    &text,
                )));
            } else {
                self.insert_text(&wire, window, cx);
            }
        }
    }

    // ── Keys ────────────────────────────────────────────────────────────────

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_composing() {
            cx.emit(MultiLineInputEvent::Submit);
        }
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.is_empty() {
            cx.emit(MultiLineInputEvent::ArrowUpInEmpty);
        } else {
            self.step(window, cx, |model, wrap| model.move_up(wrap, false));
        }
    }

    fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_composing() {
            cx.emit(MultiLineInputEvent::Escape);
        }
    }

    fn close_popup(&mut self, _: &PopupClose, window: &mut Window, cx: &mut Context<Self>) {
        self.dismissed = self.query.as_ref().map(|(at, _)| *at);
        self.follow_query(window, cx);
        cx.notify();
    }
}

impl EntityInputHandler for MultiLineInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (start, end) = (
            self.model.offset_from_utf16(range.start),
            self.model.offset_from_utf16(range.end.max(range.start)),
        );
        adjusted.replace(self.model.offset_to_utf16(start)..self.model.offset_to_utf16(end));
        Some(self.model.text()[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let selection = self.model.selection();
        let range = selection.range();
        Some(UTF16Selection {
            range: self.model.offset_to_utf16(range.start)..self.model.offset_to_utf16(range.end),
            reversed: selection.is_reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let marked = self.model.marked()?;
        Some(self.model.offset_to_utf16(marked.start)..self.model.offset_to_utf16(marked.end))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change(window, cx, |model| {
            model.commit_composition();
            false
        });
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_item(item, window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|range| {
            self.model.offset_from_utf16(range.start)..self.model.offset_from_utf16(range.end)
        });
        self.change(window, cx, |model| model.commit_text(range, text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|range| {
            self.model.offset_from_utf16(range.start)..self.model.offset_from_utf16(range.end)
        });
        self.change(window, cx, |model| model.compose(range, text, selected));
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (_, layout) = self.layout.as_ref()?;
        let at = self.model.offset_from_utf16(range.start);
        let mut bounds = layout.caret_bounds(at, Affinity::Downstream);
        bounds.origin += element_bounds.origin - point(px(0.0), self.scroll);
        bounds.size.width = px(2.0);
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (at, _) = self.offset_for(point);
        Some(self.model.offset_to_utf16(self.model.stop_from(at)))
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (anchor, head) = (
            self.model.offset_from_utf16(range.start),
            self.model.offset_from_utf16(range.end),
        );
        self.step(window, cx, |model, _| model.select(anchor, head));
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.model.offset_to_utf16(self.model.text().len()))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        !self.disabled
    }
}

impl Render for MultiLineInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The text it was made with has not been looked at yet.
        self.follow_text(cx);
        let mut root = div()
            .id(("pylon-multi-line-input", cx.entity_id().as_u64()))
            .key_context(if self.popup_open {
                "MultiLineInput mention_popup"
            } else {
                CONTEXT
            })
            .w_full()
            .min_w_0()
            .flex_shrink_0();
        if self.disabled {
            return root
                .opacity(0.45)
                .cursor(CursorStyle::OperationNotAllowed)
                .child(EditorElement::new(cx.entity()));
        }

        macro_rules! edits {
            ($($action:ident => $edit:expr),* $(,)?) => {
                $(root = root.on_action(cx.listener(|this, _: &$action, window, cx| {
                    this.change(window, cx, $edit);
                }));)*
            };
        }
        macro_rules! steps {
            ($($action:ident => $step:expr),* $(,)?) => {
                $(root = root.on_action(cx.listener(|this, _: &$action, window, cx| {
                    this.step(window, cx, $step);
                }));)*
            };
        }
        macro_rules! popup_keys {
            ($($action:ident => $key:ident),* $(,)?) => {
                $(root = root.on_action(cx.listener(|_, _: &$action, _, cx| {
                    cx.emit(MultiLineInputEvent::PopupKey(PopupKey::$key));
                }));)*
            };
        }
        edits! {
            Backspace => MultiLineInputModel::backspace,
            Delete => MultiLineInputModel::delete,
            BackspaceWord => MultiLineInputModel::backspace_word,
            DeleteWord => MultiLineInputModel::delete_word,
            NewLine => MultiLineInputModel::new_line,
            Undo => MultiLineInputModel::undo,
            Redo => MultiLineInputModel::redo,
            Bold => |model| !model.is_plain() && model.toggle(Format::Bold),
            Italic => |model| !model.is_plain() && model.toggle(Format::Italic),
            Underline => |model| !model.is_plain() && model.toggle(Format::Underline),
            Code => |model| !model.is_plain() && model.toggle(Format::Code),
            Strike => |model| !model.is_plain() && model.toggle(Format::Strike),
        }
        steps! {
            Left => |model, _| model.move_left(false),
            Right => |model, _| model.move_right(false),
            Down => |model, wrap| model.move_down(wrap, false),
            SelectLeft => |model, _| model.move_left(true),
            SelectRight => |model, _| model.move_right(true),
            SelectUp => |model, wrap| model.move_up(wrap, true),
            SelectDown => |model, wrap| model.move_down(wrap, true),
            WordLeft => |model, _| model.move_word_left(false),
            WordRight => |model, _| model.move_word_right(false),
            SelectWordLeft => |model, _| model.move_word_left(true),
            SelectWordRight => |model, _| model.move_word_right(true),
            RowStart => |model, wrap| model.move_row_start(wrap, false),
            RowEnd => |model, wrap| model.move_row_end(wrap, false),
            SelectRowStart => |model, wrap| model.move_row_start(wrap, true),
            SelectRowEnd => |model, wrap| model.move_row_end(wrap, true),
            TextStart => |model, _| model.move_text_start(false),
            TextEnd => |model, _| model.move_text_end(false),
            SelectTextStart => |model, _| model.move_text_start(true),
            SelectTextEnd => |model, _| model.move_text_end(true),
            SelectAll => |model, _| model.select_all(),
        }
        popup_keys! {
            PopupUp => Up,
            PopupDown => Down,
            PopupPick => Pick,
        }
        root.track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                if let Some(item) = cx.read_from_clipboard() {
                    this.paste_item(item, window, cx);
                }
            }))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::escape))
            .on_action(cx.listener(Self::close_popup))
            .child(EditorElement::new(cx.entity()))
    }
}
