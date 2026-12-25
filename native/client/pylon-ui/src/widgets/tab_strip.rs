use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, Axis, Bounds, Context, CursorStyle, DispatchPhase, Easing, ElementId, FocusHandle,
    FontWeight, Hsla, Instant, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, Point, RenderImage, ScrollHandle, SharedString,
    StyledImage as _, Subscription, Svg, TimedTransformation, Transformation, Window, anchored,
    canvas, deferred, div, img, prelude::*, px, size,
};

use super::badge::{Badge, BadgePlace};
use crate::emoji_text::emoji_text;
use crate::icons::Icon;
use crate::motion::{Moves, Pace, SPRING, flip, moves};
use crate::theme;

/// Height of a strip, its bottom hairline included.
pub const TAB_STRIP_HEIGHT: f32 = 44.0;

const TAB_WIDTH: f32 = 192.0;
const TAB_MIN_WIDTH: f32 = 80.0;
const TAB_NARROW_WIDTH: f32 = 96.0;
const TAB_GAP: f32 = 2.0;
/// Room after the connected group, which sets it apart.
const GROUP_GAP: f32 = 8.0;
const GHOST_HEIGHT: f32 = 36.0;
const TAB_ICON_SIZE: f32 = 17.0;
const TAB_PICTURE_SIZE: f32 = 18.0;
const TAB_BUTTON_SIZE: f32 = 18.0;
const TAB_LEAVE_SIZE: f32 = 22.0;
/// How far the pointer moves with a tab pressed before it is a drag.
const DRAG_THRESHOLD: f32 = 4.0;
/// How long the phone of a call without the user takes to get faint and full again, and how often
/// at most the window is presented for it: it goes on for as long as the call.
const BREATH: Duration = Duration::from_millis(2400);
const BREATH_FPS: f32 = 15.0;

/// A tab's id: the caller's, unique within the window.
pub type TabKey = u64;

/// What is drawn before a tab's title.
#[derive(Clone, Debug, PartialEq)]
pub enum TabIcon {
    Glyph(Icon),
    /// A profile picture or a channel's own icon, drawn round.
    Picture(Arc<RenderImage>),
}

/// The call of the conversation a tab shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabCall {
    /// The user is in it: a filled phone.
    Joined,
    /// It runs without the user: an outlined phone.
    Live,
}

/// One tab as it is drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct TabItem {
    pub id: TabKey,
    pub title: SharedString,
    pub icon: TabIcon,
    pub active: bool,
    /// Replaced by the next thing looked at: its title is slanted and dimmer.
    pub preview: bool,
    pub pinned: bool,
    pub unread: bool,
    pub call: Option<TabCall>,
    /// It is heard while it is nowhere to be seen: a speaker after its title.
    pub heard: bool,
    /// Belongs to the connected group, which stands together at the left edge.
    pub group: bool,
    /// An extension of the tab before it, with a fixed smaller width.
    pub narrow: bool,
    pub closable: bool,
    pub pinnable: bool,
    /// Replaces the cross of a tab whose closing leaves something: always on show and red.
    pub leave_icon: Option<Icon>,
}

impl TabItem {
    /// A plain tab: closable, pinnable, none of the marks.
    pub fn new(id: TabKey, title: impl Into<SharedString>, icon: TabIcon) -> Self {
        Self {
            id,
            title: title.into(),
            icon,
            active: false,
            preview: false,
            pinned: false,
            unread: false,
            call: None,
            heard: false,
            group: false,
            narrow: false,
            closable: true,
            pinnable: true,
            leave_icon: None,
        }
    }
}

