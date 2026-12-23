// Member context menu overlay subscribed to `Changed::OVERLAY`.
//
// Displays the member's name, an embedded 0-200% volume row (speaker mute button + slider with a
// 100% tick and double-click reset) for voice-channel members, and a "Call" action.

use gpui::{
    Anchor, App, Context, CursorStyle, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, Window, anchored, deferred, div, point, prelude::*, px,
};
use pylon_call_api::{AudioLevel, ClientId};
use pylon_client_state::{Action, Changed, OpenMenu};
use pylon_ui::{
    Avatar, AvatarSize, Icon, icon, theme,
    widgets::{MenuAnchor, Slider, SliderModel},
};

use crate::app::ClientApp;
use crate::views::connection::ViewApp;

#[derive(Default)]
struct MemberMenuAnchor(Option<MenuAnchor>);

impl gpui::Global for MemberMenuAnchor {}

/// Records the anchor point or row bounds where the next member menu should appear.
pub(crate) fn set_anchor(anchor: MenuAnchor, cx: &mut App) {
    cx.default_global::<MemberMenuAnchor>().0 = Some(anchor);
}

fn get_anchor(cx: &App) -> MenuAnchor {
    cx.try_global::<MemberMenuAnchor>()
        .and_then(|a| a.0)
        .unwrap_or_else(|| MenuAnchor::Point(point(px(248.0), px(120.0))))
}

pub struct MemberMenuView {
    app: ViewApp,
    focus_handle: FocusHandle,
    volume_slider: Entity<Slider>,
    active_client: Option<ClientId>,
    last_nonzero_gain: f32,
    call_highlighted: bool,
    was_open: bool,
    #[cfg(test)]
    slider_bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
}

impl MemberMenuView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::with_view_app(ViewApp::live(app), cx)
    }

    pub(crate) fn with_view_app(app: ViewApp, cx: &mut Context<Self>) -> Self {
        let view_weak = cx.weak_entity();
        let app_change = app.clone();
        let app_commit = app.clone();
        let view_weak_commit = cx.weak_entity();

        let volume_slider = cx.new(|cx| {
            Slider::new(
                SliderModel::new(0.0, 200.0, 1.0, 100.0, 100.0)
                    .with_wheel_step(5.0)
                    .with_tick(100.0),
                cx,
            )
            .on_change(move |value, _, cx| {
                let Some(client) = view_weak
                    .upgrade()
                    .and_then(|v| v.read(cx).active_client.clone())
                else {
                    return;
                };
                let gain = (value / 100.0).clamp(0.0, 2.0);
                let muted = value <= 0.001;
                if !muted {
                    let _ = view_weak.update(cx, |this, cx| {
                        this.last_nonzero_gain = gain;
                        cx.notify();
                    });
                } else {
                    let _ = view_weak.update(cx, |_, cx| cx.notify());
                }
                app_change.act(
                    Action::SetPeerAudio {
                        client,
                        level: AudioLevel { gain, muted },
                    },
                    cx,
                );
            })
            .on_commit(move |value, _, cx| {
                let Some(client) = view_weak_commit
                    .upgrade()
                    .and_then(|v| v.read(cx).active_client.clone())
                else {
                    return;
                };
                let gain = (value / 100.0).clamp(0.0, 2.0);
                let muted = value <= 0.001;
                if !muted {
                    let _ = view_weak_commit.update(cx, |this, cx| {
                        this.last_nonzero_gain = gain;
                        cx.notify();
                    });
                } else {
                    let _ = view_weak_commit.update(cx, |_, cx| cx.notify());
                }
                app_commit.act(
                    Action::SetPeerAudio {
                        client,
                        level: AudioLevel { gain, muted },
                    },
                    cx,
                );
            })
        });

        app.subscribe(cx, |this, changed, cx| {
            let is_open = this.is_open(cx);
            if changed.intersects(Changed::OVERLAY) || is_open != this.was_open {
                cx.notify();
            }
        })
        .detach();

        Self {
            app,
            focus_handle: cx.focus_handle(),
            volume_slider,
            active_client: None,
            last_nonzero_gain: 1.0,
            call_highlighted: false,
            was_open: false,
            #[cfg(test)]
            slider_bounds: std::rc::Rc::new(std::cell::Cell::new(gpui::Bounds::default())),
        }
    }

    fn is_open(&self, cx: &App) -> bool {
        self.app.read_model(cx, |m| {
            matches!(m.ui.open_menu, Some(OpenMenu::MemberMenu { .. }))
        })
    }

    fn toggle_mute(&mut self, client: ClientId, cx: &mut Context<Self>) {
        let current_pct = self.volume_slider.read(cx).value();
        let next_level = if current_pct <= 0.001 {
            let gain = if self.last_nonzero_gain > 0.01 {
                self.last_nonzero_gain
            } else {
                1.0
            };
            self.volume_slider
                .update(cx, |s, cx| s.set_value((gain * 100.0).round(), cx));
            AudioLevel { gain, muted: false }
        } else {
            self.last_nonzero_gain = (current_pct / 100.0).clamp(0.01, 2.0);
            self.volume_slider.update(cx, |s, cx| s.set_value(0.0, cx));
            AudioLevel {
                gain: 0.0,
                muted: true,
            }
        };
        self.app.act(
            Action::SetPeerAudio {
                client,
                level: next_level,
            },
            cx,
        );
        cx.notify();
    }

    fn invoke_call(&mut self, client: ClientId, link_connected: bool, cx: &mut Context<Self>) {
        if !link_connected {
            return;
        }
        self.app.act(Action::CloseMenu, cx);
        self.app.act(Action::CallUser(client), cx);
    }
}

