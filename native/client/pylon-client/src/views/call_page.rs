// The bar over a direct chat while it has a call: who is in it, who could be rung, how long it runs,
// and the button to join or leave.

use std::{
    cell::Cell,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Axis, Context, FontWeight, Pixels, Point, SharedString, SpringConfig, Svg,
    TimedTransformation, Transformation, Window, canvas, div, prelude::*, px, size, svg,
};
use pylon_call_api::{ChannelId, ClientId};
use pylon_client_state::{
    AbsentStatus, Action, CallBarEntry, CallButtonState, Changed, call::call_bar_caption,
    chat::layout::PaneId,
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_text,
    motion::{Fold, Moves, Pace, SPRING, Swing, flip, moves, room, shifted},
    theme,
    widgets::{ButtonVariant, IconButton, PylonTooltipExt},
};

use crate::views::connection::ViewApp;

type ActionFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;
type ClickFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// How the bar grows and shrinks, and those in it find their places.
const GROWS: Pace = Pace::Spring(SpringConfig::new(420.0, 38.0, 0.8));
/// The rings that go out from somebody who is being rung, how far they go, and how often at most
/// the window is presented for them.
const RING_EVERY: Duration = Duration::from_millis(1500);
const RING_WIDTH: f32 = 7.0;
const RING_FPS: f32 = 30.0;

/// What of the bar is on its way in this frame.
#[derive(Default)]
struct OnTheWay {
    /// The opacity of those who have just come.
    coming: HashMap<ClientId, f32>,
    /// Another number whenever the places of the people change.
    places: u64,
    rings: bool,
    /// Another frame is needed.
    moving: bool,
}

/// What the bar was like in the frame before, for what moves in it.
struct BarMotion {
    in_call: bool,
    /// The bar itself, which unfolds when a call begins under the user's eyes, and folds away when
    /// it ends there.
    fold: Fold,
    /// Who was in it, and since when those who came later; `None` until it was drawn.
    people: Option<HashMap<ClientId, Option<gpui::Instant>>>,
    expanded: Option<bool>,
    /// How high it would be by itself, and how high it is while it goes there from another height.
    natural: Rc<Cell<Pixels>>,
    height: Option<Swing>,
}

impl BarMotion {
    fn new(in_call: bool) -> Self {
        Self {
            in_call,
            fold: Fold::resting(true),
            people: None,
            expanded: None,
            natural: Rc::default(),
            height: None,
        }
    }

    fn call_changed(&mut self, in_call: bool, cx: &App) {
        let now = cx.background_executor().now();
        if in_call && !self.in_call {
            // One that is still folding away unfolds from there.
            if !self.folds_away(cx) {
                self.fold = Fold::resting(!moves(Moves::CallBar, cx));
                self.people = None;
                self.expanded = None;
            }
            self.fold.aim(true, now);
        } else if !in_call && self.in_call {
            self.fold.aim(false, now);
        }
        self.in_call = in_call;
    }

    /// Whether the call is over and its bar not gone yet.
    fn folds_away(&self, cx: &App) -> bool {
        let now = cx.background_executor().now();
        !self.in_call && moves(Moves::CallBar, cx) && self.fold.at(now).2
    }

    /// Takes the bar as it is to be drawn: what is on its way in it, the share of its height it
    /// has as it unfolds and its opacity, and its own height where that is another than usual.
    fn take(&mut self, snap: &CallBarSnapshot, cx: &App) -> (OnTheWay, (f32, f32), Option<Pixels>) {
        let now = cx.background_executor().now();
        let mut places = DefaultHasher::new();
        snap.expanded.hash(&mut places);
        for entry in &snap.entries {
            entry.id.hash(&mut places);
        }
        let mut on_the_way = OnTheWay {
            places: places.finish(),
            ..OnTheWay::default()
        };
        if !moves(Moves::CallBar, cx) {
            self.fold = Fold::resting(true);
            self.people = None;
            self.expanded = None;
            self.height = None;
            return (on_the_way, (1.0, 1.0), None);
        }
        on_the_way.rings = true;
        let (share, opacity, mut moving) = self.fold.at(now);

        let known = self.people.take();
        let people: HashMap<_, _> = (snap.entries.iter())
            .map(|entry| {
                let came = match &known {
                    Some(known) => known.get(&entry.id).copied().unwrap_or(Some(now)),
                    None => None,
                };
                (entry.id.clone(), came)
            })
            .collect();
        for (id, came) in &people {
            let Some(came) = came else { continue };
            let (at, comes) = Pace::Spring(SPRING).at(now.saturating_duration_since(*came));
            if comes {
                moving = true;
                on_the_way.coming.insert(id.clone(), at.clamp(0.0, 1.0));
            }
        }
        self.people = Some(people);

        let natural = f32::from(self.natural.get());
        if self.expanded.is_some_and(|before| before != snap.expanded) {
            // Its new height is known in the next frame, when it was laid out with what it shows.
            let from = self.height.map_or(natural, |height| height.at(now).0);
            self.height = Some(Swing::resting(from));
            moving = true;
        } else if let Some(height) = &mut self.height {
            height.aim(natural, now, GROWS);
            if height.at(now).1 {
                moving = true;
            } else {
                self.height = None;
            }
        }
        self.expanded = Some(snap.expanded);
        on_the_way.moving = moving;
        let height = self.height.map(|height| px(height.at(now).0.max(0.0)));
        (on_the_way, (share, opacity), height)
    }
}

