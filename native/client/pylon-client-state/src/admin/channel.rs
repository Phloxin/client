//! The settings of a channel: their editors, its overwrites, and the dialogs that make and delete
//! a channel.

use std::time::Instant;

use pylon_call_api::ChannelKind;
use pylon_chat_api::{
    AdminAsk, ChannelEdit, ChannelId, ClientId, EVERYONE, Overwrite, OverwriteKind, Permissions,
    Snowflake,
};

use super::words::{USER_LIMIT_MAX, description_max, name_max};
use crate::{Changed, ClientModel};

pub(super) const LIMIT_TOO_HIGH: &str = "The user limit can be at most 999.";

/// A setting of a channel that is typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelField {
    Name,
    Description,
    UserLimit,
}

/// An open editor of Channel Details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEditor {
    pub text: String,
    pub error: Option<String>,
    /// "Saving…": it takes nothing until the answer, and closes with a good one.
    pub saving: bool,
}

/// The dialog about a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelDialog {
    /// "Add Channel"
    Add {
        /// The channel it goes under. `None`: at the end.
        after: Option<ChannelId>,
        error: Option<String>,
    },
    /// "Delete “General”?" [`ClientModel::delete_channel_text`] has the words.
    Delete(ChannelId),
}

/// What the question before a channel is deleted says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteText {
    pub title: String,
    pub body: &'static str,
    /// Who is in the channel and will be disconnected.
    pub presence: Option<String>,
}

fn people_are(count: usize) -> String {
    if count == 1 {
        "1 person is".to_owned()
    } else {
        format!("{count} people are")
    }
}

/// What the question says of a channel with this name, with ourselves and so many others in it.
pub fn delete_text(name: &str, ourselves: bool, others: usize) -> DeleteText {
    let who = match (ourselves, others) {
        (true, 0) => Some("You are".to_owned()),
        (true, 1) => Some("You and 1 other person are".to_owned()),
        (true, others) => Some(format!("You and {others} others are")),
        (false, 0) => None,
        (false, others) => Some(people_are(others)),
    };
    DeleteText {
        title: format!("Delete “{name}”?"),
        body: "All of its messages and files are deleted for everyone. This cannot be undone.",
        presence: who
            .map(|who| format!("{who} in this channel and will be disconnected from voice.")),
    }
}

/// A channel's name as it is sent, or why it cannot be. The length counts as the server counts, in
/// code points.
pub fn checked_name(text: &str, max: usize) -> Result<String, String> {
    let name = text.trim();
    if name.is_empty() {
        return Err("Channel name is required.".to_owned());
    }
    if name.chars().count() > max {
        return Err(format!("Channel name is too long (max {max} characters)."));
    }
    Ok(name.to_owned())
}

/// The count under the editor of a name, from 20 characters before the limit. The `bool`: it is
/// past it.
pub fn name_counter(text: &str, max: usize) -> Option<(String, bool)> {
    let length = text.trim().chars().count();
    (length + 20 >= max).then(|| (format!("{length} / {max}"), length > max))
}

/// A user limit as typed.
pub fn checked_limit(text: &str) -> Result<u32, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter a number. 0 means unlimited.".to_owned());
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("The user limit must be a whole number, 0 or more.".to_owned());
    }
    // One too long for the type is too high as well.
    let limit = text.parse().ok();
    limit
        .filter(|&limit| limit <= USER_LIMIT_MAX)
        .ok_or_else(|| LIMIT_TOO_HIGH.to_owned())
}

/// The note while the limit that is typed is below how many are in the channel.
pub fn limit_note(text: &str, members: usize) -> Option<String> {
    let limit = checked_limit(text).ok().filter(|&limit| limit > 0)?;
    ((limit as usize) < members).then(|| {
        format!(
            "{} in the channel now. Nobody is removed; no one else can join until it is below the \
             limit.",
            people_are(members)
        )
    })
}

/// What an overwrite does to one right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightState {
    Deny,
    Inherit,
    Allow,
}

