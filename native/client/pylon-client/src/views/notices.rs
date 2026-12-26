// Top-of-window priority banner (`Changed::BANNER`) and floating stage notices (`Changed::OVERLAY`).

use std::{rc::Rc, time::Instant};

use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, FontWeight, MouseButton, SharedString, Window,
    deferred, div, prelude::*, px,
};
use pylon_client_state::{
    Action, Banner, BannerAction, BannerKind, Changed, MAX_NOTICES, MigrationAction, TimedNotice,
    UpdaterAction,
};
use pylon_ui::{
    Icon, emoji_text,
    motion::{Moves, TOAST, appears},
    theme,
    widgets::{Button, ButtonSize, ButtonVariant, TAB_STRIP_HEIGHT},
};

use crate::{
    app::{ClientApp, ModelChanged},
    views::header::HEADER_HEIGHT,
};

type VoidFn = Rc<dyn Fn(&mut Window, &mut App)>;
type DismissFn = Rc<dyn Fn(u64, &mut Window, &mut App)>;

pub struct BannerView {
    app: Entity<ClientApp>,
}

impl BannerView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(Changed::BANNER) {
                cx.notify();
            }
        })
        .detach();
        Self { app }
    }
}

impl Render for BannerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (banner, device_reset_notice, servers_decrypt_failed_notice, apply_error_banner) = {
            let model = self.app.read(cx).model();
            (
                model.active_banner(Instant::now()),
                model.host.migration.device_reset_notice,
                model.host.migration.servers_decrypt_failed_notice,
                model.host.updater.apply_error_banner.clone(),
            )
        };
        if banner.is_none()
            && !device_reset_notice
            && !servers_decrypt_failed_notice
            && apply_error_banner.is_none()
        {
            return div().into_any_element();
        }

        let app_turn_on = self.app.clone();
        let on_turn_video_on: VoidFn = Rc::new(move |_, cx| {
            app_turn_on.update(cx, |app, cx| app.trigger_turn_video_on(cx));
        });
        let app_retry = self.app.clone();
        let on_retry_video: VoidFn = Rc::new(move |_, cx| {
            app_retry.update(cx, |app, cx| app.act(Action::RetryVideo, cx));
        });
        let app_dismiss_device = self.app.clone();
        let on_dismiss_device_reset: VoidFn = Rc::new(move |_, cx| {
            app_dismiss_device.update(cx, |app, cx| {
                app.act(
                    Action::Migration(MigrationAction::DismissDeviceResetNotice),
                    cx,
                );
            });
        });
        let app_dismiss_decrypt = self.app.clone();
        let on_dismiss_servers_decrypt: VoidFn = Rc::new(move |_, cx| {
            app_dismiss_decrypt.update(cx, |app, cx| {
                app.act(
                    Action::Migration(MigrationAction::DismissServersDecryptFailedNotice),
                    cx,
                );
            });
        });
        let app_dismiss_update_error = self.app.clone();
        let on_dismiss_update_error: VoidFn = Rc::new(move |_, cx| {
            app_dismiss_update_error.update(cx, |app, cx| {
                app.act(Action::Updater(UpdaterAction::DismissApplyErrorBanner), cx);
            });
        });

        let mut stack = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .bg(theme::ground(theme::Ground::Page));

        if let Some(banner) = banner {
            stack = stack.child(render_banner(banner, on_turn_video_on, on_retry_video));
        }
        if let Some(message) = apply_error_banner {
            stack = stack.child(render_migration_notice(
                "updater-apply-error-banner",
                "updater-apply-error-dismiss",
                theme::danger_tint(),
                Icon::AlertTriangle,
                theme::danger(),
                message,
                on_dismiss_update_error,
            ));
        }
        if servers_decrypt_failed_notice {
            stack = stack.child(render_migration_notice(
                "migration-servers-decrypt-notice",
                "migration-servers-decrypt-dismiss",
                theme::danger_tint(),
                Icon::AlertTriangle,
                theme::danger(),
                "Saved server passwords from Pylon 0.1 could not be decrypted. Please sign in again.",
                on_dismiss_servers_decrypt,
            ));
        }
        if device_reset_notice {
            stack = stack.child(render_migration_notice(
                "migration-device-reset-notice",
                "migration-device-reset-dismiss",
                theme::surface(),
                Icon::AlertTriangle,
                theme::info(),
                "Pylon now uses your system default audio devices because Pylon 0.1 audio device IDs do not carry over.",
                on_dismiss_device_reset,
            ));
        }
        stack.into_any_element()
    }
}