/// The rings around an avatar of this size, which are drawn under it: one grows out of its edge and
/// fades, again and again. The window moves them without drawing its views anew.
fn rings(avatar: f32) -> Svg {
    const DISC: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48"><circle cx="24" cy="24" r="24"/></svg>"#;
    let widest = avatar + 2.0 * RING_WIDTH;
    let at_edge = avatar / widest;
    let ring = TimedTransformation::new(RING_EVERY)
        .from(Transformation::scale(size(at_edge, at_edge)).with_alpha(0.6))
        .to(Transformation::alpha(0.0))
        .with_max_fps(RING_FPS);
    svg()
        .data(DISC)
        .absolute()
        .left(px(-RING_WIDTH))
        .top(px(-RING_WIDTH))
        .size(px(widest))
        .text_color(theme::success())
        .with_timed_transformation(ring)
}

struct CallBarSnapshot {
    channel_id: ChannelId,
    entries: Vec<CallBarEntry>,
    avatars: Vec<(ClientId, Option<std::sync::Arc<gpui::RenderImage>>)>,
    button_state: CallButtonState,
    elapsed: Option<String>,
    error: Option<String>,
    expanded: bool,
}

/// Why voice failed in a direct chat, on a line of its own.
pub(crate) fn error_line(error: String) -> AnyElement {
    div()
        .debug_selector(|| "dm-call-error".to_string())
        .flex_none()
        .w_full()
        .bg(theme::ground(theme::Ground::Page))
        .child(
            div()
                .w_full()
                .px(px(theme::SPACE_4))
                .py(px(6.0))
                .bg(theme::danger_tint())
                .border_b_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .child(Icon::AlertTriangle.render(px(14.0), theme::danger()))
                .child(
                    div()
                        .text_size(px(theme::TEXT_XS))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::danger())
                        .child(error),
                ),
        )
        .into_any_element()
}

/// The call bar of one direct chat. Over the stage's own tab (`pane` is `None`) it is always slim.
pub struct CallBarView {
    app: ViewApp,
    pane: Option<PaneId>,
    channel: ChannelId,
    motion: BarMotion,
    /// What was last drawn of a call, which the bar shows while it folds away.
    last: Option<(CallBarSnapshot, bool)>,
}

impl CallBarView {
    pub(crate) fn new(
        app: ViewApp,
        pane: Option<PaneId>,
        channel: ChannelId,
        cx: &mut Context<Self>,
    ) -> Self {
        let motion = BarMotion::new(app.read_model(cx, |m| m.dm_call(&channel).is_some()));
        app.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::CALL_BAR | Changed::STAGE | Changed::TABS) {
                let in_call = (this.app).read_model(cx, |m| m.dm_call(&this.channel).is_some());
                this.motion.call_changed(in_call, cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            pane,
            channel,
            motion,
            last: None,
        }
    }

    /// Whether there is a bar to draw: during a call, and after it until the bar has folded away.
    pub(crate) fn is_there(&self, cx: &App) -> bool {
        self.motion.in_call || (self.last.is_some() && self.motion.folds_away(cx))
    }
}

