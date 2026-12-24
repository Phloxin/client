//! Everything that moves by itself: the switches for it, the curves and springs it follows, and the
//! forms a movement has: an element that appears, a number on its way to another, things that arrive
//! in a list.
//!
//! The times are of the executor's clock (`cx.background_executor().now()`), read once for each
//! frame. Whoever has something under way asks for the next frame, and stops when it is over: an
//! animation draws the whole window each time. A movement never delays what it shows: what appears
//! takes clicks in its first frame, where it is drawn.

#[cfg(test)]
mod tests;

use std::{collections::HashMap, hash::Hash, time::Duration};

use gpui::{
    Along, AnyElement, App, Axis, Bounds, Div, Element, ElementId, Entity, Global, GlobalElementId,
    InspectorElementId, Instant, Interactivity, IntoElement, LayoutId, Pixels, Point, SpringConfig,
    SpringState, Window, canvas, div, point, prelude::*, px,
};

// ── The switches ───────────────────────────────────────────────────────────

/// What can be switched off by itself. The words are the settings page's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moves {
    SwitchViews,
    UserJoin,
    ChannelList,
    NewMessages,
    Overlays,
    StreamFocus,
    Tabs,
    CallBar,
    /// Follows the first switch only.
    Always,
}

/// Set by the program: at its start, and whenever the settings change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionSwitches {
    pub enabled: bool,
    pub switch_views: bool,
    pub user_join: bool,
    pub channel_list: bool,
    pub new_messages: bool,
    pub overlays: bool,
    pub stream_focus: bool,
    pub tabs: bool,
    pub call_bar: bool,
    /// The system asks for less motion: nothing moves, whatever the switches say.
    pub system_reduces: bool,
}

impl MotionSwitches {
    /// Every switch on, and a system that asks for nothing.
    pub const ALL_ON: Self = Self {
        enabled: true,
        switch_views: true,
        user_join: true,
        channel_list: true,
        new_messages: true,
        overlays: true,
        stream_focus: true,
        tabs: true,
        call_bar: true,
        system_reduces: false,
    };

    fn allow(&self, what: Moves) -> bool {
        self.enabled
            && !self.system_reduces
            && match what {
                Moves::SwitchViews => self.switch_views,
                Moves::UserJoin => self.user_join,
                Moves::ChannelList => self.channel_list,
                Moves::NewMessages => self.new_messages,
                Moves::Overlays => self.overlays,
                Moves::StreamFocus => self.stream_focus,
                Moves::Tabs => self.tabs,
                Moves::CallBar => self.call_bar,
                Moves::Always => true,
            }
    }
}

impl Global for MotionSwitches {}

pub fn set_motion(switches: MotionSwitches, cx: &mut App) {
    cx.set_global(switches);
}

/// The switches as they were set last.
pub fn motion_switches(cx: &App) -> Option<MotionSwitches> {
    cx.try_global().copied()
}

/// `false` while no switches were ever set, so a widget's test sees no motion unless it asks for it.
pub fn moves(what: Moves, cx: &App) -> bool {
    motion_switches(cx).is_some_and(|switches| switches.allow(what))
}

// ── Curves and springs ─────────────────────────────────────────────────────

/// CSS `cubic-bezier(x1, y1, x2, y2)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve(pub f32, pub f32, pub f32, pub f32);

pub const EASE: Curve = Curve(0.25, 0.1, 0.25, 1.0);
pub const EASE_IN: Curve = Curve(0.42, 0.0, 1.0, 1.0);
pub const EASE_OUT: Curve = Curve(0.0, 0.0, 0.58, 1.0);
pub const EASE_IN_OUT: Curve = Curve(0.42, 0.0, 0.58, 1.0);
/// New messages, and the line over them.
pub const SETTLE: Curve = Curve(0.2, 0.9, 0.3, 1.0);
/// Rows of the sidebar popping in.
pub const OVERSHOOT: Curve = Curve(0.34, 1.56, 0.64, 1.0);
/// Rows of the sidebar making room.
pub const SHIFT: Curve = Curve(0.2, 0.7, 0.2, 1.0);

