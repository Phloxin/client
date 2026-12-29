//! The administration of the fixtures' server: its roles and groups, who has them, what is set on its
//! channels, the bans and the invites. It does what it is asked, whoever asks.

use std::collections::BTreeMap;

use pylon_call_api::{ChannelInfo, ChannelKind, ClientInfo, Directory, Presence};
use pylon_chat_api::{
    AdminAnswer, AdminAsk, Ban, ChannelAdmin, ChannelEdit, ChannelId, ChatEvent, ClientId, Group,
    Invite, Overwrite, OverwriteKind, Permissions, RegistrationMode, RequestError, Role, Secret,
    ServerFacts, Tags,
};
use pylon_client_state::ClientModel;

use super::{
    CH_GAMES, CH_GENERAL, CLIENT_ANA, CLIENT_ME, CLIENT_MIA,
    chat::{MINUTE, request_failed},
    world::{AVATAR_MIA, CHANNEL_ICON, GROUP_ICON},
};

/// A channel that only administrators see.
pub(super) const CH_BACKSTAGE: u64 = 130;
pub(super) const CLIENT_OTTER: u64 = 21;
const DAY: u64 = 24 * 60 * MINUTE;

const ROLE_MODERATOR: u64 = 2;
const ROLE_ADMINISTRATOR: u64 = 3;
const ROLE_OWNER: u64 = 4;
const ROLE_CREW: u64 = 5;

/// The groups, the first ones with a picture.
const GROUPS: [&str; 12] = [
    "Night shift",
    "Founders",
    "Chess club",
    "Ridge walkers",
    "Tea",
    "Mixing desk",
    "Translators",
    "Weekend",
    "Synths",
    "Bakers",
    "Early birds",
    "Field recording society",
];
const GROUPS_WITH_PICTURE: usize = 5;

/// Who we are on this server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Us {
    Administrator,
    /// Of Games alone, by what is set on the channel.
    Moderator,
    Member,
}

#[derive(Clone)]
pub(super) struct Office {
    roles: Vec<Role>,
    groups: Vec<Group>,
    tags: BTreeMap<ClientId, Tags>,
    channels: BTreeMap<ChannelId, ChannelAdmin>,
    bans: Vec<Ban>,
    invites: Vec<Invite>,
    registration: RegistrationMode,
    /// Everybody's name, for whoever is banned.
    names: BTreeMap<ClientId, String>,
}

fn role(id: u64, name: &str, position: i64, permissions: Permissions) -> Role {
    Role {
        id: id.into(),
        name: name.into(),
        position,
        permissions,
    }
}

