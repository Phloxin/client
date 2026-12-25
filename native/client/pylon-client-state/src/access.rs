//! What our roles and a channel's overwrites let us see and do, as the server works it out.
//!
//! Until the server's roles are here nothing is known of our rights: then nothing that needs one is
//! offered, and every channel is shown. The server has the last word on all of it.

use pylon_call_api::{ChannelInfo, ChannelKind, Presence};
use pylon_chat_api::{
    ChannelId, ClientId, EVERYONE, Message, OWNER, Overwrite, OverwriteKind, Permissions, Role,
    RoleId, Snowflake,
};

use crate::ClientModel;
use crate::chat::desk::can_delete_with;

/// The rights a channel's overwrite can give and take. The server drops every other one from an
/// overwrite.
pub const OVERWRITABLE: Permissions = Permissions(
    Permissions::VIEW_CHANNEL.0
        | Permissions::SEND_MESSAGES.0
        | Permissions::EMBED_LINKS.0
        | Permissions::MANAGE_MESSAGES.0
        | Permissions::CONNECT.0
        | Permissions::SPEAK.0
        | Permissions::STREAM.0
        | Permissions::MOVE_MEMBERS.0
        | Permissions::MUTE_MEMBERS.0
        | Permissions::DEAFEN_MEMBERS.0
        // The rights around threads, which this client has none of.
        | 1 << 16
        | 1 << 17
        | 1 << 18
        | Permissions::CREATE_ACTIVITY.0
        | Permissions::CREATE_POLLS.0,
);

/// Whether these rights let somebody do something: an administrator may do everything.
pub fn allows(held: Permissions, what: Permissions) -> bool {
    held.contains(Permissions::ADMINISTRATOR) || held.contains(what)
}

/// The roles that count for somebody who was given `held`: those, and the one everybody has.
fn counting<'a>(roles: &'a [Role], held: &'a [RoleId]) -> impl Iterator<Item = &'a Role> {
    roles
        .iter()
        .filter(move |role| role.id.as_str() == EVERYONE || held.contains(&role.id))
}

/// The rights somebody has on the whole server.
pub fn permissions_of(roles: &[Role], held: &[RoleId]) -> Permissions {
    counting(roles, held).fold(Permissions::default(), |all, role| all | role.permissions)
}

/// The highest position among somebody's roles, 0 without any.
pub fn rank_of(roles: &[Role], held: &[RoleId]) -> i64 {
    counting(roles, held).fold(0, |rank, role| rank.max(role.position))
}

/// The rights somebody has in a channel: what it says of everybody goes first, then what it says
/// of their roles, every denial before every permission, then what it says of themselves. An
/// administrator keeps everything.
pub fn permissions_in(
    base: Permissions,
    overwrites: &[Overwrite],
    held: &[RoleId],
    client: &ClientId,
) -> Permissions {
    if base.contains(Permissions::ADMINISTRATOR) {
        return base;
    }
    let is_everyones = |o: &&Overwrite| o.kind == OverwriteKind::Role && o.id.as_str() == EVERYONE;
    let change = |rights: u64, deny: u64, allow: u64| (rights & !deny) | allow;

    let mut rights = base.0;
    if let Some(everyone) = overwrites.iter().find(is_everyones) {
        rights = change(rights, everyone.deny.0, everyone.allow.0);
    }
    let (deny, allow) = overwrites
        .iter()
        .filter(|o| !is_everyones(o) && o.kind == OverwriteKind::Role && held.contains(&o.id))
        .fold((0, 0), |(deny, allow), o| {
            (deny | o.deny.0, allow | o.allow.0)
        });
    rights = change(rights, deny, allow);
    let own = overwrites
        .iter()
        .find(|o| o.kind == OverwriteKind::User && &o.id == client);
    if let Some(own) = own {
        rights = change(rights, own.deny.0, own.allow.0);
    }
    Permissions(rights)
}

/// What the menu of a person offers of the administration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonRights {
    /// They are banned and away: only `unban` is ever offered then.
    pub banned: bool,
    /// "Assign Role", with the entries of `role_choices`, or "No roles".
    pub roles: bool,
    /// "Assign Server Groups", and "Roles and Groups". Ourselves too.
    pub groups: bool,
    /// "Kick From Channel"
    pub kick_from_channel: bool,
    /// "Kick From Server"
    pub kick: bool,
    /// "Gag", or "Ungag" when they are gagged.
    pub gag: Option<Gag>,
    /// "Ban User"
    pub ban: bool,
    /// "Unban User"
    pub unban: bool,
    /// "Issue password reset code…"
    pub reset_code: bool,
}

/// What a click on the gag entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gag {
    Gag,
    Ungag,
}

