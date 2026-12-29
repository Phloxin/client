// The rail while connected: the server's name with its menu, and the tabs Channels and People.
//
// A channel is a chat and a voice channel at once: a click shows its chat, a double click or Enter
// joins it. Under it stand the people in its voice. In People a click shows somebody's profile, a
// double click, Enter or the message icon the chat with them, the phone calls them. The rail's
// inner edge drags its width.
//
// After a name come the groups somebody is in (`tags.rs`). With the right to it a person is dragged onto
// a channel and a channel to another place (`drag.rs`). The people are filtered by their roles and
// groups, and the banned stand after them (`filter.rs`).

mod drag;
mod filter;
pub(crate) mod moving;
mod tags;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Axis, Bounds, Context, CursorStyle, DispatchPhase, ElementId, Entity, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollHandle, Transformation, Window, canvas, div, img, point, prelude::*, px, radians,
};
use pylon_call_api::{ChannelId, ClientId, Presence as ApiPresence, SidebarSide, VideoSource};
use pylon_client_state::{
    Action, Changed, ChannelRow, MemberStatusIcon, OpenMenu, PeopleRow, PeopleSection, SidebarTab,
    TabAction, chat::layout::Content, profile::voice_dot,
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, Presence as UiPresence, emoji_text, icon,
    motion::{Moves, Pace, SPRING, flip, moves, room, shifted, swung},
    theme,
    widgets::{Badge, BadgePlace, ContextMenu, MenuAnchor, PylonTooltipExt, Scrollbar, TextInput},
};