impl Office {
    pub(super) fn new(us: Us, now_ms: u64) -> Self {
        let everybody = Permissions::VIEW_CHANNEL
            | Permissions::SEND_MESSAGES
            | Permissions::EMBED_LINKS
            | Permissions::CONNECT
            | Permissions::SPEAK
            | Permissions::STREAM
            | Permissions::CREATE_ACTIVITY
            | Permissions::CREATE_POLLS;
        let moderates = Permissions::MANAGE_MESSAGES
            | Permissions::MOVE_MEMBERS
            | Permissions::MUTE_MEMBERS
            | Permissions::KICK_MEMBERS;
        let groups: Vec<Group> = (1_u64..)
            .zip(GROUPS)
            .map(|(n, name)| Group {
                id: (300 + n).into(),
                name: name.into(),
                icon: (n as usize <= GROUPS_WITH_PICTURE).then(|| format!("{GROUP_ICON}{n}.png")),
            })
            .collect();
        let tags = |roles: &[u64], groups: &[Group]| Tags {
            roles: roles.iter().map(|&id| id.into()).collect(),
            groups: groups.to_vec(),
        };
        let ours: &[u64] = match us {
            Us::Administrator => &[ROLE_ADMINISTRATOR],
            Us::Moderator | Us::Member => &[],
        };
        let overwrite = |kind, id: u64, allow, deny| Overwrite {
            kind,
            id: id.into(),
            allow,
            deny,
        };
        let set = |overwrites: Vec<Overwrite>| ChannelAdmin {
            overwrites,
            ..ChannelAdmin::default()
        };
        let nothing = Permissions::default();
        let mut games = set(Vec::new());
        games.user_limit = 8;
        if us == Us::Moderator {
            let (kind, right) = (OverwriteKind::User, Permissions::MANAGE_MESSAGES);
            games
                .overwrites
                .push(overwrite(kind, CLIENT_ME, right, nothing));
        }
        if us == Us::Administrator {
            let (role, user) = (OverwriteKind::Role, OverwriteKind::User);
            let crew = Permissions::STREAM | Permissions::MOVE_MEMBERS;
            games.overwrites = vec![
                overwrite(role, 1, nothing, Permissions::STREAM),
                overwrite(role, ROLE_CREW, crew, Permissions::CREATE_POLLS),
                overwrite(user, CLIENT_ANA, nothing, Permissions::SEND_MESSAGES),
            ];
        }
        let general = ChannelAdmin {
            description: Some("Anything goes. Be kind.".into()),
            ..ChannelAdmin::default()
        };
        let hidden = overwrite(OverwriteKind::Role, 1, nothing, Permissions::VIEW_CHANNEL);
        let invite = |id: u64, code: &str, label: Option<&str>| Invite {
            id: id.into(),
            code: code.into(),
            label: label.map(Into::into),
            created_by: Some(CLIENT_ME.into()),
            expires_at_ms: now_ms + 3 * DAY,
            max_uses: None,
            uses: 0,
            revoked: false,
        };
        Self {
            roles: vec![
                role(ROLE_OWNER, "Owner", 4, Permissions::ADMINISTRATOR),
                role(
                    ROLE_ADMINISTRATOR,
                    "Administrator",
                    3,
                    Permissions::ADMINISTRATOR,
                ),
                role(ROLE_MODERATOR, "Moderator", 2, moderates),
                role(ROLE_CREW, "Sound crew", 1, nothing),
                role(1, "@everyone", 0, everybody),
            ],
            tags: BTreeMap::from([
                (CLIENT_ME.into(), tags(ours, &groups[1..3])),
                (
                    CLIENT_MIA.into(),
                    tags(&[ROLE_MODERATOR, ROLE_CREW], &groups),
                ),
                (CLIENT_ANA.into(), tags(&[ROLE_CREW], &groups[4..7])),
                (CLIENT_OTTER.into(), tags(&[ROLE_OWNER], &groups[..1])),
            ]),
            groups,
            channels: BTreeMap::from([
                (CH_GENERAL.into(), general),
                (CH_GAMES.into(), games),
                (CH_BACKSTAGE.into(), set(vec![hidden])),
            ]),
            bans: vec![
                Ban {
                    client: 41.into(),
                    name: "harsh".into(),
                    avatar: None,
                    reason: Some("spam in every channel".into()),
                    expires_at_ms: None,
                },
                Ban {
                    client: 42.into(),
                    name: "drift".into(),
                    avatar: Some(AVATAR_MIA.into()),
                    reason: None,
                    expires_at_ms: Some(now_ms + 5 * DAY),
                },
            ],
            invites: vec![
                invite(403, "K7QD-2M9X", Some("for the meetup")),
                Invite {
                    max_uses: Some(1),
                    uses: 1,
                    ..invite(402, "P4WT-8HRA", None)
                },
                Invite {
                    revoked: true,
                    ..invite(401, "Z1NB-6CEV", Some("old link"))
                },
            ],
            registration: RegistrationMode::Invite,
            names: BTreeMap::new(),
        }
    }