impl Render for CallBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let id = self.channel.clone();
        let over = self.motion.folds_away(cx);
        let last = self.last.take().filter(|_| over);
        let (snap, can_expand) = last.unwrap_or_else(|| {
            self.app.read_model(cx, |m| {
                let entries = m.call_bar_entries(&id);
                let holds_stage = self.pane.is_some_and(|pane| m.call_bar_holds_stage(pane));
                // Growing it brings the stage here, which only our own call has, and only while no
                // tab shows it already.
                let could = self.pane.is_some()
                    && m.active_channel() == Some(&id)
                    && m.stage_owner().is_none();
                let snap = CallBarSnapshot {
                    avatars: entries
                        .iter()
                        .map(|e| (e.id.clone(), self.app.avatar_for_client(&e.id, cx)))
                        .collect(),
                    entries,
                    button_state: m.dm_call_button_state(&id),
                    elapsed: m.dm_call_elapsed_text(&id, now),
                    error: m.channel_error(&id, now).map(str::to_owned),
                    expanded: holds_stage,
                    channel_id: id.clone(),
                };
                (snap, holds_stage || could)
            })
        });

        let app = self.app.clone();
        let on_action: ActionFn = Rc::new(move |action, _window, cx| {
            // Its buttons are for a call that is no more.
            if !over {
                app.act(action, cx);
            }
        });
        let (on_the_way, (share, opacity), height) = self.motion.take(&snap, cx);
        if on_the_way.moving {
            window.request_animation_frame();
        }
        let natural = Rc::clone(&self.motion.natural);
        let measured = canvas(
            move |bounds, _, _| natural.set(bounds.size.height),
            |_, _, _, _| {},
        );
        let bar = div()
            .relative()
            .flex_none()
            .w_full()
            .child(measured.absolute().inset_0())
            .child(render_bar(&snap, can_expand, on_action, &on_the_way));
        // Why the call ended is said on a line of its own.
        let last = CallBarSnapshot {
            error: None,
            ..snap
        };
        self.last = Some((last, can_expand));
        let bar = div()
            .w_full()
            .flex()
            .flex_col()
            .when_some(height, |el, height| el.h(height).overflow_hidden())
            .child(bar);
        room(bar, "call-bar-room", share, opacity, window, cx)
            .debug_selector(|| "call-bar".to_string())
            .w_full()
    }
}

#[cfg(test)]
fn render_call_bar(snap: &CallBarSnapshot, on_action: ActionFn) -> AnyElement {
    render_bar(snap, true, on_action, &OnTheWay::default())
}

fn render_bar(
    snap: &CallBarSnapshot,
    can_expand: bool,
    on_action: ActionFn,
    on_the_way: &OnTheWay,
) -> AnyElement {
    let avatar_size = if snap.expanded {
        AvatarSize::Md
    } else {
        AvatarSize::Sm
    };
    let in_call_count = snap.entries.iter().filter(|e| e.in_call).count();
    let away_count = snap.entries.len().saturating_sub(in_call_count);

    let chips: Vec<AnyElement> = snap
        .entries
        .iter()
        .enumerate()
        .map(|(ix, entry)| {
            let avatar = snap
                .avatars
                .get(ix)
                .filter(|(id, _)| id == &entry.id)
                .and_then(|(_, img)| img.clone());
            let chip = render_participant_chip(
                entry,
                avatar,
                avatar_size,
                &snap.channel_id,
                snap.expanded,
                &on_action,
                on_the_way.rings,
            );
            let opacity = on_the_way.coming.get(&entry.id).copied().unwrap_or(1.0);
            let id = SharedString::from(format!("call-bar-place-{}", entry.id.as_str()));
            flip(
                shifted(chip, Point::default(), opacity),
                id,
                on_the_way.places,
                GROWS,
                Axis::Horizontal,
                Moves::CallBar,
            )
            .into_any_element()
        })
        .collect();

    let elapsed_el = snap.elapsed.as_ref().map(|t| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(theme::SPACE_1))
            .child(Icon::PhoneFilled.render(px(14.0), theme::success()))
            .child(
                div()
                    .min_w(px(34.0))
                    .flex()
                    .justify_end()
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(FontWeight::MEDIUM)
                    .font_features(theme::tabular_nums())
                    .text_color(theme::text_2())
                    .child(t.clone()),
            )
    });

    let action_btn = render_call_action_button(&snap.channel_id, &snap.button_state, &on_action);

    let expand_on_action = on_action.clone();
    let turned = if snap.expanded { 180.0 } else { 0.0 };
    let expand_tip = if snap.expanded {
        "Collapse call bar"
    } else {
        "Expand call bar"
    };
    let expand_btn = div()
        .id("call-bar-expand-wrap")
        .debug_selector(|| "call-bar-expand".into())
        .flex_none()
        .pylon_tooltip(expand_tip)
        .child(
            IconButton::new("call-bar-expand", Icon::ChevronDown)
                .icon_turn(turned, Pace::Spring(SPRING), Moves::CallBar)
                .variant(ButtonVariant::Ghost)
                .size(px(28.0))
                .icon_size(px(16.0))
                .on_click(move |window, cx| {
                    expand_on_action(Action::ToggleCallBarExpanded, window, cx);
                }),
        );

    let caption_el = snap.expanded.then(|| {
        div()
            .text_size(px(theme::TEXT_XS))
            .font_weight(FontWeight::MEDIUM)
            .font_features(theme::tabular_nums())
            .text_color(theme::text_3())
            .child(call_bar_caption(in_call_count, away_count))
    });

    let error_el = snap.error.as_ref().map(|err| {
        div()
            .w_full()
            .px(px(theme::SPACE_4))
            .py(px(6.0))
            .bg(theme::danger_tint())
            .border_b_1()
            .border_color(theme::border())
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .child(Icon::AlertTriangle.render(px(14.0), theme::danger()))
            .child(
                div()
                    .text_size(px(theme::TEXT_XS))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::danger())
                    .child(err.clone()),
            )
    });

    div()
        .flex_none()
        .w_full()
        .bg(theme::ground(theme::Ground::Page))
        .px(px(theme::SPACE_5))
        .pt(px(10.0))
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(if snap.expanded { 10.0 } else { 7.0 }))
                .rounded(px(theme::RADIUS_XL))
                .bg(theme::ground(theme::Ground::CallBar))
                .border_1()
                .border_color(theme::hairline())
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_2))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme::SPACE_3))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(theme::SPACE_3))
                                .children(chips),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(theme::SPACE_2))
                                .children(elapsed_el)
                                .child(action_btn)
                                .children(can_expand.then_some(expand_btn)),
                        ),
                )
                .children(caption_el),
        )
        .children(error_el)
        .into_any_element()
}

