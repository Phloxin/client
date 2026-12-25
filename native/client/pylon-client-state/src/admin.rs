//! The server's administration and its roster: roles, groups, bans, invites and the settings of
//! channels.
//!
//! The server decides what we may do. What a view offers goes by [`crate::access`]; a request it
//! refuses all the same says so in a toast.

pub mod channel;
pub mod words;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pylon_call_api::Cue;
use pylon_chat_api::{
    AdminAnswer, AdminAsk, Ban, ChannelAdmin, ChannelEdit, ChannelId, ChatCommand, ChatEvent,
    ClientId, EVERYONE, Group, GroupId, Invite, OverwriteKind, Permissions, RegistrationMode,
    RequestError, Role, RoleId, Secret, Snowflake, Tags,
};

use crate::action::OpenMenu;
use crate::call::{ConfirmAction, PeopleRow};
use crate::chat::desk::{channel_popup_keys, format_reset_code, invite_link};
use crate::chat::layout::Content;
use crate::chat_events::status_of;
use crate::{Changed, ClientModel};

pub use channel::{
    CHANNEL_RIGHTS, ChannelDetails, ChannelDialog, ChannelEditor, ChannelField, DeleteText,
    OverwriteEditor, OverwriteTarget, RightRow, RightState,
};

/// How long after a change of ours to a channel the news of a change is taken for its echo. Moving
/// one channel changes the places of others too.
const OWN_EDIT: Duration = Duration::from_secs(2);

/// What the views ask of the administration.
#[derive(Debug, Clone)]
pub enum AdminAction {
    /// A request that has no dialog of its own. One that is on its way already is not sent again.
    Ask(AdminAsk),

    /// "Roles and Groups", on its groups.
    OpenRoles,
    ShowRoles(RolesTab),
    CloseRoles,
    /// "Add Channel", under a channel or with `None` at the end.
    OpenAddChannel {
        after: Option<ChannelId>,
    },
    /// "Create" in that dialog, with what is typed in it. It stays open with the reason when that
    /// cannot be.
    CreateChannel {
        name: String,
        user_limit: String,
    },
    /// "Delete Channel": the question.
    AskDeleteChannel(ChannelId),
    /// It was answered with yes.
    DeleteChannel,
    /// Closes either dialog about a channel.
    CloseDialog,
    /// Picks a role or a group in the filter of the people, or drops it.
    ToggleFilter(Tag),
    ClearFilter,
    CloseResetCode,

    // Channel Details.
    /// Opens the editor of a setting. One that is open already keeps what is typed in it.
    OpenEditor {
        channel: ChannelId,
        field: ChannelField,
    },
    TypeEditor {
        channel: ChannelId,
        field: ChannelField,
        text: String,
    },
    /// Enter in it. It closes once the server took the change, and at once when there is none.
    SaveEditor {
        channel: ChannelId,
        field: ChannelField,
    },
    /// Escape in it. Not while it is saving.
    CloseEditor {
        channel: ChannelId,
        field: ChannelField,
    },
    /// Opens the editor of a channel's overwrite, also of one there is none of yet.
    EditOverwrite {
        channel: ChannelId,
        kind: OverwriteKind,
        id: Snowflake,
    },
    SetRight {
        right: Permissions,
        state: RightState,
    },
    SaveOverwrite,
    CloseOverwrite,

    /// An invite with a label, a length and a number of uses as they are typed.
    CreateInvite {
        label: String,
        expires_in_ms: u64,
        max_uses: String,
    },
}

/// The tabs of "Roles and Groups".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RolesTab {
    Roles,
    Groups,
}

/// Something people are picked by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tag {
    Role(RoleId),
    Group(GroupId),
}

/// Something a page shows once the server has told it. What was told stays while it is asked for
/// again, and when that fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded<T> {
    pub value: Option<T>,
    pub loading: bool,
    /// Why the last request failed.
    pub error: Option<String>,
}

impl<T> Default for Loaded<T> {
    fn default() -> Self {
        Self {
            value: None,
            loading: false,
            error: None,
        }
    }
}

impl<T> Loaded<T> {
    fn take(&mut self, answer: Result<T, String>) {
        self.loading = false;
        match answer {
            Ok(value) => {
                self.value = Some(value);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }
}

/// What the summary of the server says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSummary {
    pub name: String,
    pub version: String,
    /// "2d 3h 14m", as it was when the page came to the front.
    pub uptime: String,
}

/// A code that sets a new password, shown once.
#[derive(Debug, Clone)]
pub struct ResetCode {
    pub client: ClientId,
    pub name: String,
    /// Groups of four with dashes between them, as it is shown and copied.
    pub code: Secret,
    pub expires_at_ms: u64,
}

/// A role in the picker of somebody's roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleChoice {
    pub id: RoleId,
    pub name: String,
    pub held: bool,
    /// It is being given or taken.
    pub asking: bool,
}

/// A group in the picker of somebody's groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChoice {
    pub group: Group,
    pub held: bool,
    pub asking: bool,
}

/// The picture a role gets by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleMark {
    Owner,
    Admin,
    Mod,
}

/// The picture of a role, by a word in its name. Most have none.
pub fn role_mark(name: &str) -> Option<RoleMark> {
    let name = name.to_lowercase();
    let marks = [
        ("owner", RoleMark::Owner),
        ("admin", RoleMark::Admin),
        ("mod", RoleMark::Mod),
    ];
    let mark = marks.into_iter().find(|(word, _)| name.contains(word));
    mark.map(|(_, mark)| mark)
}

/// A row of the list of bans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BanRow {
    pub client: ClientId,
    pub name: String,
    pub avatar: Option<String>,
    /// "Permanent · spam", "Until Dec 23, 2026, 2:14 PM"
    pub line: String,
    /// "Unban" was pressed and is not answered yet.
    pub lifting: bool,
}

