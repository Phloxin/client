// The canvas while connected: one pane, or two side by side or one above the other, each a strip of
// tabs over the view of its front tab.
//
// It draws the model's layout and turns what the user does on it into tab actions: the strips'
// events, a tab dragged to the other pane or to an edge of the canvas, the divider, a press in a
// pane. The call's video stage is one view; it is mounted in the one place the model names. Every
// other surface here is opaque, since the window itself is see-through where the stage is.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, AnyView, App, Bounds, Context, CursorStyle, DispatchPhase, Entity, FontWeight,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Size, Window, canvas,
    div, prelude::*, px, relative,
};
use pylon_call_api::{CallPhase, ChannelId};
use pylon_client_state::{
    Action, Changed, ClientModel, DmCall, OpenMenu, TabAction,
    activities::HostWindow,
    chat::layout::{
        Content, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, Pane, PaneId, Side, SplitDirection, StageOwner,
        Tab, TabId, divider_ratio, edge_drop,
    },
};
use pylon_ui::{
    Icon, icon,
    motion::{EASE, EASE_OUT, Enter, Moves, Pace, appears, down, moves, shifted},
    theme::{self, Ground},
    widgets::{
        Button, ButtonSize, ButtonVariant, TabCall, TabIcon, TabItem, TabStrip, TabStripEvent,
    },
};

use crate::{
    app::{ClientApp, ModelChanged},
    views::{
        activity_card::activity_icon,
        activity_view::ActivityView,
        admin::{
            bans::BansView, channel_details::ChannelDetailsView,
            server_settings::ServerSettingsView, server_summary::ServerSummaryView,
        },
        call_page::{CallBarView, error_line},
        chat_view::ChatView,
        connection::ViewApp,
        connection_info::ConnectionInfoView,
        files_tab::FilesTabView,
        menus,
        parts::{BoundsSlot, measure},
        profile::ProfileTabView,
        server_traffic::ServerTrafficView,
        stage_mount::StageMount,
    },
};

/// How far to each side of the divider a press takes it.
const DIVIDER_GRAB: f32 = 4.0;
const DROP_ZONE_MARGIN: f32 = 6.0;
/// How long a view that comes to the front takes to fade in.
const FADE: Duration = Duration::from_millis(200);

/// The view under a pane's strip.
enum Body {
    Chat(Entity<ChatView>),
    /// The stage's own tab, with the slim call bar of a direct call.
    Streams(ChannelId, Entity<CallBarView>),
    Files(Entity<FilesTabView>),
    Profile(Entity<ProfileTabView>),
    Traffic(Entity<ServerTrafficView>),
    /// A page of the administration.
    Admin(AnyView),
    ConnectionInfo(Entity<ConnectionInfoView>),
    Activity(Entity<ActivityView>),
}

/// What a pane has in front.
struct Front {
    shows: Content,
    body: Body,
    /// Since when it fades in by the pane's own hand. A chat and the stage do it themselves.
    appeared: Option<Instant>,
}

impl Front {
    /// How much of it is seen while it fades in, else `None`.
    fn faded(&self, now: Instant, cx: &App) -> Option<f32> {
        let gone = now.saturating_duration_since(self.appeared?);
        (gone < FADE && moves(Moves::SwitchViews, cx))
            .then(|| EASE.at(gone.as_secs_f32() / FADE.as_secs_f32()))
    }
}

/// Where a dragged tab would land outside of its own strip.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DropTarget {
    /// The other pane's strip, before this many of its tabs.
    Strip(PaneId, usize),
    /// The other pane's view.
    Body(PaneId),
    /// An edge of the canvas, which splits it.
    Edge(Side),
}

pub struct PaneLayoutView {
    app: Entity<ClientApp>,
    stage: Entity<StageMount>,
    strips: BTreeMap<PaneId, Entity<TabStrip>>,
    /// Each pane's front view with what it shows: made anew when that changes.
    bodies: BTreeMap<PaneId, Front>,
    canvas: BoundsSlot,
    pane_bounds: Rc<RefCell<BTreeMap<PaneId, Bounds<Pixels>>>>,
    /// Where the tab being dragged would land, when that is not its own strip.
    target: Option<DropTarget>,
    dragging_divider: bool,
    divider_hovered: bool,
    /// A frame has been drawn.
    shown: bool,
}

impl PaneLayoutView {
    pub fn new(app: Entity<ClientApp>, stage: Entity<StageMount>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |this, _, event: &ModelChanged, cx| {
            let shown = Changed::TABS
                | Changed::STAGE
                | Changed::SIDEBAR
                | Changed::CALL_BAR
                | Changed::ACTIVITIES;
            if event.0.intersects(shown) {
                this.sync_strips(cx);
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            app,
            stage,
            strips: BTreeMap::new(),
            bodies: BTreeMap::new(),
            canvas: BoundsSlot::default(),
            pane_bounds: Rc::default(),
            target: None,
            dragging_divider: false,
            divider_hovered: false,
            shown: false,
        };
        this.sync_strips(cx);
        this
    }

    fn act(&self, action: TabAction, cx: &mut Context<Self>) {
        self.app
            .update(cx, |app, cx| app.act(Action::Tabs(action), cx));
    }

    // ── The strips ─────────────────────────────────────────────────────────

    /// Gives each pane's strip the tabs the model has now.
    fn sync_strips(&mut self, cx: &mut Context<Self>) {
        let panes: Vec<(PaneId, bool, Vec<TabItem>)> = {
            let app = self.app.read(cx);
            let m = app.model();
            let layout = &m.chat.layout;
            let split = layout.panes().len() > 1;
            layout
                .panes()
                .iter()
                .map(|pane| {
                    let tabs = pane
                        .tabs
                        .iter()
                        .filter_map(|&id| layout.tab(id))
                        .map(|tab| describe_tab(app, pane, tab))
                        .collect();
                    let dimmed = split && pane.id != layout.active_pane_id();
                    (pane.id, dimmed, tabs)
                })
                .collect()
        };
        let known = |id: &PaneId| panes.iter().any(|(pane, ..)| pane == id);
        self.strips.retain(|id, _| known(id));
        self.pane_bounds.borrow_mut().retain(|id, _| known(id));
        for (pane, dimmed, tabs) in panes {
            let strip = self.strips.entry(pane).or_insert_with(|| {
                let layout = cx.weak_entity();
                cx.new(|cx| {
                    TabStrip::new(cx).on_event(move |event, window, cx| {
                        let _ = layout.update(cx, |layout, cx| {
                            layout.on_strip(pane, event, window, cx);
                        });
                    })
                })
            });
            strip.update(cx, |strip, cx| {
                strip.set_tabs(tabs, cx);
                strip.set_dimmed(dimmed, cx);
            });
        }
    }

    fn on_strip(
        &mut self,
        pane: PaneId,
        event: &TabStripEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            TabStripEvent::Activate { id } => self.act(TabAction::Activate(TabId(id)), cx),
            TabStripEvent::Close { id } => self.act(TabAction::Close(TabId(id)), cx),
            TabStripEvent::Pin { id } => self.act(TabAction::Pin(TabId(id)), cx),
            TabStripEvent::Unpin { id } => self.act(TabAction::Unpin(TabId(id)), cx),
            TabStripEvent::ContextMenu { id, position } => {
                menus::tab::set_canvas(self.canvas.get().size, cx);
                let app = ViewApp::live(self.app.clone());
                menus::open(&app, OpenMenu::Tab(TabId(id)), position, cx);
            }
            TabStripEvent::DragStarted { id, .. } => {
                self.act(TabAction::Drag(Some(TabId(id))), cx);
            }
            TabStripEvent::DragMoved {
                id,
                position,
                index,
            } => {
                let target = match index {
                    Some(_) => None,
                    None => self.target_at(TabId(id), pane, position, cx),
                };
                self.show_target(TabId(id), target, cx);
            }
            TabStripEvent::Dropped {
                id,
                position,
                index,
            } => {
                let tab = TabId(id);
                let target = match index {
                    Some(index) => Some(DropTarget::Strip(pane, index)),
                    None => self.target_at(tab, pane, position, cx),
                };
                self.show_target(tab, None, cx);
                let action = match target {
                    Some(DropTarget::Strip(pane, index)) => TabAction::Move { tab, pane, index },
                    Some(DropTarget::Body(pane)) => TabAction::Move {
                        tab,
                        pane,
                        index: usize::MAX,
                    },
                    Some(DropTarget::Edge(side)) => TabAction::Split { tab, side },
                    None => TabAction::Drag(None),
                };
                self.act(action, cx);
            }
            TabStripEvent::DragCancelled { id } => {
                self.show_target(TabId(id), None, cx);
                self.act(TabAction::Drag(None), cx);
            }
        }
    }

