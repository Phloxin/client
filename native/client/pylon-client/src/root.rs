// Root GPUI window view for `pylon-client`, plus the small `--already-running` dialog window.
//
// Owns every top-level view entity (each subscribed to its own `Changed` bits), calls
// `VideoLayerHandle::commit_deferred` via `cx.defer` on every frame, draws a 32 px client-side
// title strip when the compositor declines server decorations, reconciles window fullscreen /
// visibility / focus with `ClientModel`, and records per-frame render timings for `--stats-file`.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use gpui::{
    App, Context, Decorations, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    KeyUpEvent, Keystroke, MouseButton, MouseDownEvent, Window, div, prelude::*, px,
};
use pylon_call_api::{KeyCombo, KeyName};
use pylon_client_state::{Action, Changed, OpenMenu, Page, WindowHost};
use pylon_global_keys::Modifiers as KeyModifiers;
use pylon_ui::{
    FONT_FAMILY, Icon, theme,
    widgets::{Button, ButtonSize, ButtonVariant, IconButton},
};

use crate::{
    app::{ClientApp, ControlCommand, ModelChanged},
    views::{
        call_page::CallPageView,
        confirm::ConfirmDialogView,
        connection::ConnectionPopoverView,
        dock::DockView,
        incoming::IncomingCallView,
        member_menu::MemberMenuView,
        notices::{BannerView, NoticesView},
        settings::SettingsView,
        share_picker::SharePickerView,
        sidebar::SidebarView,
        sign_in::SignInView,
        stage::StageView,
        stream_settings::StreamSettingsView,
        tile_menu::TileMenuView,
    },
};

/// Height in logical pixels of the fallback client-side title strip (GNOME).
const CLIENT_TITLEBAR_HEIGHT: f32 = 32.0;

/// Frame count and render timing metrics accumulated by `RootView` for `--stats-file`.
#[derive(Debug)]
pub struct FrameStats {
    pub started: Instant,
    pub frame_count: u64,
    pub render_times_us: Vec<u64>,
    pub window_width: f32,
    pub window_height: f32,
    pub scale_factor: f32,
}

impl Default for FrameStats {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            frame_count: 0,
            render_times_us: Vec::with_capacity(512),
            window_width: 1280.0,
            window_height: 800.0,
            scale_factor: 1.0,
        }
    }
}

pub struct RootView {
    app: Entity<ClientApp>,
    focus_handle: FocusHandle,
    stats: Arc<Mutex<FrameStats>>,

    // Sub-views (each subscribes independently to its own `Changed` bits).
    sign_in: Entity<SignInView>,
    sidebar: Entity<SidebarView>,
    dock: Entity<DockView>,
    stage: Entity<StageView>,
    call_page: Entity<CallPageView>,
    settings: Entity<SettingsView>,
    banner: Entity<BannerView>,
    notices: Entity<NoticesView>,
    incoming: Entity<IncomingCallView>,
    confirm: Entity<ConfirmDialogView>,
    member_menu: Entity<MemberMenuView>,
    connection: Entity<ConnectionPopoverView>,
    tile_menu: Entity<TileMenuView>,
    share_picker: Entity<SharePickerView>,
    stream_settings: Entity<StreamSettingsView>,
}