fn render_migration_notice(
    banner_id: &'static str,
    dismiss_id: &'static str,
    bg: gpui::Rgba,
    icon: Icon,
    icon_color: gpui::Rgba,
    message: impl Into<SharedString>,
    on_dismiss: VoidFn,
) -> AnyElement {
    let message = message.into();
    div()
        .id(banner_id)
        .debug_selector(move || banner_id.to_string())
        .flex_none()
        .w_full()
        .px(px(theme::SPACE_4))
        .py(px(theme::SPACE_2))
        .bg(bg)
        .border_b_1()
        .border_color(theme::border())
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
                .gap(px(theme::SPACE_2))
                .child(div().flex_none().child(icon.render(px(16.0), icon_color)))
                .child(
                    div()
                        .debug_selector(move || format!("{banner_id}-text"))
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(message),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("{dismiss_id}-wrap")))
                .debug_selector(move || dismiss_id.to_string())
                .flex_none()
                .child(
                    Button::new(dismiss_id, "Dismiss")
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Sm)
                        .on_click(move |window, cx| on_dismiss(window, cx)),
                ),
        )
        .into_any_element()
}

fn render_banner(banner: Banner, on_turn_video_on: VoidFn, on_retry_video: VoidFn) -> AnyElement {
    let (bg, icon, icon_color) = match banner.kind {
        BannerKind::UpdateRequired | BannerKind::SessionEnded | BannerKind::AfterCrashes => {
            (theme::danger_tint(), Icon::AlertTriangle, theme::danger())
        }
        BannerKind::SafeMode | BannerKind::VideoOff => {
            (theme::surface(), Icon::AlertTriangle, theme::warning())
        }
        BannerKind::VideoRestarting | BannerKind::EventReconnecting => {
            (theme::surface(), Icon::AlertTriangle, theme::warning())
        }
        BannerKind::VideoSoftware => (theme::surface(), Icon::AlertTriangle, theme::info()),
        BannerKind::RejoinedAfterCrash => (theme::success_tint(), Icon::Check, theme::success()),
    };

    let action_el = banner.action.map(|act| {
        let (id, label, handler) = match act {
            BannerAction::TurnVideoOn => {
                ("banner-turn-video-on", "Turn video on", on_turn_video_on)
            }
            BannerAction::RetryVideo => ("banner-retry-video", "Retry", on_retry_video),
        };
        div()
            .id(SharedString::from(format!("{id}-wrap")))
            .debug_selector(move || id.to_string())
            .flex_none()
            .child(
                Button::new(id, label)
                    .variant(ButtonVariant::Primary)
                    .size(ButtonSize::Sm)
                    .on_click(move |window, cx| handler(window, cx)),
            )
    });

    div()
        .flex_none()
        .w_full()
        .bg(theme::ground(theme::Ground::Page))
        .child(
            div()
                .id("top-banner")
                .debug_selector(|| "top-banner".to_string())
                .flex_none()
                .w_full()
                .px(px(theme::SPACE_4))
                .py(px(theme::SPACE_2))
                .bg(bg)
                .border_b_1()
                .border_color(theme::border())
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
                        .gap(px(theme::SPACE_2))
                        .child(icon.render(px(16.0), icon_color))
                        .child(
                            div()
                                .debug_selector(|| "top-banner-text".to_string())
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(theme::TEXT_SM))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child(emoji_text(banner.text)),
                        ),
                )
                .children(action_el),
        )
        .into_any_element()
}

const TOAST_TOP: f32 = HEADER_HEIGHT + 6.0;
const TOAST_TOP_BELOW_TABS: f32 = HEADER_HEIGHT + TAB_STRIP_HEIGHT + 6.0;

pub struct NoticesView {
    app: Entity<ClientApp>,
    below_tabs: bool,
}

