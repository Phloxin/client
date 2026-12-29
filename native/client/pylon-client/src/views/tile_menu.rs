// Tile context menu overlay subscribed to `Changed::OVERLAY` (and `Changed::STAGE` while open).
//
// Renders in a `deferred` layer directly over running video via `pylon_ui::widgets::ContextMenu`
// without hiding or pausing any tile. Remote tiles offer stream volume (shares only), focus/grid
// view, watch/stop watching, and fullscreen; own tiles offer codec/hardware/resolution/fps info,
// self-preview toggle, pause/resume, change screen, stream settings, and stop sharing/camera.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};

use gpui::{App, Context, Entity, Window, div, point, prelude::*, px};
use pylon_call_api::{AudioLevel, ShareState, TileKey, VideoSource};
use pylon_client_state::{Action, Changed, ClientModel, DebugAction, OpenMenu, StageTile};
use pylon_ui::{
    Icon,
    widgets::{ContextMenu, MenuAnchor, MenuEntry, SliderModel},
};

use crate::{
    app::{ClientApp, ModelChanged},
    views::{
        connection::ViewApp,
        tile::{ActionSink, DebugBoxes},
    },
};

thread_local! {
    static TILE_MENU_ANCHOR: RefCell<Option<MenuAnchor>> = const { RefCell::new(None) };
}

/// Records the pointer or tile-bounds anchor immediately before opening `OpenMenu::TileMenu`.
pub(crate) fn set_tile_menu_anchor(anchor: MenuAnchor) {
    TILE_MENU_ANCHOR.with(|slot| *slot.borrow_mut() = Some(anchor));
}

/// Returns the most recently recorded tile-menu anchor, or a clean in-window fallback.
pub(crate) fn current_tile_menu_anchor() -> MenuAnchor {
    TILE_MENU_ANCHOR.with(|slot| {
        slot.borrow()
            .unwrap_or_else(|| MenuAnchor::Point(point(px(420.0), px(180.0))))
    })
}

/// Formats the codec, hardware/software encoder tag, dimensions, and frame rate for our own tile.
pub(crate) fn own_stream_info_line(model: &ClientModel, tile: &TileKey) -> String {
    let state = match tile.source {
        VideoSource::Screen => &model.core.share,
        VideoSource::Camera => &model.core.camera,
    };
    let stats = model.core.tile_stats.get(tile);

    let (live_codec, live_hw, live_size, live_fps) = match state {
        ShareState::Live {
            codec,
            hardware,
            width,
            height,
            options,
            ..
        } => (
            (!codec.is_empty()).then_some(codec.as_str()),
            Some(*hardware),
            (*width > 0 && *height > 0).then_some((*width, *height)),
            options.as_ref().map(|o| o.fps),
        ),
        _ => (None, None, None, None),
    };

    let mut parts: Vec<String> = Vec::with_capacity(4);

    let codec = stats
        .map(|s| s.codec.as_str())
        .filter(|c| !c.is_empty())
        .or(live_codec)
        .unwrap_or("Video");
    parts.push(codec.to_string());

    if let Some(hw) = live_hw.or_else(|| stats.and_then(|s| s.hardware)) {
        parts.push(if hw { "HW" } else { "SW" }.to_string());
    }

    let dims = stats
        .and_then(|s| Some((s.width?, s.height?)))
        .filter(|&(w, h)| w > 0 && h > 0)
        .or(live_size);
    if let Some((w, h)) = dims {
        parts.push(format!("{w}×{h}"));
    }

    let fps = stats
        .map(|s| s.fps)
        .filter(|f| f.is_finite() && *f >= 0.5)
        .map(|f| f.round() as u32)
        .or(live_fps);
    if let Some(fps) = fps {
        parts.push(format!("{fps} fps"));
    }

    parts.join(" · ")
}