impl PersonRights {
    /// Whether anything at all is offered.
    pub fn any(&self) -> bool {
        self.roles
            || self.groups
            || self.kick_from_channel
            || self.kick
            || self.gag.is_some()
            || self.ban
            || self.unban
            || self.reset_code
    }
}

impl ClientModel {
    /// Whether the server's roles are here, without which nothing is known of anybody's rights.
    pub fn knows_rights(&self) -> bool {
        !self.admin.roles.is_empty()
    }

    fn roles_of(&self, client: &ClientId) -> &[RoleId] {
        self.admin.tags.get(client).map_or(&[], |tags| &tags.roles)
    }

    /// Ourselves, also while the call core does not say so yet.
    fn us(&self) -> Option<&ClientId> {
        self.self_id().or(self.chat.messages.me())
    }

    /// Our rights on the whole server. None while the roles are not here.
    pub fn permissions(&self) -> Permissions {
        let held = self.us().map_or(&[][..], |me| self.roles_of(me));
        permissions_of(&self.admin.roles, held)
    }

    /// Our rights in a channel. A direct chat has no overwrites.
    pub fn permissions_in(&self, channel: &ChannelId) -> Permissions {
        let base = self.permissions();
        let settings = self.admin.channels.get(channel);
        match (self.us(), settings) {
            (Some(me), Some(settings)) if !self.is_direct(channel) => {
                permissions_in(base, &settings.overwrites, self.roles_of(me), me)
            }
            _ => base,
        }
    }

    /// Whether we have a right on the whole server.
    pub fn can(&self, what: Permissions) -> bool {
        allows(self.permissions(), what)
    }

    /// Whether we have a right in a channel.
    pub fn can_in(&self, what: Permissions, channel: &ChannelId) -> bool {
        allows(self.permissions_in(channel), what)
    }

    /// Whether a channel is to be shown: a direct chat always is, any other unless it is known that
    /// we may not see it. The server tells nobody that a channel was hidden from them.
    pub fn sees(&self, channel: &ChannelId) -> bool {
        !self.knows_rights()
            || self.is_direct(channel)
            || self.can_in(Permissions::VIEW_CHANNEL, channel)
    }

    fn is_direct(&self, channel: &ChannelId) -> bool {
        self.chat.direct.contains(channel) || self.is_dm_channel(channel)
    }

    /// The highest position among somebody's roles, 0 without any.
    pub fn rank(&self, client: &ClientId) -> i64 {
        rank_of(&self.admin.roles, self.roles_of(client))
    }

    /// Whether we rank above somebody. Not above ourselves.
    pub fn outranks(&self, client: &ClientId) -> bool {
        self.us()
            .is_some_and(|me| self.rank(me) > self.rank(client))
    }

    /// The roles we may give to somebody and take from them, in the server's order: those under our
    /// own rank, never the owner's, on ourselves or on somebody we outrank.
    pub fn roles_to_give(&self, client: &ClientId) -> Vec<RoleId> {
        let Some(me) = self.us() else {
            return Vec::new();
        };
        if !self.can(Permissions::MANAGE_ROLES) || (me != client && !self.outranks(client)) {
            return Vec::new();
        }
        let rank = self.rank(me);
        self.named_roles()
            .filter(|role| role.id.as_str() != OWNER && role.position < rank)
            .map(|role| role.id.clone())
            .collect()
    }

    /// Whether we may do something to somebody else that needs this right: we have it, and we
    /// outrank them.
    fn can_act_on(&self, client: &ClientId, what: Permissions) -> bool {
        self.us() != Some(client) && self.can(what) && self.outranks(client)
    }

    /// The server channel somebody is in voice in, if we see it.
    fn moderated_channel(&self, client: &ClientId) -> Option<&ChannelInfo> {
        let directory = &self.core.directory;
        let voice = directory.voice.get(client)?;
        let mut channels = directory.channels.iter();
        channels
            .find(|c| c.id == voice.channel)
            .filter(|c| c.kind == ChannelKind::Voice && self.sees(&c.id))
    }

    /// What the menu of a person offers of the administration.
    pub fn person_rights(&self, client: &ClientId) -> PersonRights {
        let directory = &self.core.directory;
        let Some(info) = directory.clients.get(client) else {
            let banned = self.is_banned(client);
            return PersonRights {
                banned,
                unban: banned && self.can(Permissions::BAN_MEMBERS),
                ..PersonRights::default()
            };
        };
        let voice = directory.voice.get(client);
        // Somebody invisible reads as offline, but not while they are in a call.
        let connected = info.presence != Presence::Offline || voice.is_some();
        let gagged = voice.is_some_and(|voice| voice.gagged);
        PersonRights {
            banned: false,
            roles: self.can_act_on(client, Permissions::MANAGE_ROLES),
            groups: self.can(Permissions::MANAGE_ROLES),
            kick_from_channel: self.can_act_on(client, Permissions::MOVE_MEMBERS)
                && self.moderated_channel(client).is_some(),
            kick: connected && self.can_act_on(client, Permissions::KICK_MEMBERS),
            gag: self
                .can_act_on(client, Permissions::MUTE_MEMBERS)
                .then_some(if gagged { Gag::Ungag } else { Gag::Gag }),
            ban: self.can_act_on(client, Permissions::BAN_MEMBERS),
            unban: false,
            reset_code: self.can_act_on(client, Permissions::ADMINISTRATOR),
        }
    }