impl RootView {
    pub fn new(
        app: Entity<ClientApp>,
        stats: Arc<Mutex<FrameStats>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        // Notify RootView on structural changes (page switches, stage visibility / hidden tile
        // commits, banners, fullscreen, overlays, or quit) so `commit_deferred` always runs.
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(
                Changed::SIGN_IN
                    | Changed::STAGE
                    | Changed::BANNER
                    | Changed::OVERLAY
                    | Changed::SIDEBAR
                    | Changed::SETTINGS,
            ) {
                cx.notify();
            }
        })
        .detach();

        // Recover focus back to RootView whenever focus leaves the root subtree (for example when
        // a closing modal restores a focus handle belonging to a previously unmounted page).
        let root_fh = focus_handle.clone();
        cx.on_focus_out(&focus_handle, window, move |_this, _ev, window, cx| {
            let fh = root_fh.clone();
            window.defer(cx, move |window, cx| {
                if !fh.contains_focused(window, cx) {
                    window.focus(&fh, cx);
                }
            });
        })
        .detach();

        // Observe OS window visibility (minimised), activation (focused), and bounds (fullscreen).
        let app_vis = app.clone();
        window
            .observe_window_visibility(move |visibility, window, cx| {
                let host = WindowHost {
                    minimised: !visibility.is_visible(),
                    fullscreen: window.is_fullscreen(),
                    focused: window.is_window_active(),
                };
                app_vis.update(cx, |app, cx| app.update_window_state(host, cx));
            })
            .detach();

        let app_act = app.clone();
        cx.observe_window_activation(window, move |_this, window, cx| {
            let host = WindowHost {
                minimised: !window.is_visible(),
                fullscreen: window.is_fullscreen(),
                focused: window.is_window_active(),
            };
            app_act.update(cx, |app, cx| app.update_window_state(host, cx));
        })
        .detach();

        let app_bounds = app.clone();
        cx.observe_window_bounds(window, move |_this, window, cx| {
            let host = WindowHost {
                minimised: !window.is_visible(),
                fullscreen: window.is_fullscreen(),
                focused: window.is_window_active(),
            };
            app_bounds.update(cx, |app, cx| app.update_window_state(host, cx));
        })
        .detach();

        // Sync initial window state right away.
        let initial_host = WindowHost {
            minimised: !window.is_visible(),
            fullscreen: window.is_fullscreen(),
            focused: window.is_window_active(),
        };
        app.update(cx, |app, cx| app.update_window_state(initial_host, cx));

        let sign_in = cx.new(|cx| SignInView::new(app.clone(), window, cx));
        let sidebar = cx.new(|cx| SidebarView::new(app.clone(), cx));
        let dock = cx.new(|cx| DockView::new(app.clone(), cx));
        let stage = cx.new(|cx| StageView::new(app.clone(), cx));
        let call_page = cx.new(|cx| CallPageView::new(app.clone(), stage.clone(), cx));
        let settings = cx.new(|cx| SettingsView::new(app.clone(), cx));
        let banner = cx.new(|cx| BannerView::new(app.clone(), cx));
        let notices = cx.new(|cx| NoticesView::new(app.clone(), cx));
        let incoming = cx.new(|cx| IncomingCallView::new(app.clone(), cx));
        let confirm = cx.new(|cx| ConfirmDialogView::new(app.clone(), cx));
        let member_menu = cx.new(|cx| MemberMenuView::new(app.clone(), cx));
        let connection = cx.new(|cx| ConnectionPopoverView::new(app.clone(), cx));
        let tile_menu = cx.new(|cx| TileMenuView::new(app.clone(), cx));
        let share_picker = cx.new(|cx| SharePickerView::new(app.clone(), cx));
        let stream_settings = cx.new(|cx| StreamSettingsView::new(app.clone(), cx));

        Self {
            app,
            focus_handle,
            stats,
            sign_in,
            sidebar,
            dock,
            stage,
            call_page,
            settings,
            banner,
            notices,
            incoming,
            confirm,
            member_menu,
            connection,
            tile_menu,
            share_picker,
            stream_settings,
        }
    }

    pub fn app(&self) -> &Entity<ClientApp> {
        &self.app
    }

    /// Executes a `--test-hooks` control command against this window and its `ClientApp`.
    pub fn apply_control_command(
        &mut self,
        cmd: ControlCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            ControlCommand::Keystroke { key } => {
                match Keystroke::parse_with_os(&key, cx.platform_info().os) {
                    Ok(ks) => {
                        // Defer dispatch so a keystroke handled by RootView (such as Escape)
                        // does not re-enter an active update of RootView.
                        window.defer(cx, move |window, cx| {
                            let _ = window.dispatch_keystroke(ks, cx);
                        });
                    }
                    Err(err) => {
                        tracing::warn!(%key, %err, "control command keystroke: invalid keystroke");
                    }
                }
            }
            ControlCommand::Quit => {
                let close_now = self.app.update(cx, |app, cx| app.begin_quit(cx));
                if close_now {
                    window.remove_window();
                    cx.quit();
                }
            }
            other => {
                self.app
                    .update(cx, |app, cx| app.handle_control_command(other, cx));
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let key_str = event.keystroke.key.as_str();

        // When the model is actively capturing a key combination, route keys straight to capture
        // (bare Escape cancels via the standard Escape priority rule).
        let capturing_key = self.app.read(cx).model().ui.capturing_key.is_some();
        if capturing_key {
            if key_str == "escape" && no_mods {
                self.app.update(cx, |app, cx| app.act(Action::Escape, cx));
            } else if !event.is_held
                && let Some(combo) = keystroke_to_combo(&event.keystroke)
            {
                self.app
                    .update(cx, |app, cx| app.act(Action::KeyCaptured(combo), cx));
            }
            return;
        }

        if key_str == "escape" && no_mods {
            self.app.update(cx, |app, cx| app.act(Action::Escape, cx));
            return;
        }

        // Window-level Tab / Shift+Tab cycling (modals trap Tab in capture_key_down and stop
        // propagation before reaching RootView).
        if key_str == "tab" && !mods.control && !mods.alt && !mods.platform {
            if mods.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }

        // Skip focused-window shortcut matching while typing in a text field or inside a modal.
        let text_input_active = window
            .context_stack()
            .iter()
            .any(|ctx| ctx.contains("TextInput"));
        let modal_active = {
            let ui = &self.app.read(cx).model().ui;
            ui.confirm.is_some()
                || ui.share_picker.is_some()
                || matches!(ui.open_menu, Some(OpenMenu::StreamSettings))
        };
        if text_input_active || modal_active {
            return;
        }

        if let Some((key_name, key_mods)) = keystroke_to_key_input(&event.keystroke) {
            let matched = self.app.update(cx, |app, cx| {
                app.handle_focused_key_down(key_name, key_mods, event.is_held, cx)
            });
            if matched {
                return;
            }
        }

        if key_str == "f11" && no_mods {
            self.app
                .update(cx, |app, cx| app.act(Action::ToggleFullscreen, cx));
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some((key_name, _)) = keystroke_to_key_input(&event.keystroke) {
            self.app
                .update(cx, |app, cx| app.handle_focused_key_up(&key_name, cx));
        }
    }

    fn render_client_titlebar(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let app_close = self.app.clone();
        div()
            .id("client-titlebar")
            .h(px(CLIENT_TITLEBAR_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(theme::SPACE_3))
            .bg(theme::background())
            .border_b_1()
            .border_color(theme::border())
            .on_mouse_down(MouseButton::Left, |ev: &MouseDownEvent, window, _| {
                if ev.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child("Pylon"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_1))
                    .child(
                        IconButton::new("titlebar-minimize", Icon::Minimize)
                            .variant(ButtonVariant::Ghost)
                            .size(px(24.0))
                            .icon_size(px(14.0))
                            .on_click(|window, _| window.minimize_window()),
                    )
                    .child(
                        IconButton::new("titlebar-maximize", Icon::Maximize)
                            .variant(ButtonVariant::Ghost)
                            .size(px(24.0))
                            .icon_size(px(14.0))
                            .on_click(|window, _| window.zoom_window()),
                    )
                    .child(
                        IconButton::new("titlebar-close", Icon::X)
                            .variant(ButtonVariant::Ghost)
                            .size(px(24.0))
                            .icon_size(px(14.0))
                            .on_click(move |window, cx| {
                                let close_now = app_close.update(cx, |app, cx| app.begin_quit(cx));
                                if close_now {
                                    window.remove_window();
                                }
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Focusable for RootView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_started = Instant::now();

        let (layer, page, sidebar_width, wants_fullscreen, leaving) = {
            let app = self.app.read(cx);
            let m = app.model();
            (
                app.layer(),
                m.ui.page.clone(),
                m.core
                    .settings
                    .interface
                    .sidebar_width
                    .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH),
                m.wants_fullscreen(),
                app.is_leaving_to_quit(),
            )
        };

        // Reconcile model-requested fullscreen transitions with the OS window.
        if wants_fullscreen != window.is_fullscreen() {
            window.toggle_fullscreen();
        }

        // Flush deferred layer commits right after GPUI presents this frame.
        if let Some(layer_commit) = layer {
            cx.defer(move |_| {
                layer_commit.commit_deferred();
            });
        }

        let client_decorations = matches!(window.window_decorations(), Decorations::Client { .. });
        let is_fullscreen = window.is_fullscreen();

        let body = if leaving {
            div()
                .flex_1()
                .size_full()
                .bg(theme::background())
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(theme::TEXT_LG))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_2())
                        .child("Leaving…"),
                )
                .into_any_element()
        } else if page == Page::SignIn {
            div()
                .flex_1()
                .size_full()
                .bg(theme::background())
                .flex()
                .flex_col()
                .child(self.banner.clone())
                .child(div().flex_1().size_full().child(self.sign_in.clone()))
                .into_any_element()
        } else if is_fullscreen {
            div()
                .relative()
                .flex_1()
                .size_full()
                .child(self.stage.clone())
                .child(self.notices.clone())
                .child(self.tile_menu.clone())
                .child(self.incoming.clone())
                .child(self.confirm.clone())
                .into_any_element()
        } else {
            let has_stage = matches!(page, Page::Stage | Page::CallPage(_));
            let main_page = match page {
                Page::Stage => self.stage.clone().into_any_element(),
                Page::CallPage(_) => self.call_page.clone().into_any_element(),
                Page::Settings => self.settings.clone().into_any_element(),
                Page::SignIn => self.sign_in.clone().into_any_element(),
            };
            let main_card = if has_stage {
                // Keep the stage card container free of background fills and drop shadows so
                // transparent video holes expose the compositor subsurface underneath.
                div()
                    .id("main-canvas-card")
                    .debug_selector(|| "main-canvas-card".to_string())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.banner.clone())
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .size_full()
                            .child(main_page),
                    )
                    // Outer radius 2R minus border width R yields an inner rounded cutout of R,
                    // masking only the four outer corners while leaving the interior untouched.
                    .child(
                        div()
                            .absolute()
                            .top(px(-theme::RADIUS_2XL))
                            .bottom(px(-theme::RADIUS_2XL))
                            .left(px(-theme::RADIUS_2XL))
                            .right(px(-theme::RADIUS_2XL))
                            .border(px(theme::RADIUS_2XL))
                            .border_color(theme::background())
                            .rounded(px(theme::RADIUS_2XL * 2.0)),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(theme::RADIUS_2XL))
                            .border_1()
                            .border_color(theme::hairline()),
                    )
            } else {
                div()
                    .id("main-canvas-card")
                    .debug_selector(|| "main-canvas-card".to_string())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .rounded(px(theme::RADIUS_2XL))
                    .bg(theme::gradient_surface())
                    .border_1()
                    .border_color(theme::hairline())
                    .shadow(theme::floating_shadows())
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.banner.clone())
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .size_full()
                            .child(main_page),
                    )
            };
            // Keep overlays outside the horizontal flex row so flexbox never inserts gaps
            // for them beside the main card.
            let shell_frame = div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .h(px(8.0))
                        .bg(theme::background()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_row()
                        .child(
                            div()
                                .flex_none()
                                .w(px(4.0))
                                .h_full()
                                .bg(theme::background()),
                        )
                        .child(
                            div()
                                .w(px(sidebar_width))
                                .h_full()
                                .flex_none()
                                .bg(theme::background())
                                .flex()
                                .flex_col()
                                .child(div().flex_1().overflow_hidden().child(self.sidebar.clone()))
                                .child(self.dock.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(6.0))
                                .h_full()
                                .bg(theme::background()),
                        )
                        .child(main_card)
                        .child(
                            div()
                                .flex_none()
                                .w(px(10.0))
                                .h_full()
                                .bg(theme::background()),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .h(px(10.0))
                        .bg(theme::background()),
                );
            div()
                .relative()
                .flex_1()
                .size_full()
                .overflow_hidden()
                .when(!has_stage, |el| el.bg(theme::background()))
                .child(shell_frame)
                .child(self.notices.clone())
                .child(self.member_menu.clone())
                .child(self.connection.clone())
                .child(self.tile_menu.clone())
                .child(self.share_picker.clone())
                .child(self.stream_settings.clone())
                .child(self.incoming.clone())
                .child(self.confirm.clone())
                .into_any_element()
        };

        // After the entire frame (including child modals and views) finishes painting, ensure
        // focus never remains stranded on an unmounted handle outside RootView's dispatch tree.
        if !leaving {
            let fh = self.focus_handle.clone();
            window.defer(cx, move |window, cx| {
                if !fh.contains_focused(window, cx) {
                    window.focus(&fh, cx);
                }
            });
        }

        let root = div()
            .id("pylon-client-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .font_family(FONT_FAMILY)
            .text_color(theme::text())
            .text_size(px(theme::TEXT_BASE))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(client_decorations && !is_fullscreen, |el| {
                el.child(self.render_client_titlebar(cx))
            })
            .child(body);

        // Record frame count & render duration for telemetry / `--stats-file`.
        let elapsed_us = render_started.elapsed().as_micros() as u64;
        if let Ok(mut st) = self.stats.lock() {
            st.frame_count = st.frame_count.saturating_add(1);
            if st.render_times_us.len() < 16_384 {
                st.render_times_us.push(elapsed_us);
            }
            let vp = window.viewport_size();
            st.window_width = f32::from(vp.width);
            st.window_height = f32::from(vp.height);
            st.scale_factor = window.scale_factor();
        }

        root
    }
}