/// What the user did on a strip. The strip changes nothing by itself: the caller acts and hands
/// it the tabs that result. Positions are in the window's coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum TabStripEvent {
    /// Pressed and released on the tab, or Enter or Space with it focused.
    Activate {
        id: TabKey,
    },
    /// Its close button, or a middle click, on a closable tab.
    Close {
        id: TabKey,
    },
    /// A preview was double-clicked, or a pin button pressed.
    Pin {
        id: TabKey,
    },
    Unpin {
        id: TabKey,
    },
    /// Right click, or the menu key with the tab focused.
    ContextMenu {
        id: TabKey,
        position: Point<Pixels>,
    },
    DragStarted {
        id: TabKey,
        position: Point<Pixels>,
    },
    /// `index` is where the tab would go in this strip, counting the strip's other tabs before
    /// it; `None` while the pointer is anywhere else, where the caller decides.
    DragMoved {
        id: TabKey,
        position: Point<Pixels>,
        index: Option<usize>,
    },
    Dropped {
        id: TabKey,
        position: Point<Pixels>,
        index: Option<usize>,
    },
    /// Escape, a release the window never saw, the window losing focus, or the tab going away.
    DragCancelled {
        id: TabKey,
    },
}

type EventHandler = Rc<dyn Fn(&TabStripEvent, &mut Window, &mut App)>;

/// A tab held down, which becomes a drag once the pointer has moved far enough.
struct Press {
    id: TabKey,
    from: Point<Pixels>,
    /// Where in the tab it was taken, and the tab's width: the tab under the pointer keeps both.
    grab: Point<Pixels>,
    width: Pixels,
    clicks: usize,
    drag: Option<Drag>,
}

struct Drag {
    position: Point<Pixels>,
    index: Option<usize>,
    _subscriptions: [Subscription; 2],
}

/// One pane's tabs, in a bar of [`TAB_STRIP_HEIGHT`].
pub struct TabStrip {
    tabs: Vec<TabItem>,
    dimmed: bool,
    /// A tab dragged here from another strip, shown where it would land.
    guest: Option<(TabItem, usize)>,
    press: Option<Press>,
    hovered: Option<TabKey>,
    focus: HashMap<TabKey, FocusHandle>,
    scroll: ScrollHandle,
    strip_bounds: Bounds<Pixels>,
    /// Where each tab was drawn, and where it belongs: not the same while it slides.
    tab_bounds: HashMap<TabKey, Bounds<Pixels>>,
    places: HashMap<TabKey, Bounds<Pixels>>,
    /// The tabs drawn last, whether one of them was held then, and another number each time that
    /// they slide to new places.
    order: Vec<TabKey>,
    held: bool,
    slides: u64,
    /// When the call of a tab that was there already began.
    called: HashMap<TabKey, Instant>,
    on_event: Option<EventHandler>,
    /// Whether the strip begins in the round corner of what holds it.
    pub at_corner: bool,
}

