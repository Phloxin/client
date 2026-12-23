// Time-scale modification of decoded audio, as WebRTC's NetEQ does it: where the signal repeats
// itself (a pitch period of voiced speech, a steady tone), one period is taken out (accelerate) or
// played twice (preemptive expand), with an overlap-add across the seam, so the same sound plays
// a few milliseconds shorter or longer. The period is the lag of the highest normalised
// cross-correlation between a segment and the one after it, found on a 4 kHz copy of the signal
// and refined at 48 kHz. The caller uses a period only when that correlation is high or the
// segment is too quiet to matter: a signal without a clean period (music with several voices,
// noise) is left alone.
//
// Nothing here allocates: the analysis buffers are made once with the stream.

use crate::CHANNELS;

/// The shortest and longest period searched: 2.5 and 15 ms.
pub(crate) const MIN_LAG: usize = 120;
pub(crate) const MAX_LAG: usize = 720;
/// The decoded audio kept from before a block, from which an expansion repeats a period and
/// concealment fallback analyses recent pitch and energy.
pub(crate) const HISTORY: usize = 2 * MAX_LAG;
/// The most of a block analysed: three 20 ms frames.
pub(crate) const MAX_BLOCK: usize = 2880;
/// 48 kHz to 4 kHz for the coarse search.
const DECIMATION: usize = 12;
/// How much less a shorter lag may correlate on the coarse search and still be preferred.
const SHORTER: f32 = 0.05;

/// Raised cosine from 0 to 1 over `len` samples, at sample `i`.
pub(crate) fn ramp(i: usize, len: usize) -> f32 {
    0.5 - 0.5 * (std::f32::consts::PI * (i as f32 + 0.5) / len as f32).cos()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Period {
    /// Samples per channel at 48 kHz.
    pub lag: usize,
    /// Normalised cross-correlation of the two periods, -1 to 1.
    pub correlation: f32,
    /// Mean square of the two periods (mono).
    pub energy: f32,
}

/// Where the two compared periods lie against the seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// One period from the seam and the one after it: what accelerate merges into one.
    After,
    /// The period before the seam and the one from it: what expand repeats.
    Around,
    /// The two consecutive periods ending at the seam: what concealment synthesis repeats.
    Before,
}

pub(crate) struct Analysis {
    mono: Box<[f32]>,
    coarse: Box<[f32]>,
    len: usize,
    coarse_len: usize,
}

impl Analysis {
    pub(crate) fn new() -> Self {
        Analysis {
            mono: vec![0.0; HISTORY + MAX_BLOCK].into_boxed_slice(),
            coarse: vec![0.0; (HISTORY + MAX_BLOCK) / DECIMATION].into_boxed_slice(),
            len: 0,
            coarse_len: 0,
        }
    }

    /// Takes `history` then `block` (both interleaved stereo) as one mono signal, as much of
    /// them as the buffer holds.
    pub(crate) fn load(&mut self, history: &[f32], block: &[f32]) {
        let mut n = 0;
        for source in [history, block] {
            for pair in source.as_chunks::<CHANNELS>().0 {
                if n == self.mono.len() {
                    break;
                }
                self.mono[n] = (pair[0] + pair[1]) * 0.5;
                n += 1;
            }
        }
        self.len = n;
        self.coarse_len = n / DECIMATION;
        for (i, out) in self.coarse[..self.coarse_len].iter_mut().enumerate() {
            let from = i * DECIMATION;
            *out = self.mono[from..from + DECIMATION].iter().sum::<f32>() / DECIMATION as f32;
        }
    }

    /// Takes one channel of interleaved stereo `pcm`, as much of it as the buffer holds.
    pub(crate) fn load_channel(&mut self, pcm: &[f32], channel: usize) {
        let mut n = 0;
        for pair in pcm.as_chunks::<CHANNELS>().0 {
            if n == self.mono.len() {
                break;
            }
            self.mono[n] = pair[channel];
            n += 1;
        }
        self.len = n;
        self.coarse_len = n / DECIMATION;
        for (i, out) in self.coarse[..self.coarse_len].iter_mut().enumerate() {
            let from = i * DECIMATION;
            *out = self.mono[from..from + DECIMATION].iter().sum::<f32>() / DECIMATION as f32;
        }
    }

