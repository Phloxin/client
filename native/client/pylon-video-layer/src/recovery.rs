use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Backoff delays for successive GPU recovery attempts within the sliding window.
pub const RECOVERY_BACKOFFS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(1_000),
    Duration::from_millis(3_000),
];

/// Maximum number of recovery attempts permitted within `RECOVERY_WINDOW` before entering
/// `RecoveryState::Degraded`.
pub const MAX_ATTEMPTS_IN_WINDOW: usize = 3;

/// Sliding window for counting repeated GPU failures.
pub const RECOVERY_WINDOW: Duration = Duration::from_secs(30);

/// Windows DirectComposition settle delay so GPUI's 350 ms D3D11 device monitor finishes
/// rebuilding its topmost target before our lower-slot target is recreated.
pub const WINDOWS_RECOVERY_SETTLE: Duration = Duration::from_millis(400);

/// Maximum duration allowed for reopening a GPU device during recovery.
pub const GPU_OPEN_DEADLINE: Duration = Duration::from_secs(2);

/// Maximum duration waited for a lost layer's thread to end before a new layer is opened beside it.
pub const LAYER_CLOSE_DEADLINE: Duration = Duration::from_secs(2);

/// Maximum time shutdown waits for the DirectComposition worker thread to exit before detaching
/// it and releasing the HWND's composition target without waiting for commit completion.
pub const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(1_200);

/// Signals a oneshot exit channel when dropped, including on panic unwind.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct ExitSignal(Option<std::sync::mpsc::SyncSender<()>>);

#[cfg(any(target_os = "windows", test))]
impl ExitSignal {
    pub(crate) fn new() -> (Self, std::sync::mpsc::Receiver<()>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        (Self(Some(tx)), rx)
    }
}

#[cfg(any(target_os = "windows", test))]
impl Drop for ExitSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.try_send(());
        }
    }
}

/// Joins the worker thread up to `timeout` (detaching on timeout), then unconditionally calls
/// `release(clean)` where `clean` is true iff the worker thread exited before the timeout.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn shutdown_and_release<R>(
    worker: Option<(std::thread::JoinHandle<()>, std::sync::mpsc::Receiver<()>)>,
    timeout: Duration,
    release: impl FnOnce(bool) -> R,
) -> (bool, R) {
    let clean = match worker {
        Some((handle, rx)) => match rx.recv_timeout(timeout) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                true
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                drop(handle);
                false
            }
        },
        None => true,
    };
    (clean, release(clean))
}

/// Current resilience state of the video layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    Healthy,
    Recovering { attempt: u32, reason: String },
    Degraded { reason: String },
}

/// Decision returned by `RecoveryController::on_trigger`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    /// Wait `delay` (plus any platform settle time) then reopen the device and rebuild surfaces.
    Retry { attempt: u32, delay: Duration },
    /// Too many failures in the sliding window: degrade to software / audio-safe path.
    Degrade { reason: String },
}

/// Tracks GPU recovery attempts, exponential backoff, and sliding window degradation.
#[derive(Debug)]
pub struct RecoveryController {
    state: RecoveryState,
    attempts: VecDeque<Instant>,
    total_recoveries: u64,
    last_reason: Option<String>,
    consecutive_same_reason: usize,
}

impl Default for RecoveryController {
    fn default() -> Self {
        Self::new()
    }
}

impl RecoveryController {
    pub fn new() -> Self {
        Self {
            state: RecoveryState::Healthy,
            attempts: VecDeque::new(),
            total_recoveries: 0,
            last_reason: None,
            consecutive_same_reason: 0,
        }
    }

    pub fn state(&self) -> &RecoveryState {
        &self.state
    }

    pub fn total_recoveries(&self) -> u64 {
        self.total_recoveries
    }

    /// Records a device-loss, stuck-lock, or fatal presentation trigger at `now`.
    pub fn on_trigger(&mut self, now: Instant, reason: impl Into<String>) -> RecoveryAction {
        let reason = reason.into();
        self.prune_old(now);

        if self.last_reason.as_deref() == Some(reason.as_str()) {
            self.consecutive_same_reason += 1;
        } else {
            self.last_reason = Some(reason.clone());
            self.consecutive_same_reason = 1;
        }

        // Degrade when too many failures happen within the sliding window OR when the exact same
        // failure repeats past the retry budget across long intervals (e.g. slow still shares).
        if self.attempts.len() >= MAX_ATTEMPTS_IN_WINDOW
            || self.consecutive_same_reason > MAX_ATTEMPTS_IN_WINDOW
        {
            self.state = RecoveryState::Degraded {
                reason: reason.clone(),
            };
            return RecoveryAction::Degrade { reason };
        }

        self.attempts.push_back(now);
        let attempt = self.attempts.len() as u32;
        let idx = (attempt as usize)
            .saturating_sub(1)
            .min(RECOVERY_BACKOFFS.len() - 1);
        let delay = RECOVERY_BACKOFFS[idx];
        self.state = RecoveryState::Recovering { attempt, reason };
        RecoveryAction::Retry { attempt, delay }
    }

    /// Marks recovery as complete.
    pub fn on_recovered(&mut self) {
        self.total_recoveries += 1;
        self.state = RecoveryState::Healthy;
    }

    /// Marks recovery as permanently degraded (for example, GPU reopen itself failed).
    pub fn on_degraded(&mut self, reason: impl Into<String>) {
        self.state = RecoveryState::Degraded {
            reason: reason.into(),
        };
    }

