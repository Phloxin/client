// Sidebar view: server header with `⋮` menu, `[ Channels | People ]` tabs, voice channels with
// collapsible 3-avatar stacks and 10 s errors, member rows with status priority and streaming
// badges, People tab with search and grouped sections, keyboard navigation, and a draggable
// 180-550 px sidebar width divider persisted via `SetInterface`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, CursorStyle, DispatchPhase, ElementId, Entity, FocusHandle, Focusable,
    FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    ScrollHandle, Window, canvas, div, prelude::*, px,
};
use pylon_call_api::{ChannelId, ClientId, Presence as ApiPresence};
use pylon_client_state::{
    Action, Changed, ChannelRow, MemberStatusIcon, OpenMenu, PeopleRow, PeopleSection, SidebarTab,
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, Presence as UiPresence, icon, theme,
    widgets::{ContextMenu, MenuAnchor, MenuEntry, PylonTooltipExt, Scrollbar, TextInput},
};

use crate::app::ClientApp;
use crate::views::connection::ViewApp;
use crate::views::member_menu;

/// Identifies one keyboard-selectable row inside the sidebar list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SidebarItemKey {
    Channel(ChannelId),
    Member {
        channel: ChannelId,
        client: ClientId,
        is_self: bool,
        stream_watchable: bool,
    },
    Person {
        channel: Option<ChannelId>,
        client: Option<ClientId>,
        in_call: bool,
    },
}

pub struct SidebarView {
    app: ViewApp,
    list_focus: FocusHandle,
    scroll_handle: ScrollHandle,
    list_hovered: bool,
    search_input: Entity<TextInput>,
    server_menu: Entity<ContextMenu>,
    server_menu_btn_bounds: Rc<Cell<Bounds<Pixels>>>,
    server_menu_open: bool,
    selected_key: Option<SidebarItemKey>,
    hovered_person_key: Option<String>,
    row_bounds: Rc<RefCell<HashMap<SidebarItemKey, Bounds<Pixels>>>>,
    /// `(start_mouse_x, start_sidebar_width, last_emitted_width)` while dragging the divider.
    dragging_divider: Option<(f32, f32, f32)>,
    divider_hovered: bool,
    #[cfg(test)]
    stream_badge_bounds: Rc<RefCell<HashMap<ClientId, Bounds<Pixels>>>>,
}