    /// The best period of at most `max_lag` at `seam` (an index of the loaded signal), compared
    /// as `shape` says. None when no lag fits.
    pub(crate) fn period(&self, seam: usize, shape: Shape, max_lag: usize) -> Option<Period> {
        let max_lag = max_lag.min(MAX_LAG);
        if max_lag < MIN_LAG {
            return None;
        }
        // The coarse lag: whole 4 kHz samples, the segments starting on the 4 kHz grid nearest
        // where they start at 48 kHz.
        let start = |lag: usize, seam: usize| match shape {
            Shape::After => Some(seam),
            Shape::Around => seam.checked_sub(lag),
            Shape::Before => seam.checked_sub(2 * lag),
        };
        let coarse_seam = match shape {
            Shape::Before => seam / DECIMATION,
            Shape::After | Shape::Around => (seam + DECIMATION / 2) / DECIMATION,
        };
        let mut best: Option<(usize, f32)> = None;
        let mut coarse = [f32::MIN; MAX_LAG / DECIMATION + 1];
        for lag in MIN_LAG.div_ceil(DECIMATION)..=max_lag / DECIMATION {
            let Some(from) = start(lag, coarse_seam) else {
                continue;
            };
            if from + 2 * lag > self.coarse_len {
                continue;
            }
            let c = correlation(
                &self.coarse[from..from + lag],
                &self.coarse[from + lag..][..lag],
            )
            .0;
            coarse[lag] = c;
            if best.is_none_or(|(_, b)| c > b) {
                best = Some((lag, c));
            }
        }
        let (_, top) = best?;
        // The shortest lag nearly as good: a multiple of the pitch period correlates about as
        // well as the period itself, and one period changes the sound least.
        let coarse_lag = (0..coarse.len()).find(|&lag| coarse[lag] >= top - SHORTER)?;
        // Refined at 48 kHz around it.
        let centre = coarse_lag * DECIMATION;
        let low = centre.saturating_sub(DECIMATION - 1).max(MIN_LAG);
        let high = (centre + DECIMATION - 1).min(max_lag);
        let mut found: Option<Period> = None;
        for lag in low..=high {
            let Some(from) = start(lag, seam) else {
                continue;
            };
            if from + 2 * lag > self.len {
                continue;
            }
            let (c, energy) = correlation(
                &self.mono[from..from + lag],
                &self.mono[from + lag..][..lag],
            );
            if found.is_none_or(|f| c > f.correlation) {
                found = Some(Period {
                    lag,
                    correlation: c,
                    energy,
                });
            }
        }
        found
    }
}