/// Builds the context menu entries for a remote or local video tile.
pub(crate) fn build_tile_menu_entries(
    model: &ClientModel,
    tile: &StageTile,
    is_fullscreen: bool,
) -> Vec<MenuEntry> {
    if tile.is_self {
        let mut entries = vec![
            MenuEntry::Item {
                id: "stream-info".into(),
                label: own_stream_info_line(model, &tile.key),
                icon: None,
                checked: None,
                danger: false,
                disabled: true,
                shortcut: None,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                id: "toggle-preview".into(),
                label: if tile.watched {
                    "Stop previewing".into()
                } else {
                    "Preview".into()
                },
                icon: Some(if tile.watched {
                    Icon::EyeOff
                } else {
                    Icon::Eye
                }),
                checked: None,
                danger: false,
                disabled: false,
                shortcut: None,
            },
            MenuEntry::Item {
                id: "toggle-pause".into(),
                label: if tile.paused {
                    "Resume".into()
                } else {
                    "Pause".into()
                },
                icon: Some(if tile.paused {
                    Icon::PlayerPlayFilled
                } else {
                    Icon::PlayerPauseFilled
                }),
                checked: None,
                danger: false,
                disabled: false,
                shortcut: None,
            },
        ];

        if tile.key.source == VideoSource::Screen {
            entries.push(MenuEntry::Item {
                id: "change-screen".into(),
                label: "Change screen…".into(),
                icon: Some(Icon::ScreenShare),
                checked: None,
                danger: false,
                disabled: false,
                shortcut: None,
            });
            entries.push(MenuEntry::Item {
                id: "stream-settings".into(),
                label: "Stream settings…".into(),
                icon: Some(Icon::AdjustmentsHorizontal),
                checked: None,
                danger: false,
                disabled: false,
                shortcut: None,
            });
        }

        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item {
            id: "stop-stream".into(),
            label: if tile.key.source == VideoSource::Screen {
                "Stop sharing".into()
            } else {
                "Stop camera".into()
            },
            icon: Some(if tile.key.source == VideoSource::Screen {
                Icon::ScreenShareOff
            } else {
                Icon::VideoOff
            }),
            checked: None,
            danger: true,
            disabled: false,
            shortcut: None,
        });
        entries.extend(debug_entries(model));
        return entries;
    }

    let mut entries = vec![
        MenuEntry::Item {
            id: "streamer-name".into(),
            label: tile.name.clone(),
            icon: None,
            checked: None,
            danger: false,
            disabled: true,
            shortcut: None,
        },
        MenuEntry::Separator,
    ];
    if tile.key.source == VideoSource::Screen {
        let host = model.server_host().unwrap_or("");
        let audio = model
            .core
            .settings
            .stream_audio(host, tile.key.client.as_str());
        let pct = if audio.muted {
            0.0
        } else {
            (audio.gain * 100.0).round().clamp(0.0, 200.0)
        };
        entries.push(MenuEntry::Slider {
            id: "stream-volume".into(),
            label: "Stream volume".into(),
            model: SliderModel::new(0.0, 200.0, 1.0, pct, 100.0)
                .with_wheel_step(5.0)
                .with_tick(100.0),
            unit: "%".into(),
        });
        entries.push(MenuEntry::Separator);
    }

    let focus = model.focus_resolution();
    let is_focused = focus.focused.as_ref() == Some(&tile.key);
    if is_focused {
        entries.push(MenuEntry::Item {
            id: "grid-view".into(),
            label: "Grid view".into(),
            icon: Some(Icon::LayoutGrid),
            checked: None,
            danger: false,
            disabled: !focus.can_unfocus,
            shortcut: None,
        });
    } else {
        entries.push(MenuEntry::Item {
            id: "focus-stream".into(),
            label: "Focus stream".into(),
            icon: Some(Icon::Focus2),
            checked: None,
            danger: false,
            disabled: !focus.can_toggle_focus,
            shortcut: None,
        });
    }

    entries.push(MenuEntry::Item {
        id: "toggle-watch".into(),
        label: if tile.watched {
            "Stop watching".into()
        } else {
            "Watch".into()
        },
        icon: Some(if tile.watched {
            Icon::EyeOff
        } else {
            Icon::Eye
        }),
        checked: None,
        danger: false,
        disabled: false,
        shortcut: None,
    });

    entries.push(MenuEntry::Item {
        id: "theatre".into(),
        label: if model.ui.theatre {
            "Exit theatre".into()
        } else {
            "Theatre mode".into()
        },
        icon: Some(Icon::Movie),
        checked: None,
        danger: false,
        disabled: false,
        shortcut: None,
    });
    entries.push(MenuEntry::Item {
        id: "fullscreen".into(),
        label: if is_fullscreen {
            "Exit fullscreen".into()
        } else {
            "Fullscreen".into()
        },
        icon: Some(if is_fullscreen {
            Icon::Minimize
        } else {
            Icon::Maximize
        }),
        checked: None,
        danger: false,
        disabled: false,
        shortcut: Some("F".into()),
    });
    entries.extend(debug_entries(model));

    entries
}

