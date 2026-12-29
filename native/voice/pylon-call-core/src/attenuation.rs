// Stream attenuation controller: lowers watched screen-share audio while audible speakers talk.
//
// Gain curve: `(1 - amount / 100)^2` so 50% = -12 dB (0.25), 80% = -28 dB (0.04), 100% = silence.
// Timing: 40 ms attack ramp (immediate), 800 ms release hold, 350 ms release ramp.
// Audibility: a remote talker ducks stream audio only when we are not deafened and that peer is
// neither muted nor turned down to 0 gain. Local speaking ducks only when `self_speaking` is on
// and the microphone is actively transmitting.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

pub use pylon_call_api::AttenuationSettings;

/// Immediate attack ramp when speech begins.
pub const ATTACK_RAMP: Duration = Duration::from_millis(40);

/// Hold duration after the last audible speaker stops before restoring stream volume.
pub const RELEASE_HOLD: Duration = Duration::from_millis(800);

/// Smooth release ramp after the hold elapses.
pub const RELEASE_RAMP: Duration = Duration::from_millis(350);

/// Squared ducking gain curve `(1 - amount / 100)^2`.
pub fn duck_gain(amount: f32) -> f32 {
    if !amount.is_finite() {
        return 1.0;
    }
    let level = (1.0 - amount.clamp(0.0, 100.0) / 100.0).clamp(0.0, 1.0);
    level * level
}

/// Gain and linear ramp duration to apply to `Feeder::set_stream_bus`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusRamp {
    pub gain: f32,
    pub ramp: Duration,
}

/// Deterministic stream attenuation state machine driven by `Report::Talking` and `MicSpeaking`.
#[derive(Debug, Clone)]
pub struct AttenuationController {
    settings: AttenuationSettings,
    deafened: bool,
    self_talking: bool,
    remote_talkers: HashSet<u64>,
    peer_audio: HashMap<u64, (f32, bool)>,
    /// Gain last commanded to the stream audio bus (starts at 1.0).
    bus_gain: f32,
    /// Pending release after the hold expires: `(release_at, target_gain)`.
    pending_release: Option<(Instant, f32)>,
}

impl Default for AttenuationController {
    fn default() -> Self {
        Self::new(AttenuationSettings::default())
    }
}

impl AttenuationController {
    pub fn new(settings: AttenuationSettings) -> Self {
        Self {
            settings: settings.normalized(),
            deafened: false,
            self_talking: false,
            remote_talkers: HashSet::new(),
            peer_audio: HashMap::new(),
            bus_gain: 1.0,
            pending_release: None,
        }
    }

    pub fn settings(&self) -> AttenuationSettings {
        self.settings
    }

    pub fn bus_gain(&self) -> f32 {
        self.bus_gain
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending_release.map(|(at, _)| at)
    }

    pub fn set_settings(&mut self, settings: AttenuationSettings, now: Instant) -> Option<BusRamp> {
        self.settings = settings.normalized();
        self.recompute(now)
    }

    pub fn set_deafened(&mut self, deafened: bool, now: Instant) -> Option<BusRamp> {
        if self.deafened == deafened {
            return None;
        }
        self.deafened = deafened;
        self.recompute(now)
    }

    pub fn set_self_talking(&mut self, talking: bool, now: Instant) -> Option<BusRamp> {
        if self.self_talking == talking {
            return None;
        }
        self.self_talking = talking;
        self.recompute(now)
    }

    pub fn set_remote_talking(
        &mut self,
        sender: u64,
        talking: bool,
        now: Instant,
    ) -> Option<BusRamp> {
        let changed = if talking {
            self.remote_talkers.insert(sender)
        } else {
            self.remote_talkers.remove(&sender)
        };
        if !changed {
            return None;
        }
        self.recompute(now)
    }

    pub fn set_peer_audio(
        &mut self,
        sender: u64,
        gain: f32,
        muted: bool,
        now: Instant,
    ) -> Option<BusRamp> {
        self.peer_audio.insert(sender, (gain, muted));
        self.recompute(now)
    }

    pub fn clear_remote_talkers(&mut self, now: Instant) -> Option<BusRamp> {
        if self.remote_talkers.is_empty() {
            return None;
        }
        self.remote_talkers.clear();
        self.recompute(now)
    }

    fn is_peer_audible(&self, sender: u64) -> bool {
        match self.peer_audio.get(&sender) {
            Some(&(gain, muted)) => !muted && gain > 0.0,
            None => true,
        }
    }

    /// Computes the instantaneous target stream bus gain from current settings and talkers.
    pub fn desired_gain(&self) -> f32 {
        if !self.settings.enabled || self.settings.amount <= 0.0 {
            return 1.0;
        }
        let mut ducked = self.settings.self_speaking && self.self_talking;
        if !ducked && self.settings.others && !self.deafened {
            ducked = self
                .remote_talkers
                .iter()
                .any(|&sender| self.is_peer_audible(sender));
        }
        if ducked {
            duck_gain(self.settings.amount)
        } else {
            1.0
        }
    }