    /// Where a tab of `from` dragged to `position`, off its own strip, would land.
    fn target_at(
        &self,
        tab: TabId,
        from: PaneId,
        position: Point<Pixels>,
        cx: &App,
    ) -> Option<DropTarget> {
        let app = self.app.read(cx);
        let layout = &app.model().chat.layout;
        let source = layout.pane(from)?;
        let item = describe_tab(app, source, layout.tab(tab)?);
        for (&pane, strip) in &self.strips {
            if pane != from
                && let Some(index) = strip.read(cx).insertion_index(&item, position)
            {
                return Some(DropTarget::Strip(pane, index));
            }
        }
        if layout.panes().len() > 1 {
            return self
                .pane_bounds
                .borrow()
                .iter()
                .find(|(pane, bounds)| **pane != from && bounds.contains(&position))
                .map(|(&pane, _)| DropTarget::Body(pane));
        }
        if !layout.can_split(tab) {
            return None;
        }
        let canvas = self.canvas.get();
        let at = position - canvas.origin;
        edge_drop(
            at.x.into(),
            at.y.into(),
            canvas.size.width.into(),
            canvas.size.height.into(),
        )
        .map(DropTarget::Edge)
    }

    /// Shows where the dragged tab would land: in the other strip, or by a lit zone.
    fn show_target(&mut self, tab: TabId, target: Option<DropTarget>, cx: &mut Context<Self>) {
        let guest = match target {
            Some(DropTarget::Strip(pane, index)) => {
                let app = self.app.read(cx);
                let layout = &app.model().chat.layout;
                layout
                    .pane_of(tab)
                    .zip(layout.tab(tab))
                    .map(|(from, tab)| (pane, describe_tab(app, from, tab), index))
            }
            _ => None,
        };
        for (pane, strip) in &self.strips {
            let guest = guest
                .as_ref()
                .filter(|(over, ..)| over == pane)
                .map(|(_, item, index)| (item.clone(), *index));
            strip.update(cx, |strip, cx| strip.set_guest(guest, cx));
        }
        if self.target != target {
            self.target = target;
            cx.notify();
        }
    }

    // ── The divider ────────────────────────────────────────────────────────