    /// Goes on from what a model has heard of it. `None`: it has heard of no roles.
    pub(super) fn of(model: &ClientModel) -> Option<Self> {
        let admin = &model.admin;
        (!admin.roles.is_empty()).then(|| Self {
            roles: admin.roles.clone(),
            groups: admin.groups.clone(),
            tags: admin.tags.clone(),
            channels: admin.channels.clone(),
            bans: admin.bans.value.clone().unwrap_or_default(),
            invites: admin.invites.value.clone().unwrap_or_default(),
            registration: admin.registration.value.unwrap_or(RegistrationMode::Invite),
            names: {
                let clients = model.core.directory.clients.iter();
                clients
                    .map(|(client, info)| (client.clone(), info.name.clone()))
                    .collect()
            },
        })
    }

    /// Nobody may start activities in this channel.
    pub(super) fn without_activities(mut self, channel: u64) -> Self {
        let denied = Overwrite {
            kind: OverwriteKind::Role,
            id: 1.into(),
            allow: Permissions::default(),
            deny: Permissions::CREATE_ACTIVITY,
        };
        let set = self.channels.entry(channel.into()).or_default();
        set.overwrites.push(denied);
        self
    }

    pub(super) fn roster(&self) -> ChatEvent {
        ChatEvent::RosterReady {
            tags: self.tags.clone(),
            channels: self.channels.clone(),
        }
    }