/// What an invite is worth now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteStatus {
    Active,
    Revoked,
    Expired,
    UsedUp,
}

impl InviteStatus {
    pub fn of(invite: &Invite, now_ms: u64) -> Self {
        if invite.revoked {
            Self::Revoked
        } else if invite.expires_at_ms <= now_ms {
            Self::Expired
        } else if invite.max_uses.is_some_and(|max| invite.uses >= max) {
            Self::UsedUp
        } else {
            Self::Active
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Revoked => "Revoked",
            Self::Expired => "Expired",
            Self::UsedUp => "Used up",
        }
    }
}

/// A row of the list of invites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteRow {
    pub id: Snowflake,
    pub code: String,
    pub label: Option<String>,
    pub status: InviteStatus,
    /// "Active · 0/1 uses · expires Dec 23, 2:14 PM · by Mia"
    pub line: String,
    /// It is being revoked.
    pub revoking: bool,
}

/// A request on its way.
#[derive(Debug, Clone)]
struct Pending {
    /// Without the bytes of a picture.
    ask: AdminAsk,
    /// What is said when the server took it, with the names as they were.
    done: Option<String>,
    /// The editor that is saving.
    editor: Option<(ChannelId, ChannelField)>,
    /// It takes somebody out of the call we are in.
    from_our_call: bool,
}

/// What is asked for when it comes to the front.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Page {
    /// Whoever may lift bans has the banned among the people, whatever is in front.
    Banned,
    Bans,
    Registration,
    Invites,
    Facts,
}

impl Page {
    fn ask(self) -> AdminAsk {
        match self {
            Self::Banned | Self::Bans => AdminAsk::Bans,
            Self::Registration => AdminAsk::Settings,
            Self::Invites => AdminAsk::Invites,
            Self::Facts => AdminAsk::ServerFacts,
        }
    }
}

/// The roster and the administration of the server we are on.
#[derive(Debug, Clone, Default)]
pub struct Admin {
    /// Every role in the server's order, everybody's among them. Empty: not here yet.
    pub roles: Vec<Role>,
    pub groups: Vec<Group>,
    /// Who has which roles and groups. Somebody who is missing has none.
    pub tags: BTreeMap<ClientId, Tags>,
    /// What channels' administrators set. A channel that is missing has nothing set.
    pub channels: BTreeMap<ChannelId, ChannelAdmin>,

    pub bans: Loaded<Vec<Ban>>,
    pub registration: Loaded<RegistrationMode>,
    /// The newest first.
    pub invites: Loaded<Vec<Invite>>,
    pub summary: Loaded<ServerSummary>,
    pub reset_code: Option<ResetCode>,
    pub channel_dialog: Option<ChannelDialog>,
    /// "Roles and Groups" is open on this tab.
    pub roles_popup: Option<RolesTab>,
    pub people_filter: BTreeSet<Tag>,
    pub overwrite_editor: Option<OverwriteEditor>,
    editors: BTreeMap<(ChannelId, ChannelField), ChannelEditor>,

    pending: BTreeMap<u64, Pending>,
    /// Lists that changed while they were on their way, and are to be asked for once more.
    again: Vec<Page>,
    /// The time the invites were listed, by which they count as expired.
    invites_at_ms: u64,
    /// Changes of our own roles and groups that we asked for, whose news says nothing new.
    own_tags: BTreeSet<(Tag, bool)>,
    own_edit_at: Option<Instant>,
    /// Something of the roster changed since the rights were last looked at.
    moved: bool,
    /// The channels of the directory that we may not see.
    pub(crate) hidden: BTreeSet<ChannelId>,
    /// Our rights in each chat on screen, as last looked at.
    seen: BTreeMap<ChannelId, Permissions>,
    /// The restored tabs were looked at once with our rights known.
    pruned: bool,
    fronts: BTreeSet<Page>,
}

fn held(tags: Option<&Tags>) -> impl Iterator<Item = (Tag, Option<&str>)> {
    let roles = tags.into_iter().flat_map(|tags| &tags.roles);
    let groups = tags.into_iter().flat_map(|tags| &tags.groups);
    roles
        .map(|role| (Tag::Role(role.clone()), None))
        .chain(groups.map(|group| {
            let name = Some(group.name.as_str());
            (Tag::Group(group.id.clone()), name)
        }))
}

/// A request without the bytes of its picture, to be kept while it is on its way.
fn without_picture(ask: &AdminAsk) -> AdminAsk {
    match ask {
        AdminAsk::CreateGroup { name, icon } => AdminAsk::CreateGroup {
            name: name.clone(),
            icon: icon.as_ref().map(|_| String::new()),
        },
        AdminAsk::EditChannel {
            channel,
            edit: ChannelEdit::Icon(Some(_)),
        } => AdminAsk::EditChannel {
            channel: channel.clone(),
            edit: ChannelEdit::Icon(Some(String::new())),
        },
        other => other.clone(),
    }
}

impl ClientModel {
    // ── What the views read ────────────────────────────────────────────────

    /// The roles without the one everybody has, which no list and no picker shows.
    pub fn named_roles(&self) -> impl Iterator<Item = &Role> {
        let roles = self.admin.roles.iter();
        roles.filter(|role| role.id.as_str() != EVERYONE)
    }

    /// The roles somebody was given, in the server's order.
    pub fn roles_held(&self, client: &ClientId) -> Vec<&Role> {
        let tags = self.admin.tags.get(client);
        self.named_roles()
            .filter(|role| tags.is_some_and(|tags| tags.roles.contains(&role.id)))
            .collect()
    }

    /// The groups somebody is in: the tags and pictures of their row.
    pub fn groups_held(&self, client: &ClientId) -> &[Group] {
        self.admin.tags.get(client).map_or(&[], |tags| &tags.groups)
    }

