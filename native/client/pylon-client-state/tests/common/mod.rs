#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pylon_call_api::{
    AccountState, CallPhase, CallState, ChannelId, ChannelInfo, ChannelKind, ClientCommand,
    ClientCore, ClientEvent, ClientId, ClientInfo, Cue, Directory, EventLink, Presence,
    RemoteVideo, ShareState, SinkId, Snowflake, TileKey, VideoSource, VoiceInfo, WatchState,
};
use pylon_client_state::{Action, ClientModel, HostChange, Outcome, StoredFiles};

/// Test double implementing `ClientCore` that records every command sent to it.
#[derive(Default)]
pub struct RecordingCore {
    commands: Mutex<Vec<ClientCommand>>,
}

impl RecordingCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take(&self) -> Vec<ClientCommand> {
        std::mem::take(&mut *self.commands.lock().unwrap())
    }

    pub fn all(&self) -> Vec<ClientCommand> {
        self.commands.lock().unwrap().clone()
    }

    pub fn cues(&self) -> Vec<Cue> {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter_map(|cmd| match cmd {
                ClientCommand::PlayCue(c) => Some(*c),
                _ => None,
            })
            .collect()
    }
}

impl ClientCore for RecordingCore {
    fn send(&self, command: ClientCommand) {
        self.commands.lock().unwrap().push(command);
    }
}

/// Test driver combining `ClientModel`, `RecordingCore`, and explicit deterministic clocks.
pub struct Harness {
    pub model: ClientModel,
    pub core: RecordingCore,
    pub now: Instant,
    pub unix_ms: u64,
}

impl Harness {
    pub fn new() -> Self {
        let now = Instant::now();
        let unix_ms = 1_700_000_000_000;
        let mut model = ClientModel::new_at(now, unix_ms);
        // As the program does before the first event; the first title and tray go out with it.
        model.load(StoredFiles::default(), now);
        Self {
            model,
            core: RecordingCore::new(),
            now,
            unix_ms,
        }
    }

    pub fn advance(&mut self, delta: Duration) {
        self.now += delta;
        self.unix_ms += delta.as_millis() as u64;
    }

    pub fn event(&mut self, ev: ClientEvent) -> Outcome {
        let out = self.model.event(ev, self.now);
        for cmd in &out.commands {
            self.core.send(cmd.clone());
        }
        out
    }

    pub fn host(&mut self, change: HostChange) -> Outcome {
        let out = self.model.host(change, self.now);
        for cmd in &out.commands {
            self.core.send(cmd.clone());
        }
        out
    }

    pub fn act(&mut self, action: Action) -> Outcome {
        let out = self.model.act(action, self.now);
        for cmd in &out.commands {
            self.core.send(cmd.clone());
        }
        out
    }

    pub fn tick(&mut self) -> Outcome {
        let out = self.model.tick(self.now, self.unix_ms);
        for cmd in &out.commands {
            self.core.send(cmd.clone());
        }
        out
    }

    pub fn sign_in_online(&mut self, me: ClientId, server: &str) -> Outcome {
        self.event(ClientEvent::Account(AccountState::Online {
            me,
            server: server.into(),
            link: EventLink::Connected,
        }))
    }

    pub fn connect_call(&mut self, channel: ChannelId) -> Outcome {
        self.event(ClientEvent::Call(CallState {
            phase: CallPhase::Connected { channel },
            muted: self.model.core.call.muted,
            deafened: self.model.core.call.deafened,
            gagged: self.model.core.call.gagged,
            server_deafened: self.model.core.call.server_deafened,
            ended: None,
        }))
    }
}

pub fn id(n: u64) -> Snowflake {
    Snowflake::from(n)
}

pub fn tile(client: u64, source: VideoSource) -> TileKey {
    TileKey {
        client: id(client),
        source,
    }
}

pub fn screen(client: u64) -> TileKey {
    tile(client, VideoSource::Screen)
}

pub fn camera(client: u64) -> TileKey {
    tile(client, VideoSource::Camera)
}

pub fn remote_video(client: u64, source: VideoSource, watch: WatchState) -> RemoteVideo {
    let sink = match watch {
        WatchState::Yes => Some(SinkId(
            client * 10 + if source == VideoSource::Screen { 1 } else { 2 },
        )),
        _ => None,
    };
    RemoteVideo {
        tile: tile(client, source),
        stream: None,
        paused: false,
        watch,
        sink,
        codec: Some("H264".into()),
    }
}

pub fn live_share(preview_id: Option<u64>, paused: bool) -> ShareState {
    ShareState::Live {
        paused,
        options: None,
        preview: preview_id.map(|n| SinkId((1_u64 << 32) + n)),
        codec: "H264".into(),
        hardware: true,
        width: 1920,
        height: 1080,
    }
}

pub fn client_info(name: &str, presence: Presence) -> ClientInfo {
    ClientInfo {
        name: name.into(),
        presence,
        avatar: None,
    }
}

pub fn client_info_with_avatar(name: &str, presence: Presence, avatar: &str) -> ClientInfo {
    ClientInfo {
        name: name.into(),
        presence,
        avatar: Some(avatar.into()),
    }
}

pub fn voice_info(channel: ChannelId) -> VoiceInfo {
    VoiceInfo {
        channel,
        muted: false,
        deafened: false,
        gagged: false,
        server_deafened: false,
        connected: true,
    }
}

pub fn voice_channel(ch: u64, name: &str) -> ChannelInfo {
    ChannelInfo {
        id: id(ch),
        name: name.into(),
        kind: ChannelKind::Voice,
        participants: Vec::new(),
        icon: None,
    }
}

pub fn dm_channel(ch: u64, participants: &[u64]) -> ChannelInfo {
    ChannelInfo {
        id: id(ch),
        name: String::new(),
        kind: ChannelKind::Direct,
        participants: participants.iter().copied().map(id).collect(),
        icon: None,
    }
}

pub fn sample_directory() -> Arc<Directory> {
    let mut clients = BTreeMap::new();
    clients.insert(id(1), client_info("Chris", Presence::Online));
    clients.insert(id(2), client_info("Mia", Presence::Online));
    clients.insert(id(3), client_info("Ana", Presence::Away));
    clients.insert(id(4), client_info("Ben", Presence::Offline));

    Arc::new(Directory {
        server_name: "Pylon HQ".into(),
        channels: vec![
            voice_channel(100, "General"),
            voice_channel(101, "Games"),
            dm_channel(200, &[1, 2]),
            dm_channel(201, &[1, 2, 3]),
        ],
        clients,
        voice: BTreeMap::new(),
        streams: Vec::new(),
    })
}

pub fn cues_from(cmds: &[ClientCommand]) -> Vec<Cue> {
    cmds.iter()
        .filter_map(|c| match c {
            ClientCommand::PlayCue(cue) => Some(*cue),
            _ => None,
        })
        .collect()
}
