//! What comes in on the event socket, as chat events.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use pylon_activities_api::rooms::rooms_from_ready;
use pylon_call_core::{AccountSession, BusEvent, BusSnapshot};
use pylon_chat_api::{
    ActivityRoomClosed, ActivityRoomUpdate, ChannelAdmin, ChannelId, ChatEvent, ClientId,
    ProfileExtra, Tags,
};
use pylon_voice_signal::events::{
    ChannelChat, Client, ClientBanned, ClientKicked, ClientProfile, ErrorData, EventFrame,
    PresenceUpdate, Ready, ReadyReadState, op,
};
use serde::Deserialize;
use serde_json::Value;
use tracing::{debug, warn};

use crate::{
    polls::read_interactable,
    presence::NONCE_PREFIX,
    roster::{channel_admin, group, tags},
    wire::{
        WireBanLifted, WireChannelRef, WireEmoji, WireInteractableUpdate, WireMessage,
        WireMessageDeleted, WireReactionChange, WireRoomOpened, WireTyping, WireViewerState,
        WireViewerUpdate,
    },
};

pub(crate) struct Intake {
    /// The session's account, which knows the server's clock.
    account: AccountSession,
    /// The server's address, for links that open without an account.
    base: Arc<str>,
    /// Everybody's, because the server tells the About me and the rest apart from each other.
    extras: HashMap<ClientId, ProfileExtra>,
    /// The roles and groups, and the channel settings, that the interface was told of and that hold
    /// something. What is missing here holds nothing there.
    tags: HashMap<ClientId, Tags>,
    channels: HashMap<ChannelId, ChannelAdmin>,
    since_resumed: SinceResumed,
}

/// Whom the event socket told of since it last resumed: that is newer than an answer to a request
/// made then.
#[derive(Default)]
struct SinceResumed {
    presence: HashSet<ClientId>,
    joined: HashSet<ClientId>,
    gone: HashSet<ClientId>,
}

impl Intake {
    pub fn new(account: AccountSession) -> Self {
        Self {
            base: Arc::from(account.api_base()),
            account,
            extras: HashMap::new(),
            tags: HashMap::new(),
            channels: HashMap::new(),
            since_resumed: SinceResumed::default(),
        }
    }

    /// `unreadable` holds the kinds of dispatch that were already warned about.
    pub fn hear(&mut self, event: BusEvent, unreadable: &mut HashSet<String>) -> Vec<ChatEvent> {
        match event {
            BusEvent::Connected { .. } => {
                self.since_resumed = SinceResumed::default();
                Vec::new()
            }
            BusEvent::Ready {
                ready,
                was_resync,
                snapshot,
            } => {
                let chat = self.ready(&ready, &snapshot, was_resync);
                [Some(chat), self.roster(&snapshot)]
                    .into_iter()
                    .flatten()
                    .collect()
            }
            BusEvent::Frame(frame) if frame.op == op::ERROR => {
                refusal(&frame).into_iter().collect()
            }
            BusEvent::Frame(EventFrame {
                op: op::DISPATCH,
                event: Some(kind),
                data,
                ..
            }) => self.dispatch(&kind, &data).unwrap_or_else(|error| {
                if unreadable.insert(kind.clone()) {
                    // Up to the first quotation mark: after it the error quotes the data, which
                    // may be what somebody wrote.
                    let error = error.to_string();
                    let error = error.split('"').next().unwrap_or_default();
                    warn!(
                        kind,
                        error, "a dispatch does not read; more of its kind are not logged"
                    );
                }
                Vec::new()
            }),
            _ => Vec::new(),
        }
    }