    fn move_divider(&self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let canvas = self.canvas.get();
        let at = position - canvas.origin;
        let direction = self.app.read(cx).model().chat.layout.split_direction();
        let at = match direction {
            SplitDirection::Row => at.x,
            SplitDirection::Column => at.y,
        };
        let length = length_along(canvas.size, direction);
        // The least window beside a sidebar has no room for the least of two panes. There the
        // divider still moves, within the bounds every split has.
        let ratio = divider_ratio(at.into(), length, direction).or_else(|| {
            (length > 0.0).then(|| (f32::from(at) / length).clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO))
        });
        if let Some(ratio) = ratio {
            self.act(TabAction::SetSplit(ratio), cx);
        }
    }

    fn render_divider(
        &self,
        direction: SplitDirection,
        ratio: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = direction == SplitDirection::Row;
        let lit = self.dragging_divider || self.divider_hovered;
        let color = if lit {
            gpui::Hsla::from(theme::primary()).opacity(0.55)
        } else {
            theme::border().into()
        };
        let cursor = if row {
            CursorStyle::ResizeLeftRight
        } else {
            CursorStyle::ResizeUpDown
        };
        let dragging = self.dragging_divider;
        let this = cx.entity();
        // On the window and not on the line: the drag goes on wherever the pointer is.
        let follow = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                window.set_window_cursor_style(cursor);
                let moved = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.update(cx, |this, cx| {
                            if event.dragging() {
                                this.move_divider(event.position, cx);
                            } else {
                                this.dragging_divider = false;
                                cx.notify();
                            }
                        });
                    }
                });
                let released = this.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        released.update(cx, |this, cx| {
                            this.dragging_divider = false;
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0();
        div()
            .id("pane-divider")
            .debug_selector(|| "pane-divider".to_string())
            .absolute()
            .map(|el| {
                if row {
                    el.top_0()
                        .bottom_0()
                        .left(relative(ratio))
                        .ml(px(-DIVIDER_GRAB))
                        .w(px(2.0 * DIVIDER_GRAB + 1.0))
                        .px(px(DIVIDER_GRAB))
                } else {
                    el.left_0()
                        .right_0()
                        .top(relative(ratio))
                        .mt(px(-DIVIDER_GRAB))
                        .h(px(2.0 * DIVIDER_GRAB + 1.0))
                        .py(px(DIVIDER_GRAB))
                }
            })
            .cursor(cursor)
            .occlude()
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.divider_hovered = *hovered;
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.dragging_divider = true;
                    cx.notify();
                }),
            )
            .child(div().size_full().bg(color))
            .child(follow)
            .into_any_element()
    }

    // ── The panes ──────────────────────────────────────────────────────────

    /// The view of what `pane` has in front, made anew when that is something else than before.
    fn sync_body(
        &mut self,
        pane: PaneId,
        content: &Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .bodies
            .get(&pane)
            .is_some_and(|front| &front.shows == content)
        {
            return;
        }
        let app = ViewApp::live(self.app.clone());
        let body = match content.clone() {
            Content::Chat(channel) => {
                let (app, stage) = (self.app.clone(), self.stage.clone());
                Body::Chat(cx.new(|cx| ChatView::new(app, stage, pane, channel, window, cx)))
            }
            Content::Streams(channel) => {
                let bar = cx.new(|cx| CallBarView::new(app, None, channel.clone(), cx));
                Body::Streams(channel, bar)
            }
            Content::Files(channel) => {
                Body::Files(cx.new(|cx| FilesTabView::new(app, pane, channel, window, cx)))
            }
            Content::Profile(client) => {
                Body::Profile(cx.new(|cx| ProfileTabView::new(app, pane, client, window, cx)))
            }
            Content::ServerTraffic => {
                Body::Traffic(cx.new(|cx| ServerTrafficView::new(app, pane, window, cx)))
            }
            Content::ChannelDetails(channel) => {
                let details = |cx: &mut Context<_>| ChannelDetailsView::new(app, pane, channel, cx);
                Body::Admin(cx.new(details).into())
            }
            Content::ServerSummary => {
                Body::Admin(cx.new(|cx| ServerSummaryView::new(app, cx)).into())
            }
            Content::Bans => Body::Admin(cx.new(|cx| BansView::new(app, pane, cx)).into()),
            Content::ServerSettings => {
                Body::Admin(cx.new(|cx| ServerSettingsView::new(app, cx)).into())
            }
            Content::ConnectionInfo => {
                Body::ConnectionInfo(cx.new(|cx| ConnectionInfoView::new(app, cx)))
            }
            Content::Activity(room) => {
                Body::Activity(cx.new(|cx| ActivityView::new(app, room, HostWindow::Main, cx)))
            }
        };
        // What a new window opens with is there with the window.
        let mut appeared = None;
        if self.shown {
            let now = cx.background_executor().now();
            match &body {
                Body::Chat(chat) => chat.update(cx, |chat, cx| chat.fade_in(FADE, now, cx)),
                Body::Streams(..) => {}
                Body::Files(_) | Body::Profile(_) | Body::Traffic(_) => appeared = Some(now),
                Body::ConnectionInfo(_) | Body::Admin(_) | Body::Activity(_) => {
                    appeared = Some(now);
                }
            }
        }
        let shows = content.clone();
        self.bodies.insert(
            pane,
            Front {
                shows,
                body,
                appeared,
            },
        );
    }

    fn render_body(
        &self,
        pane: PaneId,
        owner: Option<StageOwner>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let Some(front) = self.bodies.get(&pane) else {
            return div()
                .size_full()
                .bg(theme::ground(Ground::Page))
                .into_any_element();
        };
        let faded = front.faded(cx.background_executor().now(), cx);
        if faded.is_some() {
            window.request_animation_frame();
        }
        let there = faded.unwrap_or(1.0);
        match &front.body {
            Body::Chat(view) => view.clone().into_any_element(),
            Body::Files(view) => fading(view.clone(), there),
            Body::Profile(view) => fading(view.clone(), there),
            Body::Traffic(view) => fading(view.clone(), there),
            Body::Admin(view) => fading(view.clone(), there),
            Body::ConnectionInfo(view) => fading(view.clone(), there),
            Body::Activity(view) => fading(view.clone(), there),
            Body::Streams(channel, bar) => {
                let m = self.app.read(cx).model();
                let chat_in_front = m.chat.layout.panes().iter().any(|other| {
                    m.chat
                        .layout
                        .front_tab(other)
                        .is_some_and(|tab| tab.content == Content::Chat(channel.clone()))
                });
                let direct = m.is_dm_channel(channel);
                let has_bar = m.dm_call(channel).is_some() && !chat_in_front;
                let error = (direct && !has_bar && !chat_in_front)
                    .then(|| m.channel_error(channel, Instant::now()))
                    .flatten()
                    .map(str::to_owned);
                let stage = if owner == Some(StageOwner::Streams(pane)) {
                    div()
                        .debug_selector(|| "stage-in-pane".to_string())
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.stage.clone())
                        .into_any_element()
                } else if owner == Some(StageOwner::PoppedOut) {
                    popped_out_placeholder(self.app.clone())
                } else {
                    no_stage(&m.core.call.phase)
                };
                div()
                    .size_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(has_bar, |el| el.child(on_canvas(bar.clone())))
                    .children(error.map(|error| on_canvas(error_line(error))))
                    .child(stage)
                    .into_any_element()
            }
        }
    }

    fn render_pane(
        &self,
        pane: PaneId,
        owner: Option<StageOwner>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bounds = Rc::clone(&self.pane_bounds);
        let app = self.app.clone();
        let selector = format!("pane-{}", pane.0);
        let see_through = theme::see_through();
        let has_stage = matches!(
            owner,
            Some(StageOwner::Streams(at) | StageOwner::CallBar(at)) if at == pane
        );
        let (first, last, row) = {
            let layout = &self.app.read(cx).model().chat.layout;
            let panes = layout.panes();
            (
                panes.first().is_some_and(|it| it.id == pane),
                panes.last().is_some_and(|it| it.id == pane),
                layout.split_direction() == SplitDirection::Row,
            )
        };
        if let Some(strip) = self.strips.get(&pane) {
            strip.update(cx, |strip, _| strip.at_corner = first);
        }
        let round = |at_corner: bool| px(if at_corner { theme::RADIUS_2XL } else { 0.0 });
        div()
            .id(("pane", pane.0))
            .debug_selector(move || selector)
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            // The card around the panes has no ground while the stage is in one of them, so the
            // other one brings its own.
            .when(see_through && owner.is_some() && !has_stage, |el| {
                el.bg(theme::ground(Ground::Canvas))
            })
            .child(
                canvas(
                    move |at, _, _| {
                        bounds.borrow_mut().insert(pane, at);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            // Before whatever the press lands on: it makes this the pane things open into.
            .capture_any_mouse_down(move |_, _, cx| {
                if app.read(cx).model().chat.layout.active_pane_id() != pane {
                    app.update(cx, |app, cx| {
                        app.act(Action::Tabs(TabAction::FocusPane(pane)), cx);
                    });
                }
            })
            .child(
                // The strip lets its ground through, and there must be one.
                div()
                    .debug_selector(move || format!("strip-ground-{}", pane.0))
                    .flex_none()
                    .w_full()
                    .bg(strip_ground(has_stage))
                    .child(
                        div()
                            .w_full()
                            .when(see_through, |el| {
                                el.bg(theme::ground(Ground::TabBar))
                                    .rounded_tl(round(first))
                                    .rounded_tr(round(if row { last } else { first }))
                            })
                            .children(self.strips.get(&pane).cloned()),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_body(pane, owner, window, cx))
                    .when(self.target == Some(DropTarget::Body(pane)), |el| {
                        el.child(drop_zone("drop-zone-body", |zone| zone))
                    }),
            )
            .into_any_element()
    }
}

impl Render for PaneLayoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (panes, direction, ratio, owner) = {
            let m = self.app.read(cx).model();
            let layout = &m.chat.layout;
            let panes: Vec<(PaneId, Option<Content>)> = layout
                .panes()
                .iter()
                .map(|pane| {
                    let front = layout.front_tab(pane).map(|tab| tab.content.clone());
                    (pane.id, front)
                })
                .collect();
            (
                panes,
                layout.split_direction(),
                layout.split_ratio(),
                m.stage_owner(),
            )
        };
        self.bodies
            .retain(|id, _| panes.iter().any(|(pane, _)| pane == id));
        for (pane, front) in &panes {
            if let Some(content) = front {
                self.sync_body(*pane, content, window, cx);
            }
        }

        self.shown = true;

        let row = direction == SplitDirection::Row;
        let split = panes.len() > 1;
        let chosen = ratio;
        let ratio = fitting_ratio(chosen, self.canvas.get().size, direction);
        // The canvas is known once it is laid out, and only then whether the split fits it.
        let this = cx.weak_entity();
        let refit = canvas(
            move |bounds, window, cx| {
                if fitting_ratio(chosen, bounds.size, direction) != ratio {
                    window.defer(cx, move |_, cx| {
                        let _ = this.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let views: Vec<AnyElement> = panes
            .iter()
            .enumerate()
            .map(|(ix, (pane, _))| {
                let view = self.render_pane(*pane, owner, window, cx);
                let place = div().relative().min_w_0().min_h_0();
                let place = match (split && ix == 0, row) {
                    (true, true) => place.flex_none().h_full().w(relative(ratio)),
                    (true, false) => place.flex_none().w_full().h(relative(ratio)),
                    (false, true) => place.flex_1().h_full(),
                    (false, false) => place.flex_1().w_full(),
                };
                place.child(view).into_any_element()
            })
            .collect();

        div()
            .id("pane-layout")
            .debug_selector(|| "pane-layout".to_string())
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .map(|el| if row { el.flex_row() } else { el.flex_col() })
            .child(measure(&self.canvas))
            .children(views)
            .when(split, |el| {
                el.child(refit)
                    .child(self.render_divider(direction, ratio, cx))
            })
            .children(match self.target {
                Some(DropTarget::Edge(side)) => Some(edge_zone(side)),
                _ => None,
            })
    }
}

fn length_along(canvas: Size<Pixels>, direction: SplitDirection) -> f32 {
    match direction {
        SplitDirection::Row => canvas.width.into(),
        SplitDirection::Column => canvas.height.into(),
    }
}

/// The share of this canvas the first of two panes has: the chosen one as far as it leaves both
/// their least. A canvas without room for that is shared as it was chosen.
fn fitting_ratio(chosen: f32, canvas: Size<Pixels>, direction: SplitDirection) -> f32 {
    let length = length_along(canvas, direction);
    divider_ratio(chosen * length, length, direction).unwrap_or(chosen)
}

/// What stands beside the stage, on a canvas that lets nothing through.
fn on_canvas(view: impl IntoElement) -> impl IntoElement {
    div().flex_none().w_full().bg(theme::canvas()).child(view)
}

/// What is behind a pane's strip of tabs, which lets its ground through. The desktop shows through
/// both unless the pane has the stage. Then the strip is as solid as the stage: a frame of a video
/// that is late must not show the desktop, and nothing around it either.
fn strip_ground(has_stage: bool) -> gpui::Hsla {
    if has_stage || !theme::see_through() {
        theme::canvas().into()
    } else {
        gpui::transparent_black()
    }
}

/// A pane's view, this much of it, on the canvas.
fn fading(view: impl IntoElement, there: f32) -> AnyElement {
    let view = shifted(view, down(0.0), there);
    div()
        .size_full()
        .bg(theme::ground(Ground::Page))
        .child(view)
        .into_any_element()
}

/// What a tab looks like in `pane`'s strip.
fn describe_tab(app: &ClientApp, pane: &Pane, tab: &Tab) -> TabItem {
    let m = app.model();
    let layout = &m.chat.layout;
    let mut call = None;
    let mut heard = false;
    let icon = match &tab.content {
        Content::Chat(channel) => {
            call = m.dm_call(channel).map(|call| match call {
                DmCall::Live => TabCall::Live,
                DmCall::Joined => TabCall::Joined,
            });
            channel_picture(app, channel).map_or(TabIcon::Glyph(Icon::Message), TabIcon::Picture)
        }
        Content::Streams(_) => TabIcon::Glyph(Icon::Video),
        Content::Profile(client) => app
            .avatar_for_client(client)
            .map_or(TabIcon::Glyph(Icon::User), TabIcon::Picture),
        Content::Files(_) => TabIcon::Glyph(Icon::Files),
        Content::ServerTraffic => TabIcon::Glyph(Icon::UsersGroup),
        Content::ChannelDetails(_) => TabIcon::Glyph(Icon::InfoCircle),
        Content::ServerSummary => TabIcon::Glyph(Icon::Server),
        Content::Bans => TabIcon::Glyph(Icon::Ban),
        Content::ServerSettings => TabIcon::Glyph(Icon::Settings),
        Content::ConnectionInfo => TabIcon::Glyph(Icon::Activity),
        Content::Activity(room) => {
            heard = m.plays_in_background(room);
            let activity = m
                .activities
                .room(room)
                .map(|room| room.activity_id.as_str());
            TabIcon::Glyph(activity_icon(activity.unwrap_or_default()))
        }
    };
    let group = layout.is_group_tab(tab.id);
    TabItem {
        active: pane.active == Some(tab.id),
        preview: pane.preview == Some(tab.id),
        pinned: tab.pinned,
        unread: m.is_tab_unread(tab.id),
        call,
        heard,
        group,
        narrow: matches!(tab.content, Content::Streams(_)),
        closable: layout.can_close(tab.id),
        pinnable: !group,
        ..TabItem::new(tab.id.0, m.tab_title(&tab.content), icon)
    }
}

/// A channel's own icon, or the picture of the one other person in a direct chat.
pub(crate) fn channel_picture(
    app: &ClientApp,
    channel: &ChannelId,
) -> Option<std::sync::Arc<gpui::RenderImage>> {
    let m: &ClientModel = app.model();
    let info = m
        .core
        .directory
        .channels
        .iter()
        .find(|c| &c.id == channel)?;
    if let Some(icon) = &info.icon {
        return app.avatar_for_source(icon);
    }
    if !m.is_dm_channel(channel) {
        return None;
    }
    match pylon_client_state::call::dm_others(info, m.self_id()).as_slice() {
        [one] => app.avatar_for_client(one),
        _ => None,
    }
}

/// What the Streams tab shows while the stage is open in its own pop-out window.
fn popped_out_placeholder(app: Entity<ClientApp>) -> AnyElement {
    let app_focus = app.clone();
    let app_dock = app;
    div()
        .id("stage-popped-out-placeholder")
        .debug_selector(|| "stage-popped-out-placeholder".to_string())
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(theme::gradient_surface())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(theme::SPACE_3))
        .child(icon(Icon::ExternalLink, px(40.0), theme::text_3()))
        .child(
            div()
                .text_size(px(theme::TEXT_MD))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_2())
                .child("Video is open in a separate window"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .child(
                    div()
                        .id("stage-focus-pop-out-wrap")
                        .debug_selector(|| "stage-focus-pop-out-btn".to_string())
                        .child(
                            Button::new("stage-focus-pop-out-btn", "Focus window")
                                .icon(Icon::ExternalLink)
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Md)
                                .on_click(move |_, cx| {
                                    app_focus
                                        .update(cx, |app, cx| app.act(Action::FocusPopOut, cx));
                                }),
                        ),
                )
                .child(
                    div()
                        .id("stage-dock-back-wrap")
                        .debug_selector(|| "stage-dock-back-btn".to_string())
                        .child(
                            Button::new("stage-dock-back-btn", "Dock back")
                                .icon(Icon::ArrowBackUp)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Md)
                                .on_click(move |_, cx| {
                                    app_dock.update(cx, |app, cx| app.act(Action::DockStage, cx));
                                }),
                        ),
                ),
        )
        .into_any_element()
}

/// What the stage's tab shows while the call is only on its way.
fn no_stage(phase: &CallPhase) -> AnyElement {
    let says = match phase {
        CallPhase::Joining { .. } => "Joining…",
        CallPhase::Switching { .. } => "Switching call…",
        _ => "",
    };
    div()
        .debug_selector(|| "no-stage".to_string())
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(theme::gradient_surface())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(theme::TEXT_MD))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_2())
        .child(says)
        .into_any_element()
}

