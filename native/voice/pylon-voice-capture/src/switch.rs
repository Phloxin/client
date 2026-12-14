// Switching a stage on or off while audio flows, without a click. A stage switched off is faded
// out (its output crossfaded back to its input over 20 ms) and then no longer run. A stage
// switched on first runs for two blocks with its input still passed on, so whatever it held from
// the last time it ran has left it, and is then faded in. A stage has its own delay (the canceller
// about 12 ms, the suppressor 10 ms), so the crossfade joins two copies of the same sound a few
// milliseconds apart: no step in level, a brief comb while it lasts, and the chain's delay changes
// by the stage's own.

use crate::BLOCK;

/// The crossfade: 20 ms.
pub const FADE_SAMPLES: u16 = 960;
/// Blocks a stage runs before its output is heard.
const WARM_UP_BLOCKS: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Off,
    /// Running, its output not yet heard; the blocks left.
    WarmUp(u8),
    /// Samples of the fade done.
    FadeIn(u16),
    On,
    FadeOut(u16),
}

/// Where a stage stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageState {
    Off,
    /// Switched on, being faded in.
    Starting,
    On,
    /// Switched off, being faded out.
    Stopping,
}

#[derive(Clone, Copy, Debug)]
pub struct Switch {
    state: State,
}

impl Switch {
    pub fn new(on: bool) -> Self {
        Switch {
            state: if on { State::On } else { State::Off },
        }
    }

    pub fn set(&mut self, on: bool) {
        self.state = match (self.state, on) {
            (State::Off, true) => State::WarmUp(WARM_UP_BLOCKS),
            (State::FadeOut(done), true) => State::FadeIn(FADE_SAMPLES - done),
            (State::On, false) => State::FadeOut(0),
            (State::FadeIn(done), false) => State::FadeOut(FADE_SAMPLES - done),
            (State::WarmUp(_), false) => State::Off,
            (state, _) => state,
        };
    }

    /// Off at once, without a fade: for a stretch of audio the stage cannot take at all (stereo),
    /// which starts after a reopen of the capture and so after a gap anyway.
    pub fn force_off(&mut self) {
        self.state = State::Off;
    }

    /// Whether the stage has to run this block.
    pub fn running(&self) -> bool {
        self.state != State::Off
    }

    pub fn state(&self) -> StageState {
        match self.state {
            State::Off => StageState::Off,
            State::WarmUp(_) | State::FadeIn(_) => StageState::Starting,
            State::On => StageState::On,
            State::FadeOut(_) => StageState::Stopping,
        }
    }

    /// The block out of the stage's input (`dry`, overwritten) and output (`wet`), moving on by
    /// one block.
    pub fn mix(&mut self, dry: &mut [f32; BLOCK], wet: &[f32; BLOCK]) {
        match self.state {
            State::Off => {}
            State::WarmUp(left) => {
                self.state = if left <= 1 {
                    State::FadeIn(0)
                } else {
                    State::WarmUp(left - 1)
                };
            }
            State::On => dry.copy_from_slice(wet),
            State::FadeIn(done) | State::FadeOut(done) => {
                let rising = matches!(self.state, State::FadeIn(_));
                let mut done = done;
                for (d, &w) in dry.iter_mut().zip(wet) {
                    let into = if done < FADE_SAMPLES {
                        done += 1;
                        f32::from(done) / f32::from(FADE_SAMPLES)
                    } else {
                        1.0
                    };
                    let k = if rising { into } else { 1.0 - into };
                    *d = *d * (1.0 - k) + w * k;
                }
                self.state = match (rising, done >= FADE_SAMPLES) {
                    (true, true) => State::On,
                    (false, true) => State::Off,
                    (true, false) => State::FadeIn(done),
                    (false, false) => State::FadeOut(done),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_runs_two_blocks_unheard_then_fades_in_over_20_ms() {
        let mut s = Switch::new(false);
        assert!(!s.running());
        s.set(true);
        let wet = [1.0f32; BLOCK];
        let mut out = Vec::new();
        for _ in 0..5 {
            let mut dry = [0.0f32; BLOCK];
            assert!(s.running());
            s.mix(&mut dry, &wet);
            out.extend_from_slice(&dry);
        }
        assert!(out[..2 * BLOCK].iter().all(|&v| v == 0.0));
        assert!((out[2 * BLOCK + 479] - 0.5).abs() < 0.01);
        assert_eq!(out[4 * BLOCK - 1], 1.0);
        assert_eq!(s.state(), StageState::On);
        // Each sample a little more than the one before: no step.
        for w in out[2 * BLOCK..4 * BLOCK].windows(2) {
            assert!(w[1] > w[0] && w[1] - w[0] < 0.002);
        }
    }

    #[test]
    fn off_mid_fade_turns_back_from_where_it_is_and_then_stops_running() {
        let mut s = Switch::new(true);
        s.set(false);
        let wet = [1.0f32; BLOCK];
        let mut dry = [0.0f32; BLOCK];
        s.mix(&mut dry, &wet);
        assert!((dry[479] - 0.5).abs() < 0.01);
        s.set(true);
        let mut dry = [0.0f32; BLOCK];
        s.mix(&mut dry, &wet);
        assert!(dry[0] > 0.49 && dry[0] < 0.51, "{}", dry[0]);
        assert_eq!(s.state(), StageState::On);
        s.set(false);
        for _ in 0..2 {
            let mut dry = [0.0f32; BLOCK];
            s.mix(&mut dry, &wet);
        }
        assert!(!s.running());
    }
}
