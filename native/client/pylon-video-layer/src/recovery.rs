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

        if self.attempts.len() >= MAX_ATTEMPTS_IN_WINDOW {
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
}