fn drop_zone(selector: &'static str, place: impl FnOnce(gpui::Div) -> gpui::Div) -> AnyElement {
    const FADES: Pace = Pace::Curve(Duration::from_millis(120), EASE_OUT);
    let comes = Enter {
        from: gpui::Point::default(),
        opacity: FADES,
        place: FADES,
    };
    let zone = div()
        .debug_selector(move || selector.to_string())
        .absolute()
        .inset_0()
        .m(px(DROP_ZONE_MARGIN))
        .rounded(px(theme::RADIUS_XL))
        .border_1()
        .border_color(gpui::Hsla::from(theme::primary()).opacity(0.55))
        .bg(gpui::Hsla::from(theme::primary()).opacity(0.14));
    appears(place(zone), selector, comes, Moves::Tabs).into_any_element()
}

/// The half of the canvas a split toward `side` gives the dragged tab.
fn edge_zone(side: Side) -> AnyElement {
    let half = relative(0.5);
    match side {
        Side::Left => drop_zone("drop-zone-left", |zone| zone.right(half)),
        Side::Right => drop_zone("drop-zone-right", |zone| zone.left(half)),
        Side::Top => drop_zone("drop-zone-top", |zone| zone.bottom(half)),
        Side::Bottom => drop_zone("drop-zone-bottom", |zone| zone.top(half)),
    }
}