    fn ready(&mut self, ready: &Ready, snapshot: &BusSnapshot, was_resync: bool) -> ChatEvent {
        let chat = &snapshot.chat;
        self.extras = ready
            .clients
            .iter()
            .map(|client| (client.id.clone(), ProfileExtra::default()))
            .collect();
        for client in &chat.clients {
            self.extras.entry(client.id.clone()).or_default().about = client.about.clone();
        }
        for presence in &ready.presences {
            set_presence(
                self.extras.entry(presence.client_id.clone()).or_default(),
                presence,
            );
        }
        ChatEvent::ReadyChat {
            was_resync,
            read_states: chat
                .read_states
                .iter()
                .map(|it| {
                    let read = it.last_acknowledged_message_id.clone();
                    (it.channel_id.clone(), read)
                })
                .collect(),
            channel_last_message: chat
                .channels
                .iter()
                .map(|it| (it.id.clone(), it.last_message_id.clone()))
                .collect(),
            extras: self.everybodys(),
            rooms: rooms_from_ready(&chat.rooms),
            server_clock_offset_ms: self.account.server_clock_offset_ms(),
        }
    }

    /// Everybody's roles and groups and every channel's settings, when there is something in them
    /// or something that was told is gone.
    fn roster(&mut self, snapshot: &BusSnapshot) -> Option<ChatEvent> {
        let chat = &snapshot.chat;
        let clients: BTreeMap<ClientId, Tags> = chat
            .clients
            .iter()
            .map(|client| (client.id.clone(), tags(&client.role_ids, &client.vanity)))
            .collect();
        let channels: BTreeMap<ChannelId, ChannelAdmin> = chat
            .channels
            .iter()
            .map(|channel| (channel.id.clone(), channel_admin(channel)))
            .collect();
        let held = !self.tags.is_empty() || !self.channels.is_empty();
        self.tags = holding_something(&clients);
        self.channels = holding_something(&channels);
        let tells = held || !self.tags.is_empty() || !self.channels.is_empty();
        tells.then_some(ChatEvent::RosterReady {
            tags: clients,
            channels,
        })
    }

    fn everybodys(&self) -> BTreeMap<ClientId, ProfileExtra> {
        self.extras
            .iter()
            .map(|(client, extra)| (client.clone(), extra.clone()))
            .collect()
    }

    /// Takes in everybody's presence as it was fetched after the event socket resumed.
    pub fn synced(&mut self, presences: Vec<PresenceUpdate>) -> ChatEvent {
        let since = &self.since_resumed;
        let listed: HashSet<&ClientId> = presences.iter().map(|it| &it.client_id).collect();
        self.extras.retain(|client, _| {
            listed.contains(client)
                || since.presence.contains(client)
                || since.joined.contains(client)
        });
        for presence in &presences {
            let client = &presence.client_id;
            if !since.presence.contains(client) && !since.gone.contains(client) {
                set_presence(self.extras.entry(client.clone()).or_default(), presence);
            }
        }
        ChatEvent::ExtrasSynced(self.everybodys())
    }