impl Curve {
    /// How far the movement is when `t` of its time has gone. 0 and 1 are exact; between them the
    /// result may lie outside 0..1, where the curve overshoots.
    pub fn at(self, t: f32) -> f32 {
        if t.is_nan() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        let Self(x1, y1, x2, y2) = self;
        bezier(y1, y2, solve(x1, x2, t))
    }
}

/// One coordinate of a curve from 0 to 1 whose two control points are `a` and `b`.
fn bezier(a: f32, b: f32, s: f32) -> f32 {
    let rest = 1.0 - s;
    3.0 * rest * rest * s * a + 3.0 * rest * s * s * b + s * s * s
}

/// Where on the curve its x is `x`: by Newton's steps, and where the curve is too flat for them by
/// halving.
fn solve(x1: f32, x2: f32, x: f32) -> f32 {
    const NEAR: f32 = 1e-6;
    let mut s = x;
    for _ in 0..8 {
        let off = bezier(x1, x2, s) - x;
        if off.abs() < NEAR {
            return s;
        }
        let rest = 1.0 - s;
        let slope = 3.0 * rest * rest * x1 + 6.0 * rest * s * (x2 - x1) + 3.0 * s * s * (1.0 - x2);
        if slope.abs() < 1e-3 {
            break;
        }
        s = (s - off / slope).clamp(0.0, 1.0);
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..24 {
        s = (low + high) / 2.0;
        if bezier(x1, x2, s) < x {
            low = s;
        } else {
            high = s;
        }
    }
    s
}

pub const SPRING: SpringConfig = SpringConfig::new(520.0, 36.0, 0.8);
pub const SPRING_SOFT: SpringConfig = SpringConfig::new(330.0, 32.0, 0.9);

/// A spring this near to its end has come to rest: a fiftieth of a pixel in a way of ten.
const AT_REST: f32 = 0.002;

/// How a movement goes on in time.
#[derive(Clone, Copy, Debug)]
pub enum Pace {
    Curve(Duration, Curve),
    Spring(SpringConfig),
}

impl Pace {
    /// How far a movement from 0 to 1 is after `elapsed`, and whether it is still on its way.
    pub fn at(self, elapsed: Duration) -> (f32, bool) {
        match self {
            Self::Curve(lasts, _) if elapsed >= lasts => (1.0, false),
            Self::Curve(lasts, curve) => {
                (curve.at(elapsed.as_secs_f32() / lasts.as_secs_f32()), true)
            }
            Self::Spring(spring) => {
                let start = SpringState::default();
                let now = spring.step(start, 1.0, elapsed.as_secs_f32());
                if spring.is_settled(now, 1.0, AT_REST) {
                    (1.0, false)
                } else {
                    (now.position, true)
                }
            }
        }
    }
}

// ── An element drawn elsewhere, or half transparent ────────────────────────

/// `child` drawn `by` from its place with this opacity, both with everything in it. Its layout is
/// `child`'s own: nothing beside it moves, and nothing measures it differently.
pub fn shifted(child: impl IntoElement, by: Point<Pixels>, opacity: f32) -> Shifted {
    Shifted {
        child: child.into_any_element(),
        by,
        style: veiled(opacity),
    }
}

/// An element of no size of its own, for its opacity.
fn veiled(opacity: f32) -> Interactivity {
    let mut style = Interactivity::new();
    if opacity < 1.0 {
        style.base_style.opacity = Some(opacity.max(0.0));
    }
    style
}

fn prepaint_shifted(
    child: &mut AnyElement,
    by: Point<Pixels>,
    style: &mut Interactivity,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_element_offset(by, |window| {
        style.prepaint(
            None,
            None,
            bounds + by,
            bounds.size,
            window,
            cx,
            |_, _, _, window, cx| child.prepaint(window, cx),
        );
    });
}

fn paint_shifted(
    child: &mut AnyElement,
    by: Point<Pixels>,
    style: &mut Interactivity,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    style.paint(
        None,
        None,
        bounds + by,
        None,
        window,
        cx,
        |_, window, cx| child.paint(window, cx),
    );
}

pub struct Shifted {
    child: AnyElement,
    by: Point<Pixels>,
    style: Interactivity,
}

impl Element for Shifted {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        prepaint_shifted(
            &mut self.child,
            self.by,
            &mut self.style,
            bounds,
            window,
            cx,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        paint_shifted(
            &mut self.child,
            self.by,
            &mut self.style,
            bounds,
            window,
            cx,
        );
    }
}

// ── An element that appears ────────────────────────────────────────────────

/// How an element appears: from where, and by which curves or springs. Its opacity goes from 0 to 1.
#[derive(Clone, Copy, Debug)]
pub struct Enter {
    pub from: Point<Pixels>,
    pub opacity: Pace,
    pub place: Pace,
}

impl Enter {
    /// Where the element is drawn after `elapsed`, its opacity, and whether it still changes.
    fn at(&self, elapsed: Duration) -> (Point<Pixels>, f32, bool) {
        let (opacity, fades) = self.opacity.at(elapsed);
        let (place, travels) = self.place.at(elapsed);
        let left = 1.0 - place;
        let by = point(self.from.x * left, self.from.y * left);
        (by, opacity.clamp(0.0, 1.0), fades || travels)
    }
}

const fn fades(millis: u64, curve: Curve) -> Enter {
    let pace = Pace::Curve(Duration::from_millis(millis), curve);
    Enter {
        from: Point {
            x: px(0.0),
            y: px(0.0),
        },
        opacity: pace,
        place: pace,
    }
}

const fn springs(x: f32, y: f32, spring: SpringConfig) -> Enter {
    Enter {
        from: Point { x: px(x), y: px(y) },
        opacity: Pace::Spring(spring),
        place: Pace::Spring(spring),
    }
}

/// Menus, popovers and panels under a button.
pub const MENU: Enter = springs(0.0, -4.0, SPRING);
/// A menu beside the entry of another that opened it.
pub const SUBMENU: Enter = {
    let pace = Pace::Curve(Duration::from_millis(270), Curve(0.2, 0.9, 0.3, 1.1));
    Enter {
        from: Point {
            x: px(-8.0),
            y: px(0.0),
        },
        opacity: pace,
        place: pace,
    }
};
/// A menu over its button, out of which it rises.
pub const MENU_ABOVE: Enter = {
    let pace = Pace::Curve(Duration::from_millis(280), Curve(0.2, 0.9, 0.3, 1.15));
    Enter {
        from: Point {
            x: px(0.0),
            y: px(6.0),
        },
        opacity: pace,
        place: pace,
    }
};
/// Dialogs, and what is under them.
pub const DIALOG: Enter = springs(0.0, 10.0, SPRING_SOFT);
pub const GROUND: Enter = fades(160, EASE_OUT);
/// Under a picture shown large.
pub const DARK_GROUND: Enter = fades(180, EASE_OUT);
pub const TOAST: Enter = springs(0.0, -18.0, SPRING);
/// A toast beside a button.
pub const SIDE_TOAST: Enter = springs(-12.0, 0.0, SPRING);
pub const TOOLTIP: Enter = fades(120, EASE_OUT);
/// A line that comes to a bar.
pub const STRIP: Enter = {
    let pace = Pace::Curve(Duration::from_millis(180), EASE);
    Enter {
        from: Point {
            x: px(0.0),
            y: px(4.0),
        },
        opacity: pace,
        place: pace,
    }
};
/// What covers the whole window.
pub const COVER: Enter = fades(180, EASE);

/// [`enter`] for where there is no context at hand.
pub fn appears(
    el: impl IntoElement,
    id: impl Into<ElementId>,
    enter: Enter,
    what: Moves,
) -> Appears {
    Appears {
        el: el.into_any_element(),
        id: id.into(),
        run: 0,
        enter,
        what,
    }
}

#[derive(IntoElement)]
pub struct Appears {
    el: AnyElement,
    id: ElementId,
    run: u64,
    enter: Enter,
    what: Moves,
}

impl Appears {
    /// Another number plays it again.
    pub fn run(mut self, run: u64) -> Self {
        self.run = run;
        self
    }
}

impl RenderOnce for Appears {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        enter(self.el, self.id, self.run, self.enter, self.what, cx)
    }
}

