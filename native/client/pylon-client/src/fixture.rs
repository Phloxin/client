// Built-in and file-backed fixtures for rendering `pylon-client` headlessly without a live core.

use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::Instant};

use pylon_call_api::{
    AccountState, AppearanceSettings, CallPhase, CallQuality, CallState, ChannelId, ChannelInfo,
    ChannelKind, ClientEvent, ClientId, ClientInfo, Directory, Encryption, EventLink,
    NativeSettings, Presence, RemoteVideo, SinkId, TileKey, VideoSource, VoiceInfo, WatchState,
};
use pylon_client_state::{ClientModel, HostChange, StartHost, VideoState};
use serde::Deserialize;

mod activities;
mod call_core;
mod chat;
mod figures;
mod office;
mod polls;
mod presets;
mod streams;
mod world;

pub use call_core::FixtureCore;
pub use chat::FixtureChat;
use chat::Seed;
pub use presets::PRESETS;
use presets::Start;

const CH_GENERAL: u64 = 100;
const CH_GAMES: u64 = 101;
const CH_AFK: u64 = 102;
const CH_DM: u64 = 200;

const CLIENT_ME: u64 = 1;
const CLIENT_MIA: u64 = 2;
const CLIENT_ANA: u64 = 3;
const CLIENT_BEN: u64 = 4;

/// JSON schema for external fixture files passed to `--fixture <path>`.
#[derive(Debug, Deserialize)]
struct FixtureFile {
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    server_name: Option<String>,
    #[serde(default)]
    banner_after_crashes: Option<String>,
    #[serde(default)]
    safe_mode: bool,
    #[serde(default)]
    rejoined_after_crash: bool,
    /// The Appearance settings, with which any preset can be seen in any look.
    #[serde(default)]
    appearance: Option<AppearanceSettings>,
    /// Things move, and the chat in front gets messages and reactions to move for.
    #[serde(default)]
    motion: bool,
}

/// The settings a preset starts from. Nothing moves, so that a picture of it is the same at any time.
fn settings() -> NativeSettings {
    let mut settings = NativeSettings::default();
    settings.motion.enabled = false;
    settings
}

/// Populates `model` from a named preset or JSON fixture path.
pub fn apply_fixture(
    model: &mut ClientModel,
    name: &str,
    now: Instant,
    unix_ms: u64,
) -> Result<(), String> {
    let path = Path::new(name);
    if path.is_file() {
        let text = fs::read_to_string(path)
            .map_err(|err| format!("failed to read fixture {}: {err}", path.display()))?;
        let spec: FixtureFile = serde_json::from_str(&text)
            .map_err(|err| format!("failed to parse fixture {}: {err}", path.display()))?;
        let preset = spec.preset.as_deref().unwrap_or("in-call");
        apply_preset(model, preset, now, unix_ms)?;
        if let Some(server_name) = spec.server_name {
            let mut dir = (*model.core.directory).clone();
            dir.server_name = server_name;
            let _ = model.event(ClientEvent::Directory(Arc::new(dir)), now);
        }
        if spec.motion {
            let mut settings = (*model.core.settings).clone();
            settings.motion.enabled = true;
            let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
        }
        if let Some(appearance) = spec.appearance {
            let mut settings = (*model.core.settings).clone();
            settings.appearance = appearance;
            let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
        }
        if spec.safe_mode {
            let _ = model.host(HostChange::Video(VideoState::SafeMode), now);
        }
        if spec.rejoined_after_crash || spec.banner_after_crashes.is_some() {
            let _ = model.host(
                HostChange::Start(StartHost {
                    rejoined_after_crash: spec.rejoined_after_crash,
                    resuming_session: false,
                    after_crashes: spec.banner_after_crashes,
                }),
                now,
            );
        }
        return Ok(());
    }
    apply_preset(model, name, now, unix_ms)
}

/// What is picked where no file dialog may come up, the `n`th time: a wide picture, then a tall one.
pub(crate) fn picture_to_pick(n: u32) -> Vec<u8> {
    let (width, height) = if n.is_multiple_of(2) {
        (900, 500)
    } else {
        (500, 900)
    };
    world::ridge(width, height)
}

/// Whether `--fixture` takes this: a preset's name or a file.
pub fn is_fixture(name: &str) -> bool {
    presets::find(name).is_some() || Path::new(name).is_file()
}

fn apply_preset(
    model: &mut ClientModel,
    name: &str,
    now: Instant,
    unix_ms: u64,
) -> Result<(), String> {
    let Some(preset) = presets::find(name) else {
        let names: Vec<&str> = PRESETS.iter().map(|preset| preset.name).collect();
        return Err(format!(
            "unknown fixture {name:?}; expected one of: {}, or a JSON file path",
            names.join(", ")
        ));
    };
    let _ = model.event(ClientEvent::Settings(Arc::new(settings())), now);
    (preset.open)(Start {
        model,
        now,
        unix_ms,
    });
    Ok(())
}

