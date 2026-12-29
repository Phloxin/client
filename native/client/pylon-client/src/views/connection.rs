// Voice connection details popover subscribed to `Changed::OVERLAY`, plus shared view-app test
// adapter used by the sign-in, sidebar, dock, member-menu, and connection views.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    Anchor, App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, RenderImage, Subscription, Window, anchored, deferred,
    div, point, prelude::*, px,
};
use pylon_activities_api::RoomId;
use pylon_call_api::{CallQuality, ChannelId, ClientId};
use pylon_client_state::{
    Action, Changed, ClientModel, ConnectionQuality, DebugAction, OpenMenu,
    activities::{HostWindow, PlayerId},
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, code_font, emoji_text, icon,
    motion::{MENU, Moves, appears},
    theme,
    widgets::{Button, ButtonSize, ButtonVariant, IconButton},
};

use crate::app::{ClientApp, ModelChanged};
use crate::views::{pane_layout::channel_picture, web_surface::WebSurfaceView};

/// Shared handle allowing views to run against the live `ClientApp` in production and an isolated
/// in-memory `ClientModel` + command recorder in simulated-input tests.
#[derive(Clone)]
pub(crate) enum ViewApp {
    Live(Entity<ClientApp>),
    #[cfg(test)]
    Test(Entity<test_store::TestAppStore>),
}

impl ViewApp {
    pub(crate) fn live(app: Entity<ClientApp>) -> Self {
        Self::Live(app)
    }

    pub(crate) fn subscribe<V: 'static>(
        &self,
        cx: &mut Context<V>,
        handler: impl Fn(&mut V, Changed, &mut Context<V>) + 'static,
    ) -> Subscription {
        match self {
            Self::Live(app) => cx.subscribe(app, move |this, _app, ev: &ModelChanged, cx| {
                handler(this, ev.0, cx);
            }),
            #[cfg(test)]
            Self::Test(store) => cx.subscribe(store, move |this, _store, ev: &ModelChanged, cx| {
                handler(this, ev.0, cx);
            }),
        }
    }

    pub(crate) fn read_model<R>(&self, cx: &App, f: impl FnOnce(&ClientModel) -> R) -> R {
        match self {
            Self::Live(app) => f(app.read(cx).model()),
            #[cfg(test)]
            Self::Test(store) => f(&store.read(cx).model),
        }
    }

    pub(crate) fn avatar_for_client(
        &self,
        client: &ClientId,
        cx: &App,
    ) -> Option<Arc<RenderImage>> {
        match self {
            Self::Live(app) => app.read(cx).avatar_for_client(client),
            #[cfg(test)]
            Self::Test(store) => store.read(cx).avatars.get(client).cloned(),
        }
    }

    /// A server channel's own icon, or the picture of the one other person in a direct chat.
    pub(crate) fn channel_icon(&self, channel: &ChannelId, cx: &App) -> Option<Arc<RenderImage>> {
        match self {
            Self::Live(app) => channel_picture(app.read(cx), channel),
            #[cfg(test)]
            Self::Test(_) => None,
        }
    }

    /// Asks for a picture and makes it our profile picture.
    pub(crate) fn pick_avatar(&self, cx: &mut App) {
        match self {
            Self::Live(app) => app.update(cx, |app, cx| app.pick_avatar(cx)),
            #[cfg(test)]
            Self::Test(store) => store.update(cx, |store, _| store.asked_for_avatar = true),
        }
    }

    pub(crate) fn log_dir(&self, cx: &App) -> PathBuf {
        match self {
            Self::Live(app) => app.read(cx).log_dir(),
            #[cfg(test)]
            Self::Test(store) => store.read(cx).log_dir.clone(),
        }
    }

    /// Asks whether to end a room, in the window that was pressed in.
    pub(crate) fn ask_end(&self, room: RoomId, host: HostWindow, cx: &mut App) {
        match self {
            Self::Live(app) => app.update(cx, |app, cx| app.ask_end(room, host, cx)),
            #[cfg(test)]
            Self::Test(_) => {
                let ask = pylon_client_state::ActivityAction::AskEnd(room);
                self.act(Action::Activity(ask), cx);
            }
        }
    }

    /// Opens a page in the browser.
    pub(crate) fn open_link(&self, url: &str, cx: &mut App) {
        match self {
            Self::Live(app) => app.update(cx, |app, cx| app.open_link(url, cx)),
            #[cfg(test)]
            Self::Test(_) => cx.open_url(url),
        }
    }

    pub(crate) fn act(&self, action: Action, cx: &mut App) {
        match self {
            Self::Live(app) => app.update(cx, |app, cx| app.act(action, cx)),
            #[cfg(test)]
            Self::Test(store) => store.update(cx, |store, cx| store.act(action, cx)),
        }
    }

    /// Warms up the lazy web helper when a YouTube embed or live activity card first renders in
    /// live mode; a no-op in fixture and unit-test contexts.
    pub(crate) fn warm_up_web_for(&self, card_key: &str, cx: &mut App) {
        match self {
            Self::Live(app) => app.update(cx, |app, _| app.warm_up_web_for(card_key)),
            #[cfg(test)]
            Self::Test(_) => {}
        }
    }

    /// Returns the live GPUI web surface view for an open activity room, if mounted in live mode.
    pub(crate) fn activity_surface_view(
        &self,
        room: &RoomId,
        cx: &App,
    ) -> Option<Entity<WebSurfaceView>> {
        match self {
            Self::Live(app) => app.read(cx).activity_surface_view(room),
            #[cfg(test)]
            Self::Test(_) => None,
        }
    }

    /// Returns the live GPUI web surface view for an active YouTube player, if mounted in live mode.
    pub(crate) fn youtube_surface_view(
        &self,
        player: PlayerId,
        cx: &App,
    ) -> Option<Entity<WebSurfaceView>> {
        match self {
            Self::Live(app) => app.read(cx).youtube_surface_view(player),
            #[cfg(test)]
            Self::Test(_) => None,
        }
    }
}

