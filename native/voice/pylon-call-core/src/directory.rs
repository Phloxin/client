// Account-level directory state (`BusSnapshot`, `RingTracker`, and server name) shared across
// idle, joining, in-call, and leaving phases. Builds immutable `pylon_call_api::Directory` and
// `pylon_call_api::Rings` snapshots for UI clients.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use pylon_call_api::{
    ChannelInfo, ChannelKind, ClientInfo, Directory as ApiDirectory,
    IncomingRing as ApiIncomingRing, Presence, Rings as ApiRings, StreamInfo, VoiceChangeReason,
    VoiceInfo,
};
use pylon_voice_signal::{
    Snowflake,
    events::{
        CallRingEnded, Channel, ChannelChat, ChannelType, PresenceStatus, Ready, ReadyRing,
        ReadyStream, VoiceState, VoiceStateChangeReason, VoiceStateUpdate, find_callable_channel,
    },
};
use serde_json::Value;

use crate::{
    event_bus::BusSnapshot,
    rings::{RingNotification, RingTracker},
};

/// Callback invoked whenever the directory snapshot changes.
pub type DirectorySink = Arc<dyn Fn(Arc<ApiDirectory>) + Send + Sync>;

/// Callback invoked whenever the incoming or outgoing DM call rings change.
pub type RingsSink = Arc<dyn Fn(ApiRings) + Send + Sync>;

/// A client's voice channel change captured from a `VoiceStateUpdate` dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceTransition {
    pub client: Snowflake,
    pub from: Option<Snowflake>,
    pub to: Option<Snowflake>,
    pub reason: Option<VoiceChangeReason>,
}

/// Callback invoked whenever a `VoiceStateUpdate` changes a client's voice channel.
pub type VoiceTransitionSink = Arc<dyn Fn(VoiceTransition) + Send + Sync>;

/// Summary of what changed after applying a server event or local ring action to `Directory`.
#[derive(Debug, Default)]
pub struct DirectoryChanges {
    pub directory_changed: bool,
    pub rings_changed: bool,
    pub ring_notes: Vec<RingNotification>,
    pub voice_transition: Option<VoiceTransition>,
}

fn map_voice_change_reason(reason: VoiceStateChangeReason) -> Option<VoiceChangeReason> {
    match reason {
        VoiceStateChangeReason::SelfAction => Some(VoiceChangeReason::SelfAction),
        VoiceStateChangeReason::Moved => Some(VoiceChangeReason::Moved),
        VoiceStateChangeReason::KickedChannel => Some(VoiceChangeReason::KickedChannel),
        VoiceStateChangeReason::KickedServer => Some(VoiceChangeReason::KickedServer),
        VoiceStateChangeReason::Banned => Some(VoiceChangeReason::Banned),
        VoiceStateChangeReason::ConnectionLost => Some(VoiceChangeReason::ConnectionLost),
        VoiceStateChangeReason::ChannelDeleted => Some(VoiceChangeReason::ChannelDeleted),
        VoiceStateChangeReason::Unknown => None,
    }
}

/// Authoritative server directory and DM ring tracker that outlives individual calls.
#[derive(Debug, Clone, Default)]
pub struct Directory {
    server_name: String,
    snapshot: BusSnapshot,
    rings: RingTracker,
    /// The icon of each channel that has one.
    icons: HashMap<Snowflake, String>,
}

