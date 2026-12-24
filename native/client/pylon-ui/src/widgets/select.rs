use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Anchor, App, Bounds, Context, CursorStyle, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Window, anchored, canvas, deferred, div, point,
    prelude::*, px,
};

use crate::emoji_text::emoji_text;
use crate::icons::Icon;
use crate::motion::{MENU, Moves, appears};
use crate::theme;

const TYPEAHEAD_RESET: Duration = Duration::from_millis(700);

/// Option inside a `Select` dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    pub id: String,
    pub label: String,
    pub disabled: bool,
}

impl SelectOption {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Plain-Rust model for a dropdown select preserving highlight stability by ID across
/// dynamic option list updates and surfacing unavailable current selections.
#[derive(Clone, Debug)]
pub struct SelectModel {
    pub options: Vec<SelectOption>,
    pub selected_id: Option<String>,
    pub unavailable_label: Option<String>,
    pub placeholder: String,
    pub open: bool,
    pub highlighted_id: Option<String>,
    pub disabled: bool,
    typeahead_buf: String,
    typeahead_at: Option<Instant>,
}

impl SelectModel {
    pub fn new(options: Vec<SelectOption>, selected_id: Option<String>) -> Self {
        Self {
            options,
            selected_id,
            unavailable_label: None,
            placeholder: "Select…".to_string(),
            open: false,
            highlighted_id: None,
            disabled: false,
            typeahead_buf: String::new(),
            typeahead_at: None,
        }
    }

    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn with_unavailable_label(mut self, label: impl Into<String>) -> Self {
        self.unavailable_label = Some(label.into());
        self
    }

    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// True when a value is selected but no longer present in `options`.
    pub fn is_selected_unavailable(&self) -> bool {
        let Some(ref id) = self.selected_id else {
            return false;
        };
        !self.options.iter().any(|o| &o.id == id)
    }

    /// Label shown inside the trigger button.
    pub fn display_label(&self) -> String {
        let Some(ref id) = self.selected_id else {
            return self.placeholder.clone();
        };
        if let Some(opt) = self.options.iter().find(|o| &o.id == id) {
            return opt.label.clone();
        }
        if let Some(ref custom) = self.unavailable_label {
            format!("{custom} (unavailable)")
        } else {
            format!("{id} (unavailable)")
        }
    }

    /// Updates the available options while keeping `highlighted_id` anchored to the same ID
    /// when it still exists, or advancing cleanly if it was removed.
    pub fn set_options(&mut self, options: Vec<SelectOption>) {
        let prev_hl = self.highlighted_id.clone();
        let prev_index = prev_hl
            .as_deref()
            .and_then(|id| self.options.iter().position(|o| o.id == id));
        self.options = options;

        if self.open {
            if let Some(ref id) = prev_hl
                && self.options.iter().any(|o| &o.id == id && !o.disabled)
            {
                return;
            }
            // Highlighted entry disappeared or became disabled: pick the nearest enabled item.
            let start = prev_index.unwrap_or(0).min(self.options.len());
            let next = self.options[start..]
                .iter()
                .find(|o| !o.disabled)
                .or_else(|| self.options[..start].iter().rev().find(|o| !o.disabled));
            self.highlighted_id = next.map(|o| o.id.clone());
        }
    }

    pub fn open(&mut self) -> bool {
        if self.disabled || self.open {
            return false;
        }
        self.open = true;
        self.typeahead_buf.clear();
        self.typeahead_at = None;
        self.highlighted_id = self
            .selected_id
            .as_ref()
            .filter(|id| self.options.iter().any(|o| &o.id == *id && !o.disabled))
            .cloned()
            .or_else(|| {
                self.options
                    .iter()
                    .find(|o| !o.disabled)
                    .map(|o| o.id.clone())
            });
        true
    }

    pub fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.typeahead_buf.clear();
        self.typeahead_at = None;
        true
    }

    pub fn toggle(&mut self) -> bool {
        if self.open { self.close() } else { self.open() }
    }