    /// Whether somebody's row can be dragged to another channel. Never our own, nor somebody's in a
    /// direct call, where nobody moderates.
    pub fn can_drag_person(&self, client: &ClientId) -> bool {
        self.can_act_on(client, Permissions::MOVE_MEMBERS)
            && self.moderated_channel(client).is_some()
    }

    /// Whether somebody can be dropped on a channel: another one than theirs, and not a direct chat.
    pub fn can_move_to(&self, client: &ClientId, channel: &ChannelId) -> bool {
        let from = self.moderated_channel(client).map(|c| &c.id);
        self.can_drag_person(client)
            && from != Some(channel)
            && self.channel_exists(channel)
            && !self.is_direct(channel)
    }

    /// Whether we may make channels, and change, move and delete those we see.
    pub fn can_manage_channels(&self) -> bool {
        self.can(Permissions::MANAGE_CHANNELS)
    }

    /// Whether we may change this channel, move or delete it.
    pub fn can_edit_channel(&self, channel: &ChannelId) -> bool {
        self.can_manage_channels() && self.channel_exists(channel) && !self.is_direct(channel)
    }

    /// Whether we may change a channel's overwrites at all.
    pub fn can_manage_overwrites(&self, channel: &ChannelId) -> bool {
        self.channel_exists(channel)
            && !self.is_direct(channel)
            && self.can_in(Permissions::MANAGE_ROLES, channel)
    }

    /// Whether we may add, change and remove a channel's overwrite for this role or person. That of
    /// a role only when we rank above the role; an administrator any.
    pub fn can_edit_overwrite(
        &self,
        channel: &ChannelId,
        kind: OverwriteKind,
        target: &Snowflake,
    ) -> bool {
        if !self.can_manage_overwrites(channel) {
            return false;
        }
        match kind {
            OverwriteKind::User => self.core.directory.clients.contains_key(target),
            OverwriteKind::Role => {
                let mut roles = self.admin.roles.iter();
                let rank = self.us().map_or(0, |me| self.rank(me));
                roles.find(|role| &role.id == target).is_some_and(|role| {
                    self.can(Permissions::ADMINISTRATOR) || rank > role.position
                })
            }
        }
    }

    /// Whether the server takes an overwrite of ours that gives or takes these rights: only those
    /// we have in the channel ourselves. What no overwrite can hold it drops without a word.
    pub fn can_overwrite(&self, channel: &ChannelId, what: Permissions) -> bool {
        self.can_in(Permissions(what.0 & OVERWRITABLE.0), channel)
    }

    /// Whether we may delete what others wrote and attached in a channel, close their polls and
    /// take out options of them. Nobody may in a direct chat.
    pub fn moderates(&self, channel: &ChannelId) -> bool {
        !self.is_direct(channel) && self.can_in(Permissions::MANAGE_MESSAGES, channel)
    }

    /// Whether we may delete a message: ours, or anybody's where we moderate.
    pub fn can_delete_message(&self, message: &Message) -> bool {
        let moderates = self.moderates(&message.channel_id);
        let me = self.chat.messages.me();
        me.is_some_and(|me| can_delete_with(message, me, moderates))
    }

    /// Whether we may make polls in a channel, as far as that is known.
    pub(crate) fn may_make_polls(&self, channel: &ChannelId) -> bool {
        !self.knows_rights()
            || self.is_direct(channel)
            || self.can_in(Permissions::CREATE_POLLS, channel)
    }

    /// Whether we may start activities in a channel, as far as that is known.
    pub(crate) fn may_start_activities(&self, channel: &ChannelId) -> bool {
        !self.knows_rights()
            || self.is_direct(channel)
            || self.can_in(Permissions::CREATE_ACTIVITY, channel)
    }

    /// Whether the list of bans is ours to see.
    pub fn can_see_bans(&self) -> bool {
        self.can(Permissions::BAN_MEMBERS)
    }

    /// Whether "Server settings" is offered: its registration is an administrator's, its invites
    /// are for whoever may make some.
    pub fn can_manage_server(&self) -> bool {
        self.can_set_registration() || self.can_invite()
    }

    pub fn can_set_registration(&self) -> bool {
        self.can(Permissions::ADMINISTRATOR)
    }

    pub fn can_invite(&self) -> bool {
        self.can(Permissions::CREATE_INVITES)
    }
}