    /// The picker of somebody's roles: those we may give and take.
    pub fn role_choices(&self, client: &ClientId) -> Vec<RoleChoice> {
        let offered = self.roles_to_give(client);
        let tags = self.admin.tags.get(client);
        self.named_roles()
            .filter(|role| offered.contains(&role.id))
            .map(|role| RoleChoice {
                id: role.id.clone(),
                name: role.name.clone(),
                held: tags.is_some_and(|tags| tags.roles.contains(&role.id)),
                asking: self.is_asking(|ask| {
                    matches!(ask, AdminAsk::GiveRole { client: c, role: r, .. }
                        if c == client && r == &role.id)
                }),
            })
            .collect()
    }

    /// The picker of somebody's groups: every group there is.
    pub fn group_choices(&self, client: &ClientId) -> Vec<GroupChoice> {
        let held = self.groups_held(client);
        let groups = self.admin.groups.iter();
        groups
            .map(|group| GroupChoice {
                group: group.clone(),
                held: held.iter().any(|h| h.id == group.id),
                asking: self.is_asking(|ask| {
                    matches!(ask, AdminAsk::GiveGroup { client: c, group: g, .. }
                        if c == client && g == &group.id)
                }),
            })
            .collect()
    }

    /// Whether somebody has a role or a group that is picked in the filter, or none is picked.
    pub fn passes_filter(&self, client: &ClientId) -> bool {
        let filter = &self.admin.people_filter;
        filter.is_empty() || held(self.admin.tags.get(client)).any(|(tag, _)| filter.contains(&tag))
    }

    /// The people as the filter leaves them. Group chats have no roles, so a filter hides them.
    pub(crate) fn filter_people(&self, mut rows: Vec<PeopleRow>) -> Vec<PeopleRow> {
        if !self.admin.people_filter.is_empty() {
            rows.retain(|row| {
                row.client_id
                    .as_ref()
                    .is_some_and(|c| self.passes_filter(c))
            });
        }
        rows
    }

    /// The banned who are away, by name, as the search and the filter leave them: they are listed
    /// among the people for whoever may lift their bans.
    pub fn banned_people(&self) -> Vec<&Ban> {
        if !self.can_see_bans() {
            return Vec::new();
        }
        let query = self.ui.people_search.trim().to_lowercase();
        let mut banned: Vec<&Ban> = self
            .held_bans()
            .iter()
            .filter(|ban| !self.core.directory.clients.contains_key(&ban.client))
            .filter(|ban| ban.name.to_lowercase().contains(&query))
            .filter(|ban| self.passes_filter(&ban.client))
            .collect();
        banned.sort_by_cached_key(|ban| (ban.name.to_lowercase(), ban.client.clone()));
        banned
    }

    fn held_bans(&self) -> &[Ban] {
        self.admin.bans.value.as_deref().unwrap_or_default()
    }

    pub(crate) fn is_banned(&self, client: &ClientId) -> bool {
        self.held_bans().iter().any(|ban| &ban.client == client)
    }

    /// The rows of the list of bans whose name or reason contains what is searched for.
    pub fn ban_rows(&self, query: &str) -> Vec<BanRow> {
        let query = query.trim().to_lowercase();
        let found = |text: &str| text.to_lowercase().contains(&query);
        self.held_bans()
            .iter()
            .filter(|ban| found(&ban.name) || ban.reason.as_deref().is_some_and(found))
            .map(|ban| {
                let mut line = match ban.expires_at_ms {
                    Some(until) => format!("Until {}", self.long_date_time(until)),
                    None => "Permanent".to_owned(),
                };
                if let Some(reason) = ban.reason.as_deref().filter(|reason| !reason.is_empty()) {
                    line += &format!(" · {reason}");
                }
                BanRow {
                    client: ban.client.clone(),
                    name: ban.name.clone(),
                    avatar: ban.avatar.clone(),
                    line,
                    lifting: self
                        .is_asking(|ask| matches!(ask, AdminAsk::Unban(c) if c == &ban.client)),
                }
            })
            .collect()
    }

    /// "Dec 23, 2026, 2:14 PM"
    fn long_date_time(&self, at_ms: u64) -> String {
        let at = i64::try_from(at_ms).ok();
        let at = at.and_then(|ms| Timestamp::from_millisecond(ms).ok());
        at.map(|at| {
            let day = self.host.zone.to_datetime(at).strftime("%b %-d, %Y");
            format!("{day}, {}", self.clock_text(at_ms))
        })
        .unwrap_or_default()
    }

    /// The rows of the list of invites.
    pub fn invite_rows(&self) -> Vec<InviteRow> {
        let invites = self.admin.invites.value.iter().flatten();
        invites
            .map(|invite| {
                let status = InviteStatus::of(invite, self.admin.invites_at_ms);
                let max = invite.max_uses.map(|max| max.to_string());
                let maker = invite.created_by.as_ref();
                InviteRow {
                    id: invite.id.clone(),
                    code: invite.code.clone(),
                    label: invite.label.clone().filter(|label| !label.is_empty()),
                    status,
                    line: format!(
                        "{} · {}/{} uses · expires {} · by {}",
                        status.label(),
                        invite.uses,
                        max.as_deref().unwrap_or("∞"),
                        self.short_date_time(invite.expires_at_ms),
                        maker.map_or("Unknown", |client| self.name_of(client)),
                    ),
                    revoking: self.is_asking(
                        |ask| matches!(ask, AdminAsk::RevokeInvite(i) if i == &invite.id),
                    ),
                }
            })
            .collect()
    }