impl SidebarView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::with_view_app(ViewApp::live(app), cx)
    }

    pub(crate) fn with_view_app(app: ViewApp, cx: &mut Context<Self>) -> Self {
        let app_search = app.clone();
        let search_input = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search people…")
                .embedded(true)
                .on_change(move |text, _, cx| {
                    app_search.act(Action::SetPeopleSearch(text.to_string()), cx);
                })
        });

        let app_sign_out = app.clone();
        let app_menu_dismiss = app.clone();
        let server_menu = cx.new(|cx| {
            ContextMenu::new(cx)
                .on_action(move |id, _, cx| {
                    if id == "sign-out" {
                        app_sign_out.act(Action::RequestSignOut, cx);
                    }
                })
                .on_dismiss(move |_, cx| {
                    app_menu_dismiss.act(Action::CloseMenu, cx);
                })
        });

        app.subscribe(cx, |this, changed, cx| {
            let srv_open = this.is_server_menu_open(cx);
            if changed.intersects(Changed::SIDEBAR) || srv_open != this.server_menu_open {
                this.server_menu_open = srv_open;
                cx.notify();
            }
        })
        .detach();

        Self {
            app,
            list_focus: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            list_hovered: false,
            search_input,
            server_menu,
            server_menu_btn_bounds: Rc::new(Cell::new(Bounds::default())),
            server_menu_open: false,
            selected_key: None,
            hovered_person_key: None,
            row_bounds: Rc::new(RefCell::new(HashMap::new())),
            dragging_divider: None,
            divider_hovered: false,
            #[cfg(test)]
            stream_badge_bounds: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    fn is_server_menu_open(&self, cx: &App) -> bool {
        self.app
            .read_model(cx, |m| matches!(m.ui.open_menu, Some(OpenMenu::ServerMenu)))
    }

    fn toggle_server_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_server_menu_open(cx) {
            self.server_menu
                .update(cx, |m, cx| m.dismiss(true, window, cx));
            self.app.act(Action::CloseMenu, cx);
        } else {
            self.app.act(Action::OpenMenu(OpenMenu::ServerMenu), cx);
            let entries = vec![MenuEntry::Item {
                id: "sign-out".into(),
                label: "Sign out".into(),
                icon: Some(Icon::DoorExit),
                checked: None,
                danger: true,
                disabled: false,
                shortcut: None,
            }];
            let anchor = MenuAnchor::Target(self.server_menu_btn_bounds.get());
            let ret_focus = Some(self.list_focus.clone());
            self.server_menu.update(cx, |m, cx| {
                m.open_at(anchor, None, entries, ret_focus, window, cx);
            });
        }
    }

    fn visible_item_keys(
        &self,
        tab: SidebarTab,
        channels: &[ChannelRow],
        people: &[PeopleRow],
    ) -> Vec<SidebarItemKey> {
        let mut keys = Vec::new();
        match tab {
            SidebarTab::Channels => {
                for ch in channels {
                    keys.push(SidebarItemKey::Channel(ch.id.clone()));
                    if !ch.collapsed {
                        for m in &ch.members {
                            keys.push(SidebarItemKey::Member {
                                channel: ch.id.clone(),
                                client: m.id.clone(),
                                is_self: m.is_self,
                                stream_watchable: m.stream_watchable,
                            });
                        }
                    }
                }
            }
            SidebarTab::People => {
                for p in people {
                    keys.push(SidebarItemKey::Person {
                        channel: p.channel_id.clone(),
                        client: p.client_id.clone(),
                        in_call: p.in_call,
                    });
                }
            }
        }
        keys
    }

    fn handle_list_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let now = Instant::now();
        let (tab, channels, people, link_connected) = self.app.read_model(cx, |m| {
            (
                m.ui.sidebar_tab,
                m.channel_rows(now),
                m.people_rows(),
                m.is_link_connected(),
            )
        });
        let items = self.visible_item_keys(tab, &channels, &people);
        if items.is_empty() {
            return;
        }

        let key = ev.keystroke.key.as_str();
        let is_menu_key =
            matches!(key, "menu" | "contextmenu") || (key == "f10" && ev.keystroke.modifiers.shift);

        match key {
            "down" => {
                cx.stop_propagation();
                let next = match self
                    .selected_key
                    .as_ref()
                    .and_then(|k| items.iter().position(|it| it == k))
                {
                    Some(i) => (i + 1) % items.len(),
                    None => 0,
                };
                self.selected_key = Some(items[next].clone());
                cx.notify();
            }
            "up" => {
                cx.stop_propagation();
                let prev = match self
                    .selected_key
                    .as_ref()
                    .and_then(|k| items.iter().position(|it| it == k))
                {
                    Some(i) => (i + items.len() - 1) % items.len(),
                    None => items.len() - 1,
                };
                self.selected_key = Some(items[prev].clone());
                cx.notify();
            }
            "enter" => {
                let Some(sel) = self.selected_key.clone() else {
                    return;
                };
                cx.stop_propagation();
                match sel {
                    SidebarItemKey::Channel(ch_id) => {
                        if link_connected {
                            self.app.act(Action::JoinChannel(ch_id), cx);
                        }
                    }
                    SidebarItemKey::Member {
                        client,
                        stream_watchable,
                        ..
                    } => {
                        if stream_watchable {
                            self.app.act(Action::FocusClientStream(client), cx);
                        }
                    }
                    SidebarItemKey::Person {
                        channel: Some(ch_id),
                        ..
                    } => {
                        self.app.act(Action::SelectDm(ch_id), cx);
                    }
                    SidebarItemKey::Person {
                        channel: None,
                        client: Some(cid),
                        ..
                    } => {
                        if link_connected {
                            self.app.act(Action::CallUser(cid), cx);
                        }
                    }
                    SidebarItemKey::Person {
                        channel: None,
                        client: None,
                        ..
                    } => {}
                }
            }
            "left" if tab == SidebarTab::Channels => {
                let Some(sel) = self.selected_key.clone() else {
                    return;
                };
                match sel {
                    SidebarItemKey::Channel(ch_id) => {
                        if channels
                            .iter()
                            .any(|c| c.id == ch_id && !c.collapsed && !c.members.is_empty())
                        {
                            cx.stop_propagation();
                            self.app.act(Action::ToggleChannelCollapsed(ch_id), cx);
                        }
                    }
                    SidebarItemKey::Member { channel, .. } => {
                        cx.stop_propagation();
                        self.selected_key = Some(SidebarItemKey::Channel(channel));
                        cx.notify();
                    }
                    SidebarItemKey::Person { .. } => {}
                }
            }
            "right" if tab == SidebarTab::Channels => {
                let Some(SidebarItemKey::Channel(ch_id)) = self.selected_key.clone() else {
                    return;
                };
                if channels
                    .iter()
                    .any(|c| c.id == ch_id && c.collapsed && !c.members.is_empty())
                {
                    cx.stop_propagation();
                    self.app.act(Action::ToggleChannelCollapsed(ch_id), cx);
                }
            }
            _ if is_menu_key => {
                let Some(sel) = self.selected_key.clone() else {
                    return;
                };
                let anchor = self
                    .row_bounds
                    .borrow()
                    .get(&sel)
                    .copied()
                    .map(MenuAnchor::Target);
                match sel {
                    SidebarItemKey::Member {
                        channel,
                        client,
                        is_self: false,
                        ..
                    } => {
                        cx.stop_propagation();
                        if let Some(a) = anchor {
                            member_menu::set_anchor(a, cx);
                        }
                        self.app.act(
                            Action::OpenMenu(OpenMenu::MemberMenu {
                                client,
                                channel: Some(channel),
                            }),
                            cx,
                        );
                    }
                    SidebarItemKey::Person {
                        client: Some(client),
                        ..
                    } => {
                        cx.stop_propagation();
                        if let Some(a) = anchor {
                            member_menu::set_anchor(a, cx);
                        }
                        self.app.act(
                            Action::OpenMenu(OpenMenu::MemberMenu {
                                client,
                                channel: None,
                            }),
                            cx,
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn emit_sidebar_width(&self, width: f32, cx: &mut Context<Self>) {
        let clamped = width.clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH);
        let mut iface = self
            .app
            .read_model(cx, |m| m.core.settings.interface.clone());
        iface.sidebar_width = clamped;
        self.app.act(Action::SetInterface(iface), cx);
    }

    fn render_channels_tab(
        &self,
        channels: Vec<ChannelRow>,
        link_connected: bool,
        list_focused: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let mut rows = Vec::with_capacity(channels.len());
        for ch in channels {
            let ch_key = SidebarItemKey::Channel(ch.id.clone());
            let is_selected = self.selected_key.as_ref() == Some(&ch_key);
            let ch_id_join = ch.id.clone();
            let ch_id_collapse = ch.id.clone();
            let ch_key_click = ch_key.clone();
            let ch_key_bounds = ch_key.clone();
            let bounds_map = self.row_bounds.clone();
            let app_join = self.app.clone();
            let app_collapse = self.app.clone();
            let has_members = !ch.members.is_empty();

            let row_bg = if ch.joined {
                gpui::rgba(0x00000000)
            } else if is_selected {
                theme::row_hover()
            } else {
                gpui::rgba(0x00000000)
            };

            let collapsed_stack = (ch.collapsed && has_members).then(|| {
                let extra = ch.members.len().saturating_sub(3);
                let avatars: Vec<_> = ch
                    .members
                    .iter()
                    .take(3)
                    .enumerate()
                    .map(|(ix, member)| {
                        let avatar_img = self.app.avatar_for_client(&member.id, cx);
                        div()
                            .when(ix > 0, |el| el.ml(px(-6.0)))
                            .rounded_full()
                            .border_1()
                            .border_color(theme::background())
                            .child(
                                Avatar::new(member.name.clone())
                                    .image(avatar_img)
                                    .size(AvatarSize::Custom(20.0))
                                    .opaque_stack(true),
                            )
                            .into_any_element()
                    })
                    .collect();

                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(div().flex().items_center().children(avatars))
                    .when(extra > 0, |el| {
                        el.child(
                            div()
                                .text_size(px(theme::TEXT_XS))
                                .font_weight(FontWeight::MEDIUM)
                                .font_features(theme::tabular_nums())
                                .text_color(theme::text_2())
                                .child(format!("+{extra}")),
                        )
                    })
            });

            let mut group = div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .when(ch.joined, |el| {
                    el.pb(px(4.0))
                        .rounded(px(theme::RADIUS_LG))
                        .bg(theme::row_joined())
                        .border_1()
                        .border_color(theme::hairline())
                })
                .child(
                    div()
                        .id(ElementId::Name(
                            format!("channel-row-{}", ch.id.as_str()).into(),
                        ))
                        .relative()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme::SPACE_1))
                        .px(px(theme::CHANNEL_ROW_PAD_X))
                        .py(px(theme::CHANNEL_ROW_PAD_Y))
                        .rounded(px(theme::RADIUS_MD))
                        .bg(row_bg)
                        .border_1()
                        .border_color(if is_selected && list_focused {
                            theme::focus_ring()
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .hover(|s| {
                            if ch.joined {
                                s.bg(gpui::rgba(0x242c3540))
                            } else {
                                s.bg(theme::row_hover())
                            }
                        })
                        .cursor(if link_connected {
                            CursorStyle::PointingHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    bounds_map
                                        .borrow_mut()
                                        .insert(ch_key_bounds.clone(), bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        )
                        .when(ch.joined, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .left(px(0.0))
                                    .top(px(theme::CHANNEL_RAIL_INSET))
                                    .bottom(px(theme::CHANNEL_RAIL_INSET))
                                    .w(px(theme::CHANNEL_RAIL_WIDTH))
                                    .rounded_full()
                                    .bg(theme::primary())
                                    .shadow(vec![gpui::BoxShadow {
                                        color: gpui::Hsla::from(gpui::rgba(0xf0a63cb3)),
                                        offset: gpui::point(px(0.0), px(0.0)),
                                        blur_radius: px(8.0),
                                        spread_radius: px(0.0),
                                        inset: false,
                                    }]),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(px(theme::SPACE_2))
                                .pl(px(theme::SPACE_1))
                                .child(icon(
                                    Icon::Volume,
                                    px(16.0),
                                    if ch.joined {
                                        theme::primary()
                                    } else {
                                        theme::text_3()
                                    },
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(theme::TEXT_MD))
                                        .font_weight(if ch.joined {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if ch.joined {
                                            theme::text()
                                        } else {
                                            theme::text_2()
                                        })
                                        .child(ch.name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(theme::SPACE_1))
                                .when(ch.joining, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(theme::TEXT_XS))
                                            .text_color(theme::text_3())
                                            .child("Joining…"),
                                    )
                                })
                                .children(collapsed_stack)
                                .when(has_members, |el| {
                                    el.child(
                                        div()
                                            .id(ElementId::Name(
                                                format!("channel-chevron-{}", ch.id.as_str())
                                                    .into(),
                                            ))
                                            .size(px(20.0))
                                            .rounded(px(4.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor(CursorStyle::PointingHand)
                                            .hover(|s| s.bg(theme::surface()))
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                cx.stop_propagation();
                                                app_collapse.act(
                                                    Action::ToggleChannelCollapsed(
                                                        ch_id_collapse.clone(),
                                                    ),
                                                    cx,
                                                );
                                            })
                                            .child(icon(
                                                if ch.collapsed {
                                                    Icon::ChevronRight
                                                } else {
                                                    Icon::ChevronDown
                                                },
                                                px(14.0),
                                                theme::text_3(),
                                            )),
                                    )
                                }),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                this.selected_key = Some(ch_key_click.clone());
                                window.focus(&this.list_focus, cx);
                                if ev.click_count >= 2 && link_connected {
                                    app_join.act(Action::JoinChannel(ch_id_join.clone()), cx);
                                }
                                cx.notify();
                            }),
                        ),
                );

            if !ch.collapsed {
                for member in ch.members {
                    let member_key = SidebarItemKey::Member {
                        channel: ch.id.clone(),
                        client: member.id.clone(),
                        is_self: member.is_self,
                        stream_watchable: member.stream_watchable,
                    };
                    let member_selected = self.selected_key.as_ref() == Some(&member_key);
                    let member_key_click = member_key.clone();
                    let member_key_bounds = member_key.clone();
                    let member_bounds_map = self.row_bounds.clone();
                    let avatar_img = self.app.avatar_for_client(&member.id, cx);
                    let (status_ic, status_col) = match member.status {
                        MemberStatusIcon::Gagged => (Icon::MoodSilence, theme::danger()),
                        MemberStatusIcon::MutedByYou => (Icon::VolumeOff, theme::danger()),
                        MemberStatusIcon::Deafened => (Icon::HeadphonesOff, theme::danger()),
                        MemberStatusIcon::Muted => (Icon::MicrophoneOff, theme::danger()),
                        MemberStatusIcon::Speaking => (Icon::MicrophoneFilled, theme::success()),
                        MemberStatusIcon::Idle => (Icon::Microphone, theme::text_3()),
                    };

                    let app_stream = self.app.clone();
                    let stream_client = member.id.clone();
                    let watchable = member.stream_watchable;
                    let app_menu = self.app.clone();
                    let menu_client = member.id.clone();
                    let menu_channel = ch.id.clone();
                    let is_self = member.is_self;
                    let connecting = member.connecting;

                    let mut row = div()
                        .id(ElementId::Name(
                            format!("member-row-{}-{}", ch.id.as_str(), member.id.as_str()).into(),
                        ))
                        .relative()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme::SPACE_1))
                        .pl(px(theme::MEMBER_ROW_INDENT))
                        .pr(px(theme::MEMBER_ROW_PAD_X))
                        .py(px(theme::MEMBER_ROW_PAD_Y))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(if member_selected {
                            theme::row_hover()
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .border_1()
                        .border_color(if member_selected && list_focused {
                            theme::focus_ring()
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .hover(|s| s.bg(theme::row_hover()).text_color(theme::text()))
                        .when(connecting, |el| el.opacity(0.55))
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    member_bounds_map
                                        .borrow_mut()
                                        .insert(member_key_bounds.clone(), bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .size(px(theme::MEMBER_STATUS_ICON_SIZE))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(icon(status_ic, px(16.0), status_col)),
                                )
                                .child(
                                    Avatar::new(member.name.clone())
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
                                        .text_color(if connecting {
                                            theme::text_3()
                                        } else {
                                            theme::text_2()
                                        })
                                        .child(member.name.clone()),
                                ),
                        )
                        .when(member.streaming, |el| {
                            #[allow(unused_mut)]
                            let mut badge = div()
                                .id(ElementId::Name(
                                    format!("member-stream-{}", stream_client.as_str()).into(),
                                ))
                                .relative()
                                .flex_none()
                                .p(px(2.0))
                                .rounded(px(4.0))
                                .cursor(if watchable {
                                    CursorStyle::PointingHand
                                } else {
                                    CursorStyle::Arrow
                                })
                                .when(watchable, |s| {
                                    s.hover(|h| h.bg(gpui::rgba(0xf0a63c24)))
                                        .pylon_tooltip("Watch stream")
                                })
                                .child(icon(
                                    Icon::ScreenShare,
                                    px(16.0),
                                    if watchable {
                                        theme::primary()
                                    } else {
                                        theme::text_3()
                                    },
                                ));
                            #[cfg(test)]
                            {
                                let map = self.stream_badge_bounds.clone();
                                let cid = stream_client.clone();
                                badge = badge.child(
                                    canvas(
                                        move |b, _, _| {
                                            map.borrow_mut().insert(cid.clone(), b);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                );
                            }
                            el.child(badge.on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                if watchable {
                                    app_stream
                                        .act(Action::FocusClientStream(stream_client.clone()), cx);
                                }
                            }))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.selected_key = Some(member_key_click.clone());
                                window.focus(&this.list_focus, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if !is_self {
                                member_menu::set_anchor(MenuAnchor::Point(ev.position), cx);
                                app_menu.act(
                                    Action::OpenMenu(OpenMenu::MemberMenu {
                                        client: menu_client.clone(),
                                        channel: Some(menu_channel.clone()),
                                    }),
                                    cx,
                                );
                            }
                        });

                    if let Some(tooltip) = member.connecting_tooltip {
                        row = row.pylon_tooltip(tooltip);
                    }
                    group = group.child(row);
                }
            }

            if let Some(err) = ch.error {
                group = group.child(
                    div()
                        .pl(px(theme::MEMBER_ROW_INDENT))
                        .pr(px(theme::SPACE_2))
                        .py(px(2.0))
                        .flex()
                        .items_start()
                        .gap(px(4.0))
                        .child(icon(Icon::AlertTriangle, px(12.0), theme::danger()))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_size(px(theme::TEXT_XS))
                                .text_color(theme::danger())
                                .child(err),
                        ),
                );
            }

            rows.push(group.into_any_element());
        }

        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_1))
            .when(!link_connected, |el| el.opacity(0.55))
            .children(rows)
            .into_any_element()
    }

    fn render_people_tab(
        &self,
        people: Vec<PeopleRow>,
        search_text: String,
        link_connected: bool,
        list_focused: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let search_input_clear = self.search_input.clone();
        let app_clear = self.app.clone();
        let has_query = !search_text.is_empty();

        let search_bar = div().w_full().pb(px(theme::SPACE_2)).child(
            div()
                .w_full()
                .px(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::surface())
                .border_1()
                .border_color(theme::hairline())
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(icon(Icon::Search, px(14.0), theme::text_3()))
                .child(div().flex_1().min_w_0().child(self.search_input.clone()))
                .when(has_query, |el| {
                    el.child(
                        div()
                            .id("people-search-clear")
                            .size(px(20.0))
                            .rounded(px(theme::RADIUS_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor(CursorStyle::PointingHand)
                            .hover(|s| s.bg(theme::row_hover()))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                search_input_clear.update(cx, |inp, cx| inp.set_text("", cx));
                                app_clear.act(Action::SetPeopleSearch(String::new()), cx);
                            })
                            .child(icon(Icon::X, px(12.0), theme::text_3())),
                    )
                }),
        );

        if people.is_empty() {
            let empty_msg = if has_query {
                "No matching people."
            } else {
                "Nobody else is here."
            };
            return div()
                .flex()
                .flex_col()
                .child(search_bar)
                .child(
                    div()
                        .p(px(theme::SPACE_3))
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text_3())
                        .child(empty_msg),
                )
                .into_any_element();
        }

        let mut elements = Vec::new();
        let mut last_section: Option<PeopleSection> = None;

        for (idx, person) in people.into_iter().enumerate() {
            if last_section != Some(person.section) {
                last_section = Some(person.section);
                let header = match person.section {
                    PeopleSection::InCall => "In a call",
                    PeopleSection::Groups => "Groups",
                    PeopleSection::Online => "Online",
                    PeopleSection::Offline => "Offline",
                };
                elements.push(
                    div()
                        .px(px(theme::SPACE_2))
                        .pt(px(if idx == 0 { 2.0 } else { 10.0 }))
                        .pb(px(4.0))
                        .text_size(px(theme::TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_3())
                        .child(header)
                        .into_any_element(),
                );
            }

            let row_key = SidebarItemKey::Person {
                channel: person.channel_id.clone(),
                client: person.client_id.clone(),
                in_call: person.in_call,
            };
            let is_selected = self.selected_key.as_ref() == Some(&row_key);
            let hover_id = format!(
                "{}:{}",
                person.channel_id.as_ref().map_or("", |c| c.as_str()),
                person.client_id.as_ref().map_or("", |c| c.as_str()),
            );
            let is_hovered = self.hovered_person_key.as_deref() == Some(hover_id.as_str());
            let show_call_btn = (is_hovered || is_selected) && !person.we_are_in_call;

            let avatar_img = person
                .client_id
                .as_ref()
                .and_then(|cid| self.app.avatar_for_client(cid, cx));
            let presence = person
                .client_id
                .as_ref()
                .map(|_| map_presence(person.presence));

            let subtitle = if person.calling_you {
                Some(("Calling you", theme::success()))
            } else if person.missed_call {
                Some(("Missed call", theme::danger()))
            } else {
                None
            };

            let app_sel = self.app.clone();
            let app_call = self.app.clone();
            let app_menu = self.app.clone();
            let dm_channel = person.channel_id.clone();
            let client_id = person.client_id.clone();
            let call_channel = person.channel_id.clone();
            let call_client = person.client_id.clone();
            let menu_client = person.client_id.clone();
            let person_in_call = person.in_call;
            let row_key_click = row_key.clone();
            let row_key_bounds = row_key.clone();
            let bounds_map = self.row_bounds.clone();
            let hover_id_enter = hover_id.clone();

            let row = div()
                .id(("person-row", idx))
                .relative()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_1))
                .px(px(theme::SPACE_2))
                .py(px(6.0))
                .rounded(px(theme::RADIUS_MD))
                .bg(if is_selected {
                    theme::row_hover()
                } else {
                    gpui::rgba(0x00000000)
                })
                .border_1()
                .border_color(if is_selected && list_focused {
                    theme::focus_ring()
                } else {
                    gpui::rgba(0x00000000)
                })
                .hover(|s| s.bg(theme::row_hover()))
                .cursor(CursorStyle::PointingHand)
                .on_hover(cx.listener(move |this, hovered, _, cx| {
                    if *hovered {
                        this.hovered_person_key = Some(hover_id_enter.clone());
                    } else if this.hovered_person_key.as_deref() == Some(hover_id_enter.as_str()) {
                        this.hovered_person_key = None;
                    }
                    cx.notify();
                }))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_map
                                .borrow_mut()
                                .insert(row_key_bounds.clone(), bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(
                            Avatar::new(person.name.clone())
                                .image(avatar_img)
                                .size(AvatarSize::Xs)
                                .presence(presence),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(theme::TEXT_SM))
                                        .text_color(if person.section == PeopleSection::Offline {
                                            theme::text_2()
                                        } else {
                                            theme::text()
                                        })
                                        .child(person.name.clone()),
                                )
                                .when_some(subtitle, |el, (text, color)| {
                                    el.child(
                                        div()
                                            .text_size(px(theme::TEXT_XS))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color)
                                            .child(text),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .when(person.in_call, |el| {
                            el.child(icon(Icon::PhoneFilled, px(14.0), theme::success()))
                        })
                        .when(show_call_btn, |el| {
                            el.child(
                                div()
                                    .id(("person-call-btn", idx))
                                    .size(px(24.0))
                                    .rounded(px(theme::RADIUS_SM))
                                    .bg(theme::surface())
                                    .border_1()
                                    .border_color(theme::border())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor(if link_connected {
                                        CursorStyle::PointingHand
                                    } else {
                                        CursorStyle::Arrow
                                    })
                                    .when(link_connected, |s| {
                                        s.hover(|h| h.bg(theme::success_tint()))
                                    })
                                    .pylon_tooltip(if person_in_call {
                                        "Join call"
                                    } else {
                                        "Call"
                                    })
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        cx.stop_propagation();
                                        if !link_connected {
                                            return;
                                        }
                                        if person_in_call {
                                            if let Some(ch) = &call_channel {
                                                app_call.act(Action::JoinChannel(ch.clone()), cx);
                                            } else if let Some(cid) = &call_client {
                                                app_call.act(Action::CallUser(cid.clone()), cx);
                                            }
                                        } else if let Some(cid) = &call_client {
                                            app_call.act(Action::CallUser(cid.clone()), cx);
                                        } else if let Some(ch) = &call_channel {
                                            app_call.act(Action::JoinChannel(ch.clone()), cx);
                                        }
                                    })
                                    .child(icon(
                                        Icon::Phone,
                                        px(13.0),
                                        if link_connected {
                                            theme::success()
                                        } else {
                                            theme::text_muted()
                                        },
                                    )),
                            )
                        }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.selected_key = Some(row_key_click.clone());
                        window.focus(&this.list_focus, cx);
                        if let Some(ch) = &dm_channel {
                            app_sel.act(Action::SelectDm(ch.clone()), cx);
                        } else if let Some(cid) = &client_id
                            && link_connected
                        {
                            app_sel.act(Action::CallUser(cid.clone()), cx);
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(cid) = &menu_client {
                        member_menu::set_anchor(MenuAnchor::Point(ev.position), cx);
                        app_menu.act(
                            Action::OpenMenu(OpenMenu::MemberMenu {
                                client: cid.clone(),
                                channel: None,
                            }),
                            cx,
                        );
                    }
                });

            elements.push(row.into_any_element());
        }

        div()
            .flex()
            .flex_col()
            .child(search_bar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .when(!link_connected, |el| el.opacity(0.55))
                    .children(elements),
            )
            .into_any_element()
    }
}

