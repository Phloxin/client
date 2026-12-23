// Built-in and file-backed fixtures for rendering `pylon-client` headlessly without a live core.

use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::Instant};

use pylon_call_api::{
    AccountState, CallPhase, CallQuality, CallState, ChannelId, ChannelInfo, ChannelKind,
    ClientEvent, ClientId, ClientInfo, Directory, Encryption, EventLink, IncomingRing,
    NativeSettings, Presence, RemoteVideo, Rings, SinkId, TileKey, VideoSource, VoiceInfo,
    WatchState,
};
use pylon_client_state::{Action, ClientModel, HostChange, SettingsTab, StartHost, VideoState};
use serde::Deserialize;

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

fn apply_preset(
    model: &mut ClientModel,
    preset: &str,
    now: Instant,
    unix_ms: u64,
) -> Result<(), String> {
    match preset {
        "sign-in" => {
            let mut settings = NativeSettings::default();
            settings.interface.server = "pylon.example:8443".into();
            settings.interface.user = "chris".into();
            let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
            let _ = model.event(ClientEvent::Account(AccountState::SignedOut(None)), now);
        }
        "after-crashes" => {
            let _ = model.event(ClientEvent::Account(AccountState::SignedOut(None)), now);
            let _ = model.host(
                HostChange::Start(StartHost {
                    rejoined_after_crash: false,
                    resuming_session: false,
                    after_crashes: Some(
                        "Stopping after 3 worker failures within 60 s (last: decoder fault). \
                         Check logs/client-crash-last.log."
                            .into(),
                    ),
                }),
                now,
            );
        }
        "channels" | "idle" => {
            seed_online(model, now);
        }
        "in-call" | "stage" => {
            seed_online(model, now);
            seed_in_call(model, now, false);
        }
        "safe-mode" => {
            seed_online(model, now);
            seed_in_call(model, now, false);
            let _ = model.host(HostChange::Video(VideoState::SafeMode), now);
        }
        "dm-call" => {
            seed_online(model, now);
            let dm_id = ChannelId::from(CH_DM);
            let _ = model.event(
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected {
                        channel: dm_id.clone(),
                    },
                    muted: false,
                    deafened: false,
                    gagged: false,
                    server_deafened: false,
                    ended: None,
                }),
                now,
            );
            let _ = model.act(Action::SelectDm(dm_id), now);
        }
        "incoming-call" => {
            seed_online(model, now);
            seed_in_call(model, now, false);
            let _ = model.event(
                ClientEvent::Rings(Rings {
                    incoming: vec![IncomingRing {
                        channel: ChannelId::from(CH_DM),
                        caller: ClientId::from(CLIENT_MIA),
                        deadline_unix_ms: unix_ms + 24_000,
                    }],
                    outgoing: None,
                }),
                now,
            );
        }
        "settings" => {
            seed_online(model, now);
            seed_in_call(model, now, false);
            let _ = model.act(Action::OpenSettings(SettingsTab::Audio), now);
        }
        other => {
            return Err(format!(
                "unknown fixture {other:?}; expected one of: sign-in, after-crashes, channels, \
                 in-call, safe-mode, dm-call, incoming-call, settings, or a JSON file path"
            ));
        }
    }
    Ok(())
}

fn seed_online(model: &mut ClientModel, now: Instant) {
    let me = ClientId::from(CLIENT_ME);
    let mia = ClientId::from(CLIENT_MIA);
    let ana = ClientId::from(CLIENT_ANA);
    let ben = ClientId::from(CLIENT_BEN);

    let mut settings = NativeSettings::default();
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

    let directory = Directory {
        server_name: "Pylon HQ".into(),
        channels: vec![
            ChannelInfo {
                id: ChannelId::from(CH_GENERAL),
                name: "General".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
            },
            ChannelInfo {
                id: ChannelId::from(CH_GAMES),
                name: "Games".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
            },
            ChannelInfo {
                id: ChannelId::from(CH_AFK),
                name: "AFK".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
            },
            ChannelInfo {
                id: ChannelId::from(CH_DM),
                name: String::new(),
                kind: ChannelKind::Direct,
                participants: vec![me, mia, ana],
            },
        ],
        clients,
        voice,
        streams: Vec::new(),
    };
    let _ = model.event(ClientEvent::Directory(Arc::new(directory)), now);
}

fn seed_in_call(model: &mut ClientModel, now: Instant, muted: bool) {
    let me = ClientId::from(CLIENT_ME);
    let mia = ClientId::from(CLIENT_MIA);
    let ana = ClientId::from(CLIENT_ANA);
    let general = ChannelId::from(CH_GENERAL);

    let mut dir = (*model.core.directory).clone();
    dir.voice.insert(
        me.clone(),
        VoiceInfo {
            channel: general.clone(),
            connected: true,
            muted,
            deafened: false,
            gagged: false,
            server_deafened: false,
        },
    );
    let _ = model.event(ClientEvent::Directory(Arc::new(dir)), now);
    let _ = model.event(
        ClientEvent::Call(CallState {
            phase: CallPhase::Connected { channel: general },
            muted,
            deafened: false,
            gagged: false,
            server_deafened: false,
            ended: None,
        }),
        now,
    );
    let _ = model.event(ClientEvent::LocalSound(!muted), now);
    let _ = model.event(ClientEvent::Speaking(vec![mia.clone()]), now);
    let _ = model.event(
        ClientEvent::Quality(Some(CallQuality {
            rtt_ms: Some(24.0),
            loss_out: Some(0.0),
            loss_in: Some(0.0),
        })),
        now,
    );
    let _ = model.event(
        ClientEvent::Encryption(Encryption {
            call_code: Some("4829 1047".into()),
            can_decrypt: vec![me, mia.clone(), ana.clone()],
            failed: false,
        }),
        now,
    );
    let mia_tile = TileKey {
        client: mia,
        source: VideoSource::Screen,
    };
    let ana_tile = TileKey {
        client: ana,
        source: VideoSource::Camera,
    };
    let _ = model.event(
        ClientEvent::Video(vec![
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
        ]),
        now,
    );
    let _ = model.host(HostChange::PictureSize(mia_tile, (1920, 1080)), now);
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
