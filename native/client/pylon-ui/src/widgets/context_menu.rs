use std::rc::Rc;

use gpui::{
    Anchor, App, Bounds, Context, CursorStyle, DispatchPhase, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba,
    ScrollDelta, ScrollEvent, ScrollHandle, SharedString, Window, anchored, canvas, deferred, div,
    point, prelude::*, px,
};

use crate::emoji_text::emoji_text;
use crate::icons::Icon;
use crate::motion::{MENU, MENU_ABOVE, Moves, SUBMENU, appears};
use crate::theme;
use crate::widgets::{slider::SliderModel, tooltip::PylonTooltipExt};

/// One row inside a `ContextMenu`.
#[derive(Clone, Debug)]
pub enum MenuEntry {
    Item {
        id: String,
        label: String,
        icon: Option<Icon>,
        checked: Option<bool>,
        danger: bool,
        disabled: bool,
        shortcut: Option<String>,
    },
    Separator,
    /// The words over a group of items.
    Heading(String),
    Submenu {
        id: String,
        label: String,
        icon: Option<Icon>,
        disabled: bool,
        items: Vec<MenuEntry>,
    },
    Slider {
        id: String,
        label: String,
        model: SliderModel,
        unit: String,
    },
    /// An item whose icon has a colour of its own: see [`MenuEntry::icon_color`].
    Colored {
        color: Rgba,
        item: Box<MenuEntry>,
    },
    /// An item that is off, with the reason: see [`MenuEntry::off_because`].
    Off {
        why: String,
        item: Box<MenuEntry>,
    },
    /// An item with a fainter line under its words: see [`MenuEntry::noted`].
    Noted {
        note: String,
        item: Box<MenuEntry>,
    },
}

impl MenuEntry {
    pub fn item(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::Item {
            id: id.into(),
            label: label.into(),
            icon: None,
            checked: None,
            danger: false,
            disabled: false,
            shortcut: None,
        }
    }

    /// Gives the icon of an item a colour of its own, which it keeps under the pointer. A disabled item's
    /// is as faint as its words. Entries that are no items stay as they are.
    ///
    /// Call it last: what it returns is not a [`MenuEntry::Item`] but holds one.
    pub fn icon_color(self, color: Rgba) -> Self {
        match self {
            Self::Off { why, item } => Self::Off {
                why,
                item: Box::new(item.icon_color(color)),
            },
            Self::Item { .. } => Self::Colored {
                color,
                item: Box::new(self),
            },
            Self::Colored { item, .. } => Self::Colored { color, item },
            Self::Noted { note, item } => Self::Noted {
                note,
                item: Box::new(item.icon_color(color)),
            },
            other => other,
        }
    }

    /// Gives an item a fainter line under its words. Entries that are no items stay as they are.
    ///
    /// Call it last: what it returns is not a [`MenuEntry::Item`] but holds one.
    pub fn noted(self, note: impl Into<String>) -> Self {
        if !matches!(self.plain(), Self::Item { .. }) {
            return self;
        }
        Self::Noted {
            note: note.into(),
            item: Box::new(self),
        }
    }

    /// Turns an item or a submenu off for a reason, which it says as a tooltip. Without a reason, and
    /// for what is neither, nothing changes.
    ///
    /// Call it last: what it returns is not a [`MenuEntry::Item`] but holds one.
    pub fn off_because(mut self, why: Option<impl Into<String>>) -> Self {
        let Some(why) = why else {
            return self;
        };
        let mut inner = &mut self;
        while let Self::Colored { item, .. } | Self::Off { item, .. } | Self::Noted { item, .. } =
            inner
        {
            inner = item;
        }
        let (Self::Item { disabled, .. } | Self::Submenu { disabled, .. }) = inner else {
            return self;
        };
        *disabled = true;
        Self::Off {
            why: why.into(),
            item: Box::new(self),
        }
    }

    /// Why the item is off, where it says so.
    pub fn why_off(&self) -> Option<&str> {
        match self {
            Self::Off { why, .. } => Some(why),
            Self::Noted { item, .. } | Self::Colored { item, .. } => item.why_off(),
            _ => None,
        }
    }

    fn note(&self) -> Option<&str> {
        match self {
            Self::Noted { note, .. } => Some(note),
            Self::Off { item, .. } | Self::Colored { item, .. } => item.note(),
            _ => None,
        }
    }

    /// The entry itself, without the colour of its icon, its second line and the reason it is off.
    pub fn plain(&self) -> &Self {
        match self {
            Self::Colored { item, .. } | Self::Off { item, .. } | Self::Noted { item, .. } => {
                item.plain()
            }
            other => other,
        }
    }

    fn own_color(&self) -> Option<Rgba> {
        match self {
            Self::Colored { color, .. } => Some(*color),
            Self::Off { item, .. } | Self::Noted { item, .. } => item.own_color(),
            _ => None,
        }
    }

    pub fn is_focusable(&self) -> bool {
        match self.plain() {
            Self::Item { disabled, .. } | Self::Submenu { disabled, .. } => !disabled,
            Self::Separator
            | Self::Heading(_)
            | Self::Slider { .. }
            | Self::Colored { .. }
            | Self::Off { .. }
            | Self::Noted { .. } => false,
        }
    }
}

/// Plain-Rust model for an anchored context menu with one level of submenu, embedded slider
/// rows, subject lifetime tracking, and keyboard navigation skipping separators and disabled items.
#[derive(Clone, Debug, Default)]
pub struct ContextMenuModel {
    pub open: bool,
    pub subject_id: Option<String>,
    pub entries: Vec<MenuEntry>,
    pub highlighted: Option<usize>,
    pub open_submenu: Option<usize>,
    pub submenu_highlighted: Option<usize>,
}

impl ContextMenuModel {
    pub fn new(entries: Vec<MenuEntry>) -> Self {
        Self {
            open: false,
            subject_id: None,
            entries,
            highlighted: None,
            open_submenu: None,
            submenu_highlighted: None,
        }
    }

    pub fn open(&mut self, subject_id: Option<String>, entries: Vec<MenuEntry>) {
        self.entries = entries;
        self.subject_id = subject_id;
        self.open = true;
        self.open_submenu = None;
        self.submenu_highlighted = None;
        self.highlighted = first_focusable(&self.entries);
    }

    pub fn dismiss(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.open_submenu = None;
        self.submenu_highlighted = None;
        self.highlighted = None;
        true
    }

