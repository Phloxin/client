// Incoming call overlay subscribed to `Changed::OVERLAY`.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, MouseButton, RenderImage, SharedString, Window,
    deferred, div, prelude::*, px,
};
use pylon_client_host::crash::wall_now_ms;
use pylon_client_state::{Action, Changed, IncomingCallCard};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_text,
    motion::{DIALOG, GROUND, Moves, appears},
    theme,
    widgets::{ButtonVariant, IconButton, PylonTooltipExt},
};

use crate::app::{ClientApp, ModelChanged};

type ActionFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;
type ClickFn = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct IncomingCallView {
    app: Entity<ClientApp>,
    scrim_press_started: Rc<Cell<bool>>,
}

impl IncomingCallView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            scrim_press_started: Rc::new(Cell::new(false)),
        }
    }
}

impl Render for IncomingCallView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cards_with_avatars: Vec<(IncomingCallCard, Option<Arc<RenderImage>>)> = {
            let app = self.app.read(cx);
            app.model()
                .incoming_call_cards(wall_now_ms())
                .into_iter()
                .map(|card| {
                    let avatar = app.avatar_for_client(&card.caller);
                    (card, avatar)
                })
                .collect()
        };

        if cards_with_avatars.is_empty() {
            self.scrim_press_started.set(false);
            return div().into_any_element();
        }

        let app = self.app.clone();
        let on_action: ActionFn = Rc::new(move |action, _window, cx| {
            app.update(cx, |app, cx| app.act(action, cx));
        });

        render_incoming_overlay(
            cards_with_avatars,
            self.scrim_press_started.clone(),
            on_action,
        )
    }
}

/// Wraps a solid circular icon button with a `tab_stop(true)` focus handle so keyboard Tab
/// reaches Decline and Answer without requesting initial focus when the overlay appears.
#[derive(IntoElement)]
struct IncomingActionButton {
    id: SharedString,
    dbg_id: SharedString,
    tooltip: &'static str,
    icon: Icon,
    variant: ButtonVariant,
    on_click: ClickFn,
}

impl RenderOnce for IncomingActionButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus_state = window.use_keyed_state(
            SharedString::from(format!("{}-tab-focus", self.id)),
            cx,
            |_, cx| cx.focus_handle().tab_stop(true),
        );
        let fh = focus_state.read(cx).clone();
        let dbg_id = self.dbg_id;
        let on_click = self.on_click;
        div()
            .id(SharedString::from(format!("{}-wrap", self.id)))
            .debug_selector(move || dbg_id.to_string())
            .rounded_full()
            .overflow_hidden()
            .pylon_tooltip(self.tooltip)
            .child(
                IconButton::new(self.id, self.icon)
                    .variant(self.variant)
                    .active(true)
                    .rounded_full(true)
                    .size(px(theme::INCOMING_CALL_BUTTON_HEIGHT))
                    .icon_size(px(18.0))
                    .focus_handle(fh)
                    .on_click(move |window, cx| on_click(window, cx)),
            )
    }
}

