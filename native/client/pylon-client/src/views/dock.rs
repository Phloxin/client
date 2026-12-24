// Bottom-left voice connection bar and call controls dock, subscribed to `Changed::DOCK`.

use gpui::{
    App, Context, CursorStyle, Entity, FontWeight, MouseButton, MouseDownEvent, Window, canvas,
    div, prelude::*, px,
};
use pylon_call_api::{ShareState, StoredInputMode};
use pylon_client_state::{
    Action, Changed, ConnectionQuality, DebugAction, OpenMenu, Page, SettingsTab,
};
use pylon_ui::{
    Icon, emoji_text, icon,
    motion::{Moves, STRIP, appears},
    theme,
    widgets::{ButtonVariant, IconButton, PylonTooltipExt},
};

use crate::app::ClientApp;
use crate::views::connection::{self, ViewApp};

pub struct DockView {
    app: ViewApp,
    popover_open: bool,
}

impl DockView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::with_view_app(ViewApp::live(app), cx)
    }

    pub(crate) fn with_view_app(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            let pop_open = this.is_popover_open(cx);
            if changed.intersects(Changed::DOCK) || pop_open != this.popover_open {
                this.popover_open = pop_open;
                cx.notify();
            }
        })
        .detach();

        Self {
            app,
            popover_open: false,
        }
    }

    fn is_popover_open(&self, cx: &App) -> bool {
        self.app.read_model(cx, |m| {
            matches!(m.ui.open_menu, Some(OpenMenu::ConnectionPopover))
        })
    }
}