/// The normalised cross-correlation of `a` and `b` (the same length), and their mean square.
fn correlation(a: &[f32], b: &[f32]) -> (f32, f32) {
    let (mut ab, mut aa, mut bb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    let energy = (aa + bb) / (2 * a.len()).max(1) as f32;
    let norm = (aa * bb).sqrt();
    let c = if norm > 1e-20 { ab / norm } else { 0.0 };
    (c, energy)
}

/// Takes one period out of interleaved `buf`: the `lag` samples from `read` crossfade into the
/// `lag` after them and the result is written from `write` (at or before `read`). Reads
/// `read..read + 2 lag`, writes `write..write + lag`.
pub(crate) fn cut(buf: &mut [f32], write: usize, read: usize, lag: usize) {
    debug_assert!(write <= read);
    for i in 0..lag {
        let gain = ramp(i, lag);
        for c in 0..CHANNELS {
            let a = buf[(read + i) * CHANNELS + c];
            let b = buf[(read + lag + i) * CHANNELS + c];
            buf[(write + i) * CHANNELS + c] = a * (1.0 - gain) + b * gain;
        }
    }
}

/// Plays one period twice at the start of interleaved `buf`, which holds `len` samples and room
/// for `lag` more: the block moves on by `lag`, and the gap is its first period crossfaded into
/// the last `lag` samples of `history`, which came just before it.
pub(crate) fn repeat(buf: &mut [f32], len: usize, history: &[f32], lag: usize) {
    buf.copy_within(..len * CHANNELS, lag * CHANNELS);
    let from = history.len() / CHANNELS - lag;
    for i in 0..lag {
        let gain = ramp(i, lag);
        for c in 0..CHANNELS {
            let a = buf[(lag + i) * CHANNELS + c];
            let b = history[(from + i) * CHANNELS + c];
            buf[i * CHANNELS + c] = a * (1.0 - gain) + b * gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(mono: &[f32]) -> Vec<f32> {
        mono.iter().flat_map(|s| [*s, *s]).collect()
    }

    fn tone(hz: f32, from: usize, len: usize) -> Vec<f32> {
        (from..from + len)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin() * 0.3)
            .collect()
    }

    #[test]
    fn the_period_of_a_buzz_is_found_and_correlates_highly() {
        // 160 Hz: a period of 300 samples.
        let signal: Vec<f32> = (0..1920)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                (1..6)
                    .map(|h| (std::f32::consts::TAU * 160.0 * h as f32 * t).sin() / h as f32)
                    .sum::<f32>()
                    * 0.2
            })
            .collect();
        let mut analysis = Analysis::new();
        analysis.load(&[], &stereo(&signal));
        let period = analysis.period(0, Shape::After, MAX_LAG).unwrap();
        assert_eq!(period.lag % 300, 0, "{period:?}");
        assert!(period.correlation > 0.99, "{period:?}");
        let around = {
            analysis.load(&stereo(&signal[..720]), &stereo(&signal[720..1680]));
            analysis.period(720, Shape::Around, MAX_LAG).unwrap()
        };
        assert_eq!(around.lag % 300, 0, "{around:?}");
    }

    #[test]
    fn noise_has_no_clean_period() {
        let mut state = 1u32;
        let noise: Vec<f32> = (0..1920)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        let mut analysis = Analysis::new();
        analysis.load(&[], &stereo(&noise));
        let period = analysis.period(0, Shape::After, MAX_LAG).unwrap();
        assert!(period.correlation < 0.5, "{period:?}");
    }

    #[test]
    fn a_cut_and_a_repeat_keep_a_steady_tone_continuous() {
        // 400 Hz: 120 samples a period.
        let block = stereo(&tone(400.0, 0, 1920));
        let mut buf = block.clone();
        cut(&mut buf, 0, 0, 240);
        buf.copy_within(480 * 2..1920 * 2, 240 * 2);
        let expected = stereo(&tone(400.0, 0, 1680));
        let worst = buf[..1680 * 2]
            .iter()
            .zip(&expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(worst < 1e-3, "{worst}");

        let history = stereo(&tone(400.0, 0, 720));
        let mut buf = stereo(&tone(400.0, 720, 960));
        buf.resize((960 + 240) * 2, 0.0);
        repeat(&mut buf, 960, &history, 240);
        let expected = stereo(&tone(400.0, 720 - 240, 1200));
        let worst = buf
            .iter()
            .zip(&expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(worst < 1e-3, "{worst}");
    }

    #[test]
    fn per_channel_before_search_finds_independent_stereo_periods() {
        // Left: 160 Hz (period 300 samples). Right: 250 Hz (period 192 samples).
        let mut interleaved = Vec::with_capacity(HISTORY * CHANNELS);
        for i in 0..HISTORY {
            let t = i as f32 / 48_000.0;
            let left: f32 = (1..=4)
                .map(|h| (std::f32::consts::TAU * 160.0 * h as f32 * t).sin() / h as f32)
                .sum::<f32>()
                * 0.2;
            let right: f32 = (1..=4)
                .map(|h| (std::f32::consts::TAU * 250.0 * h as f32 * t).sin() / h as f32)
                .sum::<f32>()
                * 0.2;
            interleaved.push(left);
            interleaved.push(right);
        }
        let mut analysis = Analysis::new();
        analysis.load_channel(&interleaved, 0);
        let left_period = analysis.period(HISTORY, Shape::Before, MAX_LAG).unwrap();
        assert_eq!(left_period.lag % 300, 0, "{left_period:?}");
        assert!(left_period.correlation > 0.99, "{left_period:?}");

        analysis.load_channel(&interleaved, 1);
        let right_period = analysis.period(HISTORY, Shape::Before, MAX_LAG).unwrap();
        assert_eq!(right_period.lag % 192, 0, "{right_period:?}");
        assert!(right_period.correlation > 0.99, "{right_period:?}");
    }
}
