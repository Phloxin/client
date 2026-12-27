// Root GPUI window view for `pylon-client`, plus the small `--already-running` dialog window.
//
// The header strip, the rail with the dock, and the canvas: the panes while connected, the settings
// over them, the idle picture while not. The stage's own fullscreen puts the video stage alone in
// the window, and an activity or a video of the chat fills it the same way. Over all of it lie the menus, viewers and dialogs, in the order of their priorities.
//
// Owns every top-level view entity (each subscribed to its own `Changed` bits), calls
// `VideoLayerHandle::commit_deferred` via `cx.defer` on every frame, reconciles window fullscreen /
// visibility / focus with `ClientModel`, routes the keys no focused widget took, and records
// per-frame timings for `--stats-file`.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use gpui::{
    AnyElement, AnyView, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    KeyUpEvent, Keystroke, Window, canvas, deferred, div, prelude::*, px,
};
use pylon_call_api::{KeyCombo, KeyName, SidebarSide};
use pylon_client_state::{
    Action, Changed, ChatAction, OpenMenu, Page, TabAction, WindowHost,
    activities::{FullscreenTarget, HostWindow},
    chat::layout::{Focus, StageOwner},
};
use pylon_global_keys::Modifiers as KeyModifiers;
use pylon_ui::{
    theme::{self, Ground},
    ui_font,
    widgets::{Button, ButtonSize, ButtonVariant},
};

use crate::{
    app::{ClientApp, ControlCommand, ModelChanged},
    views::{
        activity_view::ActivityView,
        add_channel::ChannelDialogView,
        bell_inbox::{BellInboxView, HeaderButtons},
        bookmarks::{BookmarksView, IdleCanvasView},
        confirm::ConfirmDialogView,
        connection::{ConnectionPopoverView, ViewApp},
        crop_dialog::CropDialogView,
        dock::DockView,
        emoji_popover::EmojiPopoverView,
        header::HeaderView,
        incoming::IncomingCallView,
        media::{self, full_view::FullMediaView},
        member_menu::MemberMenuView,
        menus::{
            attach::AttachMenuView, avatar::AvatarMenuView, channel::ChannelMenuView,
            file::FileMenuView, message::MessageMenuView, status::StatusMenuView, tab::TabMenuView,
        },
        notices::{BannerView, NoticesView},
        pane_layout::PaneLayoutView,
        player::PlayerView,
        reconnecting::ReconnectingView,
        reset_code::ResetCodeView,
        roles_popup::RolesPopupView,
        settings::SettingsView,
        share_picker::SharePickerView,
        sidebar::SidebarView,
        sign_in::{PasswordQuestionView, ServerDialogView},
        stage::StageView,
        stage_mount::StageMount,
        stream_settings::StreamSettingsView,
        tile_menu::TileMenuView,
        update_prompt::UpdatePromptView,
        viewers::ViewersView,
    },
    window_shell::{Follow, FollowsFullscreen},
};

/// Frame count and timing metrics accumulated by `RootView` for `--stats-file`. A frame's time is
/// what building, laying out and painting the whole window took.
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
    header: Entity<HeaderView>,
    bookmarks: Entity<BookmarksView>,
    sidebar: Entity<SidebarView>,
    dock: Entity<DockView>,
    banner: Entity<BannerView>,
    idle: Entity<IdleCanvasView>,
    panes: Entity<PaneLayoutView>,
    settings: Entity<SettingsView>,
    /// Mounted by the panes where the model says, or here alone in the window.
    stage: Entity<StageMount>,
    overlays: Overlays,
    /// The activity or the video that fills the window, with what it is.
    cover: Option<(FullscreenTarget, AnyView)>,
    fullscreen: FollowsFullscreen,
}

/// What lies over the panes. Each draws nothing while it is closed.
struct Overlays {
    notices: Entity<NoticesView>,
    notices_below_tabs: Entity<NoticesView>,
    member_menu: Entity<MemberMenuView>,
    connection: Entity<ConnectionPopoverView>,
    tile_menu: Entity<TileMenuView>,
    tab_menu: Entity<TabMenuView>,
    channel_menu: Entity<ChannelMenuView>,
    message_menu: Entity<MessageMenuView>,
    file_menu: Entity<FileMenuView>,
    attach_menu: Entity<AttachMenuView>,
    status_menu: Entity<StatusMenuView>,
    avatar_menu: Entity<AvatarMenuView>,
    emoji: Entity<EmojiPopoverView>,
    bell_inbox: Entity<BellInboxView>,
    viewers: Entity<ViewersView>,
    full_media: Entity<FullMediaView>,
    share_picker: Entity<SharePickerView>,
    stream_settings: Entity<StreamSettingsView>,
    server_dialog: Entity<ServerDialogView>,
    password: Entity<PasswordQuestionView>,
    roles_popup: Entity<RolesPopupView>,
    channel_dialog: Entity<ChannelDialogView>,
    reset_code: Entity<ResetCodeView>,
    crop: Entity<CropDialogView>,
    incoming: Entity<IncomingCallView>,
    confirm: Entity<ConfirmDialogView>,
    update_prompt: Entity<UpdatePromptView>,
    reconnecting: Entity<ReconnectingView>,
}