    /// The link that carries an invite, with the server's address as it is saved. `None` while not
    /// connected.
    pub fn link_of_invite(&self, code: &str) -> Option<String> {
        let saved = self.chat.bookmarks.connected().map(|b| b.host.as_str());
        let host = saved.or(self.server_host())?;
        Some(invite_link(host, code))
    }

    /// Whether the registration is being changed or an invite made: the buttons of the server's
    /// settings are held.
    pub fn server_settings_busy(&self) -> bool {
        self.is_asking(|ask| {
            matches!(
                ask,
                AdminAsk::SetRegistration(_) | AdminAsk::CreateInvite { .. }
            )
        })
    }

    /// "Give this code to Mia. It works once, until 2:14 PM, and is not shown again."
    pub fn reset_code_line(&self) -> Option<String> {
        let code = self.admin.reset_code.as_ref()?;
        Some(format!(
            "Give this code to {}. It works once, until {}, and is not shown again.",
            code.name,
            self.clock_text(code.expires_at_ms)
        ))
    }

    /// Whether a request like this is on its way.
    pub fn is_asking(&self, like: impl Fn(&AdminAsk) -> bool) -> bool {
        let mut pending = self.admin.pending.values();
        pending.any(|pending| like(&pending.ask))
    }

    /// Whether a dialog of the administration is open.
    pub(crate) fn has_admin_dialog(&self) -> bool {
        let admin = &self.admin;
        admin.reset_code.is_some() || admin.channel_dialog.is_some() || admin.roles_popup.is_some()
    }

    /// Closes the topmost dialog of the administration.
    pub(crate) fn close_admin_dialog(&mut self) {
        let admin = &mut self.admin;
        if admin.reset_code.take().is_none() && admin.channel_dialog.take().is_none() {
            admin.roles_popup = None;
        }
        self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
    }

    // ── What the views ask ─────────────────────────────────────────────────

    pub(crate) fn act_on_admin(&mut self, action: AdminAction, now: Instant) {
        match action {
            AdminAction::Ask(ask) => {
                self.ask_admin(ask, None, now);
            }
            AdminAction::OpenRoles => self.open_over(|admin| {
                admin.roles_popup = Some(RolesTab::Groups);
            }),
            AdminAction::ShowRoles(tab) => {
                if let Some(shown) = &mut self.admin.roles_popup {
                    *shown = tab;
                    self.chat.mark(Changed::ADMIN);
                }
            }
            AdminAction::CloseRoles => {
                if self.admin.roles_popup.take().is_some() {
                    self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
                }
            }
            AdminAction::OpenAddChannel { after } => {
                if self.can_manage_channels() {
                    self.open_over(|admin| {
                        admin.channel_dialog = Some(ChannelDialog::Add { after, error: None });
                    });
                }
            }
            AdminAction::CreateChannel { name, user_limit } => {
                self.create_channel(&name, &user_limit, now);
            }
            AdminAction::AskDeleteChannel(channel) => {
                if self.can_edit_channel(&channel) {
                    self.open_over(|admin| {
                        admin.channel_dialog = Some(ChannelDialog::Delete(channel));
                    });
                }
            }
            AdminAction::DeleteChannel => {
                if let Some(ChannelDialog::Delete(channel)) = self.admin.channel_dialog.clone() {
                    self.admin.channel_dialog = None;
                    self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
                    self.ask_admin(AdminAsk::DeleteChannel(channel), None, now);
                }
            }
            AdminAction::CloseDialog => {
                if self.admin.channel_dialog.take().is_some() {
                    self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
                }
            }
            AdminAction::ToggleFilter(tag) => {
                let filter = &mut self.admin.people_filter;
                if !filter.remove(&tag) {
                    filter.insert(tag);
                }
                self.chat.mark(Changed::ADMIN | Changed::SIDEBAR);
            }
            AdminAction::ClearFilter => {
                if !self.admin.people_filter.is_empty() {
                    self.admin.people_filter.clear();
                    self.chat.mark(Changed::ADMIN | Changed::SIDEBAR);
                }
            }
            AdminAction::CloseResetCode => {
                if self.admin.reset_code.take().is_some() {
                    self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
                }
            }

            AdminAction::OpenEditor { channel, field } => self.open_editor(channel, field),
            AdminAction::TypeEditor {
                channel,
                field,
                text,
            } => self.type_editor(channel, field, text),
            AdminAction::SaveEditor { channel, field } => self.save_editor(channel, field, now),
            AdminAction::CloseEditor { channel, field } => self.close_editor(channel, field),
            AdminAction::EditOverwrite { channel, kind, id } => {
                self.edit_overwrite(channel, kind, id);
            }
            AdminAction::SetRight { right, state } => self.set_right(right, state),
            AdminAction::SaveOverwrite => self.save_overwrite(now),
            AdminAction::CloseOverwrite => {
                if self.admin.overwrite_editor.take().is_some() {
                    self.chat.mark(Changed::ADMIN);
                }
            }

            AdminAction::CreateInvite {
                label,
                expires_in_ms,
                max_uses,
            } => match words::typed_uses(&max_uses) {
                Ok(max_uses) => {
                    let ask = AdminAsk::CreateInvite {
                        label: Some(label),
                        expires_in_ms,
                        max_uses,
                    };
                    self.ask_admin(ask, None, now);
                }
                Err(error) => {
                    self.say_error(format!("Failed to create invite: {error}"), None, now);
                }
            },
        }
    }

    /// Opens a dialog in the place of the menu it was chosen from.
    fn open_over(&mut self, open: impl FnOnce(&mut Admin)) {
        self.ui.open_menu = None;
        open(&mut self.admin);
        self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
    }