/// "Debug Information", ticked while the box is on the tiles: on all of them at once, and it stays.
fn debug_entries(model: &ClientModel) -> [MenuEntry; 2] {
    let item = MenuEntry::Item {
        id: "debug-information".into(),
        label: "Debug Information".into(),
        icon: Some(Icon::InfoCircle),
        checked: Some(model.core.settings.video.debug_info),
        danger: false,
        disabled: false,
        shortcut: None,
    };
    [MenuEntry::Separator, item]
}

/// Maps an activated tile-menu item id to the sequence of `ClientModel` actions to dispatch.
pub(crate) fn actions_for_tile_menu_item(
    item_id: &str,
    tile: &StageTile,
    is_fullscreen: bool,
) -> Vec<Action> {
    match item_id {
        "focus-stream" => {
            let mut out = vec![Action::CloseMenu];
            if !tile.watched {
                out.push(Action::WatchTile {
                    tile: tile.key.clone(),
                    on: true,
                });
            }
            out.push(Action::FocusTile(tile.key.clone()));
            out
        }
        "grid-view" => vec![Action::CloseMenu, Action::UnfocusTile],
        "toggle-watch" | "toggle-preview" => vec![
            Action::CloseMenu,
            Action::WatchTile {
                tile: tile.key.clone(),
                on: !tile.watched,
            },
        ],
        "fullscreen" => {
            let mut out = vec![Action::CloseMenu];
            if !is_fullscreen {
                if !tile.watched {
                    out.push(Action::WatchTile {
                        tile: tile.key.clone(),
                        on: true,
                    });
                }
                out.push(Action::FocusTile(tile.key.clone()));
            }
            out.push(Action::ToggleFullscreen);
            out
        }
        "theatre" => vec![Action::CloseMenu, Action::ToggleTheatre],
        "toggle-pause" => {
            let next_paused = !tile.paused;
            let pause_action = match tile.key.source {
                VideoSource::Screen => Action::PauseShare(next_paused),
                VideoSource::Camera => Action::PauseCamera(next_paused),
            };
            vec![Action::CloseMenu, pause_action]
        }
        "change-screen" => vec![Action::OpenSharePicker { replacing: true }],
        "stream-settings" => vec![Action::OpenMenu(OpenMenu::StreamSettings)],
        "stop-stream" => {
            let stop_action = match tile.key.source {
                VideoSource::Screen => Action::StopShare,
                VideoSource::Camera => Action::StopCamera,
            };
            vec![Action::CloseMenu, stop_action]
        }
        _ => vec![Action::CloseMenu],
    }
}

/// Maps a tile-menu slider change to `Action::SetStreamAudio`.
pub(crate) fn action_for_tile_menu_slider(
    slider_id: &str,
    value: f32,
    tile: &StageTile,
) -> Option<Action> {
    if slider_id != "stream-volume" {
        return None;
    }
    let clamped_pct = value.clamp(0.0, 200.0);
    Some(Action::SetStreamAudio {
        client: tile.key.client.clone(),
        level: AudioLevel {
            gain: clamped_pct / 100.0,
            muted: clamped_pct <= 0.0,
        },
    })
}

fn subject_id_for(tile: &TileKey) -> String {
    format!("{}:{:?}", tile.client.as_str(), tile.source)
}

/// Reusable tile context-menu controller shared between `TileMenuView` and GPUI tests.
pub(crate) struct TileMenuController {
    menu: Entity<ContextMenu>,
    active_tile: Rc<RefCell<Option<StageTile>>>,
    active_fullscreen: Rc<Cell<bool>>,
    /// Whether the box is on the tiles, for the entry that turns it.
    active_debug: Rc<Cell<bool>>,
    last_opened_key: Option<TileKey>,
}

type MenuOpenCheck = Rc<dyn Fn(&App) -> bool>;