impl Overlays {
    fn new(
        app: &Entity<ClientApp>,
        buttons: HeaderButtons,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> Self {
        let view_app = ViewApp::live(app.clone());
        let view = || view_app.clone();
        Self {
            notices: cx.new(|cx| NoticesView::new(app.clone(), cx)),
            notices_below_tabs: cx.new(|cx| NoticesView::below_tabs(app.clone(), cx)),
            member_menu: cx.new(|cx| MemberMenuView::new(app.clone(), cx)),
            connection: cx.new(|cx| ConnectionPopoverView::new(app.clone(), cx)),
            tile_menu: cx.new(|cx| TileMenuView::new(app.clone(), cx)),
            tab_menu: cx.new(|cx| TabMenuView::new(view(), cx)),
            channel_menu: cx.new(|cx| ChannelMenuView::new(view(), cx)),
            message_menu: cx.new(|cx| MessageMenuView::new(view(), cx)),
            file_menu: cx.new(|cx| FileMenuView::new(view(), cx)),
            attach_menu: cx.new(|cx| AttachMenuView::new(view(), cx)),
            status_menu: cx.new(|cx| StatusMenuView::new(view(), cx)),
            avatar_menu: cx.new(|cx| AvatarMenuView::new(view(), cx)),
            emoji: cx.new(|cx| EmojiPopoverView::new(view(), cx)),
            bell_inbox: cx.new(|cx| BellInboxView::new(view(), buttons, cx)),
            viewers: cx.new(|cx| ViewersView::new(view(), cx)),
            full_media: cx.new(|cx| FullMediaView::new(view(), cx)),
            share_picker: cx.new(|cx| SharePickerView::new(app.clone(), cx)),
            stream_settings: cx.new(|cx| StreamSettingsView::new(app.clone(), cx)),
            server_dialog: cx.new(|cx| ServerDialogView::new(view(), window, cx)),
            password: cx.new(|cx| PasswordQuestionView::new(view(), window, cx)),
            roles_popup: cx.new(|cx| RolesPopupView::new(view(), cx)),
            channel_dialog: cx.new(|cx| ChannelDialogView::new(view(), cx)),
            reset_code: cx.new(|cx| ResetCodeView::new(view(), cx)),
            crop: cx.new(|cx| CropDialogView::new(view(), cx)),
            incoming: cx.new(|cx| IncomingCallView::new(app.clone(), cx)),
            confirm: cx.new(|cx| ConfirmDialogView::new(app.clone(), cx)),
            update_prompt: cx.new(|cx| UpdatePromptView::new(app.clone(), cx)),
            reconnecting: cx.new(|cx| ReconnectingView::new(view(), cx)),
        }
    }

    /// All of them over the panes. While the stage is popped out, its tile menu renders in the
    /// pop-out window instead of duplicating here.
    fn over_panes(&self, popped_out: bool, below_tabs: bool) -> Vec<AnyElement> {
        let notices = if below_tabs {
            self.notices_below_tabs.clone()
        } else {
            self.notices.clone()
        };
        let mut out = vec![
            notices.into_any_element(),
            self.member_menu.clone().into_any_element(),
            self.connection.clone().into_any_element(),
        ];
        if !popped_out {
            out.push(self.tile_menu.clone().into_any_element());
        }
        out.extend([
            self.tab_menu.clone().into_any_element(),
            self.channel_menu.clone().into_any_element(),
            self.message_menu.clone().into_any_element(),
            self.file_menu.clone().into_any_element(),
            self.attach_menu.clone().into_any_element(),
            self.status_menu.clone().into_any_element(),
            self.avatar_menu.clone().into_any_element(),
            self.emoji.clone().into_any_element(),
            self.bell_inbox.clone().into_any_element(),
            self.viewers.clone().into_any_element(),
            self.full_media.clone().into_any_element(),
            self.share_picker.clone().into_any_element(),
            self.stream_settings.clone().into_any_element(),
            self.server_dialog.clone().into_any_element(),
            self.password.clone().into_any_element(),
            self.roles_popup.clone().into_any_element(),
            self.channel_dialog.clone().into_any_element(),
            self.reset_code.clone().into_any_element(),
            // Over the dialog that asks for the picture.
            self.crop.clone().into_any_element(),
            self.incoming.clone().into_any_element(),
            self.confirm.clone().into_any_element(),
            self.update_prompt.clone().into_any_element(),
            self.reconnecting.clone().into_any_element(),
        ]);
        out
    }

    /// Those that belong to a call, over the stage alone.
    fn over_stage(&self) -> [AnyElement; 5] {
        [
            self.notices.clone().into_any_element(),
            self.tile_menu.clone().into_any_element(),
            self.incoming.clone().into_any_element(),
            self.confirm.clone().into_any_element(),
            self.reconnecting.clone().into_any_element(),
        ]
    }
}

impl RootView {
    pub fn new(
        app: Entity<ClientApp>,
        stats: Arc<Mutex<FrameStats>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        // Notify RootView on structural changes (page switches, tabs, stage visibility / hidden
        // tile commits, banners, fullscreen, overlays, or quit) so `commit_deferred` always runs.
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(
                Changed::SIGN_IN
                    | Changed::STAGE
                    | Changed::TABS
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
        let weak_vis = cx.weak_entity();
        window
            .observe_window_visibility(move |visibility, window, cx| {
                let _ = weak_vis.update(cx, |this, cx| {
                    let hidden = !visibility.is_visible();
                    this.sync_window_state(hidden, window, cx);
                    if !hidden {
                        cx.notify();
                    }
                });
            })
            .detach();

        cx.observe_window_activation(window, move |this, window, cx| {
            this.sync_window_state(!window.is_visible(), window, cx);
        })
        .detach();

        cx.observe_window_bounds(window, move |this, window, cx| {
            this.sync_window_state(!window.is_visible(), window, cx);
        })
        .detach();

        // Sync initial window state right away.
        let initial_host = WindowHost {
            minimised: !window.is_visible(),
            fullscreen: window.is_fullscreen(),
            focused: window.is_window_active(),
        };
        app.update(cx, |app, cx| app.update_window_state(initial_host, cx));

        let view_app = ViewApp::live(app.clone());
        let buttons = HeaderButtons::default();
        let app_close = app.clone();
        let close = move |window: &mut Window, cx: &mut App| {
            if app_close.update(cx, |app, cx| app.begin_quit(cx)) {
                window.remove_window();
            }
        };
        let header = cx.new(|cx| HeaderView::new(view_app.clone(), buttons.clone(), close, cx));
        let stage = cx.new(|cx| StageView::new(app.clone(), cx));
        let stage = cx.new(|_| StageMount::new(app.clone(), stage));
        let panes = cx.new(|cx| PaneLayoutView::new(app.clone(), stage.clone(), cx));
        Self {
            header,
            bookmarks: cx.new(|cx| BookmarksView::new(view_app.clone(), cx)),
            sidebar: cx.new(|cx| SidebarView::new(app.clone(), cx)),
            dock: cx.new(|cx| DockView::new(app.clone(), cx)),
            banner: cx.new(|cx| BannerView::new(app.clone(), cx)),
            idle: cx.new(|cx| IdleCanvasView::new(view_app, cx)),
            panes,
            settings: cx.new(|cx| SettingsView::new(app.clone(), cx)),
            stage,
            overlays: Overlays::new(&app, buttons, window, cx),
            cover: None,
            fullscreen: FollowsFullscreen::with_initial(initial_host.fullscreen),
            app,
            focus_handle,
            stats,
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
        if self.is_capturing(cx) {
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
            if let Some(player) = media::try_player(cx)
                && player.read(cx).is_fullscreen()
            {
                player.update(cx, |p, cx| p.set_fullscreen(false, cx));
                cx.stop_propagation();
                return;
            }
            self.app.update(cx, |app, cx| app.act(Action::Escape, cx));
            return;
        }

        let searches = key_str == "f" && mods.control;
        if searches && !mods.alt && !mods.shift && !mods.platform && !self.is_covered(cx) {
            cx.stop_propagation();
            self.app.update(cx, |app, cx| {
                app.act(Action::Chat(ChatAction::OpenSearch), cx)
            });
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
        }
    }

    /// Window-owned keys intercepted in capture phase so a focused surface that consumes normal
    /// input cannot block fullscreen exit, tab shortcuts, or voice keybinds.
    fn on_key_capture(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.app.update(cx, |app, _| app.input_seen());
        if self.is_capturing(cx) {
            return;
        }
        let key = &event.keystroke;
        let no_mods = !key.modifiers.modified();
        let key_str = key.key.as_str();

        if key_str == "f11" && no_mods {
            cx.stop_propagation();
            if !event.is_held {
                self.app
                    .update(cx, |app, cx| app.act(Action::ToggleWindowFullscreen, cx));
            }
            return;
        }

        let crop_open = self.overlays.crop.read(cx).is_open();

        if key_str == "escape"
            && no_mods
            && !crop_open
            && self
                .app
                .read(cx)
                .model()
                .escape_leaves_activity_fullscreen()
        {
            cx.stop_propagation();
            self.app.update(cx, |app, cx| app.act(Action::Escape, cx));
            return;
        }

        let focus = keyboard_focus(window);
        let combo = keystroke_to_combo(key);
        if !crop_open
            && let Some(shortcut) = self
                .app
                .read(cx)
                .model()
                .app_shortcut(combo.as_ref(), focus)
        {
            cx.stop_propagation();
            self.app.update(cx, |app, cx| {
                app.act(Action::Tabs(TabAction::Shortcut(shortcut)), cx);
            });
            return;
        }

        if !focus.is_typing()
            && !self.is_modal_active(cx)
            && !crop_open
            && let Some((key_name, key_mods)) = keystroke_to_key_input(key)
        {
            let matched = self.app.update(cx, |app, cx| {
                app.handle_focused_key_down(key_name, key_mods, event.is_held, cx)
            });
            if matched {
                cx.stop_propagation();
            }
        }
    }

    fn is_modal_active(&self, cx: &App) -> bool {
        let m = self.app.read(cx).model();
        m.ui.confirm.is_some()
            || m.ui.share_picker.is_some()
            || matches!(m.ui.open_menu, Some(OpenMenu::StreamSettings))
            || m.chat.server_dialog.is_some()
            || m.chat.ask_password.is_some()
            || m.chat.file_edit.is_some()
            || m.admin.roles_popup.is_some()
            || m.admin.channel_dialog.is_some()
            || m.admin.reset_code.is_some()
            || m.host.updater.launch_prompt_visible
    }

    /// Reconciles model-requested fullscreen transitions with the OS window and returns the
    /// fullscreen state that should be reported to `HostChange::Window`.
    ///
    /// While a model-initiated toggle is in flight, a stale OS bounds notification for the
    /// previous toggle must not overwrite `want_fullscreen`.
    fn reconcile_fullscreen(&mut self, window: &mut Window, cx: &App) -> bool {
        let (wanted, host_fullscreen) = {
            let m = self.app.read(cx).model();
            (m.wants_fullscreen(), m.host.window.fullscreen)
        };
        let is = window.is_fullscreen();
        match self.fullscreen.step(wanted, is, Instant::now()) {
            Follow::Toggle => {
                window.toggle_fullscreen();
                host_fullscreen
            }
            Follow::Tell(on) => on,
            Follow::Nothing if is == wanted => is,
            Follow::Nothing => host_fullscreen,
        }
    }

    fn sync_window_state(&mut self, minimised: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fullscreen = self.reconcile_fullscreen(window, cx);
        let host = WindowHost {
            minimised,
            fullscreen,
            focused: window.is_window_active(),
        };
        self.app.update(cx, |app, cx| {
            if minimised {
                app.web_window_hidden(window.window_handle());
            }
            app.update_window_state(host, cx);
        });
    }

    /// Whether a dialog or a menu lies over the panes.
    fn is_covered(&self, cx: &App) -> bool {
        self.app.read(cx).model().covers_panes()
    }

    /// Whether the next keys are being recorded for a setting.
    fn is_capturing(&self, cx: &App) -> bool {
        let ui = &self.app.read(cx).model().ui;
        ui.capturing_key.is_some() || ui.capturing_shortcut.is_some()
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some((key_name, _)) = keystroke_to_key_input(&event.keystroke) {
            self.app
                .update(cx, |app, cx| app.handle_focused_key_up(&key_name, cx));
        }
    }

    /// What fills the window beside the stage, if anything does.
    fn cover(&mut self, cx: &mut Context<Self>) -> Option<AnyView> {
        let m = self.app.read(cx).model();
        let target = m.activities.fullscreen(HostWindow::Main);
        let target = target.filter(|_| m.ui.page == Page::Stage).cloned();
        if self.cover.as_ref().map(|(is, _)| is) != target.as_ref() {
            let app = ViewApp::live(self.app.clone());
            self.cover = target.map(|target| {
                let host = HostWindow::Main;
                let view = match &target {
                    FullscreenTarget::Activity(room) => {
                        let room = room.clone();
                        cx.new(|cx| ActivityView::new(app, room, host, cx)).into()
                    }
                    _ => cx.new(|cx| PlayerView::new(app, host, cx)).into(),
                };
                (target, view)
            });
        }
        self.cover.as_ref().map(|(_, view)| view.clone())
    }

    /// The rail and the canvas under the header, and everything over them.
    fn render_shell(&self, cx: &mut Context<Self>) -> AnyElement {
        let (page, online, holds_stage, sidebar_width, on_right) = {
            let m = self.app.read(cx).model();
            (
                m.ui.page.clone(),
                m.server_host().is_some(),
                matches!(m.stage_owner(), Some(owner) if owner != StageOwner::PoppedOut),
                m.core
                    .settings
                    .interface
                    .sidebar_width
                    .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH),
                m.core.settings.chat.sidebar_side == SidebarSide::Right,
            )
        };
        let settings = page == Page::Settings;
        let main_page = if settings {
            self.settings.clone().into_any_element()
        } else if online {
            self.panes.clone().into_any_element()
        } else {
            self.idle.clone().into_any_element()
        };
        // Where the stage is mounted the window is see-through: neither the canvas nor what holds
        // it may have a fill or a shadow then, and everything beside the stage draws its own
        // ground.
        let has_stage = holds_stage && online && !settings;

        let see_through = theme::see_through();
        let main_card = div()
            .id("main-canvas-card")
            .debug_selector(|| "main-canvas-card".to_string())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(!has_stage, |el| {
                el.bg(theme::ground(Ground::Canvas))
                    .when(see_through, |el| el.rounded(px(theme::RADIUS_2XL)))
            })
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .when(see_through && has_stage, |el| {
                        el.bg(theme::ground(Ground::Canvas))
                    })
                    .child(self.banner.clone()),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(main_page),
            )
            // Outer radius 2R minus border width R yields an inner rounded cutout of R,
            // masking only the four outer corners while leaving the interior untouched. A canvas
            // that is see-through is round itself and leaves the corners bare: there this is all
            // the ground they have, and lets as much through as the window beside them.
            .child(
                div()
                    .absolute()
                    .top(px(-theme::RADIUS_2XL))
                    .bottom(px(-theme::RADIUS_2XL))
                    .left(px(-theme::RADIUS_2XL))
                    .right(px(-theme::RADIUS_2XL))
                    .border(px(theme::RADIUS_2XL))
                    .border_color(if has_stage {
                        theme::background().into()
                    } else {
                        theme::window_ground()
                    })
                    .rounded(px(theme::RADIUS_2XL * 2.0)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::RADIUS_2XL))
                    .border_1()
                    .border_color(theme::hairline()),
            );
        let rail = div()
            .debug_selector(|| "rail".to_string())
            .w(px(sidebar_width))
            .h_full()
            .flex_none()
            .bg(theme::ground(Ground::Window))
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().map(|el| {
                if online {
                    el.child(self.sidebar.clone())
                } else {
                    el.child(self.bookmarks.clone())
                }
            }))
            .child(self.dock.clone());
        let ground = |width: f32| {
            div()
                .flex_none()
                .w(px(width))
                .h_full()
                .bg(theme::ground(Ground::Window))
        };
        let row = div().flex_1().min_h_0().w_full().flex().flex_row();
        let row = if on_right {
            row.child(ground(10.0))
                .child(main_card)
                .child(ground(6.0))
                .child(rail)
                .child(ground(4.0))
        } else {
            row.child(ground(4.0))
                .child(rail)
                .child(ground(6.0))
                .child(main_card)
                .child(ground(10.0))
        };
        // Keep overlays outside the horizontal flex row so flexbox never inserts gaps
        // for them beside the main card.
        let shell_frame = div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.header.clone())
            .child(row)
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(10.0))
                    .bg(theme::ground(Ground::Window)),
            );
        let popped_out = self.app.read(cx).model().stage_owner() == Some(StageOwner::PoppedOut);
        div()
            .relative()
            .flex_1()
            .size_full()
            .overflow_hidden()
            // Everything in it has its own, and one that lets something through must not lie on
            // another.
            .when(!has_stage && !see_through, |el| el.bg(theme::background()))
            .child(shell_frame)
            .children(self.overlays.over_panes(popped_out, true))
            .into_any_element()
    }
}