    /// Closes the menu if its subject is no longer present (for instance, a member left).
    pub fn sync_subject_exists(&mut self, exists: bool) -> bool {
        if self.open && self.subject_id.is_some() && !exists {
            return self.dismiss();
        }
        false
    }

    fn active_submenu_items(&self) -> Option<&[MenuEntry]> {
        let idx = self.open_submenu?;
        match self.entries.get(idx)? {
            MenuEntry::Submenu { items, .. } => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn move_next(&mut self) -> bool {
        if let Some(sub_items) = self.active_submenu_items() {
            let next = next_focusable(sub_items, self.submenu_highlighted);
            let changed = self.submenu_highlighted != next;
            self.submenu_highlighted = next;
            return changed;
        }
        let next = next_focusable(&self.entries, self.highlighted);
        let changed = self.highlighted != next;
        self.highlighted = next;
        changed
    }

    pub fn move_prev(&mut self) -> bool {
        if let Some(sub_items) = self.active_submenu_items() {
            let prev = prev_focusable(sub_items, self.submenu_highlighted);
            let changed = self.submenu_highlighted != prev;
            self.submenu_highlighted = prev;
            return changed;
        }
        let prev = prev_focusable(&self.entries, self.highlighted);
        let changed = self.highlighted != prev;
        self.highlighted = prev;
        changed
    }

    pub fn move_home(&mut self) -> bool {
        if let Some(sub_items) = self.active_submenu_items() {
            let first = first_focusable(sub_items);
            let changed = self.submenu_highlighted != first;
            self.submenu_highlighted = first;
            return changed;
        }
        let first = first_focusable(&self.entries);
        let changed = self.highlighted != first;
        self.highlighted = first;
        changed
    }

    pub fn move_end(&mut self) -> bool {
        if let Some(sub_items) = self.active_submenu_items() {
            let last = last_focusable(sub_items);
            let changed = self.submenu_highlighted != last;
            self.submenu_highlighted = last;
            return changed;
        }
        let last = last_focusable(&self.entries);
        let changed = self.highlighted != last;
        self.highlighted = last;
        changed
    }

    pub fn open_current_submenu(&mut self) -> bool {
        let Some(idx) = self.highlighted else {
            return false;
        };
        if let Some(MenuEntry::Submenu {
            disabled: false,
            items,
            ..
        }) = self.entries.get(idx)
        {
            self.open_submenu = Some(idx);
            self.submenu_highlighted = first_focusable(items);
            return true;
        }
        false
    }

    pub fn close_submenu(&mut self) -> bool {
        if self.open_submenu.take().is_some() {
            self.submenu_highlighted = None;
            true
        } else {
            false
        }
    }

    /// Activates the currently highlighted item or opens a highlighted submenu.
    /// Returns the chosen item's ID when an action fires (and closes the menu).
    pub fn activate(&mut self) -> Option<String> {
        if let Some(sub_idx) = self.submenu_highlighted
            && let Some(sub_items) = self.active_submenu_items()
            && let Some(MenuEntry::Item {
                id,
                disabled: false,
                ..
            }) = sub_items.get(sub_idx).map(MenuEntry::plain)
        {
            let chosen = id.clone();
            self.dismiss();
            return Some(chosen);
        }

        let idx = self.highlighted?;
        match self.entries.get(idx)?.plain() {
            MenuEntry::Item {
                id,
                disabled: false,
                ..
            } => {
                let chosen = id.clone();
                self.dismiss();
                Some(chosen)
            }
            MenuEntry::Submenu {
                disabled: false, ..
            } => {
                self.open_current_submenu();
                None
            }
            _ => None,
        }
    }

    pub fn slider_mut(&mut self, id: &str) -> Option<&mut SliderModel> {
        self.entries.iter_mut().find_map(|entry| match entry {
            MenuEntry::Slider { id: eid, model, .. } if eid == id => Some(model),
            _ => None,
        })
    }
}

fn first_focusable(entries: &[MenuEntry]) -> Option<usize> {
    entries.iter().position(MenuEntry::is_focusable)
}

fn last_focusable(entries: &[MenuEntry]) -> Option<usize> {
    entries.iter().rposition(MenuEntry::is_focusable)
}

fn next_focusable(entries: &[MenuEntry], current: Option<usize>) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let len = entries.len();
    let start = current.map_or(0, |i| (i + 1) % len);
    for step in 0..len {
        let ix = (start + step) % len;
        if entries[ix].is_focusable() {
            return Some(ix);
        }
    }
    None
}

fn prev_focusable(entries: &[MenuEntry], current: Option<usize>) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let len = entries.len();
    let start = current.map_or(len - 1, |i| (i + len - 1) % len);
    for step in 0..len {
        let ix = (start + len - step) % len;
        if entries[ix].is_focusable() {
            return Some(ix);
        }
    }
    None
}

// The row of a slider: a button, the track and the value, side by side inside the menu.
const SLIDER_ROW_PADDING: f32 = 6.0;
const SLIDER_GAP: f32 = 6.0;
const SLIDER_MUTE_SIZE: f32 = 28.0;
const SLIDER_READOUT_WIDTH: f32 = 38.0;
/// What the menu has inside its frame of one pixel and its padding, less the rest of the row.
const SLIDER_TRACK_WIDTH: f32 = theme::MENU_WIDTH
    - 2.0
    - 2.0 * theme::MENU_PADDING
    - 2.0 * SLIDER_ROW_PADDING
    - SLIDER_MUTE_SIZE
    - 2.0 * SLIDER_GAP
    - SLIDER_READOUT_WIDTH;

/// The most a submenu takes: a longer one scrolls.
const SUBMENU_HEIGHT: f32 = 420.0;

fn separator() -> impl IntoElement {
    div()
        .w_full()
        .flex_none()
        .h(px(1.0))
        .my(px(4.0))
        .bg(theme::hairline())
}

fn heading(words: &str) -> impl IntoElement {
    div()
        .w_full()
        .flex_none()
        .px(px(8.0))
        .pt(px(6.0))
        .pb(px(2.0))
        .text_size(px(theme::TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_3())
        .child(words.to_uppercase())
}

struct ItemRowSpec<'a> {
    ix: usize,
    id: &'a str,
    label: &'a str,
    note: Option<&'a str>,
    icon: Option<Icon>,
    icon_color: Option<Rgba>,
    checked: Option<bool>,
    danger: bool,
    disabled: bool,
    why_off: Option<&'a str>,
    shortcut: Option<&'a str>,
    highlighted: bool,
    is_submenu_item: bool,
}

