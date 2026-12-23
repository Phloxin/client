// Push-to-Talk (PTT) transmission gate with smooth 30 ms attack/release ramps and a short
// release hold so trailing syllables are not clipped when releasing the key.
//
// In `VoiceActivity` mode the gate passes every block untouched. In `PushToTalk` mode it keeps
// capture metering alive while gating only what reaches the encoder and speaking state.

use crate::BLOCK;

/// Linear attack and release ramp length in milliseconds (3 × 10 ms blocks = 1,440 frames at 48 kHz).
pub const PTT_RAMP_MS: u32 = 30;

/// Hold duration after releasing PTT before starting the fade-out ramp (150 ms = 15 blocks).
pub const PTT_RELEASE_HOLD_MS: u32 = 150;

const RAMP_FRAMES: usize = (PTT_RAMP_MS as usize * BLOCK) / 10;
const HOLD_FRAMES: usize = (PTT_RELEASE_HOLD_MS as usize * BLOCK) / 10;

/// How the microphone decides when to transmit audio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputMode {
    /// Transmit continuously whenever speech/gate passes audio.
    #[default]
    VoiceActivity,
    /// Transmit only while Push-to-Talk is held (plus release hold and smooth fade).
    PushToTalk,
}

/// Real-time, allocation-free Push-to-Talk envelope applied per 10 ms capture block.
#[derive(Clone, Debug)]
pub struct PttGate {
    gain: f32,
    hold_remaining_frames: usize,
    was_active: bool,
}

impl Default for PttGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PttGate {
    pub fn new() -> Self {
        Self {
            gain: 0.0,
            hold_remaining_frames: 0,
            was_active: false,
        }
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Applies the PTT envelope in place to `samples` (`BLOCK * channels` interleaved floats).
    ///
    /// Returns `true` when the block carries open/ramping audio that should be forwarded to the
    /// encoder, and `false` when PTT is fully closed and the block should be suppressed.
    pub fn process(
        &mut self,
        samples: &mut [f32],
        channels: u16,
        mode: InputMode,
        active: bool,
    ) -> bool {
        if mode == InputMode::VoiceActivity {
            self.gain = 1.0;
            self.hold_remaining_frames = 0;
            self.was_active = false;
            return true;
        }

        let ch = usize::from(channels.max(1));
        let frames = samples.len() / ch;
        let step = 1.0 / RAMP_FRAMES as f32;

        if active {
            self.was_active = true;
            self.hold_remaining_frames = HOLD_FRAMES;
            if self.gain >= 1.0 {
                return true;
            }
            for frame in 0..frames {
                self.gain = (self.gain + step).min(1.0);
                let base = frame * ch;
                for c in 0..ch {
                    samples[base + c] *= self.gain;
                }
            }
            return true;
        }

        // Key released: hold open briefly so trailing syllables finish cleanly.
        if self.was_active && self.hold_remaining_frames > 0 {
            let mut sent_any = false;
            for frame in 0..frames {
                if self.hold_remaining_frames > 0 {
                    self.hold_remaining_frames -= 1;
                    // If released mid-attack, finish ramping up during hold so gain stays smooth.
                    if self.gain < 1.0 {
                        self.gain = (self.gain + step).min(1.0);
                    }
                } else {
                    self.gain = (self.gain - step).max(0.0);
                }
                if self.gain > 0.0 {
                    sent_any = true;
                }
                let base = frame * ch;
                for c in 0..ch {
                    samples[base + c] *= self.gain;
                }
            }
            if self.gain == 0.0 && self.hold_remaining_frames == 0 {
                self.was_active = false;
            }
            return sent_any;
        }

        // Hold elapsed: ramp smoothly to 0 over 30 ms, then suppress completely.
        if self.gain > 0.0 {
            for frame in 0..frames {
                self.gain = (self.gain - step).max(0.0);
                let base = frame * ch;
                for c in 0..ch {
                    samples[base + c] *= self.gain;
                }
            }
            if self.gain == 0.0 {
                self.was_active = false;
            }
            return true;
        }

        self.was_active = false;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_activity_passes_samples_unchanged() {
        let mut gate = PttGate::new();
        let mut block = [0.5f32; BLOCK];
        assert!(gate.process(&mut block, 1, InputMode::VoiceActivity, false));
        assert!(block.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn ptt_closed_suppresses_and_active_ramps_over_30_ms() {
        let mut gate = PttGate::new();
        let mut block = [1.0f32; BLOCK];
        assert!(!gate.process(&mut block, 1, InputMode::PushToTalk, false));
        assert_eq!(gate.gain(), 0.0);

        // 3 blocks of 10 ms = 30 ms attack ramp to 1.0.
        for b in 0..3 {
            let mut blk = [1.0f32; BLOCK];
            assert!(gate.process(&mut blk, 1, InputMode::PushToTalk, true));
            let expected_end = (b + 1) as f32 / 3.0;
            assert!(
                (blk[BLOCK - 1] - expected_end).abs() < 1e-3,
                "block {b} end {} != {expected_end}",
                blk[BLOCK - 1]
            );
        }
        assert!((gate.gain() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn ptt_release_holds_150_ms_then_ramps_down_over_30_ms_then_suppresses() {
        let mut gate = PttGate::new();
        // Open fully first.
        for _ in 0..3 {
            let mut blk = [1.0f32; BLOCK];
            assert!(gate.process(&mut blk, 1, InputMode::PushToTalk, true));
        }
        // 15 blocks (150 ms) of release hold remain at gain 1.0.
        for b in 0..15 {
            let mut blk = [1.0f32; BLOCK];
            assert!(
                gate.process(&mut blk, 1, InputMode::PushToTalk, false),
                "hold block {b} must stay open"
            );
            assert!((blk[BLOCK - 1] - 1.0).abs() < 1e-6);
        }
        // Next 3 blocks (30 ms) ramp linearly from 1.0 to 0.0.
        for b in 0..3 {
            let mut blk = [1.0f32; BLOCK];
            assert!(gate.process(&mut blk, 1, InputMode::PushToTalk, false));
            let expected_end = (2 - b) as f32 / 3.0;
            assert!(
                (blk[BLOCK - 1] - expected_end).abs() < 1e-3,
                "fade block {b} end {} != {expected_end}",
                blk[BLOCK - 1]
            );
        }
        assert_eq!(gate.gain(), 0.0);
        // Subsequent block is suppressed completely.
        let mut blk = [1.0f32; BLOCK];
        assert!(!gate.process(&mut blk, 1, InputMode::PushToTalk, false));
    }

    #[test]
    fn repressing_ptt_during_release_hold_cancels_fade() {
        let mut gate = PttGate::new();
        for _ in 0..3 {
            let mut blk = [1.0f32; BLOCK];
            gate.process(&mut blk, 1, InputMode::PushToTalk, true);
        }
        // Release for 100 ms (still inside 150 ms hold), then press again.
        for _ in 0..10 {
            let mut blk = [1.0f32; BLOCK];
            assert!(gate.process(&mut blk, 1, InputMode::PushToTalk, false));
        }
        let mut blk = [1.0f32; BLOCK];
        assert!(gate.process(&mut blk, 1, InputMode::PushToTalk, true));
        assert!((blk[0] - 1.0).abs() < 1e-6);
        assert!((gate.gain() - 1.0).abs() < 1e-6);
    }
}
