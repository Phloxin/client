// What the worker tells its supervisor: that its call thread and its interface thread are alive,
// and whether a call is on that should be brought back.
//
// `WorkerPulse` takes the beats and the phase from the threads that know them, without touching
// the disk. `HeartbeatWriter` is the one place the file is written, on a thread of its own, so a
// slow disk holds up neither the call nor the interface.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    crash::{sanitize_crash_text, wall_now_ms},
    program::Program,
};

const HEARTBEAT_VERSION: u32 = 2;

/// How often the interface thread beats and the file is written.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

/// The longest reason for a call's end that goes into the file, in characters.
const MAX_REASON_CHARS: usize = 200;

/// Writes that fail in a row before the worker says so: one can fail while the supervisor has the
/// file open.
const FAILED_WRITES_SAID: u32 = 3;

/// What the worker is doing, as far as restarting it goes.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum WorkerPhase {
    /// No call yet: the window and the devices are being opened.
    #[default]
    Starting,
    /// Signing in, joining, in a call or reconnecting: a worker that dies or hangs is restarted.
    Active,
    /// The call is over for good, and nothing brings it back.
    Ended,
}

/// The heartbeat file's content.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct HeartbeatSnapshot {
    pub v: u32,
    pub phase: WorkerPhase,
    /// Why the call is over, once it is.
    pub ended_reason: Option<String>,
    /// The call thread's last beat; 0 before the first.
    pub session_unbiased_ms: u64,
    /// The last beat of the interface thread's timer; 0 before the first.
    pub window_unbiased_ms: u64,
    pub wall_unix_ms: u64,
}

impl HeartbeatSnapshot {
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        write_atomic(path, "hb.tmp", &serde_json::to_vec(self)?)
    }

    /// `None` when there is no file, it cannot be read now, or it is not of this version.
    pub fn read(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice(&bytes)
            .ok()
            .filter(|read: &Self| read.v == HEARTBEAT_VERSION)
    }
}

/// Writes `path` whole or not at all, through a file beside it with the extension `through`.
pub(crate) fn write_atomic(path: &Path, through: &str, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let beside = path.with_extension(through);
    let written = fs::write(&beside, bytes).and_then(|()| fs::rename(&beside, path));
    if written.is_err() {
        let _ = fs::remove_file(&beside);
    }
    written
}

#[derive(Default)]
struct Told {
    phase: WorkerPhase,
    ended_reason: Option<String>,
    /// Changes the writer has not written yet.
    unwritten: bool,
    finishing: bool,
}

/// The worker's latest beats and phase. The times are `crash::unbiased_now_ms`.
#[derive(Default)]
pub struct WorkerPulse {
    session_ms: AtomicU64,
    window_ms: AtomicU64,
    told: Mutex<Told>,
    changed: Condvar,
}

impl WorkerPulse {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The call's thread is alive at `now_ms`.
    pub fn beat_session(&self, now_ms: u64) {
        self.session_ms.store(now_ms, Ordering::Release);
    }

    /// The interface's thread is alive at `now_ms`, whether or not it drew anything.
    pub fn beat_window(&self, now_ms: u64) {
        self.window_ms.store(now_ms, Ordering::Release);
    }

    /// The call's thread has started: its first act, which is also its first beat.
    pub fn call_started(&self, now_ms: u64) {
        self.beat_session(now_ms);
        self.active();
    }

    /// Something runs that a restart should bring back. Nothing does once the call has ended.
    pub fn active(&self) {
        let mut told = self.told();
        if told.phase == WorkerPhase::Starting {
            told.phase = WorkerPhase::Active;
            told.unwritten = true;
            self.changed.notify_all();
        }
    }

    /// The call is over for good. The first reason given stays.
    pub fn ended(&self, reason: &str) {
        let mut told = self.told();
        if told.phase != WorkerPhase::Ended {
            let password = std::env::var(pylon_call_core::args::PASSWORD_VAR).ok();
            let clean = sanitize_crash_text(reason, password.as_deref());
            told.phase = WorkerPhase::Ended;
            told.ended_reason = Some(clean.chars().take(MAX_REASON_CHARS).collect());
            told.unwritten = true;
            self.changed.notify_all();
        }
    }

    pub(crate) fn snapshot(&self, wall_unix_ms: u64) -> HeartbeatSnapshot {
        let told = self.told();
        HeartbeatSnapshot {
            v: HEARTBEAT_VERSION,
            phase: told.phase,
            ended_reason: told.ended_reason.clone(),
            session_unbiased_ms: self.session_ms.load(Ordering::Acquire),
            window_unbiased_ms: self.window_ms.load(Ordering::Acquire),
            wall_unix_ms,
        }
    }

    fn told(&self) -> MutexGuard<'_, Told> {
        self.told.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for `HEARTBEAT_INTERVAL` or a change of phase. True once the writer is to finish.
    fn wait_for_write(&self) -> bool {
        let (mut told, _) = self
            .changed
            .wait_timeout_while(self.told(), HEARTBEAT_INTERVAL, |told| {
                !told.unwritten && !told.finishing
            })
            .unwrap_or_else(|e| e.into_inner());
        told.unwritten = false;
        told.finishing
    }
}