use crate::app::ClientApp;
use crate::views::{
    bookmarks::status_dot, connection::ViewApp, member_menu, menus, parts::even_tabs,
};
use drag::{Carried, RailDrag, landing_line};
use filter::FilterMenu;
use moving::{Allowed, ListMotion, MAKES_ROOM, PICTURES};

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
    /// Somebody who is away and may not come back.
    Banned(ClientId),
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
    motion: ListMotion,
    drag: RailDrag,
    filter: FilterMenu,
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
                    app_sign_out.act(Action::CloseMenu, cx);
                    match id {
                        "logs" => app_sign_out.act(Action::Tabs(TabAction::OpenTraffic), cx),
                        "server-summary" | "bans" | "server-settings" => {
                            let page = match id {
                                "bans" => Content::Bans,
                                "server-settings" => Content::ServerSettings,
                                _ => Content::ServerSummary,
                            };
                            app_sign_out.act(Action::Tabs(TabAction::Open(page)), cx);
                        }
                        "sign-out" => app_sign_out.act(Action::RequestSignOut, cx),
                        _ => {}
                    }
                })
                .on_dismiss(move |_, cx| {
                    app_menu_dismiss.act(Action::CloseMenu, cx);
                })
        });

        app.subscribe(cx, |this, changed, cx| {
            let srv_open = this.is_server_menu_open(cx);
            let filter = Changed::ADMIN | Changed::OVERLAY;
            if changed.intersects(Changed::SIDEBAR | Changed::TABS | filter)
                || srv_open != this.server_menu_open
            {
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
            motion: ListMotion::new(),
            drag: RailDrag::default(),
            filter: FilterMenu::new(cx),
            #[cfg(test)]
            stream_badge_bounds: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    fn is_server_menu_open(&self, cx: &App) -> bool {
        self.app
            .read_model(cx, |m| matches!(m.ui.open_menu, Some(OpenMenu::ServerMenu)))
    }

    /// Opens the server's menu under its button, or at a point on a right click; closes it when
    /// it is open.
    fn toggle_server_menu(
        &mut self,
        at: Option<gpui::Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_server_menu_open(cx) {
            self.server_menu
                .update(cx, |m, cx| m.dismiss(true, window, cx));
            self.app.act(Action::CloseMenu, cx);
        } else {
            self.app.act(Action::OpenMenu(OpenMenu::ServerMenu), cx);
            let (known, bans, settings) = self.app.read_model(cx, |m| {
                (m.knows_rights(), m.can_see_bans(), m.can_manage_server())
            });
            let mut entries = vec![menus::item("logs", "Server logs", Icon::Activity)];
            // Like a channel's details it is there once the server has told who we are on it.
            if known {
                let summary = menus::item("server-summary", "Server Summary", Icon::InfoCircle);
                entries.push(summary);
            }
            if bans {
                entries.push(menus::item("bans", "Bans", Icon::Ban));
            }
            if settings {
                let settings = menus::item("server-settings", "Server Settings", Icon::Settings);
                entries.push(settings);
            }
            let leave = menus::danger("sign-out", "Disconnect", Icon::PlugConnectedX);
            entries.push(leave);
            let anchor = at.map_or_else(
                || MenuAnchor::Target(self.server_menu_btn_bounds.get()),
                MenuAnchor::Point,
            );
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
        banned: &[ClientId],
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
                keys.extend(banned.iter().cloned().map(SidebarItemKey::Banned));
            }
        }
        keys
    }

    fn handle_list_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let now = Instant::now();
        let (tab, channels, people, banned, link_connected) = self.app.read_model(cx, |m| {
            let banned = m.banned_people().into_iter();
            (
                m.ui.sidebar_tab,
                m.channel_rows(now),
                m.people_rows(),
                banned.map(|ban| ban.client.clone()).collect::<Vec<_>>(),
                m.is_link_connected(),
            )
        });
        let items = self.visible_item_keys(tab, &channels, &people, &banned);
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
                        } else {
                            self.app
                                .act(Action::Tabs(TabAction::OpenProfile(client)), cx);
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
                        let own = self.app.read_model(cx, |m| m.self_id() == Some(&cid));
                        if own {
                            self.app.act(Action::Tabs(TabAction::OpenProfile(cid)), cx);
                        } else if link_connected {
                            self.app.act(Action::OpenDirect(cid), cx);
                        }
                    }
                    SidebarItemKey::Person {
                        channel: None,
                        client: None,
                        ..
                    }
                    | SidebarItemKey::Banned(_) => {}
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
                    SidebarItemKey::Person { .. } | SidebarItemKey::Banned(_) => {}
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
                    SidebarItemKey::Channel(channel) => {
                        cx.stop_propagation();
                        if let Some(anchor) = anchor {
                            menus::open_at(&self.app, OpenMenu::Channel(channel), anchor, cx);
                        }
                    }
                    SidebarItemKey::Member {
                        channel, client, ..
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
                    }
                    | SidebarItemKey::Banned(client) => {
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
        // Who in our call has a camera on: theirs is the icon of a camera and not of a screen.
        cameras: &BTreeSet<ClientId>,
        link_connected: bool,
        // Whether the list has the keyboard, and whether that is what is used.
        (list_focused, keyboard): (bool, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let now = cx.background_executor().now();
        let landing = self.landing(cx);
        self.drag.forget_places();
        let groups_shown = self.shown_of_groups(true, cx);
        let mut rows = Vec::with_capacity(channels.len());
        for ch in channels {
            let mark = self.mark_of(&ch.id, landing.as_ref());
            let ch_name = ch.name.clone();
            let ch_key = SidebarItemKey::Channel(ch.id.clone());
            let is_selected = self.selected_key.as_ref() == Some(&ch_key);
            let ch_id_join = ch.id.clone();
            let ch_id_collapse = ch.id.clone();
            let ch_key_click = ch_key.clone();
            let ch_key_bounds = ch_key.clone();
            let bounds_map = self.row_bounds.clone();
            let app_join = self.app.clone();
            let app_menu = self.app.clone();
            let ch_id_menu = ch.id.clone();
            let app_collapse = self.app.clone();
            let has_members = !ch.members.is_empty();
            let (lit, unread, mentions) = self.app.read_model(cx, |m| {
                (
                    m.is_channel_lit(&ch.id),
                    m.is_unread(&ch.id),
                    m.mention_count(&ch.id),
                )
            });
            let joined = ch.joined;

            let row_bg = if mark.lit {
                gpui::Hsla::from(theme::primary()).opacity(0.22).into()
            } else if joined {
                gpui::rgba(0x00000000)
            } else if lit || (is_selected && keyboard) {
                theme::row_hover()
            } else {
                gpui::rgba(0x00000000)
            };
            // The channel we are in has the accent's rail, one whose tab is in front the mention
            // colour's.
            let rail = if joined {
                Some(theme::primary())
            } else {
                lit.then(theme::info)
            };

            let collapsed_stack = (ch.collapsed && has_members).then(|| {
                let extra = ch.members.len().saturating_sub(PICTURES);
                let avatars: Vec<_> = ch
                    .members
                    .iter()
                    .take(PICTURES)
                    .enumerate()
                    .map(|(ix, member)| {
                        let avatar_img = self.app.avatar_for_client(&member.id, cx);
                        let (by, opacity) = self.motion.picture(&ch.id, ix, now);
                        let picture = div()
                            .when(ix > 0, |el| el.ml(px(-6.0)))
                            .rounded_full()
                            .border_1()
                            .border_color(theme::background())
                            .child(
                                Avatar::new(member.name.clone())
                                    .id(gpui::SharedString::from(format!(
                                        "channel-avatar-{}-{}",
                                        ch.id.as_str(),
                                        member.id.as_str()
                                    )))
                                    .image(avatar_img)
                                    .size(AvatarSize::Custom(20.0))
                                    .opaque_stack(true),
                            );
                        shifted(picture, point(px(by), px(0.0)), opacity)
                    })
                    .collect();

                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(div().flex().items_center().children(avatars))
                    .when(extra > 0, |el| {
                        let (by, opacity) = self.motion.picture(&ch.id, PICTURES, now);
                        let others = div()
                            .text_size(px(theme::TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .font_features(theme::tabular_nums())
                            .text_color(theme::text_2())
                            .child(format!("+{extra}"));
                        el.child(shifted(others, point(px(by), px(0.0)), opacity))
                    })
            });

            // One arrow that turns; at rest it is the icon that points there.
            let turn = swung(
                ElementId::Name(format!("channel-arrow-{}", ch.id.as_str()).into()),
                if ch.collapsed { -90.0 } else { 0.0 },
                Pace::Spring(SPRING),
                Moves::ChannelList,
                window,
                cx,
            );
            let arrow = if turn == -90.0 {
                icon(Icon::ChevronRight, px(14.0), theme::text_3())
            } else {
                let turned = Transformation::rotate(radians(turn.to_radians()));
                icon(Icon::ChevronDown, px(14.0), theme::text_3()).with_transformation(turned)
            };

            let mut group = div()
                .relative()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(self.drag.place_of(ch.id.clone()))
                .children(mark.line.map(landing_line))
                .when(ch.joined, |el| {
                    let t = self.motion.joined_channel(&ch.id, now);
                    let mut bg = theme::row_joined();
                    let mut border = theme::hairline();
                    if t < 1.0 {
                        bg.a *= t;
                        border.a *= t;
                    }
                    el.pb(px(4.0 * t))
                        .rounded(px(theme::RADIUS_LG))
                        .bg(bg)
                        .border_1()
                        .border_color(border)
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
                        // Less the border, which is there for the focus ring.
                        .px(px(theme::CHANNEL_ROW_PAD_X - 1.0))
                        .py(px(theme::CHANNEL_ROW_PAD_Y - 1.0))
                        .rounded(px(theme::RADIUS_MD))
                        .bg(row_bg)
                        .border_1()
                        .border_color(if mark.lit {
                            theme::primary()
                        } else if is_selected && list_focused && keyboard {
                            theme::focus_ring()
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .when(mark.lit, |el| {
                            el.child(
                                div()
                                    .debug_selector(|| "channel-lit".to_string())
                                    .absolute(),
                            )
                        })
                        .hover(|s| {
                            if mark.lit {
                                s
                            } else if joined {
                                s.bg(theme::faded(theme::surface(), 0.25))
                            } else {
                                s.bg(theme::row_hover())
                            }
                        })
                        .cursor(CursorStyle::PointingHand)
                        .debug_selector({
                            let selector = format!("channel-{}", ch.id.as_str());
                            move || selector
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
                        .when_some(rail, |el, color| {
                            el.child(
                                div()
                                    .absolute()
                                    .left(px(0.0))
                                    .top(px(theme::CHANNEL_RAIL_INSET))
                                    .bottom(px(theme::CHANNEL_RAIL_INSET))
                                    .w(px(theme::CHANNEL_RAIL_WIDTH))
                                    .rounded_full()
                                    .bg(color)
                                    .shadow(vec![gpui::BoxShadow {
                                        color: gpui::Hsla::from(color).opacity(0.7),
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
                                .child(
                                    div()
                                        .size(px(theme::CHANNEL_ICON_SIZE))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(match self.app.channel_icon(&ch.id, cx) {
                                            Some(image) => img(image)
                                                .id(gpui::SharedString::from(format!(
                                                    "channel-icon-{}",
                                                    ch.id.as_str()
                                                )))
                                                .size(px(theme::CHANNEL_ICON_SIZE))
                                                .rounded_full()
                                                .object_fit(gpui::ObjectFit::Cover)
                                                .into_any_element(),
                                            None => icon(
                                                Icon::DiamondsFilled,
                                                px(theme::CHANNEL_ICON_SIZE * 0.8),
                                                if joined {
                                                    theme::primary()
                                                } else {
                                                    theme::text_2()
                                                },
                                            )
                                            .into_any_element(),
                                        }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_size(px(theme::TEXT_MD))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if joined || lit {
                                            theme::text()
                                        } else {
                                            theme::text_2()
                                        })
                                        .child(emoji_text(ch.name.clone())),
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
                                .when(mentions > 0, |el| {
                                    el.child(
                                        div()
                                            .debug_selector({
                                                let selector =
                                                    format!("channel-mention-{}", ch.id.as_str());
                                                move || selector
                                            })
                                            .child(Badge::mention(mentions, BadgePlace::Sidebar)),
                                    )
                                })
                                .when(unread && mentions == 0, |el| {
                                    el.child(
                                        div()
                                            .debug_selector({
                                                let selector =
                                                    format!("channel-unread-{}", ch.id.as_str());
                                                move || selector
                                            })
                                            .child(Badge::dot(BadgePlace::Sidebar)),
                                    )
                                })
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
                                            .child(arrow),
                                    )
                                }),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                this.selected_key = Some(ch_key_click.clone());
                                window.focus(&this.list_focus, cx);
                                let chat = Action::Tabs(TabAction::OpenChat(ch_id_join.clone()));
                                let row = Carried::Channel(ch_id_join.clone());
                                // The first of two clicks shows the chat already.
                                match ev.click_count {
                                    1 if this.takes_up(row, &ch_name, chat, ev, cx) => {}
                                    1 => app_join.act(
                                        Action::Tabs(TabAction::OpenChat(ch_id_join.clone())),
                                        cx,
                                    ),
                                    2 if link_connected && !joined => {
                                        app_join.act(Action::JoinChannel(ch_id_join.clone()), cx);
                                    }
                                    _ => {}
                                }
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            menus::open(
                                &app_menu,
                                OpenMenu::Channel(ch_id_menu.clone()),
                                ev.position,
                                cx,
                            );
                        }),
                );

            if let Some(folding) = self.motion.people(&ch.id, now).filter(|_| has_members) {
                let mut people = div().flex().flex_col().gap(px(1.0));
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
                    let app_open = self.app.clone();
                    let open_client = member.id.clone();
                    let member_name = member.name.clone();
                    let is_self = member.is_self;
                    let connecting = member.connecting;
                    // Everybody listed here is here: only those who are not to be reached get a dot.
                    let (dot, status_says) = self.app.read_model(cx, |m| {
                        let info = m.core.directory.clients.get(&member.id);
                        (
                            info.and_then(|info| voice_dot(info.presence))
                                .map(map_presence),
                            m.status_tooltip(&member.id),
                        )
                    });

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
                        .bg(if member_selected && keyboard {
                            theme::row_hover()
                        } else {
                            gpui::rgba(0x00000000)
                        })
                        .debug_selector({
                            let selector = format!("member-{}", member.id.as_str());
                            move || selector
                        })
                        .cursor(CursorStyle::PointingHand)
                        .border_1()
                        .border_color(if member_selected && list_focused && keyboard {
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
                                .gap(px(theme::SPACE_2))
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
                                    div()
                                        .id(ElementId::Name(
                                            format!("member-avatar-{}", member.id.as_str()).into(),
                                        ))
                                        .flex_none()
                                        .when_some(
                                            status_says.filter(|_| dot.is_some()),
                                            |el, says| el.pylon_tooltip(says),
                                        )
                                        .child(
                                            Avatar::new(member.name.clone())
                                                .id(gpui::SharedString::from(format!(
                                                    "member-avatar-img-{}",
                                                    member.id.as_str()
                                                )))
                                                .image(avatar_img)
                                                .size(AvatarSize::Xs)
                                                .presence(dot),
                                        ),
                                )
                                .child(self.named(
                                    &member.id,
                                    member.name.clone(),
                                    if connecting {
                                        theme::text_3()
                                    } else {
                                        theme::text_2()
                                    },
                                    groups_shown,
                                    window,
                                    cx,
                                )),
                        )
                        .when(member.streaming, |el| {
                            // One mark for both, and with a camera on it is the camera.
                            let (kind, mark) = if cameras.contains(&member.id) {
                                ("camera", Icon::Video)
                            } else {
                                ("screen", Icon::ScreenShare)
                            };
                            let drawn = format!("member-{kind}-{}", member.id.as_str());
                            #[allow(unused_mut)]
                            let mut badge = div()
                                .id(ElementId::Name(
                                    format!("member-stream-{}", stream_client.as_str()).into(),
                                ))
                                .debug_selector(move || drawn)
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
                                    s.hover(|h| h.bg(theme::faded(theme::primary(), 0.14)))
                                        .pylon_tooltip("Watch stream")
                                })
                                .child(icon(
                                    mark,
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
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                this.selected_key = Some(member_key_click.clone());
                                window.focus(&this.list_focus, cx);
                                let profile =
                                    Action::Tabs(TabAction::OpenProfile(open_client.clone()));
                                let row = Carried::Person(open_client.clone());
                                match ev.click_count {
                                    1 if this.takes_up(row, &member_name, profile, ev, cx) => {}
                                    1 => app_open.act(
                                        Action::Tabs(TabAction::OpenProfile(open_client.clone())),
                                        cx,
                                    ),
                                    2 if !is_self => {
                                        app_open.act(Action::OpenDirect(open_client.clone()), cx);
                                    }
                                    _ => {}
                                }
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            member_menu::set_anchor(MenuAnchor::Point(ev.position), cx);
                            app_menu.act(
                                Action::OpenMenu(OpenMenu::MemberMenu {
                                    client: menu_client.clone(),
                                    channel: Some(menu_channel.clone()),
                                }),
                                cx,
                            );
                        });

                    if let Some(tooltip) = member.connecting_tooltip {
                        row = row.pylon_tooltip(tooltip);
                    }
                    let join = self.motion.person(&ch.id, &member.id, now);
                    let id = format!("member-room-{}-{}", ch.id.as_str(), member.id.as_str());
                    let inner = if join.offset_x != 0.0 {
                        div().child(shifted(
                            div().child(row),
                            point(px(join.offset_x), px(0.0)),
                            1.0,
                        ))
                    } else {
                        div().child(row)
                    };
                    let row = room(
                        inner,
                        ElementId::Name(id.into()),
                        join.share,
                        join.opacity,
                        window,
                        cx,
                    );
                    // The gap before it comes with it.
                    people = people.child(row.mt(px(join.share - 1.0)));
                }
                if ch.collapsed {
                    // Its people are on their way out, and what is under the pointer is not theirs.
                    let over = div().absolute().inset_0().block_mouse_except_scroll();
                    people = people.relative().child(over);
                }
                let people = room(
                    people,
                    ElementId::Name(format!("channel-people-{}", ch.id.as_str()).into()),
                    folding.share,
                    folding.opacity,
                    window,
                    cx,
                );
                group = group.child(people.mt(px(folding.share.min(1.0) - 1.0)));
            }

            if let Some(err) = ch.error {
                group = group.child(
                    div()
                        .debug_selector(|| "channel-error".to_string())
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

            let (mut opacity, stands) = self.motion.channel(&ch.id, now);
            if mark.carried {
                opacity *= 0.4;
            }
            rows.push(
                flip(
                    shifted(group, gpui::Point::default(), opacity),
                    ElementId::Name(format!("channel-place-{}", ch.id.as_str()).into()),
                    self.motion.signal,
                    MAKES_ROOM,
                    Axis::Vertical,
                    Moves::ChannelList,
                )
                .stands(stands),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .when(!link_connected, |el| el.opacity(0.55))
            .children(rows)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_people_tab(
        &self,
        people: Vec<PeopleRow>,
        search_text: String,
        link_connected: bool,
        list_focused: bool,
        keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let has_query = !search_text.is_empty();
        let (banned, filters) = self.app.read_model(cx, |m| {
            let banned: Vec<_> = m.banned_people().into_iter().cloned().collect();
            (banned, !m.admin.people_filter.is_empty())
        });
        let groups_shown = self.shown_of_groups(false, cx);
        if people.is_empty() && banned.is_empty() {
            let empty_msg = if filters {
                "No matching users"
            } else if has_query {
                "No matching people."
            } else {
                "Nobody else is here."
            };
            return div()
                .debug_selector(|| "people-none".to_string())
                .p(px(theme::SPACE_3))
                .text_center()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_muted())
                .child(empty_msg)
                .into_any_element();
        }

        let mut elements = Vec::new();
        let mut last_section: Option<PeopleSection> = None;
        let nobody_else = people.is_empty();
        let (mut online_count, mut offline_count) = (0usize, 0usize);
        for person in &people {
            match person.section {
                PeopleSection::Online => online_count += 1,
                PeopleSection::Offline => offline_count += 1,
                _ => {}
            }
        }

        for (idx, person) in people.into_iter().enumerate() {
            if last_section != Some(person.section) {
                last_section = Some(person.section);
                let (header, count) = match person.section {
                    PeopleSection::InCall => ("In a call", None),
                    PeopleSection::Groups => ("Groups", None),
                    PeopleSection::Online => {
                        ("Online", Some(("people-online-count", online_count)))
                    }
                    PeopleSection::Offline => {
                        ("Offline", Some(("people-offline-count", offline_count)))
                    }
                };
                elements.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_1))
                        .px(px(theme::SPACE_2))
                        .pt(px(if idx == 0 { 2.0 } else { 10.0 }))
                        .pb(px(4.0))
                        .text_size(px(theme::TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_3())
                        .child(header)
                        .when_some(count, |el, (selector, n)| {
                            el.child(
                                div()
                                    .debug_selector(move || selector.to_string())
                                    .font_weight(FontWeight::MEDIUM)
                                    .font_features(theme::tabular_nums())
                                    .text_color(theme::text_muted())
                                    .child(n.to_string()),
                            )
                        })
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
            let shows_buttons = is_hovered || (is_selected && keyboard);
            // Nobody writes to or calls themselves.
            let shows_buttons = shows_buttons && !person.is_self;
            let show_call_btn = shows_buttons && !person.we_are_in_call;
            let (unread, status_says) = self.app.read_model(cx, |m| {
                (
                    person.channel_id.as_ref().is_some_and(|ch| m.is_unread(ch)),
                    person.client_id.as_ref().and_then(|c| m.status_tooltip(c)),
                )
            });

            let avatar_img = person
                .client_id
                .as_ref()
                .and_then(|cid| self.app.avatar_for_client(cid, cx));
            let presence = person
                .client_id
                .as_ref()
                .map(|_| map_presence(person.presence));
            let grouped = person.client_id.as_ref().filter(|client| {
                self.app
                    .read_model(cx, |m| !m.groups_held(client).is_empty())
            });
            let grouped = grouped.map(|client| {
                let name = person.name.clone();
                let color = theme::text_2();
                self.named(client, name, color, groups_shown, window, cx)
            });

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
            let app_message = self.app.clone();
            let message_to = (person.channel_id.clone(), person.client_id.clone());
            let message_tip = format!("Message {}", person.name);

            let row = div()
                .id(("person-row", idx))
                .relative()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_1))
                .px(px(theme::SPACE_2))
                .py(px(5.0))
                .rounded(px(theme::RADIUS_MD))
                .bg(if is_selected && keyboard {
                    theme::row_hover()
                } else {
                    gpui::rgba(0x00000000)
                })
                .debug_selector({
                    let subject = person.client_id.as_ref().or(person.channel_id.as_ref());
                    let selector = format!("person-{}", subject.map_or("", |id| id.as_str()));
                    move || selector
                })
                .border_1()
                .border_color(if is_selected && list_focused && keyboard {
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
                            div()
                                .id(("person-avatar", idx))
                                .flex_none()
                                .when_some(status_says, |el, says| el.pylon_tooltip(says))
                                .child(
                                    Avatar::new(person.name.clone())
                                        .id(("person-avatar-img", idx))
                                        .image(avatar_img)
                                        .size(AvatarSize::Xs)
                                        .presence(presence),
                                ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(match grouped {
                                    Some(named) => div().flex().child(named),
                                    None => div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(theme::TEXT_BASE))
                                        .text_color(theme::text_2())
                                        .child(emoji_text(person.name.clone())),
                                })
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
                        .when(unread, |el| {
                            el.child(
                                div()
                                    .debug_selector(|| "person-unread".to_string())
                                    .child(Badge::dot(BadgePlace::Sidebar)),
                            )
                        })
                        .when(person.in_call, |el| {
                            el.child(icon(Icon::PhoneFilled, px(14.0), theme::success()))
                        })
                        .when(shows_buttons, |el| {
                            el.child(
                                div()
                                    .id(("person-message-btn", idx))
                                    .debug_selector(|| "person-message".to_string())
                                    .group("person-message")
                                    .p(px(2.0))
                                    .rounded(px(theme::RADIUS_MD))
                                    .pylon_tooltip(message_tip)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        cx.stop_propagation();
                                        open_direct(&app_message, &message_to, link_connected, cx);
                                    })
                                    .child(
                                        Icon::MessageCircleFilled
                                            .render(px(16.0), theme::text_muted())
                                            .group_hover("person-message", |s| {
                                                s.text_color(theme::primary())
                                            }),
                                    ),
                            )
                        })
                        .when(show_call_btn, |el| {
                            el.child(
                                div()
                                    .id(("person-call-btn", idx))
                                    .debug_selector(|| "person-call".to_string())
                                    // No higher than the picture, or the row would grow with it.
                                    .size(px(theme::MEMBER_AVATAR_SIZE))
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
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        this.selected_key = Some(row_key_click.clone());
                        window.focus(&this.list_focus, cx);
                        match (ev.click_count, &client_id) {
                            (1, Some(client)) => app_sel
                                .act(Action::Tabs(TabAction::OpenProfile(client.clone())), cx),
                            // A group has no profile: its chat comes with the first click.
                            (1, None) | (2, Some(_)) => {
                                let to = (dm_channel.clone(), client_id.clone());
                                open_direct(&app_sel, &to, link_connected, cx);
                            }
                            _ => {}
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
        let banned = self.render_banned(banned, nobody_else, list_focused, keyboard, window, cx);
        elements.extend(banned);

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .when(!link_connected, |el| el.opacity(0.55))
            .children(elements)
            .into_any_element()
    }

    /// The box that narrows the people, above their list and not scrolled with it.
    fn render_search(&self, search_text: &str, cx: &App) -> gpui::AnyElement {
        let search_input_clear = self.search_input.clone();
        let app_clear = self.app.clone();
        let has_query = !search_text.is_empty();

        let bar = div()
            .debug_selector(|| "people-search".to_string())
            .w_full()
            .px(px(theme::SPACE_2))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon(Icon::Search, px(15.0), theme::text_3()))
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
            });
        div()
            .px(px(6.0))
            .pb(px(theme::SPACE_2))
            .child(self.with_filter_button(bar.into_any_element(), cx))
            .into_any_element()
    }
}

/// Opens the chat with somebody or with a group: the one there is, or one that is made for it.
fn open_direct(
    app: &ViewApp,
    (channel, client): &(Option<ChannelId>, Option<ClientId>),
    link_connected: bool,
    cx: &mut App,
) {
    match (channel, client) {
        (Some(channel), _) => app.act(Action::SelectDm(channel.clone()), cx),
        (None, Some(client)) if link_connected => app.act(Action::OpenDirect(client.clone()), cx),
        _ => {}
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
            cameras,
            people,
            search_text,
            link_connected,
            sidebar_width,
            srv_open,
            on_right,
        ) = self.app.read_model(cx, |m| {
            (
                m.server_title(),
                m.ui.sidebar_tab,
                m.channel_rows(now),
                m.all_tiles()
                    .into_iter()
                    .filter(|tile| tile.source == VideoSource::Camera)
                    .map(|tile| tile.client)
                    .collect::<BTreeSet<_>>(),
                m.people_rows(),
                m.ui.people_search.clone(),
                m.is_link_connected(),
                m.core
                    .settings
                    .interface
                    .sidebar_width
                    .clamp(theme::SIDEBAR_MIN_WIDTH, theme::SIDEBAR_MAX_WIDTH),
                matches!(m.ui.open_menu, Some(OpenMenu::ServerMenu)),
                m.core.settings.chat.sidebar_side == SidebarSide::Right,
            )
        });

        // Keep server ContextMenu closed if model closed it (e.g. via Escape).
        if !srv_open && self.server_menu.read(cx).is_open() {
            self.server_menu
                .update(cx, |m, cx| m.dismiss(false, window, cx));
        }

        let list_focused = self.list_focus.is_focused(window);
        // The row chosen with the arrow keys is marked only while the keys are what is used.
        let keyboard = window.last_input_was_keyboard();
        let search = (tab == SidebarTab::People).then(|| self.render_search(&search_text, cx));
        let filter = self.render_filter(window, cx);
        let add_channel = self.render_add_channel(cx);
        // In front of other people nothing of the channels moves, and nothing is caught up on later.
        let shown = tab == SidebarTab::Channels;
        let allowed = Allowed {
            channels: shown && moves(Moves::ChannelList, cx),
            joins: shown && moves(Moves::UserJoin, cx),
        };
        let frame = cx.background_executor().now();
        if self.motion.take(&channels, allowed, frame) {
            window.request_animation_frame();
        }
        let list = match tab {
            SidebarTab::Channels => self.render_channels_tab(
                channels,
                &cameras,
                link_connected,
                (list_focused, keyboard),
                window,
                cx,
            ),
            SidebarTab::People => self.render_people_tab(
                people,
                search_text,
                link_connected,
                list_focused,
                keyboard,
                window,
                cx,
            ),
        };

        let app_tab = self.app.clone();
        let app_traffic = self.app.clone();
        let srv_btn_bounds_write = self.server_menu_btn_bounds.clone();
        let entity = cx.entity();
        let dragging = self.dragging_divider;
        // Which way the pointer goes to make the rail wider.
        let outward = if on_right { -1.0 } else { 1.0 };

        let divider_drag_capture = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if let Some((start_x, start_w, _)) = dragging {
                    let move_entity = entity.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            let dx = (f32::from(ev.position.x) - start_x) * outward;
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
                                    let final_w = (sw + (f32::from(ev.position.x) - sx) * outward)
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
                div().px(px(6.0)).pt(px(2.0)).pb(px(10.0)).child(
                    div()
                        .id("sidebar-server")
                        .debug_selector(|| "sidebar-server".to_string())
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(theme::RADIUS_XL))
                        .bg(theme::ground(theme::Ground::Server))
                        .border_1()
                        .border_color(theme::hairline())
                        .hover(|s| {
                            s.bg(theme::ground(theme::Ground::ServerLit))
                                .border_color(theme::border_light())
                        })
                        .cursor(CursorStyle::PointingHand)
                        .pylon_tooltip(format!("Connected to {server_name}"))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            app_traffic.act(Action::Tabs(TabAction::OpenTraffic), cx);
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.toggle_server_menu(Some(ev.position), window, cx);
                            }),
                        )
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(9.0))
                        .child(status_dot(link_connected))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(px(theme::TEXT_MD))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(emoji_text(server_name)),
                        )
                        .child(
                            div()
                                .id("sidebar-server-menu-btn")
                                .debug_selector(|| "sidebar-server-menu".to_string())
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
                                        this.toggle_server_menu(None, window, cx);
                                    }),
                                ),
                        ),
                ),
            )
            .child(
                div()
                    .px(px(6.0))
                    .pb(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(div().flex_1().min_w_0().child(even_tabs(
                        &[
                            ("tab-channels", "Channels", SidebarTab::Channels),
                            ("tab-people", "People", SidebarTab::People),
                        ],
                        Some(tab),
                        move |tab, _, cx| app_tab.act(Action::SelectSidebarTab(tab), cx),
                    )))
                    .children(add_channel),
            )
            .children(search)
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
                            .px(px(6.0))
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
                    .map(|el| {
                        if on_right {
                            el.left(px(-4.0))
                        } else {
                            el.right(px(-4.0))
                        }
                    })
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
            .child(self.render_drag(cx))
            .children(filter)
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

        // Open server menu and activate "Disconnect" -> opens confirmation dialog while in a call.
        cx.update(|window, cx| {
            let sidebar = harness.read(cx).sidebar.clone();
            sidebar.update(cx, |s, cx| s.toggle_server_menu(None, window, cx));
        });
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::ServerMenu)
        )));

        cx.simulate_keystrokes("down enter");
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
    fn channel_double_click_joins_and_member_right_click_opens_menu(cx: &mut gpui::TestAppContext) {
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

        // Single click shows the chat of Games without joining.
        cx.simulate_click(games_center, Modifiers::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| {
            s.commands.is_empty()
                && matches!(s.actions.last(), Some(Action::Tabs(TabAction::OpenChat(ch))) if ch == &games)
        }));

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

        // Right-clicking our own row opens our own menu.
        cx.simulate_mouse_down(self_center, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| matches!(
            s.model.ui.open_menu,
            Some(OpenMenu::MemberMenu { ref client, .. }) if client == &me
        )));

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

    use crate::views::test_window::{
        ANA, DM_MIA, GAMES, GENERAL, GROUP, ME, MIA, TestWindow, chat, client_of, connected, id_of,
        join, open, watch,
    };
    use pylon_client_state::chat::layout::Content;

    #[gpui::test]
    fn a_click_on_a_channel_shows_its_chat_and_a_double_click_joins_it(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = open(connected(), cx);
        w.click(&format!("channel-{GENERAL}"));
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        assert!(w.model(|m| m.is_channel_lit(&id_of(GENERAL))));
        let general = w.tab_of(&chat(GENERAL));
        // Another channel takes the preview's place.
        w.click(&format!("channel-{GAMES}"));
        assert_eq!(w.fronts(), [chat(GAMES)]);
        assert_eq!(w.tab_of(&chat(GAMES)), general);
        assert!(w.model(|m| !m.in_call()));
        // The people under a channel and direct chats are no channels of the list.
        assert!(!w.shows(&format!("channel-{DM_MIA}")));
    }

    #[gpui::test]
    fn enter_joins_the_chosen_channel_and_the_menu_opens_its_files(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.right_click(&format!("channel-{GAMES}"));
        assert_eq!(
            w.model(|m| m.ui.open_menu.clone()),
            Some(OpenMenu::Channel(id_of(GAMES)))
        );
        w.keys("enter");
        assert_eq!(w.fronts(), [Content::Files(id_of(GAMES))]);
        assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
    }

    #[gpui::test]
    fn people_open_as_profiles_by_a_click_and_as_chats_by_a_double_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = open(connected(), cx);
        w.click("tab-people");
        w.click(&format!("person-{MIA}"));
        assert_eq!(w.fronts(), [Content::Profile(client_of(MIA))]);
        w.double_click(&format!("person-{MIA}"));
        assert_eq!(w.fronts(), [chat(DM_MIA)]);
        // A group has no profile: one click shows its chat.
        w.click(&format!("person-{GROUP}"));
        assert_eq!(w.fronts(), [chat(GROUP)]);
        // The message icon of the row pointed at.
        let row = w.at(&format!("person-{MIA}"));
        w.cx.simulate_mouse_move(row, None, Modifiers::default());
        w.cx.run_until_parked();
        w.click("person-message");
        assert_eq!(w.fronts(), [chat(DM_MIA)]);
    }

    #[gpui::test]
    fn nothing_among_the_people_moves_while_the_pointer_rests_on_a_row(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut w = open(connected(), cx);
        w.click("tab-people");
        let rows = [GROUP, ME, MIA, ANA, 4].map(|who| format!("person-{who}"));
        let away = point(px(700.0), px(400.0));
        w.cx.simulate_mouse_move(away, None, Modifiers::default());
        w.cx.run_until_parked();
        let places = |w: &mut TestWindow| rows.clone().map(|row| w.bounds(&row).unwrap());
        let at_rest = places(&mut w);
        for row in &rows {
            let at = w.at(row);
            w.cx.simulate_mouse_move(at, None, Modifiers::default());
            w.cx.run_until_parked();
            let own = *row == format!("person-{ME}");
            assert_eq!(w.shows("person-message"), !own, "{row}");
            assert_eq!(w.shows("person-call"), !own, "{row}");
            assert_eq!(places(&mut w), at_rest, "{row}");
        }
    }

    #[gpui::test]
    fn our_own_row_among_the_people_opens_our_profile_and_no_chat(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.click("tab-people");
        let own = format!("person-{ME}");
        w.double_click(&own);
        assert_eq!(w.fronts(), [Content::Profile(client_of(ME))]);
        w.click(&format!("person-{MIA}"));
        w.keys("up");
        w.keys("enter");
        assert_eq!(w.fronts(), [Content::Profile(client_of(ME))]);
        w.right_click(&own);
        assert!(w.shows("status-dnd") && !w.shows("member-menu-dm"));
    }

    #[gpui::test]
    fn a_member_row_opens_profile_chat_and_menu_and_our_own_no_chat(cx: &mut gpui::TestAppContext) {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[]);
        let mut directory = (*model.core.directory).clone();
        let mut voice = directory.voice[&client_of(ME)].clone();
        voice.muted = true;
        directory.voice.insert(client_of(MIA), voice);
        let _ = model.event(
            pylon_call_api::ClientEvent::Directory(std::sync::Arc::new(directory)),
            Instant::now(),
        );
        let mut w = open(model, cx);
        w.click(&format!("member-{MIA}"));
        assert_eq!(w.fronts(), [Content::Profile(client_of(MIA))]);
        w.double_click(&format!("member-{MIA}"));
        assert_eq!(w.fronts(), [chat(DM_MIA)]);
        w.double_click(&format!("member-{ME}"));
        assert_eq!(w.fronts(), [Content::Profile(client_of(ME))]);
        w.right_click(&format!("member-{ME}"));
        assert!(w.shows("status-dnd"));
        assert!(!w.shows("member-menu-dm"));
        let _ = ANA;
    }

    #[gpui::test]
    fn the_servers_name_opens_its_traffic_and_its_menu_too(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        let tab = w.tab_of(&chat(GENERAL));
        w.tab(TabAction::Pin(tab));
        w.click("sidebar-server");
        assert_eq!(w.fronts(), [Content::ServerTraffic]);
        w.click(&format!("channel-{GENERAL}"));
        w.right_click("sidebar-server");
        assert_eq!(
            w.model(|m| m.ui.open_menu.clone()),
            Some(OpenMenu::ServerMenu)
        );
        w.keys("enter");
        assert_eq!(w.fronts(), [Content::ServerTraffic]);
    }

    #[gpui::test]
    fn unread_channels_have_a_dot_and_a_mention_the_red_pill(cx: &mut gpui::TestAppContext) {
        use pylon_chat_api::{ChatEvent, Message, MessageKind};
        let message = |id: u64, channel: u64, mentions: Vec<ClientId>| Message {
            id: id.into(),
            channel_id: channel.into(),
            author_id: MIA.into(),
            kind: MessageKind::Default,
            content: "hello".into(),
            timestamp_ms: 1_700_000_000_000,
            edited_timestamp_ms: None,
            mentions,
            mention_everyone: false,
            attachments: Vec::new(),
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
        let now = Instant::now();
        for arrives in [
            message(9001, GENERAL, Vec::new()),
            message(9002, GAMES, vec![client_of(ME)]),
            message(9003, DM_MIA, Vec::new()),
        ] {
            let _ = model.chat_event(1, ChatEvent::MessageCreated(arrives), now);
        }
        let mut w = open(model, cx);
        assert!(w.shows(&format!("channel-unread-{GENERAL}")));
        assert!(!w.shows(&format!("channel-mention-{GENERAL}")));
        assert!(w.shows(&format!("channel-mention-{GAMES}")));
        assert!(!w.shows(&format!("channel-unread-{GAMES}")));
        w.click("tab-people");
        assert!(w.shows("person-unread"));
    }

    #[gpui::test]
    fn somebody_with_a_camera_on_has_the_mark_of_a_camera(cx: &mut gpui::TestAppContext) {
        use pylon_call_api::{ClientEvent, RemoteVideo, TileKey, VideoSource, WatchState};

        let store = cx.new(|_| TestAppStore::new());
        store.update(cx, |store, cx| store.seed_in_call(cx));
        let (_, cx) = cx.add_window_view(|_window, cx| {
            let sidebar = cx.new(|cx| SidebarView::with_view_app(ViewApp::Test(store.clone()), cx));
            SidebarHarness { sidebar }
        });
        let has = |sources: &[VideoSource], cx: &mut gpui::VisualTestContext| {
            let videos = sources
                .iter()
                .map(|&source| RemoteVideo {
                    tile: TileKey {
                        client: ClientId::from(2u64),
                        source,
                    },
                    stream: None,
                    paused: false,
                    watch: WatchState::No,
                    sink: None,
                    codec: None,
                })
                .collect();
            store.update(cx, |store, cx| store.event(ClientEvent::Video(videos), cx));
            cx.run_until_parked();
            (
                cx.debug_bounds("member-camera-2").is_some(),
                cx.debug_bounds("member-screen-2").is_some(),
            )
        };
        assert_eq!(has(&[VideoSource::Screen], cx), (false, true));
        assert_eq!(has(&[VideoSource::Camera], cx), (true, false));
        assert_eq!(
            has(&[VideoSource::Screen, VideoSource::Camera], cx),
            (true, false)
        );
    }

    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    // The count is kept only with debug assertions.
    // The count is kept only with debug assertions.
    #[cfg(debug_assertions)]
    #[gpui::test]
    fn a_channel_name_with_a_keycap_is_drawn_with_its_emoji_apart(cx: &mut gpui::TestAppContext) {
        use crate::views::test_window::{GAMES, connected, open};
        use pylon_call_api::ClientEvent;
        use pylon_ui::emoji_text::emoji_texts_made;

        for (name, apart) in [("Games 3", false), ("Games 3️⃣", true)] {
            let mut model = connected();
            let mut directory = (*model.core.directory).clone();
            let games = directory.channels.iter_mut().find(|c| c.id == GAMES.into());
            games.unwrap().name = name.into();
            let event = ClientEvent::Directory(std::sync::Arc::new(directory));
            let _ = model.event(event, std::time::Instant::now());
            let before = emoji_texts_made();
            let mut w = open(model, cx);
            assert!(w.shows(&format!("channel-{GAMES}")));
            assert_eq!(emoji_texts_made() > before, apart, "{name}");
        }
    }
}