/// `el`, which plays `enter` once from the first frame it is drawn in. `run` tells one appearance
/// from the next (a menu opened again without a frame between). Its layout is `el`'s own in every
/// frame, and it has `el`'s place among its neighbours, an absolute one too.
///
/// It starts anew when it was missing from a frame, so it is not for what scrolls out of sight.
/// Without motion: `el` itself.
pub fn enter(
    el: impl IntoElement,
    id: impl Into<ElementId>,
    run: u64,
    enter: Enter,
    what: Moves,
    cx: &App,
) -> AnyElement {
    if !moves(what, cx) {
        return el.into_any_element();
    }
    Entering {
        id: id.into(),
        run,
        enter,
        child: el.into_any_element(),
    }
    .into_any_element()
}

struct Entering {
    id: ElementId,
    run: u64,
    enter: Enter,
    child: AnyElement,
}

/// The appearance that is shown, and since when.
struct Entered {
    run: u64,
    since: Instant,
}

impl Element for Entering {
    type RequestLayoutState = (Point<Pixels>, Interactivity);
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let now = cx.background_executor().now();
        let run = self.run;
        let since = id.map_or(now, |id| {
            window.with_element_state(id, |state: Option<Entered>, _| {
                let state = state
                    .filter(|state| state.run == run)
                    .unwrap_or(Entered { run, since: now });
                (state.since, state)
            })
        });
        let (by, opacity, moving) = self.enter.at(now.saturating_duration_since(since));
        if moving {
            window.request_animation_frame();
        }
        let layout = self.child.request_layout(window, cx);
        (layout, (by, veiled(opacity)))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (by, style): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        prepaint_shifted(&mut self.child, *by, style, bounds, window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (by, style): &mut Self::RequestLayoutState,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        paint_shifted(&mut self.child, *by, style, bounds, window, cx);
    }
}