    fn dispatch(&mut self, kind: &str, data: &Value) -> Result<Vec<ChatEvent>, serde_json::Error> {
        let event = match kind {
            "MessageCreated" => {
                ChatEvent::MessageCreated(WireMessage::deserialize(data)?.into_message(&self.base))
            }
            "MessageUpdated" => {
                let message = WireMessage::deserialize(data)?.into_message(&self.base);
                ChatEvent::MessageUpdated {
                    channel: message.channel_id.clone(),
                    message,
                }
            }
            "MessageDeleted" => {
                let deleted = WireMessageDeleted::deserialize(data)?;
                ChatEvent::MessageDeleted {
                    channel: deleted.channel_id,
                    message_id: deleted.id,
                    last_message_id: deleted.last_message_id,
                }
            }
            "ReactionAdded" | "ReactionRemoved" => {
                let change = WireReactionChange::deserialize(data)?;
                let WireEmoji::Basic { value } = change.emoji else {
                    return Ok(Vec::new());
                };
                ChatEvent::ReactionChanged {
                    channel: change.channel_id,
                    message_id: change.message_id,
                    emoji: value,
                    client: change.user_id,
                    added: kind == "ReactionAdded",
                }
            }
            "ReadStateUpdated" => {
                let state = ReadyReadState::deserialize(data)?;
                ChatEvent::ReadStateUpdated {
                    channel: state.channel_id,
                    last_acknowledged_message_id: state.last_acknowledged_message_id,
                }
            }
            "TypingStarted" => {
                let typing = WireTyping::deserialize(data)?;
                ChatEvent::TypingStarted {
                    channel: typing.channel_id,
                    client: typing.client_id,
                    at_unix_ms: unix_now_ms(),
                }
            }
            "ChannelCreated" | "ChannelUpdated" => {
                let channel = ChannelChat::deserialize(data)?;
                let admin = self.channel_changed(&channel);
                let updated = ChatEvent::ChannelUpdated {
                    channel: channel.id,
                    created: kind == "ChannelCreated",
                    last_message_id: channel.last_message_id,
                };
                return Ok([Some(updated), admin].into_iter().flatten().collect());
            }
            "ChannelDeleted" => {
                self.channels.remove(&WireChannelRef::deserialize(data)?.id);
                return Ok(Vec::new());
            }
            "NewUser" => {
                let client = Client::deserialize(data)?;
                let profile = ClientProfile::deserialize(data)?;
                self.since_resumed.gone.remove(&client.id);
                self.since_resumed.joined.insert(client.id.clone());
                let joined = ChatEvent::NewUserJoined {
                    client: client.id.clone(),
                    name: client.name,
                    at_unix_ms: unix_now_ms(),
                };
                let tags = self.tags_changed(&profile);
                let extra = self.extras.entry(client.id.clone()).or_default();
                extra.about = profile.about;
                let extra = extra.clone();
                let client = client.id;
                let changed = ChatEvent::ExtraChanged { client, extra };
                return Ok([Some(joined), Some(changed), tags]
                    .into_iter()
                    .flatten()
                    .collect());
            }
            "ClientModified" => {
                let profile = ClientProfile::deserialize(data)?;
                let tags = self.tags_changed(&profile);
                let mut events = self.change(profile.id, |extra| extra.about = profile.about);
                events.extend(tags);
                return Ok(events);
            }
            "PresenceUpdate" => {
                let presence = PresenceUpdate::deserialize(data)?;
                let client = presence.client_id.clone();
                self.since_resumed.presence.insert(client.clone());
                return Ok(self.change(client, |extra| set_presence(extra, &presence)));
            }
            "ClientKicked" => {
                let kicked = ClientKicked::deserialize(data)?;
                ChatEvent::MemberKicked {
                    client: kicked.client.id,
                    name: kicked.client.name,
                    reason: kicked.reason,
                    at_unix_ms: unix_now_ms(),
                }
            }
            "ClientBanned" => {
                let banned = ClientBanned::deserialize(data)?;
                self.forget(&banned.client.id);
                ChatEvent::MemberBanned {
                    client: banned.client.id,
                    name: banned.client.name,
                    reason: banned.reason,
                    at_unix_ms: unix_now_ms(),
                }
            }
            "ClientRemoved" => {
                self.forget(&ClientProfile::deserialize(data)?.id);
                return Ok(Vec::new());
            }
            "ClientBanRemoved" => {
                let lifted = WireBanLifted::deserialize(data)?;
                ChatEvent::BanLifted(lifted.client.id)
            }
            "VanityCreated" | "VanityDeleted" => match group(data) {
                Some(group) => ChatEvent::GroupChanged {
                    group,
                    gone: kind == "VanityDeleted",
                },
                // A kind of thing that is carried for show which this client does not know.
                None => return Ok(Vec::new()),
            },
            "InteractableUpdated" => {
                let update = WireInteractableUpdate::deserialize(data)?;
                match read_interactable(&update.interactable) {
                    Some(poll) => ChatEvent::PollChanged {
                        channel: update.channel_id,
                        message: update.message_id,
                        poll,
                    },
                    None => return Ok(Vec::new()),
                }
            }
            "InteractableViewerUpdated" => {
                let update = WireViewerUpdate::deserialize(data)?;
                match update.state {
                    WireViewerState::Poll { my_answer_ids } => ChatEvent::PollMine {
                        channel: update.channel_id,
                        message: update.message_id,
                        generation: update.generation,
                        answers: my_answer_ids,
                    },
                    WireViewerState::Other => return Ok(Vec::new()),
                }
            }
            "ActivityRoomOpened" => {
                ChatEvent::ActivityRoomOpened(WireRoomOpened::deserialize(data)?.room)
            }
            "ActivityRoomUpdated" => {
                ChatEvent::ActivityRoomUpdated(ActivityRoomUpdate::deserialize(data)?)
            }
            "ActivityRoomClosed" => {
                ChatEvent::ActivityRoomClosed(ActivityRoomClosed::deserialize(data)?)
            }
            // Most are the call core's.
            _ => return Ok(Vec::new()),
        };
        Ok(vec![event])
    }