/// Anchor placement for a context menu.
#[derive(Clone, Copy, Debug)]
pub enum MenuAnchor {
    Point(Point<Pixels>),
    Target(Bounds<Pixels>),
}

type ActionCallback = Rc<dyn Fn(&str, &mut Window, &mut App)>;
type SliderCallback = Rc<dyn Fn(&str, f32, bool, &mut Window, &mut App)>;
type DismissCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Floating context menu widget with edge flipping, 1-level submenu, embedded slider rows,
/// outside-click swallowing, and Escape focus restoration.
pub struct ContextMenu {
    pub focus_handle: FocusHandle,
    pub model: ContextMenuModel,
    anchor: MenuAnchor,
    /// It opens above its target and not below.
    above: bool,
    return_focus: Option<FocusHandle>,
    submenu_row_bounds: Option<(usize, Bounds<Pixels>)>,
    submenu_scroll: ScrollHandle,
    dragging_slider: Option<(String, Bounds<Pixels>)>,
    /// How often it was opened: it may be opened anew without a frame between.
    runs: u64,
    on_action: Option<ActionCallback>,
    on_slider: Option<SliderCallback>,
    on_dismiss: Option<DismissCallback>,
}

impl ContextMenu {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            model: ContextMenuModel::default(),
            anchor: MenuAnchor::Point(point(px(0.0), px(0.0))),
            above: false,
            return_focus: None,
            submenu_row_bounds: None,
            submenu_scroll: ScrollHandle::new(),
            dragging_slider: None,
            runs: 0,
            on_action: None,
            on_slider: None,
            on_dismiss: None,
        }
    }

    pub fn on_action(mut self, cb: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_action = Some(Rc::new(cb));
        self
    }

    /// Invoked as `cb(slider_id, value, committed, window, cx)` when an embedded slider changes.
    pub fn on_slider(
        mut self,
        cb: impl Fn(&str, f32, bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_slider = Some(Rc::new(cb));
        self
    }

    pub fn on_dismiss(mut self, cb: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_dismiss = Some(Rc::new(cb));
        self
    }

    pub fn is_open(&self) -> bool {
        self.model.open
    }

    pub fn open_at(
        &mut self,
        anchor: MenuAnchor,
        subject_id: Option<String>,
        entries: Vec<MenuEntry>,
        return_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.anchor = anchor;
        self.above = false;
        self.return_focus = return_focus;
        self.submenu_row_bounds = None;
        self.submenu_scroll = ScrollHandle::new();
        self.dragging_slider = None;
        self.runs += 1;
        self.model.open(subject_id, entries);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Opens above `target`, with their left edges in line and as much between them as below one, however
    /// high the menu is. Without room there it opens below.
    pub fn open_above(
        &mut self,
        target: Bounds<Pixels>,
        subject_id: Option<String>,
        entries: Vec<MenuEntry>,
        return_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let anchor = MenuAnchor::Target(target);
        self.open_at(anchor, subject_id, entries, return_focus, window, cx);
        self.above = true;
    }

    pub fn dismiss(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.model.dismiss() {
            return false;
        }
        self.dragging_slider = None;
        if restore_focus && let Some(ref fh) = self.return_focus {
            window.focus(fh, cx);
        }
        if let Some(cb) = &self.on_dismiss {
            let cb = cb.clone();
            cb(window, cx);
        }
        cx.notify();
        true
    }

    pub fn sync_subject_exists(
        &mut self,
        exists: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.model.sync_subject_exists(exists) {
            self.dragging_slider = None;
            if let Some(cb) = &self.on_dismiss {
                let cb = cb.clone();
                cb(window, cx);
            }
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Scrolls a long submenu to what the keyboard is on.
    fn show_highlighted(&self) {
        let items = self.model.active_submenu_items().map_or(0, <[_]>::len);
        match self.model.submenu_highlighted {
            // With the padding under it.
            Some(ix) if ix + 1 == items => self.submenu_scroll.scroll_to_bottom(),
            Some(ix) => self.submenu_scroll.scroll_to_item(ix),
            None => {}
        }
    }

    fn fire_action(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_action {
            let cb = cb.clone();
            cb(id, window, cx);
        }
    }

    fn fire_slider(
        &self,
        id: &str,
        value: f32,
        committed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(cb) = &self.on_slider {
            let cb = cb.clone();
            cb(id, value, committed, window, cx);
        }
    }

    fn render_item_row(&self, spec: ItemRowSpec<'_>, cx: &mut Context<Self>) -> impl IntoElement {
        let ItemRowSpec {
            ix,
            id,
            label,
            note,
            icon: ic,
            icon_color,
            checked,
            danger,
            disabled,
            why_off,
            shortcut,
            highlighted,
            is_submenu_item,
        } = spec;
        let fg = if disabled {
            theme::text_muted()
        } else if danger {
            theme::danger()
        } else if highlighted {
            theme::text()
        } else {
            theme::text_2()
        };
        let bg = if highlighted && !disabled {
            if danger {
                theme::danger_tint()
            } else {
                theme::row_hover()
            }
        } else {
            gpui::rgba(0x00000000)
        };

        let icon_fg = icon_color.filter(|_| !disabled).unwrap_or(fg);

        let id_owned = id.to_string();
        let (drawn, ticked) = (id_owned.clone(), id_owned.clone());
        let mut row = div()
            .id((
                if is_submenu_item {
                    "pylon-submenu-item"
                } else {
                    "pylon-menu-item"
                },
                ix,
            ))
            .debug_selector(move || drawn)
            .flex_none()
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(bg)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .cursor(if disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            })
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .children(ic.map(|icon| icon.render(px(theme::MENU_ICON_SIZE), icon_fg)))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(theme::MENU_TEXT_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .map(|words| match note {
                                None => words.child(emoji_text(label.to_string())),
                                Some(note) => words
                                    .child(div().truncate().child(emoji_text(label.to_string())))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(theme::TEXT_XS))
                                            .font_weight(FontWeight::NORMAL)
                                            .text_color(theme::text_3())
                                            .child(emoji_text(note.to_string())),
                                    ),
                            }),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .children(shortcut.map(|sc| {
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_3())
                            .child(SharedString::from(sc.to_string()))
                    }))
                    .children(checked.filter(|c| *c).map(|_| {
                        div()
                            .debug_selector(move || format!("{ticked}-ticked"))
                            .child(Icon::Check.render(px(14.0), theme::primary()))
                    })),
            )
            .when_some(why_off.filter(|_| disabled), |el, why| {
                el.pylon_tooltip(why.to_owned())
            });

        if !disabled {
            row = row
                .on_hover(cx.listener(move |this, hovered, _, cx| {
                    if *hovered {
                        if is_submenu_item {
                            this.model.submenu_highlighted = Some(ix);
                        } else {
                            this.model.highlighted = Some(ix);
                            this.model.open_submenu = None;
                            this.model.submenu_highlighted = None;
                        }
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.model.dismiss();
                        if let Some(ref fh) = this.return_focus {
                            window.focus(fh, cx);
                        }
                        this.fire_action(&id_owned, window, cx);
                        cx.notify();
                    }),
                );
        }
        row
    }
}

