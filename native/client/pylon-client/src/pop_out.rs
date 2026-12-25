// Secondary window holding the popped-out video stage.
//
// Keeps its own `StageView` (and therefore its own `StageHoles`), `StageMount`, and platform
// `VideoLayerHandle` over the shared `ClientApp` entity. The window stays opaque even when the
// main window uses transparency so video holes never reveal the desktop behind them. Closing the
// window docks the stage back into the main window without quitting the application.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, KeyDownEvent, Window,
    WindowBackgroundAppearance, WindowOptions, div, prelude::*,
};
use pylon_client_host::layer_glue::WindowHandles;
use pylon_client_state::{Action, Changed, OpenMenu};
use pylon_video_layer::{VideoLayerConfig, VideoLayerHandle};

use crate::{
    app::{ClientApp, ModelChanged},
    views::{
        notices::NoticesView, stage::StageView, stage_mount::StageMount, tile_menu::TileMenuView,
    },
    window_shell::{self, Held},
};

pub const POP_OUT_TITLE: &str = "Video Streams";

/// Live handle and optional platform video layer owned by an open pop-out window.
pub(crate) struct PopOutState {
    pub(crate) window: Held,
    pub(crate) layer: Option<VideoLayerHandle>,
}

/// Result of opening a pop-out window and attempting to attach its video layer.
pub(crate) struct OpenedPopOut {
    pub(crate) window: Held,
    pub(crate) layer: Option<Result<VideoLayerHandle, String>>,
}

/// Window options matching the popped-out stage geometry. The swapchain background stays
/// `Transparent` (never `Blurred`) so the video layer subsurface shows through the punched tile
/// hole, while `StageHoles` paints every non-hole pixel opaque `theme::canvas()`.
pub fn pop_out_window_options(cx: &App) -> WindowOptions {
    let see_through = WindowBackgroundAppearance::Transparent;
    window_shell::options(POP_OUT_TITLE.into(), see_through, 0, cx)
}

/// Opens the pop-out window and, when `layer_cfg` is `Some`, opens a platform `VideoLayerHandle`
/// bound to that window's native handles.
pub(crate) fn open_pop_out_window(
    app: Entity<ClientApp>,
    layer_cfg: Option<VideoLayerConfig>,
    cx: &mut App,
) -> gpui::Task<Result<OpenedPopOut, String>> {
    let options = pop_out_window_options(cx);
    let opened_layer: Rc<RefCell<Option<Result<VideoLayerHandle, String>>>> =
        Rc::new(RefCell::new(None));
    let layer_slot = Rc::clone(&opened_layer);
    let close_app = app.downgrade();
    let closes = move |cx: &mut App| {
        let _ = close_app.update(cx, |app, cx| app.dock_stage_from_window_close(cx));
    };
    let build = move |window: &mut Window, cx: &mut Context<PopOutView>| {
        if let Some(cfg) = layer_cfg {
            let handles = WindowHandles::of(window);
            // SAFETY: `ClientApp` shuts the pop-out layer down before allowing this window to
            // close or during app shutdown.
            let opened = unsafe { handles.open_layer(cfg) };
            *layer_slot.borrow_mut() = Some(opened);
        }
        PopOutView::new(app, cx)
    };
    let task = window_shell::open(options, closes, build, cx);
    cx.spawn(async move |_| {
        let window = Held::new(task.await?);
        let layer = opened_layer.borrow_mut().take();
        Ok(OpenedPopOut { window, layer })
    })
}

/// Root view of the popped-out `"Video Streams"` window.
pub struct PopOutView {
    app: Entity<ClientApp>,
    stage: Entity<StageMount>,
    tile_menu: Entity<TileMenuView>,
    notices: Entity<NoticesView>,
    focus_handle: FocusHandle,
    fullscreen_toggle: Rc<Cell<bool>>,
}