impl Directory {
    pub fn new(server_name: impl Into<String>) -> Self {
        Self {
            server_name: server_name.into(),
            snapshot: BusSnapshot::default(),
            rings: RingTracker::new(),
            icons: HashMap::new(),
        }
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Updates the server display name, returning `true` if it changed.
    pub fn set_server_name(&mut self, name: String) -> bool {
        if self.server_name == name {
            return false;
        }
        self.server_name = name;
        true
    }

    pub fn snapshot(&self) -> &BusSnapshot {
        &self.snapshot
    }

    pub fn snapshot_mut(&mut self) -> &mut BusSnapshot {
        &mut self.snapshot
    }

    pub fn rings(&self) -> &RingTracker {
        &self.rings
    }

    pub fn rings_mut(&mut self) -> &mut RingTracker {
        &mut self.rings
    }

    pub fn has_active_rings(&self) -> bool {
        self.rings.has_active()
    }

    pub fn channel(&self, id: &Snowflake) -> Option<&Channel> {
        self.snapshot.channels.get(id)
    }

    pub fn channel_name(&self, id: &Snowflake) -> String {
        self.snapshot
            .channels
            .get(id)
            .map(|ch| ch.name.clone())
            .unwrap_or_default()
    }

    pub fn find_callable_channel(&self, wanted: &str) -> Option<Channel> {
        let channels: Vec<Channel> = self.snapshot.channels.values().cloned().collect();
        find_callable_channel(&channels, wanted).cloned()
    }

    pub fn member_names(&self) -> HashMap<Snowflake, String> {
        self.snapshot
            .clients
            .iter()
            .map(|(id, client)| (id.clone(), client.name.clone()))
            .collect()
    }

    pub fn voice_state(&self, client: &Snowflake) -> Option<&VoiceState> {
        self.snapshot.voice_states.get(client)
    }

    pub fn streams_in_channel(&self, channel: &Snowflake) -> Vec<ReadyStream> {
        self.snapshot
            .streams
            .values()
            .filter(|s| &s.channel_id == channel)
            .cloned()
            .collect()
    }

    /// Replaces the snapshot from an authoritative `Ready` dispatch and reconciles active rings.
    pub fn apply_ready(
        &mut self,
        ready: &Ready,
        snapshot: BusSnapshot,
        now_ms: u64,
        self_channel: Option<&Snowflake>,
    ) -> DirectoryChanges {
        let rings_before = self.build_rings();
        self.icons = snapshot
            .chat
            .channels
            .iter()
            .filter(|channel| !channel.channel_icon.is_empty())
            .map(|channel| (channel.id.clone(), channel.channel_icon.clone()))
            .collect();
        self.snapshot = snapshot;
        let ring_notes = self.rings.apply_ready(&ready.rings, now_ms, self_channel);
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed: true,
            rings_changed,
            ring_notes,
            voice_transition: None,
        }
    }