impl NoticesView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::with_placement(app, false, cx)
    }

    /// Creates a notice overlay offset below the tab strip so toasts clear tab titles.
    pub fn below_tabs(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::with_placement(app, true, cx)
    }

    fn with_placement(app: Entity<ClientApp>, below_tabs: bool, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();
        Self { app, below_tabs }
    }
}

impl Render for NoticesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notices = self.app.read(cx).model().ui.notices.clone();
        if notices.is_empty() {
            return div().into_any_element();
        }

        let app = self.app.clone();
        let on_dismiss: DismissFn = Rc::new(move |id, _, cx| {
            app.update(cx, |app, cx| app.act(Action::DismissNotice(id), cx));
        });

        let top_offset = if self.below_tabs {
            TOAST_TOP_BELOW_TABS
        } else {
            TOAST_TOP
        };
        render_notices(&notices, top_offset, on_dismiss)
    }
}

fn render_notices(notices: &[TimedNotice], top_offset: f32, on_dismiss: DismissFn) -> AnyElement {
    let skip = notices.len().saturating_sub(MAX_NOTICES);
    let items: Vec<AnyElement> = notices
        .iter()
        .skip(skip)
        .map(|n| {
            let id = n.id;
            let on_dismiss = on_dismiss.clone();
            let toast_id = SharedString::from(format!("notice-toast-{id}"));
            let dbg_toast_id = toast_id.clone();
            div()
                .id(toast_id)
                .debug_selector(move || dbg_toast_id.to_string())
                .max_w(px(340.0))
                .px(px(theme::SPACE_3))
                .py(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::canvas())
                .border_1()
                .border_color(theme::border_light())
                .hover(|s| s.border_color(theme::primary()))
                .shadow(theme::floating_shadows())
                .cursor(CursorStyle::PointingHand)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_2))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text())
                        .child(emoji_text(n.text.clone())),
                )
                .child(Icon::X.render(px(14.0), theme::text_3()))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    on_dismiss(id, window, cx);
                })
        })
        .zip(notices.iter().skip(skip))
        .map(|(toast, notice)| {
            let id = ("notice-appears", notice.id);
            appears(toast, id, TOAST, Moves::Overlays).into_any_element()
        })
        .collect();

    deferred(
        div()
            .absolute()
            // Clear the header (and the tab strip when rendered over panes), over no composer control.
            .top(px(top_offset))
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::SPACE_2))
            .children(items),
    )
    .with_priority(10)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    struct BannerHarness {
        banner: Banner,
        turn_video_on_clicks: Rc<Cell<u32>>,
        retry_video_clicks: Rc<Cell<u32>>,
    }

    impl Render for BannerHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let turn = self.turn_video_on_clicks.clone();
            let retry = self.retry_video_clicks.clone();
            div().size_full().child(render_banner(
                self.banner.clone(),
                Rc::new(move |_, _| turn.set(turn.get() + 1)),
                Rc::new(move |_, _| retry.set(retry.get() + 1)),
            ))
        }
    }

    struct NoticesHarness {
        notices: Vec<TimedNotice>,
        below_tabs: bool,
        dismissed: Rc<RefCell<Vec<u64>>>,
    }

    impl Render for NoticesHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let dismissed = self.dismissed.clone();
            let top_offset = if self.below_tabs {
                TOAST_TOP_BELOW_TABS
            } else {
                TOAST_TOP
            };
            div().size_full().child(render_notices(
                &self.notices,
                top_offset,
                Rc::new(move |id, _, _| dismissed.borrow_mut().push(id)),
            ))
        }
    }

    #[gpui::test]
    fn banner_retry_and_turn_video_on_buttons_fire_expected_handlers(
        cx: &mut gpui::TestAppContext,
    ) {
        let turn_clicks = Rc::new(Cell::new(0));
        let retry_clicks = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _cx| {
            window.resize(size(px(1000.0), px(200.0)));
            BannerHarness {
                banner: Banner {
                    kind: BannerKind::VideoOff,
                    text: "Video is off (audio continues)".into(),
                    action: Some(BannerAction::RetryVideo),
                },
                turn_video_on_clicks: turn_clicks.clone(),
                retry_video_clicks: retry_clicks.clone(),
            }
        });
        cx.run_until_parked();
        let retry_bounds = cx
            .debug_bounds("banner-retry-video")
            .expect("retry button bounds");
        cx.simulate_click(retry_bounds.center(), Default::default());
        assert_eq!(retry_clicks.get(), 1);
        assert_eq!(turn_clicks.get(), 0);

        let turn_clicks2 = Rc::new(Cell::new(0));
        let retry_clicks2 = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _cx| {
            window.resize(size(px(1000.0), px(200.0)));
            BannerHarness {
                banner: Banner {
                    kind: BannerKind::SafeMode,
                    text: "Audio only: Pylon crashed twice".into(),
                    action: Some(BannerAction::TurnVideoOn),
                },
                turn_video_on_clicks: turn_clicks2.clone(),
                retry_video_clicks: retry_clicks2.clone(),
            }
        });
        cx.run_until_parked();
        let turn_bounds = cx
            .debug_bounds("banner-turn-video-on")
            .expect("turn video on button bounds");
        cx.simulate_click(turn_bounds.center(), Default::default());
        assert_eq!(turn_clicks2.get(), 1);
        assert_eq!(retry_clicks2.get(), 0);
    }

    #[gpui::test]
    fn long_crash_banner_stays_within_800px_window_bounds(cx: &mut gpui::TestAppContext) {
        let long_path = "/home/example/.local/share/pylon/logs/client-crash-2026-12-25T09-26-47Z-worker-failure.log";
        let text = format!(
            "Stopping after 3 worker failures within 60 s (last: decoder fault). Check {long_path}."
        );
        let (_, cx) = cx.add_window_view(|_, _cx| BannerHarness {
            banner: Banner {
                kind: BannerKind::AfterCrashes,
                text: text.clone(),
                action: None,
            },
            turn_video_on_clicks: Rc::new(Cell::new(0)),
            retry_video_clicks: Rc::new(Cell::new(0)),
        });
        cx.simulate_resize(size(px(800.0), px(200.0)));
        cx.run_until_parked();
        let banner_bounds = cx.debug_bounds("top-banner").expect("top-banner bounds");
        let text_bounds = cx
            .debug_bounds("top-banner-text")
            .expect("top-banner-text bounds");
        assert!(banner_bounds.right() <= px(800.0), "{banner_bounds:?}");
        assert!(
            text_bounds.right() <= banner_bounds.right() - px(theme::SPACE_4),
            "text overflowed banner right edge: text={text_bounds:?} banner={banner_bounds:?}"
        );
        assert!(
            text_bounds.left() >= banner_bounds.left(),
            "text escaped banner left edge: text={text_bounds:?} banner={banner_bounds:?}"
        );

        let (_, cx) = cx.add_window_view(|_, _cx| BannerHarness {
            banner: Banner {
                kind: BannerKind::SafeMode,
                text: text.clone(),
                action: Some(BannerAction::TurnVideoOn),
            },
            turn_video_on_clicks: Rc::new(Cell::new(0)),
            retry_video_clicks: Rc::new(Cell::new(0)),
        });
        cx.simulate_resize(size(px(800.0), px(200.0)));
        cx.run_until_parked();
        let banner_bounds = cx.debug_bounds("top-banner").expect("top-banner bounds");
        let text_bounds = cx
            .debug_bounds("top-banner-text")
            .expect("top-banner-text bounds");
        let action_bounds = cx
            .debug_bounds("banner-turn-video-on")
            .expect("action button bounds");
        assert!(
            action_bounds.right() <= px(800.0),
            "action button overflowed window: {action_bounds:?}"
        );
        assert!(
            text_bounds.right() <= action_bounds.left(),
            "text overlapped action button: text={text_bounds:?} action={action_bounds:?}"
        );
        assert!(banner_bounds.right() <= px(800.0), "{banner_bounds:?}");

        // Also check inside the full 800x500 main window alongside the sidebar.
        let mut model = crate::views::test_window::signed_out();
        let _ = model.host(
            pylon_client_state::HostChange::Start(pylon_client_state::StartHost {
                rejoined_after_crash: false,
                resuming_session: false,
                after_crashes: Some(text),
            }),
            Instant::now(),
        );
        let mut w = crate::views::test_window::open_sized(model, 800.0, 500.0, cx);
        let card = w.bounds("main-canvas-card").expect("main-canvas-card");
        let banner_bounds = w.bounds("top-banner").expect("top-banner");
        let text_bounds = w.bounds("top-banner-text").expect("top-banner-text");
        assert!(
            banner_bounds.right() <= card.right(),
            "{banner_bounds:?} vs {card:?}"
        );
        assert!(
            text_bounds.right() <= banner_bounds.right() - px(theme::SPACE_4),
            "text overflowed banner inside main card: text={text_bounds:?} banner={banner_bounds:?}"
        );
    }

    #[gpui::test]
    fn notices_cap_at_three_and_click_dismisses_target_notice(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let dismissed = Rc::new(RefCell::new(Vec::new()));
        let notices = (1..=4)
            .map(|id| TimedNotice {
                id,
                text: format!("Notice {id}"),
                expires_at: now + Duration::from_secs(5),
            })
            .collect();

        let (_, cx) = cx.add_window_view(|window, _cx| {
            window.resize(size(px(800.0), px(600.0)));
            NoticesHarness {
                notices,
                below_tabs: true,
                dismissed: dismissed.clone(),
            }
        });
        cx.run_until_parked();

        // Oldest notice (1) is omitted so at most 3 render.
        assert!(cx.debug_bounds("notice-toast-1").is_none());
        assert!(cx.debug_bounds("notice-toast-2").is_some());
        let b3 = cx.debug_bounds("notice-toast-3").expect("notice 3 bounds");
        assert!(cx.debug_bounds("notice-toast-4").is_some());

        cx.simulate_click(b3.center(), Default::default());
        assert_eq!(*dismissed.borrow(), vec![3]);
    }

    #[gpui::test]
    fn a_toast_covers_no_control_of_a_composer_in_one_pane_or_two(cx: &mut gpui::TestAppContext) {
        use crate::views::test_window::{DM_MIA, GAMES, connected, open};
        use pylon_client_state::{TabAction, chat::layout::Side};

        let mut model = connected();
        model.ui.notices.push(TimedNotice {
            id: 1,
            text: "Your microphone is muted".into(),
            expires_at: Instant::now() + Duration::from_secs(60),
        });
        let mut w = open(model, cx);
        w.tab(TabAction::OpenChat(DM_MIA.into()));
        let clear_of_the_composer = |w: &mut crate::views::test_window::TestWindow<'_>| {
            let toast = w.bounds("notice-toast-1").expect("the toast is up");
            for control in ["composer-call", "composer-box"] {
                let held = w.bounds(control).expect(control);
                assert!(
                    !toast.intersects(&held),
                    "{toast:?} over {control} {held:?}"
                );
            }
            toast
        };
        let toast = clear_of_the_composer(&mut w);
        // Below the header and tab strip so tab titles stay clear.
        assert_eq!(toast.top(), px(HEADER_HEIGHT + TAB_STRIP_HEIGHT + 6.0));
        assert!(
            toast.top() >= px(HEADER_HEIGHT + TAB_STRIP_HEIGHT),
            "toast overlaps tab strip band: {toast:?}"
        );
        assert!((toast.center().x - px(640.0)).abs() <= px(1.0), "{toast:?}");

        // Beside another chat, on either side.
        for side in [Side::Left, Side::Right] {
            let pinned = w.tab_of(&crate::views::test_window::chat(DM_MIA));
            w.tab(TabAction::Pin(pinned));
            w.tab(TabAction::OpenChat(GAMES.into()));
            w.tab(TabAction::Split { tab: pinned, side });
            assert_eq!(w.layout().panes().len(), 2);
            clear_of_the_composer(&mut w);
            let games = w.tab_of(&crate::views::test_window::chat(GAMES));
            w.tab(TabAction::Close(games));
        }
    }

    #[gpui::test]
    fn a_toast_drops_in_and_can_be_dismissed_in_its_first_frame(cx: &mut gpui::TestAppContext) {
        for on in [true, false] {
            crate::views::sidebar::moving::tests::motion(|switches| switches.overlays = on, cx);
            let dismissed = Rc::new(RefCell::new(Vec::new()));
            let notice = TimedNotice {
                id: 7,
                text: "Notice".into(),
                expires_at: Instant::now() + Duration::from_secs(5),
            };
            let (_, cx) = cx.add_window_view(|_, _| NoticesHarness {
                notices: vec![notice],
                below_tabs: false,
                dismissed: dismissed.clone(),
            });
            let toast = cx.debug_bounds("notice-toast-7").expect("a toast");
            let off = if on { px(-18.0) } else { px(0.0) };
            assert_eq!(toast.top(), px(TOAST_TOP) + off);
            cx.simulate_click(toast.center(), Default::default());
            assert_eq!(*dismissed.borrow(), [7]);
        }
    }

    #[gpui::test]
    fn migration_notices_show_on_sign_in_and_connected_views_and_dismiss_independently(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::views::test_window::{connected, open_sized, signed_out};
        use pylon_client_state::{HostChange, MigrationHost};

        // Signed-out screen shows both notices and fits cleanly inside the 800px window.
        let mut model = signed_out();
        let _ = model.host(
            HostChange::Migration(MigrationHost {
                device_reset_notice: true,
                servers_decrypt_failed_notice: true,
                can_delete_old_electron_data: false,
                old_electron_data_path: None,
            }),
            Instant::now(),
        );
        let mut w = open_sized(model, 800.0, 500.0, cx);
        let card = w.bounds("main-canvas-card").expect("main-canvas-card");
        for (notice, dismiss) in [
            (
                "migration-servers-decrypt-notice",
                "migration-servers-decrypt-dismiss",
            ),
            (
                "migration-device-reset-notice",
                "migration-device-reset-dismiss",
            ),
        ] {
            let b = w.bounds(notice).expect(notice);
            let d = w.bounds(dismiss).expect(dismiss);
            assert!(b.right() <= card.right(), "{b:?} vs {card:?}");
            assert!(d.right() <= b.right(), "{d:?} vs {b:?}");
        }

        // Dismissing decrypt notice clears only that notice.
        w.click("migration-servers-decrypt-dismiss");
        assert!(!w.shows("migration-servers-decrypt-notice"));
        assert!(w.shows("migration-device-reset-notice"));
        assert!(w.model(|m| !m.host.migration.servers_decrypt_failed_notice));
        assert!(w.model(|m| m.host.migration.device_reset_notice));

        // Dismissing device reset notice clears the remaining notice.
        w.click("migration-device-reset-dismiss");
        assert!(!w.shows("migration-device-reset-notice"));
        assert!(w.model(|m| !m.host.migration.device_reset_notice));

        // Connected shell also shows the notice banner and dismisses it.
        let mut model = connected();
        let _ = model.host(
            HostChange::Migration(MigrationHost {
                device_reset_notice: true,
                servers_decrypt_failed_notice: false,
                can_delete_old_electron_data: false,
                old_electron_data_path: None,
            }),
            Instant::now(),
        );
        let mut w = open_sized(model, 1000.0, 600.0, cx);
        assert!(w.shows("migration-device-reset-notice"));
        w.click("migration-device-reset-dismiss");
        assert!(!w.shows("migration-device-reset-notice"));
    }

    #[gpui::test]
    fn updater_apply_error_banner_renders_and_dismisses(cx: &mut gpui::TestAppContext) {
        use crate::views::test_window::{connected, open_sized};
        use pylon_client_state::{HostChange, UpdaterHost};

        let mut model = connected();
        let _ = model.host(
            HostChange::Updater(UpdaterHost {
                apply_error_banner: Some(
                    "The update was cancelled. Please try again from Settings.".into(),
                ),
                ..Default::default()
            }),
            Instant::now(),
        );
        let mut w = open_sized(model, 800.0, 500.0, cx);
        let card = w.bounds("main-canvas-card").expect("main-canvas-card");
        let banner = w
            .bounds("updater-apply-error-banner")
            .expect("updater-apply-error-banner");
        let dismiss = w
            .bounds("updater-apply-error-dismiss")
            .expect("updater-apply-error-dismiss");
        assert!(banner.right() <= card.right(), "{banner:?} vs {card:?}");
        assert!(
            dismiss.right() <= banner.right(),
            "{dismiss:?} vs {banner:?}"
        );

        w.click("updater-apply-error-dismiss");
        assert!(!w.shows("updater-apply-error-banner"));
        assert!(w.model(|m| m.host.updater.apply_error_banner.is_none()));
    }
}