impl PopOutView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let fullscreen_toggle = Rc::new(Cell::new(false));

        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev
                .0
                .intersects(Changed::STAGE | Changed::OVERLAY | Changed::TABS)
            {
                cx.notify();
            }
        })
        .detach();

        let toggle_for_stage = Rc::clone(&fullscreen_toggle);
        let stage_view = cx.new(|cx| StageView::new_pop_out(app.clone(), toggle_for_stage, cx));
        let stage = cx.new(|_| StageMount::new(app.clone(), stage_view));
        let tile_menu = cx.new(|cx| TileMenuView::new(app.clone(), cx));
        let notices = cx.new(|cx| NoticesView::new(app.clone(), cx));

        Self {
            app,
            stage,
            tile_menu,
            notices,
            focus_handle,
            fullscreen_toggle,
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let plain = !mods.control && !mods.alt && !mods.platform;
        let no_mods = plain && !mods.shift;
        let key = event.keystroke.key.as_str();

        if key == "escape" && no_mods {
            cx.stop_propagation();
            let (menu_open, can_unfocus) = {
                let m = self.app.read(cx).model();
                (
                    matches!(
                        m.ui.open_menu,
                        Some(OpenMenu::TileMenu(_) | OpenMenu::ViewerList(_))
                    ),
                    m.focus_resolution().can_unfocus,
                )
            };
            if menu_open {
                self.app
                    .update(cx, |app, cx| app.act(Action::CloseMenu, cx));
            } else if can_unfocus {
                self.app
                    .update(cx, |app, cx| app.act(Action::UnfocusTile, cx));
            }
            return;
        }

        if (key == "f" && plain) || key == "f11" {
            cx.stop_propagation();
            if !event.is_held {
                window.toggle_fullscreen();
            }
        }
    }

    fn overlays(&self) -> [AnyElement; 2] {
        [
            self.notices.clone().into_any_element(),
            self.tile_menu.clone().into_any_element(),
        ]
    }
}