    fn recompute(&mut self, now: Instant) -> Option<BusRamp> {
        let target = self.desired_gain();
        if (target - self.bus_gain).abs() < 1e-6 {
            self.pending_release = None;
            return None;
        }
        if target < self.bus_gain {
            // Duck immediately with 40 ms attack and cancel any pending release.
            self.pending_release = None;
            self.bus_gain = target;
            Some(BusRamp {
                gain: target,
                ramp: ATTACK_RAMP,
            })
        } else {
            // Schedule (or update target of) the 800 ms release hold.
            match &mut self.pending_release {
                Some((_, pending_target)) => {
                    *pending_target = target;
                }
                None => {
                    self.pending_release = Some((now + RELEASE_HOLD, target));
                }
            }
            None
        }
    }

    /// Fires the pending 350 ms release ramp once the 800 ms hold has elapsed.
    pub fn poll(&mut self, now: Instant) -> Option<BusRamp> {
        let (release_at, target) = self.pending_release?;
        if now < release_at {
            return None;
        }
        self.pending_release = None;
        if (target - self.bus_gain).abs() < 1e-6 {
            return None;
        }
        self.bus_gain = target;
        Some(BusRamp {
            gain: target,
            ramp: RELEASE_RAMP,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squared_duck_gain_curve_matches_expected_points() {
        assert!((duck_gain(0.0) - 1.0).abs() < 1e-6);
        assert!((duck_gain(50.0) - 0.25).abs() < 1e-6);
        assert!((duck_gain(80.0) - 0.04).abs() < 1e-6);
        assert!((duck_gain(100.0) - 0.0).abs() < 1e-6);
        assert!((duck_gain(-10.0) - 1.0).abs() < 1e-6);
        assert!((duck_gain(150.0) - 0.0).abs() < 1e-6);
        assert!((duck_gain(f32::NAN) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn attack_hold_release_and_retrigger_during_hold() {
        let t0 = Instant::now();
        let mut ctrl = AttenuationController::new(AttenuationSettings {
            enabled: true,
            amount: 50.0,
            others: true,
            self_speaking: false,
        });

        // Remote peer talks -> immediate 40 ms attack to 0.25.
        let duck = ctrl.set_remote_talking(42, true, t0).unwrap();
        assert!((duck.gain - 0.25).abs() < 1e-6);
        assert_eq!(duck.ramp, ATTACK_RAMP);
        assert_eq!(ctrl.deadline(), None);

        // Remote peer stops -> enters 800 ms hold (no ramp emitted yet).
        assert_eq!(
            ctrl.set_remote_talking(42, false, t0 + Duration::from_millis(100)),
            None
        );
        let hold_end = t0 + Duration::from_millis(100) + RELEASE_HOLD;
        assert_eq!(ctrl.deadline(), Some(hold_end));
        assert_eq!(ctrl.poll(hold_end - Duration::from_millis(1)), None);

        // Another peer speaks during hold -> cancels hold without ramping.
        assert_eq!(
            ctrl.set_remote_talking(43, true, t0 + Duration::from_millis(500)),
            None
        );
        assert_eq!(ctrl.deadline(), None);
        assert!((ctrl.bus_gain() - 0.25).abs() < 1e-6);

        // Second peer stops -> new 800 ms hold, then 350 ms release back to 1.0.
        let stop_t = t0 + Duration::from_millis(600);
        assert_eq!(ctrl.set_remote_talking(43, false, stop_t), None);
        let release_at = stop_t + RELEASE_HOLD;
        assert_eq!(ctrl.deadline(), Some(release_at));
        let rel = ctrl.poll(release_at).unwrap();
        assert!((rel.gain - 1.0).abs() < 1e-6);
        assert_eq!(rel.ramp, RELEASE_RAMP);
        assert_eq!(ctrl.deadline(), None);
    }

    #[test]
    fn inaudible_peers_and_deafened_state_never_duck_stream_audio() {
        let t0 = Instant::now();
        let mut ctrl = AttenuationController::new(AttenuationSettings {
            enabled: true,
            amount: 80.0,
            others: true,
            self_speaking: true,
        });

        // Muted peer speaking does not duck.
        ctrl.set_peer_audio(10, 1.0, true, t0);
        assert_eq!(ctrl.set_remote_talking(10, true, t0), None);
        assert!((ctrl.bus_gain() - 1.0).abs() < 1e-6);

        // Peer turned down to 0 volume does not duck.
        ctrl.set_peer_audio(11, 0.0, false, t0);
        assert_eq!(ctrl.set_remote_talking(11, true, t0), None);

        // Audible peer ducks while not deafened.
        let duck = ctrl.set_remote_talking(12, true, t0).unwrap();
        assert!((duck.gain - 0.04).abs() < 1e-6);

        // Deafening makes remote peers inaudible -> schedules release.
        assert_eq!(
            ctrl.set_deafened(true, t0 + Duration::from_millis(50)),
            None
        );
        let rel = ctrl
            .poll(t0 + Duration::from_millis(50) + RELEASE_HOLD)
            .unwrap();
        assert!((rel.gain - 1.0).abs() < 1e-6);

        // Self speaking still ducks even while deafened when self_speaking is enabled.
        let self_duck = ctrl
            .set_self_talking(true, t0 + Duration::from_secs(2))
            .unwrap();
        assert!((self_duck.gain - 0.04).abs() < 1e-6);
    }
}