#[derive(IntoElement)]
struct RingChipButton {
    id: SharedString,
    label: &'static str,
    height: f32,
    on_click: ClickFn,
}

impl RenderOnce for RingChipButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window.use_keyed_state(self.id.clone(), cx, |_, cx| {
            cx.focus_handle().tab_stop(true)
        });
        let id_for_dbg = self.id.clone();
        let fh = focus.read(cx).clone();
        let focused = fh.is_focused(window);
        let on_click_ptr = self.on_click.clone();
        let on_click_key = self.on_click;
        div()
            .id(self.id.clone())
            .debug_selector(move || id_for_dbg.to_string())
            .track_focus(&fh)
            .h(px(self.height))
            .px(px(9.0))
            .rounded_full()
            .bg(gpui::rgba(0x00000000))
            .border_1()
            .border_color(if focused {
                theme::focus_ring()
            } else {
                theme::border_light()
            })
            .hover(|s| s.bg(theme::row_hover()))
            .cursor(gpui::CursorStyle::PointingHand)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(theme::TEXT_XS))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_2())
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                on_click_ptr(window, cx);
            })
            .on_key_down(move |ev: &gpui::KeyDownEvent, window, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    on_click_key(window, cx);
                }
            })
            .child(self.label)
    }
}

fn render_participant_chip(
    entry: &CallBarEntry,
    avatar: Option<std::sync::Arc<gpui::RenderImage>>,
    avatar_size: AvatarSize,
    channel_id: &ChannelId,
    expanded: bool,
    on_action: &ActionFn,
    rings_out: bool,
) -> AnyElement {
    let rung = entry.absent_status == Some(AbsentStatus::Ringing);
    let rings = (rung && rings_out).then(|| {
        // An avatar lets what is under it through, and the ring is only around it.
        let ground = div().absolute().inset_0().rounded_full().bg(theme::well());
        [
            rings(avatar_size.pixels()).into_any_element(),
            ground.into_any_element(),
        ]
    });
    let chip_id = SharedString::from(format!("call-bar-chip-{}", entry.id.as_str()));
    let name_color = if entry.in_call {
        theme::text()
    } else {
        theme::text_2()
    };
    let name_size = if expanded {
        px(theme::TEXT_BASE)
    } else {
        px(theme::TEXT_SM)
    };
    let chip_pad_y = if expanded { 6.0 } else { 4.0 };
    let chip_pad_x = if expanded {
        theme::SPACE_2 + 2.0
    } else {
        theme::SPACE_2
    };

    let voice_badge = if entry.in_call {
        if entry.deafened {
            Some(Icon::HeadphonesOff.render(px(14.0), theme::danger()))
        } else if entry.muted {
            Some(Icon::MicrophoneOff.render(px(14.0), theme::danger()))
        } else {
            None
        }
    } else {
        None
    };

    let stream_badge = if entry.in_call && entry.streaming {
        if entry.watchable {
            let client_id = entry.id.clone();
            let stream_action = on_action.clone();
            let btn_id = SharedString::from(format!("call-bar-stream-{}", entry.id.as_str()));
            let dbg_stream_id = btn_id.clone();
            let wrap_id = SharedString::from(format!("call-bar-stream-wrap-{}", entry.id.as_str()));
            Some(
                div()
                    .id(wrap_id)
                    .debug_selector(move || dbg_stream_id.to_string())
                    .pylon_tooltip("Watch stream")
                    .child(
                        IconButton::new(btn_id, Icon::ScreenShare)
                            .variant(ButtonVariant::Ghost)
                            .size(px(22.0))
                            .icon_size(px(14.0))
                            .on_click(move |window, cx| {
                                stream_action(
                                    Action::FocusClientStream(client_id.clone()),
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .into_any_element(),
            )
        } else {
            Some(
                Icon::ScreenShare
                    .render(px(14.0), theme::success())
                    .into_any_element(),
            )
        }
    } else {
        None
    };

    let absent_el = entry.absent_status.map(|st| match st {
        AbsentStatus::CanRing => {
            let ch = channel_id.clone();
            let client = entry.id.clone();
            let ring_action = on_action.clone();
            let ring_id = SharedString::from(format!("call-bar-ring-{}", entry.id.as_str()));
            let height = if expanded { 24.0 } else { 20.0 };
            RingChipButton {
                id: ring_id,
                label: st.label(),
                height,
                on_click: Rc::new(move |window, cx| {
                    ring_action(
                        Action::Ring {
                            channel: ch.clone(),
                            clients: vec![client.clone()],
                        },
                        window,
                        cx,
                    );
                }),
            }
            .into_any_element()
        }
        AbsentStatus::Ringing => div()
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::well())
            .text_size(px(theme::TEXT_XS))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::warning())
            .child(st.label())
            .into_any_element(),
        AbsentStatus::Offline => div()
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_3())
            .child(st.label())
            .into_any_element(),
    });

    div()
        .id(chip_id.clone())
        .debug_selector(move || chip_id.to_string())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(if expanded { theme::SPACE_2 } else { 6.0 }))
        .px(px(if expanded { chip_pad_x } else { 4.0 }))
        .py(px(if expanded { chip_pad_y } else { 2.0 }))
        .rounded(px(theme::RADIUS_MD))
        .pylon_tooltip(entry.tooltip())
        .child(
            div()
                .relative()
                .flex_none()
                .children(rings.into_iter().flatten())
                .child(
                    Avatar::new(entry.name.clone())
                        .id(SharedString::from(format!(
                            "call-page-avatar-{}",
                            entry.id.as_str()
                        )))
                        .image(avatar)
                        .size(avatar_size)
                        .speaking(entry.speaking),
                ),
        )
        .child(
            div()
                .text_size(name_size)
                .font_weight(FontWeight::MEDIUM)
                .text_color(name_color)
                .child(emoji_text(entry.name.clone())),
        )
        .children(voice_badge)
        .children(stream_badge)
        .children(absent_el)
        .into_any_element()
}

