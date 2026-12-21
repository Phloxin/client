// Lightweight self-re-exec crash supervisor (Ruling 89).
//
// Runs BEFORE GPUI, FFmpeg, audio, or graphics drivers are initialized so the parent process stays
// immune to GPU/decoder crashes. Tracks two suspend-aware heartbeats (5 s session/audio, 15 s
// GPUI window loop) and implements the 3-strike poison-stream breaker:
//   crash 1 within 60 s -> restart full (audio + video)
//   crash 2 within 60 s -> restart audio-only (`--no-video`, safe mode)
//   crash 3 within 60 s -> stop and explain why.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::crash::{resolve_data_dir, unbiased_now_ms, wall_now_ms};

pub const SESSION_HEARTBEAT_TIMEOUT_MS: u64 = 5_000;
pub const WINDOW_HEARTBEAT_TIMEOUT_MS: u64 = 15_000;
pub const STARTUP_GRACE_MS: u64 = 12_000;
pub const CRASH_WINDOW_MS: u64 = 60_000;
pub const SUSPEND_WALL_JUMP_MS: u64 = 5_000;
pub const SUSPEND_UNBIASED_MAX_MS: u64 = 2_000;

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

/// Dual heartbeat snapshot written atomically by the worker process.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatSnapshot {
    pub session_unbiased_ms: u64,
    pub window_unbiased_ms: u64,
    pub wall_unix_ms: u64,
}

impl HeartbeatSnapshot {
    pub fn write_atomic(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("hb.tmp");
        if let Ok(bytes) = serde_json::to_vec(self)
            && fs::write(&tmp, bytes).is_ok()
        {
            let _ = fs::rename(&tmp, path);
        }
    }