/// What a press of a key would be typed into.
fn keyboard_focus(window: &Window) -> Focus {
    let contexts = window.context_stack();
    let within = |name: &str| contexts.iter().any(|context| context.contains(name));
    if within("MultiLineInput") {
        Focus::TextEditor
    } else if within("TextInput") {
        Focus::TextLine
    } else {
        Focus::Nothing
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

        let (layer, stage_alone, popped_out, titled, host_fullscreen, leaving) = {
            let app = self.app.read(cx);
            let m = app.model();
            (
                app.layer(),
                m.ui.page == Page::Stage && m.stage_owner() == Some(StageOwner::StageOnly),
                m.stage_owner() == Some(StageOwner::PoppedOut),
                // In theatre mode the window is still a window, held by its title.
                !m.ui.stage_only,
                m.host.window.fullscreen,
                app.is_leaving_to_quit(),
            )
        };

        self.app.update(cx, |app, cx| {
            app.begin_frame(window, cx);
            app.drain_web_dropped_images(window);
            app.begin_web_window_frame(window.window_handle());
        });
        media::drain_dropped_images(window, cx);

        let reported_fullscreen = self.reconcile_fullscreen(window, cx);
        if reported_fullscreen != host_fullscreen {
            let app = self.app.clone();
            let host = WindowHost {
                minimised: !window.is_visible(),
                fullscreen: reported_fullscreen,
                focused: window.is_window_active(),
            };
            cx.defer(move |cx| {
                app.update(cx, |app, cx| app.update_window_state(host, cx));
            });
        }

        // Flush deferred layer commits right after GPUI presents this frame when the main window
        // owns the stage; while popped out, `PopOutView` commits on its own frames.
        if !popped_out && let Some(layer_commit) = layer {
            cx.defer(move |_| {
                layer_commit.commit_deferred();
            });
        }

        let cover = self.cover(cx);
        let body = if leaving {
            div()
                .flex_1()
                .size_full()
                .bg(theme::ground(Ground::Window))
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
        } else if let Some(cover) = cover {
            // In the place of the panes, which have the same activity: it is drawn once.
            div()
                .debug_selector(|| "activity-alone".to_string())
                .relative()
                .flex_1()
                .size_full()
                .bg(theme::canvas())
                .child(cover)
                .children(self.overlays.over_panes(popped_out, false))
                .into_any_element()
        } else if stage_alone {
            div()
                .debug_selector(|| "stage-alone".to_string())
                .relative()
                .flex_1()
                .size_full()
                .flex()
                .flex_col()
                .when(titled, |el| el.child(self.header.clone()))
                .child(
                    div()
                        .debug_selector(|| "stage-alone-body".to_string())
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.stage.clone()),
                )
                .map(|el| {
                    if titled {
                        el.children(self.overlays.over_panes(popped_out, false))
                    } else {
                        el.children(self.overlays.over_stage())
                    }
                })
                .into_any_element()
        } else {
            self.render_shell(cx)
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

        // Painted after everything else, so that the time up to then is the whole frame's.
        let stats = Arc::clone(&self.stats);
        let app = self.app.clone();
        let frame_end = canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                media::end_frame(cx);
                app.update(cx, |app, _| {
                    app.end_web_window_frame(window.window_handle());
                });
                let elapsed_us = render_started.elapsed().as_micros() as u64;
                if tracing::enabled!(target: "pylon_client::frame", tracing::Level::TRACE) {
                    trace_frame(app.read(cx), elapsed_us);
                }
                if let Ok(mut st) = stats.lock() {
                    st.frame_count = st.frame_count.saturating_add(1);
                    if st.render_times_us.len() < 16_384 {
                        st.render_times_us.push(elapsed_us);
                    }
                    let vp = window.viewport_size();
                    st.window_width = f32::from(vp.width);
                    st.window_height = f32::from(vp.height);
                    st.scale_factor = window.scale_factor();
                }
            },
        )
        .absolute()
        .size_0();

        div()
            .id("pylon-client-root")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key_capture))
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                this.app.update(cx, |app, _| app.input_seen());
            }))
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                this.app.update(cx, |app, _| app.input_seen());
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .capture_key_up(cx.listener(Self::on_key_up))
            .font(ui_font())
            .text_color(theme::text())
            .text_size(px(theme::TEXT_BASE))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
            .child(deferred(frame_end).with_priority(1000))
    }
}

