//! Roles, groups, rights, bans, invites and what a channel's administrators set on it, as far as
//! the client shows and changes them. What exists (channels, people and their names) comes from the
//! call core's directory; this is what hangs beside it by id.

use std::ops::BitOr;

use crate::{ClientId, Snowflake};

/// A role's id.
pub type RoleId = Snowflake;
/// A group's id.
pub type GroupId = Snowflake;

/// The role everybody has without being given it.
pub const EVERYONE: &str = "1";
/// The role of the server's owner.
pub const OWNER: &str = "4";

/// What somebody may do, a bit for each right. The server writes it as a decimal string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Permissions(pub u64);

impl Permissions {
    /// See a channel.
    pub const VIEW_CHANNEL: Self = Self(1 << 0);
    /// Write messages.
    pub const SEND_MESSAGES: Self = Self(1 << 1);
    /// Have link previews made.
    pub const EMBED_LINKS: Self = Self(1 << 2);
    /// Delete what others wrote.
    pub const MANAGE_MESSAGES: Self = Self(1 << 3);
    /// Make, change and delete channels.
    pub const MANAGE_CHANNELS: Self = Self(1 << 5);
    /// Join a call.
    pub const CONNECT: Self = Self(1 << 7);
    /// Move people between channels and out of them.
    pub const MOVE_MEMBERS: Self = Self(1 << 8);
    /// Gag people.
    pub const MUTE_MEMBERS: Self = Self(1 << 9);
    /// Disconnect people from the server.
    pub const KICK_MEMBERS: Self = Self(1 << 10);
    /// Ban people and lift bans.
    pub const BAN_MEMBERS: Self = Self(1 << 11);
    /// Give roles and groups, make groups, and set a channel's overwrites.
    pub const MANAGE_ROLES: Self = Self(1 << 12);
    /// Speak in a call.
    pub const SPEAK: Self = Self(1 << 13);
    /// Share a screen.
    pub const STREAM: Self = Self(1 << 14);
    /// Deafen people.
    pub const DEAFEN_MEMBERS: Self = Self(1 << 15);
    /// Make, list and revoke invites.
    pub const CREATE_INVITES: Self = Self(1 << 19);
    /// Open activity rooms.
    pub const CREATE_ACTIVITY: Self = Self(1 << 20);
    /// Make polls.
    pub const CREATE_POLLS: Self = Self(1 << 21);
    /// Everything.
    pub const ADMINISTRATOR: Self = Self(1 << 62);

    /// Whether every bit of `what` is set. An administrator is no exception here.
    pub const fn contains(self, what: Self) -> bool {
        self.0 & what.0 == what.0
    }
}

impl BitOr for Permissions {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// A role of the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    /// Which role.
    pub id: RoleId,
    /// What it is called.
    pub name: String,
    /// Its rank: the higher number outranks.
    pub position: i64,
    /// What it lets its holders do.
    pub permissions: Permissions,
}

/// A group: a name and a picture somebody can carry, which gives no rights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Which group.
    pub id: GroupId,
    /// What it is called.
    pub name: String,
    /// A server-relative `/files/` path. `None`: it has no picture.
    pub icon: Option<String>,
}

/// The roles and groups of one person.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    /// The roles they were given, without the one everybody has.
    pub roles: Vec<RoleId>,
    /// Their groups, in the server's order.
    pub groups: Vec<Group>,
}

/// Whom a channel's overwrite is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverwriteKind {
    /// Everybody with a role.
    Role,
    /// One person.
    User,
}

/// What a channel adds to and takes from the rights of a role or a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overwrite {
    /// Whether `id` names a role or a person.
    pub kind: OverwriteKind,
    /// The role or the person.
    pub id: Snowflake,
    /// The rights the channel gives.
    pub allow: Permissions,
    /// The rights it takes away.
    pub deny: Permissions,
}

/// What a channel's administrators set on it, beside its name, icon and place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelAdmin {
    /// `None`: it has none. An emptied one is `Some("")`.
    pub description: Option<String>,
    /// How many may be in it. 0: no limit.
    pub user_limit: u32,
    /// The overwrites of its rights.
    pub overwrites: Vec<Overwrite>,
}

/// Somebody who is banned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ban {
    /// Who.
    pub client: ClientId,
    /// Their name.
    pub name: String,
    /// A server-relative `/files/` path. `None`: they have no picture.
    pub avatar: Option<String>,
    /// Why, when a reason was given.
    pub reason: Option<String>,
    /// When the ban ends, in Unix milliseconds of the server's clock. `None`: never.
    pub expires_at_ms: Option<u64>,
}

/// A code that lets somebody make an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// Which invite.
    pub id: Snowflake,
    /// What is typed to register, shown in the list and copied from it.
    pub code: String,
    /// What its maker called it.
    pub label: Option<String>,
    /// Who made it. `None`: nobody the server still knows.
    pub created_by: Option<ClientId>,
    /// When it stops working, in Unix milliseconds of the server's clock.
    pub expires_at_ms: u64,
    /// How often it can be used. `None`: any number of times.
    pub max_uses: Option<u32>,
    /// How often it was.
    pub uses: u32,
    /// Somebody took it back.
    pub revoked: bool,
}

/// What a server says about itself, as the summary of it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFacts {
    /// The name its admin gave it.
    pub name: String,
    /// The version of the server program.
    pub version: String,
    /// When it was started, in Unix milliseconds of the server's clock.
    pub started_at_ms: u64,
}