/// Minimal dialog window displayed when a second instance is launched against an active lock.
pub struct AlreadyRunningView {
    focus_handle: FocusHandle,
}

impl AlreadyRunningView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Focusable for AlreadyRunningView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AlreadyRunningView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if matches!(ev.keystroke.key.as_str(), "escape" | "enter") {
                    cx.quit();
                }
            })
            .font_family(FONT_FAMILY)
            .size_full()
            .bg(theme::background())
            .p(px(theme::SPACE_5))
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .text_size(px(theme::TEXT_MD))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child("Pylon is already running."),
            )
            .child(
                div().flex().justify_end().child(
                    Button::new("already-running-close", "Close")
                        .variant(ButtonVariant::Primary)
                        .size(ButtonSize::Md)
                        .on_click(|_, cx| cx.quit()),
                ),
            )
    }
}

/// Maps a GPUI `Keystroke` into the canonical `(KeyName, Modifiers)` understood by `ComboMatcher`.
pub(crate) fn keystroke_to_key_input(ks: &Keystroke) -> Option<(KeyName, KeyModifiers)> {
    let key_name = gpui_key_to_key_name(&ks.key)?;
    let modifiers = KeyModifiers {
        ctrl: ks.modifiers.control,
        alt: ks.modifiers.alt,
        alt_gr: false,
        shift: ks.modifiers.shift,
        meta: ks.modifiers.platform,
    };
    Some((key_name, modifiers))
}

