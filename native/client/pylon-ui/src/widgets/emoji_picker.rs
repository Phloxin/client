use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, KeyBinding, ScrollHandle,
    SharedString, Window, actions, div, point, prelude::*, px,
};
use pylon_emoji::{Category, Emoji};

use super::scrollbar::Scrollbar;
use super::text_input::TextInput;
use super::tooltip::PylonTooltipExt as _;
use crate::fonts::emoji_font;
use crate::icons::Icon;
use crate::theme;

actions!(
    pylon_emoji_picker,
    [
        HighlightUp,
        HighlightDown,
        HighlightLeft,
        HighlightRight,
        PickHighlighted,
        Dismiss,
    ]
);

/// Width of the picker, and its height, without the frame of the popover around it.
pub const EMOJI_PICKER_WIDTH: f32 = 318.0;
pub const EMOJI_PICKER_HEIGHT: f32 = 358.0;

const COLUMNS: usize = 8;
const GRID_PAD_X: f32 = 8.0;
const GRID_PAD_Y: f32 = 6.0;
const CELL: f32 = (EMOJI_PICKER_WIDTH - 2.0 * GRID_PAD_X) / COLUMNS as f32;
/// The heading above the grid, which scrolls with it.
const HEADING_HEIGHT: f32 = 26.0;

/// Registers the grid's keys. They come after the search field's own, so that the arrows and Enter
/// reach the grid first; the picker hands back those it has no use for.
pub fn register_key_bindings(cx: &mut App) {
    for context in ["EmojiPicker", "EmojiPicker > TextInput"] {
        cx.bind_keys([
            KeyBinding::new("up", HighlightUp, Some(context)),
            KeyBinding::new("down", HighlightDown, Some(context)),
            KeyBinding::new("left", HighlightLeft, Some(context)),
            KeyBinding::new("right", HighlightRight, Some(context)),
            KeyBinding::new("enter", PickHighlighted, Some(context)),
            KeyBinding::new("escape", Dismiss, Some(context)),
        ]);
    }
}

/// What the user did in the picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmojiPickerEvent {
    /// Clicked, or Enter with it highlighted. The picker stays as it is, for another.
    Picked(&'static Emoji),
    /// Escape. The caller closes what the picker is in.
    Dismissed,
}

type EventHandler = Rc<dyn Fn(&EmojiPickerEvent, &mut Window, &mut App)>;

/// All emoji by category, with a search over their names. It has a size of its own but no frame:
/// it is the body of a popover of the caller's, for example a flush
/// [`Popover`](super::tooltip::Popover) of [`EMOJI_PICKER_WIDTH`] plus its border.
pub struct EmojiPicker {
    search: Entity<TextInput>,
    query: String,
    categories: &'static [Category],
    without_flag_glyphs: bool,
    category: usize,
    results: Vec<&'static Emoji>,
    highlighted: Option<usize>,
    category_focus: Vec<FocusHandle>,
    scroll: ScrollHandle,
    grid_hovered: bool,
    on_event: Option<EventHandler>,
}