#[cfg(test)]
mod tests {
    use gpui::point;
    use pylon_call_api::InterfaceSettings;
    use pylon_client_state::chat::layout::{GroupTab, MAX_SPLIT_RATIO, MIN_PANE_WIDTH};
    use pylon_ui::motion::{MotionSwitches, set_motion};

    use super::*;
    use crate::views::test_window::{
        ANA, DM_MIA, GAMES, GENERAL, MIA, TestWindow, chat, client_of, connected, id_of, join,
        open, open_sized, watch,
    };

    fn streams(channel: u64) -> Content {
        Content::Streams(id_of(channel))
    }

    fn files(channel: u64) -> Content {
        Content::Files(id_of(channel))
    }

    /// One pane with General and Games pinned, Games in front.
    fn two_tabs(cx: &mut gpui::TestAppContext) -> TestWindow<'_> {
        let mut w = open(connected(), cx);
        for channel in [GENERAL, GAMES] {
            w.tab(TabAction::OpenChat(id_of(channel)));
            let tab = w.tab_of(&chat(channel));
            w.tab(TabAction::Pin(tab));
        }
        w
    }

    /// Games in the first pane, General in one of its own on this side.
    fn split(side: Side, cx: &mut gpui::TestAppContext) -> TestWindow<'_> {
        let mut w = two_tabs(cx);
        let tab = w.tab_of(&chat(GENERAL));
        w.tab(TabAction::Split { tab, side });
        w
    }

    #[gpui::test]
    fn a_strips_clicks_activate_pin_unpin_and_close(cx: &mut gpui::TestAppContext) {
        let mut w = two_tabs(cx);
        let general = w.tab_name(&chat(GENERAL));
        w.click(&general);
        assert_eq!(w.fronts(), [chat(GENERAL)]);

        // Its buttons are there while it is pointed at.
        let id = w.tab_of(&chat(GENERAL));
        w.click(&format!("tab-pin-{}", id.0));
        assert!(!w.layout().tab(id).expect("still there").pinned);
        w.click(&format!("tab-pin-{}", id.0));
        assert!(w.layout().tab(id).expect("still there").pinned);

        w.click(&format!("tab-close-{}", id.0));
        assert!(w.layout().tab(id).is_none());
        assert_eq!(w.fronts(), [chat(GAMES)]);
    }

    #[gpui::test]
    fn a_double_click_keeps_a_preview_and_a_middle_click_closes_it(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        let id = w.tab_of(&chat(GENERAL));
        assert!(!w.layout().tab(id).expect("open").pinned);
        let name = w.tab_name(&chat(GENERAL));
        w.double_click(&name);
        assert!(w.layout().tab(id).expect("open").pinned);
        let at = w.at(&name);
        w.click_at(at, MouseButton::Middle, 1);
        assert!(w.layout().tab(id).is_none());
    }

    #[gpui::test]
    fn a_tabs_menu_offers_what_the_model_says_and_does_it(cx: &mut gpui::TestAppContext) {
        let mut w = two_tabs(cx);
        let general = w.tab_name(&chat(GENERAL));
        w.right_click(&general);
        let id = w.tab_of(&chat(GENERAL));
        assert_eq!(w.model(|m| m.ui.open_menu.clone()), Some(OpenMenu::Tab(id)));
        // Unpin, Close, Close Others, Close to the Right, Split Right, Split Down.
        w.keys("up up enter");
        assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
        assert_eq!(w.fronts(), [chat(GAMES), chat(GENERAL)]);
        assert_eq!(w.layout().split_direction(), SplitDirection::Row);
    }

    #[gpui::test]
    fn no_split_is_offered_on_a_canvas_without_room_for_two(cx: &mut gpui::TestAppContext) {
        let mut w = open_sized(connected(), 720.0, 480.0, cx);
        for channel in [GENERAL, GAMES] {
            w.tab(TabAction::OpenChat(id_of(channel)));
            let tab = w.tab_of(&chat(channel));
            w.tab(TabAction::Pin(tab));
        }
        let general = w.tab_name(&chat(GENERAL));
        w.right_click(&general);
        w.keys("up enter");
        // The last item is Close to the Right: Games is gone, nothing is split.
        assert_eq!(w.fronts(), [chat(GENERAL)]);
    }

    #[gpui::test]
    fn a_tab_dragged_to_an_edge_lights_the_zone_and_splits_there(cx: &mut gpui::TestAppContext) {
        for (side, zone, fronts) in [
            (Side::Right, "drop-zone-right", [chat(GAMES), chat(GENERAL)]),
            (Side::Left, "drop-zone-left", [chat(GENERAL), chat(GAMES)]),
            (
                Side::Bottom,
                "drop-zone-bottom",
                [chat(GAMES), chat(GENERAL)],
            ),
        ] {
            let mut w = two_tabs(cx);
            let name = w.tab_name(&chat(GENERAL));
            let from = w.at(&name);
            let canvas = w.bounds("pane-layout").expect("the canvas");
            let to = match side {
                Side::Right => point(canvas.right() - px(40.0), canvas.center().y),
                Side::Left => point(canvas.left() + px(40.0), canvas.center().y),
                _ => point(canvas.center().x, canvas.bottom() - px(40.0)),
            };
            w.press_and_drag(from, to);
            assert!(w.shows(zone), "{zone}");
            assert!(w.model(|m| m.ui.tab_drag.is_some()));
            w.release(to);
            assert!(!w.shows(zone));
            assert!(w.model(|m| m.ui.tab_drag.is_none()));
            assert_eq!(w.fronts(), fronts);
            assert_eq!(w.layout().split_direction(), side.direction());
        }
    }

    #[gpui::test]
    fn a_tab_dropped_in_the_middle_or_let_go_by_escape_stays(cx: &mut gpui::TestAppContext) {
        let mut w = two_tabs(cx);
        let before = w.layout();
        let name = w.tab_name(&chat(GENERAL));
        let from = w.at(&name);
        let canvas = w.bounds("pane-layout").expect("the canvas");
        w.press_and_drag(from, canvas.center());
        w.release(canvas.center());
        assert_eq!(w.layout(), before);
        assert!(w.model(|m| m.ui.tab_drag.is_none()));

        let edge = point(canvas.right() - px(40.0), canvas.center().y);
        w.press_and_drag(from, edge);
        assert!(w.shows("drop-zone-right"));
        w.keys("escape");
        assert!(!w.shows("drop-zone-right"));
        w.release(edge);
        assert_eq!(w.layout(), before);
        assert!(w.model(|m| m.ui.tab_drag.is_none()));
    }

    #[gpui::test]
    fn a_tab_goes_to_the_other_pane_by_its_strip_or_its_view(cx: &mut gpui::TestAppContext) {
        let mut w = split(Side::Right, cx);
        let [first, second] = w.pane_ids()[..] else {
            panic!("two panes");
        };
        w.tab(TabAction::FocusPane(first));
        w.tab(TabAction::OpenFiles(id_of(GAMES)));
        let tab = w.tab_of(&files(GAMES));
        w.tab(TabAction::Pin(tab));

        // Over the other pane's view that view is lit; the tab becomes its last.
        let name = w.tab_name(&files(GAMES));
        let from = w.at(&name);
        let view = w.bounds(&format!("pane-{}", second.0)).expect("the pane");
        w.press_and_drag(from, view.center());
        assert!(w.shows("drop-zone-body"));
        w.release(view.center());
        let there = |w: &TestWindow<'_>, pane: PaneId| -> Vec<Content> {
            let layout = w.layout();
            let tabs = &layout.pane(pane).expect("the pane").tabs;
            tabs.iter()
                .filter_map(|&tab| layout.tab(tab))
                .map(|tab| tab.content.clone())
                .collect()
        };
        assert_eq!(there(&w, second), [chat(GENERAL), files(GAMES)]);

        // Over the first tab of the other strip it goes before that one.
        w.tab(TabAction::FocusPane(first));
        w.tab(TabAction::OpenProfile(client_of(MIA)));
        let profile = Content::Profile(client_of(MIA));
        let name = w.tab_name(&profile);
        let from = w.at(&name);
        let general = w.tab_name(&chat(GENERAL));
        let over = w.bounds(&general).expect("General's tab");
        let to = point(over.left() + px(10.0), over.center().y);
        w.press_and_drag(from, to);
        assert!(!w.shows("drop-zone-body"));
        w.release(to);
        assert_eq!(there(&w, second), [profile, chat(GENERAL), files(GAMES)]);
    }

    #[gpui::test]
    fn the_divider_follows_the_pointer_and_leaves_both_panes_their_least(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = split(Side::Right, cx);
        let canvas = w.bounds("pane-layout").expect("the canvas");
        let width = f32::from(canvas.size.width);
        let from = w.at("pane-divider");
        let to = canvas.left() + px(width * 0.6);
        w.press_and_drag(from, point(to, from.y));
        assert!((w.layout().split_ratio() - 0.6).abs() < 0.01);
        // What was drawn is where the pointer is, in the same frame.
        let first = w.pane_ids()[0];
        let pane = w.bounds(&format!("pane-{}", first.0)).expect("the pane");
        assert!((f32::from(pane.right() - to)).abs() <= 1.0);

        w.drag_to(point(canvas.right(), from.y));
        let most = MAX_SPLIT_RATIO.min(1.0 - MIN_PANE_WIDTH / width);
        assert!((w.layout().split_ratio() - most).abs() < 0.001);
        w.drag_to(point(canvas.left(), from.y));
        let least = MIN_PANE_WIDTH / width;
        assert!((w.layout().split_ratio() - least).abs() < 0.001);
        w.release(point(canvas.left(), from.y));
        w.cx.simulate_mouse_move(canvas.center(), None, Default::default());
        assert!((w.layout().split_ratio() - least).abs() < 0.001);
    }

    #[gpui::test]
    fn two_panes_keep_their_least_when_the_canvas_gets_narrower(cx: &mut gpui::TestAppContext) {
        let mut w = split(Side::Right, cx);
        let [first, second] = w.pane_ids()[..] else {
            panic!("two panes");
        };
        let canvas = |w: &mut TestWindow<'_>| w.bounds("pane-layout").expect("the canvas").size;
        for wish in [0.0, 1.0] {
            w.cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
            w.tab(TabAction::SetSplit(wish));
            let chosen = w.layout().split_ratio();
            w.cx.simulate_resize(gpui::size(px(920.0), px(800.0)));
            w.cx.run_until_parked();
            assert!(f32::from(canvas(&mut w).width) >= 2.0 * MIN_PANE_WIDTH);
            for pane in [first, second] {
                let pane = w.bounds(&format!("pane-{}", pane.0)).expect("the pane");
                assert!(
                    f32::from(pane.size.width) >= MIN_PANE_WIDTH - 1.0,
                    "{pane:?}"
                );
            }
            let line = w.at("pane-divider").x;
            let edge = w.bounds(&format!("pane-{}", first.0)).expect("it").right();
            assert!(f32::from(line - edge).abs() <= 1.0);
            // The choice is kept for when there is room again.
            assert_eq!(w.layout().split_ratio(), chosen);
        }
    }

    #[gpui::test]
    fn the_divider_moves_on_a_canvas_too_narrow_for_two_panes_least(cx: &mut gpui::TestAppContext) {
        let mut w = split(Side::Right, cx);
        w.cx.simulate_resize(gpui::size(px(800.0), px(500.0)));
        w.cx.run_until_parked();
        let canvas = w.bounds("pane-layout").expect("the canvas");
        assert!(f32::from(canvas.size.width) < 2.0 * MIN_PANE_WIDTH);
        let from = w.at("pane-divider");
        let to = canvas.left() + canvas.size.width * 0.6;
        w.press_and_drag(from, point(to, from.y));
        assert!((w.layout().split_ratio() - 0.6).abs() < 0.01);
        assert!(f32::from(w.at("pane-divider").x - to).abs() <= 1.0);
        w.drag_to(point(canvas.right(), from.y));
        w.release(point(canvas.right(), from.y));
        assert_eq!(w.layout().split_ratio(), MAX_SPLIT_RATIO);
    }

    #[gpui::test]
    fn the_divider_between_stacked_panes_moves_up_and_down(cx: &mut gpui::TestAppContext) {
        let mut w = split(Side::Bottom, cx);
        let canvas = w.bounds("pane-layout").expect("the canvas");
        let from = w.at("pane-divider");
        let to = canvas.top() + canvas.size.height * 0.4;
        w.press_and_drag(from, point(from.x, to));
        w.release(point(from.x, to));
        assert!((w.layout().split_ratio() - 0.4).abs() < 0.01);
    }

    #[gpui::test]
    fn a_press_anywhere_in_a_pane_makes_it_the_one_things_open_into(cx: &mut gpui::TestAppContext) {
        let mut w = split(Side::Right, cx);
        let [first, second] = w.pane_ids()[..] else {
            panic!("two panes");
        };
        assert_eq!(w.layout().active_pane_id(), second);
        w.click(&format!("chat-feed-{GAMES}"));
        assert_eq!(w.layout().active_pane_id(), first);
        w.click(&format!("composer-{GENERAL}"));
        assert_eq!(w.layout().active_pane_id(), second);
    }

    #[gpui::test]
    fn each_kind_of_tab_shows_its_own_view(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        assert!(w.shows("server-traffic"));
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        assert!(w.shows(&format!("chat-feed-{GENERAL}")));
        assert!(w.shows(&format!("composer-{GENERAL}")));
        assert!(!w.shows("composer-call"), "a server channel is not called");
        assert!(!w.shows("server-traffic"));
        w.tab(TabAction::OpenFiles(id_of(GENERAL)));
        assert!(w.shows(&format!("files-tab-{GENERAL}")));
        assert!(!w.shows(&format!("composer-{GENERAL}")));
        w.tab(TabAction::OpenProfile(client_of(ANA)));
        assert!(w.shows(&format!("profile-{ANA}")));
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        assert!(w.shows(&format!("chat-feed-{DM_MIA}")));
        assert!(w.shows("composer-call"));
        w.tab(TabAction::OpenTraffic);
        assert!(w.shows("server-traffic"));
    }

    // ── Coming to the front ────────────────────────────────────────────────

    /// The next frame, `later` milliseconds on. Says whether anybody had asked for it.
    fn frame(later: u64, w: &mut TestWindow<'_>) -> bool {
        w.cx.executor().advance_clock(Duration::from_millis(later));
        let asked = w.cx.update(|window, cx| window.simulate_next_frame(cx));
        w.cx.run_until_parked();
        asked > 0
    }

    /// Whether something moves for 200 ms from now on, and then nothing.
    #[track_caller]
    fn fades(w: &mut TestWindow<'_>) -> bool {
        let first = frame(50, w);
        for _ in 0..3 {
            assert_eq!(frame(50, w), first);
        }
        assert!(!frame(16, w), "still moving after 200 ms");
        first
    }

    #[gpui::test]
    fn a_zone_where_a_tab_may_be_dropped_fades_in_and_takes_the_tab_at_once(
        cx: &mut gpui::TestAppContext,
    ) {
        for on in [true, false] {
            let switches = MotionSwitches {
                tabs: on,
                ..MotionSwitches::ALL_ON
            };
            cx.update(|cx| set_motion(switches, cx));
            let mut w = open(connected(), cx);
            for channel in [GENERAL, GAMES] {
                w.tab(TabAction::OpenChat(id_of(channel)));
                let tab = w.tab_of(&chat(channel));
                w.tab(TabAction::Pin(tab));
            }
            frame(1000, &mut w);
            frame(16, &mut w);
            assert!(!frame(16, &mut w));
            let from = w.at(&w.tab_name(&chat(GAMES)));
            let pane = w.pane_ids()[0];
            let pane = w.bounds(&format!("pane-{}", pane.0)).expect("the pane");
            let edge = point(pane.right() - px(20.0), pane.center().y);
            w.press_and_drag(from, edge);
            assert!(w.shows("drop-zone-right"));
            // What the tab was over on its way there has come to its end; the zone starts anew.
            assert_eq!(frame(100, &mut w), on);
            frame(1000, &mut w);
            frame(16, &mut w);
            assert!(!frame(16, &mut w));
            w.release(edge);
            assert_eq!(w.layout().panes().len(), 2);
        }
    }

    #[gpui::test]
    fn a_view_fades_in_when_another_takes_its_place_and_only_then(cx: &mut gpui::TestAppContext) {
        for on in [true, false] {
            let switches = MotionSwitches {
                switch_views: on,
                ..MotionSwitches::ALL_ON
            };
            cx.update(|cx| set_motion(switches, cx));
            let mut w = open(connected(), cx);
            assert!(w.shows("server-traffic"));
            assert!(!fades(&mut w), "it opened with the window");
            for action in [
                TabAction::OpenChat(id_of(GENERAL)),
                TabAction::OpenFiles(id_of(GENERAL)),
                TabAction::OpenProfile(client_of(MIA)),
                TabAction::OpenTraffic,
                TabAction::OpenChat(id_of(GAMES)),
            ] {
                w.tab(action.clone());
                assert_eq!(fades(&mut w), on, "{action:?}");
            }
            // The tab stops being a preview, and is gone to where it is already: the same view.
            let tab = w.tab_of(&chat(GAMES));
            w.tab(TabAction::Pin(tab));
            assert!(!fades(&mut w));
            w.tab(TabAction::OpenChat(id_of(GAMES)));
            assert!(!fades(&mut w));
        }
    }

    #[gpui::test]
    fn the_settings_say_what_moves_and_leave_what_the_system_wishes(cx: &mut gpui::TestAppContext) {
        use pylon_ui::motion::motion_switches;

        let quiet = MotionSwitches {
            system_reduces: true,
            ..MotionSwitches::ALL_ON
        };
        cx.update(|cx| set_motion(quiet, cx));
        let w = open(connected(), cx);
        let mut settings = w.model(|m| (*m.core.settings).clone());
        settings.motion.tabs = false;
        w.app.update(w.cx, |app, cx| {
            let settings = std::sync::Arc::new(settings);
            app.hear_core_for_test(pylon_call_api::ClientEvent::Settings(settings), cx);
        });
        let now = w.cx.update(|_, cx| motion_switches(cx));
        assert_eq!(
            now,
            Some(MotionSwitches {
                tabs: false,
                ..quiet
            })
        );
    }

    #[gpui::test]
    fn a_fading_view_has_its_place_from_its_first_frame(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        w.tab(TabAction::OpenFiles(id_of(GENERAL)));
        let name = format!("files-tab-{GENERAL}");
        let first = w.bounds(&name).expect("the files");
        frame(1000, &mut w);
        frame(16, &mut w);
        assert_eq!(w.bounds(&name), Some(first));
    }

    #[gpui::test]
    fn a_previewed_chat_that_becomes_the_calls_chat_does_not_fade(cx: &mut gpui::TestAppContext) {
        // Leave user-join off so the sidebar's 200 ms joined-channel highlight does not overlap
        // the 200 ms view-fade window we are testing against the 180 ms dock voice strip.
        cx.update(|cx| {
            set_motion(
                MotionSwitches {
                    user_join: false,
                    ..MotionSwitches::ALL_ON
                },
                cx,
            )
        });
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        fades(&mut w);
        let call = pylon_call_api::CallState {
            phase: CallPhase::Connected {
                channel: id_of(GENERAL),
            },
            ..Default::default()
        };
        w.app.update(w.cx, |app, cx| {
            app.hear_core_for_test(pylon_call_api::ClientEvent::Call(call), cx);
        });
        w.cx.run_until_parked();
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        let tab = w.tab_of(&chat(GENERAL));
        assert!(w.layout().is_group_tab(tab), "it is the call's now");
        // The voice strip rises into the dock for 180 ms, a view that comes fades for 200.
        assert!(frame(185, &mut w));
        assert!(!frame(14, &mut w));
    }

    // ── The stage ──────────────────────────────────────────────────────────

    /// In General with mia's screen on, the group's Streams tab in front.
    fn in_call(cx: &mut gpui::TestAppContext) -> TestWindow<'_> {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let mut w = open(model, cx);
        w.act(Action::SelectStage);
        w
    }

    fn within(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
        inner.left() >= outer.left()
            && inner.right() <= outer.right()
            && inner.top() >= outer.top()
            && inner.bottom() <= outer.bottom()
    }

    #[gpui::test]
    fn the_stage_is_in_the_pane_with_the_streams_tab_and_goes_with_it(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = in_call(cx);
        let tile = format!("stage-tile-{MIA}-screen");
        assert!(w.shows("stage-in-pane"));
        assert!(w.shows(&tile));
        assert_eq!(w.model(|m| m.laid_out().len()), 1);

        // Behind the chat it is mounted nowhere and nothing is laid out.
        let name = w.tab_name(&chat(GENERAL));
        w.click(&name);
        assert!(!w.shows("stage-in-pane"));
        assert!(!w.shows(&tile));
        assert!(w.model(|m| m.laid_out().is_empty()));

        // Beside the chat it is in its own pane, tile and all.
        let tab = w.tab_of(&streams(GENERAL));
        w.tab(TabAction::Split {
            tab,
            side: Side::Right,
        });
        let [first, second] = w.pane_ids()[..] else {
            panic!("two panes");
        };
        let pane = |w: &mut TestWindow<'_>, id: PaneId| {
            w.bounds(&format!("pane-{}", id.0)).expect("the pane")
        };
        let at = w.bounds(&tile).expect("the tile");
        assert!(within(pane(&mut w, second), at));

        // The tile moves with the divider in the frame that moves it.
        let from = w.at("pane-divider");
        let mut x = from.x;
        w.press_and_drag(from, from + point(px(20.0), px(0.0)));
        for _ in 0..5 {
            x += px(30.0);
            w.drag_to(point(x, from.y));
            let (at, there) = (w.bounds(&tile).expect("the tile"), pane(&mut w, second));
            assert!(within(there, at));
            assert!((f32::from(at.left() - there.left()) - theme::STAGE_PADDING).abs() < 1.5);
        }
        w.release(point(x, from.y));

        // Dragged to the other pane, it is there.
        let name = w.tab_name(&streams(GENERAL));
        let from = w.at(&name);
        let to = pane(&mut w, first).center();
        w.press_and_drag(from, to);
        w.release(to);
        assert_eq!(w.layout().panes().len(), 1);
        assert!(w.shows("stage-in-pane"));
        let at = w.bounds(&tile).expect("the tile");
        assert!(within(pane(&mut w, first), at));
    }

    #[gpui::test]
    fn the_settings_and_leaving_take_the_stage_away(cx: &mut gpui::TestAppContext) {
        let mut w = in_call(cx);
        w.act(Action::OpenSettings(
            pylon_client_state::SettingsTab::General,
        ));
        assert!(!w.shows("stage-in-pane"));
        assert!(w.model(|m| m.laid_out().is_empty()));
        w.act(Action::CloseSettings);
        assert!(w.shows("stage-in-pane"));
        w.app.update(w.cx, |app, cx| {
            app.host(
                pylon_client_state::HostChange::Window(pylon_client_state::WindowHost {
                    minimised: true,
                    fullscreen: false,
                    focused: false,
                }),
                cx,
            );
        });
        assert!(w.model(|m| m.laid_out().is_empty()));
    }

    #[gpui::test]
    fn the_stage_alone_fills_the_window_and_escape_brings_the_panes_back(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = in_call(cx);
        w.act(Action::ToggleFullscreen);
        assert!(w.shows("stage-alone"));
        assert!(!w.shows("stage-in-pane"));
        assert!(!w.shows("window-header"));
        assert!(!w.shows("rail"));
        let tile = w
            .bounds(&format!("stage-tile-{MIA}-screen"))
            .expect("the tile");
        let window = w.cx.update(|window, _| window.viewport_size());
        assert_eq!(tile.size, window);
        w.unfocus();
        w.keys("escape");
        assert!(!w.shows("stage-alone"));
        assert!(w.shows("stage-in-pane"));
        assert!(w.shows("window-header"));
    }

    #[gpui::test]
    fn a_direct_calls_bar_holds_the_stage_when_grown_and_the_streams_tab_when_that_is_in_front(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected();
        join(&mut model, DM_MIA);
        watch(&mut model, &[MIA]);
        let mut settings = (*model.core.settings).clone();
        settings.interface = InterfaceSettings {
            call_bar_expanded: true,
            ..settings.interface
        };
        let _ = model.event(
            pylon_call_api::ClientEvent::Settings(std::sync::Arc::new(settings)),
            Instant::now(),
        );
        let mut w = open(model, cx);
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        assert!(w.shows("call-bar"));
        assert!(w.shows("stage-in-call-bar"));
        assert!(w.shows(&format!("composer-{DM_MIA}")));
        let bar = w.bounds("stage-in-call-bar").expect("the bar's stage");
        let tile = w
            .bounds(&format!("stage-tile-{MIA}-screen"))
            .expect("the tile");
        assert!(within(bar, tile));
        assert!(w.model(|m| {
            m.chat
                .layout
                .connected()
                .is_some_and(|group| m.chat.layout.tab(group.tab(GroupTab::Chat)).is_some())
        }));

        // The Streams tab has it instead, once, and the chat beside it a slim bar.
        let tab = w.tab_of(&streams(DM_MIA));
        w.tab(TabAction::Split {
            tab,
            side: Side::Right,
        });
        assert!(w.shows("stage-in-pane"));
        assert!(!w.shows("stage-in-call-bar"));
        assert!(w.shows("call-bar"));
        assert!(!w.shows("call-bar-expand"));
    }

    #[gpui::test]
    fn the_streams_tab_is_an_opaque_page_while_the_call_is_changing(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let _ = model.act(Action::SelectStage, now);
        let _ = model.event(
            pylon_call_api::ClientEvent::Call(pylon_call_api::CallState {
                phase: CallPhase::Switching {
                    from: id_of(GENERAL),
                    to: id_of(GAMES),
                },
                ..Default::default()
            }),
            now,
        );
        let mut w = open(model, cx);
        assert!(w.shows("no-stage"));
        assert!(w.model(|m| m.stage_owner().is_none()));
        assert!(w.model(|m| m.laid_out().is_empty()));
        assert!(!w.shows("stage-in-pane"));
        assert!(!w.shows(&format!("stage-tile-{MIA}-screen")));
    }

    #[gpui::test]
    fn popped_out_streams_tab_shows_placeholder_with_focus_and_dock_buttons(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let mut w = open(model, cx);
        w.act(Action::SelectStage);
        assert!(w.shows("stage-in-pane"));

        w.act(Action::PopOutStage);
        assert_eq!(w.model(|m| m.stage_owner()), Some(StageOwner::PoppedOut));
        assert!(w.shows("stage-popped-out-placeholder"));
        assert!(w.shows("stage-focus-pop-out-btn"));
        assert!(w.shows("stage-dock-back-btn"));
        assert!(!w.shows("stage-in-pane"));
        assert!(!w.shows(&format!("stage-tile-{MIA}-screen")));

        w.click("stage-dock-back-btn");
        assert!(!w.model(|m| m.ui.popped_out));
        assert!(!w.shows("stage-popped-out-placeholder"));
        assert!(w.shows("stage-in-pane"));
    }

    #[gpui::test]
    fn streams_tab_menu_offers_pop_out_and_dock_back(cx: &mut gpui::TestAppContext) {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let mut w = open(model, cx);
        w.act(Action::SelectStage);
        let tab_label = w.tab_name(&streams(GENERAL));

        w.right_click(&tab_label);
        assert!(w.shows("pop-out"));
        assert!(!w.shows("dock-back"));
        w.click("pop-out");
        assert!(w.model(|m| m.ui.popped_out));
        assert!(w.shows("stage-popped-out-placeholder"));

        w.right_click(&tab_label);
        assert!(w.shows("dock-back"));
        assert!(!w.shows("pop-out"));
        w.click("dock-back");
        assert!(!w.model(|m| m.ui.popped_out));
        assert!(w.shows("stage-in-pane"));
    }
}