/// Converts a GPUI `Keystroke` into a persisted `KeyCombo` for focused-window key capture.
fn keystroke_to_combo(ks: &Keystroke) -> Option<KeyCombo> {
    let (key, mods) = keystroke_to_key_input(ks)?;
    if key.is_standalone_modifier() {
        let other_mods = match key.as_str() {
            "Ctrl" => mods.alt || mods.alt_gr || mods.shift || mods.meta,
            "Alt" => mods.ctrl || mods.alt_gr || mods.shift || mods.meta,
            _ => true,
        };
        if other_mods {
            return None;
        }
        return Some(KeyCombo {
            ctrl: false,
            alt: false,
            alt_gr: false,
            shift: false,
            meta: false,
            key,
        });
    }
    Some(KeyCombo {
        ctrl: mods.ctrl,
        alt: mods.alt,
        alt_gr: mods.alt_gr,
        shift: mods.shift,
        meta: mods.meta,
        key,
    })
}

fn gpui_key_to_key_name(raw: &str) -> Option<KeyName> {
    let lower = raw.to_ascii_lowercase();
    let mapped: std::borrow::Cow<'_, str> = match lower.as_str() {
        " " | "space" => "Space".into(),
        "enter" | "return" => "Enter".into(),
        "tab" => "Tab".into(),
        "backspace" => "Backspace".into(),
        "delete" => "Delete".into(),
        "escape" => "Escape".into(),
        "insert" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "up" => "Up".into(),
        "down" => "Down".into(),
        "left" => "Left".into(),
        "right" => "Right".into(),
        "capslock" => "CapsLock".into(),
        "numlock" => "NumLock".into(),
        "scrolllock" => "ScrollLock".into(),
        "printscreen" => "PrintScreen".into(),
        "control" | "ctrl" => "Ctrl".into(),
        "alt" => "Alt".into(),
        "'" | "\"" => "\"".into(),
        "volumeup" => "VolumeUp".into(),
        "volumedown" => "VolumeDown".into(),
        "volumemute" => "VolumeMute".into(),
        "mediaplaypause" => "MediaPlayPause".into(),
        "mediastop" => "MediaStop".into(),
        "medianexttrack" => "MediaNextTrack".into(),
        "mediaprevioustrack" => "MediaPreviousTrack".into(),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => k.to_ascii_uppercase().into(),
        k if k.len() > 1 && k.starts_with('f') && k[1..].bytes().all(|b| b.is_ascii_digit()) => {
            k.to_ascii_uppercase().into()
        }
        _ => raw.into(),
    };
    KeyName::parse(mapped.as_ref())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers};
    use pylon_call_api::{
        AccountState, CallPhase, CallState, ChannelId, ClientEvent, ClientId, EventLink,
        IncomingRing, KeyAction, KeyCombo, KeyEvent, KeySettings, NativeSettings, RemoteVideo,
        Rings, StoredInputMode, TileKey, VideoSource, WatchState,
    };
    use pylon_client_state::{
        Action, ClientModel, ConfirmAction, ConfirmDialog, HostChange, OpenMenu, Page, SettingsTab,
        WindowHost,
    };

    use super::*;

    fn connected_in_call_model() -> ClientModel {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let me = ClientId::from(1u64);
        let peer_a = ClientId::from(2u64);
        let peer_b = ClientId::from(3u64);
        let ch = ChannelId::from(10u64);

        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me,
                server: "test.local".into(),
                link: EventLink::Connected,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                muted: false,
                deafened: false,
                ..CallState::default()
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Video(vec![
                RemoteVideo {
                    tile: TileKey {
                        client: peer_a,
                        source: VideoSource::Screen,
                    },
                    stream: None,
                    watch: WatchState::Yes,
                    paused: false,
                    sink: Some(pylon_call_api::SinkId(1)),
                    codec: Some("H.264".into()),
                },
                RemoteVideo {
                    tile: TileKey {
                        client: peer_b,
                        source: VideoSource::Screen,
                    },
                    stream: None,
                    watch: WatchState::Yes,
                    paused: false,
                    sink: Some(pylon_call_api::SinkId(2)),
                    codec: Some("H.264".into()),
                },
            ]),
            now,
        );
        let _ = model.host(
            HostChange::Window(WindowHost {
                minimised: false,
                fullscreen: false,
                focused: true,
            }),
            now,
        );
        model
    }

    #[gpui::test]
    fn global_and_focused_keys_deduplicate_within_half_second_and_drop_repeats(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected_in_call_model();
        let mut settings = NativeSettings::default();
        settings.audio.input_mode = StoredInputMode::ToggleToTalk;
        settings.keys = KeySettings {
            mute: KeyCombo::parse("Ctrl+Shift+M"),
            deafen: None,
            talk: KeyCombo::parse("F9"),
        };
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());

        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });

        let app = root.read_with(cx, |r, _| r.app().clone());
        let t0 = Instant::now();

        // Focused press flips mute from false -> true.
        app.update(cx, |app, cx| {
            let matched = app.handle_focused_key_down_at(
                KeyName::parse("M").unwrap(),
                KeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                false,
                t0,
                cx,
            );
            assert!(matched);
        });
        assert!(app.read_with(cx, |a, _| a.model().core.call.muted));

        // Held repeat is dropped and does not toggle mute back.
        app.update(cx, |app, cx| {
            let matched = app.handle_focused_key_down_at(
                KeyName::parse("M").unwrap(),
                KeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                true,
                t0 + Duration::from_millis(50),
                cx,
            );
            assert!(!matched);
        });
        assert!(app.read_with(cx, |a, _| a.model().core.call.muted));

        // Global delivery of the same action within 500 ms is deduplicated.
        app.update(cx, |app, cx| {
            app.inject_global_key_event_at(
                KeyEvent::Pressed(KeyAction::Mute),
                t0 + Duration::from_millis(120),
                cx,
            );
        });
        assert!(app.read_with(cx, |a, _| a.model().core.call.muted));

        // After 500 ms, a new global press toggles mute back to false.
        app.update(cx, |app, cx| {
            app.inject_global_key_event_at(
                KeyEvent::Pressed(KeyAction::Mute),
                t0 + Duration::from_millis(550),
                cx,
            );
        });
        assert!(!app.read_with(cx, |a, _| a.model().core.call.muted));

        // Toggle-to-talk deduplicates global + focused within 500 ms too.
        app.update(cx, |app, cx| {
            app.inject_global_key_event_at(KeyEvent::Pressed(KeyAction::Talk), t0, cx);
        });
        assert!(app.read_with(cx, |a, _| a.model().ui.ptt_active));

        app.update(cx, |app, cx| {
            let matched = app.handle_focused_key_down_at(
                KeyName::parse("F9").unwrap(),
                KeyModifiers::default(),
                false,
                t0 + Duration::from_millis(100),
                cx,
            );
            assert!(matched);
        });
        assert!(app.read_with(cx, |a, _| a.model().ui.ptt_active));
    }

    #[gpui::test]
    fn focused_only_ptt_releases_on_window_blur_while_global_ptt_stays_held(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected_in_call_model();
        let mut settings = NativeSettings::default();
        settings.audio.input_mode = StoredInputMode::PushToTalk;
        settings.keys = KeySettings {
            mute: None,
            deafen: None,
            talk: KeyCombo::parse("F9"),
        };
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());

        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());

        app.update(cx, |app, cx| {
            app.update_window_state(
                WindowHost {
                    minimised: false,
                    fullscreen: false,
                    focused: true,
                },
                cx,
            );
        });
        cx.update(|window, cx| {
            let fh = root.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        // Press F9 in the focused window -> PTT active.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("f9").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        assert!(app.read_with(cx, |a, _| a.model().ui.ptt_active));

        // Window loses focus -> focused-only PTT releases immediately.
        app.update(cx, |app, cx| {
            app.update_window_state(
                WindowHost {
                    minimised: false,
                    fullscreen: false,
                    focused: false,
                },
                cx,
            );
        });
        assert!(!app.read_with(cx, |a, _| a.model().ui.ptt_active));

        // Re-focus window, hold PTT from both focused and global sources.
        app.update(cx, |app, cx| {
            app.update_window_state(
                WindowHost {
                    minimised: false,
                    fullscreen: false,
                    focused: true,
                },
                cx,
            );
        });
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("f9").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        app.update(cx, |app, cx| {
            app.inject_global_key_event_at(KeyEvent::Pressed(KeyAction::Talk), Instant::now(), cx);
        });
        assert!(app.read_with(cx, |a, _| a.model().ui.ptt_active));

        // Window blur must NOT release PTT while global still holds it.
        app.update(cx, |app, cx| {
            app.update_window_state(
                WindowHost {
                    minimised: false,
                    fullscreen: false,
                    focused: false,
                },
                cx,
            );
        });
        assert!(app.read_with(cx, |a, _| a.model().ui.ptt_active));

        // Releasing the global key turns PTT off.
        app.update(cx, |app, cx| {
            app.inject_global_key_event_at(KeyEvent::Released(KeyAction::Talk), Instant::now(), cx);
        });
        assert!(!app.read_with(cx, |a, _| a.model().ui.ptt_active));

        // KeyUp after focus returns stays clean.
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("f9").unwrap(),
        });
        assert!(!app.read_with(cx, |a, _| a.model().ui.ptt_active));
    }

    #[gpui::test]
    fn tab_and_shift_tab_cycle_focus_across_controls(cx: &mut gpui::TestAppContext) {
        let model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        cx.run_until_parked();

        // SignInView focuses the first field on mount; Tab advances to a different focusable
        // control and Shift+Tab returns to the initial one.
        let initial_focus = cx.update(|window, _cx| window.focused(_cx));
        assert!(
            initial_focus.is_some(),
            "sign-in page should have an initial focused control"
        );

        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let after_tab = cx.update(|window, cx| window.focused(cx));
        assert!(after_tab.is_some());
        assert_ne!(after_tab, initial_focus, "Tab should move focus forward");

        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        let after_shift_tab = cx.update(|window, cx| window.focused(cx));
        assert_eq!(
            after_shift_tab, initial_focus,
            "Shift+Tab should return focus to previous control"
        );
        let _ = root;
    }

    #[gpui::test]
    fn escape_closes_stacked_layers_in_priority_order_without_leaving_call(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected_in_call_model();
        let now = Instant::now();
        let peer_a = ClientId::from(2u64);
        let dm = ChannelId::from(99u64);

        // Stack every Escape-closable layer at once.
        model.ui.selected_tile = Some(TileKey {
            client: peer_a.clone(),
            source: VideoSource::Screen,
        });
        let _ = model.act(Action::OpenSettings(SettingsTab::Keys), now);
        let _ = model.host(
            HostChange::Window(WindowHost {
                minimised: false,
                fullscreen: true,
                focused: true,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Rings(Rings {
                incoming: vec![IncomingRing {
                    channel: dm,
                    caller: peer_a,
                    deadline_unix_ms: 1_700_000_030_000,
                }],
                outgoing: None,
            }),
            now,
        );
        model.ui.confirm = Some(ConfirmDialog {
            title: "Leave?".into(),
            body: "Body".into(),
            confirm_label: "Leave".into(),
            cancel_label: "Cancel".into(),
            action: ConfirmAction::SignOut,
        });
        model.ui.active_tooltip = Some("Ping 20 ms".into());
        model.ui.open_menu = Some(OpenMenu::ConnectionPopover);
        model.ui.capturing_key = Some(KeyAction::Mute);

        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());

        // Sync active fullscreen window host after RootView::new's initial window probe, and
        // focus RootView directly so bare Escape exercises RootView's full Escape priority stack.
        app.update(cx, |app, cx| {
            app.update_window_state(
                WindowHost {
                    minimised: false,
                    fullscreen: true,
                    focused: true,
                },
                cx,
            );
        });
        cx.update(|window, cx| {
            let fh = root.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        let press_esc = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(KeyDownEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::default(),
                    key: "escape".into(),
                    key_char: None,
                },
                is_held: false,
                prefer_character_input: false,
            });
            cx.run_until_parked();
        };

        // 1. Key capture cancelled first.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().ui.capturing_key.is_none()));
        assert!(app.read_with(cx, |a, _| a.model().ui.open_menu.is_some()));

        // 2. Open menu closed.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().ui.open_menu.is_none()));
        assert!(app.read_with(cx, |a, _| a.model().ui.active_tooltip.is_some()));

        // 3. Tooltip cleared.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().ui.active_tooltip.is_none()));
        assert!(app.read_with(cx, |a, _| a.model().ui.confirm.is_some()));

        // 4. Confirm dialog cancelled.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().ui.confirm.is_none()));
        assert!(app.read_with(cx, |a, _| !a.model().ui.hide_incoming_overlay));

        // 5. Incoming call overlay hidden.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().ui.hide_incoming_overlay));
        assert!(app.read_with(cx, |a, _| a.model().wants_fullscreen()));

        // 6. Fullscreen exited.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| !a.model().wants_fullscreen()));
        // Simulate window reporting fullscreen=false back to host state.
        app.update(cx, |app, cx| {
            app.update_window_state(
                WindowHost {
                    minimised: false,
                    fullscreen: false,
                    focused: true,
                },
                cx,
            );
        });
        assert_eq!(
            app.read_with(cx, |a, _| a.model().ui.page.clone()),
            Page::Settings
        );

        // 7. Settings page closed.
        press_esc(cx);
        assert_eq!(
            app.read_with(cx, |a, _| a.model().ui.page.clone()),
            Page::Stage
        );
        assert!(app.read_with(cx, |a, _| a.model().ui.selected_tile.is_some()));

        // 8. Focused tile unfocused back to grid (2 tiles -> unfocus changes layout).
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().ui.selected_tile.is_none()));

        // 9. Extra Escape never leaves the call and never quits.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| a.model().in_call()));
        assert!(app.read_with(cx, |a, _| !a.model().ui.quitting));
    }

    #[gpui::test]
    fn text_input_focus_skips_focused_shortcuts_and_control_commands_parse(
        cx: &mut gpui::TestAppContext,
    ) {
        // Verify every `--test-hooks` JSON-line control command parses cleanly.
        for line in [
            r#"{"cmd":"mute"}"#,
            r#"{"cmd":"mute","on":true}"#,
            r#"{"cmd":"deafen","on":false}"#,
            r#"{"cmd":"join","channel":"harness-b2"}"#,
            r#"{"cmd":"leave"}"#,
            r#"{"cmd":"watch","client":"e2e-3","source":"screen"}"#,
            r#"{"cmd":"unwatch"}"#,
            r#"{"cmd":"fullscreen","on":true}"#,
            r#"{"cmd":"open_settings","tab":"keys"}"#,
            r#"{"cmd":"close_settings"}"#,
            r#"{"cmd":"keystroke","key":"ctrl-shift-m"}"#,
            r#"{"cmd":"quit"}"#,
        ] {
            let parsed: Result<ControlCommand, _> = serde_json::from_str(line);
            assert!(parsed.is_ok(), "failed to parse {line}: {parsed:?}");
        }

        // Bind plain "M" to Mute on the SignIn page where a TextInput holds focus: typing "m"
        // must go to the text input and must not toggle mute.
        let mut model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
        let mut settings = NativeSettings::default();
        settings.keys.mute = KeyCombo::parse("M");
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());

        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());
        cx.run_until_parked();

        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("m").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();

        assert!(
            !app.read_with(cx, |a, _| a.model().core.call.muted),
            "focused-window shortcut must not fire while a TextInput is focused"
        );
    }

    #[gpui::test]
    fn control_pipe_escape_keystroke_does_not_panic_on_reentrancy(cx: &mut gpui::TestAppContext) {
        let mut model = connected_in_call_model();
        let _ = model.act(Action::OpenSettings(SettingsTab::Audio), Instant::now());

        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());
        cx.update(|window, cx| {
            let fh = root.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            app.read_with(cx, |a, _| a.model().ui.page.clone()),
            Page::Settings
        );

        cx.update(|window, cx| {
            root.update(cx, |view, cx| {
                view.apply_control_command(
                    ControlCommand::Keystroke {
                        key: "escape".into(),
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        assert_eq!(
            app.read_with(cx, |a, _| a.model().ui.page.clone()),
            Page::Stage
        );
    }

    #[gpui::test]
    fn main_canvas_card_reaches_right_edge_without_overlay_gap(cx: &mut gpui::TestAppContext) {
        let model = connected_in_call_model();
        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            window.resize(gpui::size(px(1280.0), px(800.0)));
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());
        cx.run_until_parked();

        assert_eq!(
            app.read_with(cx, |a, _| a.model().ui.page.clone()),
            Page::Stage
        );
        let vp = cx.update(|window, _| window.viewport_size());
        let window_width = f32::from(vp.width);
        let card = cx
            .debug_bounds("main-canvas-card")
            .expect("main-canvas-card bounds");
        let card_right = f32::from(card.origin.x) + f32::from(card.size.width);
        assert!(
            (card_right - (window_width - 10.0)).abs() <= 1.0,
            "expected main card right edge near {} (window_width={}), got {card_right}",
            window_width - 10.0,
            window_width,
        );
    }

    #[gpui::test]
    fn stage_empty_share_click_fires_with_corner_mask_and_hairline_overlays(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected_in_call_model();
        let _ = model.event(ClientEvent::Video(Vec::new()), Instant::now());
        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            window.resize(gpui::size(px(1280.0), px(800.0)));
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());
        cx.run_until_parked();

        assert!(app.read_with(cx, |a, _| a.model().ui.share_picker.is_none()));
        let share_bounds = cx
            .debug_bounds("stage-empty-share")
            .expect("stage-empty-share bounds");
        cx.simulate_click(share_bounds.center(), Modifiers::default());
        cx.run_until_parked();

        assert!(
            app.read_with(cx, |a, _| a.model().ui.share_picker.is_some()),
            "clicking stage-empty-share must still open the share picker beneath the card border overlays"
        );
    }
}