// ── A number on its way ────────────────────────────────────────────────────

/// A CSS transition of one number: aimed at a new value it goes there from where it is.
#[derive(Clone, Copy, Debug)]
pub struct Glide {
    from: f32,
    to: f32,
    /// `None`: it rests at `to`.
    since: Option<Instant>,
}

impl Glide {
    pub fn resting(at: f32) -> Self {
        Self {
            from: at,
            to: at,
            since: None,
        }
    }

    /// Nothing changes when it is on its way to `to` already.
    pub fn aim(&mut self, to: f32, now: Instant, lasts: Duration, curve: Curve) {
        if to != self.to {
            let (from, _) = self.at(now, lasts, curve);
            *self = Self {
                from,
                to,
                since: Some(now),
            };
        }
    }

    /// The value now, and whether it is still on its way.
    pub fn at(&self, now: Instant, lasts: Duration, curve: Curve) -> (f32, bool) {
        let Some(since) = self.since else {
            return (self.to, false);
        };
        let pace = Pace::Curve(lasts, curve);
        let (gone, moving) = pace.at(now.saturating_duration_since(since));
        if moving {
            (self.from + (self.to - self.from) * gone, true)
        } else {
            (self.to, false)
        }
    }
}

/// A number on its way by a curve or by a spring. A spring that is aimed elsewhere on its way keeps
/// its speed.
#[derive(Clone, Copy, Debug)]
pub struct Swing {
    from: f32,
    speed: f32,
    to: f32,
    pace: Pace,
    /// `None`: it rests at `to`.
    since: Option<Instant>,
}

impl Swing {
    pub fn resting(at: f32) -> Self {
        Self {
            from: at,
            speed: 0.0,
            to: at,
            pace: Pace::Spring(SPRING),
            since: None,
        }
    }

    /// Nothing changes when it is on its way to `to` already.
    pub fn aim(&mut self, to: f32, now: Instant, pace: Pace) {
        if to != self.to {
            let (from, speed, _) = self.state(now);
            *self = Self {
                from,
                speed,
                to,
                pace,
                since: Some(now),
            };
        }
    }