    pub fn read(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartDecision {
    RestartFull,
    RestartAudioOnly { banner: String },
    Stop { reason: String },
}

/// Pure policy state machine governing the 3-strike poison-stream loop breaker.
#[derive(Debug, Default)]
pub struct SupervisorPolicy {
    crash_times_ms: VecDeque<u64>,
}

impl SupervisorPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_worker_failure(&mut self, now_unbiased_ms: u64, reason: &str) -> RestartDecision {
        while let Some(&front) = self.crash_times_ms.front() {
            if now_unbiased_ms.saturating_sub(front) >= CRASH_WINDOW_MS {
                self.crash_times_ms.pop_front();
            } else {
                break;
            }
        }
        self.crash_times_ms.push_back(now_unbiased_ms);
        match self.crash_times_ms.len() {
            1 => RestartDecision::RestartFull,
            2 => RestartDecision::RestartAudioOnly {
                banner: format!(
                    "Recovered in audio-only safe mode after repeated crash ({reason})"
                ),
            },
            _ => RestartDecision::Stop {
                reason: format!(
                    "Stopping after 3 worker failures within 60 s (last: {reason}). Check logs/crash-last.log."
                ),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeartbeatVerdict {
    Ok,
    SuspendJumpIgnored,
    SessionHung { age_ms: u64 },
    WindowHung { age_ms: u64 },
}

/// Evaluates the worker's dual heartbeats using suspend-aware clocks plus a wall-clock jump guard.
#[derive(Debug)]
pub struct HeartbeatMonitor {
    worker_started_unbiased_ms: u64,
    last_check_unbiased_ms: u64,
    last_check_wall_ms: u64,
    grace_until_unbiased_ms: u64,
}

impl HeartbeatMonitor {
    pub fn new(now_unbiased_ms: u64, now_wall_ms: u64) -> Self {
        Self {
            worker_started_unbiased_ms: now_unbiased_ms,
            last_check_unbiased_ms: now_unbiased_ms,
            last_check_wall_ms: now_wall_ms,
            grace_until_unbiased_ms: now_unbiased_ms.saturating_add(STARTUP_GRACE_MS),
        }
    }

    pub fn check(
        &mut self,
        now_unbiased_ms: u64,
        now_wall_ms: u64,
        hb: Option<HeartbeatSnapshot>,
    ) -> HeartbeatVerdict {
        let d_wall = now_wall_ms.saturating_sub(self.last_check_wall_ms);
        let d_unbiased = now_unbiased_ms.saturating_sub(self.last_check_unbiased_ms);
        self.last_check_wall_ms = now_wall_ms;
        self.last_check_unbiased_ms = now_unbiased_ms;

        // System woke from sleep: wall jumped far ahead of unbiased clock -> grant fresh grace.
        if d_wall >= SUSPEND_WALL_JUMP_MS && d_unbiased <= SUSPEND_UNBIASED_MAX_MS {
            self.grace_until_unbiased_ms =
                now_unbiased_ms.saturating_add(WINDOW_HEARTBEAT_TIMEOUT_MS);
            return HeartbeatVerdict::SuspendJumpIgnored;
        }

        if now_unbiased_ms < self.grace_until_unbiased_ms {
            return HeartbeatVerdict::Ok;
        }

        let Some(hb) = hb else {
            let age = now_unbiased_ms.saturating_sub(self.worker_started_unbiased_ms);
            return HeartbeatVerdict::WindowHung { age_ms: age };
        };

        if hb.session_unbiased_ms > 0 {
            let session_age = now_unbiased_ms.saturating_sub(hb.session_unbiased_ms);
            if session_age > SESSION_HEARTBEAT_TIMEOUT_MS {
                return HeartbeatVerdict::SessionHung {
                    age_ms: session_age,
                };
            }
        }
        if hb.window_unbiased_ms > 0 {
            let window_age = now_unbiased_ms.saturating_sub(hb.window_unbiased_ms);
            if window_age > WINDOW_HEARTBEAT_TIMEOUT_MS {
                return HeartbeatVerdict::WindowHung { age_ms: window_age };
            }
        }
        HeartbeatVerdict::Ok
    }
}

/// Runs the supervisor parent loop, re-execing the current executable with `--worker`.
pub fn run_supervisor(raw_args: &[String], data_dir_override: Option<&Path>) -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(err) => {
            eprintln!("pylon-native-viewer supervisor: current_exe failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let data_dir = resolve_data_dir(data_dir_override);
    let _ = fs::create_dir_all(data_dir.join("logs"));
    let state_file = data_dir.join("active-call.json");
    let hb_file = data_dir.join("heartbeat.json");

    let mut policy = SupervisorPolicy::new();
    let mut audio_only = false;
    let mut banner: Option<String> = None;

    loop {
        let _ = fs::remove_file(&hb_file);
        let worker_args = build_worker_args(
            raw_args,
            &hb_file,
            &state_file,
            audio_only,
            banner.as_deref(),
        );
        let mut child = match Command::new(&exe)
            .args(&worker_args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(c) => c,
            Err(err) => {
                eprintln!("pylon-native-viewer supervisor: failed to spawn worker: {err}");
                return ExitCode::FAILURE;
            }
        };

        let mut monitor = HeartbeatMonitor::new(unbiased_now_ms(), wall_now_ms());
        let failure_reason: Option<String> = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        ActiveCallState::remove(&state_file);
                        let _ = fs::remove_file(&hb_file);
                        return ExitCode::SUCCESS;
                    }
                    // Exit code 2 = usage / unsupported platform (e.g. X11 refusal): do not loop.
                    if status.code() == Some(2) {
                        ActiveCallState::remove(&state_file);
                        let _ = fs::remove_file(&hb_file);
                        return ExitCode::from(2);
                    }
                    break Some(format!("worker exited with {status}"));
                }
                Ok(None) => {
                    let verdict = monitor.check(
                        unbiased_now_ms(),
                        wall_now_ms(),
                        HeartbeatSnapshot::read(&hb_file),
                    );
                    match verdict {
                        HeartbeatVerdict::Ok | HeartbeatVerdict::SuspendJumpIgnored => {}
                        HeartbeatVerdict::SessionHung { age_ms } => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Some(format!(
                                "session/audio heartbeat timed out after {age_ms} ms"
                            ));
                        }
                        HeartbeatVerdict::WindowHung { age_ms } => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Some(format!(
                                "window main-loop heartbeat timed out after {age_ms} ms"
                            ));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(err) => {
                    break Some(format!("wait error: {err}"));
                }
            }
        };

        let reason = failure_reason.unwrap_or_else(|| "unknown failure".into());
        match policy.on_worker_failure(unbiased_now_ms(), &reason) {
            RestartDecision::RestartFull => {
                eprintln!("pylon-native-viewer supervisor: {reason}; restarting full viewer");
                audio_only = false;
                banner = Some(format!("Rejoined call after crash ({reason})"));
            }
            RestartDecision::RestartAudioOnly { banner: msg } => {
                eprintln!(
                    "pylon-native-viewer supervisor: {reason}; restarting audio-only safe mode"
                );
                audio_only = true;
                banner = Some(msg);
            }
            RestartDecision::Stop { reason: msg } => {
                eprintln!("pylon-native-viewer supervisor: {msg}");
                ActiveCallState::remove(&state_file);
                let _ = fs::remove_file(&hb_file);
                return ExitCode::FAILURE;
            }
        }
    }
}

fn build_worker_args(
    raw_args: &[String],
    hb_file: &Path,
    state_file: &Path,
    audio_only: bool,
    banner: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_args.len() + 8);
    out.push("--worker".into());
    let mut skip_next = false;
    for arg in raw_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        match arg.as_str() {
            "--supervisor" | "--worker" | "--no-supervisor" => continue,
            "--heartbeat-file" | "--state-file" | "--banner" => {
                skip_next = true;
                continue;
            }
            _ => out.push(arg.clone()),
        }
    }
    out.push("--heartbeat-file".into());
    out.push(hb_file.to_string_lossy().into_owned());
    out.push("--state-file".into());
    out.push(state_file.to_string_lossy().into_owned());
    if audio_only && !out.iter().any(|a| a == "--no-video") {
        out.push("--no-video".into());
    }
    if let Some(b) = banner {
        out.push("--banner".into());
        out.push(b.to_string());
    }
    out
}

pub fn default_state_paths(data_dir: &Path) -> (PathBuf, PathBuf) {
    (
        data_dir.join("active-call.json"),
        data_dir.join("heartbeat.json"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poison_stream_breaker_restarts_full_then_audio_only_then_stops() {
        let mut p = SupervisorPolicy::new();
        assert_eq!(
            p.on_worker_failure(1_000, "segfault"),
            RestartDecision::RestartFull
        );
        assert!(matches!(
            p.on_worker_failure(15_000, "segfault"),
            RestartDecision::RestartAudioOnly { .. }
        ));
        assert!(matches!(
            p.on_worker_failure(30_000, "segfault"),
            RestartDecision::Stop { .. }
        ));
    }

    #[test]
    fn poison_stream_window_resets_after_sixty_seconds() {
        let mut p = SupervisorPolicy::new();
        assert_eq!(
            p.on_worker_failure(1_000, "a"),
            RestartDecision::RestartFull
        );
        assert!(matches!(
            p.on_worker_failure(10_000, "b"),
            RestartDecision::RestartAudioOnly { .. }
        ));
        // 65 s after the second crash, both earlier crashes expired.
        assert_eq!(
            p.on_worker_failure(75_000, "c"),
            RestartDecision::RestartFull
        );
    }

    #[test]
    fn dual_heartbeat_distinguishes_session_window_and_system_suspend() {
        let mut mon = HeartbeatMonitor::new(10_000, 1_000_000);
        // Inside startup grace: OK even without heartbeat file.
        assert_eq!(mon.check(15_000, 1_005_000, None), HeartbeatVerdict::Ok);

        // Fresh heartbeats past grace: OK.
        let fresh = Some(HeartbeatSnapshot {
            session_unbiased_ms: 24_000,
            window_unbiased_ms: 24_000,
            wall_unix_ms: 1_014_000,
        });
        assert_eq!(mon.check(25_000, 1_015_000, fresh), HeartbeatVerdict::Ok);

        // System suspends for 120 s of wall time while unbiased clock advances only 100 ms.
        assert_eq!(
            mon.check(25_100, 1_135_000, fresh),
            HeartbeatVerdict::SuspendJumpIgnored
        );
        // Immediate tick after wake stays inside post-suspend grace.
        assert_eq!(mon.check(26_000, 1_135_900, fresh), HeartbeatVerdict::Ok);

        // Now after post-suspend grace expires: session stale (> 5 s) trips while window is fresh.
        let session_stale = Some(HeartbeatSnapshot {
            session_unbiased_ms: 35_000,
            window_unbiased_ms: 41_000,
            wall_unix_ms: 1_151_000,
        });
        assert!(matches!(
            mon.check(42_000, 1_152_000, session_stale),
            HeartbeatVerdict::SessionHung { .. }
        ));

        // Window stale (> 15 s) trips even when session is healthy.
        let window_stale = Some(HeartbeatSnapshot {
            session_unbiased_ms: 59_000,
            window_unbiased_ms: 42_000,
            wall_unix_ms: 1_169_000,
        });
        assert!(matches!(
            mon.check(60_000, 1_170_000, window_stale),
            HeartbeatVerdict::WindowHung { .. }
        ));
    }

    #[test]
    fn active_call_state_never_serializes_secrets() {
        let st = ActiveCallState {
            server_url: "pylon.cnaplab.com:8443".into(),
            channel_id: "harness-1".into(),
            user: "e2e-1".into(),
            muted: true,
            deafened: false,
            watched_streams: vec!["stream:1".into()],
            started_at_unix_s: 12345,
            pid: 99,
        };
        let json = serde_json::to_string(&st).unwrap();
        assert!(!json.contains("password"));
        assert!(!json.contains("token"));
        assert!(!json.contains("key"));
    }
}
