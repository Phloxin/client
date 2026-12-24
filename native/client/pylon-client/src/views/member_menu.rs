// The menu of a person, opened from their row or their name.
//
// Somebody else's: how loud we hear them while they are in voice (a mute button and a slider of 0
// to 200 % that a double click resets), then their chat, a call, a poke and their profile. Our own:
// the four statuses, our status message, our name and our picture. A line of text is typed in the
// menu itself: Enter sends it, Escape takes the line away and leaves the menu.
//
// Then what `m.person_rights(&client)` allows of the administration. Roles and groups are ticked in a
// list beside the menu, which stays open for several; a kick and a ban ask for a reason in the menu.
// Somebody who is banned and away has nothing but "Unban User".

use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    Anchor, AnyElement, App, Context, CursorStyle, Entity, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, ScrollHandle, Window, anchored, deferred, div,
    point, prelude::*, px,
};
use pylon_call_api::{AudioLevel, ClientId, Presence as ApiPresence};
use pylon_chat_api::{AdminAsk, PresenceKind};
use pylon_client_state::{
    Action, AdminAction, Changed, ChatAction, ClientModel, DebugAction, MeAction, OpenMenu,
    TabAction,
    access::Gag,
    admin::{
        GroupChoice, RoleChoice,
        words::{BAN_LENGTHS, custom_ban_ms},
    },
    chat::desk::status_label,
    profile::clear_after_choices,
};
use pylon_ui::{
    Icon, emoji_text, icon,
    motion::{MENU, Moves, SUBMENU, appears},
    theme,
    widgets::{
        MenuAnchor, PylonTooltipExt, Select, SelectModel, SelectOption, Slider, SliderModel,
        TextInput,
    },
};

use crate::app::ClientApp;
use crate::views::{
    connection::ViewApp,
    parts::{BoundsSlot, measure},
    roles_popup::{choice, choice_color, group_icon, menu_line, nothing, role_icon},
};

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

/// What an item of the menu does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Status(PresenceKind),
    /// Opens the line for the text it sends.
    Write(Line),
    ClearMessage,
    SetAvatar,
    RemoveAvatar,
    Chat,
    Call,
    Profile,
    /// Opens or closes a list beside the menu.
    Pick(Picker),
    KickFromChannel,
    /// Gag them, or let them speak again.
    Gag(bool),
    Unban,
    ResetCode,
    RolesAndGroups,
    ConnectionInfo,
}

impl Item {
    /// Moderation, whose items give way to the reason of a kick or a ban while that is typed.
    fn moderates(self) -> bool {
        matches!(
            self,
            Self::Pick(_)
                | Self::KickFromChannel
                | Self::Gag(_)
                | Self::Write(Line::Kick | Line::Ban)
                | Self::ResetCode
                | Self::RolesAndGroups
        )
    }
}

/// A list beside the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Picker {
    Roles,
    Groups,
}

/// A row of such a list.
enum Pick {
    Role(RoleChoice),
    CreateGroup,
    Group(GroupChoice),
}

fn picks(m: &ClientModel, client: &ClientId, picker: Picker) -> Vec<Pick> {
    match picker {
        Picker::Roles => {
            let roles = m.role_choices(client);
            roles.into_iter().map(Pick::Role).collect()
        }
        Picker::Groups => {
            let groups = m.group_choices(client).into_iter().map(Pick::Group);
            std::iter::once(Pick::CreateGroup).chain(groups).collect()
        }
    }
}

/// A line of text typed inside the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    StatusMessage,
    Name,
    Poke,
    /// The reason of a kick.
    Kick,
    /// The reason of a ban, with how long it lasts.
    Ban,
}

impl Line {
    /// Asks for a reason in the place of what else there is to moderate.
    fn is_reason(self) -> bool {
        matches!(self, Self::Kick | Self::Ban)
    }
}

/// The length that is typed in seconds.
const CUSTOM: &str = "custom";

/// How long the ban that is being written lasts.
struct BanLength {
    chosen: Entity<Select>,
    seconds: Entity<TextInput>,
    /// Why the typed seconds cannot be.
    error: Option<String>,
}

/// One row of the menu.
struct Entry {
    item: Item,
    id: &'static str,
    label: &'static str,
    icon: Icon,
    danger: bool,
    /// The status we have now.
    checked: bool,
    enabled: bool,
    /// Drawn after a line that sets it apart.
    after_line: bool,
}

impl Entry {
    fn new(item: Item, id: &'static str, label: &'static str, icon: Icon) -> Self {
        Self {
            item,
            id,
            label,
            icon,
            danger: false,
            checked: false,
            enabled: true,
            after_line: false,
        }
    }

    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn after_line(mut self) -> Self {
        self.after_line = true;
        self
    }
}

const STATUSES: [(PresenceKind, ApiPresence, &str); 4] = [
    (PresenceKind::Online, ApiPresence::Online, "status-online"),
    (PresenceKind::Away, ApiPresence::Away, "status-away"),
    (
        PresenceKind::DoNotDisturb,
        ApiPresence::DoNotDisturb,
        "status-dnd",
    ),
    (
        PresenceKind::Offline,
        ApiPresence::Offline,
        "status-invisible",
    ),
];