    /// Asks the server, once what is asked was checked. `false`: it was not sent.
    fn ask_admin(
        &mut self,
        mut ask: AdminAsk,
        editor: Option<(ChannelId, ChannelField)>,
        now: Instant,
    ) -> bool {
        if self.is_pointless(&ask) {
            return false;
        }
        if let Err(reason) = words::check(&mut ask, self.chat.limits.as_ref()) {
            let text = format!("{}: {reason}", words::failure(&ask));
            self.say_error(text, None, now);
            return false;
        }
        let kept = without_picture(&ask);
        if self.is_asking(|out| *out == kept) {
            return false;
        }
        let from_our_call = matches!(&ask, AdminAsk::Move { client, channel: None }
        if self.active_channel().is_some_and(|ours| {
            self.core.directory.voice.get(client).is_some_and(|v| &v.channel == ours)
        }));
        let pending = Pending {
            done: self.success(&ask),
            ask: kept,
            editor,
            from_our_call,
        };
        let req_id = self.chat.request();
        if !self.chat.send(ChatCommand::Admin {
            req_id,
            ask: ask.clone(),
        }) {
            return false;
        }
        match &ask {
            AdminAsk::EditChannel { .. }
            | AdminAsk::SetOverwrite { .. }
            | AdminAsk::RemoveOverwrite { .. }
            | AdminAsk::CreateChannel { .. }
            | AdminAsk::DeleteChannel(_) => self.admin.own_edit_at = Some(now),
            _ => {}
        }
        if let Some(own) = self.own_tag(&ask) {
            self.admin.own_tags.insert(own);
        }
        if let Some(loads) = self.loading_of(&ask) {
            *loads = true;
        }
        self.admin.pending.insert(req_id, pending);
        self.chat.mark(Changed::ADMIN);
        true
    }

    /// Whether asking for this would change nothing, or cannot be meant.
    fn is_pointless(&self, ask: &AdminAsk) -> bool {
        match ask {
            AdminAsk::Kick { client, .. } | AdminAsk::Ban { client, .. } => {
                self.self_id() == Some(client)
            }
            AdminAsk::Move { client, channel } => {
                let voice = self.core.directory.voice.get(client);
                voice.map(|voice| &voice.channel) == channel.as_ref()
            }
            AdminAsk::SetRegistration(mode) => {
                self.server_settings_busy() || self.admin.registration.value == Some(*mode)
            }
            AdminAsk::CreateInvite { .. } => self.server_settings_busy(),
            _ => false,
        }
    }

    /// A role or group of our own that is asked for.
    fn own_tag(&self, ask: &AdminAsk) -> Option<(Tag, bool)> {
        let (client, tag, give) = match ask {
            AdminAsk::GiveRole { client, role, give } => (client, Tag::Role(role.clone()), *give),
            AdminAsk::GiveGroup {
                client,
                group,
                give,
            } => (client, Tag::Group(group.clone()), *give),
            _ => return None,
        };
        (self.self_id() == Some(client)).then_some((tag, give))
    }

    /// Where it is noted that something is being loaded.
    fn loading_of(&mut self, ask: &AdminAsk) -> Option<&mut bool> {
        let admin = &mut self.admin;
        Some(match ask {
            AdminAsk::Bans => &mut admin.bans.loading,
            AdminAsk::Settings => &mut admin.registration.loading,
            AdminAsk::Invites => &mut admin.invites.loading,
            AdminAsk::ServerFacts => &mut admin.summary.loading,
            _ => return None,
        })
    }