fn map_presence(p: ApiPresence) -> UiPresence {
    match p {
        ApiPresence::Online => UiPresence::Online,
        ApiPresence::Away => UiPresence::Idle,
        ApiPresence::DoNotDisturb => UiPresence::Dnd,
        ApiPresence::Offline => UiPresence::Offline,
    }
}

impl Focusable for SidebarView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let (
            server_name,
            tab,
            channels,
            people,
            search_text,
            link_connected,
            sidebar_width,
            srv_open,
        ) = self.app.read_model(cx, |m| {
            let name = if !m.core.directory.server_name.is_empty() {
                m.core.directory.server_name.clone()
            } else {
                m.server_host().unwrap_or("Pylon").to_string()
            };
            (
                name,
                m.ui.sidebar_tab,
                m.channel_rows(now),
                m.people_rows(),
                m.ui.people_search.clone(),
                m.is_link_connected(),
                m.core
                    .settings
                    .interface
                    .sidebar_width
                    .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH),
                matches!(m.ui.open_menu, Some(OpenMenu::ServerMenu)),
            )
        });

        // Keep server ContextMenu closed if model closed it (e.g. via Escape).
        if !srv_open && self.server_menu.read(cx).is_open() {
            self.server_menu
                .update(cx, |m, cx| m.dismiss(false, window, cx));
        }

        let list_focused = self.list_focus.is_focused(window);
        let list = match tab {
            SidebarTab::Channels => {
                self.render_channels_tab(channels, link_connected, list_focused, cx)
            }
            SidebarTab::People => {
                self.render_people_tab(people, search_text, link_connected, list_focused, cx)
            }
        };

        let app_channels_tab = self.app.clone();
        let app_people_tab = self.app.clone();
        let srv_btn_bounds_write = self.server_menu_btn_bounds.clone();
        let entity = cx.entity();
        let dragging = self.dragging_divider;

        let divider_drag_capture = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if let Some((start_x, start_w, _)) = dragging {
                    let move_entity = entity.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            let dx = f32::from(ev.position.x) - start_x;
                            let next = (start_w + dx)
                                .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH);
                            move_entity.update(cx, |this, cx| {
                                if let Some((sx, sw, last)) = this.dragging_divider
                                    && (next.round() - last.round()).abs() >= 1.0
                                {
                                    this.dragging_divider = Some((sx, sw, next));
                                    this.emit_sidebar_width(next, cx);
                                }
                            });
                        }
                    });
                    let up_entity = entity.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                            up_entity.update(cx, |this, cx| {
                                if let Some((sx, sw, _)) = this.dragging_divider.take() {
                                    let final_w = (sw + (f32::from(ev.position.x) - sx))
                                        .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH);
                                    this.emit_sidebar_width(final_w, cx);
                                    cx.notify();
                                }
                            });
                        }
                    });
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().px(px(6.0)).pt(px(2.0)).pb(px(6.0)).child(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(theme::RADIUS_XL))
                        .bg(gpui::rgba(0x242c3573))
                        .border_1()
                        .border_color(theme::hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(9.0))
                        .child(
                            div()
                                .size(px(8.0))
                                .flex_none()
                                .rounded_full()
                                .bg(if link_connected {
                                    theme::success()
                                } else {
                                    theme::danger()
                                })
                                .when(link_connected, |el| {
                                    el.shadow(vec![gpui::BoxShadow {
                                        color: gpui::Hsla::from(gpui::rgba(0x5cc172cc)),
                                        offset: gpui::point(px(0.0), px(0.0)),
                                        blur_radius: px(6.0),
                                        spread_radius: px(0.0),
                                        inset: false,
                                    }])
                                }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme::TEXT_MD))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(server_name),
                        )
                        .child(
                            div()
                                .id("sidebar-server-menu-btn")
                                .relative()
                                .size(px(26.0))
                                .rounded(px(theme::RADIUS_SM))
                                .bg(if srv_open {
                                    theme::row_joined()
                                } else {
                                    gpui::rgba(0x00000000)
                                })
                                .hover(|s| s.bg(theme::row_hover()))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(3.0))
                                .cursor(CursorStyle::PointingHand)
                                .pylon_tooltip("Server menu")
                                .child(
                                    canvas(
                                        move |bounds, _, _| {
                                            srv_btn_bounds_write.set(bounds);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                )
                                .child(div().size(px(3.0)).rounded_full().bg(theme::text_2()))
                                .child(div().size(px(3.0)).rounded_full().bg(theme::text_2()))
                                .child(div().size(px(3.0)).rounded_full().bg(theme::text_2()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_server_menu(window, cx);
                                    }),
                                ),
                        ),
                ),
            )
            .child(
                div()
                    .px(px(theme::SPACE_2))
                    .pt(px(theme::SPACE_2))
                    .pb(px(theme::SPACE_1))
                    .child(
                        div()
                            .w_full()
                            .p(px(3.0))
                            .rounded(px(theme::RADIUS_MD))
                            .bg(theme::well())
                            .border_1()
                            .border_color(theme::border())
                            .flex()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .id("tab-channels")
                                    .flex_1()
                                    .py(px(5.0))
                                    .rounded(px(theme::RADIUS_SM))
                                    .bg(if tab == SidebarTab::Channels {
                                        theme::surface()
                                    } else {
                                        gpui::rgba(0x00000000)
                                    })
                                    .hover(|s| {
                                        if tab != SidebarTab::Channels {
                                            s.bg(theme::row_hover())
                                        } else {
                                            s
                                        }
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(theme::TEXT_SM))
                                    .font_weight(if tab == SidebarTab::Channels {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if tab == SidebarTab::Channels {
                                        theme::text()
                                    } else {
                                        theme::text_2()
                                    })
                                    .cursor(CursorStyle::PointingHand)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        app_channels_tab.act(
                                            Action::SelectSidebarTab(SidebarTab::Channels),
                                            cx,
                                        );
                                    })
                                    .child("Channels"),
                            )
                            .child(
                                div()
                                    .id("tab-people")
                                    .flex_1()
                                    .py(px(5.0))
                                    .rounded(px(theme::RADIUS_SM))
                                    .bg(if tab == SidebarTab::People {
                                        theme::surface()
                                    } else {
                                        gpui::rgba(0x00000000)
                                    })
                                    .hover(|s| {
                                        if tab != SidebarTab::People {
                                            s.bg(theme::row_hover())
                                        } else {
                                            s
                                        }
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(theme::TEXT_SM))
                                    .font_weight(if tab == SidebarTab::People {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if tab == SidebarTab::People {
                                        theme::text()
                                    } else {
                                        theme::text_2()
                                    })
                                    .cursor(CursorStyle::PointingHand)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        app_people_tab
                                            .act(Action::SelectSidebarTab(SidebarTab::People), cx);
                                    })
                                    .child("People"),
                            ),
                    ),
            )
            .child(
                div()
                    .id("sidebar-list-wrap")
                    .relative()
                    .flex_1()
                    .overflow_hidden()
                    .track_focus(&self.list_focus)
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.list_hovered = *hovered;
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        this.handle_list_key_down(ev, cx);
                    }))
                    .child(
                        div()
                            .id("sidebar-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .px(px(theme::SPACE_2))
                            .py(px(theme::SPACE_1))
                            .child(list),
                    )
                    .child(
                        Scrollbar::new("sidebar-scrollbar", self.scroll_handle.clone())
                            .parent_hovered(self.list_hovered),
                    ),
            )
            .child(
                div()
                    .id("sidebar-resize-divider")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(-4.0))
                    .w(px(6.0))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .bg(if self.dragging_divider.is_some() {
                        theme::primary()
                    } else if self.divider_hovered {
                        theme::border_light()
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.divider_hovered = *hovered;
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let start_x = f32::from(ev.position.x);
                            this.dragging_divider = Some((start_x, sidebar_width, sidebar_width));
                            cx.notify();
                        }),
                    ),
            )
            .child(divider_drag_capture)
            .child(self.server_menu.clone())
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, MouseButton, Window, div, point, px};
    use pylon_call_api::{ChannelId, ClientCommand, ClientId};
    use pylon_client_state::{Action, ConfirmAction, OpenMenu, SidebarTab};

    use super::*;
    use crate::views::connection::test_store::TestAppStore;

    struct SidebarHarness {
        sidebar: Entity<SidebarView>,
    }

    impl Render for SidebarHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(240.0)).h(px(560.0)).child(self.sidebar.clone())
        }
    }

    #[gpui::test]
    fn channels_keyboard_nav_join_collapse_and_member_menu(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| TestAppStore::new());
        let general = ChannelId::from(100u64);
        let games = ChannelId::from(101u64);
        let mia = ClientId::from(2u64);

        cx.update(|cx| {
            store.update(cx, |s, cx| s.seed_in_call(cx));
        });

        let (harness, cx) = cx.add_window_view(|_window, cx| {
            let sidebar = cx.new(|cx| SidebarView::with_view_app(ViewApp::Test(store.clone()), cx));
            SidebarHarness { sidebar }
        });
        cx.run_until_parked();

        // Focus sidebar list: items are [General, chris, mia, Games].
        cx.update(|window, cx| {
            let fh = harness.read(cx).sidebar.read(cx).list_focus.clone();
            window.focus(&fh, cx);
        });

        // Down -> General, Left -> collapse General.
        cx.simulate_keystrokes("down left");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.collapsed_channels.contains(&general)));

        // Right -> expand General.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| !s.model.ui.collapsed_channels.contains(&general)));

        // Down twice -> mia (chris is index 1, mia is index 2). Shift+F10 opens mia's member menu.
        cx.simulate_keystrokes("down down shift-f10");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::MemberMenu { ref client, channel: Some(ref ch) })
                if client == &mia && ch == &general
        )));

        // Close menu, move down to Games, press Enter -> emits Join(Games).
        cx.update(|_, cx| {
            store.update(cx, |s, cx| s.act(Action::CloseMenu, cx));
        });
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands
                .iter()
                .any(|c| matches!(c, ClientCommand::Join(ch) if ch == &games))
        }));
    }

    #[gpui::test]
    fn people_tab_search_select_dm_and_call_button(cx: &mut gpui::TestAppContext) {
        cx.update(pylon_ui::widgets::register_key_bindings);

        let store = cx.new(|_| TestAppStore::new());
        let dm = ChannelId::from(200u64);
        cx.update(|cx| {
            store.update(cx, |s, cx| s.seed_in_call(cx));
        });

        let (harness, cx) = cx.add_window_view(|_window, cx| {
            let sidebar = cx.new(|cx| SidebarView::with_view_app(ViewApp::Test(store.clone()), cx));
            SidebarHarness { sidebar }
        });
        cx.run_until_parked();

        // Click "People" tab (~x=180, y=68).
        cx.simulate_click(point(px(180.0), px(68.0)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            store.read_with(cx, |s, _| s.model.ui.sidebar_tab),
            SidebarTab::People
        );

        // Type into the search input to filter to "mia".
        cx.update(|window, cx| {
            let fh = harness
                .read(cx)
                .sidebar
                .read(cx)
                .search_input
                .read(cx)
                .focus_handle
                .clone();
            window.focus(&fh, cx);
        });
        cx.simulate_input("mia");
        cx.run_until_parked();
        assert_eq!(
            store.read_with(cx, |s, _| s.model.ui.people_search.clone()),
            "mia"
        );
        assert_eq!(store.read_with(cx, |s, _| s.model.people_rows().len()), 1);

        // Focus list, move down to mia, press Enter -> selects DM call page.
        cx.update(|window, cx| {
            let fh = harness.read(cx).sidebar.read(cx).list_focus.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.actions
                .iter()
                .any(|a| matches!(a, Action::SelectDm(ch) if ch == &dm))
        }));
    }

    #[gpui::test]
    fn server_menu_sign_out_and_divider_drag_emit_expected_commands(cx: &mut gpui::TestAppContext) {
        let store = cx.new(|_| TestAppStore::new());
        cx.update(|cx| {
            store.update(cx, |s, cx| s.seed_in_call(cx));
        });

        let (harness, cx) = cx.add_window_view(|_window, cx| {
            let sidebar = cx.new(|cx| SidebarView::with_view_app(ViewApp::Test(store.clone()), cx));
            SidebarHarness { sidebar }
        });
        cx.run_until_parked();

        // Open server menu and activate "Sign out" -> opens confirmation dialog while in a call.
        cx.update(|window, cx| {
            let sidebar = harness.read(cx).sidebar.clone();
            sidebar.update(cx, |s, cx| s.toggle_server_menu(window, cx));
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::ServerMenu)
        )));

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.model
                .ui
                .confirm
                .as_ref()
                .is_some_and(|d| d.action == ConfirmAction::SignOut)
        }));

        // Drag right-edge resize divider from x=238 to x=318 -> emits SetInterface with width 320.
        cx.simulate_mouse_down(
            point(px(238.0), px(200.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.simulate_mouse_move(
            point(px(318.0), px(200.0)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.simulate_mouse_up(
            point(px(318.0), px(200.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SetInterface(iface)
                        if (iface.sidebar_width - 320.0).abs() < 2.0
                )
            })
        }));
    }

    #[gpui::test]
    fn channel_double_click_joins_and_member_right_click_opens_menu_except_for_self(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        let general = ChannelId::from(100u64);
        let games = ChannelId::from(101u64);
        let me = ClientId::from(1u64);
        let mia = ClientId::from(2u64);

        cx.update(|cx| {
            store.update(cx, |s, cx| s.seed_in_call(cx));
        });

        let (harness, cx) = cx.add_window_view(|_window, cx| {
            let sidebar = cx.new(|cx| SidebarView::with_view_app(ViewApp::Test(store.clone()), cx));
            SidebarHarness { sidebar }
        });
        cx.run_until_parked();

        let (games_center, self_center, mia_center) = harness.read_with(cx, |h, cx| {
            let bounds = h.sidebar.read(cx).row_bounds.borrow();
            let games_b = bounds
                .get(&SidebarItemKey::Channel(games.clone()))
                .copied()
                .expect("Games channel row bounds");
            let self_b = bounds
                .get(&SidebarItemKey::Member {
                    channel: general.clone(),
                    client: me.clone(),
                    is_self: true,
                    stream_watchable: false,
                })
                .copied()
                .expect("self member row bounds");
            let mia_b = bounds
                .get(&SidebarItemKey::Member {
                    channel: general.clone(),
                    client: mia.clone(),
                    is_self: false,
                    stream_watchable: false,
                })
                .copied()
                .expect("mia member row bounds");
            (games_b.center(), self_b.center(), mia_b.center())
        });

        // Single click selects Games without joining.
        cx.simulate_click(games_center, Modifiers::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.commands.is_empty()));

        // Double click joins Games.
        cx.simulate_event(MouseDownEvent {
            position: games_center,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands
                .iter()
                .any(|c| matches!(c, ClientCommand::Join(ch) if ch == &games))
        }));

        // Right-clicking own member row never opens a member menu.
        cx.simulate_mouse_down(self_center, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));

        // Right-clicking another member opens MemberMenu for that member.
        cx.simulate_mouse_down(mia_center, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::MemberMenu { ref client, channel: Some(ref ch) })
                if client == &mia && ch == &general
        )));
    }

    #[gpui::test]
    fn sidebar_stream_icon_and_people_call_button_emit_expected_actions(
        cx: &mut gpui::TestAppContext,
    ) {
        let store = cx.new(|_| TestAppStore::new());
        let mia = ClientId::from(2u64);
        let ana = ClientId::from(3u64);
        let mia_tile = pylon_call_api::TileKey {
            client: mia.clone(),
            source: pylon_call_api::VideoSource::Screen,
        };

        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.seed_in_call(cx);
                s.event(
                    pylon_call_api::ClientEvent::Video(vec![pylon_call_api::RemoteVideo {
                        tile: mia_tile.clone(),
                        stream: None,
                        paused: false,
                        watch: pylon_call_api::WatchState::No,
                        sink: None,
                        codec: None,
                    }]),
                    cx,
                );
                s.actions.clear();
                s.commands.clear();
            });
        });

        let (harness, cx) = cx.add_window_view(|_window, cx| {
            let sidebar = cx.new(|cx| SidebarView::with_view_app(ViewApp::Test(store.clone()), cx));
            SidebarHarness { sidebar }
        });
        cx.run_until_parked();

        // Click mia's stream badge on the right side of mia's member row.
        let (badge_bounds, badge_pos, row_bounds) = harness.read_with(cx, |h, cx| {
            let sb = h.sidebar.read(cx);
            let bb = sb
                .stream_badge_bounds
                .borrow()
                .get(&mia)
                .copied()
                .expect("mia stream badge bounds");
            let rb = sb
                .row_bounds
                .borrow()
                .get(&SidebarItemKey::Member {
                    channel: ChannelId::from(100u64),
                    client: mia.clone(),
                    is_self: false,
                    stream_watchable: true,
                })
                .copied();
            (bb, bb.center(), rb)
        });
        cx.simulate_mouse_down(badge_pos, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(
            store.read_with(cx, |s, _| {
                s.actions
                    .iter()
                    .any(|a| matches!(a, Action::FocusClientStream(id) if id == &mia))
            }),
            "badge_bounds={badge_bounds:?} row_bounds={row_bounds:?} sel={:?} actions={:?}",
            harness.read_with(cx, |h, cx| h.sidebar.read(cx).selected_key.clone()),
            store.read_with(cx, |s, _| s.actions.clone()),
        );
        assert!(store.read_with(cx, |s, _| {
            s.commands
                .iter()
                .any(|c| matches!(c, ClientCommand::Watch { tile, on: true } if tile == &mia_tile))
        }));

        // Switch to People tab, leave active call, hover ana, click Call button -> CallUser(ana).
        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.event(
                    pylon_call_api::ClientEvent::Call(pylon_call_api::CallState::default()),
                    cx,
                );
                s.act(Action::SelectSidebarTab(SidebarTab::People), cx);
                s.actions.clear();
                s.commands.clear();
            });
        });
        cx.run_until_parked();

        let ana_bounds = harness.read_with(cx, |h, cx| {
            h.sidebar
                .read(cx)
                .row_bounds
                .borrow()
                .get(&SidebarItemKey::Person {
                    channel: None,
                    client: Some(ana.clone()),
                    in_call: false,
                })
                .copied()
                .expect("ana person row bounds")
        });
        // Move mouse onto ana's row to reveal the hover Call button, then click it.
        cx.simulate_mouse_move(ana_bounds.center(), None, Modifiers::default());
        cx.run_until_parked();
        let call_btn_pos = point(ana_bounds.right() - px(16.0), ana_bounds.center().y);
        cx.simulate_mouse_down(call_btn_pos, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands
                .iter()
                .any(|c| matches!(c, ClientCommand::CallUser(id) if id == &ana))
        }));
    }
}