fn render_call_action_button(
    channel_id: &ChannelId,
    state: &CallButtonState,
    on_action: &ActionFn,
) -> AnyElement {
    let is_leave = matches!(state, CallButtonState::Leave);
    let is_join = matches!(
        state,
        CallButtonState::Start { .. } | CallButtonState::Join { .. }
    );
    let enabled = state.enabled();
    let ch = channel_id.clone();
    let click_action = on_action.clone();
    let (bg, fg) = if !enabled {
        (theme::surface(), theme::text_muted())
    } else if is_leave {
        (theme::danger_tint(), theme::danger())
    } else if is_join {
        (theme::success(), theme::background())
    } else {
        (theme::surface(), theme::text())
    };

    let btn = div()
        .id("call-bar-action")
        .h(px(28.0))
        .px(px(14.0))
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(theme::TEXT_SM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .cursor(if enabled {
            gpui::CursorStyle::PointingHand
        } else {
            gpui::CursorStyle::Arrow
        })
        .when(enabled, |el| {
            el.hover(|s| {
                if is_leave {
                    s.bg(theme::danger_tint_hover())
                } else if is_join {
                    s.bg(theme::success_hover())
                } else {
                    s.bg(theme::border_light())
                }
            })
            .on_click(move |_, window, cx| {
                let action = if is_leave {
                    Action::LeaveCall
                } else {
                    Action::JoinChannel(ch.clone())
                };
                click_action(action, window, cx);
            })
        })
        .child(state.label());

    if let CallButtonState::Join { tooltip, .. } = state {
        div()
            .id("call-bar-action-wrap")
            .debug_selector(|| "call-bar-action".into())
            .flex_none()
            .pylon_tooltip(tooltip.clone())
            .child(btn)
            .into_any_element()
    } else {
        div()
            .id("call-bar-action-wrap")
            .debug_selector(|| "call-bar-action".into())
            .flex_none()
            .child(btn)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, point, size};
    use std::cell::RefCell;

    struct CallBarHarness {
        snap: CallBarSnapshot,
        actions: Rc<RefCell<Vec<Action>>>,
    }

    impl Render for CallBarHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let actions = self.actions.clone();
            let on_action: ActionFn = Rc::new(move |act, _, _| {
                actions.borrow_mut().push(act);
            });
            div()
                .size_full()
                .bg(theme::canvas())
                .child(render_call_bar(&self.snap, on_action))
        }
    }

    fn sample_entry(
        id: u64,
        name: &str,
        in_call: bool,
        absent_status: Option<AbsentStatus>,
    ) -> CallBarEntry {
        CallBarEntry {
            id: ClientId::from(id),
            name: name.into(),
            avatar: None,
            is_self: id == 1,
            in_call,
            speaking: false,
            muted: false,
            deafened: false,
            streaming: false,
            watchable: false,
            absent_status,
        }
    }

    fn center_of(bounds: Bounds<gpui::Pixels>) -> gpui::Point<gpui::Pixels> {
        bounds.center()
    }

    #[gpui::test]
    fn call_bar_emits_leave_ring_stream_and_expand_actions(cx: &mut gpui::TestAppContext) {
        let ch = ChannelId::from(200);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let mut mia = sample_entry(2, "mia", true, None);
        mia.streaming = true;
        mia.watchable = true;
        let snap = CallBarSnapshot {
            channel_id: ch.clone(),
            entries: vec![
                sample_entry(1, "You", true, None),
                mia,
                sample_entry(3, "ana", false, Some(AbsentStatus::CanRing)),
                sample_entry(4, "ben", false, Some(AbsentStatus::Ringing)),
                sample_entry(5, "cal", false, Some(AbsentStatus::Offline)),
            ],
            avatars: Vec::new(),
            button_state: CallButtonState::Leave,
            elapsed: Some("3:12".into()),
            error: Some("Lost connection to voice.".into()),
            expanded: false,
        };

        let (_, cx) = cx.add_window_view(|window, _cx| {
            window.resize(size(px(1280.0), px(200.0)));
            CallBarHarness {
                snap,
                actions: actions.clone(),
            }
        });
        cx.run_until_parked();

        // Click Ring button on ana.
        let ring_bounds = cx
            .debug_bounds("call-bar-ring-3")
            .expect("ring button bounds");
        cx.simulate_click(center_of(ring_bounds), Default::default());

        // Click stream icon on mia.
        let stream_bounds = cx
            .debug_bounds("call-bar-stream-2")
            .expect("stream button bounds");
        cx.simulate_click(center_of(stream_bounds), Default::default());

        // Click Leave action button.
        let leave_bounds = cx
            .debug_bounds("call-bar-action")
            .expect("action button bounds");
        cx.simulate_click(center_of(leave_bounds), Default::default());

        // Click expand chevron.
        let expand_bounds = cx
            .debug_bounds("call-bar-expand")
            .expect("expand button bounds");
        cx.simulate_click(center_of(expand_bounds), Default::default());

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 4);
        assert!(matches!(
            &recorded[0],
            Action::Ring { channel, clients }
                if *channel == ch && clients.as_slice() == [ClientId::from(3)]
        ));
        assert!(matches!(
            &recorded[1],
            Action::FocusClientStream(id) if *id == ClientId::from(2)
        ));
        assert!(matches!(recorded[2], Action::LeaveCall));
        assert!(matches!(recorded[3], Action::ToggleCallBarExpanded));
    }

    #[gpui::test]
    fn call_bar_emits_join_and_start_and_ignores_disabled_states(cx: &mut gpui::TestAppContext) {
        let ch = ChannelId::from(201);
        for (state, expect_action) in [
            (CallButtonState::Start { enabled: true }, true),
            (
                CallButtonState::Join {
                    in_call_names: vec!["mia".into()],
                    tooltip: "Join call — mia is in the call".into(),
                    enabled: true,
                },
                true,
            ),
            (CallButtonState::Joining, false),
            (CallButtonState::Switching, false),
            (CallButtonState::Leaving, false),
        ] {
            let actions = Rc::new(RefCell::new(Vec::new()));
            let snap = CallBarSnapshot {
                channel_id: ch.clone(),
                entries: vec![sample_entry(2, "mia", true, None)],
                avatars: Vec::new(),
                button_state: state,
                elapsed: None,
                error: None,
                expanded: true,
            };
            let (_, cx) = cx.add_window_view(|window, _cx| {
                window.resize(size(px(1000.0), px(200.0)));
                CallBarHarness {
                    snap,
                    actions: actions.clone(),
                }
            });
            cx.run_until_parked();

            let btn_bounds = cx
                .debug_bounds("call-bar-action")
                .expect("action button bounds");
            cx.simulate_click(
                point(btn_bounds.center().x, btn_bounds.center().y),
                Default::default(),
            );

            let recorded = actions.borrow();
            if expect_action {
                assert_eq!(recorded.len(), 1);
                assert!(matches!(
                    &recorded[0],
                    Action::JoinChannel(target) if *target == ch
                ));
            } else {
                assert!(recorded.is_empty());
            }
        }
    }

    use crate::views::{
        sidebar::moving::tests::motion,
        test_window::{ANA, DM_MIA, GROUP, ME, MIA, TestWindow, connected, directory, id_of, open},
    };
    use pylon_client_state::TabAction;

    /// These people are in the call of `channel`, and we are not.
    fn call_with(w: &mut TestWindow<'_>, channel: u64, people: &[u64]) {
        let mut directory = directory();
        for client in people {
            let voice = pylon_call_api::VoiceInfo {
                channel: channel.into(),
                connected: true,
                muted: false,
                deafened: false,
                gagged: false,
                server_deafened: false,
            };
            directory.voice.insert((*client).into(), voice);
        }
        let event = pylon_call_api::ClientEvent::Directory(std::sync::Arc::new(directory));
        w.app
            .update(w.cx, |app, cx| app.hear_core_for_test(event, cx));
        w.cx.run_until_parked();
    }

    fn height(w: &mut TestWindow<'_>) -> f32 {
        f32::from(w.bounds("call-bar").expect("a bar").size.height)
    }

    #[gpui::test]
    fn the_bar_unfolds_when_a_call_begins_in_the_chat_on_show(cx: &mut gpui::TestAppContext) {
        motion(|_| {}, cx);
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        w.rest();
        call_with(&mut w, DM_MIA, &[MIA]);
        assert_eq!(height(&mut w), 0.0);
        w.frame(16);
        w.frame(16);
        let mut last = height(&mut w);
        assert!(last > 0.0);
        for _ in 0..3 {
            assert!(w.frame(40));
            let now = height(&mut w);
            assert!(now > last, "{last} then {now}");
            last = now;
        }
        w.rest();
        let whole = height(&mut w);
        assert!(whole > last);

        // Another chat, and back: the bar of a call that went on stands.
        w.tab(TabAction::OpenChat(id_of(GROUP)));
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        assert_eq!(height(&mut w), whole);
    }

    #[gpui::test]
    fn the_bar_folds_away_with_the_last_calls_people_when_the_call_ends(
        cx: &mut gpui::TestAppContext,
    ) {
        for on in [true, false] {
            motion(|switches| switches.call_bar = on, cx);
            let mut w = open(connected(), cx);
            w.tab(TabAction::OpenChat(id_of(DM_MIA)));
            call_with(&mut w, DM_MIA, &[MIA]);
            w.rest();
            let whole = height(&mut w);
            call_with(&mut w, DM_MIA, &[]);
            assert_eq!(w.shows("call-bar"), on);
            if on {
                assert_eq!(height(&mut w), whole);
                assert!(w.shows(&format!("call-bar-chip-{MIA}")));
                let mut last = whole;
                for _ in 0..4 {
                    assert!(w.frame(40));
                    let now = height(&mut w);
                    assert!(now < last, "{last} then {now}");
                    last = now;
                }
                // Its buttons were for the call that is over.
                let commands = w.model(|m| m.core.call.phase.clone());
                w.click("call-bar-action");
                assert_eq!(w.model(|m| m.core.call.phase.clone()), commands);
            }
            w.rest();
            assert!(!w.shows("call-bar"));

            // The next call finds a bar that unfolds from nothing.
            call_with(&mut w, DM_MIA, &[MIA]);
            assert_eq!(height(&mut w) == 0.0, on);
            w.rest();
            assert_eq!(height(&mut w), whole);
        }
    }

    #[gpui::test]
    fn the_bar_of_our_own_call_folds_away_when_we_leave_it(cx: &mut gpui::TestAppContext) {
        for grown in [false, true] {
            motion(|_| {}, cx);
            let mut model = connected();
            crate::views::test_window::join(&mut model, DM_MIA);
            let mut w = open(model, cx);
            w.tab(TabAction::OpenChat(id_of(DM_MIA)));
            if grown {
                w.act(Action::ToggleCallBarExpanded);
            }
            w.rest();
            let whole = height(&mut w);
            call_with(&mut w, DM_MIA, &[]);
            let over = pylon_call_api::ClientEvent::Call(pylon_call_api::CallState::default());
            w.app
                .update(w.cx, |app, cx| app.hear_core_for_test(over, cx));
            w.cx.run_until_parked();
            w.frame(100);
            let left = height(&mut w);
            assert!(left > 0.0 && left < whole, "{left} of {whole}");
            assert!(w.shows(&format!("call-bar-chip-{ME}")));
            w.rest();
            assert!(!w.shows("call-bar"));
        }
    }

    #[gpui::test]
    fn a_call_that_begins_while_the_bar_folds_away_unfolds_it_from_there(
        cx: &mut gpui::TestAppContext,
    ) {
        motion(|_| {}, cx);
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        call_with(&mut w, DM_MIA, &[MIA]);
        w.rest();
        let whole = height(&mut w);
        call_with(&mut w, DM_MIA, &[]);
        w.frame(60);
        let left = height(&mut w);
        assert!(left > 0.0 && left < whole);
        call_with(&mut w, DM_MIA, &[MIA]);
        assert!((height(&mut w) - left).abs() < 1.0);
        w.rest();
        assert_eq!(height(&mut w), whole);
    }

    #[gpui::test]
    fn somebody_who_comes_to_a_call_appears_and_the_others_stand(cx: &mut gpui::TestAppContext) {
        motion(|_| {}, cx);
        let mut bar = BarMotion::new(true);
        let mut snap = CallBarSnapshot {
            channel_id: ChannelId::from(GROUP),
            entries: vec![sample_entry(MIA, "mia", true, None)],
            avatars: Vec::new(),
            button_state: CallButtonState::Leave,
            elapsed: None,
            error: None,
            expanded: false,
        };
        let mut later = |snap: &CallBarSnapshot, ms| {
            cx.executor().advance_clock(Duration::from_millis(ms));
            cx.update(|cx| bar.take(snap, cx).0)
        };
        let first = later(&snap, 0);
        assert!(first.coming.is_empty());
        snap.entries.push(sample_entry(ANA, "ana", true, None));
        let came = later(&snap, 0);
        assert_ne!(came.places, first.places);
        assert_eq!(came.coming, HashMap::from([(ClientId::from(ANA), 0.0)]));
        let coming = later(&snap, 60).coming[&ClientId::from(ANA)];
        assert!(coming > 0.0 && coming < 1.0);
        assert!(later(&snap, 600).coming.is_empty());
    }

    #[gpui::test]
    fn the_bar_grows_and_shrinks_on_its_way(cx: &mut gpui::TestAppContext) {
        for on in [true, false] {
            motion(|switches| switches.call_bar = on, cx);
            let mut model = connected();
            crate::views::test_window::join(&mut model, DM_MIA);
            let mut w = open(model, cx);
            w.tab(TabAction::OpenChat(id_of(DM_MIA)));
            w.rest();
            let slim = height(&mut w);
            w.act(Action::ToggleCallBarExpanded);
            let first = height(&mut w);
            w.frame(16);
            w.frame(40);
            let coming = height(&mut w);
            w.rest();
            let grown = height(&mut w);
            assert!(grown > slim);
            if on {
                assert_eq!(first, slim);
                assert!(coming > slim && coming < grown, "{coming}");
            } else {
                assert_eq!((first, coming), (grown, grown));
            }
        }
    }

    #[gpui::test]
    fn the_rings_of_somebody_who_is_rung_draw_no_view_anew(cx: &mut gpui::TestAppContext) {
        motion(|_| {}, cx);
        let mut model = connected();
        crate::views::test_window::join(&mut model, DM_MIA);
        let rings = pylon_call_api::Rings {
            incoming: Vec::new(),
            outgoing: Some((DM_MIA.into(), vec![MIA.into()])),
        };
        let _ = model.event(pylon_call_api::ClientEvent::Rings(rings), Instant::now());
        let ringing = model.call_bar_entries(&id_of(DM_MIA));
        assert!(ringing.iter().any(|entry| {
            entry.id != ClientId::from(ME) && entry.absent_status == Some(AbsentStatus::Ringing)
        }));
        let mut w = open(model, cx);
        w.tab(TabAction::OpenChat(id_of(DM_MIA)));
        w.rest();
    }
}