    /// Takes in somebody's roles and groups, which a profile always carries whole.
    fn tags_changed(&mut self, profile: &ClientProfile) -> Option<ChatEvent> {
        let client = profile.id.clone();
        let tags = tags(&profile.role_ids, &profile.vanity);
        let changed = put_something(&mut self.tags, client.clone(), tags.clone());
        changed.then_some(ChatEvent::TagsChanged { client, tags })
    }

    fn channel_changed(&mut self, channel: &ChannelChat) -> Option<ChatEvent> {
        let id = channel.id.clone();
        let admin = channel_admin(channel);
        let changed = put_something(&mut self.channels, id.clone(), admin.clone());
        changed.then_some(ChatEvent::ChannelAdminChanged { channel: id, admin })
    }

    /// Tells of it when it changed anything, or the client is new here.
    fn change(
        &mut self,
        client: ClientId,
        change: impl FnOnce(&mut ProfileExtra),
    ) -> Vec<ChatEvent> {
        let before = self.extras.get(&client).cloned();
        let extra = self.extras.entry(client.clone()).or_default();
        change(extra);
        if before.as_ref() == Some(extra) {
            return Vec::new();
        }
        let extra = extra.clone();
        vec![ChatEvent::ExtraChanged { client, extra }]
    }

    fn forget(&mut self, client: &ClientId) {
        self.extras.remove(client);
        self.tags.remove(client);
        self.since_resumed.presence.remove(client);
        self.since_resumed.joined.remove(client);
        self.since_resumed.gone.insert(client.clone());
    }
}

/// Those entries that hold something.
fn holding_something<K, V>(all: &BTreeMap<K, V>) -> HashMap<K, V>
where
    K: Clone + Eq + std::hash::Hash,
    V: Clone + Default + PartialEq,
{
    all.iter()
        .filter(|(_, value)| **value != V::default())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Keeps `value` for `key`, where holding nothing is the same as not being there, and says whether
/// that changed anything.
fn put_something<K, V>(held: &mut HashMap<K, V>, key: K, value: V) -> bool
where
    K: Eq + std::hash::Hash,
    V: Default + PartialEq,
{
    if value == V::default() {
        return held.remove(&key).is_some();
    }
    let changed = held.get(&key) != Some(&value);
    held.insert(key, value);
    changed
}

/// Everything but the About me, which presence does not tell.
fn set_presence(extra: &mut ProfileExtra, presence: &PresenceUpdate) {
    let known = |text: &str| Some(text.to_owned()).filter(|it| !it.is_empty() && it != "unknown");
    *extra = ProfileExtra {
        about: extra.about.take(),
        status_message: presence.status_message.clone(),
        status_expires_at_ms: presence.status_expires_at,
        last_seen_ms: presence.last_seen,
        version: known(&presence.client_type.version),
        device: known(&presence.client_type.device),
    };
}

/// An op 0 that answers a frame of ours. All others are the call core's.
fn refusal(frame: &EventFrame) -> Option<ChatEvent> {
    if !frame.nonce.as_ref()?.starts_with(NONCE_PREFIX) {
        return None;
    }
    let Ok(error) = ErrorData::deserialize(&frame.data) else {
        warn!("a refusal of the event socket does not read");
        return None;
    };
    debug!(op = error.op, code = error.code, "the event socket refused");
    Some(match error.op {
        Some(op::PRESENCE_UPDATE) => ChatEvent::PresenceFailed {
            message: error.message,
        },
        _ => ChatEvent::ServerError {
            code: error.code,
            message: error.message,
        },
    })
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}