    fn prune_old(&mut self, now: Instant) {
        while let Some(&front) = self.attempts.front() {
            if now.saturating_duration_since(front) >= RECOVERY_WINDOW {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_escalates_and_fourth_trigger_within_30s_degrades() {
        let mut ctrl = RecoveryController::new();
        let t0 = Instant::now();

        assert_eq!(
            ctrl.on_trigger(t0, "reset 1"),
            RecoveryAction::Retry {
                attempt: 1,
                delay: Duration::from_millis(250)
            }
        );
        ctrl.on_recovered();

        assert_eq!(
            ctrl.on_trigger(t0 + Duration::from_secs(5), "reset 2"),
            RecoveryAction::Retry {
                attempt: 2,
                delay: Duration::from_millis(1_000)
            }
        );
        ctrl.on_recovered();

        assert_eq!(
            ctrl.on_trigger(t0 + Duration::from_secs(10), "reset 3"),
            RecoveryAction::Retry {
                attempt: 3,
                delay: Duration::from_millis(3_000)
            }
        );
        ctrl.on_recovered();

        assert_eq!(
            ctrl.on_trigger(t0 + Duration::from_secs(20), "reset 4"),
            RecoveryAction::Degrade {
                reason: "reset 4".into()
            }
        );
        assert!(matches!(ctrl.state(), RecoveryState::Degraded { .. }));
        assert_eq!(ctrl.total_recoveries(), 3);
    }

    #[test]
    fn repeated_identical_failure_degrades_even_when_spaced_beyond_recovery_window() {
        let mut ctrl = RecoveryController::new();
        let t0 = Instant::now();
        let reason = "compositor refused DMA-BUF import (modifier 0x1)";

        for i in 0..MAX_ATTEMPTS_IN_WINDOW {
            let t = t0 + Duration::from_secs(40 * i as u64);
            assert!(matches!(
                ctrl.on_trigger(t, reason),
                RecoveryAction::Retry { .. }
            ));
            ctrl.on_recovered();
        }
        assert_eq!(
            ctrl.on_trigger(
                t0 + Duration::from_secs(40 * MAX_ATTEMPTS_IN_WINDOW as u64),
                reason
            ),
            RecoveryAction::Degrade {
                reason: reason.into()
            }
        );
    }

    #[test]
    fn an_attempt_stops_counting_30_s_after_it_was_made_whether_or_not_the_layer_was_healthy() {
        let t0 = Instant::now();
        let after = |wait: Duration, recovered: bool| {
            let mut ctrl = RecoveryController::new();
            let _ = ctrl.on_trigger(t0, "reset 1");
            if recovered {
                ctrl.on_recovered();
            }
            match ctrl.on_trigger(t0 + wait, "reset 2") {
                RecoveryAction::Retry { attempt, delay } => (attempt, delay),
                RecoveryAction::Degrade { reason } => panic!("degraded: {reason}"),
            }
        };
        for recovered in [true, false] {
            assert_eq!(
                after(Duration::from_millis(29_999), recovered),
                (2, Duration::from_millis(1_000))
            );
            assert_eq!(
                after(Duration::from_secs(30), recovered),
                (1, Duration::from_millis(250))
            );
        }
    }

    #[test]
    fn shutdown_timeout_releases_composition_even_when_worker_thread_hangs() {
        assert!(SHUTDOWN_JOIN_TIMEOUT < LAYER_CLOSE_DEADLINE);

        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let (unblock_tx, unblock_rx) = std::sync::mpsc::sync_channel(1);
        let (exit_signal, exit_rx) = ExitSignal::new();

        let worker = std::thread::spawn(move || {
            let _exit = exit_signal;
            // Block until the test finishes to simulate a hung driver call.
            let _ = unblock_rx.recv();
        });

        let timeout = Duration::from_millis(80);
        let started = Instant::now();
        std::thread::spawn(move || {
            let (clean, ()) = shutdown_and_release(Some((worker, exit_rx)), timeout, |clean| {
                let _ = release_tx.send(clean);
            });
            assert!(!clean);
        });

        let result = release_rx.recv_timeout(Duration::from_millis(500));
        let elapsed = started.elapsed();
        // Always unblock the simulated hung thread so the test process exits cleanly.
        let _ = unblock_tx.send(());

        assert_eq!(
            result,
            Ok(false),
            "release must run with clean=false after timeout instead of blocking on join"
        );
        assert!(elapsed < Duration::from_millis(500));
    }

    #[test]
    fn shutdown_joins_cleanly_and_reports_clean_true_when_worker_exits_in_time() {
        let (exit_signal, exit_rx) = ExitSignal::new();
        let worker = std::thread::spawn(move || {
            let _exit = exit_signal;
        });
        let (clean, released_clean) =
            shutdown_and_release(Some((worker, exit_rx)), Duration::from_millis(500), |c| c);
        assert!(clean);
        assert!(released_clean);
    }

    #[test]
    fn exit_signal_fires_even_when_worker_panics() {
        let (exit_signal, exit_rx) = ExitSignal::new();
        let worker = std::thread::spawn(move || {
            let _exit = exit_signal;
            panic!("simulated worker panic");
        });
        let (clean, released_clean) =
            shutdown_and_release(Some((worker, exit_rx)), Duration::from_millis(500), |c| c);
        assert!(clean);
        assert!(released_clean);
    }
}