/// The dot a status is drawn with in a menu: a bar cut out of it for Do Not Disturb, a ring for
/// Invisible.
pub(crate) fn status_icon(presence: ApiPresence) -> Icon {
    match presence {
        ApiPresence::Online | ApiPresence::Away => Icon::StatusDot,
        ApiPresence::DoNotDisturb => Icon::StatusDnd,
        ApiPresence::Offline => Icon::StatusInvisible,
    }
}

pub(crate) fn status_color(presence: ApiPresence) -> gpui::Rgba {
    match presence {
        ApiPresence::Online => theme::success(),
        ApiPresence::Away => theme::warning(),
        ApiPresence::DoNotDisturb => theme::danger(),
        ApiPresence::Offline => theme::text_muted(),
    }
}

const ASSIGN_GROUPS: &str = "Assign Server Groups";

/// What our rights offer for somebody else, after a line of its own.
fn moderation(m: &ClientModel, client: &ClientId) -> Vec<Entry> {
    let rights = m.person_rights(client);
    let mut entries = Vec::new();
    let mut offer = |offered: bool, entry: Entry| entries.extend(offered.then_some(entry));
    if rights.banned {
        let unban = Entry::new(
            Item::Unban,
            "member-menu-unban",
            "Unban User",
            Icon::UserCheck,
        );
        offer(rights.unban, unban);
        return entries;
    }
    offer(
        rights.roles,
        Entry::new(
            Item::Pick(Picker::Roles),
            "member-menu-roles",
            "Assign Role",
            Icon::UserShield,
        ),
    );
    offer(
        rights.groups,
        Entry::new(
            Item::Pick(Picker::Groups),
            "member-menu-groups",
            ASSIGN_GROUPS,
            Icon::UsersGroup,
        ),
    );
    offer(
        rights.kick_from_channel,
        Entry::new(
            Item::KickFromChannel,
            "member-menu-kick-from-channel",
            "Kick From Channel",
            Icon::DoorExit,
        )
        .danger(),
    );
    offer(
        rights.kick,
        Entry::new(
            Item::Write(Line::Kick),
            "member-menu-kick",
            "Kick From Server",
            Icon::UserX,
        )
        .danger(),
    );
    if let Some(gag) = rights.gag {
        let (on, label) = match gag {
            Gag::Gag => (true, "Gag"),
            Gag::Ungag => (false, "Ungag"),
        };
        let gag = Entry::new(Item::Gag(on), "member-menu-gag", label, Icon::MoodSilence);
        offer(true, gag.danger());
    }
    offer(
        rights.ban,
        Entry::new(
            Item::Write(Line::Ban),
            "member-menu-ban",
            "Ban User",
            Icon::Ban,
        )
        .danger(),
    );
    offer(
        rights.reset_code,
        Entry::new(
            Item::ResetCode,
            "member-menu-reset-code",
            "Issue password reset code…",
            Icon::Key,
        ),
    );
    offer(
        rights.groups,
        Entry::new(
            Item::RolesAndGroups,
            "member-menu-roles-and-groups",
            "Roles and Groups",
            Icon::Users,
        ),
    );
    if let Some(first) = entries.first_mut() {
        first.after_line = true;
    }
    entries
}

/// What the menu of `client` offers now.
fn entries_for(m: &ClientModel, client: &ClientId) -> Vec<Entry> {
    let linked = m.is_link_connected();
    if m.self_id() != Some(client) {
        let moderation = moderation(m, client);
        if m.person_rights(client).banned {
            return moderation;
        }
        let person = vec![
            Entry::new(
                Item::Chat,
                "member-menu-dm",
                "Direct Message",
                Icon::MessageCircleFilled,
            )
            .enabled(linked)
            .after_line(),
            Entry::new(Item::Call, "member-menu-call", "Call", Icon::PhoneCall).enabled(linked),
            Entry::new(
                Item::Write(Line::Poke),
                "member-menu-poke",
                "Poke",
                Icon::HandFinger,
            )
            .enabled(linked),
            Entry::new(Item::Profile, "member-menu-profile", "Profile", Icon::User),
        ];
        return person.into_iter().chain(moderation).collect();
    }
    let info = m.core.directory.clients.get(client);
    let mut entries: Vec<Entry> = STATUSES
        .iter()
        .map(|&(kind, presence, id)| {
            let label = status_label(presence, true);
            let mut entry = Entry::new(Item::Status(kind), id, label, status_icon(presence));
            entry.checked = info.is_some_and(|info| info.presence == presence);
            entry
        })
        .collect();
    entries[0].after_line = true;
    let message = m
        .chat
        .extras
        .get(client)
        .and_then(|extra| extra.status_message.as_deref())
        .is_some_and(|message| !message.is_empty());
    let write = if message {
        "Edit status message"
    } else {
        "Set status message"
    };
    entries.push(Entry::new(
        Item::Write(Line::StatusMessage),
        "member-menu-message",
        write,
        Icon::Message2,
    ));
    if message {
        entries.push(
            Entry::new(
                Item::ClearMessage,
                "member-menu-clear-message",
                "Clear status message",
                Icon::X,
            )
            .danger(),
        );
    }
    entries.push(
        Entry::new(
            Item::Write(Line::Name),
            "member-menu-name",
            "Set display name",
            Icon::Pencil,
        )
        .after_line(),
    );
    entries.push(Entry::new(
        Item::SetAvatar,
        "member-menu-set-avatar",
        "Set avatar",
        Icon::PhotoUp,
    ));
    if info.is_some_and(|info| info.avatar.is_some()) {
        entries.push(
            Entry::new(
                Item::RemoveAvatar,
                "member-menu-remove-avatar",
                "Remove avatar",
                Icon::PhotoX,
            )
            .danger(),
        );
    }
    // Groups give no rights, so that we may be in any of them ourselves.
    if m.person_rights(client).groups {
        entries.push(Entry::new(
            Item::Pick(Picker::Groups),
            "member-menu-groups",
            ASSIGN_GROUPS,
            Icon::UsersGroup,
        ));
    }
    entries.push(Entry::new(
        Item::ConnectionInfo,
        "member-menu-connection-info",
        "Connection Info",
        Icon::Activity,
    ));
    entries
}