    /// Applies an incremental `op 3` dispatch to both the snapshot and the ring tracker.
    pub fn apply_dispatch(
        &mut self,
        event: &str,
        data: &Value,
        now_ms: u64,
        self_channel: Option<&Snowflake>,
    ) -> DirectoryChanges {
        let rings_before = self.build_rings();
        let voice_transition = if event == "VoiceStateUpdate" {
            serde_json::from_value::<VoiceStateUpdate>(data.clone())
                .ok()
                .and_then(|upd| {
                    let from = self
                        .snapshot
                        .voice_states
                        .get(&upd.state.client_id)
                        .and_then(|vs| vs.channel_id.clone());
                    let to = upd.state.channel_id;
                    (from != to).then(|| VoiceTransition {
                        client: upd.state.client_id,
                        from,
                        to,
                        reason: upd.reason.and_then(map_voice_change_reason),
                    })
                })
        } else {
            None
        };
        let mut directory_changed = self.snapshot.apply_dispatch_changed(event, data);
        let mut ring_notes = Vec::new();
        match event {
            "ChannelCreated" | "ChannelUpdated" => {
                if let Ok(channel) = serde_json::from_value::<ChannelChat>(data.clone()) {
                    directory_changed |= self.set_icon(channel);
                }
            }
            "CallRinging" => {
                if let Ok(raw) = serde_json::from_value::<ReadyRing>(data.clone())
                    && let Some(note) = self.rings.on_ringing(&raw, now_ms, self_channel)
                {
                    ring_notes.push(note);
                }
            }
            "CallRingEnded" => {
                if let Ok(ended) = serde_json::from_value::<CallRingEnded>(data.clone()) {
                    ring_notes.extend(self.rings.on_ring_ended(&ended));
                }
            }
            "ChannelDeleted" => {
                if let Some(id) = data["id"].as_str().or_else(|| data.as_str())
                    && let Some(sf) = Snowflake::parse(id)
                {
                    self.icons.remove(&sf);
                    ring_notes.extend(self.rings.on_ring_ended(&CallRingEnded {
                        channel_id: sf,
                        reason: "gone".into(),
                    }));
                }
            }
            _ => {}
        }
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed,
            rings_changed,
            ring_notes,
            voice_transition,
        }
    }

    /// Whether that changed it.
    fn set_icon(&mut self, channel: ChannelChat) -> bool {
        if channel.channel_icon.is_empty() {
            return self.icons.remove(&channel.id).is_some();
        }
        let before = self.icons.insert(channel.id, channel.channel_icon.clone());
        before != Some(channel.channel_icon)
    }

    /// Clears any incoming ring for `channel` (answered) and clears outgoing rings for any other
    /// channel.
    pub fn on_joined_channel(&mut self, channel: &Snowflake) -> DirectoryChanges {
        let rings_before = self.build_rings();
        let ring_notes = self.rings.on_joined_channel(channel);
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed: false,
            rings_changed,
            ring_notes,
            voice_transition: None,
        }
    }

    /// Records outgoing ring recipients for `channel`.
    pub fn start_outgoing_ring(
        &mut self,
        channel: Snowflake,
        recipients: &[Snowflake],
        now_ms: u64,
    ) -> DirectoryChanges {
        let rings_before = self.build_rings();
        let ring_notes = self
            .rings
            .start_outgoing(channel, recipients, now_ms)
            .into_iter()
            .collect();
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed: false,
            rings_changed,
            ring_notes,
            voice_transition: None,
        }
    }

    /// Marks an incoming ring as declined locally before the REST call completes.
    pub fn decline_ring(&mut self, channel: &Snowflake) -> DirectoryChanges {
        let rings_before = self.build_rings();
        let ring_notes = self.rings.on_ring_ended(&CallRingEnded {
            channel_id: channel.clone(),
            reason: "declined".into(),
        });
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed: false,
            rings_changed,
            ring_notes,
            voice_transition: None,
        }
    }

    /// Settles outgoing rings for peers who joined `self_channel` or whose TTL elapsed.
    pub fn settle_outgoing(
        &mut self,
        in_call_ids: &BTreeSet<Snowflake>,
        now_ms: u64,
    ) -> DirectoryChanges {
        let rings_before = self.build_rings();
        let ring_notes = self
            .rings
            .settle_outgoing(in_call_ids, now_ms)
            .into_iter()
            .collect();
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed: false,
            rings_changed,
            ring_notes,
            voice_transition: None,
        }
    }

    /// Periodic 1-second expiry tick for incoming and outgoing rings.
    pub fn tick_rings(
        &mut self,
        in_call_ids: &BTreeSet<Snowflake>,
        now_ms: u64,
    ) -> DirectoryChanges {
        let rings_before = self.build_rings();
        let ring_notes = self.rings.tick_expire(in_call_ids, now_ms);
        let rings_changed = self.build_rings() != rings_before;
        DirectoryChanges {
            directory_changed: false,
            rings_changed,
            ring_notes,
            voice_transition: None,
        }
    }

    /// Builds an immutable `pylon_call_api::Directory` slice from the current snapshot.
    ///
    /// Channels are filtered to callable kinds (`Voice` and `Dm`) and ordered by `(position, id)`.
    /// Empty avatar strings are normalized to `None`. Streams from all visible channels are
    /// included in deterministic order.
    pub fn build(&self) -> Arc<ApiDirectory> {
        let mut raw_channels: Vec<&Channel> = self
            .snapshot
            .channels
            .values()
            .filter(|ch| ch.is_callable())
            .collect();
        raw_channels.sort_by(|a, b| {
            a.position
                .unwrap_or(u32::MAX)
                .cmp(&b.position.unwrap_or(u32::MAX))
                .then_with(|| {
                    a.id.as_u64()
                        .unwrap_or(u64::MAX)
                        .cmp(&b.id.as_u64().unwrap_or(u64::MAX))
                })
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        let channels = raw_channels
            .into_iter()
            .map(|ch| ChannelInfo {
                id: ch.id.clone(),
                name: ch.name.clone(),
                kind: match ch.channel_type {
                    ChannelType::Voice => ChannelKind::Voice,
                    ChannelType::Dm => ChannelKind::Direct,
                    ChannelType::Thread | ChannelType::PrivateThread => unreachable!(),
                },
                participants: ch.participant_ids.clone(),
                icon: self.icons.get(&ch.id).cloned(),
            })
            .collect();

        let clients: BTreeMap<Snowflake, ClientInfo> = self
            .snapshot
            .clients
            .iter()
            .map(|(id, client)| {
                let presence = self
                    .snapshot
                    .presences
                    .get(id)
                    .copied()
                    .map(map_presence)
                    .unwrap_or(Presence::Offline);
                let avatar = client
                    .avatar
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                (
                    id.clone(),
                    ClientInfo {
                        name: client.name.clone(),
                        presence,
                        avatar,
                    },
                )
            })
            .collect();

        let voice: BTreeMap<Snowflake, VoiceInfo> = self
            .snapshot
            .voice_states
            .iter()
            .filter_map(|(id, vs)| {
                let channel = vs.channel_id.clone()?;
                Some((
                    id.clone(),
                    VoiceInfo {
                        channel,
                        muted: vs.self_mute,
                        deafened: vs.self_deaf,
                        gagged: vs.server_mute,
                        server_deafened: vs.server_deaf,
                        connected: vs.connected,
                    },
                ))
            })
            .collect();

        let mut streams: Vec<StreamInfo> = self
            .snapshot
            .streams
            .values()
            .map(|s| StreamInfo {
                key: s.stream_key.clone(),
                owner: s.owner.clone(),
                channel: s.channel_id.clone(),
                viewers: s.viewers.clone(),
            })
            .collect();
        streams.sort_by(|a, b| {
            a.channel
                .cmp(&b.channel)
                .then_with(|| a.owner.cmp(&b.owner))
                .then_with(|| a.key.cmp(&b.key))
        });

        Arc::new(ApiDirectory {
            server_name: self.server_name.clone(),
            channels,
            clients,
            voice,
            streams,
        })
    }

    /// Builds a `pylon_call_api::Rings` slice from the current ring tracker state.
    pub fn build_rings(&self) -> ApiRings {
        let incoming = self
            .rings
            .incoming()
            .into_iter()
            .map(|r| ApiIncomingRing {
                channel: r.channel_id,
                caller: r.caller_id,
                deadline_unix_ms: r.deadline_ms,
            })
            .collect();
        let outgoing = self
            .rings
            .outgoing_channel()
            .cloned()
            .map(|ch| (ch, self.rings.outgoing_recipients()))
            .filter(|(_, recipients)| !recipients.is_empty());
        ApiRings { incoming, outgoing }
    }
}

fn map_presence(status: PresenceStatus) -> Presence {
    match status {
        PresenceStatus::Online => Presence::Online,
        PresenceStatus::Away => Presence::Away,
        PresenceStatus::DoNotDisturb => Presence::DoNotDisturb,
        PresenceStatus::Offline => Presence::Offline,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sf(s: &str) -> Snowflake {
        Snowflake::parse(s).unwrap()
    }

    #[test]
    fn directory_orders_channels_by_position_then_id_normalizes_avatars_and_keeps_all_streams() {
        let ready: Ready = serde_json::from_value(json!({
            "clients": [
                { "id": "1", "name": "alice", "avatar": "/files/avatars/1/a.png" },
                { "id": "2", "name": "bob", "avatar": "" },
                { "id": "3", "name": "carol" }
            ],
            "presences": [
                { "client_id": "1", "status": "online" },
                { "client_id": "2", "status": "away" }
            ],
            "voice_states": [
                { "client_id": "1", "channel_id": "100", "self_mute": true, "self_deaf": false, "server_mute": false, "server_deaf": false, "connected": true }
            ],
            "channels": [
                { "id": "50", "name": "general-thread", "type": "thread", "position": 0 },
                { "id": "200", "name": "Second", "type": "voice", "position": 2 },
                { "id": "100", "name": "First-B", "type": "voice", "position": 1 },
                { "id": "99", "name": "First-A", "type": "voice", "position": 1 },
                { "id": "300", "name": "dm", "type": "dm", "participant_ids": ["1", "2"] }
            ],
            "streams": [
                { "stream_key": "s2", "owner": "2", "channel_id": "200", "viewers": ["3"] },
                { "stream_key": "s1", "owner": "1", "channel_id": "100", "viewers": [] }
            ],
            "rings": [
                { "channel_id": "300", "caller_id": "2", "deadline": 60_000 }
            ]
        }))
        .unwrap();

        let mut dir = Directory::new("My Server");
        let snap = BusSnapshot::from_ready(&ready);
        let changes = dir.apply_ready(&ready, snap, 10_000, None);
        assert!(changes.directory_changed);
        assert!(changes.rings_changed);
        assert_eq!(changes.ring_notes.len(), 1);

        let built = dir.build();
        assert_eq!(built.server_name, "My Server");
        // Threads excluded; voice channels sorted by (position, numeric id), then DMs with position None.
        let ch_ids: Vec<&str> = built.channels.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ch_ids, vec!["99", "100", "200", "300"]);
        assert_eq!(built.channels[0].kind, ChannelKind::Voice);
        assert_eq!(built.channels[3].kind, ChannelKind::Direct);
        assert_eq!(built.channels[3].participants, vec![sf("1"), sf("2")]);

        // Avatar normalization and presence lookup.
        assert_eq!(
            built.clients[&sf("1")].avatar.as_deref(),
            Some("/files/avatars/1/a.png")
        );
        assert_eq!(built.clients[&sf("1")].presence, Presence::Online);
        assert_eq!(built.clients[&sf("2")].avatar, None);
        assert_eq!(built.clients[&sf("2")].presence, Presence::Away);
        assert_eq!(built.clients[&sf("3")].avatar, None);
        assert_eq!(built.clients[&sf("3")].presence, Presence::Offline);

        // Voice states and streams across all channels.
        assert_eq!(built.voice[&sf("1")].channel, sf("100"));
        assert!(built.voice[&sf("1")].muted);
        assert!(built.voice[&sf("1")].connected);
        assert_eq!(built.streams.len(), 2);

        // Rings slice populated.
        let rings = dir.build_rings();
        assert_eq!(rings.incoming.len(), 1);
        assert_eq!(rings.incoming[0].channel, sf("300"));
        assert_eq!(rings.incoming[0].caller, sf("2"));
        assert_eq!(rings.incoming[0].deadline_unix_ms, 60_000);
        assert!(rings.outgoing.is_none());
    }

    #[test]
    fn directory_applies_presence_avatar_kick_and_ban_dispatches() {
        let ready: Ready = serde_json::from_value(json!({
            "clients": [
                { "id": "1", "name": "alice", "avatar": "/files/avatars/1/old.png" },
                { "id": "2", "name": "bob", "avatar": "" }
            ],
            "presences": [
                { "client_id": "1", "status": "online" },
                { "client_id": "2", "status": "online" }
            ],
            "voice_states": [
                { "client_id": "1", "channel_id": "10", "self_mute": false, "self_deaf": false, "server_mute": false, "server_deaf": false, "connected": true },
                { "client_id": "2", "channel_id": "10", "self_mute": false, "self_deaf": false, "server_mute": false, "server_deaf": false, "connected": true }
            ],
            "channels": [{ "id": "10", "name": "Lobby", "type": "voice", "position": 0 }]
        }))
        .unwrap();

        let mut dir = Directory::new("Srv");
        dir.apply_ready(&ready, BusSnapshot::from_ready(&ready), 1_000, None);

        let c1 = dir.apply_dispatch(
            "ClientModified",
            &json!({ "id": "1", "name": "alice", "avatar": "/files/avatars/1/new.png" }),
            2_000,
            None,
        );
        assert!(c1.directory_changed);
        assert_eq!(
            dir.build().clients[&sf("1")].avatar.as_deref(),
            Some("/files/avatars/1/new.png")
        );

        let c2 = dir.apply_dispatch(
            "PresenceUpdate",
            &json!({ "client_id": "1", "status": "do_not_disturb" }),
            3_000,
            None,
        );
        assert!(c2.directory_changed);
        assert_eq!(
            dir.build().clients[&sf("1")].presence,
            Presence::DoNotDisturb
        );

        let c3 = dir.apply_dispatch(
            "ClientKicked",
            &json!({ "client": { "id": "1", "name": "alice" }, "reason": "bye" }),
            4_000,
            None,
        );
        assert!(c3.directory_changed);
        let after_kick = dir.build();
        assert!(after_kick.clients.contains_key(&sf("1")));
        assert_eq!(after_kick.clients[&sf("1")].presence, Presence::Offline);
        assert!(!after_kick.voice.contains_key(&sf("1")));

        let c4 = dir.apply_dispatch(
            "ClientBanned",
            &json!({ "client": { "id": "2", "name": "bob" }, "expires_at": null, "reason": "spam" }),
            5_000,
            None,
        );
        assert!(c4.directory_changed);
        let after_ban = dir.build();
        assert!(!after_ban.clients.contains_key(&sf("2")));
        assert!(!after_ban.voice.contains_key(&sf("2")));
    }

    #[test]
    fn a_channels_icon_comes_with_ready_and_changes_with_the_channel() {
        let data = json!({
            "clients": [],
            "voice_states": [],
            "channels": [
                { "id": "10", "name": "Lobby", "type": "voice", "position": 0, "channel_icon": "/files/icons/10/a.png" },
                { "id": "20", "name": "Games", "type": "voice", "position": 1, "channel_icon": "" }
            ]
        });
        let ready: Ready = serde_json::from_value(data.clone()).unwrap();
        let mut snapshot = BusSnapshot::from_ready(&ready);
        snapshot.chat = Arc::new(serde_json::from_value(data).unwrap());
        let mut dir = Directory::new("Srv");
        dir.apply_ready(&ready, snapshot, 1_000, None);
        let icons = |dir: &Directory| -> Vec<Option<String>> {
            dir.build()
                .channels
                .iter()
                .map(|c| c.icon.clone())
                .collect()
        };
        assert_eq!(icons(&dir), [Some("/files/icons/10/a.png".into()), None]);

        let mut update = |event: &str, id: &str, position: u32, icon: &str| {
            let name = if id == "10" { "Lobby" } else { "Games" };
            let data = json!({ "id": id, "name": name, "type": "voice", "position": position, "channel_icon": icon });
            let changed = dir
                .apply_dispatch(event, &data, 2_000, None)
                .directory_changed;
            (changed, icons(&dir))
        };
        let (a, b) = ("/files/icons/10/b.png", "/files/icons/20/c.png");
        // The icon alone is a change, and the same one again is none.
        assert_eq!(
            update("ChannelUpdated", "10", 0, a),
            (true, vec![Some(a.into()), None])
        );
        assert!(!update("ChannelUpdated", "10", 0, a).0);
        assert_eq!(
            update("ChannelCreated", "20", 1, b),
            (true, vec![Some(a.into()), Some(b.into())])
        );
        assert_eq!(
            update("ChannelUpdated", "10", 0, ""),
            (true, vec![None, Some(b.into())])
        );
    }
}