/// One line for a frame: how long it took, how many tiles are laid out, and what the video layer
/// has counted so far.
fn trace_frame(app: &ClientApp, us: u64) {
    let tiles = app.model().laid_out().len();
    let counted = app.layer().map(|layer| layer.stats());
    let of =
        |read: fn(&pylon_video_layer::VideoLayerStats) -> u64| counted.as_ref().map_or(0, read);
    tracing::trace!(
        target: "pylon_client::frame",
        us,
        tiles,
        presented = of(|s| s.frames_presented),
        kept = of(|s| s.kept_frames_shown),
        unplaced = of(|s| s.frames_dropped_unplaced),
        failed = of(|s| s.frames_failed),
        "painted"
    );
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
            .font(ui_font())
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
        "pageup" | "prior" | "page_up" => "PageUp".into(),
        "pagedown" | "next" | "page_down" => "PageDown".into(),
        "up" => "Up".into(),
        "down" => "Down".into(),
        "left" => "Left".into(),
        "right" => "Right".into(),
        "add" | "kp_add" | "numadd" => "numadd".into(),
        "subtract" | "kp_subtract" | "numsub" => "numsub".into(),
        "multiply" | "kp_multiply" | "nummult" => "nummult".into(),
        "divide" | "kp_divide" | "numdiv" => "numdiv".into(),
        "decimal" | "kp_decimal" | "separator" | "kp_separator" | "numdec" => "numdec".into(),
        "capslock" | "caps_lock" => "CapsLock".into(),
        "numlock" | "num_lock" => "NumLock".into(),
        "scrolllock" | "scroll_lock" => "ScrollLock".into(),
        "printscreen" | "print" | "sys_req" => "PrintScreen".into(),
        "control" | "ctrl" => "Ctrl".into(),
        "alt" => "Alt".into(),
        "'" | "\"" => "\"".into(),
        "volumeup" | "xf86audioraisevolume" => "VolumeUp".into(),
        "volumedown" | "xf86audiolowervolume" => "VolumeDown".into(),
        "volumemute" | "xf86audiomute" => "VolumeMute".into(),
        "mediaplaypause" | "xf86audioplay" | "xf86audiopause" => "MediaPlayPause".into(),
        "mediastop" | "xf86audiostop" => "MediaStop".into(),
        "medianexttrack" | "xf86audionext" => "MediaNextTrack".into(),
        "mediaprevioustrack" | "xf86audioprev" => "MediaPreviousTrack".into(),
        k if k.starts_with("kp_") && k.len() == 4 && k.as_bytes()[3].is_ascii_digit() => {
            format!("num{}", &k[3..]).into()
        }
        k if k.starts_with("num") && k.len() == 4 && k.as_bytes()[3].is_ascii_digit() => {
            k.to_owned().into()
        }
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
        Action, ClientModel, ConfirmAction, ConfirmDialog, HostChange, OpenMenu, Page,
        ServerAction, SettingsTab, WindowHost, servers::ServerForm,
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
        let mut model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
        let _ = model.act(
            Action::Servers(ServerAction::OpenDialog(ServerForm::Login)),
            Instant::now(),
        );
        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        cx.run_until_parked();

        // The server dialog focuses its first field; Tab advances to a different focusable
        // control and Shift+Tab returns to the initial one.
        let initial_focus = cx.update(|window, _cx| window.focused(_cx));
        assert!(
            initial_focus.is_some(),
            "the server dialog should have an initial focused control"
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
        let _ = model.act(Action::SelectStage, now);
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
            app.act(Action::ToggleFullscreen, cx);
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

        // 6. The stage is no longer alone, and the window no longer fullscreen for it.
        press_esc(cx);
        assert!(app.read_with(cx, |a, _| !a.model().ui.stage_only));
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

        // Bind plain "M" to Mute and open the server dialog, where a TextInput holds focus: typing
        // "m" must go to the text input and must not toggle mute.
        let mut model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
        let mut settings = NativeSettings::default();
        settings.keys.mute = KeyCombo::parse("M");
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());
        let _ = model.act(
            Action::Servers(ServerAction::OpenDialog(ServerForm::Login)),
            Instant::now(),
        );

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
        let _ = model.act(Action::SelectStage, Instant::now());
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

    // ── The window around the panes ────────────────────────────────────────

    use crate::views::test_window::{
        GAMES, GENERAL, MIA, TestWindow, chat, connected, id_of, join, open, signed_out, watch,
    };
    use pylon_client_state::chat::layout::{Content, SplitDirection};

    #[gpui::test]
    fn the_tabs_shortcuts_act_on_the_tabs(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        for channel in [GENERAL, GAMES] {
            w.tab(TabAction::OpenChat(id_of(channel)));
            let tab = w.tab_of(&chat(channel));
            w.tab(TabAction::Pin(tab));
        }
        w.unfocus();
        assert_eq!(w.fronts(), [chat(GAMES)]);
        w.keys("ctrl-tab");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        w.keys("ctrl-shift-tab");
        assert_eq!(w.fronts(), [chat(GAMES)]);
        w.keys("ctrl-1");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        w.keys("ctrl-9");
        assert_eq!(w.fronts(), [chat(GAMES)]);
        w.keys("ctrl-w");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        assert_eq!(w.layout().panes()[0].tabs.len(), 1);
        w.keys("ctrl-shift-t");
        assert_eq!(w.fronts(), [chat(GAMES)]);
        w.keys("ctrl-2");
        assert_eq!(w.fronts(), [chat(GAMES)]);
    }

    #[gpui::test]
    fn while_typing_only_next_previous_close_and_reopen_reach_the_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = open(connected(), cx);
        for channel in [GENERAL, GAMES] {
            w.tab(TabAction::OpenChat(id_of(channel)));
            let tab = w.tab_of(&chat(channel));
            w.tab(TabAction::Pin(tab));
        }
        w.click("tab-people");
        w.click("people-search");
        w.type_text("mi");
        assert_eq!(w.model(|m| m.ui.people_search.clone()), "mi");

        w.keys("ctrl-1");
        assert_eq!(w.fronts(), [chat(GAMES)], "a numbered tab waits");
        w.keys("ctrl-tab");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        w.keys("ctrl-shift-tab");
        assert_eq!(w.fronts(), [chat(GAMES)]);
        w.keys("ctrl-w");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        w.keys("ctrl-shift-t");
        assert_eq!(w.fronts(), [chat(GAMES)]);
        // The keyboard stayed where it was all the while.
        w.type_text("a");
        assert_eq!(w.model(|m| m.ui.people_search.clone()), "mia");
    }

    #[gpui::test]
    fn no_shortcut_reaches_the_tabs_behind_the_settings(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        w.act(Action::OpenSettings(SettingsTab::General));
        w.unfocus();
        w.keys("ctrl-w");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
    }

    #[gpui::test]
    fn no_shortcut_reaches_the_tabs_under_a_dialog_or_a_menu(cx: &mut gpui::TestAppContext) {
        use pylon_client_state::chat::desk::NewFile;
        let mut w = open(connected(), cx);
        for channel in [GENERAL, GAMES] {
            w.tab(TabAction::OpenChat(id_of(channel)));
            let tab = w.tab_of(&chat(channel));
            w.tab(TabAction::Pin(tab));
        }
        w.act(Action::Chat(ChatAction::Attach {
            channel: id_of(GAMES),
            files: vec![NewFile {
                name: "notes.txt".into(),
                content_type: "text/plain".into(),
                size: 5,
                source: pylon_chat_api::UploadSource::Bytes(b"hello".to_vec().into()),
            }],
        }));
        let file = w.model(|m| m.chat.pending_files(&id_of(GAMES))[0].id);
        w.act(Action::Chat(ChatAction::EditFile {
            channel: id_of(GAMES),
            file,
        }));
        let tabs = |w: &TestWindow<'_>| (w.fronts(), w.layout().panes()[0].tabs.len());
        let before = tabs(&w);
        for keys in ["ctrl-w", "ctrl-1", "ctrl-shift-t", "ctrl-tab", "ctrl-f"] {
            w.keys(keys);
            assert_eq!(tabs(&w), before, "{keys}");
            assert!(w.shows("file-dialog"), "{keys}");
            assert!(!w.shows("feed-search"), "{keys}");
        }
        w.keys("escape");
        assert!(!w.shows("file-dialog"));

        w.act(Action::OpenMenu(OpenMenu::Bell));
        w.keys("ctrl-w");
        assert_eq!(tabs(&w), before);
        w.act(Action::CloseMenu);
        w.keys("ctrl-w");
        assert_eq!(w.fronts(), [chat(GENERAL)]);
    }

    #[gpui::test]
    fn recorded_keys_go_to_the_tab_shortcut_that_asked_for_them(cx: &mut gpui::TestAppContext) {
        use pylon_client_state::chat::layout::AppShortcut;
        let mut w = open(connected(), cx);
        w.act(Action::OpenSettings(SettingsTab::Keys));
        w.act(Action::StartShortcutCapture(AppShortcut::CloseTab));
        w.unfocus();
        w.keys("f11");
        assert!(w.model(|m| m.ui.capturing_shortcut.is_none()));
        assert!(
            w.model(|m| !m.wants_fullscreen()),
            "the key was only recorded"
        );
    }

    #[gpui::test]
    fn f11_is_the_windows_and_keeps_the_panes(cx: &mut gpui::TestAppContext) {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let _ = model.act(Action::SelectStage, Instant::now());
        let mut w = open(model, cx);
        // With the stage focused too, which has a fullscreen of its own on F.
        w.click(&format!("stage-tile-{MIA}-screen"));
        w.keys("f11");
        assert!(w.model(|m| m.wants_fullscreen()));
        assert!(w.model(|m| !m.ui.stage_only));
        assert!(w.shows("stage-in-pane"));
        assert!(w.shows("rail"));
        w.keys("f11");
        assert!(w.model(|m| !m.wants_fullscreen()));
        w.keys("f");
        assert!(w.model(|m| m.ui.stage_only));
        assert!(w.shows("stage-alone"));
    }

    #[gpui::test]
    fn ctrl_f_opens_the_search_of_the_chat_in_front(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        w.unfocus();
        w.keys("ctrl-f");
        assert!(w.model(|m| m.chat.messages.search(&id_of(GENERAL)).is_some()));
        // Escape closes the search first, then the preview tab under it.
        w.keys("escape");
        assert!(w.model(|m| m.chat.messages.search(&id_of(GENERAL)).is_none()));
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        w.keys("escape");
        assert_eq!(w.fronts(), [Content::ServerTraffic]);
    }

    #[gpui::test]
    fn the_rail_is_on_the_side_the_settings_say(cx: &mut gpui::TestAppContext) {
        for (side, on_right) in [(SidebarSide::Left, false), (SidebarSide::Right, true)] {
            let mut model = connected();
            let mut settings = (*model.core.settings).clone();
            settings.chat.sidebar_side = side;
            let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());
            let mut w = open(model, cx);
            let rail = w.bounds("rail").expect("the rail");
            let canvas = w.bounds("main-canvas-card").expect("the canvas");
            assert_eq!(rail.left() > canvas.left(), on_right);
            // Its inner edge drags it wider, whichever side that is.
            let edge = if on_right { rail.left() } else { rail.right() };
            let out = if on_right { px(-40.0) } else { px(40.0) };
            let from = gpui::point(edge, rail.center().y);
            w.press_and_drag(from, from + gpui::point(out, px(0.0)));
            w.release(from + gpui::point(out, px(0.0)));
        }
    }

    #[gpui::test]
    fn the_header_opens_and_closes_the_bell_and_the_inbox(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        for (button, panel, menu) in [
            ("header-bell", "bell-panel", OpenMenu::Bell),
            ("header-inbox", "inbox-panel", OpenMenu::Inbox),
        ] {
            let at = w.at(button);
            w.click(button);
            assert_eq!(w.model(|m| m.ui.open_menu.clone()), Some(menu));
            assert!(w.shows(panel));
            w.click_at(at, gpui::MouseButton::Left, 1);
            assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
            assert!(!w.shows(panel));
            w.click(button);
            w.keys("escape");
            assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
        }
    }

    #[gpui::test]
    fn each_new_menu_and_panel_is_mounted_and_closes_by_escape(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        for menu in [
            OpenMenu::Channel(id_of(GENERAL)),
            OpenMenu::Attach(id_of(GENERAL)),
            OpenMenu::Status,
            OpenMenu::Avatar,
            OpenMenu::Emoji {
                channel: id_of(GENERAL),
                message: None,
            },
        ] {
            w.unfocus();
            let before = w.cx.update(|window, cx| window.focused(cx));
            w.act(Action::OpenMenu(menu.clone()));
            let during = w.cx.update(|window, cx| window.focused(cx));
            assert_ne!(before, during, "{menu:?} takes the keyboard");
            w.keys("escape");
            assert_eq!(w.model(|m| m.ui.open_menu.clone()), None, "{menu:?}");
        }
        for tab in [
            (SettingsTab::General, "settings-page-general"),
            (SettingsTab::Account, "settings-page-account"),
            (SettingsTab::Appearance, "settings-page-appearance"),
            (SettingsTab::Notifications, "settings-page-notifications"),
        ] {
            w.act(Action::OpenSettings(tab.0));
            w.act(Action::SelectSettingsTab(tab.0));
            assert!(w.shows(tab.1), "{}", tab.1);
        }
    }

    #[gpui::test]
    fn a_message_and_its_file_have_their_menus_and_a_file_its_viewer(
        cx: &mut gpui::TestAppContext,
    ) {
        use pylon_chat_api::{
            Attachment, AttachmentKind, ChatCommand, ChatEvent, Message, MessageKind,
        };
        use pylon_client_state::{FileAction, files::OpenedFrom};
        let now = Instant::now();
        let file = Attachment {
            id: 7.into(),
            filename: "ring.rs".into(),
            content_type: "text/plain".into(),
            size: 12,
            url: "/files/ring.rs".into(),
            share_url: None,
            description: None,
            public: false,
            kind: AttachmentKind::File,
        };
        let message = Message {
            id: 5.into(),
            channel_id: id_of(GENERAL),
            author_id: MIA.into(),
            kind: MessageKind::Default,
            content: "look".into(),
            timestamp_ms: 1_700_000_000_000,
            edited_timestamp_ms: None,
            mentions: Vec::new(),
            mention_everyone: false,
            attachments: vec![file.clone()],
            embeds: Vec::new(),
            poll: None,
            other_interactable: false,
            reactions: Vec::new(),
            reply: None,
            call_duration_ms: None,
            activity: None,
            label: None,
            missed_call: false,
        };
        let mut model = connected();
        let out = model.act(Action::Tabs(TabAction::OpenChat(id_of(GENERAL))), now);
        let asked = out.chat.iter().find_map(|(_, command)| match command {
            ChatCommand::LoadLatest { req_id, .. } => Some(*req_id),
            _ => None,
        });
        let page = ChatEvent::LatestPage {
            req_id: asked.expect("the newest page is asked for"),
            channel: id_of(GENERAL),
            result: Ok((vec![message], true)),
        };
        let _ = model.chat_event(1, page, now);
        let mut w = open(model, cx);
        for menu in [
            OpenMenu::Message {
                channel: id_of(GENERAL),
                message: 5.into(),
            },
            OpenMenu::File {
                channel: id_of(GENERAL),
                message: 5.into(),
                file: 7.into(),
            },
        ] {
            w.unfocus();
            let before = w.cx.update(|window, cx| window.focused(cx));
            w.act(Action::OpenMenu(menu));
            assert_ne!(before, w.cx.update(|window, cx| window.focused(cx)));
            w.keys("escape");
            assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
        }
        w.act(Action::Files(FileAction::Open {
            channel: id_of(GENERAL),
            file,
            from: OpenedFrom::Feed,
        }));
        assert!(w.shows("viewer"));
        w.keys("escape");
        assert!(!w.shows("viewer"));
        assert!(w.model(|m| m.chat.viewer.is_none()));
    }

    #[gpui::test]
    fn a_lost_connection_covers_the_window_and_abort_leaves_even_a_call(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut model = connected();
        join(&mut model, GENERAL);
        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me: 1.into(),
                server: "test.local".into(),
                link: EventLink::Reconnecting { attempt: 1 },
            }),
            Instant::now(),
        );
        let mut w = open(model, cx);
        let window = w.cx.update(|window, _| window.viewport_size());
        assert_eq!(w.bounds("reconnecting").expect("the cover").size, window);
        w.click("reconnecting-abort");
        // The question a call asks before signing out is answered with the button.
        assert!(w.model(|m| m.ui.confirm.is_none()));
    }

    #[gpui::test]
    fn a_window_without_a_server_shows_the_bookmarks_and_no_panes(cx: &mut gpui::TestAppContext) {
        let mut w = open(signed_out(), cx);
        assert!(w.shows("bookmarks"));
        assert!(w.shows("idle-canvas"));
        assert!(!w.shows("pane-layout"));
        assert!(!w.shows("header-bell"));
        assert_eq!(w.layout().split_direction(), SplitDirection::Row);
        // The settings are there without a server, all but the account's.
        w.act(Action::OpenSettings(SettingsTab::Audio));
        assert!(!w.shows("idle-canvas"));
        assert!(w.shows("bookmarks"));
    }

    /// A focused child that consumes every key press and release with `stop_propagation()`,
    /// standing in for an embedded web surface.
    struct ConsumingSurface {
        focus_handle: FocusHandle,
        seen_keys: Arc<Mutex<Vec<String>>>,
    }

    impl Focusable for ConsumingSurface {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for ConsumingSurface {
        fn render(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let seen = Arc::clone(&self.seen_keys);
            div()
                .size_full()
                .track_focus(&self.focus_handle)
                .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                    seen.lock().unwrap().push(ev.keystroke.key.clone());
                    cx.stop_propagation();
                })
                .on_key_up(|_: &KeyUpEvent, _, cx| {
                    cx.stop_propagation();
                })
        }
    }

    #[gpui::test]
    fn window_shortcuts_and_activity_fullscreen_escape_reach_root_over_consuming_child(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        crate::fixture::apply_fixture(&mut model, "activity-tab-player", now, 1_700_000_000_000)
            .unwrap();
        let mut settings = NativeSettings::default();
        settings.audio.input_mode = StoredInputMode::PushToTalk;
        settings.keys = KeySettings {
            mute: KeyCombo::parse("Ctrl+Shift+M"),
            deafen: None,
            talk: KeyCombo::parse("F9"),
        };
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
        let ch = ChannelId::from(10u64);
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                muted: false,
                deafened: false,
                ..CallState::default()
            }),
            now,
        );
        let room_id = model
            .activities
            .sessions()
            .keys()
            .next()
            .cloned()
            .expect("fixture has an open activity session");
        let _ = model.act(
            Action::Activity(pylon_client_state::ActivityAction::ToggleFullscreen(
                FullscreenTarget::Activity(room_id),
            )),
            now,
        );
        assert!(model.activity_covers_window());

        let seen_keys = Arc::new(Mutex::new(Vec::new()));
        let seen_for_surface = Arc::clone(&seen_keys);
        let surface_holder: Arc<Mutex<Option<Entity<ConsumingSurface>>>> =
            Arc::new(Mutex::new(None));
        let surface_holder_init = Arc::clone(&surface_holder);

        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            let mut root =
                RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx);
            let surface = cx.new(|cx| ConsumingSurface {
                focus_handle: cx.focus_handle(),
                seen_keys: seen_for_surface,
            });
            *surface_holder_init.lock().unwrap() = Some(surface.clone());
            // Mount the consuming surface as the fullscreen cover child.
            let target = root
                .app()
                .read(cx)
                .model()
                .activities
                .fullscreen(HostWindow::Main)
                .cloned()
                .unwrap();
            root.cover = Some((target, surface.into()));
            root
        });
        let app = root.read_with(cx, |r, _| r.app().clone());
        let surface = surface_holder.lock().unwrap().clone().unwrap();
        cx.update(|window, cx| {
            let fh = surface.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        // 1. Plain key goes to the consuming child and is not swallowed by RootView.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("a").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert_eq!(seen_keys.lock().unwrap().as_slice(), ["a"]);

        // 2. Focused voice mute shortcut bypasses the consuming child.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("ctrl-shift-m").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(app.read_with(cx, |a, _| a.model().core.call.muted));
        assert_eq!(seen_keys.lock().unwrap().as_slice(), ["a"]);

        // 3. Focused PTT down + up both bypass the consuming child.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("f9").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(app.read_with(cx, |a, _| a.model().ui.ptt_active));
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("f9").unwrap(),
        });
        cx.run_until_parked();
        assert!(!app.read_with(cx, |a, _| a.model().ui.ptt_active));

        // 4. Activity-fullscreen Escape bypasses the consuming child.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("escape").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(!app.read_with(cx, |a, _| a.model().activity_covers_window()));
        assert_eq!(seen_keys.lock().unwrap().as_slice(), ["a"]);
    }

    #[gpui::test]
    fn in_flight_fullscreen_cancel_is_not_clobbered_by_stale_os_transition(
        cx: &mut gpui::TestAppContext,
    ) {
        let model = connected_in_call_model();
        let (root, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
        });
        let app = root.read_with(cx, |r, _| r.app().clone());
        cx.run_until_parked();

        // Simulate an in-flight model-initiated enter-fullscreen request where the user cancels
        // before the OS compositor reports fullscreen=true.
        let t0 = Instant::now();
        root.update(cx, |root, _| {
            root.fullscreen = FollowsFullscreen::with_initial(false);
            assert_eq!(root.fullscreen.step(true, false, t0), Follow::Toggle);
        });
        assert!(!app.read_with(cx, |a, _| a.model().wants_fullscreen()));

        // When the stale OS transition (is = true) arrives while wanted = false, FollowsFullscreen
        // treats it as the completion of the in-flight ask and returns Follow::Toggle (never
        // Follow::Tell(true)), so want_fullscreen stays false and is not clobbered.
        let step = root.update(cx, |root, _| {
            root.fullscreen
                .step(false, true, t0 + Duration::from_millis(20))
        });
        assert_eq!(step, Follow::Toggle);
        assert!(!app.read_with(cx, |a, _| a.model().wants_fullscreen()));
    }

    #[test]
    fn gpui_key_to_key_name_maps_linux_xkb_numpad_lock_and_media_keys() {
        for (raw, expected) in [
            ("multiply", "nummult"),
            ("subtract", "numsub"),
            ("add", "numadd"),
            ("divide", "numdiv"),
            ("decimal", "numdec"),
            ("kp_7", "num7"),
            ("num7", "num7"),
            ("caps_lock", "CapsLock"),
            ("num_lock", "NumLock"),
            ("scroll_lock", "ScrollLock"),
            ("print", "PrintScreen"),
            ("xf86audioraisevolume", "VolumeUp"),
            ("xf86audiolowervolume", "VolumeDown"),
            ("xf86audiomute", "VolumeMute"),
            ("xf86audioplay", "MediaPlayPause"),
            ("xf86audiostop", "MediaStop"),
            ("xf86audionext", "MediaNextTrack"),
            ("xf86audioprev", "MediaPreviousTrack"),
        ] {
            assert_eq!(
                gpui_key_to_key_name(raw),
                KeyName::parse(expected),
                "raw={raw}"
            );
        }
    }

    #[gpui::test]
    fn linux_numpad_operator_keys_trigger_focused_mute_and_deafen(cx: &mut gpui::TestAppContext) {
        let mut model = connected_in_call_model();
        let mut settings = (*model.core.settings).clone();
        settings.keys = KeySettings {
            mute: KeyCombo::parse("nummult"),
            deafen: KeyCombo::parse("numsub"),
            talk: None,
        };
        let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());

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

        // GPUI Linux emits "multiply" / "subtract" for KP_Multiply / KP_Subtract.
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: "multiply".into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(app.read_with(cx, |a, _| a.model().core.call.muted));

        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: "subtract".into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(app.read_with(cx, |a, _| a.model().core.call.deafened));
    }
}