/// The name over the menu. Somebody who is banned and away is known by the list of bans alone.
fn title_of<'a>(m: &'a ClientModel, client: &ClientId) -> &'a str {
    let away = !m.core.directory.clients.contains_key(client);
    let mut bans = m.admin.bans.value.iter().flatten().filter(|_| away);
    let banned = bans.find(|ban| &ban.client == client);
    banned.map_or_else(|| m.name_of(client), |ban| ban.name.as_str())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX))
}

pub struct MemberMenuView {
    app: ViewApp,
    focus_handle: FocusHandle,
    volume_slider: Entity<Slider>,
    active_client: Option<ClientId>,
    last_nonzero_gain: f32,
    highlighted: Option<Item>,
    /// The line being typed, with its text.
    line: Option<(Line, Entity<TextInput>)>,
    ban: Option<BanLength>,
    /// The list beside the menu, and its row that the arrow keys are on.
    picker: Option<Picker>,
    picked: Option<usize>,
    picker_scroll: ScrollHandle,
    /// Where the rows are that open the lists.
    picker_rows: [BoundsSlot; 2],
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
            let ticks = Changed::ROSTER | Changed::ADMIN | Changed::SIDEBAR | Changed::FILES;
            if changed.intersects(Changed::OVERLAY)
                || is_open != this.was_open
                || is_open && changed.intersects(ticks)
            {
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
            highlighted: None,
            line: None,
            ban: None,
            picker: None,
            picked: None,
            picker_scroll: ScrollHandle::new(),
            picker_rows: Default::default(),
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

    fn choose(
        &mut self,
        client: &ClientId,
        item: Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.app.read_model(cx, |m| entries_for(m, client));
        if !entries
            .iter()
            .any(|entry| entry.item == item && entry.enabled)
        {
            return;
        }
        match item {
            Item::Write(line) => {
                self.open_line(client, line, window, cx);
                return;
            }
            Item::Pick(picker) => {
                self.show_picker((self.picker != Some(picker)).then_some(picker), cx);
                return;
            }
            _ => {}
        }
        self.app.act(Action::CloseMenu, cx);
        let ask = |ask| Action::Admin(AdminAction::Ask(ask));
        match item {
            Item::Status(status) => self.app.act(Action::Me(MeAction::SetStatus(status)), cx),
            Item::ClearMessage => self.app.act(Action::Me(MeAction::ClearStatusMessage), cx),
            Item::SetAvatar => self.app.pick_avatar(cx),
            Item::RemoveAvatar => self.app.act(Action::Me(MeAction::SetAvatar(None)), cx),
            Item::Chat => self.app.act(Action::OpenDirect(client.clone()), cx),
            Item::Call => self.app.act(Action::CallUser(client.clone()), cx),
            Item::Profile => self
                .app
                .act(Action::Tabs(TabAction::OpenProfile(client.clone())), cx),
            Item::KickFromChannel => {
                let out = AdminAsk::Move {
                    client: client.clone(),
                    channel: None,
                };
                self.app.act(ask(out), cx);
            }
            Item::Gag(on) => {
                let client = client.clone();
                self.app.act(ask(AdminAsk::Gag { client, on }), cx);
            }
            Item::Unban => self.app.act(ask(AdminAsk::Unban(client.clone())), cx),
            Item::ResetCode => self.app.act(ask(AdminAsk::ResetCode(client.clone())), cx),
            Item::RolesAndGroups => self.app.act(Action::Admin(AdminAction::OpenRoles), cx),
            Item::ConnectionInfo => {
                let open = DebugAction::OpenConnectionInfo;
                self.app.act(Action::Debug(open), cx);
            }
            Item::Write(_) | Item::Pick(_) => {}
        }
    }

    fn show_picker(&mut self, picker: Option<Picker>, cx: &mut Context<Self>) {
        self.picker = picker;
        self.picked = None;
        self.picker_scroll = ScrollHandle::new();
        cx.notify();
    }

    /// Gives or takes what a row of the list beside the menu is about. The list stays.
    fn pick(&mut self, client: &ClientId, at: usize, cx: &mut Context<Self>) {
        let Some(picker) = self.picker else { return };
        let picks = self.app.read_model(cx, |m| picks(m, client, picker));
        let client = client.clone();
        let action = match picks.into_iter().nth(at) {
            Some(Pick::Role(role)) => AdminAction::Ask(AdminAsk::GiveRole {
                client,
                role: role.id,
                give: !role.held,
            }),
            Some(Pick::Group(choice)) => AdminAction::Ask(AdminAsk::GiveGroup {
                client,
                group: choice.group.id,
                give: !choice.held,
            }),
            Some(Pick::CreateGroup) => AdminAction::OpenRoles,
            None => return,
        };
        self.app.act(Action::Admin(action), cx);
    }

    /// The keys while a list is open beside the menu. `false`: not one of its keys.
    fn on_picker_key(
        &mut self,
        client: &ClientId,
        picker: Picker,
        key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let count = self.app.read_model(cx, |m| picks(m, client, picker).len());
        match (key, self.picked) {
            ("escape" | "left", _) => self.show_picker(None, cx),
            (_, _) if count == 0 => return false,
            ("down" | "up", picked) => {
                let next = match (picked, key == "down") {
                    (Some(at), true) => (at + 1) % count,
                    (Some(at), false) => (at + count - 1) % count,
                    (None, true) => 0,
                    (None, false) => count - 1,
                };
                self.picked = Some(next);
                self.picker_scroll.scroll_to_item(next);
                cx.notify();
            }
            ("enter" | "space" | " ", Some(at)) => self.pick(client, at, cx),
            _ => return false,
        }
        true
    }

    /// How long the ban lasts that is being written, or why that cannot be said.
    fn ban_length(&self, cx: &App) -> Result<u64, String> {
        let Some(ban) = &self.ban else { return Ok(0) };
        let chosen = ban.chosen.read(cx).selected_id().unwrap_or_default();
        if chosen == CUSTOM {
            return custom_ban_ms(ban.seconds.read(cx).text());
        }
        Ok(chosen.parse().unwrap_or_default())
    }

    fn new_ban(cx: &mut Context<Self>) -> BanLength {
        let mut lengths: Vec<_> = BAN_LENGTHS
            .iter()
            .map(|(label, ms)| SelectOption::new(ms.to_string(), *label))
            .collect();
        lengths.push(SelectOption::new(CUSTOM, "Custom…"));
        let first = Some(lengths[0].id.clone());
        let changed = cx.weak_entity();
        let chosen = cx.new(|cx| {
            Select::new(SelectModel::new(lengths, first), cx).on_change(move |id, window, cx| {
                let custom = id == CUSTOM;
                let changed = changed.clone();
                // The list is in the middle of its own key or press.
                window.defer(cx, move |window, cx| {
                    let _ = changed.update(cx, |this, cx| {
                        let Some(ban) = &mut this.ban else { return };
                        ban.error = None;
                        if custom {
                            let focus = ban.seconds.read(cx).focus_handle.clone();
                            window.focus(&focus, cx);
                        }
                        cx.notify();
                    });
                });
            })
        });
        BanLength {
            chosen,
            seconds: Self::line_input("Seconds", String::new(), cx),
            error: None,
        }
    }

    /// A field whose Enter does what the line's button does.
    fn line_input(
        placeholder: &'static str,
        text: String,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let submitted = cx.weak_entity();
        cx.new(|cx| {
            let mut input =
                TextInput::new(cx)
                    .placeholder(placeholder)
                    .on_submit(move |_, window, cx| {
                        let submitted = submitted.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = submitted.update(cx, |this, cx| this.send_line(cx));
                        });
                    });
            input.set_text(text, cx);
            input
        })
    }

    fn open_line(
        &mut self,
        client: &ClientId,
        line: Line,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.app.read_model(cx, |m| match line {
            Line::Poke | Line::Kick | Line::Ban => String::new(),
            Line::Name => m.name_of(client).to_owned(),
            Line::StatusMessage => m
                .chat
                .extras
                .get(client)
                .and_then(|extra| extra.status_message.clone())
                .unwrap_or_default(),
        });
        let placeholder = match line {
            Line::Poke => "Add a message (optional)",
            Line::Name => "Display name",
            Line::StatusMessage => "Status message",
            Line::Kick => "Kick reason (optional)",
            Line::Ban => "Ban reason (optional)",
        };
        let input = Self::line_input(placeholder, text, cx);
        self.ban = (line == Line::Ban).then(|| Self::new_ban(cx));
        if line.is_reason() {
            self.show_picker(None, cx);
        }
        let focus = input.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        self.line = Some((line, input));
        cx.notify();
    }

    fn send_line(&mut self, cx: &mut Context<Self>) {
        let (Some((line, input)), Some(client)) = (&self.line, self.active_client.clone()) else {
            return;
        };
        let text = input.read(cx).text().to_owned();
        let action = match line {
            // A blank name is not sent, and the line stays for another try.
            Line::Name if text.trim().is_empty() => return,
            Line::Name => Action::Me(MeAction::SetName(text)),
            Line::Poke => Action::Chat(ChatAction::Poke { client, note: text }),
            Line::StatusMessage => {
                let expires = self.app.read_model(cx, |m| {
                    m.chat
                        .extras
                        .get(&client)
                        .and_then(|extra| extra.status_expires_at_ms)
                });
                // The menu has no choice of a time: the one the editor would open on.
                let clear_after = clear_after_choices(expires, unix_now_ms())[0].0;
                Action::Me(MeAction::SaveStatusMessage { text, clear_after })
            }
            Line::Kick => Action::Admin(AdminAction::Ask(AdminAsk::Kick {
                client,
                reason: Some(text),
            })),
            Line::Ban => match self.ban_length(cx) {
                Ok(duration_ms) => Action::Admin(AdminAction::Ask(AdminAsk::Ban {
                    client,
                    duration_ms,
                    reason: Some(text),
                })),
                Err(error) => {
                    if let Some(ban) = &mut self.ban {
                        ban.error = Some(error);
                    }
                    cx.notify();
                    return;
                }
            },
        };
        self.line = None;
        self.ban = None;
        self.app.act(Action::CloseMenu, cx);
        self.app.act(action, cx);
    }

    fn move_highlight(&mut self, client: &ClientId, down: bool, cx: &mut Context<Self>) {
        let items: Vec<Item> = self
            .app
            .read_model(cx, |m| entries_for(m, client))
            .into_iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.item)
            .collect();
        if items.is_empty() {
            return;
        }
        let at = items
            .iter()
            .position(|item| Some(*item) == self.highlighted);
        let next = match (at, down) {
            (Some(at), true) => (at + 1) % items.len(),
            (Some(at), false) => (at + items.len() - 1) % items.len(),
            (None, true) => 0,
            (None, false) => items.len() - 1,
        };
        self.highlighted = Some(items[next]);
        cx.notify();
    }

    fn on_key(
        &mut self,
        client: &ClientId,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        // The keys of the line being typed are its own.
        if let (Some(picker), None) = (self.picker, &self.line)
            && self.on_picker_key(client, picker, key, cx)
        {
            cx.stop_propagation();
            return;
        }
        match key {
            "right" if self.line.is_none() => {
                if let Some(Item::Pick(picker)) = self.highlighted {
                    cx.stop_propagation();
                    self.show_picker(Some(picker), cx);
                    self.picked = Some(0);
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.ban = None;
                if self.line.take().is_some() {
                    window.focus(&self.focus_handle, cx);
                    cx.notify();
                } else {
                    self.app.act(Action::CloseMenu, cx);
                }
            }
            _ if self.line.is_some() => {}
            "down" | "up" => {
                cx.stop_propagation();
                self.move_highlight(client, event.keystroke.key == "down", cx);
            }
            "enter" | "space" | " " => {
                cx.stop_propagation();
                // With nothing chosen Enter calls, the menu's quickest use; our own has no such.
                let item = self.highlighted.unwrap_or(Item::Call);
                self.choose(client, item, window, cx);
            }
            _ => {}
        }
    }

    fn render_entry(&self, client: &ClientId, entry: &Entry, cx: &mut Context<Self>) -> AnyElement {
        if let (Item::Write(line), Some((open, input))) = (entry.item, &self.line)
            && *open == line
        {
            let (tip, glyph) = match line {
                Line::Poke => ("Send poke", Icon::HandFinger),
                Line::Name => ("Save display name", Icon::Check),
                Line::StatusMessage => ("Save status message", Icon::Check),
                // These have a button of their own: `render_reason`.
                Line::Kick | Line::Ban => return div().into_any_element(),
            };
            return div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(div().flex_1().min_w_0().child(input.clone()))
                .child(
                    div()
                        .id("member-menu-send")
                        .debug_selector(|| "member-menu-send".to_string())
                        .size(px(28.0))
                        .flex_none()
                        .rounded(px(theme::RADIUS_MD))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(theme::surface()))
                        .cursor(CursorStyle::PointingHand)
                        .pylon_tooltip(tip)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.send_line(cx);
                            }),
                        )
                        .child(icon(glyph, px(16.0), theme::primary())),
                )
                .into_any_element();
        }
        let picker = match entry.item {
            Item::Pick(picker) => Some(picker),
            _ => None,
        };
        let shown = picker.is_some() && picker == self.picker;
        let highlighted = shown || self.highlighted == Some(entry.item) && entry.enabled;
        let color = if !entry.enabled {
            theme::text_muted()
        } else if entry.danger {
            theme::danger()
        } else if highlighted {
            theme::text()
        } else {
            theme::text_2()
        };
        let glyph = match entry.item {
            Item::Status(kind) => {
                let presence = STATUSES
                    .iter()
                    .find(|(of, ..)| *of == kind)
                    .map_or(ApiPresence::Offline, |found| found.1);
                icon(
                    entry.icon,
                    px(theme::MENU_ICON_SIZE),
                    status_color(presence),
                )
            }
            _ => icon(entry.icon, px(theme::MENU_ICON_SIZE), color),
        };
        let (id, item, client) = (entry.id, entry.item, client.clone());
        let enabled = entry.enabled;
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .relative()
            .w_full()
            .px(px(6.0))
            .py(px(6.0))
            .rounded(px(theme::RADIUS_MD))
            .when_some(picker, |el, picker| {
                el.child(measure(&self.picker_rows[picker as usize]))
            })
            .when(highlighted, |el| {
                el.bg(if entry.danger {
                    theme::danger_tint()
                } else {
                    theme::surface()
                })
            })
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .cursor(if enabled {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            })
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered && enabled {
                    this.highlighted = Some(item);
                } else if this.highlighted == Some(item) {
                    this.highlighted = None;
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.choose(&client, item, window, cx);
                }),
            )
            .child(glyph)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme::MENU_TEXT_SIZE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .child(entry.label),
            )
            .when(entry.checked, |el| {
                el.child(icon(
                    Icon::Check,
                    px(theme::MENU_ICON_SIZE),
                    theme::primary(),
                ))
            })
            .when(picker.is_some(), |el| {
                el.child(icon(Icon::ChevronRight, px(14.0), theme::text_2()))
            })
            .into_any_element()
    }

    /// The reason of a kick or a ban, how long the ban lasts, and the button that does it.
    fn render_reason(&self, line: Line, cx: &mut Context<Self>) -> AnyElement {
        let Some((_, reason)) = &self.line else {
            return div().into_any_element();
        };
        let (label, glyph) = if line == Line::Ban {
            ("Confirm Ban", Icon::Ban)
        } else {
            ("Confirm Kick", Icon::UserX)
        };
        let named = |name: &'static str, field: AnyElement| {
            div()
                .debug_selector(move || name.to_owned())
                .w_full()
                .child(field)
        };
        div()
            .debug_selector(|| "member-menu-reason".to_owned())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(reason.clone())
            .when_some(self.ban.as_ref(), |el, ban| {
                let custom = ban.chosen.read(cx).selected_id() == Some(CUSTOM);
                el.child(named(
                    "member-menu-ban-length",
                    ban.chosen.clone().into_any_element(),
                ))
                .when(custom, |el| {
                    el.child(named(
                        "member-menu-ban-seconds",
                        ban.seconds.clone().into_any_element(),
                    ))
                })
                .children(ban.error.clone().map(|error| {
                    div()
                        .debug_selector(|| "member-menu-ban-error".to_owned())
                        .px(px(4.0))
                        .text_size(px(theme::TEXT_XS))
                        .text_color(theme::danger())
                        .child(error)
                }))
            })
            .child(
                div()
                    .id("member-menu-confirm")
                    .debug_selector(|| "member-menu-confirm".to_owned())
                    .w_full()
                    .px(px(6.0))
                    .py(px(6.0))
                    .rounded(px(theme::RADIUS_MD))
                    .hover(|s| s.bg(theme::danger_tint()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(theme::SPACE_2))
                    .text_size(px(theme::MENU_TEXT_SIZE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::danger())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            // The field keeps the keyboard, for another try.
                            window.prevent_default();
                            cx.stop_propagation();
                            this.send_line(cx);
                        }),
                    )
                    .child(icon(glyph, px(theme::MENU_ICON_SIZE), theme::danger()))
                    .child(label),
            )
            .into_any_element()
    }

    /// The list beside the menu.
    fn render_picker(
        &self,
        client: &ClientId,
        picker: Picker,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let picks = self.app.read_model(cx, |m| picks(m, client, picker));
        let view = cx.entity_id();
        let mut rows = Vec::with_capacity(picks.len());
        for (at, pick) in picks.into_iter().enumerate() {
            let lit = self.picked == Some(at);
            let (this, of) = (cx.weak_entity(), client.clone());
            let press = move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.pick(&of, at, cx));
            };
            let color = choice_color(lit);
            rows.push(match pick {
                Pick::Role(role) => choice(
                    format!("pick-role-{}", role.id),
                    role.held,
                    role.asking,
                    lit,
                    role_icon(&role.name, theme::MENU_ICON_SIZE, color),
                    &role.name,
                    press,
                ),
                Pick::CreateGroup => menu_line("pick-create-group".into(), lit, press)
                    .child(icon(Icon::Plus, px(theme::MENU_ICON_SIZE), color))
                    .child("Create Group"),
                Pick::Group(GroupChoice {
                    group,
                    held,
                    asking,
                }) => {
                    let side = theme::MENU_ICON_SIZE;
                    let glyph = group_icon(&self.app, view, &group, side, color, window, cx);
                    let id = format!("pick-group-{}", group.id);
                    choice(id, held, asking, lit, Some(glyph), &group.name, press)
                }
            });
        }
        let panel = div()
            .id("member-menu-picker")
            .debug_selector(|| "member-menu-picker".to_owned())
            .min_w(px(190.0))
            .max_w(px(theme::MENU_WIDTH))
            .max_h(px(240.0))
            .overflow_y_scroll()
            .track_scroll(&self.picker_scroll)
            .p(px(4.0))
            .rounded(px(theme::MENU_RADIUS))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border_light())
            .shadow(theme::floating_shadows())
            .occlude()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .when(rows.is_empty(), |el| el.child(nothing("No roles")))
            .children(rows);
        let appearing = ("member-picker-appears", picker as usize);
        let panel = appears(panel, appearing, SUBMENU, Moves::Overlays);
        anchored()
            .anchor(Anchor::TopLeft)
            .attach(self.picker_rows[picker as usize].get(), Anchor::TopRight)
            .offset(point(px(theme::MENU_PADDING + 4.0), px(0.0)))
            .snap_to_window_with_margin(px(8.0))
            .child(panel)
            .into_any_element()
    }

    /// The mute button, the slider and its number.
    fn render_volume(&self, client: &ClientId, cx: &mut Context<Self>) -> AnyElement {
        let pct = self.volume_slider.read(cx).value().round() as i32;
        let muted = pct == 0;
        let client = client.clone();
        #[allow(unused_mut)]
        let mut slider = div().relative().flex_1().child(self.volume_slider.clone());
        #[cfg(test)]
        {
            let slot = self.slider_bounds.clone();
            slider = slider.child(
                gpui::canvas(move |b, _, _| slot.set(b), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            );
        }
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
                    .pylon_tooltip(if muted {
                        "Unmute for me"
                    } else {
                        "Mute for me"
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.toggle_mute(client.clone(), cx);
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
            .child(slider)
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
            )
            .into_any_element()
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
            let host = m.server_host().unwrap_or("");
            let peer_audio = m.core.settings.peer_audio(host, client.as_str());
            let in_voice = channel.is_some() && m.self_id() != Some(client);
            let entries = entries_for(m, client);
            Some((
                client.clone(),
                title_of(m, client).to_owned(),
                in_voice,
                peer_audio,
                entries,
            ))
        });

        let Some((client, name, in_voice, peer_audio, entries)) = menu_data else {
            self.was_open = false;
            self.active_client = None;
            self.highlighted = None;
            self.line = None;
            self.ban = None;
            self.picker = None;
            return div().into_any_element();
        };

        let switched_subject = !self.was_open || self.active_client.as_ref() != Some(&client);
        if switched_subject {
            self.was_open = true;
            self.active_client = Some(client.clone());
            self.highlighted = None;
            self.line = None;
            self.ban = None;
            self.show_picker(None, cx);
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

        // With the right goes what it had open.
        let offered = |item: Item| entries.iter().any(|entry| entry.item == item);
        if self
            .picker
            .is_some_and(|picker| !offered(Item::Pick(picker)))
        {
            self.picker = None;
        }
        let mut reason = self.line.as_ref().map(|(line, _)| *line);
        reason = reason.filter(|line| line.is_reason());
        if reason.is_some_and(|line| !offered(Item::Write(line))) {
            (self.line, self.ban, reason) = (None, None, None);
            window.focus(&self.focus_handle, cx);
        }

        let app_close_bg = self.app.clone();
        let app_close_bg_r = self.app.clone();
        let line = || div().w_full().h(px(1.0)).my(px(4.0)).bg(theme::hairline());

        let client_for_key = client.clone();
        let mut panel = div()
            .id("member-menu-panel")
            .debug_selector(|| "member-menu".to_string())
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
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                this.on_key(&client_for_key, ev, window, cx);
            }))
            .child(
                div()
                    .w_full()
                    .px(px(4.0))
                    .pt(px(2.0))
                    .pb(px(4.0))
                    .truncate()
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(emoji_text(name)),
            );
        if in_voice {
            panel = panel.child(line()).child(self.render_volume(&client, cx));
        }
        for entry in &entries {
            if reason.is_some() && entry.item.moderates() {
                continue;
            }
            if entry.after_line {
                panel = panel.child(line());
            }
            panel = panel.child(self.render_entry(&client, entry, cx));
        }
        if let Some(reason) = reason {
            panel = panel.child(line()).child(self.render_reason(reason, cx));
        }
        let picker = self
            .picker
            .map(|picker| self.render_picker(&client, picker, window, cx));

        let panel = appears(panel, "member-menu-appears", MENU, Moves::Overlays);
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
            .child(anchored_menu)
            .children(picker);

        // The list of a `Select` is drawn at 20, and would lie under the menu it is in.
        let priority = if self.ban.is_some() { 19 } else { 30 };
        deferred(backdrop)
            .with_priority(priority)
            .into_any_element()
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

    use crate::views::test_window::{ANA, ME, MIA, client_of, connected, open};
    use pylon_chat_api::{ChatCommand, ChatEvent, ProfileExtra};
    use pylon_client_state::chat::layout::Content;

    fn menu_of(client: u64) -> Action {
        Action::OpenMenu(OpenMenu::MemberMenu {
            client: client.into(),
            channel: None,
        })
    }

    /// A store connected to the chat too, with the menu of `client` open in a window.
    fn stored(
        client: u64,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<TestAppStore>, &mut gpui::VisualTestContext) {
        let store = cx.new(|_| {
            let mut store = TestAppStore::new();
            store.model = connected();
            store
        });
        cx.update(|cx| {
            store.update(cx, |s, cx| s.act(menu_of(client), cx));
            set_anchor(MenuAnchor::Point(point(px(20.0), px(20.0))), cx);
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            let _ = pylon_ui::init(cx);
            MemberMenuView::with_view_app(ViewApp::Test(store.clone()), cx)
        });
        cx.run_until_parked();
        (store, cx)
    }

    fn click(selector: &'static str, cx: &mut gpui::VisualTestContext) {
        let at = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
    }

    /// The commands for the chat core so far.
    fn asked(store: &Entity<TestAppStore>, cx: &gpui::VisualTestContext) -> Vec<ChatCommand> {
        store.read_with(cx, |s, _| {
            s.outcomes
                .iter()
                .flat_map(|outcome| outcome.chat.iter().map(|(_, command)| command.clone()))
                .collect()
        })
    }

    #[gpui::test]
    fn our_own_menu_draws_do_not_disturb_with_a_bar_and_invisible_as_a_ring(
        cx: &mut gpui::TestAppContext,
    ) {
        let (store, cx) = stored(ME, cx);
        let drawn: Vec<Icon> = store.read_with(cx, |s, _| {
            entries_for(&s.model, &ME.into())
                .iter()
                .filter(|entry| matches!(entry.item, Item::Status(_)))
                .map(|entry| entry.icon)
                .collect()
        });
        let expected = [
            Icon::StatusDot,
            Icon::StatusDot,
            Icon::StatusDnd,
            Icon::StatusInvisible,
        ];
        assert_eq!(drawn, expected);
    }

    #[gpui::test]
    fn a_status_is_chosen_from_our_own_menu(cx: &mut gpui::TestAppContext) {
        let (store, cx) = stored(ME, cx);
        assert!(cx.debug_bounds("member-menu-call").is_none());
        click("status-dnd", cx);
        assert!(asked(&store, cx).iter().any(|command| matches!(
            command,
            ChatCommand::SetPresence {
                status: Some(PresenceKind::DoNotDisturb),
                status_message: None,
                ..
            }
        )));
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));
    }

    #[gpui::test]
    fn our_own_menu_opens_the_connection_info(cx: &mut gpui::TestAppContext) {
        let (store, cx) = stored(ME, cx);
        click("member-menu-connection-info", cx);
        store.read_with(cx, |s, _| {
            assert!(s.model.ui.open_menu.is_none());
            let layout = &s.model.chat.layout;
            let front = layout.active_pane().and_then(|pane| layout.front_tab(pane));
            let shown = front.map(|tab| tab.content.clone());
            let info = pylon_client_state::chat::layout::Content::ConnectionInfo;
            assert_eq!(shown, Some(info));
        });
    }

    #[gpui::test]
    fn a_line_in_the_menu_is_sent_by_enter_and_taken_back_by_escape(cx: &mut gpui::TestAppContext) {
        let (store, cx) = stored(ME, cx);
        click("member-menu-message", cx);
        cx.simulate_input("gone fishing");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            store.read_with(cx, |s, _| s.model.ui.open_menu.is_some()),
            "the menu stays"
        );
        assert!(asked(&store, cx).is_empty());

        click("member-menu-message", cx);
        cx.simulate_input("back at nine");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(asked(&store, cx).iter().any(|command| matches!(
            command,
            ChatCommand::SetPresence { status: None, status_message: Some(Some(text)), .. }
                if text == "back at nine"
        )));
        assert!(store.read_with(cx, |s, _| s.model.ui.open_menu.is_none()));
    }

    #[gpui::test]
    fn our_name_starts_from_the_one_we_have_and_is_never_sent_blank(cx: &mut gpui::TestAppContext) {
        let (store, cx) = stored(ME, cx);
        click("member-menu-name", cx);
        cx.simulate_keystrokes("ctrl-a backspace enter");
        cx.run_until_parked();
        assert!(asked(&store, cx).is_empty());
        cx.simulate_input("Chris N");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(asked(&store, cx).iter().any(|command| matches!(
            command,
            ChatCommand::PatchSelf { nickname: Some(name), .. } if name == "Chris N"
        )));
    }

    #[gpui::test]
    fn our_picture_is_asked_for_and_a_message_is_cleared(cx: &mut gpui::TestAppContext) {
        let (store, cx) = stored(ME, cx);
        assert!(cx.debug_bounds("member-menu-remove-avatar").is_none());
        assert!(cx.debug_bounds("member-menu-clear-message").is_none());
        click("member-menu-set-avatar", cx);
        assert!(store.read_with(cx, |s, _| s.asked_for_avatar));

        cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                let extra = ProfileExtra {
                    status_message: Some("busy".into()),
                    ..ProfileExtra::default()
                };
                let changed = ChatEvent::ExtraChanged {
                    client: client_of(ME),
                    extra,
                };
                let _ = s.model.chat_event(1, changed, std::time::Instant::now());
                s.act(menu_of(ME), cx);
            });
        });
        cx.run_until_parked();
        click("member-menu-clear-message", cx);
        assert!(asked(&store, cx).iter().any(|command| matches!(
            command,
            ChatCommand::SetPresence {
                status_message: Some(None),
                ..
            }
        )));
    }

    #[gpui::test]
    fn somebody_is_poked_with_a_note_and_messaged(cx: &mut gpui::TestAppContext) {
        let (store, cx) = stored(ANA, cx);
        assert!(cx.debug_bounds("status-dnd").is_none());
        click("member-menu-poke", cx);
        cx.simulate_input("lunch?");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.actions.iter().any(|action| matches!(
            action,
            Action::Chat(ChatAction::Poke { client, note }) if client == &client_of(ANA) && note == "lunch?"
        ))));
        cx.update(|_, cx| store.update(cx, |s, cx| s.act(menu_of(ANA), cx)));
        cx.run_until_parked();
        click("member-menu-dm", cx);
        assert!(store.read_with(cx, |s, _| {
            s.actions
                .iter()
                .any(|action| matches!(action, Action::OpenDirect(id) if id == &client_of(ANA)))
        }));
    }

    #[gpui::test]
    fn the_menu_opens_a_profile_in_the_window(cx: &mut gpui::TestAppContext) {
        let mut w = open(connected(), cx);
        w.act(menu_of(MIA));
        w.click("member-menu-profile");
        assert_eq!(w.fronts(), [Content::Profile(client_of(MIA))]);
        assert_eq!(w.model(|m| m.ui.open_menu.clone()), None);
    }
}