impl TileMenuController {
    pub(crate) fn new(
        on_action: ActionSink,
        is_tile_menu_open: MenuOpenCheck,
        cx: &mut App,
    ) -> Self {
        let active_tile: Rc<RefCell<Option<StageTile>>> = Rc::new(RefCell::new(None));
        let active_fullscreen = Rc::new(Cell::new(false));
        let active_debug = Rc::new(Cell::new(false));

        let tile_for_action = Rc::clone(&active_tile);
        let fs_for_action = Rc::clone(&active_fullscreen);
        let debug_for_action = Rc::clone(&active_debug);
        let dispatch_action = Rc::clone(&on_action);

        let tile_for_slider = Rc::clone(&active_tile);
        let dispatch_slider = Rc::clone(&on_action);

        let dispatch_dismiss = Rc::clone(&on_action);

        let menu = cx.new(move |cx| {
            ContextMenu::new(cx)
                .on_action(move |item_id, _window, cx| {
                    let Some(tile) = tile_for_action.borrow().clone() else {
                        return;
                    };
                    if item_id == "debug-information" {
                        let on = !debug_for_action.get();
                        dispatch_action(Action::CloseMenu, cx);
                        let action = DebugAction::ShowOnTiles(on);
                        dispatch_action(Action::Debug(action), cx);
                        return;
                    }
                    let fs = fs_for_action.get();
                    for action in actions_for_tile_menu_item(item_id, &tile, fs) {
                        dispatch_action(action, cx);
                    }
                })
                .on_slider(move |slider_id, value, _committed, _window, cx| {
                    let Some(tile) = tile_for_slider.borrow().clone() else {
                        return;
                    };
                    if let Some(action) = action_for_tile_menu_slider(slider_id, value, &tile) {
                        dispatch_slider(action, cx);
                    }
                })
                .on_dismiss(move |_window, cx| {
                    if is_tile_menu_open(cx) {
                        dispatch_dismiss(Action::CloseMenu, cx);
                    }
                })
        });

        Self {
            menu,
            active_tile,
            active_fullscreen,
            active_debug,
            last_opened_key: None,
        }
    }

    pub(crate) fn sync_and_render(
        &mut self,
        model: &ClientModel,
        is_fullscreen: bool,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::AnyElement {
        let open_key = match &model.ui.open_menu {
            Some(OpenMenu::TileMenu(key)) => Some(key.clone()),
            _ => None,
        };

        let Some(key) = open_key else {
            if self.last_opened_key.take().is_some() || self.menu.read(cx).is_open() {
                self.menu.update(cx, |m, cx| {
                    m.model.dismiss();
                    cx.notify();
                });
            }
            *self.active_tile.borrow_mut() = None;
            return div().into_any_element();
        };

        let tile = model.stage_tiles(now).into_iter().find(|t| t.key == key);
        let Some(tile) = tile else {
            if self.last_opened_key.take().is_some() || self.menu.read(cx).is_open() {
                self.menu.update(cx, |m, cx| {
                    m.model.dismiss();
                    cx.notify();
                });
            }
            *self.active_tile.borrow_mut() = None;
            return div().into_any_element();
        };

        let entries = build_tile_menu_entries(model, &tile, is_fullscreen);
        *self.active_tile.borrow_mut() = Some(tile);
        self.active_fullscreen.set(is_fullscreen);
        self.active_debug.set(model.core.settings.video.debug_info);

        let needs_open =
            self.last_opened_key.as_ref() != Some(&key) || !self.menu.read(cx).is_open();
        if needs_open {
            self.last_opened_key = Some(key.clone());
            let anchor = current_tile_menu_anchor();
            let subject = subject_id_for(&key);
            self.menu.update(cx, |m, cx| {
                m.open_at(anchor, Some(subject), entries, None, window, cx);
            });
        } else {
            // Preserve live slider thumb position and highlight while updating labels/stats in place.
            self.menu.update(cx, |m, cx| {
                let prev_slider_val = m.model.slider_mut("stream-volume").map(|s| s.value);
                let prev_hl = m.model.highlighted;
                m.model.entries = entries;
                if let Some(prev) = prev_slider_val
                    && let Some(sm) = m.model.slider_mut("stream-volume")
                {
                    sm.value = prev;
                }
                if let Some(hl) = prev_hl
                    && hl < m.model.entries.len()
                    && m.model.entries[hl].is_focusable()
                {
                    m.model.highlighted = Some(hl);
                }
                cx.notify();
            });
        }

        self.menu.clone().into_any_element()
    }
}

pub struct TileMenuView {
    app: Entity<ClientApp>,
    controller: TileMenuController,
}

impl TileMenuView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        // The menu turns the boxes on; the tiles read them from here.
        cx.set_global(DebugBoxes(ViewApp::live(app.clone())));
        cx.subscribe(&app, |_this, app, ev: &ModelChanged, cx| {
            let menu_open = matches!(
                app.read(cx).model().ui.open_menu,
                Some(OpenMenu::TileMenu(_))
            );
            if ev.0.intersects(Changed::OVERLAY) || (menu_open && ev.0.intersects(Changed::STAGE)) {
                cx.notify();
            }
        })
        .detach();