    /// Puts it `by` further off than it is now; it goes on to where it was going.
    pub fn displace(&mut self, by: f32, now: Instant, pace: Pace) {
        let (at, speed, _) = self.state(now);
        *self = Self {
            from: at + by,
            speed,
            to: self.to,
            pace,
            since: Some(now),
        };
    }

    /// The value now, and whether it is still on its way.
    pub fn at(&self, now: Instant) -> (f32, bool) {
        let (at, _, moving) = self.state(now);
        (at, moving)
    }

    fn state(&self, now: Instant) -> (f32, f32, bool) {
        const RESTS: f32 = 0.0;
        let there = (self.to, RESTS, false);
        let Some(since) = self.since else {
            return there;
        };
        let elapsed = now.saturating_duration_since(since);
        match self.pace {
            Pace::Curve(..) => match self.pace.at(elapsed) {
                (_, false) => there,
                (gone, true) => (self.from + (self.to - self.from) * gone, RESTS, true),
            },
            Pace::Spring(spring) => {
                let start = SpringState {
                    position: self.from,
                    velocity: self.speed,
                };
                let state = spring.step(start, self.to, elapsed.as_secs_f32());
                // Measured by the way it has: a twentieth of a second at its first speed counts too.
                let way = (self.from - self.to).abs().max(self.speed.abs() / 20.0);
                if spring.is_settled(state, self.to, AT_REST * way) {
                    there
                } else {
                    (state.position, state.velocity, true)
                }
            }
        }
    }
}

/// The number kept under `id`, which goes to `to` whenever it is another than before. It stands
/// there when it is drawn for the first time, and always without motion.
pub fn swung(
    id: impl Into<ElementId>,
    to: f32,
    pace: Pace,
    what: Moves,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let now = cx.background_executor().now();
    let moves = moves(what, cx);
    let kept = window.use_keyed_state(id, cx, |_, _| Swing::resting(to));
    let (at, moving) = kept.update(cx, |swing, _| {
        if moves {
            swing.aim(to, now, pace);
        } else {
            *swing = Swing::resting(to);
        }
        swing.at(now)
    });
    if moving {
        window.request_animation_frame();
    }
    at
}

// ── The lit field of a choice ──────────────────────────────────────────────

/// Where a bar of segments and what is in it was in the frame before, and its lit field on its way.
struct LitPlaces {
    selected: Option<usize>,
    left: Swing,
    width: Swing,
    bar: Bounds<Pixels>,
    segments: Vec<Bounds<Pixels>>,
}

impl LitPlaces {
    /// The field's left edge in the bar and its width while it glides from one segment to another.
    /// `None`: it is where its segment is.
    fn glide(
        &mut self,
        selected: Option<usize>,
        window: &mut Window,
        cx: &App,
    ) -> Option<(Pixels, Pixels)> {
        let now = cx.background_executor().now();
        let known = selected
            .and_then(|ix| self.segments.get(ix))
            .filter(|at| at.size.width > px(0.0));
        let Some(at) = known.filter(|_| moves(Moves::Always, cx)) else {
            self.selected = selected;
            self.left = Swing::resting(0.0);
            self.width = Swing::resting(0.0);
            return None;
        };
        let left = f32::from(at.left() - self.bar.left());
        let width = f32::from(at.size.width);
        let moving = self.left.at(now).1 || self.width.at(now).1;
        let comes = self.selected.is_none();
        if comes || (self.selected == selected && !moving) {
            self.selected = selected;
            self.left = Swing::resting(left);
            self.width = Swing::resting(width);
            return None;
        }
        self.selected = selected;
        self.left.aim(left, now, Pace::Spring(SPRING));
        self.width.aim(width, now, Pace::Spring(SPRING));
        let ((left, slides), (width, grows)) = (self.left.at(now), self.width.at(now));
        if !slides && !grows {
            return None;
        }
        window.request_animation_frame();
        Some((px(left), px(width)))
    }
}

/// The lit field of a bar of segments, which glides to the one that is chosen. At rest the chosen
/// segment draws it itself; on its way it is [`Lit::field`], under the words of all of them.
pub struct Lit {
    places: Entity<LitPlaces>,
    selected: Option<usize>,
    glides: Option<(Pixels, Pixels)>,
}