impl Focusable for ContextMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ContextMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.model.open {
            return div().into_any_element();
        }

        let entity = cx.entity();

        let entries = self.model.entries.clone();
        let highlighted = self.model.highlighted;
        let open_submenu = self.model.open_submenu;
        let submenu_highlighted = self.model.submenu_highlighted;

        let mut rows = Vec::with_capacity(entries.len());
        for (ix, entry) in entries.iter().enumerate() {
            match entry.plain() {
                // An item holds no other.
                MenuEntry::Colored { .. } | MenuEntry::Off { .. } | MenuEntry::Noted { .. } => {}
                MenuEntry::Separator => rows.push(separator().into_any_element()),
                MenuEntry::Heading(words) => rows.push(heading(words).into_any_element()),
                MenuEntry::Item {
                    id,
                    label,
                    icon,
                    checked,
                    danger,
                    disabled,
                    shortcut,
                } => {
                    rows.push(
                        self.render_item_row(
                            ItemRowSpec {
                                ix,
                                id,
                                label,
                                note: entry.note(),
                                icon: *icon,
                                icon_color: entry.own_color(),
                                checked: *checked,
                                danger: *danger,
                                disabled: *disabled,
                                why_off: entry.why_off(),
                                shortcut: shortcut.as_deref(),
                                highlighted: highlighted == Some(ix),
                                is_submenu_item: false,
                            },
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                MenuEntry::Submenu {
                    id,
                    label,
                    icon,
                    disabled,
                    ..
                } => {
                    let drawn = id.clone();
                    let is_hl = highlighted == Some(ix) || open_submenu == Some(ix);
                    let fg = if *disabled {
                        theme::text_muted()
                    } else if is_hl {
                        theme::text()
                    } else {
                        theme::text_2()
                    };
                    let row_entity = entity.clone();
                    let is_open_sub = open_submenu == Some(ix);
                    let measure = is_open_sub.then(|| {
                        canvas(
                            move |bounds, _window, cx| {
                                let next = (ix, bounds);
                                let was = row_entity
                                    .update(cx, |this, _| this.submenu_row_bounds.replace(next));
                                // The list is laid beside the row, so it waits for the next frame.
                                if was != Some(next) {
                                    let menu = row_entity.clone();
                                    cx.defer(move |cx| menu.update(cx, |_, cx| cx.notify()));
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full()
                    });

                    let mut row = div()
                        .id(("pylon-menu-sub", ix))
                        .debug_selector(move || drawn)
                        .relative()
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(if is_hl && !disabled {
                            theme::row_hover()
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .cursor(if *disabled {
                            CursorStyle::Arrow
                        } else {
                            CursorStyle::PointingHand
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .children(icon.map(|ic| ic.render(px(theme::MENU_ICON_SIZE), fg)))
                                .child(
                                    div()
                                        .text_size(px(theme::MENU_TEXT_SIZE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(emoji_text(label.clone())),
                                ),
                        )
                        .child(Icon::ChevronRight.render(
                            px(14.0),
                            if *disabled {
                                theme::text_muted()
                            } else {
                                theme::text_2()
                            },
                        ))
                        .children(measure)
                        .when_some(entry.why_off().filter(|_| *disabled), |el, why| {
                            el.pylon_tooltip(why.to_owned())
                        });

                    if !disabled {
                        row = row
                            .on_hover(cx.listener(move |this, hovered, _, cx| {
                                if *hovered {
                                    this.model.highlighted = Some(ix);
                                    this.model.open_current_submenu();
                                    cx.notify();
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.model.highlighted = Some(ix);
                                    this.model.open_current_submenu();
                                    cx.notify();
                                }),
                            );
                    }
                    rows.push(row.into_any_element());
                }
                MenuEntry::Slider {
                    id,
                    label: _,
                    model,
                    unit,
                } => {
                    let slider_id = id.clone();
                    let slider_id_wheel = id.clone();
                    let slider_id_mute = id.clone();
                    let frac = model.fraction();
                    let tick_frac = model.tick.map(|t| model.fraction_for(t));
                    let muted = model.is_at_min();
                    let track_w = SLIDER_TRACK_WIDTH;
                    let fill_w = (track_w * frac).clamp(0.0, track_w);
                    let thumb_x = (fill_w - 6.0).clamp(0.0, track_w - 12.0);
                    let readout = format!("{}{}", model.value.round() as i32, unit);
                    let bounds_slot = Rc::new(std::cell::Cell::new(Bounds::default()));
                    let bounds_write = bounds_slot.clone();
                    let bounds_read = bounds_slot.clone();

                    let track = div()
                        .id(("pylon-menu-slider-track", ix))
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "context-menu-slider-track".into())
                        .h(px(20.0))
                        .cursor(CursorStyle::PointingHand)
                        .child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .right(px(0.0))
                                .top(px(8.0))
                                .h(px(4.0))
                                .rounded_full()
                                .bg(theme::surface()),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .top(px(8.0))
                                .w(px(fill_w))
                                .h(px(4.0))
                                .rounded_full()
                                .bg(theme::primary()),
                        )
                        .children(tick_frac.map(|tf| {
                            div()
                                .absolute()
                                .left(px((track_w * tf - 1.0).clamp(0.0, track_w - 2.0)))
                                .top(px(5.0))
                                .w(px(2.0))
                                .h(px(10.0))
                                .rounded_full()
                                .bg(theme::text_3())
                        }))
                        .child(
                            div()
                                .absolute()
                                .left(px(thumb_x))
                                .top(px(4.0))
                                .size(px(12.0))
                                .rounded_full()
                                .bg(theme::primary())
                                .shadow(theme::shadow_1()),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    bounds_write.set(bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                let b = bounds_read.get();
                                if e.click_count >= 2 {
                                    if let Some(sm) = this.model.slider_mut(&slider_id)
                                        && sm.reset_to_default()
                                    {
                                        let v = sm.value;
                                        this.fire_slider(&slider_id, v, true, window, cx);
                                        cx.notify();
                                    }
                                    return;
                                }
                                this.dragging_slider = Some((slider_id.clone(), b));
                                let w = f32::from(b.size.width).max(1.0);
                                let f = ((f32::from(e.position.x) - f32::from(b.origin.x)) / w)
                                    .clamp(0.0, 1.0);
                                if let Some(sm) = this.model.slider_mut(&slider_id)
                                    && sm.set_from_fraction(f)
                                {
                                    let v = sm.value;
                                    this.fire_slider(&slider_id, v, false, window, cx);
                                }
                                cx.notify();
                            }),
                        )
                        .on_scroll(cx.listener(move |this, e: &ScrollEvent, window, cx| {
                            cx.stop_propagation();
                            let dy = match e.delta {
                                ScrollDelta::Lines(pt) => pt.y,
                                ScrollDelta::Pixels(pt) => f32::from(pt.y) / 24.0,
                            };
                            let notches = if dy > 0.0 {
                                dy.ceil() as i32
                            } else if dy < 0.0 {
                                dy.floor() as i32
                            } else {
                                0
                            };
                            if let Some(sm) = this.model.slider_mut(&slider_id_wheel)
                                && sm.wheel_steps(notches)
                            {
                                let v = sm.value;
                                this.fire_slider(&slider_id_wheel, v, true, window, cx);
                                cx.notify();
                            }
                        }));

                    let row = div()
                        .w_full()
                        .px(px(SLIDER_ROW_PADDING))
                        .py(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(SLIDER_GAP))
                        .child(
                            div()
                                .id(("pylon-menu-slider-mute", ix))
                                .size(px(SLIDER_MUTE_SIZE))
                                .flex_none()
                                .rounded(px(theme::RADIUS_SM))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor(CursorStyle::PointingHand)
                                .hover(|s| s.bg(theme::row_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(sm) = this.model.slider_mut(&slider_id_mute) {
                                            let target =
                                                if sm.is_at_min() { sm.reset } else { sm.min };
                                            if sm.set_value(target) {
                                                let v = sm.value;
                                                this.fire_slider(
                                                    &slider_id_mute,
                                                    v,
                                                    true,
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            }
                                        }
                                    }),
                                )
                                .child(if muted { Icon::VolumeOff } else { Icon::Volume }.render(
                                    px(16.0),
                                    if muted {
                                        theme::danger()
                                    } else {
                                        theme::text_2()
                                    },
                                )),
                        )
                        .child(track)
                        .child(
                            div()
                                .debug_selector(|| "context-menu-slider-readout".into())
                                .w(px(SLIDER_READOUT_WIDTH))
                                .flex_none()
                                .text_right()
                                .text_size(px(theme::TEXT_XS))
                                .font_weight(FontWeight::MEDIUM)
                                .font_features(theme::tabular_nums())
                                .text_color(theme::text_2())
                                .child(SharedString::from(readout)),
                        );

                    rows.push(row.into_any_element());
                }
            }
        }

        let drag_capture = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                // Always there, not only while dragging: a move and the release may come before
                // the frame after the press, and would find nobody.
                let move_entity = entity.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && move_entity.read(cx).dragging_slider.is_some()
                    {
                        move_entity.update(cx, |this, cx| {
                            let Some((sid, bounds)) = this.dragging_slider.clone() else {
                                return;
                            };
                            let w = f32::from(bounds.size.width).max(1.0);
                            let f = ((f32::from(e.position.x) - f32::from(bounds.origin.x)) / w)
                                .clamp(0.0, 1.0);
                            if let Some(sm) = this.model.slider_mut(&sid)
                                && sm.set_from_fraction(f)
                            {
                                let v = sm.value;
                                this.fire_slider(&sid, v, false, window, cx);
                                cx.notify();
                            }
                        });
                    }
                });
                window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && e.button == MouseButton::Left
                        && entity.read(cx).dragging_slider.is_some()
                    {
                        entity.update(cx, |this, cx| {
                            let Some((sid, _)) = this.dragging_slider.take() else {
                                return;
                            };
                            if let Some(sm) = this.model.slider_mut(&sid) {
                                let v = sm.value;
                                this.fire_slider(&sid, v, true, window, cx);
                            }
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let menu_box = div()
            .id(("pylon-context-menu", cx.entity_id().as_u64()))
            .debug_selector(|| "context-menu".into())
            .track_focus(&self.focus_handle)
            .w(px(theme::MENU_WIDTH))
            .p(px(theme::MENU_PADDING))
            .rounded(px(theme::MENU_RADIUS))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border_light())
            .shadow(theme::floating_shadows())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        if !this.model.close_submenu() {
                            this.dismiss(true, window, cx);
                        } else {
                            cx.notify();
                        }
                    }
                    "down" => {
                        cx.stop_propagation();
                        this.model.move_next();
                        this.show_highlighted();
                        cx.notify();
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.model.move_prev();
                        this.show_highlighted();
                        cx.notify();
                    }
                    "home" => {
                        cx.stop_propagation();
                        this.model.move_home();
                        this.show_highlighted();
                        cx.notify();
                    }
                    "end" => {
                        cx.stop_propagation();
                        this.model.move_end();
                        this.show_highlighted();
                        cx.notify();
                    }
                    "right" => {
                        cx.stop_propagation();
                        if this.model.open_current_submenu() {
                            cx.notify();
                        }
                    }
                    "left" => {
                        cx.stop_propagation();
                        if this.model.close_submenu() {
                            cx.notify();
                        }
                    }
                    "enter" | "space" | " " => {
                        cx.stop_propagation();
                        if let Some(chosen) = this.model.activate() {
                            if let Some(ref fh) = this.return_focus {
                                window.focus(fh, cx);
                            }
                            this.fire_action(&chosen, window, cx);
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .children(rows)
            .child(drag_capture);
        let enters = if self.above { MENU_ABOVE } else { MENU };
        let menu_box = appears(menu_box, "menu-appears", enters, Moves::Overlays);
        let menu_box = menu_box.run(self.runs);

        let anchored_menu = match self.anchor {
            MenuAnchor::Point(pt) => anchored()
                .anchor(Anchor::TopLeft)
                .position(pt)
                .snap_to_window_with_margin(px(8.0))
                .child(menu_box),
            MenuAnchor::Target(bounds) if self.above => anchored()
                .anchor(Anchor::BottomLeft)
                .attach(bounds, Anchor::TopLeft)
                .offset(point(px(0.0), px(-4.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(menu_box),
            MenuAnchor::Target(bounds) => anchored()
                .anchor(Anchor::TopLeft)
                .attach(bounds, Anchor::BottomLeft)
                .offset(point(px(0.0), px(4.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(menu_box),
        };

        let submenu_layer = open_submenu.and_then(|sub_ix| {
            let MenuEntry::Submenu { items, .. } = entries.get(sub_ix)? else {
                return None;
            };
            let target = self
                .submenu_row_bounds
                .and_then(|(measured_ix, bounds)| (measured_ix == sub_ix).then_some(bounds))?;
            let sub_id = cx.entity_id().as_u64();
            let sub_rows: Vec<_> = items
                .iter()
                .enumerate()
                .map(|(ix, entry)| match entry.plain() {
                    MenuEntry::Separator => separator().into_any_element(),
                    MenuEntry::Heading(words) => heading(words).into_any_element(),
                    MenuEntry::Item {
                        id,
                        label,
                        icon,
                        checked,
                        danger,
                        disabled,
                        shortcut,
                    } => self
                        .render_item_row(
                            ItemRowSpec {
                                ix,
                                id,
                                label,
                                note: entry.note(),
                                icon: *icon,
                                icon_color: entry.own_color(),
                                checked: *checked,
                                danger: *danger,
                                disabled: *disabled,
                                why_off: entry.why_off(),
                                shortcut: shortcut.as_deref(),
                                highlighted: submenu_highlighted == Some(ix),
                                is_submenu_item: true,
                            },
                            cx,
                        )
                        .into_any_element(),
                    _ => div().into_any_element(),
                })
                .collect();

            let panel = div()
                .id(("pylon-context-submenu", sub_id))
                .debug_selector(|| "context-submenu".into())
                .w(px(theme::MENU_WIDTH))
                .max_h(px(SUBMENU_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&self.submenu_scroll)
                .p(px(theme::MENU_PADDING))
                .rounded(px(theme::MENU_RADIUS))
                .bg(theme::canvas())
                .border_1()
                .border_color(theme::border_light())
                .shadow(theme::floating_shadows())
                .occlude()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .children(sub_rows);
            let panel = appears(panel, "submenu-appears", SUBMENU, Moves::Overlays);
            let panel = panel.run(sub_ix as u64);

            Some(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .attach(target, Anchor::TopRight)
                    .offset(point(px(4.0), px(-4.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(panel),
            )
        });

        // Transparent full-window backdrop swallows outside presses so clicking outside closes the
        // menu without activating anything behind it.
        let backdrop = div()
            .id(("pylon-menu-backdrop", cx.entity_id().as_u64()))
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.dismiss(true, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.dismiss(true, window, cx);
                }),
            )
            .child(anchored_menu)
            .children(submenu_layer);

        deferred(backdrop).with_priority(30).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn sample_entries() -> Vec<MenuEntry> {
        vec![
            MenuEntry::Slider {
                id: "vol".into(),
                label: "User volume".into(),
                model: SliderModel::new(0.0, 200.0, 1.0, 100.0, 100.0).with_tick(100.0),
                unit: "%".into(),
            },
            MenuEntry::Separator,
            MenuEntry::item("call", "Call"),
            MenuEntry::Item {
                id: "disabled".into(),
                label: "Disabled".into(),
                icon: None,
                checked: None,
                danger: false,
                disabled: true,
                shortcut: None,
            },
            MenuEntry::Separator,
            MenuEntry::Submenu {
                id: "quality".into(),
                label: "Stream settings".into(),
                icon: Some(Icon::AdjustmentsHorizontal),
                disabled: false,
                items: vec![
                    MenuEntry::item("fps-30", "30 fps"),
                    MenuEntry::Separator,
                    MenuEntry::item("fps-60", "60 fps"),
                ],
            },
        ]
    }

    #[test]
    fn keyboard_navigation_skips_separators_sliders_and_disabled_items() {
        let mut m = ContextMenuModel::default();
        m.open(Some("user-1".into()), sample_entries());
        assert_eq!(m.highlighted, Some(2)); // "call"

        assert!(m.move_next());
        assert_eq!(m.highlighted, Some(5)); // submenu, skipping disabled + separator

        assert!(m.open_current_submenu());
        assert_eq!(m.submenu_highlighted, Some(0)); // "fps-30"
        assert!(m.move_next());
        assert_eq!(m.submenu_highlighted, Some(2)); // "fps-60", skipping separator
        assert_eq!(m.activate().as_deref(), Some("fps-60"));
        assert!(!m.open);
    }

    #[test]
    fn menu_closes_when_subject_disappears() {
        let mut m = ContextMenuModel::default();
        m.open(Some("peer-9".into()), sample_entries());
        assert!(!m.sync_subject_exists(true));
        assert!(m.open);
        assert!(m.sync_subject_exists(false));
        assert!(!m.open);
    }

    #[gpui::test]
    fn gpui_context_menu_keyboard_nav_and_escape_restores_focus(cx: &mut gpui::TestAppContext) {
        let actions = Rc::new(RefCell::new(Vec::<String>::new()));
        let actions_cb = actions.clone();
        let owner_focus = cx.update(|cx| cx.focus_handle());

        let (menu, cx) = cx.add_window_view(|_window, cx| {
            ContextMenu::new(cx).on_action(move |id, _, _| {
                actions_cb.borrow_mut().push(id.to_string());
            })
        });

        // Open, navigate into submenu, press Enter to fire "fps-60".
        cx.update(|window, cx| {
            menu.update(cx, |m, cx| {
                m.open_at(
                    MenuAnchor::Point(point(px(20.0), px(20.0))),
                    None,
                    sample_entries(),
                    Some(owner_focus.clone()),
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("down right down enter");
        assert!(!menu.read_with(cx, |m, _| m.is_open()));
        assert_eq!(actions.borrow().as_slice(), &["fps-60".to_string()]);

        // Reopen and hit Escape -> closes without firing and restores owner focus.
        cx.update(|window, cx| {
            menu.update(cx, |m, cx| {
                m.open_at(
                    MenuAnchor::Point(point(px(20.0), px(20.0))),
                    None,
                    sample_entries(),
                    Some(owner_focus.clone()),
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(!menu.read_with(cx, |m, _| m.is_open()));
        assert_eq!(actions.borrow().len(), 1);
    }

    #[gpui::test]
    fn a_menu_opened_above_ends_over_its_target_however_many_items_it_has(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::size;
        let (menu, cx) = cx.add_window_view(|_, cx| ContextMenu::new(cx));
        cx.simulate_resize(size(px(1000.0), px(800.0)));
        let target = |top: f32| Bounds::new(point(px(300.0), px(top)), size(px(40.0), px(30.0)));
        let mut open = |target: Bounds<Pixels>, count: usize, above: bool| {
            let entries: Vec<_> = (0..count)
                .map(|i| MenuEntry::item(i.to_string(), "An item"))
                .collect();
            cx.update(|window, cx| {
                menu.update(cx, |menu, cx| {
                    if above {
                        menu.open_above(target, None, entries, None, window, cx);
                    } else {
                        menu.open_at(MenuAnchor::Target(target), None, entries, None, window, cx);
                    }
                });
            });
            cx.run_until_parked();
            cx.debug_bounds("context-menu").expect("it is drawn")
        };
        let low = target(740.0);
        for count in [1, 9] {
            let menu = open(low, count, true);
            // The menu itself stands on a whole pixel.
            let between = low.top() - menu.bottom();
            assert!((between - px(4.0)).abs() <= px(0.5), "{between:?}");
            assert_eq!(menu.left(), low.left());
        }
        // Without room above it opens below, and the next menu is not above for this one.
        let high = target(20.0);
        assert_eq!(open(high, 9, true).top(), high.bottom() + px(4.0));
        let middle = target(300.0);
        assert_eq!(open(middle, 9, false).top(), middle.bottom() + px(4.0));
    }

    #[test]
    fn an_item_that_is_off_for_a_reason_keeps_it_and_cannot_be_chosen() {
        let red = theme::danger();
        let off = MenuEntry::item("one", "One").off_because(Some("Not now"));
        assert_eq!(off.why_off(), Some("Not now"));
        assert!(matches!(
            off.plain(),
            MenuEntry::Item { disabled: true, .. }
        ));
        for both in [
            off.clone().icon_color(red),
            (MenuEntry::item("one", "One").icon_color(red)).off_because(Some("Not now")),
        ] {
            assert_eq!(both.why_off(), Some("Not now"));
            assert_eq!(both.own_color(), Some(red));
            assert!(matches!(
                both.plain(),
                MenuEntry::Item { disabled: true, .. }
            ));
        }
        let mut menu = ContextMenuModel::default();
        menu.open(None, vec![off, MenuEntry::item("two", "Two")]);
        assert_eq!(menu.activate().as_deref(), Some("two"));

        let on = MenuEntry::item("one", "One").off_because(None::<String>);
        assert!(on.is_focusable() && on.why_off().is_none());
        let line = MenuEntry::Separator.off_because(Some("Not now"));
        assert!(line.why_off().is_none());
    }

    #[gpui::test]
    fn an_item_that_is_off_says_why_under_the_pointer_and_one_that_is_on_says_nothing(
        cx: &mut gpui::TestAppContext,
    ) {
        let (menu, cx) = cx.add_window_view(|_, cx| ContextMenu::new(cx));
        cx.update(|window, cx| {
            menu.update(cx, |menu, cx| {
                let entries = vec![
                    MenuEntry::item("off", "Off").off_because(Some("Not now")),
                    MenuEntry::item("on", "On"),
                ];
                let at = MenuAnchor::Point(point(px(40.0), px(40.0)));
                menu.open_at(at, None, entries, None, window, cx);
            });
        });
        cx.run_until_parked();
        for (item, says) in [("off", true), ("on", false)] {
            let at = cx.debug_bounds(item).expect("the item").center();
            cx.simulate_mouse_move(at, None, Default::default());
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("tooltip").is_some(), says, "{item}");
        }
    }

    #[test]
    fn an_item_whose_icon_has_a_colour_is_chosen_as_any_other() {
        let red = theme::danger();
        let colored = |id: &str| MenuEntry::item(id, id).icon_color(red);
        let mut disabled = MenuEntry::item("no", "No");
        if let MenuEntry::Item { disabled, .. } = &mut disabled {
            *disabled = true;
        }
        let mut menu = ContextMenuModel::default();
        let submenu = MenuEntry::Submenu {
            id: "more".into(),
            label: "More".into(),
            icon: None,
            disabled: false,
            items: vec![colored("inner")],
        };
        let entries = vec![disabled.icon_color(red), colored("one"), submenu];
        menu.open(None, entries.clone());
        assert_eq!(menu.highlighted, Some(1));
        assert_eq!(menu.activate().as_deref(), Some("one"));
        menu.open(None, entries);
        assert!(menu.move_next() && menu.open_current_submenu());
        assert_eq!(menu.activate().as_deref(), Some("inner"));

        assert_eq!(colored("one").own_color(), Some(red));
        let again = colored("one").icon_color(theme::success());
        assert_eq!(again.own_color(), Some(theme::success()));
        assert!(matches!(again.plain(), MenuEntry::Item { id, .. } if id == "one"));
        assert_eq!(MenuEntry::Separator.icon_color(red).own_color(), None);
    }

    fn list(items: Vec<MenuEntry>) -> MenuEntry {
        MenuEntry::Submenu {
            id: "list".into(),
            label: "A list".into(),
            icon: None,
            disabled: false,
            items,
        }
    }

    #[test]
    fn a_heading_is_passed_over_and_an_item_with_a_note_is_chosen_like_any_other() {
        let entries = vec![
            MenuEntry::Heading("Rooms".into()),
            MenuEntry::item("room", "Chess").noted("ana · 2 in room"),
            MenuEntry::Heading("More".into()),
            MenuEntry::item("more", "Poker"),
        ];
        assert_eq!(entries[1].note(), Some("ana · 2 in room"));
        let mut menu = ContextMenuModel::new(entries);
        assert!(menu.move_home());
        assert_eq!(menu.highlighted, Some(1));
        assert!(menu.move_next());
        assert_eq!(menu.highlighted, Some(3));
        assert!(menu.move_prev());
        assert_eq!(menu.activate().as_deref(), Some("room"));
    }

    #[test]
    fn a_list_that_is_off_does_not_open_and_says_why() {
        let off = list(vec![MenuEntry::item("in", "In it")]).off_because(Some("Not here"));
        assert_eq!(off.why_off(), Some("Not here"));
        let mut menu = ContextMenuModel::new(vec![MenuEntry::item("one", "One"), off]);
        menu.highlighted = Some(1);
        assert!(!menu.open_current_submenu());
        assert_eq!(menu.open_submenu, None);
    }

    #[gpui::test]
    fn a_list_opens_under_the_pointer_and_scrolls_when_it_is_long(cx: &mut gpui::TestAppContext) {
        let (menu, cx) = cx.add_window_view(|_, cx| ContextMenu::new(cx));
        cx.simulate_resize(gpui::size(px(1000.0), px(800.0)));
        for (count, height) in [(3, None), (40, Some(px(SUBMENU_HEIGHT)))] {
            let items = (0..count).map(|n| MenuEntry::item(format!("in-{n}"), "In it"));
            let entries = vec![list(items.collect())];
            cx.update(|window, cx| {
                menu.update(cx, |menu, cx| {
                    let at = MenuAnchor::Point(point(px(20.0), px(20.0)));
                    menu.open_at(at, None, entries, None, window, cx);
                });
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("context-submenu").is_none());
            cx.simulate_mouse_move(point(px(900.0), px(700.0)), None, Default::default());
            let row = cx.debug_bounds("list").expect("the row").center();
            cx.simulate_mouse_move(row, None, Default::default());
            cx.run_until_parked();
            let drawn = cx.debug_bounds("context-submenu").expect("the list");
            match height {
                Some(height) => assert_eq!(drawn.size.height, height),
                None => assert!(drawn.size.height < px(SUBMENU_HEIGHT)),
            }
            cx.simulate_keystrokes("end");
            cx.run_until_parked();
            let last = format!("in-{}", count - 1).leak();
            let last = cx.debug_bounds(last).expect("the last item");
            assert!(last.is_contained_within(&drawn), "{last:?} in {drawn:?}");
        }
    }

    #[gpui::test]
    fn an_item_with_a_coloured_icon_is_drawn_in_a_menu(cx: &mut gpui::TestAppContext) {
        let (menu, cx) = cx.add_window_view(|_, cx| ContextMenu::new(cx));
        let mut height = |entry: MenuEntry| {
            cx.update(|window, cx| {
                menu.update(cx, |menu, cx| {
                    let at = MenuAnchor::Point(point(px(20.0), px(20.0)));
                    menu.open_at(at, None, vec![entry], None, window, cx);
                });
            });
            cx.run_until_parked();
            let menu = cx.debug_bounds("context-menu").expect("it is drawn");
            menu.size.height
        };
        let plain = height(MenuEntry::item("one", "One"));
        let colored = height(MenuEntry::item("one", "One").icon_color(theme::danger()));
        assert_eq!(plain, colored);
        assert!(plain > px(20.0));
    }

    #[gpui::test]
    fn a_slider_row_stays_inside_the_menu_with_its_widest_value(cx: &mut gpui::TestAppContext) {
        let (menu, cx) = cx.add_window_view(|_, cx| ContextMenu::new(cx));
        cx.update(|window, cx| {
            menu.update(cx, |menu, cx| {
                let at = MenuAnchor::Point(point(px(20.0), px(20.0)));
                let volume = MenuEntry::Slider {
                    id: "vol".into(),
                    label: "User volume".into(),
                    model: SliderModel::new(0.0, 200.0, 1.0, 200.0, 100.0),
                    unit: "%".into(),
                };
                menu.open_at(at, None, vec![volume], None, window, cx);
            });
        });
        cx.run_until_parked();
        let menu = cx.debug_bounds("context-menu").expect("it is drawn");
        let track = cx.debug_bounds("context-menu-slider-track").unwrap();
        let readout = cx.debug_bounds("context-menu-slider-readout").unwrap();
        // Inside the frame of one pixel, the padding of the menu and that of the row.
        let edge = menu.right() - px(1.0 + theme::MENU_PADDING + SLIDER_ROW_PADDING);
        assert!(readout.right() <= edge, "{readout:?} past {edge:?}");
        assert!(
            track.right() <= readout.left(),
            "{track:?} under {readout:?}"
        );
        // The thumb is placed by this width, so that at the end it is at the end of the track.
        assert_eq!(track.size.width, px(SLIDER_TRACK_WIDTH));
    }

    #[gpui::test]
    fn a_drag_on_a_slider_row_over_before_the_next_frame_is_followed_to_its_end(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{InputEvent as _, Modifiers};
        let told = Rc::new(RefCell::new(Vec::<(f32, bool)>::new()));
        let heard = told.clone();
        let (menu, cx) = cx.add_window_view(|_, cx| {
            ContextMenu::new(cx).on_slider(move |_, value, committed, _, _| {
                heard.borrow_mut().push((value, committed))
            })
        });
        cx.update(|window, cx| {
            menu.update(cx, |menu, cx| {
                let at = MenuAnchor::Point(point(px(20.0), px(20.0)));
                let volume = MenuEntry::Slider {
                    id: "vol".into(),
                    label: "User volume".into(),
                    model: SliderModel::new(0.0, 200.0, 1.0, 50.0, 100.0),
                    unit: "%".into(),
                };
                menu.open_at(at, None, vec![volume], None, window, cx);
            });
        });
        cx.run_until_parked();
        let track = cx.debug_bounds("context-menu-slider-track").unwrap();
        let left = MouseButton::Left;
        let moved = |x: Pixels, pressed_button| MouseMoveEvent {
            position: point(x, track.center().y),
            pressed_button,
            modifiers: Modifiers::default(),
        };
        let past = track.right() + px(40.0);

        // All in one update: the window draws nothing in between.
        cx.update(|window, cx| {
            let press = MouseDownEvent {
                position: track.center(),
                button: left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            window.dispatch_event(press.to_platform_input(), cx);
            window.dispatch_event(moved(past, Some(left)).to_platform_input(), cx);
            let release = MouseUpEvent {
                position: point(past, track.center().y),
                button: left,
                modifiers: Modifiers::default(),
                click_count: 1,
            };
            window.dispatch_event(release.to_platform_input(), cx);
        });
        assert_eq!(
            told.borrow().last().copied(),
            Some((200.0, true)),
            "{told:?}"
        );

        // The pointer passing by afterwards moves nothing.
        let count = told.borrow().len();
        cx.run_until_parked();
        cx.simulate_event(moved(track.left(), None));
        assert_eq!(told.borrow().len(), count);
    }
}
