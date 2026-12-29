//! Rows that are dragged: a person onto a channel, a channel to another place. Only where our rights
//! allow it; any other row takes a press as it always did.
//!
//! The pointer is followed wherever it goes until it is let go. Escape, the window losing the focus and
//! a release that the window never saw let go of the row without doing anything.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Subscription, Window, anchored, canvas, deferred,
    div, point, prelude::*, px,
};
use pylon_call_api::{ChannelId, ClientId};
use pylon_chat_api::AdminAsk;
use pylon_client_state::{Action, AdminAction};
use pylon_ui::{emoji_text, theme};

use super::{SidebarItemKey, SidebarView};

/// How far the pointer moves with a row pressed before it is a drag.
const THRESHOLD: f64 = 4.0;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Carried {
    Person(ClientId),
    Channel(ChannelId),
}

struct Press {
    what: Carried,
    name: String,
    from: Point<Pixels>,
    /// What a click on the row does, once it turns out to be one.
    click: Action,
    /// Where the row is dragged. `None`: the pointer has not moved far enough yet.
    at: Option<Point<Pixels>>,
    _lets_go: Vec<Subscription>,
}

/// Where the dragged row would land, and what that asks for.
#[derive(Debug, PartialEq)]
pub(super) enum Landing {
    On(ChannelId, AdminAsk),
    Beside {
        channel: ChannelId,
        below: bool,
        ask: AdminAsk,
    },
}

/// How a channel is drawn while something is dragged.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Mark {
    pub carried: bool,
    /// Somebody would land on it.
    pub lit: bool,
    /// The line in the gap above it, or under it.
    pub line: Option<bool>,
}

#[derive(Default)]
pub(super) struct RailDrag {
    press: Option<Press>,
    /// Each channel with the people under it, as last drawn.
    channels: Rc<RefCell<HashMap<ChannelId, Bounds<Pixels>>>>,
}

impl RailDrag {
    /// Before the channels are drawn: one that is gone is nowhere.
    pub(super) fn forget_places(&self) {
        self.channels.borrow_mut().clear();
    }

    /// Fills a channel's (relative) element and notes where it is.
    pub(super) fn place_of(&self, channel: ChannelId) -> impl IntoElement + use<> {
        let channels = Rc::clone(&self.channels);
        canvas(
            move |bounds, _, _| {
                channels.borrow_mut().insert(channel, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

/// The line in the gap beside a channel, for its (relative) element.
pub(super) fn landing_line(below: bool) -> impl IntoElement {
    div()
        .debug_selector(|| "channel-landing".to_owned())
        .absolute()
        .left_0()
        .right_0()
        .map(|el| {
            if below {
                el.bottom(px(-2.0))
            } else {
                el.top(px(-2.0))
            }
        })
        .h(px(2.0))
        .rounded(px(1.0))
        .bg(theme::primary())
}

impl SidebarView {
    /// A press on a row that may be dragged. `false`: it may not, and the press is a click already.
    pub(super) fn takes_up(
        &mut self,
        what: Carried,
        name: &str,
        click: Action,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let may = self.app.read_model(cx, |m| match &what {
            Carried::Person(client) => m.can_drag_person(client),
            Carried::Channel(channel) => m.can_edit_channel(channel),
        });
        if may {
            self.drag.press = Some(Press {
                what,
                name: name.to_owned(),
                from: event.position,
                click,
                at: None,
                _lets_go: Vec::new(),
            });
        }
        may
    }

    fn drag_moved(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = &mut self.drag.press else {
            return;
        };
        // Without the button held, the release went somewhere this window was not told of.
        if !event.dragging() {
            self.let_go(cx);
            return;
        }
        if press.at.is_none() {
            if (event.position - press.from).magnitude() < THRESHOLD {
                return;
            }
            let this = cx.weak_entity();
            // Ahead of every other handler, so that nothing else acts on this Escape.
            let escape = cx.intercept_keystrokes(move |event, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    let _ = this.update(cx, |this, cx| this.let_go(cx));
                }
            });
            let left = cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.let_go(cx);
                }
            });
            press._lets_go = vec![escape, left];
        }
        press.at = Some(event.position);
        cx.notify();
    }