    fn highlighted_index(&self) -> Option<usize> {
        let id = self.highlighted_id.as_deref()?;
        self.options.iter().position(|o| o.id == id)
    }

    pub fn move_next(&mut self) -> bool {
        if self.options.is_empty() {
            return false;
        }
        let len = self.options.len();
        let start = self.highlighted_index().map_or(0, |i| (i + 1) % len);
        for offset in 0..len {
            let ix = (start + offset) % len;
            if !self.options[ix].disabled {
                let id = self.options[ix].id.clone();
                let changed = self.highlighted_id.as_deref() != Some(id.as_str());
                self.highlighted_id = Some(id);
                return changed;
            }
        }
        false
    }

    pub fn move_prev(&mut self) -> bool {
        if self.options.is_empty() {
            return false;
        }
        let len = self.options.len();
        let start = self
            .highlighted_index()
            .map_or(len - 1, |i| (i + len - 1) % len);
        for offset in 0..len {
            let ix = (start + len - offset) % len;
            if !self.options[ix].disabled {
                let id = self.options[ix].id.clone();
                let changed = self.highlighted_id.as_deref() != Some(id.as_str());
                self.highlighted_id = Some(id);
                return changed;
            }
        }
        false
    }

    pub fn move_home(&mut self) -> bool {
        let Some(opt) = self.options.iter().find(|o| !o.disabled) else {
            return false;
        };
        let changed = self.highlighted_id.as_deref() != Some(opt.id.as_str());
        self.highlighted_id = Some(opt.id.clone());
        changed
    }

    pub fn move_end(&mut self) -> bool {
        let Some(opt) = self.options.iter().rev().find(|o| !o.disabled) else {
            return false;
        };
        let changed = self.highlighted_id.as_deref() != Some(opt.id.as_str());
        self.highlighted_id = Some(opt.id.clone());
        changed
    }

    /// Prefix typeahead search across enabled option labels.
    pub fn typeahead(&mut self, ch: char, now: Instant) -> bool {
        if !ch.is_alphanumeric() && ch != ' ' {
            return false;
        }
        if let Some(prev) = self.typeahead_at
            && now.duration_since(prev) > TYPEAHEAD_RESET
        {
            self.typeahead_buf.clear();
        }
        self.typeahead_at = Some(now);
        for lower in ch.to_lowercase() {
            self.typeahead_buf.push(lower);
        }
        let query = self.typeahead_buf.as_str();
        if let Some(opt) = self
            .options
            .iter()
            .find(|o| !o.disabled && o.label.to_lowercase().starts_with(query))
        {
            self.highlighted_id = Some(opt.id.clone());
            return true;
        }
        false
    }

    pub fn select_by_id(&mut self, id: &str) -> Option<String> {
        if self.disabled {
            return None;
        }
        let opt = self.options.iter().find(|o| o.id == id && !o.disabled)?;
        let id_owned = opt.id.clone();
        self.selected_id = Some(id_owned.clone());
        self.highlighted_id = Some(id_owned.clone());
        self.close();
        Some(id_owned)
    }

    pub fn commit_highlighted(&mut self) -> Option<String> {
        let id = self.highlighted_id.clone()?;
        self.select_by_id(&id)
    }
}

type SelectHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Dropdown select widget with anchored edge-flipping popup, keyboard navigation,
/// typeahead, unavailable-value badge, and ID-stable highlight across live list changes.
pub struct Select {
    pub focus_handle: FocusHandle,
    pub model: SelectModel,
    trigger_bounds: Option<Bounds<Pixels>>,
    on_change: Option<SelectHandler>,
}

impl Select {
    pub fn new(model: SelectModel, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            model,
            trigger_bounds: None,
            on_change: None,
        }
    }

    pub fn on_change(mut self, cb: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(cb));
        self
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.model.selected_id.as_deref()
    }

    pub fn set_options(&mut self, options: Vec<SelectOption>, cx: &mut Context<Self>) {
        self.model.set_options(options);
        cx.notify();
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.model.selected_id = id;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.model.close() {
            cx.notify();
            true
        } else {
            false
        }
    }

    fn emit_change(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_change {
            let cb = cb.clone();
            cb(id, window, cx);
        }
    }
}