/// The rights the editor of an overwrite lists, with what each says when hovered.
pub const CHANNEL_RIGHTS: [(Permissions, &str, &str); 13] = [
    (
        Permissions::VIEW_CHANNEL,
        "View Channel",
        "See/access the voice channel",
    ),
    (
        Permissions::SEND_MESSAGES,
        "Send Messages",
        "Send messages in the voice channel chat",
    ),
    (
        Permissions::EMBED_LINKS,
        "Embed Links",
        "Send links that embed in the voice channel chat",
    ),
    (
        Permissions::MANAGE_CHANNELS,
        "Manage Channel",
        "Edit or manage the voice channel",
    ),
    (Permissions::CONNECT, "Connect", "Join the voice channel"),
    (
        Permissions::MOVE_MEMBERS,
        "Move Members",
        "Move members between voice channels",
    ),
    (
        Permissions::MUTE_MEMBERS,
        "Mute Members",
        "Server-mute members in voice",
    ),
    (
        Permissions::MANAGE_ROLES,
        "Manage Permissions",
        "Manage channel permission overwrites",
    ),
    (Permissions::SPEAK, "Speak", "Speak in the voice channel"),
    (Permissions::STREAM, "Stream", "Stream / Go Live in voice"),
    (
        Permissions::DEAFEN_MEMBERS,
        "Deafen Members",
        "Server-deafen members in voice",
    ),
    (
        Permissions::CREATE_ACTIVITY,
        "Start Activities",
        "Open activity rooms in the channel",
    ),
    (
        Permissions::CREATE_POLLS,
        "Create Polls",
        "Send polls in the voice channel chat",
    ),
];

/// The open editor of an overwrite, with what is chosen in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverwriteEditor {
    pub channel: ChannelId,
    /// Rights the editor does not list stay in here as they were.
    pub overwrite: Overwrite,
}

/// Whom an overwrite is or could be for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverwriteTarget {
    pub kind: OverwriteKind,
    pub id: Snowflake,
    pub name: String,
    /// Whether we may change and remove it. Always, among those an overwrite can be added for.
    pub can_edit: bool,
}

/// A row of the overwrite's editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RightRow {
    pub right: Permissions,
    pub label: &'static str,
    pub purpose: &'static str,
    pub state: RightState,
    /// The server lets nobody give or take what they lack themselves.
    pub can_change: bool,
}

/// What Channel Details shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelDetails {
    pub name: String,
    /// A server-relative `/files/` path.
    pub icon: Option<String>,
    pub description: Option<String>,
    pub members: usize,
    /// 0: "∞".
    pub user_limit: u32,
    /// Offers the pencils and the picture's menu.
    pub can_edit: bool,
    /// Offers adding, changing and removing overwrites.
    pub can_manage_overwrites: bool,
}

impl ClientModel {
    // ── What the views read ────────────────────────────────────────────────

    /// What Channel Details shows of a channel. `None`: there is none, or none that we see.
    pub fn channel_details(&self, channel: &ChannelId) -> Option<ChannelDetails> {
        let directory = &self.core.directory;
        let mut channels = directory.channels.iter();
        let info = channels.find(|c| &c.id == channel && self.sees(channel))?;
        let settings = self.admin.channels.get(channel);
        Some(ChannelDetails {
            name: self.channel_name(channel),
            icon: info.icon.clone(),
            description: settings
                .and_then(|settings| settings.description.clone())
                .filter(|text| !text.is_empty()),
            members: self.members_of(channel).count(),
            user_limit: settings.map_or(0, |settings| settings.user_limit),
            can_edit: self.can_edit_channel(channel),
            can_manage_overwrites: self.can_manage_overwrites(channel),
        })
    }

    fn channel_name(&self, channel: &ChannelId) -> String {
        crate::call::channel_display_name(channel, self.self_id(), &self.core.directory)
    }

    fn members_of(&self, channel: &ChannelId) -> impl Iterator<Item = &ClientId> {
        let voice = self.core.directory.voice.iter();
        voice
            .filter(move |(_, voice)| &voice.channel == channel)
            .map(|(client, _)| client)
    }

    /// The open editor of a channel's setting.
    pub fn channel_editor(
        &self,
        channel: &ChannelId,
        field: ChannelField,
    ) -> Option<&ChannelEditor> {
        self.admin.editors.get(&(channel.clone(), field))
    }

    /// The count under the editor of a channel's name.
    pub fn channel_name_counter(&self, text: &str) -> Option<(String, bool)> {
        name_counter(text, name_max(self.chat.limits.as_ref()))
    }