/// Signed in, with these rooms beside the channels there always are.
fn seed_online(model: &mut ClientModel, now: Instant, unix_ms: u64, rooms: &[u64]) {
    let me = ClientId::from(CLIENT_ME);
    let mia = ClientId::from(CLIENT_MIA);
    let ana = ClientId::from(CLIENT_ANA);
    let ben = ClientId::from(CLIENT_BEN);

    let mut settings = settings();
    settings.interface.server = "pylon.example:8443".into();
    settings.interface.user = "chris".into();
    let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);

    let _ = model.event(
        ClientEvent::Account(AccountState::Online {
            me: me.clone(),
            server: "pylon.example:8443".into(),
            link: EventLink::Connected,
        }),
        now,
    );

    let mut clients = BTreeMap::new();
    clients.insert(
        me.clone(),
        ClientInfo {
            name: "chris".into(),
            presence: Presence::Online,
            avatar: None,
        },
    );
    clients.insert(
        mia.clone(),
        ClientInfo {
            name: "mia".into(),
            presence: Presence::Online,
            avatar: None,
        },
    );
    clients.insert(
        ana.clone(),
        ClientInfo {
            name: "ana".into(),
            presence: Presence::Away,
            avatar: None,
        },
    );
    clients.insert(
        ben.clone(),
        ClientInfo {
            name: "ben".into(),
            presence: Presence::Offline,
            avatar: None,
        },
    );

    let mut voice = BTreeMap::new();
    voice.insert(
        mia.clone(),
        VoiceInfo {
            channel: ChannelId::from(CH_GENERAL),
            connected: true,
            muted: false,
            deafened: false,
            gagged: false,
            server_deafened: false,
        },
    );
    voice.insert(
        ana.clone(),
        VoiceInfo {
            channel: ChannelId::from(CH_GENERAL),
            connected: true,
            muted: true,
            deafened: false,
            gagged: false,
            server_deafened: false,
        },
    );

    let mut directory = Directory {
        server_name: "Pylon HQ".into(),
        channels: vec![
            ChannelInfo {
                id: ChannelId::from(CH_GENERAL),
                name: "General".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
                icon: None,
            },
            ChannelInfo {
                id: ChannelId::from(CH_GAMES),
                name: "Games".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
                icon: None,
            },
            ChannelInfo {
                id: ChannelId::from(CH_AFK),
                name: "AFK".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
                icon: None,
            },
            ChannelInfo {
                id: ChannelId::from(CH_DM),
                name: String::new(),
                kind: ChannelKind::Direct,
                participants: vec![me, mia, ana],
                icon: None,
            },
        ],
        clients,
        voice,
        streams: Vec::new(),
    };
    directory
        .channels
        .extend(rooms.iter().map(|&id| world::room(id)));
    let _ = model.event(ClientEvent::Directory(Arc::new(directory)), now);
    chat::open_session(model, now, unix_ms);
}

fn seed_in_call(seed: &mut Seed<'_>) {
    let me = ClientId::from(CLIENT_ME);
    let mia = ClientId::from(CLIENT_MIA);
    let ana = ClientId::from(CLIENT_ANA);
    let general = ChannelId::from(CH_GENERAL);

    let mut dir = (*seed.model.core.directory).clone();
    dir.voice.insert(
        me.clone(),
        VoiceInfo {
            channel: general.clone(),
            connected: true,
            muted: false,
            deafened: false,
            gagged: false,
            server_deafened: false,
        },
    );
    seed.event(ClientEvent::Directory(Arc::new(dir)));
    seed.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected { channel: general },
        muted: false,
        deafened: false,
        gagged: false,
        server_deafened: false,
        ended: None,
    }));
    seed.event(ClientEvent::LocalSound(true));
    seed.event(ClientEvent::Speaking(vec![mia.clone()]));
    seed.event(ClientEvent::Quality(Some(CallQuality {
        rtt_ms: Some(24.0),
        loss_out: Some(0.0),
        loss_in: Some(0.0),
    })));
    seed.event(ClientEvent::Encryption(Encryption {
        call_code: Some("48291 04736 29104 83725 61904 58273".into()),
        can_decrypt: vec![me, mia.clone(), ana.clone()],
        failed: false,
    }));
    let mia_tile = TileKey {
        client: mia,
        source: VideoSource::Screen,
    };
    let ana_tile = TileKey {
        client: ana,
        source: VideoSource::Camera,
    };
    seed.event(ClientEvent::Video(vec![
        RemoteVideo {
            tile: mia_tile.clone(),
            stream: None,
            watch: WatchState::Yes,
            sink: Some(SinkId(1)),
            paused: false,
            codec: Some("H264".into()),
        },
        RemoteVideo {
            tile: ana_tile,
            stream: None,
            watch: WatchState::No,
            sink: None,
            paused: false,
            codec: None,
        },
    ]));
    let _ = seed
        .model
        .host(HostChange::PictureSize(mia_tile, (1920, 1080)), seed.now);
}

#[cfg(test)]
mod tests {
    use pylon_client_state::Page;

    use super::*;

    #[test]
    fn built_in_fixtures_populate_expected_pages() {
        let now = Instant::now();
        let unix_ms = 1_700_000_000_000;
        for (name, expected_page) in [
            ("sign-in", Page::SignIn),
            ("after-crashes", Page::SignIn),
            ("channels", Page::Stage),
            ("in-call", Page::Stage),
            ("safe-mode", Page::Stage),
            ("settings", Page::Settings),
        ] {
            let mut model = ClientModel::new_at(now, unix_ms);
            apply_fixture(&mut model, name, now, unix_ms).unwrap();
            assert_eq!(model.ui.page, expected_page, "fixture {name}");
        }
    }
}