impl Focusable for Select {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Select {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.model.disabled;
        let open = self.model.open;
        let focused = !disabled && self.focus_handle.is_focused(window);
        let unavailable = self.model.is_selected_unavailable();
        let label = self.model.display_label();
        let entity = cx.entity();

        let measure_trigger = canvas(
            move |bounds, _window, cx| {
                entity.update(cx, |this, _| {
                    this.trigger_bounds = Some(bounds);
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        // Without a place of its own it begins behind the padding, and at 0 inside of the edge.
        .inset(px(-1.0));

        let border_color = if disabled {
            theme::hairline()
        } else if open || focused {
            theme::focus_ring()
        } else if unavailable {
            theme::warning()
        } else {
            theme::border()
        };

        let mut trigger = div()
            .id(("pylon-select", cx.entity_id().as_u64()))
            .relative()
            .w_full()
            .h(px(34.0))
            .px(px(10.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::well())
            .border_1()
            .border_color(border_color)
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
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .children(
                        unavailable.then(|| Icon::AlertTriangle.render(px(14.0), theme::warning())),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_BASE))
                            .text_color(if disabled {
                                theme::text_muted()
                            } else if unavailable {
                                theme::warning()
                            } else if self.model.selected_id.is_none() {
                                theme::text_3()
                            } else {
                                theme::text()
                            })
                            .whitespace_nowrap()
                            .child(emoji_text(label)),
                    ),
            )
            .child(
                if open {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                }
                .render(px(16.0), theme::text_2()),
            )
            .child(measure_trigger);

        if !disabled {
            trigger = trigger
                .track_focus(&self.focus_handle)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.model.toggle();
                        cx.notify();
                    }),
                )
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    let key = e.keystroke.key.as_str();
                    if !this.model.open {
                        if matches!(key, "enter" | "space" | " " | "down" | "up") {
                            cx.stop_propagation();
                            this.model.open();
                            cx.notify();
                        }
                        return;
                    }
                    match key {
                        "escape" => {
                            cx.stop_propagation();
                            this.model.close();
                            cx.notify();
                        }
                        "down" => {
                            cx.stop_propagation();
                            this.model.move_next();
                            cx.notify();
                        }
                        "up" => {
                            cx.stop_propagation();
                            this.model.move_prev();
                            cx.notify();
                        }
                        "home" => {
                            cx.stop_propagation();
                            this.model.move_home();
                            cx.notify();
                        }
                        "end" => {
                            cx.stop_propagation();
                            this.model.move_end();
                            cx.notify();
                        }
                        "enter" | "space" | " " => {
                            cx.stop_propagation();
                            if let Some(chosen) = this.model.commit_highlighted() {
                                this.emit_change(&chosen, window, cx);
                            }
                            cx.notify();
                        }
                        _ => {
                            if !e.keystroke.modifiers.control
                                && !e.keystroke.modifiers.alt
                                && !e.keystroke.modifiers.platform
                                && let Some(ref kc) = e.keystroke.key_char
                                && let Some(ch) = kc.chars().next()
                                && this.model.typeahead(ch, Instant::now())
                            {
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }
                    }
                }));
        }

        let popup = open.then(|| {
            let list_width = self
                .trigger_bounds
                .map_or(px(theme::MENU_WIDTH), |b| b.size.width.max(px(180.0)));
            let mut anchor_el = anchored()
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(8.0));
            if let Some(bounds) = self.trigger_bounds {
                anchor_el = anchor_el
                    .attach(bounds, Anchor::BottomLeft)
                    .offset(point(px(0.0), px(4.0)));
            }

            let rows = self.model.options.iter().enumerate().map(|(ix, opt)| {
                let is_selected = self.model.selected_id.as_deref() == Some(opt.id.as_str());
                let is_highlighted = self.model.highlighted_id.as_deref() == Some(opt.id.as_str());
                let opt_id = opt.id.clone();
                let opt_disabled = opt.disabled;

                let mut row = div()
                    .id(("pylon-select-opt", ix))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(if is_highlighted && !opt_disabled {
                        theme::row_hover()
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if opt_disabled {
                        theme::text_muted()
                    } else if is_selected {
                        theme::primary()
                    } else {
                        theme::text()
                    })
                    .cursor(if opt_disabled {
                        CursorStyle::Arrow
                    } else {
                        CursorStyle::PointingHand
                    })
                    .child(emoji_text(opt.label.clone()))
                    .children(is_selected.then(|| Icon::Check.render(px(14.0), theme::primary())));

                if !opt_disabled {
                    let hl_id = opt_id.clone();
                    row = row
                        .on_hover(cx.listener(move |this, hovered, _, cx| {
                            if *hovered {
                                this.model.highlighted_id = Some(hl_id.clone());
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if let Some(chosen) = this.model.select_by_id(&opt_id) {
                                    this.emit_change(&chosen, window, cx);
                                }
                                cx.notify();
                            }),
                        );
                }

                row
            });

            let menu_panel = div()
                .id(("pylon-select-list", cx.entity_id().as_u64()))
                .debug_selector(|| "pylon-select-list".into())
                .w(list_width)
                .max_h(px(260.0))
                .overflow_y_scroll()
                .p(px(theme::MENU_PADDING))
                .rounded(px(theme::MENU_RADIUS))
                .bg(theme::canvas())
                .border_1()
                .border_color(theme::border())
                .shadow(theme::floating_shadows())
                .occlude()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    if this.model.close() {
                        cx.notify();
                    }
                }))
                .children(rows);

            let menu_panel = appears(menu_panel, "list-appears", MENU, Moves::Overlays);
            deferred(anchor_el.child(menu_panel)).with_priority(20)
        });

        div().w_full().child(trigger).children(popup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn select_preserves_highlight_by_id_when_options_change_and_marks_unavailable() {
        let mut m = SelectModel::new(
            vec![
                SelectOption::new("default", "System Default"),
                SelectOption::new("usb-mic", "USB Condenser Mic"),
                SelectOption::new("headset", "Studio Headset"),
            ],
            Some("usb-mic".to_string()),
        )
        .with_unavailable_label("USB Condenser Mic");

        assert!(m.open());
        assert_eq!(m.highlighted_id.as_deref(), Some("usb-mic"));

        // Reorder and prepend a new device while open: highlight stays on "usb-mic".
        m.set_options(vec![
            SelectOption::new("new-dev", "New Interface"),
            SelectOption::new("default", "System Default"),
            SelectOption::new("usb-mic", "USB Condenser Mic"),
            SelectOption::new("headset", "Studio Headset"),
        ]);
        assert_eq!(m.highlighted_id.as_deref(), Some("usb-mic"));

        // Remove the highlighted device while open: highlight advances cleanly and selection is marked unavailable.
        m.set_options(vec![
            SelectOption::new("new-dev", "New Interface"),
            SelectOption::new("default", "System Default"),
            SelectOption::new("headset", "Studio Headset"),
        ]);
        assert_eq!(m.highlighted_id.as_deref(), Some("headset"));
        assert!(m.is_selected_unavailable());
        assert_eq!(m.display_label(), "USB Condenser Mic (unavailable)");
    }

    #[test]
    fn select_navigation_and_typeahead() {
        let mut m = SelectModel::new(
            vec![
                SelectOption::new("a", "AI (Recommended)"),
                SelectOption::new("b", "Disabled Item").disabled(true),
                SelectOption::new("c", "Standard"),
                SelectOption::new("d", "Off"),
            ],
            Some("a".to_string()),
        );
        m.open();
        assert!(m.move_next());
        assert_eq!(m.highlighted_id.as_deref(), Some("c")); // skipped disabled
        assert!(m.move_end());
        assert_eq!(m.highlighted_id.as_deref(), Some("d"));
        assert!(m.move_home());
        assert_eq!(m.highlighted_id.as_deref(), Some("a"));

        let t0 = Instant::now();
        assert!(m.typeahead('s', t0));
        assert_eq!(m.highlighted_id.as_deref(), Some("c"));
        assert_eq!(m.commit_highlighted().as_deref(), Some("c"));
        assert!(!m.open);
        assert_eq!(m.selected_id.as_deref(), Some("c"));
    }

    #[gpui::test]
    fn gpui_select_keyboard_open_navigate_escape_and_commit(cx: &mut gpui::TestAppContext) {
        let picked = Rc::new(RefCell::new(Vec::<String>::new()));
        let picked_cb = picked.clone();

        let (select, cx) = cx.add_window_view(|_window, cx| {
            let model = SelectModel::new(
                vec![
                    SelectOption::new("ai", "AI (Recommended)"),
                    SelectOption::new("std", "Standard"),
                    SelectOption::new("off", "Off"),
                ],
                Some("ai".to_string()),
            );
            Select::new(model, cx).on_change(move |id, _, _| {
                picked_cb.borrow_mut().push(id.to_string());
            })
        });
        cx.update(|window, cx| {
            let fh = select.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        // Open, move down, escape -> no change.
        cx.simulate_keystrokes("enter down escape");
        assert!(!select.read_with(cx, |s, _| s.model.open));
        assert_eq!(
            select
                .read_with(cx, |s, _| s.selected_id().map(str::to_string))
                .as_deref(),
            Some("ai")
        );
        assert!(picked.borrow().is_empty());

        // Open, move down twice, enter -> commits "off".
        cx.simulate_keystrokes("enter down down enter");
        assert!(!select.read_with(cx, |s, _| s.model.open));
        assert_eq!(
            select
                .read_with(cx, |s, _| s.selected_id().map(str::to_string))
                .as_deref(),
            Some("off")
        );
        assert_eq!(picked.borrow().as_slice(), &["off".to_string()]);
    }

    #[gpui::test]
    fn the_list_stands_right_under_the_field(cx: &mut gpui::TestAppContext) {
        let (select, cx) = cx.add_window_view(|_, cx| {
            let options = vec![SelectOption::new("a", "One"), SelectOption::new("b", "Two")];
            Select::new(SelectModel::new(options, None), cx)
        });
        cx.update(|window, cx| {
            let focus = select.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        cx.simulate_resize(gpui::size(px(400.0), px(300.0)));
        cx.simulate_keystrokes("enter");
        // It is laid out where the field was measured before.
        select.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let field = select
            .read_with(cx, |select, _| select.trigger_bounds)
            .unwrap();
        let list = cx.debug_bounds("pylon-select-list").unwrap();
        assert_eq!((field.left(), field.size.width), (px(0.0), px(400.0)));
        assert_eq!(list.top(), field.bottom() + px(4.0));
    }

    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    #[gpui::test]
    fn a_name_with_a_keycap_is_drawn_with_its_emoji_apart_closed_and_listed(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::emoji_text::emoji_texts_made;

        let (select, cx) = cx.add_window_view(|_, cx| {
            let options = vec![
                SelectOption::new("plain", "Microphone 3"),
                SelectOption::new("signs", "Microphone 3️⃣"),
            ];
            Select::new(SelectModel::new(options, Some("plain".to_string())), cx)
        });
        cx.update(|window, cx| {
            let handle = select.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
        let before = emoji_texts_made();
        cx.run_until_parked();
        assert_eq!(emoji_texts_made(), before);

        // Listed, and not yet chosen.
        cx.simulate_keystrokes("enter");
        let listed = emoji_texts_made();
        assert!(listed > before);

        // Chosen: the closed control shows it.
        cx.simulate_keystrokes("down enter");
        assert!(!select.read_with(cx, |select, _| select.model.open));
        let chosen = emoji_texts_made();
        select.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(emoji_texts_made() > chosen);
    }
}