impl TabStrip {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            at_corner: false,
            tabs: Vec::new(),
            dimmed: false,
            guest: None,
            press: None,
            hovered: None,
            focus: HashMap::new(),
            scroll: ScrollHandle::new(),
            strip_bounds: Bounds::default(),
            tab_bounds: HashMap::new(),
            places: HashMap::new(),
            order: Vec::new(),
            held: false,
            slides: 0,
            called: HashMap::new(),
            on_event: None,
        }
    }

    /// Called after the strip is done with the input, so the handler may update the strip.
    pub fn on_event(
        mut self,
        handler: impl Fn(&TabStripEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Some(Rc::new(handler));
        self
    }

    /// Replaces the tabs. When the active one or their number changed, the active one is scrolled
    /// into view, as it is when the strip gets narrower.
    pub fn set_tabs(&mut self, tabs: Vec<TabItem>, cx: &mut Context<Self>) {
        if tabs == self.tabs {
            return;
        }
        let active = |tabs: &[TabItem]| tabs.iter().find(|tab| tab.active).map(|tab| tab.id);
        let reveal = active(&tabs) != active(&self.tabs) || tabs.len() != self.tabs.len();
        let now = cx.background_executor().now();
        for tab in tabs.iter().filter(|tab| tab.call.is_some()) {
            if self.tab(tab.id).is_some_and(|before| before.call.is_none()) {
                self.called.insert(tab.id, now);
            }
        }
        self.tabs = tabs;
        // The group stands first whatever order the caller has.
        self.tabs.sort_by_key(|tab| !tab.group);

        let known = |id: &TabKey| self.tabs.iter().any(|tab| tab.id == *id);
        self.focus.retain(|id, _| known(id));
        self.tab_bounds.retain(|id, _| known(id));
        self.places.retain(|id, _| known(id));
        self.called.retain(|id, _| known(id));
        self.hovered = self.hovered.filter(known);
        if reveal {
            self.reveal_active();
        }
        cx.notify();
    }

    /// Scrolls the active tab into view when the strip is next laid out.
    fn reveal_active(&self) {
        if let Some(ix) = self.tabs.iter().position(|tab| tab.active) {
            self.scroll.scroll_to_item(ix);
        }
    }

    pub fn tabs(&self) -> &[TabItem] {
        &self.tabs
    }

    /// Marks the strip of the pane that sidebar clicks do not open into.
    pub fn set_dimmed(&mut self, dimmed: bool, cx: &mut Context<Self>) {
        if self.dimmed != dimmed {
            self.dimmed = dimmed;
            cx.notify();
        }
    }

    /// Shows where a tab dragged from another strip would land in this one, or stops showing it.
    pub fn set_guest(&mut self, guest: Option<(TabItem, usize)>, cx: &mut Context<Self>) {
        if self.guest != guest {
            self.guest = guest;
            cx.notify();
        }
    }

    /// Where a dragged tab would go in this strip with the pointer at `position`, counting the
    /// strip's other tabs before it; `None` when the pointer is not over the strip. Nothing goes
    /// inside or before the connected group but the group's own tabs, which stay within it.
    pub fn insertion_index(&self, dragged: &TabItem, position: Point<Pixels>) -> Option<usize> {
        if !self.strip_bounds.contains(&position) {
            return None;
        }
        let others = || self.tabs.iter().filter(|tab| tab.id != dragged.id);
        let before = others()
            .filter(|tab| {
                self.places
                    .get(&tab.id)
                    .is_some_and(|bounds| bounds.center().x < position.x)
            })
            .count();
        let group = others().filter(|tab| tab.group).count();
        Some(if dragged.group {
            before.min(group)
        } else {
            before.max(group)
        })
    }

    fn tab(&self, id: TabKey) -> Option<&TabItem> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    fn emit(&self, event: TabStripEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handler) = self.on_event.clone() {
            window.defer(cx, move |window, cx| handler(&event, window, cx));
        }
    }

    fn press_tab(&mut self, id: TabKey, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(bounds) = self.tab_bounds.get(&id) else {
            return;
        };
        self.press = Some(Press {
            id,
            from: event.position,
            grab: event.position - bounds.origin,
            width: bounds.size.width,
            clicks: event.click_count,
            drag: None,
        });
        cx.notify();
    }

    fn pointer_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = &self.press else {
            return;
        };
        let id = press.id;
        // Without the button held, the release went somewhere this window was not told of.
        let tab = self.tab(id).filter(|_| event.dragging());
        let Some(tab) = tab else {
            self.cancel_press(window, cx);
            return;
        };
        let position = event.position;
        if press.drag.is_none() && (position - press.from).magnitude() < f64::from(DRAG_THRESHOLD) {
            return;
        }

        let index = self.insertion_index(tab, position);
        let starts = press.drag.is_none();
        if starts {
            self.emit(TabStripEvent::DragStarted { id, position }, window, cx);
        }
        self.emit(
            TabStripEvent::DragMoved {
                id,
                position,
                index,
            },
            window,
            cx,
        );
        let started = starts.then(|| {
            let strip = cx.weak_entity();
            // Ahead of every other handler, so that nothing else acts on this Escape.
            let escape = cx.intercept_keystrokes(move |event, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    let _ = strip.update(cx, |strip, cx| strip.cancel_press(window, cx));
                }
            });
            let deactivated = cx.observe_window_activation(window, |strip, window, cx| {
                if !window.is_window_active() {
                    strip.cancel_press(window, cx);
                }
            });
            [escape, deactivated]
        });
        let press = self.press.as_mut().expect("checked above");
        match (&mut press.drag, started) {
            (Some(drag), _) => {
                drag.position = position;
                drag.index = index;
            }
            (drag, Some(subscriptions)) => {
                *drag = Some(Drag {
                    position,
                    index,
                    _subscriptions: subscriptions,
                });
            }
            (None, None) => {}
        }
        cx.notify();
    }

    fn pointer_released(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.press.take() else {
            return;
        };
        cx.notify();
        let id = press.id;
        let Some(tab) = self.tab(id) else {
            return;
        };
        let position = event.position;
        if press.drag.is_some() {
            let index = self.insertion_index(tab, position);
            self.emit(
                TabStripEvent::Dropped {
                    id,
                    position,
                    index,
                },
                window,
                cx,
            );
            return;
        }
        let released_on_it = self.strip_bounds.contains(&position)
            && self
                .tab_bounds
                .get(&id)
                .is_some_and(|bounds| bounds.contains(&position));
        if released_on_it {
            let pins = press.clicks == 2 && tab.pinnable && tab.preview;
            self.emit(TabStripEvent::Activate { id }, window, cx);
            if pins {
                self.emit(TabStripEvent::Pin { id }, window, cx);
            }
        }
    }

    fn cancel_press(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(press) = self.press.take() {
            if press.drag.is_some() {
                self.emit(TabStripEvent::DragCancelled { id: press.id }, window, cx);
            }
            cx.notify();
        }
    }

    fn drag(&self) -> Option<(&Press, &Drag)> {
        let press = self.press.as_ref()?;
        Some((press, press.drag.as_ref()?))
    }

    /// The tabs in the order drawn: with one dragged, it stands where it would land.
    fn shown(&self) -> Vec<TabItem> {
        let mut shown = self.tabs.clone();
        let landing = if let Some((press, drag)) = self.drag() {
            self.tab(press.id).cloned().zip(drag.index)
        } else {
            self.guest.clone()
        };
        if let Some((tab, index)) = landing {
            shown.retain(|other| other.id != tab.id);
            shown.insert(index.min(shown.len()), tab);
        }
        shown
    }

    /// Has the tabs slide when one is dragged over them or goes. One that comes pushes the others
    /// aside at once.
    fn follow(&mut self, shown: &[TabItem]) {
        let order: Vec<TabKey> = shown.iter().map(|tab| tab.id).collect();
        let held = self.drag().is_some() || self.guest.is_some();
        if order != self.order {
            let came = order.iter().any(|id| !self.order.contains(id));
            if held || self.held || !came {
                self.slides += 1;
            }
            self.order = order;
        }
        self.held = held;
    }

    /// The phone of a tab whose conversation has a call: it pops up when the call begins, and one
    /// that the user is not in breathes.
    fn render_call(&self, id: TabKey, call: TabCall, window: &Window, cx: &App) -> Svg {
        let icon = match call {
            TabCall::Joined => Icon::PhoneFilled,
            TabCall::Live => Icon::Phone,
        };
        let phone = icon.render(px(14.0), theme::success());
        if !moves(Moves::CallBar, cx) {
            return phone;
        }
        let now = cx.background_executor().now();
        let popping = self
            .called
            .get(&id)
            .map(|began| Pace::Spring(SPRING).at(now.saturating_duration_since(*began)))
            .filter(|(_, moving)| *moving);
        if let Some((at, _)) = popping {
            window.request_animation_frame();
            let scale = 0.4 + 0.6 * at;
            let pose = Transformation::scale(size(scale, scale)).with_alpha(at.clamp(0.0, 1.0));
            return phone.with_transformation(pose);
        }
        match call {
            TabCall::Joined => phone,
            TabCall::Live => phone.with_timed_transformation(breathing()),
        }
    }

    /// The icon and title, which the tab and its ghost under the pointer share.
    fn render_label(tab: &TabItem, icon_color: Hsla, picture_id: &'static str) -> [gpui::Div; 2] {
        let icon = div()
            .flex_none()
            .size(px(TAB_PICTURE_SIZE))
            .flex()
            .items_center()
            .justify_center();
        let icon = match &tab.icon {
            TabIcon::Glyph(glyph) => icon.child(glyph.render(px(TAB_ICON_SIZE), icon_color)),
            TabIcon::Picture(picture) => icon.child(
                img(picture.clone())
                    .id(picture_id)
                    .size(px(TAB_PICTURE_SIZE))
                    .object_fit(ObjectFit::Cover)
                    .rounded_full(),
            ),
        };
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .when(tab.preview, |title| title.italic().opacity(0.8))
            .child(emoji_text(tab.title.clone()));
        [icon, title]
    }

    fn render_button(
        tab: &TabItem,
        what: &'static str,
        icon: Icon,
        color: Hsla,
        event: TabStripEvent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = tab.id;
        let group: SharedString = format!("tab-{what}-{id}").into();
        let leaves = what == "leave";
        let (size, glyph, hover_bg, hover_color) = if leaves {
            (
                TAB_LEAVE_SIZE,
                16.0,
                tint(theme::danger(), 0.16),
                theme::danger(),
            )
        } else {
            (
                TAB_BUTTON_SIZE,
                14.0,
                tint(theme::text(), 0.10),
                theme::text(),
            )
        };
        let keeps_color = what == "pin" && tab.pinned;
        div()
            .id(ElementId::Name(group.clone()))
            .debug_selector({
                let group = group.clone();
                move || group.to_string()
            })
            .group(group.clone())
            .flex_none()
            .size(px(size))
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |style| style.bg(hover_bg))
            // A press on a button is neither a press on the tab nor the start of a drag.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |strip, _, window, cx| {
                strip.emit(event.clone(), window, cx);
            }))
            .child(icon.render(px(glyph), color).when(!keeps_color, |svg| {
                svg.group_hover(group, move |style| style.text_color(hover_color))
            }))
    }

    fn render_tab(
        &mut self,
        tab: &TabItem,
        gap_after: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = tab.id;
        let focus = self
            .focus
            .entry(id)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let dragging = self.drag().map(|(press, _)| press.id);
        let dragged = dragging == Some(id)
            || (dragging.is_none() && self.guest.as_ref().is_some_and(|(guest, _)| guest.id == id));
        let hovered = self.hovered == Some(id) && dragging.is_none();
        let buttons = hovered || focus.contains_focused(window, cx);

        let icon_color = match (tab.active, self.dimmed) {
            (true, false) => theme::primary(),
            _ => theme::text_3(),
        };
        let text = if hovered || (tab.active && !self.dimmed) {
            theme::text()
        } else {
            theme::text_2()
        };
        let [icon, title] = Self::render_label(tab, icon_color.into(), "tab-picture");

        let pin = (tab.pinnable && buttons).then(|| {
            let (icon, color, event) = if tab.pinned {
                (
                    Icon::PinFilled,
                    theme::primary(),
                    TabStripEvent::Unpin { id },
                )
            } else {
                (Icon::Pin, theme::text_3(), TabStripEvent::Pin { id })
            };
            Self::render_button(tab, "pin", icon, color.into(), event, cx).into_any_element()
        });
        let close = tab.closable.then_some(()).and_then(|()| {
            let event = TabStripEvent::Close { id };
            if let Some(icon) = tab.leave_icon {
                let color = theme::danger().into();
                return Some(
                    Self::render_button(tab, "leave", icon, color, event, cx).into_any_element(),
                );
            }
            // The active tab keeps the cross's room, so that its title does not move under the
            // pointer.
            let color = if buttons {
                Hsla::from(theme::text_3())
            } else {
                gpui::transparent_black()
            };
            (buttons || tab.active).then(|| {
                Self::render_button(tab, "close", Icon::X, color, event, cx).into_any_element()
            })
        });

        let strip = cx.entity();
        let measure = canvas(
            move |bounds, _, cx| {
                strip.update(cx, |strip, _| strip.tab_bounds.insert(id, bounds));
            },
            |_, _, _, _| {},
        )
        .absolute()
        // The border lies outside of what a child is laid out in.
        .left(px(-1.0))
        .right(px(-1.0))
        .top(px(-1.0))
        .bottom_0();

        div()
            .id(ElementId::NamedInteger("tab".into(), id))
            .debug_selector(move || format!("tab-{id}"))
            .relative()
            .map(|el| {
                if tab.narrow {
                    el.flex_none().w(px(TAB_NARROW_WIDTH))
                } else {
                    el.flex_shrink(1.0)
                        .flex_basis(px(TAB_WIDTH))
                        .min_w(px(TAB_MIN_WIDTH))
                        .max_w(px(TAB_WIDTH))
                }
            })
            .mr(px(gap_after))
            .pl(px(8.0))
            .pr(px(4.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden()
            .rounded_t(px(theme::RADIUS_MD))
            // Nothing covers what stands out of a corner that lets the desktop through.
            .when(
                theme::see_through()
                    && self.at_corner
                    && self.tabs.first().is_some_and(|first| first.id == id),
                |el| el.rounded_tl(px(theme::RADIUS_2XL)),
            )
            .border_1()
            .border_b_0()
            .border_color(gpui::transparent_black())
            .cursor(CursorStyle::PointingHand)
            .text_color(text)
            .map(|el| {
                if tab.active {
                    // Covers the bar's hairline, joining the tab to the view below; the extra
                    // pixel is padded so its label stays level with the others.
                    el.h(px(TAB_STRIP_HEIGHT))
                        .pb(px(1.0))
                        .bg(theme::ground(theme::Ground::Tab))
                        .border_color(theme::hairline())
                } else {
                    el.h(px(TAB_STRIP_HEIGHT - 1.0))
                        .when(hovered, |el| el.bg(theme::row_joined()))
                }
            })
            .when(dragged, |el| el.opacity(0.35))
            .track_focus(&focus)
            .focus_visible(|style| style.border_color(theme::focus_ring()))
            .on_hover(cx.listener(move |strip, hovered: &bool, _, cx| {
                if *hovered {
                    strip.hovered = Some(id);
                } else if strip.hovered == Some(id) {
                    strip.hovered = None;
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |strip, event: &MouseDownEvent, window, cx| {
                    // Looking at another tab must not take the keyboard from where it was.
                    window.prevent_default();
                    strip.press_tab(id, event, cx);
                }),
            )
            .on_mouse_down(MouseButton::Middle, |_, window, _| window.prevent_default())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |strip, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    let position = event.position;
                    strip.emit(TabStripEvent::ContextMenu { id, position }, window, cx);
                }),
            )
            .on_aux_click(
                cx.listener(move |strip, event: &gpui::ClickEvent, window, cx| {
                    if event.is_middle_click() && strip.tab(id).is_some_and(|tab| tab.closable) {
                        strip.emit(TabStripEvent::Close { id }, window, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(move |strip, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let event = match key.key.as_str() {
                    "enter" | "space" if !key.modifiers.modified() => {
                        TabStripEvent::Activate { id }
                    }
                    "menu" | "contextmenu" => strip.menu_below(id),
                    "f10" if key.modifiers.shift => strip.menu_below(id),
                    _ => return,
                };
                cx.stop_propagation();
                strip.emit(event, window, cx);
            }))
            .child(measure)
            .child(icon)
            .child(title)
            .children(tab.call.map(|call| {
                div()
                    .flex_none()
                    .size(px(16.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.render_call(id, call, window, cx))
            }))
            .children(tab.heard.then(|| {
                div()
                    .debug_selector(move || format!("tab-heard-{id}"))
                    .flex_none()
                    .size(px(16.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::Volume.render(px(14.0), text))
            }))
            .when(tab.unread, |el| el.child(Badge::dot(BadgePlace::Tab)))
            .children(pin)
            .children(close)
    }

    fn menu_below(&self, id: TabKey) -> TabStripEvent {
        let bounds = self.tab_bounds.get(&id).copied().unwrap_or_default();
        TabStripEvent::ContextMenu {
            id,
            position: bounds.bottom_left(),
        }
    }

    /// The dragged tab under the pointer, over everything else in the window.
    fn render_ghost(&self) -> Option<impl IntoElement + use<>> {
        let (press, drag) = self.drag()?;
        let tab = self.tab(press.id)?;
        let label = Self::render_label(tab, theme::primary().into(), "tab-ghost-picture");
        let ghost = div()
            .debug_selector(|| "tab-ghost".into())
            .w(press.width)
            .h(px(GHOST_HEIGHT))
            .pl(px(8.0))
            .pr(px(4.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden()
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(theme::border_light())
            .bg(theme::canvas())
            .shadow(theme::floating_shadows())
            .text_color(theme::text())
            .children(label);
        Some(deferred(anchored().position(drag.position - press.grab).child(ghost)).priority(30))
    }
}

impl Render for TabStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown();
        self.follow(&shown);
        let slides = self.slides;
        let group = shown.iter().filter(|tab| tab.group).count();
        let last = shown.len().saturating_sub(1);
        let tabs: Vec<_> = shown
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                let gap = if ix == last || ix + 1 < group {
                    0.0
                } else if ix + 1 == group {
                    GROUP_GAP
                } else {
                    TAB_GAP
                };
                let (id, strip) = (tab.id, cx.entity());
                flip(
                    self.render_tab(tab, gap, window, cx),
                    ElementId::NamedInteger("tab-place".into(), id),
                    slides,
                    Pace::Spring(SPRING),
                    Axis::Horizontal,
                    Moves::Tabs,
                )
                .noted(move |bounds, cx| {
                    strip.update(cx, |strip, _| strip.places.insert(id, bounds));
                })
            })
            .collect();

        let strip = cx.entity();
        let measured = strip.clone();
        let dragging = self.drag().is_some();
        let pointer = canvas(
            {
                let strip = strip.clone();
                move |bounds, _, cx| strip.update(cx, |strip, _| strip.strip_bounds = bounds)
            },
            move |_, (), window, _| {
                if dragging {
                    window.set_window_cursor_style(CursorStyle::ClosedHand);
                }
                // On the window and not on the tab: a drag goes on wherever the pointer is.
                window.on_mouse_event({
                    let strip = strip.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            strip.update(cx, |strip, cx| strip.pointer_moved(event, window, cx));
                        }
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        strip.update(cx, |strip, cx| strip.pointer_released(event, window, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0();

        // Laid out before the tabs, so that a strip that got narrower scrolls them in the same
        // frame. It compares with the width `pointer` noted in the frame before.
        let narrowed = canvas(
            {
                let strip = measured;
                move |bounds, _, cx| {
                    strip.update(cx, |strip, _| {
                        if bounds.size.width < strip.strip_bounds.size.width {
                            strip.reveal_active();
                        }
                    })
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0();

        div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(TAB_STRIP_HEIGHT))
            // One that lets something through is whoever's places the strip: at the window's round
            // corners it is round.
            .when(!theme::see_through(), |el| {
                el.bg(theme::ground(theme::Ground::TabBar))
            })
            .text_size(px(theme::TEXT_BASE))
            .line_height(px(18.0))
            .font_weight(FontWeight::MEDIUM)
            .child(narrowed)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.0))
                    .bg(theme::hairline()),
            )
            .child(
                div()
                    .id(("tab-strip", cx.entity_id().as_u64()))
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_start()
                    // A vertical wheel scrolls it too, as nothing in it goes up or down.
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(tabs),
            )
            .child(pointer)
            .children(self.render_ghost())
    }
}

fn breathing() -> TimedTransformation {
    TimedTransformation::new(BREATH)
        .to(Transformation::alpha(0.45))
        .with_easing(Easing::EaseInOut)
        .alternate()
        .with_max_fps(BREATH_FPS)
}

fn tint(color: gpui::Rgba, alpha: f32) -> Hsla {
    Hsla::from(color).opacity(alpha)
}

#[cfg(test)]
mod tests;