    /// The words of the question that is open before a channel is deleted.
    pub fn delete_channel_text(&self) -> Option<DeleteText> {
        let Some(ChannelDialog::Delete(channel)) = &self.admin.channel_dialog else {
            return None;
        };
        let ourselves = self.members_of(channel).any(|c| Some(c) == self.self_id());
        let others = self.members_of(channel).count() - usize::from(ourselves);
        Some(delete_text(&self.channel_name(channel), ourselves, others))
    }

    /// What dropping a channel's row above or below another's asks for. `None` where it would stay
    /// where it is: no line is drawn there.
    pub fn channel_drop(
        &self,
        dragged: &ChannelId,
        beside: &ChannelId,
        below: bool,
    ) -> Option<AdminAsk> {
        if !self.can_edit_channel(dragged) {
            return None;
        }
        let directory = &self.core.directory;
        let mut order: Vec<&ChannelId> = directory
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Voice && self.sees(&c.id))
            .map(|c| &c.id)
            .collect();
        let from = order.iter().position(|id| *id == dragged)?;
        let gap = order.iter().position(|id| *id == beside)? + usize::from(below);
        if gap == from || gap == from + 1 {
            return None;
        }
        order.remove(from);
        let to = if from < gap { gap - 1 } else { gap };
        // The server is told what it goes under, not a number: it counts channels we do not see.
        let after = to.checked_sub(1).map(|above| order[above].clone());
        Some(AdminAsk::EditChannel {
            channel: dragged.clone(),
            edit: ChannelEdit::After(after),
        })
    }

    /// The overwrites a channel has, in the server's order.
    pub fn overwrite_rows(&self, channel: &ChannelId) -> Vec<OverwriteTarget> {
        let settings = self.admin.channels.get(channel);
        settings
            .map_or(&[][..], |settings| &settings.overwrites)
            .iter()
            .map(|o| OverwriteTarget {
                kind: o.kind,
                id: o.id.clone(),
                name: self.target_name(o.kind, &o.id),
                can_edit: self.can_edit_overwrite(channel, o.kind, &o.id),
            })
            .collect()
    }

    /// Whom "Add override…" lists: everybody's role first, the other roles, then the people by
    /// name. Without those that have an overwrite, and those the server would refuse us.
    pub fn overwrite_targets(&self, channel: &ChannelId) -> Vec<OverwriteTarget> {
        let settings = self.admin.channels.get(channel);
        let taken = |kind: OverwriteKind, id: &Snowflake| {
            settings.is_some_and(|s| s.overwrites.iter().any(|o| o.kind == kind && &o.id == id))
        };
        let roles = &self.admin.roles;
        let (everyone, others): (Vec<_>, Vec<_>) =
            roles.iter().partition(|role| role.id.as_str() == EVERYONE);
        let roles = everyone.into_iter().chain(others);
        let mut people: Vec<&ClientId> = self.core.directory.clients.keys().collect();
        people.sort_by_cached_key(|client| self.name_of(client).to_lowercase());
        roles
            .map(|role| (OverwriteKind::Role, &role.id))
            .chain(people.into_iter().map(|c| (OverwriteKind::User, c)))
            .filter(|(kind, id)| !taken(*kind, id) && self.can_edit_overwrite(channel, *kind, id))
            .map(|(kind, id)| OverwriteTarget {
                kind,
                id: id.clone(),
                name: self.target_name(kind, id),
                can_edit: true,
            })
            .collect()
    }

    /// What the target of an overwrite is called.
    pub fn target_name(&self, kind: OverwriteKind, id: &Snowflake) -> String {
        let name = match kind {
            OverwriteKind::Role if id.as_str() == EVERYONE => return "@everyone".to_owned(),
            OverwriteKind::Role => {
                let mut roles = self.admin.roles.iter();
                roles.find(|role| &role.id == id).map(|role| &role.name)
            }
            OverwriteKind::User => self.core.directory.clients.get(id).map(|c| &c.name),
        };
        let unknown = match kind {
            OverwriteKind::Role => "Role",
            OverwriteKind::User => "User",
        };
        name.filter(|name| !name.is_empty())
            .map_or(unknown, String::as_str)
            .to_owned()
    }

    /// The rows of the overwrite's open editor.
    pub fn right_rows(&self) -> Vec<RightRow> {
        let Some(editor) = &self.admin.overwrite_editor else {
            return Vec::new();
        };
        CHANNEL_RIGHTS
            .into_iter()
            .map(|(right, label, purpose)| RightRow {
                right,
                label,
                purpose,
                state: if editor.overwrite.allow.contains(right) {
                    RightState::Allow
                } else if editor.overwrite.deny.contains(right) {
                    RightState::Deny
                } else {
                    RightState::Inherit
                },
                can_change: self.can_overwrite(&editor.channel, right),
            })
            .collect()
    }

    // ── The editors ────────────────────────────────────────────────────────

    /// A setting as its editor starts.
    fn field_text(&self, channel: &ChannelId, field: ChannelField) -> String {
        let directory = &self.core.directory;
        let settings = self.admin.channels.get(channel);
        match field {
            ChannelField::Name => {
                let mut channels = directory.channels.iter();
                let info = channels.find(|c| &c.id == channel);
                info.map(|c| c.name.clone()).unwrap_or_default()
            }
            ChannelField::Description => settings
                .and_then(|settings| settings.description.clone())
                .unwrap_or_default(),
            ChannelField::UserLimit => settings
                .map_or(0, |settings| settings.user_limit)
                .to_string(),
        }
    }

    pub(super) fn open_editor(&mut self, channel: ChannelId, field: ChannelField) {
        if !self.can_edit_channel(&channel) {
            return;
        }
        let text = self.field_text(&channel, field);
        let editor = ChannelEditor {
            text,
            error: None,
            saving: false,
        };
        self.admin.editors.entry((channel, field)).or_insert(editor);
        self.chat.mark(Changed::ADMIN);
    }

    pub(super) fn type_editor(&mut self, channel: ChannelId, field: ChannelField, text: String) {
        let editor = self.admin.editors.get_mut(&(channel, field));
        if let Some(editor) = editor.filter(|editor| !editor.saving && editor.text != text) {
            editor.text = text;
            editor.error = None;
            self.chat.mark(Changed::ADMIN);
        }
    }

    pub(super) fn close_editor(&mut self, channel: ChannelId, field: ChannelField) {
        let key = (channel, field);
        let editor = self.admin.editors.get(&key);
        if editor.is_some_and(|editor| !editor.saving) {
            self.admin.editors.remove(&key);
            self.chat.mark(Changed::ADMIN);
        }
    }

    pub(super) fn save_editor(&mut self, channel: ChannelId, field: ChannelField, now: Instant) {
        let key = (channel.clone(), field);
        let editor = self.admin.editors.get(&key);
        let Some(text) = editor.filter(|e| !e.saving).map(|e| e.text.clone()) else {
            return;
        };
        let held = self.field_text(&channel, field);
        let limits = self.chat.limits.as_ref();
        let checked = match field {
            ChannelField::Name => checked_name(&text, name_max(limits))
                .map(|name| (name != held).then_some(ChannelEdit::Name(name))),
            ChannelField::Description => {
                let (text, max) = (text.trim(), description_max(limits));
                if text.chars().count() > max {
                    Err(format!(
                        "Channel description is too long (max {max} characters)."
                    ))
                } else {
                    let changed = text != held.trim();
                    Ok(changed.then(|| ChannelEdit::Description(text.to_owned())))
                }
            }
            ChannelField::UserLimit => checked_limit(&text)
                .map(|limit| (limit.to_string() != held).then_some(ChannelEdit::UserLimit(limit))),
        };
        let (error, saving) = match checked {
            Ok(None) => return self.close_editor(channel, field),
            Ok(Some(edit)) => {
                let ask = AdminAsk::EditChannel { channel, edit };
                (None, self.ask_admin(ask, Some(key.clone()), now))
            }
            Err(error) => (Some(error), false),
        };
        if let Some(editor) = self.admin.editors.get_mut(&key) {
            editor.error = error;
            editor.saving = saving;
        }
        self.chat.mark(Changed::ADMIN);
    }

    /// The answer to what an editor saved.
    pub(super) fn editor_answered(&mut self, key: &(ChannelId, ChannelField), taken: bool) {
        if taken {
            self.admin.editors.remove(key);
        } else if let Some(editor) = self.admin.editors.get_mut(key) {
            editor.saving = false;
        }
        self.chat.mark(Changed::ADMIN);
    }

    // ── Overwrites ─────────────────────────────────────────────────────────

    /// The overwrite a channel has for somebody, or one that says nothing yet.
    fn overwrite_of(&self, channel: &ChannelId, kind: OverwriteKind, id: &Snowflake) -> Overwrite {
        let settings = self.admin.channels.get(channel);
        let held = settings.and_then(|settings| {
            let mut overwrites = settings.overwrites.iter();
            overwrites.find(|o| o.kind == kind && &o.id == id).cloned()
        });
        held.unwrap_or_else(|| Overwrite {
            kind,
            id: id.clone(),
            allow: Permissions::default(),
            deny: Permissions::default(),
        })
    }

    pub(super) fn edit_overwrite(
        &mut self,
        channel: ChannelId,
        kind: OverwriteKind,
        id: Snowflake,
    ) {
        if self.can_edit_overwrite(&channel, kind, &id) {
            let overwrite = self.overwrite_of(&channel, kind, &id);
            self.admin.overwrite_editor = Some(OverwriteEditor { channel, overwrite });
            self.chat.mark(Changed::ADMIN);
        }
    }

    pub(super) fn set_right(&mut self, right: Permissions, state: RightState) {
        if let Some(editor) = &mut self.admin.overwrite_editor {
            let Overwrite { allow, deny, .. } = &mut editor.overwrite;
            allow.0 &= !right.0;
            deny.0 &= !right.0;
            match state {
                RightState::Deny => deny.0 |= right.0,
                RightState::Inherit => {}
                RightState::Allow => allow.0 |= right.0,
            }
            self.chat.mark(Changed::ADMIN);
        }
    }

    pub(super) fn save_overwrite(&mut self, now: Instant) {
        let Some(editor) = self.admin.overwrite_editor.take() else {
            return;
        };
        self.chat.mark(Changed::ADMIN);
        let OverwriteEditor { channel, overwrite } = editor;
        if overwrite != self.overwrite_of(&channel, overwrite.kind, &overwrite.id) {
            self.ask_admin(AdminAsk::SetOverwrite { channel, overwrite }, None, now);
        }
    }

    // ── Making and deleting a channel ──────────────────────────────────────

    pub(super) fn create_channel(&mut self, name: &str, user_limit: &str, now: Instant) {
        let Some(ChannelDialog::Add { after, .. }) = &self.admin.channel_dialog else {
            return;
        };
        // At the end, when the channel it was to go under is gone.
        let after = after.clone().filter(|after| self.channel_exists(after));
        let max = name_max(self.chat.limits.as_ref());
        let limit = match user_limit.trim() {
            "" => Ok(0),
            typed => checked_limit(typed),
        };
        let checked = checked_name(name, max).and_then(|name| Ok((name, limit?)));
        self.admin.channel_dialog = match checked {
            Ok((name, user_limit)) => {
                let ask = AdminAsk::CreateChannel {
                    name,
                    user_limit,
                    after,
                };
                self.ask_admin(ask, None, now);
                None
            }
            Err(error) => Some(ChannelDialog::Add {
                after,
                error: Some(error),
            }),
        };
        self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
    }

    /// Closes what is about a channel that is gone or hidden, or that we may no longer change.
    pub(super) fn close_stale_channel_layers(&mut self) {
        let gone: Vec<_> = self
            .admin
            .editors
            .keys()
            .filter(|(channel, _)| !self.can_edit_channel(channel))
            .cloned()
            .collect();
        let overwrite = self.admin.overwrite_editor.as_ref().is_some_and(|editor| {
            let Overwrite { kind, id, .. } = &editor.overwrite;
            !self.can_edit_overwrite(&editor.channel, *kind, id)
        });
        let dialog = self
            .admin
            .channel_dialog
            .as_ref()
            .is_some_and(|dialog| match dialog {
                ChannelDialog::Add { .. } => !self.can_manage_channels(),
                ChannelDialog::Delete(channel) => !self.can_edit_channel(channel),
            });
        if !gone.is_empty() || overwrite {
            self.chat.mark(Changed::ADMIN);
        }
        for key in gone {
            self.admin.editors.remove(&key);
        }
        if overwrite {
            self.admin.overwrite_editor = None;
        }
        if dialog {
            self.admin.channel_dialog = None;
            self.chat.mark(Changed::ADMIN | Changed::OVERLAY);
        }
    }
}