fn render_incoming_overlay(
    cards: Vec<(IncomingCallCard, Option<Arc<RenderImage>>)>,
    scrim_press_started: Rc<Cell<bool>>,
    on_action: ActionFn,
) -> AnyElement {
    let card_els: Vec<AnyElement> = cards
        .into_iter()
        .map(|(card, avatar)| {
            let ch_answer = card.channel.clone();
            let ch_decline = card.channel.clone();
            let decline_action = on_action.clone();
            let answer_action = on_action.clone();
            let press_flag_down = scrim_press_started.clone();
            let card_id = SharedString::from(format!("incoming-card-{}", card.channel.as_str()));
            let dbg_card_id = card_id.clone();
            let appears_id = SharedString::from(format!("{card_id}-appears"));
            let decline_id =
                SharedString::from(format!("incoming-decline-{}", card.channel.as_str()));
            let dbg_decline_id = decline_id.clone();
            let answer_id =
                SharedString::from(format!("incoming-answer-{}", card.channel.as_str()));
            let dbg_answer_id = answer_id.clone();

            let card = div()
                .id(card_id)
                .debug_selector(move || dbg_card_id.to_string())
                .w(px(420.0))
                .px(px(18.0))
                .py(px(14.0))
                .rounded(px(theme::INCOMING_CALL_RADIUS))
                .bg(theme::gradient_surface())
                .border_1()
                .border_color(theme::border_light())
                .shadow(theme::floating_shadows())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_3))
                // Pressing on the card itself must never dismiss the overlay via the scrim.
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    press_flag_down.set(false);
                    cx.stop_propagation();
                })
                .on_mouse_up(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    Avatar::new(card.caller_name.clone())
                        .id(SharedString::from(format!(
                            "incoming-avatar-{}",
                            card.caller.as_str()
                        )))
                        .image(avatar)
                        .size(AvatarSize::Lg),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme::TEXT_LG))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(emoji_text(card.caller_name)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme::TEXT_SM))
                                .font_features(theme::tabular_nums())
                                .text_color(theme::text_2())
                                .child(emoji_text(card.subtitle)),
                        )
                        .when_some(card.disconnect_warning, |el, warn| {
                            el.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .pt(px(2.0))
                                    .child(Icon::AlertTriangle.render(px(12.0), theme::warning()))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(theme::TEXT_XS))
                                            .text_color(theme::warning())
                                            .child(emoji_text(warn)),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(IncomingActionButton {
                            id: decline_id,
                            dbg_id: dbg_decline_id,
                            tooltip: "Decline",
                            icon: Icon::PhoneOff,
                            variant: ButtonVariant::Danger,
                            on_click: Rc::new(move |window, cx| {
                                decline_action(Action::DeclineRing(ch_decline.clone()), window, cx);
                            }),
                        })
                        .child(IncomingActionButton {
                            id: answer_id,
                            dbg_id: dbg_answer_id,
                            tooltip: "Answer",
                            icon: Icon::PhoneFilled,
                            variant: ButtonVariant::Success,
                            on_click: Rc::new(move |window, cx| {
                                answer_action(Action::AnswerRing(ch_answer.clone()), window, cx);
                            }),
                        }),
                );
            appears(card, appears_id, DIALOG, Moves::Overlays).into_any_element()
        })
        .collect();

    let scrim_down = scrim_press_started.clone();
    let scrim_up = scrim_press_started;
    let scrim_action = on_action;

    // Never request initial focus when shown: pressing Enter while typing elsewhere must not
    // answer an incoming call, while Tab still navigates into the Decline and Answer buttons.
    deferred(appears(
        div()
            .id("incoming-call-scrim")
            .debug_selector(|| "incoming-call-scrim".into())
            .absolute()
            .inset_0()
            .size_full()
            .bg(theme::scrim())
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_3))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                scrim_down.set(true);
                cx.stop_propagation();
            })
            .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                let started = scrim_up.replace(false);
                cx.stop_propagation();
                if started {
                    scrim_action(Action::HideIncomingOverlay, window, cx);
                }
            })
            .children(card_els),
        "incoming-ground",
        GROUND,
        Moves::Overlays,
    ))
    .with_priority(30)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FocusHandle, KeyDownEvent, point, size};
    use pylon_call_api::{ChannelId, ClientId};
    use std::cell::RefCell;

    struct IncomingHarness {
        outside_focus: FocusHandle,
        cards: Vec<IncomingCallCard>,
        scrim_press_started: Rc<Cell<bool>>,
        actions: Rc<RefCell<Vec<Action>>>,
    }

    impl Render for IncomingHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let actions = self.actions.clone();
            let escape_actions = self.actions.clone();
            let on_action: ActionFn = Rc::new(move |act, _, _| {
                actions.borrow_mut().push(act);
            });
            div()
                .size_full()
                .track_focus(&self.outside_focus)
                .on_key_down(
                    move |ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                        "escape" => {
                            escape_actions
                                .borrow_mut()
                                .push(Action::HideIncomingOverlay);
                        }
                        "tab" => {
                            if ev.keystroke.modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                        }
                        _ => {}
                    },
                )
                .child(render_incoming_overlay(
                    self.cards.iter().cloned().map(|c| (c, None)).collect(),
                    self.scrim_press_started.clone(),
                    on_action,
                ))
        }
    }

    fn sample_card(channel: u64, caller: u64, name: &str, group: Option<&str>) -> IncomingCallCard {
        let subtitle = match group {
            Some(g) => format!("Calling {g} · 18s"),
            None => "Incoming call · 18s".into(),
        };
        IncomingCallCard {
            channel: ChannelId::from(channel),
            caller: ClientId::from(caller),
            caller_name: name.into(),
            caller_avatar: None,
            group_name: group.map(str::to_owned),
            seconds_left: 18,
            subtitle,
            disconnect_warning: Some("Answering will disconnect you from General".into()),
        }
    }

    #[gpui::test]
    fn incoming_overlay_takes_no_initial_focus_and_supports_answer_decline_and_scrim_hide(
        cx: &mut gpui::TestAppContext,
    ) {
        let actions = Rc::new(RefCell::new(Vec::new()));
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            let outside_focus = cx.focus_handle();
            window.focus(&outside_focus, cx);
            IncomingHarness {
                outside_focus,
                cards: vec![
                    sample_card(200, 2, "mia", None),
                    sample_card(201, 3, "ana", Some("Team")),
                ],
                scrim_press_started: Rc::new(Cell::new(false)),
                actions: actions.clone(),
            }
        });
        cx.run_until_parked();

        // Focus stays on the outside control so Enter never answers a call.
        cx.update(|window, cx| {
            assert!(view.read(cx).outside_focus.is_focused(window));
        });
        cx.simulate_keystrokes("enter");
        assert!(actions.borrow().is_empty());

        // Clicking Decline and Answer on distinct cards emits the right channel ids.
        let decline_bounds = cx
            .debug_bounds("incoming-decline-200")
            .expect("decline button bounds");
        cx.simulate_click(decline_bounds.center(), Default::default());
        let answer_bounds = cx
            .debug_bounds("incoming-answer-201")
            .expect("answer button bounds");
        cx.simulate_click(answer_bounds.center(), Default::default());

        // Pressing inside the card body and releasing on the scrim does NOT hide.
        let card_bounds = cx.debug_bounds("incoming-card-200").expect("card bounds");
        cx.simulate_mouse_down(
            point(card_bounds.left() + px(12.0), card_bounds.top() + px(12.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            point(px(12.0), px(12.0)),
            MouseButton::Left,
            Default::default(),
        );
        assert_eq!(actions.borrow().len(), 2);

        // Pressing and releasing directly on the scrim hides without declining.
        cx.simulate_click(point(px(12.0), px(12.0)), Default::default());

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 3);
        assert!(matches!(
            &recorded[0],
            Action::DeclineRing(ch) if *ch == ChannelId::from(200)
        ));
        assert!(matches!(
            &recorded[1],
            Action::AnswerRing(ch) if *ch == ChannelId::from(201)
        ));
        assert!(matches!(recorded[2], Action::HideIncomingOverlay));
    }

    #[gpui::test]
    fn incoming_overlay_buttons_are_reachable_by_tab_and_escape_hides(
        cx: &mut gpui::TestAppContext,
    ) {
        let actions = Rc::new(RefCell::new(Vec::new()));
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            let outside_focus = cx.focus_handle();
            window.focus(&outside_focus, cx);
            IncomingHarness {
                outside_focus,
                cards: vec![sample_card(200, 2, "mia", None)],
                scrim_press_started: Rc::new(Cell::new(false)),
                actions: actions.clone(),
            }
        });
        cx.run_until_parked();

        // Tab moves focus off the outside handle onto the card's Decline button.
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            assert!(!view.read(cx).outside_focus.is_focused(window));
        });
        // Activating the focused button emits DeclineRing.
        cx.simulate_keystrokes("enter");
        // Escape hides the overlay without declining.
        cx.simulate_keystrokes("escape");

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 2);
        assert!(matches!(
            &recorded[0],
            Action::DeclineRing(ch) if *ch == ChannelId::from(200)
        ));
        assert!(matches!(recorded[1], Action::HideIncomingOverlay));
    }

    #[gpui::test]
    fn the_card_of_a_call_rises_and_can_be_answered_in_its_first_frame(
        cx: &mut gpui::TestAppContext,
    ) {
        for on in [true, false] {
            crate::views::sidebar::moving::tests::motion(|switches| switches.overlays = on, cx);
            let actions = Rc::new(RefCell::new(Vec::new()));
            let (_, cx) = cx.add_window_view(|_, cx| IncomingHarness {
                outside_focus: cx.focus_handle(),
                cards: vec![sample_card(200, 2, "mia", None)],
                scrim_press_started: Rc::default(),
                actions: actions.clone(),
            });
            let first = cx.debug_bounds("incoming-card-200").expect("a card").top();
            let answer = cx.debug_bounds("incoming-answer-200").expect("its button");
            cx.simulate_click(answer.center(), Default::default());
            assert!(matches!(actions.borrow()[..], [Action::AnswerRing(_)]));
            for later in [1000, 16] {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(later));
                cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
            }
            let there = cx.debug_bounds("incoming-card-200").expect("a card").top();
            assert_eq!(f32::from(first - there), if on { 10.0 } else { 0.0 });
            assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
        }
    }
}