impl EmojiPicker {
    /// `without_flag_glyphs` leaves out the flags the system's emoji font does not have: pass
    /// `cfg!(windows)`.
    pub fn new(without_flag_glyphs: bool, cx: &mut Context<Self>) -> Self {
        let picker = cx.weak_entity();
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .embedded(true)
                .placeholder("Search emoji")
                .on_change(move |query, _, cx| {
                    let query = query.to_owned();
                    let _ = picker.update(cx, |picker, cx| picker.set_query(query, cx));
                })
        });
        let categories = pylon_emoji::categories(without_flag_glyphs);
        Self {
            search,
            query: String::new(),
            categories,
            without_flag_glyphs,
            category: 0,
            results: Vec::new(),
            highlighted: None,
            category_focus: categories
                .iter()
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect(),
            scroll: ScrollHandle::new(),
            grid_hovered: false,
            on_event: None,
        }
    }

    /// Called after the picker is done with the input, so the handler may update the picker.
    pub fn on_event(
        mut self,
        handler: impl Fn(&EmojiPickerEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Some(Rc::new(handler));
        self
    }

    /// Back to the first category with nothing searched, the search field focused: for each time
    /// the picker is shown.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_text("", cx));
        self.query.clear();
        self.results.clear();
        self.category = 0;
        self.show_from_top(cx);
        window.focus(&self.search.focus_handle(cx), cx);
    }

    pub fn select_category(&mut self, category: usize, cx: &mut Context<Self>) {
        if category < self.categories.len() && category != self.category {
            self.category = category;
            self.show_from_top(cx);
        }
    }

    /// What stands above the grid: the category's name, or how many emoji were found.
    pub fn heading(&self) -> SharedString {
        if self.is_searching() {
            format!("Results ({})", self.results.len()).into()
        } else {
            self.categories[self.category].name.into()
        }
    }

    /// How many emoji the grid holds, on screen or not.
    pub fn len(&self) -> usize {
        if self.is_searching() {
            self.results.len()
        } else {
            self.categories[self.category].emojis.len()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn highlighted(&self) -> Option<&'static Emoji> {
        self.emoji(self.highlighted?)
    }

    fn emoji(&self, ix: usize) -> Option<&'static Emoji> {
        if self.is_searching() {
            self.results.get(ix).copied()
        } else {
            self.categories[self.category].emojis.get(ix)
        }
    }

    fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        let changed = query.trim() != self.query.trim();
        self.query = query;
        if changed {
            self.results = pylon_emoji::search(&self.query, self.without_flag_glyphs);
            self.show_from_top(cx);
        }
    }

    fn show_from_top(&mut self, cx: &mut Context<Self>) {
        self.highlighted = None;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }

    fn emit(&self, event: EmojiPickerEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handler) = self.on_event.clone() {
            window.defer(cx, move |window, cx| handler(&event, window, cx));
        }
    }

    /// Highlights an emoji and scrolls just far enough to show it.
    fn highlight(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        self.highlighted = ix;
        if let Some(ix) = ix {
            let view = f32::from(self.scroll.bounds().size.height);
            let top = row_top(ix / COLUMNS);
            let offset = self.scroll.offset();
            let scrolled = -f32::from(offset.y);
            let scrolled = if ix < COLUMNS {
                0.0
            } else {
                scrolled
                    .max(top + CELL + GRID_PAD_Y - view)
                    .min(top - GRID_PAD_Y)
            };
            self.scroll.set_offset(point(offset.x, px(-scrolled)));
        }
        cx.notify();
    }

    fn on_up(&mut self, _: &HighlightUp, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.highlighted {
            // From the first row back to the search field alone.
            self.highlight(ix.checked_sub(COLUMNS), cx);
        }
    }

    fn on_down(&mut self, _: &HighlightDown, _: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.len().checked_sub(1) else {
            return;
        };
        let next = match self.highlighted {
            None => 0,
            Some(ix) if ix / COLUMNS == last / COLUMNS => ix,
            Some(ix) => (ix + COLUMNS).min(last),
        };
        self.highlight(Some(next), cx);
    }

    fn on_left(&mut self, _: &HighlightLeft, _: &mut Window, cx: &mut Context<Self>) {
        match self.highlighted {
            Some(ix) => self.highlight(Some(ix.saturating_sub(1)), cx),
            // Nothing highlighted: the arrow is the search field's.
            None => cx.propagate(),
        }
    }

    fn on_right(&mut self, _: &HighlightRight, _: &mut Window, cx: &mut Context<Self>) {
        match self.highlighted {
            Some(ix) => self.highlight(Some((ix + 1).min(self.len().saturating_sub(1))), cx),
            None => cx.propagate(),
        }
    }

    fn on_pick(&mut self, _: &PickHighlighted, window: &mut Window, cx: &mut Context<Self>) {
        match self.highlighted() {
            Some(emoji) => self.emit(EmojiPickerEvent::Picked(emoji), window, cx),
            // On a category's button Enter presses the button.
            None => cx.propagate(),
        }
    }

    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        self.emit(EmojiPickerEvent::Dismissed, window, cx);
    }

    /// The indices of the emoji in the rows that are on screen.
    fn on_screen(&self) -> Range<usize> {
        let measured = f32::from(self.scroll.bounds().size.height);
        // Before the first layout the grid is taken to be as tall as the picker.
        let view = if measured > 0.0 {
            measured
        } else {
            EMOJI_PICKER_HEIGHT
        };
        let rows = rows_on_screen(-f32::from(self.scroll.offset().y), view, self.len());
        rows.start * COLUMNS..(rows.end * COLUMNS).min(self.len())
    }

    fn render_cell(
        &self,
        ix: usize,
        emoji: &'static Emoji,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let highlighted = self.highlighted == Some(ix);
        div()
            .id(ElementId::Name(SharedString::new_static(emoji.slug)))
            .debug_selector(|| format!("emoji-{}", emoji.slug))
            .absolute()
            .left(px(GRID_PAD_X + (ix % COLUMNS) as f32 * CELL))
            .top(px(row_top(ix / COLUMNS)))
            .size(px(CELL))
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(19.0))
            .line_height(px(CELL))
            .cursor_pointer()
            .hover(|style| style.bg(theme::surface()))
            .when(highlighted, |el| {
                el.bg(theme::surface())
                    .border_2()
                    .border_color(theme::focus_ring())
            })
            .pylon_tooltip(emoji.name)
            .on_click(cx.listener(move |picker, _, window, cx| {
                picker.emit(EmojiPickerEvent::Picked(emoji), window, cx);
            }))
            .child(SharedString::new_static(emoji.emoji))
    }

    fn render_categories(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex_none()
            .flex()
            .gap(px(2.0))
            .font(emoji_font())
            .px(px(8.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme::hairline())
            .children(self.categories.iter().enumerate().map(|(ix, category)| {
                let active = ix == self.category;
                div()
                    .id(("emoji-category", ix))
                    .debug_selector(|| format!("emoji-category-{}", category.slug))
                    // Equal shares, so that all nine fit whatever the emoji font's widths.
                    .flex_1()
                    .h(px(27.0))
                    .rounded(px(theme::RADIUS_SM))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(15.0))
                    .line_height(px(19.0))
                    .cursor_pointer()
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .track_focus(&self.category_focus[ix])
                    .focus_visible(|style| style.border_color(theme::focus_ring()))
                    .map(|el| {
                        if active {
                            el.bg(gpui::Hsla::from(theme::primary()).opacity(0.16))
                        } else {
                            el.hover(|style| style.bg(theme::surface()))
                        }
                    })
                    .pylon_tooltip(category.name)
                    // The search field keeps the keyboard when the pointer changes category.
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                        window.prevent_default();
                    })
                    .on_click(cx.listener(move |picker, _, _, cx| picker.select_category(ix, cx)))
                    .child(SharedString::new_static(category.icon))
            }))
    }
}