    /// The answer, and the news of it that everybody gets. `id` is one that nothing has yet.
    pub(super) fn administer(
        &mut self,
        ask: AdminAsk,
        id: u64,
        now_ms: u64,
    ) -> (Result<AdminAnswer, RequestError>, Vec<ChatEvent>) {
        let mut news = Vec::new();
        let answer = match ask {
            AdminAsk::Roles => AdminAnswer::Roles(self.roles.clone()),
            AdminAsk::Groups => AdminAnswer::Groups(self.groups.clone()),
            AdminAsk::GiveRole { client, role, give } => {
                let tags = self.tags.entry(client.clone()).or_default();
                tags.roles.retain(|held| held != &role);
                tags.roles.extend(give.then_some(role));
                let tags = tags.clone();
                news.push(ChatEvent::TagsChanged { client, tags });
                AdminAnswer::Done
            }
            AdminAsk::GiveGroup {
                client,
                group,
                give,
            } => {
                let tags = self.tags.entry(client.clone()).or_default();
                let held: Vec<_> = tags.groups.iter().map(|held| held.id.clone()).collect();
                // In the server's order.
                let groups = self.groups.iter();
                tags.groups = groups
                    .filter(|g| {
                        if g.id == group {
                            give
                        } else {
                            held.contains(&g.id)
                        }
                    })
                    .cloned()
                    .collect();
                let tags = tags.clone();
                news.push(ChatEvent::TagsChanged { client, tags });
                AdminAnswer::Done
            }
            AdminAsk::CreateGroup { name, .. } => {
                let group = Group {
                    id: id.into(),
                    name,
                    icon: None,
                };
                self.groups.push(group.clone());
                news.push(ChatEvent::GroupChanged {
                    group: group.clone(),
                    gone: false,
                });
                AdminAnswer::Group(group)
            }
            AdminAsk::Bans => AdminAnswer::Bans(self.bans.clone()),
            AdminAsk::Ban {
                client,
                duration_ms,
                reason,
            } => {
                self.bans.retain(|ban| ban.client != client);
                let name = self.names.get(&client).cloned().unwrap_or_default();
                news.push(ChatEvent::MemberBanned {
                    client: client.clone(),
                    name: name.clone(),
                    reason: reason.clone(),
                    at_unix_ms: now_ms,
                });
                self.bans.push(Ban {
                    client,
                    name,
                    avatar: None,
                    reason,
                    expires_at_ms: (duration_ms > 0).then_some(now_ms + duration_ms),
                });
                AdminAnswer::Done
            }
            AdminAsk::Unban(client) => {
                self.bans.retain(|ban| ban.client != client);
                news.push(ChatEvent::BanLifted(client));
                AdminAnswer::Done
            }
            AdminAsk::ResetCode(_) => AdminAnswer::ResetCode {
                code: Secret::new("7KQ2M9XWP4TD8HRA".to_owned()),
                expires_at_ms: now_ms + 30 * MINUTE,
            },
            AdminAsk::CreateChannel { user_limit, .. } => {
                let admin = ChannelAdmin {
                    user_limit,
                    ..ChannelAdmin::default()
                };
                self.set_channel(id.into(), |held| *held = admin, &mut news);
                AdminAnswer::Channel(id.into())
            }
            AdminAsk::EditChannel { channel, edit } => {
                match edit {
                    ChannelEdit::Description(text) => {
                        self.set_channel(channel, |held| held.description = Some(text), &mut news);
                    }
                    ChannelEdit::UserLimit(limit) => {
                        self.set_channel(channel, |held| held.user_limit = limit, &mut news);
                    }
                    ChannelEdit::Name(_) | ChannelEdit::Icon(_) | ChannelEdit::After(_) => {}
                }
                AdminAnswer::Done
            }
            AdminAsk::SetOverwrite { channel, overwrite } => {
                let change = |held: &mut ChannelAdmin| {
                    let of =
                        |held: &Overwrite| held.kind == overwrite.kind && held.id == overwrite.id;
                    held.overwrites.retain(|held| !of(held));
                    held.overwrites.push(overwrite.clone());
                };
                self.set_channel(channel, change, &mut news);
                AdminAnswer::Done
            }
            AdminAsk::RemoveOverwrite { channel, kind, id } => {
                let change = |held: &mut ChannelAdmin| {
                    held.overwrites
                        .retain(|held| held.kind != kind || held.id != id);
                };
                self.set_channel(channel, change, &mut news);
                AdminAnswer::Done
            }
            // What these change is in the directory.
            AdminAsk::Kick { .. }
            | AdminAsk::Move { .. }
            | AdminAsk::Gag { .. }
            | AdminAsk::DeleteChannel(_) => AdminAnswer::Done,
            AdminAsk::ServerFacts => AdminAnswer::ServerFacts(ServerFacts {
                name: "Pylon HQ".into(),
                version: "0.0.6".into(),
                started_at_ms: now_ms.saturating_sub(3_000 * MINUTE),
            }),
            AdminAsk::Settings => AdminAnswer::Registration(self.registration),
            AdminAsk::SetRegistration(mode) => {
                self.registration = mode;
                AdminAnswer::Registration(mode)
            }
            AdminAsk::Invites => AdminAnswer::Invites(self.invites.clone()),
            AdminAsk::CreateInvite {
                label,
                expires_in_ms,
                max_uses,
            } => {
                let invite = Invite {
                    id: id.into(),
                    code: format!("NEW-{id}"),
                    label: label.filter(|label| !label.is_empty()),
                    created_by: Some(CLIENT_ME.into()),
                    expires_at_ms: now_ms + expires_in_ms,
                    max_uses,
                    uses: 0,
                    revoked: false,
                };
                self.invites.insert(0, invite.clone());
                AdminAnswer::Invite(invite)
            }
            AdminAsk::RevokeInvite(id) => {
                let Some(invite) = self.invites.iter_mut().find(|held| held.id == id) else {
                    return (Err(request_failed()), news);
                };
                invite.revoked = true;
                AdminAnswer::Done
            }
        };
        (Ok(answer), news)
    }

    pub(super) fn banned_name(&self, client: &ClientId) -> Option<&str> {
        let ban = self.bans.iter().find(|ban| &ban.client == client)?;
        Some(&ban.name)
    }

    fn set_channel(
        &mut self,
        channel: ChannelId,
        change: impl FnOnce(&mut ChannelAdmin),
        news: &mut Vec<ChatEvent>,
    ) {
        let held = self.channels.entry(channel.clone()).or_default();
        change(held);
        news.push(ChatEvent::ChannelAdminChanged {
            channel,
            admin: held.clone(),
        });
    }
}

