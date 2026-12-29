// Active-call persistence for crash recovery (`client-active-call.json`).
//
// Written by the thread that writes the other files, one after the other, whenever a call connects or mute, deafen, channel, or watched
// tiles change; deleted when the call ends, on sign-out, or on a clean quit. Read by a restarted
// worker to rejoin with the same mute/deafen/watched state, falling back to muted when unreadable.

use std::{fs, io, path::Path};

use pylon_call_api::{ChannelId, ResumeCall};
use serde::{Deserialize, Serialize};

/// Persisted snapshot of the active call inside `<data_dir>/client-active-call.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientActiveCall {
    pub server: String,
    pub user: String,
    pub call: ResumeCall,
}

impl ClientActiveCall {
    /// Reads and parses `path`. Returns `None` if absent or malformed.
    pub fn read(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Writes `self` atomically via a sibling temporary file so crashes never leave half-written
    /// JSON behind.
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        let res = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    /// Removes `path` if it exists.
    pub fn remove(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

/// Resolves the `ResumeCall` for a worker restarting after a crash.
///
/// Uses `state_file` when present and readable (and matching `expected_server` if provided). When
/// `state_file` cannot be read or fails validation while `fallback_channel` is known, rejoins
/// muted so a previously muted user never comes back hot-miked.
pub fn resolve_restart_call(
    state_file: Option<&Path>,
    expected_server: Option<&str>,
    fallback_channel: Option<&ChannelId>,
) -> Option<(Option<String>, ResumeCall)> {
    if let Some(path) = state_file
        && let Some(saved) = ClientActiveCall::read(path)
        && expected_server.is_none_or(|srv| srv.is_empty() || srv == saved.server)
    {
        return Some((Some(saved.server), saved.call));
    }
    fallback_channel.map(|ch| {
        (
            expected_server.filter(|s| !s.is_empty()).map(str::to_owned),
            ResumeCall {
                channel: ch.clone(),
                muted: true,
                deafened: false,
                watched: Vec::new(),
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use pylon_call_api::{ClientId, TileKey, VideoSource};

    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "pylon-call-file-{}-{name}-{}.json",
            std::process::id(),
            pylon_client_host::crash::wall_now_ms()
        ))
    }

    #[test]
    fn round_trips_active_call_atomically_and_deletes_cleanly() {
        let path = temp_path("roundtrip");
        let saved = ClientActiveCall {
            server: "pylon.example:8443".into(),
            user: "chris".into(),
            call: ResumeCall {
                channel: ChannelId::from(42u64),
                muted: true,
                deafened: false,
                watched: vec![TileKey {
                    client: ClientId::from(9u64),
                    source: VideoSource::Screen,
                }],
            },
        };
        saved.write_atomic(&path).unwrap();
        assert_eq!(ClientActiveCall::read(&path), Some(saved));
        ClientActiveCall::remove(&path);
        assert_eq!(ClientActiveCall::read(&path), None);
    }

    #[test]
    fn unreadable_state_file_falls_back_to_muted_when_fallback_channel_is_known() {
        let path = temp_path("corrupt");
        fs::write(&path, b"{not valid json").unwrap();
        let ch = ChannelId::from(7u64);
        let resolved = resolve_restart_call(Some(&path), Some("pylon.example"), Some(&ch));
        assert_eq!(
            resolved,
            Some((
                Some("pylon.example".into()),
                ResumeCall {
                    channel: ch,
                    muted: true,
                    deafened: false,
                    watched: Vec::new(),
                }
            ))
        );
        ClientActiveCall::remove(&path);
    }

    #[test]
    fn readable_state_file_preserves_unmuted_and_watched_state() {
        let path = temp_path("valid");
        let saved = ClientActiveCall {
            server: "pylon.example".into(),
            user: "chris".into(),
            call: ResumeCall {
                channel: ChannelId::from(12u64),
                muted: false,
                deafened: true,
                watched: vec![TileKey {
                    client: ClientId::from(2u64),
                    source: VideoSource::Camera,
                }],
            },
        };
        saved.write_atomic(&path).unwrap();
        let resolved = resolve_restart_call(
            Some(&path),
            Some("pylon.example"),
            Some(&ChannelId::from(99u64)),
        );
        assert_eq!(resolved, Some((Some("pylon.example".into()), saved.call)));
        ClientActiveCall::remove(&path);
    }
}