    /// What is said once the server took it, with the names as they are now.
    fn success(&self, ask: &AdminAsk) -> Option<String> {
        let name = |client: &ClientId| {
            let info = self.core.directory.clients.get(client);
            info.map(|c| c.name.as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("user")
        };
        Some(match ask {
            AdminAsk::GiveRole { client, role, give } => {
                let mut roles = self.admin.roles.iter();
                let role = roles.find(|r| &r.id == role).map(|r| r.name.as_str());
                let role = role.unwrap_or("role");
                if *give {
                    format!("Assigned \"{role}\" to {}", name(client))
                } else {
                    format!("Revoked \"{role}\" from {}", name(client))
                }
            }
            AdminAsk::GiveGroup {
                client,
                group,
                give,
            } => {
                let mut groups = self.admin.groups.iter();
                let group = groups.find(|g| &g.id == group).map(|g| g.name.as_str());
                let group = group.unwrap_or("group");
                if *give {
                    format!("Assigned \"{group}\" to {}", name(client))
                } else {
                    format!("Removed \"{group}\" from {}", name(client))
                }
            }
            AdminAsk::CreateGroup { name, .. } => format!("Created group \"{name}\""),
            AdminAsk::SetRegistration(RegistrationMode::Invite) => {
                "Registration is now invite only".to_owned()
            }
            AdminAsk::SetRegistration(RegistrationMode::Open) => "Registration is open".to_owned(),
            ask => words::channel_changed(ask)?.to_owned(),
        })
    }

    // ── What the server says ───────────────────────────────────────────────

    /// A session begins: nothing is known of the server before it says so.
    pub(crate) fn clear_admin(&mut self) {
        self.admin = Admin::default();
    }

    /// The server's snapshot came: the roles and the groups are asked for beside it, and every page
    /// in front asks anew.
    pub(crate) fn ask_roster(&mut self, now: Instant) {
        self.admin.fronts.clear();
        self.ask_admin(AdminAsk::Roles, None, now);
        self.ask_admin(AdminAsk::Groups, None, now);
    }

    /// The answers to what was asked of the administration, and every change of the roster.
    pub(crate) fn on_admin_event(&mut self, event: ChatEvent, now: Instant) {
        match event {
            ChatEvent::AdminDone { req_id, result } => {
                if let Some(pending) = self.admin.pending.remove(&req_id) {
                    self.chat.mark(Changed::ADMIN);
                    self.on_admin_done(pending, result, now);
                }
            }
            ChatEvent::RosterReady { tags, channels } => {
                self.admin.own_tags.clear();
                let something = |tags: &BTreeMap<ClientId, Tags>| -> Vec<(ClientId, Tags)> {
                    let held = tags.iter().filter(|(_, tags)| **tags != Tags::default());
                    held.map(|(client, tags)| (client.clone(), tags.clone()))
                        .collect()
                };
                let same_tags = something(&tags) == something(&self.admin.tags);
                let nothing = ChannelAdmin::default();
                let of = |held: &BTreeMap<ChannelId, ChannelAdmin>, id: &ChannelId| {
                    held.get(id).unwrap_or(&nothing).clone()
                };
                let same_channels = channels
                    .keys()
                    .chain(self.admin.channels.keys())
                    .all(|id| of(&channels, id) == of(&self.admin.channels, id));
                self.admin.tags = tags;
                self.admin.channels = channels;
                if !(same_tags && same_channels) {
                    self.roster_moved();
                }
            }
            ChatEvent::TagsChanged { client, tags } => {
                self.tell_own_tags(&client, &tags, now);
                let before = self.admin.tags.insert(client.clone(), tags);
                if before.unwrap_or_default() != self.admin.tags[&client] {
                    self.roster_moved();
                }
            }
            ChatEvent::ChannelAdminChanged { channel, admin } => {
                let before = self.admin.channels.insert(channel.clone(), admin);
                if before.unwrap_or_default() != self.admin.channels[&channel] {
                    self.roster_moved();
                }
            }
            ChatEvent::GroupChanged { group, gone } => self.on_group(group, gone),
            ChatEvent::BanLifted(client) => self.lift_ban(&client),
            _ => {}
        }
    }

    /// Somebody's roles and groups are about to change: when they are ours, and it was not
    /// ourselves, it is said.
    fn tell_own_tags(&mut self, client: &ClientId, next: &Tags, now: Instant) {
        if self.self_id() != Some(client) {
            return;
        }
        let before = self.admin.tags.get(client).cloned().unwrap_or_default();
        let role_name = |id: &RoleId| {
            let mut roles = self.admin.roles.iter();
            let role = roles.find(|role| &role.id == id);
            role.map_or_else(|| "a role".to_owned(), |role| role.name.clone())
        };
        let change = |of: &Tags, not_in: &Tags, given: bool| -> Vec<((Tag, bool), String)> {
            let known: BTreeSet<Tag> = held(Some(not_in)).map(|(tag, _)| tag).collect();
            held(Some(of))
                .filter(|(tag, _)| !known.contains(tag))
                .map(|(tag, group)| {
                    let text = match (&tag, given) {
                        (Tag::Role(id), true) => {
                            format!("You were given the \"{}\" role", role_name(id))
                        }
                        (Tag::Role(id), false) => {
                            format!("Your \"{}\" role was revoked", role_name(id))
                        }
                        (Tag::Group(_), true) => {
                            let group = group.unwrap_or("a group");
                            format!("You were added to the \"{group}\" group")
                        }
                        (Tag::Group(_), false) => {
                            let group = group.unwrap_or("a group");
                            format!("You were removed from the \"{group}\" group")
                        }
                    };
                    ((tag, given), text)
                })
                .collect()
        };
        let mut told = change(next, &before, true);
        told.extend(change(&before, next, false));
        for (what, text) in told {
            if !self.admin.own_tags.remove(&what) {
                self.say(text, now);
            }
        }
    }

    fn roster_moved(&mut self) {
        self.admin.moved = true;
        // The rows of the people carry their groups, and the filter goes by them.
        self.chat.mark(Changed::ROSTER | Changed::SIDEBAR);
    }

    fn on_group(&mut self, group: Group, gone: bool) {
        let admin = &mut self.admin;
        let at = admin.groups.iter().position(|held| held.id == group.id);
        let mut changed = true;
        match (at, gone) {
            (Some(at), true) => drop(admin.groups.remove(at)),
            (Some(at), false) => {
                changed = admin.groups[at] != group;
                admin.groups[at] = group.clone();
            }
            (None, true) => changed = false,
            (None, false) => admin.groups.push(group.clone()),
        }
        for tags in admin.tags.values_mut() {
            if gone {
                let before = tags.groups.len();
                tags.groups.retain(|held| held.id != group.id);
                changed |= tags.groups.len() != before;
            } else if let Some(held) = tags.groups.iter_mut().find(|held| held.id == group.id) {
                changed |= *held != group;
                *held = group.clone();
            }
        }
        if gone {
            changed |= admin.people_filter.remove(&Tag::Group(group.id));
        }
        if changed {
            self.roster_moved();
        }
    }

    fn lift_ban(&mut self, client: &ClientId) {
        // A list on its way may have been written before.
        if self.is_asking(|ask| matches!(ask, AdminAsk::Bans)) {
            self.admin.again.push(Page::Bans);
        }
        if let Some(bans) = &mut self.admin.bans.value {
            let before = bans.len();
            bans.retain(|ban| &ban.client != client);
            if bans.len() != before {
                self.chat.mark(Changed::ADMIN | Changed::SIDEBAR);
            }
        }
    }

    /// Asks for a list that has changed: now, or once more when it is on its way already.
    fn refresh(&mut self, page: Page, now: Instant) {
        if !self.ask_admin(page.ask(), None, now) {
            self.admin.again.push(page);
        }
    }

    /// Somebody was banned: the news does not say for how long.
    pub(crate) fn ban_made(&mut self, now: Instant) {
        if self.can_see_bans() {
            self.refresh(Page::Bans, now);
        }
    }

    /// Whether the news of a change to a channel is that of one of ours.
    pub(crate) fn edits_channels(&self, now: Instant) -> bool {
        self.admin
            .own_edit_at
            .is_some_and(|at| now.saturating_duration_since(at) <= OWN_EDIT)
    }

    fn on_admin_done(
        &mut self,
        pending: Pending,
        result: Result<AdminAnswer, RequestError>,
        now: Instant,
    ) {
        let Pending {
            ask,
            done,
            editor,
            from_our_call,
        } = pending;
        if let Some(loads) = self.loading_of(&ask) {
            *loads = false;
        }
        if let Some(editor) = &editor {
            self.editor_answered(editor, result.is_ok());
        }
        match result {
            Ok(answer) => self.on_admin_taken(&ask, answer, done, from_our_call, now),
            Err(error) => self.on_admin_refused(&ask, &error, now),
        }
        for page in std::mem::take(&mut self.admin.again) {
            if page.ask() == ask {
                self.ask_admin(ask.clone(), None, now);
            } else {
                self.admin.again.push(page);
            }
        }
    }

    fn on_admin_refused(&mut self, ask: &AdminAsk, error: &RequestError, now: Instant) {
        if let Some(own) = self.own_tag(ask) {
            self.admin.own_tags.remove(&own);
        }
        let admin = &mut self.admin;
        match ask {
            // Nothing the user did: what needs them is not offered, and they are asked for again
            // with the next snapshot.
            AdminAsk::Roles | AdminAsk::Groups => return,
            // The pages themselves say it.
            AdminAsk::Bans => return admin.bans.take(Err(error.to_string())),
            AdminAsk::ServerFacts => return admin.summary.take(Err(error.to_string())),
            AdminAsk::Settings => admin.registration.error = Some(error.to_string()),
            AdminAsk::Invites => admin.invites.error = Some(error.to_string()),
            _ => {}
        }
        self.say_error(
            format!("{}: {error}", words::failure(ask)),
            status_of(error),
            now,
        );
    }

    fn on_admin_taken(
        &mut self,
        ask: &AdminAsk,
        answer: AdminAnswer,
        done: Option<String>,
        from_our_call: bool,
        now: Instant,
    ) {
        let server_now = self.server_now(now);
        let cue = match ask {
            AdminAsk::CreateChannel { .. } => Some(Cue::ChannelCreated),
            AdminAsk::DeleteChannel(_) => Some(Cue::ChannelDeleted),
            AdminAsk::EditChannel {
                edit: ChannelEdit::After(_),
                ..
            } => Some(Cue::ChannelMoved),
            AdminAsk::EditChannel { .. }
            | AdminAsk::SetOverwrite { .. }
            | AdminAsk::RemoveOverwrite { .. } => Some(Cue::ChannelEdited),
            AdminAsk::Move { .. } if from_our_call => Some(Cue::SomeoneKickedChannel),
            _ => None,
        };
        if let Some(cue) = cue {
            self.play(cue);
        }
        if let Some(text) = done.filter(|_| cue.is_none_or(|cue| self.banner(cue))) {
            self.say(text, now);
        }

        match answer {
            AdminAnswer::Roles(roles) => {
                if self.admin.roles != roles {
                    self.admin.roles = roles;
                    self.roster_moved();
                }
            }
            AdminAnswer::Groups(groups) => {
                if self.admin.groups != groups {
                    self.admin.groups = groups;
                    self.roster_moved();
                }
            }
            AdminAnswer::Group(group) => self.on_group(group, false),
            AdminAnswer::Bans(bans) => {
                self.admin.bans.take(Ok(bans));
                self.chat.mark(Changed::SIDEBAR);
            }
            AdminAnswer::ResetCode {
                code,
                expires_at_ms,
            } => {
                if let AdminAsk::ResetCode(client) = ask {
                    let known = self.core.directory.clients.get(client);
                    let name = known
                        .map(|c| c.name.clone())
                        .filter(|name| !name.is_empty());
                    self.admin.reset_code = Some(ResetCode {
                        client: client.clone(),
                        name: name.unwrap_or_else(|| "this user".to_owned()),
                        code: Secret::new(format_reset_code(code.expose())),
                        expires_at_ms,
                    });
                    self.chat.mark(Changed::OVERLAY);
                }
            }
            AdminAnswer::ServerFacts(facts) => self.admin.summary.take(Ok(ServerSummary {
                name: facts.name,
                version: facts.version,
                uptime: words::uptime_text(server_now.saturating_sub(facts.started_at_ms)),
            })),
            AdminAnswer::Registration(mode) => self.admin.registration.take(Ok(mode)),
            AdminAnswer::Invites(invites) => {
                self.admin.invites.take(Ok(invites));
                self.admin.invites_at_ms = server_now;
            }
            AdminAnswer::Invite(invite) => {
                if self.is_asking(|ask| matches!(ask, AdminAsk::Invites)) {
                    self.admin.again.push(Page::Invites);
                }
                let invites = self.admin.invites.value.get_or_insert_default();
                invites.retain(|held| held.id != invite.id);
                invites.insert(0, invite);
            }
            AdminAnswer::Done | AdminAnswer::Channel(_) => {}
        }
        match ask {
            AdminAsk::Unban(client) => self.lift_ban(client),
            AdminAsk::RevokeInvite(_) => self.refresh(Page::Invites, now),
            // What we have already is no news to come.
            AdminAsk::GiveRole { client, .. } | AdminAsk::GiveGroup { client, .. } => {
                if let Some(own) = self.own_tag(ask) {
                    let mut tags = held(self.admin.tags.get(client));
                    if tags.any(|(tag, _)| tag == own.0) == own.1 {
                        self.admin.own_tags.remove(&own);
                    }
                }
            }
            _ => {}
        }
    }

    // ── What follows from our rights ───────────────────────────────────────

    /// Hides what we may no longer see and closes what we may no longer do, and loads what the
    /// pages in front show. Once the tabs are those of the call, before the screen is looked at.
    pub(crate) fn follow_rights(&mut self, now: Instant) {
        if self.chat.messages.epoch().is_none() {
            return;
        }
        self.follow_hidden(now);
        self.close_stale_channel_layers();
        self.prune_by_rights();
        self.look_at_rights();
        self.load_fronts(now);
        self.admin.moved = false;
    }

    /// Takes the channels off the screen that we may not see, and back on when we may again.
    fn follow_hidden(&mut self, now: Instant) {
        if !self.knows_rights() && self.admin.hidden.is_empty() {
            return;
        }
        let directory = &self.core.directory;
        // An empty one is a session's end, not everything's going.
        if directory.channels.is_empty() {
            return;
        }
        let (seen, hidden): (BTreeSet<ChannelId>, BTreeSet<ChannelId>) = directory
            .channels
            .iter()
            .map(|c| c.id.clone())
            .partition(|channel| self.sees(channel));
        if hidden == self.admin.hidden {
            return;
        }
        let before = std::mem::replace(&mut self.admin.hidden, hidden.clone());
        self.with_messages(now, |m| m.set_known_channels(seen));
        for channel in hidden.difference(&before) {
            self.leave_channel(channel);
            self.drop_rooms_of(channel);
        }
        self.chat
            .mark(Changed::SIDEBAR | Changed::TABS | Changed::PROFILE);
    }

    /// Closes what is open about a channel that was hidden from us.
    fn leave_channel(&mut self, hidden: &ChannelId) {
        for key in channel_popup_keys(hidden) {
            self.close_popup(&key);
        }
        let asks = self.ui.confirm.as_ref().is_some_and(|dialog| {
            matches!(&dialog.action,
                ConfirmAction::DeleteMessage { channel, .. }
                | ConfirmAction::DeleteFile { channel, .. }
                | ConfirmAction::ClosePoll { channel, .. }
                | ConfirmAction::RemovePollOption { channel, .. } if channel == hidden)
        });
        let menu = matches!(&self.ui.open_menu,
            Some(OpenMenu::Channel(channel)
                | OpenMenu::Message { channel, .. }
                | OpenMenu::File { channel, .. }
                | OpenMenu::Attach(channel)
                | OpenMenu::Emoji { channel, .. }) if channel == hidden);
        if asks {
            self.ui.confirm = None;
        }
        if menu {
            self.ui.open_menu = None;
        }
        if asks || menu {
            self.chat.mark(Changed::OVERLAY);
        }
        let edit = &mut self.chat.file_edit;
        if edit.take_if(|edit| &edit.channel == hidden).is_some() {
            self.chat.mark(Changed::COMPOSER);
        }
    }

    /// Closes the tabs of channels we may not see and of pages that went with their right.
    fn prune_by_rights(&mut self) {
        if !self.knows_rights() || !self.roster_is_here() {
            return;
        }
        let hidden = &self.admin.hidden;
        let (bans, server) = (self.can_see_bans(), self.can_manage_server());
        let gone = |content: &Content| match content {
            Content::Bans => !bans,
            Content::ServerSettings => !server,
            other => other.subject().is_some_and(|subject| {
                !matches!(other, Content::Profile(_)) && hidden.contains(subject)
            }),
        };
        // Tabs that were restored were waiting for this.
        let first = !std::mem::replace(&mut self.admin.pruned, true);
        let pruned = self.chat.layout.prune(gone, first);
        self.chat.tabs(pruned);
    }

    /// What is offered beside messages, files and in the composers goes by our rights there.
    fn look_at_rights(&mut self) {
        let on_screen = self.chat.on_screen.iter();
        let now: BTreeMap<_, _> = on_screen
            .map(|channel| (channel.clone(), self.permissions_in(channel)))
            .collect();
        let before = std::mem::replace(&mut self.admin.seen, now);
        let differs =
            |(channel, rights)| self.admin.seen.get(channel).is_some_and(|is| is != rights);
        if self.admin.moved && before.iter().any(differs) {
            self.chat
                .mark(Changed::CHAT_FEED | Changed::COMPOSER | Changed::FILES);
        }
    }

    /// Asks for what a page shows when it comes to the front, and for the bans once they are ours
    /// to see. What was held goes with the right to it.
    fn load_fronts(&mut self, now: Instant) {
        let layout = &self.chat.layout;
        let front = |content: &Content| {
            let mut fronts = layout.panes().iter().filter_map(|p| layout.front_tab(p));
            fronts.any(|tab| &tab.content == content)
        };
        let (bans, settings) = (self.can_see_bans(), front(&Content::ServerSettings));
        let (registration, invites) = (self.can_set_registration(), self.can_invite());
        let fronts: BTreeSet<Page> = [
            (Page::Banned, bans),
            (Page::Bans, bans && front(&Content::Bans)),
            (Page::Registration, registration && settings),
            (Page::Invites, invites && settings),
            (Page::Facts, front(&Content::ServerSummary)),
        ]
        .into_iter()
        .filter_map(|(page, wanted)| wanted.then_some(page))
        .collect();
        let new: Vec<Page> = fronts.difference(&self.admin.fronts).copied().collect();
        self.admin.fronts = fronts;
        for page in new {
            self.ask_admin(page.ask(), None, now);
        }

        let admin = &mut self.admin;
        let mut dropped = false;
        if !bans {
            dropped |= std::mem::take(&mut admin.bans).value.is_some();
        }
        if !registration {
            dropped |= std::mem::take(&mut admin.registration).value.is_some();
        }
        if !invites {
            dropped |= std::mem::take(&mut admin.invites).value.is_some();
        }
        if dropped {
            self.chat.mark(Changed::ADMIN | Changed::SIDEBAR);
        }
    }
}