/// Puts `id` right after another channel, or first.
fn place(directory: &mut Directory, id: &ChannelId, after: Option<&ChannelId>) {
    let channels = &mut directory.channels;
    let Some(from) = channels.iter().position(|held| &held.id == id) else {
        return;
    };
    let moved = channels.remove(from);
    let to = after
        .and_then(|after| channels.iter().position(|held| &held.id == after))
        .map_or(0, |at| at + 1);
    channels.insert(to, moved);
}

/// What a request that was done changes in the list of channels and people. `made`: the channel that
/// came of it. `unbanned`: the name of somebody whose ban was lifted.
pub(super) fn carry_out(
    directory: &mut Directory,
    ask: &AdminAsk,
    made: Option<&ChannelId>,
    unbanned: Option<&str>,
) {
    match ask {
        AdminAsk::Kick { client, .. } => {
            directory.voice.remove(client);
            if let Some(info) = directory.clients.get_mut(client) {
                info.presence = Presence::Offline;
            }
        }
        AdminAsk::Ban { client, .. } => {
            directory.voice.remove(client);
            directory.clients.remove(client);
        }
        AdminAsk::Unban(client) => {
            let back = ClientInfo {
                name: unbanned.unwrap_or("Unknown").to_owned(),
                presence: Presence::Offline,
                avatar: None,
            };
            directory.clients.entry(client.clone()).or_insert(back);
        }
        AdminAsk::Move { client, channel } => match (channel, directory.voice.get_mut(client)) {
            (Some(channel), Some(voice)) => voice.channel = channel.clone(),
            (None, _) => {
                directory.voice.remove(client);
            }
            (Some(_), None) => {}
        },
        AdminAsk::Gag { client, on } => {
            if let Some(voice) = directory.voice.get_mut(client) {
                voice.gagged = *on;
            }
        }
        AdminAsk::CreateChannel { name, after, .. } => {
            let Some(made) = made else { return };
            directory.channels.push(ChannelInfo {
                id: made.clone(),
                name: name.clone(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
                icon: None,
            });
            if after.is_some() {
                place(directory, made, after.as_ref());
            }
        }
        AdminAsk::EditChannel { channel, edit } => match edit {
            ChannelEdit::After(after) => place(directory, channel, after.as_ref()),
            ChannelEdit::Name(name) => {
                let mut channels = directory.channels.iter_mut();
                if let Some(held) = channels.find(|held| &held.id == channel) {
                    held.name.clone_from(name);
                }
            }
            // Every icon becomes the same: what is sent is not kept.
            ChannelEdit::Icon(icon) => {
                let mut channels = directory.channels.iter_mut();
                if let Some(held) = channels.find(|held| &held.id == channel) {
                    held.icon = icon.as_ref().map(|_| CHANNEL_ICON.into());
                }
            }
            _ => {}
        },
        AdminAsk::DeleteChannel(channel) => {
            directory.channels.retain(|held| &held.id != channel);
            directory.voice.retain(|_, voice| &voice.channel != channel);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        time::Instant,
    };

    use pylon_chat_api::{ChatCommand, ChatCore, ChatEventSink};
    use pylon_client_state::{Action, AdminAction};

    use super::*;
    use crate::fixture::{FixtureChat, FixtureCore, apply_fixture};

    enum Said {
        Chat(Box<ChatEvent>),
        Core(pylon_call_api::ClientEvent),
    }

    /// A preset's model with its two cores beside it, as the program joins them.
    struct Joined {
        model: ClientModel,
        chat: FixtureChat,
        said: Arc<Mutex<Vec<Said>>>,
    }

    impl Joined {
        fn on(preset: &str) -> Self {
            let (now, unix_ms) = (Instant::now(), 1_700_000_000_000);
            let mut model = ClientModel::new_at(now, unix_ms);
            apply_fixture(&mut model, preset, now, unix_ms).unwrap();
            let said = Arc::new(Mutex::new(Vec::new()));
            let (of_core, of_chat) = (Arc::clone(&said), Arc::clone(&said));
            let core = FixtureCore::new(
                &model,
                Arc::new(move |event| of_core.lock().unwrap().push(Said::Core(event))),
            );
            let sink: ChatEventSink =
                Arc::new(move |_, event| of_chat.lock().unwrap().push(Said::Chat(Box::new(event))));
            let chat = FixtureChat::new(unix_ms, sink).beside(&model, Arc::new(core));
            Self { model, chat, said }
        }

        fn ask(&mut self, ask: AdminAsk) {
            let action = Action::Admin(AdminAction::Ask(ask));
            let mut asked = self.model.act(action, Instant::now()).chat;
            while !asked.is_empty() {
                for (epoch, command) in asked.drain(..) {
                    if matches!(command, ChatCommand::Admin { .. }) {
                        self.chat.send(epoch, command);
                    }
                }
                let said = std::mem::take(&mut *self.said.lock().unwrap());
                for said in said {
                    let now = Instant::now();
                    asked.extend(match said {
                        Said::Chat(event) => self.model.chat_event(1, *event, now).chat,
                        Said::Core(event) => self.model.event(event, now).chat,
                    });
                }
            }
        }

        fn channels(&self) -> Vec<String> {
            let rows = self.model.channel_rows(Instant::now());
            rows.into_iter().map(|row| row.name).collect()
        }
    }

    #[test]
    fn what_an_administrator_asks_for_is_done_and_everybody_hears_of_it() {
        let mut joined = Joined::on("admin");
        let ana = ClientId::from(CLIENT_ANA);
        let role = ROLE_MODERATOR.into();
        joined.ask(AdminAsk::GiveRole {
            client: ana.clone(),
            role,
            give: true,
        });
        assert_eq!(joined.model.roles_held(&ana).len(), 2);
        joined.ask(AdminAsk::GiveGroup {
            client: ana.clone(),
            group: 305.into(),
            give: false,
        });
        assert_eq!(joined.model.groups_held(&ana).len(), 2);
        joined.ask(AdminAsk::CreateGroup {
            name: "Night owls".into(),
            icon: None,
        });
        assert_eq!(joined.model.admin.groups.len(), 13);

        joined.ask(AdminAsk::CreateChannel {
            name: "Attic".into(),
            user_limit: 3,
            after: Some(CH_GENERAL.into()),
        });
        let channels = ["General", "Attic", "Games", "AFK", "Backstage"];
        assert_eq!(joined.channels(), channels);
        joined.ask(AdminAsk::EditChannel {
            channel: CH_BACKSTAGE.into(),
            edit: ChannelEdit::After(None),
        });
        joined.ask(AdminAsk::DeleteChannel(CH_GAMES.into()));
        let channels = ["Backstage", "General", "Attic", "AFK"];
        assert_eq!(joined.channels(), channels);
    }

    #[test]
    fn a_ban_and_its_end_move_somebody_between_the_lists() {
        let mut joined = Joined::on("admin");
        let ana = ClientId::from(CLIENT_ANA);
        let known = |joined: &Joined| joined.model.core.directory.clients.contains_key(&ana);
        let banned = |joined: &Joined| {
            let banned = joined.model.banned_people().into_iter();
            banned.map(|ban| ban.name.clone()).collect::<Vec<_>>()
        };
        joined.ask(AdminAsk::Ban {
            client: ana.clone(),
            duration_ms: 0,
            reason: None,
        });
        assert!(!known(&joined));
        assert_eq!(banned(&joined), ["ana", "drift", "harsh"]);
        joined.ask(AdminAsk::Unban(ana.clone()));
        assert!(known(&joined));
        assert_eq!(banned(&joined), ["drift", "harsh"]);
        assert_eq!(joined.model.name_of(&ana), "ana");
    }
}