impl Lit {
    pub fn new(
        id: impl Into<ElementId>,
        segments: usize,
        selected: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let places = window.use_keyed_state(id, cx, |_, _| LitPlaces {
            selected,
            left: Swing::resting(0.0),
            width: Swing::resting(0.0),
            bar: Bounds::default(),
            segments: Vec::new(),
        });
        let glides = places.update(cx, |places, cx| {
            places.segments.resize(segments, Bounds::default());
            places.glide(selected, window, cx)
        });
        Self {
            places,
            selected,
            glides,
        }
    }

    /// Whether this segment is to draw the field itself.
    pub fn is_on(&self, segment: usize) -> bool {
        self.selected == Some(segment) && self.glides.is_none()
    }

    /// The field on its way, without a height and a look. It goes into the bar before its segments.
    pub fn field(&self) -> Option<Div> {
        self.glides.map(|(left, width)| {
            div()
                .debug_selector(|| "segment-lit".into())
                .absolute()
                .left(left)
                .w(width)
        })
    }

    /// Goes into the bar, which has to be relative: it notes where that is.
    pub fn bar(&self) -> impl IntoElement + use<> {
        self.noted(|places, bounds| places.bar = bounds)
    }

    /// The same for each segment.
    pub fn segment(&self, segment: usize) -> impl IntoElement + use<> {
        self.noted(move |places, bounds| {
            if let Some(at) = places.segments.get_mut(segment) {
                *at = bounds;
            }
        })
    }