impl Render for DockView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            conn_bar,
            muted,
            gagged,
            deafened,
            server_deafened,
            input_mode,
            ptt_active,
            talk_key_warning,
            in_call,
            share_live,
            share_starting,
            camera_live,
            camera_starting,
            in_settings,
            popover_open,
        ) = self.app.read_model(cx, |m| {
            (
                m.connection_bar(),
                m.core.call.muted,
                m.core.call.gagged,
                m.core.call.deafened,
                m.core.call.server_deafened,
                m.core.settings.audio.input_mode,
                m.ui.ptt_active,
                m.needs_talk_key_warning(),
                m.is_connected_call(),
                matches!(m.core.share, ShareState::Live { .. }),
                matches!(m.core.share, ShareState::Starting),
                matches!(m.core.camera, ShareState::Live { .. }),
                matches!(m.core.camera, ShareState::Starting),
                m.ui.page == Page::Settings,
                matches!(m.ui.open_menu, Some(OpenMenu::ConnectionPopover)),
            )
        });
        self.popover_open = popover_open;

        let mic_muted = muted || gagged;
        let is_ptt_mode = matches!(
            input_mode,
            StoredInputMode::PushToTalk | StoredInputMode::ToggleToTalk
        );
        let (mic_icon, mic_variant, mic_active, mic_outlined) = if mic_muted {
            (Icon::MicrophoneOff, ButtonVariant::Danger, false, false)
        } else if is_ptt_mode && ptt_active {
            (Icon::MicrophoneFilled, ButtonVariant::Success, true, false)
        } else if is_ptt_mode {
            (Icon::Microphone, ButtonVariant::Ghost, false, true)
        } else {
            (Icon::Microphone, ButtonVariant::Ghost, false, false)
        };
        let mic_tooltip = if gagged {
            "Server muted"
        } else if muted {
            "Unmute"
        } else if talk_key_warning {
            "Set a talk key in Settings → Keys, or nobody will hear you."
        } else if input_mode == StoredInputMode::PushToTalk {
            if ptt_active {
                "Push to talk (transmitting)"
            } else {
                "Push to talk (click to mute)"
            }
        } else if input_mode == StoredInputMode::ToggleToTalk {
            if ptt_active {
                "Toggle to talk (transmitting)"
            } else {
                "Toggle to talk (click to mute)"
            }
        } else {
            "Mute"
        };

        let effective_deaf = deafened || server_deafened;
        let deaf_tooltip = if server_deafened {
            "Server deafened"
        } else if deafened {
            "Undeafen"
        } else {
            "Deafen"
        };

        let share_tooltip = if share_live {
            "Stop sharing"
        } else if share_starting {
            "Starting screen share…"
        } else if !in_call {
            "Join a call to share your screen"
        } else {
            "Share screen"
        };

        let camera_tooltip = if camera_live {
            "Stop camera"
        } else if camera_starting {
            "Starting camera…"
        } else if !in_call {
            "Join a call to start your camera"
        } else {
            "Start camera"
        };

        let settings_tooltip = if in_settings {
            "Close settings"
        } else {
            "Settings"
        };

        let app_mute = self.app.clone();
        let app_deaf = self.app.clone();
        let app_share = self.app.clone();
        let app_cam = self.app.clone();
        let app_settings = self.app.clone();
        let app_leave = self.app.clone();
        let app_popover = self.app.clone();
        let app_info = self.app.clone();

        div()
            .flex_none()
            .mx(px(4.0))
            .mt(px(theme::DOCK_MARGIN_TOP))
            .mb(px(theme::DOCK_MARGIN_BOTTOM))
            .p(px(theme::DOCK_PADDING))
            .rounded(px(theme::DOCK_RADIUS))
            .bg(theme::ground(theme::Ground::Dock))
            .border_1()
            .border_color(theme::hairline())
            .shadow(theme::ground_shadow())
            .flex()
            .flex_col()
            .gap(px(6.0))
            .when_some(conn_bar, |el, bar| {
                let signal_icon = Icon::signal(bar.signal_bars);
                let status_color = if bar.is_reconnecting {
                    theme::warning()
                } else if bar.signal_bars == 0 {
                    theme::text_2()
                } else {
                    match bar.quality {
                        ConnectionQuality::Poor => theme::danger(),
                        ConnectionQuality::Fair => theme::warning(),
                        ConnectionQuality::Good | ConnectionQuality::Measuring => theme::success(),
                    }
                };
                let subtitle = if bar.e2ee.encrypted {
                    format!("Encrypted · {}", bar.channel_name)
                } else {
                    bar.channel_name.clone()
                };

                el.child(appears(
                    div()
                        .w_full()
                        .pb(px(6.0))
                        .border_b_1()
                        .border_color(theme::hairline())
                        .child(
                            div()
                                .id("dock-connection-bar")
                                .relative()
                                .w_full()
                                .px(px(4.0))
                                .py(px(4.0))
                                .rounded(px(theme::RADIUS_MD))
                                .bg(if popover_open {
                                    theme::row_joined()
                                } else {
                                    gpui::rgba(0x00000000)
                                })
                                .hover(|s| s.bg(theme::row_hover()))
                                .cursor(CursorStyle::PointingHand)
                                .pylon_tooltip(bar.tooltip.clone())
                                .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, _, cx| {
                                    if popover_open {
                                        app_popover.act(Action::CloseMenu, cx);
                                    } else {
                                        app_popover
                                            .act(Action::OpenMenu(OpenMenu::ConnectionPopover), cx);
                                    }
                                })
                                .child(
                                    canvas(
                                        move |bounds, _, cx| {
                                            connection::set_anchor(bounds, cx);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .relative()
                                                .flex_none()
                                                .size(px(22.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon(signal_icon, px(18.0), status_color))
                                                .when(bar.e2ee.encrypted, |r| {
                                                    r.child(
                                                        div()
                                                            .absolute()
                                                            .right(px(-2.0))
                                                            .bottom(px(-1.0))
                                                            .size(px(12.0))
                                                            .rounded_full()
                                                            .bg(theme::well())
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .child(icon(
                                                                Icon::LockFilled,
                                                                px(10.0),
                                                                theme::success(),
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .flex()
                                                .flex_col()
                                                .gap(px(1.0))
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(px(4.0))
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_size(px(theme::TEXT_SM))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(status_color)
                                                                .debug_selector(|| {
                                                                    "dock-status".to_owned()
                                                                })
                                                                .child(bar.label),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_none()
                                                                .flex()
                                                                .items_center()
                                                                .gap(px(3.0))
                                                                .when_some(
                                                                    bar.e2ee.warning.clone(),
                                                                    |r, warn| {
                                                                        r.child(
                                                                            div()
                                                                                .id("dock-e2ee-warning")
                                                                                .debug_selector(|| {
                                                                                    "dock-e2ee-warning".to_owned()
                                                                                })
                                                                                .flex()
                                                                                .items_center()
                                                                                .justify_center()
                                                                                .pylon_tooltip(format!(
                                                                                    "{warn} — open Connection Info"
                                                                                ))
                                                                                .cursor(CursorStyle::PointingHand)
                                                                                .on_mouse_down(
                                                                                    MouseButton::Left,
                                                                                    move |_, _, cx| {
                                                                                        // The bar under it opens its popover.
                                                                                        cx.stop_propagation();
                                                                                        app_info.act(Action::Debug(DebugAction::OpenConnectionInfo), cx);
                                                                                    },
                                                                                )
                                                                                .child(icon(
                                                                                    Icon::ShieldExclamation,
                                                                                    px(14.0),
                                                                                    theme::danger(),
                                                                                )),
                                                                        )
                                                                    },
                                                                )
                                                                .when_some(
                                                                    bar.ping.clone(),
                                                                    |r, ping| {
                                                                        r.child(
                                                                            div()
                                                                                .min_w(px(34.0))
                                                                                .text_right()
                                                                                .text_size(px(
                                                                                    theme::TEXT_XS,
                                                                                ))
                                                                                .font_features(
                                                                                    theme::tabular_nums(),
                                                                                )
                                                                                .text_color(
                                                                                    theme::text_3(),
                                                                                )
                                                                                .child(ping),
                                                                        )
                                                                    },
                                                                ),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(theme::TEXT_XS))
                                                        .text_color(theme::text_2())
                                                        .child(emoji_text(subtitle)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("dock-leave-wrap")
                                                .flex_none()
                                                .pylon_tooltip("Leave call")
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .child(
                                                    IconButton::new("dock-leave", Icon::DoorExit)
                                                        .variant(ButtonVariant::GhostDanger)
                                                        .size(px(theme::DOCK_BUTTON_SIZE))
                                                        .icon_size(px(theme::DOCK_ICON_SIZE))
                                                        .on_click(move |_, cx| {
                                                            app_leave.act(Action::LeaveCall, cx);
                                                        }),
                                                ),
                                        ),
                                ),
                        ),
                    "voice-strip-appears",
                    STRIP,
                    Moves::Always,
                ))
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id("dock-mute-wrap")
                            .relative()
                            .flex_1()
                            .flex()
                            .justify_center()
                            .rounded(px(theme::RADIUS_MD))
                            .when(mic_outlined, |el| {
                                el.border_1().border_color(theme::border_light())
                            })
                            .pylon_tooltip(mic_tooltip)
                            .child(
                                IconButton::new("dock-mute", mic_icon)
                                    .variant(mic_variant)
                                    .active(mic_active)
                                    .size(px(32.0))
                                    .icon_size(px(theme::DOCK_ICON_SIZE))
.press_scale(0.92)
.lifts()
.icon_pops()
                                    .on_click(move |_, cx| {
                                        app_mute.act(Action::ToggleMute, cx);
                                    }),
                            )
                            .when(talk_key_warning, |el| {
                                el.child(
                                    div()
                                        .id("dock-talk-key-warning")
                                        .absolute()
                                        .top(px(-3.0))
                                        .right(px(-3.0))
                                        .size(px(14.0))
                                        .rounded_full()
                                        .bg(theme::well())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(icon(
                                            Icon::AlertTriangle,
                                            px(12.0),
                                            theme::warning(),
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("dock-deafen-wrap")
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pylon_tooltip(deaf_tooltip)
                            .child(
                                IconButton::new(
                                    "dock-deafen",
                                    if effective_deaf {
                                        Icon::HeadphonesOff
                                    } else {
                                        Icon::Headphones
                                    },
                                )
                                .variant(if effective_deaf {
                                    ButtonVariant::Danger
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .size(px(32.0))
                                .icon_size(px(theme::DOCK_ICON_SIZE))
.press_scale(0.92)
.lifts()
.icon_pops()
                                .on_click(move |_, cx| {
                                    app_deaf.act(Action::ToggleDeafen, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("dock-share-wrap")
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pylon_tooltip(share_tooltip)
                            .child(
                                IconButton::new(
                                    "dock-share",
                                    if share_live {
                                        Icon::ScreenShareOff
                                    } else {
                                        Icon::ScreenShare
                                    },
                                )
                                .variant(if share_live {
                                    ButtonVariant::Success
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .disabled(!in_call || share_starting)
                                .size(px(32.0))
                                .icon_size(px(theme::DOCK_ICON_SIZE))
.press_scale(0.92)
.lifts()
.icon_pops()
                                .on_click(move |_, cx| {
                                    app_share.act(Action::ToggleShare, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("dock-camera-wrap")
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pylon_tooltip(camera_tooltip)
                            .child(
                                IconButton::new(
                                    "dock-camera",
                                    if camera_live {
                                        Icon::VideoOff
                                    } else {
                                        Icon::Video
                                    },
                                )
                                .variant(if camera_live {
                                    ButtonVariant::Success
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .disabled(!in_call || camera_starting)
                                .size(px(32.0))
                                .icon_size(px(theme::DOCK_ICON_SIZE))
.press_scale(0.92)
.lifts()
.icon_pops()
                                .on_click(move |_, cx| {
                                    app_cam.act(Action::ToggleCamera, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("dock-settings-wrap")
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pylon_tooltip(settings_tooltip)
                            .child(
                                IconButton::new("dock-settings", Icon::Settings)
                                    .variant(if in_settings {
                                        ButtonVariant::Secondary
                                    } else {
                                        ButtonVariant::Ghost
                                    })
                                    .size(px(32.0))
                                    .icon_size(px(theme::DOCK_ICON_SIZE))
.press_scale(0.92)
.lifts()
                                    .on_click(move |_, cx| {
                                        if in_settings {
                                            app_settings.act(Action::CloseSettings, cx);
                                        } else {
                                            app_settings
                                                .act(Action::OpenSettings(SettingsTab::Audio), cx);
                                        }
                                    }),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Window, div, point, px, size};
    use pylon_call_api::{
        CallState, ClientCommand, ClientEvent, Encryption, NativeSettings, ShareState,
        StoredInputMode,
    };
    use pylon_client_state::{OpenMenu, Page, chat::layout::Content};

    use super::*;
    use crate::views::connection::test_store::TestAppStore;

    struct DockHarness {
        dock: Entity<DockView>,
    }

    impl Render for DockHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(240.0)).h(px(140.0)).child(self.dock.clone())
        }
    }

    #[gpui::test]
    fn dock_controls_and_connection_bar_emit_expected_actions_and_commands(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| s.seed_in_call(cx));
        });

        let (_harness, cx) = cx.add_window_view(|_window, cx| {
            let dock = cx.new(|cx| DockView::with_view_app(ViewApp::Test(store.clone()), cx));
            DockHarness { dock }
        });
        cx.run_until_parked();

        // Click connection bar on the left side to open the connection popover, then again to close.
        cx.simulate_click(point(px(60.0), px(26.0)), Default::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::ConnectionPopover)
        )));

        cx.simulate_click(point(px(60.0), px(26.0)), Default::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));

        // Control row sits below the connection bar (~y = 75). Click each of the 5 dock buttons.
        // Mute (~x=33), Deafen (~x=76), Share (~x=120), Camera (~x=163), Settings (~x=207).
        cx.simulate_click(point(px(33.0), px(78.0)), Default::default());
        cx.simulate_click(point(px(76.0), px(78.0)), Default::default());
        cx.simulate_click(point(px(120.0), px(78.0)), Default::default());
        cx.simulate_click(point(px(163.0), px(78.0)), Default::default());
        cx.simulate_click(point(px(207.0), px(78.0)), Default::default());
        cx.run_until_parked();

        assert!(store.read_with(cx, |s, _| {
            s.commands
                .iter()
                .any(|c| matches!(c, ClientCommand::SetMuted(true)))
                && s.commands
                    .iter()
                    .any(|c| matches!(c, ClientCommand::SetDeafened(true)))
                && s.commands
                    .iter()
                    .any(|c| matches!(c, ClientCommand::ListShareSources(true)))
                && s.commands
                    .iter()
                    .any(|c| matches!(c, ClientCommand::StartCamera))
                && s.model.ui.page == Page::Settings
        }));

        // Clicking Settings again closes Settings.
        cx.simulate_click(point(px(207.0), px(78.0)), Default::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.page != Page::Settings));

        // Clicking Leave button (~x=205, y=28) emits Leave without opening the connection popover.
        cx.simulate_click(point(px(205.0), px(28.0)), Default::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.iter().any(|c| matches!(c, ClientCommand::Leave))
                && s.model.ui.open_menu.is_none()
        }));
    }

    #[gpui::test]
    fn the_encryption_warning_opens_the_connection_info_and_no_popover(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                let failed = Encryption {
                    failed: true,
                    ..Encryption::default()
                };
                s.event(ClientEvent::Encryption(failed), cx);
            });
        });
        let (_harness, cx) = cx.add_window_view(|_window, cx| {
            let dock = cx.new(|cx| DockView::with_view_app(ViewApp::Test(store.clone()), cx));
            DockHarness { dock }
        });
        cx.run_until_parked();
        let info = Content::ConnectionInfo;
        // A second press leaves the tab as it is.
        for _ in 0..2 {
            let badge = cx.debug_bounds("dock-e2ee-warning").expect("the warning");
            cx.simulate_click(badge.center(), Default::default());
            cx.run_until_parked();
            store.read_with(cx, |s, _| {
                let layout = &s.model.chat.layout;
                let front = layout.active_pane().and_then(|pane| layout.front_tab(pane));
                assert_eq!(front.map(|tab| &tab.content), Some(&info));
                assert!(s.model.ui.open_menu.is_none());
            });
        }
    }

    #[gpui::test]
    fn dock_disables_share_and_camera_outside_call_and_while_starting(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.event(ClientEvent::Call(CallState::default()), cx);
                let mut settings = NativeSettings::default();
                settings.audio.input_mode = StoredInputMode::PushToTalk;
                s.event(ClientEvent::Settings(std::sync::Arc::new(settings)), cx);
                s.actions.clear();
                s.commands.clear();
            });
        });

        let (_harness, cx) = cx.add_window_view(|_window, cx| {
            let dock = cx.new(|cx| DockView::with_view_app(ViewApp::Test(store.clone()), cx));
            DockHarness { dock }
        });
        cx.run_until_parked();

        // Without a connection bar, the control row is at ~y=28.
        // Share (~x=120) and Camera (~x=163) must be disabled outside a call.
        cx.simulate_click(point(px(120.0), px(28.0)), Default::default());
        cx.simulate_click(point(px(163.0), px(28.0)), Default::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.is_empty() && s.model.needs_talk_key_warning()
        }));

        // Re-enter call with Starting states -> still disabled.
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.event(ClientEvent::Share(ShareState::Starting), cx);
                s.event(ClientEvent::Camera(ShareState::Starting), cx);
                s.actions.clear();
                s.commands.clear();
            });
        });
        cx.run_until_parked();

        let _ = Bounds::new(point(px(0.0), px(0.0)), size(px(240.0), px(140.0)));
        cx.simulate_click(point(px(120.0), px(78.0)), Default::default());
        cx.simulate_click(point(px(163.0), px(78.0)), Default::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.commands.is_empty()));
    }
}