        let app_act = app.clone();
        let on_action: ActionSink = Rc::new(move |action, cx| {
            app_act.update(cx, |app, cx| app.act(action, cx));
        });
        let app_check = app.clone();
        let is_open: MenuOpenCheck = Rc::new(move |cx| {
            matches!(
                app_check.read(cx).model().ui.open_menu,
                Some(OpenMenu::TileMenu(_))
            )
        });

        let controller = TileMenuController::new(on_action, is_open, cx);
        Self { app, controller }
    }
}

impl Render for TileMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.app.read(cx).model().clone();
        let is_fullscreen = model.ui.stage_only;
        self.controller
            .sync_and_render(&model, is_fullscreen, Instant::now(), window, cx)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use gpui::{MouseButton, MouseDownEvent, ScrollDelta, ScrollEvent, size};
    use pylon_call_api::{
        AccountState, CallPhase, CallState, ChannelId, ChannelInfo, ChannelKind, ClientCommand,
        ClientEvent, ClientId, ClientInfo, Directory, EventLink, Optimize, PreferredCodec,
        Presence, RemoteVideo, ShareOptions, ShareSound, ShareState, SinkId, TileStats, WatchState,
    };
    use pylon_client_state::HostChange;

    use super::*;

    fn seed_model_with_remote_and_own_tiles(now: Instant) -> ClientModel {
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
        let mut clients = BTreeMap::new();
        clients.insert(
            me.clone(),
            ClientInfo {
                name: "chris".into(),
                presence: Presence::Online,
                avatar: None,
            },
        );
        clients.insert(
            mia.clone(),
            ClientInfo {
                name: "mia".into(),
                presence: Presence::Online,
                avatar: None,
            },
        );
        clients.insert(
            ana.clone(),
            ClientInfo {
                name: "ana".into(),
                presence: Presence::Online,
                avatar: None,
            },
        );
        let _ = model.event(
            ClientEvent::Directory(Arc::new(Directory {
                server_name: "Pylon HQ".into(),
                channels: vec![ChannelInfo {
                    id: ch.clone(),
                    name: "General".into(),
                    kind: ChannelKind::Voice,
                    participants: Vec::new(),
                    icon: None,
                }],
                clients,
                voice: BTreeMap::new(),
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
            client: mia.clone(),
            source: VideoSource::Screen,
        };
        let ana_cam = TileKey {
            client: ana.clone(),
            source: VideoSource::Camera,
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
                    tile: ana_cam.clone(),
                    stream: None,
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(2)),
                    codec: Some("H264".into()),
                },
            ]),
            now,
        );
        let _ = model.host(HostChange::PictureSize(mia_screen, (1920, 1080)), now);
        let _ = model.host(HostChange::PictureSize(ana_cam, (1280, 720)), now);

        let _ = model.event(
            ClientEvent::Share(ShareState::Live {
                paused: false,
                options: Some(ShareOptions {
                    fps: 60,
                    height: 1080,
                    optimize: Optimize::Motion,
                    codec: PreferredCodec::Automatic,
                    sound: ShareSound::SystemWithoutPylon,
                }),
                preview: Some(SinkId(1 << 32)),
                codec: "H264".into(),
                hardware: true,
                width: 1920,
                height: 1080,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Camera(ShareState::Live {
                paused: true,
                options: None,
                preview: Some(SinkId((1 << 32) + 1)),
                codec: "AV1".into(),
                hardware: false,
                width: 1280,
                height: 720,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::TileStats(vec![TileStats {
                tile: TileKey {
                    client: me,
                    source: VideoSource::Screen,
                },
                width: Some(1920),
                height: Some(1080),
                fps: 59.8,
                hardware: Some(true),
                codec: "H264".into(),
            }]),
            now,
        );
        model
    }

    struct TileMenuHarness {
        model: Rc<RefCell<ClientModel>>,
        commands: Rc<RefCell<Vec<ClientCommand>>>,
        controller: TileMenuController,
        now: Instant,
    }

    impl TileMenuHarness {
        fn new(model: ClientModel, now: Instant, cx: &mut Context<Self>) -> Self {
            let model_rc = Rc::new(RefCell::new(model));
            let commands = Rc::new(RefCell::new(Vec::new()));

            let entity = cx.entity();
            let model_act = Rc::clone(&model_rc);
            let commands_act = Rc::clone(&commands);
            let on_action: ActionSink = Rc::new(move |action, cx| {
                let outcome = model_act.borrow_mut().act(action, now);
                commands_act.borrow_mut().extend(outcome.commands);
                entity.update(cx, |_, cx| cx.notify());
            });

            let model_check = Rc::clone(&model_rc);
            let is_open: MenuOpenCheck = Rc::new(move |_| {
                matches!(
                    model_check.borrow().ui.open_menu,
                    Some(OpenMenu::TileMenu(_))
                )
            });

            let controller = TileMenuController::new(on_action, is_open, cx);
            Self {
                model: model_rc,
                commands,
                controller,
                now,
            }
        }
    }

    impl Render for TileMenuHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let snap = self.model.borrow().clone();
            let fs = snap.host.window.fullscreen || snap.wants_fullscreen();
            div().size_full().child(
                self.controller
                    .sync_and_render(&snap, fs, self.now, window, cx),
            )
        }
    }

    #[gpui::test]
    fn remote_share_tile_menu_handles_volume_slider_focus_watch_and_fullscreen(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Instant::now();
        let mia_screen = TileKey {
            client: ClientId::from(2),
            source: VideoSource::Screen,
        };
        let mut model = seed_model_with_remote_and_own_tiles(now);
        let _ = model.act(
            Action::OpenMenu(OpenMenu::TileMenu(mia_screen.clone())),
            now,
        );

        set_tile_menu_anchor(MenuAnchor::Point(point(px(40.0), px(40.0))));
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            TileMenuHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        // Entries include streamer header, stream-volume slider, Focus stream, Stop watching, Fullscreen.
        let entries = view.read_with(cx, |h, cx| h.controller.menu.read(cx).model.entries.clone());
        assert!(
            matches!(entries[0], MenuEntry::Item { ref id, disabled: true, .. } if id == "streamer-name")
        );
        assert!(matches!(entries[1], MenuEntry::Separator));
        assert!(matches!(entries[2], MenuEntry::Slider { ref id, .. } if id == "stream-volume"));
        assert!(matches!(entries[3], MenuEntry::Separator));
        assert!(matches!(entries[4], MenuEntry::Item { ref id, .. } if id == "focus-stream"));
        assert!(matches!(entries[5], MenuEntry::Item { ref id, .. } if id == "toggle-watch"));
        assert!(matches!(entries[6], MenuEntry::Item { ref id, .. } if id == "theatre"));
        assert!(matches!(entries[7], MenuEntry::Item { ref id, .. } if id == "fullscreen"));

        // Wheel up on embedded slider increases stream volume from 100% to 105%.
        // Menu anchored at (40, 40): padding(8) + header + separator + compact row mute(28) + gap(6).
        let slider_pos = point(px(156.0), px(102.0));
        cx.simulate_event(ScrollEvent {
            position: slider_pos,
            delta: ScrollDelta::Lines(point(0.0, 1.0)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SetStreamAudio { client, level }
                        if *client == ClientId::from(2) && !level.muted && (level.gain - 1.05).abs() < 0.02
                )
            })
        }));

        // Double-click on slider resets to 100%.
        cx.simulate_event(MouseDownEvent {
            position: slider_pos,
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 2,
            first_mouse: false,
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().last().is_some_and(|c| {
                matches!(
                    c,
                    ClientCommand::SetStreamAudio { client, level }
                        if *client == ClientId::from(2) && !level.muted && (level.gain - 1.0).abs() < 1e-4
                )
            })
        }));

        // Keyboard Enter activates highlighted "Focus stream" and focuses mia's tile.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().ui.selected_tile.clone()),
            Some(mia_screen.clone())
        );
        assert!(view.read_with(cx, |h, _| h.model.borrow().ui.open_menu.is_none()));

        // Re-open menu now that mia_screen is focused: first action item is "Grid view".
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(
                    Action::OpenMenu(OpenMenu::TileMenu(mia_screen.clone())),
                    now,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        let entries_focused =
            view.read_with(cx, |h, cx| h.controller.menu.read(cx).model.entries.clone());
        assert!(
            matches!(entries_focused[4], MenuEntry::Item { ref id, disabled: false, .. } if id == "grid-view")
        );

        // Move down to "Stop watching" and activate via keyboard.
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().iter().any(
                |c| matches!(c, ClientCommand::Watch { tile, on: false } if *tile == mia_screen),
            )
        }));

        // Re-open and activate "Fullscreen" (down three times, enter).
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(
                    Action::OpenMenu(OpenMenu::TileMenu(mia_screen.clone())),
                    now,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down down down enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.model.borrow().wants_fullscreen()));
    }

    #[gpui::test]
    fn the_menu_of_a_stream_turns_theatre_mode_on_and_off(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let ana_cam = TileKey {
            client: ClientId::from(3),
            source: VideoSource::Camera,
        };
        let mut model = seed_model_with_remote_and_own_tiles(now);
        let menu = Action::OpenMenu(OpenMenu::TileMenu(ana_cam.clone()));
        let _ = model.act(menu.clone(), now);
        set_tile_menu_anchor(MenuAnchor::Point(point(px(60.0), px(60.0))));
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            TileMenuHarness::new(model, now, cx)
        });
        cx.run_until_parked();
        for (label, on) in [("Theatre mode", true), ("Exit theatre", false)] {
            let entries =
                view.read_with(cx, |h, cx| h.controller.menu.read(cx).model.entries.clone());
            let is_it = |entry: &MenuEntry| {
                matches!(entry, MenuEntry::Item { id, label: says, .. }
                    if id == "theatre" && says == label)
            };
            assert!(entries.iter().any(is_it), "{label}: {entries:?}");
            cx.simulate_keystrokes("down down enter");
            cx.run_until_parked();
            assert_eq!(view.read_with(cx, |h, _| h.model.borrow().ui.theatre), on);
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(menu.clone(), now);
                cx.notify();
            });
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn remote_camera_menu_omits_volume_slider(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let ana_cam = TileKey {
            client: ClientId::from(3),
            source: VideoSource::Camera,
        };
        let mut model = seed_model_with_remote_and_own_tiles(now);
        let _ = model.act(Action::OpenMenu(OpenMenu::TileMenu(ana_cam)), now);

        set_tile_menu_anchor(MenuAnchor::Point(point(px(60.0), px(60.0))));
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            TileMenuHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        let entries = view.read_with(cx, |h, cx| h.controller.menu.read(cx).model.entries.clone());
        assert!(
            !entries
                .iter()
                .any(|e| matches!(e, MenuEntry::Slider { .. })),
            "camera tile menu must not include stream volume slider"
        );
        assert!(
            matches!(entries[0], MenuEntry::Item { ref id, disabled: true, .. } if id == "streamer-name")
        );
        assert!(matches!(entries[1], MenuEntry::Separator));
        assert!(matches!(entries[2], MenuEntry::Item { ref id, .. } if id == "focus-stream"));
        assert!(matches!(entries[3], MenuEntry::Item { ref id, .. } if id == "toggle-watch"));
        assert!(matches!(entries[4], MenuEntry::Item { ref id, .. } if id == "theatre"));
        assert!(matches!(entries[5], MenuEntry::Item { ref id, .. } if id == "fullscreen"));
    }

    #[gpui::test]
    fn own_screen_and_camera_tile_menus_expose_info_and_controls(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let own_screen = TileKey {
            client: ClientId::from(1),
            source: VideoSource::Screen,
        };
        let own_cam = TileKey {
            client: ClientId::from(1),
            source: VideoSource::Camera,
        };
        let mut model = seed_model_with_remote_and_own_tiles(now);
        let _ = model.act(
            Action::OpenMenu(OpenMenu::TileMenu(own_screen.clone())),
            now,
        );

        set_tile_menu_anchor(MenuAnchor::Point(point(px(80.0), px(80.0))));
        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            TileMenuHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        // Info line shows codec, HW, dimensions, and fps.
        let entries = view.read_with(cx, |h, cx| h.controller.menu.read(cx).model.entries.clone());
        match &entries[0] {
            MenuEntry::Item {
                label, disabled, ..
            } => {
                assert!(*disabled);
                assert_eq!(label, "H264 · HW · 1920×1080 · 60 fps");
            }
            other => panic!("expected info item, got {other:?}"),
        }

        // Self-preview decoder stats reporting software decode must not override a live HW encoder.
        let mut sw_preview_model = seed_model_with_remote_and_own_tiles(now);
        if let Some(stats) = sw_preview_model.core.tile_stats.get_mut(&own_screen) {
            stats.hardware = Some(false);
        }
        assert_eq!(
            own_stream_info_line(&sw_preview_model, &own_screen),
            "H264 · HW · 1920×1080 · 60 fps"
        );

        // First focusable item is "Stop previewing" -> Enter emits Watch(own_screen, false).
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().iter().any(
                |c| matches!(c, ClientCommand::Watch { tile, on: false } if *tile == own_screen),
            )
        }));

        // Re-open own screen menu -> Down to "Pause", Enter emits PauseShare(true).
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(
                    Action::OpenMenu(OpenMenu::TileMenu(own_screen.clone())),
                    now,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands
                .borrow()
                .iter()
                .any(|c| matches!(c, ClientCommand::PauseShare(true)))
        }));

        // Re-open own screen menu -> Down x2 to "Change screen…", Enter opens share picker in replacing mode.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(
                    Action::OpenMenu(OpenMenu::TileMenu(own_screen.clone())),
                    now,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.model
                .borrow()
                .ui
                .share_picker
                .as_ref()
                .is_some_and(|p| p.replacing)
        }));

        // "Stream settings…" dispatches OpenMenu::StreamSettings.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(Action::CloseSharePicker, now);
                let _ = h.model.borrow_mut().act(
                    Action::OpenMenu(OpenMenu::TileMenu(own_screen.clone())),
                    now,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down down down enter");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().ui.open_menu.clone()),
            Some(OpenMenu::StreamSettings)
        );

        // Open own camera menu -> info line shows AV1 · SW · 1280×720, Pause item says "Resume",
        // no "Change screen…" or "Stream settings…", and danger item is "Stop camera".
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h.model.borrow_mut().act(Action::CloseSharePicker, now);
                let _ = h
                    .model
                    .borrow_mut()
                    .act(Action::OpenMenu(OpenMenu::TileMenu(own_cam.clone())), now);
                cx.notify();
            });
        });
        cx.run_until_parked();
        let cam_entries =
            view.read_with(cx, |h, cx| h.controller.menu.read(cx).model.entries.clone());
        match &cam_entries[0] {
            MenuEntry::Item { label, .. } => assert_eq!(label, "AV1 · SW · 1280×720"),
            other => panic!("expected camera info item, got {other:?}"),
        }
        assert!(
            !cam_entries.iter().any(|e| matches!(
                e,
                MenuEntry::Item { id, .. } if id == "change-screen" || id == "stream-settings"
            )),
            "camera menu must not offer screen-only actions"
        );
        // Move down to "Resume" and activate -> emits PauseCamera(false).
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands
                .borrow()
                .iter()
                .any(|c| matches!(c, ClientCommand::PauseCamera(false)))
        }));

        // Re-open own camera menu -> Down x2 to "Stop camera" -> emits StopCamera.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let _ = h
                    .model
                    .borrow_mut()
                    .act(Action::OpenMenu(OpenMenu::TileMenu(own_cam)), now);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands
                .borrow()
                .iter()
                .any(|c| matches!(c, ClientCommand::StopCamera))
        }));
    }

    #[test]
    fn debug_information_is_the_last_entry_of_every_tile_and_ticked_while_it_is_on() {
        let now = Instant::now();
        let mut model = seed_model_with_remote_and_own_tiles(now);
        for on in [false, true] {
            let mut settings = (*model.core.settings).clone();
            settings.video.debug_info = on;
            let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
            let tiles = model.stage_tiles(now);
            assert!(tiles.iter().any(|tile| tile.is_self));
            for tile in &tiles {
                let entries = build_tile_menu_entries(&model, tile, false);
                let Some(MenuEntry::Item { id, checked, .. }) = entries.last() else {
                    panic!("no entry at the end");
                };
                assert_eq!((id.as_str(), *checked), ("debug-information", Some(on)));
            }
        }
    }
}