    fn noted(&self, note: impl Fn(&mut LitPlaces, Bounds<Pixels>) + 'static) -> AnyElement {
        let places = self.places.clone();
        canvas(
            move |bounds, _, cx| places.update(cx, |places, _| note(places, bounds)),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}

// ── Something that folds ───────────────────────────────────────────────────

const UNFOLDS: Pace = Pace::Spring(SpringConfig::new(440.0, 40.0, 0.7));
const FOLDS: Pace = Pace::Curve(Duration::from_millis(200), Curve(0.4, 0.0, 0.2, 1.0));
const COMES: Pace = Pace::Curve(Duration::from_millis(160), EASE_OUT);
const FADES: Pace = Pace::Curve(Duration::from_millis(100), EASE_IN);

/// Something that opens and closes by its height: closing is short, and what is in it is gone
/// before the gap is.
#[derive(Clone, Copy, Debug)]
pub struct Fold {
    room: Swing,
    opacity: Swing,
}

impl Fold {
    pub fn resting(open: bool) -> Self {
        let at = if open { 1.0 } else { 0.0 };
        Self {
            room: Swing::resting(at),
            opacity: Swing::resting(at),
        }
    }

    pub fn aim(&mut self, open: bool, now: Instant) {
        if open {
            self.room.aim(1.0, now, UNFOLDS);
            self.opacity.aim(1.0, now, COMES);
        } else {
            self.room.aim(0.0, now, FOLDS);
            self.opacity.aim(0.0, now, FADES);
        }
    }

    /// The share of its height that is there, its opacity, and whether they still change.
    pub fn at(&self, now: Instant) -> (f32, f32, bool) {
        let (room, folds) = self.room.at(now);
        let (opacity, fades) = self.opacity.at(now);
        (room.max(0.0), opacity, folds || fades)
    }
}

/// `child` with this share of its own height, the rest of it cut off. The height is the one it had
/// in the frame before, so what is to fold has to be drawn through this while it is open too.
pub fn room(
    child: Div,
    id: impl Into<ElementId>,
    share: f32,
    opacity: f32,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let whole = window.use_keyed_state(id, cx, |_, _| px(0.0));
    let height = *whole.read(cx);
    let measured = canvas(
        move |bounds, _, cx| whole.update(cx, |whole, _| *whole = bounds.size.height),
        |_, _, _, _| {},
    );
    div()
        .flex()
        .flex_col()
        .flex_none()
        .when(share != 1.0, |el| el.overflow_hidden().h(height * share))
        .when(opacity < 1.0, |el| el.opacity(opacity))
        .child(
            child
                .relative()
                .flex_none()
                .child(measured.absolute().inset_0().size_full()),
        )
}

// ── What gets another place ────────────────────────────────────────────────

/// Draws `child` where it was and lets it glide to where it is, when `signal` is another than in the
/// frame before. A new place without a new signal is taken at once: a scroll, a resize. `along`
/// leaves the other axis alone. Its layout is `child`'s own, and the first frame already shows it
/// where it was.
pub fn flip(
    child: impl IntoElement,
    id: impl Into<ElementId>,
    signal: u64,
    pace: Pace,
    along: Axis,
    what: Moves,
) -> Flip {
    Flip {
        child: child.into_any_element(),
        id: id.into(),
        signal,
        pace,
        along,
        what,
        stands: false,
        noted: None,
    }
}

pub struct Flip {
    child: AnyElement,
    id: ElementId,
    signal: u64,
    pace: Pace,
    along: Axis,
    what: Moves,
    stands: bool,
    noted: Option<Note>,
}

type Note = Box<dyn Fn(Bounds<Pixels>, &mut App)>;

impl Flip {
    /// Takes its new place at once in this frame, whatever the signal says.
    pub fn stands(mut self, stands: bool) -> Self {
        self.stands = stands;
        self
    }

    /// Tells where the child belongs, in every frame, however far from it the child is drawn.
    pub fn noted(mut self, note: impl Fn(Bounds<Pixels>, &mut App) + 'static) -> Self {
        self.noted = Some(Box::new(note));
        self
    }
}

/// Where the child's place was, and how far from it the child is still drawn.
struct Flipped {
    signal: u64,
    place: Pixels,
    off: Swing,
}

impl Element for Flip {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(note) = &self.noted {
            note(bounds, cx);
        }
        let now = cx.background_executor().now();
        let stands = self.stands || !moves(self.what, cx);
        let place = bounds.origin.along(self.along);
        let (signal, pace) = (self.signal, self.pace);
        let (off, moving) = id.map_or((0.0, false), |id| {
            window.with_element_state(id, |state: Option<Flipped>, _| {
                let mut off = Swing::resting(0.0);
                if let Some(before) = state.filter(|_| !stands) {
                    off = before.off;
                    if before.signal != signal && before.place != place {
                        off.displace(f32::from(before.place - place), now, pace);
                    }
                }
                (off.at(now), Flipped { signal, place, off })
            })
        });
        if moving {
            window.request_animation_frame();
        }
        let by = Point::default().apply_along(self.along, |_: Pixels| px(off));
        window.with_element_offset(by, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

// ── What arrives in a list ─────────────────────────────────────────────────

/// When things arrived, for lists that draw a row anew whenever it comes into sight.
pub struct Arrivals<K> {
    since: HashMap<K, Instant>,
    lasts: Duration,
}

impl<K: Eq + Hash> Arrivals<K> {
    pub fn new(lasts: Duration) -> Self {
        Self {
            since: HashMap::new(),
            lasts,
        }
    }

    pub fn arrive(&mut self, key: K, now: Instant) {
        self.since.insert(key, now);
    }

    /// How much of its time has gone, 0..1, while it is arriving, else `None`. A curve is not in it.
    pub fn progress(&self, key: &K, now: Instant) -> Option<f32> {
        let gone = now.saturating_duration_since(*self.since.get(key)?);
        (gone < self.lasts).then(|| gone.as_secs_f32() / self.lasts.as_secs_f32())
    }

    /// Forgets what is over; `true` while something is still on its way.
    pub fn sweep(&mut self, now: Instant) -> bool {
        let lasts = self.lasts;
        self.since
            .retain(|_, since| now.saturating_duration_since(*since) < lasts);
        !self.since.is_empty()
    }

    pub fn clear(&mut self) {
        self.since.clear();
    }
}

/// A way of `y` pixels down (up when negative), for [`Enter::from`] and [`shifted`].
pub fn down(y: f32) -> Point<Pixels> {
    point(px(0.0), px(y))
}
