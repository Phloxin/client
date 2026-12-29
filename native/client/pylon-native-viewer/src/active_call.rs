use std::{fs, path::Path};

use pylon_client_host::crash::wall_now_ms;
use serde::{Deserialize, Serialize};

use crate::cli::JoinOpts;

/// Metadata written to `<data_dir>/active-call.json` while a call is active (NEVER secrets).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveCallState {
    pub server_url: String,
    pub channel_id: String,
    pub user: String,
    pub muted: bool,
    pub deafened: bool,
    pub watched_streams: Vec<String>,
    pub started_at_unix_s: u64,
    pub pid: u32,
}

impl ActiveCallState {
    /// What is noted of the call `join` asks for.
    pub fn of_join(join: &JoinOpts, muted: bool, deafened: bool) -> Self {
        Self {
            server_url: join.host.clone(),
            channel_id: join.channel.clone(),
            user: join.user.clone(),
            muted,
            deafened,
            watched_streams: Vec::new(),
            started_at_unix_s: wall_now_ms() / 1_000,
            pid: std::process::id(),
        }
    }

    pub fn write_atomic(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec_pretty(self)
            && fs::write(&tmp, bytes).is_ok()
        {
            let _ = fs::rename(&tmp, path);
        }
    }

    pub fn remove(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_that_is_noted_holds_these_eight_values_and_none_of_the_joins_others() {
        // Whatever else the join was given looks like a secret here.
        let join = JoinOpts {
            host: "pylon.example:8443".into(),
            user: "alice".into(),
            channel: "general".into(),
            mic: Some("hunter2-mic".into()),
            speaker: Some("hunter2-speaker".into()),
            watch_kinds: vec!["hunter2-watch".into()],
            no_video: false,
            muted: false,
            deafened: false,
            voice_via: Some("hunter2-eyJhbGciOiJIUzI1NiJ9.via".into()),
            media_via: Some("hunter2-rt_9f8e7d6c".into()),
        };
        let mut noted = ActiveCallState::of_join(&join, true, false);
        noted.started_at_unix_s = 12345;
        noted.pid = 99;
        // The whole text, so that a value under any name at all is seen.
        assert_eq!(
            serde_json::to_string(&noted).unwrap(),
            r#"{"server_url":"pylon.example:8443","channel_id":"general","user":"alice","muted":true,"deafened":false,"watched_streams":[],"started_at_unix_s":12345,"pid":99}"#
        );
    }
}
