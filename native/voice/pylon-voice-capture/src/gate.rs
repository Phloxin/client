// The voice gate as the Electron client runs it (`createLevelGateController`,
// lib/levelActivity.js): it opens when the smoothed speech-band level before it reaches the
// threshold and closes at that same level (no hysteresis, so audio under the marker never holds
// it), 200 ms after the level last reached it; the gain moves in a 30 ms straight line both ways,
// from wherever it is, so a change never clicks. Decided on the 40 ms tick; the threshold can
// move between ticks without anything being rebuilt.

use crate::level::LevelActivity;

/// The gate's opening level when nothing set one: 15 on the reader's scale, −51.75 dBFS.
pub const DEFAULT_GATE_THRESHOLD: f32 = 15.0;
const HOLD_MS: f64 = 200.0;
/// The gain's ramp: 30 ms.
pub const RAMP_SAMPLES: u32 = 1440;

/// A gain that moves to its target in a straight line over a set number of samples, as Web
/// Audio's `linearRampToValueAtTime` from the current value.
#[derive(Clone, Copy, Debug)]
pub struct Ramp {
    value: f32,
    target: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    pub fn new(value: f32) -> Self {
        Ramp {
            value,
            target: value,
            step: 0.0,
            left: 0,
        }
    }

    /// From the current value to `target` over `samples` samples.
    pub fn to(&mut self, target: f32, samples: u32) {
        if target == self.target && self.left == 0 {
            return;
        }
        self.target = target;
        if samples == 0 {
            self.value = target;
            self.left = 0;
            return;
        }
        self.step = (target - self.value) / samples as f32;
        self.left = samples;
    }

    /// Multiplies `block` by the gain as it moves.
    pub fn apply(&mut self, block: &mut [f32]) {
        if self.left == 0 {
            if self.value != 1.0 {
                for s in block.iter_mut() {
                    *s *= self.value;
                }
            }
            return;
        }
        for s in block.iter_mut() {
            if self.left > 0 {
                self.left -= 1;
                self.value = if self.left == 0 {
                    self.target
                } else {
                    self.value + self.step
                };
            }
            *s *= self.value;
        }
    }

    /// Multiplies interleaved `block` of `channels` by the gain as it moves, one step per frame:
    /// every channel of a frame gets the same gain.
    pub fn apply_frames(&mut self, block: &mut [f32], channels: usize) {
        if channels <= 1 {
            self.apply(block);
            return;
        }
        for frame in block.chunks_exact_mut(channels) {
            if self.left > 0 {
                self.left -= 1;
                self.value = if self.left == 0 {
                    self.target
                } else {
                    self.value + self.step
                };
            }
            for s in frame.iter_mut() {
                *s *= self.value;
            }
        }
    }

    pub fn value(&self) -> f32 {
        self.value
    }
}

/// The gate's state: open or closed, and its gain.
#[derive(Clone, Copy, Debug)]
pub struct Gate {
    activity: LevelActivity,
    open: bool,
    gain: Ramp,
}

impl Default for Gate {
    /// Closed, at a gain of 0, as a gate starts in the Electron client.
    fn default() -> Self {
        Gate {
            activity: LevelActivity::new(HOLD_MS, 0.0),
            open: false,
            gain: Ramp::new(0.0),
        }
    }
}

impl Gate {
    /// Not gating: the gain at 1.
    pub fn passing() -> Self {
        Gate {
            activity: LevelActivity::new(HOLD_MS, 0.0),
            open: false,
            gain: Ramp::new(1.0),
        }
    }

    /// One tick: the level before the gate, the threshold now. Returns whether it is open.
    pub fn update(&mut self, level: f32, threshold: f32, now_ms: f64) -> bool {
        let open = self.activity.update(level, threshold, now_ms);
        if open != self.open {
            self.open = open;
            self.gain.to(if open { 1.0 } else { 0.0 }, RAMP_SAMPLES);
        }
        self.open
    }

    /// Starts deciding afresh from closed (the gate was switched on), keeping the gain where it
    /// is; the caller's next `update` sets where it goes.
    pub fn restart(&mut self) {
        self.activity.reset();
        self.open = false;
        self.gain.to(0.0, RAMP_SAMPLES);
    }

    /// Stops gating (the gate was switched off): the gain goes back to 1 along the same ramp.
    pub fn release(&mut self) {
        self.activity.reset();
        self.open = false;
        self.gain.to(1.0, RAMP_SAMPLES);
    }

    pub fn apply(&mut self, block: &mut [f32]) {
        self.gain.apply(block);
    }

    /// As `apply`, on interleaved frames of `channels`: linked, one gain for every channel.
    pub fn apply_frames(&mut self, block: &mut [f32], channels: usize) {
        self.gain.apply_frames(block, channels);
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn gain(&self) -> f32 {
        self.gain.value()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BLOCK;

    #[test]
    fn the_gate_opens_at_the_threshold_and_ramps_in_30_ms() {
        let mut gate = Gate::default();
        let mut block = [1.0f32; BLOCK];
        gate.apply(&mut block);
        assert!(block.iter().all(|&s| s == 0.0), "a new gate is closed");
        assert!(gate.update(15.0, 15.0, 0.0));
        let mut ones = vec![1.0f32; 3 * BLOCK];
        for b in ones.chunks_mut(BLOCK) {
            gate.apply(b);
        }
        // Halfway up after 15 ms, fully open after 30 ms.
        assert!((ones[719] - 0.5).abs() < 0.01, "{}", ones[719]);
        assert_eq!(ones[RAMP_SAMPLES as usize - 1], 1.0);
        assert!(ones[RAMP_SAMPLES as usize - 2] < 1.0);
    }

    #[test]
    fn the_gate_closes_200_ms_after_the_level_last_reached_the_threshold_at_that_same_level() {
        let mut gate = Gate::default();
        assert!(gate.update(20.0, 15.0, 0.0));
        // Just under the threshold does not hold it: no hysteresis.
        assert!(gate.update(14.99, 15.0, 40.0));
        assert!(gate.update(14.99, 15.0, 160.0));
        assert!(!gate.update(14.99, 15.0, 200.0));
    }

    #[test]
    fn a_reversal_mid_ramp_starts_from_where_the_gain_is() {
        let mut ramp = Ramp::new(0.0);
        ramp.to(1.0, 1440);
        let mut b = [1.0f32; BLOCK];
        ramp.apply(&mut b);
        let at = ramp.value();
        assert!((at - 1.0 / 3.0).abs() < 1e-3);
        ramp.to(0.0, 1440);
        let mut b = [1.0f32; BLOCK];
        ramp.apply(&mut b);
        assert!(
            b[0] < at && (b[0] - at).abs() < 1e-3,
            "no step at the reversal"
        );
        assert!((ramp.value() - at * 2.0 / 3.0).abs() < 1e-3);
    }
}