#[derive(Default)]
struct ConnectionAnchor(Option<Bounds<Pixels>>);

impl gpui::Global for ConnectionAnchor {}

/// Records the connection bar's screen bounds so the connection popover anchors directly above it.
pub(crate) fn set_anchor(bounds: Bounds<Pixels>, cx: &mut App) {
    cx.default_global::<ConnectionAnchor>().0 = Some(bounds);
}

fn get_anchor(cx: &App) -> Option<Bounds<Pixels>> {
    cx.try_global::<ConnectionAnchor>().and_then(|a| a.0)
}

pub struct ConnectionPopoverView {
    app: ViewApp,
    focus_handle: FocusHandle,
    was_open: bool,
}

impl ConnectionPopoverView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::with_view_app(ViewApp::live(app), cx)
    }

    pub(crate) fn with_view_app(app: ViewApp, cx: &mut Context<Self>) -> Self {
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
            was_open: false,
        }
    }

    fn is_open(&self, cx: &App) -> bool {
        self.app.read_model(cx, |m| {
            matches!(m.ui.open_menu, Some(OpenMenu::ConnectionPopover))
                && m.connection_bar().is_some()
        })
    }
}

impl Focusable for ConnectionPopoverView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConnectionPopoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read_model(cx, |m| {
            if !matches!(m.ui.open_menu, Some(OpenMenu::ConnectionPopover)) {
                return None;
            }
            let bar = m.connection_bar()?;
            Some((bar, m.core.quality))
        });

        let Some((bar, quality_sample)) = state else {
            self.was_open = false;
            return div().into_any_element();
        };

        if !self.was_open {
            self.was_open = true;
            window.focus(&self.focus_handle, cx);
        }

        let quality_color = if bar.is_reconnecting {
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

        let ping_text = bar.ping.clone().unwrap_or_else(|| "—".to_string());
        let (loss_in_text, loss_out_text) = format_loss_pair(quality_sample);

        let app_close_btn = self.app.clone();
        let app_close_key = self.app.clone();
        let app_close_bg = self.app.clone();
        let app_close_bg_r = self.app.clone();
        let app_info = self.app.clone();

        let listener_rows: Vec<_> = bar
            .e2ee
            .listeners
            .iter()
            .enumerate()
            .map(|(ix, listener)| {
                if listener.is_unknown() {
                    div()
                        .id(("conn-e2ee-listener", ix))
                        .w_full()
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::danger_tint())
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(icon(Icon::ShieldExclamation, px(14.0), theme::danger()))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SM))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::danger())
                                .child(format!("Unknown ({})", listener.id.as_str())),
                        )
                        .into_any_element()
                } else {
                    let display = listener.name.as_deref().unwrap_or("Unknown").to_string();
                    let avatar_img = self.app.avatar_for_client(&listener.id, cx);
                    div()
                        .id(("conn-e2ee-listener", ix))
                        .w_full()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(theme::RADIUS_SM))
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(
                            Avatar::new(display.clone())
                                .id(("conn-e2ee-listener-avatar", ix))
                                .image(avatar_img)
                                .size(AvatarSize::Custom(18.0)),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text())
                                .child(emoji_text(display)),
                        )
                        .into_any_element()
                }
            })
            .collect();

        let panel = div()
            .id("connection-popover-panel")
            .debug_selector(|| "connection-popover".into())
            .track_focus(&self.focus_handle)
            .w(px(292.0))
            .p(px(theme::SPACE_3))
            .rounded(px(theme::MENU_RADIUS))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border())
            .shadow(theme::floating_shadows())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    app_close_key.act(Action::CloseMenu, cx);
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::SPACE_2))
                            .child(icon(Icon::signal(bar.signal_bars), px(16.0), quality_color))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(theme::TEXT_BASE))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(quality_color)
                                            .child(bar.quality.label()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::TEXT_XS))
                                            .text_color(theme::text_3())
                                            .child(emoji_text(format!(
                                                "{} · {}",
                                                bar.label, bar.channel_name
                                            ))),
                                    ),
                            ),
                    )
                    .child(
                        IconButton::new("connection-popover-close", Icon::X)
                            .variant(ButtonVariant::Ghost)
                            .size(px(24.0))
                            .icon_size(px(14.0))
                            .on_click(move |_, cx| {
                                app_close_btn.act(Action::CloseMenu, cx);
                            }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .p(px(theme::SPACE_2))
                    .rounded(px(theme::RADIUS_MD))
                    .bg(theme::well())
                    .border_1()
                    .border_color(theme::hairline())
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(metric_row("Ping", ping_text))
                    .child(metric_row("Packet loss (in)", loss_in_text))
                    .child(metric_row("Packet loss (out)", loss_out_text)),
            )
            .when_some(bar.e2ee.warning.clone(), |el, warning| {
                el.child(
                    div()
                        .w_full()
                        .px(px(theme::SPACE_2))
                        .py(px(6.0))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::danger_tint())
                        .border_1()
                        .border_color(theme::danger())
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(icon(Icon::ShieldExclamation, px(15.0), theme::danger()))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_XS))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::danger())
                                .child(warning),
                        ),
                )
            })
            .when_some(bar.e2ee.call_code.clone(), |el, code| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme::SPACE_1))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(icon(
                                    Icon::LockFilled,
                                    px(12.0),
                                    if bar.e2ee.encrypted {
                                        theme::success()
                                    } else {
                                        theme::text_3()
                                    },
                                ))
                                .child(
                                    div()
                                        .text_size(px(theme::TEXT_XS))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text_2())
                                        .child("Call code"),
                                ),
                        )
                        .child({
                            let words: Vec<&str> = code.split_whitespace().collect();
                            let code_box = div()
                                .debug_selector(|| "connection-popover-code".into())
                                .w_full()
                                .overflow_hidden()
                                .py(px(theme::SPACE_2))
                                .px(px(theme::SPACE_3))
                                .rounded(px(theme::RADIUS_MD))
                                .bg(theme::well())
                                .border_1()
                                .border_color(theme::hairline())
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(2.0))
                                .font(code_font(cx))
                                .text_size(px(16.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_features(theme::tabular_nums())
                                .text_color(theme::text());
                            if words.len() >= 4 {
                                code_box.children(words.chunks(3).map(|row| {
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .justify_center()
                                        .gap_x(px(8.0))
                                        .children(row.iter().map(|group| (*group).to_owned()))
                                }))
                            } else {
                                code_box.child(code)
                            }
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_3())
                            .child(format!("Can decrypt ({})", bar.e2ee.listeners.len())),
                    )
                    .child(if listener_rows.is_empty() {
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_3())
                            .child("No clients with decryption keys yet.")
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(listener_rows)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .debug_selector(|| "connection-popover-info".into())
                    .child(
                        Button::new("connection-popover-info", "Connection Info")
                            .icon(Icon::Activity)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                app_info.act(Action::CloseMenu, cx);
                                let open = Action::Debug(DebugAction::OpenConnectionInfo);
                                app_info.act(open, cx);
                            }),
                    ),
            );

        let panel = appears(panel, "connection-appears", MENU, Moves::Overlays);
        let anchored_panel = match get_anchor(cx) {
            Some(bounds) => anchored()
                .anchor(Anchor::BottomLeft)
                .attach(bounds, Anchor::TopLeft)
                .offset(point(px(0.0), px(-6.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
            None => anchored()
                .anchor(Anchor::BottomLeft)
                .position(point(px(10.0), px(620.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
        };

        let backdrop = div()
            .id("connection-popover-backdrop")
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
            .child(anchored_panel);

        deferred(backdrop).with_priority(25).into_any_element()
    }
}

fn metric_row(label: &'static str, value: String) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_2())
                .child(label),
        )
        .child(
            div()
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::MEDIUM)
                .font_features(theme::tabular_nums())
                .text_color(theme::text())
                .child(value),
        )
}

fn format_loss_pair(sample: Option<CallQuality>) -> (String, String) {
    let fmt = |v: Option<f32>| match v {
        Some(f) => format!("{:.1}%", f * 100.0),
        None => "—".to_string(),
    };
    match sample {
        Some(q) => (fmt(q.loss_in), fmt(q.loss_out)),
        None => ("—".to_string(), "—".to_string()),
    }
}

#[cfg(test)]
pub(crate) mod test_store {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;

    use gpui::{Context, EventEmitter, RenderImage};
    use pylon_call_api::{
        AccountState, CallPhase, CallQuality, CallState, ChannelId, ChannelInfo, ChannelKind,
        ClientCommand, ClientEvent, ClientId, ClientInfo, Directory, Encryption, EventLink,
        NativeSettings, Presence, VoiceInfo,
    };
    use pylon_client_state::{Action, ClientModel, Outcome};

    use crate::app::ModelChanged;

    pub(crate) struct TestAppStore {
        pub(crate) model: ClientModel,
        pub(crate) actions: Vec<Action>,
        pub(crate) commands: Vec<ClientCommand>,
        pub(crate) avatars: HashMap<ClientId, Arc<RenderImage>>,
        pub(crate) log_dir: PathBuf,
        /// Everything the model handed back, whole and in order.
        pub(crate) outcomes: Vec<Outcome>,
        pub(crate) asked_for_avatar: bool,
    }

    impl EventEmitter<ModelChanged> for TestAppStore {}

    impl TestAppStore {
        pub(crate) fn new() -> Self {
            Self {
                model: ClientModel::new_at(Instant::now(), 1_700_000_000_000),
                actions: Vec::new(),
                commands: Vec::new(),
                avatars: HashMap::new(),
                log_dir: PathBuf::from("/tmp/pylon-test-logs"),
                outcomes: Vec::new(),
                asked_for_avatar: false,
            }
        }

        fn take(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
            self.commands.extend(outcome.commands.clone());
            if !outcome.changed.is_empty() {
                cx.emit(ModelChanged(outcome.changed));
            }
            self.outcomes.push(outcome);
            cx.notify();
        }

        pub(crate) fn act(&mut self, action: Action, cx: &mut Context<Self>) {
            self.actions.push(action.clone());
            let outcome = self.model.act(action, Instant::now());
            self.take(outcome, cx);
        }

        pub(crate) fn event(&mut self, event: ClientEvent, cx: &mut Context<Self>) {
            let outcome = self.model.event(event, Instant::now());
            self.take(outcome, cx);
        }

        pub(crate) fn seed_in_call(&mut self, cx: &mut Context<Self>) {
            let me = ClientId::from(1u64);
            let mia = ClientId::from(2u64);
            let ana = ClientId::from(3u64);
            let general = ChannelId::from(100u64);
            let games = ChannelId::from(101u64);
            let dm = ChannelId::from(200u64);

            let mut settings = NativeSettings::default();
            settings.interface.server = "pylon.example:8443".into();
            settings.interface.user = "chris".into();
            self.event(ClientEvent::Settings(Arc::new(settings)), cx);
            self.event(
                ClientEvent::Account(AccountState::Online {
                    me: me.clone(),
                    server: "pylon.example:8443".into(),
                    link: EventLink::Connected,
                }),
                cx,
            );

            let mut clients = std::collections::BTreeMap::new();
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
                    presence: Presence::Offline,
                    avatar: None,
                },
            );

            let mut voice = std::collections::BTreeMap::new();
            voice.insert(
                me.clone(),
                VoiceInfo {
                    channel: general.clone(),
                    muted: false,
                    deafened: false,
                    gagged: false,
                    server_deafened: false,
                    connected: true,
                },
            );
            voice.insert(
                mia.clone(),
                VoiceInfo {
                    channel: general.clone(),
                    muted: false,
                    deafened: false,
                    gagged: false,
                    server_deafened: false,
                    connected: true,
                },
            );

            let directory = Directory {
                server_name: "Pylon HQ".into(),
                channels: vec![
                    ChannelInfo {
                        id: general.clone(),
                        name: "General".into(),
                        kind: ChannelKind::Voice,
                        participants: Vec::new(),
                        icon: None,
                    },
                    ChannelInfo {
                        id: games,
                        name: "Games".into(),
                        kind: ChannelKind::Voice,
                        participants: Vec::new(),
                        icon: None,
                    },
                    ChannelInfo {
                        id: dm,
                        name: String::new(),
                        kind: ChannelKind::Direct,
                        participants: vec![me.clone(), mia.clone()],
                        icon: None,
                    },
                ],
                clients,
                voice,
                streams: Vec::new(),
            };
            self.event(ClientEvent::Directory(Arc::new(directory)), cx);
            self.event(
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel: general },
                    muted: false,
                    deafened: false,
                    gagged: false,
                    server_deafened: false,
                    ended: None,
                }),
                cx,
            );
            self.event(
                ClientEvent::Quality(Some(CallQuality {
                    rtt_ms: Some(24.0),
                    loss_in: Some(0.015),
                    loss_out: Some(0.005),
                })),
                cx,
            );
            self.event(
                ClientEvent::Encryption(Encryption {
                    failed: false,
                    call_code: Some("48291 04736 29104 83725 61904 58273".into()),
                    can_decrypt: vec![me, mia, ClientId::from(999u64)],
                }),
                cx,
            );
            self.actions.clear();
            self.commands.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, MouseButton, point, px, size};
    use pylon_client_state::{Action, OpenMenu};

    use super::*;
    use test_store::TestAppStore;

    #[gpui::test]
    fn connection_popover_opens_renders_and_closes_on_escape_and_outside_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.act(Action::OpenMenu(OpenMenu::ConnectionPopover), cx);
            });
            set_anchor(
                Bounds::new(point(px(12.0), px(500.0)), size(px(220.0), px(48.0))),
                cx,
            );
        });

        let (_view, cx) = cx.add_window_view(|_window, cx| {
            ConnectionPopoverView::with_view_app(ViewApp::Test(store.clone()), cx)
        });
        cx.run_until_parked();

        assert!(store.read_with(cx, |s, _| {
            matches!(s.model.ui.open_menu, Some(OpenMenu::ConnectionPopover))
                && s.model.connection_bar().is_some_and(|b| {
                    b.e2ee.unknown_count == 1
                        && b.e2ee.call_code.as_deref()
                            == Some("48291 04736 29104 83725 61904 58273")
                })
        }));

        // The 30-digit call code box stays within the popover width.
        let popover = cx.debug_bounds("connection-popover").unwrap();
        let code_box = cx.debug_bounds("connection-popover-code").unwrap();
        assert!(
            code_box.left() >= popover.left() && code_box.right() <= popover.right(),
            "call code box {code_box:?} escapes popover {popover:?}"
        );

        // Escape dismisses the popover.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));

        // Reopen and click outside the popover panel to dismiss.
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.act(Action::OpenMenu(OpenMenu::ConnectionPopover), cx);
            });
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::ConnectionPopover)
        )));

        cx.simulate_mouse_down(
            point(px(600.0), px(40.0)),
            MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));
    }

    #[gpui::test]
    fn the_popover_leads_to_the_connection_info_tab(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.act(Action::OpenMenu(OpenMenu::ConnectionPopover), cx);
            });
        });
        let (_view, cx) = cx.add_window_view(|_window, cx| {
            ConnectionPopoverView::with_view_app(ViewApp::Test(store.clone()), cx)
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("connection-popover-info").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            assert!(s.model.ui.open_menu.is_none());
            let front = s.model.chat.layout.active_tab();
            let info = pylon_client_state::chat::layout::Content::ConnectionInfo;
            assert_eq!(front.map(|tab| &tab.content), Some(&info));
        });
    }
}