    fn drag_released(&mut self, cx: &mut Context<Self>) {
        let landing = self.landing(cx);
        let Some(press) = self.drag.press.take() else {
            return;
        };
        cx.notify();
        if press.at.is_none() {
            self.app.act(press.click, cx);
            return;
        }
        if let Some(Landing::On(_, ask) | Landing::Beside { ask, .. }) = landing {
            self.app.act(Action::Admin(AdminAction::Ask(ask)), cx);
        }
    }

    fn let_go(&mut self, cx: &mut Context<Self>) {
        if self.drag.press.take().is_some() {
            cx.notify();
        }
    }

    /// Where the dragged row would land now.
    pub(super) fn landing(&self, cx: &App) -> Option<Landing> {
        let press = self.drag.press.as_ref()?;
        let at = press.at?;
        if !self.scroll_handle.bounds().contains(&at) {
            return None;
        }
        match &press.what {
            Carried::Person(client) => {
                let rows = self.row_bounds.borrow();
                self.app.read_model(cx, |m| {
                    let mut under = rows.iter().filter_map(|(key, bounds)| match key {
                        SidebarItemKey::Channel(id) if bounds.contains(&at) => Some(id),
                        _ => None,
                    });
                    let channel = under.find(|channel| m.can_move_to(client, channel))?;
                    let ask = AdminAsk::Move {
                        client: client.clone(),
                        channel: Some(channel.clone()),
                    };
                    Some(Landing::On(channel.clone(), ask))
                })
            }
            Carried::Channel(dragged) => {
                let channels = self.drag.channels.borrow();
                // The gap between two belongs to both.
                let (beside, bounds) = channels.iter().find(|(_, bounds)| {
                    at.y >= bounds.top() - px(1.0) && at.y < bounds.bottom() + px(1.0)
                })?;
                let below = at.y >= bounds.center().y;
                let ask = self
                    .app
                    .read_model(cx, |m| m.channel_drop(dragged, beside, below))?;
                Some(Landing::Beside {
                    channel: beside.clone(),
                    below,
                    ask,
                })
            }
        }
    }

    pub(super) fn mark_of(&self, channel: &ChannelId, landing: Option<&Landing>) -> Mark {
        let press = self.drag.press.as_ref();
        let carried = press.is_some_and(|press| {
            press.at.is_some() && press.what == Carried::Channel(channel.clone())
        });
        Mark {
            carried,
            lit: matches!(landing, Some(Landing::On(on, _)) if on == channel),
            line: match landing {
                Some(Landing::Beside {
                    channel: beside,
                    below,
                    ..
                }) if beside == channel => Some(*below),
                _ => None,
            },
        }
    }

    /// Follows the pointer wherever it is in the window, and draws what it carries.
    pub(super) fn render_drag(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let follow = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                // Always there, not only while a row is pressed: a move and the release may come
                // before the frame after the press, and would find nobody.
                let moved = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && moved.read(cx).drag.press.is_some() {
                        moved.update(cx, |this, cx| this.drag_moved(event, window, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && this.read(cx).drag.press.is_some()
                    {
                        this.update(cx, |this, cx| this.drag_released(cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let press = self.drag.press.as_ref();
        let carried = press.and_then(|press| Some((press.at?, press.name.clone())));
        let carried = carried.map(|(at, name)| {
            let label = div()
                .debug_selector(|| "rail-carried".to_owned())
                .max_w(px(200.0))
                .px(px(theme::SPACE_2))
                .py(px(4.0))
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::canvas())
                .border_1()
                .border_color(theme::border_light())
                .shadow(theme::floating_shadows())
                .opacity(0.9)
                .text_size(px(theme::TEXT_BASE))
                .text_color(theme::text())
                .truncate()
                .child(emoji_text(name));
            // Beside the pointer, which points at where it would land.
            let place = anchored().position(at + point(px(12.0), px(10.0)));
            deferred(place.child(label)).with_priority(30)
        });
        div()
            .absolute()
            .inset_0()
            .child(follow)
            .children(carried)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