impl Focusable for PopOutView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PopOutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.fullscreen_toggle.take() {
            window.toggle_fullscreen();
        }

        if let Some(layer_commit) = self.app.read(cx).layer() {
            cx.defer(move |_| {
                layer_commit.commit_deferred();
            });
        }

        // Leave the root unfilled so the video layer shows through the tile hole; `StageHoles`
        // paints opaque `theme::canvas()` everywhere outside the hole.
        div()
            .id("pop-out-root")
            .debug_selector(|| "pop-out-stage".to_string())
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(self.stage.clone())
            .children(self.overlays())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui::{Modifiers, TestAppContext, WindowBounds, WindowDecorations, px, size};
    use pylon_call_api::{
        AccountState, CallPhase, CallState, ChannelId, ChannelInfo, ChannelKind, ClientEvent,
        ClientId, ClientInfo, Directory, EventLink, Presence, RemoteVideo, SinkId, TileKey,
        VideoSource, WatchState,
    };
    use pylon_client_state::{ClientModel, HostChange, call::confirm_dialog_for_sign_out};

    use super::*;
    use crate::window_shell::{
        HEIGHT as POP_OUT_HEIGHT, MIN_HEIGHT as POP_OUT_MIN_HEIGHT, MIN_WIDTH as POP_OUT_MIN_WIDTH,
        WIDTH as POP_OUT_WIDTH,
    };

    fn seed_two_tiles_model() -> ClientModel {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let me = ClientId::from(1);
        let mia = ClientId::from(2);
        let ana = ClientId::from(3);
        let ch = ChannelId::from(100);
        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me: me.clone(),
                server: "pylon.example:8443".into(),
                link: EventLink::Connected,
            }),
            now,
        );
        let mut clients = std::collections::BTreeMap::new();
        for (id, name) in [(me, "chris"), (mia.clone(), "mia"), (ana.clone(), "ana")] {
            clients.insert(
                id,
                ClientInfo {
                    name: name.into(),
                    presence: Presence::Online,
                    avatar: None,
                },
            );
        }
        let _ = model.event(
            ClientEvent::Directory(std::sync::Arc::new(Directory {
                server_name: "Pylon HQ".into(),
                channels: vec![ChannelInfo {
                    id: ch.clone(),
                    name: "General".into(),
                    kind: ChannelKind::Voice,
                    participants: Vec::new(),
                    icon: None,
                }],
                clients,
                voice: std::collections::BTreeMap::new(),
                streams: Vec::new(),
            })),
            now,
        );
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                ..Default::default()
            }),
            now,
        );
        let mia_screen = TileKey {
            client: mia,
            source: VideoSource::Screen,
        };
        let ana_screen = TileKey {
            client: ana,
            source: VideoSource::Screen,
        };
        let _ = model.event(
            ClientEvent::Video(vec![
                RemoteVideo {
                    tile: mia_screen.clone(),
                    stream: None,
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(1)),
                    codec: Some("H264".into()),
                },
                RemoteVideo {
                    tile: ana_screen.clone(),
                    stream: None,
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(2)),
                    codec: Some("H264".into()),
                },
            ]),
            now,
        );
        let _ = model.host(
            HostChange::PictureSize(mia_screen.clone(), (1920, 1080)),
            now,
        );
        let _ = model.host(HostChange::PictureSize(ana_screen, (1280, 720)), now);
        let _ = model.act(Action::SelectStage, now);
        let _ = model.act(Action::FocusTile(mia_screen), now);
        let _ = model.act(Action::PopOutStage, now);
        model
    }

    #[gpui::test]
    fn pop_out_window_options_are_transparent_for_video_hole_titled_and_sized(
        cx: &mut TestAppContext,
    ) {
        let opts = cx.update(|cx| pop_out_window_options(cx));
        assert_eq!(
            opts.window_background,
            WindowBackgroundAppearance::Transparent
        );
        assert_eq!(opts.window_decorations, Some(WindowDecorations::Server));
        assert_eq!(
            opts.window_min_size,
            Some(size(px(POP_OUT_MIN_WIDTH), px(POP_OUT_MIN_HEIGHT)))
        );
        let title = opts.titlebar.and_then(|tb| tb.title).expect("title");
        assert_eq!(title.as_ref(), POP_OUT_TITLE);
        let bounds = match opts.window_bounds.expect("bounds") {
            WindowBounds::Windowed(b) => b,
            other => panic!("expected windowed bounds, got {other:?}"),
        };
        assert_eq!(bounds.size, size(px(POP_OUT_WIDTH), px(POP_OUT_HEIGHT)));
    }

    #[gpui::test]
    fn dock_back_pressed_in_the_window_closes_it(cx: &mut TestAppContext) {
        cx.update(|cx| pylon_ui::init(cx).unwrap());
        let app = cx.new(|cx| ClientApp::new_for_test(seed_two_tiles_model(), cx));
        app.update(cx, |app, cx| app.act(Action::CloseMenu, cx));
        cx.run_until_parked();
        let [window] = cx.windows()[..] else {
            panic!("one window");
        };
        let mut cx = gpui::VisualTestContext::from_window(window, cx);
        let over = gpui::point(px(300.0), px(300.0));
        cx.simulate_mouse_move(over, None, Modifiers::default());
        cx.run_until_parked();
        let button = cx.debug_bounds("stage-dock-back-btn").expect("the button");
        cx.simulate_mouse_move(button.center(), None, Modifiers::default());
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(!app.read_with(&cx, |app, _| app.model().ui.popped_out));
        assert!(cx.windows().is_empty());
    }

    #[gpui::test]
    fn pop_out_escape_unfocuses_tile_without_closing_or_dismissing_main_dialog(
        cx: &mut TestAppContext,
    ) {
        let mut model = seed_two_tiles_model();
        model.ui.confirm = Some(confirm_dialog_for_sign_out());
        let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
        let app_for_view = app.clone();
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(POP_OUT_WIDTH), px(POP_OUT_HEIGHT)));
            PopOutView::new(app_for_view, cx)
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("pop-out-stage").is_some());
        assert!(app.read_with(cx, |a, _| a.model().ui.selected_tile.is_some()));

        cx.update(|window, cx| {
            let fh = view.read(cx).focus_handle.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // Escape unfocuses the tile, leaves the pop-out open, and leaves the main dialog alone.
        app.read_with(cx, |a, _| {
            assert_eq!(a.model().ui.selected_tile, None);
            assert!(a.model().ui.popped_out);
            assert!(a.model().ui.confirm.is_some());
        });

        // Pressing Escape again with nothing focused still leaves pop-out and dialog intact.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        app.read_with(cx, |a, _| {
            assert!(a.model().ui.popped_out);
            assert!(a.model().ui.confirm.is_some());
        });

        // Chrome shows "Dock back" and hides the theatre button.
        cx.simulate_mouse_move(
            gpui::point(px(300.0), px(300.0)),
            None,
            Modifiers::default(),
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-dock-back-btn").is_some());
        assert!(cx.debug_bounds("stage-theatre-btn").is_none());
        assert!(cx.debug_bounds("stage-pop-out-btn").is_none());
    }
}