impl Focusable for EmojiPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for EmojiPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.search.focus_handle(cx).is_focused(window);
        let search = div()
            .flex_none()
            .p(px(8.0))
            .border_b_1()
            .border_color(theme::hairline())
            .child(
                div()
                    .h(px(32.0))
                    .pl(px(10.0))
                    .pr(px(6.0))
                    .rounded(px(theme::RADIUS_MD))
                    .bg(theme::well())
                    .border_1()
                    .border_color(if focused {
                        theme::primary()
                    } else {
                        theme::hairline()
                    })
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(Icon::Search.render(px(16.0), theme::text_3()))
                    .child(div().flex_1().min_w_0().child(self.search.clone())),
            );
        let categories = (!self.is_searching()).then(|| self.render_categories(cx));

        let cells: Vec<_> = self
            .on_screen()
            .filter_map(|ix| Some((ix, self.emoji(ix)?)))
            .map(|(ix, emoji)| self.render_cell(ix, emoji, cx))
            .collect();
        let height = row_top(self.len().div_ceil(COLUMNS)) + GRID_PAD_Y;
        let grid = div()
            .id("emoji-grid-area")
            .relative()
            .flex_1()
            .min_h_0()
            .on_hover(cx.listener(|picker, hovered: &bool, _, cx| {
                picker.grid_hovered = *hovered;
                cx.notify();
            }))
            .child(
                div()
                    .id("emoji-grid")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(height))
                            .child(
                                div()
                                    .absolute()
                                    .left(px(GRID_PAD_X + 2.0))
                                    .top(px(GRID_PAD_Y + 8.0))
                                    .text_size(px(theme::TEXT_XS))
                                    .line_height(px(14.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::text_muted())
                                    .child(self.heading().to_uppercase()),
                            )
                            .when(self.is_empty(), |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .top(px(GRID_PAD_Y + HEADING_HEIGHT + 16.0))
                                        .flex()
                                        .justify_center()
                                        .text_size(px(theme::TEXT_SM))
                                        .text_color(theme::text_muted())
                                        .child("No emoji found"),
                                )
                            })
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .font(emoji_font())
                                    .children(cells),
                            ),
                    ),
            )
            .child(
                Scrollbar::new("emoji-scrollbar", self.scroll.clone())
                    .parent_hovered(self.grid_hovered),
            );

        div()
            .key_context("EmojiPicker")
            .on_action(cx.listener(Self::on_up))
            .on_action(cx.listener(Self::on_down))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_pick))
            .on_action(cx.listener(Self::on_dismiss))
            .w(px(EMOJI_PICKER_WIDTH))
            .h(px(EMOJI_PICKER_HEIGHT))
            .flex()
            .flex_col()
            .child(search)
            .children(categories)
            .child(grid)
    }
}

/// Where a row begins below the top of the scrolled content.
fn row_top(row: usize) -> f32 {
    GRID_PAD_Y + HEADING_HEIGHT + row as f32 * CELL
}

/// The rows that a view of `view` high shows of `count` emoji, scrolled down by `scrolled`.
fn rows_on_screen(scrolled: f32, view: f32, count: usize) -> Range<usize> {
    let rows = count.div_ceil(COLUMNS);
    let above = |y: f32| (y - row_top(0)) / CELL;
    let start = above(scrolled).floor().max(0.0) as usize;
    let end = above(scrolled + view).ceil().max(0.0) as usize;
    start.min(rows)..end.min(rows)
}

#[cfg(test)]
mod tests;