/// The thread that writes the heartbeat file: every `HEARTBEAT_INTERVAL`, and at once when the
/// phase changes.
pub struct HeartbeatWriter {
    pulse: Arc<WorkerPulse>,
    finished: mpsc::Receiver<()>,
}

impl HeartbeatWriter {
    pub fn start(program: Program, pulse: Arc<WorkerPulse>, path: PathBuf) -> io::Result<Self> {
        let (done, finished) = mpsc::channel();
        let beats = Arc::clone(&pulse);
        // The first write is at once, so a worker that hangs while it starts has a file.
        beats.told().unwritten = true;
        std::thread::Builder::new()
            .name("pylon-heartbeat".into())
            .spawn(move || {
                let mut failed = 0u32;
                loop {
                    let finishing = beats.wait_for_write();
                    match beats.snapshot(wall_now_ms()).write_atomic(&path) {
                        Ok(()) => failed = 0,
                        Err(err) => {
                            failed = failed.saturating_add(1);
                            if failed == FAILED_WRITES_SAID {
                                eprintln!(
                                    "{}: no heartbeat can be written to {}: {err}",
                                    program.name,
                                    path.display()
                                );
                            }
                        }
                    }
                    if finishing {
                        let _ = done.send(());
                        return;
                    }
                }
            })?;
        Ok(Self { pulse, finished })
    }

    /// Writes the file a last time and ends the thread, waiting no longer than `within` for it.
    pub fn finish(self, within: Duration) {
        self.pulse.told().finishing = true;
        self.pulse.changed.notify_all();
        let _ = self.finished.recv_timeout(within);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_holds_the_version_2_fields_by_their_agreed_names() {
        let pulse = WorkerPulse::new();
        let json = |pulse: &WorkerPulse| serde_json::to_value(pulse.snapshot(9)).unwrap();
        assert_eq!(
            json(&pulse),
            serde_json::json!({ "v": 2, "phase": "starting", "ended_reason": null,
                "session_unbiased_ms": 0, "window_unbiased_ms": 0, "wall_unix_ms": 9 })
        );
        pulse.beat_window(4);
        pulse.call_started(5);
        assert_eq!(json(&pulse)["phase"], "active");
        pulse.beat_session(7);
        pulse.ended("kicked");
        assert_eq!(
            json(&pulse),
            serde_json::json!({ "v": 2, "phase": "ended", "ended_reason": "kicked",
                "session_unbiased_ms": 7, "window_unbiased_ms": 4, "wall_unix_ms": 9 })
        );
    }

    #[test]
    fn an_ended_call_stays_ended_with_its_first_reason_and_without_secrets() {
        let pulse = WorkerPulse::new();
        pulse.ended(&format!("login refused: token=abc123 {}", "x".repeat(500)));
        pulse.active();
        pulse.call_started(1);
        pulse.ended("left");
        let snapshot = pulse.snapshot(0);
        assert_eq!(snapshot.phase, WorkerPhase::Ended);
        let reason = snapshot.ended_reason.unwrap();
        assert!(reason.starts_with("login refused: token=[REDACTED]"));
        assert_eq!(reason.chars().count(), MAX_REASON_CHARS);
    }

    #[test]
    fn a_change_of_phase_is_in_the_file_well_before_the_next_interval() {
        let dir = std::env::temp_dir().join(format!("pylon-hb-{}-phase", std::process::id()));
        let path = dir.join("heartbeat.json");
        let pulse = WorkerPulse::new();
        let writer =
            HeartbeatWriter::start(Program::VIEWER, Arc::clone(&pulse), path.clone()).unwrap();
        pulse.ended("kicked");
        let from = std::time::Instant::now();
        while HeartbeatSnapshot::read(&path).is_none_or(|s| s.phase != WorkerPhase::Ended) {
            assert!(from.elapsed() < HEARTBEAT_INTERVAL / 2, "not written");
            std::thread::sleep(Duration::from_millis(5));
        }
        pulse.beat_window(77);
        writer.finish(Duration::from_secs(5));
        let last = HeartbeatSnapshot::read(&path).unwrap();
        assert_eq!(
            last.window_unbiased_ms, 77,
            "the last write has the last beat"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_of_another_version_or_cut_short_is_no_snapshot() {
        let dir = std::env::temp_dir().join(format!("pylon-hb-{}-read", std::process::id()));
        let path = dir.join("heartbeat.json");
        let mut snapshot = WorkerPulse::new().snapshot(1);
        snapshot.write_atomic(&path).unwrap();
        assert_eq!(HeartbeatSnapshot::read(&path), Some(snapshot.clone()));
        snapshot.v = 1;
        snapshot.write_atomic(&path).unwrap();
        assert_eq!(HeartbeatSnapshot::read(&path), None);
        fs::write(&path, "{\"v\":2,").unwrap();
        assert_eq!(HeartbeatSnapshot::read(&path), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