impl Focusable for MemberMenuView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MemberMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let menu_data = self.app.read_model(cx, |m| {
            let OpenMenu::MemberMenu { client, channel } = m.ui.open_menu.as_ref()? else {
                return None;
            };
            // Own row never has a member context menu.
            if m.self_id() == Some(client) {
                return None;
            }
            let name = m
                .core
                .directory
                .clients
                .get(client)
                .map(|c| c.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Unknown".to_string());
            let host = m.server_host().unwrap_or("");
            let peer_audio = m.core.settings.peer_audio(host, client.as_str());
            let in_voice = channel.is_some();
            Some((
                client.clone(),
                name,
                in_voice,
                peer_audio,
                m.is_link_connected(),
            ))
        });

        let Some((client, name, in_voice, peer_audio, link_connected)) = menu_data else {
            self.was_open = false;
            self.active_client = None;
            self.call_highlighted = false;
            return div().into_any_element();
        };

        let switched_subject = !self.was_open || self.active_client.as_ref() != Some(&client);
        if switched_subject {
            self.was_open = true;
            self.active_client = Some(client.clone());
            self.call_highlighted = false;
            if peer_audio.gain > 0.01 {
                self.last_nonzero_gain = peer_audio.gain;
            } else {
                self.last_nonzero_gain = 1.0;
            }
            let initial_pct = if peer_audio.muted {
                0.0
            } else {
                (peer_audio.gain * 100.0).round().clamp(0.0, 200.0)
            };
            self.volume_slider
                .update(cx, |s, cx| s.set_value(initial_pct, cx));
            window.focus(&self.focus_handle, cx);
        }

        let avatar_img = self.app.avatar_for_client(&client, cx);
        let pct = self.volume_slider.read(cx).value().round() as i32;
        let muted = pct == 0;

        let client_for_mute = client.clone();
        let client_for_call = client.clone();
        let client_for_key = client;
        let app_close_bg = self.app.clone();
        let app_close_bg_r = self.app.clone();

        let mut panel = div()
            .id("member-menu-panel")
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
            .gap(px(4.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.app.act(Action::CloseMenu, cx);
                    }
                    "up" | "down" => {
                        cx.stop_propagation();
                        if link_connected {
                            this.call_highlighted = true;
                            cx.notify();
                        }
                    }
                    "enter" | "space" | " " => {
                        cx.stop_propagation();
                        this.invoke_call(client_for_key.clone(), link_connected, cx);
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .w_full()
                    .px(px(6.0))
                    .py(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(
                        Avatar::new(name.clone())
                            .image(avatar_img)
                            .size(AvatarSize::Xs),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme::TEXT_BASE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(name),
                    ),
            );

        if in_voice {
            panel = panel
                .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(theme::hairline()))
                .child(
                    div()
                        .w_full()
                        .px(px(6.0))
                        .py(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("member-menu-mute")
                                .size(px(28.0))
                                .flex_none()
                                .rounded(px(theme::RADIUS_SM))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor(CursorStyle::PointingHand)
                                .hover(|s| s.bg(theme::row_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_mute(client_for_mute.clone(), cx);
                                    }),
                                )
                                .child(icon(
                                    if muted { Icon::VolumeOff } else { Icon::Volume },
                                    px(16.0),
                                    if muted {
                                        theme::danger()
                                    } else {
                                        theme::text_2()
                                    },
                                )),
                        )
                        .child({
                            #[allow(unused_mut)]
                            let mut wrap =
                                div().relative().flex_1().child(self.volume_slider.clone());
                            #[cfg(test)]
                            {
                                let slot = self.slider_bounds.clone();
                                wrap = wrap.child(
                                    gpui::canvas(move |b, _, _| slot.set(b), |_, _, _, _| {})
                                        .absolute()
                                        .inset_0()
                                        .size_full(),
                                );
                            }
                            wrap
                        })
                        .child(
                            div()
                                .id("member-menu-volume-readout")
                                .w(px(38.0))
                                .flex_none()
                                .text_right()
                                .text_size(px(theme::TEXT_XS))
                                .font_weight(FontWeight::MEDIUM)
                                .font_features(theme::tabular_nums())
                                .text_color(theme::text_2())
                                .child(format!("{pct}%")),
                        ),
                );
        }

        let call_fg = if !link_connected {
            theme::text_muted()
        } else if self.call_highlighted {
            theme::text()
        } else {
            theme::text_2()
        };
        let call_bg = if self.call_highlighted && link_connected {
            theme::row_hover()
        } else {
            gpui::rgba(0x00000000)
        };

        panel = panel
            .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(theme::hairline()))
            .child(
                div()
                    .id("member-menu-call")
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(call_bg)
                    .when(link_connected, |el| el.hover(|s| s.bg(theme::row_hover())))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .cursor(if link_connected {
                        CursorStyle::PointingHand
                    } else {
                        CursorStyle::Arrow
                    })
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        this.call_highlighted = *hovered && link_connected;
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.invoke_call(client_for_call.clone(), link_connected, cx);
                        }),
                    )
                    .child(icon(Icon::Phone, px(theme::MENU_ICON_SIZE), call_fg))
                    .child(
                        div()
                            .text_size(px(theme::MENU_TEXT_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(call_fg)
                            .child("Call"),
                    ),
            );

        let anchored_menu = match get_anchor(cx) {
            MenuAnchor::Point(pt) => anchored()
                .anchor(Anchor::TopLeft)
                .position(pt)
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
            MenuAnchor::Target(bounds) => anchored()
                .anchor(Anchor::TopLeft)
                .attach(bounds, Anchor::TopRight)
                .offset(point(px(6.0), px(0.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
        };

        let backdrop = div()
            .id("member-menu-backdrop")
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                app_close_bg.act(Action::CloseMenu, cx);
            })
            .on_mouse_down(MouseButton::Right, move |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                app_close_bg_r.act(Action::CloseMenu, cx);
            })
            .child(anchored_menu);

        deferred(backdrop).with_priority(30).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{MouseButton, point, px};
    use pylon_call_api::{ChannelId, ClientCommand, ClientId};
    use pylon_client_state::{Action, OpenMenu};

    use super::*;
    use crate::views::connection::test_store::TestAppStore;

    #[gpui::test]
    fn voice_member_menu_mute_slider_and_call_emit_expected_commands(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        let mia = ClientId::from(2u64);
        let ana = ClientId::from(3u64);
        let general = ChannelId::from(100u64);

        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.act(
                    Action::OpenMenu(OpenMenu::MemberMenu {
                        client: mia.clone(),
                        channel: Some(general.clone()),
                    }),
                    cx,
                );
            });
            set_anchor(MenuAnchor::Point(point(px(20.0), px(20.0))), cx);
        });

        let (view, cx) = cx.add_window_view(|_window, cx| {
            MemberMenuView::with_view_app(ViewApp::Test(store.clone()), cx)
        });
        cx.run_until_parked();

        // Speaker mute toggles to muted (0.0) and unmuting restores 100% (1.0).
        cx.update(|_, cx| {
            view.update(cx, |v, cx| v.toggle_mute(mia.clone(), cx));
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SetPeerAudio { client, level }
                        if client == &mia && level.muted && level.gain == 0.0
                )
            })
        }));

        cx.update(|_, cx| {
            view.update(cx, |v, cx| v.toggle_mute(mia.clone(), cx));
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SetPeerAudio { client, level }
                        if client == &mia && !level.muted && (level.gain - 1.0).abs() < 1e-4
                )
            })
        }));

        // Wheel up on slider increases volume from 100% to 105%, emitting SetPeerAudio.
        let (slider_bounds, slider_center) = view.read_with(cx, |v, _| {
            let b = v.slider_bounds.get();
            (b, b.center())
        });
        cx.update(|_, cx| {
            store.update(cx, |s, _| s.commands.clear());
        });
        cx.simulate_event(gpui::ScrollEvent {
            position: slider_center,
            delta: gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(
            store.read_with(cx, |s, _| {
                s.commands.iter().any(|c| {
                    matches!(
                        c,
                        ClientCommand::SetPeerAudio { client, level }
                            if client == &mia && !level.muted && (level.gain - 1.05).abs() < 1e-4
                    )
                })
            }),
            "slider_bounds={slider_bounds:?} slider_center={slider_center:?} slider_val={} commands={:?}",
            view.read_with(cx, |v, cx| v.volume_slider.read(cx).value()),
            store.read_with(cx, |s, _| s.commands.clone()),
        );

        // Double click on slider track resets peer volume back to 100% (1.0).
        cx.update(|_, cx| {
            store.update(cx, |s, _| s.commands.clear());
        });
        cx.simulate_event(MouseDownEvent {
            position: slider_center,
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 2,
            first_mouse: false,
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SetPeerAudio { client, level }
                        if client == &mia && !level.muted && (level.gain - 1.0).abs() < 1e-4
                )
            })
        }));

        // Pressing Enter activates "Call" and closes the menu (leaving a voice channel for a DM
        // opens the leave confirmation dialog per the model rule).
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.model.ui.open_menu.is_none()
                && s.actions
                    .iter()
                    .any(|a| matches!(a, Action::CallUser(id) if id == &mia))
        }));

        // Opening for a non-voice member (`channel: None`) without an active call invokes
        // `ClientCommand::CallUser` directly on Enter.
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.event(
                    pylon_call_api::ClientEvent::Call(pylon_call_api::CallState::default()),
                    cx,
                );
                s.commands.clear();
                s.act(
                    Action::OpenMenu(OpenMenu::MemberMenu {
                        client: ana.clone(),
                        channel: None,
                    }),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands
                .iter()
                .any(|c| matches!(c, ClientCommand::CallUser(id) if id == &ana))
        }));
    }

    #[gpui::test]
    fn member_menu_dismisses_on_escape_and_outside_click(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| TestAppStore::new());
        let mia = ClientId::from(2u64);
        let general = ChannelId::from(100u64);

        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.act(
                    Action::OpenMenu(OpenMenu::MemberMenu {
                        client: mia.clone(),
                        channel: Some(general.clone()),
                    }),
                    cx,
                );
            });
            set_anchor(MenuAnchor::Point(point(px(20.0), px(20.0))), cx);
        });

        let (_view, cx) = cx.add_window_view(|_window, cx| {
            MemberMenuView::with_view_app(ViewApp::Test(store.clone()), cx)
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));

        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.act(
                    Action::OpenMenu(OpenMenu::MemberMenu {
                        client: mia.clone(),
                        channel: Some(general.clone()),
                    }),
                    cx,
                );
            });
        });
        cx.run_until_parked();

        cx.simulate_mouse_down(
            point(px(500.0), px(400.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));
    }
}
