// Direct-message call page view (call bar + embedded stage), subscribed to
// `Changed::CALL_BAR | Changed::STAGE`.

use std::{rc::Rc, time::Instant};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px,
};
use pylon_call_api::{ChannelId, ClientId};
use pylon_client_state::{
    AbsentStatus, Action, CallBarEntry, CallButtonState, Changed, Page, call::call_bar_caption,
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, theme,
    widgets::{ButtonVariant, IconButton, PylonTooltipExt},
};

use crate::{
    app::{ClientApp, ModelChanged},
    views::stage::StageView,
};

type ActionFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;
type ClickFn = Rc<dyn Fn(&mut Window, &mut App)>;

struct CallBarSnapshot {
    channel_id: ChannelId,
    entries: Vec<CallBarEntry>,
    avatars: Vec<(ClientId, Option<std::sync::Arc<gpui::RenderImage>>)>,
    button_state: CallButtonState,
    elapsed: Option<String>,
    error: Option<String>,
    expanded: bool,
}

pub struct CallPageView {
    app: Entity<ClientApp>,
    stage: Entity<StageView>,
}

impl CallPageView {
    pub fn new(app: Entity<ClientApp>, stage: Entity<StageView>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(Changed::CALL_BAR | Changed::STAGE) {
                cx.notify();
            }
        })
        .detach();
        Self { app, stage }
    }
}

impl Render for CallPageView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let snapshot = {
            let app = self.app.read(cx);
            let m = app.model();
            let ch = match &m.ui.page {
                Page::CallPage(id) => Some(id.clone()),
                _ => m.ui.selected_dm.clone(),
            };
            ch.map(|id| {
                let entries = m.call_bar_entries(&id);
                let avatars = entries
                    .iter()
                    .map(|e| (e.id.clone(), app.avatar_for_client(&e.id)))
                    .collect();
                CallBarSnapshot {
                    entries,
                    avatars,
                    button_state: m.dm_call_button_state(&id),
                    elapsed: m.dm_call_elapsed_text(&id, now),
                    error: m.channel_error(&id, now).map(str::to_owned),
                    expanded: m.core.settings.interface.call_bar_expanded,
                    channel_id: id,
                }
            })
        };

        let app = self.app.clone();
        let on_action: ActionFn = Rc::new(move |action, _window, cx| {
            app.update(cx, |app, cx| app.act(action, cx));
        });

        let bar_el = snapshot.map(|snap| render_call_bar(&snap, on_action));

        div()
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .children(bar_el)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .size_full()
                    .child(self.stage.clone()),
            )
    }
}

fn render_call_bar(snap: &CallBarSnapshot, on_action: ActionFn) -> AnyElement {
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
            render_participant_chip(
                entry,
                avatar,
                avatar_size,
                &snap.channel_id,
                snap.expanded,
                &on_action,
            )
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
    let expand_icon = if snap.expanded {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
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
            IconButton::new("call-bar-expand", expand_icon)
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
        .bg(theme::canvas())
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
                .bg(gpui::rgba(0x0a0d10d9))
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
                                .child(expand_btn),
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
) -> AnyElement {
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
        .id(chip_id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(if expanded { theme::SPACE_2 } else { 6.0 }))
        .px(px(if expanded { chip_pad_x } else { 4.0 }))
        .py(px(if expanded { chip_pad_y } else { 2.0 }))
        .rounded(px(theme::RADIUS_MD))
        .pylon_tooltip(entry.tooltip())
        .child(
            Avatar::new(entry.name.clone())
                .image(avatar)
                .size(avatar_size)
                .speaking(entry.speaking),
        )
        .child(
            div()
                .text_size(name_size)
                .font_weight(FontWeight::MEDIUM)
                .text_color(name_color)
                .child(entry.name.clone()),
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
}
